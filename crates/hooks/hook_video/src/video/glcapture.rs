//! An OpenGL game's frames for the session's window (capture.rs). The shared textures are
//! made on a Direct3D 11 device of PeerParty's own (`D3d11Ring`) and registered in OpenGL
//! through `WGL_NV_DX_interop2` (NVIDIA, AMD and Intel drivers have it); at each
//! `SwapBuffers`, PeerParty's own context on the game's device context (gl.rs) blits the
//! back buffer directly into the free ring slot's texture, flipped to Direct3D's top-down
//! rows, and unlocks it before signalling the ring's content fence. If a driver rejects
//! `WGL_NV_DX_interop2` on an NT-shared ring texture, `GlCapture` falls back automatically
//! to double-buffered non-shared interop textures copied into the slot with `CopyResource`.
//! Locking the texture for OpenGL and unlocking it orders OpenGL's writes before the
//! Direct3D fence signal (or fallback copy).
//!
//! A multisampled back buffer can't be resolved by a blit that flips it, so it's resolved
//! first, unflipped, into a texture of its own format, and flipped from there.
//!
//! When the session asks for pixels, or the driver can't share textures, the back buffer
//! is read back instead (`GlReadback`).

use std::ffi::CStr;

use peerparty_base::com::ComPtr;
use peerparty_base::com::d3d11::{
    ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, Texture2dDesc as BaseTexture2dDesc,
};
use peerparty_protocol::frame_ring::SLOTS;

use super::super::capture::{D3d11Ring, private_device};
use crate::log;

#[path = "glcapture_readback.rs"]
mod glcapture_readback;
pub use glcapture_readback::GlReadback;

const TEXTURE_2D: u32 = 0x0DE1;
const TEXTURE_BINDING_2D: u32 = 0x8069;
const READ_FRAMEBUFFER: u32 = 0x8CA8;
const DRAW_FRAMEBUFFER: u32 = 0x8CA9;
const DRAW_FRAMEBUFFER_BINDING: u32 = 0x8CA6;
const READ_FRAMEBUFFER_BINDING: u32 = 0x8CAA;
const FRAMEBUFFER_COMPLETE: u32 = 0x8CD5;
const COLOR_ATTACHMENT0: u32 = 0x8CE0;
const READ_BUFFER: u32 = 0x0C02;
const BACK: u32 = 0x0405;
const COLOR_BUFFER_BIT: u32 = 0x4000;
const NEAREST: u32 = 0x2600;
const SCISSOR_TEST: u32 = 0x0C11;
const FRAMEBUFFER_SRGB: u32 = 0x8DB9;
const WGL_ACCESS_WRITE_DISCARD_NV: u32 = 0x0002;
const DEVICE_LUID_EXT: u32 = 0x9599;
const FRAMEBUFFER: u32 = 0x8D40;
const SAMPLE_BUFFERS: u32 = 0x80A8;
const RED_BITS: u32 = 0x0D52;
const ALPHA_BITS: u32 = 0x0D55;
const BACK_LEFT: u32 = 0x0402;
const COLOR_ENCODING: u32 = 0x8210;
const SRGB: i32 = 0x8C40;

#[derive(Clone, Copy)]
struct Fns {
    open_device: unsafe extern "system" fn(usize) -> usize,
    close_device: unsafe extern "system" fn(usize) -> i32,
    register: unsafe extern "system" fn(usize, usize, u32, u32, u32) -> usize,
    unregister: unsafe extern "system" fn(usize, usize) -> i32,
    lock: unsafe extern "system" fn(usize, i32, *const usize) -> i32,
    unlock: unsafe extern "system" fn(usize, i32, *const usize) -> i32,
    gen_framebuffers: unsafe extern "system" fn(i32, *mut u32),
    bind_framebuffer: unsafe extern "system" fn(u32, u32),
    framebuffer_texture: unsafe extern "system" fn(u32, u32, u32, u32, i32),
    check_framebuffer_status: unsafe extern "system" fn(u32) -> u32,
    blit: unsafe extern "system" fn(i32, i32, i32, i32, i32, i32, i32, i32, u32, u32),
    delete_framebuffers: unsafe extern "system" fn(i32, *const u32),
    gen_textures: unsafe extern "system" fn(i32, *mut u32),
    delete_textures: unsafe extern "system" fn(i32, *const u32),
    bind_texture: unsafe extern "system" fn(u32, u32),
    tex_parameteri: unsafe extern "system" fn(u32, u32, i32),
    tex_image: unsafe extern "system" fn(u32, i32, i32, i32, i32, i32, u32, u32, *const u8),
    read_buffer: unsafe extern "system" fn(u32),
    get_integer: unsafe extern "system" fn(u32, *mut i32),
    is_enabled: unsafe extern "system" fn(u32) -> u8,
    enable: unsafe extern "system" fn(u32),
    disable: unsafe extern "system" fn(u32),
    get_error: unsafe extern "system" fn() -> u32,
    attachment: Option<unsafe extern "system" fn(u32, u32, u32, *mut i32)>,
    luid: Option<unsafe extern "system" fn(u32, *mut u8)>,
}

fn fns() -> Option<Fns> {
    let m = super::com::module("opengl32.dll");
    type GetProc = unsafe extern "system" fn(*const u8) -> usize;
    // SAFETY: `wglGetProcAddress` has signature `extern "system" fn(*const c_char) -> PROC`.
    let get: GetProc = unsafe {
        std::mem::transmute::<usize, GetProc>(super::com::proc(m, c"wglGetProcAddress")?)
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
            unsafe { std::mem::transmute::<usize, $ty>(super::com::proc(m, $n)?) }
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
struct BlitStateGuard<'a> {
    f: &'a Fns,
    prev_read_fbo: i32,
    prev_draw_fbo: i32,
    prev_read_buf: i32,
    changed_read_buf: bool,
    prev_scissor: bool,
    prev_srgb: bool,
}

impl<'a> BlitStateGuard<'a> {
    /// # Safety
    ///
    /// An OpenGL context compatible with `f` must be current on the calling thread.
    unsafe fn enter(f: &'a Fns) -> Self {
        let mut prev_read_fbo = 0i32;
        let mut prev_draw_fbo = 0i32;
        let mut prev_read_buf = -1i32;
        // SAFETY: Caller guarantees a compatible OpenGL context is current on this thread.
        unsafe {
            (f.get_integer)(READ_FRAMEBUFFER_BINDING, &mut prev_read_fbo);
            (f.get_integer)(DRAW_FRAMEBUFFER_BINDING, &mut prev_draw_fbo);
            if prev_read_fbo == 0 {
                (f.get_integer)(READ_BUFFER, &mut prev_read_buf);
            }
        }
        // SAFETY: Caller guarantees a compatible OpenGL context is current on this thread.
        let prev_scissor = unsafe { (f.is_enabled)(SCISSOR_TEST) } != 0;
        // SAFETY: Caller guarantees a compatible OpenGL context is current on this thread.
        let prev_srgb = unsafe { (f.is_enabled)(FRAMEBUFFER_SRGB) } != 0;
        // SAFETY: Caller guarantees a compatible OpenGL context is current on this thread.
        unsafe {
            if prev_read_fbo != 0 {
                (f.bind_framebuffer)(READ_FRAMEBUFFER, 0);
                (f.get_integer)(READ_BUFFER, &mut prev_read_buf);
            }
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
            prev_scissor,
            prev_srgb,
        }
    }

    /// # Safety
    ///
    /// The OpenGL context that entered this guard must still be current on this thread.
    unsafe fn set_read_buffer(&mut self, buf: u32) {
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
                (self.f.bind_framebuffer)(READ_FRAMEBUFFER, 0);
                (self.f.read_buffer)(self.prev_read_buf as u32);
            }
            (self.f.bind_framebuffer)(READ_FRAMEBUFFER, self.prev_read_fbo.max(0) as u32);
            (self.f.bind_framebuffer)(DRAW_FRAMEBUFFER, self.prev_draw_fbo.max(0) as u32);
        }
    }
}

/// Saves and restores texture and framebuffer bindings during one-time `GlCapture::ensure`
/// setup so the game's active OpenGL context state is left intact.
struct EnsureStateGuard {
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
    unsafe fn enter(f: &Fns) -> Self {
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

/// How many frames a new multisampled resolve is checked for GL errors: it works from the
/// first or not at all, and each check (glGetError) waits for the GL pipeline.
const RESOLVE_CHECKS: u32 = 3;

/// Outcome of a single `GlCapture::capture` attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureOutcome {
    /// Blit succeeded and the frame was published into a shared D3D11 ring slot.
    Captured,
    /// Transiently skipped (zero-sized window, all ring slots busy, or lock failed);
    /// keep GPU capture active without falling back to CPU readback.
    Skipped,
    /// Permanent failure for this context/format (setup or multisample resolve failed);
    /// fall back to CPU readback.
    Failed,
}

/// How OpenGL writes frames into `D3d11Ring`:
/// - `Direct`: `D3d11Ring::textures[0..SLOTS]` registered directly with `WGL_NV_DX_interop2`
///   (zero intermediate D3D11 textures and no extra `CopyResource` pass).
/// - `Staging`: double-buffered non-shared D3D11 textures blitted by OpenGL and copied into
///   `D3d11Ring::textures[slot]` via `CopyResource` when the driver rejects interop on
///   NT-shared textures.
enum Target {
    Direct([(u32, usize); SLOTS]),
    Staging {
        pair: [(ComPtr<ID3D11Texture2D>, u32, usize); 2],
        idx: usize,
    },
}

/// One device context's capture, inside PeerParty's own context on it.
pub struct GlCapture {
    fns: Fns,
    /// PeerParty's Direct3D 11 device, and its WGL interop handle.
    device: ComPtr<ID3D11Device>,
    interop: usize,
    ring: Option<D3d11Ring>,
    target: Option<Target>,
    fbos: [u32; SLOTS],
    /// True when each slot's texture is pre-attached to `fbos[i]` during `ensure`,
    /// eliminating per-frame `glFramebufferTexture2D` attach/detach churn.
    fbo_attached: bool,
    /// Bitmask of `fbos[i]` verified `GL_FRAMEBUFFER_COMPLETE` after a subsequent lock.
    fbo_verified_mask: u8,
    /// The size and the session's setup (`capture::epoch`) the ring is for.
    made_for: (u32, u32, u64),
    /// A multisampled back buffer's resolve: the texture (of its format) and its
    /// framebuffer.
    resolve: Option<(u32, u32)>,
    /// Frames the resolve has been checked for errors in (`RESOLVE_CHECKS`).
    resolve_checks: u32,
    /// Its context is gone or can't be made current: no GL call is made when it's dropped.
    gl_gone: bool,
    /// Forces the staging `CopyResource` fallback in tests even when direct registration works.
    #[cfg(test)]
    force_staging: bool,
}

// SAFETY: `GlCapture` is guarded by `STATE.ctx` mutex and only used when its owning
// OpenGL context is current on the calling thread; its COM pointers are thread-safe.
unsafe impl Send for GlCapture {}

impl GlCapture {
    /// Made with PeerParty's context current. None when the driver can't share textures.
    pub fn new() -> Option<GlCapture> {
        let Some(fns) = fns() else {
            log!(
                "video: this OpenGL driver can't share textures with Direct3D; the session shows the copy's window instead"
            );
            return None;
        };
        let luid = fns.luid.map(|f| {
            let mut b = [0u8; 8];
            // SAFETY: `b` is an 8-byte buffer matching `GL_DEVICE_LUID_EXT`.
            unsafe { f(DEVICE_LUID_EXT, b.as_mut_ptr()) };
            (
                u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
                i32::from_le_bytes([b[4], b[5], b[6], b[7]]),
            )
        });
        let (device_raw, ctx_raw) = private_device(luid.filter(|l| *l != (0, 0)))?;
        // SAFETY: `private_device` returns an owned `ID3D11Device` COM pointer.
        let device = unsafe { ComPtr::<ID3D11Device>::from_raw(device_raw) }?;
        // D3d11Ring acquires its own immediate context reference on `device`.
        // SAFETY: `private_device` returns an owned `ID3D11DeviceContext` COM pointer.
        drop(unsafe { ComPtr::<ID3D11DeviceContext>::from_raw(ctx_raw) });
        // SAFETY: `device` is a live `ID3D11Device` and the OpenGL context is current.
        let interop = unsafe { (fns.open_device)(device.as_raw()) };
        if interop == 0 {
            log!("video: OpenGL couldn't open the Direct3D 11 device for sharing");
            return None;
        }
        let mut fbos = [0u32; SLOTS];
        // SAFETY: The OpenGL context is current and `fbos` holds `SLOTS` framebuffer IDs.
        unsafe { (fns.gen_framebuffers)(SLOTS as i32, fbos.as_mut_ptr()) };
        Some(GlCapture {
            fns,
            device,
            interop,
            ring: None,
            target: None,
            fbos,
            fbo_attached: false,
            fbo_verified_mask: 0,
            made_for: (0, 0, 0),
            resolve: None,
            resolve_checks: 0,
            gl_gone: false,
            #[cfg(test)]
            force_staging: false,
        })
    }

    /// Lets go of it without a GL call (its context is gone, or isn't current and can't
    /// be made so): what it made in OpenGL goes with the context; its Direct3D objects go.
    pub fn abandon(mut self) {
        self.gl_gone = true;
    }

    fn drop_ring(&mut self) {
        if !self.gl_gone && self.fbo_attached {
            let f = &self.fns;
            let mut prev_draw_fbo = 0i32;
            // SAFETY: `!self.gl_gone` guarantees the owning context is current; detaches
            // all pre-attached textures and restores the previous draw FBO binding.
            unsafe {
                (f.get_integer)(DRAW_FRAMEBUFFER_BINDING, &mut prev_draw_fbo);
                for &fbo in &self.fbos {
                    (f.bind_framebuffer)(DRAW_FRAMEBUFFER, fbo);
                    (f.framebuffer_texture)(DRAW_FRAMEBUFFER, COLOR_ATTACHMENT0, TEXTURE_2D, 0, 0);
                }
                (f.bind_framebuffer)(DRAW_FRAMEBUFFER, prev_draw_fbo.max(0) as u32);
            }
        }
        self.fbo_attached = false;
        self.fbo_verified_mask = 0;
        match self.target.take() {
            Some(Target::Direct(slots)) => {
                if !self.gl_gone {
                    for (name, obj) in slots {
                        // SAFETY: Unregisters and deletes valid GL interop objects on the live context.
                        unsafe {
                            (self.fns.unregister)(self.interop, obj);
                            (self.fns.delete_textures)(1, &name);
                        }
                    }
                }
            }
            Some(Target::Staging { pair, .. }) => {
                for (_tex11, name, obj) in pair {
                    if !self.gl_gone {
                        // SAFETY: Unregisters and deletes valid GL interop objects on the live context.
                        unsafe {
                            (self.fns.unregister)(self.interop, obj);
                            (self.fns.delete_textures)(1, &name);
                        }
                    }
                }
            }
            None => {}
        }
        if let Some((tex, fbo)) = self.resolve.take()
            && !self.gl_gone
        {
            // SAFETY: Deletes valid resolve FBO and texture IDs on the live context.
            unsafe {
                (self.fns.delete_framebuffers)(1, &fbo);
                (self.fns.delete_textures)(1, &tex);
            }
        }
        self.ring = None;
    }

    /// The default framebuffer's colour format, for a texture a resolving blit into keeps
    /// it as it is (`GL_RGBA8`, `GL_SRGB8_ALPHA8`, `GL_RGB10_A2`, `GL_RGBA16F`, or the
    /// alpha-less ones). None when it isn't multisampled. Our context is current.
    fn multisampled_format(&self) -> Option<i32> {
        let f = &self.fns;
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
    fn try_register_direct(&self, ring: &D3d11Ring) -> Option<[(u32, usize); SLOTS]> {
        let mut slots = [(0u32, 0usize); SLOTS];
        for (idx, entry) in slots.iter_mut().enumerate() {
            let mut name = 0u32;
            // SAFETY: The OpenGL context is current and `name` is a valid out-pointer.
            unsafe { (self.fns.gen_textures)(1, &mut name) };
            // SAFETY: `self.interop` and `ring.textures[idx]` are valid live handles.
            let obj = unsafe {
                (self.fns.register)(
                    self.interop,
                    ring.textures[idx].as_raw(),
                    name,
                    TEXTURE_2D,
                    WGL_ACCESS_WRITE_DISCARD_NV,
                )
            };
            if obj == 0 {
                // SAFETY: Cleans up the failed texture name and any earlier registered slots.
                unsafe { (self.fns.delete_textures)(1, &name) };
                for &(n, o) in &slots[..idx] {
                    // SAFETY: `n` and `o` were created/registered earlier in this loop.
                    unsafe {
                        (self.fns.unregister)(self.interop, o);
                        (self.fns.delete_textures)(1, &n);
                    }
                }
                return None;
            }
            *entry = (name, obj);
        }
        // Probe-lock slot 0 once so drivers that accept registration on NT-shared textures
        // but reject locking them fall back cleanly before the ring is published.
        // SAFETY: `slots[0].1` is a valid registered interop object on `self.interop`.
        if unsafe { (self.fns.lock)(self.interop, 1, &slots[0].1) } == 0 {
            for &(name, obj) in &slots {
                // SAFETY: Unregisters and deletes every slot registered above.
                unsafe {
                    (self.fns.unregister)(self.interop, obj);
                    (self.fns.delete_textures)(1, &name);
                }
            }
            return None;
        }
        // SAFETY: Unlocks the probe lock acquired directly above.
        unsafe { (self.fns.unlock)(self.interop, 1, &slots[0].1) };
        Some(slots)
    }

    /// Creates double-buffered non-shared D3D11 textures registered with `WGL_NV_DX_interop2`
    /// as a fallback when the driver refuses direct interop on NT-shared ring textures.
    fn create_staging(&self, w: u32, h: u32) -> Option<[(ComPtr<ID3D11Texture2D>, u32, usize); 2]> {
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
        let mut pair: Vec<(ComPtr<ID3D11Texture2D>, u32, usize)> = Vec::with_capacity(2);
        for _ in 0..2 {
            let Ok(tex11) = self.device.create_texture_2d(&desc, None) else {
                for (_, name, obj) in &pair {
                    // SAFETY: Cleans up any staging textures registered earlier in this loop.
                    unsafe {
                        (self.fns.unregister)(self.interop, *obj);
                        (self.fns.delete_textures)(1, name);
                    }
                }
                return None;
            };
            let mut name = 0u32;
            // SAFETY: The OpenGL context is current and `name` is a valid out-pointer.
            unsafe { (self.fns.gen_textures)(1, &mut name) };
            // SAFETY: `self.interop` and `tex11` are valid live handles.
            let obj = unsafe {
                (self.fns.register)(
                    self.interop,
                    tex11.as_raw(),
                    name,
                    TEXTURE_2D,
                    WGL_ACCESS_WRITE_DISCARD_NV,
                )
            };
            if obj == 0 {
                // SAFETY: Deletes the unregistered GL texture name and cleans up prior pairs.
                unsafe { (self.fns.delete_textures)(1, &name) };
                for (_, n, o) in &pair {
                    // SAFETY: Cleans up previously registered staging texture entries.
                    unsafe {
                        (self.fns.unregister)(self.interop, *o);
                        (self.fns.delete_textures)(1, n);
                    }
                }
                log!("video: OpenGL couldn't open a texture of the Direct3D 11 device");
                return None;
            }
            pair.push((tex11, name, obj));
        }
        pair.try_into().ok()
    }

    #[cfg(test)]
    fn allow_direct(&self) -> bool {
        !self.force_staging
    }

    #[cfg(not(test))]
    fn allow_direct(&self) -> bool {
        true
    }

    /// Pre-attaches each slot's registered texture to its corresponding `self.fbos[i]`
    /// once during `ensure`, verifying `GL_FRAMEBUFFER_COMPLETE` while locked. Returns
    /// `false` (and detaches all FBOs) if the driver rejects pre-attachment so `capture`
    /// falls back cleanly to per-frame attach/detach.
    fn attach_slot_fbos(&self) -> bool {
        let f = &self.fns;
        let pairs: [(u32, u32, usize); SLOTS] = match self.target.as_ref() {
            Some(Target::Direct(slots)) => {
                std::array::from_fn(|i| (self.fbos[i], slots[i].0, slots[i].1))
            }
            Some(Target::Staging { pair, .. }) => std::array::from_fn(|i| {
                if i < 2 {
                    (self.fbos[i], pair[i].1, pair[i].2)
                } else {
                    (0, 0, 0)
                }
            }),
            None => return false,
        };
        let count = match self.target.as_ref() {
            Some(Target::Direct(_)) => SLOTS,
            Some(Target::Staging { .. }) => 2,
            None => 0,
        };
        let mut ok = true;
        for &(fbo, tex, obj) in &pairs[..count] {
            // SAFETY: `obj` is a valid registered interop handle on `self.interop`.
            if unsafe { (f.lock)(self.interop, 1, &obj) } == 0 {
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
                (f.unlock)(self.interop, 1, &obj);
            }
            if status != FRAMEBUFFER_COMPLETE {
                ok = false;
                break;
            }
        }
        if !ok {
            for &(fbo, _, _) in &pairs[..count] {
                // SAFETY: Detaches `tex` from each slot FBO before returning `false`.
                unsafe {
                    (f.bind_framebuffer)(DRAW_FRAMEBUFFER, fbo);
                    (f.framebuffer_texture)(DRAW_FRAMEBUFFER, COLOR_ATTACHMENT0, TEXTURE_2D, 0, 0);
                }
            }
        }
        ok
    }

    fn ensure(&mut self, w: u32, h: u32) -> bool {
        let want = (w, h, super::super::capture::epoch());
        if self.made_for == want {
            return self.ring.is_some();
        }
        // SAFETY: `ensure` is called only when the owning OpenGL context is current.
        let _state_guard = unsafe { EnsureStateGuard::enter(&self.fns) };
        let prev_gen = self.ring.as_ref().map(|r| r.generation);
        self.drop_ring();
        self.made_for = want;
        if let Some(format) = self.multisampled_format() {
            let f = &self.fns;
            let (mut tex, mut fbo) = (0u32, 0u32);
            // SAFETY: The OpenGL context is current; allocates a resolve texture and FBO of size `w x h`.
            unsafe {
                (f.gen_textures)(1, &mut tex);
                (f.bind_texture)(TEXTURE_2D, tex);
                (f.tex_parameteri)(TEXTURE_2D, 0x2801, NEAREST as i32);
                (f.tex_parameteri)(TEXTURE_2D, 0x2800, NEAREST as i32);
                (f.tex_image)(
                    TEXTURE_2D,
                    0,
                    format,
                    w as i32,
                    h as i32,
                    0,
                    0x1908,
                    0x1401,
                    std::ptr::null(),
                ); // RGBA, UNSIGNED_BYTE
                (f.bind_texture)(TEXTURE_2D, 0);
                (f.gen_framebuffers)(1, &mut fbo);
                (f.bind_framebuffer)(DRAW_FRAMEBUFFER, fbo);
                (f.framebuffer_texture)(DRAW_FRAMEBUFFER, COLOR_ATTACHMENT0, TEXTURE_2D, tex, 0);
                (f.bind_framebuffer)(DRAW_FRAMEBUFFER, 0);
            }
            self.resolve = Some((tex, fbo));
            self.resolve_checks = 0;
            log!(
                "video: the OpenGL back buffer is multisampled: resolved (format {format:#x}) before it's copied"
            );
        }
        let Some(ring) = D3d11Ring::new(self.device.as_raw(), w, h, 87, 0x08 | 0x20) else {
            return false;
        };
        let allow_direct = self.allow_direct();
        let target = if allow_direct && let Some(slots) = self.try_register_direct(&ring) {
            log!(
                "video: OpenGL capture registered D3D11 ring textures directly via WGL_NV_DX_interop2 (zero extra GPU copy)"
            );
            Target::Direct(slots)
        } else if let Some(pair) = self.create_staging(w, h) {
            if allow_direct {
                log!(
                    "video: OpenGL driver rejected direct WGL_NV_DX_interop2 on NT-shared textures; using staging CopyResource fallback"
                );
            }
            Target::Staging { pair, idx: 0 }
        } else {
            return false;
        };
        self.target = Some(target);
        self.fbo_attached = self.attach_slot_fbos();
        self.fbo_verified_mask = 0;
        ring.report_replacing(prev_gen, "opengl");
        self.ring = Some(ring);
        true
    }

    /// Classifies the ring pick result in `GlCapture::capture`: a removed private D3D11
    /// device must fail out so the caller tears down interop and falls back to readback,
    /// while a temporarily busy ring simply skips the frame.
    fn pick_or_outcome(device_removed: bool, slot: Option<usize>) -> Result<usize, CaptureOutcome> {
        if device_removed {
            Err(CaptureOutcome::Failed)
        } else {
            slot.ok_or(CaptureOutcome::Skipped)
        }
    }

    /// Resolves a multisampled default back buffer into `self.resolve` before the flipped
    /// blit; returns `false` if the resolve reported a GL error.
    ///
    /// # Safety
    ///
    /// The owning OpenGL context must be current with the interop object locked.
    unsafe fn resolve_multisampled(&mut self, wi: i32, hi: i32) -> bool {
        let Some((_, resolve)) = self.resolve else {
            return true;
        };
        let f = &self.fns;
        let check = self.resolve_checks < RESOLVE_CHECKS;
        if check {
            for _ in 0..64 {
                // SAFETY: Caller guarantees the OpenGL context is current.
                if unsafe { (f.get_error)() } == 0 {
                    break;
                }
            }
        }
        // SAFETY: Caller guarantees the OpenGL context is current and `resolve` is valid.
        unsafe {
            (f.bind_framebuffer)(DRAW_FRAMEBUFFER, resolve);
            (f.blit)(0, 0, wi, hi, 0, 0, wi, hi, COLOR_BUFFER_BIT, NEAREST);
        }
        let e = if check {
            self.resolve_checks += 1;
            // SAFETY: Caller guarantees the OpenGL context is current.
            unsafe { (f.get_error)() }
        } else {
            0
        };
        if e != 0 {
            log!("video: the multisampled OpenGL back buffer couldn't be resolved (error {e:#x})");
            return false;
        }
        // SAFETY: Binds the resolved texture FBO as the read source for the subsequent blit.
        unsafe { (f.bind_framebuffer)(READ_FRAMEBUFFER, resolve) };
        true
    }

    /// Binds and verifies the destination slot FBO, falling back to per-frame attach/detach
    /// if a pre-attached FBO became incomplete after re-lock. Returns `true` if the caller
    /// should detach `COLOR_ATTACHMENT0` after the blit.
    ///
    /// # Safety
    ///
    /// The owning OpenGL context must be current with the destination interop object locked.
    unsafe fn prepare_slot_fbo(&mut self, fbo: u32, fbo_idx: usize, tex: u32) -> bool {
        let f = &self.fns;
        // SAFETY: Caller guarantees `fbo` is valid on the current OpenGL context.
        unsafe { (f.bind_framebuffer)(DRAW_FRAMEBUFFER, fbo) };
        if !self.fbo_attached {
            // SAFETY: Attaches `tex` temporarily for this blit; caller will detach afterward.
            unsafe {
                (f.framebuffer_texture)(DRAW_FRAMEBUFFER, COLOR_ATTACHMENT0, TEXTURE_2D, tex, 0);
            }
            return true;
        }
        let bit = 1u8 << fbo_idx;
        if (self.fbo_verified_mask & bit) != 0 {
            return false;
        }
        // SAFETY: Checks completeness of the pre-attached FBO while the interop object is locked.
        if unsafe { (f.check_framebuffer_status)(DRAW_FRAMEBUFFER) } == FRAMEBUFFER_COMPLETE {
            self.fbo_verified_mask |= bit;
            return false;
        }
        // Detach all other pre-attached slot FBOs before disabling `fbo_attached` so
        // `drop_ring` never leaves stale attachments.
        for (j, &other_fbo) in self.fbos.iter().enumerate() {
            if j != fbo_idx {
                // SAFETY: Detaches stale pre-attachment on `other_fbo`.
                unsafe {
                    (f.bind_framebuffer)(DRAW_FRAMEBUFFER, other_fbo);
                    (f.framebuffer_texture)(DRAW_FRAMEBUFFER, COLOR_ATTACHMENT0, TEXTURE_2D, 0, 0);
                }
            }
        }
        self.fbo_attached = false;
        self.fbo_verified_mask = 0;
        log!(
            "video: pre-attached OpenGL capture FBO became incomplete after re-lock; falling back to per-frame attachment"
        );
        // SAFETY: Rebinds `fbo` and attaches `tex` for the fallback per-frame blit.
        unsafe {
            (f.bind_framebuffer)(DRAW_FRAMEBUFFER, fbo);
            (f.framebuffer_texture)(DRAW_FRAMEBUFFER, COLOR_ATTACHMENT0, TEXTURE_2D, tex, 0);
        }
        true
    }

    /// Copies the back buffer (`w x h`) into a free slot (none free: this frame isn't
    /// copied). Runs directly in the currently active OpenGL context (the game's context
    /// on the steady-state path) while preserving touched GL state via `BlitStateGuard`.
    /// Returns `CaptureOutcome::Captured` when a frame was published to the shared ring,
    /// `Skipped` on a transient skip, or `Failed` when GPU sharing can't be used here
    /// (read back instead).
    pub fn capture(&mut self, w: u32, h: u32) -> CaptureOutcome {
        if w == 0 || h == 0 {
            return CaptureOutcome::Skipped;
        }
        if !self.ensure(w, h) {
            return CaptureOutcome::Failed;
        }
        let device_removed = self.ring.as_ref().is_some_and(D3d11Ring::is_device_removed);
        let slot = match Self::pick_or_outcome(
            device_removed,
            self.ring.as_ref().and_then(D3d11Ring::pick),
        ) {
            Ok(slot) => slot,
            Err(CaptureOutcome::Failed) => {
                log!(
                    "video: OpenGL capture's D3D11 sharing device was removed; falling back to readback"
                );
                self.drop_ring();
                return CaptureOutcome::Failed;
            }
            Err(outcome) => return outcome,
        };
        let (tex, obj, fbo, fbo_idx, staging_idx) = match self.target.as_mut() {
            Some(Target::Direct(slots)) => {
                let (tex, obj) = slots[slot];
                (tex, obj, self.fbos[slot], slot, None)
            }
            Some(Target::Staging { pair, idx }) => {
                let cur = *idx;
                *idx = (cur + 1) & 1;
                let (_, tex, obj) = pair[cur];
                (tex, obj, self.fbos[cur], cur, Some(cur))
            }
            None => return CaptureOutcome::Failed,
        };
        let (wi, hi) = (w as i32, h as i32);
        // SAFETY: `self.interop` and `obj` are live registered handles on the current context.
        if unsafe { (self.fns.lock)(self.interop, 1, &obj) } == 0 {
            crate::log_throttled!(2, |n| log!(
                "video: the shared texture couldn't be locked for OpenGL (call {n}); the frame isn't copied"
            ));
            return CaptureOutcome::Skipped;
        }
        let resolved = {
            let fns = self.fns;
            // SAFETY: The OpenGL context is current and `obj` is locked.
            let mut guard = unsafe { BlitStateGuard::enter(&fns) };
            // SAFETY: Guard is active on the current OpenGL context.
            unsafe { guard.set_read_buffer(BACK) };
            // SAFETY: Guard is active and `obj` is locked on the current OpenGL context.
            let ok = unsafe { self.resolve_multisampled(wi, hi) };
            if ok {
                // SAFETY: `fbo` and `tex` are valid on the current context while `obj` is locked.
                let detach_after = unsafe { self.prepare_slot_fbo(fbo, fbo_idx, tex) };
                // SAFETY: Flips the `w x h` back buffer into the locked destination FBO.
                unsafe {
                    (self.fns.blit)(0, 0, wi, hi, 0, hi, wi, 0, COLOR_BUFFER_BIT, NEAREST);
                    if detach_after {
                        (self.fns.framebuffer_texture)(
                            DRAW_FRAMEBUFFER,
                            COLOR_ATTACHMENT0,
                            TEXTURE_2D,
                            0,
                            0,
                        );
                    }
                }
            }
            ok
        };
        // SAFETY: Releases the interop lock acquired above on `self.interop`.
        unsafe { (self.fns.unlock)(self.interop, 1, &obj) };
        if !resolved {
            return CaptureOutcome::Failed;
        }
        if let Some(r) = self.ring.as_mut() {
            if let (Some(cur), Some(Target::Staging { pair, .. })) =
                (staging_idx, self.target.as_ref())
            {
                r.ctx.copy_resource(&r.textures[slot], &pair[cur].0);
            }
            r.finish(slot);
            return CaptureOutcome::Captured;
        }
        CaptureOutcome::Failed
    }
}

impl Drop for GlCapture {
    fn drop(&mut self) {
        self.drop_ring();
        if !self.gl_gone {
            // SAFETY: `!self.gl_gone` guarantees the owning context is alive to release
            // its framebuffer IDs and WGL interop device handle.
            unsafe {
                (self.fns.delete_framebuffers)(SLOTS as i32, self.fbos.as_ptr());
                if self.interop != 0 {
                    (self.fns.close_device)(self.interop);
                    self.interop = 0;
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "glcapture_tests.rs"]
mod tests;
