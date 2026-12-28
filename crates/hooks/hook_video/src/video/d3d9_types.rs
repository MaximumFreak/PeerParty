//! Shared Direct3D 9 types, constants, and validation helpers.

#[repr(C)]
pub(super) struct PresentParameters {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) format: u32,
    pub(super) count: u32,
    pub(super) multisample: u32,
    pub(super) quality: u32,
    pub(super) swap_effect: u32,
    pub(super) window: usize,
    pub(super) windowed: i32,
    pub(super) auto_depth: i32,
    pub(super) depth_format: u32,
    pub(super) flags: u32,
    pub(super) refresh: u32,
    pub(super) interval: u32,
}

/// D3DCREATE_FPU_PRESERVE | D3DCREATE_SOFTWARE_VERTEXPROCESSING | D3DCREATE_NOWINDOWCHANGES:
/// the throwaway device may run on the game's thread (before its first Direct3DCreate9 in
/// split screen) or mid-session behind an active exclusive-fullscreen D3D9 device, so it
/// must never switch the calling thread's x87 FPU to 24-bit single precision or let
/// Direct3D 9 touch window/focus state.
pub(super) const THROWAWAY_BEHAVIOR: u32 = 0x02 | 0x20 | 0x0800;

/// Probe device types in order: `D3DDEVTYPE_NULLREF` (4) first so mid-session vtable
/// discovery never opens a second WDDM `HAL` device behind an active exclusive-fullscreen
/// device, falling back to `D3DDEVTYPE_HAL` (1) only if a wrapper/driver rejects `NULLREF`.
pub(super) const THROWAWAY_DEVTYPES: [u32; 2] = [4, 1];

pub(super) fn valid_locked_pitch(bits: *const u8, pitch: i32, width: u32) -> Option<usize> {
    if bits.is_null() || pitch <= 0 {
        return None;
    }
    let row_bytes = (width as usize).checked_mul(4)?;
    let pitch = pitch as usize;
    (pitch >= row_bytes).then_some(pitch)
}
