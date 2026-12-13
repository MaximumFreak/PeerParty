//! Zero-copy virtual DMA-BUF swapchains for PeerParty's native Linux Vulkan capture layer.
//!
//! Instead of creating a hidden WSI swapchain plus a second DMA-BUF capture ring and
//! executing a full-resolution `vkCmdCopyImage` on every `vkQueuePresentKHR`, a virtual
//! swapchain hands the game `SLOTS` DMA-BUF-backed `VkImage`s directly. On present, the
//! layer submits only a lightweight layout/queue-family release barrier (`PRESENT_SRC_KHR`
//! -> `GENERAL`, `queue_family` -> `VK_QUEUE_FAMILY_EXTERNAL`), exports the sync_file fd,
//! and sends `DmabufMsg::Frame` to the host compositor without ever calling the ICD's
//! `vkQueuePresentKHR`.

use std::ffi::{c_int, c_void};
use std::os::fd::RawFd;
use std::ptr;
use std::time::Duration;

use peerparty_protocol::dmabuf::{
    DRM_FORMAT_MOD_LINEAR, DmabufFrame, DmabufHostCaps, DmabufMsg, DmabufPlane, DmabufSurface,
    MAX_DIMENSION, MAX_PLANES, vk_color_space_to_dxgi, vk_format_raw_unorm, vk_format_to_dxgi,
};
use peerparty_protocol::env;
use peerparty_protocol::frame_ring::SLOTS;

use crate::capture::{
    CaptureFuncs, LocalModifierSupport, SlotSync, close_fds, find_memory_type, negotiate_modifiers,
    poll_sync_fd_signaled, should_upgrade_on_host_caps,
};
use crate::ipc::DmabufClient;
use crate::vk;

/// Base value for synthetic non-null `VkSwapchainKHR` handles owned by the layer.
pub(crate) const VIRTUAL_SWAPCHAIN_HANDLE_BASE: vk::VkSwapchainKHR = 0x5050_5653_0000_0001;

const ALLOWED_SWAPCHAIN_FLAGS: vk::VkFlags = vk::VK_SWAPCHAIN_CREATE_MUTABLE_FORMAT_BIT_KHR;

pub(crate) fn is_virtual_swapchain_enabled_val(val: Option<&str>) -> bool {
    match val.map(str::trim) {
        None | Some("") => true,
        Some(v) => !matches!(
            v.to_ascii_lowercase().as_str(),
            "0" | "false" | "off" | "no"
        ),
    }
}

/// Returns `true` unless `PEERPARTY_VK_VIRTUAL_SWAPCHAIN` is explicitly disabled (`0`/`off`/`false`).
pub(crate) fn is_virtual_swapchain_enabled() -> bool {
    let val = std::env::var(env::VK_VIRTUAL_SWAPCHAIN).ok();
    is_virtual_swapchain_enabled_val(val.as_deref())
}

/// Returns `true` when `info` describes a standard 2D swapchain that can be backed directly
/// by a `SLOTS`-image zero-copy DMA-BUF ring without losing required Vulkan semantics.
pub(crate) fn is_virtual_swapchain_eligible(info: &vk::VkSwapchainCreateInfoKHR) -> bool {
    if vk_format_to_dxgi(info.image_format).is_none()
        || vk_format_raw_unorm(info.image_format).is_none()
    {
        return false;
    }
    if !(1..=MAX_DIMENSION).contains(&info.image_extent.width)
        || !(1..=MAX_DIMENSION).contains(&info.image_extent.height)
    {
        return false;
    }
    if info.image_array_layers != 1
        || info.min_image_count > SLOTS as u32
        || info.image_usage == 0
        || (info.flags & !ALLOWED_SWAPCHAIN_FLAGS) != 0
    {
        return false;
    }
    match info.image_sharing_mode {
        vk::VK_SHARING_MODE_EXCLUSIVE => true,
        vk::VK_SHARING_MODE_CONCURRENT => {
            info.queue_family_index_count >= 2 && !info.p_queue_family_indices.is_null()
        }
        _ => false,
    }
}

unsafe fn extract_format_list(p_next: *const c_void) -> Vec<vk::VkFormat> {
    let mut cur = p_next.cast::<vk::VkBaseInStructure>();
    while !cur.is_null() {
        if unsafe { (*cur).s_type } == vk::VK_STRUCTURE_TYPE_IMAGE_FORMAT_LIST_CREATE_INFO {
            let list = cur.cast::<vk::VkImageFormatListCreateInfo>();
            let count = unsafe { (*list).view_format_count } as usize;
            let ptr = unsafe { (*list).p_view_formats };
            if count > 0 && !ptr.is_null() {
                let bounded = count.min(64);
                return (0..bounded).map(|i| unsafe { *ptr.add(i) }).collect();
            }
            return Vec::new();
        }
        cur = unsafe { (*cur).p_next };
    }
    Vec::new()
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
    pub image: vk::VkImage,
    pub cmd: vk::VkCommandBuffer,
    pub done_semaphore: vk::VkSemaphore,
    pub export_fence: vk::VkFence,
    pub queue_family: u32,
    pub image_usage: vk::VkFlags,
    pub is_concurrent: bool,
    pub has_external_fence_fd: bool,
}

struct VirtualSlot {
    image: vk::VkImage,
    memory: vk::VkDeviceMemory,
    cmd: vk::VkCommandBuffer,
    done_semaphore: vk::VkSemaphore,
    export_fence: vk::VkFence,
    sync: SlotSync,
    host_busy: bool,
    acquired: bool,
}

struct ImageSpec<'a> {
    width: u32,
    height: u32,
    vk_format: vk::VkFormat,
    usage: vk::VkFlags,
    flags: vk::VkFlags,
    sharing_mode: u32,
    queue_families: &'a [u32],
    view_formats: &'a [vk::VkFormat],
}

/// Zero-copy virtual DMA-BUF swapchain owned by `vk_layer`.
pub(crate) struct VirtualSwapchain {
    surface: vk::VkSurfaceKHR,
    generation: u32,
    capture_vk_format: u32,
    image_usage: vk::VkFlags,
    is_concurrent: bool,
    can_drm_mod: bool,
    negotiated_with_caps: bool,
    force_linear: bool,
    has_external_fence_fd: bool,
    suboptimal: bool,
    out_of_date: bool,
    cmd_pool: vk::VkCommandPool,
    cmd_pool_family: Option<u32>,
    present_queue: Option<vk::VkQueue>,
    slots: Vec<VirtualSlot>,
    next_acquire_idx: usize,
    seq: u32,
}

type VirtualSlotSet = (
    Vec<VirtualSlot>,
    Vec<RawFd>,
    u64,
    usize,
    [DmabufPlane; MAX_PLANES],
);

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
        let dxgi_format = vk_format_to_dxgi(orig.image_format)?;
        let capture_vk_format = vk_format_raw_unorm(orig.image_format)?;

        let mutable = (orig.flags & vk::VK_SWAPCHAIN_CREATE_MUTABLE_FORMAT_BIT_KHR) != 0;
        let image_flags = if mutable {
            vk::VK_IMAGE_CREATE_MUTABLE_FORMAT_BIT
        } else {
            0
        };
        let view_formats = if mutable {
            unsafe { extract_format_list(orig.p_next) }
        } else {
            Vec::new()
        };
        let queue_families: Vec<u32> = if orig.image_sharing_mode == vk::VK_SHARING_MODE_CONCURRENT
        {
            let count = (orig.queue_family_index_count as usize).min(16);
            (0..count)
                .map(|i| unsafe { *orig.p_queue_family_indices.add(i) })
                .collect()
        } else {
            Vec::new()
        };

        let spec = ImageSpec {
            width: orig.image_extent.width,
            height: orig.image_extent.height,
            vk_format: orig.image_format,
            usage: orig.image_usage,
            flags: image_flags,
            sharing_mode: orig.image_sharing_mode,
            queue_families: &queue_families,
            view_formats: &view_formats,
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
                Self::create_slot_set(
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
            Self::create_slot_set(
                device,
                funcs,
                mem_props,
                &spec,
                can_drm_mod,
                use_fence_fd,
                &[],
            )
        });

        let (slots, export_fds, surface_modifier, surface_plane_count, surface_planes) = built?;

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

        let mut vsc = Self {
            surface: orig.surface,
            generation,
            capture_vk_format,
            image_usage: orig.image_usage,
            is_concurrent: orig.image_sharing_mode == vk::VK_SHARING_MODE_CONCURRENT,
            can_drm_mod,
            negotiated_with_caps,
            force_linear,
            has_external_fence_fd: use_fence_fd,
            suboptimal: false,
            out_of_date: false,
            cmd_pool: 0,
            cmd_pool_family: None,
            present_queue: None,
            slots,
            next_acquire_idx: 0,
            seq: 0,
        };

        if send_res.is_err() {
            unsafe { vsc.destroy(device, funcs) };
            return None;
        }
        Some(vsc)
    }

    unsafe fn create_slot_set(
        device: vk::VkDevice,
        funcs: &CaptureFuncs,
        mem_props: &vk::VkPhysicalDeviceMemoryProperties,
        spec: &ImageSpec<'_>,
        can_drm_mod: bool,
        use_fence_fd: bool,
        negotiated: &[(u64, u32)],
    ) -> Option<VirtualSlotSet> {
        let mut slots = Vec::with_capacity(SLOTS);
        let mut export_fds = Vec::with_capacity(SLOTS);
        let mut surface_modifier = DRM_FORMAT_MOD_LINEAR;
        let mut surface_plane_count = 1usize;
        let mut surface_planes = [DmabufPlane::default(); MAX_PLANES];

        for _ in 0..SLOTS {
            let Some((slot, fd, drm_mod, plane_count, planes)) = (unsafe {
                Self::create_slot(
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
                    unsafe { Self::destroy_slot(device, funcs, s) };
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

    unsafe fn destroy_slot(device: vk::VkDevice, funcs: &CaptureFuncs, slot: VirtualSlot) {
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

    unsafe fn create_slot(
        device: vk::VkDevice,
        funcs: &CaptureFuncs,
        mem_props: &vk::VkPhysicalDeviceMemoryProperties,
        spec: &ImageSpec<'_>,
        can_drm_mod: bool,
        use_fence_fd: bool,
        negotiated: &[(u64, u32)],
    ) -> Option<(VirtualSlot, RawFd, u64, usize, [DmabufPlane; MAX_PLANES])> {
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
            let img_info = Self::image_create_info(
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
                return None;
            }
        }

        if image == 0 {
            let ext_img = vk::VkExternalMemoryImageCreateInfo {
                s_type: vk::VK_STRUCTURE_TYPE_EXTERNAL_MEMORY_IMAGE_CREATE_INFO,
                p_next: format_list_ptr,
                handle_types: vk::VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT,
            };
            let img_info = Self::image_create_info(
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

        let mut mem_reqs = vk::VkMemoryRequirements::default();
        unsafe { (funcs.get_image_memory_requirements)(device, image, &mut mem_reqs) };
        let Some(mem_type_index) = find_memory_type(mem_props, mem_reqs.memory_type_bits) else {
            unsafe { (funcs.destroy_image)(device, image, ptr::null()) };
            return None;
        };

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
            unsafe { (funcs.destroy_image)(device, image, ptr::null()) };
            return None;
        }

        if unsafe { (funcs.bind_image_memory)(device, image, memory, 0) } != vk::VK_SUCCESS {
            unsafe {
                (funcs.free_memory)(device, memory, ptr::null());
                (funcs.destroy_image)(device, image, ptr::null());
            }
            return None;
        }

        let mut drm_mod = DRM_FORMAT_MOD_LINEAR;
        let mut plane_count = 1usize;
        if used_drm_mod {
            let Some(get_mod) = funcs.get_image_drm_format_modifier_properties else {
                unsafe {
                    (funcs.free_memory)(device, memory, ptr::null());
                    (funcs.destroy_image)(device, image, ptr::null());
                }
                return None;
            };
            let mut props = vk::VkImageDrmFormatModifierPropertiesEXT {
                s_type: vk::VK_STRUCTURE_TYPE_IMAGE_DRM_FORMAT_MODIFIER_PROPERTIES_EXT,
                p_next: ptr::null_mut(),
                drm_format_modifier: DRM_FORMAT_MOD_LINEAR,
            };
            if unsafe { get_mod(device, image, &mut props) } != vk::VK_SUCCESS {
                unsafe {
                    (funcs.free_memory)(device, memory, ptr::null());
                    (funcs.destroy_image)(device, image, ptr::null());
                }
                return None;
            }
            drm_mod = props.drm_format_modifier;
            if !mod_candidates.is_empty() {
                let Some(&(_, pc)) = negotiated.iter().find(|&&(m, _)| m == drm_mod) else {
                    unsafe {
                        (funcs.free_memory)(device, memory, ptr::null());
                        (funcs.destroy_image)(device, image, ptr::null());
                    }
                    return None;
                };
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
            let offset = u32::try_from(layout.offset).ok();
            let stride = u32::try_from(layout.row_pitch).ok().filter(|&s| s > 0);
            let (Some(offset), Some(stride)) = (offset, stride) else {
                unsafe {
                    (funcs.free_memory)(device, memory, ptr::null());
                    (funcs.destroy_image)(device, image, ptr::null());
                }
                return None;
            };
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
            unsafe {
                (funcs.free_memory)(device, memory, ptr::null());
                (funcs.destroy_image)(device, image, ptr::null());
            }
            return None;
        }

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
            unsafe {
                libc::close(dmabuf_fd);
                (funcs.free_memory)(device, memory, ptr::null());
                (funcs.destroy_image)(device, image, ptr::null());
            }
            return None;
        }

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
            unsafe {
                libc::close(dmabuf_fd);
                (funcs.destroy_semaphore)(device, done_semaphore, ptr::null());
                (funcs.free_memory)(device, memory, ptr::null());
                (funcs.destroy_image)(device, image, ptr::null());
            }
            return None;
        }

        let slot = VirtualSlot {
            image,
            memory,
            cmd: ptr::null_mut(),
            done_semaphore,
            export_fence,
            sync: SlotSync::Ready,
            host_busy: false,
            acquired: false,
        };
        Some((slot, dmabuf_fd, drm_mod, plane_count, planes))
    }

    fn image_create_info(
        p_next: *const c_void,
        spec: &ImageSpec<'_>,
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

    pub(crate) fn surface(&self) -> vk::VkSurfaceKHR {
        self.surface
    }

    pub(crate) fn generation(&self) -> u32 {
        self.generation
    }

    pub(crate) fn force_linear(&self) -> bool {
        self.force_linear
    }

    pub(crate) fn is_suboptimal(&self) -> bool {
        self.suboptimal
    }

    pub(crate) fn present_queue(&self) -> Option<vk::VkQueue> {
        self.present_queue
    }

    pub(crate) fn retire(&mut self) {
        self.out_of_date = true;
    }

    pub(crate) fn on_release(&mut self, slot: u8) {
        if let Some(s) = self.slots.get_mut(usize::from(slot)) {
            s.host_busy = false;
        }
    }

    pub(crate) fn on_surface_reject(&mut self, force_linear: bool) {
        self.out_of_date = true;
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
        if self.out_of_date {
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
                self.suboptimal = true;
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
        if p_count.is_null() {
            return vk::VK_ERROR_INITIALIZATION_FAILED;
        }
        let total = self.slots.len();
        if p_images.is_null() {
            unsafe { *p_count = total as u32 };
            return vk::VK_SUCCESS;
        }
        let cap = unsafe { *p_count } as usize;
        let to_write = cap.min(total);
        for (i, slot) in self.slots.iter().enumerate().take(to_write) {
            unsafe { *p_images.add(i) = slot.image };
        }
        unsafe { *p_count = to_write as u32 };
        if to_write < total {
            vk::VK_INCOMPLETE
        } else {
            vk::VK_SUCCESS
        }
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

    fn is_slot_gpu_ready(
        &mut self,
        device: vk::VkDevice,
        funcs: &CaptureFuncs,
        idx: usize,
    ) -> bool {
        let slot = &mut self.slots[idx];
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

    /// Picks the next free slot (rotating round-robin from `next_acquire_idx`), marks it
    /// `acquired = true`, and returns its index.
    pub(crate) fn try_acquire_slot(
        &mut self,
        device: vk::VkDevice,
        funcs: &CaptureFuncs,
    ) -> Option<usize> {
        let num_slots = self.slots.len();
        if num_slots == 0 {
            return None;
        }
        let start = self.next_acquire_idx % num_slots;
        let idx = (0..num_slots)
            .map(|off| (start + off) % num_slots)
            .find(|&i| {
                !self.slots[i].acquired
                    && !self.slots[i].host_busy
                    && self.is_slot_gpu_ready(device, funcs, i)
            })?;
        self.slots[idx].acquired = true;
        self.next_acquire_idx = (idx + 1) % num_slots;
        Some(idx)
    }

    /// Collects active `SyncFd` handles from non-acquired slots so `vkAcquireNextImageKHR`
    /// can poll them alongside the IPC socket without busy-spinning.
    pub(crate) fn collect_wait_fds(&self) -> impl Iterator<Item = RawFd> + '_ {
        self.slots.iter().filter_map(|slot| {
            if !slot.acquired
                && !slot.host_busy
                && let SlotSync::SyncFd(fd) = slot.sync
                && fd >= 0
            {
                Some(fd)
            } else {
                None
            }
        })
    }

    unsafe fn ensure_cmd_pool(
        &mut self,
        device: vk::VkDevice,
        funcs: &CaptureFuncs,
        queue_family: u32,
    ) -> bool {
        if self.cmd_pool != 0 && self.cmd_pool_family == Some(queue_family) {
            return true;
        }
        if self.cmd_pool != 0 {
            unsafe {
                let _ = (funcs.device_wait_idle)(device);
                (funcs.destroy_command_pool)(device, self.cmd_pool, ptr::null());
            }
            self.cmd_pool = 0;
            self.cmd_pool_family = None;
            for slot in &mut self.slots {
                slot.cmd = ptr::null_mut();
            }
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
            return false;
        }
        let alloc_info = vk::VkCommandBufferAllocateInfo {
            s_type: vk::VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
            p_next: ptr::null(),
            command_pool: cmd_pool,
            level: vk::VK_COMMAND_BUFFER_LEVEL_PRIMARY,
            command_buffer_count: self.slots.len() as u32,
        };
        let mut cmds = vec![ptr::null_mut(); self.slots.len()];
        if unsafe { (funcs.allocate_command_buffers)(device, &alloc_info, cmds.as_mut_ptr()) }
            != vk::VK_SUCCESS
        {
            unsafe { (funcs.destroy_command_pool)(device, cmd_pool, ptr::null()) };
            return false;
        }
        for (slot, cmd) in self.slots.iter_mut().zip(cmds) {
            slot.cmd = cmd;
        }
        self.cmd_pool = cmd_pool;
        self.cmd_pool_family = Some(queue_family);
        true
    }

    /// Prepares a virtual slot for zero-copy presentation on `queue` (`queue_family`).
    pub(crate) unsafe fn prepare_present(
        &mut self,
        device: vk::VkDevice,
        funcs: &CaptureFuncs,
        slot_idx: usize,
        queue_family: u32,
        queue: vk::VkQueue,
    ) -> Option<PresentPrep> {
        if self.out_of_date || slot_idx >= self.slots.len() {
            return None;
        }
        self.present_queue = Some(queue);
        if !unsafe { self.ensure_cmd_pool(device, funcs, queue_family) } {
            return None;
        }
        let slot = &self.slots[slot_idx];
        Some(PresentPrep {
            image: slot.image,
            cmd: slot.cmd,
            done_semaphore: slot.done_semaphore,
            export_fence: slot.export_fence,
            queue_family,
            image_usage: self.image_usage,
            is_concurrent: self.is_concurrent,
            has_external_fence_fd: self.has_external_fence_fd,
        })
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
        slot.acquired = false;
        let Some((sync_fd, exported_sync_fd)) = submit_result else {
            return;
        };
        if let SlotSync::SyncFd(old_fd) = slot.sync {
            unsafe { libc::close(old_fd) };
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
            SlotSync::SyncFd(sync_fd)
        } else if exported_sync_fd {
            SlotSync::Ready
        } else {
            SlotSync::Fence
        };
        self.seq = self.seq.wrapping_add(1);
    }

    /// Releases `acquired` if a present failed before `finish_present` ran.
    pub(crate) fn cancel_acquired(&mut self, slot_idx: usize) {
        if let Some(slot) = self.slots.get_mut(slot_idx) {
            slot.acquired = false;
        }
    }

    /// Destroys all Vulkan resources owned by this virtual swapchain.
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
            self.cmd_pool_family = None;
        }
    }
}

/// Derives the narrowed `(src_stage_mask, src_access_mask)` for a virtual swapchain's
/// present release barrier and `vkQueueSubmit` wait stage mask from its `imageUsage`.
pub(crate) fn present_barrier_masks(image_usage: vk::VkFlags) -> (vk::VkFlags, vk::VkFlags) {
    let mut stage =
        vk::VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT | vk::VK_PIPELINE_STAGE_TRANSFER_BIT;
    let mut access = vk::VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT | vk::VK_ACCESS_TRANSFER_WRITE_BIT;
    if (image_usage & vk::VK_IMAGE_USAGE_STORAGE_BIT) != 0 {
        stage |= vk::VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT | vk::VK_PIPELINE_STAGE_ALL_GRAPHICS_BIT;
        access |= vk::VK_ACCESS_SHADER_WRITE_BIT;
    }
    (stage, access)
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
    if unsafe { (funcs.reset_command_buffer)(prep.cmd, 0) } != vk::VK_SUCCESS {
        return None;
    }
    if unsafe { (funcs.reset_fences)(device, 1, &prep.export_fence) } != vk::VK_SUCCESS {
        return None;
    }
    let begin_info = vk::VkCommandBufferBeginInfo {
        s_type: vk::VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO,
        p_next: ptr::null(),
        flags: vk::VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT,
        p_inheritance_info: ptr::null(),
    };
    if unsafe { (funcs.begin_command_buffer)(prep.cmd, &begin_info) } != vk::VK_SUCCESS {
        return None;
    }

    let color_range = vk::VkImageSubresourceRange {
        aspect_mask: vk::VK_IMAGE_ASPECT_COLOR_BIT,
        base_mip_level: 0,
        level_count: 1,
        base_array_layer: 0,
        layer_count: 1,
    };
    let (src_stage_mask, src_access_mask) = present_barrier_masks(prep.image_usage);
    let barrier = vk::VkImageMemoryBarrier {
        s_type: vk::VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER,
        p_next: ptr::null(),
        src_access_mask,
        dst_access_mask: 0,
        old_layout: vk::VK_IMAGE_LAYOUT_PRESENT_SRC_KHR,
        new_layout: vk::VK_IMAGE_LAYOUT_GENERAL,
        src_queue_family_index: if prep.is_concurrent {
            vk::VK_QUEUE_FAMILY_IGNORED
        } else {
            prep.queue_family
        },
        dst_queue_family_index: vk::VK_QUEUE_FAMILY_EXTERNAL,
        image: prep.image,
        subresource_range: color_range,
    };
    unsafe {
        (funcs.cmd_pipeline_barrier)(
            prep.cmd,
            src_stage_mask,
            vk::VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT,
            0,
            0,
            ptr::null(),
            0,
            ptr::null(),
            1,
            &barrier,
        );
    }

    if unsafe { (funcs.end_command_buffer)(prep.cmd) } != vk::VK_SUCCESS {
        return None;
    }

    let wait_count = if wait_semaphores.is_null() {
        0
    } else {
        wait_semaphore_count
    };
    let wait_stages_stack = [src_stage_mask; 8];
    let wait_stages_heap;
    let wait_stages_ptr = if wait_count == 0 {
        ptr::null()
    } else if (wait_count as usize) <= wait_stages_stack.len() {
        wait_stages_stack.as_ptr()
    } else {
        wait_stages_heap = vec![src_stage_mask; wait_count as usize];
        wait_stages_heap.as_ptr()
    };

    let submit_info = vk::VkSubmitInfo {
        s_type: vk::VK_STRUCTURE_TYPE_SUBMIT_INFO,
        p_next: ptr::null(),
        wait_semaphore_count: wait_count,
        p_wait_semaphores: if wait_count > 0 {
            wait_semaphores
        } else {
            ptr::null()
        },
        p_wait_dst_stage_mask: wait_stages_ptr,
        command_buffer_count: 1,
        p_command_buffers: &prep.cmd,
        signal_semaphore_count: u32::from(signal_done_sem),
        p_signal_semaphores: if signal_done_sem {
            &prep.done_semaphore
        } else {
            ptr::null()
        },
    };

    if unsafe { (funcs.queue_submit)(queue, 1, &submit_info, prep.export_fence) } != vk::VK_SUCCESS
    {
        return None;
    }

    let mut sync_fd: c_int = -1;
    let mut exported_sync_fd = false;
    if prep.has_external_fence_fd
        && let Some(get_fence_fd) = funcs.get_fence_fd
    {
        let fd_info = vk::VkFenceGetFdInfoKHR {
            s_type: vk::VK_STRUCTURE_TYPE_FENCE_GET_FD_INFO_KHR,
            p_next: ptr::null(),
            fence: prep.export_fence,
            handle_type: vk::VK_EXTERNAL_FENCE_HANDLE_TYPE_SYNC_FD_BIT,
        };
        if unsafe { get_fence_fd(device, &fd_info, &mut sync_fd) } == vk::VK_SUCCESS {
            exported_sync_fd = true;
        }
    }
    Some((sync_fd, exported_sync_fd))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::AsRawFd;
    use std::os::unix::net::UnixStream;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use peerparty_protocol::dmabuf::{
        DmabufFormatModifiers, DmabufHostCaps, DmabufRelease, DmabufSurfaceReject,
    };

    use crate::ipc::send_msg_with_fds;

    static COPY_CALLS: AtomicUsize = AtomicUsize::new(0);
    static BARRIER_CALLS: AtomicUsize = AtomicUsize::new(0);
    static SUBMIT_CALLS: AtomicUsize = AtomicUsize::new(0);
    static NEXT_HANDLE: AtomicUsize = AtomicUsize::new(100);

    unsafe extern "C" fn mock_create_image(
        _: vk::VkDevice,
        _: *const vk::VkImageCreateInfo,
        _: *const c_void,
        out: *mut vk::VkImage,
    ) -> vk::VkResult {
        unsafe { *out = NEXT_HANDLE.fetch_add(1, Ordering::Relaxed) as u64 };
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
        unsafe { *out = NEXT_HANDLE.fetch_add(1, Ordering::Relaxed) as u64 };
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
        unsafe { *out = NEXT_HANDLE.fetch_add(1, Ordering::Relaxed) as u64 };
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
                *out.add(i) = NEXT_HANDLE.fetch_add(1, Ordering::Relaxed) as vk::VkCommandBuffer;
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
        _: u32,
        _: *const vk::VkImageMemoryBarrier,
    ) {
        BARRIER_CALLS.fetch_add(1, Ordering::Relaxed);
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
        COPY_CALLS.fetch_add(1, Ordering::Relaxed);
    }
    unsafe extern "C" fn mock_queue_submit(
        _: vk::VkQueue,
        _: u32,
        _: *const vk::VkSubmitInfo,
        _: vk::VkFence,
    ) -> vk::VkResult {
        SUBMIT_CALLS.fetch_add(1, Ordering::Relaxed);
        vk::VK_SUCCESS
    }
    unsafe extern "C" fn mock_create_fence(
        _: vk::VkDevice,
        _: *const vk::VkFenceCreateInfo,
        _: *const c_void,
        out: *mut vk::VkFence,
    ) -> vk::VkResult {
        unsafe { *out = NEXT_HANDLE.fetch_add(1, Ordering::Relaxed) as u64 };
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
        unsafe { *out = NEXT_HANDLE.fetch_add(1, Ordering::Relaxed) as u64 };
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

        let copy_before = COPY_CALLS.load(Ordering::Relaxed);
        let barrier_before = BARRIER_CALLS.load(Ordering::Relaxed);
        let submit_before = SUBMIT_CALLS.load(Ordering::Relaxed);

        // Acquire and present all SLOTS slots: rotates 0 -> 1 -> 2, each marked host_busy.
        for expected_idx in 0..SLOTS {
            assert_eq!(vsc.drain_messages(None, &mut client), DrainOutcome::Ok);
            let idx = vsc.try_acquire_slot(dev, &funcs).expect("slot free");
            assert_eq!(idx, expected_idx);

            let prep = unsafe { vsc.prepare_present(dev, &funcs, idx, 0, queue) }.expect("prep");
            let submit_res = unsafe {
                record_and_submit_present(dev, queue, &funcs, &prep, ptr::null(), 0, false)
            };
            assert!(submit_res.is_some());
            vsc.finish_present(idx, submit_res, &mut client);
        }

        // Verify zero-copy present: NO vkCmdCopyImage, exactly SLOTS barriers & submits.
        assert_eq!(COPY_CALLS.load(Ordering::Relaxed), copy_before);
        assert_eq!(
            BARRIER_CALLS.load(Ordering::Relaxed) - barrier_before,
            SLOTS
        );
        assert_eq!(SUBMIT_CALLS.load(Ordering::Relaxed) - submit_before, SLOTS);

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
        use std::sync::atomic::AtomicU32;

        static LAST_SRC_QF: AtomicU32 = AtomicU32::new(0x1234_5678);
        unsafe extern "C" fn capture_barrier(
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
            if count > 0 && !barriers.is_null() {
                LAST_SRC_QF.store(
                    unsafe { (*barriers).src_queue_family_index },
                    Ordering::SeqCst,
                );
            }
        }

        let (client_stream, _host_stream) = UnixStream::pair().expect("pair");
        client_stream.set_nonblocking(true).expect("nonblocking");
        let mut client = DmabufClient::from_stream(client_stream);
        let mut funcs = mock_funcs();
        funcs.cmd_pipeline_barrier = capture_barrier;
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
        let prep = unsafe { vsc.prepare_present(dev, &funcs, idx, 2, queue) }.expect("prep");
        assert!(prep.is_concurrent);
        assert!(
            unsafe { record_and_submit_present(dev, queue, &funcs, &prep, ptr::null(), 0, false) }
                .is_some()
        );
        assert_eq!(
            LAST_SRC_QF.load(Ordering::SeqCst),
            vk::VK_QUEUE_FAMILY_IGNORED
        );

        unsafe { vsc.destroy(dev, &funcs) };
    }

    #[test]
    fn surface_reject_without_force_linear_marks_swapchain_out_of_date() {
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
    fn present_barrier_masks_narrows_by_image_usage() {
        let base_stage =
            vk::VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT | vk::VK_PIPELINE_STAGE_TRANSFER_BIT;
        let base_access =
            vk::VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT | vk::VK_ACCESS_TRANSFER_WRITE_BIT;
        let storage_stage = base_stage
            | vk::VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT
            | vk::VK_PIPELINE_STAGE_ALL_GRAPHICS_BIT;
        let storage_access = base_access | vk::VK_ACCESS_SHADER_WRITE_BIT;

        assert_eq!(
            present_barrier_masks(vk::VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT),
            (base_stage, base_access)
        );
        assert_eq!(
            present_barrier_masks(
                vk::VK_IMAGE_USAGE_TRANSFER_SRC_BIT
                    | vk::VK_IMAGE_USAGE_TRANSFER_DST_BIT
                    | vk::VK_IMAGE_USAGE_SAMPLED_BIT
            ),
            (base_stage, base_access)
        );
        assert_eq!(
            present_barrier_masks(vk::VK_IMAGE_USAGE_STORAGE_BIT),
            (storage_stage, storage_access)
        );
        assert_eq!(
            present_barrier_masks(
                vk::VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | vk::VK_IMAGE_USAGE_STORAGE_BIT
            ),
            (storage_stage, storage_access)
        );
        assert_eq!(storage_stage & vk::VK_PIPELINE_STAGE_ALL_COMMANDS_BIT, 0);
        assert_eq!(storage_access & vk::VK_ACCESS_MEMORY_WRITE_BIT, 0);
    }
}
