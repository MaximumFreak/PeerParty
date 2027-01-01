//! OpenGL / WGL_NV_DX_interop2 function loading, RAII state guards, and texture registration.

use std::ffi::CStr;

use peerparty_base::com::ComPtr;
use peerparty_base::com::d3d11::{
    ID3D11Device, ID3D11Texture2D, Texture2dDesc as BaseTexture2dDesc,
};
use peerparty_protocol::frame_ring::SLOTS;

use super::super::super::capture::D3d11Ring;
use crate::log;

pub(super) const TEXTURE_2D: u32 = 0x0DE1;
const TEXTURE_BINDING_2D: u32 = 0x8069;
pub(super) const READ_FRAMEBUFFER: u32 = 0x8CA8;
pub(super) const DRAW_FRAMEBUFFER: u32 = 0x8CA9;
pub(super) const DRAW_FRAMEBUFFER_BINDING: u32 = 0x8CA6;
const READ_FRAMEBUFFER_BINDING: u32 = 0x8CAA;
pub(super) const FRAMEBUFFER_COMPLETE: u32 = 0x8CD5;
pub(super) const COLOR_ATTACHMENT0: u32 = 0x8CE0;
const READ_BUFFER: u32 = 0x0C02;
pub(super) const BACK: u32 = 0x0405;
pub(super) const COLOR_BUFFER_BIT: u32 = 0x4000;
pub(super) const NEAREST: u32 = 0x2600;
const SCISSOR_TEST: u32 = 0x0C11;
const FRAMEBUFFER_SRGB: u32 = 0x8DB9;
const WGL_ACCESS_WRITE_DISCARD_NV: u32 = 0x0002;
pub(super) const DEVICE_LUID_EXT: u32 = 0x9599;
const FRAMEBUFFER: u32 = 0x8D40;
const SAMPLE_BUFFERS: u32 = 0x80A8;
const RED_BITS: u32 = 0x0D52;
const ALPHA_BITS: u32 = 0x0D55;
const BACK_LEFT: u32 = 0x0402;
const COLOR_ENCODING: u32 = 0x8210;
const SRGB: i32 = 0x8C40;

#[derive(Clone, Copy)]
pub(super) struct Fns {
    pub(super) open_device: unsafe extern "system" fn(usize) -> usize,
    pub(super) close_device: unsafe extern "system" fn(usize) -> i32,
    pub(super) register: unsafe extern "system" fn(usize, usize, u32, u32, u32) -> usize,
    pub(super) unregister: unsafe extern "system" fn(usize, usize) -> i32,
    pub(super) lock: unsafe extern "system" fn(usize, i32, *const usize) -> i32,
    pub(super) unlock: unsafe extern "system" fn(usize, i32, *const usize) -> i32,
    pub(super) gen_framebuffers: unsafe extern "system" fn(i32, *mut u32),
    pub(super) bind_framebuffer: unsafe extern "system" fn(u32, u32),
    pub(super) framebuffer_texture: unsafe extern "system" fn(u32, u32, u32, u32, i32),
    pub(super) check_framebuffer_status: unsafe extern "system" fn(u32) -> u32,
    pub(super) blit: unsafe extern "system" fn(i32, i32, i32, i32, i32, i32, i32, i32, u32, u32),
    pub(super) delete_framebuffers: unsafe extern "system" fn(i32, *const u32),
    pub(super) gen_textures: unsafe extern "system" fn(i32, *mut u32),
    pub(super) delete_textures: unsafe extern "system" fn(i32, *const u32),
    pub(super) bind_texture: unsafe extern "system" fn(u32, u32),
    pub(super) tex_parameteri: unsafe extern "system" fn(u32, u32, i32),
    pub(super) tex_image:
        unsafe extern "system" fn(u32, i32, i32, i32, i32, i32, u32, u32, *const u8),
    pub(super) read_buffer: unsafe extern "system" fn(u32),
    pub(super) get_integer: unsafe extern "system" fn(u32, *mut i32),
    pub(super) is_enabled: unsafe extern "system" fn(u32) -> u8,
    pub(super) enable: unsafe extern "system" fn(u32),
    pub(super) disable: unsafe extern "system" fn(u32),
    pub(super) get_error: unsafe extern "system" fn() -> u32,
    pub(super) attachment: Option<unsafe extern "system" fn(u32, u32, u32, *mut i32)>,
    pub(super) luid: Option<unsafe extern "system" fn(u32, *mut u8)>,
}

pub(super) fn fns() -> Option<Fns> {
    let m = super::super::com::module("opengl32.dll");
    type GetProc = unsafe extern "system" fn(*const u8) -> usize;
    // SAFETY: `wglGetProcAddress` has signature `extern "system" fn(*const c_char) -> PROC`.
    let get: GetProc = unsafe {
        std::mem::transmute::<usize, GetProc>(super::super::com::proc(m, c"wglGetProcAddress")?)
    };
    let ext = |n: &CStr| {
        // SAFETY: `n` is a valid NUL-terminated C string passed to `wglGetProcAddress`.
        let p = unsafe { get(n.as_ptr().cast()) };
        // wglGetProcAddress answers 1, 2, 3 or -1 for some it doesn't have.
        (p > 3 && p != usize::MAX).then_some(p)
    };
    macro_rules! e {
        ($n:literal, $ty:ty) => {
            // SAFETY: `ext` verified a valid non-sentinel WGL/GL extension entry point
            // matching the corresponding field signature in `Fns`.
            unsafe { std::mem::transmute::<usize, $ty>(ext($n)?) }
        };
    }
    macro_rules! x {
        ($n:literal, $ty:ty) => {
            // SAFETY: `com::proc` resolved the named OpenGL core export from `opengl32.dll`
            // matching the corresponding field signature in `Fns`.
            unsafe { std::mem::transmute::<usize, $ty>(super::super::com::proc(m, $n)?) }
        };
    }
    Some(Fns {
        open_device: e!(
            c"wglDXOpenDeviceNV",
            unsafe extern "system" fn(usize) -> usize
        ),
        close_device: e!(
            c"wglDXCloseDeviceNV",
            unsafe extern "system" fn(usize) -> i32
        ),
        register: e!(
            c"wglDXRegisterObjectNV",
            unsafe extern "system" fn(usize, usize, u32, u32, u32) -> usize
        ),
        unregister: e!(
            c"wglDXUnregisterObjectNV",
            unsafe extern "system" fn(usize, usize) -> i32
        ),
        lock: e!(
            c"wglDXLockObjectsNV",
            unsafe extern "system" fn(usize, i32, *const usize) -> i32
        ),
        unlock: e!(
            c"wglDXUnlockObjectsNV",
            unsafe extern "system" fn(usize, i32, *const usize) -> i32
        ),
        gen_framebuffers: e!(
            c"glGenFramebuffers",
            unsafe extern "system" fn(i32, *mut u32)
        ),
        bind_framebuffer: e!(c"glBindFramebuffer", unsafe extern "system" fn(u32, u32)),
        framebuffer_texture: e!(
            c"glFramebufferTexture2D",
            unsafe extern "system" fn(u32, u32, u32, u32, i32)
        ),
        check_framebuffer_status: e!(
            c"glCheckFramebufferStatus",
            unsafe extern "system" fn(u32) -> u32
        ),
        blit: e!(
            c"glBlitFramebuffer",
            unsafe extern "system" fn(i32, i32, i32, i32, i32, i32, i32, i32, u32, u32)
        ),
        delete_framebuffers: e!(
            c"glDeleteFramebuffers",
            unsafe extern "system" fn(i32, *const u32)
        ),
        gen_textures: x!(c"glGenTextures", unsafe extern "system" fn(i32, *mut u32)),
        delete_textures: x!(
            c"glDeleteTextures",
            unsafe extern "system" fn(i32, *const u32)
        ),
        bind_texture: x!(c"glBindTexture", unsafe extern "system" fn(u32, u32)),
        tex_parameteri: x!(c"glTexParameteri", unsafe extern "system" fn(u32, u32, i32)),
        tex_image: x!(
            c"glTexImage2D",
            unsafe extern "system" fn(u32, i32, i32, i32, i32, i32, u32, u32, *const u8)
        ),
        read_buffer: x!(c"glReadBuffer", unsafe extern "system" fn(u32)),
        get_integer: x!(c"glGetIntegerv", unsafe extern "system" fn(u32, *mut i32)),
        is_enabled: x!(c"glIsEnabled", unsafe extern "system" fn(u32) -> u8),
        enable: x!(c"glEnable", unsafe extern "system" fn(u32)),
        disable: x!(c"glDisable", unsafe extern "system" fn(u32)),
        get_error: x!(c"glGetError", unsafe extern "system" fn() -> u32),
        attachment: ext(c"glGetFramebufferAttachmentParameteriv").map(|p| {
            // SAFETY: `ext` returned a valid `glGetFramebufferAttachmentParameteriv` pointer.
            unsafe {
                std::mem::transmute::<usize, unsafe extern "system" fn(u32, u32, u32, *mut i32)>(p)
            }
        }),
        luid: ext(c"glGetUnsignedBytevEXT").map(|p| {
            // SAFETY: `ext` returned a valid `glGetUnsignedBytevEXT` pointer.
            unsafe { std::mem::transmute::<usize, unsafe extern "system" fn(u32, *mut u8)>(p) }
        }),
    })
}

/// Minimal RAII state guard for running `glBlitFramebuffer` directly in the game's
/// current OpenGL context without leaking framebuffer bindings, read buffer, scissor, or
/// sRGB write state.
pub(super) struct BlitStateGuard<'a> {
    f: &'a Fns,
    prev_read_fbo: i32,
    prev_draw_fbo: i32,
    prev_read_buf: i32,
    changed_read_buf: bool,
    read_fbo_changed: bool,
    prev_scissor: bool,
    prev_srgb: bool,
}

impl<'a> BlitStateGuard<'a> {
    /// # Safety
    ///
    /// An OpenGL context compatible with `f` must be current on the calling thread.
    pub(super) unsafe fn enter(f: &'a Fns) -> Self {
        let mut prev_read_fbo = 0i32;
        let mut prev_draw_fbo = 0i32;
        let mut prev_read_buf = -1i32;
        // SAFETY: Caller guarantees a compatible OpenGL context is current on this thread.
        unsafe {
            (f.get_integer)(READ_FRAMEBUFFER_BINDING, &mut prev_read_fbo);
            (f.get_integer)(DRAW_FRAMEBUFFER_BINDING, &mut prev_draw_fbo);
        }
        // SAFETY: Caller guarantees a compatible OpenGL context is current on this thread.
        let prev_scissor = unsafe { (f.is_enabled)(SCISSOR_TEST) } != 0;
        // SAFETY: Caller guarantees a compatible OpenGL context is current on this thread.
        let prev_srgb = unsafe { (f.is_enabled)(FRAMEBUFFER_SRGB) } != 0;
        let read_fbo_changed = prev_read_fbo != 0;
        // SAFETY: Caller guarantees a compatible OpenGL context is current on this thread.
        unsafe {
            if read_fbo_changed {
                (f.bind_framebuffer)(READ_FRAMEBUFFER, 0);
            }
            (f.get_integer)(READ_BUFFER, &mut prev_read_buf);
            if prev_scissor {
                (f.disable)(SCISSOR_TEST);
            }
            if prev_srgb {
                (f.disable)(FRAMEBUFFER_SRGB);
            }
        }
        Self {
            f,
            prev_read_fbo,
            prev_draw_fbo,
            prev_read_buf,
            changed_read_buf: false,
            read_fbo_changed,
            prev_scissor,
            prev_srgb,
        }
    }

    pub(super) fn mark_read_fbo_changed(&mut self) {
        self.read_fbo_changed = true;
    }

    /// # Safety
    ///
    /// The OpenGL context that entered this guard must still be current on this thread.
    pub(super) unsafe fn set_read_buffer(&mut self, buf: u32) {
        if self.prev_read_buf != buf as i32 {
            // SAFETY: Caller guarantees the owning OpenGL context is still current.
            unsafe { (self.f.read_buffer)(buf) };
            self.changed_read_buf = true;
        }
    }
}

impl Drop for BlitStateGuard<'_> {
    fn drop(&mut self) {
        // SAFETY: Restores the OpenGL state saved in `enter` on the same active context.
        unsafe {
            if self.prev_srgb {
                (self.f.enable)(FRAMEBUFFER_SRGB);
            }
            if self.prev_scissor {
                (self.f.enable)(SCISSOR_TEST);
            }
            if self.changed_read_buf && self.prev_read_buf >= 0 {
                if self.read_fbo_changed {
                    (self.f.bind_framebuffer)(READ_FRAMEBUFFER, 0);
                }
                (self.f.read_buffer)(self.prev_read_buf as u32);
                if self.prev_read_fbo != 0 {
                    (self.f.bind_framebuffer)(READ_FRAMEBUFFER, self.prev_read_fbo.max(0) as u32);
                }
            } else if self.read_fbo_changed {
                (self.f.bind_framebuffer)(READ_FRAMEBUFFER, self.prev_read_fbo.max(0) as u32);
            }
            (self.f.bind_framebuffer)(DRAW_FRAMEBUFFER, self.prev_draw_fbo.max(0) as u32);
        }
    }
}

/// Saves and restores texture and framebuffer bindings during one-time `GlCapture::ensure`
/// setup so the game's active OpenGL context state is left intact.
pub(super) struct EnsureStateGuard {
    bind_texture: unsafe extern "system" fn(u32, u32),
    bind_framebuffer: unsafe extern "system" fn(u32, u32),
    prev_tex: i32,
    prev_read_fbo: i32,
    prev_draw_fbo: i32,
}

impl EnsureStateGuard {
    /// # Safety
    ///
    /// An OpenGL context compatible with `f` must be current on the calling thread.
    pub(super) unsafe fn enter(f: &Fns) -> Self {
        let mut prev_tex = 0i32;
        let mut prev_read_fbo = 0i32;
        let mut prev_draw_fbo = 0i32;
        // SAFETY: Caller guarantees a compatible OpenGL context is current on this thread.
        unsafe {
            (f.get_integer)(TEXTURE_BINDING_2D, &mut prev_tex);
            (f.get_integer)(READ_FRAMEBUFFER_BINDING, &mut prev_read_fbo);
            (f.get_integer)(DRAW_FRAMEBUFFER_BINDING, &mut prev_draw_fbo);
        }
        Self {
            bind_texture: f.bind_texture,
            bind_framebuffer: f.bind_framebuffer,
            prev_tex,
            prev_read_fbo,
            prev_draw_fbo,
        }
    }
}

impl Drop for EnsureStateGuard {
    fn drop(&mut self) {
        // SAFETY: Restores the texture and framebuffer bindings saved in `enter`.
        unsafe {
            (self.bind_texture)(TEXTURE_2D, self.prev_tex.max(0) as u32);
            (self.bind_framebuffer)(READ_FRAMEBUFFER, self.prev_read_fbo.max(0) as u32);
            (self.bind_framebuffer)(DRAW_FRAMEBUFFER, self.prev_draw_fbo.max(0) as u32);
        }
    }
}

/// The default framebuffer's colour format, for a texture a resolving blit into keeps
/// it as it is (`GL_RGBA8`, `GL_SRGB8_ALPHA8`, `GL_RGB10_A2`, `GL_RGBA16F`, or the
/// alpha-less ones). None when it isn't multisampled. Our context is current.
pub(super) fn multisampled_format(f: &Fns) -> Option<i32> {
    let get = |what| {
        let mut v = 0i32;
        // SAFETY: The OpenGL context is current and `v` is a valid out-pointer.
        unsafe { (f.get_integer)(what, &mut v) };
        v
    };
    // SAFETY: Binds the default framebuffer on the current OpenGL context.
    unsafe { (f.bind_framebuffer)(FRAMEBUFFER, 0) };
    if get(SAMPLE_BUFFERS) <= 0 {
        return None;
    }
    let (red, alpha) = (get(RED_BITS), get(ALPHA_BITS));
    let mut encoding = 0i32;
    if let Some(a) = f.attachment {
        // SAFETY: The OpenGL context is current and `encoding` is a valid out-pointer.
        unsafe { a(FRAMEBUFFER, BACK_LEFT, COLOR_ENCODING, &mut encoding) };
    }
    Some(match (red, alpha > 0, encoding == SRGB) {
        (16, _, _) => 0x881A,        // RGBA16F
        (10, _, _) => 0x8059,        // RGB10_A2
        (_, true, true) => 0x8C43,   // SRGB8_ALPHA8
        (_, false, true) => 0x8C41,  // SRGB8
        (_, true, false) => 0x8058,  // RGBA8
        (_, false, false) => 0x8051, // RGB8
    })
}

/// Attempts to register `ring.textures[0..SLOTS]` directly with `WGL_NV_DX_interop2`
/// and verifies with a probe lock/unlock that the driver supports locking NT-shared
/// textures directly. Returns `None` (with all partial registrations cleaned up) if
/// the driver rejects NT-shared textures so `ensure` can fall back to `create_staging`.
pub(super) fn try_register_direct(
    f: &Fns,
    interop: usize,
    ring: &D3d11Ring,
) -> Option<[(u32, usize); SLOTS]> {
    let mut slots = [(0u32, 0usize); SLOTS];
    for (idx, entry) in slots.iter_mut().enumerate() {
        let mut name = 0u32;
        // SAFETY: The OpenGL context is current and `name` is a valid out-pointer.
        unsafe { (f.gen_textures)(1, &mut name) };
        let tex = ring.textures.get(idx)?;
        // SAFETY: `interop` and `tex` are valid live handles.
        let obj = unsafe {
            (f.register)(
                interop,
                tex.as_raw(),
                name,
                TEXTURE_2D,
                WGL_ACCESS_WRITE_DISCARD_NV,
            )
        };
        if obj == 0 {
            // SAFETY: Cleans up the failed texture name and any earlier registered slots.
            unsafe { (f.delete_textures)(1, &name) };
            for &(n, o) in slots.iter().take(idx) {
                // SAFETY: `n` and `o` were created/registered earlier in this loop.
                unsafe {
                    (f.unregister)(interop, o);
                    (f.delete_textures)(1, &n);
                }
            }
            return None;
        }
        *entry = (name, obj);
    }
    // Probe-lock slot 0 once so drivers that accept registration on NT-shared textures
    // but reject locking them fall back cleanly before the ring is published.
    // SAFETY: `slots[0].1` is a valid registered interop object on `interop`.
    if unsafe { (f.lock)(interop, 1, &slots[0].1) } == 0 {
        for &(name, obj) in &slots {
            // SAFETY: Unregisters and deletes every slot registered above.
            unsafe {
                (f.unregister)(interop, obj);
                (f.delete_textures)(1, &name);
            }
        }
        return None;
    }
    // SAFETY: Unlocks the probe lock acquired directly above.
    unsafe { (f.unlock)(interop, 1, &slots[0].1) };
    Some(slots)
}

/// Creates double-buffered non-shared D3D11 textures registered with `WGL_NV_DX_interop2`
/// as a fallback when the driver refuses direct interop on NT-shared ring textures.
pub(super) fn create_staging(
    f: &Fns,
    device: &ComPtr<ID3D11Device>,
    interop: usize,
    w: u32,
    h: u32,
) -> Option<[(ComPtr<ID3D11Texture2D>, u32, usize); 2]> {
    let desc = BaseTexture2dDesc {
        width: w,
        height: h,
        mip_levels: 1,
        array_size: 1,
        format: 87,
        sample_count: 1,
        sample_quality: 0,
        usage: 0,
        bind_flags: 0x08 | 0x20,
        cpu_access: 0,
        misc: 0,
    };
    let make_one = || -> Option<(ComPtr<ID3D11Texture2D>, u32, usize)> {
        let tex11 = device.create_texture_2d(&desc, None).ok()?;
        let mut name = 0u32;
        // SAFETY: The OpenGL context is current and `name` is a valid out-pointer.
        unsafe { (f.gen_textures)(1, &mut name) };
        // SAFETY: `interop` and `tex11` are valid live handles.
        let obj = unsafe {
            (f.register)(
                interop,
                tex11.as_raw(),
                name,
                TEXTURE_2D,
                WGL_ACCESS_WRITE_DISCARD_NV,
            )
        };
        if obj == 0 {
            // SAFETY: Deletes the unregistered GL texture name.
            unsafe { (f.delete_textures)(1, &name) };
            log!("video: OpenGL couldn't open a texture of the Direct3D 11 device");
            return None;
        }
        Some((tex11, name, obj))
    };
    let first = make_one()?;
    match make_one() {
        Some(second) => Some([first, second]),
        None => {
            // SAFETY: Cleans up the first staging texture registered above.
            unsafe {
                (f.unregister)(interop, first.2);
                (f.delete_textures)(1, &first.1);
            }
            None
        }
    }
}

/// Pre-attaches each slot's registered texture to its corresponding `fbo` once during
/// `ensure`, verifying `GL_FRAMEBUFFER_COMPLETE` while locked. Returns `false` (and
/// detaches all FBOs) if the driver rejects pre-attachment so `capture` falls back cleanly
/// to per-frame attach/detach.
pub(super) fn attach_slot_fbos(f: &Fns, interop: usize, pairs: &[(u32, u32, usize)]) -> bool {
    let mut ok = true;
    for &(fbo, tex, obj) in pairs {
        // SAFETY: `obj` is a valid registered interop handle on `interop`.
        if unsafe { (f.lock)(interop, 1, &obj) } == 0 {
            ok = false;
            break;
        }
        // SAFETY: `fbo` and `tex` are valid GL objects on the current context while `obj` is locked.
        let status = unsafe {
            (f.bind_framebuffer)(DRAW_FRAMEBUFFER, fbo);
            (f.framebuffer_texture)(DRAW_FRAMEBUFFER, COLOR_ATTACHMENT0, TEXTURE_2D, tex, 0);
            (f.check_framebuffer_status)(DRAW_FRAMEBUFFER)
        };
        // SAFETY: Unbinds the draw FBO and unlocks `obj` acquired above.
        unsafe {
            (f.bind_framebuffer)(DRAW_FRAMEBUFFER, 0);
            (f.unlock)(interop, 1, &obj);
        }
        if status != FRAMEBUFFER_COMPLETE {
            ok = false;
            break;
        }
    }
    if !ok {
        for &(fbo, _, _) in pairs {
            // SAFETY: Detaches `tex` from each slot FBO before returning `false`.
            unsafe {
                (f.bind_framebuffer)(DRAW_FRAMEBUFFER, fbo);
                (f.framebuffer_texture)(DRAW_FRAMEBUFFER, COLOR_ATTACHMENT0, TEXTURE_2D, 0, 0);
            }
        }
    }
    ok
}
