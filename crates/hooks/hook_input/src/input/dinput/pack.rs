//! State packing and buffered event filtering for DirectInput joysticks, keyboards, and mice.

use std::sync::atomic::{AtomicU8, Ordering};

use peerparty_protocol::input_shm::{VirtualKeyboard, VirtualMouse, VirtualPad};

use super::state::{Format, MouseLast, STATE, What};

pub(super) fn middle(min: i32, max: i32) -> i32 {
    ((min as i64 + max as i64) / 2) as i32
}

fn map_axis(norm: f64, range: (i32, i32)) -> i32 {
    let (min, max) = (range.0 as f64, range.1 as f64);
    let t = ((norm.clamp(-1.0, 1.0) + 1.0) * 0.5).clamp(0.0, 1.0);
    (min + t * (max - min)).round() as i32
}

/// XInput's buttons on a joystick's first eleven (A, B, X, Y, LB, RB, Back, Start, the
/// sticks' clicks, Guide), as DirectInput lists an Xbox pad's.
pub(super) const BTN_BITS: [u16; 11] = [
    0x1000, 0x2000, 0x4000, 0x8000, 0x0100, 0x0200, 0x0020, 0x0010, 0x0040, 0x0080, 0x0400,
];

/// The d-pad as a hat, hundredths of a degree (`u32::MAX`: centred).
fn pov_of(b: u16) -> u32 {
    match (
        b & 0x0001 != 0,
        b & 0x0002 != 0,
        b & 0x0004 != 0,
        b & 0x0008 != 0,
    ) {
        (true, false, false, false) => 0,
        (true, false, false, true) => 4500,
        (false, false, false, true) => 9000,
        (false, true, false, true) => 13500,
        (false, true, false, false) => 18000,
        (false, true, true, false) => 22500,
        (false, false, true, false) => 27000,
        (true, false, true, false) => 31500,
        _ => u32::MAX,
    }
}

/// A device's state in format `f`: `pad` as a joystick, or at rest (axes centred, hats
/// centred, buttons up) for None. Bytes no object of the format covers read 0.
pub(super) fn pack(
    f: &Format,
    ranges: &[Option<(i32, i32)>],
    out: &mut [u8],
    pad: Option<&VirtualPad>,
) {
    let n = (f.size as usize).min(out.len());
    if let Some(prefix) = out.get_mut(..n) {
        prefix.fill(0);
    }
    let b = pad.map_or(0, VirtualPad::xinput_buttons);
    for (i, o) in f.objs.iter().enumerate() {
        let at = o.ofs as usize;
        match o.what {
            What::Axis(a) => {
                let range = ranges.get(i).copied().flatten().unwrap_or((0, 65535));
                let v = match pad {
                    Some(p) => {
                        let norm = match a {
                            0 => f64::from(p.thumb_lx) / 32767.0,
                            1 => -f64::from(p.thumb_ly) / 32767.0,
                            2 => (f64::from(p.left_trigger) - f64::from(p.right_trigger)) / 255.0,
                            3 => f64::from(p.thumb_rx) / 32767.0,
                            4 => -f64::from(p.thumb_ry) / 32767.0,
                            5 => (f64::from(p.right_trigger) / 255.0) * 2.0 - 1.0,
                            _ => 0.0,
                        };
                        map_axis(norm, range)
                    }
                    None => middle(range.0, range.1),
                };
                if at + 4 <= n
                    && let Some(dst) = out.get_mut(at..at + 4)
                {
                    dst.copy_from_slice(&v.to_le_bytes());
                }
            }
            What::Pov(k) => {
                let v = if k == 0 && pad.is_some() {
                    pov_of(b)
                } else {
                    u32::MAX
                };
                if at + 4 <= n
                    && let Some(dst) = out.get_mut(at..at + 4)
                {
                    dst.copy_from_slice(&v.to_le_bytes());
                }
            }
            What::Button(k) => {
                let down = pad.is_some() && BTN_BITS.get(k as usize).is_some_and(|m| b & m != 0);
                if at < n
                    && let Some(dst) = out.get_mut(at)
                {
                    *dst = if down { 0x80 } else { 0 };
                }
            }
        }
    }
}

/// How many of a joystick's buttons read down in `state` (format `f`).
pub(super) fn buttons_down(f: &Format, state: &[u8]) -> u32 {
    f.objs
        .iter()
        .filter(|o| {
            matches!(o.what, What::Button(_))
                && state.get(o.ofs as usize).is_some_and(|b| b & 0x80 != 0)
        })
        .count() as u32
}

/// The extended keys' DirectInput codes (`DIK_*`: their scan code with 0x80), by virtual
/// key: the layout's mapping gives the keypad key that shares each scan code (Left is
/// the keypad's 4 there).
const EXTENDED: [(u8, usize); 19] = [
    (0x13, 0xC5), // Pause (an E1 sequence)
    (0x21, 0xC9), // Page Up
    (0x22, 0xD1), // Page Down
    (0x23, 0xCF), // End
    (0x24, 0xC7), // Home
    (0x25, 0xCB), // Left
    (0x26, 0xC8), // Up
    (0x27, 0xCD), // Right
    (0x28, 0xD0), // Down
    (0x2C, 0xB7), // Print Screen
    (0x2D, 0xD2), // Insert
    (0x2E, 0xD3), // Delete
    (0x5B, 0xDB), // left Windows
    (0x5C, 0xDC), // right Windows
    (0x5D, 0xDD), // Menu
    (0x6F, 0xB5), // keypad divide
    (0xA3, 0x9D), // right Ctrl
    (0xA5, 0xB8), // right Alt
    (0x90, 0x45), // Num Lock
];

/// The DirectInput keyboard state (256 scan codes, `DIK_*`) of a virtual keyboard: an
/// extended key (arrows, the right Ctrl and Alt, Insert ... Page Down, the keypad's
/// divide) is its scan code with 0x80, as DirectInput numbers it; the rest are the
/// keyboard layout's scan codes.
pub(super) fn pack_keyboard(out: &mut [u8], kb: &VirtualKeyboard) {
    pack_keyboard_with_map(out, kb, dik_map());
}

pub(super) fn pack_keyboard_with_map(out: &mut [u8], kb: &VirtualKeyboard, map: &[AtomicU8; 256]) {
    let last_word = kb.keys.len().saturating_sub(1);
    for (word_idx, &raw) in kb.keys.iter().enumerate() {
        let mut w = raw;
        if word_idx == 0 {
            w &= !1u32;
        }
        if word_idx == last_word {
            w &= !(1u32 << 31);
        }
        let base = word_idx * 32;
        while w != 0 {
            let bit = w.trailing_zeros() as usize;
            w &= w - 1;
            let vk = base + bit;
            if let Some(entry) = map.get(vk) {
                let sc = entry.load(Ordering::Relaxed) as usize;
                if sc > 0
                    && let Some(dst) = out.get_mut(sc)
                {
                    *dst = 0x80;
                }
            }
        }
    }
}

/// Each virtual key's `DIK_*` code (0: none) for the thread's keyboard layout, worked out
/// again only when the layout changes: a game polls the keyboard every frame.
fn dik_map() -> &'static [AtomicU8; 256] {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetKeyboardLayout, MAPVK_VK_TO_VSC_EX, MapVirtualKeyW,
    };
    // SAFETY: `GetKeyboardLayout(0)` queries the calling thread's active keyboard layout.
    let layout = (unsafe { GetKeyboardLayout(0) } as usize).wrapping_add(1);
    if STATE.dik_layout.load(Ordering::Acquire) != layout {
        for vk in 1u8..=254 {
            let sc = match EXTENDED.iter().find(|(v, _)| *v == vk) {
                Some(&(_, dik)) => dik,
                None => {
                    // SAFETY: `MapVirtualKeyW` with `MAPVK_VK_TO_VSC_EX` is a pure Win32 mapping call.
                    let ex = unsafe { MapVirtualKeyW(u32::from(vk), MAPVK_VK_TO_VSC_EX) };
                    let low = (ex & 0xFF) as usize;
                    if low == 0 {
                        0
                    } else if ex & 0xFF00 == 0xE000 {
                        low | 0x80
                    } else {
                        low
                    }
                }
            };
            if let Some(slot) = STATE.dik_map.get(vk as usize) {
                slot.store(sc.min(255) as u8, Ordering::Relaxed);
            }
        }
        STATE.dik_layout.store(layout, Ordering::Release);
    }
    &STATE.dik_map
}

/// Updates a DirectInput keyboard `GetDeviceState` buffer for a `Virtual` copy:
/// - Unfocused / disabled panes are cleared.
/// - Dedicated pinned keyboard (`device_key != 0`): always replaces the buffer strictly
///   from `snap.keyboard` so keys from other keyboards never leak into this copy.
/// - Shared focused pane (`device_key == 0`): keeps DirectInput's own buffer (so custom
///   keyboard formats work as-is) and falls back to `pack_keyboard` when DirectInput saw
///   no keys down (e.g. a key already held when focus entered the pane).
pub(super) fn apply_keyboard_state(buf: &mut [u8], kb: &VirtualKeyboard) {
    if !kb.active {
        buf.fill(0);
        return;
    }
    if kb.device_key != 0 {
        buf.fill(0);
        if buf.len() == 256 {
            pack_keyboard(buf, kb);
        }
        return;
    }
    if buf.len() == 256 && !buf.iter().any(|&b| b & 0x80 != 0) && kb.keys.iter().any(|&w| w != 0) {
        pack_keyboard(buf, kb);
    }
}

/// Packs a pinned DirectInput mouse (`DIMOUSESTATE` 16 B or `DIMOUSESTATE2` 20 B) from
/// `VirtualMouse` using per-device previous `(delta_x, delta_y, wheel_delta)` counters so
/// other physical mice are 100% isolated.
pub(super) fn pack_mouse_state(
    buf: &mut [u8],
    m: &VirtualMouse,
    prev: Option<MouseLast>,
) -> MouseLast {
    buf.fill(0);
    let cur = MouseLast {
        deltas: Some((m.delta_x, m.delta_y, m.wheel_delta)),
        buttons: m.buttons,
    };
    let (dx, dy, dz) = match prev.and_then(|p| p.deltas) {
        Some((px, py, pz)) => (
            m.delta_x.wrapping_sub(px),
            m.delta_y.wrapping_sub(py),
            m.wheel_delta.wrapping_sub(pz),
        ),
        None => (0, 0, 0),
    };
    if let Some((head, btns)) = buf.split_at_mut_checked(12) {
        if let Some(dst) = head.get_mut(0..4) {
            dst.copy_from_slice(&dx.to_le_bytes());
        }
        if let Some(dst) = head.get_mut(4..8) {
            dst.copy_from_slice(&dy.to_le_bytes());
        }
        if let Some(dst) = head.get_mut(8..12) {
            dst.copy_from_slice(&dz.to_le_bytes());
        }
        for (b, slot) in btns.iter_mut().take(5).enumerate() {
            if m.buttons & (1u32 << b) != 0 {
                *slot = 0x80;
            }
        }
    }
    cur
}

/// Caller-supplied `DIDEVICEOBJECTDATA` buffer metadata for synthetic buffered events.
pub(super) struct EventBuffer {
    pub(super) data: *mut u8,
    pub(super) sz: usize,
    pub(super) room: u32,
    pub(super) at: u32,
}

/// Writes synthetic buffered DirectInput joystick events (`DIDEVICEOBJECTDATA`) diffing
/// `pad` (or the rest state when `pad` is `None`) against `prev`, up to `buf.room` events of
/// `buf.sz` bytes (`buf.sz >= EVENT_MIN`). Calls `on_last` with the updated snapshot slice
/// when `w > 0 || prev.is_none()` so callers can reuse an existing `Arc<[u8]>` in place via
/// `Arc::get_mut`.
///
/// # Safety
/// `buf.data` must be valid for writes of `buf.room as usize * buf.sz` bytes, and `buf.sz` must be at least 16 bytes.
pub(super) unsafe fn emit_joystick_events_cached(
    buf: EventBuffer,
    f: &Format,
    ranges: &[Option<(i32, i32)>],
    pad: Option<&VirtualPad>,
    prev: Option<&[u8]>,
    mut next_seq: impl FnMut() -> u32,
    mut on_last: impl FnMut(&[u8]),
) -> u32 {
    let EventBuffer { data, sz, room, at } = buf;
    let size = f.size as usize;
    let mut stack_now = [0u8; 272];
    let mut heap_now = Vec::new();
    let now: &mut [u8] = if let Some(prefix) = stack_now.get_mut(..size) {
        prefix
    } else {
        heap_now.resize(size, 0);
        &mut heap_now
    };
    pack(f, ranges, now, pad);
    let mut stack_given = [0u8; 272];
    let mut heap_given = Vec::new();
    let given: &mut [u8] = if let Some(prefix) = stack_given.get_mut(..size) {
        prefix
    } else {
        heap_given.resize(size, 0);
        &mut heap_given
    };
    match prev {
        Some(l) if l.len() == now.len() => given.copy_from_slice(l),
        _ => pack(f, ranges, given, None),
    }
    let mut w = 0u32;
    for o in &f.objs {
        if w >= room {
            break;
        }
        let (a, width) = (
            o.ofs as usize,
            if matches!(o.what, What::Button(_)) {
                1
            } else {
                4
            },
        );
        let (Some(now_slice), Some(given_slice)) =
            (now.get(a..a + width), given.get_mut(a..a + width))
        else {
            continue;
        };
        if now_slice == given_slice {
            continue;
        }
        let value = if width == 1 {
            u32::from(now_slice.first().copied().unwrap_or(0))
        } else if let Ok(bytes) = now_slice.try_into() {
            u32::from_le_bytes(bytes)
        } else {
            continue;
        };
        // SAFETY: `w < room`, and caller guarantees `data` holds `room * sz` writable bytes with `sz >= 16`.
        let e = unsafe { data.add(w as usize * sz) };
        // SAFETY: `e` points to `sz >= 16` writable bytes within the caller's event buffer.
        unsafe {
            std::ptr::write_bytes(e, 0, sz);
            std::ptr::write_unaligned(e as *mut u32, o.ofs);
            std::ptr::write_unaligned(e.add(4) as *mut u32, value);
            std::ptr::write_unaligned(e.add(8) as *mut u32, at);
            std::ptr::write_unaligned(e.add(12) as *mut u32, next_seq());
        }
        given_slice.copy_from_slice(now_slice);
        w += 1;
    }
    if w > 0 || prev.is_none() {
        on_last(given);
    }
    w
}

#[cfg(test)]
/// # Safety
/// `buf.data` must be valid for writes of `buf.room as usize * buf.sz` bytes, and `buf.sz` must be at least 16 bytes.
pub(super) unsafe fn emit_joystick_events(
    buf: EventBuffer,
    f: &Format,
    ranges: &[Option<(i32, i32)>],
    pad: Option<&VirtualPad>,
    prev: Option<&[u8]>,
    next_seq: impl FnMut() -> u32,
) -> (u32, Vec<u8>) {
    let mut updated = None;
    // SAFETY: Caller guarantees `buf` satisfies `emit_joystick_events_cached` preconditions.
    let w = unsafe {
        emit_joystick_events_cached(buf, f, ranges, pad, prev, next_seq, |bytes| {
            updated = Some(bytes.to_vec());
        })
    };
    let given = updated.unwrap_or_else(|| prev.map(<[u8]>::to_vec).unwrap_or_default());
    (w, given)
}

/// Writes synthetic buffered DirectInput keyboard events (`DIDEVICEOBJECTDATA`) diffing
/// `now` against `prev`, up to `room` events of `sz` bytes (`sz >= EVENT_MIN`). Returns
/// `(events_written, next_last)` so the caller can update `Dev::last` when not peeking.
///
/// # Safety
/// `data` must be valid for writes of `room as usize * sz` bytes, and `sz` must be at least 16 bytes.
pub(super) unsafe fn emit_pinned_keyboard_events(
    data: *mut u8,
    sz: usize,
    room: u32,
    now: &[u8; 256],
    prev: Option<&[u8]>,
    at: u32,
    mut next_seq: impl FnMut() -> u32,
) -> (u32, [u8; 256]) {
    let mut given = match prev {
        Some(l) if l.len() == 256 => {
            let mut a = [0u8; 256];
            a.copy_from_slice(l);
            a
        }
        _ => [0u8; 256],
    };
    let mut w = 0u32;
    for (dik, (&n_val, g_slot)) in now.iter().zip(given.iter_mut()).enumerate() {
        if n_val != *g_slot && w < room {
            // SAFETY: `w < room`, and caller guarantees `data` holds `room * sz` writable bytes with `sz >= 16`.
            let e = unsafe { data.add(w as usize * sz) };
            // SAFETY: `e` points to `sz >= 16` writable bytes within the caller's event buffer.
            unsafe {
                std::ptr::write_bytes(e, 0, sz);
                std::ptr::write_unaligned(e as *mut u32, dik as u32);
                std::ptr::write_unaligned(e.add(4) as *mut u32, u32::from(n_val));
                std::ptr::write_unaligned(e.add(8) as *mut u32, at);
                std::ptr::write_unaligned(e.add(12) as *mut u32, next_seq());
            }
            *g_slot = n_val;
            w += 1;
        }
    }
    (w, given)
}

/// Writes synthetic buffered DirectInput mouse events (`DIDEVICEOBJECTDATA`) for a pinned
/// mouse. When `active` is `Some((dx, dy, dz, buttons))`, diffs deltas and buttons against
/// `prev` (re-baselining with zero delta jump if `prev.deltas` was invalidated during
/// `Policy::BlockAll`). When `active` is `None` (unfocused or blocked), emits button-up
/// (`0`) events for any buttons previously reported down in `prev` and sets the next delta
/// baseline to `inactive_deltas` (`Some(...)` when unfocused with live SHM counters, or
/// `None` during `Policy::BlockAll` so re-activation never produces a spurious delta jump).
///
/// # Safety
/// `buf.data` must be valid for writes of `buf.room as usize * buf.sz` bytes, and `buf.sz` must be at least 16 bytes.
pub(super) unsafe fn emit_pinned_mouse_events(
    buf: EventBuffer,
    active: Option<(i32, i32, i32, u32)>,
    inactive_deltas: Option<(i32, i32, i32)>,
    prev: Option<MouseLast>,
    mut next_seq: impl FnMut() -> u32,
) -> (u32, MouseLast) {
    let EventBuffer { data, sz, room, at } = buf;
    let mut w = 0u32;
    let mut emit = |ofs: u32, val: u32| -> bool {
        if w < room {
            // SAFETY: `w < room`, and caller guarantees `data` holds `room * sz` writable bytes with `sz >= 16`.
            let e = unsafe { data.add(w as usize * sz) };
            // SAFETY: `e` points to `sz >= 16` writable bytes within the caller's event buffer.
            unsafe {
                std::ptr::write_bytes(e, 0, sz);
                std::ptr::write_unaligned(e as *mut u32, ofs);
                std::ptr::write_unaligned(e.add(4) as *mut u32, val);
                std::ptr::write_unaligned(e.add(8) as *mut u32, at);
                std::ptr::write_unaligned(e.add(12) as *mut u32, next_seq());
            }
            w += 1;
            true
        } else {
            false
        }
    };
    if let Some((cx, cy, cz, cbtn)) = active {
        let pbtn = prev.map_or(cbtn, |p| p.buttons);
        let (px, py, pz) = prev.and_then(|p| p.deltas).unwrap_or((cx, cy, cz));
        let mut given_deltas = (px, py, pz);
        let mut given_btn = pbtn;
        let dx = cx.wrapping_sub(px);
        let dy = cy.wrapping_sub(py);
        let dz = cz.wrapping_sub(pz);
        if dx != 0 && emit(0, dx as u32) {
            given_deltas.0 = cx;
        }
        if dy != 0 && emit(4, dy as u32) {
            given_deltas.1 = cy;
        }
        if dz != 0 && emit(8, dz as u32) {
            given_deltas.2 = cz;
        }
        for b in 0..5u32 {
            let bit = 1u32 << b;
            if (cbtn & bit) != (pbtn & bit) && emit(12 + b, if cbtn & bit != 0 { 0x80 } else { 0 })
            {
                given_btn = (given_btn & !bit) | (cbtn & bit);
            }
        }
        (
            w,
            MouseLast {
                deltas: Some(given_deltas),
                buttons: given_btn,
            },
        )
    } else {
        let pbtn = prev.map_or(0, |p| p.buttons);
        let mut given_btn = pbtn;
        for b in 0..5u32 {
            let bit = 1u32 << b;
            if pbtn & bit != 0 && emit(12 + b, 0) {
                given_btn &= !bit;
            }
        }
        (
            w,
            MouseLast {
                deltas: inactive_deltas,
                buttons: given_btn,
            },
        )
    }
}

/// Keeps the events `keep` takes from a buffered read's `n` events of `size` bytes each,
/// moved up; how many are kept.
pub(super) fn keep_events(
    data: *mut u8,
    size: usize,
    n: u32,
    keep: impl Fn(u32, u32) -> bool,
) -> u32 {
    if size < 8 {
        return 0;
    }
    let mut w = 0usize;
    for r in 0..n as usize {
        // SAFETY: Caller passes a `DIDEVICEOBJECTDATA` buffer holding `n` entries of `size >= 8` bytes.
        let e = unsafe { data.add(r * size) };
        // SAFETY: `e` points to a readable event record whose first 8 bytes are `dwOfs` and `dwData`.
        let (ofs, value) = unsafe {
            (
                std::ptr::read_unaligned(e as *const u32),
                std::ptr::read_unaligned(e.add(4) as *const u32),
            )
        };
        if keep(ofs, value) {
            if w != r {
                // SAFETY: `w < r < n`, so both `e` and `data.add(w * size)` lie within the `n * size` buffer.
                unsafe { std::ptr::copy(e, data.add(w * size), size) };
            }
            w += 1;
        }
    }
    w as u32
}
