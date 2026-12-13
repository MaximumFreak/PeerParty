//! Vulkan games. Vulkan has no single present function to patch (games fetch the
//! driver's through `vkGetDeviceProcAddr`), so the loader's `vkGetDeviceProcAddr` and
//! `vkGetInstanceProcAddr` hand out PeerParty's versions of the few functions it needs,
//! and the loader's own exports of those are patched too:
//!
//! - `vkCreateDevice` / `vkGetDeviceQueue(2)`: which physical device and queue family each
//!   device and queue belong to.
//! - `vkCreateSwapchainKHR`: notes the images' format and size, and makes sure their
//!   usage includes COLOR_ATTACHMENT (every surface supports it) so the overlay can be
//!   drawn into them.
//! - `vkDestroySwapchainKHR`: PeerParty's views and framebuffers of its images go first.
//! - `vkDestroyDevice`: everything PeerParty made on the device goes first (after the
//!   device is idle), and the thread publishing its copies ends.
//! - `vkCreateWin32SurfaceKHR`: which window each surface is of, so a swap chain's window
//!   is known: reported with the viewport, and a translation layer's (DXVK, Zink) frames
//!   are drawn into and copied here rather than by the hooks of the API above, from its
//!   first frame (`presents_to`).
//! - `vkQueuePresentKHR`: with the overlay showing, a small command buffer uploads the
//!   frame (when it changed) into a texture and draws it over the image being presented
//!   as one quad with premultiplied-alpha blending, like the other APIs: the dimmed
//!   background and rounded corners included. It waits on the game's semaphores and
//!   signals its own, which the real present then waits on.
//!
//! The shaders are Dear ImGui's precompiled SPIR-V (vkshaders.rs): this build has no
//! shader compiler. HDR swap chains take PeerParty's own, generated the same way ahead of
//! time (tools/vk_shaders.py): an scRGB one gets the frame in linear light at SDR white,
//! an HDR10 one PQ-encoded BT.2020, as the Direct3D overlay draws them (d3d11.rs).
//!
//! These hooks go in when the game loads vulkan-1.dll (with the overlay on), because a
//! game creates its swap chain once, at start-up; until the overlay shows, each costs a
//! lookup or a flag check.
//!
//! A split-screen copy whose frames the session's window draws (vkcapture.rs) also gets:
//! the extensions for importing shared textures added to its device, TRANSFER_SRC added
//! to its swap chains' usage, and the loader's exports of these functions patched too
//! (for games that call them directly rather than through the lookups).

use peerparty_base::sync::RwLock;
use peerparty_base::sync::traced::Mutex;
use std::collections::HashMap;
use std::ffi::{CStr, c_char};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, OnceLock};

use retour::GenericDetour;

use super::{com, frame, vkshaders};

#[path = "../vkcapture.rs"]
mod vkcapture;
use crate::log;
use crate::sys::hook::with_lock;

mod ffi;
mod gfx;
mod hooks;
mod virtual_swapchain;
#[cfg(test)]
pub(super) mod test_vk {
    use std::ffi::CStr;

    use super::{Funcs, GetProc, GetQueue, com, funcs_with};

    #[repr(C)]
    pub(super) struct AppInfo {
        pub s_type: u32,
        pub next: usize,
        pub name: usize,
        pub version: u32,
        pub engine: usize,
        pub engine_version: u32,
        pub api: u32,
    }

    #[repr(C)]
    pub(super) struct InstanceInfo {
        pub s_type: u32,
        pub next: usize,
        pub flags: u32,
        pub app: *const AppInfo,
        pub layer_count: u32,
        pub layers: usize,
        pub ext_count: u32,
        pub exts: usize,
    }

    #[repr(C)]
    pub(super) struct QueueInfo {
        pub s_type: u32,
        pub next: usize,
        pub flags: u32,
        pub family: u32,
        pub count: u32,
        pub priorities: *const f32,
    }

    #[repr(C)]
    pub(super) struct DeviceInfo {
        pub s_type: u32,
        pub next: usize,
        pub flags: u32,
        pub queue_count: u32,
        pub queues: *const QueueInfo,
        pub layer_count: u32,
        pub layers: usize,
        pub ext_count: u32,
        pub exts: usize,
        pub features: usize,
    }

    pub(super) struct TestInstance {
        pub module: windows_sys::Win32::Foundation::HMODULE,
        pub gipa: GetProc,
        pub inst: usize,
        pub phys: usize,
        pub family: u32,
    }

    impl TestInstance {
        pub(super) fn open(api: u32) -> Option<Self> {
            let module = com::load("vulkan-1.dll");
            let gipa: GetProc =
                unsafe { std::mem::transmute(com::proc(module, c"vkGetInstanceProcAddr")?) };
            let ip = |inst: usize, n: &CStr| unsafe { gipa(inst, n.as_ptr()) };
            type CreateInstance =
                unsafe extern "system" fn(*const InstanceInfo, usize, *mut usize) -> i32;
            let create_instance: CreateInstance =
                unsafe { std::mem::transmute(ip(0, c"vkCreateInstance")) };
            let app = AppInfo {
                s_type: 0,
                next: 0,
                name: 0,
                version: 0,
                engine: 0,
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
                exts: 0,
            };
            let mut inst = 0usize;
            if unsafe { create_instance(&ii, 0, &mut inst) } != 0 {
                eprintln!("no Vulkan instance: skipped");
                return None;
            }
            type Enumerate = unsafe extern "system" fn(usize, *mut u32, *mut usize) -> i32;
            let enumerate: Enumerate =
                unsafe { std::mem::transmute(ip(inst, c"vkEnumeratePhysicalDevices")) };
            let mut n = 1u32;
            let mut phys = 0usize;
            unsafe { enumerate(inst, &mut n, &mut phys) };
            if phys == 0 {
                eprintln!("no Vulkan device: skipped");
                return None;
            }
            type Families = unsafe extern "system" fn(usize, *mut u32, *mut [u32; 6]);
            let families: Families = unsafe {
                std::mem::transmute(ip(inst, c"vkGetPhysicalDeviceQueueFamilyProperties"))
            };
            let mut fc = 0u32;
            unsafe { families(phys, &mut fc, std::ptr::null_mut()) };
            let mut props = vec![[0u32; 6]; fc as usize];
            unsafe { families(phys, &mut fc, props.as_mut_ptr()) };
            let family = props
                .iter()
                .position(|p| p[0] & 1 != 0)
                .expect("a graphics queue") as u32;
            Some(Self {
                module,
                gipa,
                inst,
                phys,
                family,
            })
        }

        pub(super) fn ip(&self, n: &CStr) -> usize {
            unsafe { (self.gipa)(self.inst, n.as_ptr()) }
        }

        pub(super) fn create_device<T>(&self, info: &T) -> (usize, usize, GetProc, Funcs) {
            type CreateDev =
                unsafe extern "system" fn(usize, *const std::ffi::c_void, usize, *mut usize) -> i32;
            let create_dev: CreateDev = unsafe { std::mem::transmute(self.ip(c"vkCreateDevice")) };
            let mut dev = 0usize;
            assert_eq!(
                unsafe { create_dev(self.phys, (info as *const T).cast(), 0, &mut dev) },
                0
            );
            let gdpa: GetProc = unsafe { std::mem::transmute(self.ip(c"vkGetDeviceProcAddr")) };
            let dp = |n: &CStr| unsafe { gdpa(dev, n.as_ptr()) };
            let fx = funcs_with(dp, self.module).expect("device functions");
            let get_queue: GetQueue = unsafe { std::mem::transmute(dp(c"vkGetDeviceQueue")) };
            let mut queue = 0usize;
            unsafe { get_queue(dev, self.family, 0, &mut queue) };
            (dev, queue, gdpa, fx)
        }
    }
}

#[cfg(test)]
mod tests;

use ffi::*;
use gfx::*;
use hooks::*;
pub use hooks::{presented_recently, presents_anywhere, presents_to};

struct Swap {
    /// The device it was made on.
    dev: usize,
    format: u32,
    /// Its `VkColorSpaceKHR`.
    color_space: u32,
    width: u32,
    height: u32,
    /// Its images can be drawn into (COLOR_ATTACHMENT).
    drawable: bool,
    /// Its images can be copied from (TRANSFER_SRC).
    capturable: bool,
    images: Vec<u64>,
    /// Per image: PeerParty's view of it and framebuffer (0 until first drawn into).
    targets: Vec<(u64, u64)>,
}

impl Swap {
    fn new(dev: usize, info: &SwapchainInfo) -> Swap {
        Swap {
            dev,
            format: info.format,
            color_space: info.color_space,
            width: info.width,
            height: info.height,
            drawable: info.usage & 0x10 != 0,
            capturable: info.usage & 0x1 != 0,
            images: Vec::new(),
            targets: Vec::new(),
        }
    }
}

/// Per device: what drawing needs.
struct Dev {
    phys: usize,
    funcs: Option<Funcs>,
    /// Queue family -> command pool, ring of (command buffer, fence, semaphore).
    pools: HashMap<u32, (u64, Vec<(usize, u64, u64)>, usize)>,
    gfx: Option<Gfx>,
    /// Its frames for the session's window, when it can import shared textures.
    capture: Option<vkcapture::VkCapture>,
    /// Its queue families' `VkQueueFlags` (read the first time they're needed).
    families: Vec<u32>,
    /// First `flags == 0` queue family requested in `vkCreateDevice` (safe for `vkGetDeviceQueue`).
    default_queue_family: Option<u32>,
}

unsafe impl Send for Dev {}

impl Dev {
    fn new(phys: usize, capture: Option<vkcapture::VkCapture>) -> Dev {
        Dev {
            phys,
            funcs: None,
            pools: HashMap::new(),
            gfx: None,
            capture,
            families: Vec::new(),
            default_queue_family: None,
        }
    }

    /// Queue family `family`'s `VkQueueFlags` (0 when not known).
    fn family_flags(&mut self, family: u32) -> u32 {
        if self.families.is_empty() {
            type Families = unsafe extern "system" fn(usize, *mut u32, *mut [u32; 6]);
            if let Some(f) = com::proc(module(), c"vkGetPhysicalDeviceQueueFamilyProperties") {
                let f: Families = unsafe { std::mem::transmute(f) };
                let mut n = 0u32;
                unsafe { f(self.phys, &mut n, std::ptr::null_mut()) };
                let mut props = vec![[0u32; 6]; n as usize];
                unsafe { f(self.phys, &mut n, props.as_mut_ptr()) };
                self.families = props.iter().take(n as usize).map(|p| p[0]).collect();
            }
        }
        self.families.get(family as usize).copied().unwrap_or(0)
    }

    /// Everything PeerParty made on the device (`dev`, idle), and the views of `swaps`'
    /// images; the copies' thread ends first.
    fn destroy(
        mut self,
        dev: usize,
        swaps: Vec<Swap>,
        virtual_swaps: Vec<virtual_swapchain::VirtualSwapchain>,
    ) {
        let Some(fx) = self.funcs.take() else {
            // Nothing drawn or copied: nothing of PeerParty's on the device.
            return;
        };
        unsafe { (fx.device_wait_idle)(dev) };
        if let Some(mut c) = self.capture.take() {
            c.destroy(&fx, dev);
        }
        for s in swaps {
            destroy_targets(&fx, dev, s.targets);
        }
        for v in virtual_swaps {
            v.destroy(&fx, dev);
        }
        for (_, (pool, ring, _)) in self.pools.drain() {
            destroy_ring(&fx, dev, pool, ring);
        }
        if let Some(g) = self.gfx.take() {
            g.destroy(&fx, dev);
        }
    }
}

/// PeerParty's views and framebuffers of a swap chain's images.
fn destroy_targets(fx: &Funcs, dev: usize, targets: Vec<(u64, u64)>) {
    for (view, fb) in targets {
        unsafe {
            (fx.destroy_framebuffer)(dev, fb, 0);
            (fx.destroy_view)(dev, view, 0);
        }
    }
}

#[derive(Default)]
struct World {
    devices: HashMap<usize, Dev>,
    queues: HashMap<usize, (usize, u32)>,
    swaps: HashMap<u64, Swap>,
    virtual_swaps: HashMap<u64, virtual_swapchain::VirtualSwapchain>,
}

static WORLD: LazyLock<Mutex<World>> =
    LazyLock::new(|| Mutex::new("video.vk.world", World::default()));

pub fn install() -> bool {
    // The real work happened at load (`loaded`); this only says whether it did.
    GET_DEVICE_PROC.get().is_some()
}

/// The module whose Vulkan functions get hooked: vulkan-1.dll on Windows; under Wine its
/// winevulkan.dll, which vulkan-1.dll's functions forward to and which DXVK and VKD3D load
/// themselves (so a Direct3D game's frames are seen there too).
pub(super) fn module() -> windows_sys::Win32::Foundation::HMODULE {
    if crate::sys::wine::is_wine() {
        let w = com::module("winevulkan.dll");
        if !w.is_null() {
            return w;
        }
    }
    com::module("vulkan-1.dll")
}

/// Hooks going in (`loaded` from a load notification and from the session's thread at
/// once go in one after the other).
static LOADING: Mutex<()> = Mutex::new("video.vk.loading", ());
static EXPORTS_PATCHED: AtomicBool = AtomicBool::new(false);

/// The present hooks are wanted with vulkan-1.dll (or winevulkan.dll under Wine) loaded.
/// The hooks go in once; the loader's other exports too once capture is wanted.
pub fn loaded() {
    let _one = crate::sys::lock(&LOADING);
    install_now();
}

/// The game loaded vulkan-1.dll, or winevulkan.dll under Wine (watch.rs, under the loader
/// lock), with the overlay on or capture wanted: as `loaded`, but left to the thread that
/// is putting the hooks in already, if one is (it may need the loader lock this thread
/// holds, to load winevulkan.dll).
pub fn loaded_in_loader() {
    let Some(_one) = LOADING.try_lock() else {
        return;
    };
    install_now();
}

fn install_now() {
    if GET_DEVICE_PROC.get().is_some() {
        if super::capture::wanted() && !EXPORTS_PATCHED.swap(true, Ordering::AcqRel) {
            patch_exports(module());
        }
        return;
    }
    if crate::sys::wine::is_wine() && com::module("winevulkan.dll").is_null() {
        // vulkan-1.dll came first: what it forwards to, now, so both are seen.
        com::load("winevulkan.dll");
    }
    let m = module();
    if m.is_null() {
        return;
    }
    let (Some(gdpa), Some(gipa)) = (
        com::proc(m, c"vkGetDeviceProcAddr"),
        com::proc(m, c"vkGetInstanceProcAddr"),
    ) else {
        return;
    };
    {
        let mut r = REAL.write();
        r.create_device = com::proc(m, c"vkCreateDevice").unwrap_or(0);
        r.get_queue = com::proc(m, c"vkGetDeviceQueue").unwrap_or(0);
        r.get_queue2 = com::proc(m, c"vkGetDeviceQueue2").unwrap_or(0);
        r.create_swapchain = com::proc(m, c"vkCreateSwapchainKHR").unwrap_or(0);
        r.destroy_swapchain = com::proc(m, c"vkDestroySwapchainKHR").unwrap_or(0);
        r.get_swapchain_images = com::proc(m, c"vkGetSwapchainImagesKHR").unwrap_or(0);
        r.acquire_next_image = com::proc(m, c"vkAcquireNextImageKHR").unwrap_or(0);
        r.acquire_next_image2 = com::proc(m, c"vkAcquireNextImage2KHR").unwrap_or(0);
        r.present = com::proc(m, c"vkQueuePresentKHR").unwrap_or(0);
        r.queue_submit = com::proc(m, c"vkQueueSubmit").unwrap_or(0);
        r.queue_submit2 = com::proc(m, c"vkQueueSubmit2").unwrap_or(0);
        r.queue_submit2_khr = com::proc(m, c"vkQueueSubmit2KHR").unwrap_or(0);
        r.destroy_device = com::proc(m, c"vkDestroyDevice").unwrap_or(0);
        r.create_surface = com::proc(m, c"vkCreateWin32SurfaceKHR").unwrap_or(0);
        r.get_mem_props2 = com::proc(m, c"vkGetPhysicalDeviceMemoryProperties2").unwrap_or(0);
        r.get_mem_props2_khr =
            com::proc(m, c"vkGetPhysicalDeviceMemoryProperties2KHR").unwrap_or(0);
    }
    // The surface export always: a game calling it directly still has its windows known.
    let surface_addr = com::proc(m, c"vkCreateWin32SurfaceKHR");
    let surface = with_lock(|| {
        patch(
            &X_CREATE_SURFACE,
            surface_addr,
            create_surface_export as CreateSurface,
        )
    });
    if surface == 0 {
        log!(
            "present: Vulkan's vkCreateWin32SurfaceKHR export not patched (a surface made through it has no window known)"
        );
    }
    if super::vram::share().is_some() {
        let mem_props2_addr = com::proc(m, c"vkGetPhysicalDeviceMemoryProperties2");
        let _ = with_lock(|| {
            patch(
                &X_GET_MEM_PROPS2,
                mem_props2_addr,
                get_mem_props2_export as GetMemProps2,
            )
        });
    }
    if super::capture::wanted() && !EXPORTS_PATCHED.swap(true, Ordering::AcqRel) {
        patch_exports(m);
    }
    let ok = with_lock(|| {
        let mut n = 0;
        for (slot, addr, detour) in [
            (&GET_DEVICE_PROC, gdpa, get_device_proc as GetProc),
            (&GET_INSTANCE_PROC, gipa, get_instance_proc as GetProc),
        ] {
            let target: GetProc = unsafe { std::mem::transmute(addr) };
            if let Ok(h) = unsafe { GenericDetour::new(target, detour) } {
                let _ = slot.set(h);
                n += usize::from(
                    crate::sys::hook::frozen(addr, || unsafe { slot.get().unwrap().enable() })
                        .is_ok(),
                );
            }
        }
        n
    });
    log!(
        "present: Vulkan loaded, {ok} of 2 lookups hooked (the overlay can be drawn into its frames)"
    );
}
