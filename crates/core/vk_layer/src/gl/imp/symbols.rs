//! Dynamic symbol resolution for GLX, EGL, and OpenGL entry points.

use std::cell::Cell;
use std::ffi::{CStr, c_void};
use std::ptr;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicPtr, Ordering};

use super::super::{ext_string_has, gl_version_at_least, has_gl_semaphore_fd_exts};
use super::hooks::{
    eglDestroyContext, eglGetProcAddress, eglSwapBuffers, glXDestroyContext, glXGetProcAddress,
    glXGetProcAddressARB, glXSwapBuffers,
};
use super::sys::*;

// --- Dynamic symbol resolution -------------------------------------------------------

thread_local! {
    static DLSYM_DEPTH: Cell<u8> = const { Cell::new(0) };
}

struct DlsymDepthGuard(u8);
impl Drop for DlsymDepthGuard {
    fn drop(&mut self) {
        DLSYM_DEPTH.with(|d| d.set(self.0));
    }
}

unsafe fn dlsym_next_or_lib(
    name: &CStr,
    self_addr: *const (),
    fallback_libs: &[&CStr],
) -> *mut c_void {
    let depth = DLSYM_DEPTH.with(Cell::get);
    if depth >= 2 {
        return ptr::null_mut();
    }
    DLSYM_DEPTH.with(|d| d.set(depth + 1));
    let _guard = DlsymDepthGuard(depth);

    if depth == 0 {
        // SAFETY: `name` is a valid NUL-terminated `CStr`.
        let p = unsafe { libc::dlsym(libc::RTLD_NEXT, name.as_ptr()) };
        if !p.is_null() && p != self_addr as *mut c_void {
            return p;
        }
    }
    for lib in fallback_libs {
        // SAFETY: `lib` is a valid NUL-terminated library name; `RTLD_NOLOAD` only queries already-loaded objects.
        let h = unsafe { libc::dlopen(lib.as_ptr(), libc::RTLD_LAZY | libc::RTLD_NOLOAD) };
        if !h.is_null() {
            // SAFETY: `h` is a valid `dlopen` handle and `name` is a valid NUL-terminated `CStr`.
            let s = unsafe { libc::dlsym(h, name.as_ptr()) };
            // SAFETY: `h` was returned by `dlopen` above and is closed once here.
            unsafe { libc::dlclose(h) };
            if !s.is_null() && s != self_addr as *mut c_void {
                return s;
            }
        }
    }
    ptr::null_mut()
}

/// Resolves and caches a non-null symbol pointer without permanently caching `None`,
/// so a library `dlopen`'d later in the process (e.g. `libEGL.so.1` after GLX init)
/// is still discovered on subsequent calls.
unsafe fn resolve_cached_next(
    slot: &AtomicPtr<c_void>,
    name: &CStr,
    self_addr: *const (),
    fallback_libs: &[&CStr],
) -> *mut c_void {
    let cached = slot.load(Ordering::Acquire);
    if !cached.is_null() {
        return cached;
    }
    // SAFETY: Caller supplies valid NUL-terminated symbol/library names matching `dlsym_next_or_lib`'s contract.
    let p = unsafe { dlsym_next_or_lib(name, self_addr, fallback_libs) };
    if !p.is_null() {
        slot.store(p, Ordering::Release);
    }
    p
}

macro_rules! cached_next_symbol {
    ($fn_name:ident, $ty:ty, $sym:literal, $self_fn:ident, $libs:expr) => {
        pub(super) fn $fn_name() -> Option<$ty> {
            static FN: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
            // SAFETY: Static C string literals are NUL-terminated and live for `'static`.
            let p = unsafe { resolve_cached_next(&FN, $sym, $self_fn as *const (), $libs) };
            // SAFETY: Resolved symbol matches the requested GLX/EGL ABI function pointer type.
            (!p.is_null()).then(|| unsafe { std::mem::transmute::<*mut c_void, $ty>(p) })
        }
    };
}

const GLX_LIBS: &[&CStr] = &[c"libGLX.so.0", c"libGL.so.1"];
const EGL_LIBS: &[&CStr] = &[c"libEGL.so.1"];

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
    next_glx_get_proc,
    PfnGlxGetProcAddress,
    c"glXGetProcAddress",
    glXGetProcAddress,
    GLX_LIBS
);
cached_next_symbol!(
    next_glx_get_proc_arb,
    PfnGlxGetProcAddress,
    c"glXGetProcAddressARB",
    glXGetProcAddressARB,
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
cached_next_symbol!(
    next_egl_get_proc,
    PfnEglGetProcAddress,
    c"eglGetProcAddress",
    eglGetProcAddress,
    EGL_LIBS
);

pub(super) fn resolve_gl_symbol(name: &CStr, prefer_egl: bool) -> *mut c_void {
    if prefer_egl && let Some(get) = next_egl_get_proc() {
        // SAFETY: `name` is a valid NUL-terminated `CStr`.
        let p = unsafe { get(name.as_ptr()) };
        if !p.is_null() {
            return p;
        }
    }
    if let Some(get) = next_glx_get_proc().or_else(next_glx_get_proc_arb) {
        // SAFETY: `name` is a valid NUL-terminated `CStr`.
        let p = unsafe { get(name.as_ptr()) };
        if !p.is_null() {
            return p;
        }
    }
    if !prefer_egl && let Some(get) = next_egl_get_proc() {
        // SAFETY: `name` is a valid NUL-terminated `CStr`.
        let p = unsafe { get(name.as_ptr()) };
        if !p.is_null() {
            return p;
        }
    }
    // SAFETY: `name` is a valid NUL-terminated `CStr`.
    unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) }
}

#[derive(Clone, Copy)]
pub(super) struct GlFuncs {
    pub(super) gen_textures: PfnGlGenTextures,
    pub(super) delete_textures: PfnGlDeleteTextures,
    pub(super) bind_texture: PfnGlBindTexture,
    pub(super) bind_buffer: Option<PfnGlBindBuffer>,
    pub(super) tex_parameteri: PfnGlTexParameteri,
    pub(super) tex_image_2d: PfnGlTexImage2D,
    pub(super) gen_framebuffers: PfnGlGenFramebuffers,
    pub(super) delete_framebuffers: PfnGlDeleteFramebuffers,
    pub(super) bind_framebuffer: PfnGlBindFramebuffer,
    pub(super) framebuffer_texture_2d: PfnGlFramebufferTexture2D,
    pub(super) check_framebuffer_status: PfnGlCheckFramebufferStatus,
    pub(super) blit_framebuffer: PfnGlBlitFramebuffer,
    pub(super) blit_named_framebuffer: Option<PfnGlBlitNamedFramebuffer>,
    pub(super) read_buffer: PfnGlReadBuffer,
    pub(super) get_integerv: PfnGlGetIntegerv,
    pub(super) get_framebuffer_attachment_parameteriv:
        Option<PfnGlGetFramebufferAttachmentParameteriv>,
    pub(super) is_enabled: PfnGlIsEnabled,
    pub(super) enable: PfnGlEnable,
    pub(super) disable: PfnGlDisable,
    pub(super) flush: PfnGlFlush,
    pub(super) get_error: PfnGlGetError,
    pub(super) get_string: Option<PfnGlGetString>,
    pub(super) get_stringi: Option<PfnGlGetStringi>,
    pub(super) fence_sync: Option<PfnGlFenceSync>,
    pub(super) client_wait_sync: Option<PfnGlClientWaitSync>,
    pub(super) delete_sync: Option<PfnGlDeleteSync>,
    pub(super) get_unsigned_bytei_v_ext: Option<PfnGlGetUnsignedByteiVExt>,
    pub(super) create_memory_objects_ext: Option<PfnGlCreateMemoryObjectsExt>,
    pub(super) delete_memory_objects_ext: Option<PfnGlDeleteMemoryObjectsExt>,
    pub(super) memory_object_parameteriv_ext: Option<PfnGlMemoryObjectParameterivExt>,
    pub(super) import_memory_fd_ext: Option<PfnGlImportMemoryFdExt>,
    pub(super) tex_storage_mem_2d_ext: Option<PfnGlTexStorageMem2DExt>,
    pub(super) gen_semaphores_ext: Option<PfnGlGenSemaphoresExt>,
    pub(super) delete_semaphores_ext: Option<PfnGlDeleteSemaphoresExt>,
    pub(super) import_semaphore_fd_ext: Option<PfnGlImportSemaphoreFdExt>,
    pub(super) signal_semaphore_ext: Option<PfnGlSignalSemaphoreExt>,
    pub(super) is_gles: bool,
    pub(super) has_framebuffer_srgb: bool,
}

impl GlFuncs {
    pub(super) unsafe fn load(prefer_egl: bool) -> Option<Self> {
        macro_rules! req {
            ($name:literal, $ty:ty) => {{
                let p = resolve_gl_symbol($name, prefer_egl);
                if p.is_null() {
                    return None;
                }
                // SAFETY: GL symbol name matches function pointer type `$ty` per the OpenGL ABI.
                unsafe { std::mem::transmute::<*mut c_void, $ty>(p) }
            }};
        }
        macro_rules! opt {
            ($name:literal, $ty:ty) => {{
                let p = resolve_gl_symbol($name, prefer_egl);
                // SAFETY: GL symbol name matches function pointer type `$ty` per the OpenGL ABI.
                (!p.is_null()).then(|| unsafe { std::mem::transmute::<*mut c_void, $ty>(p) })
            }};
        }
        let get_string = opt!(c"glGetString", PfnGlGetString);
        let get_stringi = opt!(c"glGetStringi", PfnGlGetStringi);
        let get_integerv = req!(c"glGetIntegerv", PfnGlGetIntegerv);
        let gl_version_str = get_string.and_then(|f| {
            // SAFETY: Caller guarantees a GL context is current.
            let p = unsafe { f(GL_VERSION) };
            // SAFETY: Non-null `glGetString` returns a static NUL-terminated string.
            (!p.is_null()).then(|| unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned())
        });
        let is_gles = gl_version_str
            .as_deref()
            .is_some_and(|v| v.contains("OpenGL ES"));

        let mut funcs = Self {
            gen_textures: req!(c"glGenTextures", PfnGlGenTextures),
            delete_textures: req!(c"glDeleteTextures", PfnGlDeleteTextures),
            bind_texture: req!(c"glBindTexture", PfnGlBindTexture),
            bind_buffer: opt!(c"glBindBuffer", PfnGlBindBuffer),
            tex_parameteri: req!(c"glTexParameteri", PfnGlTexParameteri),
            tex_image_2d: req!(c"glTexImage2D", PfnGlTexImage2D),
            gen_framebuffers: req!(c"glGenFramebuffers", PfnGlGenFramebuffers),
            delete_framebuffers: req!(c"glDeleteFramebuffers", PfnGlDeleteFramebuffers),
            bind_framebuffer: req!(c"glBindFramebuffer", PfnGlBindFramebuffer),
            framebuffer_texture_2d: req!(c"glFramebufferTexture2D", PfnGlFramebufferTexture2D),
            check_framebuffer_status: req!(
                c"glCheckFramebufferStatus",
                PfnGlCheckFramebufferStatus
            ),
            blit_framebuffer: req!(c"glBlitFramebuffer", PfnGlBlitFramebuffer),
            blit_named_framebuffer: None,
            read_buffer: req!(c"glReadBuffer", PfnGlReadBuffer),
            get_integerv,
            get_framebuffer_attachment_parameteriv: opt!(
                c"glGetFramebufferAttachmentParameteriv",
                PfnGlGetFramebufferAttachmentParameteriv
            ),
            is_enabled: req!(c"glIsEnabled", PfnGlIsEnabled),
            enable: req!(c"glEnable", PfnGlEnable),
            disable: req!(c"glDisable", PfnGlDisable),
            flush: req!(c"glFlush", PfnGlFlush),
            get_error: req!(c"glGetError", PfnGlGetError),
            get_string,
            get_stringi,
            fence_sync: opt!(c"glFenceSync", PfnGlFenceSync),
            client_wait_sync: opt!(c"glClientWaitSync", PfnGlClientWaitSync),
            delete_sync: opt!(c"glDeleteSync", PfnGlDeleteSync),
            get_unsigned_bytei_v_ext: opt!(c"glGetUnsignedBytei_vEXT", PfnGlGetUnsignedByteiVExt),
            create_memory_objects_ext: opt!(
                c"glCreateMemoryObjectsEXT",
                PfnGlCreateMemoryObjectsExt
            ),
            delete_memory_objects_ext: opt!(
                c"glDeleteMemoryObjectsEXT",
                PfnGlDeleteMemoryObjectsExt
            ),
            memory_object_parameteriv_ext: opt!(
                c"glMemoryObjectParameterivEXT",
                PfnGlMemoryObjectParameterivExt
            ),
            import_memory_fd_ext: opt!(c"glImportMemoryFdEXT", PfnGlImportMemoryFdExt),
            tex_storage_mem_2d_ext: opt!(c"glTexStorageMem2DEXT", PfnGlTexStorageMem2DExt),
            gen_semaphores_ext: opt!(c"glGenSemaphoresEXT", PfnGlGenSemaphoresExt),
            delete_semaphores_ext: opt!(c"glDeleteSemaphoresEXT", PfnGlDeleteSemaphoresExt),
            import_semaphore_fd_ext: opt!(c"glImportSemaphoreFdEXT", PfnGlImportSemaphoreFdExt),
            signal_semaphore_ext: opt!(c"glSignalSemaphoreEXT", PfnGlSignalSemaphoreExt),
            is_gles,
            has_framebuffer_srgb: false,
        };
        // SAFETY: A GL context is current and `has_extension` only queries static extension strings.
        funcs.has_framebuffer_srgb =
            !is_gles || unsafe { funcs.has_extension("GL_EXT_sRGB_write_control") };
        let has_dsa = !is_gles
            && (gl_version_str
                .as_deref()
                .is_some_and(|v| gl_version_at_least(v, 4, 5))
                // SAFETY: A GL context is current.
                || unsafe { funcs.has_extension("GL_ARB_direct_state_access") });
        if has_dsa {
            funcs.blit_named_framebuffer =
                opt!(c"glBlitNamedFramebuffer", PfnGlBlitNamedFramebuffer);
        }
        Some(funcs)
    }

    pub(super) unsafe fn has_extension(&self, needle: &str) -> bool {
        if let Some(get_stringi) = self.get_stringi {
            let mut count = 0i32;
            // SAFETY: Caller guarantees a GL context is current; `count` is a valid out-parameter.
            unsafe { (self.get_integerv)(GL_NUM_EXTENSIONS, &mut count) };
            if count > 0 {
                for i in 0..count as u32 {
                    // SAFETY: `i < count` with a current GL context.
                    let p = unsafe { get_stringi(GL_EXTENSIONS, i) };
                    // SAFETY: Non-null `glGetStringi` returns a static NUL-terminated string.
                    if !p.is_null() && unsafe { CStr::from_ptr(p) }.to_str().ok() == Some(needle) {
                        return true;
                    }
                }
                return false;
            }
        }
        if let Some(get_string) = self.get_string {
            // SAFETY: Caller guarantees a GL context is current.
            let p = unsafe { get_string(GL_EXTENSIONS) };
            if !p.is_null()
                && let Ok(s) =
                    // SAFETY: Non-null `glGetString` returns a static NUL-terminated string.
                    unsafe { CStr::from_ptr(p) }.to_str()
            {
                return ext_string_has(s, needle);
            }
        }
        false
    }

    pub(super) unsafe fn supports_semaphore_fd(&self) -> bool {
        if self.gen_semaphores_ext.is_none()
            || self.delete_semaphores_ext.is_none()
            || self.import_semaphore_fd_ext.is_none()
            || self.signal_semaphore_ext.is_none()
        {
            return false;
        }
        if let Some(get_stringi) = self.get_stringi {
            let mut count = 0i32;
            // SAFETY: Caller guarantees a GL context is current; `count` is a valid out-parameter.
            unsafe { (self.get_integerv)(GL_NUM_EXTENSIONS, &mut count) };
            if count > 0 {
                let mut has_sem = false;
                let mut has_sem_fd = false;
                for i in 0..count as u32 {
                    // SAFETY: `i < count` with a current GL context.
                    let p = unsafe { get_stringi(GL_EXTENSIONS, i) };
                    if !p.is_null() {
                        // SAFETY: Non-null `glGetStringi` returns a static NUL-terminated string.
                        match unsafe { CStr::from_ptr(p) }.to_str().ok() {
                            Some("GL_EXT_semaphore") => has_sem = true,
                            Some("GL_EXT_semaphore_fd") => has_sem_fd = true,
                            _ => {}
                        }
                        if has_sem && has_sem_fd {
                            return true;
                        }
                    }
                }
                return false;
            }
        }
        if let Some(get_string) = self.get_string {
            // SAFETY: Caller guarantees a GL context is current.
            let p = unsafe { get_string(GL_EXTENSIONS) };
            if !p.is_null()
                && let Ok(s) =
                    // SAFETY: Non-null `glGetString` returns a static NUL-terminated string.
                    unsafe { CStr::from_ptr(p) }.to_str()
            {
                return has_gl_semaphore_fd_exts(s);
            }
        }
        false
    }
}

#[derive(Clone, Copy)]
pub(super) struct EglFuncs {
    pub(super) get_current_context: PfnEglGetCurrentContext,
    pub(super) query_surface: PfnEglQuerySurface,
    pub(super) query_string: PfnEglQueryString,
    pub(super) create_image: Option<PfnEglCreateImageKHR>,
    pub(super) destroy_image: Option<PfnEglDestroyImageKHR>,
    pub(super) export_query: Option<PfnEglExportDMABUFImageQueryMESA>,
    pub(super) export_image: Option<PfnEglExportDMABUFImageMESA>,
    pub(super) create_sync: Option<PfnEglCreateSyncKHR>,
    pub(super) destroy_sync: Option<PfnEglDestroySyncKHR>,
    pub(super) dup_native_fence_fd: Option<PfnEglDupNativeFenceFDANDROID>,
}

unsafe fn load_sym_from_libs(name: &CStr, libs: &[&CStr]) -> *mut c_void {
    // SAFETY: Caller supplies valid NUL-terminated symbol and library names.
    unsafe {
        let p = libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr());
        if !p.is_null() {
            return p;
        }
        for lib in libs {
            let h = libc::dlopen(lib.as_ptr(), libc::RTLD_LAZY | libc::RTLD_NOLOAD);
            if !h.is_null() {
                let s = libc::dlsym(h, name.as_ptr());
                libc::dlclose(h);
                if !s.is_null() {
                    return s;
                }
            }
        }
        ptr::null_mut()
    }
}

pub(super) fn egl_funcs() -> Option<&'static EglFuncs> {
    static FN: OnceLock<EglFuncs> = OnceLock::new();
    if let Some(f) = FN.get() {
        return Some(f);
    }
    // SAFETY: Symbol lookups use static NUL-terminated EGL names and transmute to matching EGL ABI function pointer types.
    let resolved = unsafe {
        let load_sym = |name: &CStr| load_sym_from_libs(name, EGL_LIBS);
        let get_proc = next_egl_get_proc()?;
        let load_ext = |name: &CStr| -> *mut c_void { get_proc(name.as_ptr()) };
        macro_rules! req_core {
            ($name:literal, $ty:ty) => {{
                let p = load_sym($name);
                if p.is_null() {
                    return None;
                }
                std::mem::transmute::<*mut c_void, $ty>(p)
            }};
        }
        macro_rules! opt_ext {
            ($name:literal, $ty:ty) => {{
                let p = load_ext($name);
                (!p.is_null()).then(|| std::mem::transmute::<*mut c_void, $ty>(p))
            }};
        }
        EglFuncs {
            get_current_context: req_core!(c"eglGetCurrentContext", PfnEglGetCurrentContext),
            query_surface: req_core!(c"eglQuerySurface", PfnEglQuerySurface),
            query_string: req_core!(c"eglQueryString", PfnEglQueryString),
            create_image: opt_ext!(c"eglCreateImageKHR", PfnEglCreateImageKHR),
            destroy_image: opt_ext!(c"eglDestroyImageKHR", PfnEglDestroyImageKHR),
            export_query: opt_ext!(
                c"eglExportDMABUFImageQueryMESA",
                PfnEglExportDMABUFImageQueryMESA
            ),
            export_image: opt_ext!(c"eglExportDMABUFImageMESA", PfnEglExportDMABUFImageMESA),
            create_sync: opt_ext!(c"eglCreateSyncKHR", PfnEglCreateSyncKHR),
            destroy_sync: opt_ext!(c"eglDestroySyncKHR", PfnEglDestroySyncKHR),
            dup_native_fence_fd: opt_ext!(
                c"eglDupNativeFenceFDANDROID",
                PfnEglDupNativeFenceFDANDROID
            ),
        }
    };
    Some(FN.get_or_init(|| resolved))
}

#[derive(Clone, Copy)]
pub(super) struct GlxFuncs {
    pub(super) get_current_context: PfnGlxGetCurrentContext,
    pub(super) query_drawable: Option<PfnGlxQueryDrawable>,
    pub(super) x_get_geometry: Option<PfnXGetGeometry>,
}

pub(super) fn glx_funcs() -> Option<&'static GlxFuncs> {
    static FN: OnceLock<GlxFuncs> = OnceLock::new();
    if let Some(f) = FN.get() {
        return Some(f);
    }
    // SAFETY: Symbol lookups use static NUL-terminated GLX/X11 names and transmute to matching ABI function pointer types.
    let resolved = unsafe {
        let cur_p = load_sym_from_libs(c"glXGetCurrentContext", GLX_LIBS);
        if cur_p.is_null() {
            return None;
        }
        let qd_p = load_sym_from_libs(c"glXQueryDrawable", GLX_LIBS);
        let xg_p = load_sym_from_libs(c"XGetGeometry", &[c"libX11.so.6"]);
        GlxFuncs {
            get_current_context: std::mem::transmute::<*mut c_void, PfnGlxGetCurrentContext>(cur_p),
            query_drawable: (!qd_p.is_null())
                .then(|| std::mem::transmute::<*mut c_void, PfnGlxQueryDrawable>(qd_p)),
            x_get_geometry: (!xg_p.is_null())
                .then(|| std::mem::transmute::<*mut c_void, PfnXGetGeometry>(xg_p)),
        }
    };
    Some(FN.get_or_init(|| resolved))
}
