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
mod layers;
mod lru_table;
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

/// Standard COM `E_FAIL` HRESULT shared across video submodules.
pub(super) const E_FAIL: i32 = 0x8000_4005_u32 as i32;
/// Standard COM `E_POINTER` HRESULT shared across video submodules.
pub(super) const E_POINTER: i32 = 0x8000_4003_u32 as i32;

struct Pace {
    since: Instant,
    last: Instant,
    frames: u32,
    longest: Duration,
}

#[cfg(not(test))]
use layers::HigherLayerTracker;
#[cfg(test)]
use layers::{
    HIGHER_LAYER_IDLE_MS, HIGHER_LAYER_REFRESH_MS, HigherLayerTracker, MAX_HIGHER_LAYER_HWNDS,
    RESHADE_CHECK_INTERVAL_MS, obs_vulkan_env_active, should_probe_reshade,
};
pub(super) use layers::{obs_graphics_hook_loaded, obs_vulkan_hook_loaded, reshade_loaded};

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
    api_ptr: AtomicUsize,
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
            api_ptr: AtomicUsize::new(0),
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
        // SAFETY: `hwnd` is checked non-zero and `PostMessageW` safely rejects invalid handles.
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
    let ptr = api.as_ptr() as usize;
    if VIDEO.api_ptr.load(Ordering::Relaxed) == ptr {
        return;
    }
    let mut a = crate::sys::lock(&VIDEO.api);
    if *a != api {
        log!("video: drawing the overlay inside the game's {api} frames");
        *a = api;
    }
    VIDEO.api_ptr.store(ptr, Ordering::Release);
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
        if name.eq_ignore_ascii_case("dxgi.dll")
            || name.eq_ignore_ascii_case("d3d10.dll")
            || name.eq_ignore_ascii_case("d3d10_1.dll")
            || name.eq_ignore_ascii_case("d3d11.dll")
            || name.eq_ignore_ascii_case("d3d12.dll")
        {
            Some(Api::Dxgi)
        } else if name.eq_ignore_ascii_case("d3d9.dll") {
            Some(Api::D3d9)
        } else if name.eq_ignore_ascii_case("opengl32.dll") {
            Some(Api::Gl)
        } else if name.eq_ignore_ascii_case("vulkan-1.dll")
            || name.eq_ignore_ascii_case("winevulkan.dll")
        {
            Some(Api::Vulkan)
        } else {
            None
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
        match VIDEO.install_state.get(self as usize) {
            Some(s) => s,
            None => &VIDEO.install_state[0],
        }
    }

    /// Installs its hooks unless they're in or already tried: Some(hooked) when this call
    /// tried, None when another thread already installed (after waiting for any in-flight
    /// install to finish), this thread is already installing it, or its module isn't loaded.
    fn try_install(self) -> Option<bool> {
        if matches!(self.state().load(Ordering::Acquire), HOOKED | FAILED) {
            return None;
        }
        let _reentry = TryInstallGuard::enter(self)?;
        let _guard = crate::sys::lock(VIDEO.install_locks.get(self as usize)?);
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
/// Returns true once Direct3D 9 installation has settled (`HOOKED` or `FAILED`).
pub(super) fn ensure_d3d9_hooks() -> bool {
    if skipped() {
        return true;
    }
    VIDEO.wanted.store(true, Ordering::Release);
    if let Some(ok) = Api::D3d9.try_install() {
        log!(
            "video: Direct3D 9 {} before the game's first Direct3DCreate9 call",
            if ok { "hooked" } else { "couldn't be hooked" }
        );
    }
    matches!(Api::D3d9.state().load(Ordering::Acquire), HOOKED | FAILED)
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
    let Some(lock) = VIDEO.install_locks.get(Api::Vulkan as usize) else {
        return;
    };
    let _guard = crate::sys::lock(lock);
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

/// Clears cached module handles when a watched DLL unloads.
pub fn module_unloaded(base: usize) {
    if !skipped() {
        d3d9::module_unloaded(base);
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
    let Some(lock) = VIDEO.install_locks.get(Api::D3d9 as usize) else {
        return;
    };
    let _guard = crate::sys::lock(lock);
    if Api::D3d9.state().load(Ordering::Acquire) == HOOKED {
        d3d9::install_split_hooks();
    }
}

/// Whether `api` defers eager IPC-thread hook installation because its early-entry
/// detour is armed and waiting to install synchronously on the game's first
/// factory/device call.
fn api_defers_to_entry(api: Api, dxgi_redirect: bool, d3d9_redirect: bool) -> bool {
    match api {
        Api::Dxgi => dxgi_redirect,
        Api::D3d9 => d3d9_redirect,
        Api::Gl | Api::Vulkan => false,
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
        let deferred_to_entry =
            api_defers_to_entry(api, dxgi::has_early_redirect(), d3d9::has_early_redirect());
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

thread_local! {
    /// Inside the underlying DXGI `Present`/`Present1` call (excluding PeerParty's own
    /// `on_present` overlay/capture submissions) so `d3d12.rs` only promotes the queue
    /// DXGI itself submits on without forming a `d3d12 <-> dxgi` module cycle.
    static IN_REAL_PRESENT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether this thread is currently inside the underlying DXGI `Present`/`Present1` call.
pub(super) fn in_real_present() -> bool {
    IN_REAL_PRESENT.with(|p| p.get())
}

/// Marks this thread as inside the underlying DXGI `Present`/`Present1` call until dropped.
pub(super) fn enter_real_present() -> FlagGuard {
    FlagGuard::enter(&IN_REAL_PRESENT)
}

#[cfg(test)]
mod tests;
