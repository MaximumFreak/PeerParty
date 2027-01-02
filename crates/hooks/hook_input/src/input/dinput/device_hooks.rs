//! `IDirectInputDevice8A/W` (and legacy `IDirectInputDevice`) method hooks.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use super::abi::{
    DIERR_UNSUPPORTED, DIGDD_PEEK, DIPROP_RANGE, DISCL_BACKGROUND, DISCL_EXCLUSIVE,
    DISCL_FOREGROUND, DISCL_NONEXCLUSIVE, DISCL_NOWINKEY, DataFormat, E_FAIL, EVENT_MIN,
};
use super::binding::{Joy, is_own, joystick_fields};
use super::format::{
    fetch_ranges, format_of, is_keyboard_format, is_mouse_format, parse_format, standard_joystick,
};
use super::pack::{
    EventBuffer, apply_keyboard_state, buttons_down, emit_joystick_events_cached,
    emit_pinned_keyboard_events, emit_pinned_mouse_events, keep_events, pack, pack_keyboard,
    pack_mouse_state,
};
use super::state::{
    COUNTERS, DETOURS, DevSummary, Kind, MouseLast, STATE, dev, dev_summary, remove_dev,
    unbind_dev, update_dev, with_dev,
};
use crate::input::{GLOBALS, Policy, device, first_use, policy, shm, topology};
use crate::log;

/// Lightweight joystick snapshot extracted under `STATE.devs` to avoid constructing a
/// temporary `Dev` or double-cloning `Arc<Format>` / `ObjectRanges` on hot polls.
struct JoyPoll {
    this: usize,
    hid: Option<device::Hid>,
    xinput_side: bool,
    format: Option<Arc<super::state::Format>>,
    ranges: Option<super::state::ObjectRanges>,
    last: Option<Arc<[u8]>>,
}

pub(super) fn dev_state(i: usize, this: usize, size: u32, out: *mut u8) -> i32 {
    let Some(h) = DETOURS.dev_state.hooks.get(i).and_then(|s| s.get()) else {
        return E_FAIL;
    };
    // SAFETY: Forwards the caller's `GetDeviceState` arguments to the real method.
    let rc = unsafe { h.call(this, size, out) };
    if rc < 0 {
        if matches!(policy(), Policy::Virtual(_)) {
            let d = dev_summary(this);
            crate::log_throttled!(3, |n| {
                log!(
                    "input: DirectInput {:?} GetDeviceState failed n={n} (rc={rc:#x}, size={size})",
                    d.kind
                );
            });
        }
        return rc;
    }
    if out.is_null() || size == 0 || size > 64 * 1024 {
        return rc;
    }
    let p = policy();
    if p == Policy::PassThrough {
        return rc;
    }
    let (kind, last_mouse, joy_poll) = with_dev(this, |d| {
        let kind = match d.kind {
            Kind::Other if size == 256 => Kind::Keyboard,
            Kind::Other if matches!(size, 16 | 20) => Kind::Mouse,
            Kind::Other if matches!(size, 80 | 272) => Kind::Joystick,
            k => k,
        };
        let joy = (kind == Kind::Joystick).then(|| {
            let format = format_of(d, size);
            let ranges = format.as_ref().and_then(|fmt| {
                d.ranges
                    .as_ref()
                    .filter(|r| r.len() == fmt.objs.len())
                    .cloned()
            });
            JoyPoll {
                this: d.this,
                hid: d.hid,
                xinput_side: d.xinput_side,
                format,
                ranges,
                last: None,
            }
        });
        (kind, d.last_mouse, joy)
    });
    // SAFETY: `out` is non-null, `size` is in `1..=65536`, and the real `GetDeviceState` succeeded.
    let buf = unsafe { std::slice::from_raw_parts_mut(out, size as usize) };
    match (kind, p) {
        (Kind::Keyboard, Policy::Virtual(snap)) => {
            if !STATE.log_once.state_kb.swap(true, Ordering::Relaxed) {
                log!(
                    "input: the game reads DirectInput keyboard (GetDeviceState, size={size}, active={})",
                    snap.keyboard.active
                );
            }
            if snap.keyboard.active {
                let mut applied = false;
                crate::log_throttled!(4, |n| {
                    let real_down = buf.iter().filter(|&&b| b & 0x80 != 0).count();
                    let snap_down = snap
                        .keyboard
                        .keys
                        .iter()
                        .map(|w| w.count_ones())
                        .sum::<u32>();
                    apply_keyboard_state(buf, &snap.keyboard);
                    applied = true;
                    if real_down > 0 || snap_down > 0 {
                        let out_down = buf.iter().filter(|&&b| b & 0x80 != 0).count();
                        log!(
                            "input: DirectInput keyboard key read n={n} (size={size}, real_down={real_down}, snap_down={snap_down}, out_down={out_down})"
                        );
                    }
                });
                if !applied {
                    apply_keyboard_state(buf, &snap.keyboard);
                }
            } else {
                apply_keyboard_state(buf, &snap.keyboard);
            }
        }
        (Kind::Mouse, Policy::Virtual(snap)) => {
            if !STATE.log_once.state_mouse.swap(true, Ordering::Relaxed) {
                log!(
                    "input: the game reads DirectInput mouse (GetDeviceState, size={size}, active={}, device_key={:#x})",
                    snap.mouse.active,
                    snap.mouse.device_key
                );
            }
            if !snap.mouse.active {
                buf.fill(0);
                if snap.mouse.device_key != 0 {
                    update_dev(this, |k| {
                        let buttons = k.last_mouse.map_or(0, |m| m.buttons);
                        k.last_mouse = Some(MouseLast {
                            deltas: Some((
                                snap.mouse.delta_x,
                                snap.mouse.delta_y,
                                snap.mouse.wheel_delta,
                            )),
                            buttons,
                        });
                    });
                }
            } else if snap.mouse.device_key != 0 {
                let next = pack_mouse_state(buf, &snap.mouse, last_mouse);
                update_dev(this, |k| k.last_mouse = Some(next));
            }
        }
        (Kind::Keyboard | Kind::Mouse, _) => {
            COUNTERS.held.fetch_add(1, Ordering::Relaxed);
            buf.fill(0);
            if kind == Kind::Mouse
                && matches!(topology(), Policy::Virtual(topo) if topo.mouse.device_key != 0)
            {
                update_dev(this, |k| {
                    if let Some(m) = &mut k.last_mouse {
                        m.deltas = None;
                    }
                });
            }
        }
        (Kind::Joystick, p) => {
            let Some(joy) = joy_poll else { return rc };
            let Some(f) = joy.format else {
                // A format the hook can't place (set before it, not a standard one): a
                // controller that isn't the copy's reads nothing at all.
                if !matches!(p, Policy::Virtual(snap) if joy.hid.is_some_and(|h| device::is_own(&h, &snap)))
                {
                    buf.fill(0);
                }
                return rc;
            };
            let r = joy.ranges.unwrap_or_else(|| fetch_ranges(joy.this, &f));
            match p {
                Policy::Virtual(snap) => {
                    COUNTERS.reads.fetch_add(1, Ordering::Relaxed);
                    first_use(
                        &GLOBALS.api_usage.dinput,
                        "DirectInput joysticks (its own reads as it is; one carries its controller, the others rest)",
                    );
                    match joystick_fields(
                        joy.this,
                        joy.hid,
                        joy.xinput_side,
                        &snap,
                        buttons_down(&f, buf),
                    ) {
                        Joy::Own => {}
                        Joy::Pad(pad) => pack(&f, &r, buf, Some(&pad)),
                        Joy::Rest => pack(&f, &r, buf, None),
                    }
                }
                _ => {
                    COUNTERS.held.fetch_add(1, Ordering::Relaxed);
                    pack(&f, &r, buf, None);
                }
            }
        }
        (Kind::Other, _) => {}
    }
    rc
}

fn tick_count() -> u32 {
    // SAFETY: `GetTickCount` takes no parameters and has no preconditions.
    unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount() }
}

fn store_kb_last(this: usize, given: &[u8; 256]) {
    update_dev(this, |k| {
        if let Some(arc) = k.last.as_mut()
            && let Some(dst) = Arc::get_mut(arc)
            && dst.len() == given.len()
        {
            dst.copy_from_slice(given);
        } else {
            k.last = Some(given.as_slice().into());
        }
    });
}

/// Handles buffered `GetDeviceData` filtering for keyboard devices.
///
/// # Safety
/// `buf.data` must be writable for `buf.room` records of `buf.sz` bytes (`buf.sz >= EVENT_MIN`),
/// and `count` must be non-null and writable.
unsafe fn dev_data_keyboard(
    this: usize,
    p: Policy,
    buf: EventBuffer,
    n: u32,
    count: *mut u32,
    flags: u32,
) {
    let mut prev_kb = [0u8; 256];
    let has_prev = with_dev(this, |d| match d.last.as_deref() {
        Some(l) if l.len() == 256 => {
            prev_kb.copy_from_slice(l);
            true
        }
        Some(_) => true,
        None => false,
    });
    let prev_slice = has_prev.then_some(prev_kb.as_slice());
    if let Policy::Virtual(snap) = &p
        && snap.keyboard.active
    {
        if !STATE.log_once.data_kb_active.swap(true, Ordering::Relaxed) {
            log!(
                "input: the game reads DirectInput keyboard (GetDeviceData, active=true, device_key={:#x})",
                snap.keyboard.device_key
            );
        }
        if snap.keyboard.device_key != 0 {
            let mut now = [0u8; 256];
            pack_keyboard(&mut now, &snap.keyboard);
            // SAFETY: Caller guarantees `buf.data` has space for `buf.room` records of `buf.sz` bytes.
            let (w, given) = unsafe {
                emit_pinned_keyboard_events(
                    buf.data,
                    buf.sz,
                    buf.room,
                    &now,
                    prev_slice,
                    buf.at,
                    || COUNTERS.next_sequence(),
                )
            };
            if flags & DIGDD_PEEK == 0 && (w > 0 || !has_prev) {
                store_kb_last(this, &given);
            }
            // SAFETY: Caller guarantees `count` is non-null and writable.
            unsafe { *count = w };
        }
        return;
    }
    if !STATE
        .log_once
        .data_kb_unfocused
        .swap(true, Ordering::Relaxed)
    {
        log!(
            "input: the game reads DirectInput keyboard (GetDeviceData, held back while unfocused)"
        );
    }
    let pinned = match p {
        Policy::Virtual(snap) => snap.keyboard.device_key != 0,
        Policy::BlockAll => {
            matches!(topology(), Policy::Virtual(topo) if topo.keyboard.device_key != 0)
        }
        Policy::PassThrough => false,
    };
    if pinned {
        // SAFETY: Caller guarantees `buf.data` has space for `buf.room` records of `buf.sz` bytes.
        let (w, given) = unsafe {
            emit_pinned_keyboard_events(
                buf.data,
                buf.sz,
                buf.room,
                &[0u8; 256],
                prev_slice,
                buf.at,
                || COUNTERS.next_sequence(),
            )
        };
        if flags & DIGDD_PEEK == 0 && (w > 0 || !has_prev) {
            store_kb_last(this, &given);
        }
        // SAFETY: Caller guarantees `count` is non-null and writable.
        unsafe { *count = w };
    } else {
        // SAFETY: Caller guarantees `buf.data` contains `n` valid records of `buf.sz` bytes and `count` is writable.
        unsafe { *count = keep_events(buf.data, buf.sz, n, |_, v| v & 0x80 == 0) };
    }
}

/// Handles buffered `GetDeviceData` filtering for mouse devices.
///
/// # Safety
/// `buf.data` must be writable for `buf.room` records of `buf.sz` bytes (`buf.sz >= EVENT_MIN`),
/// and `count` must be non-null and writable.
unsafe fn dev_data_mouse(
    this: usize,
    d: DevSummary,
    p: Policy,
    buf: EventBuffer,
    n: u32,
    count: *mut u32,
    flags: u32,
) {
    if let Policy::Virtual(snap) = &p
        && snap.mouse.active
    {
        if !STATE
            .log_once
            .data_mouse_active
            .swap(true, Ordering::Relaxed)
        {
            log!(
                "input: the game reads DirectInput mouse (GetDeviceData, active=true, device_key={:#x})",
                snap.mouse.device_key
            );
        }
        if snap.mouse.device_key != 0 {
            let cur = (
                snap.mouse.delta_x,
                snap.mouse.delta_y,
                snap.mouse.wheel_delta,
                snap.mouse.buttons,
            );
            // SAFETY: Caller guarantees `buf.data` has space for `buf.room` records of `buf.sz` bytes.
            let (w, given) = unsafe {
                emit_pinned_mouse_events(buf, Some(cur), None, d.last_mouse, || {
                    COUNTERS.next_sequence()
                })
            };
            if flags & DIGDD_PEEK == 0 {
                update_dev(this, |k| k.last_mouse = Some(given));
            }
            // SAFETY: Caller guarantees `count` is non-null and writable.
            unsafe { *count = w };
        }
        return;
    }
    let pinned_deltas = match p {
        Policy::Virtual(snap) if snap.mouse.device_key != 0 => Some(Some((
            snap.mouse.delta_x,
            snap.mouse.delta_y,
            snap.mouse.wheel_delta,
        ))),
        Policy::BlockAll if matches!(topology(), Policy::Virtual(topo) if topo.mouse.device_key != 0) => {
            Some(None)
        }
        _ => None,
    };
    if let Some(inactive_deltas) = pinned_deltas {
        // SAFETY: Caller guarantees `buf.data` has space for `buf.room` records of `buf.sz` bytes.
        let (w, given) = unsafe {
            emit_pinned_mouse_events(buf, None, inactive_deltas, d.last_mouse, || {
                COUNTERS.next_sequence()
            })
        };
        if flags & DIGDD_PEEK == 0 {
            update_dev(this, |k| k.last_mouse = Some(given));
        }
        // SAFETY: Caller guarantees `count` is non-null and writable.
        unsafe { *count = w };
    } else {
        // SAFETY: Caller guarantees `buf.data` contains `n` valid records of `buf.sz` bytes and `count` is writable.
        unsafe {
            *count = keep_events(buf.data, buf.sz, n, |ofs, v| {
                (12..20).contains(&ofs) && v & 0x80 == 0
            });
        }
    }
}

/// Handles buffered `GetDeviceData` filtering for joystick devices.
///
/// # Safety
/// `buf.data` must be writable for `buf.room` records of `buf.sz` bytes (`buf.sz >= EVENT_MIN`),
/// and `count` must be non-null and writable.
unsafe fn dev_data_joystick(
    this: usize,
    joy: &mut JoyPoll,
    p: &Policy,
    buf: EventBuffer,
    count: *mut u32,
    flags: u32,
) {
    fn emit(
        this: usize,
        joy: &mut JoyPoll,
        buf: EventBuffer,
        count: *mut u32,
        flags: u32,
        f: &super::state::Format,
        pad: Option<&peerparty_protocol::input_shm::VirtualPad>,
    ) {
        let fallback_ranges;
        let r: &[Option<(i32, i32)>] = match joy.ranges.as_deref() {
            Some(r) if r.len() == f.objs.len() => r,
            _ => {
                fallback_ranges = fetch_ranges(joy.this, f);
                &fallback_ranges
            }
        };
        let mut stack_next = [0u8; 272];
        let mut heap_next = Vec::new();
        let mut next_len: Option<usize> = None;
        let store_peek = flags & DIGDD_PEEK == 0;
        // SAFETY: Caller guarantees `buf.data` has space for `buf.room` records of `buf.sz` bytes.
        let w = unsafe {
            emit_joystick_events_cached(
                buf,
                f,
                r,
                pad,
                joy.last.as_deref(),
                || COUNTERS.next_sequence(),
                |bytes| {
                    if !store_peek {
                        return;
                    }
                    next_len = Some(bytes.len());
                    if let Some(dst) = stack_next.get_mut(..bytes.len()) {
                        dst.copy_from_slice(bytes);
                    } else {
                        heap_next.clear();
                        heap_next.extend_from_slice(bytes);
                    }
                },
            )
        };
        // SAFETY: Caller guarantees `count` is non-null and writable.
        unsafe { *count = w };
        if let Some(len) = next_len {
            let next_slice = stack_next.get(..len).unwrap_or(heap_next.as_slice());
            // Drop our local Arc clone so `k.last` is uniquely owned and reusable in place.
            joy.last = None;
            update_dev(this, |k| {
                if let Some(arc) = k.last.as_mut()
                    && let Some(dst) = Arc::get_mut(arc)
                    && dst.len() == next_slice.len()
                {
                    dst.copy_from_slice(next_slice);
                } else {
                    k.last = Some(Arc::<[u8]>::from(next_slice));
                }
            });
        }
    }
    if let Policy::Virtual(snap) = p {
        // Its own events are the device's own; any other joystick's are dropped,
        // and the one carrying the virtual pad gets its changes as events.
        let Some(fmt) = joy.format.clone().or_else(|| standard_joystick(80)) else {
            return;
        };
        match joystick_fields(joy.this, joy.hid, joy.xinput_side, snap, 0) {
            Joy::Own => {}
            Joy::Rest => {
                if joy.last.is_some() {
                    emit(this, joy, buf, count, flags, &fmt, None);
                } else {
                    // SAFETY: Caller guarantees `count` is non-null and writable.
                    unsafe { *count = 0 };
                }
            }
            Joy::Pad(pad) => emit(this, joy, buf, count, flags, &fmt, Some(&pad)),
        }
    } else if joy.last.is_some() {
        if let Some(fmt) = joy.format.clone().or_else(|| standard_joystick(80)) {
            emit(this, joy, buf, count, flags, &fmt, None);
        } else {
            // SAFETY: Caller guarantees `count` is non-null and writable.
            unsafe { *count = 0 };
        }
    } else {
        // SAFETY: Caller guarantees `count` is non-null and writable.
        unsafe { *count = 0 };
    }
}

pub(super) fn dev_data(
    i: usize,
    this: usize,
    size: u32,
    data: *mut u8,
    count: *mut u32,
    flags: u32,
) -> i32 {
    let Some(h) = DETOURS.dev_data.hooks.get(i).and_then(|s| s.get()) else {
        return E_FAIL;
    };
    let room = if count.is_null() {
        0
    } else {
        // SAFETY: Checked `count` is non-null; DirectInput ABI passes a valid element count pointer.
        unsafe { *count }
    };
    // SAFETY: Forwards the caller's `GetDeviceData` arguments to the real method.
    let rc = unsafe { h.call(this, size, data, count, flags) };
    let p = policy();
    if rc < 0 {
        if matches!(p, Policy::Virtual(_)) {
            let d = dev_summary(this);
            crate::log_throttled!(3, |n| {
                log!(
                    "input: DirectInput {:?} GetDeviceData failed n={n} (rc={rc:#x}, size={size})",
                    d.kind
                );
            });
        }
        return rc;
    }
    if p == Policy::PassThrough || count.is_null() || data.is_null() || (size as usize) < EVENT_MIN
    {
        return rc;
    }
    let (kind, last_mouse, joy_poll) = with_dev(this, |d| {
        let joy = (d.kind == Kind::Joystick).then(|| {
            let format = d.format.clone();
            let ranges = format.as_ref().and_then(|fmt| {
                d.ranges
                    .as_ref()
                    .filter(|r| r.len() == fmt.objs.len())
                    .cloned()
            });
            JoyPoll {
                this: d.this,
                hid: d.hid,
                xinput_side: d.xinput_side,
                format,
                ranges,
                last: d.last.clone(),
            }
        });
        (d.kind, d.last_mouse, joy)
    });
    // SAFETY: Checked `count` is non-null and the real `GetDeviceData` call succeeded.
    let n = unsafe { *count };
    let buf = EventBuffer {
        data,
        sz: size as usize,
        room,
        at: tick_count(),
    };
    match kind {
        // A key let go, or a mouse button (DIMOFS_BUTTON0..7), still reaches a copy that
        // doesn't have them now: it was pressed while it did. For pinned KBM
        // (`device_key != 0`), never pass through DirectInput's global system buffer (which
        // contains other players' devices); instead emit synthetic releases for any keys or
        // buttons still held in `d.last` / `d.last_mouse`.
        // SAFETY: Checked `data` and `count` are non-null and `buf.sz >= EVENT_MIN`.
        Kind::Keyboard => unsafe { dev_data_keyboard(this, p, buf, n, count, flags) },
        // SAFETY: Checked `data` and `count` are non-null and `buf.sz >= EVENT_MIN`.
        Kind::Mouse => unsafe {
            dev_data_mouse(
                this,
                DevSummary { kind, last_mouse },
                p,
                buf,
                n,
                count,
                flags,
            );
        },
        Kind::Joystick => {
            if let Some(mut joy) = joy_poll {
                // SAFETY: Checked `data` and `count` are non-null and `buf.sz >= EVENT_MIN`.
                unsafe { dev_data_joystick(this, &mut joy, &p, buf, count, flags) }
            }
        }
        Kind::Other => {}
    }
    rc
}

pub(super) fn dev_release(i: usize, this: usize) -> u32 {
    let Some(h) = DETOURS.dev_release.hooks.get(i).and_then(|s| s.get()) else {
        return 0;
    };
    // SAFETY: Forwards `Release` to the real COM method.
    let left = unsafe { h.call(this) };
    if left == 0 {
        remove_dev(this);
    }
    left
}

pub(super) fn set_property(i: usize, this: usize, prop: usize, value: *const u8) -> i32 {
    let Some(h) = DETOURS.dev_property.hooks.get(i).and_then(|s| s.get()) else {
        return E_FAIL;
    };
    // SAFETY: Forwards the caller's `SetProperty` arguments to the real method.
    let hr = unsafe { h.call(this, prop, value) };
    if hr >= 0 && prop == DIPROP_RANGE {
        update_dev(this, |d| d.ranges = None);
    }
    hr
}

pub(super) fn set_data_format(i: usize, this: usize, format: *const DataFormat) -> i32 {
    let Some(h) = DETOURS.dev_format.hooks.get(i).and_then(|s| s.get()) else {
        return E_FAIL;
    };
    // SAFETY: Forwards the caller's `SetDataFormat` arguments to the real method.
    let hr = unsafe { h.call(this, format) };
    if hr >= 0 && !format.is_null() {
        // SAFETY: Checked `format` is non-null and the real `SetDataFormat` accepted it.
        let raw = unsafe { &*format };
        let f = parse_format(raw);
        let d = dev(this);
        let mut new_kind = None;
        if let Some(f) = &f {
            if is_mouse_format(raw, f) && d.hid.is_none_or(|h| !h.controller) {
                if d.kind != Kind::Mouse {
                    log!(
                        "input: DirectInput device {this:#x} (dev_type={:#x}) set mouse data format ({} bytes, {} objects): treating as Mouse",
                        d.dev_type,
                        f.size,
                        f.objs.len()
                    );
                    new_kind = Some(Kind::Mouse);
                }
            } else if d.kind == Kind::Other && is_keyboard_format(f) {
                new_kind = Some(Kind::Keyboard);
            } else if d.kind == Kind::Joystick && standard_joystick(f.size).as_deref() != Some(f) {
                log!(
                    "input: DirectInput joystick {this:#x} reads a format of its own ({} bytes, {} objects, dev_type={:#x})",
                    f.size,
                    f.objs.len(),
                    d.dev_type
                );
            }
        }
        let f = f.map(Arc::new);
        update_dev(this, |d| {
            if let Some(k) = new_kind {
                d.kind = k;
            }
            d.format = f;
            d.ranges = None;
            d.last = None;
        });
        if new_kind.is_some() {
            unbind_dev(this);
        }
    }
    hr
}

/// The cooperative level a split-screen copy asks for instead of `flags`: in the
/// background, as its pane's game is while another pane has the focus (DirectInput
/// stops a foreground device the moment its window isn't in front, whatever the game
/// is told). A keyboard or mouse can't be exclusive in the background.
pub(super) fn background_level(flags: u32, keyboard_or_mouse: bool) -> u32 {
    if flags & DISCL_FOREGROUND == 0 {
        return flags;
    }
    let mut f = (flags & !(DISCL_FOREGROUND | DISCL_NOWINKEY)) | DISCL_BACKGROUND;
    if keyboard_or_mouse && f & DISCL_EXCLUSIVE != 0 {
        f = (f & !DISCL_EXCLUSIVE) | DISCL_NONEXCLUSIVE;
    }
    f
}

/// Exclusive access to a joystick that isn't the copy's own would keep another copy (its
/// player's) from it: shared instead.
pub(super) fn shared_level(flags: u32) -> u32 {
    if flags & DISCL_EXCLUSIVE == 0 {
        flags
    } else {
        (flags & !DISCL_EXCLUSIVE) | DISCL_NONEXCLUSIVE
    }
}

/// Whether `SetCooperativeLevel` may fall back to the caller's original `flags` after
/// background cooperative-level attempts fail. Under Wine, keyboard and mouse devices
/// must never fall back to `DISCL_FOREGROUND` (which triggers Wine's `WH_CBT`
/// foreground-loss unacquire and omits `RIDEV_INPUTSINK` on `di_em_win`).
pub(super) fn allow_foreground_fallback(
    flags: u32,
    keyboard_or_mouse: bool,
    is_wine: bool,
) -> bool {
    !(is_wine && keyboard_or_mouse && (flags & DISCL_FOREGROUND) != 0)
}

pub(super) fn set_cooperative_level(i: usize, this: usize, hwnd: isize, flags: u32) -> i32 {
    let Some(h) = DETOURS.dev_coop.hooks.get(i).and_then(|s| s.get()) else {
        return E_FAIL;
    };
    if crate::window::focus_spoofed() || shm::attached() {
        let d = dev(this);
        let is_kbm = matches!(d.kind, Kind::Keyboard | Kind::Mouse);
        let mut want = background_level(flags, is_kbm);
        if d.kind == Kind::Joystick && shm::attached() && !is_own(&d) {
            want = shared_level(want);
        }
        if want != flags {
            // SAFETY: Calls the real `SetCooperativeLevel` with the rewritten cooperative flags.
            let rc = unsafe { h.call(this, hwnd, want) };
            if rc >= 0 {
                crate::log_throttled!(4, |_| {
                    log!(
                        "input: DirectInput {:?} asked for access {flags:#x}; given {want:#x} (background, so its pane keeps its input while another has the focus; a joystick not this copy's own is shared)",
                        d.kind
                    );
                });
                return rc;
            }
            // Some drivers refuse DISCL_EXCLUSIVE | DISCL_BACKGROUND on a joystick: retry
            // shared background before falling back to foreground (which loses input when
            // the session window is in front).
            let shared = shared_level(want);
            if shared != want {
                // SAFETY: Retries the real `SetCooperativeLevel` with shared background flags.
                let rc2 = unsafe { h.call(this, hwnd, shared) };
                if rc2 >= 0 {
                    crate::log_throttled!(2, |_| {
                        log!(
                            "input: DirectInput {kind:?} refused background exclusive ({want:#x}, rc={rc:#x}); given shared background {shared:#x}",
                            kind = d.kind
                        );
                    });
                    return rc2;
                }
            }
            if !allow_foreground_fallback(flags, is_kbm, crate::sys::wine::is_wine()) {
                if hwnd != 0 {
                    // SAFETY: Retries the real `SetCooperativeLevel` with null hwnd under Wine.
                    let rc3 = unsafe { h.call(this, 0, shared) };
                    if rc3 >= 0 {
                        crate::log_throttled!(2, |_| {
                            log!(
                                "input: DirectInput {kind:?} refused background access with hwnd ({want:#x}, rc={rc:#x}); given shared background {shared:#x} with null hwnd under Wine",
                                kind = d.kind
                            );
                        });
                        return rc3;
                    }
                }
                crate::log_throttled!(2, |_| {
                    log!(
                        "input: DirectInput {kind:?} refused background access ({want:#x}, rc={rc:#x}); suppressing DISCL_FOREGROUND fallback under Wine",
                        kind = d.kind
                    );
                });
                return rc;
            }
            crate::log_throttled!(2, |_| {
                log!(
                    "input: DirectInput {kind:?} refused background access ({want:#x}, rc={rc:#x}); keeping {flags:#x}",
                    kind = d.kind
                );
            });
        }
    }
    // SAFETY: Forwards the caller's original `SetCooperativeLevel` arguments to the real method.
    unsafe { h.call(this, hwnd, flags) }
}

/// Force feedback in split screen: only on the copy's own controller (another player's
/// would shake in their hands).
fn feedback_refused(this: usize, what: &str) -> bool {
    if !matches!(topology(), Policy::Virtual(_)) {
        return false;
    }
    let d = dev(this);
    if is_own(&d) {
        return false;
    }
    crate::log::throttled_key(("input: dinput ff", &what), 1, |_| {
        log!(
            "input: DirectInput {what} on a joystick that isn't this copy's own controller: refused"
        );
    });
    true
}

pub(super) fn create_effect(
    i: usize,
    this: usize,
    guid: *const [u8; 16],
    params: *const u8,
    out: *mut usize,
    outer: usize,
) -> i32 {
    let Some(h) = DETOURS.dev_effect.hooks.get(i).and_then(|s| s.get()) else {
        return E_FAIL;
    };
    if feedback_refused(this, "CreateEffect") {
        if !out.is_null() {
            // SAFETY: Checked `out` is non-null; clears the effect out-pointer when refusing FF.
            unsafe { *out = 0 };
        }
        return DIERR_UNSUPPORTED;
    }
    // SAFETY: Forwards the caller's `CreateEffect` arguments to the real method.
    unsafe { h.call(this, guid, params, out, outer) }
}

pub(super) fn send_command(i: usize, this: usize, flags: u32) -> i32 {
    let Some(h) = DETOURS.dev_command.hooks.get(i).and_then(|s| s.get()) else {
        return E_FAIL;
    };
    if feedback_refused(this, "SendForceFeedbackCommand") {
        return 0;
    }
    // SAFETY: Forwards the caller's `SendForceFeedbackCommand` arguments to the real method.
    unsafe { h.call(this, flags) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wine_kbm_suppresses_foreground_fallback() {
        assert!(!allow_foreground_fallback(
            DISCL_FOREGROUND | DISCL_NONEXCLUSIVE,
            true,
            true,
        ));
        assert!(!allow_foreground_fallback(
            DISCL_FOREGROUND | DISCL_EXCLUSIVE,
            true,
            true,
        ));
        assert!(allow_foreground_fallback(
            DISCL_BACKGROUND | DISCL_NONEXCLUSIVE,
            true,
            true,
        ));
        assert!(allow_foreground_fallback(
            DISCL_FOREGROUND | DISCL_EXCLUSIVE,
            false,
            true,
        ));
        assert!(allow_foreground_fallback(
            DISCL_FOREGROUND | DISCL_NONEXCLUSIVE,
            true,
            false,
        ));
    }
}
