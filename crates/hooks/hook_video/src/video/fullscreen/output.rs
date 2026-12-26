//! DXGI `IDXGIOutput` and `IDXGIOutput1` display-mode and desktop-bounds hooks.

use std::cell::Cell;

use peerparty_base::com::ComPtr;
use peerparty_base::com::d3d11::IDXGIFactory1;

use crate::log;
use crate::sys::detour::DetourSlot;
use crate::video::com::{
    self, DxgiAdapter1Ext, DxgiFactory1Ext, DxgiOutput1Ext, DxgiOutputExt, Guid, IDXGIOutput1,
    IID_IDXGIFACTORY1,
};

use super::{S_OK, arm};

const E_FAIL: i32 = 0x8000_4005_u32 as i32;

type OutputGetDesc = unsafe extern "system" fn(usize, *mut OutputDesc) -> i32;
type GetDisplayModeList =
    unsafe extern "system" fn(usize, u32, u32, *mut u32, *mut ModeDesc) -> i32;
type GetDisplayModeList1 =
    unsafe extern "system" fn(usize, u32, u32, *mut u32, *mut ModeDesc1) -> i32;
type FindClosestMode =
    unsafe extern "system" fn(usize, *const ModeDesc, *mut ModeDesc, usize) -> i32;
type FindClosestMode1 =
    unsafe extern "system" fn(usize, *const ModeDesc1, *mut ModeDesc1, usize) -> i32;

/// Armed detour slots for `IDXGIOutput` and `IDXGIOutput1` display-mode/bounds hooks.
pub(super) struct OutputHooks {
    pub(super) get_desc: DetourSlot<OutputGetDesc>,
    pub(super) modes: DetourSlot<GetDisplayModeList>,
    pub(super) modes1: DetourSlot<GetDisplayModeList1>,
    pub(super) closest: DetourSlot<FindClosestMode>,
    pub(super) closest1: DetourSlot<FindClosestMode1>,
}

impl OutputHooks {
    const fn new() -> Self {
        Self {
            get_desc: DetourSlot::new(),
            modes: DetourSlot::new(),
            modes1: DetourSlot::new(),
            closest: DetourSlot::new(),
            closest1: DetourSlot::new(),
        }
    }
}

pub(super) static OUTPUT_HOOKS: OutputHooks = OutputHooks::new();

thread_local! {
    /// Prevents nested re-entry when DXGI's `IDXGIOutput1::*1` methods delegate into
    /// `IDXGIOutput::*` (or vice versa) inside `dxgi.dll`.
    static IN_OUTPUT_HOOK: Cell<bool> = const { Cell::new(false) };
}

const DXGI_ERROR_MORE_DATA: i32 = 0x887A_0003u32 as i32;

/// `DXGI_OUTPUT_DESC`.
#[repr(C)]
pub(super) struct OutputDesc {
    device_name: [u16; 32],
    pub(super) desktop_left: i32,
    desktop_top: i32,
    desktop_right: i32,
    desktop_bottom: i32,
    attached: i32,
    rotation: u32,
    pub(super) monitor: usize,
}

/// `DXGI_MODE_DESC`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ModeDesc {
    pub width: u32,
    pub height: u32,
    pub refresh_num: u32,
    pub refresh_den: u32,
    pub format: u32,
    pub scanline: u32,
    pub scaling: u32,
}

/// `DXGI_MODE_DESC1`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ModeDesc1 {
    pub width: u32,
    pub height: u32,
    pub refresh_num: u32,
    pub refresh_den: u32,
    pub format: u32,
    pub scanline: u32,
    pub scaling: u32,
    pub stereo: i32,
}

/// Hooks `IDXGIOutput` and `IDXGIOutput1` display-mode/bounds calls so DX11/DX12 games
/// enumerate the split-screen pane's resolution instead of falling back to low monitor modes.
pub(super) fn install_dxgi_output() -> usize {
    let dxgi = com::module("dxgi.dll");
    if dxgi.is_null() {
        return 0;
    }
    let Some(create_ptr) = com::proc(dxgi, c"CreateDXGIFactory1") else {
        return 0;
    };
    type CreateFactory1 = unsafe extern "system" fn(*const Guid, *mut usize) -> i32;
    // SAFETY: `CreateDXGIFactory1` matches the `CreateFactory1` signature from dxgi.h.
    let create: CreateFactory1 = unsafe { std::mem::transmute(create_ptr) };
    let mut factory_raw = 0usize;
    // SAFETY: `&IID_IDXGIFACTORY1` and `&mut factory_raw` are valid pointers.
    if unsafe { create(&IID_IDXGIFACTORY1, &mut factory_raw) } < 0 {
        return 0;
    }
    // SAFETY: `CreateDXGIFactory1` succeeded and returned an owned `IDXGIFactory1`.
    let Some(factory) = (unsafe { ComPtr::<IDXGIFactory1>::from_raw(factory_raw) }) else {
        return 0;
    };
    let mut output = None;
    for i in 0..8u32 {
        let Some(adapter) = factory.enum_adapters1(i) else {
            break;
        };
        if let Some(found) = adapter.enum_outputs(0) {
            output = Some(found);
            break;
        }
    }
    let Some(output) = output else {
        return 0;
    };
    let get_desc_addr = output.get_desc_slot();
    let modes_addr = output.get_display_mode_list_slot();
    let closest_addr = output.find_closest_matching_mode_slot();
    let (modes1_addr, closest1_addr) = match output.query::<IDXGIOutput1>() {
        Some(out1) => (
            Some(out1.get_display_mode_list1_slot()),
            Some(out1.find_closest_matching_mode1_slot()),
        ),
        None => (None, None),
    };
    drop(output);
    drop(factory);
    let enabled_count = || {
        usize::from(OUTPUT_HOOKS.get_desc.get().is_some_and(|h| h.is_enabled()))
            + usize::from(OUTPUT_HOOKS.modes.get().is_some_and(|h| h.is_enabled()))
            + usize::from(OUTPUT_HOOKS.closest.get().is_some_and(|h| h.is_enabled()))
            + usize::from(OUTPUT_HOOKS.modes1.get().is_some_and(|h| h.is_enabled()))
            + usize::from(OUTPUT_HOOKS.closest1.get().is_some_and(|h| h.is_enabled()))
    };
    let before = enabled_count();
    crate::sys::detour::batch(|| {
        let _ = arm(
            &OUTPUT_HOOKS.get_desc,
            get_desc_addr,
            output_get_desc as OutputGetDesc,
            "IDXGIOutput::GetDesc",
        );
        let _ = arm(
            &OUTPUT_HOOKS.modes,
            modes_addr,
            output_get_modes as GetDisplayModeList,
            "IDXGIOutput::GetDisplayModeList",
        );
        let _ = arm(
            &OUTPUT_HOOKS.closest,
            closest_addr,
            output_find_closest as FindClosestMode,
            "IDXGIOutput::FindClosestMatchingMode",
        );
        if let Some(a) = modes1_addr {
            let _ = arm(
                &OUTPUT_HOOKS.modes1,
                a,
                output_get_modes1 as GetDisplayModeList1,
                "IDXGIOutput1::GetDisplayModeList1",
            );
        }
        if let Some(a) = closest1_addr {
            let _ = arm(
                &OUTPUT_HOOKS.closest1,
                a,
                output_find_closest1 as FindClosestMode1,
                "IDXGIOutput1::FindClosestMatchingMode1",
            );
        }
    });
    enabled_count().saturating_sub(before)
}

/// Pure helper: a monitor's DXGI display mode list as a copy in pane `(vw, vh)` sees it:
/// the pane's size at each of the monitor's refresh rates, and no other size. A fullscreen
/// game matches the resolution it saved against this list (or `FindClosestMatchingMode`):
/// with the monitor's smaller modes listed, a saved one that isn't the pane's (from another
/// layout, or a low mode it once fell back to) finds a near one among them and keeps it,
/// scaled into the pane at the wrong size and aspect. Leaves an empty list empty
/// (unsupported formats stay unsupported).
trait DxgiMode: Copy + Default {
    fn dims(&self) -> (u32, u32);
    fn set_dims(&mut self, w: u32, h: u32);
    fn scanline(&self) -> u32;
    fn refresh(&self) -> (u32, u32);
    fn stereo(&self) -> i32 {
        0
    }
}

impl DxgiMode for ModeDesc {
    fn dims(&self) -> (u32, u32) {
        (self.width, self.height)
    }
    fn set_dims(&mut self, w: u32, h: u32) {
        self.width = w;
        self.height = h;
    }
    fn scanline(&self) -> u32 {
        self.scanline
    }
    fn refresh(&self) -> (u32, u32) {
        (self.refresh_num, self.refresh_den)
    }
}

impl DxgiMode for ModeDesc1 {
    fn dims(&self) -> (u32, u32) {
        (self.width, self.height)
    }
    fn set_dims(&mut self, w: u32, h: u32) {
        self.width = w;
        self.height = h;
    }
    fn scanline(&self) -> u32 {
        self.scanline
    }
    fn refresh(&self) -> (u32, u32) {
        (self.refresh_num, self.refresh_den)
    }
    fn stereo(&self) -> i32 {
        self.stereo
    }
}

fn pane_modes<M: DxgiMode>(raw: &[M], vw: u32, vh: u32) -> Vec<M> {
    if raw.is_empty() || vw == 0 || vh == 0 {
        return Vec::new();
    }
    let mut rates: Vec<((u32, u32, i32), M)> = Vec::new();
    for &m in raw {
        let (num, den) = m.refresh();
        let key = (num, den, m.stereo());
        if let Some((_, best)) = rates.iter_mut().find(|(k, _)| *k == key) {
            // Prefer progressive scanline and larger source mode as template.
            let score = |x: &M| {
                let (w, h) = x.dims();
                (u64::from(x.scanline() == 1) << 63) | (u64::from(w) * u64::from(h))
            };
            if score(&m) > score(best) {
                *best = m;
            }
        } else if rates.len() < 8 {
            rates.push((key, m));
        }
    }
    rates.sort_by(|((n1, d1, s1), _), ((n2, d2, s2), _)| {
        let r1 = u64::from(*n1) * u64::from((*d2).max(1));
        let r2 = u64::from(*n2) * u64::from((*d1).max(1));
        s1.cmp(s2).then_with(|| r1.cmp(&r2))
    });
    rates
        .into_iter()
        .map(|(_, mut tmpl)| {
            tmpl.set_dims(vw, vh);
            tmpl
        })
        .collect()
}

#[cfg(test)]
pub fn pane_display_modes(raw: &[ModeDesc], vw: u32, vh: u32) -> Vec<ModeDesc> {
    pane_modes(raw, vw, vh)
}

/// Same as `pane_display_modes` for `DXGI_MODE_DESC1`.
#[cfg(test)]
pub fn pane_display_modes1(raw: &[ModeDesc1], vw: u32, vh: u32) -> Vec<ModeDesc1> {
    pane_modes(raw, vw, vh)
}

/// `FindClosestMatchingMode` in a pane: the pane's size, whatever was asked for (the
/// pane's is the only size its mode list has), keeping the refresh rate and format DXGI
/// found.
pub(super) fn closest_in_pane(want: (u32, u32), closest: &mut (u32, u32), vw: u32, vh: u32) {
    if *closest != (vw, vh) {
        crate::log_throttled!(4, |n| {
            log!(
                "video: the game asks DXGI for the display mode closest to {}x{}: told the pane's {vw}x{vh}, not {}x{} (call {n})",
                want.0,
                want.1,
                closest.0,
                closest.1
            );
        });
    }
    *closest = (vw, vh);
}

struct OutputGuard;
impl Drop for OutputGuard {
    fn drop(&mut self) {
        IN_OUTPUT_HOOK.with(|f| f.set(false));
    }
}

fn enter_output_hook() -> Option<OutputGuard> {
    if IN_OUTPUT_HOOK.with(|f| f.replace(true)) {
        None
    } else {
        Some(OutputGuard)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn output_get_desc(output: usize, desc: *mut OutputDesc) -> i32 {
        let hr = OUTPUT_HOOKS
            .get_desc
            // SAFETY: `real` is the original `IDXGIOutput::GetDesc` trampoline; forwarding args verbatim.
            .call_or(E_FAIL, |real| unsafe { real.call(output, desc) });
        if hr >= 0
            && !desc.is_null()
            && let Some((vw, vh)) = crate::window::screen_for_caller()
        {
            // SAFETY: `desc` is non-null and initialized by a successful `GetDesc` call.
            unsafe {
                (*desc).desktop_left = 0;
                (*desc).desktop_top = 0;
                (*desc).desktop_right = vw as i32;
                (*desc).desktop_bottom = vh as i32;
            }
        }
        hr
    }
}

/// # Safety
///
/// If non-null, `num_modes` must be valid for read/write of a `u32`, and if `desc` is non-null
/// it must be valid for writing `*num_modes` elements of `M`.
unsafe fn get_modes_impl<M: DxgiMode>(
    label: &str,
    format: u32,
    num_modes: *mut u32,
    desc: *mut M,
    call: impl Fn(*mut u32, *mut M) -> i32,
) -> i32 {
    let Some(_guard) = enter_output_hook() else {
        return call(num_modes, desc);
    };
    let Some((vw, vh)) = crate::window::modes_for_caller() else {
        return call(num_modes, desc);
    };
    if num_modes.is_null() {
        return call(num_modes, desc);
    }
    let mut real_count = 0u32;
    let hr = call(&mut real_count, std::ptr::null_mut());
    if hr < 0 || real_count == 0 {
        // SAFETY: `num_modes` was checked non-null above.
        unsafe { *num_modes = 0 };
        return hr;
    }
    let mut raw = vec![M::default(); real_count as usize];
    let mut got = real_count;
    let hr2 = call(&mut got, raw.as_mut_ptr());
    if hr2 < 0 {
        return call(num_modes, desc);
    }
    raw.truncate(got as usize);
    let modes = pane_modes(&raw, vw, vh);
    crate::log_throttled!(2, |_| {
        log!(
            "video: DXGI {label} modes for pane {vw}x{vh}: {got} monitor mode(s) -> {} pane mode(s) (format {format})",
            modes.len()
        );
    });
    if desc.is_null() {
        // SAFETY: `num_modes` was checked non-null above.
        unsafe { *num_modes = modes.len() as u32 };
        return S_OK;
    }
    // SAFETY: `num_modes` was checked non-null above.
    let cap = unsafe { *num_modes } as usize;
    if cap < modes.len() {
        // SAFETY: `num_modes` was checked non-null above.
        unsafe { *num_modes = modes.len() as u32 };
        return DXGI_ERROR_MORE_DATA;
    }
    // SAFETY: `cap >= modes.len()` and `desc`/`num_modes` are valid per caller contract.
    unsafe {
        std::ptr::copy_nonoverlapping(modes.as_ptr(), desc, modes.len());
        *num_modes = modes.len() as u32;
    }
    S_OK
}

/// # Safety
///
/// If non-null, `want` must be valid for reading `M` and `closest` must be valid for reading and writing `M`.
unsafe fn find_closest_impl<M: DxgiMode>(
    want: *const M,
    closest: *mut M,
    call: impl FnOnce() -> i32,
) -> i32 {
    let Some(_guard) = enter_output_hook() else {
        return call();
    };
    let hr = call();
    if hr >= 0
        && !want.is_null()
        && !closest.is_null()
        && let Some((vw, vh)) = crate::window::modes_for_caller()
    {
        // SAFETY: `want` is non-null and points to a caller-provided mode struct.
        let w = unsafe { (*want).dims() };
        // SAFETY: `closest` is non-null and initialized by a successful `FindClosestMatchingMode` call.
        let mut c = unsafe { (*closest).dims() };
        closest_in_pane(w, &mut c, vw, vh);
        // SAFETY: `closest` is non-null and writable per caller contract.
        unsafe { (*closest).set_dims(c.0, c.1) };
    }
    hr
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn output_get_modes(output: usize, format: u32, flags: u32, num_modes: *mut u32, desc: *mut ModeDesc) -> i32 {
        // SAFETY: Caller supplies valid `num_modes` and optional `desc` buffer per DXGI contract.
        unsafe {
            get_modes_impl("output", format, num_modes, desc, |n, d| {
                OUTPUT_HOOKS
                    .modes
                    .call_or(E_FAIL, |real| real.call(output, format, flags, n, d))
            })
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn output_get_modes1(output: usize, format: u32, flags: u32, num_modes: *mut u32, desc: *mut ModeDesc1) -> i32 {
        // SAFETY: Caller supplies valid `num_modes` and optional `desc` buffer per DXGI contract.
        unsafe {
            get_modes_impl("output1", format, num_modes, desc, |n, d| {
                OUTPUT_HOOKS
                    .modes1
                    .call_or(E_FAIL, |real| real.call(output, format, flags, n, d))
            })
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn output_find_closest(output: usize, want: *const ModeDesc, closest: *mut ModeDesc, dev: usize) -> i32 {
        // SAFETY: Caller supplies valid `want` and `closest` pointers per DXGI contract.
        unsafe {
            find_closest_impl(want, closest, || {
                OUTPUT_HOOKS
                    .closest
                    .call_or(E_FAIL, |real| real.call(output, want, closest, dev))
            })
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn output_find_closest1(output: usize, want: *const ModeDesc1, closest: *mut ModeDesc1, dev: usize) -> i32 {
        // SAFETY: Caller supplies valid `want` and `closest` pointers per DXGI contract.
        unsafe {
            find_closest_impl(want, closest, || {
                OUTPUT_HOOKS
                    .closest1
                    .call_or(E_FAIL, |real| real.call(output, want, closest, dev))
            })
        }
    }
}
