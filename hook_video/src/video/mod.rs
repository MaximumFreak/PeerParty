//! Graphics interception layer: swapchain / present hooking, inbound overlay blitting
//! (`overlay.rs`), a split-screen copy's frames for the session's window (`capture.rs`),
//! and viewport reporting to the session host.
//!
//! Replaces the older `present` module while preserving zero-overhead behavior when neither
//! the in-game overlay nor compositor capture is active.
//!
//! Compatibility: `PEERPARTY_SKIP=present` continues to disable this layer alongside
//! `PEERPARTY_SKIP=video`.

pub(crate) mod capture;
mod com;
mod d3d11;
mod d3d12;
mod d3d9;
mod dxgi;
pub(crate) mod fullscreen;
mod gl;
mod overlay;
mod pixels;
mod source;
mod virtual_swapchain;
mod vkshaders;
pub(crate) mod vram;
mod vulkan;
#[cfg(test)]
mod warp_smoke_tests;

use peerparty_base::sync::traced;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use peerparty_protocol::ipc::HookMsg;

use crate::log;

pub(super) use overlay::{Frame, frame};

struct Pace {
    since: Instant,
    last: Instant,
    frames: u32,
    longest: Duration,
}

/// How long after a higher-level graphics API (DXGI/D3D11/D3D12/D3D9) presents to an
/// `hwnd` that OpenGL swaps on the same `hwnd` are treated as an in-process translation
/// backend (such as WineD3D) rather than an independent OpenGL renderer.
const HIGHER_LAYER_IDLE_MS: u64 = 2_000;
/// Refresh cadence for idle DXGI presents (`!cap && f.is_none()`) so active higher-level
/// windows never expire out of `HigherLayerTracker` while keeping steady-state overhead to
/// at most one refresh per second.
const HIGHER_LAYER_REFRESH_MS: u64 = HIGHER_LAYER_IDLE_MS / 2;
const MAX_HIGHER_LAYER_HWNDS: usize = 8;

/// Tracks windows currently presented by a higher-level graphics API (D3D11/D3D12/D3D9)
/// so an in-process OpenGL translation backend on the same `hwnd` does not hijack
/// capture, double-pace, or thrash viewport/generation state.
struct HigherLayerTracker {
    /// Lock-free count of tracked windows (`0` on genuine OpenGL games -> fast return).
    count: AtomicUsize,
    /// Lock-free timestamp (ms) of the oldest tracked entry (`entries[0].1`, or `0` when
    /// empty) so idle DXGI presents only refresh once `HIGHER_LAYER_REFRESH_MS` elapses.
    oldest_ms: AtomicU64,
    /// Bounded LRU list of `(hwnd, last_present_ms, api)`.
    entries: traced::Mutex<Vec<(usize, u64, &'static str)>>,
}

impl HigherLayerTracker {
    const fn new() -> Self {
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

    fn note_at(&self, hwnd: usize, api: &'static str, now_ms: u64) {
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

    fn active_at(&self, hwnd: usize, now_ms: u64) -> Option<&'static str> {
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

    fn needs_refresh_at(&self, now_ms: u64) -> bool {
        if self.count.load(Ordering::Acquire) == 0 {
            return false;
        }
        now_ms.saturating_sub(self.oldest_ms.load(Ordering::Relaxed)) >= HIGHER_LAYER_REFRESH_MS
    }

    fn forget(&self, hwnd: usize) {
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
    fn reset(&self) {
        let mut entries = crate::sys::lock(&self.entries);
        entries.clear();
        self.sync_atomics(&entries);
    }
}

/// Consolidated top-level video coordinator state.
///
/// Lock discipline:
/// - `api`, `last_viewport`, `pace`, `higher_layer`, and `install_locks[..]` are
///   independent leaf `traced::Mutex`es; none is acquired while holding another
///   `VideoState` lock.
/// - `last_vp_hash` (`AtomicU64`, `Relaxed`) provides a lock-free fast path for steady-
///   state `report_viewport` calls so repeated presents do not take `last_viewport`.
/// - `install_state` (`[AtomicU8; 4]`, `Acquire`/`Release`) and `wanted` (`AtomicBool`)
///   are read lock-free before acquiring `install_locks[api]`.
struct VideoState {
    start: std::sync::LazyLock<Instant>,
    /// Which API drew a frame last ("" until one has).
    api: traced::Mutex<&'static str>,
    last_viewport: traced::Mutex<(u32, u32, usize, &'static str)>,
    last_vp_hash: AtomicU64,
    pace: traced::Mutex<Option<Pace>>,
    higher_layer: HigherLayerTracker,
    /// Per API (`Api as usize`), how far its hooks got.
    install_state: [AtomicU8; 4],
    /// Serializes per-API hook installation so a game thread entering an early-entry hook
    /// waits for an in-flight install to finish instead of racing past unhooked COM vtables.
    install_locks: [traced::Mutex<()>; 4],
    /// Something wanted the present hooks (the overlay drawn inside the game, the session's
    /// capture or viewport): a graphics module the game loads later gets them too.
    wanted: AtomicBool,
}

impl VideoState {
    const fn new() -> Self {
        Self {
            start: std::sync::LazyLock::new(Instant::now),
            api: traced::Mutex::new("video.api", ""),
            last_viewport: traced::Mutex::new("video.last_viewport", (0, 0, 0, "")),
            last_vp_hash: AtomicU64::new(0),
            pace: traced::Mutex::new("video.pace", None),
            higher_layer: HigherLayerTracker::new(),
            install_state: [const { AtomicU8::new(NOT_TRIED) }; 4],
            install_locks: [
                traced::Mutex::new("video.install.dxgi", ()),
                traced::Mutex::new("video.install.d3d9", ()),
                traced::Mutex::new("video.install.gl", ()),
                traced::Mutex::new("video.install.vulkan", ()),
            ],
            wanted: AtomicBool::new(false),
        }
    }

    fn record_viewport(&self, width: u32, height: u32, hwnd: usize, api: &'static str) -> bool {
        let fast_hash = ((width as u64) << 32)
            ^ (height as u64)
            ^ (hwnd as u64).rotate_left(17)
            ^ (api.as_ptr() as u64).rotate_left(7);
        if fast_hash != 0 && self.last_vp_hash.load(Ordering::Relaxed) == fast_hash {
            return false;
        }
        let key = (width, height, hwnd, api);
        let mut last = crate::sys::lock(&self.last_viewport);
        if *last == key {
            self.last_vp_hash.store(fast_hash, Ordering::Relaxed);
            return false;
        }
        *last = key;
        self.last_vp_hash.store(fast_hash, Ordering::Relaxed);
        true
    }
}

static VIDEO: VideoState = VideoState::new();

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

const RESHADE_CHECK_INTERVAL_MS: u64 = 1_000;
static RESHADE_DETECTED: AtomicBool = AtomicBool::new(false);
static RESHADE_LAST_CHECK_MS: AtomicU64 = AtomicU64::new(0);

fn module_loaded_w(name: &[u16]) -> bool {
    let _last_err = crate::sys::win::LastErrorGuard::new();
    unsafe { !windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(name.as_ptr()).is_null() }
}

fn module_exports_proc_w(name: &[u16], proc: &std::ffi::CStr) -> bool {
    let _last_err = crate::sys::win::LastErrorGuard::new();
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

fn skipped() -> bool {
    crate::net::skip("present") || crate::net::skip("video")
}

/// Whether the frames a present to window `hwnd` shows go through Vulkan underneath the
/// API it draws with (a translation layer such as DXVK or Zink, on Windows or under
/// Wine): a Vulkan swap chain is made on that window (latched from the moment it's made,
/// so from the first frame and through any stall), or, for a window not known, one
/// presented in the last second. The Vulkan hooks see those frames last, so they draw the
/// overlay into them and copy them for the session; the hooks of the API above only
/// report the viewport, or the overlay would be drawn twice and two sets of frames sent.
/// `hwnd` is only asked for when Vulkan presents at all.
pub(crate) fn lower_layer_presents(hwnd: impl FnOnce() -> usize) -> bool {
    if !vulkan::presents_anywhere() {
        return false;
    }
    vulkan::presents_to(hwnd()) || vulkan::presented_recently()
}

fn video_now_ms() -> u64 {
    VIDEO.start.elapsed().as_millis() as u64 + 1
}

/// Records that a higher-level graphics API (`d3d11`, `d3d12`, `d3d9`) actively presented
/// to `hwnd`, so an in-process OpenGL translation backend (such as WineD3D) presenting on
/// the same `hwnd` yields to it instead of hijacking capture or thrashing viewports.
pub(crate) fn note_higher_layer_present(hwnd: usize, api: &'static str) {
    VIDEO.higher_layer.note_at(hwnd, api, video_now_ms());
}

/// Returns the active higher-level graphics API name if DXGI/D3D11/D3D12/D3D9 recently
/// presented to `hwnd`.
pub(crate) fn higher_layer_presents(hwnd: usize) -> Option<&'static str> {
    VIDEO.higher_layer.active_at(hwnd, video_now_ms())
}

/// Returns `true` when at least one tracked higher-level window is due for a keepalive
/// timestamp refresh so idle DXGI presents (`!cap && f.is_none()`) do not let active
/// higher-level ownership expire after `HIGHER_LAYER_IDLE_MS`.
pub(crate) fn higher_layer_needs_refresh() -> bool {
    VIDEO.higher_layer.needs_refresh_at(video_now_ms())
}

/// Clears higher-level API ownership for `hwnd` immediately (called on window teardown).
pub(crate) fn forget_higher_layer(hwnd: usize) {
    VIDEO.higher_layer.forget(hwnd);
}

#[cfg(test)]
pub(crate) fn reset_higher_layer() {
    VIDEO.higher_layer.reset();
}

/// The last reported framebuffer size (`(0, 0)` before the first present).
pub(super) fn current_viewport() -> (u32, u32) {
    let (w, h, _, _) = *crate::sys::lock(&VIDEO.last_viewport);
    (w, h)
}

/// The copy's pane was resized to `w`x`h`. A windowed game follows its window; one that
/// asked for exclusive fullscreen (or uses Direct3D 9, whose display modes read as the
/// pane's size) often ignores `WM_SIZE` and sizes from the display mode instead. It's
/// told what a real display mode change tells a game (`WM_DISPLAYCHANGE` at the new
/// size), and Source engine Direct3D 9 games are also asked to apply the new mode live.
pub fn pane_resized(w: u32, h: u32) {
    fullscreen::note_pane_resized();
    if !crate::config::screen_on("display_change") {
        return;
    }
    let (vw, vh, hwnd, api) = *crate::sys::lock(&VIDEO.last_viewport);
    source::on_pane_resized(w, h);
    let exclusive = fullscreen::exclusive_wanted();
    if !exclusive && api != "d3d9" {
        return;
    }
    let hwnd = if hwnd != 0 {
        hwnd
    } else {
        crate::window::game_window()
    };
    let kind = if exclusive {
        "exclusive fullscreen"
    } else {
        "Direct3D 9"
    };
    let told = hwnd != 0 && {
        use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_DISPLAYCHANGE};
        // wParam: bits per pixel; lParam: the width in the low word, the height in the high.
        let size = (w.min(0xffff) | (h.min(0xffff) << 16)) as isize;
        unsafe { PostMessageW(hwnd as _, WM_DISPLAYCHANGE, 32, size) != 0 }
    };
    if told {
        log!(
            "video: the pane is {w}x{h} now and the game draws {kind} ({vw}x{vh}, {api}): told it the display changed to {w}x{h} (WM_DISPLAYCHANGE to 0x{hwnd:x}); a game that sets its mode again takes the pane's size, one that doesn't has its frames scaled into the pane until its resolution is chosen again in its settings"
        );
    } else {
        log!(
            "video: the pane is {w}x{h} now, but the game draws {kind} ({vw}x{vh}, {api}) and its window isn't known, so it isn't told: its frames are scaled into the pane until its resolution is chosen again in its settings"
        );
    }
}

/// The graphics API PeerParty draws into ("" until a frame has been drawn there).
pub fn api() -> &'static str {
    *crate::sys::lock(&VIDEO.api)
}

pub(crate) fn drew(api: &'static str) {
    let mut a = crate::sys::lock(&VIDEO.api);
    if *a != api {
        log!("video: drawing the overlay inside the game's {api} frames");
        *a = api;
    }
}

/// The game showed a frame: a split-screen copy's log gets its frame rate every 30
/// seconds (two or more copies share one graphics card, and a pane that feels slow may
/// just be drawing few frames).
pub(crate) fn presented() {
    if !crate::window::wants_hooks() {
        return;
    }
    let now = Instant::now();
    let line = {
        let mut pace = crate::sys::lock(&VIDEO.pace);
        let p = pace.get_or_insert(Pace {
            since: now,
            last: now,
            frames: 0,
            longest: Duration::ZERO,
        });
        p.frames += 1;
        p.longest = p.longest.max(now - p.last);
        p.last = now;
        let span = now - p.since;
        (span >= Duration::from_secs(30)).then(|| {
            let line = format!(
                "video: {:.0} frames a second over the last {:.0} s, the longest {} ms",
                f64::from(p.frames) / span.as_secs_f64(),
                span.as_secs_f64(),
                p.longest.as_millis()
            );
            *p = Pace {
                since: now,
                last: now,
                frames: 0,
                longest: Duration::ZERO,
            };
            line
        })
    };
    if let Some(line) = line {
        log!("{line}");
        crate::window::log_mouse();
        crate::input::log_summary();
    }
}

/// Reports the game's active framebuffer size, HWND, and graphics API to the session host
/// (`HookMsg::Viewport`) and notifies `window::note_game_window`. Deduplicated so steady-
/// state presents send nothing.
pub(crate) fn report_viewport(width: u32, height: u32, hwnd: usize, api: &'static str) {
    if hwnd != 0 {
        crate::window::note_game_window(hwnd);
    }
    let cloak_hwnd = if hwnd != 0 {
        hwnd
    } else {
        crate::window::game_window()
    };
    capture::sync_cloak(cloak_hwnd);
    if width == 0 || height == 0 {
        return;
    }
    fullscreen::note_presented(width, height, hwnd);
    // Lock-free fast-path: steady-state presents repeat the exact same (w, h, hwnd, api).
    if !VIDEO.record_viewport(width, height, hwnd, api) {
        return;
    }
    log!("video: viewport {width}x{height} ({api}, hwnd=0x{hwnd:x})");
    // A new size of the game's frames in a pane: where it keeps its resolution may be
    // learned from it (saves/screen_learn.rs).
    if hwnd != 0 && hwnd == crate::window::game_window() && crate::window::virtual_size().is_some()
    {
        crate::saves::screen_learn::note_frames(width, height);
    }
    if crate::ipc::connected() {
        crate::ipc::send(HookMsg::Viewport {
            width,
            height,
            hwnd: hwnd as u64,
            api: api.to_string(),
        });
    }
}

/// Whether the overlay draws inside the game's frames from the start: the player set it
/// to (`PEERPARTY_DRAW=ingame`), or left it on `auto` where a window over the game
/// wouldn't show (Gamescope, wine.rs).
pub fn prefer_ingame() -> bool {
    crate::sys::wine::draw_ingame(
        std::env::var(peerparty_protocol::env::DRAW).ok().as_deref(),
        crate::sys::wine::prefer_ingame_overlay(),
    )
}

/// The graphics APIs whose present hooks go in, each once its module is loaded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Api {
    Dxgi,
    D3d9,
    Gl,
    Vulkan,
}

const NOT_TRIED: u8 = 0;
const INSTALLING: u8 = 1;
const HOOKED: u8 = 2;
/// Tried with its module loaded, and it couldn't be hooked: not tried again.
const FAILED: u8 = 3;

thread_local! {
    /// Bitmask of APIs currently inside `Api::try_install` on this thread, so a hook
    /// triggered by our own throwaway device creation can never self-deadlock on
    /// `INSTALL_LOCKS`.
    static IN_TRY_INSTALL: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
}

struct TryInstallGuard {
    prev: u8,
}

impl TryInstallGuard {
    fn enter(api: Api) -> Option<Self> {
        let bit = 1u8 << (api as u8);
        IN_TRY_INSTALL.with(|mask| {
            let prev = mask.get();
            if prev & bit != 0 {
                return None;
            }
            mask.set(prev | bit);
            Some(Self { prev })
        })
    }
}

impl Drop for TryInstallGuard {
    fn drop(&mut self) {
        IN_TRY_INSTALL.with(|mask| mask.set(self.prev));
    }
}

impl Api {
    const ALL: [Api; 4] = [Api::Dxgi, Api::D3d9, Api::Gl, Api::Vulkan];

    fn label(self) -> &'static str {
        match self {
            Api::Dxgi => "DXGI",
            Api::D3d9 => "Direct3D 9",
            Api::Gl => "OpenGL",
            Api::Vulkan => "Vulkan",
        }
    }

    /// The API a module the game loads belongs to (Direct3D 10, 11 and 12 all present
    /// through DXGI).
    fn of_module(name: &str) -> Option<Api> {
        match name.to_ascii_lowercase().as_str() {
            "dxgi.dll" | "d3d10.dll" | "d3d10_1.dll" | "d3d11.dll" | "d3d12.dll" => Some(Api::Dxgi),
            "d3d9.dll" => Some(Api::D3d9),
            "opengl32.dll" => Some(Api::Gl),
            "vulkan-1.dll" | "winevulkan.dll" => Some(Api::Vulkan),
            _ => None,
        }
    }

    /// Whether what its hooks are made from is loaded.
    fn loaded(self) -> bool {
        match self {
            Api::Dxgi => !com::module("dxgi.dll").is_null(),
            Api::D3d9 => !com::module("d3d9.dll").is_null(),
            Api::Gl => !com::module("opengl32.dll").is_null(),
            Api::Vulkan => !vulkan::module().is_null(),
        }
    }

    fn install(self) -> bool {
        match self {
            Api::Dxgi => dxgi::install(),
            Api::D3d9 => d3d9::install(),
            Api::Gl => gl::install(),
            Api::Vulkan => {
                vulkan::loaded();
                vulkan::install()
            }
        }
    }

    fn state(self) -> &'static AtomicU8 {
        &VIDEO.install_state[self as usize]
    }

    /// Installs its hooks unless they're in or already tried: Some(hooked) when this call
    /// tried, None when another thread already installed (after waiting for any in-flight
    /// install to finish), this thread is already installing it, or its module isn't loaded.
    fn try_install(self) -> Option<bool> {
        if matches!(self.state().load(Ordering::Acquire), HOOKED | FAILED) {
            return None;
        }
        let _reentry = TryInstallGuard::enter(self)?;
        let _guard = crate::sys::lock(&VIDEO.install_locks[self as usize]);
        if self.state().load(Ordering::Acquire) != NOT_TRIED {
            return None;
        }
        if !self.loaded() {
            return None;
        }
        self.state().store(INSTALLING, Ordering::Release);
        let ok = std::panic::catch_unwind(|| self.install()).unwrap_or(false);
        self.state()
            .store(if ok { HOOKED } else { FAILED }, Ordering::Release);
        Some(ok)
    }
}

fn should_spawn_install_thread(
    deferred_to_entry: bool,
    wanted: bool,
    vram_dxgi: bool,
    state: u8,
) -> bool {
    !deferred_to_entry && (wanted || vram_dxgi) && state == NOT_TRIED
}

/// The game loaded a module (watch.rs, under the loader lock). A graphics API's present
/// hooks go in when they're wanted and not in yet, from a thread once the load is through:
/// the throwaway device they're found with means calling into the module, which can't be
/// done under the loader lock or before its start-up ran. Vulkan's lookups go in at once,
/// before the game makes its device, when the overlay draws inside games or capture is
/// wanted. Direct3D 9 and DXGI arm lightweight entry-point detours here in split screen so
/// their full COM hooks go in synchronously before the game's first factory/device call
/// without spawning a racing background install thread.
pub fn module_loaded(name: &str, module: windows_sys::Win32::Foundation::HMODULE) {
    let Some(api) = Api::of_module(name) else {
        return;
    };
    if skipped() {
        return;
    }
    let deferred_to_entry = match api {
        Api::Vulkan
            if crate::ipc::enabled() && prefer_ingame()
                || capture::wanted()
                || vram::share().is_some() =>
        {
            vulkan::loaded_in_loader();
            false
        }
        Api::D3d9 => d3d9::redirect(module),
        Api::Dxgi => dxgi::redirect(name, module),
        _ => false,
    };
    let wanted = VIDEO.wanted.load(Ordering::Acquire);
    let vram_dxgi = api == Api::Dxgi && vram::share().is_some();
    let state = api.state().load(Ordering::Acquire);
    if !should_spawn_install_thread(deferred_to_entry, wanted, vram_dxgi, state) {
        return;
    }
    let module = name.to_string();
    let spawned = std::thread::Builder::new()
        .name("peerparty-video".into())
        .spawn(move || {
            if let Some(ok) = api.try_install() {
                log!(
                    "video: the game loaded {module} after the present hooks went in: {} {}",
                    api.label(),
                    if ok {
                        "hooked now"
                    } else {
                        "couldn't be hooked"
                    }
                );
            }
        });
    if spawned.is_err() {
        log!(
            "video: the game loaded {name}, but no thread could be started to hook {}",
            api.label()
        );
    }
}

/// Installs DXGI hooks synchronously (or waits for an in-flight install to complete),
/// called from `dxgi::redirect` before the game's first DXGI factory or D3D11/D3D12
/// device call so output mode enumeration and swap-chain creation never race a background
/// thread. Returns true once DXGI installation has settled (`HOOKED` or `FAILED`).
pub(super) fn ensure_dxgi_hooks() -> bool {
    if skipped() {
        return true;
    }
    VIDEO.wanted.store(true, Ordering::Release);
    if let Some(ok) = Api::Dxgi.try_install() {
        log!(
            "video: DXGI {} before the game's first factory/device call",
            if ok { "hooked" } else { "couldn't be hooked" }
        );
    }
    matches!(Api::Dxgi.state().load(Ordering::Acquire), HOOKED | FAILED)
}

/// Installs Direct3D 9 hooks synchronously (or waits for an in-flight install to complete),
/// called from `d3d9::redirect` before the game's first `Direct3DCreate9(Ex)` call so its
/// display-mode, device-creation and present hooks never race the background thread.
pub(super) fn ensure_d3d9_hooks() {
    if skipped() {
        return;
    }
    VIDEO.wanted.store(true, Ordering::Release);
    if let Some(ok) = Api::D3d9.try_install() {
        log!(
            "video: Direct3D 9 {} before the game's first Direct3DCreate9 call",
            if ok { "hooked" } else { "couldn't be hooked" }
        );
    }
}

/// Whether `module_loaded` acts on a module of this name.
pub fn is_graphics_module(name: &str) -> bool {
    Api::of_module(name).is_some()
}

/// The launcher made its overlay frame block: open it and hook the game's presents.
pub fn attach(name: &str) {
    if skipped() {
        return;
    }
    if !overlay::attach(name) {
        return;
    }
    ensure_hooks();
}

/// RAII guard for a thread-local `Cell<bool>` re-entrancy flag: sets it to `true` on
/// entry and restores the previous value on drop.
pub(super) struct FlagGuard {
    flag: &'static std::thread::LocalKey<std::cell::Cell<bool>>,
    prev: bool,
}

impl FlagGuard {
    pub(super) fn enter(flag: &'static std::thread::LocalKey<std::cell::Cell<bool>>) -> Self {
        let prev = flag.with(|f| f.replace(true));
        Self { flag, prev }
    }

    pub(super) fn is_outer(&self) -> bool {
        !self.prev
    }
}

impl Drop for FlagGuard {
    fn drop(&mut self) {
        self.flag.with(|f| f.set(self.prev));
    }
}

/// The session's window draws this copy's frames, or stops (`HostMsg::Capture`).
pub fn set_capture(
    enabled: bool,
    ring: Option<&str>,
    event: Option<&str>,
    pace: Option<&str>,
    pixels: bool,
) {
    if skipped() {
        if enabled {
            log!(
                "video: PEERPARTY_SKIP=present (or video) is set: this copy's frames never reach the split-screen window, which shows Windows' own picture of it instead (and nothing while it's hidden)"
            );
        }
        return;
    }
    capture::configure_as(enabled, ring, event, pace, pixels);

    if enabled {
        ensure_hooks();
        ensure_vulkan_capture_exports();
        attach_split_screen();
    }
}

/// Installs Vulkan loader export detours when capture activates after Vulkan hooks
/// are already installed, waiting on `install_locks[Api::Vulkan]` if an install is
/// currently in flight so an `INSTALLING` race cannot skip `patch_exports`.
fn ensure_vulkan_capture_exports() {
    let Some(_reentry) = TryInstallGuard::enter(Api::Vulkan) else {
        return;
    };
    let _guard = crate::sys::lock(&VIDEO.install_locks[Api::Vulkan as usize]);
    if Api::Vulkan.state().load(Ordering::Acquire) == HOOKED {
        vulkan::loaded();
    }
}

/// Drops any DXGI capture/drawer state bound to `hwnd` when that window is destroyed.
pub fn window_destroyed(hwnd: usize) {
    capture::clear_cloak(hwnd);
    fullscreen::forget_window(hwnd);
    forget_higher_layer(hwnd);
    if !skipped() {
        let _ = dxgi::window_destroyed(hwnd);
    }
}

/// Ensures graphics present/resize hooks are installed so a split-screen session receives
/// exact backbuffer dimensions (`HookMsg::Viewport`) on startup and resolution changes.
pub fn ensure_viewport_hooks() {
    if !skipped() {
        ensure_hooks();
    }
}

/// Installs split-screen-only Direct3D 9 hooks (`CreateDevice*` and `d3d9modes`) when
/// split screen activates after Direct3D 9 was already hooked for single-instance play.
pub fn attach_split_screen() {
    if skipped() {
        return;
    }
    let Some(_reentry) = TryInstallGuard::enter(Api::D3d9) else {
        return;
    };
    let _guard = crate::sys::lock(&VIDEO.install_locks[Api::D3d9 as usize]);
    if Api::D3d9.state().load(Ordering::Acquire) == HOOKED {
        d3d9::install_split_hooks();
    }
}

/// Whether `ensure_hooks` should eagerly install `api` on the calling (typically IPC)
/// thread rather than letting an armed early-entry detour install it synchronously on
/// the game's first factory/device call.
fn should_eager_install(deferred_to_entry: bool, state: u8) -> bool {
    !deferred_to_entry && state == NOT_TRIED
}

/// Installs the present hooks of every graphics API whose module is loaded and that
/// isn't hooked yet; the others go in when the game loads theirs (`module_loaded`) or,
/// when early entry-point detours are armed, on the game's first factory/device call.
/// Logged the first time, and whenever it hooks something.
fn ensure_hooks() {
    let first = !VIDEO.wanted.swap(true, Ordering::AcqRel);
    let (mut hooked, mut failed, mut later) = (Vec::new(), Vec::new(), Vec::new());
    for api in Api::ALL {
        let deferred_to_entry = api == Api::Dxgi && dxgi::has_early_redirect();
        if !should_eager_install(deferred_to_entry, api.state().load(Ordering::Acquire)) {
            if api.state().load(Ordering::Acquire) == NOT_TRIED {
                later.push(api.label());
            }
            continue;
        }
        match api.try_install() {
            Some(true) => hooked.push(api.label()),
            Some(false) => failed.push(api.label()),
            None if api.state().load(Ordering::Acquire) == NOT_TRIED => later.push(api.label()),
            None => {}
        }
    }
    if !first && hooked.is_empty() && failed.is_empty() {
        return;
    }
    let mut line = format!(
        "video: hooked {}",
        if hooked.is_empty() {
            "nothing now".to_string()
        } else {
            hooked.join(", ")
        }
    );
    if !failed.is_empty() {
        line += &format!("; {} loaded but couldn't be hooked", failed.join(", "));
    }
    if !later.is_empty() {
        line += &format!("; {} hooked if the game loads it", later.join(", "));
    }
    log!("{line}");
}

#[cfg(test)]
mod tests {
    use super::{
        Api, FAILED, HIGHER_LAYER_IDLE_MS, HIGHER_LAYER_REFRESH_MS, HOOKED, HigherLayerTracker,
        INSTALLING, MAX_HIGHER_LAYER_HWNDS, NOT_TRIED, TryInstallGuard, VideoState,
        higher_layer_presents, note_higher_layer_present, should_eager_install,
        should_spawn_install_thread, window_destroyed,
    };

    #[test]
    fn video_state_deduplicates_viewport_updates() {
        let state = VideoState::new();
        assert!(state.record_viewport(1280, 720, 0x100, "d3d11"));
        assert!(!state.record_viewport(1280, 720, 0x100, "d3d11"));
        assert!(state.record_viewport(1920, 1080, 0x100, "d3d11"));
        assert!(!state.record_viewport(1920, 1080, 0x100, "d3d11"));
        assert!(state.record_viewport(1920, 1080, 0x200, "d3d11"));
        assert!(state.record_viewport(1920, 1080, 0x200, "d3d12"));
        assert_eq!(
            *crate::sys::lock(&state.last_viewport),
            (1920, 1080, 0x200, "d3d12")
        );
    }

    #[test]
    fn early_redirect_suppresses_background_install_thread() {
        assert!(!should_spawn_install_thread(true, true, false, NOT_TRIED));
        assert!(!should_spawn_install_thread(true, true, true, NOT_TRIED));
        assert!(should_spawn_install_thread(false, true, false, NOT_TRIED));
        assert!(should_spawn_install_thread(false, false, true, NOT_TRIED));
        assert!(!should_spawn_install_thread(false, false, false, NOT_TRIED));
        assert!(!should_spawn_install_thread(false, true, false, INSTALLING));
        assert!(!should_spawn_install_thread(false, true, false, HOOKED));
        assert!(!should_spawn_install_thread(false, true, false, FAILED));
    }

    #[test]
    fn early_redirect_defers_eager_ipc_install() {
        assert!(!should_eager_install(true, NOT_TRIED));
        assert!(should_eager_install(false, NOT_TRIED));
        assert!(!should_eager_install(false, INSTALLING));
        assert!(!should_eager_install(false, HOOKED));
        assert!(!should_eager_install(false, FAILED));
    }

    #[test]
    fn graphics_modules_are_known_by_name() {
        assert_eq!(Api::of_module("D3D11.dll"), Some(Api::Dxgi));
        assert_eq!(Api::of_module("d3d12.dll"), Some(Api::Dxgi));
        assert_eq!(Api::of_module("dxgi.dll"), Some(Api::Dxgi));
        assert_eq!(Api::of_module("d3d9.dll"), Some(Api::D3d9));
        assert_eq!(Api::of_module("OPENGL32.DLL"), Some(Api::Gl));
        assert_eq!(Api::of_module("winevulkan.dll"), Some(Api::Vulkan));
        assert_eq!(Api::of_module("d3dcompiler_47.dll"), None);
    }

    #[test]
    fn try_install_reentrancy_guard_avoids_self_deadlock() {
        let _d3d9 = TryInstallGuard::enter(Api::D3d9).expect("first entry succeeds");
        assert!(
            TryInstallGuard::enter(Api::D3d9).is_none(),
            "same-thread re-entry into same API is rejected"
        );
        assert!(
            Api::D3d9.try_install().is_none(),
            "re-entrant try_install returns None instead of deadlocking"
        );
        let _dxgi =
            TryInstallGuard::enter(Api::Dxgi).expect("independent API can still be entered");
        assert!(TryInstallGuard::enter(Api::Dxgi).is_none());
        drop(_dxgi);
        assert!(
            TryInstallGuard::enter(Api::Dxgi).is_some(),
            "bit cleared after drop"
        );
    }

    #[test]
    fn higher_layer_tracker_tracks_expires_evicts_and_forgets() {
        let tracker = HigherLayerTracker::new();
        assert_eq!(tracker.active_at(0, 100), None);
        assert_eq!(tracker.active_at(0x100, 100), None);

        // Zero hwnd is ignored.
        tracker.note_at(0, "d3d11", 100);
        assert_eq!(tracker.active_at(0, 100), None);

        // Active on hwnd A only; independent OpenGL window B is unaffected.
        tracker.note_at(0x100, "d3d11", 100);
        assert_eq!(tracker.active_at(0x100, 100), Some("d3d11"));
        assert_eq!(
            tracker.active_at(0x100, 100 + HIGHER_LAYER_IDLE_MS - 1),
            Some("d3d11")
        );
        assert_eq!(tracker.active_at(0x200, 150), None);

        // Expires once idle for HIGHER_LAYER_IDLE_MS so legitimate API transitions work.
        assert_eq!(tracker.active_at(0x100, 100 + HIGHER_LAYER_IDLE_MS), None);

        // Refreshing updates the API and timestamp; forget clears immediately.
        tracker.note_at(0x100, "d3d9", 500);
        assert_eq!(tracker.active_at(0x100, 600), Some("d3d9"));
        tracker.note_at(0x100, "d3d12", 700);
        assert_eq!(tracker.active_at(0x100, 800), Some("d3d12"));
        tracker.forget(0x100);
        assert_eq!(tracker.active_at(0x100, 800), None);

        // Bounded LRU eviction: touching hwnd 1 promotes it so hwnd 2 is evicted.
        for i in 1..=MAX_HIGHER_LAYER_HWNDS {
            tracker.note_at(i, "d3d11", 1000 + i as u64);
        }
        tracker.note_at(1, "d3d11", 1050);
        tracker.note_at(99, "d3d11", 1060);
        assert_eq!(tracker.active_at(1, 1060), Some("d3d11"));
        assert_eq!(tracker.active_at(2, 1060), None);
        assert_eq!(tracker.active_at(99, 1060), Some("d3d11"));
    }

    #[test]
    fn higher_layer_tracker_refresh_cadence_and_stale_pruning() {
        let tracker = HigherLayerTracker::new();
        assert!(!tracker.needs_refresh_at(100));

        tracker.note_at(0x100, "d3d11", 1_000);
        assert!(!tracker.needs_refresh_at(1_000));
        assert!(!tracker.needs_refresh_at(1_000 + HIGHER_LAYER_REFRESH_MS - 1));
        assert!(tracker.needs_refresh_at(1_000 + HIGHER_LAYER_REFRESH_MS));

        // Refreshing resets the oldest timestamp so steady-state frames return to the fast path.
        tracker.note_at(0x100, "d3d11", 2_000);
        assert!(!tracker.needs_refresh_at(2_000));
        assert!(!tracker.needs_refresh_at(2_000 + HIGHER_LAYER_REFRESH_MS - 1));

        // With two windows, a stopped window keeps refresh armed until it expires and is pruned.
        tracker.note_at(0x200, "d3d11", 2_500);
        assert!(tracker.needs_refresh_at(2_000 + HIGHER_LAYER_REFRESH_MS));
        tracker.note_at(0x200, "d3d11", 3_100);
        assert!(
            tracker.needs_refresh_at(3_100),
            "older window 0x100 is still due for refresh"
        );
        // Once 0x100 passes HIGHER_LAYER_IDLE_MS, noting 0x200 prunes 0x100 and clears refresh.
        tracker.note_at(0x200, "d3d11", 2_000 + HIGHER_LAYER_IDLE_MS);
        assert!(!tracker.needs_refresh_at(2_000 + HIGHER_LAYER_IDLE_MS));
        assert_eq!(tracker.active_at(0x100, 2_000 + HIGHER_LAYER_IDLE_MS), None);
        assert_eq!(
            tracker.active_at(0x200, 2_000 + HIGHER_LAYER_IDLE_MS),
            Some("d3d11")
        );
    }

    #[test]
    fn higher_layer_suppression_clears_on_window_destroyed_and_capture_reset() {
        let _turn = super::capture::tests::scoped_capture_test();
        let (hwnd_a, hwnd_b) = (0xA0028usize, 0xB0028usize);
        assert_eq!(higher_layer_presents(hwnd_a), None);

        note_higher_layer_present(hwnd_a, "d3d11");
        assert_eq!(higher_layer_presents(hwnd_a), Some("d3d11"));
        assert_eq!(higher_layer_presents(hwnd_b), None);

        window_destroyed(hwnd_a);
        assert_eq!(
            higher_layer_presents(hwnd_a),
            None,
            "window teardown immediately releases OpenGL suppression"
        );

        note_higher_layer_present(hwnd_a, "d3d9");
        assert_eq!(higher_layer_presents(hwnd_a), Some("d3d9"));
        super::capture::reset();
        assert_eq!(higher_layer_presents(hwnd_a), None);
    }

    #[test]
    fn obs_vulkan_env_active_parses_values() {
        assert!(!super::obs_vulkan_env_active(None));
        assert!(!super::obs_vulkan_env_active(Some("")));
        assert!(!super::obs_vulkan_env_active(Some("   ")));
        assert!(!super::obs_vulkan_env_active(Some("0")));
        assert!(!super::obs_vulkan_env_active(Some("false")));
        assert!(!super::obs_vulkan_env_active(Some("OFF")));
        assert!(!super::obs_vulkan_env_active(Some(" no ")));
        assert!(super::obs_vulkan_env_active(Some("1")));
        assert!(super::obs_vulkan_env_active(Some("true")));
        assert!(super::obs_vulkan_env_active(Some("on")));
        assert!(super::obs_vulkan_env_active(Some("yes")));
    }

    #[test]
    fn should_probe_reshade_latches_and_throttles() {
        assert!(!super::should_probe_reshade(true, 0, 1));
        assert!(!super::should_probe_reshade(true, 1, 10_000));
        assert!(super::should_probe_reshade(false, 0, 1));
        assert!(!super::should_probe_reshade(
            false,
            100,
            100 + super::RESHADE_CHECK_INTERVAL_MS - 1
        ));
        assert!(super::should_probe_reshade(
            false,
            100,
            100 + super::RESHADE_CHECK_INTERVAL_MS
        ));
        assert!(!super::should_probe_reshade(false, 500, 100));
    }
}
