//! Higher-layer API ownership tracking and third-party overlay/hook DLL probing
//! (ReShade and OBS Game Capture / Vulkan implicit layer).

use peerparty_base::sync::traced;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::Instant;

static VIDEO_START: LazyLock<Instant> = LazyLock::new(Instant::now);

/// Monotonic milliseconds elapsed since first video clock query (`>= 1`).
pub(super) fn video_now_ms() -> u64 {
    VIDEO_START.elapsed().as_millis() as u64 + 1
}

/// How long after a higher-level graphics API (DXGI/D3D11/D3D12/D3D9) presents to an
/// `hwnd` that OpenGL swaps on the same `hwnd` are treated as an in-process translation
/// backend (such as WineD3D) rather than an independent OpenGL renderer.
pub(super) const HIGHER_LAYER_IDLE_MS: u64 = 2_000;
/// Refresh cadence for idle DXGI presents (`!cap && f.is_none()`) so active higher-level
/// windows never expire out of `HigherLayerTracker` while keeping steady-state overhead to
/// at most one refresh per second.
pub(super) const HIGHER_LAYER_REFRESH_MS: u64 = HIGHER_LAYER_IDLE_MS / 2;
pub(super) const MAX_HIGHER_LAYER_HWNDS: usize = 8;

/// Tracks windows currently presented by a higher-level graphics API (D3D11/D3D12/D3D9)
/// so an in-process OpenGL translation backend on the same `hwnd` does not hijack
/// capture, double-pace, or thrash viewport/generation state.
pub(super) struct HigherLayerTracker {
    /// Lock-free count of tracked windows (`0` on genuine OpenGL games -> fast return).
    count: AtomicUsize,
    /// Lock-free timestamp (ms) of the oldest tracked entry (`entries[0].1`, or `0` when
    /// empty) so idle DXGI presents only refresh once `HIGHER_LAYER_REFRESH_MS` elapses.
    oldest_ms: AtomicU64,
    /// Bounded LRU list of `(hwnd, last_present_ms, api)`.
    entries: traced::Mutex<Vec<(usize, u64, &'static str)>>,
}

impl HigherLayerTracker {
    pub(super) const fn new() -> Self {
        Self {
            count: AtomicUsize::new(0),
            oldest_ms: AtomicU64::new(0),
            entries: traced::Mutex::new("video.higher_layer", Vec::new()),
        }
    }

    fn sync_atomics(&self, entries: &[(usize, u64, &'static str)]) {
        self.oldest_ms
            .store(entries.first().map_or(0, |e| e.1), Ordering::Relaxed);
        self.count.store(entries.len(), Ordering::Release);
    }

    pub(super) fn note_at(&self, hwnd: usize, api: &'static str, now_ms: u64) {
        if hwnd == 0 {
            return;
        }
        let mut entries = crate::sys::lock(&self.entries);
        entries.retain(|&(_, ts, _)| now_ms.saturating_sub(ts) < HIGHER_LAYER_IDLE_MS);
        if let Some(pos) = entries.iter().position(|e| e.0 == hwnd) {
            entries.remove(pos);
        } else if entries.len() >= MAX_HIGHER_LAYER_HWNDS {
            entries.remove(0);
        }
        entries.push((hwnd, now_ms, api));
        self.sync_atomics(&entries);
    }

    pub(super) fn active_at(&self, hwnd: usize, now_ms: u64) -> Option<&'static str> {
        if hwnd == 0 || self.count.load(Ordering::Acquire) == 0 {
            return None;
        }
        let mut entries = crate::sys::lock(&self.entries);
        let prev_len = entries.len();
        entries.retain(|&(_, ts, _)| now_ms.saturating_sub(ts) < HIGHER_LAYER_IDLE_MS);
        if entries.len() != prev_len {
            self.sync_atomics(&entries);
        }
        entries.iter().find(|e| e.0 == hwnd).map(|e| e.2)
    }

    pub(super) fn needs_refresh_at(&self, now_ms: u64) -> bool {
        if self.count.load(Ordering::Acquire) == 0 {
            return false;
        }
        now_ms.saturating_sub(self.oldest_ms.load(Ordering::Relaxed)) >= HIGHER_LAYER_REFRESH_MS
    }

    pub(super) fn forget(&self, hwnd: usize) {
        if hwnd == 0 || self.count.load(Ordering::Acquire) == 0 {
            return;
        }
        let mut entries = crate::sys::lock(&self.entries);
        let prev_len = entries.len();
        entries.retain(|e| e.0 != hwnd);
        if entries.len() != prev_len {
            self.sync_atomics(&entries);
        }
    }

    #[cfg(test)]
    pub(super) fn reset(&self) {
        let mut entries = crate::sys::lock(&self.entries);
        entries.clear();
        self.sync_atomics(&entries);
    }
}

#[expect(
    clippy::indexing_slicing,
    reason = "const fn loop bounded by i < s.len() with assert!(s.len() + 1 == N)"
)]
const fn wide_ascii<const N: usize>(s: &[u8]) -> [u16; N] {
    assert!(s.len() + 1 == N);
    let mut out = [0u16; N];
    let mut i = 0;
    while i < s.len() {
        out[i] = s[i] as u16;
        i += 1;
    }
    out
}

#[cfg(target_pointer_width = "64")]
const OBS_GRAPHICS_HOOK_DLL: [u16; 20] = wide_ascii(b"graphics-hook64.dll");
#[cfg(target_pointer_width = "32")]
const OBS_GRAPHICS_HOOK_DLL: [u16; 20] = wide_ascii(b"graphics-hook32.dll");

#[cfg(target_pointer_width = "64")]
const OBS_VULKAN_HOOK_DLL: [u16; 17] = wide_ascii(b"obs-vulkan64.dll");
#[cfg(target_pointer_width = "32")]
const OBS_VULKAN_HOOK_DLL: [u16; 17] = wide_ascii(b"obs-vulkan32.dll");

#[cfg(target_pointer_width = "64")]
const RESHADE_DLL: [u16; 14] = wide_ascii(b"ReShade64.dll");
#[cfg(target_pointer_width = "32")]
const RESHADE_DLL: [u16; 14] = wide_ascii(b"ReShade32.dll");

const RESHADE_PROXY_DXGI: [u16; 9] = wide_ascii(b"dxgi.dll");
const RESHADE_PROXY_D3D11: [u16; 10] = wide_ascii(b"d3d11.dll");
const RESHADE_PROXY_D3D12: [u16; 10] = wide_ascii(b"d3d12.dll");
const RESHADE_PROXY_D3D9: [u16; 9] = wide_ascii(b"d3d9.dll");
const RESHADE_PROXY_OPENGL32: [u16; 13] = wide_ascii(b"opengl32.dll");
const RESHADE_PROXY_DINPUT8: [u16; 12] = wide_ascii(b"dinput8.dll");

const RESHADE_PROXY_DLLS: &[&[u16]] = &[
    &RESHADE_PROXY_DXGI,
    &RESHADE_PROXY_D3D11,
    &RESHADE_PROXY_D3D12,
    &RESHADE_PROXY_D3D9,
    &RESHADE_PROXY_OPENGL32,
    &RESHADE_PROXY_DINPUT8,
];

pub(super) const RESHADE_CHECK_INTERVAL_MS: u64 = 1_000;
static RESHADE_DETECTED: AtomicBool = AtomicBool::new(false);
static RESHADE_LAST_CHECK_MS: AtomicU64 = AtomicU64::new(0);

fn module_loaded_w(name: &[u16]) -> bool {
    let _last_err = crate::sys::win::LastErrorGuard::new();
    // SAFETY: All callers pass NUL-terminated UTF-16 module name constants (`wide_ascii`).
    unsafe { !windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(name.as_ptr()).is_null() }
}

fn module_exports_proc_w(name: &[u16], proc: &std::ffi::CStr) -> bool {
    let _last_err = crate::sys::win::LastErrorGuard::new();
    // SAFETY: `name` is a NUL-terminated UTF-16 constant from `wide_ascii`, and `proc` is a
    // valid NUL-terminated C string; `GetProcAddress` is only called when `h` is non-null.
    unsafe {
        let h = windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(name.as_ptr());
        if h.is_null() {
            return false;
        }
        windows_sys::Win32::System::LibraryLoader::GetProcAddress(h, proc.as_ptr().cast()).is_some()
    }
}

/// Pure throttling decision for `reshade_loaded`: once detected, never re-probes;
/// otherwise probes immediately on first call (`last_check_ms == 0`) or once
/// `RESHADE_CHECK_INTERVAL_MS` has elapsed since the previous check.
pub(crate) fn should_probe_reshade(detected: bool, last_check_ms: u64, now_ms: u64) -> bool {
    !detected
        && (last_check_ms == 0 || now_ms.saturating_sub(last_check_ms) >= RESHADE_CHECK_INTERVAL_MS)
}

fn probe_reshade_modules() -> bool {
    module_loaded_w(&RESHADE_DLL)
        || RESHADE_PROXY_DLLS
            .iter()
            .any(|dll| module_exports_proc_w(dll, c"ReShadeVersion"))
}

/// Returns `true` when ReShade is loaded in the game process — either directly as
/// `ReShade64.dll` / `ReShade32.dll` or as a renamed graphics/input proxy DLL
/// (`dxgi.dll`, `d3d11.dll`, `d3d12.dll`, `d3d9.dll`, `opengl32.dll`, `dinput8.dll`)
/// exporting `ReShadeVersion`.
///
/// Latches `true` once detected; while undetected, throttles `GetModuleHandleW` /
/// `GetProcAddress` re-probes to at most once per `RESHADE_CHECK_INTERVAL_MS`.
pub(crate) fn reshade_loaded() -> bool {
    if RESHADE_DETECTED.load(Ordering::Acquire) {
        return true;
    }
    let now_ms = video_now_ms();
    let last = RESHADE_LAST_CHECK_MS.load(Ordering::Relaxed);
    if !should_probe_reshade(false, last, now_ms) {
        return false;
    }
    let detected = probe_reshade_modules();
    if detected {
        RESHADE_DETECTED.store(true, Ordering::Release);
    }
    RESHADE_LAST_CHECK_MS.store(now_ms, Ordering::Relaxed);
    detected
}

/// Returns `true` when `val` (e.g. `VK_LAYER_OBS_HOOK`) indicates an OBS Vulkan capture
/// layer is active (present, non-empty, and not explicitly disabled).
pub(crate) fn obs_vulkan_env_active(val: Option<&str>) -> bool {
    let Some(v) = val.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    peerparty_protocol::env::parse_bool(v) != Some(false)
}

/// Returns `true` when OBS Game Capture's graphics hook DLL (`graphics-hook64.dll` on
/// x64, `graphics-hook32.dll` on x86) is currently loaded in the game process.
///
/// Checked dynamically via `GetModuleHandleW` (never cached) so late injection of OBS
/// after game startup is detected immediately.
pub(crate) fn obs_graphics_hook_loaded() -> bool {
    module_loaded_w(&OBS_GRAPHICS_HOOK_DLL)
}

/// Returns `true` when OBS Game Capture or its Vulkan implicit layer (`obs-vulkan64.dll`
/// / `obs-vulkan32.dll`, or `VK_LAYER_OBS_HOOK` env var) is active in the game process.
pub(crate) fn obs_vulkan_hook_loaded() -> bool {
    obs_graphics_hook_loaded()
        || module_loaded_w(&OBS_VULKAN_HOOK_DLL)
        || obs_vulkan_env_active(std::env::var("VK_LAYER_OBS_HOOK").ok().as_deref())
}
