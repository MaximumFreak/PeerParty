//! A Direct3D 9 game's display modes and adapters in a split-screen pane: the adapter's
//! mode reads as the pane's size, and it's the one fullscreen mode listed. A game sizes
//! its fullscreen device from these (its first run's default, "native", a mode from the
//! list); made windowed in its pane (d3d9.rs `windowed`), that device's back buffer is
//! the pane's size, not a small listed mode stretched over the pane (a fresh setting's
//! 640x480).
//!
//! In a pane, `window.rs`'s `EnumDisplayMonitors` exposes only the single monitor holding
//! the pane. On multi-monitor PCs, Direct3D 9 still lists one adapter per connected
//! monitor, so a framework that maps every Direct3D 9 adapter to an enumerated Win32
//! monitor throws when an extra adapter (or adapter 0, if the pane sits on a secondary
//! monitor) has no matching screen. `GetAdapterCount`, `GetAdapterIdentifier` and
//! `GetAdapterMonitor` (slots 4, 5 and 15) keep Direct3D 9's adapter list aligned with
//! that single enumerated monitor whenever screen-size spoofing is active.
//!
//! `IDirect3D9` slots 4–8 and 15 (`GetAdapterCount`, `GetAdapterIdentifier`,
//! `GetAdapterModeCount`, `EnumAdapterModes`, `GetAdapterDisplayMode`,
//! `GetAdapterMonitor`), and `IDirect3D9Ex` 17–19 (their Ex mode forms,
//! `D3DDISPLAYMODEEX`), from d3d9.h. A 9Ex object's slots 4–8 and 15 are hooked on their
//! own when they aren't the plain object's.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::log;
use crate::sys::detour::DetourSlot;

type AdapterCount = unsafe extern "system" fn(usize) -> u32;
type AdapterIdentifier =
    unsafe extern "system" fn(usize, u32, u32, *mut AdapterIdentifierPrefix) -> i32;
type AdapterMonitor = unsafe extern "system" fn(usize, u32) -> isize;
type ModeCount = unsafe extern "system" fn(usize, u32, u32) -> u32;
type EnumModes = unsafe extern "system" fn(usize, u32, u32, u32, *mut DisplayMode) -> i32;
type DisplayModeOf = unsafe extern "system" fn(usize, u32, *mut DisplayMode) -> i32;
type ModeCountEx = unsafe extern "system" fn(usize, u32, usize) -> u32;
type EnumModesEx = unsafe extern "system" fn(usize, u32, usize, u32, *mut DisplayModeEx) -> i32;
type DisplayModeOfEx = unsafe extern "system" fn(usize, u32, *mut DisplayModeEx, *mut u32) -> i32;

/// Prefix of `D3DADAPTER_IDENTIFIER9` up through `DeviceName[32]` (`d3d9types.h`).
#[repr(C)]
struct AdapterIdentifierPrefix {
    driver: [u8; 512],
    description: [u8; 512],
    device_name: [u8; 32],
}

/// `D3DDISPLAYMODE`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(super) struct DisplayMode {
    width: u32,
    height: u32,
    refresh: u32,
    format: u32,
}

/// `D3DDISPLAYMODEEX`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(super) struct DisplayModeEx {
    size: u32,
    width: u32,
    height: u32,
    refresh: u32,
    format: u32,
    scanline: u32,
}

const D3DERR_INVALIDCALL: i32 = 0x8876_086C_u32 as i32;

/// Armed Direct3D 9 display-mode and adapter detours (`DetourSlot`, write-once during
/// install, lock-free on read). Index 0 is `IDirect3D9`, index 1 is `IDirect3D9Ex` when
/// its vtable slot differs from the plain object's.
struct D3d9ModeHooks {
    adapter_count: [DetourSlot<AdapterCount>; 2],
    adapter_ident: [DetourSlot<AdapterIdentifier>; 2],
    adapter_mon: [DetourSlot<AdapterMonitor>; 2],
    count: [DetourSlot<ModeCount>; 2],
    enum_modes: [DetourSlot<EnumModes>; 2],
    current: [DetourSlot<DisplayModeOf>; 2],
    count_ex: DetourSlot<ModeCountEx>,
    enum_ex: DetourSlot<EnumModesEx>,
    current_ex: DetourSlot<DisplayModeOfEx>,
}

impl D3d9ModeHooks {
    const fn new() -> Self {
        Self {
            adapter_count: [DetourSlot::new(), DetourSlot::new()],
            adapter_ident: [DetourSlot::new(), DetourSlot::new()],
            adapter_mon: [DetourSlot::new(), DetourSlot::new()],
            count: [DetourSlot::new(), DetourSlot::new()],
            enum_modes: [DetourSlot::new(), DetourSlot::new()],
            current: [DetourSlot::new(), DetourSlot::new()],
            count_ex: DetourSlot::new(),
            enum_ex: DetourSlot::new(),
            current_ex: DetourSlot::new(),
        }
    }
}

/// Consolidated Direct3D 9 display-mode spoofing state.
///
/// Lock discipline:
/// - All fields are lock-free atomics (`plain`: `Acquire`/`Release` vtable addresses for
///   plain `IDirect3D9` slots 4–8 and 15; `told_*`: `Relaxed` one-shot log latches).
struct D3d9ModeState {
    plain: [AtomicUsize; 6],
    told_modes: AtomicBool,
    told_adapters: AtomicBool,
}

impl D3d9ModeState {
    const fn new() -> Self {
        Self {
            plain: [const { AtomicUsize::new(0) }; 6],
            told_modes: AtomicBool::new(false),
            told_adapters: AtomicBool::new(false),
        }
    }
}

static HOOKS: D3d9ModeHooks = D3d9ModeHooks::new();
static STATE: D3d9ModeState = D3d9ModeState::new();

/// The pane's size, when this copy is in one.
fn pane() -> Option<(u32, u32)> {
    if !super::super::fullscreen::keep_windowed() {
        return None;
    }
    crate::window::modes_for_caller().filter(|(w, h)| *w > 0 && *h > 0)
}

/// The single monitor `window::detour_enum_display_monitors` exposes to this caller in a
/// split-screen pane, gated by the same `screen_size` check so Direct3D 9's adapter list
/// stays 1:1 with Win32's enumerated monitors.
fn single_monitor() -> Option<isize> {
    let mon = crate::window::pane_monitor()?;
    crate::window::screen_for_caller()?;
    Some(mon)
}

/// Adapter count in a single-monitor pane view: at most 1 when any adapter exists.
fn pane_adapter_count(real: u32) -> u32 {
    real.min(1)
}

/// Monitor handle for Direct3D 9 `adapter` when a single-monitor pane view is active:
/// adapter 0 maps to `pane_mon` so even a pane on a secondary monitor matches the single
/// monitor `EnumDisplayMonitors` reported.
fn pane_adapter_monitor(adapter: u32, real: isize, pane_mon: Option<isize>) -> isize {
    if adapter == 0 && real != 0 {
        pane_mon.unwrap_or(real)
    } else {
        real
    }
}

/// Copies a non-empty NUL-terminated Win32 display device name into `D3DADAPTER_IDENTIFIER9::DeviceName`.
fn patch_device_name(dst: &mut [u8; 32], src: &[u8; 32]) {
    if src[0] != 0 {
        *dst = *src;
        dst[31] = 0;
    }
}

/// Says once what the game is told.
fn told(what: &str, (w, h): (u32, u32)) {
    if !STATE.told_modes.swap(true, Ordering::Relaxed) {
        log!(
            "video: the game asks Direct3D 9 for display modes ({what}): it's told its pane's {w}x{h}, the one fullscreen mode, so a fullscreen device it makes is the pane's size"
        );
    }
}

/// The count of modes a game is told: one while the adapter has any in that format.
fn pane_count(real: u32) -> u32 {
    real.min(1)
}

/// Mode `index` as told in a pane: the first real mode's format and the screen's refresh
/// rate (`refresh`, 0 when unknown: the real mode's), at the pane's size; none past it.
fn pane_mode(
    index: u32,
    real_first: Option<DisplayMode>,
    refresh: u32,
    pane: (u32, u32),
) -> Option<DisplayMode> {
    let m = real_first.filter(|_| index == 0)?;
    Some(DisplayMode {
        width: pane.0,
        height: pane.1,
        refresh: if refresh != 0 { refresh } else { m.refresh },
        format: m.format,
    })
}

/// Hooks the adapter and mode calls of `d3d`: an `IDirect3D9`, or an `IDirect3D9Ex` when
/// `ex` (hooked after the plain one: its slots 4–8 and 15 are hooked again only where
/// they're its own).
pub(super) fn install(d3d: usize, ex: bool) -> usize {
    use super::super::com::hook_slot;
    let k = usize::from(ex);
    let mut n = 0;
    for (i, s) in [4usize, 5, 6, 7, 8, 15].into_iter().enumerate() {
        let at = hook_slot(d3d, s);
        if let Some(plain) = STATE.plain.get(i) {
            if ex && plain.load(Ordering::Acquire) == at {
                continue;
            }
            if !ex {
                plain.store(at, Ordering::Release);
            }
        }
        n += match (s, k) {
            (4, 0) => super::arm_slot(
                &HOOKS.adapter_count[0],
                at,
                adapter_count0 as AdapterCount,
                "GetAdapterCount",
            ),
            (4, _) => super::arm_slot(
                &HOOKS.adapter_count[1],
                at,
                adapter_count1 as AdapterCount,
                "GetAdapterCount (9Ex)",
            ),
            (5, 0) => super::arm_slot(
                &HOOKS.adapter_ident[0],
                at,
                adapter_ident0 as AdapterIdentifier,
                "GetAdapterIdentifier",
            ),
            (5, _) => super::arm_slot(
                &HOOKS.adapter_ident[1],
                at,
                adapter_ident1 as AdapterIdentifier,
                "GetAdapterIdentifier (9Ex)",
            ),
            (6, 0) => super::arm_slot(
                &HOOKS.count[0],
                at,
                count0 as ModeCount,
                "GetAdapterModeCount",
            ),
            (6, _) => super::arm_slot(
                &HOOKS.count[1],
                at,
                count1 as ModeCount,
                "GetAdapterModeCount (9Ex)",
            ),
            (7, 0) => super::arm_slot(
                &HOOKS.enum_modes[0],
                at,
                enum0 as EnumModes,
                "EnumAdapterModes",
            ),
            (7, _) => super::arm_slot(
                &HOOKS.enum_modes[1],
                at,
                enum1 as EnumModes,
                "EnumAdapterModes (9Ex)",
            ),
            (8, 0) => super::arm_slot(
                &HOOKS.current[0],
                at,
                current0 as DisplayModeOf,
                "GetAdapterDisplayMode",
            ),
            (8, _) => super::arm_slot(
                &HOOKS.current[1],
                at,
                current1 as DisplayModeOf,
                "GetAdapterDisplayMode (9Ex)",
            ),
            (_, 0) => super::arm_slot(
                &HOOKS.adapter_mon[0],
                at,
                adapter_mon0 as AdapterMonitor,
                "GetAdapterMonitor",
            ),
            _ => super::arm_slot(
                &HOOKS.adapter_mon[1],
                at,
                adapter_mon1 as AdapterMonitor,
                "GetAdapterMonitor (9Ex)",
            ),
        };
    }
    if ex {
        n += super::arm_slot(
            &HOOKS.count_ex,
            hook_slot(d3d, 17),
            count_ex as ModeCountEx,
            "GetAdapterModeCountEx",
        );
        n += super::arm_slot(
            &HOOKS.enum_ex,
            hook_slot(d3d, 18),
            enum_ex as EnumModesEx,
            "EnumAdapterModesEx",
        );
        n += super::arm_slot(
            &HOOKS.current_ex,
            hook_slot(d3d, 19),
            current_ex as DisplayModeOfEx,
            "GetAdapterDisplayModeEx",
        );
    }
    n
}

fn adapter_count(k: usize, this: usize) -> u32 {
    let real = HOOKS
        .adapter_count
        .get(k)
        // SAFETY: `d` is the original `GetAdapterCount` trampoline; forwarding caller arguments verbatim.
        .map_or(0, |s| s.call_or_default(|d| unsafe { d.call(this) }));
    if single_monitor().is_some() {
        let clamped = pane_adapter_count(real);
        if real > clamped && !STATE.told_adapters.swap(true, Ordering::Relaxed) {
            log!(
                "video: the game asks Direct3D 9 for its adapters (GetAdapterCount={real}): told {clamped} (matching its pane's single enumerated monitor)"
            );
        }
        return clamped;
    }
    real
}

fn adapter_ident(
    k: usize,
    this: usize,
    adapter: u32,
    flags: u32,
    out: *mut AdapterIdentifierPrefix,
) -> i32 {
    let hr = HOOKS.adapter_ident.get(k).map_or(D3DERR_INVALIDCALL, |s| {
        s.call_or(D3DERR_INVALIDCALL, |d| {
            // SAFETY: `d` is the original `GetAdapterIdentifier` trampoline; forwarding caller arguments verbatim.
            unsafe { d.call(this, adapter, flags, out) }
        })
    });
    if hr >= 0
        && !out.is_null()
        && adapter == 0
        && let Some(mon) = single_monitor()
        && let Some(name) = crate::window::monitor_device_name(mon)
    {
        // SAFETY: `out` is non-null and initialized by a successful `GetAdapterIdentifier` call.
        patch_device_name(unsafe { &mut (*out).device_name }, &name);
    }
    hr
}

fn adapter_mon(k: usize, this: usize, adapter: u32) -> isize {
    let real = HOOKS.adapter_mon.get(k).map_or(0, |s| {
        // SAFETY: `d` is the original `GetAdapterMonitor` trampoline; forwarding caller arguments verbatim.
        s.call_or_default(|d| unsafe { d.call(this, adapter) })
    });
    let pane_mon = (adapter == 0 && real != 0).then(single_monitor).flatten();
    pane_adapter_monitor(adapter, real, pane_mon)
}

fn count(k: usize, this: usize, adapter: u32, format: u32) -> u32 {
    let real = HOOKS.count.get(k).map_or(0, |s| {
        // SAFETY: `d` is the original `GetAdapterModeCount` trampoline; forwarding caller arguments verbatim.
        s.call_or_default(|d| unsafe { d.call(this, adapter, format) })
    });
    match pane() {
        Some(p) => {
            told("GetAdapterModeCount", p);
            pane_count(real)
        }
        None => real,
    }
}

fn enum_modes(
    k: usize,
    this: usize,
    adapter: u32,
    format: u32,
    index: u32,
    out: *mut DisplayMode,
) -> i32 {
    let real = |i: u32, out: *mut DisplayMode| {
        HOOKS.enum_modes.get(k).map_or(D3DERR_INVALIDCALL, |s| {
            s.call_or(D3DERR_INVALIDCALL, |d| {
                // SAFETY: `d` is the original `EnumAdapterModes` trampoline; forwarding caller arguments verbatim.
                unsafe { d.call(this, adapter, format, i, out) }
            })
        })
    };
    let Some(p) = pane() else {
        return real(index, out);
    };
    told("EnumAdapterModes", p);
    if out.is_null() {
        return real(index, out);
    }
    let mut first = DisplayMode::default();
    let first = (real(0, &mut first) >= 0).then_some(first);
    let mut now = DisplayMode::default();
    // A 9Ex object whose GetAdapterDisplayMode is the plain one's has it hooked there.
    let refresh = match HOOKS
        .current
        .get(k)
        .and_then(|s| s.get())
        .or(HOOKS.current[0].get())
    {
        // SAFETY: `h` is the original `GetAdapterDisplayMode` trampoline and `&mut now` is valid.
        Some(h) if unsafe { h.call(this, adapter, &mut now) } >= 0 => now.refresh,
        _ => 0,
    };
    match pane_mode(index, first, refresh, p) {
        Some(m) => {
            // SAFETY: `out` is checked non-null above and points to a caller-provided `D3DDISPLAYMODE`.
            unsafe { *out = m };
            0
        }
        None => D3DERR_INVALIDCALL,
    }
}

fn current(k: usize, this: usize, adapter: u32, out: *mut DisplayMode) -> i32 {
    let hr = HOOKS.current.get(k).map_or(D3DERR_INVALIDCALL, |s| {
        s.call_or(D3DERR_INVALIDCALL, |d| {
            // SAFETY: `d` is the original `GetAdapterDisplayMode` trampoline; forwarding caller arguments verbatim.
            unsafe { d.call(this, adapter, out) }
        })
    });
    if hr >= 0
        && !out.is_null()
        && let Some(p) = pane()
    {
        told("GetAdapterDisplayMode", p);
        // SAFETY: `out` is non-null and initialized by a successful `GetAdapterDisplayMode` call.
        unsafe { ((*out).width, (*out).height) = p };
    }
    hr
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn adapter_count0(this: usize) -> u32 {
        adapter_count(0, this)
    }
}
crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn adapter_count1(this: usize) -> u32 {
        adapter_count(1, this)
    }
}
crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn adapter_ident0(this: usize, adapter: u32, flags: u32, out: *mut AdapterIdentifierPrefix) -> i32 {
        adapter_ident(0, this, adapter, flags, out)
    }
}
crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn adapter_ident1(this: usize, adapter: u32, flags: u32, out: *mut AdapterIdentifierPrefix) -> i32 {
        adapter_ident(1, this, adapter, flags, out)
    }
}
crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn adapter_mon0(this: usize, adapter: u32) -> isize {
        adapter_mon(0, this, adapter)
    }
}
crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn adapter_mon1(this: usize, adapter: u32) -> isize {
        adapter_mon(1, this, adapter)
    }
}
crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn count0(this: usize, adapter: u32, format: u32) -> u32 {
        count(0, this, adapter, format)
    }
}
crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn count1(this: usize, adapter: u32, format: u32) -> u32 {
        count(1, this, adapter, format)
    }
}
crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn enum0(this: usize, adapter: u32, format: u32, index: u32, out: *mut DisplayMode) -> i32 {
        enum_modes(0, this, adapter, format, index, out)
    }
}
crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn enum1(this: usize, adapter: u32, format: u32, index: u32, out: *mut DisplayMode) -> i32 {
        enum_modes(1, this, adapter, format, index, out)
    }
}
crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn current0(this: usize, adapter: u32, out: *mut DisplayMode) -> i32 {
        current(0, this, adapter, out)
    }
}
crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn current1(this: usize, adapter: u32, out: *mut DisplayMode) -> i32 {
        current(1, this, adapter, out)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn count_ex(this: usize, adapter: u32, filter: usize) -> u32 {
        // SAFETY: `d` is the original `GetAdapterModeCountEx` trampoline; forwarding args verbatim.
        let real = HOOKS.count_ex.call_or_default(|d| unsafe { d.call(this, adapter, filter) });
        match pane() {
            Some(p) => {
                told("GetAdapterModeCountEx", p);
                pane_count(real)
            }
            None => real,
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn enum_ex(this: usize, adapter: u32, filter: usize, index: u32, out: *mut DisplayModeEx) -> i32 {
        let real = |i: u32, out: *mut DisplayModeEx| {
            HOOKS.enum_ex.call_or(D3DERR_INVALIDCALL, |d| {
                // SAFETY: `d` is the original `EnumAdapterModesEx` trampoline; forwarding args verbatim.
                unsafe { d.call(this, adapter, filter, i, out) }
            })
        };
        let Some(p) = pane() else { return real(index, out) };
        told("EnumAdapterModesEx", p);
        if out.is_null() {
            return real(index, out);
        }
        let mut first = DisplayModeEx { size: std::mem::size_of::<DisplayModeEx>() as u32, ..DisplayModeEx::default() };
        let ok = real(0, &mut first) >= 0;
        let mut now = DisplayModeEx { size: std::mem::size_of::<DisplayModeEx>() as u32, ..DisplayModeEx::default() };
        let refresh = if HOOKS.current_ex.call_or(D3DERR_INVALIDCALL, |d| {
            // SAFETY: `d` is the original `GetAdapterDisplayModeEx` trampoline and `&mut now` is valid.
            unsafe { d.call(this, adapter, &mut now, std::ptr::null_mut()) }
        }) >= 0 {
            now.refresh
        } else {
            0
        };
        let plain = ok.then_some(DisplayMode { width: first.width, height: first.height, refresh: first.refresh, format: first.format });
        match pane_mode(index, plain, refresh, p) {
            Some(m) => {
                // SAFETY: `out` is checked non-null above and points to a caller-provided `D3DDISPLAYMODEEX`.
                unsafe { *out = DisplayModeEx { size: (*out).size, width: m.width, height: m.height, refresh: m.refresh, format: m.format, scanline: first.scanline } };
                0
            }
            None => D3DERR_INVALIDCALL,
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn current_ex(this: usize, adapter: u32, out: *mut DisplayModeEx, rotation: *mut u32) -> i32 {
        let hr = HOOKS.current_ex.call_or(D3DERR_INVALIDCALL, |d| {
            // SAFETY: `d` is the original `GetAdapterDisplayModeEx` trampoline; forwarding args verbatim.
            unsafe { d.call(this, adapter, out, rotation) }
        });
        if hr >= 0
            && !out.is_null()
            && let Some(p) = pane()
        {
            told("GetAdapterDisplayModeEx", p);
            // SAFETY: `out` is non-null and initialized by a successful `GetAdapterDisplayModeEx` call.
            unsafe { ((*out).width, (*out).height) = p };
        }
        hr
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pane_is_the_one_mode() {
        let first = DisplayMode {
            width: 640,
            height: 480,
            refresh: 60,
            format: 22,
        };
        let m = pane_mode(0, Some(first), 144, (1720, 1440)).unwrap();
        assert_eq!(
            (m.width, m.height, m.refresh, m.format),
            (1720, 1440, 144, 22)
        );
        let m = pane_mode(0, Some(first), 0, (1720, 1440)).unwrap();
        assert_eq!(m.refresh, 60, "the screen's rate unknown: the real mode's");
        assert!(
            pane_mode(1, Some(first), 144, (1720, 1440)).is_none(),
            "no second mode"
        );
        assert!(
            pane_mode(0, None, 144, (1720, 1440)).is_none(),
            "no mode in that format: none"
        );
        assert_eq!((pane_count(0), pane_count(1), pane_count(57)), (0, 1, 1));
    }

    #[test]
    fn adapter_identifier_device_name_offset_matches_d3d9_abi() {
        assert_eq!(
            std::mem::offset_of!(AdapterIdentifierPrefix, device_name),
            1024
        );
        assert_eq!(std::mem::size_of::<AdapterIdentifierPrefix>(), 1056);
    }

    #[test]
    fn single_monitor_pane_reports_one_adapter_mapped_to_pane_monitor() {
        assert_eq!(
            (
                pane_adapter_count(0),
                pane_adapter_count(1),
                pane_adapter_count(3)
            ),
            (0, 1, 1)
        );
        // Adapter 0 maps to the pane's monitor (including when the pane sits on a secondary monitor).
        assert_eq!(pane_adapter_monitor(0, 0x1001, Some(0x2002)), 0x2002);
        // Outside a single-monitor pane view, or for invalid/other adapters, pass through.
        assert_eq!(pane_adapter_monitor(0, 0x1001, None), 0x1001);
        assert_eq!(pane_adapter_monitor(0, 0, Some(0x2002)), 0);
        assert_eq!(pane_adapter_monitor(1, 0x2002, Some(0x1001)), 0x2002);

        let mut dst = [0u8; 32];
        dst[..12].copy_from_slice(b"\\\\.\\DISPLAY1");
        let mut src = [0u8; 32];
        src[..12].copy_from_slice(b"\\\\.\\DISPLAY2");
        patch_device_name(&mut dst, &src);
        assert_eq!(&dst[..13], b"\\\\.\\DISPLAY2\0");

        // An empty source leaves the existing device name untouched.
        patch_device_name(&mut dst, &[0u8; 32]);
        assert_eq!(&dst[..13], b"\\\\.\\DISPLAY2\0");
    }
}
