//! Per-swapchain Vulkan DMA-BUF capture state.
//!
//! Allocates `SLOTS` linear DMA-BUF-exportable `VkImage`s per swapchain, exports their
//! fds to the Linux host compositor via `DmabufMsg::Surface`, and on each
//! `vkQueuePresentKHR` records a GPU-only `vkCmdCopyImage` into the next free slot.

use std::ffi::c_int;
use std::os::fd::RawFd;
use std::ptr;

use peerparty_protocol::frame_ring::SLOTS;
use peerparty_vk_proto::dmabuf::{
    DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR, DmabufFrame, DmabufHostCaps, DmabufMsg,
    DmabufPlane, DmabufSurface, MAX_DIMENSION, MAX_PLANES, vk_format_raw_unorm, vk_format_to_dxgi,
};
pub(crate) use peerparty_vk_proto::vk_swapchain::find_device_local_memory_type as find_memory_type;
use peerparty_vk_proto::vk_swapchain::{
    CaptureCopyBarriers, PresentWaitStages, full_image_copy_2d,
};

use crate::vk;

#[path = "capture_alloc.rs"]
mod alloc;
pub(crate) use alloc::allocate_dmabuf_slots_with_fallback;

/// Producer-side physical device identity and exportable DRM format modifiers queried once
/// at `vkCreateDevice`.
#[derive(Clone)]
pub(crate) struct LocalModifierSupport {
    pub device_uuid: [u8; 16],
    pub driver_uuid: [u8; 16],
    /// Per raw Vulkan format: `(drm_format_modifier, plane_count)` pairs supporting
    /// `TRANSFER_DST | SAMPLED` and DMA-BUF export on this physical device.
    pub formats: Vec<(u32, Vec<(u64, u32)>)>,
}

/// Intersects producer and host DRM format modifiers for `raw_vk_format`, returning
/// mutually supported non-linear `(modifier, plane_count)` pairs only when both sides
/// share the same physical device and driver UUIDs. Returns empty when linear fallback
/// should be used.
pub(crate) fn negotiate_modifiers(
    local: Option<&LocalModifierSupport>,
    host: Option<&DmabufHostCaps>,
    raw_vk_format: u32,
    force_linear: bool,
) -> Vec<(u64, u32)> {
    if force_linear {
        return Vec::new();
    }
    let (Some(local), Some(host)) = (local, host) else {
        return Vec::new();
    };
    if !host.supports_modifiers
        || local.device_uuid == [0u8; 16]
        || local.device_uuid != host.device_uuid
        || local.driver_uuid != host.driver_uuid
    {
        return Vec::new();
    }
    let host_mods = host.modifiers_for(raw_vk_format);
    if host_mods.is_empty() {
        return Vec::new();
    }
    let Some((_, local_mods)) = local.formats.iter().find(|(f, _)| *f == raw_vk_format) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for &(m, planes) in local_mods {
        if m != DRM_FORMAT_MOD_LINEAR
            && m != DRM_FORMAT_MOD_INVALID
            && (1..=MAX_PLANES as u32).contains(&planes)
            && host_mods.contains(&m)
            && !out.iter().any(|&(existing, _)| existing == m)
        {
            out.push((m, planes));
        }
    }
    out
}

/// Action requested by `SwapchainCapture::on_present` after draining host replies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PresentAction {
    /// Keep the current capture ring.
    Keep,
    /// Host rejected this generation's tiled modifier; rebuild with `force_linear = true`.
    RebuildLinear,
    /// Late `HostCaps` arrived after an initial linear fallback; rebuild to negotiate tiled.
    UpgradeTiled,
}

/// Returns `true` when an early linear capture ring created before `HostCaps` arrived can
/// now be upgraded to a mutually supported tiled/compressed DRM modifier.
pub(crate) fn should_upgrade_on_host_caps(
    negotiated_with_caps: bool,
    can_drm_mod: bool,
    force_linear: bool,
    local: Option<&LocalModifierSupport>,
    host: Option<&DmabufHostCaps>,
    raw_vk_format: u32,
) -> bool {
    !negotiated_with_caps
        && can_drm_mod
        && !force_linear
        && !negotiate_modifiers(local, host, raw_vk_format, false).is_empty()
}

/// Resolved device-level Vulkan functions used by `SwapchainCapture`.
pub(crate) use peerparty_vk_proto::vk_dispatch::VkCaptureDeviceFns as CaptureFuncs;

/// Swapchain metadata recorded at `vkCreateSwapchainKHR`.
#[derive(Clone)]
pub(crate) struct SwapchainMeta {
    pub width: u32,
    pub height: u32,
    pub vk_format: vk::VkFormat,
    pub color_space: u32,
    pub images: Vec<vk::VkImage>,
}

/// Tracks how to poll non-blocking GPU completion for a capture slot.
pub(crate) enum SlotSync {
    /// Ready to record immediately (initial state or already-signaled sync fd).
    Ready,
    /// Poll `export_fence` via `vkGetFenceStatus`.
    Fence,
    /// Poll an exported `SYNC_FD` via `poll(POLLIN, 0)` because `vkGetFenceFdKHR`
    /// resets the source `VkFence` when transferring its payload.
    SyncFd(RawFd),
}

impl SlotSync {
    /// Closes any owned `sync_file` fd and transitions to `SlotSync::Ready`.
    pub(crate) fn close_if_fd(&mut self) {
        if let SlotSync::SyncFd(fd) = std::mem::replace(self, SlotSync::Ready)
            && fd >= 0
        {
            // SAFETY: `self` exclusively owns the `sync_file` fd.
            unsafe { libc::close(fd) };
        }
    }

    /// Non-blocking check for GPU completion of this slot's last submission.
    /// Transitions to `SlotSync::Ready` (closing any signaled sync fd) when complete.
    pub(crate) fn poll_ready(
        &mut self,
        device: vk::VkDevice,
        funcs: &CaptureFuncs,
        export_fence: vk::VkFence,
    ) -> bool {
        match *self {
            SlotSync::Ready => true,
            SlotSync::Fence => {
                // SAFETY: `export_fence` belongs to `device` and `funcs` matches `device`.
                if unsafe { (funcs.get_fence_status)(device, export_fence) } != vk::VK_SUCCESS {
                    return false;
                }
                *self = SlotSync::Ready;
                true
            }
            SlotSync::SyncFd(fd) => {
                if !poll_sync_fd_signaled(fd) {
                    return false;
                }
                // SAFETY: `self` exclusively owns `fd` and transitions to `Ready` immediately after.
                unsafe { libc::close(fd) };
                *self = SlotSync::Ready;
                true
            }
        }
    }
}

/// Exports a `SYNC_FD` from `export_fence` when `has_external_fence_fd` is enabled.
/// Returns `(sync_fd, exported_sync_fd)` where `exported_sync_fd && sync_fd < 0` means
/// the fence was already signaled at export time.
///
/// # Safety
/// `device` must be live, `funcs` must match `device`, and `export_fence` must be a valid
/// fence on `device` created with `SYNC_FD_BIT` export support when `has_external_fence_fd` is true.
pub(crate) unsafe fn export_fence_sync_fd(
    device: vk::VkDevice,
    funcs: &CaptureFuncs,
    export_fence: vk::VkFence,
    has_external_fence_fd: bool,
) -> (c_int, bool) {
    let mut sync_fd: c_int = -1;
    let mut exported_sync_fd = false;
    if has_external_fence_fd && let Some(get_fence_fd) = funcs.get_fence_fd {
        let fd_info = vk::VkFenceGetFdInfoKHR {
            s_type: vk::VK_STRUCTURE_TYPE_FENCE_GET_FD_INFO_KHR,
            p_next: ptr::null(),
            fence: export_fence,
            handle_type: vk::VK_EXTERNAL_FENCE_HANDLE_TYPE_SYNC_FD_BIT,
        };
        // SAFETY: Caller guarantees `device`, `get_fence_fd`, and `export_fence` are valid.
        if unsafe { get_fence_fd(device, &fd_info, &mut sync_fd) } == vk::VK_SUCCESS {
            exported_sync_fd = true;
        }
    }
    (sync_fd, exported_sync_fd)
}

/// Image creation parameters for allocating a `SLOTS`-image DMA-BUF-exportable ring
/// shared by `SwapchainCapture` (copy path) and `VirtualSwapchain` (zero-copy path).
pub(crate) struct DmabufImageSpec<'a> {
    pub width: u32,
    pub height: u32,
    pub vk_format: vk::VkFormat,
    pub usage: vk::VkFlags,
    pub flags: vk::VkFlags,
    pub sharing_mode: u32,
    pub queue_families: &'a [u32],
    pub view_formats: &'a [vk::VkFormat],
}

/// Per-slot Vulkan handles allocated for one DMA-BUF-exportable image slot.
pub(crate) struct ExportedSlotResources {
    pub image: vk::VkImage,
    pub memory: vk::VkDeviceMemory,
    pub done_semaphore: vk::VkSemaphore,
    pub export_fence: vk::VkFence,
}

/// Result of allocating `SLOTS` uniform DMA-BUF-exportable slots.
pub(crate) type ExportedSlotSet = (
    Vec<ExportedSlotResources>,
    Vec<RawFd>,
    u64,
    usize,
    [DmabufPlane; MAX_PLANES],
);

/// # Safety
/// All Vulkan handles in `slot` must belong to `device` and must no longer be in use by the GPU.
pub(crate) unsafe fn destroy_exported_slot(
    device: vk::VkDevice,
    funcs: &CaptureFuncs,
    slot: ExportedSlotResources,
) {
    // SAFETY: Caller guarantees all handles in `slot` are idle and owned by `device`.
    unsafe {
        (funcs.destroy_fence)(device, slot.export_fence, ptr::null());
        (funcs.destroy_semaphore)(device, slot.done_semaphore, ptr::null());
        (funcs.free_memory)(device, slot.memory, ptr::null());
        (funcs.destroy_image)(device, slot.image, ptr::null());
    }
}

struct CaptureSlot {
    image: vk::VkImage,
    memory: vk::VkDeviceMemory,
    cmd: vk::VkCommandBuffer,
    done_semaphore: vk::VkSemaphore,
    export_fence: vk::VkFence,
    sync: SlotSync,
    host_busy: bool,
}

/// Live DMA-BUF capture resources for one swapchain.
pub(crate) struct SwapchainCapture {
    generation: u32,
    width: u32,
    height: u32,
    capture_vk_format: u32,
    queue_family: u32,
    can_drm_mod: bool,
    negotiated_with_caps: bool,
    pending_linear_rebuild: bool,
    has_external_fence_fd: bool,
    cmd_pool: vk::VkCommandPool,
    slots: Vec<CaptureSlot>,
    seq: u32,
}

pub(crate) fn close_fds(fds: &[RawFd]) {
    for (i, &fd) in fds.iter().enumerate() {
        if fd >= 0 && fds.get(..i).is_none_or(|prev| !prev.contains(&fd)) {
            // SAFETY: Deduplicated ownership check prevents closing the same raw fd twice.
            unsafe { libc::close(fd) };
        }
    }
}

fn poll_retry_eintr(mut poll_once: impl FnMut() -> (libc::c_int, libc::c_int)) -> bool {
    loop {
        let (rc, errno) = poll_once();
        if rc == -1 && errno == libc::EINTR {
            continue;
        }
        return rc != 0;
    }
}

fn poll_sync_fds(pfds: &mut [libc::pollfd]) -> libc::c_int {
    let nfds = pfds.len() as libc::nfds_t;
    let mut last_rc = 0;
    let _ = poll_retry_eintr(|| {
        // SAFETY: `pfds` points to `nfds` initialized `pollfd` structs for the duration of the call.
        let rc = unsafe { libc::poll(pfds.as_mut_ptr(), nfds, 0) };
        last_rc = rc;
        let errno = if rc == -1 {
            std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
        } else {
            0
        };
        (rc, errno)
    });
    last_rc
}

/// Checks whether a Linux `sync_file` fd has signaled without blocking.
/// Returns `true` if signaled (or invalid/error so we don't stall permanently).
pub(crate) fn poll_sync_fd_signaled(fd: RawFd) -> bool {
    let mut pfd = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    poll_sync_fds(std::slice::from_mut(&mut pfd)) != 0
}

pub(crate) unsafe fn create_capture_cmd_pool(
    device: vk::VkDevice,
    funcs: &CaptureFuncs,
    queue_family: u32,
    slot_count: usize,
) -> Option<(vk::VkCommandPool, Vec<vk::VkCommandBuffer>)> {
    let pool_info = vk::VkCommandPoolCreateInfo {
        s_type: vk::VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
        p_next: ptr::null(),
        flags: vk::VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT,
        queue_family_index: queue_family,
    };
    let mut cmd_pool: vk::VkCommandPool = 0;
    // SAFETY: `device` is valid and `pool_info` is properly initialized.
    if unsafe { (funcs.create_command_pool)(device, &pool_info, ptr::null(), &mut cmd_pool) }
        != vk::VK_SUCCESS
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
    // SAFETY: `cmd_pool` is valid on `device` and `cmds` has capacity for `slot_count` buffers.
    if unsafe { (funcs.allocate_command_buffers)(device, &alloc_info, cmds.as_mut_ptr()) }
        != vk::VK_SUCCESS
    {
        // SAFETY: Command buffer allocation failed; destroying the newly created `cmd_pool`.
        unsafe { (funcs.destroy_command_pool)(device, cmd_pool, ptr::null()) };
        return None;
    }
    Some((cmd_pool, cmds))
}

/// Parameters for initializing a [`SwapchainCapture`].
pub(crate) struct CaptureInit<'a> {
    pub(crate) device: vk::VkDevice,
    pub(crate) funcs: &'a CaptureFuncs,
    pub(crate) mem_props: &'a vk::VkPhysicalDeviceMemoryProperties,
    pub(crate) meta: &'a SwapchainMeta,
    pub(crate) queue_family: u32,
    pub(crate) generation: u32,
    pub(crate) has_drm_modifier: bool,
    pub(crate) has_external_fence_fd: bool,
    pub(crate) local_mods: Option<&'a LocalModifierSupport>,
    pub(crate) force_linear: bool,
}

/// Parameters for capturing a real swapchain image during `vkQueuePresentKHR`.
pub(crate) struct PresentCaptureParams<'a> {
    pub(crate) device: vk::VkDevice,
    pub(crate) funcs: &'a CaptureFuncs,
    pub(crate) swapchain_image: vk::VkImage,
    pub(crate) queue_family: u32,
    pub(crate) present_info: &'a vk::VkPresentInfoKHR,
    pub(crate) local_mods: Option<&'a LocalModifierSupport>,
}

/// Classifies why [`SwapchainCapture::prepare`] failed to initialize capture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CaptureInitError {
    /// Permanent failure (unsupported format, invalid dimensions/generation, or dead IPC).
    Permanent,
    /// Potentially transient Vulkan or IPC failure that may succeed on a later present.
    Transient,
}

/// Newly allocated capture ring awaiting `DmabufMsg::Surface` IPC send.
///
/// The caller must always close `export_fds` via [`close_fds`] after sending (or on abort),
/// and must call [`SwapchainCapture::destroy`] on `capture` if IPC fails or the swapchain
/// was concurrently destroyed.
pub(crate) struct PreparedCapture {
    pub(crate) capture: SwapchainCapture,
    pub(crate) surface: DmabufSurface,
    pub(crate) export_fds: Vec<RawFd>,
}

/// Submitted capture frame awaiting `DmabufMsg::Frame` IPC send under `state.inner`.
pub(crate) struct CaptureFrameSubmit {
    pub(crate) done_semaphore: vk::VkSemaphore,
    pub(crate) slot_idx: usize,
    pub(crate) sync_fd: RawFd,
    pub(crate) has_sync_fd: bool,
    pub(crate) frame_msg: DmabufMsg,
}

impl SwapchainCapture {
    /// Allocates `SLOTS` DMA-BUF-exportable images without touching the IPC socket so callers
    /// can run Vulkan allocation outside `DeviceState::inner`. Prefers mutually negotiated
    /// tiled/compressed DRM format modifiers on the same GPU and automatically falls back to
    /// `DRM_FORMAT_MOD_LINEAR` if unavailable or if allocation fails.
    ///
    /// # Safety
    /// `init.device` must be live, `init.funcs` must match `init.device`, and
    /// `init.mem_props` must come from `init.device`'s physical device.
    pub(crate) unsafe fn prepare(
        init: CaptureInit<'_>,
        host_caps: Option<&DmabufHostCaps>,
    ) -> Result<PreparedCapture, CaptureInitError> {
        let CaptureInit {
            device,
            funcs,
            mem_props,
            meta,
            queue_family,
            generation,
            has_drm_modifier,
            has_external_fence_fd,
            local_mods,
            force_linear,
        } = init;
        let dxgi_format = vk_format_to_dxgi(meta.vk_format).ok_or(CaptureInitError::Permanent)?;
        let capture_vk_format =
            vk_format_raw_unorm(meta.vk_format).ok_or(CaptureInitError::Permanent)?;
        if generation == 0
            || !(1..=MAX_DIMENSION).contains(&meta.width)
            || !(1..=MAX_DIMENSION).contains(&meta.height)
        {
            return Err(CaptureInitError::Permanent);
        }

        // SAFETY: Caller guarantees `device` and `funcs` are valid.
        let (cmd_pool, cmds) =
            unsafe { create_capture_cmd_pool(device, funcs, queue_family, SLOTS) }
                .ok_or(CaptureInitError::Transient)?;

        let use_fence_fd = has_external_fence_fd && funcs.get_fence_fd.is_some();
        let can_drm_mod =
            has_drm_modifier && funcs.get_image_drm_format_modifier_properties.is_some();
        let negotiated_with_caps = force_linear || !can_drm_mod || host_caps.is_some();
        let negotiated = if can_drm_mod {
            negotiate_modifiers(local_mods, host_caps, capture_vk_format, force_linear)
        } else {
            Vec::new()
        };

        let spec = DmabufImageSpec {
            width: meta.width,
            height: meta.height,
            vk_format: capture_vk_format,
            usage: vk::VK_IMAGE_USAGE_TRANSFER_DST_BIT | vk::VK_IMAGE_USAGE_SAMPLED_BIT,
            flags: 0,
            sharing_mode: vk::VK_SHARING_MODE_EXCLUSIVE,
            queue_families: &[],
            view_formats: &[],
        };

        // Try negotiated tiled/compressed modifiers first; fall back to linear seamlessly.
        // SAFETY: Caller guarantees `device`, `funcs`, and `mem_props` are valid.
        let built = unsafe {
            allocate_dmabuf_slots_with_fallback(
                device,
                funcs,
                mem_props,
                &spec,
                can_drm_mod,
                use_fence_fd,
                &negotiated,
            )
        };

        let Some((res_slots, export_fds, surface_modifier, surface_plane_count, surface_planes)) =
            built
        else {
            // SAFETY: Slot allocation failed; destroying owned `cmd_pool`.
            unsafe { (funcs.destroy_command_pool)(device, cmd_pool, ptr::null()) };
            return Err(CaptureInitError::Transient);
        };
        let slots: Vec<CaptureSlot> = res_slots
            .into_iter()
            .zip(cmds)
            .map(|(res, cmd)| CaptureSlot {
                image: res.image,
                memory: res.memory,
                cmd,
                done_semaphore: res.done_semaphore,
                export_fence: res.export_fence,
                sync: SlotSync::Ready,
                host_busy: false,
            })
            .collect();

        let surface = DmabufSurface {
            generation,
            width: meta.width,
            height: meta.height,
            vk_format: capture_vk_format,
            dxgi_format,
            color_space: meta.color_space,
            drm_modifier: surface_modifier,
            plane_count: surface_plane_count as u8,
            slot_count: SLOTS as u8,
            planes: surface_planes,
            y_flip: false,
        };

        let capture = Self {
            generation,
            width: meta.width,
            height: meta.height,
            capture_vk_format,
            queue_family,
            can_drm_mod,
            negotiated_with_caps,
            pending_linear_rebuild: false,
            has_external_fence_fd: use_fence_fd,
            cmd_pool,
            slots,
            seq: 0,
        };

        Ok(PreparedCapture {
            capture,
            surface,
            export_fds,
        })
    }

    unsafe fn destroy_slot(device: vk::VkDevice, funcs: &CaptureFuncs, mut slot: CaptureSlot) {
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

    pub(crate) fn generation(&self) -> u32 {
        self.generation
    }

    pub(crate) fn negotiated_with_caps(&self) -> bool {
        self.negotiated_with_caps
    }

    pub(crate) fn mark_slot_host_busy(&mut self, slot_idx: usize) {
        if let Some(slot) = self.slots.get_mut(slot_idx) {
            slot.host_busy = true;
        }
    }

    #[cfg(test)]
    pub(crate) fn is_slot_host_busy(&self, slot_idx: usize) -> bool {
        self.slots.get(slot_idx).is_some_and(|s| s.host_busy)
    }

    #[cfg(test)]
    pub(crate) fn dummy_for_test(generation: u32) -> Self {
        let slots = (0..SLOTS)
            .map(|i| CaptureSlot {
                image: (i + 1) as vk::VkImage,
                memory: (i + 10) as vk::VkDeviceMemory,
                cmd: (0x1000 + i) as vk::VkCommandBuffer,
                done_semaphore: (i + 20) as vk::VkSemaphore,
                export_fence: (i + 30) as vk::VkFence,
                sync: SlotSync::Ready,
                host_busy: false,
            })
            .collect();
        Self {
            generation,
            width: 64,
            height: 64,
            capture_vk_format: 44,
            queue_family: 0,
            can_drm_mod: false,
            negotiated_with_caps: true,
            pending_linear_rebuild: false,
            has_external_fence_fd: false,
            cmd_pool: 0,
            slots,
            seq: 0,
        }
    }

    pub(crate) fn on_release(&mut self, slot: u8) {
        if let Some(slot) = self.slots.get_mut(usize::from(slot)) {
            slot.host_busy = false;
        }
    }

    pub(crate) fn on_surface_reject(&mut self, force_linear: bool) {
        if force_linear {
            self.pending_linear_rebuild = true;
        }
    }

    fn pick_ready_slot(&mut self, device: vk::VkDevice, funcs: &CaptureFuncs) -> Option<usize> {
        let len = self.slots.len();
        if len == 0 {
            return None;
        }
        let start = (self.seq as usize) % len;
        if let Some(slot) = self.slots.get_mut(start)
            && !slot.host_busy
            && slot.sync.poll_ready(device, funcs, slot.export_fence)
        {
            return Some(start);
        }
        let mut pfds = [libc::pollfd {
            fd: -1,
            events: libc::POLLIN,
            revents: 0,
        }; SLOTS];
        let mut pending_idxs = [0usize; SLOTS];
        let mut pending_len = 0usize;
        for offset in 1..len {
            let idx = (start + offset) % len;
            let Some(slot) = self.slots.get_mut(idx) else {
                continue;
            };
            if slot.host_busy {
                continue;
            }
            match slot.sync {
                SlotSync::Ready => return Some(idx),
                SlotSync::Fence => {
                    if slot.sync.poll_ready(device, funcs, slot.export_fence) {
                        return Some(idx);
                    }
                }
                SlotSync::SyncFd(fd) => {
                    if let (Some(pfd_slot), Some(idx_slot)) =
                        (pfds.get_mut(pending_len), pending_idxs.get_mut(pending_len))
                    {
                        pfd_slot.fd = fd;
                        pfd_slot.events = libc::POLLIN;
                        pfd_slot.revents = 0;
                        *idx_slot = idx;
                        pending_len += 1;
                    } else if slot.sync.poll_ready(device, funcs, slot.export_fence) {
                        return Some(idx);
                    }
                }
            }
        }
        if pending_len == 0 {
            return None;
        }
        let active_pfds = pfds.get_mut(..pending_len)?;
        let rc = poll_sync_fds(active_pfds);
        if rc == 0 {
            return None;
        }
        for (pfd, &idx) in active_pfds.iter().zip(pending_idxs.iter()) {
            if rc < 0 || pfd.revents != 0 {
                if let Some(slot) = self.slots.get_mut(idx) {
                    slot.sync.close_if_fd();
                }
                return Some(idx);
            }
        }
        None
    }

    fn ensure_queue_family_with(
        &mut self,
        queue_family: u32,
        create_pool: impl FnOnce(u32, usize) -> Option<(vk::VkCommandPool, Vec<vk::VkCommandBuffer>)>,
    ) -> Result<Option<vk::VkCommandPool>, ()> {
        if self.queue_family == queue_family {
            return Ok(None);
        }
        let Some((new_pool, new_cmds)) = create_pool(queue_family, self.slots.len()) else {
            return Err(());
        };
        debug_assert_eq!(new_cmds.len(), self.slots.len());
        let retired = (self.cmd_pool != 0).then_some(self.cmd_pool);
        self.cmd_pool = new_pool;
        self.queue_family = queue_family;
        for (slot, cmd) in self.slots.iter_mut().zip(new_cmds) {
            slot.cmd = cmd;
        }
        Ok(retired)
    }

    /// Records and submits a GPU-only copy of `params.swapchain_image` into the next
    /// free slot on `params.queue_family` without touching the IPC socket or holding
    /// `DeviceState::inner`.
    ///
    /// Returns a [`CaptureFrameSubmit`] when a frame was submitted so the caller can
    /// briefly re-lock `DeviceState::inner`, send `frame_msg`, and call
    /// [`Self::mark_slot_host_busy`] on success.
    ///
    /// # Safety
    /// `params.device` must be live, `params.funcs` must match `params.device`,
    /// `params.swapchain_image` must be a valid swapchain image on `params.device`, and
    /// `params.present_info.p_wait_semaphores` must remain valid if `wait_semaphore_count > 0`.
    pub(crate) unsafe fn capture_frame(
        &mut self,
        params: PresentCaptureParams<'_>,
        host_caps: Option<&DmabufHostCaps>,
        submit_queue: impl FnOnce(&vk::VkSubmitInfo, vk::VkFence) -> vk::VkResult,
    ) -> (
        Option<CaptureFrameSubmit>,
        PresentAction,
        Option<vk::VkCommandPool>,
    ) {
        let PresentCaptureParams {
            device,
            funcs,
            swapchain_image,
            queue_family,
            present_info,
            local_mods,
        } = params;
        if self.pending_linear_rebuild {
            self.pending_linear_rebuild = false;
            return (None, PresentAction::RebuildLinear, None);
        }
        if !self.negotiated_with_caps && host_caps.is_some() {
            // Mark caps observed once so cross-GPU or linear-only hosts never re-check.
            self.negotiated_with_caps = true;
            if should_upgrade_on_host_caps(
                false,
                self.can_drm_mod,
                false,
                local_mods,
                host_caps,
                self.capture_vk_format,
            ) {
                return (None, PresentAction::UpgradeTiled, None);
            }
        }

        // Ensures `cmd_pool` and slot command buffers belong to `queue_family`; any retired
        // pool is returned to the caller to destroy outside `DeviceState::inner`.
        // SAFETY: Caller guarantees `device` and `funcs` are valid.
        let Ok(retired_pool) = self.ensure_queue_family_with(queue_family, |qf, count| unsafe {
            create_capture_cmd_pool(device, funcs, qf, count)
        }) else {
            return (None, PresentAction::Keep, None);
        };

        let Some(slot_idx) = self.pick_ready_slot(device, funcs) else {
            return (None, PresentAction::Keep, retired_pool);
        };
        let Some(slot) = self.slots.get_mut(slot_idx) else {
            return (None, PresentAction::Keep, retired_pool);
        };

        // SAFETY: `slot` is ready (not in flight) and `cmd` belongs to `self.cmd_pool`.
        if unsafe { (funcs.reset_command_buffer)(slot.cmd, 0) } != vk::VK_SUCCESS {
            return (None, PresentAction::Keep, retired_pool);
        }
        // SAFETY: `slot.export_fence` is signaled and belongs to `device`.
        if unsafe { (funcs.reset_fences)(device, 1, &slot.export_fence) } != vk::VK_SUCCESS {
            return (None, PresentAction::Keep, retired_pool);
        }

        let begin_info = vk::VkCommandBufferBeginInfo {
            s_type: vk::VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO,
            p_next: ptr::null(),
            flags: vk::VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT,
            p_inheritance_info: ptr::null(),
        };
        // SAFETY: `slot.cmd` was just reset and `begin_info` is properly initialized.
        if unsafe { (funcs.begin_command_buffer)(slot.cmd, &begin_info) } != vk::VK_SUCCESS {
            return (None, PresentAction::Keep, retired_pool);
        }

        let barriers =
            CaptureCopyBarriers::new(swapchain_image, slot.image, self.queue_family, false, true);
        let copy_region = full_image_copy_2d(self.width, self.height);

        // SAFETY: `slot.cmd` is in recording state and both images belong to `device`.
        unsafe {
            (funcs.cmd_pipeline_barrier)(
                slot.cmd,
                vk::VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT,
                vk::VK_PIPELINE_STAGE_TRANSFER_BIT,
                0,
                0,
                ptr::null(),
                0,
                ptr::null(),
                barriers.before.len() as u32,
                barriers.before.as_ptr(),
            );
            (funcs.cmd_copy_image)(
                slot.cmd,
                swapchain_image,
                vk::VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
                slot.image,
                vk::VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
                1,
                &copy_region,
            );
            (funcs.cmd_pipeline_barrier)(
                slot.cmd,
                vk::VK_PIPELINE_STAGE_TRANSFER_BIT,
                vk::VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT,
                0,
                0,
                ptr::null(),
                0,
                ptr::null(),
                barriers.after.len() as u32,
                barriers.after.as_ptr(),
            );
        }

        // SAFETY: `slot.cmd` is in recording state.
        if unsafe { (funcs.end_command_buffer)(slot.cmd) } != vk::VK_SUCCESS {
            return (None, PresentAction::Keep, retired_pool);
        }

        let wait_stages = PresentWaitStages::new(
            present_info.wait_semaphore_count,
            !present_info.p_wait_semaphores.is_null(),
            vk::VK_PIPELINE_STAGE_TRANSFER_BIT,
        );
        let wait_count = wait_stages.count();

        let submit_info = vk::VkSubmitInfo {
            s_type: vk::VK_STRUCTURE_TYPE_SUBMIT_INFO,
            p_next: ptr::null(),
            wait_semaphore_count: wait_count,
            p_wait_semaphores: if wait_count > 0 {
                present_info.p_wait_semaphores
            } else {
                ptr::null()
            },
            p_wait_dst_stage_mask: wait_stages.as_ptr(),
            command_buffer_count: 1,
            p_command_buffers: &slot.cmd,
            signal_semaphore_count: 1,
            p_signal_semaphores: &slot.done_semaphore,
        };

        if submit_queue(&submit_info, slot.export_fence) != vk::VK_SUCCESS {
            return (None, PresentAction::Keep, retired_pool);
        }

        // SAFETY: `slot.export_fence` was just submitted on `device`.
        let (sync_fd, exported_sync_fd) = unsafe {
            export_fence_sync_fd(device, funcs, slot.export_fence, self.has_external_fence_fd)
        };

        let has_sync_fd = exported_sync_fd && sync_fd >= 0;
        let frame_msg = DmabufMsg::Frame(DmabufFrame {
            generation: self.generation,
            slot: slot_idx as u8,
            has_sync_fd,
            seq: self.seq,
        });

        slot.sync = if has_sync_fd {
            // Keep our local sync_fd to poll GPU completion non-blockingly before reusing
            // this slot (closed on next reuse or destroy).
            SlotSync::SyncFd(sync_fd)
        } else if exported_sync_fd {
            // vkGetFenceFdKHR returned -1, meaning the fence was already signaled.
            SlotSync::Ready
        } else {
            SlotSync::Fence
        };

        self.seq = self.seq.wrapping_add(1);
        (
            Some(CaptureFrameSubmit {
                done_semaphore: slot.done_semaphore,
                slot_idx,
                sync_fd,
                has_sync_fd,
                frame_msg,
            }),
            PresentAction::Keep,
            retired_pool,
        )
    }

    /// Destroys all Vulkan capture resources for this swapchain.
    ///
    /// # Safety
    /// `device` must be live and `funcs` must match `device`.
    pub(crate) unsafe fn destroy(&mut self, device: vk::VkDevice, funcs: &CaptureFuncs) {
        if !self.slots.is_empty() {
            // SAFETY: Draining device work before destroying owned capture slots and command pool.
            unsafe {
                let _ = (funcs.device_wait_idle)(device);
            }
        }
        for slot in self.slots.drain(..) {
            // SAFETY: Device was waited idle above.
            unsafe { Self::destroy_slot(device, funcs, slot) };
        }
        if self.cmd_pool != 0 {
            // SAFETY: Device was waited idle above and `self.cmd_pool` belongs to `device`.
            unsafe { (funcs.destroy_command_pool)(device, self.cmd_pool, ptr::null()) };
            self.cmd_pool = 0;
        }
    }
}

#[cfg(test)]
#[path = "capture_tests.rs"]
mod tests;
