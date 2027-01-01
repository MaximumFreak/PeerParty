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

use peerparty_base::com::ComPtr;
use peerparty_base::com::d3d11::{ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D};
use peerparty_protocol::frame_ring::SLOTS;

use super::super::capture::{D3d11Ring, private_device};
use crate::log;

#[path = "glcapture_gl.rs"]
mod glcapture_gl;
#[path = "glcapture_readback.rs"]
mod glcapture_readback;
pub use glcapture_readback::GlReadback;

use glcapture_gl::{
    BACK, BlitStateGuard, COLOR_ATTACHMENT0, COLOR_BUFFER_BIT, DEVICE_LUID_EXT, DRAW_FRAMEBUFFER,
    DRAW_FRAMEBUFFER_BINDING, EnsureStateGuard, FRAMEBUFFER_COMPLETE, Fns, NEAREST,
    READ_FRAMEBUFFER, TEXTURE_2D, attach_slot_fbos, create_staging, fns, multisampled_format,
    try_register_direct,
};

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

    #[cfg(test)]
    fn allow_direct(&self) -> bool {
        !self.force_staging
    }

    #[cfg(not(test))]
    fn allow_direct(&self) -> bool {
        true
    }

    fn attach_fbos(&self) -> bool {
        let pairs: [(u32, u32, usize); SLOTS] = match self.target.as_ref() {
            Some(Target::Direct(slots)) => std::array::from_fn(|i| {
                let fbo = self.fbos.get(i).copied().unwrap_or(0);
                let (tex, obj) = slots.get(i).copied().unwrap_or((0, 0));
                (fbo, tex, obj)
            }),
            Some(Target::Staging { pair, .. }) => std::array::from_fn(|i| {
                let fbo = self.fbos.get(i).copied().unwrap_or(0);
                let (tex, obj) = pair.get(i).map_or((0, 0), |(_, tex, obj)| (*tex, *obj));
                (fbo, tex, obj)
            }),
            None => return false,
        };
        let count = match self.target.as_ref() {
            Some(Target::Direct(_)) => SLOTS,
            Some(Target::Staging { .. }) => 2,
            None => 0,
        };
        pairs
            .get(..count)
            .is_some_and(|p| attach_slot_fbos(&self.fns, self.interop, p))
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
        if let Some(format) = multisampled_format(&self.fns) {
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
        let target = if allow_direct
            && let Some(slots) = try_register_direct(&self.fns, self.interop, &ring)
        {
            log!(
                "video: OpenGL capture registered D3D11 ring textures directly via WGL_NV_DX_interop2 (zero extra GPU copy)"
            );
            Target::Direct(slots)
        } else if let Some(pair) = create_staging(&self.fns, &self.device, self.interop, w, h) {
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
        self.fbo_attached = self.attach_fbos();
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
                let (Some(&(tex, obj)), Some(&fbo)) = (slots.get(slot), self.fbos.get(slot)) else {
                    return CaptureOutcome::Failed;
                };
                (tex, obj, fbo, slot, None)
            }
            Some(Target::Staging { pair, idx }) => {
                let cur = *idx;
                *idx = (cur + 1) & 1;
                let (Some(&(_, tex, obj)), Some(&fbo)) = (pair.get(cur), self.fbos.get(cur)) else {
                    return CaptureOutcome::Failed;
                };
                (tex, obj, fbo, cur, Some(cur))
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
            if ok && self.resolve.is_some() {
                guard.mark_read_fbo_changed();
            }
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
                && let (Some(dst), Some((src, _, _))) = (r.textures.get(slot), pair.get(cur))
            {
                r.ctx.copy_resource(dst, src);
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
