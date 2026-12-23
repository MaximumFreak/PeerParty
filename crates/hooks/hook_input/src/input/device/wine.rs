//! Wine XInput interface/thread detection and cloaked `&IG_` standby anchor management.

use super::*;

/// `GUID_DEVINTERFACE_WINEXINPUT` (`{6c53d5fd-6480-440f-b618-476750c5e1a6}`): Wine's
/// private XInput device interface opened by its `wine_xinput_hid_update` worker thread.
pub(in crate::input) fn is_winexinput_path(path: &[u16]) -> bool {
    const GUID: &[u8; 36] = b"6c53d5fd-6480-440f-b618-476750c5e1a6";
    path.windows(GUID.len()).any(|w| {
        w.iter()
            .zip(GUID.iter())
            .all(|(a, b)| u8::try_from(*a).is_ok_and(|c| c.to_ascii_lowercase() == *b))
    })
}

pub(super) fn is_wine_xinput_thread_name(name: &[u16]) -> bool {
    const TARGET: &[u8] = b"wine_xinput_hid_update";
    let len = name.iter().position(|c| *c == 0).unwrap_or(name.len());
    len == TARGET.len()
        && name[..len]
            .iter()
            .zip(TARGET.iter())
            .all(|(a, b)| u8::try_from(*a).is_ok_and(|c| c.to_ascii_lowercase() == *b))
}

fn thread_desc_fns() -> Option<&'static ThreadDescFns> {
    if let Some(f) = STATE.thread_desc_fns.get() {
        return f.as_ref();
    }
    if crate::watch::in_loader() {
        return None;
    }
    let kb = module("kernelbase.dll");
    let k32 = module("kernel32.dll");
    if kb.is_none() && k32.is_none() {
        return None;
    }
    let resolve = |name: &std::ffi::CStr| {
        kb.and_then(|m| proc_addr(m, name.as_ptr().cast()))
            .or_else(|| k32.and_then(|m| proc_addr(m, name.as_ptr().cast())))
    };
    STATE
        .thread_desc_fns
        .get_or_init(|| {
            let get_description = resolve(c"GetThreadDescription")?;
            let local_free = resolve(c"LocalFree")?;
            // SAFETY: Exported `GetThreadDescription` and `LocalFree` match their
            // declared Win32 signatures.
            Some(unsafe {
                ThreadDescFns {
                    get_description: std::mem::transmute::<usize, GetThreadDescriptionFn>(
                        get_description,
                    ),
                    local_free: std::mem::transmute::<usize, LocalFreeFn>(local_free),
                }
            })
        })
        .as_ref()
}

thread_local! {
    /// Cached per-thread check for Wine's `wine_xinput_hid_update` worker thread
    /// (`0` = unknown, `1` = no, `2` = yes).
    static WINE_XINPUT_THREAD: Cell<u8> = const { Cell::new(0) };
}

/// Whether the calling thread is Wine's `xinput1_3`/`xinput1_4`/`xinput9_1_0` background
/// HID worker (`wine_xinput_hid_update`), which opens and reads `GUID_DEVINTERFACE_WINEXINPUT`
/// handles asynchronously outside PeerParty's `IN_XINPUT` scope.
pub(in crate::input) fn is_wine_xinput_thread() -> bool {
    if !crate::sys::wine::is_wine() {
        return false;
    }
    match WINE_XINPUT_THREAD.with(Cell::get) {
        1 => return false,
        2 => return true,
        _ => {}
    }
    let Some(fns) = thread_desc_fns() else {
        return false;
    };
    let _err = crate::sys::win::LastErrorGuard::new();
    let mut desc: *mut u16 = std::ptr::null_mut();
    // SAFETY: `GetCurrentThread()` returns a valid pseudo-handle and `desc` is a valid
    // writable pointer slot for `GetThreadDescription`.
    let hr = unsafe {
        (fns.get_description)(
            windows_sys::Win32::System::Threading::GetCurrentThread(),
            &mut desc,
        )
    };
    let (matched, cacheable) = if hr >= 0 && !desc.is_null() {
        let mut buf = [0u16; 64];
        let mut n = 0;
        while n < buf.len() {
            // SAFETY: On `hr >= 0`, `GetThreadDescription` returns a NUL-terminated
            // UTF-16 buffer valid until `LocalFree`.
            let c = unsafe { *desc.add(n) };
            if c == 0 {
                break;
            }
            buf[n] = c;
            n += 1;
        }
        // SAFETY: `desc` was allocated by `GetThreadDescription` and is freed once here.
        unsafe { (fns.local_free)(desc.cast()) };
        (is_wine_xinput_thread_name(&buf[..n]), true)
    } else {
        if !desc.is_null() {
            // SAFETY: `desc` was allocated by `GetThreadDescription` and is freed once here.
            unsafe { (fns.local_free)(desc.cast()) };
        }
        (false, false)
    };
    if cacheable {
        WINE_XINPUT_THREAD.with(|c| c.set(if matched { 2 } else { 1 }));
    }
    matched
}

/// Whether handle `h` was opened by Wine's XInput backend (`GUID_DEVINTERFACE_WINEXINPUT`
/// or `wine_xinput_hid_update`) and must stay exempt from HID blocking.
pub(in crate::input) fn is_winexinput_handle(h: usize) -> bool {
    STATE.winexinput_handles.contains(h)
}

/// Removes closed handle `h` from the lock-free `winexinput_handles` table (called from
/// `CloseHandle` before the OS releases `h`, so a reused handle value is never left exempt).
pub(in crate::input) fn untrack_winexinput_handle(h: usize) {
    STATE.winexinput_handles.remove(h);
}

/// Whether `path` is an XInput controller's HID side (`&IG_` in it): XInput's own
/// routing and Windows.Gaming.Input's decide what a copy sees of those, and Windows'
/// gamepad stack may open it for the game, so it's never refused.
pub(in crate::input) fn is_xinput_path(path: &[u16]) -> bool {
    path.windows(4).any(|w| {
        w.iter()
            .zip(b"&ig_")
            .all(|(a, b)| u8::try_from(*a).is_ok_and(|c| c.to_ascii_lowercase() == *b))
    })
}

fn matches_anchor(d: &Hid, anchor: &Hid) -> bool {
    (anchor.inst != 0 && d.inst == anchor.inst) || (anchor.key != 0 && d.key == anchor.key)
}

/// Sets or clears the active cloaked `&IG_` standby anchor (`None` when leaving Standby).
pub(in crate::input) fn set_standby_anchor(anchor: Option<Hid>) {
    *super::super::lock_state(&STATE.standby_anchor, "device::standby_anchor") = anchor;
}

/// Latches `anchor` as the cloaked `&IG_` standby anchor only if none is latched yet,
/// preventing `raw_device_list()` from clobbering an `&IG_` handle already opened by
/// `CreateFileW` while in Standby. Returns the active anchor.
pub(in crate::input) fn latch_standby_anchor(anchor: Hid) -> Hid {
    let mut guard = super::super::lock_state(&STATE.standby_anchor, "device::standby_anchor");
    *guard.get_or_insert(anchor)
}

/// Returns the currently latched cloaked `&IG_` standby anchor, if any.
pub(in crate::input) fn standby_anchor() -> Option<Hid> {
    *super::super::lock_state(&STATE.standby_anchor, "device::standby_anchor")
}

/// Whether this copy's connected controller(s) have no matched Windows HID key (`hid_key == 0`,
/// e.g. Linux evdev under Proton/Wine, WGI overflow, or an XInput wireless receiver before
/// live-input correlation matches its `&IG_` HID) and therefore need a single cloaked carrier
/// anchor in Raw Input, HID, and DirectInput so engines discover and poll XInput/DirectInput
/// without losing their joystick handle.
pub(in crate::input) fn needs_virtual_carrier(snap: &InputSnapshot) -> bool {
    snap.any_pad_connected()
        && (0..snap.effective_pad_count()).all(|i| {
            snap.pad_at(i)
                .is_none_or(|p| !p.connected || p.hid_key == 0)
        })
}

/// Whether this copy should expose a single cloaked `&IG_` carrier anchor (either unseated
/// in Standby with `INPUT_FLAG_PAD_STANDBY`, or seated with a pure-virtual SHM pad).
pub(in crate::input) fn needs_carrier_anchor(snap: &InputSnapshot) -> bool {
    (!snap.any_pad_connected() && snap.is_pad_standby()) || needs_virtual_carrier(snap)
}

/// Whether `path` (device `d`) is the single cloaked `&IG_` carrier anchor that may be
/// opened while unseated with `INPUT_FLAG_PAD_STANDBY` or seated with a pure-virtual pad.
pub(in crate::input) fn is_standby_anchor_path(
    path: &[u16],
    d: &Hid,
    snap: &InputSnapshot,
) -> bool {
    if !needs_carrier_anchor(snap) || !d.controller {
        return false;
    }
    if !is_xinput_path(path) && !crate::sys::wine::is_wine() {
        return false;
    }
    let mut guard = super::super::lock_state(&STATE.standby_anchor, "device::standby_anchor");
    if let Some(anchor) = *guard {
        matches_anchor(d, &anchor)
    } else if d.placed() {
        *guard = Some(*d);
        true
    } else {
        false
    }
}

/// Whether open HID handle `h` (device `d`) is the cloaked carrier anchor that should read
/// at rest (and block output writes) rather than unplugging while in Standby or pure-virtual mode.
pub(in crate::input) fn is_standby_handle(h: usize, d: &Hid, snap: &InputSnapshot) -> bool {
    if !needs_carrier_anchor(snap) || !d.controller {
        return false;
    }
    let is_ig = match opened_seen(h) {
        Some(true) => true,
        Some(false) => false,
        None => place(d).is_some_and(|(_, xinput)| xinput),
    };
    if !is_ig && !crate::sys::wine::is_wine() {
        return false;
    }
    let mut guard = super::super::lock_state(&STATE.standby_anchor, "device::standby_anchor");
    if let Some(anchor) = *guard {
        matches_anchor(d, &anchor)
    } else if d.placed() {
        *guard = Some(*d);
        true
    } else {
        false
    }
}
