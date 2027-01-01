//! OpenGL games: `wglSwapBuffers`, and `wglSwapLayerBuffers` and gdi32's `SwapBuffers`,
//! which a game may call instead (under Wine gdi32's doesn't go through opengl32's); a
//! swap that runs another of them inside is seen once. The overlay is drawn with an
//! OpenGL context of PeerParty's own, made on the game's device context (so it shares its
//! pixel format and default framebuffer): the game's context is set aside for the draw and
//! put back after, and none of its GL state is touched. The drawing is OpenGL 1.1
//! (immediate mode, a BGRA texture, premultiplied blending), all from opengl32's own
//! exports.
//!
//! The same context copies the frame for the session's window when it draws this copy's
//! frames (glcapture.rs), after the overlay, in the same turn as current. One context per
//! window, whatever device context the game swaps with (a game may get a new one from
//! `GetDC` every frame); it goes with the window, and its GL objects are freed with it
//! current where that still works.
//!
//! The viewport is reported at every swap, with or without the overlay or capture. Under a
//! GL-on-Vulkan driver (Zink) the Vulkan hooks see the frames last and draw and copy them
//! there (`super::lower_layer_presents`).

use peerparty_base::sync::traced::Mutex;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use crate::sys::detour::DetourSlot;

use super::com;
use super::frame;

#[path = "gl_hooks.rs"]
mod gl_hooks;
#[path = "glcapture.rs"]
mod glcapture;
use crate::log;

#[cfg(test)]
pub(crate) use gl_hooks::desired_swap_interval;
#[cfg(test)]
use gl_hooks::{IN_SWAP, detach_capture_for_context, rect_size, swapping, teardown_dc_candidate};
use gl_hooks::{
    SwapControl, client_size, current_swap_interval, delete_context_hook, draw, dwm_flush_hook,
    gdi_swap_hook, swap_hook, swap_layer_hook, sync_swap_interval,
};

type Swap = unsafe extern "system" fn(usize) -> i32;
type SwapLayer = unsafe extern "system" fn(usize, u32) -> i32;
type DeleteContext = unsafe extern "system" fn(usize) -> i32;
type DwmFlush = unsafe extern "system" fn() -> i32;

/// Detours installed for OpenGL swap, context teardown, and DWM sync entry points.
struct GlHooks {
    swap: DetourSlot<Swap>,
    swap_layer: DetourSlot<SwapLayer>,
    gdi_swap: DetourSlot<Swap>,
    delete_context: DetourSlot<DeleteContext>,
    dwm_flush: DetourSlot<DwmFlush>,
}

impl GlHooks {
    const fn new() -> Self {
        Self {
            swap: DetourSlot::new(),
            swap_layer: DetourSlot::new(),
            gdi_swap: DetourSlot::new(),
            delete_context: DetourSlot::new(),
            dwm_flush: DetourSlot::new(),
        }
    }
}

static HOOKS: GlHooks = GlHooks::new();

struct Gl {
    make_current: unsafe extern "system" fn(usize, usize) -> i32,
    create_context: unsafe extern "system" fn(usize) -> usize,
    delete_context: unsafe extern "system" fn(usize) -> i32,
    get_context: unsafe extern "system" fn() -> usize,
    get_dc: unsafe extern "system" fn() -> usize,
    viewport: unsafe extern "system" fn(i32, i32, i32, i32),
    matrix_mode: unsafe extern "system" fn(u32),
    load_identity: unsafe extern "system" fn(),
    ortho: unsafe extern "system" fn(f64, f64, f64, f64, f64, f64),
    enable: unsafe extern "system" fn(u32),
    disable: unsafe extern "system" fn(u32),
    blend_func: unsafe extern "system" fn(u32, u32),
    gen_textures: unsafe extern "system" fn(i32, *mut u32),
    delete_textures: unsafe extern "system" fn(i32, *const u32),
    bind_texture: unsafe extern "system" fn(u32, u32),
    tex_parameteri: unsafe extern "system" fn(u32, u32, i32),
    pixel_storei: unsafe extern "system" fn(u32, i32),
    tex_image: unsafe extern "system" fn(u32, i32, i32, i32, i32, i32, u32, u32, *const u8),
    tex_sub_image: unsafe extern "system" fn(u32, i32, i32, i32, i32, i32, u32, u32, *const u8),
    begin: unsafe extern "system" fn(u32),
    end: unsafe extern "system" fn(),
    tex_coord: unsafe extern "system" fn(f32, f32),
    vertex: unsafe extern "system" fn(f32, f32),
    color: unsafe extern "system" fn(f32, f32, f32, f32),
    tex_env: unsafe extern "system" fn(u32, u32, i32),
    flush: unsafe extern "system" fn(),
}

/// PeerParty's per-window OpenGL state: an optional private context (created lazily for
/// overlay rendering or swaps without a current game context), the overlay texture, and
/// capture/readback state tied to `capture_ctx`.
struct Ctx {
    /// The device context it was last used on.
    dc: usize,
    /// The window (0: a device context without one, known by `dc`).
    hwnd: usize,
    /// PeerParty's private OpenGL context (0 until lazily created for overlay rendering
    /// or when the game swaps with no current context).
    ctx: usize,
    /// The OpenGL context (`old_ctx` or `ctx`) that owns `capture` and `readback`.
    capture_ctx: usize,
    tex: u32,
    size: (u32, u32),
    seq: Option<u32>,
    /// Shared textures, tried once (None inside: the driver can't share them, and the
    /// frames are read back instead).
    capture: Option<Option<glcapture::GlCapture>>,
    /// Frames read back (pixel mode, or without shared textures), tried once.
    readback: Option<Option<glcapture::GlReadback>>,
    /// Client dimensions at the last real `SwapBuffers` for this window; a resize (or
    /// first frame) forces a real swap so the WGL ICD reallocates its default framebuffer.
    last_real_swap_size: Option<(u32, u32)>,
    /// Consecutive hidden-window swaps skipped since the last real `SwapBuffers`.
    skipped_since_real: u32,
}

/// Key identifying a tracked OpenGL context: window handle when non-zero, else DC.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum CtxKey {
    Hwnd(usize),
    Dc(usize),
}

impl CtxKey {
    const fn of(dc: usize, hwnd: usize) -> Self {
        if hwnd != 0 {
            Self::Hwnd(hwnd)
        } else {
            Self::Dc(dc)
        }
    }
}

/// Bounded LRU table of per-window OpenGL contexts keyed by [`CtxKey`].
type CtxTable<T> = super::lru_table::LruTable<CtxKey, T>;

/// Consolidated OpenGL backend state.
///
/// Lock discipline: `ctx` (`video.gl.ctx`) is a leaf lock — never acquire another
/// `hook_video` mutex while holding it; `gl`, `swap_control`, and `skip_swap_enabled`
/// are one-shot `OnceLock` caches initialized outside or independently of `ctx`.
struct GlState {
    gl: OnceLock<Gl>,
    ctx: Mutex<CtxTable<Ctx>>,
    /// Lock-free mirror of `!ctx.is_empty()` so `release_window_capture` skips locking on
    /// steady-state translated swaps where OpenGL never initialized a context entry.
    has_ctx: AtomicBool,
    /// True once `capture::dmabuf_active()` has bypassed Wine OpenGL CPU readback and
    /// released any prior `GlReadback` resources.
    dmabuf_bypass: AtomicBool,
    /// Swap counter used to throttle `evict_gone`.
    evict_counter: AtomicU32,
    /// Swap counter used to throttle `obs_graphics_hook_loaded` / `reshade_loaded`.
    obs_check_counter: AtomicU32,
    /// Cached result of the most recent OBS graphics-hook check.
    obs_loaded: AtomicBool,
    /// Cached result of the most recent ReShade check.
    reshade_loaded: AtomicBool,
    skip_swap_enabled: OnceLock<bool>,
    skip_swap_logged: AtomicBool,
    obs_skip_swap_logged: AtomicBool,
    reshade_skip_swap_logged: AtomicBool,
    /// True while OpenGL is the active presenting API (cleared when yielding to DXGI/D3D9/Vulkan).
    gl_active: AtomicBool,
    /// Paced-swap counter used to throttle lazy `dwmapi!DwmFlush` hooking until installed.
    dwm_check_counter: AtomicU32,
    swap_control: OnceLock<Option<SwapControl>>,
}

impl GlState {
    const fn new() -> Self {
        Self {
            gl: OnceLock::new(),
            ctx: Mutex::new("video.gl.ctx", CtxTable::new(MAX_CTX)),
            has_ctx: AtomicBool::new(false),
            dmabuf_bypass: AtomicBool::new(false),
            evict_counter: AtomicU32::new(0),
            obs_check_counter: AtomicU32::new(0),
            obs_loaded: AtomicBool::new(false),
            reshade_loaded: AtomicBool::new(false),
            skip_swap_enabled: OnceLock::new(),
            skip_swap_logged: AtomicBool::new(false),
            obs_skip_swap_logged: AtomicBool::new(false),
            reshade_skip_swap_logged: AtomicBool::new(false),
            gl_active: AtomicBool::new(false),
            dwm_check_counter: AtomicU32::new(0),
            swap_control: OnceLock::new(),
        }
    }
}

static STATE: GlState = GlState::new();
/// At most this many are kept: the oldest goes first.
const MAX_CTX: usize = 8;
/// How many swaps between periodic `evict_gone` (`IsWindow`) sweeps on steady-state hits.
const EVICT_CHECK_INTERVAL: u32 = 120;
/// How many swaps between periodic OBS graphics-hook presence checks (`GetModuleHandleW`).
const OBS_CHECK_INTERVAL: u32 = 60;
/// How many consecutive hidden-window swaps may be skipped before letting one real
/// `SwapBuffers` through to keep WGL ICD backbuffer resize / DWM state healthy.
const KEEPALIVE_SWAP_INTERVAL: u32 = 60;

/// Returns `true` when `evict_gone` should sweep dead windows: always on a context miss
/// (new window/DC) or once every `EVICT_CHECK_INTERVAL` swaps.
pub(crate) fn should_evict_gone(ctx_miss: bool, tick: u32) -> bool {
    ctx_miss || tick.is_multiple_of(EVICT_CHECK_INTERVAL)
}

/// Returns `true` when `swap_turn` should re-probe `GetModuleHandleW` for OBS Game Capture.
/// Frame 0 probes immediately; subsequent probes run every `OBS_CHECK_INTERVAL` frames.
pub(crate) fn should_check_obs(tick: u32) -> bool {
    tick.is_multiple_of(OBS_CHECK_INTERVAL)
}

/// Returns `true` when Wine-side OpenGL frame capture should run: split-screen capture
/// is enabled and the native Linux DMA-BUF capture layer is not already active.
pub(crate) fn should_capture_gl(cap_enabled: bool, dmabuf_active: bool) -> bool {
    cap_enabled && !dmabuf_active
}

/// Returns `true` unless `PEERPARTY_GL_SKIP_SWAP` is explicitly disabled (`0`/`off`/`false`/`no`).
pub(crate) fn check_gl_skip_swap(val: Option<&str>) -> bool {
    val.and_then(peerparty_protocol::env::parse_bool) != Some(false)
}

/// Returns `true` when hidden-window OpenGL swap skipping is allowed: not disabled by
/// `PEERPARTY_GL_SKIP_SWAP` and OBS Game Capture is not loaded (so OBS's inner swap
/// hook runs at full framerate rather than the ~1 FPS keepalive cadence).
pub(crate) fn allow_gl_skip_swap(skip_enabled: bool, obs_loaded: bool) -> bool {
    skip_enabled && !obs_loaded
}

fn gl_skip_swap_enabled() -> bool {
    *STATE.skip_swap_enabled.get_or_init(|| {
        let val = std::env::var(peerparty_protocol::env::GL_SKIP_SWAP).ok();
        check_gl_skip_swap(val.as_deref())
    })
}

/// Pure decision helper: whether the real WGL/GDI `SwapBuffers` call can be skipped for
/// this frame.
///
/// Requires GPU-shared capture to have succeeded for this frame, the split-screen GPU
/// compositor to be live, pacing to be safe (either PeerParty's pacer is active or the
/// game itself has VSync disabled), matching dimensions since the last real swap, and
/// fewer than `KEEPALIVE_SWAP_INTERVAL - 1` consecutive skipped swaps.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SkipRealSwapParams {
    pub skip_enabled: bool,
    pub captured_gpu: bool,
    pub compositor_live: bool,
    pub pacing_wanted: bool,
    pub game_swap_interval: Option<i32>,
    pub size: Option<(u32, u32)>,
    pub last_real_swap_size: Option<(u32, u32)>,
    pub skipped_since_real: u32,
}

pub(crate) fn should_skip_real_swap(p: SkipRealSwapParams) -> bool {
    if !p.skip_enabled || !p.captured_gpu || !p.compositor_live {
        return false;
    }
    let pacing_safe = p.pacing_wanted || p.game_swap_interval == Some(0);
    if !pacing_safe {
        return false;
    }
    let Some((w, h)) = p.size else { return false };
    if w == 0 || h == 0 || p.last_real_swap_size != Some((w, h)) {
        return false;
    }
    p.skipped_since_real.saturating_add(1) < KEEPALIVE_SWAP_INTERVAL
}

fn gl() -> Option<&'static Gl> {
    if let Some(g) = STATE.gl.get() {
        return Some(g);
    }
    let m = com::module("opengl32.dll");
    if m.is_null() {
        return None;
    }
    macro_rules! f {
        ($n:literal, $ty:ty) => {{
            // SAFETY: Resolved export from `opengl32.dll` matches its corresponding `Gl` field signature.
            unsafe { std::mem::transmute::<usize, $ty>(com::proc(m, $n)?) }
        }};
    }
    let g = Gl {
        make_current: f!(
            c"wglMakeCurrent",
            unsafe extern "system" fn(usize, usize) -> i32
        ),
        create_context: f!(
            c"wglCreateContext",
            unsafe extern "system" fn(usize) -> usize
        ),
        delete_context: f!(c"wglDeleteContext", unsafe extern "system" fn(usize) -> i32),
        get_context: f!(
            c"wglGetCurrentContext",
            unsafe extern "system" fn() -> usize
        ),
        get_dc: f!(c"wglGetCurrentDC", unsafe extern "system" fn() -> usize),
        viewport: f!(c"glViewport", unsafe extern "system" fn(i32, i32, i32, i32)),
        matrix_mode: f!(c"glMatrixMode", unsafe extern "system" fn(u32)),
        load_identity: f!(c"glLoadIdentity", unsafe extern "system" fn()),
        ortho: f!(
            c"glOrtho",
            unsafe extern "system" fn(f64, f64, f64, f64, f64, f64)
        ),
        enable: f!(c"glEnable", unsafe extern "system" fn(u32)),
        disable: f!(c"glDisable", unsafe extern "system" fn(u32)),
        blend_func: f!(c"glBlendFunc", unsafe extern "system" fn(u32, u32)),
        gen_textures: f!(c"glGenTextures", unsafe extern "system" fn(i32, *mut u32)),
        delete_textures: f!(
            c"glDeleteTextures",
            unsafe extern "system" fn(i32, *const u32)
        ),
        bind_texture: f!(c"glBindTexture", unsafe extern "system" fn(u32, u32)),
        tex_parameteri: f!(c"glTexParameteri", unsafe extern "system" fn(u32, u32, i32)),
        pixel_storei: f!(c"glPixelStorei", unsafe extern "system" fn(u32, i32)),
        tex_image: f!(
            c"glTexImage2D",
            unsafe extern "system" fn(u32, i32, i32, i32, i32, i32, u32, u32, *const u8)
        ),
        tex_sub_image: f!(
            c"glTexSubImage2D",
            unsafe extern "system" fn(u32, i32, i32, i32, i32, i32, u32, u32, *const u8)
        ),
        begin: f!(c"glBegin", unsafe extern "system" fn(u32)),
        end: f!(c"glEnd", unsafe extern "system" fn()),
        tex_coord: f!(c"glTexCoord2f", unsafe extern "system" fn(f32, f32)),
        vertex: f!(c"glVertex2f", unsafe extern "system" fn(f32, f32)),
        color: f!(c"glColor4f", unsafe extern "system" fn(f32, f32, f32, f32)),
        tex_env: f!(c"glTexEnvi", unsafe extern "system" fn(u32, u32, i32)),
        flush: f!(c"glFlush", unsafe extern "system" fn()),
    };
    let _ = STATE.gl.set(g);
    STATE.gl.get()
}

/// Detours `addr` with `detour` (once). Callers resolve `addr` outside the hook lock so
/// `GetProcAddress` / `GetModuleHandleW` never acquire the loader lock under `HOOK_LOCK`.
fn arm<T>(slot: &'static DetourSlot<T>, addr: Option<usize>, name: &str, detour: T) -> bool
where
    T: retour::Function + Copy + Send + Sync + 'static,
{
    let Some(addr) = addr else { return false };
    // SAFETY: Caller resolved `addr` for the exact Windows/WGL export matching `T`.
    let target: T = unsafe { T::from_ptr(addr as *const ()) };
    crate::sys::detour::try_arm(slot.as_once_lock(), target, detour, "present", name, true)
        == crate::sys::detour::Armed::Hooked
}

pub fn install() -> bool {
    let m = com::module("opengl32.dll");
    let Some(swap) = com::proc(m, c"wglSwapBuffers") else {
        return false;
    };
    if gl().is_none() {
        return false;
    }
    // Resolve every export before detouring: GetModuleHandleW / GetProcAddress acquire
    // the loader lock (under Wine especially), while module-load callbacks take HOOK_LOCK
    // under the loader lock.
    let layer_addr = com::proc(m, c"wglSwapLayerBuffers").filter(|&a| a != swap);
    let gdi_addr = com::proc(com::module("gdi32.dll"), c"SwapBuffers")
        .filter(|&a| a != swap && Some(a) != layer_addr);
    let delete_ctx_addr = com::proc(m, c"wglDeleteContext");
    crate::sys::detour::batch(|| {
        if !arm(&HOOKS.swap, Some(swap), "wglSwapBuffers", swap_hook as Swap) {
            return;
        }
        arm(
            &HOOKS.swap_layer,
            layer_addr,
            "wglSwapLayerBuffers",
            swap_layer_hook as SwapLayer,
        );
        arm(
            &HOOKS.gdi_swap,
            gdi_addr,
            "SwapBuffers",
            gdi_swap_hook as Swap,
        );
        arm(
            &HOOKS.delete_context,
            delete_ctx_addr,
            "wglDeleteContext",
            delete_context_hook as DeleteContext,
        );
    });
    if !HOOKS.swap.get().is_some_and(|h| h.is_enabled()) {
        return false;
    }
    let layer = HOOKS.swap_layer.get().is_some_and(|h| h.is_enabled());
    let gdi = HOOKS.gdi_swap.get().is_some_and(|h| h.is_enabled());
    let del = HOOKS.delete_context.get().is_some_and(|h| h.is_enabled());
    log!(
        "present: OpenGL's swaps hooked (wglSwapBuffers{}{}{})",
        if layer { ", wglSwapLayerBuffers" } else { "" },
        if gdi { ", gdi32 SwapBuffers" } else { "" },
        if del { ", wglDeleteContext" } else { "" }
    );
    true
}

fn try_install_dwm_flush() {
    if HOOKS.dwm_flush.get().is_some() {
        return;
    }
    let dwm_addr = com::proc(com::module("dwmapi.dll"), c"DwmFlush");
    if dwm_addr.is_none() {
        return;
    }
    crate::sys::detour::batch(|| {
        arm(
            &HOOKS.dwm_flush,
            dwm_addr,
            "DwmFlush",
            dwm_flush_hook as DwmFlush,
        );
    });
    if HOOKS.dwm_flush.get().is_some_and(|h| h.is_enabled()) {
        log!("present: dwmapi DwmFlush hooked for OpenGL frame pacing");
    }
}

const TEXTURE_2D: u32 = 0x0DE1;
const BGRA: u32 = 0x80E1;
const UNSIGNED_BYTE: u32 = 0x1401;

fn is_window(hwnd: usize) -> bool {
    // SAFETY: `IsWindow` safely validates an arbitrary `HWND` value.
    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::IsWindow(hwnd as _) != 0 }
}

fn real_delete_context(g: &Gl, hglrc: usize) -> i32 {
    if let Some(d) = HOOKS.delete_context.get() {
        // SAFETY: Forwards `wglDeleteContext` to the original trampoline.
        unsafe { d.call(hglrc) }
    } else {
        // SAFETY: Calls unhooked `wglDeleteContext` directly.
        unsafe { (g.delete_context)(hglrc) }
    }
}

/// Lets go of `c`: its GL objects are freed only when their owning context is current
/// (or can be made current if it is PeerParty's private context on a live window); else
/// abandoned so no GL call reaches an unrelated context. The calling thread's context is
/// put back.
fn retire(g: &Gl, mut c: Ctx) {
    // SAFETY: `wglGetCurrentDC` / `wglGetCurrentContext` have no preconditions.
    let (old_dc, old_ctx) = unsafe { ((g.get_dc)(), (g.get_context)()) };
    if c.capture_ctx != 0 && c.capture_ctx == old_ctx && c.capture_ctx != c.ctx {
        c.capture = None;
        c.readback = None;
    }
    if c.ctx != 0 {
        let current = if c.hwnd == 0 || is_window(c.hwnd) {
            // SAFETY: Window is live (or windowless) and `c.ctx` is PeerParty's private context.
            unsafe { (g.make_current)(c.dc, c.ctx) != 0 }
        } else {
            false
        };
        if current {
            if c.tex != 0 {
                // SAFETY: `c.ctx` is current on this thread and owns `c.tex`.
                unsafe { (g.delete_textures)(1, &c.tex) };
            }
            if c.capture_ctx == c.ctx {
                c.capture = None;
                c.readback = None;
            }
            // SAFETY: Restoring caller's previous DC and context.
            unsafe { (g.make_current)(old_dc, old_ctx) };
        } else if old_ctx != 0 {
            // SAFETY: `wglGetCurrentContext` has no preconditions.
            if unsafe { (g.get_context)() } != old_ctx {
                // SAFETY: Restoring caller's previous DC and context.
                unsafe { (g.make_current)(old_dc, old_ctx) };
            }
        }
        real_delete_context(g, c.ctx);
    }
    // Any remaining capture/readback objects belong to a context that isn't current.
    if let Some(Some(cap)) = c.capture.take() {
        cap.abandon();
    }
    if let Some(Some(r)) = c.readback.take() {
        r.abandon();
    }
}

/// Removes the contexts of windows that are gone so the caller can retire them outside `STATE.ctx`.
fn take_evicted_gone(all: &mut CtxTable<Ctx>) -> Vec<Ctx> {
    let gone = all.remove_where(|c| c.hwnd != 0 && !is_window(c.hwnd));
    for c in &gone {
        log!(
            "video: an OpenGL window (0x{:x}) is gone; PeerParty's context on it goes too",
            c.hwnd
        );
    }
    STATE.has_ctx.store(!all.is_empty(), Ordering::Release);
    gone
}

/// Drops any OpenGL overlay/capture state previously bound to `hwnd` when a higher-level
/// graphics API (DXGI/D3D11/D3D12/D3D9) is actively presenting on that same window.
fn release_window_capture(hwnd: usize) {
    if hwnd == 0 || !STATE.has_ctx.load(Ordering::Acquire) {
        return;
    }
    let removed = {
        let mut all = crate::sys::lock(&STATE.ctx);
        let removed = all.remove(CtxKey::Hwnd(hwnd));
        STATE.has_ctx.store(!all.is_empty(), Ordering::Release);
        removed
    };
    if let Some(c) = removed
        && let Some(g) = gl()
    {
        retire(g, c);
    }
}

/// Ensures `c.capture` and `c.readback` belong to `active_ctx`. If the game switched to
/// a different OpenGL context on this window, abandons the stale objects (without issuing
/// GL calls on the wrong context) so they are cleanly recreated in `active_ctx`.
fn sync_capture_ctx(c: &mut Ctx, active_ctx: usize) {
    if c.capture_ctx != 0 && c.capture_ctx != active_ctx {
        if let Some(Some(cap)) = c.capture.take() {
            cap.abandon();
        }
        if let Some(Some(r)) = c.readback.take() {
            r.abandon();
        }
    }
    c.capture_ctx = active_ctx;
}

/// Our state for `hwnd` (or, without a window, for `dc`), touched as the most recently
/// used, with `dc` updated. PeerParty's private WGL context (`c.ctx`) is created lazily
/// only when `need_private_ctx` is true (overlay rendering or no current game context).
fn own<'a>(
    g: &Gl,
    all: &'a mut CtxTable<Ctx>,
    dc: usize,
    hwnd: usize,
    need_private_ctx: bool,
    to_retire: &mut Vec<Ctx>,
) -> Option<&'a mut Ctx> {
    let key = CtxKey::of(dc, hwnd);
    if all.contains(key) {
        let c = all.get_mut(key)?;
        c.dc = dc;
        if need_private_ctx && c.ctx == 0 {
            // SAFETY: `dc` is the live swap DC passed by the game.
            let ctx = unsafe { (g.create_context)(dc) };
            if ctx == 0 {
                crate::log_throttled!(2, |n| log!(
                    "video: no OpenGL context of PeerParty's could be made on the game's device context (call {n})"
                ));
                return None;
            }
            c.ctx = ctx;
        }
        return Some(c);
    }
    let ctx = if need_private_ctx {
        // SAFETY: `dc` is the live swap DC passed by the game.
        let ctx = unsafe { (g.create_context)(dc) };
        if ctx == 0 {
            crate::log_throttled!(2, |n| log!(
                "video: no OpenGL context of PeerParty's could be made on the game's device context (call {n})"
            ));
            return None;
        }
        ctx
    } else {
        0
    };
    let (evicted, replaced) = all.insert_replacing(
        key,
        Ctx {
            dc,
            hwnd,
            ctx,
            capture_ctx: 0,
            tex: 0,
            size: (0, 0),
            seq: None,
            capture: None,
            readback: None,
            last_real_swap_size: None,
            skipped_since_real: 0,
        },
    );
    if let Some(evicted) = evicted {
        to_retire.push(evicted);
    }
    if let Some(replaced) = replaced {
        to_retire.push(replaced);
    }
    STATE.has_ctx.store(true, Ordering::Release);
    all.peek_mut(key)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SwapOutcome {
    handled: bool,
    skip_real: bool,
}

/// At each swap of `dc`: the viewport reported, then, in PeerParty's context made current
/// once, the overlay drawn and the frame copied for the session's window. Sets
/// `handled = false` when a higher-level API (DXGI/D3D11/D3D12/D3D9 via WineD3D) or a
/// lower translation layer (Zink/Vulkan) owns the window's frames instead, and
/// `skip_real = true` when the hidden game window's `SwapBuffers` can be elided safely.
fn on_swap(dc: usize) -> SwapOutcome {
    let size = client_size(dc);
    let hwnd = size.map_or(0, |s| s.2);
    if let Some(higher_api) = super::higher_layer_presents(hwnd) {
        STATE.gl_active.store(false, Ordering::Release);
        crate::log_throttled!(2, |n| log!(
            "video: ignoring OpenGL swap on hwnd 0x{hwnd:x} while {higher_api} is active on the same window (call {n})"
        ));
        release_window_capture(hwnd);
        return SwapOutcome {
            handled: false,
            skip_real: false,
        };
    }
    if let Some((w, h, hwnd)) = size {
        super::report_viewport(w, h, hwnd, "opengl");
    }
    if super::lower_layer_presents(|| hwnd) {
        STATE.gl_active.store(false, Ordering::Release);
        return SwapOutcome {
            handled: false,
            skip_real: false,
        };
    }
    STATE.gl_active.store(true, Ordering::Release);
    super::presented();
    let pacing_wanted = super::capture::pacing_wanted();
    if pacing_wanted && HOOKS.dwm_flush.get().is_none() {
        let tick = STATE.dwm_check_counter.fetch_add(1, Ordering::Relaxed);
        if should_check_obs(tick) {
            try_install_dwm_flush();
        }
    }
    sync_swap_interval(pacing_wanted);
    let dmabuf = super::capture::dmabuf_active();
    let cap = should_capture_gl(super::capture::enabled(), dmabuf);
    let drop_readback = if dmabuf {
        let first = !STATE.dmabuf_bypass.swap(true, Ordering::AcqRel);
        if first {
            log!("video: zero-copy DMA-BUF active; skipping OpenGL CPU pixel readback");
        }
        first
    } else {
        if STATE.dmabuf_bypass.swap(false, Ordering::AcqRel) {
            log!("video: zero-copy DMA-BUF inactive; resuming OpenGL CPU pixel readback");
        }
        false
    };
    let skip_real = swap_turn(dc, size, frame(), cap, drop_readback, pacing_wanted);
    SwapOutcome {
        handled: true,
        skip_real,
    }
}

/// Draws the overlay `f` (using PeerParty's private context when present) and copies the
/// frame when `cap`. For pure capture (`f.is_none()`) with an active game context, runs
/// directly inside the game's current OpenGL context with a minimal RAII state guard,
/// eliminating both `wglMakeCurrent` context switches per frame. Returns `true` when the
/// hidden window's real `SwapBuffers` can be skipped for this frame.
fn swap_turn(
    dc: usize,
    size: Option<(u32, u32, usize)>,
    f: Option<super::Frame>,
    cap: bool,
    drop_readback: bool,
    pacing_wanted: bool,
) -> bool {
    let hwnd = size.map_or(0, |s| s.2);
    if f.is_none() && !cap && !drop_readback {
        return false;
    }
    let Some(g) = gl() else { return false };
    let env_skip_enabled = gl_skip_swap_enabled();
    let (obs_loaded, reshade_loaded) = if cap && env_skip_enabled {
        let tick = STATE.obs_check_counter.fetch_add(1, Ordering::Relaxed);
        if should_check_obs(tick) {
            let obs = super::obs_graphics_hook_loaded();
            let reshade = super::reshade_loaded();
            STATE.obs_loaded.store(obs, Ordering::Relaxed);
            STATE.reshade_loaded.store(reshade, Ordering::Relaxed);
            (obs, reshade)
        } else {
            (
                STATE.obs_loaded.load(Ordering::Relaxed),
                STATE.reshade_loaded.load(Ordering::Relaxed),
            )
        }
    } else {
        (false, false)
    };
    let key = CtxKey::of(dc, hwnd);
    let mut evicted = Vec::new();
    let mut all = crate::sys::lock(&STATE.ctx);
    let ctx_miss = !all.contains(key);
    if !all.is_empty() {
        let tick = STATE.evict_counter.fetch_add(1, Ordering::Relaxed);
        if should_evict_gone(ctx_miss, tick) {
            evicted = take_evicted_gone(&mut all);
        }
    }
    if f.is_none() && !cap && !all.any(|c| c.readback.is_some()) {
        drop(all);
        for c in evicted {
            retire(g, c);
        }
        return false;
    }
    if !evicted.is_empty() {
        drop(all);
        for c in evicted {
            retire(g, c);
        }
        all = crate::sys::lock(&STATE.ctx);
    }
    // SAFETY: `wglGetCurrentDC` / `wglGetCurrentContext` have no preconditions.
    let (old_dc, old_ctx) = unsafe { ((g.get_dc)(), (g.get_context)()) };
    let need_private_ctx = f.is_some() || old_ctx == 0;
    let mut to_retire = Vec::new();
    let mut deferred_copy: Option<(usize, u32, u32)> = None;
    let mut deferred_readback: Option<Option<glcapture::GlReadback>> = None;
    let mut restore_after_draw = false;
    let mut ensure_failed = false;

    if need_private_ctx {
        let mut current = false;
        for attempt in 0..2 {
            let Some(c) = own(g, &mut all, dc, hwnd, true, &mut to_retire) else {
                ensure_failed = true;
                break;
            };
            // SAFETY: `dc` is live and `c.ctx` is PeerParty's private context.
            if unsafe { (g.make_current)(dc, c.ctx) } != 0 {
                current = true;
                break;
            }
            // Not on this device context (a window made where a gone one was, with another
            // pixel format): a new one, once.
            if let Some(c) = all.remove(key) {
                STATE.has_ctx.store(!all.is_empty(), Ordering::Release);
                to_retire.push(c);
            }
            if !to_retire.is_empty() {
                drop(all);
                for c in to_retire.drain(..) {
                    retire(g, c);
                }
                all = crate::sys::lock(&STATE.ctx);
            }
            if attempt == 1 {
                crate::log_throttled!(2, |n| log!(
                    "video: PeerParty's OpenGL context couldn't be made current on the game's device context (call {n})"
                ));
            }
        }
        if !current || ensure_failed {
            drop(all);
            for c in to_retire {
                retire(g, c);
            }
            if old_ctx != 0 {
                // SAFETY: `wglGetCurrentContext` has no preconditions.
                if unsafe { (g.get_context)() } != old_ctx {
                    // SAFETY: Restoring caller's previous DC and context.
                    unsafe { (g.make_current)(old_dc, old_ctx) };
                }
            }
            return false;
        }
        if let Some(c) = all.peek_mut(key) {
            if let Some(f) = f {
                let (w, h) = size.map_or((f.w, f.h), |s| (s.0, s.1));
                if w > 0 && h > 0 && f.w > 0 && f.h > 0 {
                    draw(g, c, &f, w, h);
                }
            }
            let active_ctx = if old_ctx == 0 { c.ctx } else { old_ctx };
            if drop_readback {
                sync_capture_ctx(c, active_ctx);
                if old_ctx != 0 {
                    deferred_readback = c.readback.take();
                } else {
                    c.readback = None;
                }
            }
            if cap
                && let Some((w, h, _)) = size
                && w > 0
                && h > 0
            {
                deferred_copy = Some((active_ctx, w, h));
            }
        }
        restore_after_draw = true;
    } else if let Some(c) = own(g, &mut all, dc, hwnd, false, &mut to_retire) {
        if drop_readback {
            sync_capture_ctx(c, old_ctx);
            c.readback = None;
        }
        if cap
            && let Some((w, h, _)) = size
            && w > 0
            && h > 0
        {
            deferred_copy = Some((old_ctx, w, h));
        }
    }
    drop(all);
    for c in to_retire {
        retire(g, c);
    }
    let captured_gpu = if let Some((active_ctx, w, h)) = deferred_copy {
        if restore_after_draw && old_ctx != 0 {
            // SAFETY: Restoring caller's previous DC and context.
            unsafe { (g.make_current)(old_dc, old_ctx) };
            restore_after_draw = false;
        }
        drop(deferred_readback.take());
        copy_for_key(key, active_ctx, w, h, drop_readback)
    } else {
        false
    };
    if restore_after_draw {
        // SAFETY: Restoring caller's previous DC and context.
        unsafe { (g.make_current)(old_dc, old_ctx) };
    }
    drop(deferred_readback);
    let mut all = crate::sys::lock(&STATE.ctx);
    let skip_real = if let Some(c) = all.peek_mut(key) {
        let dims = size.map(|(w, h, _)| (w, h));
        let obs_active = captured_gpu && obs_loaded;
        if obs_active && !STATE.obs_skip_swap_logged.swap(true, Ordering::Relaxed) {
            log!(
                "video: OBS graphics hook detected; keeping real OpenGL SwapBuffers active for coexistence"
            );
        }
        let reshade_active = captured_gpu && reshade_loaded;
        if reshade_active && !STATE.reshade_skip_swap_logged.swap(true, Ordering::Relaxed) {
            log!("video: ReShade detected; keeping real OpenGL SwapBuffers active for coexistence");
        }
        let skip_enabled = allow_gl_skip_swap(env_skip_enabled, obs_active || reshade_active);
        let live = captured_gpu && super::capture::compositor_live();
        let game_interval = if skip_enabled && captured_gpu && live && !pacing_wanted {
            current_swap_interval(g)
        } else {
            None
        };
        let skip = should_skip_real_swap(SkipRealSwapParams {
            skip_enabled,
            captured_gpu,
            compositor_live: live,
            pacing_wanted,
            game_swap_interval: game_interval,
            size: dims,
            last_real_swap_size: c.last_real_swap_size,
            skipped_since_real: c.skipped_since_real,
        });
        if skip {
            c.skipped_since_real = c.skipped_since_real.saturating_add(1);
        } else {
            if let Some((w, h)) = dims.filter(|&(w, h)| w > 0 && h > 0) {
                c.last_real_swap_size = Some((w, h));
            }
            c.skipped_since_real = 0;
        }
        skip
    } else {
        false
    };
    if skip_real && !STATE.skip_swap_logged.swap(true, Ordering::Relaxed) {
        log!(
            "video: skipping hidden-window OpenGL SwapBuffers while GPU compositor is live (periodic keepalive every {KEEPALIVE_SWAP_INTERVAL} frames; set PEERPARTY_GL_SKIP_SWAP=0 to disable)"
        );
    }
    skip_real
}

/// Ensures `GlCapture` is initialized outside `STATE.ctx` (so `private_device` never runs
/// under the lock), re-validates context ownership, and copies the frame.
fn copy_for_key(key: CtxKey, active_ctx: usize, w: u32, h: u32, drop_readback: bool) -> bool {
    let need_new_cap = {
        let mut all = crate::sys::lock(&STATE.ctx);
        let Some(c) = all.peek_mut(key) else {
            return false;
        };
        sync_capture_ctx(c, active_ctx);
        if drop_readback {
            c.readback = None;
        }
        !super::capture::pixels() && c.capture.is_none()
    };
    let created_cap = need_new_cap.then(glcapture::GlCapture::new);
    let mut raced = None;
    let mut all = crate::sys::lock(&STATE.ctx);
    let Some(c) = all.peek_mut(key) else {
        drop(all);
        if let Some(Some(cap)) = created_cap {
            cap.abandon();
        }
        return false;
    };
    sync_capture_ctx(c, active_ctx);
    if let Some(new_cap) = created_cap {
        if c.capture.is_none() && c.capture_ctx == active_ctx {
            c.capture = Some(new_cap);
        } else {
            raced = new_cap;
        }
    }
    let captured = copy(c, w, h);
    drop(all);
    if let Some(cap) = raced {
        cap.abandon();
    }
    captured
}

/// Copies the frame for the session's window: into shared textures, or read back in pixel
/// mode or where the driver can't share them (and from then on, if they fail). Returns
/// `true` only when GPU-shared `WGL_NV_DX_interop2` capture succeeded for this frame.
fn copy(c: &mut Ctx, w: u32, h: u32) -> bool {
    if !super::capture::pixels() {
        match c.capture.as_mut() {
            Some(Some(cap)) => match cap.capture(w, h) {
                glcapture::CaptureOutcome::Captured => return true,
                glcapture::CaptureOutcome::Skipped => return false,
                glcapture::CaptureOutcome::Failed => {
                    log!(
                        "video: OpenGL frames can't go through shared textures here; read back instead"
                    );
                    c.capture = Some(None);
                }
            },
            Some(None) => {
                if c.readback.is_none() {
                    log!("video: OpenGL frames read back for the session (no shared textures)");
                }
            }
            None => return false,
        }
    }
    if let Some(r) = c.readback.get_or_insert_with(glcapture::GlReadback::new) {
        r.capture(w, h);
    }
    false
}

#[cfg(test)]
#[path = "gl_tests.rs"]
mod tests;
