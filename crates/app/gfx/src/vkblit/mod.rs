//! The Linux session's window drawing its copies' frames (x11.rs), with Vulkan:
//!
//! Primary path (full-GPU graphics render pass): each pane's newest frame from its pixel
//! file (`ring::PixelFrames`) is copied raw (`memcpy`) into a double-buffered host-visible
//! staging buffer (`FRAMES = 2` frames in flight), uploaded into a format-native device-local
//! `VkImage` (`B8G8R8A8_UNORM`, `R8G8B8A8_UNORM`, `A2B10G10R10_UNORM_PACK32`, or
//! `R16G16B16A16_SFLOAT`), and composited in one Vulkan render pass by `vkblit_shaders`
//! (`COMPOSITOR_VERT` / `COMPOSITOR_FRAG`) — doing hardware linear scaling, 90°/180°/270°
//! rotation, HDR10 PQ / scRGB tone mapping, and premultiplied-alpha UI overlay blending
//! completely on the GPU. Static overlays upload once on revision change and cost zero CPU
//! work on game frames.
//!
//! Fallback path: if a Vulkan driver lacks `COLOR_ATTACHMENT` on the target or pipeline
//! creation fails, falls back cleanly to `vkCmdBlitImage` (and software overlay/rotation
//! compositing) so compatibility is preserved on every driver.
//!
//! Vulkan is loaded at run time (`libvulkan.so.1`; `vulkan-1.dll` for the tests on Windows),
//! so a PC without it just has no window.

// On Windows only the tests use it.
#![cfg_attr(
    windows,
    expect(dead_code, reason = "used only on non-Windows targets")
)]

use std::collections::HashMap;
use std::ffi::{CStr, c_char};
use std::sync::Arc;

use peerparty_protocol::session::PaneRect;

#[cfg(unix)]
use super::dmabuf::{DmabufReceiver, DmabufSurfaceSet};
use super::ring::PixelFrames;
use super::vkblit_shaders::{COMPOSITOR_FRAG, COMPOSITOR_VERT};

mod cpu;
#[cfg(unix)]
mod dmabuf_import;
mod egui;
mod ffi;
mod gfx;
mod init;
mod render;
#[cfg(test)]
mod tests;

pub use crate::vkfn;
use cpu::*;
#[cfg(unix)]
use dmabuf_import::*;
#[cfg(test)]
pub use ffi::CAS_STRENGTH;
use ffi::*;
pub use ffi::{
    AllocInfo, B8G8R8A8_UNORM, COLOR_ATTACHMENT, DeviceFns, FRAMES, ImageBarrier, PRESENT_SRC, Pfn,
    SHADER_READ, SubmitInfo, TRANSFER_DST, TRANSFER_SRC, UNDEFINED, Vk, cas_strength_for_pane,
};
use gfx::*;
use init::CreatedDevice;
#[cfg(unix)]
pub use init::probe_host_dmabuf_caps;
pub use render::{BlitTarget, OverlayBlit};

/// A pane's image and double-buffered staging buffers, for frames of one generation.
pub(super) struct PaneImage {
    /// The frames it's for (a new generation's are new ones).
    pub(super) frames: Arc<PixelFrames>,
    pub(super) image: u64,
    pub(super) image_mem: u64,
    /// Optional view + descriptor set when using the full-GPU shader compositor.
    pub(super) view: u64,
    pub(super) set: u64,
    /// Whether `image` holds raw game pixels (GPU shader converts/tonemaps) or CPU BGRA.
    pub(super) raw_gpu: bool,
    pub(super) shader_mode: u32,
    pub(super) bpp: usize,
    pub(super) buffers: [(u64, u64, *mut u8); FRAMES],
    /// The slot and sequence last staged, which frame-slot buffer holds it, and whether copied.
    pub(super) staged: Option<(usize, u32)>,
    pub(super) staged_buf: usize,
    pub(super) copied: bool,
    /// The layout the image is in.
    pub(super) layout: u32,
}

/// Premultiplied RGBA8 UI overlay (Layout Studio / Overlay) composited over all panes.
pub struct OverlayPixels {
    /// Overlay width in pixels.
    pub width: u32,
    /// Overlay height in pixels.
    pub height: u32,
    /// Premultiplied RGBA8 bytes (`width * height * 4`).
    pub rgba: Vec<u8>,
}

/// A pane to draw: where, its source UV crop, Z-order, clockwise 90° rotation, CAS flag, and frames with slot/sequence.
pub struct BlitPane {
    /// Destination pixel rectangle on the target image.
    pub dest: PaneRect,
    /// Source UV sub-rectangle `[u0, v0, u1, v1]`.
    pub uv: [f32; 4],
    /// Draw order (higher values draw on top).
    pub z: u8,
    /// Clockwise 90-degree rotation (`0..=3`).
    pub rotation: u8,
    /// Whether Contrast Adaptive Sharpening applies when upscaling.
    pub sharpen: bool,
    /// Shared pixel-frame backing for CPU-staged panes, if present.
    pub frames: Option<Arc<PixelFrames>>,
    /// Slot index and frame sequence to read from `frames`.
    pub take: Option<(usize, u32)>,
    /// Zero-copy DMA-BUF receiver for this pane on Unix.
    #[cfg(unix)]
    pub dmabuf: Option<Arc<DmabufReceiver>>,
}

pub(super) const MAX_TARGET_HISTORY: usize = 8;
pub(super) type TargetHistoryKey = (u64, u32, u32, u32);

pub(super) fn find_target_history(
    history: &[(TargetHistoryKey, render::TargetHistory)],
    key: TargetHistoryKey,
) -> Option<usize> {
    history.iter().position(|(k, _)| *k == key)
}

pub(super) fn store_target_history(
    history: &mut Vec<(TargetHistoryKey, render::TargetHistory)>,
    hist_idx: Option<usize>,
    key: TargetHistoryKey,
    panes: &[render::PaneSnapshot],
    has_overlay: bool,
    final_layout: u32,
) {
    if let Some(idx) = hist_idx
        && let Some((_, hist)) = history.get_mut(idx)
    {
        hist.panes.clear();
        hist.panes.extend_from_slice(panes);
        hist.had_overlay = has_overlay;
        hist.final_layout = final_layout;
        return;
    }
    if history.len() >= MAX_TARGET_HISTORY {
        history.remove(0);
    }
    history.push((
        key,
        render::TargetHistory {
            panes: panes.to_vec(),
            had_overlay: has_overlay,
            final_layout,
        },
    ));
}

/// Host-visible staging buffer used only by the legacy CPU fallback when GPU shaders aren't available.
struct OverlayStage {
    size: (u32, u32),
    buffer: u64,
    memory: u64,
    mapped: *mut u8,
}

/// The device, its queue, double-buffered command slots, GPU shader compositor, and panes' images.
pub struct Blitter {
    /// Loaded Vulkan loader entry points.
    pub vk: Vk,
    /// Vulkan instance handle.
    pub instance: usize,
    /// Selected Vulkan physical device handle.
    pub phys: usize,
    /// Logical Vulkan device handle.
    pub dev: usize,
    /// Graphics/transfer/present Vulkan queue handle.
    pub queue: usize,
    /// Queue family index of `queue`.
    pub family: u32,
    /// Loaded device-level Vulkan dispatch table.
    pub fx: DeviceFns,
    pool: u64,
    cmds: [usize; FRAMES],
    fences: [u64; FRAMES],
    /// Which frame-in-flight slots have an unwaited submission.
    in_flight: [bool; FRAMES],
    /// Current frame-in-flight slot index (`0..FRAMES`).
    slot: usize,
    mem_types: Vec<u32>,
    panes: Vec<Option<PaneImage>>,
    retired_panes: Vec<PaneImage>,
    #[cfg(unix)]
    dmabuf_ext: DmabufExt,
    #[cfg(unix)]
    host_dmabuf_caps: Option<peerparty_vk_proto::dmabuf::DmabufHostCaps>,
    #[cfg(unix)]
    dmabuf_panes: Vec<Option<DmabufPane>>,
    #[cfg(unix)]
    retired_dmabuf_panes: Vec<DmabufPane>,
    #[cfg(unix)]
    dmabuf_failed: Vec<Option<(usize, u64)>>,
    #[cfg(unix)]
    dmabuf_caps_sent: Vec<Option<std::sync::Weak<DmabufReceiver>>>,
    #[cfg(unix)]
    pending_wait_sems: Vec<(u64, u32)>,
    #[cfg(unix)]
    slot_temp_sems: [Vec<u64>; FRAMES],
    #[cfg(unix)]
    free_temp_sems: Vec<u64>,
    #[cfg(unix)]
    #[expect(clippy::type_complexity, reason = "DMA-BUF release queue entries")]
    slot_releases: [Vec<(Arc<DmabufReceiver>, u64, u32, u8)>; FRAMES],
    #[cfg(unix)]
    wait_sems_scratch: Vec<u64>,
    #[cfg(unix)]
    wait_stages_scratch: Vec<u32>,
    gfx: Option<Gfx>,
    egui: Option<egui::VulkanEgui>,
    overlay_stage: [Option<OverlayStage>; FRAMES],
    /// Per-swapchain-image composite history keyed by `(target, width, height, format)`
    /// for dirty-pane partial compositing via `LOAD_OP_LOAD`.
    target_history: Vec<(TargetHistoryKey, render::TargetHistory)>,
    /// Reusable scratch vectors to avoid per-frame allocations on the render thread.
    barriers_scratch: Vec<ImageBarrier>,
    drawn_scratch: Vec<(usize, bool)>,
    drawn_indices_scratch: Vec<usize>,
    pane_snapshots_scratch: Vec<render::PaneSnapshot>,
    dirty_flags_scratch: Vec<bool>,
    cpu_lut_scratch: Vec<usize>,
    destroy_instance: unsafe extern "system" fn(usize, usize),
}

// SAFETY: `Blitter` owns its Vulkan handles and mapped staging pointers exclusively and is only used from one render thread at a time.
unsafe impl Send for Blitter {}

impl Blitter {
    /// An instance with `instance_exts`, then `surface(instance)` (a window's surface,
    /// 0 for none), and a device on the first physical device with a queue that can
    /// render/transfer and, given a surface, present to it (`can_present`), with
    /// `device_exts`. The surface is handed back with it.
    pub fn new(
        instance_exts: &[&CStr],
        device_exts: &[&CStr],
        surface: impl FnOnce(&Vk, usize) -> u64,
        can_present: impl Fn(&Vk, usize, usize, u32, u64) -> bool,
    ) -> Option<(Blitter, u64)> {
        let vk = Vk::load()?;
        type CreateInstance =
            unsafe extern "system" fn(*const InstanceInfo, usize, *mut usize) -> i32;
        let create_instance = vkfn!(vk.instance_fn(0, c"vkCreateInstance"), CreateInstance)?;
        let exts: Vec<*const c_char> = instance_exts.iter().map(|e| e.as_ptr()).collect();
        let mut instance = 0usize;
        #[cfg(unix)]
        let apis = [(1u32 << 22) | (1u32 << 12), 1u32 << 22];
        #[cfg(not(unix))]
        let apis = [1u32 << 22];
        for api in apis {
            let app = AppInfo {
                s_type: 0,
                next: 0,
                name: c"PeerParty".as_ptr(),
                version: 1,
                engine: std::ptr::null(),
                engine_version: 0,
                api,
            };
            let ii = InstanceInfo {
                s_type: 1,
                next: 0,
                flags: 0,
                app: &app,
                layer_count: 0,
                layers: 0,
                ext_count: exts.len() as u32,
                exts: exts.as_ptr(),
            };
            // SAFETY: `create_instance` is loaded from the Vulkan loader and `ii` / `app` / `exts` remain valid for this call.
            if unsafe { create_instance(&ii, 0, &mut instance) } == 0 && instance != 0 {
                break;
            }
            instance = 0;
        }
        if instance == 0 {
            return None;
        }
        let destroy_instance = vkfn!(
            vk.instance_fn(instance, c"vkDestroyInstance"),
            unsafe extern "system" fn(usize, usize)
        )?;
        let s = surface(&vk, instance);
        Self::with_instance(vk, instance, destroy_instance, s, device_exts, can_present)
            .map(|b| (b, s))
    }

    pub(super) fn with_instance(
        vk: Vk,
        instance: usize,
        destroy_instance: unsafe extern "system" fn(usize, usize),
        surface: u64,
        device_exts: &[&CStr],
        can_present: impl Fn(&Vk, usize, usize, u32, u64) -> bool,
    ) -> Option<Blitter> {
        type DestroySurface = unsafe extern "system" fn(usize, u64, usize);
        struct InitGuard {
            instance: usize,
            surface: u64,
            dev: usize,
            destroy_surface: Option<DestroySurface>,
            destroy_device: Option<PfnDestroyDevice>,
            destroy_instance: unsafe extern "system" fn(usize, usize),
            armed: bool,
        }
        impl Drop for InitGuard {
            fn drop(&mut self) {
                if !self.armed {
                    return;
                }
                // SAFETY: Each handle is destroyed at most once during failed initialization unwind.
                unsafe {
                    if self.dev != 0
                        && let Some(destroy_device) = self.destroy_device
                    {
                        destroy_device(self.dev, 0);
                    }
                    if self.surface != 0
                        && let Some(destroy_surface) = self.destroy_surface
                    {
                        destroy_surface(self.instance, self.surface, 0);
                    }
                    (self.destroy_instance)(self.instance, 0);
                }
            }
        }
        let mut init_guard = InitGuard {
            instance,
            surface,
            dev: 0,
            destroy_surface: (surface != 0)
                .then(|| {
                    vkfn!(
                        vk.instance_fn(instance, c"vkDestroySurfaceKHR"),
                        DestroySurface
                    )
                })
                .flatten(),
            destroy_device: None,
            destroy_instance,
            armed: true,
        };
        type MemProps = unsafe extern "system" fn(usize, *mut u8);
        let mem_props = vkfn!(
            vk.instance_fn(instance, c"vkGetPhysicalDeviceMemoryProperties"),
            MemProps
        )?;
        let (phys, family) =
            Self::pick_physical_device_and_queue(&vk, instance, surface, &can_present)?;
        #[cfg(unix)]
        let CreatedDevice {
            dev,
            mut dmabuf_ext,
            want_ext_sem_fd,
        } = Self::create_device_with_fallback(&vk, instance, phys, family, device_exts)?;
        #[cfg(not(unix))]
        let CreatedDevice { dev } =
            Self::create_device_with_fallback(&vk, instance, phys, family, device_exts)?;
        init_guard.dev = dev;
        let gdpa = vkfn!(
            vk.instance_fn(instance, c"vkGetDeviceProcAddr"),
            PfnGetProcAddr
        )?;
        // SAFETY: `dev` is a valid device handle and `n` is a NUL-terminated C string.
        let d = |n: &CStr| unsafe { gdpa(dev, n.as_ptr()) };
        init_guard.destroy_device = vkfn!(d(c"vkDestroyDevice"), PfnDestroyDevice);
        #[cfg(unix)]
        {
            use peerparty_vk_proto::vk_ffi::{VkImportSemaphoreFdInfoKHR, VkMemoryFdPropertiesKHR};
            type GetMemFdProps =
                unsafe extern "system" fn(usize, u32, i32, *mut VkMemoryFdPropertiesKHR) -> i32;
            type ImportSemFd =
                unsafe extern "system" fn(usize, *const VkImportSemaphoreFdInfoKHR) -> i32;
            if dmabuf_ext.external_memory_fd {
                dmabuf_ext.get_memory_fd_properties =
                    vkfn!(d(c"vkGetMemoryFdPropertiesKHR"), GetMemFdProps);
            }
            if want_ext_sem_fd {
                dmabuf_ext.import_semaphore_fd = vkfn!(d(c"vkImportSemaphoreFdKHR"), ImportSemFd);
            }
        }
        let fx = DeviceFns::load(&d)?;
        let get_queue = vkfn!(d(c"vkGetDeviceQueue"), PfnGetDeviceQueue)?;
        let mut queue = 0usize;
        // SAFETY: `dev` and `family` are valid and queue index 0 was requested in `create_device_with_fallback`.
        unsafe { get_queue(dev, family, 0, &mut queue) };
        if queue == 0 {
            return None;
        }
        let mut props = [0u8; 520];
        // SAFETY: `props` is 520 bytes matching `VkPhysicalDeviceMemoryProperties`.
        unsafe { mem_props(phys, props.as_mut_ptr()) };
        let count = u32::from_le_bytes(props.get(0..4)?.try_into().ok()?).min(32);
        let mem_types = (0..count as usize)
            .filter_map(|i| {
                let start = 4 + i * 8;
                let end = start + 4;
                props
                    .get(start..end)?
                    .try_into()
                    .ok()
                    .map(u32::from_le_bytes)
            })
            .collect();
        let (pool, fences, cmds) = Self::create_sync_and_cmds(&fx, dev, family)?;
        let gfx = Gfx::new(dev, &d);
        #[cfg(unix)]
        let host_dmabuf_caps = query_host_dmabuf_caps(
            &vk,
            instance,
            phys,
            dmabuf_ext.external_memory_fd && dmabuf_ext.external_memory_dma_buf,
            dmabuf_ext.image_drm_format_modifier,
        );
        let egui = gfx.as_ref().and_then(|g| egui::VulkanEgui::new(dev, g));
        init_guard.armed = false;
        Some(Blitter {
            vk,
            instance,
            phys,
            dev,
            queue,
            family,
            fx,
            pool,
            cmds,
            fences,
            in_flight: [false; FRAMES],
            slot: 0,
            mem_types,
            panes: Vec::new(),
            retired_panes: Vec::new(),
            #[cfg(unix)]
            dmabuf_ext,
            #[cfg(unix)]
            host_dmabuf_caps,
            #[cfg(unix)]
            dmabuf_panes: Vec::new(),
            #[cfg(unix)]
            retired_dmabuf_panes: Vec::new(),
            #[cfg(unix)]
            dmabuf_failed: Vec::new(),
            #[cfg(unix)]
            dmabuf_caps_sent: Vec::new(),
            #[cfg(unix)]
            pending_wait_sems: Vec::new(),
            #[cfg(unix)]
            slot_temp_sems: [Vec::new(), Vec::new()],
            #[cfg(unix)]
            free_temp_sems: Vec::new(),
            #[cfg(unix)]
            slot_releases: [Vec::new(), Vec::new()],
            #[cfg(unix)]
            wait_sems_scratch: Vec::with_capacity(8),
            #[cfg(unix)]
            wait_stages_scratch: Vec::with_capacity(8),
            gfx,
            egui,
            overlay_stage: [const { None }; FRAMES],
            target_history: Vec::with_capacity(4),
            barriers_scratch: Vec::with_capacity(8),
            drawn_scratch: Vec::with_capacity(8),
            drawn_indices_scratch: Vec::with_capacity(8),
            pane_snapshots_scratch: Vec::with_capacity(8),
            dirty_flags_scratch: Vec::with_capacity(8),
            cpu_lut_scratch: Vec::new(),
            destroy_instance,
        })
    }

    /// Whether the full-GPU shader compositor pipeline initialized cleanly.
    pub fn has_gpu_compositor(&self) -> bool {
        self.gfx.is_some()
    }

    /// Whether the native Vulkan `egui` UI pipeline initialized cleanly.
    pub fn has_gpu_egui(&self) -> bool {
        self.gfx.is_some() && self.egui.is_some()
    }

    /// Host GPU identity and importable DRM format modifiers for zero-copy DMA-BUF
    /// negotiation (`DmabufMsg::HostCaps`).
    #[cfg(unix)]
    pub fn host_dmabuf_caps(&self) -> Option<peerparty_vk_proto::dmabuf::DmabufHostCaps> {
        self.host_dmabuf_caps.clone()
    }

    /// Borrowed view of [`Self::host_dmabuf_caps`] so callers can skip cloning when unchanged.
    #[cfg(unix)]
    pub fn host_dmabuf_caps_ref(&self) -> &Option<peerparty_vk_proto::dmabuf::DmabufHostCaps> {
        &self.host_dmabuf_caps
    }

    /// Current frame-in-flight slot index (`0..FRAMES`), used by `x11.rs` to pair with
    /// per-slot acquire semaphores.
    pub fn frame_slot(&self) -> usize {
        self.slot
    }

    /// Releases cached `VkImageView`s / `VkFramebuffer`s for swapchain images before the
    /// swapchain is recreated or destroyed.
    pub fn clear_targets(&mut self) {
        let idle = self.wait_all_idle();
        self.target_history.clear();
        if idle && let Some(g) = self.gfx.as_mut() {
            g.clear_targets(self.dev);
        }
    }

    pub(super) fn memory_type(&self, bits: u64, wanted: u32) -> Option<u32> {
        self.mem_types.iter().enumerate().find_map(|(i, &flags)| {
            (i < 64 && bits & (1 << i) != 0 && flags & wanted == wanted).then_some(i as u32)
        })
    }

    pub(super) fn alloc(&self, reqs: [u64; 3], wanted: &[u32]) -> Option<u64> {
        let type_index = wanted.iter().find_map(|w| self.memory_type(reqs[2], *w))?;
        let ma = MemAlloc {
            s_type: 5,
            next: 0,
            size: reqs[0],
            type_index,
        };
        let mut mem = 0u64;
        // SAFETY: `self.dev` is valid and `ma` lives for this call; `type_index` is valid for this physical device.
        (unsafe { (self.fx.alloc_mem)(self.dev, &ma, 0, &mut mem) } == 0).then_some(mem)
    }

    /// An image of `w x h` in `format` (`usage`), in device memory.
    pub(super) fn image_fmt(&self, w: u32, h: u32, format: u32, usage: u32) -> Option<(u64, u64)> {
        let ii = ImageInfo {
            s_type: 14,
            next: 0,
            flags: 0,
            image_type: 1,
            format,
            extent: [w, h, 1],
            mips: 1,
            layers: 1,
            samples: 1,
            tiling: 0,
            usage,
            sharing: 0,
            family_count: 0,
            families: 0,
            initial_layout: 0,
        };
        let mut image = 0u64;
        // SAFETY: `self.dev` is valid and `ii` matches `VkImageCreateInfo`.
        if unsafe { (self.fx.create_image)(self.dev, &ii, 0, &mut image) } != 0 {
            return None;
        }
        let mut reqs = [0u64; 3];
        // SAFETY: `self.dev` and `image` are valid and `reqs` is 24 bytes matching `VkMemoryRequirements`.
        unsafe { (self.fx.image_reqs)(self.dev, image, &mut reqs) };
        let Some(mem) = self.alloc(reqs, &[0x1, 0]) else {
            // SAFETY: `image` was just created and never bound or submitted.
            unsafe { (self.fx.destroy_image)(self.dev, image, 0) };
            return None;
        };
        // SAFETY: `image` and `mem` were just created with matching requirements and are unbound.
        if unsafe { (self.fx.bind_image)(self.dev, image, mem, 0) } != 0 {
            // SAFETY: Destroys `image` and frees `mem` after failed bind; neither was submitted.
            unsafe {
                (self.fx.destroy_image)(self.dev, image, 0);
                (self.fx.free_mem)(self.dev, mem, 0);
            }
            return None;
        }
        Some((image, mem))
    }

    /// An image of `w x h` BGRA (`usage`), in device memory. Adds `COLOR_ATTACHMENT` when
    /// `TRANSFER_DST` is requested so target images work with the GPU render pass too.
    pub fn image(&self, w: u32, h: u32, usage: u32) -> Option<(u64, u64)> {
        let u = if usage & 0x2 != 0 && self.gfx.is_some() {
            usage | 0x10
        } else {
            usage
        };
        self.image_fmt(w, h, B8G8R8A8_UNORM, u)
            .or_else(|| self.image_fmt(w, h, B8G8R8A8_UNORM, usage))
    }

    /// A host-visible, coherent, mapped buffer of `size` bytes (`usage`), cached where
    /// there's such memory (fast for both CPU writes and test readbacks).
    pub fn buffer(&self, size: usize, usage: u32) -> Option<(u64, u64, *mut u8)> {
        let bi = BufferInfo {
            s_type: 12,
            next: 0,
            flags: 0,
            size: size as u64,
            usage,
            sharing: 0,
            family_count: 0,
            families: 0,
        };
        let mut buf = 0u64;
        // SAFETY: `self.dev` is valid and `bi` matches `VkBufferCreateInfo`.
        if unsafe { (self.fx.create_buffer)(self.dev, &bi, 0, &mut buf) } != 0 {
            return None;
        }
        let mut reqs = [0u64; 3];
        // SAFETY: `self.dev` and `buf` are valid and `reqs` is 24 bytes matching `VkMemoryRequirements`.
        unsafe { (self.fx.buffer_reqs)(self.dev, buf, &mut reqs) };
        let Some(mem) = self.alloc(reqs, &[0x2 | 0x4 | 0x8, 0x2 | 0x4]) else {
            // SAFETY: `buf` was just created and never bound or submitted.
            unsafe { (self.fx.destroy_buffer)(self.dev, buf, 0) };
            return None;
        };
        let mut ptr = std::ptr::null_mut();
        // SAFETY: `buf` and `mem` match requirements and `mem` is host-visible and coherent.
        if unsafe {
            (self.fx.bind_buffer)(self.dev, buf, mem, 0) != 0
                || (self.fx.map)(self.dev, mem, 0, u64::MAX, 0, &mut ptr) != 0
        } {
            // SAFETY: Destroys `buf` and frees `mem` after failed bind/map; neither was submitted.
            unsafe {
                (self.fx.destroy_buffer)(self.dev, buf, 0);
                (self.fx.free_mem)(self.dev, mem, 0);
            }
            return None;
        }
        Some((buf, mem, ptr))
    }

    pub(super) fn alloc_staging_pair(&self, size: usize) -> Option<[(u64, u64, *mut u8); FRAMES]> {
        let a = self.buffer(size, 0x1)?;
        let Some(b) = self.buffer(size, 0x1) else {
            // SAFETY: `a` was just allocated by `self.buffer` and has not been submitted.
            unsafe {
                (self.fx.destroy_buffer)(self.dev, a.0, 0);
                (self.fx.free_mem)(self.dev, a.1, 0);
            }
            return None;
        };
        Some([a, b])
    }

    pub(super) fn drop_pane(&self, p: PaneImage) {
        if let Some(g) = self.gfx.as_ref() {
            g.free_image_set(self.dev, p.view, p.set);
        }
        // SAFETY: Caller waited for all in-flight submissions referencing `p`'s image and staging buffers.
        unsafe {
            (self.fx.destroy_image)(self.dev, p.image, 0);
            (self.fx.free_mem)(self.dev, p.image_mem, 0);
            for (buf, mem, _) in p.buffers {
                (self.fx.destroy_buffer)(self.dev, buf, 0);
                (self.fx.free_mem)(self.dev, mem, 0);
            }
        }
    }

    fn finish_slot_egui(&mut self, slot: usize) {
        if let (Some(egui), Some(g)) = (self.egui.as_mut(), self.gfx.as_ref()) {
            egui.finish_slot(slot, self.dev, &self.fx, g);
        }
    }

    /// Waits only for the current frame-in-flight slot (`self.slot`) so CPU staging and
    /// command recording overlap the other slot's GPU execution. Returns `false` if the
    /// fence did not signal within 1 s so callers can re-check shutdown flags instead of
    /// hanging indefinitely on a stalled compositor/swapchain.
    pub fn wait_slot(&mut self) -> bool {
        const FENCE_WAIT_NS: u64 = 1_000_000_000;
        let s = self.slot;
        let (Some(&in_flight), Some(&fence)) = (self.in_flight.get(s), self.fences.get(s)) else {
            return false;
        };
        if in_flight {
            // SAFETY: `self.dev` and `self.fences[s]` are valid handles (`s < FRAMES`).
            let r = unsafe { (self.fx.wait_fences)(self.dev, 1, &fence, 1, FENCE_WAIT_NS) };
            if r != 0 {
                return false;
            }
            if let Some(slot_flag) = self.in_flight.get_mut(s) {
                *slot_flag = false;
            }
            #[cfg(unix)]
            self.finish_slot_dmabuf(s);
            self.finish_slot_egui(s);
        }
        true
    }

    /// Waits for every in-flight submission (used on resize, pane teardown, drop, and tests)
    /// with a bounded per-slot fence timeout so teardown cannot deadlock on a wedged queue.
    pub fn wait(&mut self) {
        const FENCE_WAIT_NS: u64 = 1_000_000_000;
        for s in 0..FRAMES {
            let (Some(&in_flight), Some(&fence)) = (self.in_flight.get(s), self.fences.get(s))
            else {
                continue;
            };
            if in_flight {
                // SAFETY: `self.dev` and `self.fences[s]` are valid handles (`s < FRAMES`).
                let r = unsafe { (self.fx.wait_fences)(self.dev, 1, &fence, 1, FENCE_WAIT_NS) };
                if r == 0 {
                    if let Some(slot_flag) = self.in_flight.get_mut(s) {
                        *slot_flag = false;
                    }
                    #[cfg(unix)]
                    self.finish_slot_dmabuf(s);
                    self.finish_slot_egui(s);
                }
            }
        }
    }

    fn drain_retired_panes(&mut self) {
        for p in std::mem::take(&mut self.retired_panes) {
            self.drop_pane(p);
        }
        #[cfg(unix)]
        for dp in std::mem::take(&mut self.retired_dmabuf_panes) {
            self.drop_dmabuf_pane(dp);
        }
    }

    /// Waits for every in-flight submission; if a fence times out, falls back to
    /// `vkDeviceWaitIdle` so callers can tell whether GPU handles are safe to destroy.
    pub fn wait_all_idle(&mut self) -> bool {
        self.wait();
        if self.in_flight.iter().any(|&f| f) {
            // SAFETY: `self.dev` is a valid Vulkan device handle.
            if unsafe { (self.fx.device_idle)(self.dev) } == 0 {
                for s in 0..FRAMES {
                    if self.in_flight.get(s).copied().unwrap_or(false) {
                        if let Some(slot_flag) = self.in_flight.get_mut(s) {
                            *slot_flag = false;
                        }
                        #[cfg(unix)]
                        self.finish_slot_dmabuf(s);
                        self.finish_slot_egui(s);
                    }
                }
            }
        }
        let idle = !self.in_flight.iter().any(|&f| f);
        if idle {
            self.drain_retired_panes();
        }
        idle
    }

    /// Pane `i`'s images go (its copy left, or it's shown another way).
    pub fn forget(&mut self, i: usize) {
        let has_px = self.panes.get(i).is_some_and(Option::is_some);
        #[cfg(unix)]
        let has_dma = self.dmabuf_panes.get(i).is_some_and(Option::is_some);
        #[cfg(not(unix))]
        let has_dma = false;
        if has_px || has_dma {
            let idle = self.wait_all_idle();
            if let Some(p) = self.panes.get_mut(i).and_then(Option::take) {
                if idle {
                    self.drop_pane(p);
                } else {
                    self.retired_panes.push(p);
                }
            }
            #[cfg(unix)]
            if let Some(dp) = self.dmabuf_panes.get_mut(i).and_then(Option::take) {
                if idle {
                    self.drop_dmabuf_pane(dp);
                } else {
                    self.retired_dmabuf_panes.push(dp);
                }
            }
        }
        #[cfg(unix)]
        if let Some(f) = self.dmabuf_failed.get_mut(i) {
            *f = None;
        }
        #[cfg(unix)]
        if let Some(c) = self.dmabuf_caps_sent.get_mut(i) {
            *c = None;
        }
    }

    /// Copies `image` (BGRA, `w x h`, in TRANSFER_SRC) into `buffer` (integration/unit tests).
    /// Returns `false` if waiting on the current slot or final drain times out.
    #[doc(hidden)]
    pub fn read_back(&mut self, image: u64, w: u32, h: u32, buffer: u64) -> bool {
        if !self.wait_slot() {
            return false;
        }
        let Some(&cmd) = self.cmds.get(self.slot) else {
            return false;
        };
        // SAFETY: `cmd` belongs to the waited slot; `image` and `buffer` are caller-provided valid handles.
        unsafe {
            (self.fx.reset_cmd)(cmd, 0);
            (self.fx.begin)(cmd, &[42, 0, 1, 0]);
            let region = BufferImageCopy::color_2d(0, 0, 0, w, h);
            (self.fx.copy_to_buffer)(cmd, image, TRANSFER_SRC, buffer, 1, &region);
        }
        self.submit(0, 0);
        self.wait();
        !self.in_flight.iter().any(|&f| f)
    }

    /// Destroys a test-allocated `VkImage` and its backing `VkDeviceMemory` (integration tests).
    #[doc(hidden)]
    pub fn destroy_image_and_mem(&self, image: u64, mem: u64) {
        // SAFETY: Test-only helper destroying caller-owned `image` and `mem` after `wait()`.
        unsafe {
            (self.fx.destroy_image)(self.dev, image, 0);
            (self.fx.free_mem)(self.dev, mem, 0);
        }
    }

    /// Destroys a test-allocated `VkBuffer` and its backing `VkDeviceMemory` (integration tests).
    #[doc(hidden)]
    pub fn destroy_buffer_and_mem(&self, buffer: u64, mem: u64) {
        // SAFETY: Test-only helper destroying caller-owned `buffer` and `mem` after `wait()`.
        unsafe {
            (self.fx.destroy_buffer)(self.dev, buffer, 0);
            (self.fx.free_mem)(self.dev, mem, 0);
        }
    }
}

impl Drop for Blitter {
    fn drop(&mut self) {
        self.wait_all_idle();
        // SAFETY: `self.dev` is a valid Vulkan device handle; ensure all work is idle before tearing down Vulkan handles.
        unsafe { (self.fx.device_idle)(self.dev) };
        for p in std::mem::take(&mut self.panes).into_iter().flatten() {
            self.drop_pane(p);
        }
        #[cfg(unix)]
        for dp in std::mem::take(&mut self.dmabuf_panes).into_iter().flatten() {
            self.drop_dmabuf_pane(dp);
        }
        self.drain_retired_panes();
        #[cfg(unix)]
        {
            self.pending_wait_sems.clear();
            for s in 0..FRAMES {
                self.finish_slot_dmabuf(s);
            }
            for sem in self.free_temp_sems.drain(..) {
                // SAFETY: `self.dev` is idle or waited; destroys pooled temporary semaphores once.
                unsafe { (self.fx.destroy_semaphore)(self.dev, sem, 0) };
            }
        }
        if let Some(egui) = self.egui.take()
            && let Some(g) = self.gfx.as_ref()
        {
            egui.destroy(self.dev, Some(&self.fx), g);
        }
        if let Some(g) = self.gfx.take() {
            g.destroy(self.dev, Some(&self.fx));
        }
        let stages = std::mem::replace(&mut self.overlay_stage, [const { None }; FRAMES]);
        for old in stages.into_iter().flatten() {
            self.destroy_overlay_stage(old);
        }
        // SAFETY: All child resources have been destroyed above; destroys fences, pool, device, and instance once on drop.
        unsafe {
            for f in self.fences {
                if f != 0 {
                    (self.fx.destroy_fence)(self.dev, f, 0);
                }
            }
            if self.pool != 0 {
                (self.fx.destroy_pool)(self.dev, self.pool, 0);
            }
            (self.fx.destroy_device)(self.dev, 0);
            (self.destroy_instance)(self.instance, 0);
        }
    }
}
