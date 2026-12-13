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

use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use peerparty_base::sync::traced::Mutex;
use peerparty_protocol::env;
use peerparty_protocol::frame_ring::{
    COLOR_SPACE_HDR10, COLOR_SPACE_SCRGB, COLOR_SPACE_SRGB, SLOTS,
};
use windows_sys::Win32::Foundation::{
    CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE, RECT,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, CreateSemaphoreW, GetCurrentProcess, ReleaseSemaphore, ResetEvent,
    WaitForSingleObject,
};
use windows_sys::Win32::UI::WindowsAndMessaging::GetClientRect;

use super::capture::{self, Kind as CaptureKind, ResourceDesc};
use super::com::{
    self, Guid, IID_ID3D11DEVICE, IID_ID3D11DEVICE5, IID_ID3D11DEVICECONTEXT4, IID_ID3D11FENCE,
    IID_ID3D12COMMANDQUEUE, IID_ID3D12DEVICE, IID_ID3D12FENCE, IID_ID3D12RESOURCE,
    IID_IDXGIFACTORY1, IID_IDXGIRESOURCE1, IID_IDXGISWAPCHAIN3, Texture2dDesc, release, vcall,
};
use super::dxgi::SwapChainDesc;
use super::fullscreen::{FullscreenDesc, ModeDesc};
use super::{d3d11, d3d12, frame};
use crate::log;

const S_OK: i32 = 0;
const E_NOINTERFACE: i32 = 0x8000_4002u32 as i32;
const E_INVALIDARG: i32 = 0x8007_0057u32 as i32;
const E_FAIL: i32 = 0x8000_4005u32 as i32;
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

/// `DXGI_FRAME_STATISTICS`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct FrameStatistics {
    present_count: u32,
    present_refresh_count: u32,
    sync_refresh_count: u32,
    sync_qpc_time: i64,
    sync_gpu_time: i64,
}

const _: () = assert!(std::mem::size_of::<FrameStatistics>() == 32);
const _: () = assert!(std::mem::offset_of!(FrameStatistics, sync_qpc_time) == 16);

#[repr(C)]
struct HeapProperties {
    kind: u32,
    cpu_page: u32,
    pool: u32,
    creation_mask: u32,
    visible_mask: u32,
}

/// Pure env-var parser: enabled by default unless explicitly set to `0`/`false`/`off`/`no`.
pub(crate) fn is_virtual_swapchain_enabled_val(val: Option<&str>) -> bool {
    match val.map(str::trim) {
        None | Some("") => true,
        Some(v) => !matches!(
            v.to_ascii_lowercase().as_str(),
            "0" | "false" | "off" | "no"
        ),
    }
}

/// Returns `true` unless `PEERPARTY_DXGI_VIRTUAL_SWAPCHAIN` is explicitly disabled.
pub(crate) fn is_virtual_swapchain_enabled() -> bool {
    let val = std::env::var(env::DXGI_VIRTUAL_SWAPCHAIN).ok();
    is_virtual_swapchain_enabled_val(val.as_deref())
}

/// Fast gate before checking device/descriptor eligibility.
pub(super) fn should_try() -> bool {
    is_virtual_swapchain_enabled()
        && !crate::sys::wine::is_wine()
        && capture::wanted()
        && !capture::pixels()
}

/// Returns `true` when `format` is a standard swapchain format supported directly by the
/// Windows compositor (`launcher_gfx::gpu`).
pub(crate) fn is_supported_format(format: u32) -> bool {
    matches!(format, 10 | 24 | 28 | 29 | 87 | 91)
}

/// Returns `true` when `format` is supported for a D3D11 virtual swapchain (including
/// typed `_SRGB` formats `29` / `91`, which the compositor opens with an `_SRGB` SRV).
pub(crate) fn is_supported_d3d11_format(format: u32) -> bool {
    is_supported_format(format)
}

/// Returns `true` for legacy BitBlt swap effects (`DISCARD` / `SEQUENTIAL`).
pub(crate) fn is_bitblt_swap_effect(swap_effect: u32) -> bool {
    matches!(
        swap_effect,
        DXGI_SWAP_EFFECT_DISCARD | DXGI_SWAP_EFFECT_SEQUENTIAL
    )
}

/// Returns `true` for flip-model swap effects (`FLIP_SEQUENTIAL` / `FLIP_DISCARD`).
pub(crate) fn is_flip_swap_effect(swap_effect: u32) -> bool {
    matches!(
        swap_effect,
        DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL | DXGI_SWAP_EFFECT_FLIP_DISCARD
    )
}

/// Returns `true` when `desc` describes a swapchain eligible for zero-copy virtual
/// backing on D3D12 (`is_d3d12 = true`, strictly requiring flip-model with `>= 2`
/// buffers and `sample_count == 1`) or D3D11 (`is_d3d12 = false`, also allowing BitBlt
/// `DISCARD`/`SEQUENTIAL` with `buffer_count >= 1`, `_SRGB` formats, and MSAA).
pub(crate) fn is_eligible_desc_for(
    desc: &SwapChainDesc1,
    hwnd: usize,
    resolved_w: u32,
    resolved_h: u32,
    is_d3d12: bool,
) -> bool {
    if hwnd == 0 || desc.stereo != 0 || desc.sample_count == 0 {
        return false;
    }
    if !(1..=MAX_DIMENSION).contains(&resolved_w) || !(1..=MAX_DIMENSION).contains(&resolved_h) {
        return false;
    }
    if is_d3d12 {
        if desc.sample_count != 1
            || !is_flip_swap_effect(desc.swap_effect)
            || !(2..=SLOTS as u32).contains(&desc.buffer_count)
        {
            return false;
        }
        is_supported_format(desc.format)
    } else {
        let min_buffers = if is_flip_swap_effect(desc.swap_effect) {
            if desc.sample_count != 1 {
                return false;
            }
            2
        } else if is_bitblt_swap_effect(desc.swap_effect) {
            if desc.sample_count > D3D11_MAX_MULTISAMPLE_SAMPLE_COUNT {
                return false;
            }
            1
        } else {
            return false;
        };
        if !(min_buffers..=SLOTS as u32).contains(&desc.buffer_count) {
            return false;
        }
        is_supported_d3d11_format(desc.format)
    }
}

/// Returns `true` when `desc` describes a flip-model D3D12 swapchain eligible for
/// zero-copy virtual backing.
pub(crate) fn is_eligible_desc(
    desc: &SwapChainDesc1,
    hwnd: usize,
    resolved_w: u32,
    resolved_h: u32,
) -> bool {
    is_eligible_desc_for(desc, hwnd, resolved_w, resolved_h, true)
}

/// Returns `true` when `desc` describes a D3D11 swapchain (flip-model or BitBlt)
/// eligible for virtual backing.
pub(crate) fn is_eligible_d3d11_desc(
    desc: &SwapChainDesc1,
    hwnd: usize,
    resolved_w: u32,
    resolved_h: u32,
) -> bool {
    is_eligible_desc_for(desc, hwnd, resolved_w, resolved_h, false)
}

/// Returns `true` when D3D11 `Present` must copy out of `last_returned_slot` into an
/// alternate ring slot instead of publishing `current_slot` directly: either the game
/// cached its RTV without calling `GetBuffer(0)` since the previous `Present`, or the
/// swapchain uses `DXGI_SWAP_EFFECT_SEQUENTIAL` (whose buffer 0 contents must stay
/// intact for the game across `Present`).
pub(crate) fn d3d11_needs_copy_out(
    swap_effect: u32,
    get_buffer_called_since_present: bool,
) -> bool {
    !get_buffer_called_since_present || swap_effect == DXGI_SWAP_EFFECT_SEQUENTIAL
}

/// Number of ring slots available for zero-copy rotation on a D3D11 swapchain.
/// BitBlt `DISCARD` has no rotating `GetCurrentBackBufferIndex` contract (buffer 0 is
/// always the sole backbuffer), so it rotates across all `SLOTS` shared textures even
/// when `buffer_count == 1`. Flip-model swapchains rotate within `0..buffer_count`.
pub(crate) fn d3d11_zero_copy_pool(swap_effect: u32, buffer_count: u32) -> usize {
    if swap_effect == DXGI_SWAP_EFFECT_DISCARD {
        SLOTS
    } else {
        (buffer_count as usize).clamp(1, SLOTS)
    }
}

/// Picks the next backbuffer index in `0..buffer_count` after publishing `current`,
/// optionally excluding a slot (e.g. a D3D11 game's cached `GetBuffer(0)` slot).
/// Returns `None` only when the compositor is live and every candidate slot is busy.
pub(crate) fn pick_next_slot_excluding(
    current: usize,
    buffer_count: usize,
    exclude: Option<usize>,
    compositor_live: bool,
    is_busy: impl Fn(usize) -> bool,
) -> Option<usize> {
    if buffer_count <= 1 {
        return Some(0);
    }
    let mut candidates = (1..buffer_count)
        .map(|off| (current + off) % buffer_count)
        .filter(|&slot| exclude != Some(slot));
    if !compositor_live {
        return candidates.next().or(Some((current + 1) % buffer_count));
    }
    candidates.find(|&slot| !is_busy(slot))
}

/// Picks a copy target slot in `0..SLOTS` distinct from `exclude` for a D3D11 cached-RTV
/// frame, preferring `preferred` when valid and idle, otherwise another idle slot.
pub(crate) fn pick_cached_copy_slot(
    preferred: usize,
    exclude: usize,
    compositor_live: bool,
    is_busy: impl Fn(usize) -> bool,
) -> usize {
    if preferred < SLOTS && preferred != exclude && (!compositor_live || !is_busy(preferred)) {
        return preferred;
    }
    pick_next_slot_excluding(exclude, SLOTS, Some(exclude), compositor_live, is_busy)
        .unwrap_or_else(|| {
            if preferred < SLOTS && preferred != exclude {
                preferred
            } else {
                (exclude + 1) % SLOTS
            }
        })
}

/// Picks the next backbuffer index in `0..buffer_count` after publishing `current`.
/// Returns `None` only when the compositor is live and every other slot is currently busy.
#[cfg(test)]
pub(crate) fn pick_next_slot(
    current: usize,
    buffer_count: usize,
    compositor_live: bool,
    is_busy: impl Fn(usize) -> bool,
) -> Option<usize> {
    pick_next_slot_excluding(current, buffer_count, None, compositor_live, is_busy)
}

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
fn fence_completed(fence: usize) -> u64 {
    if fence == 0 {
        return 0;
    }
    vcall!(fence, 8, fn() -> u64)
}

/// Waits up to 1 s for `fence` to reach `target` (`SetEventOnCompletion` is slot 9 on both
/// `ID3D11Fence` and `ID3D12Fence`).
fn wait_fence_idle(fence: usize, target: u64) -> bool {
    if target == 0 || fence == 0 || fence_completed(fence) >= target {
        return true;
    }
    let ev = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
    if !ev.is_null() {
        if vcall!(fence, 9, fn(u64, HANDLE) -> i32, target, ev) >= 0 {
            unsafe { WaitForSingleObject(ev, 1000) };
        }
        unsafe { CloseHandle(ev) };
    }
    fence_completed(fence) >= target
}

/// Waits up to `cap` for a free candidate slot in `0..slot_pool` (excluding `pub_slot`
/// and `exclude_slot`) using event-driven GPU release-fence notification (`slot_event` +
/// `ID3D11Fence`/`ID3D12Fence::SetEventOnCompletion`, vtable slot 9). Falls back to a
/// brief bounded yield/sleep only when all busy candidate slots are currently in
/// `RingHeader::reading` without a pending release fence yet, or when `slot_event` /
/// `SetEventOnCompletion` is unavailable.
fn wait_for_free_slot(
    pub_slot: usize,
    slot_pool: usize,
    exclude_slot: Option<usize>,
    generation: u32,
    rel_fence: usize,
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
            && rel_fence != 0
            && !slot_event.is_null()
        {
            reading_yields = 0;
            unsafe { ResetEvent(slot_event) };
            // ID3D11Fence::SetEventOnCompletion / ID3D12Fence::SetEventOnCompletion is vtable slot 9.
            if vcall!(rel_fence, 9, fn(u64, HANDLE) -> i32, target_val, slot_event) >= 0 {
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

/// `SLOTS` shared committed D3D12 textures and 2 shared D3D12 fences (`content` + `release`).
struct SharedD3d12Ring {
    textures: [usize; SLOTS],
    content: usize,
    release_fence: usize,
    handles: Vec<HANDLE>,
    generation: u32,
    width: u32,
    height: u32,
    format: u32,
    last_signaled: u64,
}

unsafe impl Send for SharedD3d12Ring {}

impl SharedD3d12Ring {
    fn new(device: usize, width: u32, height: u32, format: u32, usage: u32) -> Option<Self> {
        let mut ring = Self {
            textures: [0; SLOTS],
            content: 0,
            release_fence: 0,
            handles: Vec::with_capacity(SLOTS + 2),
            generation: capture::next_generation(),
            width,
            height,
            format,
            last_signaled: 0,
        };
        let heap = HeapProperties {
            kind: 1,
            cpu_page: 0,
            pool: 0,
            creation_mask: 0,
            visible_mask: 0,
        };
        let mut res_flags = 0x1 | 0x20; // ALLOW_RENDER_TARGET | ALLOW_SIMULTANEOUS_ACCESS
        if usage & DXGI_USAGE_UNORDERED_ACCESS != 0 {
            res_flags |= 0x4; // ALLOW_UNORDERED_ACCESS
        }
        let desc = ResourceDesc {
            dimension: 3, // TEXTURE2D
            alignment: 0,
            width: u64::from(width),
            height,
            depth: 1,
            mips: 1,
            format,
            sample_count: 1,
            sample_quality: 0,
            layout: 0,
            flags: res_flags,
        };
        for i in 0..SLOTS {
            let mut tex = 0usize;
            // ID3D12Device::CreateCommittedResource is slot 27 (D3D12_HEAP_FLAG_SHARED = 0x1).
            let hr = vcall!(
                device,
                27,
                fn(
                    *const HeapProperties,
                    u32,
                    *const ResourceDesc,
                    u32,
                    usize,
                    *const Guid,
                    *mut usize,
                ) -> i32,
                &heap,
                0x1,
                &desc,
                STATE_COMMON,
                0,
                &IID_ID3D12RESOURCE,
                &mut tex
            );
            if hr < 0 || tex == 0 {
                log!("video: virtual DXGI swapchain shared texture failed ({hr:#x}); falling back");
                return None;
            }
            ring.textures[i] = tex;
        }
        for fence in [&mut ring.content, &mut ring.release_fence] {
            // ID3D12Device::CreateFence is slot 36 (D3D12_FENCE_FLAG_SHARED = 0x1).
            let hr = vcall!(
                device,
                36,
                fn(u64, u32, *const Guid, *mut usize) -> i32,
                0,
                0x1,
                &IID_ID3D12FENCE,
                fence
            );
            if hr < 0 || *fence == 0 {
                log!("video: virtual DXGI swapchain shared fence failed ({hr:#x}); falling back");
                return None;
            }
        }
        let objects: [usize; SLOTS + 2] = [
            ring.textures[0],
            ring.textures[1],
            ring.textures[2],
            ring.content,
            ring.release_fence,
        ];
        for o in objects {
            let mut h: HANDLE = std::ptr::null_mut();
            // ID3D12Device::CreateSharedHandle is slot 31.
            let hr = vcall!(
                device,
                31,
                fn(usize, usize, u32, usize, *mut HANDLE) -> i32,
                o,
                0,
                GENERIC_ALL,
                0,
                &mut h
            );
            if hr < 0 || h.is_null() {
                log!("video: virtual DXGI swapchain shared handle failed ({hr:#x}); falling back");
                return None;
            }
            ring.handles.push(h);
        }
        Some(ring)
    }

    fn release_completed(&self) -> u64 {
        fence_completed(self.release_fence)
    }

    fn report(&self, color_space: u32) {
        if self.handles.len() < SLOTS + 2 {
            return;
        }
        let kind = CaptureKind {
            width: self.width,
            height: self.height,
            format: self.format,
            color_space,
        };
        capture::report(
            self.generation,
            &self.handles[..SLOTS],
            self.handles[SLOTS],
            self.handles[SLOTS + 1],
            kind,
            "d3d12",
        );
    }
}

impl Drop for SharedD3d12Ring {
    fn drop(&mut self) {
        if !wait_fence_idle(self.content, self.last_signaled) {
            log!(
                "video: virtual DXGI swapchain GPU work didn't finish in 1 s; leaving textures alive"
            );
            capture::retire(std::mem::take(&mut self.handles));
            return;
        }
        for t in self.textures {
            release(t);
        }
        release(self.content);
        release(self.release_fence);
        capture::retire(std::mem::take(&mut self.handles));
    }
}

/// `SLOTS` shared D3D11 textures and 2 shared D3D11 fences (`content` + `release`), plus
/// an optional internal MSAA backbuffer resolved into the active ring slot on `Present`.
struct SharedD3d11Ring {
    ctx: usize,
    ctx4: usize,
    textures: [usize; SLOTS],
    msaa_backbuffer: usize,
    overlay_rtvs: [usize; SLOTS],
    content: usize,
    release_fence: usize,
    handles: Vec<HANDLE>,
    generation: u32,
    width: u32,
    height: u32,
    format: u32,
    last_signaled: u64,
}

unsafe impl Send for SharedD3d11Ring {}

impl SharedD3d11Ring {
    fn new(
        device: usize,
        width: u32,
        height: u32,
        format: u32,
        usage: u32,
        sample_count: u32,
        sample_quality: u32,
    ) -> Option<Self> {
        let dev5 = com::query(device, &IID_ID3D11DEVICE5);
        if dev5 == 0 {
            log!("video: virtual DXGI swapchain (d3d11) requires ID3D11Device5; falling back");
            return None;
        }
        let mut ctx = 0usize;
        // ID3D11Device::GetImmediateContext is slot 40.
        vcall!(device, 40, fn(*mut usize) -> (), &mut ctx);
        let ctx4 = if ctx != 0 {
            com::query(ctx, &IID_ID3D11DEVICECONTEXT4)
        } else {
            0
        };
        let mut ring = Self {
            ctx,
            ctx4,
            textures: [0; SLOTS],
            msaa_backbuffer: 0,
            overlay_rtvs: [0; SLOTS],
            content: 0,
            release_fence: 0,
            handles: Vec::with_capacity(SLOTS + 2),
            generation: capture::next_generation(),
            width,
            height,
            format,
            last_signaled: 0,
        };
        if ring.ctx == 0 || ring.ctx4 == 0 {
            release(dev5);
            log!(
                "video: virtual DXGI swapchain (d3d11) requires ID3D11DeviceContext4; falling back"
            );
            return None;
        }
        if sample_count > 1 {
            let mut msaa_bind = D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE;
            if usage & DXGI_USAGE_UNORDERED_ACCESS != 0 {
                msaa_bind |= D3D11_BIND_UNORDERED_ACCESS;
            }
            let mut msaa_desc = Texture2dDesc {
                width,
                height,
                mip_levels: 1,
                array_size: 1,
                format,
                sample_count,
                sample_quality,
                usage: 0, // D3D11_USAGE_DEFAULT
                bind_flags: msaa_bind,
                cpu_access: 0,
                misc: 0,
            };
            let mut msaa_tex = 0usize;
            // ID3D11Device::CreateTexture2D is slot 5.
            let mut hr = vcall!(
                device,
                5,
                fn(*const Texture2dDesc, usize, *mut usize) -> i32,
                &msaa_desc,
                0,
                &mut msaa_tex
            );
            if (hr < 0 || msaa_tex == 0)
                && usage & (DXGI_USAGE_SHADER_INPUT | DXGI_USAGE_UNORDERED_ACCESS) == 0
            {
                msaa_desc.bind_flags = D3D11_BIND_RENDER_TARGET;
                hr = vcall!(
                    device,
                    5,
                    fn(*const Texture2dDesc, usize, *mut usize) -> i32,
                    &msaa_desc,
                    0,
                    &mut msaa_tex
                );
            }
            if hr < 0 || msaa_tex == 0 {
                release(dev5);
                log!(
                    "video: virtual DXGI swapchain (d3d11) MSAA {}x (q={sample_quality}, format {format}) backbuffer failed ({hr:#x}); falling back",
                    sample_count
                );
                return None;
            }
            ring.msaa_backbuffer = msaa_tex;
        }
        let mut bind_flags = D3D11_BIND_SHADER_RESOURCE | D3D11_BIND_RENDER_TARGET;
        if sample_count == 1 && usage & DXGI_USAGE_UNORDERED_ACCESS != 0 {
            bind_flags |= D3D11_BIND_UNORDERED_ACCESS;
        }
        let desc = Texture2dDesc {
            width,
            height,
            mip_levels: 1,
            array_size: 1,
            format,
            sample_count: 1,
            sample_quality: 0,
            usage: 0, // D3D11_USAGE_DEFAULT
            bind_flags,
            cpu_access: 0,
            misc: D3D11_RESOURCE_MISC_SHARED_NT,
        };
        for i in 0..SLOTS {
            let mut tex = 0usize;
            // ID3D11Device::CreateTexture2D is slot 5.
            let hr = vcall!(
                device,
                5,
                fn(*const Texture2dDesc, usize, *mut usize) -> i32,
                &desc,
                0,
                &mut tex
            );
            if hr < 0 || tex == 0 {
                release(dev5);
                log!(
                    "video: virtual DXGI swapchain (d3d11) shared texture failed ({hr:#x}); falling back"
                );
                return None;
            }
            ring.textures[i] = tex;
            let res = com::query(tex, &IID_IDXGIRESOURCE1);
            if res == 0 {
                release(dev5);
                return None;
            }
            let mut h: HANDLE = std::ptr::null_mut();
            // IDXGIResource1::CreateSharedHandle is slot 13.
            let hr = vcall!(
                res,
                13,
                fn(usize, u32, usize, *mut HANDLE) -> i32,
                0,
                DXGI_SHARED_RESOURCE_READ_WRITE,
                0,
                &mut h
            );
            release(res);
            if hr < 0 || h.is_null() {
                release(dev5);
                log!(
                    "video: virtual DXGI swapchain (d3d11) shared texture handle failed ({hr:#x}); falling back"
                );
                return None;
            }
            ring.handles.push(h);
        }
        for fence in [&mut ring.content, &mut ring.release_fence] {
            // ID3D11Device5::CreateFence is slot 68.
            let hr = vcall!(
                dev5,
                68,
                fn(u64, u32, *const Guid, *mut usize) -> i32,
                0,
                D3D11_FENCE_FLAG_SHARED,
                &IID_ID3D11FENCE,
                fence
            );
            if hr < 0 || *fence == 0 {
                release(dev5);
                log!(
                    "video: virtual DXGI swapchain (d3d11) shared fence failed ({hr:#x}); falling back"
                );
                return None;
            }
            let mut h: HANDLE = std::ptr::null_mut();
            // ID3D11Fence::CreateSharedHandle is slot 7.
            let hr = vcall!(
                *fence,
                7,
                fn(usize, u32, usize, *mut HANDLE) -> i32,
                0,
                GENERIC_ALL,
                0,
                &mut h
            );
            if hr < 0 || h.is_null() {
                release(dev5);
                log!(
                    "video: virtual DXGI swapchain (d3d11) shared fence handle failed ({hr:#x}); falling back"
                );
                return None;
            }
            ring.handles.push(h);
        }
        release(dev5);
        Some(ring)
    }

    fn release_completed(&self) -> u64 {
        fence_completed(self.release_fence)
    }

    fn report(&self, color_space: u32) {
        if self.handles.len() < SLOTS + 2 {
            return;
        }
        let kind = CaptureKind {
            width: self.width,
            height: self.height,
            format: self.format,
            color_space,
        };
        capture::report(
            self.generation,
            &self.handles[..SLOTS],
            self.handles[SLOTS],
            self.handles[SLOTS + 1],
            kind,
            "d3d11",
        );
    }
}

impl Drop for SharedD3d11Ring {
    fn drop(&mut self) {
        if !wait_fence_idle(self.content, self.last_signaled) {
            log!(
                "video: virtual DXGI swapchain (d3d11) GPU work didn't finish in 1 s; leaving textures alive"
            );
            release(self.ctx4);
            release(self.ctx);
            capture::retire(std::mem::take(&mut self.handles));
            return;
        }
        for rtv in self.overlay_rtvs {
            release(rtv);
        }
        release(self.msaa_backbuffer);
        for t in self.textures {
            release(t);
        }
        release(self.content);
        release(self.release_fence);
        release(self.ctx4);
        release(self.ctx);
        capture::retire(std::mem::take(&mut self.handles));
    }
}

enum PrivateData {
    Bytes(Vec<u8>),
    Interface(usize),
}

impl Drop for PrivateData {
    fn drop(&mut self) {
        if let PrivateData::Interface(unk) = *self {
            release(unk);
        }
    }
}

enum Backend {
    D3d12 {
        queue: usize,
        ring: Option<SharedD3d12Ring>,
        overlay: Option<Option<d3d12::Renderer>>,
    },
    D3d11 {
        ring: Option<SharedD3d11Ring>,
        overlay: Option<Option<d3d11::Renderer>>,
        last_returned_slot: usize,
        get_buffer_called_since_present: bool,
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

    fn report(&self, color_space: u32) -> bool {
        match self {
            Backend::D3d12 { ring: Some(r), .. } => {
                r.report(color_space);
                true
            }
            Backend::D3d11 { ring: Some(r), .. } => {
                r.report(color_space);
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
    factory: usize,
    device: usize,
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

unsafe impl Send for VirtualSwapChainInner {}

impl VirtualSwapChainInner {
    fn ensure_reported(&mut self) {
        if !capture::enabled() {
            return;
        }
        let ep = capture::epoch();
        if self.reported_epoch == ep {
            return;
        }
        if self.backend.report(self.color_space) {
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
                get_buffer_called_since_present,
                copy_slot,
            } => {
                *overlay = None;
                *ring = None;
                *last_returned_slot = 0;
                *get_buffer_called_since_present = false;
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
            unsafe { CloseHandle(self.waitable_sem) };
            self.waitable_sem = std::ptr::null_mut();
        }
        if !self.slot_event.is_null() {
            unsafe { CloseHandle(self.slot_event) };
            self.slot_event = std::ptr::null_mut();
        }
        self.private_data.clear();
        if let Backend::D3d12 { queue, .. } = &mut self.backend {
            release(*queue);
            *queue = 0;
        }
        release(self.device);
        release(self.factory);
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
    let snapshot: Vec<usize> = {
        let active = crate::sys::lock(&ACTIVE);
        let mut out = Vec::new();
        for &ptr in active.iter() {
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
                        out.push(ptr);
                        break;
                    }
                    Err(actual) => c = actual,
                }
            }
        }
        out
    };
    let mut matched = Vec::new();
    let mut matched_devs = Vec::new();
    let mut live_devs = Vec::new();
    for ptr in snapshot {
        let com = unsafe { &*(ptr as *const VirtualSwapChainCom) };
        let (is_match, d3d12_dev) = {
            let inner = crate::sys::lock(&com.inner);
            let dev = if inner.backend.is_d3d12() {
                inner.device
            } else {
                0
            };
            (inner.hwnd == hwnd, dev)
        };
        if is_match {
            matched.push(ptr);
            if d3d12_dev != 0 && !matched_devs.contains(&d3d12_dev) {
                matched_devs.push(d3d12_dev);
            }
        } else {
            if d3d12_dev != 0 && !live_devs.contains(&d3d12_dev) {
                live_devs.push(d3d12_dev);
            }
            release(ptr);
        }
    }
    if matched.is_empty() {
        return false;
    }
    capture::clear_surface();
    let count = matched.len();
    for ptr in matched {
        let com = unsafe { &*(ptr as *const VirtualSwapChainCom) };
        {
            let mut inner = crate::sys::lock(&com.inner);
            inner.release_gpu_resources();
        }
        super::dxgi::forget(ptr);
        super::fullscreen::forget_swap(ptr);
        d3d12::forget_swap(ptr);
        release(ptr);
    }
    for dev in matched_devs {
        if !live_devs.contains(&dev) {
            d3d12::forget_device(dev);
        }
    }
    log!("video: window 0x{hwnd:x} destroyed: released {count} virtual DXGI swapchain(s)");
    true
}

fn find_containing_output(factory: usize) -> usize {
    if factory == 0 {
        return 0;
    }
    let f1 = com::query(factory, &IID_IDXGIFACTORY1);
    if f1 == 0 {
        return 0;
    }
    let mut output = 0usize;
    for i in 0..8u32 {
        let mut adapter = 0usize;
        // IDXGIFactory1::EnumAdapters1 is slot 12.
        if vcall!(f1, 12, fn(u32, *mut usize) -> i32, i, &mut adapter) < 0 || adapter == 0 {
            break;
        }
        // IDXGIAdapter::EnumOutputs is slot 7.
        let hr = vcall!(adapter, 7, fn(u32, *mut usize) -> i32, 0, &mut output);
        release(adapter);
        if hr >= 0 && output != 0 {
            break;
        }
    }
    release(f1);
    output
}

/// Attempts to create a zero-copy virtual DXGI swapchain from `IDXGIFactory2::CreateSwapChainForHwnd`.
/// Returns `Some((swapchain_ptr, resolved_width, resolved_height))` on success, or `None`
/// to fall through transparently to the real DXGI swapchain.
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
    let (device, backend) = {
        let queue = com::query(device_or_queue, &IID_ID3D12COMMANDQUEUE);
        if queue != 0 {
            if !is_eligible_desc(desc, hwnd, w, h) {
                release(queue);
                return None;
            }
            let mut device = 0usize;
            // ID3D12DeviceChild::GetDevice is slot 7.
            if vcall!(
                queue,
                7,
                fn(*const Guid, *mut usize) -> i32,
                &IID_ID3D12DEVICE,
                &mut device
            ) < 0
                || device == 0
            {
                release(queue);
                return None;
            }
            let Some(ring) = SharedD3d12Ring::new(device, w, h, desc.format, desc.buffer_usage)
            else {
                release(device);
                release(queue);
                return None;
            };
            (
                device,
                Backend::D3d12 {
                    queue,
                    ring: Some(ring),
                    overlay: None,
                },
            )
        } else {
            let d11_dev = com::query(device_or_queue, &IID_ID3D11DEVICE);
            if d11_dev == 0 {
                return None;
            }
            let Some(ring) = SharedD3d11Ring::new(
                d11_dev,
                w,
                h,
                desc.format,
                desc.buffer_usage,
                desc.sample_count,
                desc.sample_quality,
            ) else {
                release(d11_dev);
                return None;
            };
            (
                d11_dev,
                Backend::D3d11 {
                    ring: Some(ring),
                    overlay: None,
                    last_returned_slot: 0,
                    get_buffer_called_since_present: false,
                    copy_slot: 1 % SLOTS,
                },
            )
        }
    };

    if factory != 0 {
        vcall!(factory, 1, fn() -> u32);
    }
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
            unsafe {
                CreateSemaphoreW(
                    std::ptr::null(),
                    max_frame_latency as i32,
                    16,
                    std::ptr::null(),
                )
            }
        } else {
            std::ptr::null_mut()
        };
    let slot_event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };

    let color_space = default_color_space(effective_desc.format);
    let mut reported_epoch = 0u64;
    if capture::enabled() && backend.report(color_space) {
        reported_epoch = capture::epoch();
    }
    let api = backend.api_name();

    let inner = VirtualSwapChainInner {
        factory,
        device,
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

/// Full 41-slot COM vtable for `IDXGISwapChain4` (`IUnknown` -> `IDXGIObject` ->
/// `IDXGIDeviceSubObject` -> `IDXGISwapChain` -> `1` -> `2` -> `3` -> `4`).
#[repr(C)]
struct SwapChain4Vtbl {
    // IUnknown (0..=2)
    query_interface: unsafe extern "system" fn(usize, *const Guid, *mut usize) -> i32,
    add_ref: unsafe extern "system" fn(usize) -> u32,
    release: unsafe extern "system" fn(usize) -> u32,
    // IDXGIObject (3..=6)
    set_private_data: unsafe extern "system" fn(usize, *const Guid, u32, *const c_void) -> i32,
    set_private_data_interface: unsafe extern "system" fn(usize, *const Guid, usize) -> i32,
    get_private_data: unsafe extern "system" fn(usize, *const Guid, *mut u32, *mut c_void) -> i32,
    get_parent: unsafe extern "system" fn(usize, *const Guid, *mut usize) -> i32,
    // IDXGIDeviceSubObject (7)
    get_device: unsafe extern "system" fn(usize, *const Guid, *mut usize) -> i32,
    // IDXGISwapChain (8..=17)
    present: unsafe extern "system" fn(usize, u32, u32) -> i32,
    get_buffer: unsafe extern "system" fn(usize, u32, *const Guid, *mut usize) -> i32,
    set_fullscreen_state: unsafe extern "system" fn(usize, i32, usize) -> i32,
    get_fullscreen_state: unsafe extern "system" fn(usize, *mut i32, *mut usize) -> i32,
    get_desc: unsafe extern "system" fn(usize, *mut SwapChainDesc) -> i32,
    resize_buffers: unsafe extern "system" fn(usize, u32, u32, u32, u32, u32) -> i32,
    resize_target: unsafe extern "system" fn(usize, *const ModeDesc) -> i32,
    get_containing_output: unsafe extern "system" fn(usize, *mut usize) -> i32,
    get_frame_statistics: unsafe extern "system" fn(usize, *mut FrameStatistics) -> i32,
    get_last_present_count: unsafe extern "system" fn(usize, *mut u32) -> i32,
    // IDXGISwapChain1 (18..=28)
    get_desc1: unsafe extern "system" fn(usize, *mut SwapChainDesc1) -> i32,
    get_fullscreen_desc: unsafe extern "system" fn(usize, *mut FullscreenDesc) -> i32,
    get_hwnd: unsafe extern "system" fn(usize, *mut usize) -> i32,
    get_core_window: unsafe extern "system" fn(usize, *const Guid, *mut usize) -> i32,
    present1: unsafe extern "system" fn(usize, u32, u32, usize) -> i32,
    is_temporary_mono_supported: unsafe extern "system" fn(usize) -> i32,
    get_restrict_to_output: unsafe extern "system" fn(usize, *mut usize) -> i32,
    set_background_color: unsafe extern "system" fn(usize, *const [f32; 4]) -> i32,
    get_background_color: unsafe extern "system" fn(usize, *mut [f32; 4]) -> i32,
    set_rotation: unsafe extern "system" fn(usize, u32) -> i32,
    get_rotation: unsafe extern "system" fn(usize, *mut u32) -> i32,
    // IDXGISwapChain2 (29..=35)
    set_source_size: unsafe extern "system" fn(usize, u32, u32) -> i32,
    get_source_size: unsafe extern "system" fn(usize, *mut u32, *mut u32) -> i32,
    set_maximum_frame_latency: unsafe extern "system" fn(usize, u32) -> i32,
    get_maximum_frame_latency: unsafe extern "system" fn(usize, *mut u32) -> i32,
    get_frame_latency_waitable_object: unsafe extern "system" fn(usize) -> HANDLE,
    set_matrix_transform: unsafe extern "system" fn(usize, *const [f32; 6]) -> i32,
    get_matrix_transform: unsafe extern "system" fn(usize, *mut [f32; 6]) -> i32,
    // IDXGISwapChain3 (36..=39)
    get_current_back_buffer_index: unsafe extern "system" fn(usize) -> u32,
    check_color_space_support: unsafe extern "system" fn(usize, u32, *mut u32) -> i32,
    set_color_space1: unsafe extern "system" fn(usize, u32) -> i32,
    resize_buffers1:
        unsafe extern "system" fn(usize, u32, u32, u32, u32, u32, *const u32, *const usize) -> i32,
    // IDXGISwapChain4 (40)
    set_hdr_meta_data: unsafe extern "system" fn(usize, u32, u32, *const c_void) -> i32,
}

const _: () = assert!(std::mem::size_of::<SwapChain4Vtbl>() == 41 * std::mem::size_of::<usize>());

static VTABLE: SwapChain4Vtbl = SwapChain4Vtbl {
    query_interface: vsc_query_interface,
    add_ref: vsc_add_ref,
    release: vsc_release,
    set_private_data: vsc_set_private_data,
    set_private_data_interface: vsc_set_private_data_interface,
    get_private_data: vsc_get_private_data,
    get_parent: vsc_get_parent,
    get_device: vsc_get_device,
    present: vsc_present,
    get_buffer: vsc_get_buffer,
    set_fullscreen_state: vsc_set_fullscreen_state,
    get_fullscreen_state: vsc_get_fullscreen_state,
    get_desc: vsc_get_desc,
    resize_buffers: vsc_resize_buffers,
    resize_target: vsc_resize_target,
    get_containing_output: vsc_get_containing_output,
    get_frame_statistics: vsc_get_frame_statistics,
    get_last_present_count: vsc_get_last_present_count,
    get_desc1: vsc_get_desc1,
    get_fullscreen_desc: vsc_get_fullscreen_desc,
    get_hwnd: vsc_get_hwnd,
    get_core_window: vsc_get_core_window,
    present1: vsc_present1,
    is_temporary_mono_supported: vsc_is_temporary_mono_supported,
    get_restrict_to_output: vsc_get_restrict_to_output,
    set_background_color: vsc_set_background_color,
    get_background_color: vsc_get_background_color,
    set_rotation: vsc_set_rotation,
    get_rotation: vsc_get_rotation,
    set_source_size: vsc_set_source_size,
    get_source_size: vsc_get_source_size,
    set_maximum_frame_latency: vsc_set_maximum_frame_latency,
    get_maximum_frame_latency: vsc_get_maximum_frame_latency,
    get_frame_latency_waitable_object: vsc_get_frame_latency_waitable_object,
    set_matrix_transform: vsc_set_matrix_transform,
    get_matrix_transform: vsc_get_matrix_transform,
    get_current_back_buffer_index: vsc_get_current_back_buffer_index,
    check_color_space_support: vsc_check_color_space_support,
    set_color_space1: vsc_set_color_space1,
    resize_buffers1: vsc_resize_buffers1,
    set_hdr_meta_data: vsc_set_hdr_meta_data,
};

#[inline]
unsafe fn as_com<'a>(this: usize) -> Option<&'a VirtualSwapChainCom> {
    if this == 0 {
        None
    } else {
        Some(unsafe { &*(this as *const VirtualSwapChainCom) })
    }
}

fn supports_iid(iid: &Guid) -> bool {
    *iid == IID_IUNKNOWN
        || *iid == IID_IDXGIOBJECT
        || *iid == IID_IDXGIDEVICESUBOBJECT
        || *iid == IID_IDXGISWAPCHAIN
        || *iid == IID_IDXGISWAPCHAIN1
        || *iid == IID_IDXGISWAPCHAIN2
        || *iid == IID_IDXGISWAPCHAIN3
        || *iid == IID_IDXGISWAPCHAIN4
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_query_interface(this: usize, riid: *const Guid, out: *mut usize) -> i32 {
        if out.is_null() {
            return E_INVALIDARG;
        }
        unsafe { *out = 0 };
        if riid.is_null() {
            return E_INVALIDARG;
        }
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        let iid = unsafe { *riid };
        if supports_iid(&iid) {
            com.refcount.fetch_add(1, Ordering::Relaxed);
            unsafe { *out = this };
            S_OK
        } else {
            E_NOINTERFACE
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_add_ref(this: usize) -> u32 {
        let Some(com) = (unsafe { as_com(this) }) else {
            return 0;
        };
        com.refcount.fetch_add(1, Ordering::Relaxed) + 1
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_release(this: usize) -> u32 {
        let Some(com) = (unsafe { as_com(this) }) else {
            return 0;
        };
        let prev = com.refcount.fetch_sub(1, Ordering::AcqRel);
        if prev == 1 {
            std::sync::atomic::fence(Ordering::Acquire);
            unregister_active(this);
            super::dxgi::forget(this);
            super::fullscreen::forget_swap(this);
            d3d12::forget_swap(this);
            unsafe { drop(Box::from_raw(this as *mut VirtualSwapChainCom)) };
            0
        } else {
            prev.saturating_sub(1)
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_set_private_data(this: usize, name: *const Guid, size: u32, data: *const c_void) -> i32 {
        if name.is_null() {
            return E_INVALIDARG;
        }
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        let key = unsafe { *name };
        let mut inner = crate::sys::lock(&com.inner);
        inner.private_data.retain(|(k, _)| *k != key);
        if size > 0 && !data.is_null() {
            let slice = unsafe { std::slice::from_raw_parts(data.cast::<u8>(), size as usize) };
            inner.private_data.push((key, PrivateData::Bytes(slice.to_vec())));
        }
        S_OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_set_private_data_interface(this: usize, name: *const Guid, unk: usize) -> i32 {
        if name.is_null() {
            return E_INVALIDARG;
        }
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        let key = unsafe { *name };
        let mut inner = crate::sys::lock(&com.inner);
        inner.private_data.retain(|(k, _)| *k != key);
        if unk != 0 {
            vcall!(unk, 1, fn() -> u32);
            inner.private_data.push((key, PrivateData::Interface(unk)));
        }
        S_OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_get_private_data(this: usize, name: *const Guid, p_size: *mut u32, data: *mut c_void) -> i32 {
        if name.is_null() || p_size.is_null() {
            return E_INVALIDARG;
        }
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        let key = unsafe { *name };
        let inner = crate::sys::lock(&com.inner);
        let Some((_, entry)) = inner.private_data.iter().find(|(k, _)| *k == key) else {
            return DXGI_ERROR_NOT_FOUND;
        };
        match entry {
            PrivateData::Bytes(bytes) => {
                let needed = bytes.len() as u32;
                if data.is_null() {
                    unsafe { *p_size = needed };
                    return S_OK;
                }
                let cap = unsafe { *p_size };
                unsafe { *p_size = needed };
                if cap < needed {
                    return DXGI_ERROR_MORE_DATA;
                }
                if !bytes.is_empty() {
                    unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), data.cast::<u8>(), bytes.len()) };
                }
                S_OK
            }
            PrivateData::Interface(unk) => {
                let needed = std::mem::size_of::<usize>() as u32;
                if data.is_null() {
                    unsafe { *p_size = needed };
                    return S_OK;
                }
                let cap = unsafe { *p_size };
                unsafe { *p_size = needed };
                if cap < needed {
                    return DXGI_ERROR_MORE_DATA;
                }
                vcall!(*unk, 1, fn() -> u32);
                unsafe { data.cast::<usize>().write(*unk) };
                S_OK
            }
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_get_parent(this: usize, riid: *const Guid, out: *mut usize) -> i32 {
        if riid.is_null() || out.is_null() {
            return E_INVALIDARG;
        }
        unsafe { *out = 0 };
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        let factory = crate::sys::lock(&com.inner).factory;
        if factory == 0 {
            return E_NOINTERFACE;
        }
        vcall!(factory, 0, fn(*const Guid, *mut usize) -> i32, riid, out)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_get_device(this: usize, riid: *const Guid, out: *mut usize) -> i32 {
        if riid.is_null() || out.is_null() {
            return E_INVALIDARG;
        }
        unsafe { *out = 0 };
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        let device = crate::sys::lock(&com.inner).device;
        if device == 0 {
            return E_NOINTERFACE;
        }
        vcall!(device, 0, fn(*const Guid, *mut usize) -> i32, riid, out)
    }
}

fn present_impl(this: usize, sync_interval: u32, flags: u32) -> i32 {
    if flags & DXGI_PRESENT_TEST != 0 {
        return S_OK;
    }
    let Some(com) = (unsafe { as_com(this) }) else {
        return E_INVALIDARG;
    };
    super::presented();

    let (should_pace, fallback_sleep, waitable_sem, pending_wait) = {
        let mut inner = crate::sys::lock(&com.inner);
        let (w, h, hwnd) = (inner.desc.width, inner.desc.height, inner.hwnd);
        if w > 0 && h > 0 {
            super::fullscreen::note_backbuffer_size(this, w, h);
            if super::fullscreen::has_pending_resize() {
                super::fullscreen::note_swapchain_present(this, w, h, hwnd);
            }
        }
        super::report_viewport(w, h, hwnd, inner.backend.api_name());
        inner.ensure_reported();

        let cur = inner.current_slot;
        let hdr10 = inner.color_space == COLOR_SPACE_HDR10;
        let device = inner.device;
        let swap_effect = inner.desc.swap_effect;
        let buf_count = (inner.desc.buffer_count as usize).clamp(1, SLOTS);
        let preserve_backbuffer =
            !inner.backend.is_d3d12() && swap_effect == DXGI_SWAP_EFFECT_SEQUENTIAL;
        let mut ring_info = None;
        let mut pub_slot = cur;
        let mut slot_pool = buf_count;
        let mut exclude_slot = None;
        let mut update_copy_slot = false;

        match &mut inner.backend {
            Backend::D3d12 {
                queue,
                ring,
                overlay,
            } => {
                if let Some(f) = frame()
                    && let Some(ring) = ring.as_ref()
                    && cur < SLOTS
                    && ring.textures[cur] != 0
                {
                    let target_res = ring.textures[cur];
                    let q = *queue;
                    let renderer =
                        overlay.get_or_insert_with(|| d3d12::Renderer::new_on_queue(device, q));
                    if let Some(r) = renderer.as_mut()
                        && r.draw_resource(cur, target_res, w, h, &f, hdr10)
                    {
                        super::drew("Direct3D 12");
                    }
                }
                if let Some(ring) = ring.as_mut()
                    && cur < SLOTS
                    && ring.content != 0
                    && *queue != 0
                {
                    let val = ring.last_signaled.wrapping_add(1);
                    // ID3D12CommandQueue::Signal is slot 14 (zero CopyResource, zero command list).
                    let hr = vcall!(*queue, 14, fn(usize, u64) -> i32, ring.content, val);
                    if hr < 0 {
                        if device != 0 {
                            // ID3D12Device::GetDeviceRemovedReason is slot 37.
                            let reason = vcall!(device, 37, fn() -> i32);
                            if reason < 0 {
                                return reason;
                            }
                        }
                        return hr;
                    }
                    ring.last_signaled = val;
                    if capture::enabled() {
                        capture::publish(ring.generation, cur, val);
                    }
                    ring_info = Some((
                        ring.generation,
                        ring.release_fence,
                        ring.release_completed(),
                    ));
                }
            }
            Backend::D3d11 {
                ring,
                overlay,
                last_returned_slot,
                get_buffer_called_since_present,
                copy_slot,
            } => {
                let is_msaa = ring.as_ref().is_some_and(|r| r.msaa_backbuffer != 0);
                let use_copy_out =
                    !is_msaa && d3d11_needs_copy_out(swap_effect, *get_buffer_called_since_present);
                if is_msaa {
                    slot_pool = SLOTS;
                    pub_slot = cur;
                } else if use_copy_out {
                    slot_pool = SLOTS;
                    exclude_slot = Some(*last_returned_slot);
                    update_copy_slot = true;
                    pub_slot = if let Some(r) = ring.as_ref() {
                        let live = capture::compositor_live();
                        let ring_gen = r.generation;
                        let rel_done = r.release_completed();
                        pick_cached_copy_slot(*copy_slot, *last_returned_slot, live, |s| {
                            capture::is_slot_busy_for(ring_gen, s, rel_done)
                        })
                    } else {
                        pick_cached_copy_slot(*copy_slot, *last_returned_slot, false, |_| false)
                    };
                } else {
                    slot_pool = d3d11_zero_copy_pool(swap_effect, buf_count as u32);
                }
                if let Some(ring) = ring.as_mut()
                    && pub_slot < SLOTS
                {
                    if ring.msaa_backbuffer != 0 {
                        let dst_tex = ring.textures[pub_slot];
                        if dst_tex != 0 && ring.ctx != 0 {
                            // ID3D11DeviceContext::ResolveSubresource is slot 57.
                            vcall!(
                                ring.ctx,
                                57,
                                fn(usize, u32, usize, u32, u32) -> (),
                                dst_tex,
                                0,
                                ring.msaa_backbuffer,
                                0,
                                ring.format
                            );
                        }
                    } else if use_copy_out {
                        let src_tex = ring.textures[*last_returned_slot];
                        let dst_tex = ring.textures[pub_slot];
                        if src_tex != 0 && dst_tex != 0 && src_tex != dst_tex && ring.ctx != 0 {
                            // ID3D11DeviceContext::CopyResource is slot 47.
                            vcall!(ring.ctx, 47, fn(usize, usize) -> (), dst_tex, src_tex);
                        }
                    }
                    if let Some(f) = frame()
                        && ring.textures[pub_slot] != 0
                    {
                        let renderer = overlay.get_or_insert_with(|| d3d11::Renderer::new(device));
                        if let Some(r) = renderer.as_mut() {
                            if ring.overlay_rtvs[pub_slot] == 0 {
                                ring.overlay_rtvs[pub_slot] = r.rtv_for(ring.textures[pub_slot]);
                            }
                            let rtv = ring.overlay_rtvs[pub_slot];
                            if rtv != 0 {
                                r.hdr10 = hdr10;
                                r.draw(rtv, w, h, &f);
                                super::drew("Direct3D 11");
                            }
                        }
                    }
                    if ring.content != 0 && ring.ctx4 != 0 && ring.ctx != 0 {
                        let val = ring.last_signaled.wrapping_add(1);
                        // ID3D11DeviceContext4::Signal is slot 147.
                        let hr = vcall!(ring.ctx4, 147, fn(usize, u64) -> i32, ring.content, val);
                        if hr < 0 {
                            if device != 0 {
                                // ID3D11Device::GetDeviceRemovedReason is slot 39.
                                let reason = vcall!(device, 39, fn() -> i32);
                                if reason < 0 {
                                    return reason;
                                }
                            }
                            return hr;
                        }
                        // ID3D11DeviceContext::Flush is slot 111.
                        vcall!(ring.ctx, 111, fn() -> ());
                        ring.last_signaled = val;
                        if capture::enabled() {
                            capture::publish(ring.generation, pub_slot, val);
                        }
                        ring_info = Some((
                            ring.generation,
                            ring.release_fence,
                            ring.release_completed(),
                        ));
                    }
                }
                *get_buffer_called_since_present = false;
            }
        }

        inner.present_count = inner.present_count.wrapping_add(1);
        if update_copy_slot && !preserve_backbuffer {
            // Keep GetCurrentBackBufferIndex() strictly within 0..buf_count even when cached-RTV
            // copies ping-pong across the full 3-slot shared ring. For BitBlt SEQUENTIAL,
            // current_slot stays pinned to buffer 0's retained texture.
            inner.current_slot = (cur + 1) % buf_count;
        }
        let mut pending_wait = None;
        if let Some((generation, rel_fence, rel_done)) = ring_info {
            let live = capture::compositor_live();
            if let Some(next) =
                pick_next_slot_excluding(pub_slot, slot_pool, exclude_slot, live, |s| {
                    capture::is_slot_busy_for(generation, s, rel_done)
                })
            {
                if update_copy_slot {
                    if let Backend::D3d11 { copy_slot, .. } = &mut inner.backend {
                        *copy_slot = next;
                    }
                } else {
                    inner.current_slot = next;
                }
            } else {
                // Compositor is live and holding all other candidate slots (typically 2-buffer swapchain):
                // wait briefly outside the lock so we never deadlock or tear.
                if rel_fence != 0 {
                    vcall!(rel_fence, 1, fn() -> u32);
                }
                pending_wait = Some((
                    pub_slot,
                    slot_pool,
                    exclude_slot,
                    update_copy_slot,
                    generation,
                    rel_fence,
                    inner.slot_event,
                ));
            }
        } else {
            let next =
                pick_next_slot_excluding(pub_slot, slot_pool, exclude_slot, false, |_| false)
                    .unwrap_or((pub_slot + 1) % slot_pool);
            if update_copy_slot {
                if let Backend::D3d11 { copy_slot, .. } = &mut inner.backend {
                    *copy_slot = next;
                }
            } else {
                inner.current_slot = next;
            }
        }

        let should_pace = capture::pacing_wanted();
        let fallback_sleep = if !should_pace && sync_interval > 0 {
            let interval = Duration::from_micros(16_667 * u64::from(sync_interval.min(4)));
            let now = Instant::now();
            let sleep = match inner.last_vsync_at {
                Some(prev) => {
                    let target = prev + interval;
                    if target > now {
                        target - now
                    } else {
                        Duration::ZERO
                    }
                }
                None => Duration::ZERO,
            };
            inner.last_vsync_at = Some(now + sleep);
            sleep
        } else {
            inner.last_vsync_at = None;
            Duration::ZERO
        };
        (
            should_pace,
            fallback_sleep,
            inner.waitable_sem,
            pending_wait,
        )
    };

    if let Some((
        pub_slot,
        slot_pool,
        exclude_slot,
        update_copy_slot,
        generation,
        rel_fence,
        slot_event,
    )) = pending_wait
    {
        let chosen = wait_for_free_slot(
            pub_slot,
            slot_pool,
            exclude_slot,
            generation,
            rel_fence,
            slot_event,
            Duration::from_millis(SLOT_WAIT_CAP_MS),
        );
        release(rel_fence);
        let next = chosen.unwrap_or_else(|| {
            pick_next_slot_excluding(pub_slot, slot_pool, exclude_slot, false, |_| false)
                .unwrap_or((pub_slot + 1) % slot_pool)
        });
        let mut inner = crate::sys::lock(&com.inner);
        if inner.backend.current_generation() == Some(generation) {
            if update_copy_slot {
                if let Backend::D3d11 { copy_slot, .. } = &mut inner.backend {
                    *copy_slot = next;
                }
            } else {
                inner.current_slot = next;
            }
        }
    }

    if should_pace {
        capture::pace();
    } else if fallback_sleep > Duration::ZERO {
        std::thread::sleep(fallback_sleep);
    }

    if !waitable_sem.is_null() {
        unsafe { ReleaseSemaphore(waitable_sem, 1, std::ptr::null_mut()) };
    }
    S_OK
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_present(this: usize, sync_interval: u32, flags: u32) -> i32 {
        present_impl(this, sync_interval, flags)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_present1(this: usize, sync_interval: u32, flags: u32, _params: usize) -> i32 {
        present_impl(this, sync_interval, flags)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_get_buffer(this: usize, buffer: u32, riid: *const Guid, out: *mut usize) -> i32 {
        if riid.is_null() || out.is_null() {
            return E_INVALIDARG;
        }
        unsafe { *out = 0 };
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        let res = {
            let mut inner = crate::sys::lock(&com.inner);
            let cur_slot = inner.current_slot;
            let buf_count = inner.desc.buffer_count;
            let r = match &mut inner.backend {
                Backend::D3d12 { ring, .. } => {
                    if buffer >= buf_count || (buffer as usize) >= SLOTS {
                        return DXGI_ERROR_INVALID_CALL;
                    }
                    ring.as_ref().map_or(0, |r| r.textures[buffer as usize])
                }
                Backend::D3d11 { ring, last_returned_slot, get_buffer_called_since_present, .. } => {
                    // In D3D11, only buffer 0 is accessible and it always refers to
                    // the current back buffer (or the internal MSAA backbuffer when sample_count > 1).
                    if buffer != 0 || cur_slot >= SLOTS {
                        return DXGI_ERROR_INVALID_CALL;
                    }
                    let tex = ring.as_ref().map_or(0, |r| {
                        if r.msaa_backbuffer != 0 {
                            r.msaa_backbuffer
                        } else {
                            r.textures[cur_slot]
                        }
                    });
                    if tex != 0 {
                        *last_returned_slot = cur_slot;
                        *get_buffer_called_since_present = true;
                    }
                    tex
                }
            };
            if r != 0 {
                // AddRef inside the lock so a concurrent window_destroyed/ResizeBuffers
                // cannot free the texture before QueryInterface runs.
                vcall!(r, 1, fn() -> u32);
            }
            r
        };
        if res == 0 {
            return DXGI_ERROR_INVALID_CALL;
        }
        let hr = vcall!(res, 0, fn(*const Guid, *mut usize) -> i32, riid, out);
        release(res);
        hr
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_set_fullscreen_state(this: usize, fullscreen: i32, _target: usize) -> i32 {
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        let on = fullscreen != 0;
        {
            let mut inner = crate::sys::lock(&com.inner);
            inner.want_fullscreen = on;
        }
        super::fullscreen::note_virtual_fullscreen(this, on);
        S_OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_get_fullscreen_state(this: usize, fullscreen: *mut i32, target: *mut usize) -> i32 {
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        let (want_fs, factory) = {
            let inner = crate::sys::lock(&com.inner);
            (inner.want_fullscreen, inner.factory)
        };
        if !fullscreen.is_null() {
            unsafe { *fullscreen = i32::from(want_fs) };
        }
        if !target.is_null() {
            let out = if want_fs { find_containing_output(factory) } else { 0 };
            unsafe { *target = out };
        }
        S_OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_get_desc(this: usize, out: *mut SwapChainDesc) -> i32 {
        if out.is_null() {
            return E_INVALIDARG;
        }
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        let inner = crate::sys::lock(&com.inner);
        unsafe {
            *out = SwapChainDesc {
                width: inner.desc.width,
                height: inner.desc.height,
                refresh_num: inner.fs_desc.refresh_num,
                refresh_den: inner.fs_desc.refresh_den,
                format: inner.desc.format,
                scanline: inner.fs_desc.scanline,
                scaling: inner.fs_desc.scaling,
                sample_count: inner.desc.sample_count,
                sample_quality: inner.desc.sample_quality,
                usage: inner.desc.buffer_usage,
                buffer_count: inner.desc.buffer_count,
                window: inner.hwnd,
                windowed: i32::from(!inner.want_fullscreen),
                effect: inner.desc.swap_effect,
                flags: inner.desc.flags,
            };
        }
        S_OK
    }
}

fn resize_impl(
    this: usize,
    buffer_count: u32,
    width: u32,
    height: u32,
    new_format: u32,
    flags: u32,
    queues: *const usize,
) -> i32 {
    let Some(com) = (unsafe { as_com(this) }) else {
        return E_INVALIDARG;
    };
    let (resolved_w, resolved_h, hwnd) = {
        let mut inner = crate::sys::lock(&com.inner);
        let new_count = if buffer_count == 0 {
            inner.desc.buffer_count
        } else {
            buffer_count
        };
        let min_count = if inner.backend.is_d3d12() || is_flip_swap_effect(inner.desc.swap_effect) {
            2
        } else {
            1
        };
        if !(min_count..=SLOTS as u32).contains(&new_count) {
            return DXGI_ERROR_INVALID_CALL;
        }
        let Some((rw, rh)) = resolve_dimensions(inner.hwnd, width, height).or_else(|| {
            (inner.desc.width > 0 && inner.desc.height > 0)
                .then_some((inner.desc.width, inner.desc.height))
        }) else {
            return DXGI_ERROR_INVALID_CALL;
        };
        if !(1..=MAX_DIMENSION).contains(&rw) || !(1..=MAX_DIMENSION).contains(&rh) {
            return DXGI_ERROR_INVALID_CALL;
        }
        let fmt = if new_format == 0 {
            inner.desc.format
        } else {
            new_format
        };
        let fmt_ok = if inner.backend.is_d3d12() {
            is_supported_format(fmt)
        } else {
            is_supported_d3d11_format(fmt)
        };
        if !fmt_ok {
            return DXGI_ERROR_INVALID_CALL;
        }
        let keep_win = super::fullscreen::keep_windowed();
        let eff_flags = super::fullscreen::keep_flags(flags, keep_win);
        let device = inner.device;
        let usage = inner.desc.buffer_usage;
        let sample_count = inner.desc.sample_count;
        let sample_quality = inner.desc.sample_quality;

        // Allocate the new ring before mutating queue/overlay state so a failure leaves
        // the existing swapchain intact.
        match &mut inner.backend {
            Backend::D3d12 {
                queue,
                ring,
                overlay,
            } => {
                let Some(new_ring) = SharedD3d12Ring::new(device, rw, rh, fmt, usage) else {
                    return E_FAIL;
                };
                // Release overlay wrappers before dropping the old backbuffers.
                if let Some(Some(r)) = overlay {
                    r.release_buffers();
                }
                if !queues.is_null() {
                    let first_q = unsafe { *queues };
                    if first_q != 0 {
                        let q = com::query(first_q, &IID_ID3D12COMMANDQUEUE);
                        if q != 0 {
                            if q != *queue {
                                let old_q = std::mem::replace(queue, q);
                                release(old_q);
                                *overlay = None;
                                d3d12::note_swap(this, q);
                            } else {
                                release(q);
                            }
                        }
                    }
                }
                // Drop old ring (waits briefly for GPU idle and retires old NT handles).
                *ring = Some(new_ring);
            }
            Backend::D3d11 {
                ring,
                last_returned_slot,
                get_buffer_called_since_present,
                copy_slot,
                ..
            } => {
                let Some(new_ring) =
                    SharedD3d11Ring::new(device, rw, rh, fmt, usage, sample_count, sample_quality)
                else {
                    return E_FAIL;
                };
                // Drop old ring (waits briefly for GPU idle, releases cached overlay RTVs, retires NT handles).
                *ring = Some(new_ring);
                *last_returned_slot = 0;
                *get_buffer_called_since_present = false;
                *copy_slot = 1 % SLOTS;
            }
        }

        if capture::typeless(fmt) != capture::typeless(inner.desc.format)
            || !supports_color_space(fmt, inner.color_space)
        {
            inner.color_space = default_color_space(fmt);
        }

        inner.desc.buffer_count = new_count;
        inner.desc.width = rw;
        inner.desc.height = rh;
        inner.desc.format = fmt;
        inner.desc.flags = eff_flags;
        inner.source_size = (rw, rh);
        inner.current_slot = 0;
        inner.reported_epoch = 0;
        inner.ensure_reported();
        (rw, rh, inner.hwnd)
    };

    if width > 0 && height > 0 {
        super::fullscreen::note_backbuffer_size(this, resolved_w, resolved_h);
        super::fullscreen::note_requested(this, resolved_w, resolved_h, hwnd, "DXGI");
    } else {
        super::fullscreen::cancel_pending_resize(this);
    }
    S_OK
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_resize_buffers(
        this: usize,
        buffer_count: u32,
        width: u32,
        height: u32,
        new_format: u32,
        flags: u32,
    ) -> i32 {
        resize_impl(this, buffer_count, width, height, new_format, flags, std::ptr::null())
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_resize_buffers1(
        this: usize,
        buffer_count: u32,
        width: u32,
        height: u32,
        new_format: u32,
        flags: u32,
        _node_mask: *const u32,
        queues: *const usize,
    ) -> i32 {
        resize_impl(this, buffer_count, width, height, new_format, flags, queues)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_resize_target(_this: usize, _mode: *const ModeDesc) -> i32 {
        S_OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_get_containing_output(this: usize, out: *mut usize) -> i32 {
        if out.is_null() {
            return E_INVALIDARG;
        }
        unsafe { *out = 0 };
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        let factory = crate::sys::lock(&com.inner).factory;
        let output = find_containing_output(factory);
        if output == 0 {
            return DXGI_ERROR_NOT_FOUND;
        }
        unsafe { *out = output };
        S_OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_get_frame_statistics(this: usize, stats: *mut FrameStatistics) -> i32 {
        if stats.is_null() {
            return E_INVALIDARG;
        }
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        let count = crate::sys::lock(&com.inner).present_count;
        unsafe {
            *stats = FrameStatistics {
                present_count: count,
                present_refresh_count: count,
                sync_refresh_count: count,
                sync_qpc_time: 0,
                sync_gpu_time: 0,
            };
        }
        S_OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_get_last_present_count(this: usize, out: *mut u32) -> i32 {
        if out.is_null() {
            return E_INVALIDARG;
        }
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        unsafe { *out = crate::sys::lock(&com.inner).present_count };
        S_OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_get_desc1(this: usize, out: *mut SwapChainDesc1) -> i32 {
        if out.is_null() {
            return E_INVALIDARG;
        }
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        unsafe { *out = crate::sys::lock(&com.inner).desc };
        S_OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_get_fullscreen_desc(this: usize, out: *mut FullscreenDesc) -> i32 {
        if out.is_null() {
            return E_INVALIDARG;
        }
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        let inner = crate::sys::lock(&com.inner);
        let mut fs = inner.fs_desc;
        fs.windowed = i32::from(!inner.want_fullscreen);
        unsafe { *out = fs };
        S_OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_get_hwnd(this: usize, out: *mut usize) -> i32 {
        if out.is_null() {
            return E_INVALIDARG;
        }
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        unsafe { *out = crate::sys::lock(&com.inner).hwnd };
        S_OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_get_core_window(_this: usize, _riid: *const Guid, out: *mut usize) -> i32 {
        if !out.is_null() {
            unsafe { *out = 0 };
        }
        DXGI_ERROR_INVALID_CALL
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_is_temporary_mono_supported(_this: usize) -> i32 {
        0
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_get_restrict_to_output(_this: usize, out: *mut usize) -> i32 {
        if !out.is_null() {
            unsafe { *out = 0 };
        }
        DXGI_ERROR_NOT_FOUND
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_set_background_color(this: usize, color: *const [f32; 4]) -> i32 {
        if color.is_null() {
            return E_INVALIDARG;
        }
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        crate::sys::lock(&com.inner).background_color = unsafe { *color };
        S_OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_get_background_color(this: usize, color: *mut [f32; 4]) -> i32 {
        if color.is_null() {
            return E_INVALIDARG;
        }
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        unsafe { *color = crate::sys::lock(&com.inner).background_color };
        S_OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_set_rotation(this: usize, rotation: u32) -> i32 {
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        crate::sys::lock(&com.inner).rotation = rotation;
        S_OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_get_rotation(this: usize, out: *mut u32) -> i32 {
        if out.is_null() {
            return E_INVALIDARG;
        }
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        unsafe { *out = crate::sys::lock(&com.inner).rotation };
        S_OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_set_source_size(this: usize, width: u32, height: u32) -> i32 {
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        let mut inner = crate::sys::lock(&com.inner);
        if width == 0 || height == 0 || width > inner.desc.width || height > inner.desc.height {
            return E_INVALIDARG;
        }
        inner.source_size = (width, height);
        S_OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_get_source_size(this: usize, width: *mut u32, height: *mut u32) -> i32 {
        if width.is_null() || height.is_null() {
            return E_INVALIDARG;
        }
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        let (w, h) = crate::sys::lock(&com.inner).source_size;
        unsafe {
            *width = w;
            *height = h;
        }
        S_OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_set_maximum_frame_latency(this: usize, max_latency: u32) -> i32 {
        if max_latency == 0 || max_latency > 16 {
            return E_INVALIDARG;
        }
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        let mut inner = crate::sys::lock(&com.inner);
        let prev = inner.max_frame_latency;
        inner.max_frame_latency = max_latency;
        if !inner.waitable_sem.is_null() {
            if max_latency > prev {
                unsafe { ReleaseSemaphore(inner.waitable_sem, (max_latency - prev) as i32, std::ptr::null_mut()) };
            } else if max_latency < prev {
                for _ in 0..(prev - max_latency) {
                    unsafe { WaitForSingleObject(inner.waitable_sem, 0) };
                }
            }
        }
        S_OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_get_maximum_frame_latency(this: usize, out: *mut u32) -> i32 {
        if out.is_null() {
            return E_INVALIDARG;
        }
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        unsafe { *out = crate::sys::lock(&com.inner).max_frame_latency };
        S_OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_get_frame_latency_waitable_object(this: usize) -> HANDLE {
        let Some(com) = (unsafe { as_com(this) }) else {
            return std::ptr::null_mut();
        };
        let sem = crate::sys::lock(&com.inner).waitable_sem;
        if sem.is_null() {
            return std::ptr::null_mut();
        }
        let mut dup: HANDLE = std::ptr::null_mut();
        let proc = unsafe { GetCurrentProcess() };
        let ok = unsafe { DuplicateHandle(proc, sem, proc, &mut dup, 0, 0, DUPLICATE_SAME_ACCESS) };
        if ok != 0 { dup } else { std::ptr::null_mut() }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_set_matrix_transform(this: usize, matrix: *const [f32; 6]) -> i32 {
        if matrix.is_null() {
            return E_INVALIDARG;
        }
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        crate::sys::lock(&com.inner).matrix = unsafe { *matrix };
        S_OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_get_matrix_transform(this: usize, matrix: *mut [f32; 6]) -> i32 {
        if matrix.is_null() {
            return E_INVALIDARG;
        }
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        unsafe { *matrix = crate::sys::lock(&com.inner).matrix };
        S_OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_get_current_back_buffer_index(this: usize) -> u32 {
        let Some(com) = (unsafe { as_com(this) }) else {
            return 0;
        };
        let inner = crate::sys::lock(&com.inner);
        if !inner.backend.is_d3d12() && is_bitblt_swap_effect(inner.desc.swap_effect) {
            0
        } else {
            let count = (inner.desc.buffer_count as usize).max(1);
            (inner.current_slot % count) as u32
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_check_color_space_support(this: usize, color_space: u32, out: *mut u32) -> i32 {
        if out.is_null() {
            return E_INVALIDARG;
        }
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        let format = crate::sys::lock(&com.inner).desc.format;
        let flags = if supports_color_space(format, color_space) {
            DXGI_SWAP_CHAIN_COLOR_SPACE_SUPPORT_FLAG_PRESENT
        } else {
            0
        };
        unsafe { *out = flags };
        S_OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_set_color_space1(this: usize, color_space: u32) -> i32 {
        let Some(com) = (unsafe { as_com(this) }) else {
            return E_INVALIDARG;
        };
        let mut inner = crate::sys::lock(&com.inner);
        if !supports_color_space(inner.desc.format, color_space) {
            return E_INVALIDARG;
        }
        if inner.color_space != color_space {
            inner.color_space = color_space;
            log!("video: virtual DXGI swapchain colour space set to {color_space}");
            if inner.backend.bump_generation() {
                // Bump generation so the compositor re-opens the existing handles with the new colour space.
                inner.reported_epoch = 0;
                inner.ensure_reported();
            }
        }
        S_OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn vsc_set_hdr_meta_data(_this: usize, _meta_type: u32, _size: u32, _meta: *const c_void) -> i32 {
        S_OK
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_desc() -> SwapChainDesc1 {
        SwapChainDesc1 {
            width: 1280,
            height: 720,
            format: 87,
            stereo: 0,
            sample_count: 1,
            sample_quality: 0,
            buffer_usage: 0x20,
            buffer_count: 3,
            scaling: 0,
            swap_effect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            alpha_mode: 0,
            flags: 0,
        }
    }

    #[test]
    fn env_var_opt_out_parsing() {
        assert!(is_virtual_swapchain_enabled_val(None));
        assert!(is_virtual_swapchain_enabled_val(Some("")));
        assert!(is_virtual_swapchain_enabled_val(Some("  ")));
        assert!(is_virtual_swapchain_enabled_val(Some("1")));
        assert!(is_virtual_swapchain_enabled_val(Some("true")));
        assert!(is_virtual_swapchain_enabled_val(Some("on")));
        assert!(!is_virtual_swapchain_enabled_val(Some("0")));
        assert!(!is_virtual_swapchain_enabled_val(Some("false")));
        assert!(!is_virtual_swapchain_enabled_val(Some("OFF")));
        assert!(!is_virtual_swapchain_enabled_val(Some(" no ")));
    }

    #[test]
    fn eligibility_checks_flip_model_d3d12_descriptors() {
        let base = sample_desc();
        assert!(is_eligible_desc(&base, 0x1234, 1280, 720));

        for fmt in [10, 24, 28, 29, 87, 91] {
            let mut d = base;
            d.format = fmt;
            assert!(
                is_eligible_desc(&d, 0x1234, 1280, 720),
                "format {fmt} should be eligible"
            );
        }
        let mut bad_fmt = base;
        bad_fmt.format = 2; // R32G32B32A32_FLOAT
        assert!(!is_eligible_desc(&bad_fmt, 0x1234, 1280, 720));

        assert!(!is_eligible_desc(&base, 0, 1280, 720), "null hwnd rejected");
        assert!(
            !is_eligible_desc(&base, 0x1234, 0, 720),
            "zero width rejected"
        );
        assert!(
            !is_eligible_desc(&base, 0x1234, 1280, MAX_DIMENSION + 1),
            "oversized rejected"
        );

        let mut msaa = base;
        msaa.sample_count = 4;
        assert!(!is_eligible_desc(&msaa, 0x1234, 1280, 720));

        let mut stereo = base;
        stereo.stereo = 1;
        assert!(!is_eligible_desc(&stereo, 0x1234, 1280, 720));

        let mut legacy_effect = base;
        legacy_effect.swap_effect = 0; // DISCARD (bitblt)
        assert!(!is_eligible_desc(&legacy_effect, 0x1234, 1280, 720));

        let mut flip_seq = base;
        flip_seq.swap_effect = DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL;
        assert!(is_eligible_desc(&flip_seq, 0x1234, 1280, 720));

        for (count, ok) in [(1, false), (2, true), (3, true), (4, false)] {
            let mut d = base;
            d.buffer_count = count;
            assert_eq!(
                is_eligible_desc(&d, 0x1234, 1280, 720),
                ok,
                "buffer_count {count}"
            );
        }
    }

    #[test]
    fn slot_rotation_respects_compositor_busy_state() {
        // Compositor not live -> unconditional round-robin.
        assert_eq!(pick_next_slot(0, 3, false, |_| true), Some(1));
        assert_eq!(pick_next_slot(2, 3, false, |_| true), Some(0));
        assert_eq!(pick_next_slot(0, 2, false, |_| true), Some(1));
        assert_eq!(pick_next_slot(1, 2, false, |_| true), Some(0));

        // 3-buffer swapchain with compositor live: skips busy slot and picks free 3rd slot.
        assert_eq!(pick_next_slot(0, 3, true, |s| s == 1), Some(2));
        assert_eq!(pick_next_slot(1, 3, true, |s| s == 2), Some(0));
        assert_eq!(pick_next_slot(0, 3, true, |_| false), Some(1));
        assert_eq!(pick_next_slot(0, 3, true, |_| true), None);

        // 2-buffer swapchain with compositor live: returns None if the other slot is busy.
        assert_eq!(pick_next_slot(0, 2, true, |s| s == 1), None);
        assert_eq!(pick_next_slot(0, 2, true, |s| s == 0), Some(1));
    }

    #[test]
    fn com_vtable_layout_and_slot_offsets() {
        let ptr_sz = std::mem::size_of::<usize>();
        assert_eq!(std::mem::size_of::<SwapChain4Vtbl>(), 41 * ptr_sz);
        assert_eq!(std::mem::offset_of!(VirtualSwapChainCom, vtable), 0);
        assert_eq!(std::mem::offset_of!(SwapChain4Vtbl, query_interface), 0);
        assert_eq!(std::mem::offset_of!(SwapChain4Vtbl, add_ref), ptr_sz);
        assert_eq!(std::mem::offset_of!(SwapChain4Vtbl, release), 2 * ptr_sz);
        assert_eq!(
            std::mem::offset_of!(SwapChain4Vtbl, set_private_data),
            3 * ptr_sz
        );
        assert_eq!(std::mem::offset_of!(SwapChain4Vtbl, get_parent), 6 * ptr_sz);
        assert_eq!(std::mem::offset_of!(SwapChain4Vtbl, get_device), 7 * ptr_sz);
        assert_eq!(std::mem::offset_of!(SwapChain4Vtbl, present), 8 * ptr_sz);
        assert_eq!(std::mem::offset_of!(SwapChain4Vtbl, get_buffer), 9 * ptr_sz);
        assert_eq!(
            std::mem::offset_of!(SwapChain4Vtbl, set_fullscreen_state),
            10 * ptr_sz
        );
        assert_eq!(
            std::mem::offset_of!(SwapChain4Vtbl, get_fullscreen_state),
            11 * ptr_sz
        );
        assert_eq!(std::mem::offset_of!(SwapChain4Vtbl, get_desc), 12 * ptr_sz);
        assert_eq!(
            std::mem::offset_of!(SwapChain4Vtbl, resize_buffers),
            13 * ptr_sz
        );
        assert_eq!(
            std::mem::offset_of!(SwapChain4Vtbl, get_containing_output),
            15 * ptr_sz
        );
        assert_eq!(std::mem::offset_of!(SwapChain4Vtbl, get_desc1), 18 * ptr_sz);
        assert_eq!(std::mem::offset_of!(SwapChain4Vtbl, get_hwnd), 20 * ptr_sz);
        assert_eq!(std::mem::offset_of!(SwapChain4Vtbl, present1), 22 * ptr_sz);
        assert_eq!(
            std::mem::offset_of!(SwapChain4Vtbl, get_frame_latency_waitable_object),
            33 * ptr_sz
        );
        assert_eq!(
            std::mem::offset_of!(SwapChain4Vtbl, get_current_back_buffer_index),
            36 * ptr_sz
        );
        assert_eq!(
            std::mem::offset_of!(SwapChain4Vtbl, check_color_space_support),
            37 * ptr_sz
        );
        assert_eq!(
            std::mem::offset_of!(SwapChain4Vtbl, set_color_space1),
            38 * ptr_sz
        );
        assert_eq!(
            std::mem::offset_of!(SwapChain4Vtbl, resize_buffers1),
            39 * ptr_sz
        );
        assert_eq!(
            std::mem::offset_of!(SwapChain4Vtbl, set_hdr_meta_data),
            40 * ptr_sz
        );
    }

    #[test]
    fn com_refcount_qi_and_private_data_lifecycle() {
        let inner = VirtualSwapChainInner {
            factory: 0,
            device: 0,
            backend: Backend::D3d12 {
                queue: 0,
                ring: None,
                overlay: None,
            },
            hwnd: 0xDEAD_BEEF,
            desc: sample_desc(),
            fs_desc: FullscreenDesc {
                refresh_num: 60,
                refresh_den: 1,
                scanline: 0,
                scaling: 0,
                windowed: 1,
            },
            want_fullscreen: false,
            color_space: COLOR_SPACE_SRGB,
            background_color: [0.0, 0.0, 0.0, 1.0],
            rotation: DXGI_MODE_ROTATION_IDENTITY,
            source_size: (1280, 720),
            max_frame_latency: 1,
            matrix: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            waitable_sem: std::ptr::null_mut(),
            slot_event: std::ptr::null_mut(),
            reported_epoch: 0,
            current_slot: 0,
            present_count: 0,
            last_vsync_at: None,
            private_data: Vec::new(),
        };
        let ptr = Box::into_raw(Box::new(VirtualSwapChainCom {
            vtable: &VTABLE,
            refcount: AtomicU32::new(1),
            inner: Mutex::new("video.virtual_swapchain.test", inner),
        })) as usize;
        register_active(ptr);

        // QueryInterface across all supported swapchain interfaces.
        for iid in [
            IID_IUNKNOWN,
            IID_IDXGIOBJECT,
            IID_IDXGIDEVICESUBOBJECT,
            IID_IDXGISWAPCHAIN,
            IID_IDXGISWAPCHAIN1,
            IID_IDXGISWAPCHAIN2,
            IID_IDXGISWAPCHAIN3,
            IID_IDXGISWAPCHAIN4,
        ] {
            let mut out = 0usize;
            assert_eq!(
                vcall!(ptr, 0, fn(*const Guid, *mut usize) -> i32, &iid, &mut out),
                S_OK
            );
            assert_eq!(out, ptr);
            assert_eq!(vcall!(out, 2, fn() -> u32), 1);
        }
        // Unsupported IID returns E_NOINTERFACE and nulls out pointer.
        let mut bogus = 0x1234usize;
        assert_eq!(
            vcall!(
                ptr,
                0,
                fn(*const Guid, *mut usize) -> i32,
                &IID_ID3D12DEVICE,
                &mut bogus
            ),
            E_NOINTERFACE
        );
        assert_eq!(bogus, 0);

        // Private data set / query size / short buffer / full read / clear.
        let key = Guid(0x11223344, 0x5566, 0x7788, [1, 2, 3, 4, 5, 6, 7, 8]);
        let payload = b"peerparty-vsc";
        assert_eq!(
            vcall!(
                ptr,
                3,
                fn(*const Guid, u32, *const c_void) -> i32,
                &key,
                payload.len() as u32,
                payload.as_ptr().cast()
            ),
            S_OK
        );
        let mut sz = 0u32;
        assert_eq!(
            vcall!(
                ptr,
                5,
                fn(*const Guid, *mut u32, *mut c_void) -> i32,
                &key,
                &mut sz,
                std::ptr::null_mut()
            ),
            S_OK
        );
        assert_eq!(sz as usize, payload.len());
        let mut small = [0u8; 4];
        let mut small_sz = small.len() as u32;
        assert_eq!(
            vcall!(
                ptr,
                5,
                fn(*const Guid, *mut u32, *mut c_void) -> i32,
                &key,
                &mut small_sz,
                small.as_mut_ptr().cast()
            ),
            DXGI_ERROR_MORE_DATA
        );
        assert_eq!(small_sz as usize, payload.len());
        let mut buf = vec![0u8; payload.len()];
        let mut buf_sz = buf.len() as u32;
        assert_eq!(
            vcall!(
                ptr,
                5,
                fn(*const Guid, *mut u32, *mut c_void) -> i32,
                &key,
                &mut buf_sz,
                buf.as_mut_ptr().cast()
            ),
            S_OK
        );
        assert_eq!(buf.as_slice(), payload);
        assert_eq!(
            vcall!(
                ptr,
                3,
                fn(*const Guid, u32, *const c_void) -> i32,
                &key,
                0,
                std::ptr::null()
            ),
            S_OK
        );
        assert_eq!(
            vcall!(
                ptr,
                5,
                fn(*const Guid, *mut u32, *mut c_void) -> i32,
                &key,
                &mut buf_sz,
                std::ptr::null_mut()
            ),
            DXGI_ERROR_NOT_FOUND
        );

        // Metadata round-trips (bg color, rotation, source size, max latency, matrix, hwnd).
        let bg = [0.1f32, 0.2, 0.3, 1.0];
        let mut bg_out = [0.0f32; 4];
        assert_eq!(vcall!(ptr, 25, fn(*const [f32; 4]) -> i32, &bg), S_OK);
        assert_eq!(vcall!(ptr, 26, fn(*mut [f32; 4]) -> i32, &mut bg_out), S_OK);
        assert_eq!(bg_out, bg);

        let mut rot = 0u32;
        assert_eq!(vcall!(ptr, 27, fn(u32) -> i32, 2), S_OK);
        assert_eq!(vcall!(ptr, 28, fn(*mut u32) -> i32, &mut rot), S_OK);
        assert_eq!(rot, 2);

        let (mut sw, mut sh) = (0u32, 0u32);
        assert_eq!(vcall!(ptr, 29, fn(u32, u32) -> i32, 640, 360), S_OK);
        assert_eq!(
            vcall!(ptr, 30, fn(*mut u32, *mut u32) -> i32, &mut sw, &mut sh),
            S_OK
        );
        assert_eq!((sw, sh), (640, 360));

        let mut lat = 0u32;
        assert_eq!(vcall!(ptr, 31, fn(u32) -> i32, 2), S_OK);
        assert_eq!(vcall!(ptr, 32, fn(*mut u32) -> i32, &mut lat), S_OK);
        assert_eq!(lat, 2);

        let mat = [2.0f32, 0.0, 0.0, 2.0, 10.0, 20.0];
        let mut mat_out = [0.0f32; 6];
        assert_eq!(vcall!(ptr, 34, fn(*const [f32; 6]) -> i32, &mat), S_OK);
        assert_eq!(
            vcall!(ptr, 35, fn(*mut [f32; 6]) -> i32, &mut mat_out),
            S_OK
        );
        assert_eq!(mat_out, mat);

        let mut hwnd = 0usize;
        assert_eq!(vcall!(ptr, 20, fn(*mut usize) -> i32, &mut hwnd), S_OK);
        assert_eq!(hwnd, 0xDEAD_BEEF);

        // Final Release destroys the COM object and removes it from ACTIVE.
        assert_eq!(vcall!(ptr, 2, fn() -> u32), 0);
        assert!(!crate::sys::lock(&ACTIVE).contains(&ptr));
    }

    #[test]
    fn d3d12_virtual_swapchain_zero_copy_present_resize_and_waitable() {
        const IID_IDXGIFACTORY4: Guid = Guid(
            0x1bc6ea02,
            0xef36,
            0x464f,
            [0xbf, 0x0c, 0x21, 0xca, 0x39, 0xe5, 0x16, 0x8a],
        );
        const IID_IDXGIADAPTER: Guid = Guid(
            0x2411e7e1,
            0x12ac,
            0x4ccf,
            [0xbd, 0x14, 0x97, 0x98, 0xe8, 0x53, 0x4d, 0xc0],
        );
        const IID_ID3D12DESCRIPTORHEAP: Guid = Guid(
            0x8efb471d,
            0x616c,
            0x4f49,
            [0x90, 0xf7, 0x12, 0x7b, 0xb7, 0x63, 0xfa, 0x51],
        );
        const IID_ID3D12COMMANDALLOCATOR: Guid = Guid(
            0x6102dee4,
            0xaf59,
            0x4b09,
            [0xb9, 0x99, 0xb4, 0x4d, 0x73, 0xf0, 0x9b, 0x24],
        );
        const IID_ID3D12GRAPHICSCOMMANDLIST: Guid = Guid(
            0x5b160d0f,
            0xac1b,
            0x4185,
            [0x8b, 0xa8, 0xb3, 0xae, 0x42, 0xa5, 0xa4, 0x55],
        );

        let _turn = crate::sys::lock(&capture::tests::SERIAL);
        let (_map, name) = capture::tests::session_ring();
        capture::configure(true, Some(&name), None);

        let dxgi = com::load("dxgi.dll");
        type CreateFactory = unsafe extern "system" fn(*const Guid, *mut usize) -> i32;
        let cf: CreateFactory =
            unsafe { std::mem::transmute(com::proc(dxgi, c"CreateDXGIFactory1").unwrap()) };
        let mut factory = 0usize;
        assert!(unsafe { cf(&IID_IDXGIFACTORY1, &mut factory) } >= 0);
        let f4 = com::query(factory, &IID_IDXGIFACTORY4);
        let mut adapter = 0usize;
        assert!(
            vcall!(
                f4,
                27,
                fn(*const Guid, *mut usize) -> i32,
                &IID_IDXGIADAPTER,
                &mut adapter
            ) >= 0
        );
        let d3d12 = com::load("d3d12.dll");
        type Create12 = unsafe extern "system" fn(usize, u32, *const Guid, *mut usize) -> i32;
        let c12: Create12 =
            unsafe { std::mem::transmute(com::proc(d3d12, c"D3D12CreateDevice").unwrap()) };
        let mut dev = 0usize;
        assert!(unsafe { c12(adapter, 0xb000, &IID_ID3D12DEVICE, &mut dev) } >= 0);
        let mut queue = 0usize;
        assert!(
            vcall!(
                dev,
                8,
                fn(*const u32, *const Guid, *mut usize) -> i32,
                [0u32; 4].as_ptr(),
                &IID_ID3D12COMMANDQUEUE,
                &mut queue
            ) >= 0
        );
        let win = com::HiddenWindow::new().unwrap();

        let (w, h) = (32u32, 16u32);
        let desc1 = SwapChainDesc1 {
            width: w,
            height: h,
            format: 87,
            stereo: 0,
            sample_count: 1,
            sample_quality: 0,
            buffer_usage: 0x20,
            buffer_count: 3,
            scaling: 0,
            swap_effect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            alpha_mode: 0,
            flags: DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT,
        };
        let (swap, rw, rh) =
            unsafe { try_create_for_hwnd(factory, queue, win.0 as usize, &desc1, None, true) }
                .expect("virtual DXGI swapchain created on WARP");
        assert_eq!((rw, rh), (w, h));
        assert_eq!(vcall!(swap, 36, fn() -> u32), 0, "starts at backbuffer 0");

        // Waitable object is immediately signaled for frame 0 and is a duplicated handle.
        let wait_h = vcall!(swap, 33, fn() -> HANDLE);
        assert!(!wait_h.is_null());
        // Increasing then decreasing max frame latency drains extra semaphore tokens.
        assert_eq!(vcall!(swap, 31, fn(u32) -> i32, 3), S_OK);
        assert_eq!(vcall!(swap, 31, fn(u32) -> i32, 1), S_OK);
        assert_eq!(unsafe { WaitForSingleObject(wait_h, 100) }, 0);
        // Only 1 token should have been available after draining back to latency 1.
        assert_ne!(unsafe { WaitForSingleObject(wait_h, 0) }, 0);
        unsafe { CloseHandle(wait_h) };

        // DXGI_PRESENT_TEST must not advance backbuffer index or present count.
        assert_eq!(
            vcall!(swap, 8, fn(u32, u32) -> i32, 0, DXGI_PRESENT_TEST),
            S_OK
        );
        assert_eq!(vcall!(swap, 36, fn() -> u32), 0);
        let mut test_cnt = 99u32;
        assert_eq!(vcall!(swap, 17, fn(*mut u32) -> i32, &mut test_cnt), S_OK);
        assert_eq!(test_cnt, 0);

        // Render red directly into GetBuffer(0) and Present(0, 0) with zero CopyResource.
        let mut buf0 = 0usize;
        assert_eq!(
            vcall!(
                swap,
                9,
                fn(u32, *const Guid, *mut usize) -> i32,
                0,
                &IID_ID3D12RESOURCE,
                &mut buf0
            ),
            S_OK
        );
        assert_ne!(buf0, 0);

        let mut rtv_heap = 0usize;
        assert!(
            vcall!(
                dev,
                14,
                fn(*const u32, *const Guid, *mut usize) -> i32,
                [2u32, 1, 0, 0].as_ptr(),
                &IID_ID3D12DESCRIPTORHEAP,
                &mut rtv_heap
            ) >= 0
        );
        let mut rtv_handle = 0usize;
        vcall!(rtv_heap, 9, fn(*mut usize) -> *mut usize, &mut rtv_handle);
        vcall!(dev, 20, fn(usize, usize, usize) -> (), buf0, 0, rtv_handle);

        let (mut alloc, mut list) = (0usize, 0usize);
        assert!(
            vcall!(
                dev,
                9,
                fn(u32, *const Guid, *mut usize) -> i32,
                0,
                &IID_ID3D12COMMANDALLOCATOR,
                &mut alloc
            ) >= 0
        );
        assert!(
            vcall!(
                dev,
                12,
                fn(u32, u32, usize, usize, *const Guid, *mut usize) -> i32,
                0,
                0,
                alloc,
                0,
                &IID_ID3D12GRAPHICSCOMMANDLIST,
                &mut list
            ) >= 0
        );
        #[repr(C)]
        struct Barrier {
            kind: u32,
            flags: u32,
            resource: usize,
            subresource: u32,
            before: u32,
            after: u32,
        }
        let to_rt = Barrier {
            kind: 0,
            flags: 0,
            resource: buf0,
            subresource: 0xffff_ffff,
            before: 0,
            after: 0x4,
        };
        let to_present = Barrier {
            kind: 0,
            flags: 0,
            resource: buf0,
            subresource: 0xffff_ffff,
            before: 0x4,
            after: 0,
        };
        vcall!(list, 26, fn(u32, *const Barrier) -> (), 1, &to_rt);
        vcall!(
            list,
            48,
            fn(usize, *const f32, u32, usize) -> (),
            rtv_handle,
            [1.0f32, 0.0, 0.0, 1.0].as_ptr(),
            0,
            0
        );
        vcall!(list, 26, fn(u32, *const Barrier) -> (), 1, &to_present);
        assert!(vcall!(list, 9, fn() -> i32) >= 0);
        vcall!(queue, 10, fn(u32, *const usize) -> (), 1, &list);

        assert_eq!(vcall!(swap, 8, fn(u32, u32) -> i32, 0, 0), S_OK);
        assert_eq!(vcall!(swap, 36, fn() -> u32), 1, "rotated to backbuffer 1");
        let mut present_cnt = 0u32;
        assert_eq!(
            vcall!(swap, 17, fn(*mut u32) -> i32, &mut present_cnt),
            S_OK
        );
        assert_eq!(present_cnt, 1);

        let pub_frame = capture::published().expect("zero-copy frame published");
        assert_eq!((pub_frame.slot, pub_frame.ready), (0, 1));

        // Open the shared backbuffer + content fence on a separate D3D11 WARP device.
        let (tex_handle, fence_handle) = {
            let com_ref = unsafe { &*(swap as *const VirtualSwapChainCom) };
            let inner = crate::sys::lock(&com_ref.inner);
            let Backend::D3d12 {
                ring: Some(ring), ..
            } = &inner.backend
            else {
                panic!("expected D3D12 backend");
            };
            (ring.handles[0], ring.handles[SLOTS])
        };
        let d3d11_mod = com::load("d3d11.dll");
        type Create11 = unsafe extern "system" fn(
            usize,
            u32,
            usize,
            u32,
            *const u32,
            u32,
            u32,
            *mut usize,
            *mut u32,
            *mut usize,
        ) -> i32;
        let c11: Create11 =
            unsafe { std::mem::transmute(com::proc(d3d11_mod, c"D3D11CreateDevice").unwrap()) };
        let (mut d11, mut d11_ctx, mut fl) = (0usize, 0usize, 0u32);
        assert!(
            unsafe {
                c11(
                    0,
                    5,
                    0,
                    0x20,
                    std::ptr::null(),
                    0,
                    7,
                    &mut d11,
                    &mut fl,
                    &mut d11_ctx,
                )
            } >= 0
        );
        let dev1 = com::query(d11, &com::IID_ID3D11DEVICE1);
        let mut opened_tex = 0usize;
        let hr = vcall!(
            dev1,
            48,
            fn(HANDLE, *const Guid, *mut usize) -> i32,
            tex_handle,
            &com::IID_ID3D11TEXTURE2D,
            &mut opened_tex
        );
        assert!(hr >= 0 && opened_tex != 0, "OpenSharedResource1 {hr:#x}");
        let dev5 = com::query(d11, &com::IID_ID3D11DEVICE5);
        let mut opened_fence = 0usize;
        assert!(
            vcall!(
                dev5,
                67,
                fn(HANDLE, *const Guid, *mut usize) -> i32,
                fence_handle,
                &com::IID_ID3D11FENCE,
                &mut opened_fence
            ) >= 0
        );
        let start = Instant::now();
        while vcall!(opened_fence, 8, fn() -> u64) < pub_frame.ready
            && start.elapsed().as_secs() < 5
        {
            std::thread::yield_now();
        }
        assert!(vcall!(opened_fence, 8, fn() -> u64) >= pub_frame.ready);
        let px = super::super::d3d11::read_pixels(d11, d11_ctx, opened_tex, w, h);
        assert_eq!(
            px[(h / 2 * w + w / 2) as usize] & 0x00ff_ffff,
            0xff0000,
            "zero-copy red pixel arrived"
        );

        // ResizeBuffers resets slot to 0 and updates dimensions/format.
        release(buf0);
        assert_eq!(
            vcall!(
                swap,
                13,
                fn(u32, u32, u32, u32, u32) -> i32,
                3,
                64,
                32,
                24,
                0
            ),
            S_OK
        );
        assert_eq!(vcall!(swap, 36, fn() -> u32), 0);
        let mut got_desc = SwapChainDesc1::default();
        assert_eq!(
            vcall!(swap, 18, fn(*mut SwapChainDesc1) -> i32, &mut got_desc),
            S_OK
        );
        assert_eq!(
            (got_desc.width, got_desc.height, got_desc.format),
            (64, 32, 24)
        );

        // HDR10 color space check & set on R10G10B10A2_UNORM (24).
        let mut cs_support = 0u32;
        assert_eq!(
            vcall!(
                swap,
                37,
                fn(u32, *mut u32) -> i32,
                COLOR_SPACE_HDR10,
                &mut cs_support
            ),
            S_OK
        );
        assert_eq!(cs_support, DXGI_SWAP_CHAIN_COLOR_SPACE_SUPPORT_FLAG_PRESENT);
        assert_eq!(vcall!(swap, 38, fn(u32) -> i32, COLOR_SPACE_HDR10), S_OK);

        // Resizing from HDR10 (24) to SDR (87) resets color_space to sRGB, and to fp16 (10)
        // resets to scRGB; zero buffer_count/format preserves current values.
        assert_eq!(
            vcall!(
                swap,
                13,
                fn(u32, u32, u32, u32, u32) -> i32,
                0,
                64,
                32,
                87,
                0
            ),
            S_OK
        );
        {
            let com_ref = unsafe { &*(swap as *const VirtualSwapChainCom) };
            let inner = crate::sys::lock(&com_ref.inner);
            assert_eq!(inner.color_space, COLOR_SPACE_SRGB);
            assert_eq!(inner.desc.buffer_count, 3);
        }
        assert_eq!(
            vcall!(
                swap,
                13,
                fn(u32, u32, u32, u32, u32) -> i32,
                0,
                64,
                32,
                10,
                0
            ),
            S_OK
        );
        {
            let com_ref = unsafe { &*(swap as *const VirtualSwapChainCom) };
            let inner = crate::sys::lock(&com_ref.inner);
            assert_eq!(inner.color_space, COLOR_SPACE_SCRGB);
        }
        assert_eq!(
            vcall!(
                swap,
                13,
                fn(u32, u32, u32, u32, u32) -> i32,
                0,
                64,
                32,
                0,
                0
            ),
            S_OK
        );
        {
            let com_ref = unsafe { &*(swap as *const VirtualSwapChainCom) };
            let inner = crate::sys::lock(&com_ref.inner);
            assert_eq!(inner.desc.format, 10);
            assert_eq!(inner.color_space, COLOR_SPACE_SCRGB);
        }

        // Fullscreen state round-trip.
        assert_eq!(vcall!(swap, 10, fn(i32, usize) -> i32, 1, 0), S_OK);
        let mut is_fs = 0i32;
        assert_eq!(
            vcall!(
                swap,
                11,
                fn(*mut i32, *mut usize) -> i32,
                &mut is_fs,
                std::ptr::null_mut()
            ),
            S_OK
        );
        assert_eq!(is_fs, 1);

        capture::configure(false, None, None);
        for o in [
            opened_fence,
            dev5,
            opened_tex,
            dev1,
            d11_ctx,
            d11,
            list,
            alloc,
            rtv_heap,
            swap,
            queue,
            dev,
            adapter,
            f4,
            factory,
        ] {
            release(o);
        }
    }

    #[test]
    fn eligibility_checks_d3d11_formats_bitblt_and_cached_slot_rotation() {
        for fmt in [10, 24, 28, 29, 87, 91] {
            assert!(
                is_supported_d3d11_format(fmt),
                "D3D11 format {fmt} should be eligible"
            );
        }
        for fmt in [0, 2] {
            assert!(
                !is_supported_d3d11_format(fmt),
                "D3D11 format {fmt} should fall back"
            );
        }

        // D3D11 allows BitBlt DISCARD/SEQUENTIAL with buffer_count 1..=SLOTS and _SRGB formats,
        // while D3D12 still strictly requires flip-model with buffer_count 2..=SLOTS.
        let base = sample_desc();
        for effect in [DXGI_SWAP_EFFECT_DISCARD, DXGI_SWAP_EFFECT_SEQUENTIAL] {
            for (count, d11_ok) in [(0, false), (1, true), (2, true), (3, true), (4, false)] {
                for fmt in [28, 29, 87, 91] {
                    let mut d = base;
                    d.swap_effect = effect;
                    d.buffer_count = count;
                    d.format = fmt;
                    assert!(
                        !is_eligible_desc(&d, 0x1234, 1280, 720),
                        "D3D12 rejects BitBlt effect={effect}"
                    );
                    assert_eq!(
                        is_eligible_d3d11_desc(&d, 0x1234, 1280, 720),
                        d11_ok,
                        "D3D11 BitBlt effect={effect} count={count} fmt={fmt}"
                    );
                }
            }
        }
        // Flip-model on D3D11 still requires >= 2 buffers (matches DXGI spec).
        for effect in [
            DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
            DXGI_SWAP_EFFECT_FLIP_DISCARD,
        ] {
            let mut d = base;
            d.swap_effect = effect;
            d.buffer_count = 1;
            assert!(!is_eligible_d3d11_desc(&d, 0x1234, 1280, 720));
            d.buffer_count = 2;
            assert!(is_eligible_d3d11_desc(&d, 0x1234, 1280, 720));
        }
        let mut unknown_effect = base;
        unknown_effect.swap_effect = 2;
        assert!(!is_eligible_d3d11_desc(&unknown_effect, 0x1234, 1280, 720));

        // Copy-out and zero-copy rotation pool rules for D3D11 swap effects.
        assert!(!d3d11_needs_copy_out(DXGI_SWAP_EFFECT_DISCARD, true));
        assert!(d3d11_needs_copy_out(DXGI_SWAP_EFFECT_DISCARD, false));
        assert!(
            d3d11_needs_copy_out(DXGI_SWAP_EFFECT_SEQUENTIAL, true),
            "SEQUENTIAL always copies out to preserve buffer 0"
        );
        assert!(d3d11_needs_copy_out(DXGI_SWAP_EFFECT_SEQUENTIAL, false));
        assert!(!d3d11_needs_copy_out(DXGI_SWAP_EFFECT_FLIP_DISCARD, true));
        assert!(d3d11_needs_copy_out(DXGI_SWAP_EFFECT_FLIP_DISCARD, false));
        assert!(!d3d11_needs_copy_out(
            DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
            true
        ));
        assert!(d3d11_needs_copy_out(
            DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
            false
        ));
        assert_eq!(d3d11_zero_copy_pool(DXGI_SWAP_EFFECT_DISCARD, 1), SLOTS);
        assert_eq!(d3d11_zero_copy_pool(DXGI_SWAP_EFFECT_DISCARD, 2), SLOTS);
        assert_eq!(d3d11_zero_copy_pool(DXGI_SWAP_EFFECT_FLIP_DISCARD, 2), 2);
        assert_eq!(d3d11_zero_copy_pool(DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, 3), 3);

        // Excluding cached slot 0 in a 3-slot ring ping-pongs strictly between slots 1 and 2.
        assert_eq!(
            pick_next_slot_excluding(0, SLOTS, Some(0), false, |_| false),
            Some(1)
        );
        assert_eq!(
            pick_next_slot_excluding(1, SLOTS, Some(0), false, |_| false),
            Some(2)
        );
        assert_eq!(
            pick_next_slot_excluding(2, SLOTS, Some(0), false, |_| false),
            Some(1)
        );
        assert_eq!(
            pick_next_slot_excluding(1, SLOTS, Some(0), true, |s| s == 2),
            None
        );
        assert_eq!(
            pick_next_slot_excluding(1, SLOTS, Some(0), true, |s| s == 0),
            Some(2)
        );

        // DXGI_USAGE_UNORDERED_ACCESS is 1 << (6 + 4) = 0x400 (0x80 is DXGI_USAGE_SHARED).
        assert_eq!(DXGI_USAGE_UNORDERED_ACCESS, 0x400);

        // Cached-RTV copy target avoids excluded slot and busy compositor slots.
        assert_eq!(pick_cached_copy_slot(1, 0, true, |_| false), 1);
        assert_eq!(pick_cached_copy_slot(1, 0, true, |s| s == 1), 2);
        assert_eq!(pick_cached_copy_slot(0, 0, true, |s| s == 1), 2);
        assert_eq!(pick_cached_copy_slot(2, 2, false, |_| false), 0);
        assert_eq!(pick_cached_copy_slot(1, 0, true, |_| true), 1);
    }

    #[test]
    fn d3d11_virtual_swapchain_zero_copy_present_resize_and_cross_device_open() {
        const IID_ID3D11RESOURCE: Guid = Guid(
            0xdc8e63f3,
            0xd12b,
            0x4952,
            [0xb4, 0x7b, 0x5e, 0x45, 0x02, 0x6a, 0x86, 0x2d],
        );
        const IID_IDXGISURFACE: Guid = Guid(
            0xcafcb56c,
            0x6ac3,
            0x4889,
            [0xbf, 0x47, 0x9e, 0x23, 0xbb, 0xd2, 0x60, 0xec],
        );
        const IID_IDXGISURFACE1: Guid = Guid(
            0x4ae63092,
            0x6327,
            0x4c1b,
            [0x80, 0xae, 0xbf, 0xe1, 0x2e, 0xa3, 0x2b, 0x86],
        );

        let _turn = crate::sys::lock(&capture::tests::SERIAL);
        let (_map, name) = capture::tests::session_ring();
        capture::configure(true, Some(&name), None);

        let dxgi = com::load("dxgi.dll");
        type CreateFactory = unsafe extern "system" fn(*const Guid, *mut usize) -> i32;
        let cf: CreateFactory =
            unsafe { std::mem::transmute(com::proc(dxgi, c"CreateDXGIFactory1").unwrap()) };
        let mut factory = 0usize;
        assert!(unsafe { cf(&IID_IDXGIFACTORY1, &mut factory) } >= 0);

        let d3d11_mod = com::load("d3d11.dll");
        type Create11 = unsafe extern "system" fn(
            usize,
            u32,
            usize,
            u32,
            *const u32,
            u32,
            u32,
            *mut usize,
            *mut u32,
            *mut usize,
        ) -> i32;
        let c11: Create11 =
            unsafe { std::mem::transmute(com::proc(d3d11_mod, c"D3D11CreateDevice").unwrap()) };
        let (mut dev, mut ctx, mut fl) = (0usize, 0usize, 0u32);
        assert!(
            unsafe {
                c11(
                    0,
                    5,
                    0,
                    0x20,
                    std::ptr::null(),
                    0,
                    7,
                    &mut dev,
                    &mut fl,
                    &mut ctx,
                )
            } >= 0
        );
        let win = com::HiddenWindow::new().unwrap();
        let hwnd = win.0 as usize;

        // Flip-model MSAA and unsupported MSAA sample quality must fall back cleanly (return None).
        let flip_msaa_desc = SwapChainDesc {
            width: 32,
            height: 16,
            refresh_num: 60,
            refresh_den: 1,
            format: 87,
            scanline: 0,
            scaling: 0,
            sample_count: 4,
            sample_quality: 0,
            usage: 0x20,
            buffer_count: 2,
            window: hwnd,
            windowed: 1,
            effect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            flags: 0,
        };
        assert!(unsafe { try_create_swap_chain(factory, dev, &flip_msaa_desc, true) }.is_none());
        let bad_msaa_quality = SwapChainDesc {
            effect: DXGI_SWAP_EFFECT_DISCARD,
            sample_quality: 999,
            ..flip_msaa_desc
        };
        assert!(unsafe { try_create_swap_chain(factory, dev, &bad_msaa_quality, true) }.is_none());

        let (w, h) = (32u32, 16u32);
        let desc1 = SwapChainDesc1 {
            width: w,
            height: h,
            format: 87,
            stereo: 0,
            sample_count: 1,
            sample_quality: 0,
            buffer_usage: 0x20 | DXGI_USAGE_UNORDERED_ACCESS,
            buffer_count: 3,
            scaling: 0,
            swap_effect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            alpha_mode: 0,
            flags: DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT,
        };
        let (swap, rw, rh) = unsafe { try_create_for_hwnd(factory, dev, hwnd, &desc1, None, true) }
            .expect("D3D11 virtual DXGI swapchain created on WARP");
        assert_eq!((rw, rh), (w, h));
        assert_eq!(vcall!(swap, 36, fn() -> u32), 0, "starts at backbuffer 0");

        // GetDevice returns the underlying ID3D11Device.
        let mut got_dev = 0usize;
        assert_eq!(
            vcall!(
                swap,
                7,
                fn(*const Guid, *mut usize) -> i32,
                &IID_ID3D11DEVICE,
                &mut got_dev
            ),
            S_OK
        );
        assert_eq!(got_dev, dev);
        release(got_dev);

        // D3D11 flip-model rejects GetBuffer(i) for i > 0.
        let mut bad_buf = 0usize;
        assert_eq!(
            vcall!(
                swap,
                9,
                fn(u32, *const Guid, *mut usize) -> i32,
                1,
                &com::IID_ID3D11TEXTURE2D,
                &mut bad_buf
            ),
            DXGI_ERROR_INVALID_CALL
        );
        assert_eq!(bad_buf, 0);

        // GetBuffer(0) supports ID3D11Texture2D, ID3D11Resource, IDXGISurface, IDXGISurface1, IUnknown.
        for iid in [
            IID_ID3D11RESOURCE,
            IID_IDXGISURFACE,
            IID_IDXGISURFACE1,
            IID_IUNKNOWN,
        ] {
            let mut iface = 0usize;
            assert_eq!(
                vcall!(
                    swap,
                    9,
                    fn(u32, *const Guid, *mut usize) -> i32,
                    0,
                    &iid,
                    &mut iface
                ),
                S_OK
            );
            assert_ne!(iface, 0);
            release(iface);
        }

        // Frame 0 (zero-copy): clear GetBuffer(0) to red and Present(0, 0); verify UAV binding.
        let mut buf0 = 0usize;
        assert_eq!(
            vcall!(
                swap,
                9,
                fn(u32, *const Guid, *mut usize) -> i32,
                0,
                &com::IID_ID3D11TEXTURE2D,
                &mut buf0
            ),
            S_OK
        );
        assert_ne!(buf0, 0);
        let mut uav0 = 0usize;
        assert!(
            vcall!(
                dev,
                8,
                fn(usize, usize, *mut usize) -> i32,
                buf0,
                0,
                &mut uav0
            ) >= 0,
            "DXGI_USAGE_UNORDERED_ACCESS (0x400) enables UAV creation"
        );
        assert_ne!(uav0, 0);
        release(uav0);
        let mut rtv0 = 0usize;
        assert!(
            vcall!(
                dev,
                9,
                fn(usize, usize, *mut usize) -> i32,
                buf0,
                0,
                &mut rtv0
            ) >= 0
        );
        vcall!(
            ctx,
            50,
            fn(usize, *const f32) -> (),
            rtv0,
            [1.0f32, 0.0, 0.0, 1.0].as_ptr()
        );

        assert_eq!(vcall!(swap, 8, fn(u32, u32) -> i32, 0, 0), S_OK);
        assert_eq!(vcall!(swap, 36, fn() -> u32), 1, "rotated to backbuffer 1");
        let mut present_cnt = 0u32;
        assert_eq!(
            vcall!(swap, 17, fn(*mut u32) -> i32, &mut present_cnt),
            S_OK
        );
        assert_eq!(present_cnt, 1);

        let pub0 = capture::published().expect("zero-copy D3D11 frame published");
        assert_eq!((pub0.slot, pub0.ready), (0, 1));

        // Open shared textures 0 & 1 and shared content fence on a second WARP D3D11 device.
        let (h_tex0, h_tex1, h_fence) = {
            let com_ref = unsafe { &*(swap as *const VirtualSwapChainCom) };
            let inner = crate::sys::lock(&com_ref.inner);
            let Backend::D3d11 {
                ring: Some(ring), ..
            } = &inner.backend
            else {
                panic!("expected D3D11 backend");
            };
            (ring.handles[0], ring.handles[1], ring.handles[SLOTS])
        };
        let (mut d2, mut d2_ctx, mut fl2) = (0usize, 0usize, 0u32);
        assert!(
            unsafe {
                c11(
                    0,
                    5,
                    0,
                    0x20,
                    std::ptr::null(),
                    0,
                    7,
                    &mut d2,
                    &mut fl2,
                    &mut d2_ctx,
                )
            } >= 0
        );
        let dev1 = com::query(d2, &com::IID_ID3D11DEVICE1);
        let dev5 = com::query(d2, &IID_ID3D11DEVICE5);
        let (mut opened_tex0, mut opened_tex1, mut opened_fence) = (0usize, 0usize, 0usize);
        assert!(
            vcall!(
                dev1,
                48,
                fn(HANDLE, *const Guid, *mut usize) -> i32,
                h_tex0,
                &com::IID_ID3D11TEXTURE2D,
                &mut opened_tex0
            ) >= 0
        );
        assert!(
            vcall!(
                dev1,
                48,
                fn(HANDLE, *const Guid, *mut usize) -> i32,
                h_tex1,
                &com::IID_ID3D11TEXTURE2D,
                &mut opened_tex1
            ) >= 0
        );
        assert!(
            vcall!(
                dev5,
                67,
                fn(HANDLE, *const Guid, *mut usize) -> i32,
                h_fence,
                &IID_ID3D11FENCE,
                &mut opened_fence
            ) >= 0
        );

        let start = Instant::now();
        while vcall!(opened_fence, 8, fn() -> u64) < pub0.ready && start.elapsed().as_secs() < 5 {
            std::thread::yield_now();
        }
        assert!(vcall!(opened_fence, 8, fn() -> u64) >= pub0.ready);
        let px0 = d3d11::read_pixels(d2, d2_ctx, opened_tex0, w, h);
        assert_eq!(
            px0[(h / 2 * w + w / 2) as usize] & 0x00ff_ffff,
            0xff0000,
            "zero-copy red pixel arrived"
        );

        // Frame 1 (cached RTV without calling GetBuffer(0) again): clear cached rtv0 to green and Present.
        vcall!(
            ctx,
            50,
            fn(usize, *const f32) -> (),
            rtv0,
            [0.0f32, 1.0, 0.0, 1.0].as_ptr()
        );
        assert_eq!(vcall!(swap, 8, fn(u32, u32) -> i32, 0, 0), S_OK);
        let pub1 = capture::published().expect("cached-RTV D3D11 frame published");
        assert_eq!((pub1.slot, pub1.ready), (1, 2));

        let start = Instant::now();
        while vcall!(opened_fence, 8, fn() -> u64) < pub1.ready && start.elapsed().as_secs() < 5 {
            std::thread::yield_now();
        }
        assert!(vcall!(opened_fence, 8, fn() -> u64) >= pub1.ready);
        let px1 = d3d11::read_pixels(d2, d2_ctx, opened_tex1, w, h);
        assert_eq!(
            px1[(h / 2 * w + w / 2) as usize] & 0x00ff_ffff,
            0x00ff00,
            "cached-RTV green pixel arrived"
        );

        // ResizeBuffers rejects unsupported D3D11 format without disturbing existing state.
        release(rtv0);
        release(buf0);
        assert_eq!(
            vcall!(
                swap,
                13,
                fn(u32, u32, u32, u32, u32) -> i32,
                3,
                64,
                32,
                2,
                0
            ),
            DXGI_ERROR_INVALID_CALL
        );
        // Valid ResizeBuffers to 2 buffers updates dimensions/format and resets slot to 0.
        assert_eq!(
            vcall!(
                swap,
                13,
                fn(u32, u32, u32, u32, u32) -> i32,
                2,
                64,
                32,
                24,
                0
            ),
            S_OK
        );
        assert_eq!(vcall!(swap, 36, fn() -> u32), 0);
        let mut got_desc = SwapChainDesc1::default();
        assert_eq!(
            vcall!(swap, 18, fn(*mut SwapChainDesc1) -> i32, &mut got_desc),
            S_OK
        );
        assert_eq!(
            (
                got_desc.width,
                got_desc.height,
                got_desc.format,
                got_desc.buffer_count
            ),
            (64, 32, 24, 2)
        );

        // Cached-RTV presents on a 2-buffer swapchain ping-pong ring slots 1 & 2 while
        // keeping GetCurrentBackBufferIndex() strictly in 0..2.
        let mut buf_r = 0usize;
        assert_eq!(
            vcall!(
                swap,
                9,
                fn(u32, *const Guid, *mut usize) -> i32,
                0,
                &com::IID_ID3D11TEXTURE2D,
                &mut buf_r
            ),
            S_OK
        );
        release(buf_r);
        assert_eq!(vcall!(swap, 8, fn(u32, u32) -> i32, 0, 0), S_OK);
        assert_eq!(vcall!(swap, 36, fn() -> u32), 1);
        assert_eq!(capture::published().unwrap().slot, 0);
        assert_eq!(vcall!(swap, 8, fn(u32, u32) -> i32, 0, 0), S_OK);
        assert_eq!(
            vcall!(swap, 36, fn() -> u32),
            0,
            "2-buffer index wraps to 0"
        );
        assert_eq!(capture::published().unwrap().slot, 1);
        assert_eq!(vcall!(swap, 8, fn(u32, u32) -> i32, 0, 0), S_OK);
        assert_eq!(
            vcall!(swap, 36, fn() -> u32),
            1,
            "2-buffer index stays in 0..2"
        );
        assert_eq!(capture::published().unwrap().slot, 2);

        // window_destroyed cleanly releases D3D11 GPU resources.
        assert!(window_destroyed(hwnd));
        {
            let com_ref = unsafe { &*(swap as *const VirtualSwapChainCom) };
            let inner = crate::sys::lock(&com_ref.inner);
            assert!(matches!(
                inner.backend,
                Backend::D3d11 {
                    ring: None,
                    overlay: None,
                    ..
                }
            ));
        }

        capture::configure(false, None, None);
        for o in [
            opened_fence,
            opened_tex1,
            opened_tex0,
            dev5,
            dev1,
            d2_ctx,
            d2,
            swap,
            ctx,
            dev,
            factory,
        ] {
            release(o);
        }
    }

    #[test]
    fn d3d11_bitblt_discard_single_buffer_and_srgb_virtual_swapchain() {
        let _turn = crate::sys::lock(&capture::tests::SERIAL);
        let (_map, name) = capture::tests::session_ring();
        capture::configure(true, Some(&name), None);

        let dxgi = com::load("dxgi.dll");
        type CreateFactory = unsafe extern "system" fn(*const Guid, *mut usize) -> i32;
        let cf: CreateFactory =
            unsafe { std::mem::transmute(com::proc(dxgi, c"CreateDXGIFactory1").unwrap()) };
        let mut factory = 0usize;
        assert!(unsafe { cf(&IID_IDXGIFACTORY1, &mut factory) } >= 0);

        let d3d11_mod = com::load("d3d11.dll");
        type Create11 = unsafe extern "system" fn(
            usize,
            u32,
            usize,
            u32,
            *const u32,
            u32,
            u32,
            *mut usize,
            *mut u32,
            *mut usize,
        ) -> i32;
        let c11: Create11 =
            unsafe { std::mem::transmute(com::proc(d3d11_mod, c"D3D11CreateDevice").unwrap()) };
        let (mut dev, mut ctx, mut fl) = (0usize, 0usize, 0u32);
        assert!(
            unsafe {
                c11(
                    0,
                    5,
                    0,
                    0x20,
                    std::ptr::null(),
                    0,
                    7,
                    &mut dev,
                    &mut fl,
                    &mut ctx,
                )
            } >= 0
        );
        let win = com::HiddenWindow::new().unwrap();
        let hwnd = win.0 as usize;

        let (w, h) = (32u32, 16u32);
        let desc = SwapChainDesc {
            width: w,
            height: h,
            refresh_num: 60,
            refresh_den: 1,
            format: 91, // DXGI_FORMAT_B8G8R8A8_UNORM_SRGB
            scanline: 0,
            scaling: 0,
            sample_count: 1,
            sample_quality: 0,
            usage: 0x20,
            buffer_count: 1,
            window: hwnd,
            windowed: 1,
            effect: DXGI_SWAP_EFFECT_DISCARD,
            flags: 0,
        };
        let (swap, rw, rh) = unsafe { try_create_swap_chain(factory, dev, &desc, true) }.expect(
            "D3D11 BitBlt DISCARD + buffer_count=1 + _SRGB virtual swapchain created on WARP",
        );
        assert_eq!((rw, rh), (w, h));
        assert_eq!(vcall!(swap, 36, fn() -> u32), 0);

        // GetDesc and GetDesc1 both reflect buffer_count=1, format=91, effect=DISCARD.
        let mut got_desc: SwapChainDesc = unsafe { std::mem::zeroed() };
        assert_eq!(
            vcall!(swap, 12, fn(*mut SwapChainDesc) -> i32, &mut got_desc),
            S_OK
        );
        assert_eq!(
            (got_desc.buffer_count, got_desc.format, got_desc.effect),
            (1, 91, DXGI_SWAP_EFFECT_DISCARD)
        );
        let mut got_desc1 = SwapChainDesc1::default();
        assert_eq!(
            vcall!(swap, 18, fn(*mut SwapChainDesc1) -> i32, &mut got_desc1),
            S_OK
        );
        assert_eq!(
            (
                got_desc1.buffer_count,
                got_desc1.format,
                got_desc1.swap_effect
            ),
            (1, 91, DXGI_SWAP_EFFECT_DISCARD)
        );

        // GetBuffer(1) is rejected; GetBuffer(0) returns a typed _SRGB texture supporting CreateRenderTargetView(tex, NULL).
        let mut bad_buf = 0usize;
        assert_eq!(
            vcall!(
                swap,
                9,
                fn(u32, *const Guid, *mut usize) -> i32,
                1,
                &com::IID_ID3D11TEXTURE2D,
                &mut bad_buf
            ),
            DXGI_ERROR_INVALID_CALL
        );
        let mut buf0 = 0usize;
        assert_eq!(
            vcall!(
                swap,
                9,
                fn(u32, *const Guid, *mut usize) -> i32,
                0,
                &com::IID_ID3D11TEXTURE2D,
                &mut buf0
            ),
            S_OK
        );
        let mut rtv0 = 0usize;
        assert!(
            vcall!(
                dev,
                9,
                fn(usize, usize, *mut usize) -> i32,
                buf0,
                0,
                &mut rtv0
            ) >= 0,
            "default RTV on typed _SRGB texture"
        );
        // Linear 0.21586 hardware-encodes to sRGB 0x80.
        vcall!(
            ctx,
            50,
            fn(usize, *const f32) -> (),
            rtv0,
            [0.215_86f32, 0.0, 0.0, 1.0].as_ptr()
        );
        assert_eq!(vcall!(swap, 8, fn(u32, u32) -> i32, 0, 0), S_OK);
        assert_eq!(
            vcall!(swap, 36, fn() -> u32),
            0,
            "BitBlt GetCurrentBackBufferIndex stays 0"
        );
        let pub0 = capture::published().expect("frame 0 published");
        assert_eq!((pub0.slot, pub0.ready), (0, 1));

        // Second frame calling GetBuffer(0) rotates zero-copy to ring slot 1 while index stays 0.
        release(rtv0);
        release(buf0);
        let mut buf1 = 0usize;
        assert_eq!(
            vcall!(
                swap,
                9,
                fn(u32, *const Guid, *mut usize) -> i32,
                0,
                &com::IID_ID3D11TEXTURE2D,
                &mut buf1
            ),
            S_OK
        );
        assert_ne!(buf1, 0);
        let mut rtv1 = 0usize;
        assert!(
            vcall!(
                dev,
                9,
                fn(usize, usize, *mut usize) -> i32,
                buf1,
                0,
                &mut rtv1
            ) >= 0
        );
        vcall!(
            ctx,
            50,
            fn(usize, *const f32) -> (),
            rtv1,
            [0.0f32, 0.215_86, 0.0, 1.0].as_ptr()
        );
        assert_eq!(vcall!(swap, 8, fn(u32, u32) -> i32, 0, 0), S_OK);
        assert_eq!(
            vcall!(swap, 36, fn() -> u32),
            0,
            "BitBlt GetCurrentBackBufferIndex stays 0"
        );
        let pub1 = capture::published().expect("frame 1 published");
        assert_eq!((pub1.slot, pub1.ready), (1, 2));

        // Cross-device open verifies typed _SRGB SRV succeeds and hardware sRGB encoding wrote ~0x80.
        let (h_tex0, h_fence) = {
            let com_ref = unsafe { &*(swap as *const VirtualSwapChainCom) };
            let inner = crate::sys::lock(&com_ref.inner);
            let Backend::D3d11 {
                ring: Some(ring), ..
            } = &inner.backend
            else {
                panic!("expected D3D11 backend");
            };
            (ring.handles[0], ring.handles[SLOTS])
        };
        let (mut d2, mut d2_ctx, mut fl2) = (0usize, 0usize, 0u32);
        assert!(
            unsafe {
                c11(
                    0,
                    5,
                    0,
                    0x20,
                    std::ptr::null(),
                    0,
                    7,
                    &mut d2,
                    &mut fl2,
                    &mut d2_ctx,
                )
            } >= 0
        );
        let dev1 = com::query(d2, &com::IID_ID3D11DEVICE1);
        let dev5 = com::query(d2, &IID_ID3D11DEVICE5);
        let (mut opened_tex0, mut opened_fence) = (0usize, 0usize);
        assert!(
            vcall!(
                dev1,
                48,
                fn(HANDLE, *const Guid, *mut usize) -> i32,
                h_tex0,
                &com::IID_ID3D11TEXTURE2D,
                &mut opened_tex0
            ) >= 0
        );
        assert!(
            vcall!(
                dev5,
                67,
                fn(HANDLE, *const Guid, *mut usize) -> i32,
                h_fence,
                &IID_ID3D11FENCE,
                &mut opened_fence
            ) >= 0
        );
        let srv_desc: [u32; 6] = [91, 4, 0, 1, 0, 0];
        let mut srv = 0usize;
        assert!(
            vcall!(
                d2,
                7,
                fn(usize, *const u32, *mut usize) -> i32,
                opened_tex0,
                srv_desc.as_ptr(),
                &mut srv
            ) >= 0,
            "_SRGB SRV on typed _SRGB shared texture"
        );
        release(srv);
        let start = Instant::now();
        while vcall!(opened_fence, 8, fn() -> u64) < pub0.ready && start.elapsed().as_secs() < 5 {
            std::thread::yield_now();
        }
        let px0 = d3d11::read_pixels(d2, d2_ctx, opened_tex0, w, h);
        let red = (px0[(h / 2 * w + w / 2) as usize] >> 16) & 0xff;
        assert!(
            (126..=130).contains(&red),
            "sRGB-encoded red channel expected ~0x80, got {red:#x}"
        );

        // ResizeBuffers(0, ...) preserves buffer_count=1 and format=91; ResizeBuffers(1, ..., 29, 0) switches to R8G8B8A8_UNORM_SRGB.
        release(rtv1);
        release(buf1);
        assert_eq!(
            vcall!(
                swap,
                13,
                fn(u32, u32, u32, u32, u32) -> i32,
                0,
                64,
                32,
                0,
                0
            ),
            S_OK
        );
        assert_eq!(
            vcall!(swap, 18, fn(*mut SwapChainDesc1) -> i32, &mut got_desc1),
            S_OK
        );
        assert_eq!(
            (
                got_desc1.width,
                got_desc1.height,
                got_desc1.buffer_count,
                got_desc1.format
            ),
            (64, 32, 1, 91)
        );
        assert_eq!(
            vcall!(
                swap,
                13,
                fn(u32, u32, u32, u32, u32) -> i32,
                1,
                64,
                32,
                29,
                0
            ),
            S_OK
        );
        assert_eq!(
            vcall!(swap, 18, fn(*mut SwapChainDesc1) -> i32, &mut got_desc1),
            S_OK
        );
        assert_eq!((got_desc1.buffer_count, got_desc1.format), (1, 29));

        capture::configure(false, None, None);
        for o in [
            opened_fence,
            opened_tex0,
            dev5,
            dev1,
            d2_ctx,
            d2,
            swap,
            ctx,
            dev,
            factory,
        ] {
            release(o);
        }
    }

    #[test]
    fn d3d11_bitblt_sequential_preserves_buffer_zero_across_present() {
        let _turn = crate::sys::lock(&capture::tests::SERIAL);
        let (_map, name) = capture::tests::session_ring();
        capture::configure(true, Some(&name), None);

        let dxgi = com::load("dxgi.dll");
        type CreateFactory = unsafe extern "system" fn(*const Guid, *mut usize) -> i32;
        let cf: CreateFactory =
            unsafe { std::mem::transmute(com::proc(dxgi, c"CreateDXGIFactory1").unwrap()) };
        let mut factory = 0usize;
        assert!(unsafe { cf(&IID_IDXGIFACTORY1, &mut factory) } >= 0);

        let d3d11_mod = com::load("d3d11.dll");
        type Create11 = unsafe extern "system" fn(
            usize,
            u32,
            usize,
            u32,
            *const u32,
            u32,
            u32,
            *mut usize,
            *mut u32,
            *mut usize,
        ) -> i32;
        let c11: Create11 =
            unsafe { std::mem::transmute(com::proc(d3d11_mod, c"D3D11CreateDevice").unwrap()) };
        let (mut dev, mut ctx, mut fl) = (0usize, 0usize, 0u32);
        assert!(
            unsafe {
                c11(
                    0,
                    5,
                    0,
                    0x20,
                    std::ptr::null(),
                    0,
                    7,
                    &mut dev,
                    &mut fl,
                    &mut ctx,
                )
            } >= 0
        );
        let win = com::HiddenWindow::new().unwrap();
        let hwnd = win.0 as usize;

        let (w, h) = (32u32, 16u32);
        let desc = SwapChainDesc {
            width: w,
            height: h,
            refresh_num: 60,
            refresh_den: 1,
            format: 87,
            scanline: 0,
            scaling: 0,
            sample_count: 1,
            sample_quality: 0,
            usage: 0x20,
            buffer_count: 2,
            window: hwnd,
            windowed: 1,
            effect: DXGI_SWAP_EFFECT_SEQUENTIAL,
            flags: 0,
        };
        let (swap, _, _) = unsafe { try_create_swap_chain(factory, dev, &desc, true) }
            .expect("D3D11 BitBlt SEQUENTIAL virtual swapchain created on WARP");

        // Frame 0: call GetBuffer(0), clear to blue, Present -> must copy out to slot 1 (preserving slot 0).
        let mut buf0 = 0usize;
        assert_eq!(
            vcall!(
                swap,
                9,
                fn(u32, *const Guid, *mut usize) -> i32,
                0,
                &com::IID_ID3D11TEXTURE2D,
                &mut buf0
            ),
            S_OK
        );
        let mut rtv0 = 0usize;
        assert!(
            vcall!(
                dev,
                9,
                fn(usize, usize, *mut usize) -> i32,
                buf0,
                0,
                &mut rtv0
            ) >= 0
        );
        vcall!(
            ctx,
            50,
            fn(usize, *const f32) -> (),
            rtv0,
            [0.0f32, 0.0, 1.0, 1.0].as_ptr()
        );
        assert_eq!(vcall!(swap, 8, fn(u32, u32) -> i32, 0, 0), S_OK);
        let pub0 = capture::published().expect("sequential frame 0 published");
        assert_eq!(
            pub0.slot, 1,
            "SEQUENTIAL copies out to alternate ring slot instead of publishing slot 0"
        );

        // Frame 1: GetBuffer(0) again MUST return the same texture with blue intact, and Present copies to slot 2.
        let mut buf1 = 0usize;
        assert_eq!(
            vcall!(
                swap,
                9,
                fn(u32, *const Guid, *mut usize) -> i32,
                0,
                &com::IID_ID3D11TEXTURE2D,
                &mut buf1
            ),
            S_OK
        );
        assert_eq!(
            buf1, buf0,
            "SEQUENTIAL keeps buffer 0 pinned to the same retained texture"
        );
        assert_eq!(vcall!(swap, 8, fn(u32, u32) -> i32, 0, 0), S_OK);
        let pub1 = capture::published().expect("sequential frame 1 published");
        assert_eq!(
            pub1.slot, 2,
            "SEQUENTIAL ping-pongs copy-out across alternate slots"
        );

        // Verify slot 2 received the preserved blue pixels from buffer 0.
        let (h_tex2, h_fence) = {
            let com_ref = unsafe { &*(swap as *const VirtualSwapChainCom) };
            let inner = crate::sys::lock(&com_ref.inner);
            let Backend::D3d11 {
                ring: Some(ring), ..
            } = &inner.backend
            else {
                panic!("expected D3D11 backend");
            };
            (ring.handles[2], ring.handles[SLOTS])
        };
        let (mut d2, mut d2_ctx, mut fl2) = (0usize, 0usize, 0u32);
        assert!(
            unsafe {
                c11(
                    0,
                    5,
                    0,
                    0x20,
                    std::ptr::null(),
                    0,
                    7,
                    &mut d2,
                    &mut fl2,
                    &mut d2_ctx,
                )
            } >= 0
        );
        let dev1 = com::query(d2, &com::IID_ID3D11DEVICE1);
        let dev5 = com::query(d2, &IID_ID3D11DEVICE5);
        let (mut opened_tex2, mut opened_fence) = (0usize, 0usize);
        assert!(
            vcall!(
                dev1,
                48,
                fn(HANDLE, *const Guid, *mut usize) -> i32,
                h_tex2,
                &com::IID_ID3D11TEXTURE2D,
                &mut opened_tex2
            ) >= 0
        );
        assert!(
            vcall!(
                dev5,
                67,
                fn(HANDLE, *const Guid, *mut usize) -> i32,
                h_fence,
                &IID_ID3D11FENCE,
                &mut opened_fence
            ) >= 0
        );
        let start = Instant::now();
        while vcall!(opened_fence, 8, fn() -> u64) < pub1.ready && start.elapsed().as_secs() < 5 {
            std::thread::yield_now();
        }
        let px2 = d3d11::read_pixels(d2, d2_ctx, opened_tex2, w, h);
        assert_eq!(
            px2[(h / 2 * w + w / 2) as usize] & 0x00ff_ffff,
            0x0000ff,
            "retained blue pixel copied out on frame 1"
        );

        capture::configure(false, None, None);
        for o in [
            opened_fence,
            opened_tex2,
            dev5,
            dev1,
            d2_ctx,
            d2,
            buf1,
            rtv0,
            buf0,
            swap,
            ctx,
            dev,
            factory,
        ] {
            release(o);
        }
    }

    #[test]
    fn event_driven_slot_wait_wakes_on_fence_signal_and_handles_reading_only() {
        use peerparty_protocol::frame_ring::{BLOCK_SIZE, FLAG_COMPOSITOR_LIVE, NONE, RingHeader};
        use windows_sys::Win32::System::Memory::{
            FILE_MAP_ALL_ACCESS, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, UnmapViewOfFile,
        };

        let _turn = crate::sys::lock(&capture::tests::SERIAL);
        let (map, name) = capture::tests::session_ring();
        capture::configure(true, Some(&name), None);

        let view =
            unsafe { MapViewOfFile(map, FILE_MAP_ALL_ACCESS, 0, 0, BLOCK_SIZE) }.Value as *mut u8;
        assert!(!view.is_null());
        let hdr = unsafe { RingHeader::from_raw(view, BLOCK_SIZE) }.unwrap();
        hdr.set_flag(FLAG_COMPOSITOR_LIVE, true);

        let d3d11_mod = com::load("d3d11.dll");
        type Create11 = unsafe extern "system" fn(
            usize,
            u32,
            usize,
            u32,
            *const u32,
            u32,
            u32,
            *mut usize,
            *mut u32,
            *mut usize,
        ) -> i32;
        let c11: Create11 =
            unsafe { std::mem::transmute(com::proc(d3d11_mod, c"D3D11CreateDevice").unwrap()) };
        let (mut dev, mut ctx, mut fl) = (0usize, 0usize, 0u32);
        assert!(
            unsafe {
                c11(
                    0,
                    5,
                    0,
                    0x20,
                    std::ptr::null(),
                    0,
                    7,
                    &mut dev,
                    &mut fl,
                    &mut ctx,
                )
            } >= 0
        );
        let dev5 = com::query(dev, &IID_ID3D11DEVICE5);
        let ctx4 = com::query(ctx, &IID_ID3D11DEVICECONTEXT4);
        assert!(dev5 != 0 && ctx4 != 0);

        let mut fence = 0usize;
        assert!(
            vcall!(
                dev5,
                68,
                fn(u64, u32, *const Guid, *mut usize) -> i32,
                0,
                D3D11_FENCE_FLAG_SHARED,
                &IID_ID3D11FENCE,
                &mut fence
            ) >= 0
        );
        assert_ne!(fence, 0);
        let slot_event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        assert!(!slot_event.is_null());

        let ring_gen = 42u32;

        // Case 1: slot 1 blocked by unreleased GPU fence 5; background signal wakes immediately.
        hdr.released_gen[1].store(ring_gen, Ordering::SeqCst);
        hdr.released[1].store(5, Ordering::SeqCst);
        let signaler = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(5));
            assert!(vcall!(ctx4, 147, fn(usize, u64) -> i32, fence, 5) >= 0);
            vcall!(ctx, 111, fn() -> ());
        });
        let t0 = Instant::now();
        let picked = wait_for_free_slot(
            0,
            2,
            None,
            ring_gen,
            fence,
            slot_event,
            Duration::from_millis(500),
        );
        signaler.join().unwrap();
        assert_eq!(
            picked,
            Some(1),
            "woke on GPU fence signal and picked slot 1"
        );
        assert!(
            t0.elapsed() < Duration::from_millis(200),
            "woke promptly on fence signal ({:?})",
            t0.elapsed()
        );

        // Case 2: slot 1 blocked only by `reading` (no pending release fence value yet);
        // clearing `reading` unblocks cleanly without hanging.
        hdr.reading
            .store((u64::from(ring_gen) << 32) | 1, Ordering::SeqCst);
        let view_addr = view as usize;
        let clearer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(4));
            let h = unsafe { RingHeader::from_raw(view_addr as *const u8, BLOCK_SIZE) }.unwrap();
            h.reading.store(NONE, Ordering::SeqCst);
        });
        let t1 = Instant::now();
        let picked2 = wait_for_free_slot(
            0,
            2,
            None,
            ring_gen,
            fence,
            slot_event,
            Duration::from_millis(200),
        );
        clearer.join().unwrap();
        assert_eq!(
            picked2,
            Some(1),
            "reading-only fallback picked slot 1 once cleared"
        );
        assert!(t1.elapsed() < Duration::from_millis(150));

        // Case 3: never-signaled fence respects the bounded timeout cap.
        hdr.released[1].store(99, Ordering::SeqCst);
        let t2 = Instant::now();
        let timed_out = wait_for_free_slot(
            0,
            2,
            None,
            ring_gen,
            fence,
            slot_event,
            Duration::from_millis(SLOT_WAIT_CAP_MS),
        );
        assert_eq!(timed_out, None);
        assert!(
            t2.elapsed() < Duration::from_millis(200),
            "bounded wait cap respected ({:?})",
            t2.elapsed()
        );

        capture::configure(false, None, None);
        unsafe {
            CloseHandle(slot_event);
            UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: view.cast() });
            CloseHandle(map);
        }
        for o in [fence, ctx4, dev5, ctx, dev] {
            release(o);
        }
    }

    #[test]
    fn d3d11_msaa_virtual_swapchain_resolve_resize_and_d3d12_fallback() {
        const IID_IDXGIFACTORY4: Guid = Guid(
            0x1bc6ea02,
            0xef36,
            0x464f,
            [0xbf, 0x0c, 0x21, 0xca, 0x39, 0xe5, 0x16, 0x8a],
        );
        const IID_IDXGIADAPTER: Guid = Guid(
            0x2411e7e1,
            0x12ac,
            0x4ccf,
            [0xbd, 0x14, 0x97, 0x98, 0xe8, 0x53, 0x4d, 0xc0],
        );

        // Eligibility checks: BitBlt D3D11 MSAA allowed; flip-model D3D11 MSAA and D3D12 MSAA rejected.
        let mut msaa_bitblt = sample_desc();
        msaa_bitblt.swap_effect = DXGI_SWAP_EFFECT_DISCARD;
        msaa_bitblt.sample_count = 4;
        assert!(is_eligible_d3d11_desc(&msaa_bitblt, 0x1234, 1280, 720));
        assert!(!is_eligible_desc(&msaa_bitblt, 0x1234, 1280, 720));
        let mut msaa_seq = msaa_bitblt;
        msaa_seq.swap_effect = DXGI_SWAP_EFFECT_SEQUENTIAL;
        assert!(is_eligible_d3d11_desc(&msaa_seq, 0x1234, 1280, 720));
        let mut msaa_flip = sample_desc();
        msaa_flip.sample_count = 4;
        assert!(!is_eligible_d3d11_desc(&msaa_flip, 0x1234, 1280, 720));
        assert!(!is_eligible_desc(&msaa_flip, 0x1234, 1280, 720));
        let mut zero_samples = msaa_bitblt;
        zero_samples.sample_count = 0;
        assert!(!is_eligible_d3d11_desc(&zero_samples, 0x1234, 1280, 720));

        let _turn = crate::sys::lock(&capture::tests::SERIAL);
        let (_map, name) = capture::tests::session_ring();
        capture::configure(true, Some(&name), None);

        let dxgi = com::load("dxgi.dll");
        type CreateFactory = unsafe extern "system" fn(*const Guid, *mut usize) -> i32;
        let cf: CreateFactory =
            unsafe { std::mem::transmute(com::proc(dxgi, c"CreateDXGIFactory1").unwrap()) };
        let mut factory = 0usize;
        assert!(unsafe { cf(&IID_IDXGIFACTORY1, &mut factory) } >= 0);

        let d3d11_mod = com::load("d3d11.dll");
        type Create11 = unsafe extern "system" fn(
            usize,
            u32,
            usize,
            u32,
            *const u32,
            u32,
            u32,
            *mut usize,
            *mut u32,
            *mut usize,
        ) -> i32;
        let c11: Create11 =
            unsafe { std::mem::transmute(com::proc(d3d11_mod, c"D3D11CreateDevice").unwrap()) };
        let (mut dev, mut ctx, mut fl) = (0usize, 0usize, 0u32);
        assert!(
            unsafe {
                c11(
                    0,
                    5,
                    0,
                    0x20,
                    std::ptr::null(),
                    0,
                    7,
                    &mut dev,
                    &mut fl,
                    &mut ctx,
                )
            } >= 0
        );
        let win = com::HiddenWindow::new().unwrap();
        let hwnd = win.0 as usize;

        let (w, h) = (32u32, 16u32);
        let desc = SwapChainDesc {
            width: w,
            height: h,
            refresh_num: 60,
            refresh_den: 1,
            format: 87,
            scanline: 0,
            scaling: 0,
            sample_count: 4,
            sample_quality: 0,
            usage: 0x20,
            buffer_count: 2,
            window: hwnd,
            windowed: 1,
            effect: DXGI_SWAP_EFFECT_DISCARD,
            flags: 0,
        };
        let (swap, rw, rh) = unsafe { try_create_swap_chain(factory, dev, &desc, true) }
            .expect("D3D11 4x MSAA virtual swapchain created on WARP");
        assert_eq!((rw, rh), (w, h));

        // GetBuffer(0) returns an MSAA ID3D11Texture2D with sample_count == 4.
        let mut msaa_buf = 0usize;
        assert_eq!(
            vcall!(
                swap,
                9,
                fn(u32, *const Guid, *mut usize) -> i32,
                0,
                &com::IID_ID3D11TEXTURE2D,
                &mut msaa_buf
            ),
            S_OK
        );
        assert_ne!(msaa_buf, 0);
        let mut tex_desc: Texture2dDesc = unsafe { std::mem::zeroed() };
        // ID3D11Texture2D::GetDesc is slot 10.
        vcall!(msaa_buf, 10, fn(*mut Texture2dDesc) -> (), &mut tex_desc);
        assert_eq!(
            (
                tex_desc.width,
                tex_desc.height,
                tex_desc.format,
                tex_desc.sample_count
            ),
            (w, h, 87, 4)
        );

        // Clear MSAA backbuffer to magenta and Present -> ResolveSubresource populates shared slot 0.
        let mut rtv = 0usize;
        assert!(
            vcall!(
                dev,
                9,
                fn(usize, usize, *mut usize) -> i32,
                msaa_buf,
                0,
                &mut rtv
            ) >= 0
        );
        vcall!(
            ctx,
            50,
            fn(usize, *const f32) -> (),
            rtv,
            [1.0f32, 0.0, 1.0, 1.0].as_ptr()
        );
        assert_eq!(vcall!(swap, 8, fn(u32, u32) -> i32, 0, 0), S_OK);
        let pub0 = capture::published().expect("MSAA frame 0 published");
        assert_eq!((pub0.slot, pub0.ready), (0, 1));

        // Verify resolved non-MSAA shared ring texture on a second WARP D3D11 device.
        let (h_tex0, h_fence) = {
            let com_ref = unsafe { &*(swap as *const VirtualSwapChainCom) };
            let inner = crate::sys::lock(&com_ref.inner);
            let Backend::D3d11 {
                ring: Some(ring), ..
            } = &inner.backend
            else {
                panic!("expected D3D11 backend");
            };
            (ring.handles[0], ring.handles[SLOTS])
        };
        let (mut d2, mut d2_ctx, mut fl2) = (0usize, 0usize, 0u32);
        assert!(
            unsafe {
                c11(
                    0,
                    5,
                    0,
                    0x20,
                    std::ptr::null(),
                    0,
                    7,
                    &mut d2,
                    &mut fl2,
                    &mut d2_ctx,
                )
            } >= 0
        );
        let dev1 = com::query(d2, &com::IID_ID3D11DEVICE1);
        let dev5 = com::query(d2, &IID_ID3D11DEVICE5);
        let (mut opened_tex0, mut opened_fence) = (0usize, 0usize);
        assert!(
            vcall!(
                dev1,
                48,
                fn(HANDLE, *const Guid, *mut usize) -> i32,
                h_tex0,
                &com::IID_ID3D11TEXTURE2D,
                &mut opened_tex0
            ) >= 0
        );
        assert!(
            vcall!(
                dev5,
                67,
                fn(HANDLE, *const Guid, *mut usize) -> i32,
                h_fence,
                &IID_ID3D11FENCE,
                &mut opened_fence
            ) >= 0
        );
        let start = Instant::now();
        while vcall!(opened_fence, 8, fn() -> u64) < pub0.ready && start.elapsed().as_secs() < 5 {
            std::thread::yield_now();
        }
        assert!(vcall!(opened_fence, 8, fn() -> u64) >= pub0.ready);
        let px0 = d3d11::read_pixels(d2, d2_ctx, opened_tex0, w, h);
        assert_eq!(
            px0[(h / 2 * w + w / 2) as usize] & 0x00ff_ffff,
            0xff00ff,
            "resolved MSAA magenta pixel arrived"
        );

        // ResizeBuffers recreates the MSAA backbuffer with the new dimensions and format.
        release(rtv);
        release(msaa_buf);
        assert_eq!(
            vcall!(
                swap,
                13,
                fn(u32, u32, u32, u32, u32) -> i32,
                2,
                64,
                32,
                87,
                0
            ),
            S_OK
        );
        let mut msaa_buf2 = 0usize;
        assert_eq!(
            vcall!(
                swap,
                9,
                fn(u32, *const Guid, *mut usize) -> i32,
                0,
                &com::IID_ID3D11TEXTURE2D,
                &mut msaa_buf2
            ),
            S_OK
        );
        let mut tex_desc2: Texture2dDesc = unsafe { std::mem::zeroed() };
        vcall!(msaa_buf2, 10, fn(*mut Texture2dDesc) -> (), &mut tex_desc2);
        assert_eq!(
            (
                tex_desc2.width,
                tex_desc2.height,
                tex_desc2.format,
                tex_desc2.sample_count
            ),
            (64, 32, 87, 4)
        );
        let mut rtv2 = 0usize;
        assert!(
            vcall!(
                dev,
                9,
                fn(usize, usize, *mut usize) -> i32,
                msaa_buf2,
                0,
                &mut rtv2
            ) >= 0
        );
        vcall!(
            ctx,
            50,
            fn(usize, *const f32) -> (),
            rtv2,
            [0.0f32, 1.0, 1.0, 1.0].as_ptr()
        );
        assert_eq!(vcall!(swap, 8, fn(u32, u32) -> i32, 0, 0), S_OK);
        let pub1 = capture::published().expect("resized MSAA frame published");
        assert_eq!(pub1.slot, 0);

        let (h_tex_r0, h_fence_r) = {
            let com_ref = unsafe { &*(swap as *const VirtualSwapChainCom) };
            let inner = crate::sys::lock(&com_ref.inner);
            let Backend::D3d11 {
                ring: Some(ring), ..
            } = &inner.backend
            else {
                panic!("expected D3D11 backend");
            };
            (ring.handles[0], ring.handles[SLOTS])
        };
        let (mut opened_tex_r0, mut opened_fence_r) = (0usize, 0usize);
        assert!(
            vcall!(
                dev1,
                48,
                fn(HANDLE, *const Guid, *mut usize) -> i32,
                h_tex_r0,
                &com::IID_ID3D11TEXTURE2D,
                &mut opened_tex_r0
            ) >= 0
        );
        assert!(
            vcall!(
                dev5,
                67,
                fn(HANDLE, *const Guid, *mut usize) -> i32,
                h_fence_r,
                &IID_ID3D11FENCE,
                &mut opened_fence_r
            ) >= 0
        );
        let start2 = Instant::now();
        while vcall!(opened_fence_r, 8, fn() -> u64) < pub1.ready && start2.elapsed().as_secs() < 5
        {
            std::thread::yield_now();
        }
        let px1 = d3d11::read_pixels(d2, d2_ctx, opened_tex_r0, 64, 32);
        assert_eq!(
            px1[(16 * 64 + 32) as usize] & 0x00ff_ffff,
            0x00ffff,
            "resized MSAA cyan pixel arrived"
        );

        // D3D12 MSAA must still return None cleanly.
        let f4 = com::query(factory, &IID_IDXGIFACTORY4);
        let mut adapter = 0usize;
        assert!(
            vcall!(
                f4,
                27,
                fn(*const Guid, *mut usize) -> i32,
                &IID_IDXGIADAPTER,
                &mut adapter
            ) >= 0
        );
        let d3d12_mod = com::load("d3d12.dll");
        type Create12 = unsafe extern "system" fn(usize, u32, *const Guid, *mut usize) -> i32;
        let c12: Create12 =
            unsafe { std::mem::transmute(com::proc(d3d12_mod, c"D3D12CreateDevice").unwrap()) };
        let mut dev12 = 0usize;
        assert!(unsafe { c12(adapter, 0xb000, &IID_ID3D12DEVICE, &mut dev12) } >= 0);
        let mut queue12 = 0usize;
        assert!(
            vcall!(
                dev12,
                8,
                fn(*const u32, *const Guid, *mut usize) -> i32,
                [0u32; 4].as_ptr(),
                &IID_ID3D12COMMANDQUEUE,
                &mut queue12
            ) >= 0
        );
        assert!(
            unsafe { try_create_swap_chain(factory, queue12, &desc, true) }.is_none(),
            "D3D12 MSAA falls back to None"
        );

        capture::configure(false, None, None);
        for o in [
            queue12,
            dev12,
            adapter,
            f4,
            opened_fence_r,
            opened_tex_r0,
            rtv2,
            msaa_buf2,
            opened_fence,
            opened_tex0,
            dev5,
            dev1,
            d2_ctx,
            d2,
            swap,
            ctx,
            dev,
            factory,
        ] {
            release(o);
        }
    }

    #[test]
    fn drop_closes_slot_event_handle() {
        const WAIT_TIMEOUT: u32 = 0x0000_0102;
        const WAIT_FAILED: u32 = 0xFFFF_FFFF;

        let slot_event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        assert!(!slot_event.is_null());
        assert_eq!(unsafe { WaitForSingleObject(slot_event, 0) }, WAIT_TIMEOUT);

        let inner = VirtualSwapChainInner {
            factory: 0,
            device: 0,
            backend: Backend::D3d12 {
                queue: 0,
                ring: None,
                overlay: None,
            },
            hwnd: 0,
            desc: sample_desc(),
            fs_desc: FullscreenDesc {
                refresh_num: 60,
                refresh_den: 1,
                scanline: 0,
                scaling: 0,
                windowed: 1,
            },
            want_fullscreen: false,
            color_space: COLOR_SPACE_SRGB,
            background_color: [0.0, 0.0, 0.0, 1.0],
            rotation: DXGI_MODE_ROTATION_IDENTITY,
            source_size: (1280, 720),
            max_frame_latency: 1,
            matrix: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            waitable_sem: std::ptr::null_mut(),
            slot_event,
            reported_epoch: 0,
            current_slot: 0,
            present_count: 0,
            last_vsync_at: None,
            private_data: Vec::new(),
        };
        drop(inner);

        assert_eq!(
            unsafe { WaitForSingleObject(slot_event, 0) },
            WAIT_FAILED,
            "VirtualSwapChainInner::drop must close slot_event"
        );
    }
}
