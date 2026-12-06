//! The Linux session's window drawing its copies' frames (x11.rs), with Vulkan: each
//! pane's newest frame, read back by its hook into a pixel file (`ring::PixelFrames`), is
//! turned into BGRA rows (tonemap.rs) straight into a host-visible staging buffer, copied
//! into an image of the pane's own, and blitted (scaled, filtered) into the target: the
//! swap chain's image, or in the tests an image of their own. No shaders, so nothing to
//! compile: a blit scales and converts formats by itself.
//!
//! Vulkan is loaded at run time (libvulkan.so.1; vulkan-1.dll for the tests on Windows),
//! so a PC without it just has no window. One frame is in flight: the CPU waits for the
//! last one's fence before reusing its staging buffers, which is this thread's own GPU
//! work and never a copy's.

// On Windows only the tests use it.
#![cfg_attr(windows, allow(dead_code, unused_imports))]

use std::ffi::{CStr, c_char, c_void};
use std::sync::Arc;

use peerparty_protocol::session::PaneRect;

use super::ring::PixelFrames;

pub type Pfn = usize;

/// The functions used, looked up through `vkGetInstanceProcAddr` / `vkGetDeviceProcAddr`.
pub struct Vk {
    pub gipa: unsafe extern "system" fn(usize, *const c_char) -> Pfn,
    _lib: Library,
}

/// The Vulkan loader, kept loaded.
struct Library(*mut c_void);

unsafe impl Send for Library {}

impl Drop for Library {
    fn drop(&mut self) {
        #[cfg(unix)]
        unsafe {
            libc::dlclose(self.0);
        }
        #[cfg(windows)]
        unsafe {
            windows_sys::Win32::Foundation::FreeLibrary(self.0.cast());
        }
    }
}

impl Library {
    fn open() -> Option<(Library, Pfn)> {
        #[cfg(unix)]
        {
            for name in [c"libvulkan.so.1", c"libvulkan.so"] {
                let h = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
                if !h.is_null() {
                    let f = unsafe { libc::dlsym(h, c"vkGetInstanceProcAddr".as_ptr()) };
                    if !f.is_null() {
                        return Some((Library(h), f as Pfn));
                    }
                }
            }
            None
        }
        #[cfg(windows)]
        {
            use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
            let name: Vec<u16> = "vulkan-1.dll".encode_utf16().chain(Some(0)).collect();
            let h = unsafe { LoadLibraryExW(name.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
            if h.is_null() {
                return None;
            }
            let f = unsafe { GetProcAddress(h, c"vkGetInstanceProcAddr".as_ptr().cast()) }?;
            Some((Library(h.cast()), f as Pfn))
        }
    }
}

impl Vk {
    pub fn load() -> Option<Vk> {
        let (lib, gipa) = Library::open()?;
        Some(Vk { gipa: unsafe { std::mem::transmute::<Pfn, unsafe extern "system" fn(usize, *const c_char) -> Pfn>(gipa) }, _lib: lib })
    }

    pub fn instance_fn(&self, instance: usize, name: &CStr) -> Pfn {
        unsafe { (self.gipa)(instance, name.as_ptr()) }
    }
}

/// Casts a looked-up function to its type (None when it isn't there).
macro_rules! vkfn {
    ($p:expr, $t:ty) => {{
        let p: Pfn = $p;
        if p == 0 { None } else { Some(unsafe { std::mem::transmute::<Pfn, $t>(p) }) }
    }};
}
pub(crate) use vkfn;

#[repr(C)]
pub struct ImageBarrier {
    pub s_type: u32,
    pub next: usize,
    pub src_access: u32,
    pub dst_access: u32,
    pub old_layout: u32,
    pub new_layout: u32,
    pub src_family: u32,
    pub dst_family: u32,
    pub image: u64,
    pub aspect: u32,
    pub base_mip: u32,
    pub mips: u32,
    pub base_layer: u32,
    pub layers: u32,
}

#[repr(C)]
struct BufferImageCopy {
    offset: u64,
    row_length: u32,
    image_height: u32,
    sub: [u32; 4],
    offset3: [i32; 3],
    extent: [u32; 3],
}

#[repr(C)]
struct ImageInfo {
    s_type: u32,
    next: usize,
    flags: u32,
    image_type: u32,
    format: u32,
    extent: [u32; 3],
    mips: u32,
    layers: u32,
    samples: u32,
    tiling: u32,
    usage: u32,
    sharing: u32,
    family_count: u32,
    families: usize,
    initial_layout: u32,
}

#[repr(C)]
struct BufferInfo {
    s_type: u32,
    next: usize,
    flags: u32,
    size: u64,
    usage: u32,
    sharing: u32,
    family_count: u32,
    families: usize,
}

#[repr(C)]
struct MemAlloc {
    s_type: u32,
    next: usize,
    size: u64,
    type_index: u32,
}

#[repr(C)]
pub struct SubmitInfo {
    pub s_type: u32,
    pub next: usize,
    pub wait_count: u32,
    pub waits: *const u64,
    pub stages: *const u32,
    pub cmd_count: u32,
    pub cmds: *const usize,
    pub signal_count: u32,
    pub signals: *const u64,
}

pub const UNDEFINED: u32 = 0;
pub const TRANSFER_SRC: u32 = 6;
pub const TRANSFER_DST: u32 = 7;
pub const PRESENT_SRC: u32 = 1000001002;
const IGNORED: u32 = u32::MAX;
const B8G8R8A8_UNORM: u32 = 44;

/// The device-level functions the blits use.
pub struct DeviceFns {
    pub create_pool: unsafe extern "system" fn(usize, *const [usize; 3], usize, *mut u64) -> i32,
    pub destroy_pool: unsafe extern "system" fn(usize, u64, usize),
    pub alloc_cmd: unsafe extern "system" fn(usize, *const AllocInfo, *mut usize) -> i32,
    pub begin: unsafe extern "system" fn(usize, *const [usize; 4]) -> i32,
    pub end: unsafe extern "system" fn(usize) -> i32,
    pub reset_cmd: unsafe extern "system" fn(usize, u32) -> i32,
    pub barrier: unsafe extern "system" fn(usize, u32, u32, u32, u32, usize, u32, usize, u32, *const ImageBarrier),
    copy_to_image: unsafe extern "system" fn(usize, u64, u64, u32, u32, *const BufferImageCopy),
    #[cfg_attr(not(test), allow(dead_code))]
    copy_to_buffer: unsafe extern "system" fn(usize, u64, u32, u64, u32, *const BufferImageCopy),
    blit: unsafe extern "system" fn(usize, u64, u32, u64, u32, u32, *const [i32; 20], u32),
    clear: unsafe extern "system" fn(usize, u64, u32, *const [f32; 4], u32, *const [u32; 5]),
    pub submit: unsafe extern "system" fn(usize, u32, *const SubmitInfo, u64) -> i32,
    pub create_fence: unsafe extern "system" fn(usize, *const [usize; 3], usize, *mut u64) -> i32,
    pub destroy_fence: unsafe extern "system" fn(usize, u64, usize),
    pub wait_fences: unsafe extern "system" fn(usize, u32, *const u64, u32, u64) -> i32,
    pub reset_fences: unsafe extern "system" fn(usize, u32, *const u64) -> i32,
    pub create_semaphore: unsafe extern "system" fn(usize, *const [usize; 3], usize, *mut u64) -> i32,
    pub destroy_semaphore: unsafe extern "system" fn(usize, u64, usize),
    create_image: unsafe extern "system" fn(usize, *const ImageInfo, usize, *mut u64) -> i32,
    destroy_image: unsafe extern "system" fn(usize, u64, usize),
    image_reqs: unsafe extern "system" fn(usize, u64, *mut [u64; 3]),
    bind_image: unsafe extern "system" fn(usize, u64, u64, u64) -> i32,
    create_buffer: unsafe extern "system" fn(usize, *const BufferInfo, usize, *mut u64) -> i32,
    destroy_buffer: unsafe extern "system" fn(usize, u64, usize),
    buffer_reqs: unsafe extern "system" fn(usize, u64, *mut [u64; 3]),
    bind_buffer: unsafe extern "system" fn(usize, u64, u64, u64) -> i32,
    alloc_mem: unsafe extern "system" fn(usize, *const MemAlloc, usize, *mut u64) -> i32,
    free_mem: unsafe extern "system" fn(usize, u64, usize),
    map: unsafe extern "system" fn(usize, u64, u64, u64, u32, *mut *mut u8) -> i32,
    pub device_idle: unsafe extern "system" fn(usize) -> i32,
    pub destroy_device: unsafe extern "system" fn(usize, usize),
}

#[repr(C)]
pub struct AllocInfo {
    pub s_type: u32,
    pub next: usize,
    pub pool: u64,
    pub level: u32,
    pub count: u32,
}

/// A pane's image and staging buffer, for frames of one size.
struct PaneImage {
    /// The frames it's for (a new generation's are new ones).
    frames: Arc<PixelFrames>,
    image: u64,
    image_mem: u64,
    buffer: u64,
    buffer_mem: u64,
    mapped: *mut u8,
    /// The slot and sequence in it, and whether the image holds them yet (copied).
    staged: Option<(usize, u32)>,
    copied: bool,
    /// The layout the image is in.
    layout: u32,
}

/// Premultiplied RGBA8 UI overlay (Layout Studio / Overlay) composited over all panes.
pub struct OverlayPixels {
    pub width: u32,
    pub height: u32,
    /// Premultiplied RGBA8 bytes (`width * height * 4`).
    pub rgba: Vec<u8>,
}

/// A pane to draw: where, its source UV crop, Z-order, clockwise 90° rotation, and frames with slot/sequence.
pub struct BlitPane {
    pub dest: PaneRect,
    pub uv: [f32; 4],
    pub z: u8,
    pub rotation: u8,
    pub frames: Option<Arc<PixelFrames>>,
    pub take: Option<(usize, u32)>,
}

/// Host-visible staging buffer used only while an alpha-blended UI overlay is active.
struct OverlayStage {
    size: (u32, u32),
    buffer: u64,
    memory: u64,
    mapped: *mut u8,
}

/// The device, its queue, and the panes' images.
pub struct Blitter {
    pub vk: Vk,
    pub instance: usize,
    pub phys: usize,
    pub dev: usize,
    pub queue: usize,
    #[allow(dead_code)]
    pub family: u32,
    pub fx: DeviceFns,
    pool: u64,
    pub cmd: usize,
    pub fence: u64,
    /// The last submission's fence hasn't been waited for.
    in_flight: bool,
    mem_types: Vec<u32>,
    panes: Vec<Option<PaneImage>>,
    overlay_stage: Option<OverlayStage>,
    destroy_instance: unsafe extern "system" fn(usize, usize),
}

unsafe impl Send for Blitter {}

#[repr(C)]
struct AppInfo {
    s_type: u32,
    next: usize,
    name: *const c_char,
    version: u32,
    engine: *const c_char,
    engine_version: u32,
    api: u32,
}

#[repr(C)]
struct InstanceInfo {
    s_type: u32,
    next: usize,
    flags: u32,
    app: *const AppInfo,
    layer_count: u32,
    layers: usize,
    ext_count: u32,
    exts: *const *const c_char,
}

#[repr(C)]
struct QueueInfo {
    s_type: u32,
    next: usize,
    flags: u32,
    family: u32,
    count: u32,
    priorities: *const f32,
}

#[repr(C)]
struct DeviceInfo {
    s_type: u32,
    next: usize,
    flags: u32,
    queue_count: u32,
    queues: *const QueueInfo,
    layer_count: u32,
    layers: usize,
    ext_count: u32,
    exts: *const *const c_char,
    features: usize,
}

impl Blitter {
    /// An instance with `instance_exts`, then `surface(instance)` (a window's surface,
    /// 0 for none), and a device on the first physical device with a queue that can
    /// transfer and, given a surface, present to it (`can_present`), with
    /// `device_exts`. The surface is handed back with it.
    pub fn new(
        instance_exts: &[&CStr],
        device_exts: &[&CStr],
        surface: impl FnOnce(&Vk, usize) -> u64,
        can_present: impl Fn(&Vk, usize, usize, u32, u64) -> bool,
    ) -> Option<(Blitter, u64)> {
        let vk = Vk::load()?;
        type CreateInstance = unsafe extern "system" fn(*const InstanceInfo, usize, *mut usize) -> i32;
        let create_instance = vkfn!(vk.instance_fn(0, c"vkCreateInstance"), CreateInstance)?;
        let app = AppInfo { s_type: 0, next: 0, name: c"PeerParty".as_ptr(), version: 1, engine: std::ptr::null(), engine_version: 0, api: 1 << 22 };
        let exts: Vec<*const c_char> = instance_exts.iter().map(|e| e.as_ptr()).collect();
        let ii = InstanceInfo { s_type: 1, next: 0, flags: 0, app: &app, layer_count: 0, layers: 0, ext_count: exts.len() as u32, exts: exts.as_ptr() };
        let mut instance = 0usize;
        if unsafe { create_instance(&ii, 0, &mut instance) } != 0 || instance == 0 {
            return None;
        }
        let destroy_instance = vkfn!(vk.instance_fn(instance, c"vkDestroyInstance"), unsafe extern "system" fn(usize, usize))?;
        let s = surface(&vk, instance);
        let made = Self::with_instance(vk, instance, destroy_instance, s, device_exts, can_present);
        if made.is_none() {
            // The instance (and the surface with it) goes.
            unsafe { destroy_instance(instance, 0) };
        }
        made.map(|b| (b, s))
    }

    fn with_instance(
        vk: Vk,
        instance: usize,
        destroy_instance: unsafe extern "system" fn(usize, usize),
        surface: u64,
        device_exts: &[&CStr],
        can_present: impl Fn(&Vk, usize, usize, u32, u64) -> bool,
    ) -> Option<Blitter> {
        type Enumerate = unsafe extern "system" fn(usize, *mut u32, *mut usize) -> i32;
        type Families = unsafe extern "system" fn(usize, *mut u32, *mut [u32; 6]);
        type MemProps = unsafe extern "system" fn(usize, *mut u8);
        let enumerate = vkfn!(vk.instance_fn(instance, c"vkEnumeratePhysicalDevices"), Enumerate)?;
        let families = vkfn!(vk.instance_fn(instance, c"vkGetPhysicalDeviceQueueFamilyProperties"), Families)?;
        let mem_props = vkfn!(vk.instance_fn(instance, c"vkGetPhysicalDeviceMemoryProperties"), MemProps)?;
        let mut n = 0u32;
        unsafe { enumerate(instance, &mut n, std::ptr::null_mut()) };
        let mut physs = vec![0usize; n as usize];
        unsafe { enumerate(instance, &mut n, physs.as_mut_ptr()) };
        let (phys, family) = physs.iter().take(n as usize).find_map(|&p| {
            let mut fc = 0u32;
            unsafe { families(p, &mut fc, std::ptr::null_mut()) };
            let mut props = vec![[0u32; 6]; fc as usize];
            unsafe { families(p, &mut fc, props.as_mut_ptr()) };
            // A graphics queue (they all transfer), presenting where there's a surface.
            (0..fc).find(|&f| props[f as usize][0] & 1 != 0 && can_present(&vk, instance, p, f, surface)).map(|f| (p, f))
        })?;
        let priority = 1.0f32;
        let qi = QueueInfo { s_type: 2, next: 0, flags: 0, family, count: 1, priorities: &priority };
        let exts: Vec<*const c_char> = device_exts.iter().map(|e| e.as_ptr()).collect();
        let di = DeviceInfo { s_type: 3, next: 0, flags: 0, queue_count: 1, queues: &qi, layer_count: 0, layers: 0, ext_count: exts.len() as u32, exts: exts.as_ptr(), features: 0 };
        type CreateDevice = unsafe extern "system" fn(usize, *const DeviceInfo, usize, *mut usize) -> i32;
        let create_device = vkfn!(vk.instance_fn(instance, c"vkCreateDevice"), CreateDevice)?;
        let mut dev = 0usize;
        if unsafe { create_device(phys, &di, 0, &mut dev) } != 0 || dev == 0 {
            return None;
        }
        type Gdpa = unsafe extern "system" fn(usize, *const c_char) -> Pfn;
        let gdpa = vkfn!(vk.instance_fn(instance, c"vkGetDeviceProcAddr"), Gdpa)?;
        let d = |n: &CStr| unsafe { gdpa(dev, n.as_ptr()) };
        macro_rules! f {
            ($n:literal) => {
                vkfn!(d($n), _)?
            };
        }
        let fx = DeviceFns {
            create_pool: f!(c"vkCreateCommandPool"),
            destroy_pool: f!(c"vkDestroyCommandPool"),
            alloc_cmd: f!(c"vkAllocateCommandBuffers"),
            begin: f!(c"vkBeginCommandBuffer"),
            end: f!(c"vkEndCommandBuffer"),
            reset_cmd: f!(c"vkResetCommandBuffer"),
            barrier: f!(c"vkCmdPipelineBarrier"),
            copy_to_image: f!(c"vkCmdCopyBufferToImage"),
            copy_to_buffer: f!(c"vkCmdCopyImageToBuffer"),
            blit: f!(c"vkCmdBlitImage"),
            clear: f!(c"vkCmdClearColorImage"),
            submit: f!(c"vkQueueSubmit"),
            create_fence: f!(c"vkCreateFence"),
            destroy_fence: f!(c"vkDestroyFence"),
            wait_fences: f!(c"vkWaitForFences"),
            reset_fences: f!(c"vkResetFences"),
            create_semaphore: f!(c"vkCreateSemaphore"),
            destroy_semaphore: f!(c"vkDestroySemaphore"),
            create_image: f!(c"vkCreateImage"),
            destroy_image: f!(c"vkDestroyImage"),
            image_reqs: f!(c"vkGetImageMemoryRequirements"),
            bind_image: f!(c"vkBindImageMemory"),
            create_buffer: f!(c"vkCreateBuffer"),
            destroy_buffer: f!(c"vkDestroyBuffer"),
            buffer_reqs: f!(c"vkGetBufferMemoryRequirements"),
            bind_buffer: f!(c"vkBindBufferMemory"),
            alloc_mem: f!(c"vkAllocateMemory"),
            free_mem: f!(c"vkFreeMemory"),
            map: f!(c"vkMapMemory"),
            device_idle: f!(c"vkDeviceWaitIdle"),
            destroy_device: f!(c"vkDestroyDevice"),
        };
        type GetQueue = unsafe extern "system" fn(usize, u32, u32, *mut usize);
        let get_queue: GetQueue = vkfn!(d(c"vkGetDeviceQueue"), GetQueue)?;
        let mut queue = 0usize;
        unsafe { get_queue(dev, family, 0, &mut queue) };
        let mut props = vec![0u8; 520];
        unsafe { mem_props(phys, props.as_mut_ptr()) };
        let count = u32::from_le_bytes(props[0..4].try_into().ok()?).min(32);
        let mem_types = (0..count as usize).map(|i| u32::from_le_bytes(props[4 + i * 8..8 + i * 8].try_into().unwrap())).collect();
        let mut b = Blitter { vk, instance, phys, dev, queue, family, fx, pool: 0, cmd: 0, fence: 0, in_flight: false, mem_types, panes: Vec::new(), overlay_stage: None, destroy_instance };
        // VkCommandPoolCreateInfo (64-bit layout: sType, pNext, flags and family in one
        // word): RESET_COMMAND_BUFFER. A fence made signalled so the first wait passes.
        let pool_info: [usize; 3] = [39, 0, 0x2 | (family as usize) << 32];
        let fence_info: [usize; 3] = [8, 0, 1];
        if unsafe { (b.fx.create_pool)(dev, &pool_info, 0, &mut b.pool) } != 0 || unsafe { (b.fx.create_fence)(dev, &fence_info, 0, &mut b.fence) } != 0 {
            return None;
        }
        let ai = AllocInfo { s_type: 40, next: 0, pool: b.pool, level: 0, count: 1 };
        if unsafe { (b.fx.alloc_cmd)(dev, &ai, &mut b.cmd) } != 0 {
            return None;
        }
        Some(b)
    }

    fn memory_type(&self, bits: u64, wanted: u32) -> Option<u32> {
        (0..self.mem_types.len() as u32).find(|&i| bits & (1 << i) != 0 && self.mem_types[i as usize] & wanted == wanted)
    }

    fn alloc(&self, reqs: [u64; 3], wanted: &[u32]) -> Option<u64> {
        let type_index = wanted.iter().find_map(|w| self.memory_type(reqs[2], *w))?;
        let ma = MemAlloc { s_type: 5, next: 0, size: reqs[0], type_index };
        let mut mem = 0u64;
        (unsafe { (self.fx.alloc_mem)(self.dev, &ma, 0, &mut mem) } == 0).then_some(mem)
    }

    /// An image of `w x h` BGRA (`usage`), in device memory.
    pub fn image(&self, w: u32, h: u32, usage: u32) -> Option<(u64, u64)> {
        let ii = ImageInfo { s_type: 14, next: 0, flags: 0, image_type: 1, format: B8G8R8A8_UNORM, extent: [w, h, 1], mips: 1, layers: 1, samples: 1, tiling: 0, usage, sharing: 0, family_count: 0, families: 0, initial_layout: 0 };
        let mut image = 0u64;
        if unsafe { (self.fx.create_image)(self.dev, &ii, 0, &mut image) } != 0 {
            return None;
        }
        let mut reqs = [0u64; 3];
        unsafe { (self.fx.image_reqs)(self.dev, image, &mut reqs) };
        let Some(mem) = self.alloc(reqs, &[0x1, 0]).filter(|m| unsafe { (self.fx.bind_image)(self.dev, image, *m, 0) } == 0) else {
            unsafe { (self.fx.destroy_image)(self.dev, image, 0) };
            return None;
        };
        Some((image, mem))
    }

    /// A host-visible, coherent, mapped buffer of `size` bytes (`usage`), cached where
    /// there's such memory (the CPU reads it in the tests).
    pub fn buffer(&self, size: usize, usage: u32) -> Option<(u64, u64, *mut u8)> {
        let bi = BufferInfo { s_type: 12, next: 0, flags: 0, size: size as u64, usage, sharing: 0, family_count: 0, families: 0 };
        let mut buf = 0u64;
        if unsafe { (self.fx.create_buffer)(self.dev, &bi, 0, &mut buf) } != 0 {
            return None;
        }
        let mut reqs = [0u64; 3];
        unsafe { (self.fx.buffer_reqs)(self.dev, buf, &mut reqs) };
        let mut ptr = std::ptr::null_mut();
        let mem = self.alloc(reqs, &[0x2 | 0x4 | 0x8, 0x2 | 0x4]).filter(|m| {
            unsafe { (self.fx.bind_buffer)(self.dev, buf, *m, 0) == 0 && (self.fx.map)(self.dev, *m, 0, u64::MAX, 0, &mut ptr) == 0 }
        });
        match mem {
            Some(m) => Some((buf, m, ptr)),
            None => {
                unsafe { (self.fx.destroy_buffer)(self.dev, buf, 0) };
                None
            }
        }
    }

    fn drop_pane(&self, p: PaneImage) {
        unsafe {
            (self.fx.destroy_image)(self.dev, p.image, 0);
            (self.fx.free_mem)(self.dev, p.image_mem, 0);
            (self.fx.destroy_buffer)(self.dev, p.buffer, 0);
            (self.fx.free_mem)(self.dev, p.buffer_mem, 0);
        }
    }

    /// Waits for the last submission (its staging buffers and images are free after).
    pub fn wait(&mut self) {
        if self.in_flight {
            unsafe { (self.fx.wait_fences)(self.dev, 1, &self.fence, 1, u64::MAX) };
            self.in_flight = false;
        }
    }

    /// Pane `i`'s frames staged: the slot `take` says turned into BGRA rows in its staging
    /// buffer, unless it already is. Called before `record`, after `wait`.
    fn stage(&mut self, i: usize, frames: &Arc<PixelFrames>, take: (usize, u32)) -> bool {
        if !super::tonemap::supported(frames.format) {
            return false;
        }
        if self.panes.len() <= i {
            self.panes.resize_with(i + 1, || None);
        }
        let same = self.panes[i].as_ref().is_some_and(|p| Arc::ptr_eq(&p.frames, frames));
        if !same {
            if let Some(old) = self.panes[i].take() {
                self.drop_pane(old);
            }
            let (w, h) = (frames.width, frames.height);
            let Some((image, image_mem)) = self.image(w, h, 0x1 | 0x2) else { return false };
            let Some((buffer, buffer_mem, mapped)) = self.buffer(w as usize * h as usize * 4, 0x1) else {
                unsafe {
                    (self.fx.destroy_image)(self.dev, image, 0);
                    (self.fx.free_mem)(self.dev, image_mem, 0);
                }
                return false;
            };
            self.panes[i] = Some(PaneImage { frames: frames.clone(), image, image_mem, buffer, buffer_mem, mapped, staged: None, copied: false, layout: UNDEFINED });
        }
        let Some(p) = self.panes[i].as_mut() else { return false };
        if p.staged != Some(take) {
            let (w, h) = (frames.width as usize, frames.height as usize);
            let dst = unsafe { std::slice::from_raw_parts_mut(p.mapped, w * h * 4) };
            super::tonemap::to_bgra(frames.format, frames.color_space, frames.slot(take.0), frames.stride as usize, w, h, dst);
            p.staged = Some(take);
            p.copied = false;
        }
        true
    }

    /// Records into `cmd`: `target` (an image of `size`, in `layout`) cleared black, each
    /// pane's staged frame copied into its image and blitted (with UV crop and Z-order)
    /// into its destination, and the target left in `final_layout`. Returns the panes drawn.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn record(&mut self, target: u64, size: (u32, u32), layout: u32, final_layout: u32, panes: &[BlitPane]) -> Vec<usize> {
        self.record_with_overlay(target, size, layout, final_layout, panes, None, false)
    }

    /// Same as `record`, plus optional premultiplied RGBA8 UI overlay (`OverlayPixels`)
    /// alpha-composited on top of all panes (enabling Layout Studio & Overlay on Linux/SteamOS).
    /// When `target_is_rgba` is true (`VK_FORMAT_R8G8B8A8_UNORM`), the CPU staging buffer is
    /// swizzled from BGRA to RGBA before `vkCmdCopyBufferToImage`.
    pub fn record_with_overlay(
        &mut self,
        target: u64,
        size: (u32, u32),
        layout: u32,
        final_layout: u32,
        panes: &[BlitPane],
        overlay: Option<&OverlayPixels>,
        target_is_rgba: bool,
    ) -> Vec<usize> {
        let mut drawn = Vec::new();
        for (i, pane) in panes.iter().enumerate() {
            if let (Some(f), Some(t)) = (&pane.frames, pane.take)
                && pane.dest.width > 0
                && pane.dest.height > 0
                && self.stage(i, f, t)
            {
                drawn.push(i);
            }
        }
        // Sort panes by Z-order so PiP insets draw cleanly on top of background panes.
        drawn.sort_by_key(|&i| (panes[i].z, i));

        // When an alpha-blended UI overlay or any rotated pane is active, composite
        // panes + optional premultiplied RGBA overlay into a single BGRA staging buffer
        // and upload directly into `target` (zero Vulkan render-pass/shader driver quirks).
        let any_rotated = drawn.iter().any(|&i| (panes[i].rotation & 3) != 0);
        let valid_ov = overlay.filter(|ov| ov.width > 0 && ov.height > 0 && ov.rgba.len() >= (ov.width as usize * ov.height as usize * 4));
        if (valid_ov.is_some() || any_rotated) && size.0 > 0 && size.1 > 0 && self.ensure_overlay_stage(size) {
            let stage_ptr = self.overlay_stage.as_ref().expect("ensured").mapped;
            let stage_buf = self.overlay_stage.as_ref().expect("ensured").buffer;
            let out_len = size.0 as usize * size.1 as usize * 4;
            let dst = unsafe { std::slice::from_raw_parts_mut(stage_ptr, out_len) };
            for px in dst.chunks_exact_mut(4) {
                px.copy_from_slice(&[0, 0, 0, 255]);
            }
            for &i in &drawn {
                let Some(p) = self.panes[i].as_ref() else { continue };
                let sw = p.frames.width as usize;
                let sh = p.frames.height as usize;
                let src = unsafe { std::slice::from_raw_parts(p.mapped, sw * sh * 4) };
                blit_bgra_cpu(src, sw, sh, panes[i].uv, panes[i].rotation, dst, size.0 as usize, size.1 as usize, panes[i].dest);
            }
            if let Some(ov) = valid_ov {
                blend_overlay_rgba_over_bgra(ov, dst, size.0 as usize, size.1 as usize);
            }
            if target_is_rgba {
                swizzle_bgra_to_rgba_in_place(dst);
            }

            let fx = &self.fx;
            let cmd = self.cmd;
            let bar = |image, old, new, src, dst_acc| ImageBarrier {
                s_type: 45,
                next: 0,
                src_access: src,
                dst_access: dst_acc,
                old_layout: old,
                new_layout: new,
                src_family: IGNORED,
                dst_family: IGNORED,
                image,
                aspect: 1,
                base_mip: 0,
                mips: 1,
                base_layer: 0,
                layers: 1,
            };
            unsafe {
                (fx.reset_cmd)(cmd, 0);
                let begin: [usize; 4] = [42, 0, 0x1, 0];
                (fx.begin)(cmd, &begin);
                (fx.barrier)(cmd, 0x1000, 0x1000, 0, 0, 0, 0, 0, 1, &bar(target, layout, TRANSFER_DST, 0, 0x1000));
                let region = BufferImageCopy { offset: 0, row_length: 0, image_height: 0, sub: [1, 0, 0, 1], offset3: [0; 3], extent: [size.0, size.1, 1] };
                (fx.copy_to_image)(cmd, stage_buf, target, TRANSFER_DST, 1, &region);
                let to = if final_layout == PRESENT_SRC { 0 } else { 0x800 };
                (fx.barrier)(cmd, 0x1000, 0x1000 | 0x2000, 0, 0, 0, 0, 0, 1, &bar(target, TRANSFER_DST, final_layout, 0x1000, to));
            }
            return drawn;
        }

        let fx = &self.fx;
        let cmd = self.cmd;
        let bar = |image, old, new, src, dst| ImageBarrier {
            s_type: 45,
            next: 0,
            src_access: src,
            dst_access: dst,
            old_layout: old,
            new_layout: new,
            src_family: IGNORED,
            dst_family: IGNORED,
            image,
            aspect: 1,
            base_mip: 0,
            mips: 1,
            base_layer: 0,
            layers: 1,
        };
        let range: [u32; 5] = [1, 0, 1, 0, 1];
        unsafe {
            (fx.reset_cmd)(cmd, 0);
            // VkCommandBufferBeginInfo: ONE_TIME_SUBMIT, no inheritance.
            let begin: [usize; 4] = [42, 0, 0x1, 0];
            (fx.begin)(cmd, &begin);
            // TRANSFER stage (0x1000) on both sides of every barrier: all of this is copies.
            (fx.barrier)(cmd, 0x1000, 0x1000, 0, 0, 0, 0, 0, 1, &bar(target, layout, TRANSFER_DST, 0, 0x1000));
            (fx.clear)(cmd, target, TRANSFER_DST, &[0.0, 0.0, 0.0, 1.0], 1, &range);
        }
        for &i in &drawn {
            let Some(p) = self.panes[i].as_mut() else { continue };
            let (w, h) = (p.frames.width, p.frames.height);
            unsafe {
                if !p.copied {
                    (fx.barrier)(cmd, 0x1000, 0x1000, 0, 0, 0, 0, 0, 1, &bar(p.image, p.layout, TRANSFER_DST, 0, 0x1000));
                    let region = BufferImageCopy { offset: 0, row_length: 0, image_height: 0, sub: [1, 0, 0, 1], offset3: [0; 3], extent: [w, h, 1] };
                    (fx.copy_to_image)(cmd, p.buffer, p.image, TRANSFER_DST, 1, &region);
                    (fx.barrier)(cmd, 0x1000, 0x1000, 0, 0, 0, 0, 0, 1, &bar(p.image, TRANSFER_DST, TRANSFER_SRC, 0x1000, 0x800));
                    p.layout = TRANSFER_SRC;
                    p.copied = true;
                }
                // The pane, inside the target (a blit can't reach past it).
                let d = panes[i].dest;
                let (x0, y0) = (d.x.clamp(0, size.0 as i32), d.y.clamp(0, size.1 as i32));
                let x1 = d.x.saturating_add(d.width as i32).clamp(x0, size.0 as i32);
                let y1 = d.y.saturating_add(d.height as i32).clamp(y0, size.1 as i32);
                if x1 <= x0 || y1 <= y0 {
                    continue;
                }
                let uv = panes[i].uv;
                let sx0 = (uv[0].clamp(0.0, 1.0) * w as f32).round() as i32;
                let sy0 = (uv[1].clamp(0.0, 1.0) * h as f32).round() as i32;
                let sx1 = ((uv[2].clamp(0.0, 1.0) * w as f32).round() as i32).max(sx0 + 1).min(w as i32);
                let sy1 = ((uv[3].clamp(0.0, 1.0) * h as f32).round() as i32).max(sy0 + 1).min(h as i32);
                // VkImageBlit: source sub-rect from UV crop; destination layer, the pane.
                let blit: [i32; 20] = [1, 0, 0, 1, sx0, sy0, 0, sx1, sy1, 1, 1, 0, 0, 1, x0, y0, 0, x1, y1, 1];
                (fx.blit)(cmd, p.image, TRANSFER_SRC, target, TRANSFER_DST, 1, &blit, 1); // LINEAR
            }
        }
        unsafe {
            let to = if final_layout == PRESENT_SRC { 0 } else { 0x800 };
            (fx.barrier)(cmd, 0x1000, 0x1000 | 0x2000, 0, 0, 0, 0, 0, 1, &bar(target, TRANSFER_DST, final_layout, 0x1000, to));
        }
        drawn
    }

    fn ensure_overlay_stage(&mut self, size: (u32, u32)) -> bool {
        if self.overlay_stage.as_ref().is_some_and(|s| s.size == size) {
            return true;
        }
        if let Some(old) = self.overlay_stage.take() {
            unsafe {
                (self.fx.destroy_buffer)(self.dev, old.buffer, 0);
                (self.fx.free_mem)(self.dev, old.memory, 0);
            }
        }
        let bytes = size.0 as usize * size.1 as usize * 4;
        let Some((buffer, memory, mapped)) = self.buffer(bytes, 0x1) else { return false };
        self.overlay_stage = Some(OverlayStage { size, buffer, memory, mapped });
        true
    }

    /// Ends `cmd` and submits it, after `wait` (0: nothing) and signalling `signal`.
    pub fn submit(&mut self, wait: u64, signal: u64) -> bool {
        let stage = 0x1000u32;
        unsafe {
            (self.fx.end)(self.cmd);
            (self.fx.reset_fences)(self.dev, 1, &self.fence);
        }
        let si = SubmitInfo {
            s_type: 4,
            next: 0,
            wait_count: u32::from(wait != 0),
            waits: &wait,
            stages: &stage,
            cmd_count: 1,
            cmds: &self.cmd,
            signal_count: u32::from(signal != 0),
            signals: &signal,
        };
        let ok = unsafe { (self.fx.submit)(self.queue, 1, &si, self.fence) } == 0;
        self.in_flight = ok;
        ok
    }

    /// Pane `i`'s images go (its copy left, or it's shown another way).
    pub fn forget(&mut self, i: usize) {
        if let Some(p) = self.panes.get_mut(i).and_then(Option::take) {
            self.wait();
            self.drop_pane(p);
        }
    }

    /// Copies `image` (BGRA, `w x h`, in TRANSFER_SRC) into `buffer` (tests).
    #[cfg(test)]
    fn read_back(&mut self, image: u64, w: u32, h: u32, buffer: u64) {
        unsafe {
            (self.fx.reset_cmd)(self.cmd, 0);
            (self.fx.begin)(self.cmd, &[42, 0, 1, 0]);
            let region = BufferImageCopy { offset: 0, row_length: 0, image_height: 0, sub: [1, 0, 0, 1], offset3: [0; 3], extent: [w, h, 1] };
            (self.fx.copy_to_buffer)(self.cmd, image, TRANSFER_SRC, buffer, 1, &region);
        }
        self.submit(0, 0);
        self.wait();
    }
}

impl Drop for Blitter {
    fn drop(&mut self) {
        unsafe { (self.fx.device_idle)(self.dev) };
        for p in std::mem::take(&mut self.panes).into_iter().flatten() {
            self.drop_pane(p);
        }
        if let Some(old) = self.overlay_stage.take() {
            unsafe {
                (self.fx.destroy_buffer)(self.dev, old.buffer, 0);
                (self.fx.free_mem)(self.dev, old.memory, 0);
            }
        }
        unsafe {
            (self.fx.destroy_fence)(self.dev, self.fence, 0);
            (self.fx.destroy_pool)(self.dev, self.pool, 0);
            (self.fx.destroy_device)(self.dev, 0);
            (self.destroy_instance)(self.instance, 0);
        }
    }
}

fn blit_bgra_cpu(src: &[u8], sw: usize, sh: usize, uv: [f32; 4], rotation: u8, dst: &mut [u8], dw: usize, dh: usize, dest: PaneRect) {
    let x0 = dest.x.clamp(0, dw as i32) as usize;
    let y0 = dest.y.clamp(0, dh as i32) as usize;
    let x1 = dest.x.saturating_add(dest.width as i32).clamp(x0 as i32, dw as i32) as usize;
    let y1 = dest.y.saturating_add(dest.height as i32).clamp(y0 as i32, dh as i32) as usize;
    if x1 <= x0 || y1 <= y0 || sw == 0 || sh == 0 {
        return;
    }
    let u0 = uv[0].clamp(0.0, 1.0);
    let v0 = uv[1].clamp(0.0, 1.0);
    let u_span = (uv[2] - uv[0]).clamp(0.0, 1.0);
    let v_span = (uv[3] - uv[1]).clamp(0.0, 1.0);
    let rw = (x1 - x0) as f32;
    let rh = (y1 - y0) as f32;
    let rot = rotation & 3;
    for y in y0..y1 {
        let ny = ((y - y0) as f32 + 0.5) / rh;
        let dst_row = y * dw * 4;
        for x in x0..x1 {
            let nx = ((x - x0) as f32 + 0.5) / rw;
            let (ru, rv) = peerparty_protocol::session::PaneSlot::rotate_uv(nx, ny, rot);
            let sx = (((u0 + ru * u_span) * sw as f32) as usize).min(sw - 1);
            let sy = (((v0 + rv * v_span) * sh as f32) as usize).min(sh - 1);
            let s = (sy * sw + sx) * 4;
            let d = dst_row + x * 4;
            dst[d..d + 4].copy_from_slice(&src[s..s + 4]);
        }
    }
}

fn blend_overlay_rgba_over_bgra(ov: &OverlayPixels, dst: &mut [u8], dw: usize, dh: usize) {
    let ow = ov.width as usize;
    let oh = ov.height as usize;
    let w = dw.min(ow);
    let h = dh.min(oh);
    for y in 0..h {
        let srow = y * ow * 4;
        let drow = y * dw * 4;
        for x in 0..w {
            let s = srow + x * 4;
            let sa = ov.rgba[s + 3];
            if sa == 0 {
                continue;
            }
            let d = drow + x * 4;
            if sa == 255 {
                dst[d] = ov.rgba[s + 2];
                dst[d + 1] = ov.rgba[s + 1];
                dst[d + 2] = ov.rgba[s];
                dst[d + 3] = 255;
            } else {
                let inv = 255u16 - u16::from(sa);
                dst[d] = u16::from(ov.rgba[s + 2]).saturating_add((u16::from(dst[d]) * inv + 127) / 255).min(255) as u8;
                dst[d + 1] = u16::from(ov.rgba[s + 1]).saturating_add((u16::from(dst[d + 1]) * inv + 127) / 255).min(255) as u8;
                dst[d + 2] = u16::from(ov.rgba[s]).saturating_add((u16::from(dst[d + 2]) * inv + 127) / 255).min(255) as u8;
                dst[d + 3] = 255;
            }
        }
    }
}

fn swizzle_bgra_to_rgba_in_place(pixels: &mut [u8]) {
    for px in pixels.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use peerparty_protocol::frame_ring::{pixels_size, slot_bytes};
    use peerparty_protocol::ipc::SurfaceMsg;

    #[test]
    fn swizzle_bgra_to_rgba_swaps_red_and_blue_channels() {
        let mut buf = vec![10, 20, 30, 255, 200, 100, 50, 128];
        swizzle_bgra_to_rgba_in_place(&mut buf);
        assert_eq!(buf, vec![30, 20, 10, 255, 50, 100, 200, 128]);
    }

    /// A pixel file of `w x h` BGRA frames whose slot 2 is `color`, mapped.
    fn frames(dir: &std::path::Path, w: u32, h: u32, color: [u8; 4], format: u32, color_space: u32) -> Arc<PixelFrames> {
        let stride = w * 4;
        let mut bytes = vec![0u8; pixels_size(stride, h).unwrap()];
        let s = slot_bytes(stride, h).unwrap() * 2;
        for px in bytes[s..s + (stride * h) as usize].chunks_mut(4) {
            px.copy_from_slice(&color);
        }
        let path = dir.join(format!("pixels-{w}-{h}-{format}"));
        std::fs::write(&path, &bytes).unwrap();
        let m = SurfaceMsg {
            pid: 1,
            generation: 1,
            textures: Vec::new(),
            content: 0,
            release: 0,
            width: w,
            height: h,
            format,
            api: "vulkan".into(),
            color_space,
            pixels: Some(path.to_string_lossy().into_owned()),
            stride,
        };
        Arc::new(PixelFrames::open(&m).unwrap())
    }

    /// Two panes' frames blitted, scaled, into a target image on this PC's Vulkan device
    /// (skipped without one): each lands in its pane, black around them, an HDR10 one
    /// tone-mapped.
    #[test]
    fn panes_are_blitted_into_their_places() {
        let Some((mut b, _)) = Blitter::new(&[], &[], |_, _| 0, |_, _, _, _, _| true) else {
            eprintln!("no Vulkan device: skipped");
            return;
        };
        let dir = std::env::temp_dir().join(format!("peerparty-vkblit-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let red = frames(&dir, 8, 8, [0, 0, 255, 255], 87, 0);
        // PQ code 520 (100 nits) grey, R10G10B10A2.
        let grey = (520u32 | 520 << 10 | 520 << 20 | 3 << 30).to_le_bytes();
        let hdr = frames(&dir, 4, 4, grey, 24, 12);
        let (w, h) = (64u32, 32u32);
        let (target, target_mem) = b.image(w, h, 0x1 | 0x2).expect("a target");
        let panes = [
            BlitPane { dest: PaneRect { x: 0, y: 0, width: 32, height: 32 }, uv: [0.0, 0.0, 1.0, 1.0], z: 0, rotation: 0, frames: Some(red.clone()), take: Some((2, 7)) },
            BlitPane { dest: PaneRect { x: 40, y: 8, width: 16, height: 16 }, uv: [0.0, 0.0, 1.0, 1.0], z: 1, rotation: 0, frames: Some(hdr.clone()), take: Some((2, 1)) },
            BlitPane { dest: PaneRect { x: 0, y: 0, width: 0, height: 0 }, uv: [0.0, 0.0, 1.0, 1.0], z: 0, rotation: 0, frames: None, take: None },
        ];
        b.wait();
        assert_eq!(b.record(target, (w, h), UNDEFINED, TRANSFER_SRC, &panes), vec![0, 1]);
        assert!(b.submit(0, 0));
        b.wait();
        let (buf, buf_mem, ptr) = b.buffer((w * h * 4) as usize, 0x2).expect("a readback buffer");
        b.read_back(target, w, h, buf);
        let px = |x: u32, y: u32| unsafe { std::slice::from_raw_parts(ptr.add(((y * w + x) * 4) as usize), 4) }.to_vec();
        assert_eq!(px(16, 16), vec![0, 0, 255, 255], "red, scaled to its pane");
        assert_eq!(px(36, 16), vec![0, 0, 0, 255], "black between");
        let g = px(48, 16);
        assert!((183..=189).contains(&g[1]) && g[0] == g[1], "100-nit grey tone-mapped: {g:?}");
        assert_eq!(px(48, 2), vec![0, 0, 0, 255], "black above the second pane");
        // The same frame again isn't staged again; the next is.
        assert_eq!(b.panes[0].as_ref().unwrap().staged, Some((2, 7)));
        unsafe {
            (b.fx.destroy_buffer)(b.dev, buf, 0);
            (b.fx.free_mem)(b.dev, buf_mem, 0);
            (b.fx.destroy_image)(b.dev, target, 0);
            (b.fx.free_mem)(b.dev, target_mem, 0);
        }
        b.forget(0);
        assert!(b.panes[0].is_none());
        drop(b);
        drop((red, hdr));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
