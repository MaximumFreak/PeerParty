//! OpenGL, EGL, and GLX constants and C function pointer typedefs.

use std::ffi::{c_char, c_int, c_uint, c_void};

// --- OpenGL / EGL / GLX constants ----------------------------------------------------

pub(super) const GL_TEXTURE_2D: u32 = 0x0DE1;
pub(super) const GL_RGBA8: i32 = 0x8058;
pub(super) const GL_RGBA: u32 = 0x1908;
pub(super) const GL_UNSIGNED_BYTE: u32 = 0x1401;
pub(super) const GL_TEXTURE_MAG_FILTER: u32 = 0x2800;
pub(super) const GL_TEXTURE_MIN_FILTER: u32 = 0x2801;
pub(super) const GL_TEXTURE_WRAP_S: u32 = 0x2802;
pub(super) const GL_TEXTURE_WRAP_T: u32 = 0x2803;
pub(super) const GL_NEAREST: i32 = 0x2600;
pub(super) const GL_LINEAR: i32 = 0x2601;
pub(super) const GL_CLAMP_TO_EDGE: i32 = 0x812F;
pub(super) const GL_READ_FRAMEBUFFER: u32 = 0x8CA8;
pub(super) const GL_DRAW_FRAMEBUFFER: u32 = 0x8CA9;
pub(super) const GL_DRAW_FRAMEBUFFER_BINDING: u32 = 0x8CA6;
pub(super) const GL_READ_FRAMEBUFFER_BINDING: u32 = 0x8CAA;
pub(super) const GL_TEXTURE_BINDING_2D: u32 = 0x8069;
pub(super) const GL_PIXEL_UNPACK_BUFFER: u32 = 0x88EC;
pub(super) const GL_PIXEL_UNPACK_BUFFER_BINDING: u32 = 0x88EF;
pub(super) const GL_READ_BUFFER: u32 = 0x0C02;
pub(super) const GL_DOUBLEBUFFER: u32 = 0x0C32;
pub(super) const GL_FRONT_LEFT: u32 = 0x0400;
pub(super) const GL_BACK_LEFT: u32 = 0x0402;
pub(super) const GL_FRONT: u32 = 0x0404;
pub(super) const GL_BACK: u32 = 0x0405;
pub(super) const GL_COLOR_ATTACHMENT0: u32 = 0x8CE0;
pub(super) const GL_FRAMEBUFFER_ATTACHMENT_COLOR_ENCODING: u32 = 0x8210;
pub(super) const GL_FRAMEBUFFER_COMPLETE: u32 = 0x8CD5;
pub(super) const GL_COLOR_BUFFER_BIT: u32 = 0x4000;
pub(super) const GL_SCISSOR_TEST: u32 = 0x0C11;
pub(super) const GL_FRAMEBUFFER_SRGB: u32 = 0x8DB9;
pub(super) const GL_VIEWPORT: u32 = 0x0BA2;
pub(super) const GL_VERSION: u32 = 0x1F02;
pub(super) const GL_EXTENSIONS: u32 = 0x1F03;
pub(super) const GL_NUM_EXTENSIONS: u32 = 0x821D;
pub(super) const GL_SYNC_GPU_COMMANDS_COMPLETE: u32 = 0x9117;
pub(super) const GL_ALREADY_SIGNALED: u32 = 0x911A;
pub(super) const GL_CONDITION_SATISFIED: u32 = 0x911C;
pub(super) const GL_TEXTURE_TILING_EXT: u32 = 0x9580;
pub(super) const GL_DEDICATED_MEMORY_OBJECT_EXT: u32 = 0x9581;
pub(super) const GL_OPTIMAL_TILING_EXT: i32 = 0x9584;
pub(super) const GL_LINEAR_TILING_EXT: i32 = 0x9585;
pub(super) const GL_HANDLE_TYPE_OPAQUE_FD_EXT: u32 = 0x9586;
pub(super) const GL_LAYOUT_GENERAL_EXT: u32 = 0x958D;
pub(super) const GL_NUM_DEVICE_UUIDS_EXT: u32 = 0x9596;
pub(super) const GL_DEVICE_UUID_EXT: u32 = 0x9597;

pub(super) const EGL_TRUE: u32 = 1;
pub(super) const EGL_NONE: i32 = 0x3038;
pub(super) const EGL_EXTENSIONS: i32 = 0x3055;
pub(super) const EGL_HEIGHT: i32 = 0x3056;
pub(super) const EGL_WIDTH: i32 = 0x3057;
pub(super) const EGL_GL_TEXTURE_2D_KHR: u32 = 0x30B1;
pub(super) const EGL_IMAGE_PRESERVED_KHR: i32 = 0x30D2;
pub(super) const EGL_SYNC_NATIVE_FENCE_ANDROID: u32 = 0x3144;
pub(super) const EGL_NO_NATIVE_FENCE_FD_ANDROID: c_int = -1;

pub(super) const GLX_WIDTH: i32 = 0x801D;
pub(super) const GLX_HEIGHT: i32 = 0x801E;

// --- Function pointer types ----------------------------------------------------------

pub(super) type PfnGlxSwapBuffers = unsafe extern "C" fn(*mut c_void, usize);
pub(super) type PfnGlxDestroyContext = unsafe extern "C" fn(*mut c_void, *mut c_void);
pub(super) type PfnGlxGetProcAddress = unsafe extern "C" fn(*const c_char) -> *mut c_void;
pub(super) type PfnGlxGetCurrentContext = unsafe extern "C" fn() -> *mut c_void;
pub(super) type PfnGlxQueryDrawable = unsafe extern "C" fn(*mut c_void, usize, c_int, *mut c_uint);
pub(super) type PfnXGetGeometry = unsafe extern "C" fn(
    *mut c_void,
    usize,
    *mut usize,
    *mut c_int,
    *mut c_int,
    *mut c_uint,
    *mut c_uint,
    *mut c_uint,
    *mut c_uint,
) -> c_int;

pub(super) type PfnEglSwapBuffers = unsafe extern "C" fn(*mut c_void, *mut c_void) -> u32;
pub(super) type PfnEglDestroyContext = unsafe extern "C" fn(*mut c_void, *mut c_void) -> u32;
pub(super) type PfnEglGetProcAddress = unsafe extern "C" fn(*const c_char) -> *mut c_void;
pub(super) type PfnEglGetCurrentContext = unsafe extern "C" fn() -> *mut c_void;
pub(super) type PfnEglQuerySurface =
    unsafe extern "C" fn(*mut c_void, *mut c_void, c_int, *mut c_int) -> u32;
pub(super) type PfnEglQueryString = unsafe extern "C" fn(*mut c_void, c_int) -> *const c_char;
pub(super) type PfnEglCreateImageKHR =
    unsafe extern "C" fn(*mut c_void, *mut c_void, u32, *mut c_void, *const c_int) -> *mut c_void;
pub(super) type PfnEglDestroyImageKHR = unsafe extern "C" fn(*mut c_void, *mut c_void) -> u32;
pub(super) type PfnEglExportDMABUFImageQueryMESA =
    unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_int, *mut c_int, *mut u64) -> u32;
pub(super) type PfnEglExportDMABUFImageMESA =
    unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_int, *mut c_int, *mut c_int) -> u32;
pub(super) type PfnEglCreateSyncKHR =
    unsafe extern "C" fn(*mut c_void, u32, *const c_int) -> *mut c_void;
pub(super) type PfnEglDestroySyncKHR = unsafe extern "C" fn(*mut c_void, *mut c_void) -> u32;
pub(super) type PfnEglDupNativeFenceFDANDROID =
    unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int;

pub(super) type PfnGlGenTextures = unsafe extern "C" fn(i32, *mut u32);
pub(super) type PfnGlDeleteTextures = unsafe extern "C" fn(i32, *const u32);
pub(super) type PfnGlBindTexture = unsafe extern "C" fn(u32, u32);
pub(super) type PfnGlBindBuffer = unsafe extern "C" fn(u32, u32);
pub(super) type PfnGlTexParameteri = unsafe extern "C" fn(u32, u32, i32);
pub(super) type PfnGlTexImage2D =
    unsafe extern "C" fn(u32, i32, i32, i32, i32, i32, u32, u32, *const c_void);
pub(super) type PfnGlGenFramebuffers = unsafe extern "C" fn(i32, *mut u32);
pub(super) type PfnGlDeleteFramebuffers = unsafe extern "C" fn(i32, *const u32);
pub(super) type PfnGlBindFramebuffer = unsafe extern "C" fn(u32, u32);
pub(super) type PfnGlFramebufferTexture2D = unsafe extern "C" fn(u32, u32, u32, u32, i32);
pub(super) type PfnGlCheckFramebufferStatus = unsafe extern "C" fn(u32) -> u32;
pub(super) type PfnGlBlitFramebuffer =
    unsafe extern "C" fn(i32, i32, i32, i32, i32, i32, i32, i32, u32, u32);
pub(super) type PfnGlBlitNamedFramebuffer =
    unsafe extern "C" fn(u32, u32, i32, i32, i32, i32, i32, i32, i32, i32, u32, u32);
pub(super) type PfnGlReadBuffer = unsafe extern "C" fn(u32);
pub(super) type PfnGlGetIntegerv = unsafe extern "C" fn(u32, *mut i32);
pub(super) type PfnGlGetFramebufferAttachmentParameteriv =
    unsafe extern "C" fn(u32, u32, u32, *mut i32);
pub(super) type PfnGlIsEnabled = unsafe extern "C" fn(u32) -> u8;
pub(super) type PfnGlEnable = unsafe extern "C" fn(u32);
pub(super) type PfnGlDisable = unsafe extern "C" fn(u32);
pub(super) type PfnGlFlush = unsafe extern "C" fn();
pub(super) type PfnGlGetError = unsafe extern "C" fn() -> u32;
pub(super) type PfnGlGetString = unsafe extern "C" fn(u32) -> *const c_char;
pub(super) type PfnGlGetStringi = unsafe extern "C" fn(u32, u32) -> *const c_char;
pub(super) type PfnGlFenceSync = unsafe extern "C" fn(u32, u32) -> *mut c_void;
pub(super) type PfnGlClientWaitSync = unsafe extern "C" fn(*mut c_void, u32, u64) -> u32;
pub(super) type PfnGlDeleteSync = unsafe extern "C" fn(*mut c_void);
pub(super) type PfnGlGetUnsignedByteiVExt = unsafe extern "C" fn(u32, u32, *mut u8);
pub(super) type PfnGlCreateMemoryObjectsExt = unsafe extern "C" fn(i32, *mut u32);
pub(super) type PfnGlDeleteMemoryObjectsExt = unsafe extern "C" fn(i32, *const u32);
pub(super) type PfnGlMemoryObjectParameterivExt = unsafe extern "C" fn(u32, u32, *const i32);
pub(super) type PfnGlImportMemoryFdExt = unsafe extern "C" fn(u32, u64, u32, c_int);
pub(super) type PfnGlTexStorageMem2DExt = unsafe extern "C" fn(u32, i32, u32, i32, i32, u32, u64);
pub(super) type PfnGlGenSemaphoresExt = unsafe extern "C" fn(i32, *mut u32);
pub(super) type PfnGlDeleteSemaphoresExt = unsafe extern "C" fn(i32, *const u32);
pub(super) type PfnGlImportSemaphoreFdExt = unsafe extern "C" fn(u32, u32, c_int);
pub(super) type PfnGlSignalSemaphoreExt =
    unsafe extern "C" fn(u32, u32, *const u32, u32, *const u32, *const u32);
