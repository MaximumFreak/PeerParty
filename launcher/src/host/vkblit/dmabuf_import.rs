//! Linux zero-copy Vulkan DMA-BUF import, sync-fd wait semaphores, and slot tracking.

use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd};

use peerparty_protocol::dmabuf::{DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR, MAX_PLANES};

use super::*;

pub(super) const VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT: u32 = 0x200;
pub(super) const VK_IMAGE_TILING_LINEAR: u32 = 1;
pub(super) const VK_IMAGE_TILING_DRM_FORMAT_MODIFIER_EXT: u32 = 1_000_158_000;
pub(super) const VK_SEMAPHORE_IMPORT_TEMPORARY_BIT: u32 = 0x1;
pub(super) const VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_SYNC_FD_BIT: u32 = 0x10;

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct ExtProp {
    pub(super) name: [c_char; 256],
    pub(super) spec_version: u32,
}

#[repr(C)]
pub(super) struct ExternalMemoryImageCreateInfo {
    pub(super) s_type: u32,
    pub(super) next: usize,
    pub(super) handle_types: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(super) struct SubresourceLayout {
    pub(super) offset: u64,
    pub(super) size: u64,
    pub(super) row_pitch: u64,
    pub(super) array_pitch: u64,
    pub(super) depth_pitch: u64,
}

#[repr(C)]
pub(super) struct ImageDrmFormatModifierExplicitCreateInfo {
    pub(super) s_type: u32,
    pub(super) next: usize,
    pub(super) drm_format_modifier: u64,
    pub(super) drm_format_modifier_plane_count: u32,
    pub(super) plane_layouts: *const SubresourceLayout,
}

#[repr(C)]
pub(super) struct MemoryFdProperties {
    pub(super) s_type: u32,
    pub(super) next: usize,
    pub(super) memory_type_bits: u32,
}

#[repr(C)]
pub(super) struct ImportMemoryFdInfo {
    pub(super) s_type: u32,
    pub(super) next: usize,
    pub(super) handle_type: u32,
    pub(super) fd: i32,
}

#[repr(C)]
pub(super) struct MemoryDedicatedAllocateInfo {
    pub(super) s_type: u32,
    pub(super) next: usize,
    pub(super) image: u64,
    pub(super) buffer: u64,
}

#[repr(C)]
pub(super) struct ImportSemaphoreFdInfo {
    pub(super) s_type: u32,
    pub(super) next: usize,
    pub(super) semaphore: u64,
    pub(super) flags: u32,
    pub(super) handle_type: u32,
    pub(super) fd: i32,
}

#[derive(Default)]
pub(super) struct DmabufExt {
    pub(super) external_memory_fd: bool,
    pub(super) external_memory_dma_buf: bool,
    pub(super) image_drm_format_modifier: bool,
    pub(super) get_memory_fd_properties: Option<unsafe extern "system" fn(usize, u32, i32, *mut MemoryFdProperties) -> i32>,
    pub(super) import_semaphore_fd: Option<unsafe extern "system" fn(usize, *const ImportSemaphoreFdInfo) -> i32>,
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
    pub(super) generation: u32,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) shader_mode: u32,
    pub(super) slots: Vec<ImportedSlot>,
    pub(super) current_slot: Option<usize>,
    pub(super) last_seq: u32,
    pub(super) needs_barrier: bool,
}


impl Blitter {
    pub(super) fn drop_dmabuf_pane(&self, p: DmabufPane) {
        for slot in p.slots {
            if let Some(g) = self.gfx.as_ref() {
                g.free_image_set(self.dev, slot.view, slot.set);
            }
            unsafe {
                (self.fx.destroy_image)(self.dev, slot.image, 0);
                (self.fx.free_mem)(self.dev, slot.mem, 0);
            }
        }
    }

    pub(super) fn finish_slot_dmabuf(&mut self, s: usize) {
        const MAX_POOLED_TEMP_SEMS: usize = 16;
        // Once the slot's fence has signaled, temporary SYNC_FD imports revert to
        // unsignaled per the Vulkan spec and the semaphores can be reused directly.
        for sem in self.slot_temp_sems[s].drain(..) {
            if self.free_temp_sems.len() < MAX_POOLED_TEMP_SEMS {
                self.free_temp_sems.push(sem);
            } else {
                unsafe { (self.fx.destroy_semaphore)(self.dev, sem, 0) };
            }
        }
        for (dmabuf, generation, slot) in self.slot_releases[s].drain(..) {
            dmabuf.send_release(generation, slot);
        }
    }

    pub(super) fn import_dmabuf_surface(&self, pane_idx: usize, dmabuf: &Arc<DmabufReceiver>, set: &DmabufSurfaceSet) -> Option<DmabufPane> {
        let s = &set.surface;
        let (vk_fmt, _bpp, shader_mode) = raw_vk_format(s.dxgi_format, s.color_space)?;
        let plane_count = usize::from(s.plane_count);
        if plane_count == 0 || plane_count > MAX_PLANES || set.fds.is_empty() {
            return None;
        }
        let gfx = self.gfx.as_ref()?;
        let use_modifier = s.drm_modifier != DRM_FORMAT_MOD_INVALID && self.dmabuf_ext.image_drm_format_modifier;
        if !use_modifier
            && ((s.drm_modifier != DRM_FORMAT_MOD_INVALID && s.drm_modifier != DRM_FORMAT_MOD_LINEAR)
                || plane_count != 1)
        {
            return None;
        }
        let mut plane_layouts = [SubresourceLayout::default(); MAX_PLANES];
        for (dst, src) in plane_layouts.iter_mut().zip(s.planes.iter()).take(plane_count) {
            dst.offset = u64::from(src.offset);
            dst.row_pitch = u64::from(src.stride);
        }

        let mut slots = Vec::with_capacity(set.fds.len());
        for fd in &set.fds {
            let dup_raw = unsafe { libc::dup(fd.as_raw_fd()) };
            if dup_raw < 0 {
                self.drop_dmabuf_pane(DmabufPane {
                    receiver: dmabuf.clone(),
                    generation: s.generation,
                    width: s.width,
                    height: s.height,
                    shader_mode,
                    slots,
                    current_slot: None,
                    last_seq: 0,
                    needs_barrier: false,
                });
                return None;
            }
            let dup_fd = unsafe { OwnedFd::from_raw_fd(dup_raw) };

            let mod_info = ImageDrmFormatModifierExplicitCreateInfo {
                s_type: 1_000_158_004,
                next: 0,
                drm_format_modifier: s.drm_modifier,
                drm_format_modifier_plane_count: u32::from(s.plane_count),
                plane_layouts: plane_layouts.as_ptr(),
            };
            let ext_info = ExternalMemoryImageCreateInfo {
                s_type: 1_000_072_001,
                next: if use_modifier { &mod_info as *const _ as usize } else { 0 },
                handle_types: VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT,
            };
            let ii = ImageInfo {
                s_type: 14,
                next: &ext_info as *const _ as usize,
                flags: 0,
                image_type: 1,
                format: vk_fmt,
                extent: [s.width, s.height, 1],
                mips: 1,
                layers: 1,
                samples: 1,
                tiling: if use_modifier { VK_IMAGE_TILING_DRM_FORMAT_MODIFIER_EXT } else { VK_IMAGE_TILING_LINEAR },
                usage: 0x4, // SAMPLED
                sharing: 0,
                family_count: 0,
                families: 0,
                initial_layout: UNDEFINED,
            };
            let mut image = 0u64;
            if unsafe { (self.fx.create_image)(self.dev, &ii, 0, &mut image) } != 0 || image == 0 {
                self.drop_dmabuf_pane(DmabufPane {
                    receiver: dmabuf.clone(),
                    generation: s.generation,
                    width: s.width,
                    height: s.height,
                    shader_mode,
                    slots,
                    current_slot: None,
                    last_seq: 0,
                    needs_barrier: false,
                });
                return None;
            }
            let mut reqs = [0u64; 3];
            unsafe { (self.fx.image_reqs)(self.dev, image, &mut reqs) };
            let mut type_bits = reqs[2];
            if let Some(get_props) = self.dmabuf_ext.get_memory_fd_properties {
                let mut fd_props = MemoryFdProperties { s_type: 1_000_074_001, next: 0, memory_type_bits: 0 };
                if unsafe { get_props(self.dev, VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT, dup_fd.as_raw_fd(), &mut fd_props) } == 0 {
                    type_bits &= u64::from(fd_props.memory_type_bits);
                }
            }
            let Some(type_index) = self.memory_type(type_bits, 0x1).or_else(|| self.memory_type(type_bits, 0)) else {
                unsafe { (self.fx.destroy_image)(self.dev, image, 0) };
                self.drop_dmabuf_pane(DmabufPane {
                    receiver: dmabuf.clone(),
                    generation: s.generation,
                    width: s.width,
                    height: s.height,
                    shader_mode,
                    slots,
                    current_slot: None,
                    last_seq: 0,
                    needs_barrier: false,
                });
                return None;
            };
            let dedicated = MemoryDedicatedAllocateInfo { s_type: 1_000_127_001, next: 0, image, buffer: 0 };
            let import_info = ImportMemoryFdInfo {
                s_type: 1_000_074_000,
                next: &dedicated as *const _ as usize,
                handle_type: VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT,
                fd: dup_fd.as_raw_fd(),
            };
            let ma = MemAlloc {
                s_type: 5,
                next: &import_info as *const _ as usize,
                size: reqs[0],
                type_index,
            };
            let mut mem = 0u64;
            if unsafe { (self.fx.alloc_mem)(self.dev, &ma, 0, &mut mem) } != 0 || mem == 0 {
                unsafe { (self.fx.destroy_image)(self.dev, image, 0) };
                // dup_fd drops here and closes cleanly on failure.
                self.drop_dmabuf_pane(DmabufPane {
                    receiver: dmabuf.clone(),
                    generation: s.generation,
                    width: s.width,
                    height: s.height,
                    shader_mode,
                    slots,
                    current_slot: None,
                    last_seq: 0,
                    needs_barrier: false,
                });
                return None;
            }
            // Vulkan took ownership of dup_fd on successful vkAllocateMemory.
            let _ = dup_fd.into_raw_fd();

            if unsafe { (self.fx.bind_image)(self.dev, image, mem, 0) } != 0 {
                unsafe {
                    (self.fx.destroy_image)(self.dev, image, 0);
                    (self.fx.free_mem)(self.dev, mem, 0);
                }
                self.drop_dmabuf_pane(DmabufPane {
                    receiver: dmabuf.clone(),
                    generation: s.generation,
                    width: s.width,
                    height: s.height,
                    shader_mode,
                    slots,
                    current_slot: None,
                    last_seq: 0,
                    needs_barrier: false,
                });
                return None;
            }
            let Some((view, desc_set)) = gfx.alloc_image_set(self.dev, image, vk_fmt) else {
                unsafe {
                    (self.fx.destroy_image)(self.dev, image, 0);
                    (self.fx.free_mem)(self.dev, mem, 0);
                }
                self.drop_dmabuf_pane(DmabufPane {
                    receiver: dmabuf.clone(),
                    generation: s.generation,
                    width: s.width,
                    height: s.height,
                    shader_mode,
                    slots,
                    current_slot: None,
                    last_seq: 0,
                    needs_barrier: false,
                });
                return None;
            };
            slots.push(ImportedSlot { image, mem, view, set: desc_set });
        }

        eprintln!(
            "peerparty: vkblit: pane {pane_idx} imported zero-copy DMA-BUF surface ({}x{}, gen {}, mod {:#x})",
            s.width, s.height, s.generation, s.drm_modifier
        );
        Some(DmabufPane {
            receiver: dmabuf.clone(),
            generation: s.generation,
            width: s.width,
            height: s.height,
            shader_mode,
            slots,
            current_slot: None,
            last_seq: 0,
            needs_barrier: false,
        })
    }

    pub(super) fn consume_sync_fd(&mut self, sync_fd: OwnedFd) {
        if let Some(import_sem) = self.dmabuf_ext.import_semaphore_fd {
            let sem = self.free_temp_sems.pop().unwrap_or_else(|| {
                let mut s = 0u64;
                if unsafe { (self.fx.create_semaphore)(self.dev, &[9, 0, 0], 0, &mut s) } == 0 {
                    s
                } else {
                    0
                }
            });
            if sem != 0 {
                let info = ImportSemaphoreFdInfo {
                    s_type: 1_000_079_000,
                    next: 0,
                    semaphore: sem,
                    flags: VK_SEMAPHORE_IMPORT_TEMPORARY_BIT,
                    handle_type: VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_SYNC_FD_BIT,
                    fd: sync_fd.as_raw_fd(),
                };
                if unsafe { import_sem(self.dev, &info) } == 0 {
                    // Vulkan consumed the sync fd on success.
                    let _ = sync_fd.into_raw_fd();
                    self.pending_wait_sems.push((sem, 0x80)); // VK_PIPELINE_STAGE_FRAGMENT_SHADER_BIT
                    self.slot_temp_sems[self.slot].push(sem);
                    return;
                }
                unsafe { (self.fx.destroy_semaphore)(self.dev, sem, 0) };
            }
        }
        // Fallback when VK_KHR_external_semaphore_fd is unavailable: bounded poll on sync_fd.
        let mut pfd = libc::pollfd { fd: sync_fd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        unsafe { libc::poll(&mut pfd, 1, 16) };
    }

    pub(super) fn prepare_dmabuf_pane(&mut self, i: usize, dmabuf: &Arc<DmabufReceiver>) -> bool {
        if self.dmabuf_panes.len() <= i {
            self.dmabuf_panes.resize_with(i + 1, || None);
        }
        if self.dmabuf_failed.len() <= i {
            self.dmabuf_failed.resize(i + 1, None);
        }
        if !self.dmabuf_ext.can_import() || self.gfx.is_none() {
            dmabuf.set_imported(false);
            return false;
        }
        let Some(set) = dmabuf.surface() else {
            if self.dmabuf_panes[i].is_some() {
                self.wait();
                if let Some(old) = self.dmabuf_panes[i].take() {
                    self.drop_dmabuf_pane(old);
                }
            }
            self.dmabuf_failed[i] = None;
            dmabuf.set_imported(false);
            return false;
        };

        let gen_id = set.surface.generation;
        let rx_key = (Arc::as_ptr(dmabuf) as usize, gen_id);
        let same = self.dmabuf_panes[i]
            .as_ref()
            .is_some_and(|p| Arc::ptr_eq(&p.receiver, dmabuf) && p.generation == gen_id);

        if !same {
            if self.dmabuf_failed[i] == Some(rx_key) {
                return false;
            }
            if self.dmabuf_panes[i].is_some() {
                self.wait();
                if let Some(old) = self.dmabuf_panes[i].take() {
                    self.drop_dmabuf_pane(old);
                }
            }
            match self.import_dmabuf_surface(i, dmabuf, &set) {
                Some(imported) => {
                    self.dmabuf_failed[i] = None;
                    self.dmabuf_panes[i] = Some(imported);
                    dmabuf.set_imported(true);
                }
                None => {
                    self.dmabuf_failed[i] = Some(rx_key);
                    dmabuf.set_imported(false);
                    return false;
                }
            }
        }

        let mut release_prev = None;
        let mut sync_to_wait = None;
        let has_slot = if let Some(dp) = self.dmabuf_panes[i].as_mut() {
            if let Some((frame, sync_fd)) = dmabuf.take_frame()
                && frame.generation == dp.generation
                && usize::from(frame.slot) < dp.slots.len()
            {
                let new_slot = usize::from(frame.slot);
                if let Some(old_slot) = dp.current_slot
                    && old_slot != new_slot
                {
                    release_prev = Some((dp.receiver.clone(), dp.generation, old_slot as u8));
                }
                if dp.current_slot != Some(new_slot) || frame.seq != dp.last_seq {
                    dp.current_slot = Some(new_slot);
                    dp.last_seq = frame.seq;
                    dp.needs_barrier = true;
                }
                sync_to_wait = sync_fd;
            }
            dp.current_slot.is_some()
        } else {
            false
        };
        if let Some(rel) = release_prev {
            self.slot_releases[self.slot].push(rel);
        }
        if let Some(sync_fd) = sync_to_wait {
            self.consume_sync_fd(sync_fd);
        }
        has_slot
    }

}
