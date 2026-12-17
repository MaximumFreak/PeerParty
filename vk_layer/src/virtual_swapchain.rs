//! Zero-copy virtual DMA-BUF swapchains for PeerParty's native Linux Vulkan capture layer.
//!
//! Instead of creating a hidden WSI swapchain plus a second DMA-BUF capture ring and
//! executing a full-resolution `vkCmdCopyImage` on every `vkQueuePresentKHR`, a virtual
//! swapchain hands the game `SLOTS` DMA-BUF-backed `VkImage`s directly. On present, the
//! layer submits only a lightweight layout/queue-family release barrier (`PRESENT_SRC_KHR`
//! -> `GENERAL`, `queue_family` -> `VK_QUEUE_FAMILY_EXTERNAL`), exports the sync_file fd,
//! and sends `DmabufMsg::Frame` to the host compositor without ever calling the ICD's
//! `vkQueuePresentKHR`.

use std::ffi::c_int;
use std::os::fd::RawFd;
use std::ptr;
use std::time::Duration;

use peerparty_vk_proto::dmabuf::{
    DmabufFrame, DmabufHostCaps, DmabufMsg, DmabufSurface, vk_color_space_to_dxgi,
};
use peerparty_vk_proto::swapchain_lifecycle::{
    CommandPoolBackend, PresentBarrierBackend, PresentSlotPlan, SwapchainExtent, SwapchainStatus,
    VirtualSwapchainCore, submit_present_release,
};
use peerparty_vk_proto::vk_swapchain::{
    PresentReleaseBarrier, PresentWaitStages, VirtualSwapchainGeometry,
    extract_virtual_image_params,
    is_virtual_swapchain_eligible as is_proto_virtual_swapchain_eligible,
    virtual_swapchain_format_pair,
};
pub(crate) use peerparty_vk_proto::vk_swapchain::{
    VIRTUAL_SWAPCHAIN_HANDLE_BASE, is_virtual_swapchain_enabled,
};

use crate::capture::{
    CaptureFuncs, DmabufImageSpec, ExportedSlotResources, LocalModifierSupport, SlotSync,
    allocate_dmabuf_slot_set, close_fds, destroy_exported_slot, export_fence_sync_fd,
    negotiate_modifiers, should_upgrade_on_host_caps,
};
use crate::ipc::DmabufClient;
use crate::vk;

/// Returns `true` when `info` describes a standard 2D swapchain that can be backed directly
/// by a `SLOTS`-image zero-copy DMA-BUF ring without losing required Vulkan semantics.
pub(crate) fn is_virtual_swapchain_eligible(info: &vk::VkSwapchainCreateInfoKHR) -> bool {
    is_proto_virtual_swapchain_eligible(
        info.image_format,
        VirtualSwapchainGeometry {
            width: info.image_extent.width,
            height: info.image_extent.height,
            array_layers: info.image_array_layers,
            min_image_count: info.min_image_count,
            image_usage: info.image_usage,
            flags: info.flags,
            sharing_mode: info.image_sharing_mode,
            queue_family_index_count: info.queue_family_index_count,
            has_queue_family_indices: !info.p_queue_family_indices.is_null(),
        },
    )
}

/// Outcome of draining host IPC replies on a virtual swapchain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DrainOutcome {
    /// Virtual swapchain remains valid.
    Ok,
    /// Host rejected this generation's modifier; caller should return `VK_ERROR_OUT_OF_DATE_KHR`
    /// and remember `force_linear` for the surface's next recreation.
    OutOfDate { force_linear: bool },
    /// Host IPC socket disconnected; caller should tear down client and return `VK_ERROR_OUT_OF_DATE_KHR`
    /// so the game recreates on the real WSI fallback path.
    SocketDead,
}

/// Extracted per-slot Vulkan handles needed to record and submit a zero-copy present
/// barrier outside `DeviceState::inner`.
#[derive(Clone, Copy)]
pub(crate) struct PresentPrep {
    pub plan: PresentSlotPlan<vk::VkCommandBuffer>,
    pub done_semaphore: vk::VkSemaphore,
    pub export_fence: vk::VkFence,
    pub has_external_fence_fd: bool,
}

struct VirtualSlot {
    image: vk::VkImage,
    memory: vk::VkDeviceMemory,
    done_semaphore: vk::VkSemaphore,
    export_fence: vk::VkFence,
    sync: SlotSync,
}

struct LinuxCmdPoolBackend<'a> {
    device: vk::VkDevice,
    funcs: &'a CaptureFuncs,
    wait_idle_on_destroy: bool,
    deferred_pools: Option<&'a mut Vec<vk::VkCommandPool>>,
}

impl CommandPoolBackend for LinuxCmdPoolBackend<'_> {
    type Pool = vk::VkCommandPool;
    type Entry = vk::VkCommandBuffer;

    fn create_pool(
        &mut self,
        queue_family: u32,
        slot_count: usize,
    ) -> Option<(Self::Pool, Vec<Self::Entry>)> {
        let pool_info = vk::VkCommandPoolCreateInfo {
            s_type: vk::VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
            p_next: ptr::null(),
            flags: vk::VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT,
            queue_family_index: queue_family,
        };
        let mut cmd_pool: vk::VkCommandPool = 0;
        if unsafe {
            (self.funcs.create_command_pool)(self.device, &pool_info, ptr::null(), &mut cmd_pool)
        } != vk::VK_SUCCESS
            || cmd_pool == 0
        {
            return None;
        }
        let alloc_info = vk::VkCommandBufferAllocateInfo {
            s_type: vk::VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
            p_next: ptr::null(),
            command_pool: cmd_pool,
            level: vk::VK_COMMAND_BUFFER_LEVEL_PRIMARY,
            command_buffer_count: slot_count as u32,
        };
        let mut cmds = vec![ptr::null_mut(); slot_count];
        if unsafe {
            (self.funcs.allocate_command_buffers)(self.device, &alloc_info, cmds.as_mut_ptr())
        } != vk::VK_SUCCESS
        {
            unsafe { (self.funcs.destroy_command_pool)(self.device, cmd_pool, ptr::null()) };
            return None;
        }
        Some((cmd_pool, cmds))
    }

    fn destroy_pool(
        &mut self,
        pool: Self::Pool,
        _entries: Vec<Self::Entry>,
        _pending_gpu_slots: &[usize],
    ) {
        if let Some(deferred) = self.deferred_pools.as_deref_mut() {
            deferred.push(pool);
            return;
        }
        unsafe {
            if self.wait_idle_on_destroy {
                let _ = (self.funcs.device_wait_idle)(self.device);
            }
            (self.funcs.destroy_command_pool)(self.device, pool, ptr::null());
        }
    }
}

/// Drains GPU work and destroys any command pools retired during a queue-family switch.
///
/// Caller must hold `DeviceState::with_all_queues_locked` and MUST NOT hold
/// `DeviceState::inner`.
pub(crate) unsafe fn destroy_retired_cmd_pools(
    device: vk::VkDevice,
    funcs: &CaptureFuncs,
    pools: &[vk::VkCommandPool],
) {
    if pools.is_empty() {
        return;
    }
    unsafe {
        let _ = (funcs.device_wait_idle)(device);
        for &pool in pools {
            if pool != 0 {
                (funcs.destroy_command_pool)(device, pool, ptr::null());
            }
        }
    }
}

/// Zero-copy virtual DMA-BUF swapchain owned by `vk_layer`.
pub(crate) struct VirtualSwapchain {
    surface: vk::VkSurfaceKHR,
    generation: u32,
    capture_vk_format: u32,
    can_drm_mod: bool,
    negotiated_with_caps: bool,
    force_linear: bool,
    has_external_fence_fd: bool,
    slots: Vec<VirtualSlot>,
    core: VirtualSwapchainCore<vk::VkQueue, vk::VkCommandPool, vk::VkCommandBuffer>,
}

impl VirtualSwapchain {
    /// Allocates `SLOTS` DMA-BUF-backed `VkImage`s directly matching `orig` and announces
    /// them to the host compositor via `DmabufMsg::Surface`.
    /// Returns `None` on any incompatibility or allocation/IPC error so the caller can
    /// seamlessly fall back to a real WSI swapchain.
    pub(crate) unsafe fn new(
        device: vk::VkDevice,
        funcs: &CaptureFuncs,
        mem_props: &vk::VkPhysicalDeviceMemoryProperties,
        orig: &vk::VkSwapchainCreateInfoKHR,
        generation: u32,
        has_drm_modifier: bool,
        has_external_fence_fd: bool,
        local_mods: Option<&LocalModifierSupport>,
        force_linear: bool,
        client: &mut DmabufClient,
    ) -> Option<Self> {
        if !is_virtual_swapchain_eligible(orig) || generation == 0 || client.is_dead() {
            return None;
        }
        let use_fence_fd = has_external_fence_fd && funcs.get_fence_fd.is_some();
        if !use_fence_fd {
            return None;
        }
        let (dxgi_format, capture_vk_format) = virtual_swapchain_format_pair(orig.image_format)?;

        let params = unsafe {
            extract_virtual_image_params(
                orig.flags,
                orig.p_next,
                orig.image_sharing_mode,
                orig.queue_family_index_count,
                orig.p_queue_family_indices,
            )
        };

        let spec = DmabufImageSpec {
            width: orig.image_extent.width,
            height: orig.image_extent.height,
            vk_format: orig.image_format,
            usage: orig.image_usage,
            flags: params.image_flags,
            sharing_mode: orig.image_sharing_mode,
            queue_families: &params.queue_families,
            view_formats: &params.view_formats,
        };

        let can_drm_mod =
            has_drm_modifier && funcs.get_image_drm_format_modifier_properties.is_some();
        if can_drm_mod && !force_linear {
            client.wait_for_host_caps(Duration::from_millis(10));
        }
        if client.is_dead() {
            return None;
        }
        let negotiated_with_caps = force_linear || !can_drm_mod || client.host_caps().is_some();
        let negotiated = if can_drm_mod {
            negotiate_modifiers(
                local_mods,
                client.host_caps(),
                capture_vk_format,
                force_linear,
            )
        } else {
            Vec::new()
        };

        // Try negotiated tiled/compressed modifiers first; fall back to linear seamlessly.
        let built = if !negotiated.is_empty() {
            unsafe {
                allocate_dmabuf_slot_set(
                    device,
                    funcs,
                    mem_props,
                    &spec,
                    can_drm_mod,
                    use_fence_fd,
                    &negotiated,
                )
            }
        } else {
            None
        }
        .or_else(|| unsafe {
            allocate_dmabuf_slot_set(
                device,
                funcs,
                mem_props,
                &spec,
                can_drm_mod,
                use_fence_fd,
                &[],
            )
        });

        let (res_slots, export_fds, surface_modifier, surface_plane_count, surface_planes) = built?;
        let slots: Vec<VirtualSlot> = res_slots
            .into_iter()
            .map(|res| VirtualSlot {
                image: res.image,
                memory: res.memory,
                done_semaphore: res.done_semaphore,
                export_fence: res.export_fence,
                sync: SlotSync::Ready,
            })
            .collect();

        let surface = DmabufSurface {
            generation,
            width: orig.image_extent.width,
            height: orig.image_extent.height,
            vk_format: capture_vk_format,
            dxgi_format,
            color_space: vk_color_space_to_dxgi(orig.image_color_space),
            drm_modifier: surface_modifier,
            plane_count: surface_plane_count as u8,
            slot_count: slots.len() as u8,
            planes: surface_planes,
            y_flip: false,
        };

        let send_res = client.send_msg(&DmabufMsg::Surface(surface), &export_fds);
        close_fds(&export_fds);

        let vk_images: Vec<vk::VkImage> = slots.iter().map(|s| s.image).collect();
        let mut vsc = Self {
            surface: orig.surface,
            generation,
            capture_vk_format,
            can_drm_mod,
            negotiated_with_caps,
            force_linear,
            has_external_fence_fd: use_fence_fd,
            slots,
            core: VirtualSwapchainCore::with_extent(
                vk_images,
                SwapchainExtent::new(orig.image_extent.width, orig.image_extent.height),
                orig.image_usage,
                params.is_concurrent,
            ),
        };

        if send_res.is_err() {
            unsafe { vsc.destroy(device, funcs) };
            return None;
        }
        Some(vsc)
    }

    unsafe fn destroy_slot(device: vk::VkDevice, funcs: &CaptureFuncs, mut slot: VirtualSlot) {
        slot.sync.close_if_fd();
        unsafe {
            destroy_exported_slot(
                device,
                funcs,
                ExportedSlotResources {
                    image: slot.image,
                    memory: slot.memory,
                    done_semaphore: slot.done_semaphore,
                    export_fence: slot.export_fence,
                },
            );
        }
    }

    pub(crate) fn surface(&self) -> vk::VkSurfaceKHR {
        self.surface
    }

    pub(crate) fn generation(&self) -> u32 {
        self.generation
    }

    pub(crate) fn force_linear(&self) -> bool {
        self.force_linear
    }

    pub(crate) fn status(&self) -> SwapchainStatus {
        self.core.status()
    }

    #[cfg(test)]
    pub(crate) fn is_suboptimal(&self) -> bool {
        self.core.is_suboptimal()
    }

    pub(crate) fn present_queue(&self) -> Option<vk::VkQueue> {
        self.core.present_queue()
    }

    pub(crate) fn retire(&mut self) {
        self.core.retire();
    }

    pub(crate) fn on_release(&mut self, slot: u8) {
        self.core.mark_host_released(usize::from(slot));
    }

    pub(crate) fn on_surface_reject(&mut self, force_linear: bool) {
        self.core.retire();
        if force_linear {
            self.force_linear = true;
        }
    }

    /// Evaluates swapchain health (retired / rejected / late `HostCaps` upgrade) after
    /// device-wide IPC messages have been drained.
    pub(crate) fn evaluate_status(
        &mut self,
        local_mods: Option<&LocalModifierSupport>,
        host_caps: Option<&DmabufHostCaps>,
    ) -> DrainOutcome {
        if self.core.is_retired() {
            return DrainOutcome::OutOfDate {
                force_linear: self.force_linear,
            };
        }
        if !self.negotiated_with_caps && host_caps.is_some() {
            self.negotiated_with_caps = true;
            if should_upgrade_on_host_caps(
                false,
                self.can_drm_mod,
                self.force_linear,
                local_mods,
                host_caps,
                self.capture_vk_format,
            ) {
                self.core.mark_suboptimal();
            }
        }
        DrainOutcome::Ok
    }

    /// Implements `vkGetSwapchainImagesKHR` count/array/`VK_INCOMPLETE` semantics.
    pub(crate) unsafe fn get_swapchain_images(
        &self,
        p_count: *mut u32,
        p_images: *mut vk::VkImage,
    ) -> vk::VkResult {
        unsafe { self.core.get_swapchain_images(p_count, p_images) }
    }

    /// Drains non-blocking host replies (`Release`, `SurfaceReject`, `HostCaps`) and
    /// checks whether this virtual swapchain should report `OUT_OF_DATE` or `SUBOPTIMAL`.
    #[cfg(test)]
    pub(crate) fn drain_messages(
        &mut self,
        local_mods: Option<&LocalModifierSupport>,
        client: &mut DmabufClient,
    ) -> DrainOutcome {
        let gen_id = self.generation;
        let mut releases = Vec::new();
        let mut rejects = Vec::new();
        if client
            .try_recv_messages(|rel| releases.push(rel), |rej| rejects.push(rej))
            .is_err()
            || client.is_dead()
        {
            return DrainOutcome::SocketDead;
        }
        for rel in releases {
            if rel.generation == gen_id {
                self.on_release(rel.slot);
            }
        }
        for rej in rejects {
            if rej.generation == gen_id {
                self.on_surface_reject(rej.force_linear);
            }
        }
        self.evaluate_status(local_mods, client.host_caps())
    }

    fn poll_slot_gpu_ready(
        slot: &mut VirtualSlot,
        device: vk::VkDevice,
        funcs: &CaptureFuncs,
    ) -> bool {
        slot.sync.poll_ready(device, funcs, slot.export_fence)
    }

    /// Picks the next free slot (rotating round-robin), marks it `acquired = true`, and
    /// returns its index.
    pub(crate) fn try_acquire_slot(
        &mut self,
        device: vk::VkDevice,
        funcs: &CaptureFuncs,
    ) -> Option<usize> {
        let slots = &mut self.slots;
        self.core.try_acquire(
            false,
            |_| false,
            |i| Self::poll_slot_gpu_ready(&mut slots[i], device, funcs),
        )
    }

    /// Collects active `SyncFd` handles from non-acquired slots so `vkAcquireNextImageKHR`
    /// can poll them alongside the IPC socket without busy-spinning.
    pub(crate) fn collect_wait_fds(&self) -> impl Iterator<Item = RawFd> + '_ {
        self.slots
            .iter()
            .zip(self.core.slots().iter())
            .filter_map(|(slot, state)| {
                if !state.acquired
                    && !state.host_busy
                    && let SlotSync::SyncFd(fd) = slot.sync
                    && fd >= 0
                {
                    Some(fd)
                } else {
                    None
                }
            })
    }

    /// Prepares a virtual slot for zero-copy presentation on `queue` (`queue_family`).
    ///
    /// Any replaced command pool from a queue-family switch is returned in the second
    /// tuple element so the caller can drain and destroy it outside `DeviceState::inner`
    /// under `DeviceState::with_all_queues_locked`.
    pub(crate) unsafe fn prepare_present(
        &mut self,
        device: vk::VkDevice,
        funcs: &CaptureFuncs,
        slot_idx: usize,
        queue_family: u32,
        queue: vk::VkQueue,
    ) -> (Option<PresentPrep>, Vec<vk::VkCommandPool>) {
        let mut retired_pools = Vec::new();
        let mut pool_backend = LinuxCmdPoolBackend {
            device,
            funcs,
            wait_idle_on_destroy: false,
            deferred_pools: Some(&mut retired_pools),
        };
        let Some(plan) =
            self.core
                .prepare_present(&mut pool_backend, slot_idx, queue_family, queue, false)
        else {
            return (None, retired_pools);
        };
        let Some(slot) = self.slots.get(slot_idx) else {
            return (None, retired_pools);
        };
        (
            Some(PresentPrep {
                plan,
                done_semaphore: slot.done_semaphore,
                export_fence: slot.export_fence,
                has_external_fence_fd: self.has_external_fence_fd,
            }),
            retired_pools,
        )
    }

    /// Completes a virtual present after `record_and_submit_present` finishes: clears
    /// `acquired`, sends `DmabufMsg::Frame` (with optional sync_fd), and updates slot sync.
    pub(crate) fn finish_present(
        &mut self,
        slot_idx: usize,
        submit_result: Option<(c_int, bool)>,
        client: &mut DmabufClient,
    ) {
        let Some(slot) = self.slots.get_mut(slot_idx) else {
            if let Some((fd, _)) = submit_result
                && fd >= 0
            {
                unsafe { libc::close(fd) };
            }
            return;
        };
        let Some((sync_fd, exported_sync_fd)) = submit_result else {
            self.core.complete_present(slot_idx, false, false, false);
            return;
        };
        slot.sync.close_if_fd();
        let has_sync_fd = exported_sync_fd && sync_fd >= 0;
        let frame_msg = DmabufMsg::Frame(DmabufFrame {
            generation: self.generation,
            slot: slot_idx as u8,
            has_sync_fd,
            seq: self.core.present_seq(),
        });
        let fds: &[RawFd] = if has_sync_fd {
            std::slice::from_ref(&sync_fd)
        } else {
            &[]
        };
        let host_busy = client.send_msg(&frame_msg, fds).is_ok();
        let gpu_pending = if has_sync_fd {
            slot.sync = SlotSync::SyncFd(sync_fd);
            true
        } else if exported_sync_fd {
            slot.sync = SlotSync::Ready;
            false
        } else {
            slot.sync = SlotSync::Fence;
            true
        };
        self.core
            .complete_present(slot_idx, true, gpu_pending, host_busy);
    }

    /// Releases `acquired` if a present failed before `finish_present` ran.
    pub(crate) fn cancel_acquired(&mut self, slot_idx: usize) {
        self.core.cancel_acquired(slot_idx);
    }

    /// Destroys all Vulkan resources owned by this virtual swapchain.
    pub(crate) unsafe fn destroy(&mut self, device: vk::VkDevice, funcs: &CaptureFuncs) {
        let had_pool = self.core.cmd_pool_family().is_some();
        let mut pool_backend = LinuxCmdPoolBackend {
            device,
            funcs,
            wait_idle_on_destroy: true,
            deferred_pools: None,
        };
        let mut slots = std::mem::take(&mut self.slots);
        self.core.destroy_with(&mut pool_backend, |_| {
            if !slots.is_empty() {
                if !had_pool {
                    unsafe {
                        let _ = (funcs.device_wait_idle)(device);
                    }
                }
                for slot in slots.drain(..) {
                    unsafe { Self::destroy_slot(device, funcs, slot) };
                }
            }
        });
    }
}

struct LinuxPresentBarrierBackend<'a> {
    device: vk::VkDevice,
    queue: vk::VkQueue,
    funcs: &'a CaptureFuncs,
    prep: &'a PresentPrep,
    wait_semaphores: *const vk::VkSemaphore,
    signal_done_sem: bool,
}

impl PresentBarrierBackend for LinuxPresentBarrierBackend<'_> {
    type Output = (c_int, bool);

    fn reset_and_begin(&mut self) -> bool {
        let cmd = self.prep.plan.cmd_entry;
        if unsafe { (self.funcs.reset_command_buffer)(cmd, 0) } != vk::VK_SUCCESS {
            return false;
        }
        if unsafe { (self.funcs.reset_fences)(self.device, 1, &self.prep.export_fence) }
            != vk::VK_SUCCESS
        {
            return false;
        }
        let begin_info = vk::VkCommandBufferBeginInfo {
            s_type: vk::VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO,
            p_next: ptr::null(),
            flags: vk::VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT,
            p_inheritance_info: ptr::null(),
        };
        unsafe { (self.funcs.begin_command_buffer)(cmd, &begin_info) == vk::VK_SUCCESS }
    }

    fn record_barrier(&mut self, rel: &PresentReleaseBarrier) {
        let cmd = self.prep.plan.cmd_entry;
        unsafe {
            (self.funcs.cmd_pipeline_barrier)(
                cmd,
                rel.src_stage_mask,
                rel.dst_stage_mask,
                0,
                0,
                ptr::null(),
                0,
                ptr::null(),
                1,
                &rel.barrier,
            );
        }
    }

    fn end_and_submit(&mut self, wait_stages: &PresentWaitStages) -> Option<Self::Output> {
        let cmd = self.prep.plan.cmd_entry;
        if unsafe { (self.funcs.end_command_buffer)(cmd) } != vk::VK_SUCCESS {
            return None;
        }
        let wait_count = wait_stages.count();
        let submit_info = vk::VkSubmitInfo {
            s_type: vk::VK_STRUCTURE_TYPE_SUBMIT_INFO,
            p_next: ptr::null(),
            wait_semaphore_count: wait_count,
            p_wait_semaphores: if wait_count > 0 {
                self.wait_semaphores
            } else {
                ptr::null()
            },
            p_wait_dst_stage_mask: wait_stages.as_ptr(),
            command_buffer_count: 1,
            p_command_buffers: &cmd,
            signal_semaphore_count: u32::from(self.signal_done_sem),
            p_signal_semaphores: if self.signal_done_sem {
                &self.prep.done_semaphore
            } else {
                ptr::null()
            },
        };
        if unsafe { (self.funcs.queue_submit)(self.queue, 1, &submit_info, self.prep.export_fence) }
            != vk::VK_SUCCESS
        {
            return None;
        }

        let (sync_fd, exported_sync_fd) = unsafe {
            export_fence_sync_fd(
                self.device,
                self.funcs,
                self.prep.export_fence,
                self.prep.has_external_fence_fd,
            )
        };
        Some((sync_fd, exported_sync_fd))
    }
}

/// Records and submits a lightweight `PRESENT_SRC_KHR -> GENERAL` + external queue-family
/// ownership release barrier (zero `vkCmdCopyImage`) and exports the `sync_file` fd.
///
/// Caller must hold the per-queue submit lock for `queue` and MUST NOT hold `DeviceState::inner`.
pub(crate) unsafe fn record_and_submit_present(
    device: vk::VkDevice,
    queue: vk::VkQueue,
    funcs: &CaptureFuncs,
    prep: &PresentPrep,
    wait_semaphores: *const vk::VkSemaphore,
    wait_semaphore_count: u32,
    signal_done_sem: bool,
) -> Option<(c_int, bool)> {
    let mut backend = LinuxPresentBarrierBackend {
        device,
        queue,
        funcs,
        prep,
        wait_semaphores,
        signal_done_sem,
    };
    submit_present_release(
        &prep.plan,
        wait_semaphore_count,
        !wait_semaphores.is_null(),
        &mut backend,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use peerparty_protocol::frame_ring::SLOTS;
    use peerparty_vk_proto::vk_swapchain::is_virtual_swapchain_enabled_val;
    use std::cell::Cell;
    use std::ffi::c_void;
    use std::marker::PhantomData;
    use std::os::fd::AsRawFd;
    use std::os::unix::net::UnixStream;

    use peerparty_vk_proto::dmabuf::{
        DRM_FORMAT_MOD_LINEAR, DmabufFormatModifiers, DmabufHostCaps, DmabufRelease,
        DmabufSurfaceReject,
    };

    use crate::ipc::send_msg_with_fds;

    #[derive(Clone, Copy)]
    struct MockVkState {
        copy_calls: usize,
        barrier_calls: usize,
        submit_calls: usize,
        next_handle: usize,
        last_src_qf: u32,
    }

    impl MockVkState {
        const fn fresh() -> Self {
            Self {
                copy_calls: 0,
                barrier_calls: 0,
                submit_calls: 0,
                next_handle: 100,
                last_src_qf: 0x1234_5678,
            }
        }
    }

    thread_local! {
        static MOCK_VK: Cell<MockVkState> = const { Cell::new(MockVkState::fresh()) };
    }

    /// RAII guard scoping fresh thread-local Vulkan mock counters/handles to the
    /// current test and restoring prior state on drop (including across panics).
    #[must_use = "dropping the guard immediately restores the previous thread-local mock state"]
    struct MockVkGuard {
        prev: MockVkState,
        _not_send: PhantomData<*const ()>,
    }

    impl MockVkGuard {
        fn new() -> Self {
            let prev = MOCK_VK.with(|slot| slot.replace(MockVkState::fresh()));
            Self {
                prev,
                _not_send: PhantomData,
            }
        }

        fn copy_calls(&self) -> usize {
            MOCK_VK.with(|slot| slot.get().copy_calls)
        }

        fn barrier_calls(&self) -> usize {
            MOCK_VK.with(|slot| slot.get().barrier_calls)
        }

        fn submit_calls(&self) -> usize {
            MOCK_VK.with(|slot| slot.get().submit_calls)
        }

        fn last_src_qf(&self) -> u32 {
            MOCK_VK.with(|slot| slot.get().last_src_qf)
        }
    }

    impl Drop for MockVkGuard {
        fn drop(&mut self) {
            let _ = MOCK_VK.try_with(|slot| slot.set(self.prev));
        }
    }

    fn alloc_mock_handle() -> usize {
        MOCK_VK.with(|slot| {
            let mut state = slot.get();
            let handle = state.next_handle;
            state.next_handle += 1;
            slot.set(state);
            handle
        })
    }

    unsafe extern "C" fn mock_create_image(
        _: vk::VkDevice,
        _: *const vk::VkImageCreateInfo,
        _: *const c_void,
        out: *mut vk::VkImage,
    ) -> vk::VkResult {
        unsafe { *out = alloc_mock_handle() as u64 };
        vk::VK_SUCCESS
    }
    unsafe extern "C" fn mock_destroy_image(_: vk::VkDevice, _: vk::VkImage, _: *const c_void) {}
    unsafe extern "C" fn mock_get_reqs(
        _: vk::VkDevice,
        _: vk::VkImage,
        out: *mut vk::VkMemoryRequirements,
    ) {
        unsafe {
            *out = vk::VkMemoryRequirements {
                size: 4096,
                alignment: 64,
                memory_type_bits: 1,
            };
        }
    }
    unsafe extern "C" fn mock_get_layout(
        _: vk::VkDevice,
        _: vk::VkImage,
        _: *const vk::VkImageSubresource,
        out: *mut vk::VkSubresourceLayout,
    ) {
        unsafe {
            *out = vk::VkSubresourceLayout {
                offset: 0,
                size: 1280 * 720 * 4,
                row_pitch: 1280 * 4,
                array_pitch: 0,
                depth_pitch: 0,
            };
        }
    }
    unsafe extern "C" fn mock_alloc_mem(
        _: vk::VkDevice,
        _: *const vk::VkMemoryAllocateInfo,
        _: *const c_void,
        out: *mut vk::VkDeviceMemory,
    ) -> vk::VkResult {
        unsafe { *out = alloc_mock_handle() as u64 };
        vk::VK_SUCCESS
    }
    unsafe extern "C" fn mock_free_mem(_: vk::VkDevice, _: vk::VkDeviceMemory, _: *const c_void) {}
    unsafe extern "C" fn mock_bind_mem(
        _: vk::VkDevice,
        _: vk::VkImage,
        _: vk::VkDeviceMemory,
        _: vk::VkDeviceSize,
    ) -> vk::VkResult {
        vk::VK_SUCCESS
    }
    unsafe extern "C" fn mock_get_mem_fd(
        _: vk::VkDevice,
        _: *const vk::VkMemoryGetFdInfoKHR,
        out: *mut c_int,
    ) -> vk::VkResult {
        let mut fds = [-1 as c_int; 2];
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return vk::VK_ERROR_INITIALIZATION_FAILED;
        }
        unsafe {
            libc::close(fds[1]);
            *out = fds[0];
        }
        vk::VK_SUCCESS
    }
    unsafe extern "C" fn mock_create_pool(
        _: vk::VkDevice,
        _: *const vk::VkCommandPoolCreateInfo,
        _: *const c_void,
        out: *mut vk::VkCommandPool,
    ) -> vk::VkResult {
        unsafe { *out = alloc_mock_handle() as u64 };
        vk::VK_SUCCESS
    }
    unsafe extern "C" fn mock_destroy_pool(
        _: vk::VkDevice,
        _: vk::VkCommandPool,
        _: *const c_void,
    ) {
    }
    unsafe extern "C" fn mock_alloc_cmds(
        _: vk::VkDevice,
        info: *const vk::VkCommandBufferAllocateInfo,
        out: *mut vk::VkCommandBuffer,
    ) -> vk::VkResult {
        let count = unsafe { (*info).command_buffer_count } as usize;
        for i in 0..count {
            unsafe {
                *out.add(i) = alloc_mock_handle() as vk::VkCommandBuffer;
            }
        }
        vk::VK_SUCCESS
    }
    unsafe extern "C" fn mock_reset_cmd(_: vk::VkCommandBuffer, _: vk::VkFlags) -> vk::VkResult {
        vk::VK_SUCCESS
    }
    unsafe extern "C" fn mock_begin_cmd(
        _: vk::VkCommandBuffer,
        _: *const vk::VkCommandBufferBeginInfo,
    ) -> vk::VkResult {
        vk::VK_SUCCESS
    }
    unsafe extern "C" fn mock_end_cmd(_: vk::VkCommandBuffer) -> vk::VkResult {
        vk::VK_SUCCESS
    }
    unsafe extern "C" fn mock_barrier(
        _: vk::VkCommandBuffer,
        _: vk::VkFlags,
        _: vk::VkFlags,
        _: vk::VkFlags,
        _: u32,
        _: *const c_void,
        _: u32,
        _: *const c_void,
        count: u32,
        barriers: *const vk::VkImageMemoryBarrier,
    ) {
        MOCK_VK.with(|slot| {
            let mut state = slot.get();
            state.barrier_calls += 1;
            if count > 0 && !barriers.is_null() {
                state.last_src_qf = unsafe { (*barriers).src_queue_family_index };
            }
            slot.set(state);
        });
    }
    unsafe extern "C" fn mock_copy_image(
        _: vk::VkCommandBuffer,
        _: vk::VkImage,
        _: u32,
        _: vk::VkImage,
        _: u32,
        _: u32,
        _: *const vk::VkImageCopy,
    ) {
        MOCK_VK.with(|slot| {
            let mut state = slot.get();
            state.copy_calls += 1;
            slot.set(state);
        });
    }
    unsafe extern "C" fn mock_queue_submit(
        _: vk::VkQueue,
        _: u32,
        _: *const vk::VkSubmitInfo,
        _: vk::VkFence,
    ) -> vk::VkResult {
        MOCK_VK.with(|slot| {
            let mut state = slot.get();
            state.submit_calls += 1;
            slot.set(state);
        });
        vk::VK_SUCCESS
    }
    unsafe extern "C" fn mock_create_fence(
        _: vk::VkDevice,
        _: *const vk::VkFenceCreateInfo,
        _: *const c_void,
        out: *mut vk::VkFence,
    ) -> vk::VkResult {
        unsafe { *out = alloc_mock_handle() as u64 };
        vk::VK_SUCCESS
    }
    unsafe extern "C" fn mock_destroy_fence(_: vk::VkDevice, _: vk::VkFence, _: *const c_void) {}
    unsafe extern "C" fn mock_reset_fences(
        _: vk::VkDevice,
        _: u32,
        _: *const vk::VkFence,
    ) -> vk::VkResult {
        vk::VK_SUCCESS
    }
    unsafe extern "C" fn mock_get_fence_status(_: vk::VkDevice, _: vk::VkFence) -> vk::VkResult {
        vk::VK_SUCCESS
    }
    unsafe extern "C" fn mock_get_fence_fd(
        _: vk::VkDevice,
        _: *const vk::VkFenceGetFdInfoKHR,
        out: *mut c_int,
    ) -> vk::VkResult {
        // -1 means already signaled per VK_KHR_external_fence_fd spec.
        unsafe { *out = -1 };
        vk::VK_SUCCESS
    }
    unsafe extern "C" fn mock_create_sem(
        _: vk::VkDevice,
        _: *const vk::VkSemaphoreCreateInfo,
        _: *const c_void,
        out: *mut vk::VkSemaphore,
    ) -> vk::VkResult {
        unsafe { *out = alloc_mock_handle() as u64 };
        vk::VK_SUCCESS
    }
    unsafe extern "C" fn mock_destroy_sem(_: vk::VkDevice, _: vk::VkSemaphore, _: *const c_void) {}
    unsafe extern "C" fn mock_device_wait_idle(_: vk::VkDevice) -> vk::VkResult {
        vk::VK_SUCCESS
    }

    fn mock_funcs() -> CaptureFuncs {
        CaptureFuncs {
            create_image: mock_create_image,
            destroy_image: mock_destroy_image,
            get_image_memory_requirements: mock_get_reqs,
            get_image_subresource_layout: mock_get_layout,
            get_image_drm_format_modifier_properties: None,
            allocate_memory: mock_alloc_mem,
            free_memory: mock_free_mem,
            bind_image_memory: mock_bind_mem,
            get_memory_fd: mock_get_mem_fd,
            create_command_pool: mock_create_pool,
            destroy_command_pool: mock_destroy_pool,
            allocate_command_buffers: mock_alloc_cmds,
            reset_command_buffer: mock_reset_cmd,
            begin_command_buffer: mock_begin_cmd,
            end_command_buffer: mock_end_cmd,
            cmd_pipeline_barrier: mock_barrier,
            cmd_copy_image: mock_copy_image,
            queue_submit: mock_queue_submit,
            create_fence: mock_create_fence,
            destroy_fence: mock_destroy_fence,
            reset_fences: mock_reset_fences,
            get_fence_status: mock_get_fence_status,
            get_fence_fd: Some(mock_get_fence_fd),
            create_semaphore: mock_create_sem,
            destroy_semaphore: mock_destroy_sem,
            device_wait_idle: mock_device_wait_idle,
        }
    }

    fn mock_mem_props() -> vk::VkPhysicalDeviceMemoryProperties {
        let mut props = vk::VkPhysicalDeviceMemoryProperties {
            memory_type_count: 1,
            ..Default::default()
        };
        props.memory_types[0].property_flags = vk::VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT;
        props
    }

    fn sample_create_info() -> vk::VkSwapchainCreateInfoKHR {
        vk::VkSwapchainCreateInfoKHR {
            s_type: vk::VK_STRUCTURE_TYPE_SWAPCHAIN_CREATE_INFO_KHR,
            p_next: ptr::null(),
            flags: 0,
            surface: 0x1234,
            min_image_count: 3,
            image_format: 44, // B8G8R8A8_UNORM
            image_color_space: 0,
            image_extent: vk::VkExtent2D {
                width: 1280,
                height: 720,
            },
            image_array_layers: 1,
            image_usage: vk::VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT,
            image_sharing_mode: vk::VK_SHARING_MODE_EXCLUSIVE,
            queue_family_index_count: 0,
            p_queue_family_indices: ptr::null(),
            pre_transform: 0,
            composite_alpha: 0,
            present_mode: 0,
            clipped: vk::VK_TRUE,
            old_swapchain: 0,
        }
    }

    #[test]
    fn eligibility_checks_formats_layers_flags_and_kill_switch() {
        assert!(is_virtual_swapchain_enabled_val(None));
        assert!(is_virtual_swapchain_enabled_val(Some("")));
        assert!(is_virtual_swapchain_enabled_val(Some("1")));
        assert!(is_virtual_swapchain_enabled_val(Some("true")));
        assert!(!is_virtual_swapchain_enabled_val(Some("0")));
        assert!(!is_virtual_swapchain_enabled_val(Some(" 0 ")));
        assert!(!is_virtual_swapchain_enabled_val(Some("off")));
        assert!(!is_virtual_swapchain_enabled_val(Some("FALSE")));

        let base = sample_create_info();
        assert!(is_virtual_swapchain_eligible(&base));

        // MUTABLE_FORMAT is allowed.
        let mut mutable = base;
        mutable.flags = vk::VK_SWAPCHAIN_CREATE_MUTABLE_FORMAT_BIT_KHR;
        assert!(is_virtual_swapchain_eligible(&mutable));

        // PROTECTED and SPLIT_INSTANCE_BIND_REGIONS are rejected.
        let mut protected = base;
        protected.flags = vk::VK_SWAPCHAIN_CREATE_PROTECTED_BIT_KHR;
        assert!(!is_virtual_swapchain_eligible(&protected));

        let mut split = base;
        split.flags = vk::VK_SWAPCHAIN_CREATE_SPLIT_INSTANCE_BIND_REGIONS_BIT_KHR;
        assert!(!is_virtual_swapchain_eligible(&split));

        // Unsupported format, array layers != 1, min_image_count > SLOTS, zero extent/usage rejected.
        let mut bad_fmt = base;
        bad_fmt.image_format = 9999;
        assert!(!is_virtual_swapchain_eligible(&bad_fmt));

        let mut stereo = base;
        stereo.image_array_layers = 2;
        assert!(!is_virtual_swapchain_eligible(&stereo));

        let mut too_many = base;
        too_many.min_image_count = (SLOTS as u32) + 1;
        assert!(!is_virtual_swapchain_eligible(&too_many));

        let mut zero_ext = base;
        zero_ext.image_extent.width = 0;
        assert!(!is_virtual_swapchain_eligible(&zero_ext));

        let mut concurrent_bad = base;
        concurrent_bad.image_sharing_mode = vk::VK_SHARING_MODE_CONCURRENT;
        assert!(!is_virtual_swapchain_eligible(&concurrent_bad));

        let qf = [0u32, 1u32];
        let mut concurrent_ok = base;
        concurrent_ok.image_sharing_mode = vk::VK_SHARING_MODE_CONCURRENT;
        concurrent_ok.queue_family_index_count = 2;
        concurrent_ok.p_queue_family_indices = qf.as_ptr();
        assert!(is_virtual_swapchain_eligible(&concurrent_ok));
    }

    #[test]
    fn get_swapchain_images_follows_vulkan_count_array_and_incomplete_semantics() {
        let _mock = MockVkGuard::new();
        let (client_stream, _host_stream) = UnixStream::pair().expect("pair");
        client_stream.set_nonblocking(true).expect("nonblocking");
        let mut client = DmabufClient::from_stream(client_stream);
        let funcs = mock_funcs();
        let mem_props = mock_mem_props();
        let info = sample_create_info();
        let dev = 0x1000 as vk::VkDevice;

        let mut vsc = unsafe {
            VirtualSwapchain::new(
                dev,
                &funcs,
                &mem_props,
                &info,
                1,
                false,
                true,
                None,
                false,
                &mut client,
            )
        }
        .expect("virtual swapchain created");

        // Null count pointer fails cleanly.
        assert_eq!(
            unsafe { vsc.get_swapchain_images(ptr::null_mut(), ptr::null_mut()) },
            vk::VK_ERROR_INITIALIZATION_FAILED
        );

        // Query count.
        let mut count = 0u32;
        assert_eq!(
            unsafe { vsc.get_swapchain_images(&mut count, ptr::null_mut()) },
            vk::VK_SUCCESS
        );
        assert_eq!(count as usize, SLOTS);

        // Partial buffer returns VK_INCOMPLETE and writes only capacity items.
        let mut partial = [0u64; 2];
        let mut partial_count = 2u32;
        assert_eq!(
            unsafe { vsc.get_swapchain_images(&mut partial_count, partial.as_mut_ptr()) },
            vk::VK_INCOMPLETE
        );
        assert_eq!(partial_count, 2);
        assert_ne!(partial[0], 0);
        assert_ne!(partial[1], 0);

        // Full buffer returns VK_SUCCESS and matching handles.
        let mut full = [0u64; SLOTS + 1];
        let mut full_count = (SLOTS + 1) as u32;
        assert_eq!(
            unsafe { vsc.get_swapchain_images(&mut full_count, full.as_mut_ptr()) },
            vk::VK_SUCCESS
        );
        assert_eq!(full_count as usize, SLOTS);
        assert_eq!(full[0], partial[0]);
        assert_eq!(full[1], partial[1]);
        assert_ne!(full[2], 0);

        unsafe { vsc.destroy(dev, &funcs) };
    }

    #[test]
    fn acquire_rotation_host_busy_release_and_surface_reject_out_of_date() {
        let mock = MockVkGuard::new();
        let (client_stream, host_stream) = UnixStream::pair().expect("pair");
        client_stream.set_nonblocking(true).expect("nonblocking");
        let mut client = DmabufClient::from_stream(client_stream);
        let funcs = mock_funcs();
        let mem_props = mock_mem_props();
        let info = sample_create_info();
        let dev = 0x1000 as vk::VkDevice;
        let queue = 0x2000 as vk::VkQueue;

        let mut vsc = unsafe {
            VirtualSwapchain::new(
                dev,
                &funcs,
                &mem_props,
                &info,
                7,
                false,
                true,
                None,
                false,
                &mut client,
            )
        }
        .expect("virtual swapchain created");

        // Acquire and present all SLOTS slots: rotates 0 -> 1 -> 2, each marked host_busy.
        for expected_idx in 0..SLOTS {
            assert_eq!(vsc.drain_messages(None, &mut client), DrainOutcome::Ok);
            let idx = vsc.try_acquire_slot(dev, &funcs).expect("slot free");
            assert_eq!(idx, expected_idx);

            let (prep, retired) = unsafe { vsc.prepare_present(dev, &funcs, idx, 0, queue) };
            assert!(retired.is_empty());
            let prep = prep.expect("prep");
            let submit_res = unsafe {
                record_and_submit_present(dev, queue, &funcs, &prep, ptr::null(), 0, false)
            };
            assert!(submit_res.is_some());
            vsc.finish_present(idx, submit_res, &mut client);
        }

        // Verify zero-copy present: NO vkCmdCopyImage, exactly SLOTS barriers & submits.
        assert_eq!(mock.copy_calls(), 0);
        assert_eq!(mock.barrier_calls(), SLOTS);
        assert_eq!(mock.submit_calls(), SLOTS);

        // All slots are now host_busy -> acquire returns None.
        assert!(vsc.try_acquire_slot(dev, &funcs).is_none());

        // Host sends Release for slot 1 -> slot 1 becomes acquirable immediately.
        let rel = DmabufMsg::Release(DmabufRelease {
            generation: 7,
            slot: 1,
        })
        .encode();
        send_msg_with_fds(host_stream.as_raw_fd(), &rel, &[]).expect("send release");
        assert_eq!(vsc.drain_messages(None, &mut client), DrainOutcome::Ok);
        assert_eq!(vsc.try_acquire_slot(dev, &funcs), Some(1));

        // Host sends SurfaceReject(force_linear: true) -> OutOfDate { force_linear: true }.
        let rej = DmabufMsg::SurfaceReject(DmabufSurfaceReject {
            generation: 7,
            force_linear: true,
        })
        .encode();
        send_msg_with_fds(host_stream.as_raw_fd(), &rej, &[]).expect("send reject");
        assert_eq!(
            vsc.drain_messages(None, &mut client),
            DrainOutcome::OutOfDate { force_linear: true }
        );
        assert!(vsc.force_linear());

        unsafe { vsc.destroy(dev, &funcs) };
    }

    #[test]
    fn late_host_caps_marks_linear_virtual_swapchain_suboptimal() {
        let _mock = MockVkGuard::new();
        let (client_stream, host_stream) = UnixStream::pair().expect("pair");
        client_stream.set_nonblocking(true).expect("nonblocking");
        let mut client = DmabufClient::from_stream(client_stream);
        let mut funcs = mock_funcs();
        unsafe extern "C" fn mock_get_mod(
            _: vk::VkDevice,
            _: vk::VkImage,
            out: *mut vk::VkImageDrmFormatModifierPropertiesEXT,
        ) -> vk::VkResult {
            unsafe { (*out).drm_format_modifier = DRM_FORMAT_MOD_LINEAR };
            vk::VK_SUCCESS
        }
        funcs.get_image_drm_format_modifier_properties = Some(mock_get_mod);
        let mem_props = mock_mem_props();
        let info = sample_create_info();
        let dev = 0x1000 as vk::VkDevice;

        let local = LocalModifierSupport {
            device_uuid: [0x11; 16],
            driver_uuid: [0x22; 16],
            formats: vec![(
                44,
                vec![(DRM_FORMAT_MOD_LINEAR, 1), (0x0200_0000_0000_0001, 1)],
            )],
        };

        let mut vsc = unsafe {
            VirtualSwapchain::new(
                dev,
                &funcs,
                &mem_props,
                &info,
                9,
                true,
                true,
                Some(&local),
                false,
                &mut client,
            )
        }
        .expect("virtual swapchain created");
        assert!(!vsc.is_suboptimal());

        let caps = DmabufHostCaps {
            device_uuid: [0x11; 16],
            driver_uuid: [0x22; 16],
            supports_modifiers: true,
            formats: vec![DmabufFormatModifiers {
                vk_format: 44,
                modifiers: vec![0x0200_0000_0000_0001, DRM_FORMAT_MOD_LINEAR],
            }],
        };
        send_msg_with_fds(
            host_stream.as_raw_fd(),
            &DmabufMsg::HostCaps(caps).encode(),
            &[],
        )
        .expect("send host caps");
        assert_eq!(
            vsc.drain_messages(Some(&local), &mut client),
            DrainOutcome::Ok
        );
        assert!(vsc.is_suboptimal());

        unsafe { vsc.destroy(dev, &funcs) };
    }

    #[test]
    fn concurrent_sharing_mode_uses_queue_family_ignored_in_release_barrier() {
        let mock = MockVkGuard::new();
        let (client_stream, _host_stream) = UnixStream::pair().expect("pair");
        client_stream.set_nonblocking(true).expect("nonblocking");
        let mut client = DmabufClient::from_stream(client_stream);
        let funcs = mock_funcs();
        let mem_props = mock_mem_props();
        let dev = 0x1000 as vk::VkDevice;
        let queue = 0x2000 as vk::VkQueue;

        let qf = [0u32, 2u32];
        let mut info = sample_create_info();
        info.image_sharing_mode = vk::VK_SHARING_MODE_CONCURRENT;
        info.queue_family_index_count = qf.len() as u32;
        info.p_queue_family_indices = qf.as_ptr();

        let mut vsc = unsafe {
            VirtualSwapchain::new(
                dev,
                &funcs,
                &mem_props,
                &info,
                11,
                false,
                true,
                None,
                false,
                &mut client,
            )
        }
        .expect("concurrent virtual swapchain created");

        let idx = vsc.try_acquire_slot(dev, &funcs).expect("slot");
        let (prep, retired) = unsafe { vsc.prepare_present(dev, &funcs, idx, 2, queue) };
        assert!(retired.is_empty());
        let prep = prep.expect("prep");
        assert!(prep.plan.is_concurrent);
        assert!(
            unsafe { record_and_submit_present(dev, queue, &funcs, &prep, ptr::null(), 0, false) }
                .is_some()
        );
        assert_eq!(mock.last_src_qf(), vk::VK_QUEUE_FAMILY_IGNORED);

        unsafe { vsc.destroy(dev, &funcs) };
    }

    #[test]
    fn surface_reject_without_force_linear_marks_swapchain_out_of_date() {
        let _mock = MockVkGuard::new();
        let (client_stream, host_stream) = UnixStream::pair().expect("pair");
        client_stream.set_nonblocking(true).expect("nonblocking");
        let mut client = DmabufClient::from_stream(client_stream);
        let funcs = mock_funcs();
        let mem_props = mock_mem_props();
        let info = sample_create_info();
        let dev = 0x1000 as vk::VkDevice;

        let mut vsc = unsafe {
            VirtualSwapchain::new(
                dev,
                &funcs,
                &mem_props,
                &info,
                12,
                false,
                true,
                None,
                false,
                &mut client,
            )
        }
        .expect("virtual swapchain created");

        let rej = DmabufMsg::SurfaceReject(DmabufSurfaceReject {
            generation: 12,
            force_linear: false,
        })
        .encode();
        send_msg_with_fds(host_stream.as_raw_fd(), &rej, &[]).expect("send reject");
        assert_eq!(
            vsc.drain_messages(None, &mut client),
            DrainOutcome::OutOfDate {
                force_linear: false
            }
        );
        assert!(!vsc.force_linear());

        unsafe { vsc.destroy(dev, &funcs) };
    }

    #[test]
    fn prepare_present_defers_retired_cmd_pool_on_queue_family_switch() {
        let _mock = MockVkGuard::new();
        let (client_stream, _host_stream) = UnixStream::pair().expect("pair");
        client_stream.set_nonblocking(true).expect("nonblocking");
        let mut client = DmabufClient::from_stream(client_stream);
        let funcs = mock_funcs();
        let mem_props = mock_mem_props();
        let info = sample_create_info();
        let dev = 0x1000 as vk::VkDevice;
        let queue = 0x2000 as vk::VkQueue;

        let mut vsc = unsafe {
            VirtualSwapchain::new(
                dev,
                &funcs,
                &mem_props,
                &info,
                13,
                false,
                true,
                None,
                false,
                &mut client,
            )
        }
        .expect("virtual swapchain created");

        // First present allocates a command pool for queue family 0 (no retired pools).
        let idx0 = vsc.try_acquire_slot(dev, &funcs).expect("slot 0");
        let (prep0, retired0) = unsafe { vsc.prepare_present(dev, &funcs, idx0, 0, queue) };
        assert!(prep0.is_some());
        assert!(retired0.is_empty());
        vsc.cancel_acquired(idx0);

        // Switching to queue family 1 must defer the old pool rather than calling
        // vkDeviceWaitIdle inline inside prepare_present.
        let idx1 = vsc.try_acquire_slot(dev, &funcs).expect("slot 1");
        let (prep1, retired1) = unsafe { vsc.prepare_present(dev, &funcs, idx1, 1, queue) };
        assert!(prep1.is_some());
        assert_eq!(retired1.len(), 1);
        assert_ne!(retired1[0], 0);
        unsafe { destroy_retired_cmd_pools(dev, &funcs, &retired1) };
        vsc.cancel_acquired(idx1);

        unsafe { vsc.destroy(dev, &funcs) };
    }
}
