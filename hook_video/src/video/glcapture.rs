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

use super::super::capture::{D3d11Ring, Kind, private_device};
use super::super::pixels::CpuFrames;
use crate::log;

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
    let get: GetProc = unsafe { std::mem::transmute(super::com::proc(m, c"wglGetProcAddress")?) };
    let ext = |n: &CStr| {
        let p = unsafe { get(n.as_ptr().cast()) };
        // wglGetProcAddress answers 1, 2, 3 or -1 for some it doesn't have.
        (p > 3 && p != usize::MAX).then_some(p)
    };
    macro_rules! e {
        ($n:literal) => {
            unsafe { std::mem::transmute(ext($n)?) }
        };
    }
    macro_rules! x {
        ($n:literal) => {
            unsafe { std::mem::transmute(super::com::proc(m, $n)?) }
        };
    }
    Some(Fns {
        open_device: e!(c"wglDXOpenDeviceNV"),
        close_device: e!(c"wglDXCloseDeviceNV"),
        register: e!(c"wglDXRegisterObjectNV"),
        unregister: e!(c"wglDXUnregisterObjectNV"),
        lock: e!(c"wglDXLockObjectsNV"),
        unlock: e!(c"wglDXUnlockObjectsNV"),
        gen_framebuffers: e!(c"glGenFramebuffers"),
        bind_framebuffer: e!(c"glBindFramebuffer"),
        framebuffer_texture: e!(c"glFramebufferTexture2D"),
        check_framebuffer_status: e!(c"glCheckFramebufferStatus"),
        blit: e!(c"glBlitFramebuffer"),
        delete_framebuffers: e!(c"glDeleteFramebuffers"),
        gen_textures: x!(c"glGenTextures"),
        delete_textures: x!(c"glDeleteTextures"),
        bind_texture: x!(c"glBindTexture"),
        tex_parameteri: x!(c"glTexParameteri"),
        tex_image: x!(c"glTexImage2D"),
        read_buffer: x!(c"glReadBuffer"),
        get_integer: x!(c"glGetIntegerv"),
        is_enabled: x!(c"glIsEnabled"),
        enable: x!(c"glEnable"),
        disable: x!(c"glDisable"),
        get_error: x!(c"glGetError"),
        attachment: ext(c"glGetFramebufferAttachmentParameteriv")
            .map(|p| unsafe { std::mem::transmute(p) }),
        luid: ext(c"glGetUnsignedBytevEXT").map(|p| unsafe { std::mem::transmute(p) }),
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
    unsafe fn enter(f: &'a Fns) -> Self {
        let mut prev_read_fbo = 0i32;
        let mut prev_draw_fbo = 0i32;
        let mut prev_read_buf = -1i32;
        unsafe {
            (f.get_integer)(READ_FRAMEBUFFER_BINDING, &mut prev_read_fbo);
            (f.get_integer)(DRAW_FRAMEBUFFER_BINDING, &mut prev_draw_fbo);
            if prev_read_fbo == 0 {
                (f.get_integer)(READ_BUFFER, &mut prev_read_buf);
            }
        }
        let prev_scissor = unsafe { (f.is_enabled)(SCISSOR_TEST) } != 0;
        let prev_srgb = unsafe { (f.is_enabled)(FRAMEBUFFER_SRGB) } != 0;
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

    unsafe fn set_read_buffer(&mut self, buf: u32) {
        if self.prev_read_buf != buf as i32 {
            unsafe { (self.f.read_buffer)(buf) };
            self.changed_read_buf = true;
        }
    }
}

impl Drop for BlitStateGuard<'_> {
    fn drop(&mut self) {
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
    unsafe fn enter(f: &Fns) -> Self {
        let mut prev_tex = 0i32;
        let mut prev_read_fbo = 0i32;
        let mut prev_draw_fbo = 0i32;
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
            unsafe { f(DEVICE_LUID_EXT, b.as_mut_ptr()) };
            (
                u32::from_le_bytes(b[0..4].try_into().unwrap()),
                i32::from_le_bytes(b[4..8].try_into().unwrap()),
            )
        });
        let (device_raw, ctx_raw) = private_device(luid.filter(|l| *l != (0, 0)))?;
        let device = unsafe { ComPtr::<ID3D11Device>::from_raw(device_raw) }?;
        // D3d11Ring acquires its own immediate context reference on `device`.
        drop(unsafe { ComPtr::<ID3D11DeviceContext>::from_raw(ctx_raw) });
        let interop = unsafe { (fns.open_device)(device.as_raw()) };
        if interop == 0 {
            log!("video: OpenGL couldn't open the Direct3D 11 device for sharing");
            return None;
        }
        let mut fbos = [0u32; SLOTS];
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
            unsafe { (f.get_integer)(what, &mut v) };
            v
        };
        unsafe { (f.bind_framebuffer)(FRAMEBUFFER, 0) };
        if get(SAMPLE_BUFFERS) <= 0 {
            return None;
        }
        let (red, alpha) = (get(RED_BITS), get(ALPHA_BITS));
        let mut encoding = 0i32;
        if let Some(a) = f.attachment {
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
            unsafe { (self.fns.gen_textures)(1, &mut name) };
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
                unsafe { (self.fns.delete_textures)(1, &name) };
                for &(n, o) in &slots[..idx] {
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
        if unsafe { (self.fns.lock)(self.interop, 1, &slots[0].1) } == 0 {
            for &(name, obj) in &slots {
                unsafe {
                    (self.fns.unregister)(self.interop, obj);
                    (self.fns.delete_textures)(1, &name);
                }
            }
            return None;
        }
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
                    unsafe {
                        (self.fns.unregister)(self.interop, *obj);
                        (self.fns.delete_textures)(1, name);
                    }
                }
                return None;
            };
            let mut name = 0u32;
            unsafe { (self.fns.gen_textures)(1, &mut name) };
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
                unsafe { (self.fns.delete_textures)(1, &name) };
                for (_, n, o) in &pair {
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
            if unsafe { (f.lock)(self.interop, 1, &obj) } == 0 {
                ok = false;
                break;
            }
            let status = unsafe {
                (f.bind_framebuffer)(DRAW_FRAMEBUFFER, fbo);
                (f.framebuffer_texture)(DRAW_FRAMEBUFFER, COLOR_ATTACHMENT0, TEXTURE_2D, tex, 0);
                (f.check_framebuffer_status)(DRAW_FRAMEBUFFER)
            };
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
        let _state_guard = unsafe { EnsureStateGuard::enter(&self.fns) };
        let prev_gen = self.ring.as_ref().map(|r| r.generation);
        self.drop_ring();
        self.made_for = want;
        if let Some(format) = self.multisampled_format() {
            let f = &self.fns;
            let (mut tex, mut fbo) = (0u32, 0u32);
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
        let f = &self.fns;
        let (wi, hi) = (w as i32, h as i32);
        unsafe {
            if (f.lock)(self.interop, 1, &obj) == 0 {
                crate::log_throttled!(2, |n| log!(
                    "video: the shared texture couldn't be locked for OpenGL (call {n}); the frame isn't copied"
                ));
                return CaptureOutcome::Skipped;
            }
            {
                let mut guard = BlitStateGuard::enter(f);
                guard.set_read_buffer(BACK);
                if let Some((_, resolve)) = self.resolve {
                    let check = self.resolve_checks < RESOLVE_CHECKS;
                    if check {
                        for _ in 0..64 {
                            if (f.get_error)() == 0 {
                                break;
                            }
                        }
                    }
                    (f.bind_framebuffer)(DRAW_FRAMEBUFFER, resolve);
                    (f.blit)(0, 0, wi, hi, 0, 0, wi, hi, COLOR_BUFFER_BIT, NEAREST);
                    let e = if check {
                        self.resolve_checks += 1;
                        (f.get_error)()
                    } else {
                        0
                    };
                    if e != 0 {
                        drop(guard);
                        (f.unlock)(self.interop, 1, &obj);
                        log!(
                            "video: the multisampled OpenGL back buffer couldn't be resolved (error {e:#x})"
                        );
                        return CaptureOutcome::Failed;
                    }
                    (f.bind_framebuffer)(READ_FRAMEBUFFER, resolve);
                }
                (f.bind_framebuffer)(DRAW_FRAMEBUFFER, fbo);
                let mut detach_after = !self.fbo_attached;
                if self.fbo_attached {
                    let bit = 1u8 << fbo_idx;
                    if (self.fbo_verified_mask & bit) == 0 {
                        if (f.check_framebuffer_status)(DRAW_FRAMEBUFFER) == FRAMEBUFFER_COMPLETE {
                            self.fbo_verified_mask |= bit;
                        } else {
                            // Detach all other pre-attached slot FBOs before disabling
                            // `fbo_attached` so `drop_ring` never leaves stale attachments.
                            for (j, &other_fbo) in self.fbos.iter().enumerate() {
                                if j != fbo_idx {
                                    (f.bind_framebuffer)(DRAW_FRAMEBUFFER, other_fbo);
                                    (f.framebuffer_texture)(
                                        DRAW_FRAMEBUFFER,
                                        COLOR_ATTACHMENT0,
                                        TEXTURE_2D,
                                        0,
                                        0,
                                    );
                                }
                            }
                            (f.bind_framebuffer)(DRAW_FRAMEBUFFER, fbo);
                            self.fbo_attached = false;
                            self.fbo_verified_mask = 0;
                            detach_after = true;
                            log!(
                                "video: pre-attached OpenGL capture FBO became incomplete after re-lock; falling back to per-frame attachment"
                            );
                            (f.framebuffer_texture)(
                                DRAW_FRAMEBUFFER,
                                COLOR_ATTACHMENT0,
                                TEXTURE_2D,
                                tex,
                                0,
                            );
                        }
                    }
                } else {
                    (f.framebuffer_texture)(
                        DRAW_FRAMEBUFFER,
                        COLOR_ATTACHMENT0,
                        TEXTURE_2D,
                        tex,
                        0,
                    );
                }
                (f.blit)(0, 0, wi, hi, 0, hi, wi, 0, COLOR_BUFFER_BIT, NEAREST);
                if detach_after {
                    (f.framebuffer_texture)(DRAW_FRAMEBUFFER, COLOR_ATTACHMENT0, TEXTURE_2D, 0, 0);
                }
            }
            (f.unlock)(self.interop, 1, &obj);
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

// --- Pixel mode -------------------------------------------------------------------------

const PIXEL_PACK_BUFFER: u32 = 0x88EB;
const PIXEL_PACK_BUFFER_BINDING: u32 = 0x88ED;
const PACK_SWAP_BYTES: u32 = 0x0D00;
const PACK_ROW_LENGTH: u32 = 0x0D02;
const PACK_SKIP_ROWS: u32 = 0x0D03;
const PACK_SKIP_PIXELS: u32 = 0x0D04;
const PACK_ALIGNMENT: u32 = 0x0D05;
const STREAM_READ: u32 = 0x88E1;
const MAP_READ_BIT: u32 = 0x0001;
const SYNC_GPU_COMMANDS_COMPLETE: u32 = 0x9117;
const ALREADY_SIGNALED: u32 = 0x911A;
const CONDITION_SATISFIED: u32 = 0x911C;
const WAIT_FAILED: u32 = 0x911D;
const GL_BGRA: u32 = 0x80E1;
const GL_RGBA: u32 = 0x1908;
const GL_UNSIGNED_BYTE: u32 = 0x1401;
const GL_NO_ERROR: u32 = 0;
const GL_INVALID_ENUM: u32 = 0x0500;

struct CoreReadFns {
    read_pixels: unsafe extern "system" fn(i32, i32, i32, i32, u32, u32, usize),
    read_buffer: unsafe extern "system" fn(u32),
    get_integer: unsafe extern "system" fn(u32, *mut i32),
    pixel_storei: unsafe extern "system" fn(u32, i32),
    flush: unsafe extern "system" fn(),
    get_error: unsafe extern "system" fn() -> u32,
}

struct AsyncPboFns {
    gen_buffers: unsafe extern "system" fn(i32, *mut u32),
    delete_buffers: unsafe extern "system" fn(i32, *const u32),
    bind_buffer: unsafe extern "system" fn(u32, u32),
    buffer_data: unsafe extern "system" fn(u32, isize, usize, u32),
    map_range: unsafe extern "system" fn(u32, isize, isize, u32) -> *const u8,
    unmap: unsafe extern "system" fn(u32) -> u8,
    fence: unsafe extern "system" fn(u32, u32) -> usize,
    client_wait: unsafe extern "system" fn(usize, u32, u64) -> u32,
    delete_sync: unsafe extern "system" fn(usize),
    bind_framebuffer: unsafe extern "system" fn(u32, u32),
}

fn core_read_fns() -> Option<CoreReadFns> {
    let m = super::com::module("opengl32.dll");
    macro_rules! x {
        ($n:literal) => {
            unsafe { std::mem::transmute(super::com::proc(m, $n)?) }
        };
    }
    Some(CoreReadFns {
        read_pixels: x!(c"glReadPixels"),
        read_buffer: x!(c"glReadBuffer"),
        get_integer: x!(c"glGetIntegerv"),
        pixel_storei: x!(c"glPixelStorei"),
        flush: x!(c"glFlush"),
        get_error: x!(c"glGetError"),
    })
}

fn async_pbo_fns() -> Option<AsyncPboFns> {
    let m = super::com::module("opengl32.dll");
    type GetProc = unsafe extern "system" fn(*const u8) -> usize;
    let get: GetProc = unsafe { std::mem::transmute(super::com::proc(m, c"wglGetProcAddress")?) };
    let ext = |n: &CStr| {
        let p = unsafe { get(n.as_ptr().cast()) };
        (p > 3 && p != usize::MAX).then_some(p)
    };
    macro_rules! e {
        ($n:literal) => {
            unsafe { std::mem::transmute(ext($n)?) }
        };
    }
    Some(AsyncPboFns {
        gen_buffers: e!(c"glGenBuffers"),
        delete_buffers: e!(c"glDeleteBuffers"),
        bind_buffer: e!(c"glBindBuffer"),
        buffer_data: e!(c"glBufferData"),
        map_range: e!(c"glMapBufferRange"),
        unmap: e!(c"glUnmapBuffer"),
        fence: e!(c"glFenceSync"),
        client_wait: e!(c"glClientWaitSync"),
        delete_sync: e!(c"glDeleteSync"),
        bind_framebuffer: e!(c"glBindFramebuffer"),
    })
}

fn optional_sync_fns() -> (
    Option<unsafe extern "system" fn(u32, u32)>,
    Option<unsafe extern "system" fn(u32, u32)>,
) {
    let m = super::com::module("opengl32.dll");
    type GetProc = unsafe extern "system" fn(*const u8) -> usize;
    let Some(get_raw) = super::com::proc(m, c"wglGetProcAddress") else {
        return (None, None);
    };
    let get: GetProc = unsafe { std::mem::transmute(get_raw) };
    let ext = |n: &CStr| {
        let p = unsafe { get(n.as_ptr().cast()) };
        (p > 3 && p != usize::MAX).then_some(p)
    };
    let bind_buffer = ext(c"glBindBuffer").map(|p| unsafe { std::mem::transmute(p) });
    let bind_framebuffer = ext(c"glBindFramebuffer").map(|p| unsafe { std::mem::transmute(p) });
    (bind_buffer, bind_framebuffer)
}

fn swizzle_rgba_to_bgra(buf: &mut [u8]) {
    for px in buf.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SyncFormat {
    Unprobed,
    Bgra,
    Rgba,
}

enum ReadbackBackend {
    /// OpenGL 3.2+ asynchronous pixel-pack buffers with sync fences.
    Async {
        pbo: AsyncPboFns,
        /// Per buffer: its name, its fence (0: free), the order it was read in.
        buffers: [(u32, usize, u64); 2],
        next: u64,
    },
    /// OpenGL 1.1–3.1 / software GDI synchronous `glReadPixels` fallback.
    Sync {
        scratch: Vec<u8>,
        format: SyncFormat,
        bind_buffer: Option<unsafe extern "system" fn(u32, u32)>,
        bind_framebuffer: Option<unsafe extern "system" fn(u32, u32)>,
    },
}

/// Pixel mode (`capture::pixels`) or drivers without `WGL_NV_DX_interop2`: each
/// `SwapBuffers`' back buffer is read back into two async pixel-pack buffers (OpenGL 3.2+)
/// or synchronously via `glReadPixels` (OpenGL 1.1 / software GDI) and handed to
/// `CpuFrames`, turned top row first.
pub struct GlReadback {
    core: CoreReadFns,
    backend: ReadbackBackend,
    size: (u32, u32),
    rows: Vec<u8>,
    frames: CpuFrames,
    /// Its context is gone or can't be made current: no GL call is made when it's dropped.
    gl_gone: bool,
}

unsafe impl Send for GlReadback {}

impl GlReadback {
    /// Made with the game's or PeerParty's context current. Uses async PBO + fence
    /// readback when OpenGL 3.2+ entry points exist, and falls back to synchronous
    /// OpenGL 1.1 `glReadPixels` otherwise (e.g., Windows' built-in software GDI driver).
    pub fn new() -> Option<GlReadback> {
        let Some(core) = core_read_fns() else {
            log!("video: OpenGL readback exports unavailable; no frames for the session");
            return None;
        };
        let backend = if let Some(pbo) = async_pbo_fns() {
            let mut names = [0u32; 2];
            unsafe { (pbo.gen_buffers)(2, names.as_mut_ptr()) };
            ReadbackBackend::Async {
                pbo,
                buffers: [(names[0], 0, 0), (names[1], 0, 0)],
                next: 0,
            }
        } else {
            log!(
                "video: OpenGL driver lacks PBO/fence readback; using synchronous glReadPixels fallback"
            );
            let (bind_buffer, bind_framebuffer) = optional_sync_fns();
            ReadbackBackend::Sync {
                scratch: Vec::new(),
                format: SyncFormat::Unprobed,
                bind_buffer,
                bind_framebuffer,
            }
        };
        Some(GlReadback {
            core,
            backend,
            size: (0, 0),
            rows: Vec::new(),
            frames: CpuFrames::new(None, "opengl"),
            gl_gone: false,
        })
    }

    /// Lets go of it without a GL call (`GlCapture::abandon`).
    pub fn abandon(mut self) {
        self.gl_gone = true;
    }

    fn kind(&self) -> Kind {
        Kind {
            width: self.size.0,
            height: self.size.1,
            format: 87,
            color_space: 0,
        }
    }

    /// Hands over the reads the GPU finished, oldest first (async PBO backend only).
    fn collect(&mut self) {
        let kind = self.kind();
        let (w, h) = self.size;
        let row = w as usize * 4;
        let ReadbackBackend::Async { pbo, buffers, .. } = &mut self.backend else {
            return;
        };
        let core = &self.core;
        let order = if buffers[1].2 < buffers[0].2 {
            [1, 0]
        } else {
            [0, 1]
        };
        let busy = order.map(|i| buffers[i].1 != 0);
        let order = order
            .into_iter()
            .zip(busy)
            .filter_map(|(i, b)| b.then_some(i));
        for i in order {
            let (name, sync, _) = buffers[i];
            let r = unsafe { (pbo.client_wait)(sync, 0, 0) };
            if r == WAIT_FAILED {
                // Its read will never be known finished: the buffer is free again.
                unsafe { (pbo.delete_sync)(sync) };
                buffers[i].1 = 0;
                crate::log_throttled!(2, |n| log!(
                    "video: an OpenGL fence for a frame read back failed (call {n}); that frame is dropped"
                ));
                continue;
            }
            if r != ALREADY_SIGNALED && r != CONDITION_SATISFIED {
                break;
            }
            unsafe { (pbo.delete_sync)(sync) };
            buffers[i].1 = 0;
            let Some(bytes) = row
                .checked_mul(h as usize)
                .filter(|&n| n <= isize::MAX as usize)
            else {
                continue;
            };
            let mut prev_pbo = 0i32;
            unsafe {
                (core.get_integer)(PIXEL_PACK_BUFFER_BINDING, &mut prev_pbo);
                (pbo.bind_buffer)(PIXEL_PACK_BUFFER, name);
                let p = (pbo.map_range)(PIXEL_PACK_BUFFER, 0, bytes as isize, MAP_READ_BIT);
                if !p.is_null() {
                    // Flip rows directly into PixelFile (zero extra full-frame copy in pixel mode).
                    self.frames.deliver_flipped(kind, p, row, &mut self.rows);
                    (pbo.unmap)(PIXEL_PACK_BUFFER);
                }
                (pbo.bind_buffer)(PIXEL_PACK_BUFFER, prev_pbo.max(0) as u32);
            }
        }
    }

    /// Reads the back buffer (`w x h`) into a free buffer, preserving touched GL bindings
    /// so it can run directly in the game's active OpenGL context.
    pub fn capture(&mut self, w: u32, h: u32) {
        if w == 0 || h == 0 || w > i32::MAX as u32 || h > i32::MAX as u32 {
            return;
        }
        let Some(bytes) = (w as usize)
            .checked_mul(h as usize)
            .and_then(|n| n.checked_mul(4))
            .filter(|&n| n <= isize::MAX as usize)
        else {
            return;
        };
        if matches!(self.backend, ReadbackBackend::Sync { .. }) {
            self.size = (w, h);
            let kind = self.kind();
            if !self.frames.wants(kind) {
                return;
            }
            let ReadbackBackend::Sync {
                scratch,
                format,
                bind_buffer,
                bind_framebuffer,
            } = &mut self.backend
            else {
                return;
            };
            let bind_buffer = *bind_buffer;
            let bind_framebuffer = *bind_framebuffer;
            if scratch.len() != bytes {
                scratch.resize(bytes, 0);
            }
            let core = &self.core;
            let mut prev_read_fbo = 0i32;
            let mut prev_pbo = 0i32;
            let mut prev_read_buf = -1i32;
            let mut prev_pack_swap = 0i32;
            let mut prev_pack_row = 0i32;
            let mut prev_pack_skip_rows = 0i32;
            let mut prev_pack_skip_px = 0i32;
            let mut prev_pack_align = 4i32;
            unsafe {
                if let Some(bind_framebuffer) = bind_framebuffer {
                    (core.get_integer)(READ_FRAMEBUFFER_BINDING, &mut prev_read_fbo);
                    if prev_read_fbo != 0 {
                        bind_framebuffer(READ_FRAMEBUFFER, 0);
                    }
                }
                if let Some(bind_buffer) = bind_buffer {
                    (core.get_integer)(PIXEL_PACK_BUFFER_BINDING, &mut prev_pbo);
                    if prev_pbo != 0 {
                        bind_buffer(PIXEL_PACK_BUFFER, 0);
                    }
                }
                (core.get_integer)(PACK_SWAP_BYTES, &mut prev_pack_swap);
                (core.get_integer)(PACK_ROW_LENGTH, &mut prev_pack_row);
                (core.get_integer)(PACK_SKIP_ROWS, &mut prev_pack_skip_rows);
                (core.get_integer)(PACK_SKIP_PIXELS, &mut prev_pack_skip_px);
                (core.get_integer)(PACK_ALIGNMENT, &mut prev_pack_align);
                if prev_pack_swap != 0 {
                    (core.pixel_storei)(PACK_SWAP_BYTES, 0);
                }
                if prev_pack_row != 0 {
                    (core.pixel_storei)(PACK_ROW_LENGTH, 0);
                }
                if prev_pack_skip_rows != 0 {
                    (core.pixel_storei)(PACK_SKIP_ROWS, 0);
                }
                if prev_pack_skip_px != 0 {
                    (core.pixel_storei)(PACK_SKIP_PIXELS, 0);
                }
                if prev_pack_align != 4 {
                    (core.pixel_storei)(PACK_ALIGNMENT, 4);
                }
                (core.get_integer)(READ_BUFFER, &mut prev_read_buf);
                if prev_read_buf != BACK as i32 {
                    (core.read_buffer)(BACK);
                }
                if *format == SyncFormat::Unprobed {
                    // Drain any pre-existing GL error once so the one-time GL_BGRA probe
                    // cannot be fooled by an unrelated error from earlier game rendering.
                    for _ in 0..16 {
                        if (core.get_error)() == GL_NO_ERROR {
                            break;
                        }
                    }
                    (core.read_pixels)(
                        0,
                        0,
                        w as i32,
                        h as i32,
                        GL_BGRA,
                        GL_UNSIGNED_BYTE,
                        scratch.as_mut_ptr() as usize,
                    );
                    if (core.get_error)() == GL_INVALID_ENUM {
                        *format = SyncFormat::Rgba;
                        (core.read_pixels)(
                            0,
                            0,
                            w as i32,
                            h as i32,
                            GL_RGBA,
                            GL_UNSIGNED_BYTE,
                            scratch.as_mut_ptr() as usize,
                        );
                    } else {
                        *format = SyncFormat::Bgra;
                    }
                } else {
                    let fmt = if *format == SyncFormat::Rgba {
                        GL_RGBA
                    } else {
                        GL_BGRA
                    };
                    (core.read_pixels)(
                        0,
                        0,
                        w as i32,
                        h as i32,
                        fmt,
                        GL_UNSIGNED_BYTE,
                        scratch.as_mut_ptr() as usize,
                    );
                }
                if prev_pack_align != 4 {
                    (core.pixel_storei)(PACK_ALIGNMENT, prev_pack_align);
                }
                if prev_pack_skip_px != 0 {
                    (core.pixel_storei)(PACK_SKIP_PIXELS, prev_pack_skip_px);
                }
                if prev_pack_skip_rows != 0 {
                    (core.pixel_storei)(PACK_SKIP_ROWS, prev_pack_skip_rows);
                }
                if prev_pack_row != 0 {
                    (core.pixel_storei)(PACK_ROW_LENGTH, prev_pack_row);
                }
                if prev_pack_swap != 0 {
                    (core.pixel_storei)(PACK_SWAP_BYTES, prev_pack_swap);
                }
                if prev_read_buf >= 0 && prev_read_buf != BACK as i32 {
                    (core.read_buffer)(prev_read_buf as u32);
                }
                if let Some(bind_buffer) = bind_buffer
                    && prev_pbo > 0
                {
                    bind_buffer(PIXEL_PACK_BUFFER, prev_pbo as u32);
                }
                if let Some(bind_framebuffer) = bind_framebuffer
                    && prev_read_fbo > 0
                {
                    bind_framebuffer(READ_FRAMEBUFFER, prev_read_fbo as u32);
                }
            }
            if *format == SyncFormat::Rgba {
                swizzle_rgba_to_bgra(scratch);
            }
            let row = w as usize * 4;
            unsafe {
                self.frames
                    .deliver_flipped(kind, scratch.as_ptr(), row, &mut self.rows);
            }
            return;
        }
        if self.size != (w, h)
            && let ReadbackBackend::Async { pbo, buffers, .. } = &mut self.backend
        {
            // Reads of the old size are let go.
            for b in buffers.iter_mut() {
                if b.1 != 0 {
                    unsafe { (pbo.delete_sync)(b.1) };
                    b.1 = 0;
                }
            }
            self.size = (w, h);
            let mut prev_pbo = 0i32;
            unsafe { (self.core.get_integer)(PIXEL_PACK_BUFFER_BINDING, &mut prev_pbo) };
            for b in buffers.iter() {
                unsafe {
                    (pbo.bind_buffer)(PIXEL_PACK_BUFFER, b.0);
                    (pbo.buffer_data)(PIXEL_PACK_BUFFER, bytes as isize, 0, STREAM_READ);
                }
            }
            unsafe { (pbo.bind_buffer)(PIXEL_PACK_BUFFER, prev_pbo.max(0) as u32) };
        }
        self.collect();
        let kind = self.kind();
        let ReadbackBackend::Async { pbo, buffers, next } = &mut self.backend else {
            return;
        };
        let Some(i) = (0..2).find(|&i| buffers[i].1 == 0) else {
            return;
        };
        if !self.frames.wants(kind) {
            return;
        }
        let core = &self.core;
        let mut prev_read_fbo = 0i32;
        let mut prev_read_buf = -1i32;
        let mut prev_pbo = 0i32;
        let mut prev_pack_swap = 0i32;
        let mut prev_pack_row = 0i32;
        let mut prev_pack_skip_rows = 0i32;
        let mut prev_pack_skip_px = 0i32;
        let mut prev_pack_align = 4i32;
        unsafe {
            (core.get_integer)(READ_FRAMEBUFFER_BINDING, &mut prev_read_fbo);
            (core.get_integer)(PIXEL_PACK_BUFFER_BINDING, &mut prev_pbo);
            (core.get_integer)(PACK_SWAP_BYTES, &mut prev_pack_swap);
            (core.get_integer)(PACK_ROW_LENGTH, &mut prev_pack_row);
            (core.get_integer)(PACK_SKIP_ROWS, &mut prev_pack_skip_rows);
            (core.get_integer)(PACK_SKIP_PIXELS, &mut prev_pack_skip_px);
            (core.get_integer)(PACK_ALIGNMENT, &mut prev_pack_align);
            if prev_pack_swap != 0 {
                (core.pixel_storei)(PACK_SWAP_BYTES, 0);
            }
            if prev_pack_row != 0 {
                (core.pixel_storei)(PACK_ROW_LENGTH, 0);
            }
            if prev_pack_skip_rows != 0 {
                (core.pixel_storei)(PACK_SKIP_ROWS, 0);
            }
            if prev_pack_skip_px != 0 {
                (core.pixel_storei)(PACK_SKIP_PIXELS, 0);
            }
            if prev_pack_align != 4 {
                (core.pixel_storei)(PACK_ALIGNMENT, 4);
            }
            if prev_read_fbo != 0 {
                (pbo.bind_framebuffer)(READ_FRAMEBUFFER, 0);
            }
            (core.get_integer)(READ_BUFFER, &mut prev_read_buf);
            if prev_read_buf != BACK as i32 {
                (core.read_buffer)(BACK);
            }
            (pbo.bind_buffer)(PIXEL_PACK_BUFFER, buffers[i].0);
            (core.read_pixels)(0, 0, w as i32, h as i32, GL_BGRA, GL_UNSIGNED_BYTE, 0);
            (pbo.bind_buffer)(PIXEL_PACK_BUFFER, prev_pbo.max(0) as u32);
            if prev_pack_align != 4 {
                (core.pixel_storei)(PACK_ALIGNMENT, prev_pack_align);
            }
            if prev_pack_skip_px != 0 {
                (core.pixel_storei)(PACK_SKIP_PIXELS, prev_pack_skip_px);
            }
            if prev_pack_skip_rows != 0 {
                (core.pixel_storei)(PACK_SKIP_ROWS, prev_pack_skip_rows);
            }
            if prev_pack_row != 0 {
                (core.pixel_storei)(PACK_ROW_LENGTH, prev_pack_row);
            }
            if prev_pack_swap != 0 {
                (core.pixel_storei)(PACK_SWAP_BYTES, prev_pack_swap);
            }
            if prev_read_buf >= 0 && prev_read_buf != BACK as i32 {
                (core.read_buffer)(prev_read_buf as u32);
            }
            if prev_read_fbo != 0 {
                (pbo.bind_framebuffer)(READ_FRAMEBUFFER, prev_read_fbo.max(0) as u32);
            }
            let sync = (pbo.fence)(SYNC_GPU_COMMANDS_COMPLETE, 0);
            (core.flush)();
            *next += 1;
            buffers[i] = (buffers[i].0, sync, *next);
        }
    }
}

impl Drop for GlReadback {
    fn drop(&mut self) {
        if self.gl_gone {
            return;
        }
        if let ReadbackBackend::Async { pbo, buffers, .. } = &self.backend {
            for b in buffers {
                unsafe {
                    if b.1 != 0 {
                        (pbo.delete_sync)(b.1);
                    }
                    (pbo.delete_buffers)(1, &b.0);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use peerparty_base::com::ComPtr;
    use peerparty_base::com::d3d11::{ID3D11Device, ID3D11DeviceContext};

    use super::super::super::capture;
    use super::super::com;

    /// PIXELFORMATDESCRIPTOR.
    #[repr(C)]
    #[derive(Default)]
    struct Pfd {
        size: u16,
        version: u16,
        flags: u32,
        pixel_type: u8,
        color_bits: u8,
        rest: [u8; 22],
        layer_type: u8,
        reserved: u8,
        masks: [u32; 3],
    }

    /// A hidden window's OpenGL back buffer cleared magenta, copied as a `SwapBuffers`
    /// copies it (skipped where the driver can't share textures with Direct3D): it arrives
    /// in the published slot's Direct3D 11 texture, top row first.
    #[test]
    fn opengl_frames_reach_a_d3d11_device() {
        let _turn = capture::tests::scoped_capture_test();
        let win = com::HiddenWindow::new().unwrap();
        let dc = unsafe { windows_sys::Win32::Graphics::Gdi::GetDC(win.0) } as usize;
        let gdi = com::load("gdi32.dll");
        type Choose = unsafe extern "system" fn(usize, *const Pfd) -> i32;
        type SetFormat = unsafe extern "system" fn(usize, i32, *const Pfd) -> i32;
        let choose: Choose =
            unsafe { std::mem::transmute(com::proc(gdi, c"ChoosePixelFormat").unwrap()) };
        let set: SetFormat =
            unsafe { std::mem::transmute(com::proc(gdi, c"SetPixelFormat").unwrap()) };
        let mut pfd = Pfd {
            size: std::mem::size_of::<Pfd>() as u16,
            version: 1,
            flags: 0x4 | 0x20 | 0x1,
            pixel_type: 0,
            color_bits: 32,
            ..Default::default()
        };
        pfd.rest[14] = 24; // depth bits
        let format = unsafe { choose(dc, &pfd) };
        assert!(format > 0 && unsafe { set(dc, format, &pfd) } != 0);
        let gl = com::load("opengl32.dll");
        type Create = unsafe extern "system" fn(usize) -> usize;
        type MakeCurrent = unsafe extern "system" fn(usize, usize) -> i32;
        type Delete = unsafe extern "system" fn(usize) -> i32;
        let create: Create =
            unsafe { std::mem::transmute(com::proc(gl, c"wglCreateContext").unwrap()) };
        let make_current: MakeCurrent =
            unsafe { std::mem::transmute(com::proc(gl, c"wglMakeCurrent").unwrap()) };
        let delete_ctx: Delete =
            unsafe { std::mem::transmute(com::proc(gl, c"wglDeleteContext").unwrap()) };
        let game = unsafe { create(dc) };
        if game == 0 || unsafe { make_current(dc, game) } == 0 {
            eprintln!("no usable WGL context: skipped");
            if game != 0 {
                unsafe { delete_ctx(game) };
            }
            unsafe { windows_sys::Win32::Graphics::Gdi::ReleaseDC(win.0, dc as _) };
            return;
        }
        if super::fns().is_none() {
            eprintln!("no WGL_NV_DX_interop2: skipped");
            unsafe {
                make_current(0, 0);
                delete_ctx(game);
                windows_sys::Win32::Graphics::Gdi::ReleaseDC(win.0, dc as _);
            }
            return;
        }
        type ClearColor = unsafe extern "system" fn(f32, f32, f32, f32);
        type Clear = unsafe extern "system" fn(u32);
        type Scissor = unsafe extern "system" fn(i32, i32, i32, i32);
        type Enable = unsafe extern "system" fn(u32);
        type Finish = unsafe extern "system" fn();
        let clear_color: ClearColor =
            unsafe { std::mem::transmute(com::proc(gl, c"glClearColor").unwrap()) };
        let clear: Clear = unsafe { std::mem::transmute(com::proc(gl, c"glClear").unwrap()) };
        let scissor: Scissor = unsafe { std::mem::transmute(com::proc(gl, c"glScissor").unwrap()) };
        let enable: Enable = unsafe { std::mem::transmute(com::proc(gl, c"glEnable").unwrap()) };
        let disable: Enable = unsafe { std::mem::transmute(com::proc(gl, c"glDisable").unwrap()) };
        let finish: Finish = unsafe { std::mem::transmute(com::proc(gl, c"glFinish").unwrap()) };
        let (w, h) = (64u32, 64u32);
        unsafe {
            clear_color(1.0, 0.0, 1.0, 1.0);
            clear(0x4000);
            // The top quarter (OpenGL's rows count from the bottom) blue.
            enable(0x0C11);
            scissor(0, 48, 64, 16);
            clear_color(0.0, 0.0, 1.0, 1.0);
            clear(0x4000);
            disable(0x0C11);
            finish();
        }
        let (_map, name) = capture::tests::session_ring();
        capture::configure(true, Some(&name), None);
        copy_only(dc);
        let p = capture::published().expect("published");
        let all = crate::sys::lock(&super::super::STATE.ctx);
        let cap = all
            .iter()
            .find(|c| c.dc == dc)
            .and_then(|c| c.capture.as_ref())
            .and_then(|c| c.as_ref())
            .expect("a capture");
        let ring = cap.ring.as_ref().unwrap();
        assert_eq!((ring.width, ring.height), (w, h), "the client area's size");
        let (other_raw, octx_raw) = capture::private_device(None).unwrap();
        let other = unsafe { ComPtr::<ID3D11Device>::from_raw(other_raw) }.unwrap();
        let octx = unsafe { ComPtr::<ID3D11DeviceContext>::from_raw(octx_raw) }.unwrap();
        let dev1 = other.query::<com::ID3D11Device1>().unwrap();
        let tex = com::D3d11Device1Ext::open_shared_texture_2d(&dev1, ring.handle(p.slot))
            .expect("OpenSharedResource1");
        let px = super::super::super::d3d11::read_pixels(
            other.as_raw(),
            octx.as_raw(),
            tex.as_raw(),
            w,
            h,
        );
        assert_eq!(
            px[(w / 2) as usize] & 0x00ff_ffff,
            0x0000ff,
            "the top row is the top: blue"
        );
        assert_eq!(
            px[(h / 2 * w + w / 2) as usize] & 0x00ff_ffff,
            0xff00ff,
            "magenta below"
        );
        drop(all);
        capture::configure(false, None, None);

        // Asked for pixels: read back, a frame later, into the pixel file, top row first.
        let (ring, dir) = capture::tests::session_ring_file();
        capture::configure_as(true, Some(&ring), None, None, true);
        let start = std::time::Instant::now();
        let p = loop {
            copy_only(dc);
            if let Some(p) = capture::published() {
                break p;
            }
            assert!(start.elapsed().as_secs() < 5, "read back within 5 s");
            std::thread::sleep(std::time::Duration::from_millis(2));
        };
        let bytes = capture::tests::pixel_slot(
            &dir.0,
            p.slot,
            peerparty_protocol::frame_ring::slot_bytes(w * 4, h).unwrap(),
            (w * h * 4) as usize,
        );
        let at =
            |x: u32, y: u32| &bytes[((y * w + x) * 4) as usize..((y * w + x) * 4 + 3) as usize];
        assert_eq!(
            at(w / 2, 0),
            &[0xff, 0, 0],
            "the top row is the top: blue (BGRA)"
        );
        assert_eq!(at(w / 2, h / 2), &[0xff, 0, 0xff], "magenta below");
        capture::configure(false, None, None);
        unsafe {
            make_current(0, 0);
            delete_ctx(game);
            windows_sys::Win32::Graphics::Gdi::ReleaseDC(win.0, dc as _);
        }
    }

    /// A swap's copy for the session, without the overlay (another test in this process
    /// may have one attached, which would be drawn into the frame first).
    fn copy_only(dc: usize) {
        let _ =
            super::super::swap_turn(dc, super::super::client_size(dc), None, true, false, false);
    }

    type MakeCurrent = unsafe extern "system" fn(usize, usize) -> i32;

    fn make_current() -> MakeCurrent {
        unsafe {
            std::mem::transmute(com::proc(com::load("opengl32.dll"), c"wglMakeCurrent").unwrap())
        }
    }

    /// A hidden window with pixel format `format` (0: a plain double-buffered RGBA one),
    /// its device context, and a game context current on it.
    fn gl_window(format: i32) -> Option<(com::HiddenWindow, usize, usize)> {
        let win = com::HiddenWindow::new()?;
        let dc = unsafe { windows_sys::Win32::Graphics::Gdi::GetDC(win.0) } as usize;
        let gdi = com::load("gdi32.dll");
        type Choose = unsafe extern "system" fn(usize, *const Pfd) -> i32;
        type Describe = unsafe extern "system" fn(usize, i32, u32, *mut Pfd) -> i32;
        type SetFormat = unsafe extern "system" fn(usize, i32, *const Pfd) -> i32;
        let choose: Choose = unsafe { std::mem::transmute(com::proc(gdi, c"ChoosePixelFormat")?) };
        let describe: Describe =
            unsafe { std::mem::transmute(com::proc(gdi, c"DescribePixelFormat")?) };
        let set: SetFormat = unsafe { std::mem::transmute(com::proc(gdi, c"SetPixelFormat")?) };
        let mut pfd = Pfd {
            size: std::mem::size_of::<Pfd>() as u16,
            version: 1,
            flags: 0x4 | 0x20 | 0x1,
            pixel_type: 0,
            color_bits: 32,
            ..Default::default()
        };
        pfd.rest[14] = 24; // depth bits
        let format = if format != 0 {
            format
        } else {
            unsafe { choose(dc, &pfd) }
        };
        if format <= 0 {
            return None;
        }
        unsafe { describe(dc, format, std::mem::size_of::<Pfd>() as u32, &mut pfd) };
        if unsafe { set(dc, format, &pfd) } == 0 {
            return None;
        }
        type Create = unsafe extern "system" fn(usize) -> usize;
        let create: Create = unsafe {
            std::mem::transmute(com::proc(com::load("opengl32.dll"), c"wglCreateContext")?)
        };
        let ctx = unsafe { create(dc) };
        (ctx != 0 && unsafe { make_current()(dc, ctx) } != 0).then_some((win, dc, ctx))
    }

    /// Clears the back buffer magenta with its top quarter blue (OpenGL's rows count from
    /// the bottom), the game's context current.
    fn paint(w: i32, h: i32) {
        let gl = com::load("opengl32.dll");
        type ClearColor = unsafe extern "system" fn(f32, f32, f32, f32);
        type Clear = unsafe extern "system" fn(u32);
        type Scissor = unsafe extern "system" fn(i32, i32, i32, i32);
        type Enable = unsafe extern "system" fn(u32);
        type Finish = unsafe extern "system" fn();
        let clear_color: ClearColor =
            unsafe { std::mem::transmute(com::proc(gl, c"glClearColor").unwrap()) };
        let clear: Clear = unsafe { std::mem::transmute(com::proc(gl, c"glClear").unwrap()) };
        let scissor: Scissor = unsafe { std::mem::transmute(com::proc(gl, c"glScissor").unwrap()) };
        let enable: Enable = unsafe { std::mem::transmute(com::proc(gl, c"glEnable").unwrap()) };
        let disable: Enable = unsafe { std::mem::transmute(com::proc(gl, c"glDisable").unwrap()) };
        let finish: Finish = unsafe { std::mem::transmute(com::proc(gl, c"glFinish").unwrap()) };
        unsafe {
            clear_color(1.0, 0.0, 1.0, 1.0);
            clear(0x4000);
            enable(0x0C11);
            scissor(0, h * 3 / 4, w, h / 4);
            clear_color(0.0, 0.0, 1.0, 1.0);
            clear(0x4000);
            disable(0x0C11);
            finish();
        }
    }

    /// A back buffer with 4 samples a pixel (skipped where the driver has no such pixel
    /// format or can't share textures): it can't be resolved by the flipping blit, so it's
    /// resolved first; the frame arrives whole and top row first.
    #[test]
    fn multisampled_opengl_frames_are_resolved_first() {
        let _turn = capture::tests::scoped_capture_test();
        let Some((_plain, _, _)) = gl_window(0) else {
            return;
        };
        type GetProc = unsafe extern "system" fn(*const u8) -> usize;
        let get: GetProc = unsafe {
            std::mem::transmute(com::proc(com::load("opengl32.dll"), c"wglGetProcAddress").unwrap())
        };
        let p = unsafe { get(c"wglChoosePixelFormatARB".as_ptr().cast()) };
        if p <= 3 || p == usize::MAX || super::fns().is_none() {
            eprintln!("no wglChoosePixelFormatARB or no WGL_NV_DX_interop2: skipped");
            unsafe { make_current()(0, 0) };
            return;
        }
        type ChooseArb = unsafe extern "system" fn(
            usize,
            *const i32,
            *const f32,
            u32,
            *mut i32,
            *mut u32,
        ) -> i32;
        let choose: ChooseArb = unsafe { std::mem::transmute(p) };
        // Window, OpenGL, double-buffered, RGBA, 32 colour bits, 8 alpha, 24 depth, 4 samples.
        let attribs = [
            0x2001, 1, 0x2010, 1, 0x2011, 1, 0x2013, 0x202B, 0x2014, 32, 0x201B, 8, 0x2022, 24,
            0x2041, 1, 0x2042, 4, 0,
        ];
        let probe = com::HiddenWindow::new().unwrap();
        let pdc = unsafe { windows_sys::Win32::Graphics::Gdi::GetDC(probe.0) } as usize;
        let (mut format, mut n) = (0i32, 0u32);
        if unsafe {
            choose(
                pdc,
                attribs.as_ptr(),
                std::ptr::null(),
                1,
                &mut format,
                &mut n,
            )
        } == 0
            || n == 0
        {
            eprintln!("no multisampled pixel format: skipped");
            unsafe { make_current()(0, 0) };
            return;
        }
        let Some((win, dc, _game)) = gl_window(format) else {
            panic!("a multisampled window")
        };
        let (w, h) = (64u32, 64u32);
        paint(w as i32, h as i32);
        let (_map, name) = capture::tests::session_ring();
        capture::configure(true, Some(&name), None);
        copy_only(dc);
        let p = capture::published().expect("published");
        let all = crate::sys::lock(&super::super::STATE.ctx);
        let cap = all
            .iter()
            .find(|c| c.hwnd == win.0 as usize)
            .and_then(|c| c.capture.as_ref())
            .and_then(|c| c.as_ref())
            .expect("shared textures");
        assert!(
            cap.resolve.is_some(),
            "resolved through a texture of its own"
        );
        let handle = cap.ring.as_ref().unwrap().handle(p.slot);
        drop(all);
        let (other_raw, octx_raw) = capture::private_device(None).unwrap();
        let other = unsafe { ComPtr::<ID3D11Device>::from_raw(other_raw) }.unwrap();
        let octx = unsafe { ComPtr::<ID3D11DeviceContext>::from_raw(octx_raw) }.unwrap();
        let dev1 = other.query::<com::ID3D11Device1>().unwrap();
        let tex = com::D3d11Device1Ext::open_shared_texture_2d(&dev1, handle)
            .expect("OpenSharedResource1");
        let px = super::super::super::d3d11::read_pixels(
            other.as_raw(),
            octx.as_raw(),
            tex.as_raw(),
            w,
            h,
        );
        assert_eq!(
            px[(w / 2) as usize] & 0x00ff_ffff,
            0x0000ff,
            "the top row is the top: blue"
        );
        assert_eq!(
            px[(h / 2 * w + w / 2) as usize] & 0x00ff_ffff,
            0xff00ff,
            "magenta below"
        );
        capture::configure(false, None, None);
        unsafe { make_current()(0, 0) };
    }

    /// PeerParty's context is the window's, whatever device context a swap comes with, and
    /// goes when the window does.
    #[test]
    fn opengl_contexts_follow_windows() {
        let _turn = capture::tests::scoped_capture_test();
        let Some((a, dc_a, _)) = gl_window(0) else {
            return;
        };
        let (_map, name) = capture::tests::session_ring();
        capture::configure(true, Some(&name), None);
        let hwnd_a = a.0 as usize;
        let of = |hwnd: usize| {
            crate::sys::lock(&super::super::STATE.ctx)
                .iter()
                .filter(|c| c.hwnd == hwnd)
                .count()
        };
        copy_only(dc_a);
        let dc_a2 = unsafe { windows_sys::Win32::Graphics::Gdi::GetDC(a.0) } as usize;
        copy_only(dc_a2);
        assert_eq!(of(hwnd_a), 1, "one context for the window");
        assert!(
            crate::sys::lock(&super::super::STATE.ctx)
                .iter()
                .any(|c| c.hwnd == hwnd_a && c.dc == dc_a2),
            "made current on the latest device context"
        );
        let Some((b, dc_b, _)) = gl_window(0) else {
            panic!("a second window")
        };
        drop(a);
        copy_only(dc_b);
        assert_eq!(of(hwnd_a), 0, "the gone window's context went");
        assert_eq!(of(b.0 as usize), 1);
        capture::configure(false, None, None);
        unsafe { make_current()(0, 0) };
    }

    /// Forces the staging `CopyResource` fallback path even on drivers that support
    /// direct NT-shared interop, verifying both capture paths deliver identical pixels
    /// into the published D3D11 ring slot.
    #[test]
    fn opengl_staging_fallback_reaches_a_d3d11_device() {
        let _turn = capture::tests::scoped_capture_test();
        let Some((win, dc, _game)) = gl_window(0) else {
            return;
        };
        if super::fns().is_none() {
            eprintln!("no WGL_NV_DX_interop2: skipped");
            unsafe { make_current()(0, 0) };
            return;
        }
        let (w, h) = (64u32, 64u32);
        paint(w as i32, h as i32);
        let (_map, name) = capture::tests::session_ring();
        capture::configure(true, Some(&name), None);
        // First capture creates the context & GlCapture (default direct-or-fallback path).
        copy_only(dc);
        {
            let mut all = crate::sys::lock(&super::super::STATE.ctx);
            let cap = all
                .iter_mut()
                .find(|c| c.hwnd == win.0 as usize)
                .and_then(|c| c.capture.as_mut())
                .and_then(|c| c.as_mut())
                .expect("a capture");
            cap.force_staging = true;
            cap.made_for = (0, 0, 0);
        }
        // Re-paint and capture through the forced staging CopyResource fallback.
        paint(w as i32, h as i32);
        copy_only(dc);
        let p = capture::published().expect("published");
        let all = crate::sys::lock(&super::super::STATE.ctx);
        let cap = all
            .iter()
            .find(|c| c.hwnd == win.0 as usize)
            .and_then(|c| c.capture.as_ref())
            .and_then(|c| c.as_ref())
            .expect("a capture");
        assert!(
            matches!(cap.target, Some(super::Target::Staging { .. })),
            "forced staging fallback active"
        );
        let ring = cap.ring.as_ref().unwrap();
        assert_eq!(
            p.generation, ring.generation,
            "published from the staging ring"
        );
        let handle = ring.handle(p.slot);
        drop(all);
        let (other_raw, octx_raw) = capture::private_device(None).unwrap();
        let other = unsafe { ComPtr::<ID3D11Device>::from_raw(other_raw) }.unwrap();
        let octx = unsafe { ComPtr::<ID3D11DeviceContext>::from_raw(octx_raw) }.unwrap();
        let dev1 = other.query::<com::ID3D11Device1>().unwrap();
        let tex = com::D3d11Device1Ext::open_shared_texture_2d(&dev1, handle)
            .expect("OpenSharedResource1");
        let px = super::super::super::d3d11::read_pixels(
            other.as_raw(),
            octx.as_raw(),
            tex.as_raw(),
            w,
            h,
        );
        assert_eq!(
            px[(w / 2) as usize] & 0x00ff_ffff,
            0x0000ff,
            "staging top row is blue"
        );
        assert_eq!(
            px[(h / 2 * w + w / 2) as usize] & 0x00ff_ffff,
            0xff00ff,
            "staging bottom is magenta"
        );
        capture::configure(false, None, None);
        unsafe { make_current()(0, 0) };
    }

    #[test]
    fn gl_capture_pick_or_outcome_fails_on_device_removal() {
        assert_eq!(
            super::GlCapture::pick_or_outcome(true, None),
            Err(super::CaptureOutcome::Failed)
        );
        assert_eq!(
            super::GlCapture::pick_or_outcome(true, Some(1)),
            Err(super::CaptureOutcome::Failed)
        );
        assert_eq!(
            super::GlCapture::pick_or_outcome(false, None),
            Err(super::CaptureOutcome::Skipped)
        );
        assert_eq!(super::GlCapture::pick_or_outcome(false, Some(2)), Ok(2));
    }
}
