//! A Vulkan game's frames for the session's window (capture.rs). The shared textures are
//! made on a Direct3D 11 device of PeerParty's own on the game's adapter (`D3d11Ring`) and
//! imported into the game's device as images (`VK_KHR_external_memory_win32`, which
//! `create_device` adds to the extensions it asks for); each present copies the swap chain
//! image into a free one on the presenting queue.
//!
//! When the device also supports `VK_KHR_external_semaphore_win32` +
//! `VK_KHR_timeline_semaphore`, `D3d11Ring`'s shared `ID3D11Fence` is imported as a
//! Vulkan timeline semaphore and signalled directly by `vkQueueSubmit`, publishing each
//! slot immediately (`ready > 0`) with zero CPU fence-wait thread or wakeup latency.
//! Otherwise, a lazily-spawned `peerparty-vkframes` worker thread waits on each copy's
//! fence and publishes the slot once finished (`ready` 0), holding it in `in_flight`
//! until then.
//!
//! When the session asks for pixels (`capture::pixels`: a game under Wine, where DXVK and
//! VKD3D bring every Direct3D game here too), each present's image is copied into a
//! host-visible buffer instead, and that thread hands the finished copy's rows to
//! `CpuFrames` (the session's pixel file). Nothing to import then, so a driver without
//! the import extensions still has its frames read back.

use std::ffi::{CStr, c_char};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, mpsc};

use peerparty_base::com::ComPtr;
use peerparty_base::com::d3d11::{ID3D11Device, ID3D11DeviceContext};
use peerparty_protocol::frame_ring::SLOTS;
#[cfg(test)]
use peerparty_vk_proto::vk_ffi::VK_IMAGE_LAYOUT_PRESENT_SRC_KHR as PRESENT_SRC;
pub(super) use peerparty_vk_proto::vk_ffi::VK_QUEUE_FAMILY_IGNORED as IGNORED;
use peerparty_vk_proto::vk_ffi::raw::{
    DedicatedAlloc as Dedicated, ExternalImage, ImportWin32Memory as Import, MappedMemoryRange,
    PfnCmdCopyImage, PfnCmdCopyImageToBuffer, PfnGetMemoryWin32HandleProperties,
    PfnImportSemaphoreWin32Handle, PfnInvalidateMappedMemoryRanges, PfnWaitSemaphores,
    SemaphoreTypeInfo,
};
pub(super) use peerparty_vk_proto::vk_ffi::raw::{
    ImportSemaphoreWin32, SemaphoreWaitInfo, TimelineSemaphoreFeatures, TimelineSubmitInfo,
    Win32Props,
};
use peerparty_vk_proto::vk_ffi::{
    VK_EXTERNAL_MEMORY_HANDLE_TYPE_D3D11_TEXTURE_BIT as D3D11_TEXTURE,
    VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_D3D12_FENCE_BIT as D3D12_FENCE,
    VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL as TRANSFER_DST,
    VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL as TRANSFER_SRC,
    VK_SEMAPHORE_TYPE_TIMELINE as SEMAPHORE_TYPE_TIMELINE,
    VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_TIMELINE_SEMAPHORE_FEATURES,
    VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_2_FEATURES,
};

use super::super::capture::{self, D3d11Ring, Kind, private_device};
use super::super::pixels::{CpuFrames, PixelFile};
use super::{
    BeginInfo, Funcs, ImageInfo, MemAlloc, Pfn, PresentInfo, STATE, SubmitInfo, com, command_ring,
    destroy_ring, made,
};
use crate::log;

#[path = "vkcapture_ops.rs"]
mod vkcapture_ops;

pub(super) use vkcapture_ops::{ImportImageDesc, capture, import_fence, import_image, more};
use vkcapture_ops::{SharedImageDesc, import};

pub(super) struct SwapchainTarget {
    pub swap: u64,
    pub w: u32,
    pub h: u32,
    pub format: u32,
    pub color_space: u32,
}

/// What importing a Direct3D 11 texture takes, by name (core from Vulkan 1.1 but the
/// last; asked for when the device has them, so a 1.0 device works too).
const EXTENSIONS: [&CStr; 4] = [
    c"VK_KHR_external_memory",
    c"VK_KHR_external_memory_win32",
    c"VK_KHR_dedicated_allocation",
    c"VK_KHR_get_memory_requirements2",
];
const WIN32: &CStr = c"VK_KHR_external_memory_win32";
/// What signalling the shared Direct3D 11 content fence directly from `vkQueueSubmit`
/// takes (GPU-to-GPU sync without a CPU `vkWaitForFences` thread).
const SEMAPHORE_EXTENSIONS: [&CStr; 3] = [
    c"VK_KHR_external_semaphore",
    c"VK_KHR_external_semaphore_win32",
    c"VK_KHR_timeline_semaphore",
];
const WIN32_SEMAPHORE: &CStr = c"VK_KHR_external_semaphore_win32";
const TIMELINE_SEMAPHORE: &CStr = c"VK_KHR_timeline_semaphore";

/// Returns true if the `VkDeviceCreateInfo::pNext` chain already contains either
/// `VkPhysicalDeviceTimelineSemaphoreFeatures` (`1000207000`) or
/// `VkPhysicalDeviceVulkan12Features` (`51`), so we don't violate
/// `VUID-VkDeviceCreateInfo-pNext-02830` by chaining a duplicate.
pub(super) fn has_timeline_feature_struct(mut next: usize) -> bool {
    #[repr(C)]
    struct BaseIn {
        s_type: u32,
        next: usize,
    }
    for _ in 0..64 {
        if next < 0x10000
            || !next.is_multiple_of(std::mem::align_of::<BaseIn>())
            || !crate::sys::win::readable(next, std::mem::size_of::<BaseIn>())
        {
            return false;
        }
        // SAFETY: `next` is >= 0x10000, aligned to `BaseIn`, and verified readable for `size_of::<BaseIn>()`.
        let header = unsafe { &*(next as *const BaseIn) };
        if header.s_type == VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_TIMELINE_SEMAPHORE_FEATURES
            || header.s_type == VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_2_FEATURES
        {
            return true;
        }
        next = header.next;
    }
    false
}

/// Planned device extensions for Vulkan capture.
pub(super) struct ExtensionPlan {
    /// Combined list including memory-import and (when supported) timeline/win32 semaphore
    /// extensions, or `None` if nothing needed to be added to the game's list.
    pub list: Option<Vec<*const c_char>>,
    /// Memory-import-only fallback list (used if the driver rejects timeline/win32
    /// semaphore extensions or feature struct).
    pub mem_only: Option<Vec<*const c_char>>,
    /// Physical device supports `VK_KHR_external_memory_win32`.
    pub can_import: bool,
    /// Physical device supports `VK_KHR_external_semaphore_win32` + `VK_KHR_timeline_semaphore`.
    pub can_timeline: bool,
}

/// `VkDeviceCreateInfo`.
#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct DeviceCreateInfo {
    pub s_type: u32,
    pub next: usize,
    pub flags: u32,
    pub queue_count: u32,
    pub queues: usize,
    pub layer_count: u32,
    pub layers: usize,
    pub ext_count: u32,
    pub exts: *const *const c_char,
    pub features: usize,
}

const MAX_DEVICE_EXTENSIONS: usize = 4096;

/// The extension names `info` asks for.
fn asked(info: &DeviceCreateInfo) -> Vec<*const c_char> {
    if info.exts.is_null() || info.ext_count == 0 {
        return Vec::new();
    }
    let count = (info.ext_count as usize).min(MAX_DEVICE_EXTENSIONS);
    let Some(bytes) = count.checked_mul(std::mem::size_of::<*const c_char>()) else {
        return Vec::new();
    };
    if !crate::sys::win::readable(info.exts as usize, bytes) {
        return Vec::new();
    }
    // SAFETY: `info.exts` was just verified non-null and readable for `count` pointers.
    let Some(exts) =
        (unsafe { crate::sys::ffi::bounded_slice(info.exts, count, MAX_DEVICE_EXTENSIONS) })
    else {
        return Vec::new();
    };
    exts.to_vec()
}

const VK_MAX_EXTENSION_NAME_SIZE: usize = 256;

fn has(list: &[*const c_char], name: &CStr) -> bool {
    list.iter().any(|p| {
        if p.is_null() {
            return false;
        }
        let Some(end) = crate::sys::win::readable_end(*p as usize) else {
            return false;
        };
        let max_bytes = end
            .saturating_sub(*p as usize)
            .min(VK_MAX_EXTENSION_NAME_SIZE);
        // SAFETY: `*p` is non-null and readable for at least `max_bytes`.
        let cstr = unsafe { crate::sys::ffi::bounded_cstr(*p, max_bytes) };
        cstr == Some(name)
    })
}

/// The physical device's extensions.
fn device_extensions(phys: usize) -> Vec<String> {
    type Enumerate =
        unsafe extern "system" fn(usize, *const c_char, *mut u32, *mut [u8; 260]) -> i32;
    let Some(f) = com::proc(super::module(), c"vkEnumerateDeviceExtensionProperties") else {
        return Vec::new();
    };
    // SAFETY: `vkEnumerateDeviceExtensionProperties` matches `Enumerate`.
    let f: Enumerate = unsafe { std::mem::transmute(f) };
    let mut n = 0u32;
    // SAFETY: Querying extension count with null output array.
    if unsafe { f(phys, std::ptr::null(), &mut n, std::ptr::null_mut()) } != 0 {
        return Vec::new();
    }
    let mut props = vec![[0u8; 260]; n as usize];
    // SAFETY: `props` has capacity for `n` `VkExtensionProperties` entries.
    if unsafe { f(phys, std::ptr::null(), &mut n, props.as_mut_ptr()) } < 0 {
        return Vec::new();
    }
    props
        .iter()
        .take(n as usize)
        .filter_map(|p| CStr::from_bytes_until_nul(&p[..256]).ok())
        .map(|c| c.to_string_lossy().into_owned())
        .collect()
}

/// The extension plan for a split-screen copy's device: the game's extensions plus what
/// importing shared textures (and, when available, signalling the shared content fence
/// via timeline semaphore) takes that `phys` has and the game didn't ask for.
pub(super) fn extensions_for(phys: usize, info: &DeviceCreateInfo) -> ExtensionPlan {
    let mut mem_list = asked(info);
    let have = device_extensions(phys);
    if !have.iter().any(|e| e.as_bytes() == WIN32.to_bytes()) {
        log!(
            "video: this Vulkan device can't import shared textures; the session shows the copy's window instead"
        );
        return ExtensionPlan {
            list: None,
            mem_only: None,
            can_import: false,
            can_timeline: false,
        };
    }
    let before = mem_list.len();
    for e in EXTENSIONS {
        if !has(&mem_list, e) && have.iter().any(|h| h.as_bytes() == e.to_bytes()) {
            mem_list.push(e.as_ptr());
        }
    }
    let mem_only = (mem_list.len() > before).then(|| mem_list.clone());
    let can_timeline = have
        .iter()
        .any(|e| e.as_bytes() == WIN32_SEMAPHORE.to_bytes())
        && have
            .iter()
            .any(|e| e.as_bytes() == TIMELINE_SEMAPHORE.to_bytes());
    let mut full = mem_list;
    if can_timeline {
        for e in SEMAPHORE_EXTENSIONS {
            if !has(&full, e) && have.iter().any(|h| h.as_bytes() == e.to_bytes()) {
                full.push(e.as_ptr());
            }
        }
    }
    let list = (full.len() > before).then_some(full);
    ExtensionPlan {
        list,
        mem_only,
        can_import: true,
        can_timeline,
    }
}

/// The adapter's LUID, for a Direct3D 11 device on the same one (Vulkan 1.1 devices).
pub(super) fn luid(phys: usize) -> Option<(u32, i32)> {
    let m = super::module();
    type Props = unsafe extern "system" fn(usize, *mut [u64; 128]);
    // SAFETY: `vkGetPhysicalDeviceProperties` matches `Props`.
    let props: Props =
        unsafe { std::mem::transmute(com::proc(m, c"vkGetPhysicalDeviceProperties")?) };
    let mut p = [0u64; 128];
    // SAFETY: `phys` is a valid `VkPhysicalDevice` and `p` is sized for `VkPhysicalDeviceProperties`.
    unsafe { props(phys, &mut p) };
    let api = p[0] as u32;
    if api < (1 << 22 | 1 << 12) {
        return None;
    }
    #[repr(C)]
    struct IdProps {
        s_type: u32,
        next: usize,
        device_uuid: [u8; 16],
        driver_uuid: [u8; 16],
        luid: [u8; 8],
        node_mask: u32,
        luid_valid: u32,
    }
    #[repr(C)]
    struct Props2 {
        s_type: u32,
        next: *mut IdProps,
        props: [u64; 128],
    }
    type Props2Fn = unsafe extern "system" fn(usize, *mut Props2);
    // SAFETY: `vkGetPhysicalDeviceProperties2` matches `Props2Fn`.
    let props2: Props2Fn =
        unsafe { std::mem::transmute(com::proc(m, c"vkGetPhysicalDeviceProperties2")?) };
    let mut id = IdProps {
        s_type: 1000071004,
        next: 0,
        device_uuid: [0; 16],
        driver_uuid: [0; 16],
        luid: [0; 8],
        node_mask: 0,
        luid_valid: 0,
    };
    let mut p2 = Props2 {
        s_type: 1000059001,
        next: &mut id,
        props: [0; 128],
    };
    // SAFETY: `p2` and `id` are initialized stack locals with matching Vulkan `sType` values.
    unsafe { props2(phys, &mut p2) };
    (id.luid_valid != 0).then(|| {
        (
            u32::from_le_bytes([id.luid[0], id.luid[1], id.luid[2], id.luid[3]]),
            i32::from_le_bytes([id.luid[4], id.luid[5], id.luid[6], id.luid[7]]),
        )
    })
}

/// A swap chain format's Direct3D 11 twin (a texture of it imports as that Vulkan format,
/// which a copy from the sRGB view of the same bytes also fits).
pub(super) fn twin(vk: u32) -> Option<(u32, u32)> {
    peerparty_vk_proto::vk_swapchain::virtual_swapchain_format_pair(vk)
}

/// A `VkColorSpaceKHR`'s `DXGI_COLOR_SPACE_TYPE` (what the session reads frames as).
pub(super) fn dxgi_color_space(vk: u32) -> u32 {
    peerparty_vk_proto::dmabuf::vk_color_space_to_dxgi(vk)
}

/// A swap chain format's `DXGI_FORMAT` for its pixels read back, and its bytes per pixel.
fn pixel_format(vk: u32) -> Option<(u32, u32)> {
    peerparty_vk_proto::dmabuf::vk_format_dxgi_and_bpp(vk)
}

/// The few device functions the copy needs that the overlay's `Funcs` doesn't.
pub(super) struct More {
    copy_image: PfnCmdCopyImage,
    copy_to_buffer: PfnCmdCopyImageToBuffer,
    /// Only for importing shared textures.
    pub(super) win32_props: Option<PfnGetMemoryWin32HandleProperties>,
    /// Imports `D3d11Ring`'s shared `ID3D11Fence` as a Vulkan timeline semaphore.
    pub(super) import_sem_win32: Option<PfnImportSemaphoreWin32Handle>,
    /// Waits on one or more timeline semaphores (`vkWaitSemaphores` / `vkWaitSemaphoresKHR`).
    pub(super) wait_semaphores: Option<PfnWaitSemaphores>,
    /// Invalidates non-coherent `HOST_CACHED` readback memory before CPU reads.
    invalidate_mem: Option<PfnInvalidateMappedMemoryRanges>,
}

struct Entry {
    cmd: usize,
    fence: u64,
    sem: u64,
    busy: Arc<AtomicBool>,
    /// True when submitted on the GPU-to-GPU timeline-fence path without a worker job;
    /// reclaimed via non-blocking `vkWaitForFences(..., 0)`.
    gpu_pending: bool,
}

/// What the thread does once a copy's fence is signalled.
enum Done {
    /// Publish the slot it went into, and let it go (`in_flight`).
    Publish {
        generation: u32,
        slot: usize,
        in_flight: Arc<[AtomicU32; SLOTS]>,
    },
    /// Hand the rows read back (at `bits`, `stride` apart) straight to the pixel file
    /// without locking `CpuFrames` across the multi-MB memcpy.
    DeliverFile {
        bits: usize,
        stride: u32,
        mem: u64,
        coherent: bool,
        file: Arc<PixelFile>,
    },
    /// Fallback when `CpuFrames` writes into a non-file target.
    Deliver {
        bits: usize,
        kind: Kind,
        stride: u32,
        mem: u64,
        coherent: bool,
        frames: Arc<peerparty_base::sync::traced::Mutex<CpuFrames>>,
    },
}

struct Job {
    fence: u64,
    done: Done,
    busy: Arc<AtomicBool>,
}

/// Pixel mode: per copy in flight, the host-visible cached buffer its image goes into;
/// the frames they're for, and a cached `Arc<PixelFile>` for lock-free slot checks.
struct Readback {
    buffers: Vec<(u64, u64, *mut u8, bool)>,
    kind: Kind,
    stride: u32,
    frames: Arc<peerparty_base::sync::traced::Mutex<CpuFrames>>,
    cached_file: Option<(u64, Arc<PixelFile>)>,
}

/// One device's capture state. The Vulkan objects go with `destroy` (with the device's
/// functions); dropped, it ends its thread and lets go of its Direct3D 11 device.
pub(super) struct VkCapture {
    luid: Option<(u32, i32)>,
    /// PeerParty's Direct3D 11 device and context (made at the first frame).
    private: Option<(ComPtr<ID3D11Device>, ComPtr<ID3D11DeviceContext>)>,
    ring: Option<D3d11Ring>,
    /// Per slot: the imported image and its memory.
    images: Vec<(u64, u64)>,
    /// `D3d11Ring`'s shared `ID3D11Fence` imported as a Vulkan timeline semaphore, when
    /// supported (signals GPU-to-GPU directly from `vkQueueSubmit` with no worker thread).
    content_sem: Option<u64>,
    /// The swap chain, size, format and colour space the ring is for (also when it
    /// couldn't be made), and the session's setup (`capture::epoch`).
    made_for: (u64, u32, u32, u32, u32, u64),
    vk_format: u32,
    pool: Option<(u32, u64)>,
    entries: Vec<Entry>,
    next: usize,
    tx: Option<mpsc::Sender<Job>>,
    /// The thread publishing finished copies, and what tells it to stop waiting.
    thread: Option<std::thread::JoinHandle<()>>,
    stop: Arc<AtomicBool>,
    /// Per slot: the generation a copy into it is under way for (0: none).
    in_flight: Arc<[AtomicU32; SLOTS]>,
    pub(super) more: Option<More>,
    /// The device can import shared textures (else its frames can only be read back).
    can_import: bool,
    /// The device also enabled `VK_KHR_external_semaphore_win32` + timeline semaphores.
    can_timeline: bool,
    readback: Option<Readback>,
    /// True while `capture::dmabuf_active()` is set and CPU pixel readback is bypassed.
    dmabuf_bypass: bool,
}

// SAFETY: `VkCapture` is owned behind `STATE.world`'s mutex; raw mapped pointers remain
// valid until their `VkDeviceMemory` is freed in `destroy`/`free_readback`.
unsafe impl Send for VkCapture {}

impl VkCapture {
    pub(super) fn new(luid: Option<(u32, i32)>, can_import: bool, can_timeline: bool) -> VkCapture {
        VkCapture {
            luid,
            private: None,
            ring: None,
            images: Vec::new(),
            content_sem: None,
            made_for: (0, 0, 0, 0, 0, 0),
            vk_format: 0,
            pool: None,
            entries: Vec::new(),
            next: 0,
            tx: None,
            thread: None,
            stop: Arc::new(AtomicBool::new(false)),
            in_flight: Arc::new([const { AtomicU32::new(0) }; SLOTS]),
            more: None,
            can_import,
            can_timeline,
            readback: None,
            dmabuf_bypass: false,
        }
    }

    /// Whether the device supports both Win32 external memory import and Win32 external
    /// timeline semaphore import (required for zero-copy virtual Vulkan swapchains).
    pub(super) fn can_virtual(&self) -> bool {
        self.can_import && self.can_timeline
    }

    /// Returns `Some(luid)` if `ensure` will need to create a private D3D11 device.
    pub(super) fn needs_private(&self, target: &SwapchainTarget) -> Option<Option<(u32, i32)>> {
        let want = (
            target.swap,
            target.w,
            target.h,
            target.format,
            target.color_space,
            capture::epoch(),
        );
        (self.private.is_none() && self.made_for != want && twin(target.format).is_some())
            .then_some(self.luid)
    }

    /// Returns `Some(luid)` if no private D3D11 device has been created yet.
    pub(super) fn needs_private_device(&self) -> Option<Option<(u32, i32)>> {
        self.private.is_none().then_some(self.luid)
    }

    /// Returns the raw pointer to PeerParty's private D3D11 device, if already created.
    pub(super) fn private_raw(&self) -> Option<usize> {
        self.private.as_ref().map(|(dev, _)| dev.as_raw())
    }

    /// Installs a private D3D11 device created outside `STATE.world`, returning any raced
    /// duplicate so the caller can drop it after releasing the lock.
    pub(super) fn install_private(
        &mut self,
        pair: (ComPtr<ID3D11Device>, ComPtr<ID3D11DeviceContext>),
    ) -> Option<(ComPtr<ID3D11Device>, ComPtr<ID3D11DeviceContext>)> {
        if self.private.is_none() {
            self.private = Some(pair);
            None
        } else {
            Some(pair)
        }
    }

    /// Returns PeerParty's private D3D11 device on this adapter, creating it lazily.
    pub(super) fn ensure_private(&mut self) -> Option<usize> {
        if self.private.is_none() {
            self.private = private_device(self.luid).and_then(|(d, c)| {
                // SAFETY: `private_device` transfers newly created owned COM pointers.
                unsafe { Some((ComPtr::from_raw(d)?, ComPtr::from_raw(c)?)) }
            });
        }
        self.private.as_ref().map(|(dev, _)| dev.as_raw())
    }

    /// Loads `More` device function pointers lazily.
    pub(super) fn ensure_more(&mut self, dev: usize) -> Option<&More> {
        if self.more.is_none() {
            let gdpa = super::HOOKS.detours.get_device_proc.get()?;
            self.more = more(|n| {
                // SAFETY: `dev` is a live `VkDevice` and `n` is a NUL-terminated Vulkan proc name.
                unsafe { gdpa.call(dev, n.as_ptr()) }
            });
        }
        self.more.as_ref()
    }

    /// Whether it made anything (on the device or its own).
    pub(super) fn made_anything(&self) -> bool {
        self.private.is_some() || self.pool.is_some() || self.readback.is_some()
    }

    /// Everything it made on `dev` (idle): the thread ends first.
    pub(super) fn destroy(&mut self, fx: &Funcs, dev: usize) {
        self.idle(Some(fx), dev);
        self.end_thread();
        self.free_images(fx, dev);
        self.free_readback(fx, dev);
        if let Some((_, pool)) = self.pool.take() {
            let ring = self
                .entries
                .drain(..)
                .map(|e| (e.cmd, e.fence, e.sem))
                .collect();
            destroy_ring(fx, dev, pool, ring);
        }
    }

    /// Tells the thread to stop (it finishes the copy it waits on, a tenth of a second at
    /// most once the device is idle) and waits for it.
    fn end_thread(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.tx = None;
        if let Some(t) = self.thread.take()
            && t.join().is_err()
        {
            log!("video: Vulkan capture worker thread panicked");
        }
    }

    fn free_readback(&mut self, fx: &Funcs, dev: usize) {
        if let Some(r) = self.readback.take() {
            for (buf, mem, _, _) in r.buffers {
                // SAFETY: Device is idle or tearing down; freeing owned readback buffers/memory.
                unsafe {
                    (fx.destroy_buffer)(dev, buf, 0);
                    (fx.free_mem)(dev, mem, 0);
                }
            }
        }
    }

    fn drop_readback(&mut self, fx: &Funcs, dev: usize) -> bool {
        if !self.idle(Some(fx), dev) {
            return false;
        }
        self.free_readback(fx, dev);
        true
    }

    /// Pixel mode's buffers, one per copy in flight, for frames of `kind`.
    fn ensure_readback(
        &mut self,
        fx: &Funcs,
        dev: usize,
        phys: usize,
        kind: Kind,
        bpp: u32,
    ) -> bool {
        if self.readback.as_ref().is_some_and(|r| r.kind == kind) {
            return true;
        }
        let frames = self.readback.as_ref().map(|r| r.frames.clone());
        if !self.drop_readback(fx, dev) {
            return false;
        }
        let Some(stride) = kind.width.checked_mul(bpp) else {
            return false;
        };
        let Some(size) = (stride as usize)
            .checked_mul(kind.height as usize)
            .filter(|&s| s > 0)
        else {
            return false;
        };
        let mut buffers = Vec::new();
        for _ in 0..SLOTS + 1 {
            // TRANSFER_DST, preferring HOST_CACHED for fast CPU readback.
            match super::readback_buffer(fx, dev, phys, size, 0x2) {
                Some(b) => buffers.push(b),
                None => {
                    log!("video: no host-visible Vulkan buffer for reading frames back");
                    for (buf, mem, _, _) in buffers {
                        // SAFETY: Cleaning up unused buffers allocated in this failed loop.
                        unsafe {
                            (fx.destroy_buffer)(dev, buf, 0);
                            (fx.free_mem)(dev, mem, 0);
                        }
                    }
                    return false;
                }
            }
        }
        let frames = frames.unwrap_or_else(|| {
            Arc::new(peerparty_base::sync::traced::Mutex::new(
                "video.vkcapture.frames",
                CpuFrames::new(self.luid, "vulkan"),
            ))
        });
        self.readback = Some(Readback {
            buffers,
            kind,
            stride,
            frames,
            cached_file: None,
        });
        true
    }

    /// Reclaims any GPU-fenced command buffers whose fences have already completed.
    fn reclaim_gpu(&mut self, fx: &Funcs, dev: usize) {
        for e in &mut self.entries {
            if e.gpu_pending {
                // SAFETY: `dev` and `e.fence` are live Vulkan handles.
                if unsafe { (fx.wait_fences)(dev, 1, &e.fence, 1, 0) } == 0 {
                    e.gpu_pending = false;
                }
            }
        }
    }

    /// Snapshots pending GPU fences and worker busy flags so callers can wait outside `STATE.world`.
    pub(super) fn pending_for_idle(&self) -> (Vec<u64>, Vec<Arc<AtomicBool>>) {
        let fences = self
            .entries
            .iter()
            .filter(|e| e.gpu_pending)
            .map(|e| e.fence)
            .collect();
        let busy = self
            .entries
            .iter()
            .filter(|e| e.busy.load(Ordering::Acquire))
            .map(|e| e.busy.clone())
            .collect();
        (fences, busy)
    }

    /// Marks entries whose fences finished or returned device-lost while waiting outside the lock.
    pub(super) fn mark_idle_completed(&mut self, completed_fences: &[u64]) {
        for e in &mut self.entries {
            if e.gpu_pending && completed_fences.contains(&e.fence) {
                e.gpu_pending = false;
            }
        }
    }

    /// Waits (a second at most) for every copy in flight, so images can go: false when
    /// some are still going.
    pub(super) fn idle(&mut self, fx: Option<&Funcs>, dev: usize) -> bool {
        let start = std::time::Instant::now();
        if let Some(fx) = fx {
            for e in &mut self.entries {
                if !e.gpu_pending {
                    continue;
                }
                let rem_ns = 1_000_000_000u64.saturating_sub(start.elapsed().as_nanos() as u64);
                // SAFETY: `dev` and `e.fence` are live Vulkan handles.
                let r = unsafe { (fx.wait_fences)(dev, 1, &e.fence, 1, rem_ns) };
                if r == 0 {
                    e.gpu_pending = false;
                } else if r < 0 {
                    // Device lost: stop waiting.
                    e.gpu_pending = false;
                } else {
                    return false;
                }
            }
        }
        while self.entries.iter().any(|e| e.busy.load(Ordering::Acquire)) {
            if start.elapsed().as_millis() >= 1000 {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        true
    }

    fn free_images(&mut self, fx: &Funcs, dev: usize) {
        if let Some(sem) = self.content_sem.take() {
            // SAFETY: Device is idle or tearing down; destroying owned timeline semaphore.
            unsafe { (fx.destroy_semaphore)(dev, sem, 0) };
        }
        for (image, mem) in self.images.drain(..) {
            // SAFETY: Device is idle or tearing down; freeing owned imported images/memory.
            unsafe {
                (fx.destroy_image)(dev, image, 0);
                (fx.free_mem)(dev, mem, 0);
            }
        }
        self.ring = None;
    }

    fn drop_images(&mut self, fx: &Funcs, dev: usize) -> bool {
        if !self.idle(Some(fx), dev) {
            return false;
        }
        self.free_images(fx, dev);
        true
    }

    /// The ring and its images for frames of `target` (swapchain handle, w x h, Vulkan
    /// `format` and `color_space`).
    fn ensure(&mut self, fx: &Funcs, dev: usize, phys: usize, target: SwapchainTarget) -> bool {
        let SwapchainTarget {
            swap,
            w,
            h,
            format,
            color_space,
        } = target;
        let want = (swap, w, h, format, color_space, capture::epoch());
        if self.made_for == want {
            return self.ring.is_some();
        }
        let prev_gen = self.ring.as_ref().map(|r| r.generation);
        if !self.drop_images(fx, dev) {
            return false;
        }
        self.made_for = want;
        let Some((dxgi, vk)) = twin(format) else {
            log!(
                "video: Vulkan frames in format {format} can't be shared; the session shows the copy's window instead"
            );
            return false;
        };
        let Some(device) = self.ensure_private() else {
            return false;
        };
        let Some(mut ring) = D3d11Ring::new(device, w, h, dxgi, 0x08 | 0x20) else {
            return false;
        };
        ring.color_space = dxgi_color_space(color_space);
        let Some(more) = self.more.as_ref() else {
            return false;
        };
        for slot in 0..SLOTS {
            match import(
                fx,
                more,
                dev,
                phys,
                SharedImageDesc {
                    handle: ring.handle(slot) as usize,
                    w,
                    h,
                    format: vk,
                },
            ) {
                Some(im) => self.images.push(im),
                None => {
                    log!("video: a shared texture couldn't be imported into the Vulkan device");
                    self.free_images(fx, dev);
                    return false;
                }
            }
        }
        self.content_sem = import_fence(fx, more, dev, ring.content_handle() as usize);
        if self.content_sem.is_some() {
            log!("video: Vulkan capture using GPU-to-GPU D3D11 timeline fence");
        }
        self.vk_format = vk;
        ring.report_replacing(prev_gen, "vulkan");
        self.ring = Some(ring);
        true
    }

    /// The command pool and copies in flight on queue `family`. The `peerparty-vkframes`
    /// worker thread is only spawned lazily by `ensure_worker` when GPU-to-GPU timeline
    /// fence signalling isn't available (or in CPU readback pixel mode).
    fn ensure_pool(&mut self, fx: &Funcs, dev: usize, family: u32) -> bool {
        if self.pool.is_some_and(|p| p.0 == family) {
            return true;
        }
        if self.pool.is_some() {
            // Presents from another family: kept simple, not copied.
            crate::log_throttled!(1, |_| {
                log!(
                    "video: the game presents on Vulkan queues of more than one family; frames presented on family {family} aren't copied for the session"
                );
            });
            return false;
        }
        let Some((pool, ring, _)) = command_ring(fx, dev, family, SLOTS + 1, false) else {
            return false;
        };
        self.entries = ring
            .into_iter()
            .map(|(cmd, fence, sem)| Entry {
                cmd,
                fence,
                sem,
                busy: Arc::new(AtomicBool::new(false)),
                gpu_pending: false,
            })
            .collect();
        self.pool = Some((family, pool));
        true
    }

    /// Lazily spawns the `peerparty-vkframes` fence-wait thread for fallback GPU copies
    /// (without timeline semaphores) and CPU pixel readback.
    fn ensure_worker(&mut self, fx: &Funcs, dev: usize) -> bool {
        if self.tx.is_some() {
            return true;
        }
        let (tx, rx) = mpsc::channel::<Job>();
        let wait = fx.wait_fences as usize;
        let invalidate = self
            .more
            .as_ref()
            .and_then(|m| m.invalidate_mem)
            .map_or(0usize, |f| f as usize);
        let stop = self.stop.clone();
        let spawned = std::thread::Builder::new()
            .name("peerparty-vkframes".into())
            .spawn(move || {
                // SAFETY: `wait` is `fx.wait_fences`, matching `vkWaitForFences`.
                let wait: unsafe extern "system" fn(usize, u32, *const u64, u32, u64) -> i32 =
                    unsafe { std::mem::transmute(wait) };
                let invalidate: Option<
                    unsafe extern "system" fn(usize, u32, *const MappedMemoryRange) -> i32,
                > = (invalidate != 0).then(|| {
                    // SAFETY: `invalidate` is `vkInvalidateMappedMemoryRanges`.
                    unsafe { std::mem::transmute(invalidate) }
                });
                let invalidate_if_non_coherent = |mem: u64, coherent: bool| {
                    if !coherent && let Some(inv) = invalidate {
                        let range = MappedMemoryRange {
                            s_type: 6,
                            next: 0,
                            memory: mem,
                            offset: 0,
                            size: u64::MAX,
                        };
                        // SAFETY: `mem` is mapped readback memory on `dev`.
                        unsafe { inv(dev, 1, &range) };
                    }
                };
                for job in rx {
                    loop {
                        // SAFETY: `dev` and `job.fence` remain alive while jobs are processed.
                        let r = unsafe { wait(dev, 1, &job.fence, 1, 100_000_000) };
                        if r == 0 {
                            match &job.done {
                                Done::Publish {
                                    generation, slot, ..
                                } => capture::publish(*generation, *slot, 0),
                                Done::DeliverFile {
                                    bits,
                                    stride,
                                    mem,
                                    coherent,
                                    file,
                                } => {
                                    invalidate_if_non_coherent(*mem, *coherent);
                                    // SAFETY: Fence signalled; mapped buffer remains live until `end_thread`.
                                    unsafe {
                                        file.deliver_slot(*bits as *const u8, *stride as usize)
                                    };
                                }
                                Done::Deliver {
                                    bits,
                                    kind,
                                    stride,
                                    mem,
                                    coherent,
                                    frames,
                                } => {
                                    invalidate_if_non_coherent(*mem, *coherent);
                                    let mut f = crate::sys::lock(frames);
                                    // SAFETY: Fence signalled; mapped buffer remains live until `end_thread`.
                                    unsafe {
                                        f.deliver(*kind, *bits as *const u8, *stride as usize)
                                    };
                                }
                            }
                            break;
                        }
                        // The device is lost, or going (`end_thread`): not waited on any more.
                        if r < 0 || stop.load(Ordering::Acquire) {
                            break;
                        }
                    }
                    if let Done::Publish {
                        generation,
                        slot,
                        in_flight,
                    } = &job.done
                    {
                        let _ = in_flight[*slot].compare_exchange(
                            *generation,
                            0,
                            Ordering::AcqRel,
                            Ordering::Acquire,
                        );
                    }
                    job.busy.store(false, Ordering::Release);
                }
            });
        let Ok(thread) = spawned else {
            return false;
        };
        self.tx = Some(tx);
        self.thread = Some(thread);
        true
    }
}

impl Drop for VkCapture {
    fn drop(&mut self) {
        // Ensure the worker thread stops and exits before releasing `tx`/`ring` so it
        // cannot wait on destroyed fences or read unmapped memory.
        self.end_thread();
        self.ring = None;
    }
}

#[cfg(test)]
#[path = "vkcapture_tests.rs"]
mod tests;
