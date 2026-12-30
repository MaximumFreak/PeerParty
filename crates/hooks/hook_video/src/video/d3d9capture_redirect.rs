//! Direct3D 9On12 upgrade, module-unload cleanup, and early-redirect guard helpers.

use std::sync::atomic::Ordering;

use super::STATE;
use super::com;
use crate::log;

pub(super) type Create9On12 = unsafe extern "system" fn(u32, *const D3d9On12Args, u32) -> usize;

/// `D3D9ON12_ARGS` (`d3d9on12.h`).
#[repr(C)]
pub(super) struct D3d9On12Args {
    pub(super) enable_9on12: i32,
    pub(super) d3d12_device: usize,
    pub(super) queues: [usize; 2],
    pub(super) num_queues: u32,
    pub(super) node_mask: u32,
}

/// Whether plain `Direct3DCreate9` should be upgraded to Windows' built-in Direct3D 9On12
/// for zero-copy GPU capture in split screen.
fn want_d3d9on12() -> bool {
    !crate::sys::wine::is_wine()
        && !super::super::super::capture::pixels()
        && STATE.dxvk_path.get().is_none()
        && peerparty_protocol::env::env_bool(peerparty_protocol::env::D3D9ON12) != Some(false)
}

pub(super) fn create9_on12(version: u32) -> usize {
    if !want_d3d9on12() {
        return 0;
    }
    let m = STATE.system_d3d9.load(Ordering::Acquire) as windows_sys::Win32::Foundation::HMODULE;
    if m.is_null() {
        return 0;
    }
    let Some(p) = com::proc(m, c"Direct3DCreate9On12") else {
        if !STATE.told_on12_missing.swap(true, Ordering::Relaxed) {
            log!(
                "video: Direct3DCreate9On12 not exported by d3d9.dll; falling back to plain Direct3D 9"
            );
        }
        return 0;
    };
    // SAFETY: `Direct3DCreate9On12` export from system `d3d9.dll` matches `Create9On12`.
    let f: Create9On12 = unsafe { std::mem::transmute(p) };
    let args = D3d9On12Args {
        enable_9on12: 1,
        d3d12_device: 0,
        queues: [0, 0],
        num_queues: 0,
        node_mask: 0,
    };
    // SAFETY: `args` is a valid initialized `D3D9ON12_ARGS` struct of length 1 for the call.
    let d3d = unsafe { f(version, &args, 1) };
    if d3d != 0 {
        if !STATE.told_on12_active.swap(true, Ordering::Relaxed) {
            log!(
                "video: plain Direct3D 9 uses Windows' built-in Direct3D 9On12 for zero-copy split-screen frames (set PEERPARTY_D3D9ON12=0 to disable)"
            );
        }
    } else if !STATE.told_on12_failed.swap(true, Ordering::Relaxed) {
        log!("video: Direct3DCreate9On12 returned NULL; falling back to plain Direct3D 9");
    }
    d3d
}

/// Clears the cached `d3d9.dll` handle if the unloaded module matches it so
/// `create9_on12` never queries an unloaded `HMODULE`.
pub(in crate::video) fn module_unloaded(base: usize) {
    if base == 0 {
        return;
    }
    if STATE
        .system_d3d9
        .compare_exchange(base, 0, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
    {
        log!("video: d3d9.dll unloaded (base {base:#x}); cleared cached module handle");
    }
}

pub(super) struct RedirectingGuard;

impl RedirectingGuard {
    pub(super) fn enter() -> Self {
        STATE.redirecting.fetch_add(1, Ordering::AcqRel);
        Self
    }
}

impl Drop for RedirectingGuard {
    fn drop(&mut self) {
        STATE.redirecting.fetch_sub(1, Ordering::Release);
    }
}
