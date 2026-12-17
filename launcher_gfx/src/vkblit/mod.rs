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
#![cfg_attr(windows, allow(dead_code, unused_imports))]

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
    pub width: u32,
    pub height: u32,
    /// Premultiplied RGBA8 bytes (`width * height * 4`).
    pub rgba: Vec<u8>,
}

/// A pane to draw: where, its source UV crop, Z-order, clockwise 90° rotation, CAS flag, and frames with slot/sequence.
pub struct BlitPane {
    pub dest: PaneRect,
    pub uv: [f32; 4],
    pub z: u8,
    pub rotation: u8,
    pub sharpen: bool,
    pub frames: Option<Arc<PixelFrames>>,
    pub take: Option<(usize, u32)>,
    #[cfg(unix)]
    pub dmabuf: Option<Arc<DmabufReceiver>>,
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
    pub vk: Vk,
    pub instance: usize,
    pub phys: usize,
    pub dev: usize,
    pub queue: usize,
    pub family: u32,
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
    #[cfg(unix)]
    dmabuf_ext: DmabufExt,
    #[cfg(unix)]
    host_dmabuf_caps: Option<peerparty_vk_proto::dmabuf::DmabufHostCaps>,
    #[cfg(unix)]
    dmabuf_panes: Vec<Option<DmabufPane>>,
    #[cfg(unix)]
    dmabuf_failed: Vec<Option<(usize, u32)>>,
    #[cfg(unix)]
    dmabuf_caps_sent: Vec<Option<std::sync::Weak<DmabufReceiver>>>,
    #[cfg(unix)]
    pending_wait_sems: Vec<(u64, u32)>,
    #[cfg(unix)]
    slot_temp_sems: [Vec<u64>; FRAMES],
    #[cfg(unix)]
    free_temp_sems: Vec<u64>,
    #[cfg(unix)]
    slot_releases: [Vec<(Arc<DmabufReceiver>, u32, u8)>; FRAMES],
    #[cfg(unix)]
    wait_sems_scratch: Vec<u64>,
    #[cfg(unix)]
    wait_stages_scratch: Vec<u32>,
    gfx: Option<Gfx>,
    egui: Option<egui::VulkanEgui>,
    overlay_stage: [Option<OverlayStage>; FRAMES],
    /// Per-swapchain-image composite history keyed by `(target, width, height, format)`
    /// for dirty-pane partial compositing via `LOAD_OP_LOAD`.
    target_history: HashMap<(u64, u32, u32, u32), render::TargetHistory>,
    /// Reusable scratch vectors to avoid per-frame allocations on the render thread.
    barriers_scratch: Vec<ImageBarrier>,
    drawn_scratch: Vec<(usize, bool)>,
    pane_snapshots_scratch: Vec<render::PaneSnapshot>,
    dirty_flags_scratch: Vec<bool>,
    destroy_instance: unsafe extern "system" fn(usize, usize),
}

unsafe impl Send for Blitter {}

#[cfg(unix)]
struct ProbedDmabufExts {
    ext_flags: DmabufExt,
    extra_exts: Vec<&'static CStr>,
    has_ext_sem_fd: bool,
}

#[cfg(unix)]
fn probe_dmabuf_device_exts(vk: &Vk, instance: usize, phys: usize) -> ProbedDmabufExts {
    use peerparty_vk_proto::vk_ffi::{VK_MAX_EXTENSION_NAME_SIZE, VkExtensionProperties};
    type EnumDevExts = unsafe extern "system" fn(
        usize,
        *const c_char,
        *mut u32,
        *mut VkExtensionProperties,
    ) -> i32;
    let mut ext_flags = DmabufExt::default();
    let mut extra_exts = Vec::new();
    let mut has_ext_sem_fd = false;
    if let Some(enum_exts) = vkfn!(
        vk.instance_fn(instance, c"vkEnumerateDeviceExtensionProperties"),
        EnumDevExts
    ) {
        let mut ec = 0u32;
        if unsafe { enum_exts(phys, std::ptr::null(), &mut ec, std::ptr::null_mut()) } == 0
            && ec > 0
        {
            let mut props = vec![
                VkExtensionProperties {
                    extension_name: [0; VK_MAX_EXTENSION_NAME_SIZE],
                    spec_version: 0
                };
                ec as usize
            ];
            if unsafe { enum_exts(phys, std::ptr::null(), &mut ec, props.as_mut_ptr()) } == 0 {
                let has = |target: &CStr| {
                    props
                        .iter()
                        .take(ec as usize)
                        .any(|p| unsafe { CStr::from_ptr(p.extension_name.as_ptr()) == target })
                };
                let has_ext_mem = has(c"VK_KHR_external_memory");
                let has_ext_mem_fd = has(c"VK_KHR_external_memory_fd");
                let has_dma_buf = has(c"VK_EXT_external_memory_dma_buf");
                let has_fmt_list = has(c"VK_KHR_image_format_list");
                let has_drm_mod = has(c"VK_EXT_image_drm_format_modifier");
                has_ext_sem_fd = has(c"VK_KHR_external_semaphore_fd");

                if has_ext_mem {
                    extra_exts.push(c"VK_KHR_external_memory");
                }
                if has_ext_mem_fd {
                    extra_exts.push(c"VK_KHR_external_memory_fd");
                    ext_flags.external_memory_fd = true;
                }
                if has_dma_buf {
                    extra_exts.push(c"VK_EXT_external_memory_dma_buf");
                    ext_flags.external_memory_dma_buf = true;
                }
                if has_dma_buf && has_drm_mod && has_fmt_list {
                    extra_exts.push(c"VK_KHR_image_format_list");
                    extra_exts.push(c"VK_EXT_image_drm_format_modifier");
                    ext_flags.image_drm_format_modifier = true;
                }
                if has_ext_sem_fd {
                    extra_exts.push(c"VK_KHR_external_semaphore_fd");
                }
            }
        }
    }
    ProbedDmabufExts {
        ext_flags,
        extra_exts,
        has_ext_sem_fd,
    }
}

/// Probes the default Linux graphics physical device's DMA-BUF import capabilities
/// without opening a window surface, so `DmabufReceiver` sockets can advertise
/// `DmabufMsg::HostCaps` immediately to early-connecting game processes before the
/// compositor window finishes opening.
#[cfg(unix)]
pub fn probe_host_dmabuf_caps() -> Option<peerparty_vk_proto::dmabuf::DmabufHostCaps> {
    let vk = Vk::load()?;
    type CreateInstance = unsafe extern "system" fn(*const InstanceInfo, usize, *mut usize) -> i32;
    let create_instance = vkfn!(vk.instance_fn(0, c"vkCreateInstance"), CreateInstance)?;
    let mut instance = 0usize;
    let apis = [(1u32 << 22) | (1u32 << 12), 1u32 << 22];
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
            ext_count: 0,
            exts: std::ptr::null(),
        };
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
    struct InstanceGuard {
        instance: usize,
        destroy: unsafe extern "system" fn(usize, usize),
    }
    impl Drop for InstanceGuard {
        fn drop(&mut self) {
            unsafe { (self.destroy)(self.instance, 0) };
        }
    }
    let _guard = InstanceGuard {
        instance,
        destroy: destroy_instance,
    };

    type Enumerate = unsafe extern "system" fn(usize, *mut u32, *mut usize) -> i32;
    type Families = unsafe extern "system" fn(usize, *mut u32, *mut [u32; 6]);
    let enumerate = vkfn!(
        vk.instance_fn(instance, c"vkEnumeratePhysicalDevices"),
        Enumerate
    )?;
    let families = vkfn!(
        vk.instance_fn(instance, c"vkGetPhysicalDeviceQueueFamilyProperties"),
        Families
    )?;
    let mut n = 0u32;
    unsafe { enumerate(instance, &mut n, std::ptr::null_mut()) };
    if n == 0 {
        return None;
    }
    let mut physs = vec![0usize; n as usize];
    unsafe { enumerate(instance, &mut n, physs.as_mut_ptr()) };
    let phys = physs.iter().take(n as usize).copied().find(|&p| {
        let mut fc = 0u32;
        unsafe { families(p, &mut fc, std::ptr::null_mut()) };
        if fc == 0 {
            return false;
        }
        let mut props = vec![[0u32; 6]; fc as usize];
        unsafe { families(p, &mut fc, props.as_mut_ptr()) };
        (0..fc).any(|f| props[f as usize][0] & 1 != 0)
    })?;

    let probed = probe_dmabuf_device_exts(&vk, instance, phys);
    query_host_dmabuf_caps(
        &vk,
        instance,
        phys,
        probed.ext_flags.external_memory_fd && probed.ext_flags.external_memory_dma_buf,
        probed.ext_flags.image_drm_format_modifier,
    )
}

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
        type Enumerate = unsafe extern "system" fn(usize, *mut u32, *mut usize) -> i32;
        type Families = unsafe extern "system" fn(usize, *mut u32, *mut [u32; 6]);
        type MemProps = unsafe extern "system" fn(usize, *mut u8);
        let enumerate = vkfn!(
            vk.instance_fn(instance, c"vkEnumeratePhysicalDevices"),
            Enumerate
        )?;
        let families = vkfn!(
            vk.instance_fn(instance, c"vkGetPhysicalDeviceQueueFamilyProperties"),
            Families
        )?;
        let mem_props = vkfn!(
            vk.instance_fn(instance, c"vkGetPhysicalDeviceMemoryProperties"),
            MemProps
        )?;
        let mut n = 0u32;
        unsafe { enumerate(instance, &mut n, std::ptr::null_mut()) };
        let mut physs = vec![0usize; n as usize];
        unsafe { enumerate(instance, &mut n, physs.as_mut_ptr()) };
        let (phys, family) = physs.iter().take(n as usize).find_map(|&p| {
            let mut fc = 0u32;
            unsafe { families(p, &mut fc, std::ptr::null_mut()) };
            let mut props = vec![[0u32; 6]; fc as usize];
            unsafe { families(p, &mut fc, props.as_mut_ptr()) };
            (0..fc)
                .find(|&f| {
                    props[f as usize][0] & 1 != 0 && can_present(&vk, instance, p, f, surface)
                })
                .map(|f| (p, f))
        })?;
        let priority = 1.0f32;
        let qi = QueueInfo {
            s_type: 2,
            next: 0,
            flags: 0,
            family,
            count: 1,
            priorities: &priority,
        };
        let base_exts: Vec<*const c_char> = device_exts.iter().map(|e| e.as_ptr()).collect();
        #[cfg(unix)]
        let (mut dmabuf_ext, mut exts, mut want_ext_sem_fd) = {
            let probed = probe_dmabuf_device_exts(&vk, instance, phys);
            let mut all_exts = base_exts.clone();
            for ext in probed.extra_exts {
                if !device_exts.contains(&ext) {
                    all_exts.push(ext.as_ptr());
                }
            }
            (probed.ext_flags, all_exts, probed.has_ext_sem_fd)
        };
        #[cfg(not(unix))]
        let exts = base_exts;
        let di = DeviceInfo {
            s_type: 3,
            next: 0,
            flags: 0,
            queue_count: 1,
            queues: &qi,
            layer_count: 0,
            layers: 0,
            ext_count: exts.len() as u32,
            exts: exts.as_ptr(),
            features: 0,
        };
        type CreateDevice =
            unsafe extern "system" fn(usize, *const DeviceInfo, usize, *mut usize) -> i32;
        let create_device = vkfn!(vk.instance_fn(instance, c"vkCreateDevice"), CreateDevice)?;
        let mut dev = 0usize;
        if unsafe { create_device(phys, &di, 0, &mut dev) } != 0 || dev == 0 {
            #[cfg(unix)]
            if exts.len() > base_exts.len() {
                exts = base_exts;
                dmabuf_ext = DmabufExt::default();
                want_ext_sem_fd = false;
                let di_base = DeviceInfo {
                    s_type: 3,
                    next: 0,
                    flags: 0,
                    queue_count: 1,
                    queues: &qi,
                    layer_count: 0,
                    layers: 0,
                    ext_count: exts.len() as u32,
                    exts: exts.as_ptr(),
                    features: 0,
                };
                if unsafe { create_device(phys, &di_base, 0, &mut dev) } != 0 || dev == 0 {
                    return None;
                }
            } else {
                return None;
            }
            #[cfg(not(unix))]
            return None;
        }
        init_guard.dev = dev;
        let gdpa = vkfn!(
            vk.instance_fn(instance, c"vkGetDeviceProcAddr"),
            PfnGetProcAddr
        )?;
        let d = |n: &CStr| unsafe { gdpa(dev, n.as_ptr()) };
        init_guard.destroy_device = vkfn!(d(c"vkDestroyDevice"), PfnDestroyDevice);
        #[cfg(unix)]
        {
            if dmabuf_ext.external_memory_fd {
                dmabuf_ext.get_memory_fd_properties = vkfn!(d(c"vkGetMemoryFdPropertiesKHR"), _);
            }
            if want_ext_sem_fd {
                dmabuf_ext.import_semaphore_fd = vkfn!(d(c"vkImportSemaphoreFdKHR"), _);
            }
        }
        let fx = DeviceFns::load(&d)?;
        let get_queue = vkfn!(d(c"vkGetDeviceQueue"), PfnGetDeviceQueue)?;
        let mut queue = 0usize;
        unsafe { get_queue(dev, family, 0, &mut queue) };
        let mut props = [0u8; 520];
        unsafe { mem_props(phys, props.as_mut_ptr()) };
        let count = u32::from_le_bytes(props[0..4].try_into().ok()?).min(32);
        let mem_types = (0..count as usize)
            .map(|i| u32::from_le_bytes(props[4 + i * 8..8 + i * 8].try_into().unwrap()))
            .collect();
        let mut pool = 0u64;
        let mut fences = [0u64; FRAMES];
        let mut cmds = [0usize; FRAMES];
        let pool_info: [usize; 3] = [39, 0, 0x2 | (family as usize) << 32];
        let fence_info: [usize; 3] = [8, 0, 1];
        if unsafe { (fx.create_pool)(dev, &pool_info, 0, &mut pool) } != 0 {
            return None;
        }
        for fence in &mut fences {
            if unsafe { (fx.create_fence)(dev, &fence_info, 0, fence) } != 0 {
                unsafe {
                    for f in fences {
                        if f != 0 {
                            (fx.destroy_fence)(dev, f, 0);
                        }
                    }
                    (fx.destroy_pool)(dev, pool, 0);
                }
                return None;
            }
        }
        let ai = AllocInfo {
            s_type: 40,
            next: 0,
            pool,
            level: 0,
            count: FRAMES as u32,
        };
        if unsafe { (fx.alloc_cmd)(dev, &ai, cmds.as_mut_ptr()) } != 0 {
            unsafe {
                for f in fences {
                    (fx.destroy_fence)(dev, f, 0);
                }
                (fx.destroy_pool)(dev, pool, 0);
            }
            return None;
        }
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
            #[cfg(unix)]
            dmabuf_ext,
            #[cfg(unix)]
            host_dmabuf_caps,
            #[cfg(unix)]
            dmabuf_panes: Vec::new(),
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
            target_history: HashMap::new(),
            barriers_scratch: Vec::with_capacity(8),
            drawn_scratch: Vec::with_capacity(8),
            pane_snapshots_scratch: Vec::with_capacity(8),
            dirty_flags_scratch: Vec::with_capacity(8),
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

    /// Current frame-in-flight slot index (`0..FRAMES`), used by `x11.rs` to pair with
    /// per-slot acquire semaphores.
    pub fn frame_slot(&self) -> usize {
        self.slot
    }

    /// Releases cached `VkImageView`s / `VkFramebuffer`s for swapchain images before the
    /// swapchain is recreated or destroyed.
    pub fn clear_targets(&mut self) {
        self.wait();
        self.target_history.clear();
        if let Some(g) = self.gfx.as_mut() {
            g.clear_targets(self.dev);
        }
    }

    pub(super) fn memory_type(&self, bits: u64, wanted: u32) -> Option<u32> {
        (0..self.mem_types.len() as u32)
            .find(|&i| bits & (1 << i) != 0 && self.mem_types[i as usize] & wanted == wanted)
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
        if unsafe { (self.fx.create_image)(self.dev, &ii, 0, &mut image) } != 0 {
            return None;
        }
        let mut reqs = [0u64; 3];
        unsafe { (self.fx.image_reqs)(self.dev, image, &mut reqs) };
        let Some(mem) = self.alloc(reqs, &[0x1, 0]) else {
            unsafe { (self.fx.destroy_image)(self.dev, image, 0) };
            return None;
        };
        if unsafe { (self.fx.bind_image)(self.dev, image, mem, 0) } != 0 {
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
    #[cfg_attr(not(test), allow(dead_code))]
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
        if unsafe { (self.fx.create_buffer)(self.dev, &bi, 0, &mut buf) } != 0 {
            return None;
        }
        let mut reqs = [0u64; 3];
        unsafe { (self.fx.buffer_reqs)(self.dev, buf, &mut reqs) };
        let Some(mem) = self.alloc(reqs, &[0x2 | 0x4 | 0x8, 0x2 | 0x4]) else {
            unsafe { (self.fx.destroy_buffer)(self.dev, buf, 0) };
            return None;
        };
        let mut ptr = std::ptr::null_mut();
        if unsafe {
            (self.fx.bind_buffer)(self.dev, buf, mem, 0) != 0
                || (self.fx.map)(self.dev, mem, 0, u64::MAX, 0, &mut ptr) != 0
        } {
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
        if self.in_flight[s] {
            let r =
                unsafe { (self.fx.wait_fences)(self.dev, 1, &self.fences[s], 1, FENCE_WAIT_NS) };
            if r != 0 {
                return false;
            }
            self.in_flight[s] = false;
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
            if self.in_flight[s] {
                let r = unsafe {
                    (self.fx.wait_fences)(self.dev, 1, &self.fences[s], 1, FENCE_WAIT_NS)
                };
                if r == 0 {
                    self.in_flight[s] = false;
                    #[cfg(unix)]
                    self.finish_slot_dmabuf(s);
                    self.finish_slot_egui(s);
                }
            }
        }
    }

    /// Pane `i`'s images go (its copy left, or it's shown another way).
    pub fn forget(&mut self, i: usize) {
        let has_px = self.panes.get(i).is_some_and(Option::is_some);
        #[cfg(unix)]
        let has_dma = self.dmabuf_panes.get(i).is_some_and(Option::is_some);
        #[cfg(not(unix))]
        let has_dma = false;
        if has_px || has_dma {
            self.wait();
            if let Some(p) = self.panes.get_mut(i).and_then(Option::take) {
                self.drop_pane(p);
            }
            #[cfg(unix)]
            if let Some(dp) = self.dmabuf_panes.get_mut(i).and_then(Option::take) {
                dp.receiver.set_imported(false);
                self.drop_dmabuf_pane(dp);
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
    #[doc(hidden)]
    pub fn read_back(&mut self, image: u64, w: u32, h: u32, buffer: u64) {
        self.wait_slot();
        let cmd = self.cmds[self.slot];
        unsafe {
            (self.fx.reset_cmd)(cmd, 0);
            (self.fx.begin)(cmd, &[42, 0, 1, 0]);
            let region = BufferImageCopy::color_2d(0, 0, 0, w, h);
            (self.fx.copy_to_buffer)(cmd, image, TRANSFER_SRC, buffer, 1, &region);
        }
        self.submit(0, 0);
        self.wait();
    }

    /// Destroys a test-allocated `VkImage` and its backing `VkDeviceMemory` (integration tests).
    #[doc(hidden)]
    pub fn destroy_image_and_mem(&self, image: u64, mem: u64) {
        unsafe {
            (self.fx.destroy_image)(self.dev, image, 0);
            (self.fx.free_mem)(self.dev, mem, 0);
        }
    }

    /// Destroys a test-allocated `VkBuffer` and its backing `VkDeviceMemory` (integration tests).
    #[doc(hidden)]
    pub fn destroy_buffer_and_mem(&self, buffer: u64, mem: u64) {
        unsafe {
            (self.fx.destroy_buffer)(self.dev, buffer, 0);
            (self.fx.free_mem)(self.dev, mem, 0);
        }
    }
}

impl Drop for Blitter {
    fn drop(&mut self) {
        self.wait();
        if !self.in_flight.iter().any(|&f| f) {
            unsafe { (self.fx.device_idle)(self.dev) };
        }
        for p in std::mem::take(&mut self.panes).into_iter().flatten() {
            self.drop_pane(p);
        }
        #[cfg(unix)]
        {
            for dp in std::mem::take(&mut self.dmabuf_panes).into_iter().flatten() {
                dp.receiver.set_imported(false);
                self.drop_dmabuf_pane(dp);
            }
            self.pending_wait_sems.clear();
            for s in 0..FRAMES {
                self.finish_slot_dmabuf(s);
            }
            for sem in self.free_temp_sems.drain(..) {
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
        for i in 0..FRAMES {
            if let Some(old) = self.overlay_stage[i].take() {
                self.destroy_overlay_stage(old);
            }
        }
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
