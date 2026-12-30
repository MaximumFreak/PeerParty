//! Direct3D 9 throwaway-device vtable discovery and detour installation.

use peerparty_base::com::ComPtr;

use super::com::{self, HiddenWindow};
use super::d3d9_com::{Direct3D9ExExt, Direct3D9Ext, Direct3DDevice9Ext, IDirect3D9, IDirect3D9Ex};
use super::d3d9_types::{PresentParameters, THROWAWAY_BEHAVIOR, THROWAWAY_DEVTYPES};
use super::{d3d9capture, d3d9modes};
use crate::log;
use crate::sys::detour::{Armed, DetourSlot};

/// Saves and restores the calling thread's x87 FPU control word around throwaway D3D9
/// device creation on x86, in case a driver or wrapper alters FPU precision despite
/// `D3DCREATE_FPU_PRESERVE`.
#[cfg(target_arch = "x86")]
pub(super) struct FpuGuard(u16);

#[cfg(target_arch = "x86")]
impl FpuGuard {
    pub(super) fn enter() -> Self {
        let mut cw: u16 = 0;
        // SAFETY: `fnstcw` writes the calling thread's 16-bit x87 control word to the
        // valid, aligned stack local `cw`.
        unsafe {
            core::arch::asm!("fnstcw [{}]", in(reg) &mut cw, options(nostack, preserves_flags));
        }
        Self(cw)
    }
}

#[cfg(target_arch = "x86")]
impl Drop for FpuGuard {
    fn drop(&mut self) {
        // SAFETY: `self.0` was captured by `fnstcw` on this thread in `FpuGuard::enter`.
        unsafe {
            core::arch::asm!("fldcw [{}]", in(reg) &self.0, options(nostack, preserves_flags));
        }
    }
}

pub(super) fn install(want_split: bool, mut arm_fn: impl FnMut(usize, &str) -> usize) -> bool {
    let m = com::module("d3d9.dll");
    if m.is_null() {
        return false;
    }
    let _early = d3d9capture::enter_early();
    #[cfg(target_arch = "x86")]
    let _fpu = FpuGuard::enter();
    let Some(win) = HiddenWindow::new() else {
        return false;
    };
    let pp = PresentParameters {
        width: 64,
        height: 64,
        format: 0,
        count: 1,
        multisample: 0,
        quality: 0,
        swap_effect: 1, // DISCARD
        window: win.0 as usize,
        windowed: 1,
        auto_depth: 0,
        depth_format: 0,
        flags: 0,
        refresh: 0,
        interval: 0x8000_0000, // IMMEDIATE
    };
    let mut addrs: Vec<(usize, &str)> = Vec::new();
    let mut modes = 0;
    if let Some(f) = com::proc(m, c"Direct3DCreate9") {
        // SAFETY: `Direct3DCreate9` has signature `extern "system" fn(u32) -> *mut IDirect3D9`.
        let create: unsafe extern "system" fn(u32) -> usize = unsafe { std::mem::transmute(f) };
        // SAFETY: `create(32)` returns an owned `IDirect3D9` COM pointer or null.
        if let Some(d3d) = unsafe { ComPtr::<IDirect3D9>::from_raw(create(32)) } {
            if let Some(dev) = THROWAWAY_DEVTYPES.into_iter().find_map(|kind| {
                d3d.create_device(0, kind, win.0 as usize, THROWAWAY_BEHAVIOR, &pp)
            }) {
                addrs.push((com::hook_slot(dev.as_raw(), 17), "Present"));
                addrs.push((com::hook_slot(dev.as_raw(), 16), "Reset"));
                // IDirect3DDevice9::GetSwapChain (14): its Present (slot 3).
                if let Some(sc) = dev.get_swap_chain(0) {
                    addrs.push((com::hook_slot(sc.as_raw(), 3), "SwapChain Present"));
                }
            }
            if want_split {
                addrs.push((com::hook_slot(d3d.as_raw(), 16), "CreateDevice"));
                modes += d3d9modes::install(d3d.as_raw(), false);
            }
        }
    }
    if let Some(f) = com::proc(m, c"Direct3DCreate9Ex") {
        // SAFETY: `Direct3DCreate9Ex` has signature `extern "system" fn(u32, *mut *mut IDirect3D9Ex) -> i32`.
        let create: unsafe extern "system" fn(u32, *mut usize) -> i32 =
            unsafe { std::mem::transmute(f) };
        let mut d3d_raw = 0usize;
        // SAFETY: `d3d_raw` is a valid out-pointer for `Direct3DCreate9Ex`.
        let hr = unsafe { create(32, &mut d3d_raw) };
        let d3d_opt = if hr >= 0 {
            // SAFETY: On success `Direct3DCreate9Ex` stores an owned `IDirect3D9Ex` pointer in `d3d_raw`.
            unsafe { ComPtr::<IDirect3D9Ex>::from_raw(d3d_raw) }
        } else {
            None
        };
        if let Some(d3d) = d3d_opt {
            if let Some(dev) = THROWAWAY_DEVTYPES.into_iter().find_map(|kind| {
                d3d.create_device_ex(0, kind, win.0 as usize, THROWAWAY_BEHAVIOR, &pp, 0)
            }) {
                // Usually the plain device's functions; when not, hooked as their own.
                for (slot, plain, own) in [
                    (17, "Present", "Present (9Ex)"),
                    (16, "Reset", "Reset (9Ex)"),
                ] {
                    let a = com::hook_slot(dev.as_raw(), slot);
                    let seen = addrs.iter().any(|(x, l)| *x == a && *l == plain);
                    addrs.push((
                        a,
                        if seen || !addrs.iter().any(|(_, l)| *l == plain) {
                            plain
                        } else {
                            own
                        },
                    ));
                }
                addrs.push((com::hook_slot(dev.as_raw(), 121), "PresentEx"));
                addrs.push((com::hook_slot(dev.as_raw(), 132), "ResetEx"));
            }
            if want_split {
                let create = com::hook_slot(d3d.as_raw(), 16);
                if !addrs
                    .iter()
                    .any(|(a, l)| *a == create && *l == "CreateDevice")
                {
                    addrs.push((create, "CreateDevice (9Ex)"));
                }
                addrs.push((com::hook_slot(d3d.as_raw(), 20), "CreateDeviceEx"));
                modes += d3d9modes::install(d3d.as_raw(), true);
            }
        }
    }
    drop(win);
    let mut n = 0;
    for (addr, label) in addrs {
        n += arm_fn(addr, label);
    }
    if modes > 0 {
        log!(
            "video: Direct3D 9's display-mode and adapter calls hooked ({modes}): in a split-screen pane they answer the pane's size and single monitor"
        );
    }
    if n > 0 {
        d3d9capture::mark_early_done();
    }
    n > 0
}

/// Installs the split-screen-only `IDirect3D9` hooks (`CreateDevice*` and display-mode
/// spoofing) if `install()` originally ran in single-instance mode and split screen
/// began later (`window::attach_late`). Needs no throwaway device or window.
pub(super) fn install_split_hooks(mut arm_fn: impl FnMut(usize, &str)) {
    let m = com::module("d3d9.dll");
    if m.is_null() {
        return;
    }
    let _early = d3d9capture::enter_early();
    let mut addrs: Vec<(usize, &str)> = Vec::new();
    let mut modes = 0;
    if let Some(f) = com::proc(m, c"Direct3DCreate9") {
        // SAFETY: `Direct3DCreate9` has signature `extern "system" fn(u32) -> *mut IDirect3D9`.
        let create: unsafe extern "system" fn(u32) -> usize = unsafe { std::mem::transmute(f) };
        // SAFETY: `create(32)` returns an owned `IDirect3D9` COM pointer or null.
        if let Some(d3d) = unsafe { ComPtr::<IDirect3D9>::from_raw(create(32)) } {
            addrs.push((com::hook_slot(d3d.as_raw(), 16), "CreateDevice"));
            modes += d3d9modes::install(d3d.as_raw(), false);
        }
    }
    if let Some(f) = com::proc(m, c"Direct3DCreate9Ex") {
        // SAFETY: `Direct3DCreate9Ex` has signature `extern "system" fn(u32, *mut *mut IDirect3D9Ex) -> i32`.
        let create: unsafe extern "system" fn(u32, *mut usize) -> i32 =
            unsafe { std::mem::transmute(f) };
        let mut d3d_raw = 0usize;
        // SAFETY: `d3d_raw` is a valid out-pointer for `Direct3DCreate9Ex`.
        let hr = unsafe { create(32, &mut d3d_raw) };
        let d3d_opt = if hr >= 0 {
            // SAFETY: On success `Direct3DCreate9Ex` stores an owned `IDirect3D9Ex` pointer in `d3d_raw`.
            unsafe { ComPtr::<IDirect3D9Ex>::from_raw(d3d_raw) }
        } else {
            None
        };
        if let Some(d3d) = d3d_opt {
            let create = com::hook_slot(d3d.as_raw(), 16);
            if !addrs
                .iter()
                .any(|(a, l)| *a == create && *l == "CreateDevice")
            {
                addrs.push((create, "CreateDevice (9Ex)"));
            }
            addrs.push((com::hook_slot(d3d.as_raw(), 20), "CreateDeviceEx"));
            modes += d3d9modes::install(d3d.as_raw(), true);
        }
    }
    for (addr, label) in addrs {
        arm_fn(addr, label);
    }
    if modes > 0 {
        log!(
            "video: Direct3D 9's display-mode and adapter calls hooked ({modes}): in a split-screen pane they answer the pane's size and single monitor"
        );
    }
}

pub(in crate::video) fn arm_slot<T>(
    slot: &DetourSlot<T>,
    addr: usize,
    detour: T,
    label: &str,
) -> usize
where
    T: retour::Function + Copy + Send + Sync + 'static,
{
    if addr == 0 || slot.is_armed() {
        return 0;
    }
    usize::from(slot.try_arm_at(addr, detour, "present", label, true) == Armed::Hooked)
}
