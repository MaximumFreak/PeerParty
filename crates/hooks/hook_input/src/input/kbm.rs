use super::*;

/// A key-state path answered `vkey` as `down`: whether that's a press during this opening
/// (`GLOBALS.overlay_hold.key_seen_up`; path 0 `GetAsyncKeyState`, 1 `GetKeyState`, 2 `GetKeyboardState`).
pub(super) fn key_pressed(path: usize, vkey: usize, down: bool) -> bool {
    let Some(seen) = GLOBALS
        .overlay_hold
        .key_seen_up
        .get(path)
        .and_then(|row| row.get(vkey))
    else {
        return false;
    };
    if down {
        return seen.swap(false, Ordering::Relaxed);
    }
    seen.store(true, Ordering::Relaxed);
    false
}

/// A `GetAsyncKeyState` or `GetKeyState` answer that went to the game while the overlay showed.
pub(super) fn note_key_answer(path: usize, vkey: i32, answer: i16) {
    if overlay::visible() && usize::try_from(vkey).is_ok_and(|k| key_pressed(path, k, answer < 0)) {
        GLOBALS
            .overlay_hold
            .reached_keys
            .fetch_add(1, Ordering::Relaxed);
    }
}

/// A `GetCursorPos` answer that went to the game while the overlay showed: a move when it
/// differs from the one before it in this opening.
pub(super) fn note_cursor_answer(x: i32, y: i32) {
    if !overlay::visible() {
        return;
    }
    let now = u64::from(x as u32) | (u64::from(y as u32) << 32);
    let before = GLOBALS
        .overlay_hold
        .reached_cursor_at
        .swap(now, Ordering::Relaxed);
    if before != u64::MAX && before != now {
        GLOBALS
            .overlay_hold
            .reached_cursor
            .fetch_add(1, Ordering::Relaxed);
    }
}

pub(super) fn hook_kbm() -> usize {
    let Some(m) = module("user32.dll") else {
        return 0;
    };
    let mut n = 0;
    if let Some(a) = proc_addr(m, c"GetAsyncKeyState".as_ptr().cast()) {
        n += arm_detour(
            &GLOBALS.detours.kbm.async_key,
            a,
            async_key_state as GetAsyncKeyStateFn,
            "GetAsyncKeyState",
        );
    }
    if let Some(a) = proc_addr(m, c"GetKeyState".as_ptr().cast()) {
        n += arm_detour(
            &GLOBALS.detours.kbm.key_state,
            a,
            key_state as GetKeyStateFn,
            "GetKeyState",
        );
    }
    if let Some(a) = proc_addr(m, c"GetKeyboardState".as_ptr().cast()) {
        n += arm_detour(
            &GLOBALS.detours.kbm.keyboard_state,
            a,
            keyboard_state as GetKeyboardStateFn,
            "GetKeyboardState",
        );
    }
    if let Some(a) = proc_addr(m, c"GetCursorPos".as_ptr().cast()) {
        n += arm_detour(
            &GLOBALS.detours.kbm.cursor_pos,
            a,
            cursor_pos as GetCursorPosFn,
            "GetCursorPos",
        );
    }
    if let Some(a) = proc_addr(m, c"SendInput".as_ptr().cast()) {
        n += arm_detour(
            &GLOBALS.detours.kbm.send_input,
            a,
            send_input as SendInputFn,
            "SendInput",
        );
    }
    n + cursor::hook()
}

/// Lock-free virtual keyboard/mouse key-transition and last-cursor state for a split-screen copy.
pub(super) struct KbmState {
    /// Keys seen down at the last `GetAsyncKeyState` of a `Virtual` copy.
    pub(super) async_down: [AtomicBool; 256],
    /// Keys seen down at the last `GetKeyState` of a `Virtual` copy.
    pub(super) state_down: [AtomicBool; 256],
    /// Each key's toggle bit as `GetKeyState` counts presses.
    pub(super) toggled: [AtomicBool; 256],
    /// Last cursor position a split-screen copy was given while it had the mouse, packed
    /// (x in the low half); `u64::MAX` for none yet.
    pub(super) last_cursor: AtomicU64,
    told_async_key: AtomicBool,
    told_key_state: AtomicBool,
    told_keyboard_state: AtomicBool,
    told_send_input: AtomicBool,
}

impl KbmState {
    pub(super) const fn new() -> Self {
        Self {
            async_down: [const { AtomicBool::new(false) }; 256],
            state_down: [const { AtomicBool::new(false) }; 256],
            toggled: [const { AtomicBool::new(false) }; 256],
            last_cursor: AtomicU64::new(u64::MAX),
            told_async_key: AtomicBool::new(false),
            told_key_state: AtomicBool::new(false),
            told_keyboard_state: AtomicBool::new(false),
            told_send_input: AtomicBool::new(false),
        }
    }

    pub(super) fn reset_transient(&self) {
        for ((a, s), t) in self
            .async_down
            .iter()
            .zip(&self.state_down)
            .zip(&self.toggled)
        {
            a.store(false, Ordering::Relaxed);
            s.store(false, Ordering::Relaxed);
            t.store(false, Ordering::Relaxed);
        }
        self.last_cursor.store(u64::MAX, Ordering::Relaxed);
    }
}

pub(super) static KBM_STATE: KbmState = KbmState::new();

thread_local! {
    /// Inside `focus_proc` dispatching a synthetic `WM_ACTIVATE` / `WM_SETFOCUS`: report
    /// mouse buttons as up to `GetAsyncKeyState` / `GetKeyState` so toolkits (such as
    /// SDL2's `focus_click_pending`) never mistake a split-screen pane activation for a
    /// focus-only click and swallow its button release.
    static IN_FOCUS_GAIN: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// RAII guard that suppresses mouse button queries while dispatching synthetic focus gain.
pub struct FocusGainGuard;

/// Begins suppressing mouse buttons during synthetic focus activation until the returned guard drops.
pub fn suppress_focus_click_buttons() -> FocusGainGuard {
    IN_FOCUS_GAIN.with(|n| n.set(n.get().saturating_add(1)));
    FocusGainGuard
}

impl Drop for FocusGainGuard {
    fn drop(&mut self) {
        IN_FOCUS_GAIN.with(|n| n.set(n.get().saturating_sub(1)));
    }
}

pub(super) fn suppress_mouse_button(vkey: i32) -> bool {
    matches!(vkey, 0x01 | 0x02 | 0x04 | 0x05 | 0x06) && IN_FOCUS_GAIN.with(|n| n.get() > 0)
}

/// Pure helper: `GetAsyncKeyState`'s low bit (pressed since the last call) from whether
/// the key is `down` now and was at the last call (`seen`, updated).
pub(super) fn pressed_since(down: bool, seen: &AtomicBool) -> i16 {
    let was = seen.swap(down, Ordering::Relaxed);
    i16::from(down && !was)
}

/// Pure helper: `GetKeyState`'s low bit for a key a `Virtual` copy's keyboard has: it
/// flips at each press (`seen`: down at the last call; `toggled` updated).
pub(super) fn toggle_on_press(down: bool, seen: &AtomicBool, toggled: &AtomicBool) -> i16 {
    if down && !seen.swap(down, Ordering::Relaxed) {
        toggled.fetch_xor(true, Ordering::Relaxed);
    } else if !down {
        seen.store(false, Ordering::Relaxed);
    }
    i16::from(toggled.load(Ordering::Relaxed))
}

pub(super) enum KbmPolicy {
    PassThrough,
    BlockAll,
    Virtual(
        peerparty_protocol::input_shm::VirtualKeyboard,
        peerparty_protocol::input_shm::VirtualMouse,
    ),
}

/// Fast KB/M policy for `GetAsyncKeyState` / `GetKeyState` / Raw Input KB/M: avoids copying
/// the full ~560-byte `InputSnapshot` + `MultiPadsBlock` + seat hashing on hot polling paths.
pub(super) fn kbm_policy() -> KbmPolicy {
    #[cfg(test)]
    if let Some(p) = *test_policy().lock() {
        return match p {
            Policy::PassThrough => KbmPolicy::PassThrough,
            Policy::BlockAll => KbmPolicy::BlockAll,
            Policy::Virtual(s) => KbmPolicy::Virtual(s.keyboard, s.mouse),
        };
    }
    if pads_held_back() {
        return KbmPolicy::BlockAll;
    }
    if let Some((mode, flags, kb, mouse)) = shm::read_kbm_fast() {
        return match mode {
            InputMode::PassThrough => KbmPolicy::PassThrough,
            InputMode::BlockAll => KbmPolicy::BlockAll,
            InputMode::Virtual if flags & INPUT_FLAG_PAD_HELD != 0 => KbmPolicy::BlockAll,
            InputMode::Virtual => KbmPolicy::Virtual(kb, mouse),
        };
    }
    KbmPolicy::PassThrough
}

pub(super) enum CursorPolicy {
    PassThrough,
    BlockAll,
    Virtual(
        peerparty_protocol::input_shm::VirtualMouse,
        peerparty_protocol::input_shm::PaneProjection,
    ),
}

/// Fast cursor policy for `GetCursorPos` / `on_forwarded_mouse_move`: avoids copying the
/// full ~560-byte `InputSnapshot` + `MultiPadsBlock` + seat hashing on cursor queries.
pub(super) fn cursor_policy() -> CursorPolicy {
    #[cfg(test)]
    if let Some(p) = *test_policy().lock() {
        return match p {
            Policy::PassThrough => CursorPolicy::PassThrough,
            Policy::BlockAll => CursorPolicy::BlockAll,
            Policy::Virtual(s) => CursorPolicy::Virtual(s.mouse, s.pane),
        };
    }
    if pads_held_back() {
        return CursorPolicy::BlockAll;
    }
    if let Some((mode, flags, mouse, pane)) = shm::read_cursor_fast() {
        return match mode {
            InputMode::PassThrough => CursorPolicy::PassThrough,
            InputMode::BlockAll => CursorPolicy::BlockAll,
            InputMode::Virtual if flags & INPUT_FLAG_PAD_HELD != 0 => CursorPolicy::BlockAll,
            InputMode::Virtual => CursorPolicy::Virtual(mouse, pane),
        };
    }
    CursorPolicy::PassThrough
}

pub(super) fn virtual_kbm_key_state(
    vkey: i32,
    kb: &peerparty_protocol::input_shm::VirtualKeyboard,
    mouse: &peerparty_protocol::input_shm::VirtualMouse,
) -> i16 {
    let down = match vkey {
        0x01 => mouse.active && mouse.is_down(MOUSE_LEFT),
        0x02 => mouse.active && mouse.is_down(MOUSE_RIGHT),
        0x04 => mouse.active && mouse.is_down(MOUSE_MIDDLE),
        0x05 => mouse.active && mouse.is_down(MOUSE_X1),
        0x06 => mouse.active && mouse.is_down(MOUSE_X2),
        0x5B | 0x5C => false,
        0..=255 => kb.active && kb.is_down(vkey as u8),
        _ => false,
    };
    if down { i16::MIN } else { 0 }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn async_key_state(vkey: i32) -> i16 {
        if suppress_mouse_button(vkey) {
            return 0;
        }
        match kbm_policy() {
            KbmPolicy::PassThrough => {
                if suppress_key_state_hotkey(vkey, real_shift_down) {
                    return 0;
                }
                // SAFETY: Forwards `vkey` verbatim to the hooked `GetAsyncKeyState`.
                GLOBALS.detours.kbm.async_key.call_or(0, |h| unsafe { h.call(vkey) })
            }
            KbmPolicy::BlockAll => {
                if shm::attached() || suppress_key_state_hotkey(vkey, real_shift_down) {
                    0
                } else {
                    // SAFETY: Forwards `vkey` verbatim to the hooked `GetAsyncKeyState`.
                    let answer = GLOBALS.detours.kbm.async_key.call_or(0, |h| unsafe { h.call(vkey) });
                    note_key_answer(0, vkey, answer);
                    answer
                }
            }
            KbmPolicy::Virtual(kb, mouse) => {
                if !KBM_STATE.told_async_key.swap(true, Ordering::Relaxed) {
                    log!("input: the game reads GetAsyncKeyState (keyboard active={})", kb.active);
                }
                if suppress_key_state_hotkey(vkey, || (kb.active && kb.is_down(0x10)) || real_shift_down()) {
                    return 0;
                }
                let v = virtual_kbm_key_state(vkey, &kb, &mouse);
                match usize::try_from(vkey).ok().and_then(|k| KBM_STATE.async_down.get(k)) {
                    Some(seen) => v | pressed_since(v < 0, seen),
                    None => v,
                }
            }
        }
    }
}

/// Caps Lock, Num Lock and Scroll Lock: their toggles are the keyboard's own, one for
/// every copy (their lights say so), so `GetKeyState`'s low bit is the real one.
pub(super) fn toggle_of(vkey: i32) -> i16 {
    if !matches!(vkey, 0x14 | 0x90 | 0x91) {
        return 0;
    }
    GLOBALS
        .detours
        .kbm
        .key_state
        .get()
        // SAFETY: Forwards a lock-key virtual key code verbatim to the hooked `GetKeyState`.
        .map_or(0, |h| unsafe { h.call(vkey) })
        & 1
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn key_state(vkey: i32) -> i16 {
        if suppress_mouse_button(vkey) {
            return 0;
        }
        match kbm_policy() {
            KbmPolicy::PassThrough => {
                if suppress_key_state_hotkey(vkey, real_shift_down) {
                    return 0;
                }
                // SAFETY: Forwards `vkey` verbatim to the hooked `GetKeyState`.
                GLOBALS.detours.kbm.key_state.call_or(0, |h| unsafe { h.call(vkey) })
            }
            KbmPolicy::BlockAll => {
                if shm::attached() || suppress_key_state_hotkey(vkey, real_shift_down) {
                    toggle_of(vkey)
                } else {
                    // SAFETY: Forwards `vkey` verbatim to the hooked `GetKeyState`.
                    let answer = GLOBALS.detours.kbm.key_state.call_or(0, |h| unsafe { h.call(vkey) });
                    note_key_answer(1, vkey, answer);
                    answer
                }
            }
            KbmPolicy::Virtual(kb, mouse) => {
                if !KBM_STATE.told_key_state.swap(true, Ordering::Relaxed) {
                    log!("input: the game reads GetKeyState (keyboard active={})", kb.active);
                }
                if suppress_key_state_hotkey(vkey, || (kb.active && kb.is_down(0x10)) || real_shift_down()) {
                    return toggle_of(vkey);
                }
                let v = virtual_kbm_key_state(vkey, &kb, &mouse);
                // The lock keys' toggles are the keyboard's own (`toggle_of`); any other
                // key's flips at each of this copy's presses of it.
                let toggle = match usize::try_from(vkey)
                    .ok()
                    .filter(|_| !matches!(vkey, 0x14 | 0x90 | 0x91))
                {
                    Some(k) => match (KBM_STATE.state_down.get(k), KBM_STATE.toggled.get(k)) {
                        (Some(seen), Some(toggled)) => toggle_on_press(v < 0, seen, toggled),
                        _ => toggle_of(vkey),
                    },
                    _ => toggle_of(vkey),
                };
                v | toggle
            }
        }
    }
}

fn mask_keyboard_state_hotkeys(buf: &mut [u8], shift_down: impl FnOnce() -> bool) {
    if !has_overlay_hotkeys() || buf.len() < 256 {
        return;
    }
    let mut shift_pressed = (buf.get(0x10).copied().unwrap_or(0)
        | buf.get(0xA0).copied().unwrap_or(0)
        | buf.get(0xA1).copied().unwrap_or(0))
        & 0x80
        != 0;
    let mut shift_down = Some(shift_down);
    for (slot, c) in buf.iter_mut().zip(&GLOBALS.overlay_hotkeys.claimed) {
        if (*slot & 0x80) != 0 && c.load(Ordering::Relaxed) {
            if !shift_pressed {
                if shift_down.take().is_some_and(|f| f()) {
                    shift_pressed = true;
                } else {
                    return;
                }
            }
            *slot &= !0x80;
        }
    }
}

/// Fills a 256-byte Win32 `GetKeyboardState` buffer directly from `kb.keys` (`8 x u32`
/// bitmask words), clears `VK_LWIN`/`VK_RWIN` (`0x5B`/`0x5C`), and writes the 5 mouse
/// button slots (`0x01`, `0x02`, `0x04`, `0x05`, `0x06`).
pub(super) fn fill_virtual_keyboard_state(
    buf: &mut [u8],
    kb: &peerparty_protocol::input_shm::VirtualKeyboard,
    mouse: &peerparty_protocol::input_shm::VirtualMouse,
) {
    buf.fill(0);
    if kb.active {
        for (word_idx, word) in kb.keys.iter().copied().enumerate() {
            let mut bits = word;
            while bits != 0 {
                let bit = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                if let Some(slot) = buf.get_mut(word_idx * 32 + bit) {
                    *slot = 0x80;
                }
            }
        }
    }
    if let Some(slot) = buf.get_mut(0x5B) {
        *slot = 0;
    }
    if let Some(slot) = buf.get_mut(0x5C) {
        *slot = 0;
    }
    for (vk, bit) in [
        (0x01usize, MOUSE_LEFT),
        (0x02, MOUSE_RIGHT),
        (0x04, MOUSE_MIDDLE),
        (0x05, MOUSE_X1),
        (0x06, MOUSE_X2),
    ] {
        if let Some(slot) = buf.get_mut(vk) {
            *slot = if mouse.active && mouse.is_down(bit) {
                0x80
            } else {
                0
            };
        }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn keyboard_state(out: *mut u8) -> i32 {
        if out.is_null() {
            return 0;
        }
        match kbm_policy() {
            KbmPolicy::PassThrough => {
                // SAFETY: Forwards the caller's 256-byte `GetKeyboardState` buffer pointer verbatim.
                let rc = GLOBALS.detours.kbm.keyboard_state.call_or(0, |h| unsafe { h.call(out) });
                if rc != 0 {
                    // SAFETY: `out` is non-null and Win32 `GetKeyboardState` requires a writable 256-byte buffer.
                    mask_keyboard_state_hotkeys(unsafe { std::slice::from_raw_parts_mut(out, 256) }, real_shift_down);
                }
                rc
            }
            KbmPolicy::BlockAll => {
                if shm::attached() {
                    // SAFETY: `out` is non-null and writable for 256 bytes per `GetKeyboardState` contract.
                    unsafe { std::ptr::write_bytes(out, 0, 256) };
                    for vk in [0x14, 0x90, 0x91] {
                        // SAFETY: `vk` is in `0..256`, within the caller's 256-byte buffer.
                        unsafe { *out.add(vk) = toggle_of(vk as i32) as u8 };
                    }
                    1
                } else {
                    // SAFETY: Forwards the caller's 256-byte `GetKeyboardState` buffer pointer verbatim.
                    let rc = GLOBALS.detours.kbm.keyboard_state.call_or(0, |h| unsafe { h.call(out) });
                    if rc != 0 {
                        // SAFETY: `out` is non-null and writable for 256 bytes per `GetKeyboardState` contract.
                        let buf = unsafe { std::slice::from_raw_parts_mut(out, 256) };
                        mask_keyboard_state_hotkeys(buf, real_shift_down);
                        if overlay::visible() {
                            // Every key's state is followed; the call counts once at most.
                            let pressed = buf.iter().enumerate().fold(false, |any, (vk, b)| key_pressed(2, vk, b & 0x80 != 0) | any);
                            if pressed {
                                GLOBALS
            .overlay_hold
            .reached_keys
            .fetch_add(1, Ordering::Relaxed);
                            }
                        }
                    }
                    rc
                }
            }
            KbmPolicy::Virtual(kb, mouse) => {
                if !KBM_STATE.told_keyboard_state.swap(true, Ordering::Relaxed) {
                    log!("input: the game reads GetKeyboardState (keyboard active={})", kb.active);
                }
                // SAFETY: `out` is non-null and writable for 256 bytes per `GetKeyboardState` contract.
                let buf = unsafe { std::slice::from_raw_parts_mut(out, 256) };
                fill_virtual_keyboard_state(buf, &kb, &mouse);
                for vk in [0x14usize, 0x90, 0x91] {
                    if let Some(slot) = buf.get_mut(vk) {
                        *slot |= toggle_of(vk as i32) as u8;
                    }
                }
                mask_keyboard_state_hotkeys(buf, real_shift_down);
                1
            }
        }
    }
}

/// The copy's cursor is at `(x, y)` now (it had the mouse, or its game put it there).
pub(super) fn remember_cursor(x: i32, y: i32) {
    KBM_STATE.last_cursor.store(
        u64::from(x as u32) | (u64::from(y as u32) << 32),
        Ordering::Relaxed,
    );
}
/// Where a copy that has never had the mouse sees the cursor: Windows' own "nowhere"
/// (where it puts minimized windows), off every screen.
pub(super) const OFF_WINDOW: (i32, i32) = (-32000, -32000);

/// Calls the real (unhooked) Win32 `GetCursorPos` directly.
pub(super) fn real_cursor_pos(pt: *mut POINT) -> i32 {
    match GLOBALS.detours.kbm.cursor_pos.get() {
        // SAFETY: Forwards `pt` verbatim to the hooked `GetCursorPos`.
        Some(h) => unsafe { h.call(pt) },
        // SAFETY: Forwards `pt` verbatim to Win32 `GetCursorPos`.
        None => unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos(pt) },
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn cursor_pos(pt: *mut POINT) -> i32 {
        // While a split-screen copy's overlay has its input, the real cursor (another
        // pane's, or over the overlay) isn't its: it stays where it last was.
        let p = match cursor_policy() {
            CursorPolicy::BlockAll if shm::attached() => CursorPolicy::Virtual(
                peerparty_protocol::input_shm::VirtualMouse::default(),
                peerparty_protocol::input_shm::PaneProjection::default(),
            ),
            p => p,
        };
        let block_all = matches!(p, CursorPolicy::BlockAll);
        if let CursorPolicy::Virtual(mouse, pane) = p
            && !pt.is_null()
        {
            if mouse.active {
                let (x, y) = cursor::now(&mouse, &pane);
                // SAFETY: `pt` is a non-null writable `POINT` pointer from `GetCursorPos`.
                unsafe {
                    (*pt).x = x;
                    (*pt).y = y;
                }
                remember_cursor(x, y);
                return 1;
            }
            // Another pane has the mouse: this copy's cursor stays where it last was (the
            // real one is over another copy, maybe over this one's window too: every copy's
            // window sits at the same place behind the session's). One that has never had
            // the mouse sees it far off its window, so nothing in it is hovered.
            cursor::reset_anchor_base();
            let last = KBM_STATE.last_cursor.load(Ordering::Relaxed);
            let (x, y) = if last != u64::MAX { (last as u32 as i32, (last >> 32) as u32 as i32) } else { OFF_WINDOW };
            // SAFETY: `pt` is a non-null writable `POINT` pointer from `GetCursorPos`.
            unsafe {
                (*pt).x = x;
                (*pt).y = y;
            }
            return 1;
        }
        // SAFETY: Forwards `pt` verbatim to the hooked `GetCursorPos`.
        let rc = GLOBALS.detours.kbm.cursor_pos.call_or(0, |h| unsafe { h.call(pt) });
        if block_all && rc != 0 && !pt.is_null() {
            // SAFETY: `GetCursorPos` returned non-zero with a non-null `pt`.
            let at = unsafe { *pt };
            note_cursor_answer(at.x, at.y);
        }
        rc
    }
}

/// Pure helper: whether synthetic `SendInput` calls from the game process should be
/// no-opped so toolkits (e.g. `winit`'s `force_window_active` injecting `VK_LMENU`)
/// cannot leak key or mouse events into the real foreground window or other panes.
#[cfg(test)]
pub(super) fn should_block_send_input(
    shm_attached: bool,
    focus_spoofed: bool,
    policy: Policy,
) -> bool {
    shm_attached || focus_spoofed || matches!(policy, Policy::Virtual(_))
}

/// Pure helper: return value when `SendInput` is intercepted and no-opped.
/// Preserves Win32's `0` failure return for empty or malformed calls, and reports
/// `c_inputs` as accepted for valid synthetic input batches.
pub(super) fn blocked_send_input_result(c_inputs: u32, p_inputs_null: bool, cb_size: i32) -> u32 {
    if c_inputs == 0 || p_inputs_null || cb_size <= 0 {
        0
    } else {
        c_inputs
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn send_input(
        c_inputs: u32,
        p_inputs: *const u8,
        cb_size: i32,
    ) -> u32 {
        if shm::attached()
            || crate::window::focus_spoofed()
            || matches!(kbm_policy(), KbmPolicy::Virtual(..))
        {
            if !KBM_STATE.told_send_input.swap(true, Ordering::Relaxed) {
                log!(
                    "input: blocked synthetic SendInput ({c_inputs} event(s)) from contained pane to prevent cross-window leaks"
                );
            }
            return blocked_send_input_result(c_inputs, p_inputs.is_null(), cb_size);
        }
        GLOBALS
            .detours
            .kbm
            .send_input
            // SAFETY: Forwards the caller's `SendInput` arguments verbatim when not contained.
            .call_or(0, |h| unsafe { h.call(c_inputs, p_inputs, cb_size) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn send_input_blocked_when_isolated_or_focus_spoofed() {
        let virt = Policy::Virtual(InputSnapshot {
            mode: InputMode::Virtual,
            ..Default::default()
        });
        assert!(!should_block_send_input(false, false, Policy::PassThrough));
        assert!(!should_block_send_input(false, false, Policy::BlockAll));
        assert!(should_block_send_input(true, false, Policy::PassThrough));
        assert!(should_block_send_input(true, false, Policy::BlockAll));
        assert!(should_block_send_input(false, true, Policy::PassThrough));
        assert!(should_block_send_input(false, false, virt));
        assert!(should_block_send_input(true, true, virt));
    }

    #[test]
    fn blocked_send_input_returns_count_for_valid_batches_and_zero_otherwise() {
        assert_eq!(blocked_send_input_result(2, false, 40), 2);
        assert_eq!(blocked_send_input_result(1, false, 28), 1);
        assert_eq!(blocked_send_input_result(0, false, 40), 0);
        assert_eq!(blocked_send_input_result(2, true, 40), 0);
        assert_eq!(blocked_send_input_result(2, false, 0), 0);
        assert_eq!(blocked_send_input_result(2, false, -1), 0);
    }

    #[test]
    fn send_input_detour_noops_and_returns_count_under_virtual_policy() {
        let _turn = crate::overlay::test_turn();
        *test_policy().lock() = Some(Policy::Virtual(InputSnapshot {
            mode: InputMode::Virtual,
            ..Default::default()
        }));
        let dummy = [0u8; 40];
        // SAFETY: Under `Policy::Virtual`, `send_input` returns without dereferencing `p_inputs`.
        let accepted = unsafe { send_input(2, dummy.as_ptr(), 40) };
        // SAFETY: Under `Policy::Virtual`, `send_input` handles null `p_inputs` without dereferencing it.
        let rejected_null = unsafe { send_input(2, std::ptr::null(), 40) };
        // SAFETY: Under `Policy::Virtual`, `send_input` handles zero count without dereferencing `p_inputs`.
        let rejected_zero = unsafe { send_input(0, dummy.as_ptr(), 40) };
        *test_policy().lock() = None;

        assert_eq!(accepted, 2);
        assert_eq!(rejected_null, 0);
        assert_eq!(rejected_zero, 0);
    }

    #[test]
    fn windows_keys_filtered_in_contained_panes_and_virtual_key_state() {
        let _turn = crate::overlay::test_turn();
        // Message-level suppression filters VK_LWIN / VK_RWIN only while contained.
        for msg in [0x0100, 0x0101, 0x0104, 0x0105] {
            assert!(is_contained_win_key_msg(msg, 0x5B, true));
            assert!(is_contained_win_key_msg(msg, 0x5C, true));
            assert!(!is_contained_win_key_msg(msg, 0x5B, false));
            assert!(!is_contained_win_key_msg(msg, 0x5C, false));
            assert!(!is_contained_win_key_msg(msg, 0x57, true));
        }
        assert!(!is_contained_win_key_msg(0x0102, 0x5B, true)); // WM_CHAR

        // Virtual key-state helpers never report VK_LWIN / VK_RWIN as pressed.
        let mut snap = InputSnapshot {
            mode: InputMode::Virtual,
            ..Default::default()
        };
        snap.keyboard.active = true;
        snap.keyboard.set(0x5B, true);
        snap.keyboard.set(0x5C, true);
        snap.keyboard.set(0x57, true);
        assert_eq!(virtual_kbm_key_state(0x5B, &snap.keyboard, &snap.mouse), 0);
        assert_eq!(virtual_kbm_key_state(0x5C, &snap.keyboard, &snap.mouse), 0);
        assert_eq!(
            virtual_kbm_key_state(0x57, &snap.keyboard, &snap.mouse),
            i16::MIN
        );

        // Raw Input keyboard reports drop VK_LWIN / VK_RWIN in Virtual mode only.
        let make_raw_key = |vk: u16| {
            let header = 24usize;
            let mut buf = vec![0u8; header + 16];
            buf[0..4].copy_from_slice(&1u32.to_le_bytes()); // RIM_TYPEKEYBOARD
            buf[header + 6..header + 8].copy_from_slice(&vk.to_le_bytes());
            (buf, header)
        };
        let (mut lwin, hdr) = make_raw_key(0x5B);
        let (mut rwin, _) = make_raw_key(0x5C);
        let (mut wkey, _) = make_raw_key(0x57);
        assert!(!raw::keep_raw_with(&mut lwin, hdr, &Policy::Virtual(snap)));
        assert!(!raw::keep_raw_with(&mut rwin, hdr, &Policy::Virtual(snap)));
        assert!(raw::keep_raw_with(&mut wkey, hdr, &Policy::Virtual(snap)));
        assert!(raw::keep_raw_with(&mut lwin, hdr, &Policy::PassThrough));
    }
}
