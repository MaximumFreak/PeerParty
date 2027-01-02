//! Linux zero-copy Vulkan DMA-BUF import, sync-fd wait semaphores, and slot tracking.

use std::ffi::c_void;
use std::os::fd::{AsRawFd, IntoRawFd, OwnedFd};
use std::ptr;

use peerparty_vk_proto::dmabuf::{
    DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR, DmabufFormatModifiers, DmabufHostCaps,
    MAX_MODIFIERS_PER_FORMAT, MAX_PLANES, RAW_VK_FORMATS,
};
use peerparty_vk_proto::vk_ffi::{
    VK_EXTERNAL_MEMORY_FEATURE_IMPORTABLE_BIT, VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT,
    VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_SYNC_FD_BIT, VK_FORMAT_FEATURE_SAMPLED_IMAGE_BIT,
    VK_FORMAT_FEATURE_SAMPLED_IMAGE_FILTER_LINEAR_BIT, VK_IMAGE_TILING_DRM_FORMAT_MODIFIER_EXT,
    VK_IMAGE_TILING_LINEAR, VK_IMAGE_TYPE_2D, VK_IMAGE_USAGE_SAMPLED_BIT,
    VK_PIPELINE_STAGE_FRAGMENT_SHADER_BIT, VK_SEMAPHORE_IMPORT_TEMPORARY_BIT,
    VK_SHARING_MODE_EXCLUSIVE, VK_STRUCTURE_TYPE_DRM_FORMAT_MODIFIER_PROPERTIES_LIST_EXT,
    VK_STRUCTURE_TYPE_EXTERNAL_IMAGE_FORMAT_PROPERTIES,
    VK_STRUCTURE_TYPE_EXTERNAL_MEMORY_IMAGE_CREATE_INFO, VK_STRUCTURE_TYPE_FORMAT_PROPERTIES_2,
    VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
    VK_STRUCTURE_TYPE_IMAGE_DRM_FORMAT_MODIFIER_EXPLICIT_CREATE_INFO_EXT,
    VK_STRUCTURE_TYPE_IMAGE_FORMAT_PROPERTIES_2, VK_STRUCTURE_TYPE_IMPORT_MEMORY_FD_INFO_KHR,
    VK_STRUCTURE_TYPE_IMPORT_SEMAPHORE_FD_INFO_KHR, VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
    VK_STRUCTURE_TYPE_MEMORY_DEDICATED_ALLOCATE_INFO, VK_STRUCTURE_TYPE_MEMORY_FD_PROPERTIES_KHR,
    VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_EXTERNAL_IMAGE_FORMAT_INFO,
    VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_ID_PROPERTIES,
    VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_IMAGE_DRM_FORMAT_MODIFIER_INFO_EXT,
    VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_IMAGE_FORMAT_INFO_2,
    VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2, VkDrmFormatModifierPropertiesEXT,
    VkDrmFormatModifierPropertiesListEXT, VkExternalImageFormatProperties,
    VkExternalMemoryImageCreateInfo, VkExternalMemoryProperties, VkFormatProperties,
    VkFormatProperties2, VkImageDrmFormatModifierExplicitCreateInfoEXT, VkImageFormatProperties,
    VkImageFormatProperties2, VkImportMemoryFdInfoKHR, VkImportSemaphoreFdInfoKHR,
    VkMemoryDedicatedAllocateInfo, VkMemoryFdPropertiesKHR,
    VkPhysicalDeviceExternalImageFormatInfo, VkPhysicalDeviceIDProperties,
    VkPhysicalDeviceImageDrmFormatModifierInfoEXT, VkPhysicalDeviceImageFormatInfo2,
    VkPhysicalDeviceProperties2, VkSubresourceLayout,
};

use super::*;

/// Queries this compositor GPU's `(deviceUUID, driverUUID)` and importable `SAMPLED` DRM
/// format modifiers once at `Blitter` creation so `vk_layer` can negotiate tiled/compressed
/// same-GPU DMA-BUFs with automatic fallback to `DRM_FORMAT_MOD_LINEAR`.
pub(super) fn query_host_dmabuf_caps(
    vk: &Vk,
    instance: usize,
    phys: usize,
    can_import: bool,
    supports_modifiers: bool,
) -> Option<DmabufHostCaps> {
    if !can_import {
        return None;
    }
    type GetProps2 = unsafe extern "system" fn(usize, *mut VkPhysicalDeviceProperties2);
    type GetFmt2 = unsafe extern "system" fn(usize, u32, *mut VkFormatProperties2);
    type GetImgFmt2 = unsafe extern "system" fn(
        usize,
        *const VkPhysicalDeviceImageFormatInfo2,
        *mut VkImageFormatProperties2,
    ) -> i32;

    let get_props2 = vkfn!(
        vk.instance_fn(instance, c"vkGetPhysicalDeviceProperties2"),
        GetProps2
    )
    .or_else(|| {
        vkfn!(
            vk.instance_fn(instance, c"vkGetPhysicalDeviceProperties2KHR"),
            GetProps2
        )
    })?;
    let mut id_props = VkPhysicalDeviceIDProperties {
        s_type: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_ID_PROPERTIES,
        p_next: ptr::null_mut(),
        device_uuid: [0u8; 16],
        driver_uuid: [0u8; 16],
        device_luid: [0u8; 8],
        device_node_mask: 0,
        device_luid_valid: 0,
    };
    let mut props2 = VkPhysicalDeviceProperties2 {
        s_type: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2,
        p_next: (&mut id_props as *mut VkPhysicalDeviceIDProperties).cast::<c_void>(),
        properties_raw: [0u64; 128],
    };
    // SAFETY: `phys` is a valid physical device handle and `props2`/`id_props` remain valid for the call.
    unsafe { get_props2(phys, &mut props2) };
    if id_props.device_uuid == [0u8; 16] {
        return None;
    }

    let mut formats = Vec::new();
    let get_fmt2 = vkfn!(
        vk.instance_fn(instance, c"vkGetPhysicalDeviceFormatProperties2"),
        GetFmt2
    )
    .or_else(|| {
        vkfn!(
            vk.instance_fn(instance, c"vkGetPhysicalDeviceFormatProperties2KHR"),
            GetFmt2
        )
    });
    let get_img_fmt2 = vkfn!(
        vk.instance_fn(instance, c"vkGetPhysicalDeviceImageFormatProperties2"),
        GetImgFmt2
    )
    .or_else(|| {
        vkfn!(
            vk.instance_fn(instance, c"vkGetPhysicalDeviceImageFormatProperties2KHR"),
            GetImgFmt2
        )
    });

    if supports_modifiers && let (Some(get_fmt2), Some(get_img_fmt2)) = (get_fmt2, get_img_fmt2) {
        let need_features =
            VK_FORMAT_FEATURE_SAMPLED_IMAGE_BIT | VK_FORMAT_FEATURE_SAMPLED_IMAGE_FILTER_LINEAR_BIT;
        for &vk_format in &RAW_VK_FORMATS {
            let mut mod_list = VkDrmFormatModifierPropertiesListEXT {
                s_type: VK_STRUCTURE_TYPE_DRM_FORMAT_MODIFIER_PROPERTIES_LIST_EXT,
                p_next: ptr::null_mut(),
                drm_format_modifier_count: 0,
                p_drm_format_modifier_properties: ptr::null_mut(),
            };
            let mut fmt_props = VkFormatProperties2 {
                s_type: VK_STRUCTURE_TYPE_FORMAT_PROPERTIES_2,
                p_next: (&mut mod_list as *mut VkDrmFormatModifierPropertiesListEXT)
                    .cast::<c_void>(),
                format_properties: VkFormatProperties::default(),
            };
            // SAFETY: `phys` is a valid physical device handle and `fmt_props`/`mod_list` live on the stack for this call.
            unsafe { get_fmt2(phys, vk_format, &mut fmt_props) };
            let count = (mod_list.drm_format_modifier_count as usize).min(256);
            if count == 0 {
                continue;
            }
            let mut entries = vec![VkDrmFormatModifierPropertiesEXT::default(); count];
            mod_list.drm_format_modifier_count = count as u32;
            mod_list.p_drm_format_modifier_properties = entries.as_mut_ptr();
            // SAFETY: `entries` has capacity `count` matching `mod_list.drm_format_modifier_count`.
            unsafe { get_fmt2(phys, vk_format, &mut fmt_props) };

            let mut modifiers = Vec::new();
            for entry in entries
                .iter()
                .take(mod_list.drm_format_modifier_count as usize)
            {
                if modifiers.len() >= MAX_MODIFIERS_PER_FORMAT {
                    break;
                }
                let m = entry.drm_format_modifier;
                if m == DRM_FORMAT_MOD_INVALID
                    || !(1..=MAX_PLANES as u32).contains(&entry.drm_format_modifier_plane_count)
                    || (entry.drm_format_modifier_tiling_features & need_features) != need_features
                {
                    continue;
                }
                let mod_info = VkPhysicalDeviceImageDrmFormatModifierInfoEXT {
                    s_type: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_IMAGE_DRM_FORMAT_MODIFIER_INFO_EXT,
                    p_next: ptr::null(),
                    drm_format_modifier: m,
                    sharing_mode: VK_SHARING_MODE_EXCLUSIVE,
                    queue_family_index_count: 0,
                    p_queue_family_indices: ptr::null(),
                };
                let ext_info = VkPhysicalDeviceExternalImageFormatInfo {
                    s_type: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_EXTERNAL_IMAGE_FORMAT_INFO,
                    p_next: (&mod_info as *const VkPhysicalDeviceImageDrmFormatModifierInfoEXT)
                        .cast::<c_void>(),
                    handle_type: VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT,
                };
                let img_info = VkPhysicalDeviceImageFormatInfo2 {
                    s_type: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_IMAGE_FORMAT_INFO_2,
                    p_next: (&ext_info as *const VkPhysicalDeviceExternalImageFormatInfo)
                        .cast::<c_void>(),
                    format: vk_format,
                    image_type: VK_IMAGE_TYPE_2D,
                    tiling: VK_IMAGE_TILING_DRM_FORMAT_MODIFIER_EXT,
                    usage: VK_IMAGE_USAGE_SAMPLED_BIT,
                    flags: 0,
                };
                let mut ext_props = VkExternalImageFormatProperties {
                    s_type: VK_STRUCTURE_TYPE_EXTERNAL_IMAGE_FORMAT_PROPERTIES,
                    p_next: ptr::null_mut(),
                    external_memory_properties: VkExternalMemoryProperties::default(),
                };
                let mut img_props = VkImageFormatProperties2 {
                    s_type: VK_STRUCTURE_TYPE_IMAGE_FORMAT_PROPERTIES_2,
                    p_next: (&mut ext_props as *mut VkExternalImageFormatProperties)
                        .cast::<c_void>(),
                    image_format_properties: VkImageFormatProperties::default(),
                };
                // SAFETY: `phys` is a valid physical device handle and `img_info`/`img_props` and their `p_next` chains live on the stack for this call.
                if unsafe { get_img_fmt2(phys, &img_info, &mut img_props) } == 0
                    && (ext_props
                        .external_memory_properties
                        .external_memory_features
                        & VK_EXTERNAL_MEMORY_FEATURE_IMPORTABLE_BIT)
                        != 0
                    && !modifiers.contains(&m)
                {
                    modifiers.push(m);
                }
            }
            if !modifiers.is_empty() {
                formats.push(DmabufFormatModifiers {
                    vk_format,
                    modifiers,
                });
            }
        }
    }

    Some(DmabufHostCaps {
        device_uuid: id_props.device_uuid,
        driver_uuid: id_props.driver_uuid,
        supports_modifiers: supports_modifiers && !formats.is_empty(),
        formats,
    })
}

#[derive(Default)]
pub(super) struct DmabufExt {
    pub(super) external_memory_fd: bool,
    pub(super) external_memory_dma_buf: bool,
    pub(super) image_drm_format_modifier: bool,
    pub(super) get_memory_fd_properties:
        Option<unsafe extern "system" fn(usize, u32, i32, *mut VkMemoryFdPropertiesKHR) -> i32>,
    pub(super) import_semaphore_fd:
        Option<unsafe extern "system" fn(usize, *const VkImportSemaphoreFdInfoKHR) -> i32>,
}

impl DmabufExt {
    fn can_import(&self) -> bool {
        self.external_memory_fd && self.external_memory_dma_buf
    }
}

pub(super) struct ImportedSlot {
    pub(super) image: u64,
    pub(super) mem: u64,
    pub(super) view: u64,
    pub(super) set: u64,
}

pub(super) struct DmabufPane {
    pub(super) receiver: Arc<DmabufReceiver>,
    pub(super) surface_epoch: u64,
    pub(super) peer_id: u64,
    pub(super) generation: u32,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) shader_mode: u32,
    pub(super) y_flip: bool,
    pub(super) slots: Vec<ImportedSlot>,
    pub(super) current_slot: Option<usize>,
    pub(super) last_used_in_slot: Option<usize>,
    pub(super) last_seq: u32,
    pub(super) last_rx_seq: u64,
    pub(super) needs_barrier: bool,
}

/// Decides which compositor submission slot's fence must signal before a replaced
/// DMA-BUF slot may be released back to the capture layer.
///
/// Returns `Some(prev_slot)` when `last_used_in_slot` points to an in-flight
/// submission whose fence has not yet signaled, or `None` when the old slot is no
/// longer referenced by any in-flight GPU work and can be released immediately.
pub(super) fn release_target_slot(
    last_used_in_slot: Option<usize>,
    in_flight: &[bool; FRAMES],
    fence_signaled: impl FnOnce(usize) -> bool,
) -> Option<usize> {
    let prev = last_used_in_slot?;
    if in_flight.get(prev).copied().unwrap_or(false) && !fence_signaled(prev) {
        Some(prev)
    } else {
        None
    }
}

/// Returns `true` and records `current` when `cached` does not already refer to
/// the same `Arc` allocation, so `host_dmabuf_caps` is only pushed once per
/// attached receiver instead of cloning and locking on every frame.
pub(super) fn should_send_host_caps<T>(
    cached: &mut Option<std::sync::Weak<T>>,
    current: &Arc<T>,
) -> bool {
    if cached
        .as_ref()
        .is_some_and(|prev| std::ptr::eq(prev.as_ptr(), Arc::as_ptr(current)))
    {
        return false;
    }
    *cached = Some(Arc::downgrade(current));
    true
}

impl Blitter {
    fn drop_dmabuf_slots(&self, slots: Vec<ImportedSlot>) {
        for slot in slots {
            if let Some(g) = self.gfx.as_ref() {
                g.free_image_set(self.dev, slot.view, slot.set);
            }
            // SAFETY: The caller waits for all in-flight submissions referencing these slots before dropping them.
            unsafe {
                (self.fx.destroy_image)(self.dev, slot.image, 0);
                (self.fx.free_mem)(self.dev, slot.mem, 0);
            }
        }
    }

    pub(super) fn drop_dmabuf_pane(&self, p: DmabufPane) {
        if let Some(cur) = p.current_slot {
            p.receiver
                .send_release_for_peer(p.peer_id, p.generation, cur as u8);
        }
        p.receiver.release_import(p.peer_id);
        self.drop_dmabuf_slots(p.slots);
    }

    pub(super) fn finish_slot_dmabuf(&mut self, s: usize) {
        const MAX_POOLED_TEMP_SEMS: usize = 16;
        // Once the slot's fence has signaled, temporary SYNC_FD imports revert to
        // unsignaled per the Vulkan spec and the semaphores can be reused directly.
        if let Some(sems) = self.slot_temp_sems.get_mut(s) {
            for sem in sems.drain(..) {
                if self.free_temp_sems.len() < MAX_POOLED_TEMP_SEMS {
                    self.free_temp_sems.push(sem);
                } else {
                    // SAFETY: Slot `s`'s fence has signaled, so `sem` is no longer in use by the GPU.
                    unsafe { (self.fx.destroy_semaphore)(self.dev, sem, 0) };
                }
            }
        }
        for dp in self.dmabuf_panes.iter_mut().flatten() {
            if dp.last_used_in_slot == Some(s) {
                dp.last_used_in_slot = None;
            }
        }
        if let Some(rels) = self.slot_releases.get_mut(s) {
            for (dmabuf, peer_id, generation, slot) in rels.drain(..) {
                dmabuf.send_release_for_peer(peer_id, generation, slot);
            }
        }
    }

    pub(super) fn import_dmabuf_surface(
        &self,
        pane_idx: usize,
        dmabuf: &Arc<DmabufReceiver>,
        set: &DmabufSurfaceSet,
    ) -> Option<DmabufPane> {
        let s = &set.surface;
        let (vk_fmt, _bpp, shader_mode) = raw_vk_format(s.dxgi_format, s.color_space)?;
        let plane_count = usize::from(s.plane_count);
        if s.width == 0
            || s.height == 0
            || plane_count == 0
            || plane_count > MAX_PLANES
            || set.fds.is_empty()
        {
            return None;
        }
        let gfx = self.gfx.as_ref()?;
        let use_modifier =
            s.drm_modifier != DRM_FORMAT_MOD_INVALID && self.dmabuf_ext.image_drm_format_modifier;
        if !use_modifier
            && ((s.drm_modifier != DRM_FORMAT_MOD_INVALID
                && s.drm_modifier != DRM_FORMAT_MOD_LINEAR)
                || plane_count != 1)
        {
            return None;
        }
        let mut plane_layouts = [VkSubresourceLayout::default(); MAX_PLANES];
        for (dst, src) in plane_layouts
            .iter_mut()
            .zip(s.planes.iter())
            .take(plane_count)
        {
            dst.offset = u64::from(src.offset);
            dst.row_pitch = u64::from(src.stride);
        }

        struct SlotGuard<'a> {
            blitter: &'a Blitter,
            slots: Vec<ImportedSlot>,
        }
        impl Drop for SlotGuard<'_> {
            fn drop(&mut self) {
                if !self.slots.is_empty() {
                    self.blitter
                        .drop_dmabuf_slots(std::mem::take(&mut self.slots));
                }
            }
        }

        let mut guard = SlotGuard {
            blitter: self,
            slots: Vec::with_capacity(set.fds.len()),
        };
        for fd in &set.fds {
            // Duplicate atomically with FD_CLOEXEC so concurrent child spawns cannot
            // inherit and pin the GPU DMA-BUF FD across exec().
            let Ok(dup_fd) = fd.try_clone() else {
                return None;
            };

            let mod_info = VkImageDrmFormatModifierExplicitCreateInfoEXT {
                s_type: VK_STRUCTURE_TYPE_IMAGE_DRM_FORMAT_MODIFIER_EXPLICIT_CREATE_INFO_EXT,
                p_next: ptr::null(),
                drm_format_modifier: s.drm_modifier,
                drm_format_modifier_plane_count: u32::from(s.plane_count),
                p_plane_layouts: plane_layouts.as_ptr(),
            };
            let ext_info = VkExternalMemoryImageCreateInfo {
                s_type: VK_STRUCTURE_TYPE_EXTERNAL_MEMORY_IMAGE_CREATE_INFO,
                p_next: if use_modifier {
                    (&mod_info as *const VkImageDrmFormatModifierExplicitCreateInfoEXT)
                        .cast::<c_void>()
                } else {
                    ptr::null()
                },
                handle_types: VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT,
            };
            let ii = ImageInfo {
                s_type: VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
                next: &ext_info as *const _ as usize,
                flags: 0,
                image_type: VK_IMAGE_TYPE_2D,
                format: vk_fmt,
                extent: [s.width, s.height, 1],
                mips: 1,
                layers: 1,
                samples: 1,
                tiling: if use_modifier {
                    VK_IMAGE_TILING_DRM_FORMAT_MODIFIER_EXT
                } else {
                    VK_IMAGE_TILING_LINEAR
                },
                usage: VK_IMAGE_USAGE_SAMPLED_BIT,
                sharing: VK_SHARING_MODE_EXCLUSIVE,
                family_count: 0,
                families: 0,
                initial_layout: UNDEFINED,
            };
            let mut image = 0u64;
            // SAFETY: `self.dev` is valid and `ii` and its `p_next` chain (`ext_info`, `mod_info`, `plane_layouts`) live for this call.
            if unsafe { (self.fx.create_image)(self.dev, &ii, 0, &mut image) } != 0 || image == 0 {
                return None;
            }
            let mut reqs = [0u64; 3];
            // SAFETY: `self.dev` and `image` are valid and `reqs` is 24 bytes matching `VkMemoryRequirements`.
            unsafe { (self.fx.image_reqs)(self.dev, image, &mut reqs) };
            let [req_size, _, mut type_bits] = reqs;
            if let Some(get_props) = self.dmabuf_ext.get_memory_fd_properties {
                let mut fd_props = VkMemoryFdPropertiesKHR {
                    s_type: VK_STRUCTURE_TYPE_MEMORY_FD_PROPERTIES_KHR,
                    p_next: ptr::null_mut(),
                    memory_type_bits: 0,
                };
                // SAFETY: `dup_fd` is an open DMA-BUF fd owned by this loop iteration and `fd_props` is valid.
                if unsafe {
                    get_props(
                        self.dev,
                        VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT,
                        dup_fd.as_raw_fd(),
                        &mut fd_props,
                    )
                } == 0
                {
                    type_bits &= u64::from(fd_props.memory_type_bits);
                } else {
                    // SAFETY: `image` was just created and is not bound to any command buffer.
                    unsafe { (self.fx.destroy_image)(self.dev, image, 0) };
                    return None;
                }
            }
            let Some(type_index) = self
                .memory_type(type_bits, 0x1)
                .or_else(|| self.memory_type(type_bits, 0))
            else {
                // SAFETY: `image` was just created and is not bound to any command buffer.
                unsafe { (self.fx.destroy_image)(self.dev, image, 0) };
                return None;
            };
            let dedicated = VkMemoryDedicatedAllocateInfo {
                s_type: VK_STRUCTURE_TYPE_MEMORY_DEDICATED_ALLOCATE_INFO,
                p_next: ptr::null(),
                image,
                buffer: 0,
            };
            let import_info = VkImportMemoryFdInfoKHR {
                s_type: VK_STRUCTURE_TYPE_IMPORT_MEMORY_FD_INFO_KHR,
                p_next: (&dedicated as *const VkMemoryDedicatedAllocateInfo).cast::<c_void>(),
                handle_type: VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT,
                fd: dup_fd.as_raw_fd(),
            };
            let ma = MemAlloc {
                s_type: VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
                next: &import_info as *const _ as usize,
                size: req_size,
                type_index,
            };
            let mut mem = 0u64;
            // SAFETY: `self.dev` is valid, `ma` and its `p_next` chain live for this call, and `dup_fd` stays open until Vulkan takes ownership on success.
            if unsafe { (self.fx.alloc_mem)(self.dev, &ma, 0, &mut mem) } != 0 || mem == 0 {
                // SAFETY: `image` was just created and is not bound to any command buffer.
                unsafe { (self.fx.destroy_image)(self.dev, image, 0) };
                // dup_fd drops here and closes cleanly on failure.
                return None;
            }
            // Vulkan took ownership of dup_fd on successful vkAllocateMemory.
            let _ = dup_fd.into_raw_fd();

            // SAFETY: `image` and `mem` were just created with matching requirements and are unbound.
            if unsafe { (self.fx.bind_image)(self.dev, image, mem, 0) } != 0 {
                // SAFETY: Destroys `image` and frees `mem` after failed bind; neither was submitted.
                unsafe {
                    (self.fx.destroy_image)(self.dev, image, 0);
                    (self.fx.free_mem)(self.dev, mem, 0);
                }
                return None;
            }
            let Some((view, desc_set)) = gfx.alloc_image_set(self.dev, image, vk_fmt) else {
                // SAFETY: Destroys `image` and frees `mem` after descriptor allocation failed; neither was submitted.
                unsafe {
                    (self.fx.destroy_image)(self.dev, image, 0);
                    (self.fx.free_mem)(self.dev, mem, 0);
                }
                return None;
            };
            guard.slots.push(ImportedSlot {
                image,
                mem,
                view,
                set: desc_set,
            });
        }

        let slots = std::mem::take(&mut guard.slots);
        eprintln!(
            "peerparty: vkblit: pane {pane_idx} imported zero-copy DMA-BUF surface ({}x{}, gen {}, mod {:#x}, planes {})",
            s.width, s.height, s.generation, s.drm_modifier, s.plane_count
        );
        Some(DmabufPane {
            receiver: dmabuf.clone(),
            surface_epoch: set.surface_epoch,
            peer_id: set.peer_id,
            generation: s.generation,
            width: s.width,
            height: s.height,
            shader_mode,
            y_flip: s.y_flip,
            slots,
            current_slot: None,
            last_used_in_slot: None,
            last_seq: 0,
            last_rx_seq: 0,
            needs_barrier: false,
        })
    }

    pub(super) fn consume_sync_fd(&mut self, sync_fd: OwnedFd) {
        if let Some(import_sem) = self.dmabuf_ext.import_semaphore_fd {
            let sem = self.free_temp_sems.pop().unwrap_or_else(|| {
                let mut s = 0u64;
                // SAFETY: `self.dev` is valid and `[9, 0, 0]` has the layout of `VkSemaphoreCreateInfo`.
                if unsafe { (self.fx.create_semaphore)(self.dev, &[9, 0, 0], 0, &mut s) } == 0 {
                    s
                } else {
                    0
                }
            });
            if sem != 0 {
                let info = VkImportSemaphoreFdInfoKHR {
                    s_type: VK_STRUCTURE_TYPE_IMPORT_SEMAPHORE_FD_INFO_KHR,
                    p_next: ptr::null(),
                    semaphore: sem,
                    flags: VK_SEMAPHORE_IMPORT_TEMPORARY_BIT,
                    handle_type: VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_SYNC_FD_BIT,
                    fd: sync_fd.as_raw_fd(),
                };
                // SAFETY: `self.dev` and `sem` are valid, `info` lives for this call, and `sync_fd` stays open until Vulkan takes ownership on success.
                if unsafe { import_sem(self.dev, &info) } == 0 {
                    // Vulkan consumed the sync fd on success.
                    let _ = sync_fd.into_raw_fd();
                    self.pending_wait_sems
                        .push((sem, VK_PIPELINE_STAGE_FRAGMENT_SHADER_BIT));
                    if let Some(sems) = self.slot_temp_sems.get_mut(self.slot) {
                        sems.push(sem);
                    }
                    return;
                }
                // SAFETY: `sem` was not submitted to any queue and failed import.
                unsafe { (self.fx.destroy_semaphore)(self.dev, sem, 0) };
            }
        }
        // Fallback when VK_KHR_external_semaphore_fd is unavailable: bounded poll on sync_fd.
        let mut pfd = libc::pollfd {
            fd: sync_fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: `pfd` points to a single valid `pollfd` struct with an open fd for this call.
        let rc = unsafe { libc::poll(&mut pfd, 1, 16) };
        if rc <= 0 || (pfd.revents & (libc::POLLERR | libc::POLLNVAL)) != 0 {
            eprintln!(
                "peerparty: vkblit: sync_fd poll did not become ready (rc={rc}, revents={:#x})",
                pfd.revents
            );
        }
    }

    pub(super) fn prepare_dmabuf_pane(&mut self, i: usize, dmabuf: &Arc<DmabufReceiver>) -> bool {
        if self.dmabuf_panes.len() <= i {
            self.dmabuf_panes.resize_with(i + 1, || None);
        }
        if self.dmabuf_failed.len() <= i {
            self.dmabuf_failed.resize(i + 1, None);
        }
        if self.dmabuf_caps_sent.len() <= i {
            self.dmabuf_caps_sent.resize(i + 1, None);
        }
        if !self.dmabuf_ext.can_import() || self.gfx.is_none() {
            if self.dmabuf_panes.get(i).is_some_and(Option::is_some) {
                let idle = self.wait_all_idle();
                if let Some(old) = self.dmabuf_panes.get_mut(i).and_then(Option::take) {
                    if idle {
                        self.drop_dmabuf_pane(old);
                    } else {
                        self.retired_dmabuf_panes.push(old);
                    }
                }
            }
            return false;
        }
        if let Some(caps_slot) = self.dmabuf_caps_sent.get_mut(i)
            && should_send_host_caps(caps_slot, dmabuf)
        {
            dmabuf.set_host_caps(self.host_dmabuf_caps.clone());
        }
        let live_epoch = dmabuf.surface_epoch();
        let already_imported = live_epoch != 0
            && self
                .dmabuf_panes
                .get(i)
                .and_then(Option::as_ref)
                .is_some_and(|p| Arc::ptr_eq(&p.receiver, dmabuf) && p.surface_epoch == live_epoch);

        if !already_imported {
            let Some(set) = dmabuf.surface() else {
                if self.dmabuf_panes.get(i).is_some_and(Option::is_some) {
                    let idle = self.wait_all_idle();
                    if let Some(old) = self.dmabuf_panes.get_mut(i).and_then(Option::take) {
                        if idle {
                            self.drop_dmabuf_pane(old);
                        } else {
                            self.retired_dmabuf_panes.push(old);
                        }
                    }
                }
                if let Some(failed) = self.dmabuf_failed.get_mut(i) {
                    *failed = None;
                }
                return false;
            };

            let gen_id = set.surface.generation;
            let surface_epoch = set.surface_epoch;
            let peer_id = set.peer_id;
            let rx_key = (Arc::as_ptr(dmabuf) as usize, surface_epoch);
            let same = self
                .dmabuf_panes
                .get(i)
                .and_then(Option::as_ref)
                .is_some_and(|p| {
                    Arc::ptr_eq(&p.receiver, dmabuf) && p.surface_epoch == surface_epoch
                });

            if !same {
                if self.dmabuf_failed.get(i).copied().flatten() == Some(rx_key) {
                    return false;
                }
                if self.dmabuf_panes.get(i).is_some_and(Option::is_some) {
                    let idle = self.wait_all_idle();
                    if let Some(old) = self.dmabuf_panes.get_mut(i).and_then(Option::take) {
                        if idle {
                            self.drop_dmabuf_pane(old);
                        } else {
                            self.retired_dmabuf_panes.push(old);
                        }
                    }
                }
                match self.import_dmabuf_surface(i, dmabuf, &set) {
                    Some(imported) => {
                        let imported_peer = imported.peer_id;
                        if let Some(failed) = self.dmabuf_failed.get_mut(i) {
                            *failed = None;
                        }
                        if let Some(pane) = self.dmabuf_panes.get_mut(i) {
                            *pane = Some(imported);
                        }
                        dmabuf.acquire_import(imported_peer);
                    }
                    None => {
                        if let Some(failed) = self.dmabuf_failed.get_mut(i) {
                            *failed = Some(rx_key);
                        }
                        if set.surface.drm_modifier != DRM_FORMAT_MOD_LINEAR
                            && set.surface.drm_modifier != DRM_FORMAT_MOD_INVALID
                        {
                            eprintln!(
                                "peerparty: vkblit: pane {i} failed to import tiled DMA-BUF (gen {gen_id}, mod {:#x}, planes {}); requesting linear fallback",
                                set.surface.drm_modifier, set.surface.plane_count
                            );
                            dmabuf.send_surface_reject_for_peer(peer_id, gen_id, true);
                        }
                        return false;
                    }
                }
            }
        }

        let rx_seq = dmabuf.latest_seq();
        let mut release_prev = None;
        let mut sync_to_wait = None;
        let has_slot = if let Some(dp) = self.dmabuf_panes.get_mut(i).and_then(Option::as_mut) {
            if rx_seq != dp.last_rx_seq {
                dp.last_rx_seq = rx_seq;
                if let Some((frame, sync_fd)) = dmabuf.take_frame_for_epoch(dp.surface_epoch) {
                    if frame.generation == dp.generation && usize::from(frame.slot) < dp.slots.len()
                    {
                        let new_slot = usize::from(frame.slot);
                        if let Some(old_slot) = dp.current_slot
                            && old_slot != new_slot
                        {
                            release_prev = Some((
                                dp.receiver.clone(),
                                dp.peer_id,
                                dp.generation,
                                old_slot as u8,
                                dp.last_used_in_slot.take(),
                            ));
                        }
                        if dp.current_slot != Some(new_slot) || frame.seq != dp.last_seq {
                            dp.current_slot = Some(new_slot);
                            dp.last_seq = frame.seq;
                            dp.needs_barrier = true;
                        }
                        sync_to_wait = sync_fd;
                    } else {
                        dp.receiver
                            .send_release_for_peer(dp.peer_id, frame.generation, frame.slot);
                    }
                }
            }
            dp.current_slot.is_some()
        } else {
            false
        };
        if let Some((rx, rel_peer, generation, old_slot, last_used)) = release_prev {
            if let Some(target_slot) = release_target_slot(last_used, &self.in_flight, |s| {
                self.fences.get(s).is_some_and(|&fence| {
                    // SAFETY: `self.dev` and `fence` (from `self.fences`) are valid handles (`s < FRAMES`).
                    unsafe { (self.fx.get_fence_status)(self.dev, fence) == 0 }
                })
            }) && let Some(rels) = self.slot_releases.get_mut(target_slot)
            {
                rels.push((rx, rel_peer, generation, old_slot));
            } else {
                rx.send_release_for_peer(rel_peer, generation, old_slot);
            }
        }
        if let Some(sync_fd) = sync_to_wait {
            self.consume_sync_fd(sync_fd);
        }
        has_slot
    }
}
