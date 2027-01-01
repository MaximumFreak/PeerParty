//! OpenGL overlay drawing, swap-interval control, context teardown, and detour hooks.

use std::sync::atomic::Ordering;

use super::super::com;
use super::{
    BGRA, Ctx, CtxTable, Gl, HOOKS, KEEPALIVE_SWAP_INTERVAL, STATE, SkipRealSwapParams,
    SwapOutcome, TEXTURE_2D, UNSIGNED_BYTE, allow_gl_skip_swap, gl, gl_skip_swap_enabled,
    glcapture, is_window, on_swap, should_check_obs, should_skip_real_swap,
};
use crate::log;

#[derive(Clone, Copy)]
pub(super) struct SkipEval {
    env_skip_enabled: bool,
    obs_loaded: bool,
    reshade_loaded: bool,
    pacing_wanted: bool,
}

pub(super) fn read_skip_eval(cap: bool, pacing_wanted: bool) -> SkipEval {
    let env_skip_enabled = gl_skip_swap_enabled();
    let (obs_loaded, reshade_loaded) = if cap && env_skip_enabled {
        let tick = STATE.obs_check_counter.fetch_add(1, Ordering::Relaxed);
        if should_check_obs(tick) {
            let obs = super::super::obs_graphics_hook_loaded();
            let reshade = super::super::reshade_loaded();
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
    SkipEval {
        env_skip_enabled,
        obs_loaded,
        reshade_loaded,
        pacing_wanted,
    }
}

pub(super) fn update_skip_real(
    g: &Gl,
    c: &mut Ctx,
    size: Option<(u32, u32, usize)>,
    captured_gpu: bool,
    eval: SkipEval,
) -> bool {
    let dims = size.map(|(w, h, _)| (w, h));
    let obs_active = captured_gpu && eval.obs_loaded;
    if obs_active && !STATE.obs_skip_swap_logged.swap(true, Ordering::Relaxed) {
        log!(
            "video: OBS graphics hook detected; keeping real OpenGL SwapBuffers active for coexistence"
        );
    }
    let reshade_active = captured_gpu && eval.reshade_loaded;
    if reshade_active && !STATE.reshade_skip_swap_logged.swap(true, Ordering::Relaxed) {
        log!("video: ReShade detected; keeping real OpenGL SwapBuffers active for coexistence");
    }
    let skip_enabled = allow_gl_skip_swap(eval.env_skip_enabled, obs_active || reshade_active);
    let live = captured_gpu && super::super::capture::compositor_live();
    let game_interval = if skip_enabled && captured_gpu && live && !eval.pacing_wanted {
        current_swap_interval(g)
    } else {
        None
    };
    let skip = should_skip_real_swap(SkipRealSwapParams {
        skip_enabled,
        captured_gpu,
        compositor_live: live,
        pacing_wanted: eval.pacing_wanted,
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
}

pub(super) fn finish_skip_real(skip_real: bool) -> bool {
    if skip_real && !STATE.skip_swap_logged.swap(true, Ordering::Relaxed) {
        log!(
            "video: skipping hidden-window OpenGL SwapBuffers while GPU compositor is live (periodic keepalive every {KEEPALIVE_SWAP_INTERVAL} frames; set PEERPARTY_GL_SKIP_SWAP=0 to disable)"
        );
    }
    skip_real
}

/// Draws the overlay `f` over the back buffer (`w x h`), our context current.
pub(super) fn draw(g: &Gl, c: &mut Ctx, f: &super::super::Frame, w: u32, h: u32) {
    let (Ok(fw), Ok(fh), Ok(vw), Ok(vh)) = (
        i32::try_from(f.w),
        i32::try_from(f.h),
        i32::try_from(w),
        i32::try_from(h),
    ) else {
        return;
    };
    // SAFETY: Caller guarantees PeerParty's OpenGL context is current on this thread.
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
            super::super::drew("OpenGL");
        }
    }
}

pub(super) fn rect_size(left: i32, top: i32, right: i32, bottom: i32) -> (u32, u32) {
    (
        right.saturating_sub(left).max(0) as u32,
        bottom.saturating_sub(top).max(0) as u32,
    )
}

pub(super) fn client_size(dc: usize) -> Option<(u32, u32, usize)> {
    use windows_sys::Win32::Graphics::Gdi::WindowFromDC;
    use windows_sys::Win32::UI::WindowsAndMessaging::GetClientRect;
    // SAFETY: `WindowFromDC` safely returns null for an invalid or memory DC.
    let wnd = unsafe { WindowFromDC(dc as _) };
    if wnd.is_null() {
        return None;
    }
    // SAFETY: `RECT` is plain-old-data and zero-initialized before `GetClientRect`.
    let mut r = unsafe { std::mem::zeroed() };
    // SAFETY: `wnd` is non-null and `r` is a live writable `RECT`.
    if unsafe { GetClientRect(wnd, &mut r) } == 0 {
        return None;
    }
    let (w, h) = rect_size(r.left, r.top, r.right, r.bottom);
    Some((w, h, wnd as usize))
}

pub(super) struct SwapControl {
    set: unsafe extern "system" fn(i32) -> i32,
    get: Option<unsafe extern "system" fn() -> i32>,
}

fn resolve_swap_control() -> Option<SwapControl> {
    let m = com::module("opengl32.dll");
    type GetProc = unsafe extern "system" fn(*const u8) -> usize;
    // SAFETY: `wglGetProcAddress` in `opengl32.dll` matches `GetProc`.
    let get_proc: GetProc =
        unsafe { std::mem::transmute::<usize, GetProc>(com::proc(m, c"wglGetProcAddress")?) };
    let ext = |n: &std::ffi::CStr| {
        // SAFETY: `n` is a valid NUL-terminated C string and an OpenGL context is current.
        let p = unsafe { get_proc(n.as_ptr().cast()) };
        (p > 3 && p != usize::MAX).then_some(p)
    };
    // SAFETY: `wglSwapIntervalEXT` matches `fn(i32) -> i32`.
    let set = unsafe {
        std::mem::transmute::<usize, unsafe extern "system" fn(i32) -> i32>(ext(
            c"wglSwapIntervalEXT",
        )?)
    };
    // SAFETY: `wglGetSwapIntervalEXT` matches `fn() -> i32`.
    let get = ext(c"wglGetSwapIntervalEXT")
        .map(|p| unsafe { std::mem::transmute::<usize, unsafe extern "system" fn() -> i32>(p) });
    Some(SwapControl { set, get })
}

fn cache_swap_control(
    cell: &std::sync::OnceLock<SwapControl>,
    resolve: impl FnOnce() -> Option<SwapControl>,
) -> Option<&SwapControl> {
    if let Some(cached) = cell.get() {
        return Some(cached);
    }
    let resolved = resolve()?;
    let _ = cell.set(resolved);
    cell.get()
}

fn swap_control(g: &Gl) -> Option<&'static SwapControl> {
    if let Some(cached) = STATE.swap_control.get() {
        return Some(cached);
    }
    // SAFETY: `wglGetCurrentContext` has no preconditions.
    if unsafe { (g.get_context)() } == 0 {
        return None;
    }
    cache_swap_control(&STATE.swap_control, resolve_swap_control)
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

pub(super) fn sync_swap_interval(pacing_wanted: bool) {
    if !pacing_wanted && !SWAP_INTERVAL_STATE.with(|s| s.get().0) {
        return;
    }
    let Some(g) = gl() else { return };
    // SAFETY: `wglGetCurrentContext` has no preconditions.
    if unsafe { (g.get_context)() } == 0 {
        return;
    }
    let Some(sc) = swap_control(g) else { return };
    let current = sc.get.map(|f| {
        // SAFETY: An OpenGL context is current on this thread.
        unsafe { f() }
    });
    let next = SWAP_INTERVAL_STATE.with(|s| {
        let (mut suppressed, mut saved) = s.get();
        let out = desired_swap_interval(pacing_wanted, current, &mut saved, &mut suppressed);
        s.set((suppressed, saved));
        out
    });
    if let Some(interval) = next {
        // SAFETY: An OpenGL context is current on this thread.
        unsafe { (sc.set)(interval) };
    }
}

pub(super) fn current_swap_interval(g: &Gl) -> Option<i32> {
    // SAFETY: `wglGetCurrentContext` has no preconditions.
    if unsafe { (g.get_context)() } == 0 {
        return None;
    }
    let sc = swap_control(g)?;
    let get = sc.get?;
    // SAFETY: An OpenGL context is current on this thread.
    Some(unsafe { get() })
}

fn flush_current_context() {
    if let Some(g) = gl() {
        // SAFETY: `wglGetCurrentContext` has no preconditions.
        if unsafe { (g.get_context)() } != 0 {
            // SAFETY: Context was just verified current on this thread.
            unsafe { (g.flush)() };
        }
    }
}

thread_local! {
    /// Inside one of the swap hooks: a swap that calls another inside is seen once.
    pub(super) static IN_SWAP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Inside `delete_context_hook`: prevents re-entrant lock acquisition on `STATE.ctx`.
    static IN_DELETE_CONTEXT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Whether we suppressed the game's OpenGL VSync (`wglSwapIntervalEXT(0)`) while
    /// PeerParty's frame pacer is active, and the game's prior interval to restore.
    static SWAP_INTERVAL_STATE: std::cell::Cell<(bool, Option<i32>)> = const { std::cell::Cell::new((false, None)) };
}

pub(super) struct DetachedCapture {
    dc: usize,
    hwnd: usize,
    capture: Option<glcapture::GlCapture>,
    readback: Option<glcapture::GlReadback>,
}

/// Detaches and clears any `capture` / `readback` state owned by `hglrc` across tracked
/// windows, skipping PeerParty's own private context (`c.ctx == hglrc`). Always clears
/// `c.capture_ctx = 0` and resets cached probe failures (`Some(None)`) on matching
/// entries so a reused `HGLRC` handle value can never inherit destroyed GL objects.
pub(super) fn detach_capture_for_context(
    all: &mut CtxTable<Ctx>,
    hglrc: usize,
) -> Vec<DetachedCapture> {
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
pub(super) fn teardown_dc_candidate(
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
    // SAFETY: `wglGetCurrentDC` / `wglGetCurrentContext` have no preconditions.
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
            // SAFETY: `item.hwnd` was just confirmed live by `IsWindow`.
            unsafe { GetDC(item.hwnd as _) as usize }
        } else {
            0
        };
        let (dc, owned_hwnd) = teardown_dc_candidate(item.hwnd, item.dc, hwnd_live, fresh_dc);
        if dc != 0 {
            // SAFETY: `dc` is live and `hglrc` is the context being deleted.
            if unsafe { (g.make_current)(dc, hglrc) } != 0 {
                made_current = true;
                if let Some(hwnd) = owned_hwnd {
                    temp_dc = Some((hwnd, dc));
                }
                break;
            }
        }
        if let Some(hwnd) = owned_hwnd {
            // SAFETY: `dc` was obtained from `GetDC(hwnd)` above.
            unsafe { ReleaseDC(hwnd as _, dc as _) };
        }
    }
    if made_current {
        drop(detached);
        // SAFETY: Restoring caller's previous DC and context.
        unsafe { (g.make_current)(old_dc, old_ctx) };
        if let Some((hwnd, dc)) = temp_dc {
            // SAFETY: `dc` was obtained from `GetDC(hwnd)` above.
            unsafe { ReleaseDC(hwnd as _, dc as _) };
        }
    } else {
        // SAFETY: `wglGetCurrentContext` has no preconditions.
        if old_ctx != 0 && unsafe { (g.get_context)() } != old_ctx {
            // SAFETY: Restoring caller's previous DC and context.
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

pub(super) fn swapping(dc: usize, real: impl FnOnce() -> i32) -> i32 {
    let outer = !IN_SWAP.with(|s| s.replace(true));
    let _guard = outer.then_some(SwapGuard);
    let frame_link = if outer {
        super::super::capture::FrameLink::current()
    } else {
        super::super::capture::FrameLink::default()
    };
    let outcome = if outer {
        let _link_guard = frame_link.enter();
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
            super::super::capture::pace_with_link(&frame_link);
        }
    }
    r
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn swap_hook(dc: usize) -> i32 {
        swapping(dc, || {
            HOOKS.swap.get().map_or(0, |d| {
                // SAFETY: Forwards `wglSwapBuffers` argument verbatim to the original trampoline.
                unsafe { d.call(dc) }
            })
        })
    }
}

/// WGL_SWAP_MAIN_PLANE: the swap that shows the frame.
const MAIN_PLANE: u32 = 1;

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn swap_layer_hook(dc: usize, planes: u32) -> i32 {
        let real = || {
            HOOKS.swap_layer.get().map_or(0, |d| {
                // SAFETY: Forwards `wglSwapLayerBuffers` arguments verbatim to the original trampoline.
                unsafe { d.call(dc, planes) }
            })
        };
        if planes & MAIN_PLANE == 0 {
            real()
        } else {
            swapping(dc, real)
        }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn gdi_swap_hook(dc: usize) -> i32 {
        swapping(dc, || {
            HOOKS.gdi_swap.get().map_or(0, |d| {
                // SAFETY: Forwards `SwapBuffers` argument verbatim to the original trampoline.
                unsafe { d.call(dc) }
            })
        })
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn delete_context_hook(hglrc: usize) -> i32 {
        let outer = !IN_DELETE_CONTEXT.with(|s| s.replace(true));
        let _guard = outer.then_some(DeleteContextGuard);
        if outer {
            let _ = std::panic::catch_unwind(|| on_delete_context(hglrc));
        }
        HOOKS.delete_context.get().map_or(0, |d| {
            // SAFETY: Forwards `wglDeleteContext` argument verbatim to the original trampoline.
            unsafe { d.call(hglrc) }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn dwm_flush_hook() -> i32 {
        if super::super::capture::pacing_wanted() && STATE.gl_active.load(Ordering::Acquire) {
            return 0;
        }
        HOOKS.dwm_flush.get().map_or(0, |d| {
            // SAFETY: Forwards `DwmFlush` call to the original trampoline.
            unsafe { d.call() }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    unsafe extern "system" fn dummy_set(_: i32) -> i32 {
        1
    }

    #[test]
    fn swap_control_does_not_latch_none() {
        let cell = std::sync::OnceLock::new();
        assert!(cache_swap_control(&cell, || None).is_none());
        assert!(cell.get().is_none());
        let first = cache_swap_control(&cell, || {
            Some(SwapControl {
                set: dummy_set,
                get: None,
            })
        });
        assert!(first.is_some());
        let mut called = false;
        let second = cache_swap_control(&cell, || {
            called = true;
            None
        });
        assert!(second.is_some());
        assert!(!called);
    }
}
