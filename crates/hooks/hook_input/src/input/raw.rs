use super::seat::*;
use super::xinput::*;
use super::*;

/// A raw-input keyboard or mouse report kept for the game while the overlay showed: a
/// press or a motion, not a key or button let go.
pub(super) fn note_raw_reached(kind: u32, report: &[u8], header: usize) {
    if !overlay::visible() {
        return;
    }
    match kind {
        RIM_TYPEKEYBOARD
            if report
                .get(header + 2..header + 4)
                .and_then(|s| s.first_chunk::<2>().copied())
                .is_some_and(|b| u16::from_le_bytes(b) & RI_KEY_BREAK == 0) =>
        {
            GLOBALS
                .overlay_hold
                .reached_raw_keys
                .fetch_add(1, Ordering::Relaxed);
        }
        RIM_TYPEMOUSE if raw_mouse_input(report, header) => {
            GLOBALS
                .overlay_hold
                .reached_raw_mouse
                .fetch_add(1, Ordering::Relaxed);
        }
        _ => {}
    }
}

/// Whether a raw mouse report (its header `header` bytes) carries motion, a wheel turn or a
/// button press, not only buttons let go. RAWMOUSE as `releases_only_at` has it:
/// usButtonFlags at 4, lLastX at 12, lLastY at 16.
pub(super) fn raw_mouse_input(report: &[u8], header: usize) -> bool {
    let Some(m) = report.get(header..header + 20) else {
        return false;
    };
    let btns = m
        .get(4..6)
        .and_then(|s| s.first_chunk::<2>().copied())
        .map_or(0, u16::from_le_bytes);
    let lx = m
        .get(12..16)
        .and_then(|s| s.first_chunk::<4>().copied())
        .map_or(0, i32::from_le_bytes);
    let ly = m
        .get(16..20)
        .and_then(|s| s.first_chunk::<4>().copied())
        .map_or(0, i32::from_le_bytes);
    btns & !MOUSE_UPS != 0 || lx != 0 || ly != 0
}

pub(super) fn hook_raw_input() -> usize {
    let Some(m) = module("user32.dll") else {
        return 0;
    };
    let data_addr = proc_addr(m, c"GetRawInputData".as_ptr().cast());
    let buffer_addr = proc_addr(m, c"GetRawInputBuffer".as_ptr().cast());
    let list_addr = proc_addr(m, c"GetRawInputDeviceList".as_ptr().cast());
    let info_w_addr = proc_addr(m, c"GetRawInputDeviceInfoW".as_ptr().cast());
    let info_a_addr = proc_addr(m, c"GetRawInputDeviceInfoA".as_ptr().cast());
    let mut n = 0;
    crate::sys::detour::batch(|| {
        if let Some(a) = data_addr {
            n += arm_detour(
                &GLOBALS.detours.raw.data,
                a,
                raw_input_data as GetRawInputData,
                "GetRawInputData",
            );
        }
        if let Some(a) = buffer_addr {
            n += arm_detour(
                &GLOBALS.detours.raw.buffer,
                a,
                raw_input_buffer as GetRawInputBuffer,
                "GetRawInputBuffer",
            );
        }
        if let Some(a) = list_addr {
            n += arm_detour(
                &GLOBALS.detours.raw.list,
                a,
                raw_device_list as GetRawInputDeviceList,
                "GetRawInputDeviceList",
            );
        }
        if let Some(a) = info_w_addr {
            n += arm_detour(
                &GLOBALS.detours.raw.info_w,
                a,
                raw_device_info_w as GetRawInputDeviceInfo,
                "GetRawInputDeviceInfoW",
            );
        }
        if let Some(a) = info_a_addr {
            n += arm_detour(
                &GLOBALS.detours.raw.info_a,
                a,
                raw_device_info_a as GetRawInputDeviceInfo,
                "GetRawInputDeviceInfoA",
            );
        }
    });
    n
}

/// Calls the real `GetRawInputDeviceInfoW` trampoline once hooked: device.rs asks
/// devices' paths, which the hook itself would ask again.
///
/// # Safety
/// Caller guarantees `data` and `size` satisfy `GetRawInputDeviceInfoW` preconditions.
pub(super) unsafe fn call_real_raw_device_info_w(
    dev: isize,
    cmd: u32,
    data: *mut u8,
    size: *mut u32,
) -> Option<u32> {
    let h = GLOBALS.detours.raw.info_w.get()?;
    // SAFETY: `h` is the live detour trampoline for `GetRawInputDeviceInfoW`, and caller
    // guarantees valid arguments.
    Some(unsafe { h.call(dev, cmd, data, size) })
}

/// Picks the best `&IG_` Raw Input anchor handle for Standby mode, preferring the lowest
/// `&IG_NN` index (`&IG_00` first so engines map it to XInput slot 0).
#[cfg(test)]
pub(super) fn pick_standby_ig_anchor(candidates: &[(isize, Option<u8>)]) -> Option<isize> {
    candidates
        .iter()
        .min_by_key(|&&(_, ig)| ig.unwrap_or(u8::MAX))
        .map(|&(h, _)| h)
}

/// Raw Input's device information: another player's game controller isn't there for a
/// split-screen copy (a handle kept from before the list left it out: not found), except
/// for the cloaked `&IG_` standby anchor while unseated with `INPUT_FLAG_PAD_STANDBY`.
fn raw_device_info_blocked(dev: isize) -> bool {
    if let Policy::Virtual(snap) = topology() {
        let is_standby_anchor = device::needs_carrier_anchor(&snap)
            && dev != 0
            && dev
                == GLOBALS
                    .raw_counters
                    .standby_raw_handle
                    .load(Ordering::Relaxed);
        if !is_standby_anchor
            && let Some(d) = device::of_raw(dev)
            && device::is_others(&d, &snap)
        {
            // SAFETY: Setting thread-local last error before returning failure sentinel.
            unsafe {
                windows_sys::Win32::Foundation::SetLastError(
                    windows_sys::Win32::Foundation::ERROR_INVALID_HANDLE,
                );
            }
            return true;
        }
    }
    false
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn raw_device_info_w(dev: isize, cmd: u32, data: *mut u8, size: *mut u32) -> u32 {
        if raw_device_info_blocked(dev) {
            return u32::MAX;
        }
        // SAFETY: Forwards the caller's `GetRawInputDeviceInfoW` arguments to the real export.
        GLOBALS.detours.raw.info_w.call_or(u32::MAX, |h| unsafe { h.call(dev, cmd, data, size) })
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn raw_device_info_a(dev: isize, cmd: u32, data: *mut u8, size: *mut u32) -> u32 {
        if raw_device_info_blocked(dev) {
            return u32::MAX;
        }
        // SAFETY: Forwards the caller's `GetRawInputDeviceInfoA` arguments to the real export.
        GLOBALS.detours.raw.info_a.call_or(u32::MAX, |h| unsafe { h.call(dev, cmd, data, size) })
    }
}

/// `RAWINPUTDEVICELIST`: the device's handle and its type.
#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct RawDevice {
    pub(super) handle: isize,
    pub(super) kind: u32,
}

pub(super) const ERROR_INSUFFICIENT_BUFFER: u32 = 122;

/// Consolidated lock-free log-once flags and WOW64 cache for Raw Input hooks.
///
/// Lock discipline: completely lock-free (`AtomicBool` + `OnceLock`) so Raw Input
/// filtering never blocks on a mutex.
struct RawState {
    standby_raw_told: AtomicBool,
    dropped_list_told: AtomicBool,
    keyboard_read_told: AtomicBool,
    mouse_read_told: AtomicBool,
    wow64: OnceLock<bool>,
}

impl RawState {
    const fn new() -> Self {
        Self {
            standby_raw_told: AtomicBool::new(false),
            dropped_list_told: AtomicBool::new(false),
            keyboard_read_told: AtomicBool::new(false),
            mouse_read_told: AtomicBool::new(false),
            wow64: OnceLock::new(),
        }
    }
}

static STATE: RawState = RawState::new();

thread_local! {
    /// Inside `raw_device_list` on this thread: a hook of another program's on what the
    /// filter calls (an overlay's, of the HID functions) asked for the list again. That
    /// call gets the real list, or the two would call each other until the stack ran out.
    static LISTING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

crate::sys::ffi::ffi_fn! {
    /// Raw Input's devices, without other players' game controllers in a split-screen copy
    /// (`device::is_others`): the copy never learns they're there.
    pub(super) unsafe extern "system" fn raw_device_list(list: *mut RawDevice, count: *mut u32, size: u32) -> u32 {
        let Some(real) = GLOBALS.detours.raw.list.get() else { return u32::MAX };
        if LISTING.with(|l| l.replace(true)) {
            // SAFETY: Reentrant call forwards directly to the real `GetRawInputDeviceList`.
            return unsafe { real.call(list, count, size) };
        }
        struct Done;
        impl Drop for Done {
            fn drop(&mut self) {
                LISTING.with(|l| l.set(false));
            }
        }
        let _done = Done;
        // SAFETY: Outside virtual topology, forwards directly to the real `GetRawInputDeviceList`.
        let Policy::Virtual(snap) = topology() else { return unsafe { real.call(list, count, size) } };
        GLOBALS.raw_counters.raw_list_probes.fetch_add(1, Ordering::Relaxed);
        if count.is_null() || size as usize != size_of::<RawDevice>() {
            // SAFETY: Invalid buffer arguments are delegated to the real `GetRawInputDeviceList`.
            return unsafe { real.call(list, count, size) };
        }
        let mut stack_buf = [RawDevice { handle: 0, kind: 0 }; 32];
        let mut heap_buf: Vec<RawDevice> = Vec::new();
        let mut fetched: Option<usize> = None;
        let mut on_heap = false;
        for _ in 0..4 {
            let mut room = 32u32;
            // SAFETY: `stack_buf` holds 32 `RawDevice` entries.
            let got = unsafe { real.call(stack_buf.as_mut_ptr(), &mut room, size) };
            if got != u32::MAX { fetched = Some(got as usize); break; }
            let mut n = 0u32;
            // SAFETY: Queries required device count with null output list.
            if unsafe { real.call(std::ptr::null_mut(), &mut n, size) } == u32::MAX {
                // SAFETY: Forwards caller arguments when querying device count fails.
                return unsafe { real.call(list, count, size) };
            }
            if n as usize > 32 {
                heap_buf.resize(n as usize + 4, RawDevice { handle: 0, kind: 0 });
                let mut hroom = heap_buf.len() as u32;
                // SAFETY: `heap_buf` holds `hroom` `RawDevice` entries.
                let hgot = unsafe { real.call(heap_buf.as_mut_ptr(), &mut hroom, size) };
                if hgot != u32::MAX { heap_buf.truncate(hgot as usize); fetched = Some(heap_buf.len()); on_heap = true; break; }
                heap_buf.clear();
            }
        }
        let Some(before) = fetched else {
            // SAFETY: Retry loop exhausted; forwards caller arguments to the real export.
            return unsafe { real.call(list, count, size) };
        };
        let n_slice = before.min(stack_buf.len());
        let all: &mut [RawDevice] = if on_heap { &mut heap_buf } else { stack_buf.get_mut(..n_slice).unwrap_or(&mut []) };
        let standby_anchor = if device::needs_carrier_anchor(&snap) {
            let is_wine = crate::sys::wine::is_wine();
            let latched = device::standby_anchor();
            let mut latched_match = None;
            let mut best_ig: Option<(isize, Option<u8>, device::Hid)> = None;
            let mut wine_first: Option<(isize, device::Hid)> = None;
            for d in all.iter().filter(|d| d.kind == RIM_TYPEHID) {
                let (Some(h), ig) = device::of_raw_with_ig(d.handle) else {
                    continue;
                };
                if !h.controller {
                    continue;
                }
                if let Some(a) = latched
                    && latched_match.is_none()
                    && (is_wine || ig.is_some())
                    && ((a.inst != 0 && h.inst == a.inst) || (a.key != 0 && h.key == a.key))
                {
                    latched_match = Some((d.handle, h));
                }
                if let Some(ig_idx) = ig {
                    let take = match &best_ig {
                        None => true,
                        Some((_, cur_ig, _)) => match (cur_ig, ig_idx) {
                            (Some(c), Some(n)) => n < *c,
                            (None, Some(_)) => true,
                            _ => false,
                        },
                    };
                    if take {
                        best_ig = Some((d.handle, ig_idx, h));
                    }
                } else if is_wine && wine_first.is_none() {
                    wine_first = Some((d.handle, h));
                }
            }
            let picked = latched_match
                .or_else(|| best_ig.map(|(handle, _, h)| (handle, h)))
                .or(wine_first);
            let chosen = picked.as_ref().map_or(0, |(handle, _)| *handle);
            GLOBALS
                .raw_counters
                .standby_raw_handle
                .store(chosen, Ordering::Relaxed);
            if let Some((_, h)) = picked {
                let _ = device::latch_standby_anchor(h);
            }
            if chosen != 0 {
                if !snap.any_pad_connected() {
                    GLOBALS.xinput.was_standby.store(true, Ordering::Relaxed);
                }
                if !STATE.standby_raw_told.swap(true, Ordering::Relaxed) {
                    log!("input: Raw Input's device list exposing cloaked &IG_ carrier anchor (handle=0x{:x})", chosen as usize);
                }
            }
            chosen
        } else {
            GLOBALS.raw_counters.standby_raw_handle.store(0, Ordering::Relaxed);
            device::set_standby_anchor(None);
            0
        };
        let mut dropped: Option<Vec<String>> = (!STATE.dropped_list_told.load(Ordering::Relaxed)).then(Vec::new);
        let mut kept_len = 0usize;
        for read_i in 0..before {
            let Some(&d) = all.get(read_i) else { break };
            let keep = match d.kind {
                RIM_TYPEHID if standby_anchor != 0 && d.handle == standby_anchor => true,
                RIM_TYPEHID => match device::of_raw(d.handle).filter(|h| device::is_others(h, &snap)) {
                    Some(h) => {
                        if let Some(list) = &mut dropped {
                            list.push(format!("{:04x}:{:04x}", h.vid, h.pid));
                        }
                        false
                    }
                    None => true,
                },
                RIM_TYPEKEYBOARD if snap.keyboard.device_key != 0 => device::kbm_key_of_raw(d.handle) == snap.keyboard.device_key,
                RIM_TYPEMOUSE if snap.mouse.device_key != 0 => device::kbm_key_of_raw(d.handle) == snap.mouse.device_key,
                _ => true,
            };
            if keep {
                if let Some(dst) = all.get_mut(kept_len) { *dst = d; }
                kept_len += 1;
            }
        }
        if before != kept_len && !STATE.dropped_list_told.swap(true, Ordering::Relaxed) {
            let summary = dropped.map(|v| v.join(", ")).unwrap_or_default();
            log!("input: Raw Input's device list leaves out {} other players' controllers ({})", before - kept_len, summary);
        }
        let n = kept_len as u32;
        if list.is_null() {
            // SAFETY: Checked `count` is non-null.
            unsafe { *count = n };
            return 0;
        }
        // SAFETY: Checked `count` is non-null.
        if unsafe { *count } < n {
            // SAFETY: Checked `count` is non-null; reports required element count.
            unsafe { *count = n };
            // SAFETY: Sets thread-local error for undersized caller buffer.
            unsafe { windows_sys::Win32::Foundation::SetLastError(ERROR_INSUFFICIENT_BUFFER) };
            return u32::MAX;
        }
        // SAFETY: Caller buffer `list` has room for at least `n == kept_len` `RawDevice` entries.
        unsafe { std::ptr::copy_nonoverlapping(all.as_ptr(), list, kept_len) };
        n
    }
}

pub(super) const RID_INPUT: u32 = 0x1000_0003;
pub(super) const RIM_TYPEMOUSE: u32 = 0;
pub(super) const RIM_TYPEKEYBOARD: u32 = 1;
pub(super) const RIM_TYPEHID: u32 = 2;
/// `size_of::<RAWMOUSE>()` on both x86 and x64 Windows (`usFlags` through `ulExtraInformation`).
pub(super) const RAWMOUSE_SIZE: usize = 24;

/// Pure helper: finalizes `GetRawInputData`'s return value after `keep_raw`.
/// For a kept report, returns `rc`. For a blocked `RIM_TYPEMOUSE` report carrying a full
/// `RAWMOUSE` payload, zeroes `RAWMOUSE` (`usFlags`, buttons, deltas, extra info) and
/// returns `rc` so callers that treat `(UINT)-1` as a platform error (such as GLFW with
/// `GLFW_RAW_MOUSE_MOTION`) receive a harmless relative `(0, 0)` no-op instead of error
/// spam. Other blocked types (`RIM_TYPEHID`, `RIM_TYPEKEYBOARD`, or truncated reports)
/// return `u32::MAX`.
pub(super) fn finalize_raw_input_data(
    report: &mut [u8],
    header: usize,
    rc: u32,
    kept: bool,
) -> u32 {
    if kept {
        return rc;
    }
    if let Some(kind_bytes) = report.first_chunk::<4>().copied()
        && u32::from_le_bytes(kind_bytes) == RIM_TYPEMOUSE
        && let Some(payload) = report.get_mut(header..header + RAWMOUSE_SIZE)
    {
        payload.fill(0);
        return rc;
    }
    u32::MAX
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn raw_input_data(h: isize, cmd: u32, data: *mut u8, size: *mut u32, header: u32) -> u32 {
        let Some(d) = GLOBALS.detours.raw.data.get() else { return u32::MAX };
        // SAFETY: Forwards the caller's `GetRawInputData` arguments to the real export.
        let rc = unsafe { d.call(h, cmd, data, size, header) };
        if cmd != RID_INPUT || data.is_null() || rc == u32::MAX || (rc as usize) < RAW_HEADER {
            return rc;
        }
        // `rc`: the bytes written to `data` (the process's own layout, whatever Windows'
        // is: `GetRawInputData` converts it).
        // SAFETY: `data` is non-null and the real `GetRawInputData` wrote `rc` bytes into it.
        let report = unsafe { std::slice::from_raw_parts_mut(data, rc as usize) };
        let (kind, pol) = match report.first_chunk::<4>().copied().map(u32::from_le_bytes) {
            Some(k @ (RIM_TYPEKEYBOARD | RIM_TYPEMOUSE)) => (k, Ok(kbm::kbm_policy())),
            Some(k @ RIM_TYPEHID) => (k, Err(policy())),
            _ => return rc,
        };
        if matches!(&pol, Ok(kbm::KbmPolicy::PassThrough) if !has_overlay_hotkeys())
            || matches!(&pol, Err(Policy::PassThrough))
        {
            return rc;
        }
        let err = crate::sys::win::LastErrorGuard::new();
        let kept = match &pol {
            Ok(p) => keep_raw_kbm(report, RAW_HEADER, kind, p),
            Err(p) => keep_raw_with(report, RAW_HEADER, p),
        };
        let res = finalize_raw_input_data(report, RAW_HEADER, rc, kept);
        if res == u32::MAX {
            err.disarm();
            // SAFETY: Sets thread-local error for a suppressed raw input report.
            unsafe {
                windows_sys::Win32::Foundation::SetLastError(
                    windows_sys::Win32::Foundation::ERROR_INVALID_HANDLE,
                );
            }
        }
        res
    }
}

/// Whether one raw input report (`RAWINPUT`, a `header`-byte header first) reaches the
/// game now, as it is or rewritten (`releases_only`). Only game controllers are held
/// back from a copy: another HID device (a headset's buttons, a touchpad) is no
/// player's. While the overlay shows, a mouse's and a keyboard's reports are held too, in
/// a copy not in split screen as well: the launcher's low-level mouse hook stops the clicks
/// but not the relative motion Windows hands to raw input, so the camera would still turn;
/// its keyboard hook takes the keys, but Windows silently removes a low-level hook that
/// exceeds its timeout, so this is a second barrier. Counts the reports it holds back,
/// whole or not (`GLOBALS.overlay_hold.held_raw`, `GLOBALS.overlay_hold.held_raw_keys`, `GLOBALS.overlay_hold.held_raw_mouse`).
/// Pure helper: rewrites `RAWINPUTHEADER.wParam` from `RIM_INPUTSINK` (1) to `RIM_INPUT`
/// (0) in a `header`-byte header (16 bytes for 32-bit, 24 bytes for 64-bit / WOW64) so
/// split-screen copies treat kept Raw Input reports as foreground input. Returns true if
/// the header was modified.
pub(crate) fn spoof_raw_foreground(report: &mut [u8], header: usize) -> bool {
    if header < 16 || !(header - 8).is_multiple_of(2) || report.len() < header {
        return false;
    }
    let wparam_off = 8 + (header - 8) / 2;
    let Some(wparam) = report.get_mut(wparam_off..header) else {
        return false;
    };
    if let Some((first, rest)) = wparam.split_first_mut()
        && *first == 1
        && rest.iter().all(|&b| b == 0)
    {
        *first = 0;
        true
    } else {
        false
    }
}

#[cfg(test)]
pub(super) fn keep_raw(report: &mut [u8], header: usize) -> bool {
    if report.len() < header {
        return true;
    }
    match report.first_chunk::<4>().copied().map(u32::from_le_bytes) {
        Some(k @ (RIM_TYPEKEYBOARD | RIM_TYPEMOUSE)) => {
            keep_raw_kbm(report, header, k, &kbm::kbm_policy())
        }
        Some(RIM_TYPEHID) => keep_raw_with(report, header, &policy()),
        _ => true,
    }
}

fn raw_dev_handle(report: &[u8]) -> isize {
    let mut b = [0u8; size_of::<isize>()];
    if let Some(src) = report.get(8..8 + size_of::<isize>()) {
        b.copy_from_slice(src);
    }
    isize::from_le_bytes(b)
}

fn keep_raw_kbm(report: &mut [u8], header: usize, kind: u32, pol: &kbm::KbmPolicy) -> bool {
    if kind == RIM_TYPEKEYBOARD
        && let Some(flags_bytes) = report
            .get(header + 2..header + 4)
            .and_then(|s| s.first_chunk::<2>().copied())
        && let Some(vk_bytes) = report
            .get(header + 6..header + 8)
            .and_then(|s| s.first_chunk::<2>().copied())
    {
        let flags = u16::from_le_bytes(flags_bytes);
        let vk = u16::from_le_bytes(vk_bytes);
        // Drop Windows keys in contained virtual panes so frameworks never trigger
        // fullscreen minimize/deactivate paths on Raw Input keyboard reports.
        if matches!(pol, kbm::KbmPolicy::Virtual(..)) && matches!(vk, 0x5B | 0x5C) {
            return false;
        }
        // Mask claimed `Shift+<vk>` overlay hotkeys from Raw Input keyboard reports in all
        // policies so neither the game nor an in-process overlay opens on PeerParty's chord.
        if has_overlay_hotkeys()
            && suppress_raw_keyboard_hotkey(vk, flags & 1 != 0, real_shift_down)
        {
            return false;
        }
    }
    let mut overlay_held = false;
    let mut other_kbm_dev = false;
    let block = match pol {
        kbm::KbmPolicy::PassThrough => false,
        kbm::KbmPolicy::BlockAll => {
            overlay_held = !shm::attached() && overlay::visible();
            shm::attached() || overlay_held
        }
        kbm::KbmPolicy::Virtual(kb, mouse) => match kind {
            RIM_TYPEKEYBOARD => {
                if !STATE.keyboard_read_told.swap(true, Ordering::Relaxed) {
                    log!(
                        "input: the game reads Raw Input keyboard (active={}, device_key={:#x})",
                        kb.active,
                        kb.device_key
                    );
                }
                if kb.device_key != 0 {
                    let match_dev = device::kbm_key_of_raw(raw_dev_handle(report)) == kb.device_key;
                    if !match_dev {
                        other_kbm_dev = true;
                    }
                    !kb.active || !match_dev
                } else {
                    !kb.active
                }
            }
            RIM_TYPEMOUSE => {
                if !STATE.mouse_read_told.swap(true, Ordering::Relaxed) {
                    log!(
                        "input: the game reads Raw Input mouse (active={}, device_key={:#x})",
                        mouse.active,
                        mouse.device_key
                    );
                }
                if mouse.device_key != 0 {
                    let match_dev =
                        device::kbm_key_of_raw(raw_dev_handle(report)) == mouse.device_key;
                    if !match_dev {
                        other_kbm_dev = true;
                    }
                    !mouse.active || !match_dev
                } else {
                    !mouse.active
                }
            }
            _ => false,
        },
    };
    let held_input = overlay_held && kind == RIM_TYPEMOUSE && raw_mouse_input(report, header);
    let kept = !block
        || (!other_kbm_dev
            && (shm::attached() || overlay_held)
            && releases_only_at(kind, report, header));
    if kept && matches!(pol, kbm::KbmPolicy::Virtual(..)) && spoof_raw_foreground(report, header) {
        crate::log_throttled!(1, |_| {
            log!("input: rewrote RAWINPUTHEADER.wParam from RIM_INPUTSINK to RIM_INPUT");
        });
    }
    if overlay_held && kept {
        note_raw_reached(kind, report, header);
    }
    if !kept || held_input {
        let count = match (overlay_held, kind) {
            (false, _) => &GLOBALS.overlay_hold.held_raw,
            (true, RIM_TYPEKEYBOARD) => &GLOBALS.overlay_hold.held_raw_keys,
            (true, _) => &GLOBALS.overlay_hold.held_raw_mouse,
        };
        count.fetch_add(1, Ordering::Relaxed);
    }
    kept
}

pub(super) fn keep_raw_with(report: &mut [u8], header: usize, pol: &Policy) -> bool {
    if report.len() < header {
        return true;
    }
    let Some(kind_bytes) = report.first_chunk::<4>().copied() else {
        return true;
    };
    let kind = u32::from_le_bytes(kind_bytes);
    if matches!(kind, RIM_TYPEKEYBOARD | RIM_TYPEMOUSE) {
        let kp = match pol {
            Policy::PassThrough => kbm::KbmPolicy::PassThrough,
            Policy::BlockAll => kbm::KbmPolicy::BlockAll,
            Policy::Virtual(s) => kbm::KbmPolicy::Virtual(s.keyboard, s.mouse),
        };
        return keep_raw_kbm(report, header, kind, &kp);
    }
    let block = match pol {
        Policy::PassThrough => false,
        Policy::BlockAll => match kind {
            RIM_TYPEHID => device::of_raw(raw_dev_handle(report)).is_none_or(|d| d.controller),
            _ => false,
        },
        Policy::Virtual(snap) => match kind {
            RIM_TYPEHID => {
                first_use(
                    &GLOBALS.api_usage.raw_hid,
                    "Raw Input reports from HID controllers (only its own reach it)",
                );
                match device::of_raw(raw_dev_handle(report)) {
                    Some(d) if device::is_own(&d, snap) => {
                        note_own_hid_read(device::own_hid_key(&d, snap));
                        GLOBALS
                            .raw_counters
                            .raw_hid_kept
                            .fetch_add(1, Ordering::Relaxed);
                        false
                    }
                    Some(d) if !d.controller => false,
                    other => {
                        if GLOBALS
                            .raw_counters
                            .raw_hid_dropped
                            .fetch_add(1, Ordering::Relaxed)
                            == 0
                        {
                            match other {
                                Some(d) => log!(
                                    "input: Raw Input HID dropped report from {:04x}:{:04x} (inst={:#x}, key={:#x}; seat connected={}, xinput_slot={:?}, hid_key={:#x})",
                                    d.vid,
                                    d.pid,
                                    d.inst,
                                    d.key,
                                    snap.pad.connected,
                                    snap.pad.xinput_slot,
                                    snap.pad.hid_key
                                ),
                                None => log!(
                                    "input: Raw Input HID dropped report from unknown device (seat connected={}, xinput_slot={:?}, hid_key={:#x})",
                                    snap.pad.connected,
                                    snap.pad.xinput_slot,
                                    snap.pad.hid_key
                                ),
                            }
                        }
                        true
                    }
                }
            }
            _ => false,
        },
    };
    let kept = !block;
    if kept && matches!(pol, Policy::Virtual(_)) && spoof_raw_foreground(report, header) {
        crate::log_throttled!(1, |_| {
            log!("input: rewrote RAWINPUTHEADER.wParam from RIM_INPUTSINK to RIM_INPUT");
        });
    }
    if !kept {
        GLOBALS
            .overlay_hold
            .held_raw
            .fetch_add(1, Ordering::Relaxed);
    }
    kept
}

/// Whether this is a 32-bit process on 64-bit Windows (WOW64, on x64 or Arm).
pub(super) fn wow64() -> bool {
    *STATE.wow64.get_or_init(|| {
        if size_of::<usize>() == 8 {
            return false;
        }
        let mut wow = 0i32;
        // SAFETY: `GetCurrentProcess` returns a pseudo-handle and `wow` is a writable stack out-pointer.
        let ok = unsafe {
            windows_sys::Win32::System::Threading::IsWow64Process(
                windows_sys::Win32::System::Threading::GetCurrentProcess(),
                &mut wow,
            )
        };
        ok != 0 && wow != 0
    })
}

/// `GetRawInputBuffer`'s reports' header size and alignment in this process: a 32-bit
/// game on 64-bit Windows gets 64-bit headers (24 bytes, the handle and WPARAM 8 bytes
/// each) on 8-byte boundaries, which the 32-bit headers' own sizes don't say.
pub(super) fn batch_layout() -> (usize, usize) {
    if size_of::<usize>() == 8 || wow64() {
        (24, 8)
    } else {
        (16, 4)
    }
}

/// Maximum consecutive all-filtered batches drained per `GetRawInputBuffer` call so
/// callers that stop on `0` (such as SDL3's `WIN_PollRawInput`) don't stall when another
/// seat's packets fill a batch ahead of this seat's packets.
const MAX_BUFFER_DRAIN_ITERS: usize = 32;

/// Pure helper: repeatedly invokes `fetch(capacity)` and `filter(n)` while batches contain
/// only filtered-out packets (`n > 0 && kept == 0`), up to `max_iters`.
pub(super) fn drain_filtered_batches(
    capacity: u32,
    max_iters: usize,
    mut fetch: impl FnMut(u32) -> u32,
    mut filter: impl FnMut(u32) -> u32,
) -> u32 {
    for _ in 0..max_iters {
        let n = fetch(capacity);
        if n == 0 || n == u32::MAX {
            return n;
        }
        let kept = filter(n);
        if kept > 0 {
            return kept;
        }
    }
    0
}

crate::sys::ffi::ffi_fn! {
    /// Raw input read in batches: the reports a copy shouldn't get (`keep_raw`) are taken
    /// out and the rest moved up, each where the next block starts (aligned in memory, as
    /// `NEXTRAWINPUTBLOCK` finds it). When every report in a batch belongs to another seat,
    /// keeps draining so callers that stop on `0` still see this seat's queued reports.
    pub(super) unsafe extern "system" fn raw_input_buffer(data: *mut u8, size: *mut u32, header: u32) -> u32 {
        let Some(d) = GLOBALS.detours.raw.buffer.get() else { return u32::MAX };
        if data.is_null() || size.is_null() {
            // SAFETY: Null buffer/size arguments are forwarded to the real `GetRawInputBuffer`.
            return unsafe { d.call(data, size, header) };
        }
        let kbm_pol = kbm::kbm_policy();
        if matches!(kbm_pol, kbm::KbmPolicy::PassThrough) && !has_overlay_hotkeys() {
            // SAFETY: Passthrough forwards directly to the real `GetRawInputBuffer`.
            return unsafe { d.call(data, size, header) };
        }
        let err = crate::sys::win::LastErrorGuard::new();
        // SAFETY: Checked `size` is non-null.
        let capacity = unsafe { *size };
        let layout = batch_layout();
        let mut noted = false;
        let mut hid_pol: Option<Policy> = None;
        let res = drain_filtered_batches(
            capacity,
            MAX_BUFFER_DRAIN_ITERS,
            |cap| {
                // SAFETY: Checked `size` is non-null; restores caller buffer capacity before each fetch.
                unsafe { *size = cap };
                // SAFETY: Forwards caller buffer and header size to the real `GetRawInputBuffer`.
                unsafe { d.call(data, size, header) }
            },
            |n| {
                if !noted {
                    first_use_with(&GLOBALS.api_usage.raw_buffer, || {
                        format!("Raw Input in batches (GetRawInputBuffer, {}-byte headers)", layout.0)
                    });
                    noted = true;
                }
                // SAFETY: `data` holds `capacity` bytes populated with `n` `RAWINPUT` blocks by the real call.
                unsafe {
                    filter_batch(data, capacity as usize, n, layout, |report, hdr| {
                        keep_raw_batch_report(report, hdr, &kbm_pol, &mut hid_pol, policy)
                    })
                }
            },
        );
        if res == u32::MAX {
            err.disarm();
        }
        res
    }
}

pub(super) fn keep_raw_batch_report(
    report: &mut [u8],
    header: usize,
    kbm_pol: &kbm::KbmPolicy,
    hid_pol: &mut Option<Policy>,
    fetch_policy: impl FnOnce() -> Policy,
) -> bool {
    let Some(kind) = report.first_chunk::<4>().copied().map(u32::from_le_bytes) else {
        return true;
    };
    if report.len() < header {
        return true;
    }
    match kind {
        RIM_TYPEKEYBOARD | RIM_TYPEMOUSE => keep_raw_kbm(report, header, kind, kbm_pol),
        RIM_TYPEHID => keep_raw_with(report, header, hid_pol.get_or_insert_with(fetch_policy)),
        _ => true,
    }
}

/// Keeps the `n` reports in the `room` bytes at `data` that `keep` takes (`layout`: the
/// header's size and the blocks' alignment), moved up; how many are kept.
///
/// # Safety
/// `data` holds `room` bytes.
pub(super) unsafe fn filter_batch(
    data: *mut u8,
    room: usize,
    n: u32,
    (header, align): (usize, usize),
    mut keep: impl FnMut(&mut [u8], usize) -> bool,
) -> u32 {
    let base = data as usize;
    // The next block's offset: the end of this one, aligned as an address.
    let next = |o: usize| {
        let pad = align.checked_sub(1)?;
        let addr = base.checked_add(o)?.checked_add(pad)?;
        (addr & !pad).checked_sub(base)
    };
    let (mut read, mut write, mut kept) = (0usize, 0usize, 0u32);
    for _ in 0..n {
        if read.checked_add(header).is_none_or(|end| end > room) {
            break;
        }
        // SAFETY: `read + header <= room` with `header >= 8`, so bytes `read + 4..read + 8` are in bounds.
        let raw = unsafe { std::slice::from_raw_parts(data.add(read + 4), 4) };
        let Some(len_bytes) = raw.first_chunk::<4>().copied() else {
            break;
        };
        let len = u32::from_le_bytes(len_bytes) as usize;
        let Some(read_end) = read.checked_add(len) else {
            break;
        };
        if len < header || read_end > room {
            break;
        }
        // SAFETY: `read + len <= room` verified above.
        let report = unsafe { std::slice::from_raw_parts_mut(data.add(read), len) };
        if keep(report, header) {
            if write != read {
                // SAFETY: `write <= read` and both regions of length `len` lie inside `room` bytes of `data`.
                unsafe { std::ptr::copy(data.add(read), data.add(write), len) };
            }
            kept += 1;
            let Some(next_write) = write.checked_add(len).and_then(next) else {
                break;
            };
            write = next_write;
        }
        let Some(next_read) = next(read_end) else {
            break;
        };
        read = next_read;
    }
    kept
}

/// `RAWINPUTHEADER`'s size: type, size, then the device's handle and a WPARAM.
pub(super) const RAW_HEADER: usize = 8 + 2 * size_of::<usize>();
/// `RI_KEY_BREAK`: the key went up.
pub(super) const RI_KEY_BREAK: u16 = 0x01;
/// `RI_MOUSE_*_BUTTON_UP`, left, right, middle, 4 and 5.
pub(super) const MOUSE_UPS: u16 = 0x0002 | 0x0008 | 0x0020 | 0x0080 | 0x0200;
pub(super) const MOUSE_MOVE_ABSOLUTE: u16 = 0x01;

/// `releases_only_at` for a report of the process's own layout.
#[cfg(test)]
pub(super) fn releases_only(kind: u32, report: &mut [u8]) -> bool {
    releases_only_at(kind, report, RAW_HEADER)
}

/// Pure helper: whether a raw keyboard or mouse report (its header `header` bytes) for a
/// copy without the keyboard and mouse goes through, rewritten to its releases alone: a
/// key up as it is; a mouse report as the buttons that went up (none, often), without its
/// motion, wheel or presses. False (the report is held back) for a key down or an
/// absolute mouse.
pub(super) fn releases_only_at(kind: u32, report: &mut [u8], header: usize) -> bool {
    let u16_at = |r: &[u8], at: usize| {
        r.get(at..at + 2)
            .and_then(|s| s.first_chunk::<2>().copied())
            .map(u16::from_le_bytes)
    };
    match kind {
        // RAWKEYBOARD: MakeCode, Flags, Reserved, VKey, Message, ExtraInformation.
        RIM_TYPEKEYBOARD => u16_at(report, header + 2).is_some_and(|f| f & RI_KEY_BREAK != 0),
        // RAWMOUSE: usFlags, 2 bytes, usButtonFlags, usButtonData, ulRawButtons,
        // lLastX, lLastY, ulExtraInformation.
        RIM_TYPEMOUSE => {
            let m = header;
            if report.len() < m + 20 {
                return false;
            }
            let Some(btn_flags) = u16_at(report, m + 4) else {
                return false;
            };
            let ups = btn_flags & MOUSE_UPS;
            // An absolute mouse's position can't be taken out: it would jump. Any
            // other report goes as its releases alone, or as nothing at all: a report
            // held back is an error the game may log every time (Unity does).
            if u16_at(report, m).is_some_and(|f| f & MOUSE_MOVE_ABSOLUTE != 0) {
                return false;
            }
            if let Some(dst) = report.get_mut(m + 4..m + 6) {
                dst.copy_from_slice(&ups.to_le_bytes());
            }
            if let Some(dst) = report.get_mut(m + 6..m + 20) {
                dst.fill(0);
            }
            true
        }
        _ => false,
    }
}

#[cfg(test)]
mod drain_tests {
    use super::*;

    #[test]
    fn drain_skips_all_filtered_batches_and_restores_capacity() {
        let mut seen_caps = Vec::new();
        let mut batches = vec![(3u32, 0u32), (2, 0), (4, 2)].into_iter();
        let kept_for_n = std::cell::Cell::new(0u32);
        let out = drain_filtered_batches(
            1024,
            MAX_BUFFER_DRAIN_ITERS,
            |cap| {
                seen_caps.push(cap);
                let (n, k) = batches.next().unwrap_or((0, 0));
                kept_for_n.set(k);
                n
            },
            |_| kept_for_n.get(),
        );
        assert_eq!(out, 2);
        assert_eq!(seen_caps, vec![1024, 1024, 1024]);
    }

    #[test]
    fn drain_stops_on_empty_error_or_cap() {
        let mut calls = 0;
        let empty = drain_filtered_batches(
            512,
            8,
            |_| {
                calls += 1;
                if calls == 1 { 3 } else { 0 }
            },
            |_| 0,
        );
        assert_eq!(empty, 0);
        assert_eq!(calls, 2);

        let err = drain_filtered_batches(512, 8, |_| u32::MAX, |_| unreachable!());
        assert_eq!(err, u32::MAX);

        let mut bounded_calls = 0;
        let bounded = drain_filtered_batches(
            512,
            4,
            |_| {
                bounded_calls += 1;
                2
            },
            |_| 0,
        );
        assert_eq!(bounded, 0);
        assert_eq!(bounded_calls, 4);
    }
}
