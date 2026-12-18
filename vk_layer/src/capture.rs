//! Per-swapchain Vulkan DMA-BUF capture state.
//!
//! Allocates `SLOTS` linear DMA-BUF-exportable `VkImage`s per swapchain, exports their
//! fds to the Linux host compositor via `DmabufMsg::Surface`, and on each
//! `vkQueuePresentKHR` records a GPU-only `vkCmdCopyImage` into the next free slot.

use std::ffi::{c_int, c_void};
use std::os::fd::RawFd;
use std::ptr;
use std::time::Duration;

use peerparty_protocol::frame_ring::SLOTS;
use peerparty_vk_proto::dmabuf::{
    DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR, DmabufFrame, DmabufHostCaps, DmabufMsg,
    DmabufPlane, DmabufSurface, MAX_DIMENSION, MAX_PLANES, vk_format_raw_unorm, vk_format_to_dxgi,
};
pub(crate) use peerparty_vk_proto::vk_swapchain::find_device_local_memory_type as find_memory_type;
use peerparty_vk_proto::vk_swapchain::{
    CaptureCopyBarriers, PresentWaitStages, full_image_copy_2d, pick_round_robin_slot,
};

use crate::ipc::DmabufClient;
use crate::vk;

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

pub(crate) unsafe fn destroy_exported_slot(
    device: vk::VkDevice,
    funcs: &CaptureFuncs,
    slot: ExportedSlotResources,
) {
    unsafe {
        (funcs.destroy_fence)(device, slot.export_fence, ptr::null());
        (funcs.destroy_semaphore)(device, slot.done_semaphore, ptr::null());
        (funcs.free_memory)(device, slot.memory, ptr::null());
        (funcs.destroy_image)(device, slot.image, ptr::null());
    }
}

fn build_dmabuf_image_create_info(
    p_next: *const c_void,
    spec: &DmabufImageSpec<'_>,
    tiling: u32,
) -> vk::VkImageCreateInfo {
    let (q_count, q_ptr) = if spec.sharing_mode == vk::VK_SHARING_MODE_CONCURRENT {
        (
            spec.queue_families.len() as u32,
            spec.queue_families.as_ptr(),
        )
    } else {
        (0, ptr::null())
    };
    vk::VkImageCreateInfo {
        s_type: vk::VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
        p_next,
        flags: spec.flags,
        image_type: vk::VK_IMAGE_TYPE_2D,
        format: spec.vk_format,
        extent: vk::VkExtent3D {
            width: spec.width,
            height: spec.height,
            depth: 1,
        },
        mip_levels: 1,
        array_layers: 1,
        samples: vk::VK_SAMPLE_COUNT_1_BIT,
        tiling,
        usage: spec.usage,
        sharing_mode: spec.sharing_mode,
        queue_family_index_count: q_count,
        p_queue_family_indices: q_ptr,
        initial_layout: vk::VK_IMAGE_LAYOUT_UNDEFINED,
    }
}

unsafe fn allocate_dmabuf_slot(
    device: vk::VkDevice,
    funcs: &CaptureFuncs,
    mem_props: &vk::VkPhysicalDeviceMemoryProperties,
    spec: &DmabufImageSpec<'_>,
    can_drm_mod: bool,
    use_fence_fd: bool,
    negotiated: &[(u64, u32)],
) -> Option<(
    ExportedSlotResources,
    RawFd,
    u64,
    usize,
    [DmabufPlane; MAX_PLANES],
)> {
    let linear_mod = DRM_FORMAT_MOD_LINEAR;
    let mod_candidates: Vec<u64> = negotiated.iter().map(|&(m, _)| m).collect();
    let mut image: vk::VkImage = 0;
    let mut used_drm_mod = false;

    let format_list_info =
        (!spec.view_formats.is_empty()).then_some(vk::VkImageFormatListCreateInfo {
            s_type: vk::VK_STRUCTURE_TYPE_IMAGE_FORMAT_LIST_CREATE_INFO,
            p_next: ptr::null(),
            view_format_count: spec.view_formats.len() as u32,
            p_view_formats: spec.view_formats.as_ptr(),
        });
    let format_list_ptr = format_list_info.as_ref().map_or(ptr::null(), |f| {
        (f as *const vk::VkImageFormatListCreateInfo).cast::<c_void>()
    });

    if can_drm_mod {
        let (mod_ptr, mod_count) = if !mod_candidates.is_empty() {
            (mod_candidates.as_ptr(), mod_candidates.len() as u32)
        } else {
            (&linear_mod as *const u64, 1u32)
        };
        let mod_list = vk::VkImageDrmFormatModifierListCreateInfoEXT {
            s_type: vk::VK_STRUCTURE_TYPE_IMAGE_DRM_FORMAT_MODIFIER_LIST_CREATE_INFO_EXT,
            p_next: format_list_ptr,
            drm_format_modifier_count: mod_count,
            p_drm_format_modifiers: mod_ptr,
        };
        let ext_img = vk::VkExternalMemoryImageCreateInfo {
            s_type: vk::VK_STRUCTURE_TYPE_EXTERNAL_MEMORY_IMAGE_CREATE_INFO,
            p_next: (&mod_list as *const vk::VkImageDrmFormatModifierListCreateInfoEXT)
                .cast::<c_void>(),
            handle_types: vk::VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT,
        };
        let img_info = build_dmabuf_image_create_info(
            (&ext_img as *const vk::VkExternalMemoryImageCreateInfo).cast::<c_void>(),
            spec,
            vk::VK_IMAGE_TILING_DRM_FORMAT_MODIFIER_EXT,
        );
        if unsafe { (funcs.create_image)(device, &img_info, ptr::null(), &mut image) }
            == vk::VK_SUCCESS
            && image != 0
        {
            used_drm_mod = true;
        } else if !mod_candidates.is_empty() {
            // Negotiated tiled modifier attempt failed: let caller fall back cleanly to linear.
            return None;
        }
    }

    if image == 0 {
        let ext_img = vk::VkExternalMemoryImageCreateInfo {
            s_type: vk::VK_STRUCTURE_TYPE_EXTERNAL_MEMORY_IMAGE_CREATE_INFO,
            p_next: format_list_ptr,
            handle_types: vk::VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT,
        };
        let img_info = build_dmabuf_image_create_info(
            (&ext_img as *const vk::VkExternalMemoryImageCreateInfo).cast::<c_void>(),
            spec,
            vk::VK_IMAGE_TILING_LINEAR,
        );
        if unsafe { (funcs.create_image)(device, &img_info, ptr::null(), &mut image) }
            != vk::VK_SUCCESS
            || image == 0
        {
            return None;
        }
    }

    struct SlotCleanup<'a> {
        device: vk::VkDevice,
        funcs: &'a CaptureFuncs,
        image: vk::VkImage,
        memory: vk::VkDeviceMemory,
        done_semaphore: vk::VkSemaphore,
        export_fence: vk::VkFence,
        dmabuf_fd: c_int,
    }
    impl Drop for SlotCleanup<'_> {
        fn drop(&mut self) {
            unsafe {
                if self.dmabuf_fd >= 0 {
                    libc::close(self.dmabuf_fd);
                }
                if self.export_fence != 0 {
                    (self.funcs.destroy_fence)(self.device, self.export_fence, ptr::null());
                }
                if self.done_semaphore != 0 {
                    (self.funcs.destroy_semaphore)(self.device, self.done_semaphore, ptr::null());
                }
                if self.image != 0 {
                    (self.funcs.destroy_image)(self.device, self.image, ptr::null());
                }
                if self.memory != 0 {
                    (self.funcs.free_memory)(self.device, self.memory, ptr::null());
                }
            }
        }
    }

    let mut cleanup = SlotCleanup {
        device,
        funcs,
        image,
        memory: 0,
        done_semaphore: 0,
        export_fence: 0,
        dmabuf_fd: -1,
    };

    let mut mem_reqs = vk::VkMemoryRequirements::default();
    unsafe { (funcs.get_image_memory_requirements)(device, image, &mut mem_reqs) };
    let mem_type_index = find_memory_type(mem_props, mem_reqs.memory_type_bits)?;

    let dedicated = vk::VkMemoryDedicatedAllocateInfo {
        s_type: vk::VK_STRUCTURE_TYPE_MEMORY_DEDICATED_ALLOCATE_INFO,
        p_next: ptr::null(),
        image,
        buffer: 0,
    };
    let export_alloc = vk::VkExportMemoryAllocateInfo {
        s_type: vk::VK_STRUCTURE_TYPE_EXPORT_MEMORY_ALLOCATE_INFO,
        p_next: (&dedicated as *const vk::VkMemoryDedicatedAllocateInfo).cast::<c_void>(),
        handle_types: vk::VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT,
    };
    let alloc_info = vk::VkMemoryAllocateInfo {
        s_type: vk::VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
        p_next: (&export_alloc as *const vk::VkExportMemoryAllocateInfo).cast::<c_void>(),
        allocation_size: mem_reqs.size,
        memory_type_index: mem_type_index,
    };

    let mut memory: vk::VkDeviceMemory = 0;
    if unsafe { (funcs.allocate_memory)(device, &alloc_info, ptr::null(), &mut memory) }
        != vk::VK_SUCCESS
        || memory == 0
    {
        return None;
    }
    cleanup.memory = memory;

    if unsafe { (funcs.bind_image_memory)(device, image, memory, 0) } != vk::VK_SUCCESS {
        return None;
    }

    let mut drm_mod = DRM_FORMAT_MOD_LINEAR;
    let mut plane_count = 1usize;
    if used_drm_mod {
        let get_mod = funcs.get_image_drm_format_modifier_properties?;
        let mut props = vk::VkImageDrmFormatModifierPropertiesEXT {
            s_type: vk::VK_STRUCTURE_TYPE_IMAGE_DRM_FORMAT_MODIFIER_PROPERTIES_EXT,
            p_next: ptr::null_mut(),
            drm_format_modifier: DRM_FORMAT_MOD_LINEAR,
        };
        if unsafe { get_mod(device, image, &mut props) } != vk::VK_SUCCESS {
            return None;
        }
        drm_mod = props.drm_format_modifier;
        if !mod_candidates.is_empty() {
            let &(_, pc) = negotiated.iter().find(|&&(m, _)| m == drm_mod)?;
            plane_count = (pc as usize).clamp(1, MAX_PLANES);
        }
    }

    let mut planes = [DmabufPlane::default(); MAX_PLANES];
    for (p, plane) in planes.iter_mut().enumerate().take(plane_count) {
        let aspect_mask = if used_drm_mod {
            vk::VK_IMAGE_ASPECT_MEMORY_PLANE_0_BIT_EXT << p
        } else {
            vk::VK_IMAGE_ASPECT_COLOR_BIT
        };
        let subres = vk::VkImageSubresource {
            aspect_mask,
            mip_level: 0,
            array_layer: 0,
        };
        let mut layout = vk::VkSubresourceLayout::default();
        unsafe { (funcs.get_image_subresource_layout)(device, image, &subres, &mut layout) };
        let offset = u32::try_from(layout.offset).ok()?;
        let stride = u32::try_from(layout.row_pitch).ok().filter(|&s| s > 0)?;
        *plane = DmabufPlane { offset, stride };
    }

    let fd_info = vk::VkMemoryGetFdInfoKHR {
        s_type: vk::VK_STRUCTURE_TYPE_MEMORY_GET_FD_INFO_KHR,
        p_next: ptr::null(),
        memory,
        handle_type: vk::VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT,
    };
    let mut dmabuf_fd: c_int = -1;
    if unsafe { (funcs.get_memory_fd)(device, &fd_info, &mut dmabuf_fd) } != vk::VK_SUCCESS
        || dmabuf_fd < 0
    {
        return None;
    }
    cleanup.dmabuf_fd = dmabuf_fd;

    let sem_info = vk::VkSemaphoreCreateInfo {
        s_type: vk::VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO,
        p_next: ptr::null(),
        flags: 0,
    };
    let mut done_semaphore: vk::VkSemaphore = 0;
    if unsafe { (funcs.create_semaphore)(device, &sem_info, ptr::null(), &mut done_semaphore) }
        != vk::VK_SUCCESS
        || done_semaphore == 0
    {
        return None;
    }
    cleanup.done_semaphore = done_semaphore;

    let export_fence_ext = vk::VkExportFenceCreateInfo {
        s_type: vk::VK_STRUCTURE_TYPE_EXPORT_FENCE_CREATE_INFO,
        p_next: ptr::null(),
        handle_types: vk::VK_EXTERNAL_FENCE_HANDLE_TYPE_SYNC_FD_BIT,
    };
    let fence_info = vk::VkFenceCreateInfo {
        s_type: vk::VK_STRUCTURE_TYPE_FENCE_CREATE_INFO,
        p_next: if use_fence_fd {
            (&export_fence_ext as *const vk::VkExportFenceCreateInfo).cast::<c_void>()
        } else {
            ptr::null()
        },
        flags: vk::VK_FENCE_CREATE_SIGNALED_BIT,
    };
    let mut export_fence: vk::VkFence = 0;
    if unsafe { (funcs.create_fence)(device, &fence_info, ptr::null(), &mut export_fence) }
        != vk::VK_SUCCESS
        || export_fence == 0
    {
        return None;
    }
    cleanup.export_fence = export_fence;

    std::mem::forget(cleanup);
    Some((
        ExportedSlotResources {
            image,
            memory,
            done_semaphore,
            export_fence,
        },
        dmabuf_fd,
        drm_mod,
        plane_count,
        planes,
    ))
}

/// Allocates `SLOTS` uniform DMA-BUF-exportable image slots (preferring `negotiated`
/// tiled/compressed modifiers and falling back to linear when `negotiated` is empty).
pub(crate) unsafe fn allocate_dmabuf_slot_set(
    device: vk::VkDevice,
    funcs: &CaptureFuncs,
    mem_props: &vk::VkPhysicalDeviceMemoryProperties,
    spec: &DmabufImageSpec<'_>,
    can_drm_mod: bool,
    use_fence_fd: bool,
    negotiated: &[(u64, u32)],
) -> Option<ExportedSlotSet> {
    let mut slots = Vec::with_capacity(SLOTS);
    let mut export_fds = Vec::with_capacity(SLOTS);
    let mut surface_modifier = DRM_FORMAT_MOD_LINEAR;
    let mut surface_plane_count = 1usize;
    let mut surface_planes = [DmabufPlane::default(); MAX_PLANES];

    for _ in 0..SLOTS {
        let Some((slot, fd, drm_mod, plane_count, planes)) = (unsafe {
            allocate_dmabuf_slot(
                device,
                funcs,
                mem_props,
                spec,
                can_drm_mod,
                use_fence_fd,
                negotiated,
            )
        }) else {
            close_fds(&export_fds);
            for s in slots {
                unsafe { destroy_exported_slot(device, funcs, s) };
            }
            return None;
        };
        if slots.is_empty() {
            surface_modifier = drm_mod;
            surface_plane_count = plane_count;
            surface_planes = planes;
        } else if drm_mod != surface_modifier
            || plane_count != surface_plane_count
            || planes != surface_planes
        {
            unsafe {
                libc::close(fd);
                destroy_exported_slot(device, funcs, slot);
            }
            close_fds(&export_fds);
            for s in slots {
                unsafe { destroy_exported_slot(device, funcs, s) };
            }
            return None;
        }
        slots.push(slot);
        export_fds.push(fd);
    }
    Some((
        slots,
        export_fds,
        surface_modifier,
        surface_plane_count,
        surface_planes,
    ))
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
        if fd >= 0 && !fds[..i].contains(&fd) {
            unsafe { libc::close(fd) };
        }
    }
}

/// Checks whether a Linux `sync_file` fd has signaled without blocking.
/// Returns `true` if signaled (or invalid/error so we don't stall permanently).
pub(crate) fn poll_sync_fd_signaled(fd: RawFd) -> bool {
    let mut pfd = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    let rc = unsafe { libc::poll(&mut pfd, 1, 0) };
    rc != 0
}

unsafe fn create_capture_cmd_pool(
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
    if unsafe { (funcs.allocate_command_buffers)(device, &alloc_info, cmds.as_mut_ptr()) }
        != vk::VK_SUCCESS
    {
        unsafe { (funcs.destroy_command_pool)(device, cmd_pool, ptr::null()) };
        return None;
    }
    Some((cmd_pool, cmds))
}

impl SwapchainCapture {
    /// Allocates `SLOTS` DMA-BUF-exportable images and announces them to the host
    /// compositor via `DmabufMsg::Surface`. Prefers mutually negotiated tiled/compressed
    /// DRM format modifiers on the same GPU and automatically falls back to
    /// `DRM_FORMAT_MOD_LINEAR` if unavailable or if allocation fails.
    /// Returns `None` on any unsupported format or Vulkan/IPC error (fail-open).
    pub(crate) unsafe fn new(
        device: vk::VkDevice,
        funcs: &CaptureFuncs,
        mem_props: &vk::VkPhysicalDeviceMemoryProperties,
        meta: &SwapchainMeta,
        queue_family: u32,
        generation: u32,
        has_drm_modifier: bool,
        has_external_fence_fd: bool,
        local_mods: Option<&LocalModifierSupport>,
        force_linear: bool,
        client: &mut DmabufClient,
    ) -> Option<Self> {
        let dxgi_format = vk_format_to_dxgi(meta.vk_format)?;
        let capture_vk_format = vk_format_raw_unorm(meta.vk_format)?;
        if generation == 0
            || !(1..=MAX_DIMENSION).contains(&meta.width)
            || !(1..=MAX_DIMENSION).contains(&meta.height)
        {
            return None;
        }

        let (cmd_pool, cmds) =
            unsafe { create_capture_cmd_pool(device, funcs, queue_family, SLOTS) }?;

        let use_fence_fd = has_external_fence_fd && funcs.get_fence_fd.is_some();
        let can_drm_mod =
            has_drm_modifier && funcs.get_image_drm_format_modifier_properties.is_some();
        if can_drm_mod && !force_linear {
            // One-time bounded wait so HostCaps sent in response to Hello arrives before
            // the first swapchain allocates its DMA-BUF ring.
            client.wait_for_host_caps(Duration::from_millis(10));
        }
        if client.is_dead() {
            unsafe { (funcs.destroy_command_pool)(device, cmd_pool, ptr::null()) };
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

        let Some((res_slots, export_fds, surface_modifier, surface_plane_count, surface_planes)) =
            built
        else {
            unsafe { (funcs.destroy_command_pool)(device, cmd_pool, ptr::null()) };
            return None;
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

        let send_res = client.send_msg(&DmabufMsg::Surface(surface), &export_fds);
        // Always close our exported DMA-BUF fds immediately after sendmsg.
        close_fds(&export_fds);

        let mut capture = Self {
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

        if send_res.is_err() {
            unsafe { capture.destroy(device, funcs) };
            return None;
        }
        Some(capture)
    }

    unsafe fn destroy_slot(device: vk::VkDevice, funcs: &CaptureFuncs, mut slot: CaptureSlot) {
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

    pub(crate) fn generation(&self) -> u32 {
        self.generation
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

    fn is_slot_ready(&mut self, device: vk::VkDevice, funcs: &CaptureFuncs, idx: usize) -> bool {
        let slot = &mut self.slots[idx];
        if slot.host_busy {
            return false;
        }
        slot.sync.poll_ready(device, funcs, slot.export_fence)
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

    /// Ensures `cmd_pool` and every slot's `VkCommandBuffer` belong to `queue_family`.
    ///
    /// On a queue-family switch, returns `Ok(Some(old_pool))` so the caller can drain GPU
    /// work and destroy the retired pool outside `DeviceState::inner` under
    /// `DeviceState::with_all_queues_locked`. Returns `Err(())` if pool or command-buffer
    /// allocation fails (leaving existing state intact).
    unsafe fn ensure_queue_family(
        &mut self,
        device: vk::VkDevice,
        funcs: &CaptureFuncs,
        queue_family: u32,
    ) -> Result<Option<vk::VkCommandPool>, ()> {
        self.ensure_queue_family_with(queue_family, |qf, count| unsafe {
            create_capture_cmd_pool(device, funcs, qf, count)
        })
    }

    /// Records and submits a GPU-only copy of `target.0` (`swapchain_image`) into the next
    /// free slot on `target.1` (`queue_family`).
    ///
    /// Caller must drain the shared device-level `DmabufClient` before calling so
    /// `on_release`/`on_surface_reject` and `client.host_caps()` are up to date without
    /// dropping messages belonging to sibling swapchains.
    ///
    /// Returns `(Some(done_semaphore), PresentAction::Keep, retired_pool)` when our
    /// submission consumed `present_info.p_wait_semaphores`, telling the caller to pass
    /// `done_semaphore` as `vkQueuePresentKHR`'s single wait semaphore. Returns
    /// `(None, RebuildLinear, None)` when the host rejected this generation's tiled
    /// modifier, `(None, UpgradeTiled, None)` when late `HostCaps` arrived with mutually
    /// supported tiled modifiers for an early linear ring, or `(None, Keep, retired_pool)`
    /// when the frame was skipped (original `present_info` passed through). Any returned
    /// `retired_pool` from a queue-family switch must be drained and destroyed outside
    /// `DeviceState::inner` under `DeviceState::with_all_queues_locked`.
    pub(crate) unsafe fn on_present(
        &mut self,
        device: vk::VkDevice,
        funcs: &CaptureFuncs,
        target: (vk::VkImage, u32),
        present_info: &vk::VkPresentInfoKHR,
        local_mods: Option<&LocalModifierSupport>,
        client: &mut DmabufClient,
        submit_queue: impl FnOnce(&vk::VkSubmitInfo, vk::VkFence) -> vk::VkResult,
    ) -> (
        Option<vk::VkSemaphore>,
        PresentAction,
        Option<vk::VkCommandPool>,
    ) {
        let (swapchain_image, queue_family) = target;
        if client.is_dead() {
            return (None, PresentAction::Keep, None);
        }
        if self.pending_linear_rebuild {
            self.pending_linear_rebuild = false;
            return (None, PresentAction::RebuildLinear, None);
        }
        if !self.negotiated_with_caps && client.host_caps().is_some() {
            // Mark caps observed once so cross-GPU or linear-only hosts never re-check.
            self.negotiated_with_caps = true;
            if should_upgrade_on_host_caps(
                false,
                self.can_drm_mod,
                false,
                local_mods,
                client.host_caps(),
                self.capture_vk_format,
            ) {
                return (None, PresentAction::UpgradeTiled, None);
            }
        }

        let Ok(retired_pool) = (unsafe { self.ensure_queue_family(device, funcs, queue_family) })
        else {
            return (None, PresentAction::Keep, None);
        };

        let Some(slot_idx) = pick_round_robin_slot(self.slots.len(), self.seq as usize, |idx| {
            self.is_slot_ready(device, funcs, idx)
        }) else {
            return (None, PresentAction::Keep, retired_pool);
        };
        let slot = &mut self.slots[slot_idx];

        if unsafe { (funcs.reset_command_buffer)(slot.cmd, 0) } != vk::VK_SUCCESS {
            return (None, PresentAction::Keep, retired_pool);
        }
        if unsafe { (funcs.reset_fences)(device, 1, &slot.export_fence) } != vk::VK_SUCCESS {
            return (None, PresentAction::Keep, retired_pool);
        }

        let begin_info = vk::VkCommandBufferBeginInfo {
            s_type: vk::VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO,
            p_next: ptr::null(),
            flags: vk::VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT,
            p_inheritance_info: ptr::null(),
        };
        if unsafe { (funcs.begin_command_buffer)(slot.cmd, &begin_info) } != vk::VK_SUCCESS {
            return (None, PresentAction::Keep, retired_pool);
        }

        let barriers =
            CaptureCopyBarriers::new(swapchain_image, slot.image, self.queue_family, false, true);
        let copy_region = full_image_copy_2d(self.width, self.height);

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
        let fds: &[RawFd] = if has_sync_fd {
            std::slice::from_ref(&sync_fd)
        } else {
            &[]
        };
        if client.send_msg(&frame_msg, fds).is_ok() {
            slot.host_busy = true;
        }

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
        (Some(slot.done_semaphore), PresentAction::Keep, retired_pool)
    }

    /// Destroys all Vulkan capture resources for this swapchain.
    pub(crate) unsafe fn destroy(&mut self, device: vk::VkDevice, funcs: &CaptureFuncs) {
        if !self.slots.is_empty() {
            unsafe {
                let _ = (funcs.device_wait_idle)(device);
            }
        }
        for slot in self.slots.drain(..) {
            unsafe { Self::destroy_slot(device, funcs, slot) };
        }
        if self.cmd_pool != 0 {
            unsafe { (funcs.destroy_command_pool)(device, self.cmd_pool, ptr::null()) };
            self.cmd_pool = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use peerparty_vk_proto::dmabuf::DmabufFormatModifiers;

    #[test]
    fn negotiate_modifiers_intersects_same_gpu_and_falls_back_on_mismatch() {
        let local = LocalModifierSupport {
            device_uuid: [0x11; 16],
            driver_uuid: [0x22; 16],
            formats: vec![(
                44,
                vec![
                    (DRM_FORMAT_MOD_LINEAR, 1),
                    (0x0200_0000_0000_0001, 1),
                    (0x0200_0000_0000_0002, 2),
                    (0x0200_0000_0000_0003, 1),
                ],
            )],
        };
        let host = DmabufHostCaps {
            device_uuid: [0x11; 16],
            driver_uuid: [0x22; 16],
            supports_modifiers: true,
            formats: vec![DmabufFormatModifiers {
                vk_format: 44,
                modifiers: vec![
                    0x0200_0000_0000_0002,
                    0x0200_0000_0000_0001,
                    DRM_FORMAT_MOD_LINEAR,
                ],
            }],
        };

        assert_eq!(
            negotiate_modifiers(Some(&local), Some(&host), 44, false),
            vec![(0x0200_0000_0000_0001, 1), (0x0200_0000_0000_0002, 2)]
        );
        assert!(negotiate_modifiers(Some(&local), Some(&host), 44, true).is_empty());
        assert!(negotiate_modifiers(Some(&local), Some(&host), 37, false).is_empty());

        let mut other_gpu = host.clone();
        other_gpu.device_uuid = [0x99; 16];
        assert!(negotiate_modifiers(Some(&local), Some(&other_gpu), 44, false).is_empty());

        let mut no_mod = host;
        no_mod.supports_modifiers = false;
        assert!(negotiate_modifiers(Some(&local), Some(&no_mod), 44, false).is_empty());
    }

    #[test]
    fn should_upgrade_on_late_host_caps_only_when_linear_before_caps_and_tiled_matches() {
        let local = LocalModifierSupport {
            device_uuid: [0x11; 16],
            driver_uuid: [0x22; 16],
            formats: vec![(
                44,
                vec![(DRM_FORMAT_MOD_LINEAR, 1), (0x0100_0000_0000_0004, 2)],
            )],
        };
        let host = DmabufHostCaps {
            device_uuid: [0x11; 16],
            driver_uuid: [0x22; 16],
            supports_modifiers: true,
            formats: vec![DmabufFormatModifiers {
                vk_format: 44,
                modifiers: vec![0x0100_0000_0000_0004, DRM_FORMAT_MOD_LINEAR],
            }],
        };

        // Early linear ring created before HostCaps arrived upgrades once matching caps arrive.
        assert!(should_upgrade_on_host_caps(
            false,
            true,
            false,
            Some(&local),
            Some(&host),
            44
        ));
        // Already negotiated with caps: never rebuild again.
        assert!(!should_upgrade_on_host_caps(
            true,
            true,
            false,
            Some(&local),
            Some(&host),
            44
        ));
        // No DRM modifier extension or forced linear after reject: never upgrade.
        assert!(!should_upgrade_on_host_caps(
            false,
            false,
            false,
            Some(&local),
            Some(&host),
            44
        ));
        assert!(!should_upgrade_on_host_caps(
            false,
            true,
            true,
            Some(&local),
            Some(&host),
            44
        ));
        // Caps not received yet or no mutually supported tiled modifier: stay linear.
        assert!(!should_upgrade_on_host_caps(
            false,
            true,
            false,
            Some(&local),
            None,
            44
        ));
        let mut other_gpu = host;
        other_gpu.device_uuid = [0x99; 16];
        assert!(!should_upgrade_on_host_caps(
            false,
            true,
            false,
            Some(&local),
            Some(&other_gpu),
            44
        ));
    }

    #[test]
    fn close_fds_deduplicates_identical_raw_fds() {
        let mut fds = [-1 as c_int; 2];
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        let r = fds[0];
        let w = fds[1];
        // Duplicate entries and negative placeholders must close each unique fd once.
        close_fds(&[r, r, -1, w, w]);
        assert_eq!(unsafe { libc::fcntl(r, libc::F_GETFD) }, -1);
        assert_eq!(unsafe { libc::fcntl(w, libc::F_GETFD) }, -1);
    }

    fn dummy_capture(queue_family: u32, cmd_pool: vk::VkCommandPool) -> SwapchainCapture {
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
        SwapchainCapture {
            generation: 1,
            width: 1280,
            height: 720,
            capture_vk_format: 44,
            queue_family,
            can_drm_mod: false,
            negotiated_with_caps: true,
            pending_linear_rebuild: false,
            has_external_fence_fd: false,
            cmd_pool,
            slots,
            seq: 0,
        }
    }

    #[test]
    fn ensure_queue_family_is_noop_when_family_matches() {
        let mut cap = dummy_capture(1, 0xAA);
        let mut called = false;
        let res = cap.ensure_queue_family_with(1, |_, _| {
            called = true;
            None
        });
        assert_eq!(res, Ok(None));
        assert!(!called);
        assert_eq!(cap.queue_family, 1);
        assert_eq!(cap.cmd_pool, 0xAA);
        assert_eq!(cap.slots[0].cmd, 0x1000 as vk::VkCommandBuffer);
    }

    #[test]
    fn ensure_queue_family_swaps_pool_and_cmds_and_retires_old_pool() {
        let mut cap = dummy_capture(0, 0xAA);
        let res = cap.ensure_queue_family_with(2, |qf, count| {
            assert_eq!(qf, 2);
            assert_eq!(count, SLOTS);
            let cmds = (0..count)
                .map(|i| (0x2000 + i) as vk::VkCommandBuffer)
                .collect();
            Some((0xBB, cmds))
        });
        assert_eq!(res, Ok(Some(0xAA)));
        assert_eq!(cap.queue_family, 2);
        assert_eq!(cap.cmd_pool, 0xBB);
        for (i, slot) in cap.slots.iter().enumerate() {
            assert_eq!(slot.cmd, (0x2000 + i) as vk::VkCommandBuffer);
        }
    }

    #[test]
    fn ensure_queue_family_preserves_existing_state_on_alloc_failure() {
        let mut cap = dummy_capture(0, 0xAA);
        let res = cap.ensure_queue_family_with(3, |qf, count| {
            assert_eq!(qf, 3);
            assert_eq!(count, SLOTS);
            None
        });
        assert_eq!(res, Err(()));
        assert_eq!(cap.queue_family, 0);
        assert_eq!(cap.cmd_pool, 0xAA);
        for (i, slot) in cap.slots.iter().enumerate() {
            assert_eq!(slot.cmd, (0x1000 + i) as vk::VkCommandBuffer);
        }
    }
}
