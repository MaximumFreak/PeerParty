//! Exported GLX and EGL C FFI hooks.

use std::cell::Cell;
use std::ffi::{c_char, c_void};
use std::ptr;
use std::sync::Once;
use std::sync::atomic::AtomicPtr;

use peerparty_vk_proto::dmabuf::MAX_DIMENSION;

use crate::ffi::{MAX_CSTR_NAME_BYTES, bounded_cstr, ffi_fn};

use super::super::GlxSizeCache;
use super::capture::{
    GlCaptureResult, capture_current_frame, destroy_detached_capture, gl_state,
    take_context_capture,
};
use super::gl_layer_enabled;
use super::symbols::{
    EGL_LIBS, GLX_LIBS, GlxFuncs, egl_funcs, glx_funcs, next_egl_get_proc, next_glx_get_proc,
    next_glx_get_proc_arb, register_hook_addrs, resolve_cached_next, resolve_gl_symbol,
};
use super::sys::*;

fn init_hook_addrs() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        register_hook_addrs(
            glXGetProcAddress as *const (),
            glXGetProcAddressARB as *const (),
            eglGetProcAddress as *const (),
        );
    });
}

macro_rules! cached_next_symbol {
    ($fn_name:ident, $ty:ty, $sym:literal, $self_fn:ident, $libs:expr) => {
        fn $fn_name() -> Option<$ty> {
            static FN: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
            // SAFETY: Static C string literals are NUL-terminated and live for `'static`.
            let p = unsafe { resolve_cached_next(&FN, $sym, $self_fn as *const (), $libs) };
            // SAFETY: Resolved symbol matches the requested GLX/EGL ABI function pointer type.
            (!p.is_null()).then(|| unsafe { std::mem::transmute::<*mut c_void, $ty>(p) })
        }
    };
}

cached_next_symbol!(
    next_glx_swap,
    PfnGlxSwapBuffers,
    c"glXSwapBuffers",
    glXSwapBuffers,
    GLX_LIBS
);
cached_next_symbol!(
    next_glx_destroy_context,
    PfnGlxDestroyContext,
    c"glXDestroyContext",
    glXDestroyContext,
    GLX_LIBS
);
cached_next_symbol!(
    next_egl_swap,
    PfnEglSwapBuffers,
    c"eglSwapBuffers",
    eglSwapBuffers,
    EGL_LIBS
);
cached_next_symbol!(
    next_egl_destroy_context,
    PfnEglDestroyContext,
    c"eglDestroyContext",
    eglDestroyContext,
    EGL_LIBS
);

unsafe fn query_glx_size(dpy: *mut c_void, drawable: usize, glx: &GlxFuncs) -> Option<(u32, u32)> {
    if let Some(query) = glx.query_drawable {
        let mut w = 0u32;
        let mut h = 0u32;
        // SAFETY: Caller supplies a valid X11 `Display` and GLX `drawable`; `w`/`h` are valid out-parameters.
        unsafe {
            query(dpy, drawable, GLX_WIDTH, &mut w);
            query(dpy, drawable, GLX_HEIGHT, &mut h);
        }
        if (1..=MAX_DIMENSION).contains(&w) && (1..=MAX_DIMENSION).contains(&h) {
            return Some((w, h));
        }
    }
    if let Some(x_geo) = glx.x_get_geometry {
        let mut root = 0usize;
        let mut x = 0i32;
        let mut y = 0i32;
        let mut w = 0u32;
        let mut h = 0u32;
        let mut bw = 0u32;
        let mut depth = 0u32;
        // SAFETY: Caller supplies a valid X11 `Display` and drawable; all out-parameters are valid local variables.
        if unsafe {
            x_geo(
                dpy, drawable, &mut root, &mut x, &mut y, &mut w, &mut h, &mut bw, &mut depth,
            )
        } != 0
            && (1..=MAX_DIMENSION).contains(&w)
            && (1..=MAX_DIMENSION).contains(&h)
        {
            return Some((w, h));
        }
    }
    let get_iv_p = resolve_gl_symbol(c"glGetIntegerv", false);
    if !get_iv_p.is_null() {
        // SAFETY: `glGetIntegerv` matches `PfnGlGetIntegerv` per the OpenGL ABI.
        let get_iv: PfnGlGetIntegerv = unsafe { std::mem::transmute(get_iv_p) };
        let mut vp = [0i32; 4];
        // SAFETY: A GLX context is current and `vp` has 4 `GLint` elements as required by `GL_VIEWPORT`.
        unsafe { get_iv(GL_VIEWPORT, vp.as_mut_ptr()) };
        if let (Ok(w), Ok(h)) = (u32::try_from(vp[2]), u32::try_from(vp[3]))
            && (1..=MAX_DIMENSION).contains(&w)
            && (1..=MAX_DIMENSION).contains(&h)
        {
            return Some((w, h));
        }
    }
    None
}

thread_local! {
    static IN_GL_SWAP: Cell<bool> = const { Cell::new(false) };
    static GLX_SIZE_CACHE: Cell<Option<GlxSizeCache>> = const { Cell::new(None) };
    static EGL_SIZE_CACHE: Cell<Option<GlxSizeCache>> = const { Cell::new(None) };
}

struct SwapGuard;
impl Drop for SwapGuard {
    fn drop(&mut self) {
        IN_GL_SWAP.with(|f| f.set(false));
    }
}

// --- Exported C FFI hooks ------------------------------------------------------------

ffi_fn! {
    /// Captures the current GLX drawable frame before forwarding to `glXSwapBuffers`.
    ///
    /// # Safety
    /// Intercepts `glXSwapBuffers` when preloaded via `LD_PRELOAD`. Never panics across FFI.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn glXSwapBuffers(dpy: *mut c_void, drawable: usize) {
        init_hook_addrs();
        // SAFETY: Caller satisfies the `glXSwapBuffers` C ABI contract.
        unsafe {
            let outer = !IN_GL_SWAP.with(|f| f.replace(true));
            let _guard = outer.then_some(SwapGuard);
            let mut result = GlCaptureResult::default();
            if outer
                && !dpy.is_null()
                && drawable != 0
                && gl_layer_enabled()
                && !crate::vk_capture_active()
                && let Some(glx) = glx_funcs()
            {
                let ctx = (glx.get_current_context)();
                if !ctx.is_null() {
                    let size = GLX_SIZE_CACHE.with(|cell| {
                        let mut cached = cell.get();
                        let s = GlxSizeCache::lookup_or_query(
                            &mut cached,
                            dpy as usize,
                            drawable,
                            || query_glx_size(dpy, drawable, glx),
                        );
                        cell.set(cached);
                        s
                    });
                    if let Some((w, h)) = size {
                        result = capture_current_frame(ctx as usize, drawable, w, h, None);
                    }
                }
            }
            if !result.skip_real_swap
                && let Some(real) = next_glx_swap()
            {
                real(dpy, drawable);
            }
            if outer && let Some(ring) = result.pace_ring {
                gl_state().pacer.lock().pace(&ring);
            }
        }
    }
}

ffi_fn! {
    /// Releases cached capture state for a GLX context before forwarding destruction.
    ///
    /// # Safety
    /// Intercepts `glXDestroyContext` when preloaded via `LD_PRELOAD` so destroyed GLX
    /// contexts evict their cached capture state and release external Vulkan/FD resources
    /// before the allocator can reuse the context pointer address.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn glXDestroyContext(dpy: *mut c_void, ctx: *mut c_void) {
        // SAFETY: Caller satisfies the `glXDestroyContext` C ABI contract.
        unsafe {
            let detached = if !ctx.is_null() && gl_layer_enabled() {
                take_context_capture(ctx as usize)
            } else {
                None
            };
            if let Some(real) = next_glx_destroy_context() {
                real(dpy, ctx);
            }
            if let Some(cap) = detached {
                destroy_detached_capture(cap);
            }
        }
    }
}

unsafe fn resolve_glx_hook(proc_name: *const c_char, arb_first: bool) -> *mut c_void {
    init_hook_addrs();
    // SAFETY: Caller satisfies the `glXGetProcAddress*` C ABI contract; `proc_name` is read with `bounded_cstr`.
    unsafe {
        if gl_layer_enabled()
            && let Some(name) = bounded_cstr(proc_name, MAX_CSTR_NAME_BYTES)
        {
            if name == c"glXSwapBuffers" && next_glx_swap().is_some() {
                return glXSwapBuffers as *mut c_void;
            }
            if name == c"glXDestroyContext" && next_glx_destroy_context().is_some() {
                return glXDestroyContext as *mut c_void;
            }
        }
        let next = if arb_first {
            next_glx_get_proc_arb().or_else(next_glx_get_proc)
        } else {
            next_glx_get_proc()
        };
        next.map_or(ptr::null_mut(), |f| f(proc_name))
    }
}

ffi_fn! {
    /// Resolves intercepted GLX entry points or forwards to the underlying `glXGetProcAddress`.
    ///
    /// # Safety
    /// Intercepts `glXGetProcAddress` so dynamically resolved `glXSwapBuffers` and
    /// `glXDestroyContext` pointers route through PeerParty's capture hooks when enabled.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn glXGetProcAddress(proc_name: *const c_char) -> *mut c_void {
        // SAFETY: Caller satisfies the `glXGetProcAddress` C ABI contract.
        unsafe { resolve_glx_hook(proc_name, false) }
    }
}

ffi_fn! {
    /// Resolves intercepted GLX entry points or forwards to the underlying `glXGetProcAddressARB`.
    ///
    /// # Safety
    /// Intercepts `glXGetProcAddressARB` so dynamically resolved `glXSwapBuffers` and
    /// `glXDestroyContext` pointers route through PeerParty's capture hooks when enabled.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn glXGetProcAddressARB(proc_name: *const c_char) -> *mut c_void {
        // SAFETY: Caller satisfies the `glXGetProcAddressARB` C ABI contract.
        unsafe { resolve_glx_hook(proc_name, true) }
    }
}

ffi_fn! {
    /// Captures the current EGL surface frame before forwarding to `eglSwapBuffers`.
    ///
    /// # Safety
    /// Intercepts `eglSwapBuffers` when preloaded via `LD_PRELOAD`. Never panics across FFI.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn eglSwapBuffers(dpy: *mut c_void, surface: *mut c_void) -> u32 {
        init_hook_addrs();
        // SAFETY: Caller satisfies the `eglSwapBuffers` C ABI contract.
        unsafe {
            let outer = !IN_GL_SWAP.with(|f| f.replace(true));
            let _guard = outer.then_some(SwapGuard);
            let mut result = GlCaptureResult::default();
            if outer
                && !dpy.is_null()
                && !surface.is_null()
                && gl_layer_enabled()
                && !crate::vk_capture_active()
                && let Some(egl) = egl_funcs()
            {
                let ctx = (egl.get_current_context)();
                if !ctx.is_null() {
                    let size = EGL_SIZE_CACHE.with(|cell| {
                        let mut cached = cell.get();
                        let s = GlxSizeCache::lookup_or_query(
                            &mut cached,
                            dpy as usize,
                            surface as usize,
                            || {
                                let mut w = 0i32;
                                let mut h = 0i32;
                                if (egl.query_surface)(dpy, surface, EGL_WIDTH, &mut w) == EGL_TRUE
                                    && (egl.query_surface)(dpy, surface, EGL_HEIGHT, &mut h)
                                        == EGL_TRUE
                                    && let (Ok(wu), Ok(hu)) = (u32::try_from(w), u32::try_from(h))
                                    && (1..=MAX_DIMENSION).contains(&wu)
                                    && (1..=MAX_DIMENSION).contains(&hu)
                                {
                                    Some((wu, hu))
                                } else {
                                    None
                                }
                            },
                        );
                        cell.set(cached);
                        s
                    });
                    if let Some((wu, hu)) = size {
                        result = capture_current_frame(
                            ctx as usize,
                            surface as usize,
                            wu,
                            hu,
                            Some((dpy, ctx)),
                        );
                    }
                }
            }
            let rc = if result.skip_real_swap {
                EGL_TRUE
            } else {
                next_egl_swap().map_or(0, |real| real(dpy, surface))
            };
            if outer && let Some(ring) = result.pace_ring {
                gl_state().pacer.lock().pace(&ring);
            }
            rc
        }
    }
}

ffi_fn! {
    /// Releases cached capture state for an EGL context before forwarding destruction.
    ///
    /// # Safety
    /// Intercepts `eglDestroyContext` when preloaded via `LD_PRELOAD` so destroyed EGL
    /// contexts evict their cached capture state and release external EGLImage/Vulkan/FD
    /// resources before the allocator can reuse the context pointer address.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn eglDestroyContext(dpy: *mut c_void, ctx: *mut c_void) -> u32 {
        // SAFETY: Caller satisfies the `eglDestroyContext` C ABI contract.
        unsafe {
            let detached = if !ctx.is_null() && gl_layer_enabled() {
                take_context_capture(ctx as usize)
            } else {
                None
            };
            let rc = next_egl_destroy_context().map_or(0, |real| real(dpy, ctx));
            if let Some(cap) = detached {
                destroy_detached_capture(cap);
            }
            rc
        }
    }
}

ffi_fn! {
    /// Resolves intercepted EGL entry points or forwards to the underlying `eglGetProcAddress`.
    ///
    /// # Safety
    /// Intercepts `eglGetProcAddress` so dynamically resolved `eglSwapBuffers` and
    /// `eglDestroyContext` pointers route through PeerParty's capture hooks when enabled.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn eglGetProcAddress(proc_name: *const c_char) -> *mut c_void {
        init_hook_addrs();
        // SAFETY: Caller satisfies the `eglGetProcAddress` C ABI contract; `proc_name` is read with `bounded_cstr`.
        unsafe {
            if gl_layer_enabled()
                && let Some(name) = bounded_cstr(proc_name, MAX_CSTR_NAME_BYTES)
            {
                if name == c"eglSwapBuffers" && next_egl_swap().is_some() {
                    return eglSwapBuffers as *mut c_void;
                }
                if name == c"eglDestroyContext" && next_egl_destroy_context().is_some() {
                    return eglDestroyContext as *mut c_void;
                }
            }
            next_egl_get_proc().map_or(ptr::null_mut(), |f| f(proc_name))
        }
    }
}
