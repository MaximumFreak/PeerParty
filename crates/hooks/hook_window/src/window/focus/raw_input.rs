use super::super::*;

const WM_SETFOCUS: u32 = 0x0007;

/// Pure helper: adds `RIDEV_INPUTSINK` to keyboard, mouse and controller (joystick,
/// gamepad, multi-axis) raw input registrations in a split-screen session so engines
/// using Raw Input (such as Unity's New Input System) still receive `WM_INPUT` while
/// the PeerParty compositor holds Win32 foreground.
pub fn upgrade_raw_input_device(dev: &mut RawInputDevice, fallback_hwnd: isize) -> bool {
    if dev.usage_page != HID_USAGE_PAGE_GENERIC
        || !matches!(
            dev.usage,
            HID_USAGE_GENERIC_MOUSE
                | HID_USAGE_GENERIC_KEYBOARD
                | HID_USAGE_GENERIC_JOYSTICK
                | HID_USAGE_GENERIC_GAMEPAD
                | HID_USAGE_GENERIC_MULTI_AXIS
        )
        || (dev.flags & RIDEV_REMOVE) != 0
    {
        return false;
    }
    if dev.hwnd_target == 0 && fallback_hwnd != 0 {
        dev.hwnd_target = fallback_hwnd;
    }
    if dev.hwnd_target == 0 || (dev.flags & RIDEV_INPUTSINK) != 0 {
        return false;
    }
    // Windows refuses INPUTSINK beside these (the whole registration fails, and the game
    // gets no raw input at all): capturing the mouse needs the foreground anyway, and
    // EXINPUTSINK is the weaker form of the same.
    dev.flags &= !(RIDEV_CAPTUREMOUSE | RIDEV_EXINPUTSINK);
    dev.flags |= RIDEV_INPUTSINK;
    true
}

/// `PEERPARTY_SKIP=input` takes the input layer out: background Raw Input with it, which
/// without the layer's filtering hands every pane every player's keys and controllers.
pub(in crate::window) fn sinks_skipped() -> bool {
    let skipped = crate::net::skip("input");
    if skipped {
        crate::log_throttled!(1, |_| {
            log!(
                "window: PEERPARTY_SKIP=input: Raw Input stays foreground-only (no RIDEV_INPUTSINK)"
            );
        });
    }
    skipped
}

/// Pure helper: whether the `NULL`-buffer size query to `GetRegisteredRawInputDevices`
/// succeeded with a non-zero device count. On Windows, passing `NULL` when 1+ devices are
/// registered returns `u32::MAX` (`(UINT)-1`) with `ERROR_INSUFFICIENT_BUFFER` (122) and
/// writes the required count into `*puiNumDevices`.
pub(in crate::window) fn raw_input_count_ok(rc: u32, count: u32, last_error: u32) -> bool {
    const ERROR_INSUFFICIENT_BUFFER: u32 = 122;
    count > 0 && (rc != u32::MAX || last_error == ERROR_INSUFFICIENT_BUFFER)
}

pub(in crate::window) fn upgrade_registered_raw_input_sinks(fallback_hwnd: isize) {
    if sinks_skipped() {
        return;
    }
    let _err = LastErrorGuard::new();
    let Some(u32_mod) = module("user32.dll") else {
        return;
    };
    let Some(get_addr) = proc_addr(u32_mod, c"GetRegisteredRawInputDevices") else {
        return;
    };
    type GetRegisteredFn = unsafe extern "system" fn(*mut RawInputDevice, *mut u32, u32) -> u32;
    // SAFETY: `get_addr` is the `user32.dll!GetRegisteredRawInputDevices` export.
    let get_registered: GetRegisteredFn = unsafe { std::mem::transmute(get_addr) };
    let cb = std::mem::size_of::<RawInputDevice>() as u32;
    let mut count = 0u32;
    // SAFETY: NULL buffer size query writes required element count into `count`.
    let rc = unsafe { get_registered(std::ptr::null_mut(), &mut count, cb) };
    let last_err = if rc == u32::MAX {
        // SAFETY: `GetLastError` reads the calling thread's error code safely.
        unsafe { windows_sys::Win32::Foundation::GetLastError() }
    } else {
        0
    };
    if !raw_input_count_ok(rc, count, last_err) {
        return;
    }
    let mut devs = vec![
        RawInputDevice {
            usage_page: 0,
            usage: 0,
            flags: 0,
            hwnd_target: 0
        };
        count as usize
    ];
    // SAFETY: `devs` has capacity for `count` `RawInputDevice` elements of size `cb`.
    let got = unsafe { get_registered(devs.as_mut_ptr(), &mut count, cb) };
    if got == u32::MAX || got == 0 {
        return;
    }
    devs.truncate(got as usize);
    record_raw_devnotify(&devs, fallback_hwnd);
    let mut changed = Vec::new();
    for mut d in devs {
        if upgrade_raw_input_device(&mut d, fallback_hwnd) {
            changed.push(d);
        }
    }
    if changed.is_empty() {
        STATE.raw_sinks_upgraded.store(true, Ordering::Relaxed);
        return;
    }
    let ok = if let Some(h) = REGISTER_RAW_INPUT.get() {
        // SAFETY: `changed` is a valid slice of `RawInputDevice` structs of size `cb`.
        unsafe { h.call(changed.as_ptr(), changed.len() as u32, cb) }
    } else if let Some(reg_addr) = proc_addr(u32_mod, c"RegisterRawInputDevices") {
        // SAFETY: `reg_addr` is the `user32.dll!RegisterRawInputDevices` export.
        let reg: RegisterRawInputDevicesFn = unsafe { std::mem::transmute(reg_addr) };
        // SAFETY: `changed` is a valid slice of `RawInputDevice` structs of size `cb`.
        unsafe { reg(changed.as_ptr(), changed.len() as u32, cb) }
    } else {
        0
    };
    if ok != 0 {
        STATE.raw_sinks_upgraded.store(true, Ordering::Relaxed);
        log!(
            "window: enabled RIDEV_INPUTSINK on {} raw input device(s)",
            changed.len()
        );
    }
}

/// Pure helper: whether a focus-gain window message should suppress mouse-button reads
/// while dispatched so engines polling `GetAsyncKeyState` during activation don't treat
/// a pane-focus click as an in-game press.
pub(in crate::window) fn should_suppress_focus_click_buttons(
    msg: u32,
    wparam: usize,
    focus_spoof: bool,
) -> bool {
    focus_spoof
        && ((msg == WM_ACTIVATE && (wparam & 0xffff) != 0)
            || msg == WM_SETFOCUS
            || (msg == WM_NCACTIVATE && wparam != 0))
}

pub fn should_suppress_focus_loss(msg: u32, wparam: usize, focus_spoof: bool) -> bool {
    if !focus_spoof {
        return false;
    }
    match msg {
        WM_KILLFOCUS => true,
        WM_ACTIVATE => (wparam & 0xFFFF) == 0,
        WM_ACTIVATEAPP => wparam == 0,
        // Wine's X11DRV_FocusOut sends WM_CANCELMODE before changing foreground,
        // cancelling in-flight drags, menus, and pointer capture.
        WM_CANCELMODE => true,
        // The frame drawn inactive, which some engines take as the focus gone too.
        WM_NCACTIVATE => wparam == 0,
        _ => false,
    }
}

/// Pure helper: whether a `WM_CAPTURECHANGED` message (`lparam` = window gaining capture,
/// `0` if none) should be suppressed while `focus_spoof` is active. Suppresses capture
/// transfers to another process's window (`lparam != 0 && !lparam_is_ours`) as well as
/// external foreground/activation capture cancellations (`lparam == 0` while this window
/// still holds `VIRTUAL_CAPTURE`), leaving in-process `ReleaseCapture()` / `SetCapture(0)` /
/// `DestroyWindow()` (which clear `VIRTUAL_CAPTURE` first) and intra-process transfers
/// untouched.
pub fn should_suppress_capture_changed(
    msg: u32,
    lparam: isize,
    lparam_is_ours: bool,
    virtual_capture_held: bool,
    focus_spoof: bool,
) -> bool {
    focus_spoof
        && msg == WM_CAPTURECHANGED
        && ((lparam != 0 && !lparam_is_ours) || (lparam == 0 && virtual_capture_held))
}

/// Pure helper: chooses the returned HWND for `GetForegroundWindow` / `GetActiveWindow` /
/// `GetFocus`. When `focus_spoof` is active and `real` is null or belongs to another
/// process (`real_is_ours == false`), returns `primary` if known.
pub fn spoof_focus_hwnd(
    real: isize,
    real_is_ours: bool,
    primary: isize,
    focus_spoof: bool,
) -> isize {
    if focus_spoof && !real_is_ours && primary != 0 {
        primary
    } else {
        real
    }
}

pub(in crate::window) fn is_our_window(hwnd: isize) -> bool {
    if hwnd == 0 {
        return false;
    }
    let mut pid = 0u32;
    // SAFETY: `pid` is a valid writable `u32` and `GetWindowThreadProcessId` validates `hwnd`.
    unsafe { GetWindowThreadProcessId(hwnd as _, &mut pid) };
    // SAFETY: `GetCurrentProcessId` takes no arguments and cannot fail.
    pid != 0 && pid == unsafe { GetCurrentProcessId() }
}

pub(in crate::window) fn real_foreground_is_ours() -> bool {
    let real = match GET_FOREGROUND.get() {
        // SAFETY: Calls original `GetForegroundWindow` trampoline.
        Some(h) => unsafe { h.call() },
        // SAFETY: `GetForegroundWindow` takes no arguments.
        None => unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow() as isize
        },
    };
    is_our_window(real)
}

/// Pure helper: whether `SetForegroundWindow` on a game window should return true
/// without touching real Windows foreground (split-screen pane containment with focus
/// spoofing on: calling the real API either fails under Windows' foreground lock while
/// the session compositor is in front, causing engines to fall back to windowed mode, or
/// steals real foreground from the session).
pub fn spoof_foreground_call(is_contained: bool, focus_spoof: bool) -> bool {
    is_contained && focus_spoof
}

crate::sys::ffi::ffi_fn! {
    pub(in crate::window) unsafe extern "system" fn detour_get_foreground() -> isize {
        let real = GET_FOREGROUND.get().map_or(0, |h| {
            // SAFETY: Calls original `GetForegroundWindow` trampoline.
            unsafe { h.call() }
        });
        let spoof = STATE.focus_spoof.load(Ordering::Relaxed);
        // The game's own window (the usual answer) is ours: no lookups.
        if !spoof || (real != 0 && real as usize == STATE.primary_hwnd.load(Ordering::Relaxed)) {
            return real;
        }
        spoof_focus_hwnd(real, is_our_window(real), live_primary(), true)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(in crate::window) unsafe extern "system" fn detour_set_foreground_window(h: isize) -> i32 {
        maybe_promote_contained(h);
        if spoof_foreground_call(contained(h).is_some(), STATE.focus_spoof.load(Ordering::Relaxed)) {
            crate::log_throttled!(3, |_| {
                log!("window: the game called SetForegroundWindow(0x{h:x}) on its pane window: answered true without stealing the session's foreground");
            });
            return 1;
        }
        SET_FOREGROUND.get().map_or(0, |f| {
            // SAFETY: Forwards `h` to original `SetForegroundWindow`.
            unsafe { f.call(h) }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    pub(in crate::window) unsafe extern "system" fn detour_bring_window_to_top(h: isize) -> i32 {
        maybe_promote_contained(h);
        if contained(h).is_some() {
            crate::log_throttled!(3, |_| {
                log!("window: the game called BringWindowToTop(0x{h:x}) on its pane window: kept behind the session's window");
            });
            return 1;
        }
        BRING_TO_TOP.get().map_or(0, |f| {
            // SAFETY: Forwards `h` to original `BringWindowToTop`.
            unsafe { f.call(h) }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    pub(in crate::window) unsafe extern "system" fn detour_get_active() -> isize {
        let real = GET_ACTIVE.get().map_or(0, |h| {
            // SAFETY: Calls original `GetActiveWindow` trampoline.
            unsafe { h.call() }
        });
        let spoof = STATE.focus_spoof.load(Ordering::Relaxed);
        // The game's own window (the usual answer) is ours: no lookups.
        if !spoof || (real != 0 && real as usize == STATE.primary_hwnd.load(Ordering::Relaxed)) {
            return real;
        }
        spoof_focus_hwnd(real, is_our_window(real), live_primary(), true)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(in crate::window) unsafe extern "system" fn detour_get_focus() -> isize {
        let real = GET_FOCUS.get().map_or(0, |h| {
            // SAFETY: Calls original `GetFocus` trampoline.
            unsafe { h.call() }
        });
        let spoof = STATE.focus_spoof.load(Ordering::Relaxed);
        // The game's own window (the usual answer) is ours: no lookups.
        if !spoof || (real != 0 && real as usize == STATE.primary_hwnd.load(Ordering::Relaxed)) {
            return real;
        }
        spoof_focus_hwnd(real, is_our_window(real), live_primary(), true)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(in crate::window) unsafe extern "system" fn detour_register_raw_input(
        devices: *const RawInputDevice,
        count: u32,
        cb_size: u32,
    ) -> i32 {
        let Some(hook) = REGISTER_RAW_INPUT.get() else { return 0 };
        if !wants_hooks() || sinks_skipped() || devices.is_null() || count == 0 || count > 64
            || cb_size as usize != std::mem::size_of::<RawInputDevice>()
            || !crate::sys::win::readable(devices as usize, count as usize * std::mem::size_of::<RawInputDevice>())
        {
            // SAFETY: Forwards caller arguments to original `RegisterRawInputDevices`.
            return unsafe { hook.call(devices, count, cb_size) };
        }
        // SAFETY: `devices` is non-null, `count` is in `1..=64`, `cb_size` matches, and the
        // full byte span is readable. `bounded_slice` checks alignment and span bounds.
        let Some(slice) = (unsafe { crate::sys::ffi::bounded_slice(devices, count as usize, 64) }) else {
            // SAFETY: Forwards caller arguments to original `RegisterRawInputDevices`.
            return unsafe { hook.call(devices, count, cb_size) };
        };
        let mut patched_buf = [RawInputDevice {
            usage_page: 0,
            usage: 0,
            flags: 0,
            hwnd_target: 0,
        }; 64];
        patched_buf[..count as usize].copy_from_slice(slice);
        let patched = &mut patched_buf[..count as usize];
        let fallback = STATE.primary_hwnd.load(Ordering::Relaxed) as isize;
        let mut upgraded = 0usize;
        for d in &mut *patched {
            if upgrade_raw_input_device(d, fallback) {
                upgraded += 1;
            }
        }
        if upgraded > 0 {
            // SAFETY: `patched` is a valid slice of `RawInputDevice` structs of size `cb_size`.
            let rc = unsafe { hook.call(patched.as_ptr(), patched.len() as u32, cb_size) };
            if rc != 0 {
                record_raw_devnotify(patched, fallback);
                STATE.raw_sinks_upgraded.store(true, Ordering::Relaxed);
                crate::log_throttled!(4, |_| {
                    let summary: Vec<String> = patched
                        .iter()
                        .map(|d| format!("{}:{} flags={:#x} hwnd=0x{:x}", d.usage_page, d.usage, d.flags, d.hwnd_target as usize))
                        .collect();
                    log!("window: RegisterRawInputDevices upgraded {upgraded} of {count} device(s) to RIDEV_INPUTSINK [{}]", summary.join(", "));
                });
                return rc;
            }
        }
        // SAFETY: Forwards original caller arguments to `RegisterRawInputDevices`.
        let rc = unsafe { hook.call(devices, count, cb_size) };
        if rc != 0 {
            record_raw_devnotify(slice, fallback);
            crate::log_throttled!(4, |_| {
                let summary: Vec<String> = slice
                    .iter()
                    .map(|d| format!("{}:{} flags={:#x} hwnd=0x{:x}", d.usage_page, d.usage, d.flags, d.hwnd_target as usize))
                    .collect();
                log!("window: RegisterRawInputDevices passed through {count} device(s) [{}]", summary.join(", "));
            });
        }
        rc
    }
}
