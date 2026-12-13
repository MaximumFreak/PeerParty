//! Per-swapchain Vulkan DMA-BUF capture state.
//!
//! Allocates `SLOTS` linear DMA-BUF-exportable `VkImage`s per swapchain, exports their
//! fds to the Linux host compositor via `DmabufMsg::Surface`, and on each
//! `vkQueuePresentKHR` records a GPU-only `vkCmdCopyImage` into the next free slot.

use std::ffi::{c_int, c_void};
use std::os::fd::RawFd;
use std::ptr;
use std::time::Duration;

use peerparty_protocol::dmabuf::{
    DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR, DmabufFrame, DmabufHostCaps, DmabufMsg,
    DmabufPlane, DmabufSurface, MAX_DIMENSION, MAX_PLANES, vk_format_raw_unorm, vk_format_to_dxgi,
};
use peerparty_protocol::frame_ring::SLOTS;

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
#[derive(Clone, Copy)]
pub(crate) struct CaptureFuncs {
    pub create_image: vk::PfnVkCreateImage,
    pub destroy_image: vk::PfnVkDestroyImage,
    pub get_image_memory_requirements: vk::PfnVkGetImageMemoryRequirements,
    pub get_image_subresource_layout: vk::PfnVkGetImageSubresourceLayout,
    pub get_image_drm_format_modifier_properties:
        Option<vk::PfnVkGetImageDrmFormatModifierPropertiesEXT>,
    pub allocate_memory: vk::PfnVkAllocateMemory,
    pub free_memory: vk::PfnVkFreeMemory,
    pub bind_image_memory: vk::PfnVkBindImageMemory,
    pub get_memory_fd: vk::PfnVkGetMemoryFdKHR,
    pub create_command_pool: vk::PfnVkCreateCommandPool,
    pub destroy_command_pool: vk::PfnVkDestroyCommandPool,
    pub allocate_command_buffers: vk::PfnVkAllocateCommandBuffers,
    pub reset_command_buffer: vk::PfnVkResetCommandBuffer,
    pub begin_command_buffer: vk::PfnVkBeginCommandBuffer,
    pub end_command_buffer: vk::PfnVkEndCommandBuffer,
    pub cmd_pipeline_barrier: vk::PfnVkCmdPipelineBarrier,
    pub cmd_copy_image: vk::PfnVkCmdCopyImage,
    pub queue_submit: vk::PfnVkQueueSubmit,
    pub create_fence: vk::PfnVkCreateFence,
    pub destroy_fence: vk::PfnVkDestroyFence,
    pub reset_fences: vk::PfnVkResetFences,
    pub get_fence_status: vk::PfnVkGetFenceStatus,
    pub get_fence_fd: Option<vk::PfnVkGetFenceFdKHR>,
    pub create_semaphore: vk::PfnVkCreateSemaphore,
    pub destroy_semaphore: vk::PfnVkDestroySemaphore,
    pub device_wait_idle: vk::PfnVkDeviceWaitIdle,
}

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
    has_external_fence_fd: bool,
    cmd_pool: vk::VkCommandPool,
    slots: Vec<CaptureSlot>,
    seq: u32,
}

pub(crate) fn close_fds(fds: &[RawFd]) {
    for &fd in fds {
        if fd >= 0 {
            unsafe { libc::close(fd) };
        }
    }
}

pub(crate) fn find_memory_type(
    mem_props: &vk::VkPhysicalDeviceMemoryProperties,
    type_bits: u32,
) -> Option<u32> {
    let count = (mem_props.memory_type_count as usize).min(vk::VK_MAX_MEMORY_TYPES);
    // Prefer device-local memory first, then fall back to any compatible type.
    for required in [vk::VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT, 0] {
        for i in 0..count {
            if (type_bits & (1u32 << i)) != 0
                && (mem_props.memory_types[i].property_flags & required) == required
            {
                return Some(i as u32);
            }
        }
    }
    None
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

impl SwapchainCapture {
    /// Allocates `SLOTS` DMA-BUF-exportable images and announces them to the host
    /// compositor via `DmabufMsg::Surface`. Prefers mutually negotiated tiled/compressed
    /// DRM format modifiers on the same GPU and automatically falls back to
    /// `DRM_FORMAT_MOD_LINEAR` if unavailable or if allocation fails.
    /// Returns `None` on any unsupported format or Vulkan/IPC error (fail-open).
    #[allow(clippy::too_many_arguments)]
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
            command_buffer_count: SLOTS as u32,
        };
        let mut cmds = [ptr::null_mut(); SLOTS];
        if unsafe { (funcs.allocate_command_buffers)(device, &alloc_info, cmds.as_mut_ptr()) }
            != vk::VK_SUCCESS
        {
            unsafe { (funcs.destroy_command_pool)(device, cmd_pool, ptr::null()) };
            return None;
        }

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

        // Try negotiated tiled/compressed modifiers first; fall back to linear seamlessly.
        let built = if !negotiated.is_empty() {
            unsafe {
                Self::create_slot_set(
                    device,
                    funcs,
                    mem_props,
                    meta.width,
                    meta.height,
                    capture_vk_format,
                    &cmds,
                    can_drm_mod,
                    use_fence_fd,
                    &negotiated,
                )
            }
        } else {
            None
        }
        .or_else(|| unsafe {
            Self::create_slot_set(
                device,
                funcs,
                mem_props,
                meta.width,
                meta.height,
                capture_vk_format,
                &cmds,
                can_drm_mod,
                use_fence_fd,
                &[],
            )
        });

        let Some((slots, export_fds, surface_modifier, surface_plane_count, surface_planes)) =
            built
        else {
            unsafe { (funcs.destroy_command_pool)(device, cmd_pool, ptr::null()) };
            return None;
        };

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

    #[allow(clippy::too_many_arguments)]
    unsafe fn create_slot_set(
        device: vk::VkDevice,
        funcs: &CaptureFuncs,
        mem_props: &vk::VkPhysicalDeviceMemoryProperties,
        width: u32,
        height: u32,
        vk_format: vk::VkFormat,
        cmds: &[vk::VkCommandBuffer; SLOTS],
        can_drm_mod: bool,
        use_fence_fd: bool,
        negotiated: &[(u64, u32)],
    ) -> Option<(
        Vec<CaptureSlot>,
        Vec<RawFd>,
        u64,
        usize,
        [DmabufPlane; MAX_PLANES],
    )> {
        let mut slots = Vec::with_capacity(SLOTS);
        let mut export_fds = Vec::with_capacity(SLOTS);
        let mut surface_modifier = DRM_FORMAT_MOD_LINEAR;
        let mut surface_plane_count = 1usize;
        let mut surface_planes = [DmabufPlane::default(); MAX_PLANES];

        for &cmd in cmds {
            let Some((slot, fd, drm_mod, plane_count, planes)) = (unsafe {
                Self::create_slot(
                    device,
                    funcs,
                    mem_props,
                    width,
                    height,
                    vk_format,
                    cmd,
                    can_drm_mod,
                    use_fence_fd,
                    negotiated,
                )
            }) else {
                close_fds(&export_fds);
                for slot in slots {
                    unsafe { Self::destroy_slot(device, funcs, slot) };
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
                    Self::destroy_slot(device, funcs, slot);
                }
                close_fds(&export_fds);
                for s in slots {
                    unsafe { Self::destroy_slot(device, funcs, s) };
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

    unsafe fn destroy_slot(device: vk::VkDevice, funcs: &CaptureFuncs, slot: CaptureSlot) {
        if let SlotSync::SyncFd(fd) = slot.sync {
            unsafe { libc::close(fd) };
        }
        unsafe {
            (funcs.destroy_fence)(device, slot.export_fence, ptr::null());
            (funcs.destroy_semaphore)(device, slot.done_semaphore, ptr::null());
            (funcs.free_memory)(device, slot.memory, ptr::null());
            (funcs.destroy_image)(device, slot.image, ptr::null());
        }
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn create_slot(
        device: vk::VkDevice,
        funcs: &CaptureFuncs,
        mem_props: &vk::VkPhysicalDeviceMemoryProperties,
        width: u32,
        height: u32,
        vk_format: vk::VkFormat,
        cmd: vk::VkCommandBuffer,
        can_drm_mod: bool,
        use_fence_fd: bool,
        negotiated: &[(u64, u32)],
    ) -> Option<(CaptureSlot, RawFd, u64, usize, [DmabufPlane; MAX_PLANES])> {
        let linear_mod = DRM_FORMAT_MOD_LINEAR;
        let mod_candidates: Vec<u64> = negotiated.iter().map(|&(m, _)| m).collect();
        let mut image: vk::VkImage = 0;
        let mut used_drm_mod = false;

        if can_drm_mod {
            let (mod_ptr, mod_count) = if !mod_candidates.is_empty() {
                (mod_candidates.as_ptr(), mod_candidates.len() as u32)
            } else {
                (&linear_mod as *const u64, 1u32)
            };
            let mod_list = vk::VkImageDrmFormatModifierListCreateInfoEXT {
                s_type: vk::VK_STRUCTURE_TYPE_IMAGE_DRM_FORMAT_MODIFIER_LIST_CREATE_INFO_EXT,
                p_next: ptr::null(),
                drm_format_modifier_count: mod_count,
                p_drm_format_modifiers: mod_ptr,
            };
            let ext_img = vk::VkExternalMemoryImageCreateInfo {
                s_type: vk::VK_STRUCTURE_TYPE_EXTERNAL_MEMORY_IMAGE_CREATE_INFO,
                p_next: (&mod_list as *const vk::VkImageDrmFormatModifierListCreateInfoEXT)
                    .cast::<c_void>(),
                handle_types: vk::VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT,
            };
            let img_info = Self::image_create_info(
                (&ext_img as *const vk::VkExternalMemoryImageCreateInfo).cast::<c_void>(),
                width,
                height,
                vk_format,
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
                p_next: ptr::null(),
                handle_types: vk::VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT,
            };
            let img_info = Self::image_create_info(
                (&ext_img as *const vk::VkExternalMemoryImageCreateInfo).cast::<c_void>(),
                width,
                height,
                vk_format,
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
                        (self.funcs.destroy_semaphore)(
                            self.device,
                            self.done_semaphore,
                            ptr::null(),
                        );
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
        for p in 0..plane_count {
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
            planes[p] = DmabufPlane { offset, stride };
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
        let slot = CaptureSlot {
            image,
            memory,
            cmd,
            done_semaphore,
            export_fence,
            sync: SlotSync::Ready,
            host_busy: false,
        };
        Some((slot, dmabuf_fd, drm_mod, plane_count, planes))
    }

    fn image_create_info(
        p_next: *const c_void,
        width: u32,
        height: u32,
        vk_format: vk::VkFormat,
        tiling: u32,
    ) -> vk::VkImageCreateInfo {
        vk::VkImageCreateInfo {
            s_type: vk::VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
            p_next,
            flags: 0,
            image_type: vk::VK_IMAGE_TYPE_2D,
            format: vk_format,
            extent: vk::VkExtent3D {
                width,
                height,
                depth: 1,
            },
            mip_levels: 1,
            array_layers: 1,
            samples: vk::VK_SAMPLE_COUNT_1_BIT,
            tiling,
            usage: vk::VK_IMAGE_USAGE_TRANSFER_DST_BIT | vk::VK_IMAGE_USAGE_SAMPLED_BIT,
            sharing_mode: vk::VK_SHARING_MODE_EXCLUSIVE,
            queue_family_index_count: 0,
            p_queue_family_indices: ptr::null(),
            initial_layout: vk::VK_IMAGE_LAYOUT_UNDEFINED,
        }
    }

    fn is_slot_ready(&mut self, device: vk::VkDevice, funcs: &CaptureFuncs, idx: usize) -> bool {
        let slot = &mut self.slots[idx];
        if slot.host_busy {
            return false;
        }
        match slot.sync {
            SlotSync::Ready => true,
            SlotSync::Fence => {
                if unsafe { (funcs.get_fence_status)(device, slot.export_fence) } != vk::VK_SUCCESS
                {
                    return false;
                }
                slot.sync = SlotSync::Ready;
                true
            }
            SlotSync::SyncFd(fd) => {
                if !poll_sync_fd_signaled(fd) {
                    return false;
                }
                unsafe { libc::close(fd) };
                slot.sync = SlotSync::Ready;
                true
            }
        }
    }

    /// Records and submits a GPU-only copy of `swapchain_image` into the next free slot.
    ///
    /// Returns `(Some(done_semaphore), PresentAction::Keep)` when our submission consumed
    /// `present_info.p_wait_semaphores`, telling the caller to pass `done_semaphore` as
    /// `vkQueuePresentKHR`'s single wait semaphore. Returns `(None, RebuildLinear)` when the
    /// host rejected this generation's tiled modifier, `(None, UpgradeTiled)` when late
    /// `HostCaps` arrived with mutually supported tiled modifiers for an early linear ring,
    /// or `(None, Keep)` when the frame was skipped (original `present_info` passed through).
    #[allow(clippy::too_many_arguments)]
    pub(crate) unsafe fn on_present(
        &mut self,
        device: vk::VkDevice,
        funcs: &CaptureFuncs,
        swapchain_image: vk::VkImage,
        present_info: &vk::VkPresentInfoKHR,
        local_mods: Option<&LocalModifierSupport>,
        client: &mut DmabufClient,
        submit_queue: impl FnOnce(&vk::VkSubmitInfo, vk::VkFence) -> vk::VkResult,
    ) -> (Option<vk::VkSemaphore>, PresentAction) {
        // Drain any Release / HostCaps / SurfaceReject replies without blocking.
        let mut rejected_linear = false;
        let gen_id = self.generation;
        if client
            .try_recv_messages(
                |rel| {
                    if rel.generation == gen_id
                        && let Some(slot) = self.slots.get_mut(usize::from(rel.slot))
                    {
                        slot.host_busy = false;
                    }
                },
                |rej| {
                    if rej.generation == gen_id && rej.force_linear {
                        rejected_linear = true;
                    }
                },
            )
            .is_err()
        {
            return (None, PresentAction::Keep);
        }
        if rejected_linear {
            return (None, PresentAction::RebuildLinear);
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
                return (None, PresentAction::UpgradeTiled);
            }
        }

        let num_slots = self.slots.len();
        let start = (self.seq as usize) % num_slots;
        let Some(slot_idx) = (0..num_slots)
            .map(|off| (start + off) % num_slots)
            .find(|&idx| self.is_slot_ready(device, funcs, idx))
        else {
            return (None, PresentAction::Keep);
        };
        let slot = &mut self.slots[slot_idx];

        if unsafe { (funcs.reset_command_buffer)(slot.cmd, 0) } != vk::VK_SUCCESS {
            return (None, PresentAction::Keep);
        }
        if unsafe { (funcs.reset_fences)(device, 1, &slot.export_fence) } != vk::VK_SUCCESS {
            return (None, PresentAction::Keep);
        }

        let begin_info = vk::VkCommandBufferBeginInfo {
            s_type: vk::VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO,
            p_next: ptr::null(),
            flags: vk::VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT,
            p_inheritance_info: ptr::null(),
        };
        if unsafe { (funcs.begin_command_buffer)(slot.cmd, &begin_info) } != vk::VK_SUCCESS {
            return (None, PresentAction::Keep);
        }

        let color_range = vk::VkImageSubresourceRange {
            aspect_mask: vk::VK_IMAGE_ASPECT_COLOR_BIT,
            base_mip_level: 0,
            level_count: 1,
            base_array_layer: 0,
            layer_count: 1,
        };

        let pre_barriers = [
            vk::VkImageMemoryBarrier {
                s_type: vk::VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER,
                p_next: ptr::null(),
                src_access_mask: vk::VK_ACCESS_MEMORY_READ_BIT,
                dst_access_mask: vk::VK_ACCESS_TRANSFER_READ_BIT,
                old_layout: vk::VK_IMAGE_LAYOUT_PRESENT_SRC_KHR,
                new_layout: vk::VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
                src_queue_family_index: vk::VK_QUEUE_FAMILY_IGNORED,
                dst_queue_family_index: vk::VK_QUEUE_FAMILY_IGNORED,
                image: swapchain_image,
                subresource_range: color_range,
            },
            vk::VkImageMemoryBarrier {
                s_type: vk::VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER,
                p_next: ptr::null(),
                src_access_mask: 0,
                dst_access_mask: vk::VK_ACCESS_TRANSFER_WRITE_BIT,
                old_layout: vk::VK_IMAGE_LAYOUT_UNDEFINED,
                new_layout: vk::VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
                src_queue_family_index: vk::VK_QUEUE_FAMILY_IGNORED,
                dst_queue_family_index: vk::VK_QUEUE_FAMILY_IGNORED,
                image: slot.image,
                subresource_range: color_range,
            },
        ];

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
                pre_barriers.len() as u32,
                pre_barriers.as_ptr(),
            );
        }

        let color_layers = vk::VkImageSubresourceLayers {
            aspect_mask: vk::VK_IMAGE_ASPECT_COLOR_BIT,
            mip_level: 0,
            base_array_layer: 0,
            layer_count: 1,
        };
        let copy_region = vk::VkImageCopy {
            src_subresource: color_layers,
            src_offset: vk::VkOffset3D::default(),
            dst_subresource: color_layers,
            dst_offset: vk::VkOffset3D::default(),
            extent: vk::VkExtent3D {
                width: self.width,
                height: self.height,
                depth: 1,
            },
        };
        unsafe {
            (funcs.cmd_copy_image)(
                slot.cmd,
                swapchain_image,
                vk::VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
                slot.image,
                vk::VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
                1,
                &copy_region,
            );
        }

        let post_barriers = [
            vk::VkImageMemoryBarrier {
                s_type: vk::VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER,
                p_next: ptr::null(),
                src_access_mask: vk::VK_ACCESS_TRANSFER_WRITE_BIT,
                dst_access_mask: 0,
                old_layout: vk::VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
                new_layout: vk::VK_IMAGE_LAYOUT_GENERAL,
                src_queue_family_index: self.queue_family,
                dst_queue_family_index: vk::VK_QUEUE_FAMILY_EXTERNAL,
                image: slot.image,
                subresource_range: color_range,
            },
            vk::VkImageMemoryBarrier {
                s_type: vk::VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER,
                p_next: ptr::null(),
                src_access_mask: vk::VK_ACCESS_TRANSFER_READ_BIT,
                dst_access_mask: vk::VK_ACCESS_MEMORY_READ_BIT,
                old_layout: vk::VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
                new_layout: vk::VK_IMAGE_LAYOUT_PRESENT_SRC_KHR,
                src_queue_family_index: vk::VK_QUEUE_FAMILY_IGNORED,
                dst_queue_family_index: vk::VK_QUEUE_FAMILY_IGNORED,
                image: swapchain_image,
                subresource_range: color_range,
            },
        ];

        unsafe {
            (funcs.cmd_pipeline_barrier)(
                slot.cmd,
                vk::VK_PIPELINE_STAGE_TRANSFER_BIT,
                vk::VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT,
                0,
                0,
                ptr::null(),
                0,
                ptr::null(),
                post_barriers.len() as u32,
                post_barriers.as_ptr(),
            );
        }

        if unsafe { (funcs.end_command_buffer)(slot.cmd) } != vk::VK_SUCCESS {
            return (None, PresentAction::Keep);
        }

        let wait_count = if present_info.p_wait_semaphores.is_null() {
            0
        } else {
            present_info.wait_semaphore_count
        };
        let wait_stages_stack = [vk::VK_PIPELINE_STAGE_TRANSFER_BIT; 8];
        let wait_stages_heap;
        let wait_stages_ptr = if wait_count == 0 {
            ptr::null()
        } else if (wait_count as usize) <= wait_stages_stack.len() {
            wait_stages_stack.as_ptr()
        } else {
            wait_stages_heap = vec![vk::VK_PIPELINE_STAGE_TRANSFER_BIT; wait_count as usize];
            wait_stages_heap.as_ptr()
        };

        let submit_info = vk::VkSubmitInfo {
            s_type: vk::VK_STRUCTURE_TYPE_SUBMIT_INFO,
            p_next: ptr::null(),
            wait_semaphore_count: wait_count,
            p_wait_semaphores: if wait_count > 0 {
                present_info.p_wait_semaphores
            } else {
                ptr::null()
            },
            p_wait_dst_stage_mask: wait_stages_ptr,
            command_buffer_count: 1,
            p_command_buffers: &slot.cmd,
            signal_semaphore_count: 1,
            p_signal_semaphores: &slot.done_semaphore,
        };

        if submit_queue(&submit_info, slot.export_fence) != vk::VK_SUCCESS {
            return (None, PresentAction::Keep);
        }

        let mut sync_fd: c_int = -1;
        let mut exported_sync_fd = false;
        if self.has_external_fence_fd
            && let Some(get_fence_fd) = funcs.get_fence_fd
        {
            let fd_info = vk::VkFenceGetFdInfoKHR {
                s_type: vk::VK_STRUCTURE_TYPE_FENCE_GET_FD_INFO_KHR,
                p_next: ptr::null(),
                fence: slot.export_fence,
                handle_type: vk::VK_EXTERNAL_FENCE_HANDLE_TYPE_SYNC_FD_BIT,
            };
            if unsafe { get_fence_fd(device, &fd_info, &mut sync_fd) } == vk::VK_SUCCESS {
                exported_sync_fd = true;
            }
        }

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
        (Some(slot.done_semaphore), PresentAction::Keep)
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
    use peerparty_protocol::dmabuf::DmabufFormatModifiers;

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
}
