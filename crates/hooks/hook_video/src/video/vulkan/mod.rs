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

    pub(super) use peerparty_vk_proto::vk_ffi::raw::{
        AppInfo, DeviceInfo, InstanceInfo, QueueInfo,
    };

    use super::{Funcs, GetProc, GetQueue, com, funcs_with};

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
            // SAFETY: `vkGetInstanceProcAddr` export matches `GetProc`.
            let gipa: GetProc =
                unsafe { std::mem::transmute(com::proc(module, c"vkGetInstanceProcAddr")?) };
            // SAFETY: `n` is a NUL-terminated C string passed to `vkGetInstanceProcAddr`.
            let ip = |inst: usize, n: &CStr| unsafe { gipa(inst, n.as_ptr()) };
            // SAFETY: `vkCreateInstance` matches `PfnCreateInstance`.
            let create_instance: peerparty_vk_proto::vk_ffi::raw::PfnCreateInstance =
                unsafe { std::mem::transmute(ip(0, c"vkCreateInstance")) };
            let app = AppInfo {
                s_type: 0,
                next: 0,
                name: std::ptr::null(),
                version: 0,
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
            let mut inst = 0usize;
            // SAFETY: `ii` and `inst` are valid pointers for `vkCreateInstance`.
            if unsafe { create_instance(&ii, 0, &mut inst) } != 0 {
                eprintln!("no Vulkan instance: skipped");
                return None;
            }
            type Enumerate = unsafe extern "system" fn(usize, *mut u32, *mut usize) -> i32;
            // SAFETY: `vkEnumeratePhysicalDevices` matches `Enumerate`.
            let enumerate: Enumerate =
                unsafe { std::mem::transmute(ip(inst, c"vkEnumeratePhysicalDevices")) };
            let mut n = 1u32;
            let mut phys = 0usize;
            // SAFETY: `inst`, `n`, and `phys` are valid for `vkEnumeratePhysicalDevices`.
            unsafe { enumerate(inst, &mut n, &mut phys) };
            if phys == 0 {
                eprintln!("no Vulkan device: skipped");
                return None;
            }
            type Families = unsafe extern "system" fn(usize, *mut u32, *mut [u32; 6]);
            // SAFETY: `vkGetPhysicalDeviceQueueFamilyProperties` matches `Families`.
            let families: Families = unsafe {
                std::mem::transmute(ip(inst, c"vkGetPhysicalDeviceQueueFamilyProperties"))
            };
            let mut fc = 0u32;
            // SAFETY: Querying queue family count with a null output buffer.
            unsafe { families(phys, &mut fc, std::ptr::null_mut()) };
            let mut props = vec![[0u32; 6]; fc as usize];
            // SAFETY: `props` has space for `fc` queue family property entries.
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
            // SAFETY: `self.gipa` and `self.inst` are valid and `n` is NUL-terminated.
            unsafe { (self.gipa)(self.inst, n.as_ptr()) }
        }

        pub(super) fn create_device<T>(&self, info: &T) -> (usize, usize, GetProc, Funcs) {
            type CreateDev =
                unsafe extern "system" fn(usize, *const std::ffi::c_void, usize, *mut usize) -> i32;
            // SAFETY: `vkCreateDevice` matches `CreateDev`.
            let create_dev: CreateDev = unsafe { std::mem::transmute(self.ip(c"vkCreateDevice")) };
            let mut dev = 0usize;
            assert_eq!(
                // SAFETY: `self.phys`, `info`, and `dev` are valid for `vkCreateDevice`.
                unsafe { create_dev(self.phys, (info as *const T).cast(), 0, &mut dev) },
                0
            );
            // SAFETY: `vkGetDeviceProcAddr` matches `GetProc`.
            let gdpa: GetProc = unsafe { std::mem::transmute(self.ip(c"vkGetDeviceProcAddr")) };
            // SAFETY: `gdpa` and `dev` are valid and `n` is NUL-terminated.
            let dp = |n: &CStr| unsafe { gdpa(dev, n.as_ptr()) };
            let fx = funcs_with(dp, self.module).expect("device functions");
            // SAFETY: `vkGetDeviceQueue` matches `GetQueue`.
            let get_queue: GetQueue = unsafe { std::mem::transmute(dp(c"vkGetDeviceQueue")) };
            let mut queue = 0usize;
            // SAFETY: `dev`, `self.family`, and `queue` are valid for `vkGetDeviceQueue`.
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

pub(in crate::video::vulkan) type CommandRing = (u64, Vec<(usize, u64, u64)>, usize);

/// Per device: what drawing needs.
struct Dev {
    phys: usize,
    funcs: Option<Funcs>,
    /// Queue family -> command pool, ring of (command buffer, fence, semaphore).
    pools: HashMap<u32, CommandRing>,
    gfx: Option<Gfx>,
    /// Its frames for the session's window, when it can import shared textures.
    capture: Option<vkcapture::VkCapture>,
    /// Its queue families' `VkQueueFlags` (read the first time they're needed).
    families: Vec<u32>,
    /// First `flags == 0` queue family requested in `vkCreateDevice` (safe for `vkGetDeviceQueue`).
    default_queue_family: Option<u32>,
    /// Serializes out-of-lock `vkWaitForFences` calls with `vkDestroyFence` / `destroy_ring`
    /// on submit failure. Always acquired BEFORE `STATE.world`.
    fence_wait_lock: Arc<Mutex<()>>,
}

// SAFETY: `Dev` is stored inside `STATE.world` behind a mutex and only accessed while locked.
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
            fence_wait_lock: Arc::new(Mutex::new("video.vk.fence_wait", ())),
        }
    }

    /// Queue family `family`'s `VkQueueFlags` (0 when not known).
    fn family_flags(&mut self, family: u32) -> u32 {
        if self.families.is_empty() {
            type Families = unsafe extern "system" fn(usize, *mut u32, *mut [u32; 6]);
            if let Some(f) = com::proc(module(), c"vkGetPhysicalDeviceQueueFamilyProperties") {
                // SAFETY: `vkGetPhysicalDeviceQueueFamilyProperties` matches `Families`.
                let f: Families = unsafe { std::mem::transmute(f) };
                let mut n = 0u32;
                // SAFETY: Querying queue family count with a null output buffer.
                unsafe { f(self.phys, &mut n, std::ptr::null_mut()) };
                let mut props = vec![[0u32; 6]; n as usize];
                // SAFETY: `props` has space for `n` queue family property entries.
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
        // SAFETY: `dev` is the valid owning `VkDevice` being destroyed.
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
        // SAFETY: `fb` and `view` are valid handles created on `dev` and no longer in use.
        unsafe {
            (fx.gfx.destroy_framebuffer)(dev, fb, 0);
            (fx.gfx.destroy_view)(dev, view, 0);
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

fn init_world() -> Mutex<World> {
    Mutex::new("video.vk.world", World::default())
}

/// Consolidated runtime state for Vulkan device/swapchain tracking and hook loading.
///
/// # Lock ordering
/// Matches the Vulkan module hierarchy documented in `hooks.rs`:
/// 1. `STATE.loading` (`video.vk.loading`, cold hook-installation serialization)
/// 2. `HOOK_LOCK` (`sys::hook::with_lock`) -> `HOOKS.patched`
/// 3. `Dev::fence_wait_lock` (`video.vk.fence_wait`, per-device fence wait/destroy gate)
/// 4. `STATE.world` (`video.vk.world`, devices/queues/swapchains) -> `HOOKS.windows.windows`
/// 5. `HOOKS.queue_devs` / `HOOKS.dispatch` internal overflow locks (cold-path mutations only)
/// 6. `virtual_swapchain` per-queue submit locks (never held while acquiring `STATE.world`)
///
/// `exports_patched` is a lock-free `AtomicBool`.
struct VulkanState {
    world: LazyLock<Mutex<World>>,
    /// Hooks going in (`loaded` from a load notification and from the session's thread at
    /// once go in one after the other).
    loading: Mutex<()>,
    exports_patched: AtomicBool,
}

impl VulkanState {
    const fn new() -> Self {
        Self {
            world: LazyLock::new(init_world),
            loading: Mutex::new("video.vk.loading", ()),
            exports_patched: AtomicBool::new(false),
        }
    }
}

static STATE: VulkanState = VulkanState::new();

pub(in crate::video::vulkan) fn fence_wait_lock(dev: usize) -> Option<Arc<Mutex<()>>> {
    crate::sys::lock(&STATE.world)
        .devices
        .get(&dev)
        .map(|d| Arc::clone(&d.fence_wait_lock))
}

pub fn install() -> bool {
    // The real work happened at load (`loaded`); this only says whether it did.
    HOOKS.detours.get_device_proc.get().is_some()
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

/// The present hooks are wanted with vulkan-1.dll (or winevulkan.dll under Wine) loaded.
/// The hooks go in once; the loader's other exports too once capture is wanted.
pub fn loaded() {
    let _one = crate::sys::lock(&STATE.loading);
    install_now();
}

/// The game loaded vulkan-1.dll, or winevulkan.dll under Wine (watch.rs, under the loader
/// lock), with the overlay on or capture wanted: as `loaded`, but left to the thread that
/// is putting the hooks in already, if one is (it may need the loader lock this thread
/// holds, to load winevulkan.dll).
pub fn loaded_in_loader() {
    let Some(_one) = STATE.loading.try_lock() else {
        return;
    };
    install_now();
}

fn install_now() {
    if HOOKS.detours.get_device_proc.get().is_some() {
        if super::capture::wanted() && !STATE.exports_patched.swap(true, Ordering::AcqRel) {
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
    for (slot, name) in [
        (DispatchFn::CreateDevice, c"vkCreateDevice"),
        (DispatchFn::GetQueue, c"vkGetDeviceQueue"),
        (DispatchFn::GetQueue2, c"vkGetDeviceQueue2"),
        (DispatchFn::CreateSwapchain, c"vkCreateSwapchainKHR"),
        (DispatchFn::DestroySwapchain, c"vkDestroySwapchainKHR"),
        (DispatchFn::GetSwapchainImages, c"vkGetSwapchainImagesKHR"),
        (DispatchFn::AcquireNextImage, c"vkAcquireNextImageKHR"),
        (DispatchFn::AcquireNextImage2, c"vkAcquireNextImage2KHR"),
        (DispatchFn::Present, c"vkQueuePresentKHR"),
        (DispatchFn::QueueSubmit, c"vkQueueSubmit"),
        (DispatchFn::QueueSubmit2, c"vkQueueSubmit2"),
        (DispatchFn::QueueSubmit2Khr, c"vkQueueSubmit2KHR"),
        (DispatchFn::DestroyDevice, c"vkDestroyDevice"),
        (DispatchFn::CreateSurface, c"vkCreateWin32SurfaceKHR"),
        (
            DispatchFn::GetMemProps2,
            c"vkGetPhysicalDeviceMemoryProperties2",
        ),
        (
            DispatchFn::GetMemProps2Khr,
            c"vkGetPhysicalDeviceMemoryProperties2KHR",
        ),
    ] {
        HOOKS
            .dispatch
            .set_global(slot as usize, com::proc(m, name).unwrap_or(0));
    }
    // Warm Wine detection before taking HOOK_LOCK so hook::freeze() never calls
    // GetModuleHandleA/GetProcAddress while holding HOOK_LOCK.
    let _ = crate::sys::wine::is_wine();
    // The surface export always: a game calling it directly still has its windows known.
    let surface_addr = com::proc(m, c"vkCreateWin32SurfaceKHR");
    let surface = with_lock(|| {
        patch(
            &HOOKS.detours.create_surface,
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
                &HOOKS.detours.get_mem_props2,
                mem_props2_addr,
                get_mem_props2_export as GetMemProps2,
            )
        });
    }
    if super::capture::wanted() && !STATE.exports_patched.swap(true, Ordering::AcqRel) {
        patch_exports(m);
    }
    let ok = with_lock(|| {
        let mut prepared: Vec<(usize, &'static GenericDetour<GetProc>)> = Vec::with_capacity(2);
        for (slot, addr, detour) in [
            (
                &HOOKS.detours.get_device_proc,
                gdpa,
                get_device_proc as GetProc,
            ),
            (
                &HOOKS.detours.get_instance_proc,
                gipa,
                get_instance_proc as GetProc,
            ),
        ] {
            // SAFETY: `addr` is a loader export matching `GetProc`.
            let target: GetProc = unsafe { std::mem::transmute(addr) };
            // SAFETY: `target` and `detour` share the `GetProc` signature and `slot` is static.
            if let Ok(h) = unsafe { GenericDetour::new(target, detour) }
                && slot.as_once_lock().set(h).is_ok()
                && let Some(d) = slot.get()
            {
                prepared.push((addr, d));
            }
        }
        if prepared.is_empty() {
            return 0;
        }
        let addrs: Vec<usize> = prepared.iter().map(|(a, _)| *a).collect();
        let mut n = 0;
        {
            let Ok(_guard) = crate::sys::hook::try_freeze(&addrs) else {
                log!("present: timed out freezing threads to hook Vulkan lookups");
                return 0;
            };
            for (_, d) in &prepared {
                // SAFETY: Other threads are frozen outside the detour target addresses.
                n += usize::from(unsafe { d.enable() }.is_ok());
            }
        }
        n
    });
    log!(
        "present: Vulkan loaded, {ok} of 2 lookups hooked (the overlay can be drawn into its frames)"
    );
}
