//! Zero-copy virtual DXGI swapchain for native Windows Direct3D 11 and Direct3D 12 split-screen.
//!
//! Instead of creating a hidden DXGI swapchain on the cloaked game window plus a second
//! shared capture ring and running a full-resolution `CopyResource` on every `Present`,
//! a virtual swapchain hands the game `SLOTS` shared textures (`ID3D11Texture2D` or
//! committed `ID3D12Resource`) directly. On `Present` / `Present1`, PeerParty draws the
//! in-game overlay if visible, signals the shared content fence directly on the game's
//! `ID3D11DeviceContext4` or `ID3D12CommandQueue` (zero real DXGI `Present`), publishes
//! `(generation, slot, fence_value)` to `RingHeader`, paces the frame, and rotates to
//! the next free slot.

mod com;
mod d3d11_ring;
mod d3d11_views;
mod d3d12_ring;
mod policy;
#[cfg(test)]
mod tests;

pub(super) use policy::should_try;
pub(crate) use policy::{
    d3d11_get_buffer_slot, d3d11_needs_copy_out, d3d11_zero_copy_pool, is_bitblt_swap_effect,
    is_eligible_d3d11_desc, is_eligible_desc, is_flip_swap_effect, is_supported_d3d11_format,
    is_supported_format, pick_cached_copy_slot, pick_next_slot_excluding,
    virtual_swapchain_allowed_val,
};
#[cfg(test)]
pub(crate) use policy::{is_virtual_swapchain_enabled_val, pick_next_slot};

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use peerparty_base::com::d3d11::IDXGIFactory1;
use peerparty_base::com::{ComPtr, ComRef, IUnknown};
use peerparty_base::sync::traced::Mutex;
use peerparty_protocol::frame_ring::{
    COLOR_SPACE_HDR10, COLOR_SPACE_SCRGB, COLOR_SPACE_SRGB, SLOTS,
};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, RECT};
use windows_sys::Win32::System::Threading::{
    CreateEventW, CreateSemaphoreW, ResetEvent, WaitForSingleObject,
};
use windows_sys::Win32::UI::WindowsAndMessaging::GetClientRect;

use self::com::{
    ComPtrExt, D3d12CommandQueueExt, DxgiAdapter1Ext, DxgiFactory1VscExt, FenceExt, FenceInterface,
    ID3D12CommandQueue, IDXGIOutput, SharedFence, SwapChain4Vtbl, VTABLE, query_d3d11_device,
};
use self::d3d11_ring::SharedD3d11Ring;
use self::d3d12_ring::SharedD3d12Ring;
use super::capture;
use super::com::Guid;
use super::dxgi::SwapChainDesc;
use super::fullscreen::FullscreenDesc;
use super::{d3d11, d3d12};
use crate::log;

const S_OK: i32 = 0;
const E_NOINTERFACE: i32 = 0x8000_4002u32 as i32;
const E_INVALIDARG: i32 = 0x8007_0057u32 as i32;
use crate::video::E_FAIL;
const DXGI_ERROR_INVALID_CALL: i32 = 0x887A_0001u32 as i32;
const DXGI_ERROR_NOT_FOUND: i32 = 0x887A_0002u32 as i32;
const DXGI_ERROR_MORE_DATA: i32 = 0x887A_0003u32 as i32;

const DXGI_SWAP_EFFECT_DISCARD: u32 = 0;
const DXGI_SWAP_EFFECT_SEQUENTIAL: u32 = 1;
const DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL: u32 = 3;
const DXGI_SWAP_EFFECT_FLIP_DISCARD: u32 = 4;
const DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT: u32 = 0x40;
const DXGI_USAGE_SHADER_INPUT: u32 = 0x10;
const DXGI_USAGE_UNORDERED_ACCESS: u32 = 0x400;
const D3D11_MAX_MULTISAMPLE_SAMPLE_COUNT: u32 = 32;
const DXGI_PRESENT_TEST: u32 = 0x1;
const DXGI_SWAP_CHAIN_COLOR_SPACE_SUPPORT_FLAG_PRESENT: u32 = 0x1;
const DXGI_MODE_ROTATION_IDENTITY: u32 = 1;

/// Minimum swapchain dimension eligible for zero-copy virtualization.
/// Smaller helper/probe swapchains (such as 1x1 dummy windows created on
/// background threads) fall through to DXGI so they neither trigger
/// `CreateSharedHandle` on unsuited devices nor displace the main ring.
const MIN_DIMENSION: u32 = 16;
const MAX_DIMENSION: u32 = 16_384;
const GENERIC_ALL: u32 = 0x1000_0000;
const STATE_COMMON: u32 = 0;
const SLOT_WAIT_CAP_MS: u64 = 20;
const D3D11_BIND_SHADER_RESOURCE: u32 = 0x8;
const D3D11_BIND_RENDER_TARGET: u32 = 0x20;
const D3D11_BIND_UNORDERED_ACCESS: u32 = 0x80;
/// `D3D11_RESOURCE_MISC_SHARED | D3D11_RESOURCE_MISC_SHARED_NTHANDLE`.
const D3D11_RESOURCE_MISC_SHARED_NT: u32 = 0x2 | 0x800;
/// `DXGI_SHARED_RESOURCE_READ | DXGI_SHARED_RESOURCE_WRITE`.
const DXGI_SHARED_RESOURCE_READ_WRITE: u32 = 0x8000_0000 | 1;
const D3D11_FENCE_FLAG_SHARED: u32 = 0x2;

const IID_IUNKNOWN: Guid = Guid(
    0x00000000,
    0x0000,
    0x0000,
    [0xc0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46],
);
const IID_IDXGIOBJECT: Guid = Guid(
    0xaec22fb8,
    0x76f3,
    0x4639,
    [0x9b, 0xe0, 0x28, 0xeb, 0x43, 0xa6, 0x7a, 0x2e],
);
const IID_IDXGIDEVICESUBOBJECT: Guid = Guid(
    0x3d3e0379,
    0xf9de,
    0x4d58,
    [0xbb, 0x6c, 0x18, 0xd6, 0x29, 0x92, 0xf1, 0xa6],
);
const IID_IDXGISWAPCHAIN: Guid = Guid(
    0x310d36a0,
    0xd2e7,
    0x4c0a,
    [0xaa, 0x04, 0x6a, 0x9d, 0x23, 0xb8, 0x88, 0x6a],
);
const IID_IDXGISWAPCHAIN1: Guid = Guid(
    0x790a45f7,
    0x0d42,
    0x4876,
    [0x98, 0x3a, 0x0a, 0x55, 0xcf, 0xe6, 0xf4, 0xaa],
);
const IID_IDXGISWAPCHAIN2: Guid = Guid(
    0xa8be2ac4,
    0x199f,
    0x4946,
    [0xb3, 0x31, 0x79, 0x59, 0x9f, 0xb9, 0x8d, 0xe7],
);
const IID_IDXGISWAPCHAIN4: Guid = Guid(
    0x3d585d5a,
    0xbd4a,
    0x489e,
    [0xb1, 0xf4, 0x3d, 0xbc, 0xb6, 0x45, 0x2f, 0xfb],
);

/// `DXGI_SWAP_CHAIN_DESC1`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct SwapChainDesc1 {
    pub width: u32,
    pub height: u32,
    pub format: u32,
    pub stereo: i32,
    pub sample_count: u32,
    pub sample_quality: u32,
    pub buffer_usage: u32,
    pub buffer_count: u32,
    pub scaling: u32,
    pub swap_effect: u32,
    pub alpha_mode: u32,
    pub flags: u32,
}

const _: () = assert!(std::mem::size_of::<SwapChainDesc1>() == 48);

fn default_color_space(format: u32) -> u32 {
    if capture::typeless(format) == 9 {
        COLOR_SPACE_SCRGB
    } else {
        COLOR_SPACE_SRGB
    }
}

fn supports_color_space(format: u32, color_space: u32) -> bool {
    match color_space {
        COLOR_SPACE_SRGB => true,
        COLOR_SPACE_SCRGB => capture::typeless(format) == 9,
        COLOR_SPACE_HDR10 => capture::typeless(format) == 23,
        _ => false,
    }
}

fn resolve_dimensions(hwnd: usize, req_w: u32, req_h: u32) -> Option<(u32, u32)> {
    if req_w > 0 && req_h > 0 {
        return Some((req_w, req_h));
    }
    let mut rc = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    // SAFETY: `rc` is valid writable storage for `GetClientRect`.
    if hwnd == 0 || unsafe { GetClientRect(hwnd as _, &mut rc) } == 0 {
        return None;
    }
    let cw = (rc.right - rc.left).max(0) as u32;
    let ch = (rc.bottom - rc.top).max(0) as u32;
    let w = if req_w > 0 { req_w } else { cw };
    let h = if req_h > 0 { req_h } else { ch };
    (w > 0 && h > 0).then_some((w, h))
}

/// `GetCompletedValue` is vtable slot 8 on both `ID3D11Fence` and `ID3D12Fence`.
fn fence_completed<T: FenceInterface>(fence: Option<&ComPtr<T>>) -> u64 {
    fence.map_or(0, FenceExt::completed_value_common)
}

/// Waits up to 1 s for `fence` to reach `target` (`SetEventOnCompletion` is slot 9 on both
/// `ID3D11Fence` and `ID3D12Fence`).
fn wait_fence_idle<T: FenceInterface>(fence: Option<&ComPtr<T>>, target: u64) -> bool {
    let Some(fence) = fence else {
        return true;
    };
    if target == 0 || fence.completed_value_common() >= target {
        return true;
    }
    // SAFETY: Null parameters create an unnamed auto-reset event.
    let ev = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
    if !ev.is_null() {
        if fence.set_event_on_completion(target, ev) >= 0 {
            // SAFETY: `ev` is a valid event handle owned by this function.
            unsafe { WaitForSingleObject(ev, 1000) };
        }
        // SAFETY: `ev` is no longer used after waiting.
        unsafe { CloseHandle(ev) };
    }
    fence.completed_value_common() >= target
}

/// Waits up to `cap` for a free candidate slot in `0..slot_pool` (excluding `pub_slot`
/// and `exclude_slot`) using event-driven GPU release-fence notification (`slot_event` +
/// `ID3D11Fence`/`ID3D12Fence::SetEventOnCompletion`, vtable slot 9). Falls back to a
/// brief bounded yield/sleep only when all busy candidate slots are currently in
/// `RingHeader::reading` without a pending release fence yet, or when `slot_event` /
/// `SetEventOnCompletion` is unavailable.
fn wait_for_free_slot<T: FenceInterface>(
    pub_slot: usize,
    slot_pool: usize,
    exclude_slot: Option<usize>,
    generation: u32,
    rel_fence: Option<&ComPtr<T>>,
    slot_event: HANDLE,
    cap: Duration,
) -> Option<usize> {
    let deadline = Instant::now() + cap;
    let mut reading_yields = 0u32;
    loop {
        let live = capture::compositor_live();
        let rel_done = fence_completed(rel_fence);
        if let Some(next) = pick_next_slot_excluding(pub_slot, slot_pool, exclude_slot, live, |s| {
            capture::is_slot_busy_for(generation, s, rel_done)
        }) {
            return Some(next);
        }
        let now = Instant::now();
        if now >= deadline {
            return None;
        }
        let rem_ms = deadline
            .saturating_duration_since(now)
            .as_millis()
            .clamp(1, u128::from(u32::MAX)) as u32;
        let wait_info = capture::slot_wait_info_for(
            generation,
            slot_pool,
            |s| s != pub_slot && exclude_slot != Some(s),
            rel_done,
        );
        if let Some(target_val) = wait_info.min_release_fence
            && let Some(fence) = rel_fence
            && !slot_event.is_null()
        {
            reading_yields = 0;
            // SAFETY: `slot_event` is a valid Win32 event handle owned by the swapchain.
            unsafe { ResetEvent(slot_event) };
            if fence.set_event_on_completion(target_val, slot_event) >= 0 {
                // SAFETY: `slot_event` is a valid Win32 event handle owned by the swapchain.
                unsafe { WaitForSingleObject(slot_event, rem_ms) };
                continue;
            }
        }
        if (wait_info.has_reading_only || wait_info.min_release_fence.is_none())
            && reading_yields < 4
        {
            reading_yields += 1;
            std::thread::yield_now();
        } else {
            let sleep_dur =
                Duration::from_millis(1).min(deadline.saturating_duration_since(Instant::now()));
            if !sleep_dur.is_zero() {
                std::thread::sleep(sleep_dur);
            }
        }
    }
}

enum PrivateData {
    Bytes(Vec<u8>),
    Interface(ComPtr<IUnknown>),
}

enum Backend {
    D3d12 {
        queue: Option<ComPtr<ID3D12CommandQueue>>,
        ring: Option<SharedD3d12Ring>,
        overlay: Option<Option<d3d12::Renderer>>,
    },
    D3d11 {
        ring: Option<SharedD3d11Ring>,
        overlay: Option<Option<d3d11::Renderer>>,
        last_returned_slot: usize,
        has_returned_buffer: bool,
        get_buffer_called_since_present: bool,
        /// Latched once a non-MSAA D3D11 swapchain presents without re-querying `GetBuffer(0)`,
        /// proving the game holds a cached RTV on `textures[last_returned_slot]`.
        cached_rtv: bool,
        /// Ping-pong copy target in `0..SLOTS` (excluding `last_returned_slot`) for cached-RTV frames.
        copy_slot: usize,
    },
}

impl Backend {
    fn is_d3d12(&self) -> bool {
        matches!(self, Backend::D3d12 { .. })
    }

    fn api_name(&self) -> &'static str {
        match self {
            Backend::D3d12 { .. } => "d3d12",
            Backend::D3d11 { .. } => "d3d11",
        }
    }

    fn current_generation(&self) -> Option<u32> {
        match self {
            Backend::D3d12 { ring, .. } => ring.as_ref().map(|r| r.generation),
            Backend::D3d11 { ring, .. } => ring.as_ref().map(|r| r.generation),
        }
    }

    fn release_fence(&self) -> Option<ComPtr<SharedFence>> {
        match self {
            Backend::D3d12 { ring, .. } => ring
                .as_ref()
                .and_then(|r| r.release_fence.as_ref())
                .map(FenceExt::to_shared_fence),
            Backend::D3d11 { ring, .. } => ring
                .as_ref()
                .and_then(|r| r.release_fence.as_ref())
                .map(FenceExt::to_shared_fence),
        }
    }

    fn report(&self, color_space: u32) -> bool {
        self.report_replacing(None, color_space)
    }

    fn report_replacing(&self, replacing: Option<u32>, color_space: u32) -> bool {
        match self {
            Backend::D3d12 { ring: Some(r), .. } => {
                r.report_replacing(replacing, color_space);
                true
            }
            Backend::D3d11 { ring: Some(r), .. } => {
                r.report_replacing(replacing, color_space);
                true
            }
            _ => false,
        }
    }

    fn bump_generation(&mut self) -> bool {
        match self {
            Backend::D3d12 { ring: Some(r), .. } => {
                r.generation = capture::next_generation();
                true
            }
            Backend::D3d11 { ring: Some(r), .. } => {
                r.generation = capture::next_generation();
                true
            }
            _ => false,
        }
    }
}

struct VirtualSwapChainInner {
    factory: Option<ComPtr<IUnknown>>,
    device: Option<ComPtr<IUnknown>>,
    backend: Backend,
    hwnd: usize,
    desc: SwapChainDesc1,
    fs_desc: FullscreenDesc,
    want_fullscreen: bool,
    color_space: u32,
    background_color: [f32; 4],
    rotation: u32,
    source_size: (u32, u32),
    max_frame_latency: u32,
    matrix: [f32; 6],
    waitable_sem: HANDLE,
    /// Reusable Win32 auto-reset event for `SetEventOnCompletion` release-fence waits.
    slot_event: HANDLE,
    reported_epoch: u64,
    current_slot: usize,
    present_count: u32,
    last_vsync_at: Option<Instant>,
    private_data: Vec<(Guid, PrivateData)>,
}

// SAFETY: Owned COM pointers and Win32 handles are protected by the outer `Mutex`.
unsafe impl Send for VirtualSwapChainInner {}

impl VirtualSwapChainInner {
    fn ensure_reported(&mut self) {
        self.ensure_reported_replacing(None);
    }

    fn ensure_reported_replacing(&mut self, replacing: Option<u32>) {
        if !capture::enabled() {
            return;
        }
        let ep = capture::epoch();
        if self.reported_epoch == ep {
            return;
        }
        if self.backend.report_replacing(replacing, self.color_space) {
            self.reported_epoch = ep;
        }
    }

    fn release_gpu_resources(&mut self) {
        match &mut self.backend {
            Backend::D3d12 { ring, overlay, .. } => {
                if let Some(Some(r)) = overlay {
                    r.release_buffers();
                }
                *overlay = None;
                *ring = None;
            }
            Backend::D3d11 {
                ring,
                overlay,
                last_returned_slot,
                has_returned_buffer,
                get_buffer_called_since_present,
                cached_rtv,
                copy_slot,
            } => {
                *overlay = None;
                *ring = None;
                *last_returned_slot = 0;
                *has_returned_buffer = false;
                *get_buffer_called_since_present = false;
                *cached_rtv = false;
                *copy_slot = 1 % SLOTS;
            }
        }
        self.reported_epoch = 0;
    }
}

impl Drop for VirtualSwapChainInner {
    fn drop(&mut self) {
        self.release_gpu_resources();
        if !self.waitable_sem.is_null() {
            // SAFETY: `self.waitable_sem` is a valid semaphore handle owned by `self`.
            unsafe { CloseHandle(self.waitable_sem) };
            self.waitable_sem = std::ptr::null_mut();
        }
        if !self.slot_event.is_null() {
            // SAFETY: `self.slot_event` is a valid event handle owned by `self`.
            unsafe { CloseHandle(self.slot_event) };
            self.slot_event = std::ptr::null_mut();
        }
        self.private_data.clear();
        if let Backend::D3d12 { queue, .. } = &mut self.backend {
            *queue = None;
        }
        self.device = None;
        self.factory = None;
    }
}

/// COM-compliant `IDXGISwapChain4` object whose first field is the vtable pointer.
#[repr(C)]
struct VirtualSwapChainCom {
    vtable: &'static SwapChain4Vtbl,
    refcount: AtomicU32,
    inner: Mutex<VirtualSwapChainInner>,
}

/// Active virtual swapchain COM pointers for `window_destroyed` cleanup.
static ACTIVE: Mutex<Vec<usize>> = Mutex::new("video.virtual_swapchain.active", Vec::new());

fn register_active(ptr: usize) {
    crate::sys::lock(&ACTIVE).push(ptr);
}

fn unregister_active(ptr: usize) {
    crate::sys::lock(&ACTIVE).retain(|&p| p != ptr);
}

/// Releases GPU textures, fences, and overlay drawers for any virtual swapchain bound to
/// `hwnd` when that window is destroyed.
pub(super) fn window_destroyed(hwnd: usize) -> bool {
    if hwnd == 0 {
        return false;
    }
    let snapshot: Vec<ComPtr<IUnknown>> = {
        let active = crate::sys::lock(&ACTIVE);
        let mut out = Vec::new();
        for &ptr in active.iter() {
            // SAFETY: `ACTIVE` holds registered `VirtualSwapChainCom` pointers until `unregister_active`.
            let com = unsafe { &*(ptr as *const VirtualSwapChainCom) };
            // Only AddRef objects that are still live (refcount > 0).
            let mut c = com.refcount.load(Ordering::Acquire);
            while c > 0 {
                match com.refcount.compare_exchange_weak(
                    c,
                    c + 1,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    Ok(_) => {
                        // SAFETY: We just incremented `refcount` from `c > 0` to `c + 1`.
                        if let Some(owned) = unsafe { ComPtr::<IUnknown>::from_raw(ptr) } {
                            out.push(owned);
                        }
                        break;
                    }
                    Err(actual) => c = actual,
                }
            }
        }
        out
    };
    let mut matched = Vec::new();
    let mut matched_gens = Vec::new();
    let mut matched_devs = Vec::new();
    let mut live_devs = Vec::new();
    for swap in snapshot {
        let ptr = swap.as_raw();
        // SAFETY: `swap` holds a strong COM reference keeping `VirtualSwapChainCom` alive.
        let com = unsafe { &*(ptr as *const VirtualSwapChainCom) };
        let (is_match, d3d12_dev, gen_id) = {
            let inner = crate::sys::lock(&com.inner);
            let dev = if inner.backend.is_d3d12() {
                inner.device.as_ref().map_or(0, ComPtr::as_raw)
            } else {
                0
            };
            (inner.hwnd == hwnd, dev, inner.backend.current_generation())
        };
        if is_match {
            matched.push(swap);
            if let Some(g) = gen_id {
                matched_gens.push(g);
            }
            if d3d12_dev != 0 && !matched_devs.contains(&d3d12_dev) {
                matched_devs.push(d3d12_dev);
            }
        } else if d3d12_dev != 0 && !live_devs.contains(&d3d12_dev) {
            live_devs.push(d3d12_dev);
        }
    }
    if matched.is_empty() {
        return false;
    }
    capture::clear_surface_for(&matched_gens);
    let count = matched.len();
    for swap in matched {
        let ptr = swap.as_raw();
        // SAFETY: `swap` holds a strong COM reference keeping `VirtualSwapChainCom` alive.
        let com = unsafe { &*(ptr as *const VirtualSwapChainCom) };
        {
            let mut inner = crate::sys::lock(&com.inner);
            inner.release_gpu_resources();
        }
        super::dxgi::forget(ptr);
        super::fullscreen::forget_swap(ptr);
        d3d12::forget_swap(ptr);
        drop(swap);
    }
    for dev in matched_devs {
        if !live_devs.contains(&dev) {
            d3d12::forget_device(dev);
        }
    }
    log!("video: window 0x{hwnd:x} destroyed: released {count} virtual DXGI swapchain(s)");
    true
}

fn find_containing_output(factory: Option<&ComPtr<IUnknown>>) -> Option<ComPtr<IDXGIOutput>> {
    let f1 = factory?.query::<IDXGIFactory1>()?;
    for i in 0..8u32 {
        let Some(adapter) = f1.enum_adapters1(i) else {
            break;
        };
        if let Some(output) = adapter.enum_outputs(0) {
            return Some(output);
        }
    }
    None
}

/// Attempts to create a zero-copy virtual DXGI swapchain from `IDXGIFactory2::CreateSwapChainForHwnd`.
/// Returns `Some((swapchain_ptr, resolved_width, resolved_height))` on success, or `None`
/// to fall through transparently to the real DXGI swapchain.
///
/// # Safety
/// `factory` and `device_or_queue` must be valid COM interface pointers for the duration of
/// this call (or null).
pub(super) unsafe fn try_create_for_hwnd(
    factory: usize,
    device_or_queue: usize,
    hwnd: usize,
    desc: &SwapChainDesc1,
    fs: Option<FullscreenDesc>,
    keep_windowed: bool,
) -> Option<(usize, u32, u32)> {
    let (w, h) = resolve_dimensions(hwnd, desc.width, desc.height)?;
    // Fast pre-check before querying COM interfaces: D3D11 is a strict superset of D3D12
    // eligibility (BitBlt + buffer_count == 1 + _SRGB).
    if !is_eligible_d3d11_desc(desc, hwnd, w, h) {
        return None;
    }
    let (device, backend): (ComPtr<IUnknown>, Backend) = {
        // SAFETY: Caller guarantees `device_or_queue` is a valid COM pointer or null.
        let input_ref = unsafe { ComRef::<IUnknown>::from_raw(device_or_queue) }?;
        if let Some(queue) = input_ref.query::<ID3D12CommandQueue>() {
            if !is_eligible_desc(desc, hwnd, w, h) {
                return None;
            }
            let d12_dev = queue.device()?;
            let ring = SharedD3d12Ring::new(&d12_dev, w, h, desc.format, desc.buffer_usage)?;
            (
                d12_dev.into_unknown(),
                Backend::D3d12 {
                    queue: Some(queue),
                    ring: Some(ring),
                    overlay: None,
                },
            )
        } else {
            let d11_dev = query_d3d11_device(&input_ref)?;
            // Install view-creation hooks outside all locks before allocating `_TYPELESS` backbuffers.
            d3d11_views::install(&d11_dev);
            let ring = SharedD3d11Ring::new(
                &d11_dev,
                w,
                h,
                desc.format,
                desc.buffer_usage,
                desc.sample_count,
                desc.sample_quality,
            )?;
            (
                d11_dev.into_unknown(),
                Backend::D3d11 {
                    ring: Some(ring),
                    overlay: None,
                    last_returned_slot: 0,
                    has_returned_buffer: false,
                    get_buffer_called_since_present: false,
                    cached_rtv: false,
                    copy_slot: 1 % SLOTS,
                },
            )
        }
    };

    // SAFETY: Caller guarantees `factory` is a valid COM pointer or null.
    let factory_ptr = unsafe { ComPtr::<IUnknown>::from_borrowed(factory) };
    let mut effective_desc = *desc;
    effective_desc.width = w;
    effective_desc.height = h;
    effective_desc.flags = super::fullscreen::keep_flags(effective_desc.flags, keep_windowed);

    let want_fullscreen = keep_windowed && fs.is_some_and(|f| f.windowed == 0);
    let mut fs_desc = fs.unwrap_or(FullscreenDesc {
        refresh_num: 60,
        refresh_den: 1,
        scanline: 0,
        scaling: 0,
        windowed: 1,
    });
    if keep_windowed {
        fs_desc.windowed = 1;
    }

    let max_frame_latency = 1u32;
    let waitable_sem =
        if effective_desc.flags & DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT != 0 {
            // SAFETY: Valid semaphore counts with unnamed default security attributes.
            unsafe {
                CreateSemaphoreW(
                    std::ptr::null(),
                    max_frame_latency as i32,
                    i32::MAX,
                    std::ptr::null(),
                )
            }
        } else {
            std::ptr::null_mut()
        };
    // SAFETY: Null parameters create an unnamed auto-reset event.
    let slot_event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };

    let color_space = default_color_space(effective_desc.format);
    let mut reported_epoch = 0u64;
    if capture::enabled() && backend.report(color_space) {
        reported_epoch = capture::epoch();
    }
    let api = backend.api_name();

    let inner = VirtualSwapChainInner {
        factory: factory_ptr,
        device: Some(device),
        backend,
        hwnd,
        desc: effective_desc,
        fs_desc,
        want_fullscreen,
        color_space,
        background_color: [0.0, 0.0, 0.0, 1.0],
        rotation: DXGI_MODE_ROTATION_IDENTITY,
        source_size: (w, h),
        max_frame_latency,
        matrix: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
        waitable_sem,
        slot_event,
        reported_epoch,
        current_slot: 0,
        present_count: 0,
        last_vsync_at: None,
        private_data: Vec::new(),
    };

    let boxed = Box::new(VirtualSwapChainCom {
        vtable: &VTABLE,
        refcount: AtomicU32::new(1),
        inner: Mutex::new("video.virtual_swapchain", inner),
    });
    let ptr = Box::into_raw(boxed) as usize;
    register_active(ptr);
    log!(
        "video: created zero-copy virtual DXGI swapchain ({api}) for hwnd 0x{hwnd:x} ({w}x{h}, format {}, {}x MSAA, {} buffers, effect {})",
        effective_desc.format,
        effective_desc.sample_count,
        effective_desc.buffer_count,
        effective_desc.swap_effect
    );
    Some((ptr, w, h))
}

/// Attempts to create a zero-copy virtual DXGI swapchain from `IDXGIFactory::CreateSwapChain`.
///
/// # Safety
/// `factory` and `device_or_queue` must be valid COM interface pointers for the duration of
/// this call (or null).
pub(super) unsafe fn try_create_swap_chain(
    factory: usize,
    device_or_queue: usize,
    desc: &SwapChainDesc,
    keep_windowed: bool,
) -> Option<(usize, u32, u32)> {
    let desc1 = SwapChainDesc1 {
        width: desc.width,
        height: desc.height,
        format: desc.format,
        stereo: 0,
        sample_count: desc.sample_count,
        sample_quality: desc.sample_quality,
        buffer_usage: desc.usage,
        buffer_count: desc.buffer_count,
        scaling: desc.scaling,
        swap_effect: desc.effect,
        alpha_mode: 0,
        flags: desc.flags,
    };
    let fs = FullscreenDesc {
        refresh_num: desc.refresh_num,
        refresh_den: desc.refresh_den,
        scanline: desc.scanline,
        scaling: desc.scaling,
        windowed: desc.windowed,
    };
    // SAFETY: Caller satisfies `try_create_for_hwnd` preconditions.
    unsafe {
        try_create_for_hwnd(
            factory,
            device_or_queue,
            desc.window,
            &desc1,
            Some(fs),
            keep_windowed,
        )
    }
}
