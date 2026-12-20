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
use std::collections::BTreeMap;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use crate::sys::detour::DetourSlot;

use super::com;
use super::frame;

#[path = "glcapture.rs"]
mod glcapture;
use crate::log;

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
struct CtxTable<T> {
    entries: BTreeMap<CtxKey, (u64, T)>,
    clock: u64,
}

impl<T> CtxTable<T> {
    const fn new() -> Self {
        Self {
            entries: BTreeMap::new(),
            clock: 0,
        }
    }

    fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn contains(&self, key: CtxKey) -> bool {
        self.entries.contains_key(&key)
    }

    fn any(&self, mut pred: impl FnMut(&T) -> bool) -> bool {
        self.entries.values().any(|(_, v)| pred(v))
    }

    #[cfg(test)]
    fn iter(&self) -> impl Iterator<Item = &T> {
        self.entries.values().map(|(_, v)| v)
    }

    fn iter_mut(&mut self) -> impl Iterator<Item = &mut T> {
        self.entries.values_mut().map(|(_, v)| v)
    }

    fn get_mut(&mut self, key: CtxKey) -> Option<&mut T> {
        let (tick, val) = self.entries.get_mut(&key)?;
        self.clock = self.clock.wrapping_add(1);
        *tick = self.clock;
        Some(val)
    }

    fn peek_mut(&mut self, key: CtxKey) -> Option<&mut T> {
        self.entries.get_mut(&key).map(|(_, v)| v)
    }

    fn insert(&mut self, key: CtxKey, val: T) -> Option<T> {
        let evicted = if !self.entries.contains_key(&key) && self.entries.len() >= MAX_CTX {
            self.entries
                .iter()
                .min_by_key(|(_, (t, _))| *t)
                .map(|(k, _)| *k)
                .and_then(|old| self.entries.remove(&old).map(|(_, v)| v))
        } else {
            None
        };
        self.clock = self.clock.wrapping_add(1);
        self.entries.insert(key, (self.clock, val));
        evicted
    }

    fn remove(&mut self, key: CtxKey) -> Option<T> {
        self.entries.remove(&key).map(|(_, v)| v)
    }

    fn remove_where(&mut self, mut pred: impl FnMut(&T) -> bool) -> Vec<T> {
        let doomed: Vec<CtxKey> = self
            .entries
            .iter()
            .filter_map(|(k, (_, v))| pred(v).then_some(*k))
            .collect();
        doomed
            .into_iter()
            .filter_map(|k| self.entries.remove(&k).map(|(_, v)| v))
            .collect()
    }
}

/// Consolidated OpenGL backend state.
///
/// Lock discipline: `ctx` (`video.gl.ctx`) is a leaf lock — never acquire another
/// `hook_video` mutex while holding it; `gl`, `swap_control`, and `skip_swap_enabled`
/// are one-shot `OnceLock` caches initialized outside or independently of `ctx`.
struct GlState {
    gl: OnceLock<Option<Gl>>,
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
            ctx: Mutex::new("video.gl.ctx", CtxTable::new()),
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
pub(crate) fn should_skip_real_swap(
    skip_enabled: bool,
    captured_gpu: bool,
    compositor_live: bool,
    pacing_wanted: bool,
    game_swap_interval: Option<i32>,
    size: Option<(u32, u32)>,
    last_real_swap_size: Option<(u32, u32)>,
    skipped_since_real: u32,
) -> bool {
    if !skip_enabled || !captured_gpu || !compositor_live {
        return false;
    }
    let pacing_safe = pacing_wanted || game_swap_interval == Some(0);
    if !pacing_safe {
        return false;
    }
    let Some((w, h)) = size else { return false };
    if w == 0 || h == 0 || last_real_swap_size != Some((w, h)) {
        return false;
    }
    skipped_since_real.saturating_add(1) < KEEPALIVE_SWAP_INTERVAL
}

fn gl() -> Option<&'static Gl> {
    STATE
        .gl
        .get_or_init(|| {
            let m = com::module("opengl32.dll");
            macro_rules! f {
                ($n:literal) => {
                    unsafe { std::mem::transmute(com::proc(m, $n)?) }
                };
            }
            Some(Gl {
                make_current: f!(c"wglMakeCurrent"),
                create_context: f!(c"wglCreateContext"),
                delete_context: f!(c"wglDeleteContext"),
                get_context: f!(c"wglGetCurrentContext"),
                get_dc: f!(c"wglGetCurrentDC"),
                viewport: f!(c"glViewport"),
                matrix_mode: f!(c"glMatrixMode"),
                load_identity: f!(c"glLoadIdentity"),
                ortho: f!(c"glOrtho"),
                enable: f!(c"glEnable"),
                disable: f!(c"glDisable"),
                blend_func: f!(c"glBlendFunc"),
                gen_textures: f!(c"glGenTextures"),
                delete_textures: f!(c"glDeleteTextures"),
                bind_texture: f!(c"glBindTexture"),
                tex_parameteri: f!(c"glTexParameteri"),
                pixel_storei: f!(c"glPixelStorei"),
                tex_image: f!(c"glTexImage2D"),
                tex_sub_image: f!(c"glTexSubImage2D"),
                begin: f!(c"glBegin"),
                end: f!(c"glEnd"),
                tex_coord: f!(c"glTexCoord2f"),
                vertex: f!(c"glVertex2f"),
                color: f!(c"glColor4f"),
                tex_env: f!(c"glTexEnvi"),
                flush: f!(c"glFlush"),
            })
        })
        .as_ref()
}

/// Detours `addr` with `detour` (once). Callers resolve `addr` outside the hook lock so
/// `GetProcAddress` / `GetModuleHandleW` never acquire the loader lock under `HOOK_LOCK`.
fn arm<T>(slot: &'static DetourSlot<T>, addr: Option<usize>, name: &str, detour: T) -> bool
where
    T: retour::Function + Copy + Send + Sync + 'static,
{
    let Some(addr) = addr else { return false };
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

/// Returns `true` when `DwmFlush` should return `S_OK` immediately instead of blocking
/// on DWM VSync because OpenGL is actively presenting under PeerParty's split-screen pacer.
pub(crate) fn should_bypass_dwm_flush(pacing_wanted: bool, gl_active: bool) -> bool {
    pacing_wanted && gl_active
}

const TEXTURE_2D: u32 = 0x0DE1;
const BGRA: u32 = 0x80E1;
const UNSIGNED_BYTE: u32 = 0x1401;

fn is_window(hwnd: usize) -> bool {
    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::IsWindow(hwnd as _) != 0 }
}

fn real_delete_context(g: &Gl, hglrc: usize) -> i32 {
    if let Some(d) = HOOKS.delete_context.get() {
        unsafe { d.call(hglrc) }
    } else {
        unsafe { (g.delete_context)(hglrc) }
    }
}

/// Lets go of `c`: its GL objects are freed only when their owning context is current
/// (or can be made current if it is PeerParty's private context on a live window); else
/// abandoned so no GL call reaches an unrelated context. The calling thread's context is
/// put back.
fn retire(g: &Gl, mut c: Ctx) {
    let (old_dc, old_ctx) = unsafe { ((g.get_dc)(), (g.get_context)()) };
    if c.capture_ctx != 0 && c.capture_ctx == old_ctx && c.capture_ctx != c.ctx {
        c.capture = None;
        c.readback = None;
    }
    if c.ctx != 0 {
        let current =
            (c.hwnd == 0 || is_window(c.hwnd)) && unsafe { (g.make_current)(c.dc, c.ctx) } != 0;
        if current {
            if c.tex != 0 {
                unsafe { (g.delete_textures)(1, &c.tex) };
            }
            if c.capture_ctx == c.ctx {
                c.capture = None;
                c.readback = None;
            }
            unsafe { (g.make_current)(old_dc, old_ctx) };
        } else if old_ctx != 0 && unsafe { (g.get_context)() } != old_ctx {
            unsafe { (g.make_current)(old_dc, old_ctx) };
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

/// The contexts of windows that are gone go.
fn evict_gone(g: &Gl, all: &mut CtxTable<Ctx>) {
    for c in all.remove_where(|c| c.hwnd != 0 && !is_window(c.hwnd)) {
        log!(
            "video: an OpenGL window (0x{:x}) is gone; PeerParty's context on it goes too",
            c.hwnd
        );
        retire(g, c);
    }
    STATE.has_ctx.store(!all.is_empty(), Ordering::Release);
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
) -> Option<&'a mut Ctx> {
    let key = CtxKey::of(dc, hwnd);
    if all.contains(key) {
        let c = all.get_mut(key)?;
        c.dc = dc;
        if need_private_ctx && c.ctx == 0 {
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
    if let Some(evicted) = all.insert(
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
    ) {
        retire(g, evicted);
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
    let mut all = crate::sys::lock(&STATE.ctx);
    let ctx_miss = !all.contains(key);
    if !all.is_empty() {
        let tick = STATE.evict_counter.fetch_add(1, Ordering::Relaxed);
        if should_evict_gone(ctx_miss, tick) {
            evict_gone(g, &mut all);
        }
    }
    if f.is_none() && !cap && !all.any(|c| c.readback.is_some()) {
        return false;
    }
    let (old_dc, old_ctx) = unsafe { ((g.get_dc)(), (g.get_context)()) };
    let need_private_ctx = f.is_some() || old_ctx == 0;
    let mut captured_gpu = false;

    if need_private_ctx {
        let mut current = false;
        for attempt in 0..2 {
            let Some(c) = own(g, &mut all, dc, hwnd, true) else {
                if old_ctx != 0 && unsafe { (g.get_context)() } != old_ctx {
                    unsafe { (g.make_current)(old_dc, old_ctx) };
                }
                return false;
            };
            if unsafe { (g.make_current)(dc, c.ctx) } != 0 {
                current = true;
                break;
            }
            // Not on this device context (a window made where a gone one was, with another
            // pixel format): a new one, once.
            if let Some(c) = all.remove(key) {
                STATE.has_ctx.store(!all.is_empty(), Ordering::Release);
                retire(g, c);
            }
            if attempt == 1 {
                crate::log_throttled!(2, |n| log!(
                    "video: PeerParty's OpenGL context couldn't be made current on the game's device context (call {n})"
                ));
            }
        }
        if !current {
            if old_ctx != 0 && unsafe { (g.get_context)() } != old_ctx {
                unsafe { (g.make_current)(old_dc, old_ctx) };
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
            if old_ctx == 0 {
                let priv_ctx = c.ctx;
                sync_capture_ctx(c, priv_ctx);
                if drop_readback {
                    c.readback = None;
                }
                if cap
                    && let Some((w, h, _)) = size
                    && w > 0
                    && h > 0
                {
                    captured_gpu = copy(c, w, h);
                }
            }
        }
        unsafe { (g.make_current)(old_dc, old_ctx) };
        if old_ctx != 0
            && (cap || drop_readback)
            && let Some(c) = all.peek_mut(key)
        {
            sync_capture_ctx(c, old_ctx);
            if drop_readback {
                c.readback = None;
            }
            if cap
                && let Some((w, h, _)) = size
                && w > 0
                && h > 0
            {
                captured_gpu = copy(c, w, h);
            }
        }
    } else if let Some(c) = own(g, &mut all, dc, hwnd, false) {
        sync_capture_ctx(c, old_ctx);
        if drop_readback {
            c.readback = None;
        }
        if cap
            && let Some((w, h, _)) = size
            && w > 0
            && h > 0
        {
            captured_gpu = copy(c, w, h);
        }
    }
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
        let skip = should_skip_real_swap(
            skip_enabled,
            captured_gpu,
            live,
            pacing_wanted,
            game_interval,
            dims,
            c.last_real_swap_size,
            c.skipped_since_real,
        );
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

/// Copies the frame for the session's window: into shared textures, or read back in pixel
/// mode or where the driver can't share them (and from then on, if they fail). Returns
/// `true` only when GPU-shared `WGL_NV_DX_interop2` capture succeeded for this frame.
fn copy(c: &mut Ctx, w: u32, h: u32) -> bool {
    if !super::capture::pixels() {
        if let Some(cap) = c.capture.get_or_insert_with(glcapture::GlCapture::new) {
            match cap.capture(w, h) {
                glcapture::CaptureOutcome::Captured => return true,
                glcapture::CaptureOutcome::Skipped => return false,
                glcapture::CaptureOutcome::Failed => {
                    log!(
                        "video: OpenGL frames can't go through shared textures here; read back instead"
                    );
                    c.capture = Some(None);
                }
            }
        } else if c.readback.is_none() {
            log!("video: OpenGL frames read back for the session (no shared textures)");
        }
    }
    if let Some(r) = c.readback.get_or_insert_with(glcapture::GlReadback::new) {
        r.capture(w, h);
    }
    false
}

/// Draws the overlay `f` over the back buffer (`w x h`), our context current.
fn draw(g: &Gl, c: &mut Ctx, f: &super::Frame, w: u32, h: u32) {
    let (Ok(fw), Ok(fh), Ok(vw), Ok(vh)) = (
        i32::try_from(f.w),
        i32::try_from(f.h),
        i32::try_from(w),
        i32::try_from(h),
    ) else {
        return;
    };
    unsafe {
        if c.tex == 0 {
            (g.gen_textures)(1, &mut c.tex);
        }
        (g.bind_texture)(TEXTURE_2D, c.tex);
        (g.pixel_storei)(0x0CF5, 4); // UNPACK_ALIGNMENT
        (g.pixel_storei)(0x0CF2, 0); // UNPACK_ROW_LENGTH
        if c.size != (f.w, f.h) {
            (g.tex_parameteri)(TEXTURE_2D, 0x2801, 0x2600); // MIN_FILTER NEAREST
            (g.tex_parameteri)(TEXTURE_2D, 0x2800, 0x2600); // MAG_FILTER NEAREST
            (g.tex_image)(
                TEXTURE_2D,
                0,
                0x8058,
                fw,
                fh,
                0,
                BGRA,
                UNSIGNED_BYTE,
                std::ptr::null(),
            );
            c.size = (f.w, f.h);
            c.seq = None;
        }
        if c.seq != Some(f.seq)
            && let Some(px) = f.stable()
        {
            (g.tex_sub_image)(
                TEXTURE_2D,
                0,
                0,
                0,
                fw,
                fh,
                BGRA,
                UNSIGNED_BYTE,
                px.as_ptr() as *const u8,
            );
            c.seq = Some(f.seq);
        }
        if c.seq.is_some() {
            (g.viewport)(0, 0, vw, vh);
            (g.matrix_mode)(0x1701);
            (g.load_identity)();
            (g.ortho)(0.0, 1.0, 1.0, 0.0, -1.0, 1.0);
            (g.matrix_mode)(0x1700);
            (g.load_identity)();
            for cap in [0x0B71u32, 0x0B44, 0x0C11, 0x0B50, 0x0BC0] {
                (g.disable)(cap); // DEPTH_TEST, CULL_FACE, SCISSOR_TEST, LIGHTING, ALPHA_TEST
            }
            (g.enable)(TEXTURE_2D);
            (g.enable)(0x0BE2); // BLEND
            (g.blend_func)(1, 0x0303); // ONE, ONE_MINUS_SRC_ALPHA
            (g.tex_env)(0x2300, 0x2200, 0x1E01); // TEXTURE_ENV_MODE REPLACE
            (g.color)(1.0, 1.0, 1.0, 1.0);
            (g.begin)(7); // QUADS
            for (u, v) in [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)] {
                (g.tex_coord)(u, v);
                (g.vertex)(u, v);
            }
            (g.end)();
            // What the copy reads next is the default framebuffer's texture state, not
            // this one's.
            (g.disable)(TEXTURE_2D);
            (g.disable)(0x0BE2);
            (g.bind_texture)(TEXTURE_2D, 0);
            super::drew("OpenGL");
        }
    }
}

fn rect_size(left: i32, top: i32, right: i32, bottom: i32) -> (u32, u32) {
    (
        right.saturating_sub(left).max(0) as u32,
        bottom.saturating_sub(top).max(0) as u32,
    )
}

fn client_size(dc: usize) -> Option<(u32, u32, usize)> {
    use windows_sys::Win32::Graphics::Gdi::WindowFromDC;
    use windows_sys::Win32::UI::WindowsAndMessaging::GetClientRect;
    let wnd = unsafe { WindowFromDC(dc as _) };
    if wnd.is_null() {
        return None;
    }
    let mut r = unsafe { std::mem::zeroed() };
    if unsafe { GetClientRect(wnd, &mut r) } == 0 {
        return None;
    }
    let (w, h) = rect_size(r.left, r.top, r.right, r.bottom);
    Some((w, h, wnd as usize))
}

struct SwapControl {
    set: unsafe extern "system" fn(i32) -> i32,
    get: Option<unsafe extern "system" fn() -> i32>,
}

fn swap_control(g: &Gl) -> Option<&'static SwapControl> {
    if let Some(cached) = STATE.swap_control.get() {
        return cached.as_ref();
    }
    // wglGetProcAddress requires an active OpenGL context on this thread.
    if unsafe { (g.get_context)() } == 0 {
        return None;
    }
    STATE
        .swap_control
        .get_or_init(|| {
            let m = com::module("opengl32.dll");
            type GetProc = unsafe extern "system" fn(*const u8) -> usize;
            let get_proc: GetProc =
                unsafe { std::mem::transmute(com::proc(m, c"wglGetProcAddress")?) };
            let ext = |n: &std::ffi::CStr| {
                let p = unsafe { get_proc(n.as_ptr().cast()) };
                (p > 3 && p != usize::MAX).then_some(p)
            };
            let set = unsafe { std::mem::transmute(ext(c"wglSwapIntervalEXT")?) };
            let get = ext(c"wglGetSwapIntervalEXT").map(|p| unsafe { std::mem::transmute(p) });
            Some(SwapControl { set, get })
        })
        .as_ref()
}

/// Computes whether `wglSwapIntervalEXT` should be updated to prevent double-VSync
/// stalls while PeerParty's frame pacer is active, or restored once pacing stops.
pub(crate) fn desired_swap_interval(
    pacing_wanted: bool,
    current_interval: Option<i32>,
    saved_interval: &mut Option<i32>,
    suppressed: &mut bool,
) -> Option<i32> {
    if pacing_wanted {
        if let Some(cur) = current_interval {
            if cur != 0 {
                *saved_interval = Some(cur);
                *suppressed = true;
                return Some(0);
            }
            return None;
        }
        if !*suppressed {
            *suppressed = true;
            return Some(0);
        }
        None
    } else if *suppressed {
        *suppressed = false;
        saved_interval.take()
    } else {
        None
    }
}

fn sync_swap_interval(pacing_wanted: bool) {
    if !pacing_wanted && !SWAP_INTERVAL_STATE.with(|s| s.get().0) {
        return;
    }
    let Some(g) = gl() else { return };
    if unsafe { (g.get_context)() } == 0 {
        return;
    }
    let Some(sc) = swap_control(g) else { return };
    let current = sc.get.map(|f| unsafe { f() });
    let next = SWAP_INTERVAL_STATE.with(|s| {
        let (mut suppressed, mut saved) = s.get();
        let out = desired_swap_interval(pacing_wanted, current, &mut saved, &mut suppressed);
        s.set((suppressed, saved));
        out
    });
    if let Some(interval) = next {
        unsafe { (sc.set)(interval) };
    }
}

fn current_swap_interval(g: &Gl) -> Option<i32> {
    if unsafe { (g.get_context)() } == 0 {
        return None;
    }
    let sc = swap_control(g)?;
    let get = sc.get?;
    Some(unsafe { get() })
}

fn flush_current_context() {
    if let Some(g) = gl()
        && unsafe { (g.get_context)() } != 0
    {
        unsafe { (g.flush)() };
    }
}

thread_local! {
    /// Inside one of the swap hooks: a swap that calls another inside is seen once.
    static IN_SWAP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Inside `delete_context_hook`: prevents re-entrant lock acquisition on `STATE.ctx`.
    static IN_DELETE_CONTEXT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Whether we suppressed the game's OpenGL VSync (`wglSwapIntervalEXT(0)`) while
    /// PeerParty's frame pacer is active, and the game's prior interval to restore.
    static SWAP_INTERVAL_STATE: std::cell::Cell<(bool, Option<i32>)> = const { std::cell::Cell::new((false, None)) };
}

struct DetachedCapture {
    dc: usize,
    hwnd: usize,
    capture: Option<glcapture::GlCapture>,
    readback: Option<glcapture::GlReadback>,
}

/// Detaches and clears any `capture` / `readback` state owned by `hglrc` across tracked
/// windows, skipping PeerParty's own private context (`c.ctx == hglrc`). Always clears
/// `c.capture_ctx = 0` and resets cached probe failures (`Some(None)`) on matching
/// entries so a reused `HGLRC` handle value can never inherit destroyed GL objects.
fn detach_capture_for_context(all: &mut CtxTable<Ctx>, hglrc: usize) -> Vec<DetachedCapture> {
    if hglrc == 0 {
        return Vec::new();
    }
    let mut detached = Vec::new();
    for c in all.iter_mut() {
        if c.capture_ctx == hglrc && c.ctx != hglrc {
            c.capture_ctx = 0;
            let capture = c.capture.take().flatten();
            let readback = c.readback.take().flatten();
            if capture.is_some() || readback.is_some() {
                detached.push(DetachedCapture {
                    dc: c.dc,
                    hwnd: c.hwnd,
                    capture,
                    readback,
                });
            }
        }
    }
    detached
}

/// Selects a device context to pass to `wglMakeCurrent` during `wglDeleteContext` teardown.
/// For windowed contexts (`hwnd != 0`), refuses to fall back to a cached `dc` once the
/// window is gone (to avoid passing a destroyed or recycled HDC). For windowless contexts
/// (`hwnd == 0`), uses the cached `dc`.
fn teardown_dc_candidate(
    hwnd: usize,
    cached_dc: usize,
    hwnd_live: bool,
    fresh_dc: usize,
) -> (usize, Option<usize>) {
    if hwnd != 0 {
        if !hwnd_live {
            (0, None)
        } else if fresh_dc != 0 {
            (fresh_dc, Some(hwnd))
        } else {
            (cached_dc, None)
        }
    } else {
        (cached_dc, None)
    }
}

fn teardown_detached(g: &Gl, hglrc: usize, detached: Vec<DetachedCapture>) {
    use windows_sys::Win32::Graphics::Gdi::{GetDC, ReleaseDC};
    if detached.is_empty() {
        return;
    }
    let (old_dc, old_ctx) = unsafe { ((g.get_dc)(), (g.get_context)()) };
    if old_ctx == hglrc {
        // `hglrc` is already current on this thread: full GL + interop cleanup is safe.
        drop(detached);
        return;
    }
    // `hglrc` is not current (e.g. the game called `wglMakeCurrent(NULL, NULL)` before
    // `wglDeleteContext`). Try making it current on a live DC for full cleanup, restoring
    // the caller's context afterward; if that fails (e.g. `hglrc` is still current on
    // another thread or its window is gone), abandon without issuing GL/WGL interop calls
    // so we never touch an unrelated or concurrently bound context.
    let mut temp_dc: Option<(usize, usize)> = None;
    let mut made_current = false;
    for item in &detached {
        let hwnd_live = item.hwnd != 0 && is_window(item.hwnd);
        let fresh_dc = if hwnd_live {
            unsafe { GetDC(item.hwnd as _) as usize }
        } else {
            0
        };
        let (dc, owned_hwnd) = teardown_dc_candidate(item.hwnd, item.dc, hwnd_live, fresh_dc);
        if dc != 0 && unsafe { (g.make_current)(dc, hglrc) } != 0 {
            made_current = true;
            if let Some(hwnd) = owned_hwnd {
                temp_dc = Some((hwnd, dc));
            }
            break;
        }
        if let Some(hwnd) = owned_hwnd {
            unsafe { ReleaseDC(hwnd as _, dc as _) };
        }
    }
    if made_current {
        drop(detached);
        unsafe { (g.make_current)(old_dc, old_ctx) };
        if let Some((hwnd, dc)) = temp_dc {
            unsafe { ReleaseDC(hwnd as _, dc as _) };
        }
    } else {
        if old_ctx != 0 && unsafe { (g.get_context)() } != old_ctx {
            unsafe { (g.make_current)(old_dc, old_ctx) };
        }
        for item in detached {
            if let Some(cap) = item.capture {
                cap.abandon();
            }
            if let Some(rb) = item.readback {
                rb.abandon();
            }
        }
    }
}

struct DeleteContextGuard;

impl Drop for DeleteContextGuard {
    fn drop(&mut self) {
        IN_DELETE_CONTEXT.with(|s| s.set(false));
    }
}

fn on_delete_context(hglrc: usize) {
    if hglrc == 0 || !STATE.has_ctx.load(Ordering::Acquire) {
        return;
    }
    let _last_err = crate::sys::win::LastErrorGuard::new();
    let detached = {
        let mut all = crate::sys::lock(&STATE.ctx);
        detach_capture_for_context(&mut all, hglrc)
    };
    if !detached.is_empty()
        && let Some(g) = gl()
    {
        teardown_detached(g, hglrc, detached);
    }
}

struct SwapGuard;

impl Drop for SwapGuard {
    fn drop(&mut self) {
        IN_SWAP.with(|s| s.set(false));
    }
}

fn swapping(dc: usize, real: impl FnOnce() -> i32) -> i32 {
    let outer = !IN_SWAP.with(|s| s.replace(true));
    let _guard = outer.then_some(SwapGuard);
    let outcome = if outer {
        std::panic::catch_unwind(|| on_swap(dc)).unwrap_or(SwapOutcome {
            handled: false,
            skip_real: false,
        })
    } else {
        SwapOutcome {
            handled: false,
            skip_real: false,
        }
    };
    let r = if outcome.skip_real {
        flush_current_context();
        1
    } else {
        real()
    };
    if outer {
        drop(_guard);
        if outcome.handled {
            super::capture::pace();
        }
    }
    r
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn swap_hook(dc: usize) -> i32 {
        swapping(dc, || HOOKS.swap.get().map_or(0, |d| unsafe { d.call(dc) }))
    }
}

/// WGL_SWAP_MAIN_PLANE: the swap that shows the frame.
const MAIN_PLANE: u32 = 1;

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn swap_layer_hook(dc: usize, planes: u32) -> i32 {
        let real = || {
            HOOKS
                .swap_layer
                .get()
                .map_or(0, |d| unsafe { d.call(dc, planes) })
        };
        if planes & MAIN_PLANE == 0 {
            real()
        } else {
            swapping(dc, real)
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn gdi_swap_hook(dc: usize) -> i32 {
        swapping(dc, || {
            HOOKS.gdi_swap.get().map_or(0, |d| unsafe { d.call(dc) })
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn delete_context_hook(hglrc: usize) -> i32 {
        let outer = !IN_DELETE_CONTEXT.with(|s| s.replace(true));
        let _guard = outer.then_some(DeleteContextGuard);
        if outer {
            let _ = std::panic::catch_unwind(|| on_delete_context(hglrc));
        }
        HOOKS
            .delete_context
            .get()
            .map_or(0, |d| unsafe { d.call(hglrc) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn dwm_flush_hook() -> i32 {
        if should_bypass_dwm_flush(
            super::capture::pacing_wanted(),
            STATE.gl_active.load(Ordering::Acquire),
        ) {
            return 0;
        }
        HOOKS.dwm_flush.get().map_or(0, |d| unsafe { d.call() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_bypass_dwm_flush_requires_pacing_and_active_gl() {
        assert!(!should_bypass_dwm_flush(false, false));
        assert!(!should_bypass_dwm_flush(false, true));
        assert!(!should_bypass_dwm_flush(true, false));
        assert!(should_bypass_dwm_flush(true, true));
    }

    #[test]
    fn rect_size_clamps_inverted_and_overflowing_rects() {
        assert_eq!(rect_size(0, 0, 1280, 720), (1280, 720));
        assert_eq!(rect_size(100, 50, 50, 10), (0, 0));
        assert_eq!(rect_size(-10, -20, 10, 20), (20, 40));
        assert_eq!(rect_size(i32::MIN, 0, i32::MAX, 0), (i32::MAX as u32, 0));
    }

    #[test]
    fn swap_guard_resets_reentrancy_flag_on_unwind() {
        let res = std::panic::catch_unwind(|| {
            let _ = swapping(0, || -> i32 { panic!("boom") });
        });
        assert!(res.is_err());
        assert!(
            !IN_SWAP.with(|s| s.get()),
            "IN_SWAP must be cleared even when real swap panics"
        );
    }

    #[test]
    fn should_capture_gl_skips_when_dmabuf_active() {
        assert!(!should_capture_gl(false, false));
        assert!(!should_capture_gl(false, true));
        assert!(should_capture_gl(true, false));
        assert!(!should_capture_gl(true, true));
    }

    #[test]
    fn desired_swap_interval_suppresses_and_restores_vsync() {
        let mut saved = None;
        let mut suppressed = false;
        // Game has VSync on (1) and PeerParty pacing starts -> suppress to 0.
        assert_eq!(
            desired_swap_interval(true, Some(1), &mut saved, &mut suppressed),
            Some(0)
        );
        assert_eq!(saved, Some(1));
        assert!(suppressed);
        // Subsequent frame already at 0 -> no-op.
        assert_eq!(
            desired_swap_interval(true, Some(0), &mut saved, &mut suppressed),
            None
        );
        // Game changes VSync to 2 while pacing is still active -> re-suppress and update saved.
        assert_eq!(
            desired_swap_interval(true, Some(2), &mut saved, &mut suppressed),
            Some(0)
        );
        assert_eq!(saved, Some(2));
        // Pacing stops -> restore 2.
        assert_eq!(
            desired_swap_interval(false, Some(0), &mut saved, &mut suppressed),
            Some(2)
        );
        assert_eq!(saved, None);
        assert!(!suppressed);
        // Further frames with pacing off -> no-op.
        assert_eq!(
            desired_swap_interval(false, Some(2), &mut saved, &mut suppressed),
            None
        );
    }

    #[test]
    fn desired_swap_interval_respects_vsync_off_and_missing_getter() {
        let mut saved = None;
        let mut suppressed = false;
        // Game already has VSync off -> never touch swap interval.
        assert_eq!(
            desired_swap_interval(true, Some(0), &mut saved, &mut suppressed),
            None
        );
        assert!(!suppressed);
        assert_eq!(
            desired_swap_interval(false, Some(0), &mut saved, &mut suppressed),
            None
        );

        // Driver lacks wglGetSwapIntervalEXT -> suppress once, do not spam, do not guess restore.
        assert_eq!(
            desired_swap_interval(true, None, &mut saved, &mut suppressed),
            Some(0)
        );
        assert_eq!(
            desired_swap_interval(true, None, &mut saved, &mut suppressed),
            None
        );
        assert_eq!(
            desired_swap_interval(false, None, &mut saved, &mut suppressed),
            None
        );
        assert!(!suppressed);
    }

    #[test]
    fn check_gl_skip_swap_defaults_on_and_respects_opt_out() {
        assert!(check_gl_skip_swap(None));
        assert!(check_gl_skip_swap(Some("")));
        assert!(check_gl_skip_swap(Some("1")));
        assert!(check_gl_skip_swap(Some("on")));
        assert!(check_gl_skip_swap(Some("true")));
        assert!(check_gl_skip_swap(Some("yes")));
        assert!(!check_gl_skip_swap(Some("0")));
        assert!(!check_gl_skip_swap(Some("false")));
        assert!(!check_gl_skip_swap(Some("off")));
        assert!(!check_gl_skip_swap(Some("no")));
        assert!(!check_gl_skip_swap(Some(" FALSE ")));
    }

    #[test]
    fn should_skip_real_swap_enforces_capture_compositor_pacing_resize_and_keepalive() {
        let dims = Some((1280, 720));
        // Steady-state captured frame with live compositor and PeerParty pacing -> skip.
        assert!(should_skip_real_swap(
            true, true, true, true, None, dims, dims, 0
        ));
        // Opt-out env var -> do not skip.
        assert!(!should_skip_real_swap(
            false, true, true, true, None, dims, dims, 0
        ));
        // Capture did not succeed this frame (busy slot / readback / Zink) -> do not skip.
        assert!(!should_skip_real_swap(
            true, false, true, true, None, dims, dims, 0
        ));
        // Compositor not live -> do not skip.
        assert!(!should_skip_real_swap(
            true, true, false, true, None, dims, dims, 0
        ));
        // Pacing off and game VSync on or unknown -> do not skip (prevents 5000 FPS spin).
        assert!(!should_skip_real_swap(
            true,
            true,
            true,
            false,
            Some(1),
            dims,
            dims,
            0
        ));
        assert!(!should_skip_real_swap(
            true, true, true, false, None, dims, dims, 0
        ));
        // Pacing off but game explicitly has VSync off (0) -> safe to skip.
        assert!(should_skip_real_swap(
            true,
            true,
            true,
            false,
            Some(0),
            dims,
            dims,
            0
        ));
        // First frame (no prior real swap) or resize -> force real swap so ICD reallocates.
        assert!(!should_skip_real_swap(
            true, true, true, true, None, dims, None, 0
        ));
        assert!(!should_skip_real_swap(
            true,
            true,
            true,
            true,
            None,
            Some((1920, 1080)),
            dims,
            0
        ));
        assert!(!should_skip_real_swap(
            true,
            true,
            true,
            true,
            None,
            Some((0, 720)),
            Some((0, 720)),
            0
        ));
        assert!(!should_skip_real_swap(
            true, true, true, true, None, None, dims, 0
        ));
        // Periodic keepalive: allow skipping frames 1..59, force real swap on 60th.
        assert!(should_skip_real_swap(
            true,
            true,
            true,
            true,
            None,
            dims,
            dims,
            KEEPALIVE_SWAP_INTERVAL - 2
        ));
        assert!(!should_skip_real_swap(
            true,
            true,
            true,
            true,
            None,
            dims,
            dims,
            KEEPALIVE_SWAP_INTERVAL - 1
        ));
    }

    #[test]
    fn should_evict_gone_runs_on_miss_or_interval() {
        assert!(should_evict_gone(true, 1));
        assert!(should_evict_gone(true, 7));
        assert!(should_evict_gone(false, 0));
        assert!(!should_evict_gone(false, 1));
        assert!(!should_evict_gone(false, EVICT_CHECK_INTERVAL - 1));
        assert!(should_evict_gone(false, EVICT_CHECK_INTERVAL));
    }

    #[test]
    fn ctx_table_lookup_lru_eviction_and_dead_window_sweep() {
        let mut table = CtxTable::new();
        assert!(table.is_empty());

        // CtxKey prefers hwnd when non-zero, else dc.
        assert_eq!(CtxKey::of(0x10, 0x200), CtxKey::Hwnd(0x200));
        assert_eq!(CtxKey::of(0x10, 0), CtxKey::Dc(0x10));

        // Fill up to MAX_CTX entries.
        for i in 1..=MAX_CTX {
            assert_eq!(table.insert(CtxKey::Hwnd(i), i * 10), None);
        }
        // Touch entry 1 so entry 2 becomes the least recently used.
        assert_eq!(table.get_mut(CtxKey::Hwnd(1)).copied(), Some(10));
        // Inserting a new entry evicts entry 2 (oldest untouched), not entry 1.
        assert_eq!(table.insert(CtxKey::Hwnd(99), 990), Some(20));
        assert!(table.contains(CtxKey::Hwnd(1)));
        assert!(!table.contains(CtxKey::Hwnd(2)));
        assert!(table.contains(CtxKey::Hwnd(99)));

        // Dead-window sweep removes only matching entries.
        let removed = table.remove_where(|v| *v >= 70);
        assert!(removed.contains(&70));
        assert!(removed.contains(&80));
        assert!(removed.contains(&990));
        assert!(!table.contains(CtxKey::Hwnd(99)));
        assert!(table.contains(CtxKey::Hwnd(1)));

        // Direct removal returns the entry once.
        assert_eq!(table.remove(CtxKey::Hwnd(1)), Some(10));
        assert_eq!(table.remove(CtxKey::Hwnd(1)), None);
    }

    #[test]
    fn on_swap_yields_when_higher_layer_api_owns_same_hwnd() {
        use windows_sys::Win32::Graphics::Gdi::{GetDC, ReleaseDC};

        let _turn = super::super::capture::tests::scoped_capture_test();
        let (_map, name) = super::super::capture::tests::session_ring();
        super::super::capture::configure(true, Some(&name), None);

        let win = super::super::com::HiddenWindow::new().expect("hidden test window");
        let hwnd = win.0 as usize;
        let dc = unsafe { GetDC(win.0) };
        assert!(!dc.is_null(), "GetDC on hidden window");

        super::super::note_higher_layer_present(hwnd, "d3d11");
        super::super::report_viewport(960, 1080, hwnd, "d3d11");

        let outcome = on_swap(dc as usize);
        assert_eq!(
            outcome,
            SwapOutcome {
                handled: false,
                skip_real: false,
            },
            "OpenGL swap must yield to active D3D11 capture on the same hwnd"
        );
        assert!(
            super::super::capture::published().is_none(),
            "OpenGL must not publish a competing capture generation"
        );
        assert_eq!(
            *crate::sys::lock(&super::super::VIDEO.last_viewport),
            (960, 1080, hwnd, "d3d11"),
            "OpenGL must not overwrite active D3D11 viewport reporting"
        );

        unsafe { ReleaseDC(win.0, dc) };
        drop(win);
        super::super::window_destroyed(hwnd);
        assert_eq!(
            super::super::higher_layer_presents(hwnd),
            None,
            "destroyed window releases higher-layer suppression"
        );
    }

    #[test]
    fn allow_gl_skip_swap_disables_skipping_when_obs_loaded() {
        assert!(allow_gl_skip_swap(true, false));
        assert!(!allow_gl_skip_swap(true, true));
        assert!(!allow_gl_skip_swap(false, false));
        assert!(!allow_gl_skip_swap(false, true));
    }

    #[test]
    fn should_check_obs_probes_immediately_then_throttles() {
        assert!(should_check_obs(0));
        assert!(!should_check_obs(1));
        assert!(!should_check_obs(OBS_CHECK_INTERVAL - 1));
        assert!(should_check_obs(OBS_CHECK_INTERVAL));
        assert!(!should_check_obs(OBS_CHECK_INTERVAL + 1));
        assert!(should_check_obs(OBS_CHECK_INTERVAL * 2));
    }

    #[test]
    fn teardown_dc_candidate_rejects_destroyed_window_dc() {
        // Destroyed window must never fall back to stale cached DC.
        assert_eq!(teardown_dc_candidate(0x100, 0x10, false, 0), (0, None));
        // Live window prefers fresh GetDC handle and tracks hwnd for ReleaseDC.
        assert_eq!(
            teardown_dc_candidate(0x100, 0x10, true, 0x20),
            (0x20, Some(0x100))
        );
        // Live window falls back to cached DC only when GetDC returned 0.
        assert_eq!(teardown_dc_candidate(0x100, 0x10, true, 0), (0x10, None));
        // Windowless DC (hwnd == 0) uses cached DC directly.
        assert_eq!(teardown_dc_candidate(0, 0x10, false, 0), (0x10, None));
    }

    #[test]
    fn detach_capture_for_context_clears_matching_game_ctx_and_skips_private_ctx() {
        let mk = |dc: usize, hwnd: usize, ctx: usize, capture_ctx: usize| Ctx {
            dc,
            hwnd,
            ctx,
            capture_ctx,
            tex: 0,
            size: (0, 0),
            seq: None,
            capture: Some(None),
            readback: Some(None),
            last_real_swap_size: Some((1280, 720)),
            skipped_since_real: 5,
        };
        let mut table = CtxTable::new();
        table.insert(CtxKey::Hwnd(0x100), mk(0x10, 0x100, 0, 0xAAA));
        table.insert(CtxKey::Hwnd(0x200), mk(0x20, 0x200, 0x999, 0xAAA));
        table.insert(CtxKey::Hwnd(0x300), mk(0x30, 0x300, 0xBBB, 0xBBB));
        table.insert(CtxKey::Hwnd(0x400), mk(0x40, 0x400, 0, 0xCCC));

        // Zero handle is a no-op.
        assert!(detach_capture_for_context(&mut table, 0).is_empty());

        // Deleting game context 0xAAA clears capture_ctx and cached tombstones on both
        // windows that used it, without touching PeerParty's private context or 0xCCC.
        let detached = detach_capture_for_context(&mut table, 0xAAA);
        assert!(detached.is_empty());

        let c1 = table.peek_mut(CtxKey::Hwnd(0x100)).unwrap();
        assert_eq!(c1.capture_ctx, 0);
        assert!(c1.capture.is_none());
        assert!(c1.readback.is_none());

        let c2 = table.peek_mut(CtxKey::Hwnd(0x200)).unwrap();
        assert_eq!(c2.ctx, 0x999);
        assert_eq!(c2.capture_ctx, 0);
        assert!(c2.capture.is_none());
        assert!(c2.readback.is_none());

        // Deleting PeerParty's own private context 0xBBB via hook is ignored.
        let _ = detach_capture_for_context(&mut table, 0xBBB);
        let c3 = table.peek_mut(CtxKey::Hwnd(0x300)).unwrap();
        assert_eq!(c3.capture_ctx, 0xBBB);
        assert!(c3.capture.is_some());

        // Unrelated game context 0xCCC is untouched.
        let c4 = table.peek_mut(CtxKey::Hwnd(0x400)).unwrap();
        assert_eq!(c4.capture_ctx, 0xCCC);
        assert!(c4.capture.is_some());
    }
}
