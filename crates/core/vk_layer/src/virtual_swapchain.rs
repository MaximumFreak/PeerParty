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
        // SAFETY: `self.device` is live and `pool_info` is properly initialized.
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
        // SAFETY: `cmd_pool` belongs to `self.device` and `cmds` has capacity for `slot_count`.
        if unsafe {
            (self.funcs.allocate_command_buffers)(self.device, &alloc_info, cmds.as_mut_ptr())
        } != vk::VK_SUCCESS
        {
            // SAFETY: Allocation failed; destroying newly created `cmd_pool`.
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
        // SAFETY: Either `wait_idle_on_destroy` drains `self.device` first, or caller guaranteed `pool` is idle.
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
/// # Safety
/// Caller must hold `DeviceState::with_all_queues_locked` and MUST NOT hold
/// `DeviceState::inner`; `device` and `funcs` must be valid and every non-zero pool must
/// belong to `device`.
pub(crate) unsafe fn destroy_retired_cmd_pools(
    device: vk::VkDevice,
    funcs: &CaptureFuncs,
    pools: &[vk::VkCommandPool],
) {
    if pools.is_empty() {
        return;
    }
    // SAFETY: Caller holds all queue locks and guarantees `pools` belong to `device`.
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

/// Parameters for allocating a [`VirtualSwapchain`].
pub(crate) struct VirtualSwapchainCreate<'a> {
    pub(crate) device: vk::VkDevice,
    pub(crate) funcs: &'a CaptureFuncs,
    pub(crate) mem_props: &'a vk::VkPhysicalDeviceMemoryProperties,
    pub(crate) orig: &'a vk::VkSwapchainCreateInfoKHR,
    pub(crate) generation: u32,
    pub(crate) has_drm_modifier: bool,
    pub(crate) has_external_fence_fd: bool,
    pub(crate) local_mods: Option<&'a LocalModifierSupport>,
    pub(crate) force_linear: bool,
}

impl VirtualSwapchain {
    /// Allocates `SLOTS` DMA-BUF-backed `VkImage`s directly matching `create.orig` and announces
    /// them to the host compositor via `DmabufMsg::Surface`.
    /// Returns `None` on any incompatibility or allocation/IPC error so the caller can
    /// seamlessly fall back to a real WSI swapchain.
    ///
    /// # Safety
    /// `create.device` must be live, `create.funcs` must match `create.device`,
    /// `create.mem_props` must come from `create.device`'s physical device, and any non-null
    /// pointers inside `create.orig` must be valid.
    pub(crate) unsafe fn new(
        create: VirtualSwapchainCreate<'_>,
        client: &mut DmabufClient,
    ) -> Option<Self> {
        let VirtualSwapchainCreate {
            device,
            funcs,
            mem_props,
            orig,
            generation,
            has_drm_modifier,
            has_external_fence_fd,
            local_mods,
            force_linear,
        } = create;
        if !is_virtual_swapchain_eligible(orig) || generation == 0 || client.is_dead() {
            return None;
        }
        let use_fence_fd = has_external_fence_fd && funcs.get_fence_fd.is_some();
        if !use_fence_fd {
            return None;
        }
        let (dxgi_format, capture_vk_format) = virtual_swapchain_format_pair(orig.image_format)?;

        // SAFETY: Caller guarantees any non-null `p_next` and `p_queue_family_indices` in `orig` are valid.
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
            // SAFETY: Caller guarantees `device`, `funcs`, and `mem_props` are valid.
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
        .or_else(|| {
            // SAFETY: Caller guarantees `device`, `funcs`, and `mem_props` are valid.
            unsafe {
                allocate_dmabuf_slot_set(
                    device,
                    funcs,
                    mem_props,
                    &spec,
                    can_drm_mod,
                    use_fence_fd,
                    &[],
                )
            }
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
            // SAFETY: Cleaning up newly allocated swapchain resources after IPC failure.
            unsafe { vsc.destroy(device, funcs) };
            return None;
        }
        Some(vsc)
    }

    unsafe fn destroy_slot(device: vk::VkDevice, funcs: &CaptureFuncs, mut slot: VirtualSlot) {
        slot.sync.close_if_fd();
        // SAFETY: Caller guarantees `slot` handles are idle and belong to `device`.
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
    ///
    /// # Safety
    /// `p_count` must be null or writable for one `u32`; if `p_images` is non-null it must
    /// be writable for at least `*p_count` `VkImage` handles.
    pub(crate) unsafe fn get_swapchain_images(
        &self,
        p_count: *mut u32,
        p_images: *mut vk::VkImage,
    ) -> vk::VkResult {
        // SAFETY: Caller satisfies the Vulkan pointer validity contract for `vkGetSwapchainImagesKHR`.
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
            |i| {
                slots
                    .get_mut(i)
                    .is_some_and(|slot| Self::poll_slot_gpu_ready(slot, device, funcs))
            },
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
    ///
    /// # Safety
    /// `device` must be live, `funcs` must match `device`, and `queue` must be a valid queue
    /// belonging to `queue_family` on `device`.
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
                // SAFETY: Closing an orphaned sync fd that has no corresponding slot.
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
    ///
    /// # Safety
    /// `device` must be live and `funcs` must match `device`.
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
                    // SAFETY: Draining device work before destroying swapchain slots.
                    unsafe {
                        let _ = (funcs.device_wait_idle)(device);
                    }
                }
                for slot in slots.drain(..) {
                    // SAFETY: Device is now idle.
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
        // SAFETY: `cmd` is idle and owned by the virtual swapchain command pool.
        if unsafe { (self.funcs.reset_command_buffer)(cmd, 0) } != vk::VK_SUCCESS {
            return false;
        }
        // SAFETY: `export_fence` is signaled and belongs to `self.device`.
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
        // SAFETY: `cmd` was just reset and `begin_info` is properly initialized.
        unsafe { (self.funcs.begin_command_buffer)(cmd, &begin_info) == vk::VK_SUCCESS }
    }

    fn record_barrier(&mut self, rel: &PresentReleaseBarrier) {
        let cmd = self.prep.plan.cmd_entry;
        // SAFETY: `cmd` is in recording state and `rel.barrier` references a live swapchain image.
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
        // SAFETY: `cmd` is in recording state.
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
        // SAFETY: Caller holds the per-queue lock for `self.queue`; all referenced handles are valid.
        if unsafe { (self.funcs.queue_submit)(self.queue, 1, &submit_info, self.prep.export_fence) }
            != vk::VK_SUCCESS
        {
            return None;
        }

        // SAFETY: `self.prep.export_fence` was just submitted on `self.device`.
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
/// # Safety
/// Caller must hold the per-queue submit lock for `queue` and MUST NOT hold
/// `DeviceState::inner`; `device`, `queue`, `funcs`, and `prep` must be valid, and
/// `wait_semaphores` must remain valid for `wait_semaphore_count` entries when non-null.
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
#[path = "virtual_swapchain_tests.rs"]
mod tests;
