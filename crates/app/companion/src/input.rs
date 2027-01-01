//! Thread-safe remote input bridge for Companion Screen devices.
//!
//! Converts incoming compact binary WebSocket input packets (standard W3C Gamepad API,
//! built-in multi-touch virtual controller, mouse absolute/Pointer-Lock deltas, and
//! keyboard key presses) into PeerParty's `VirtualPad`, `VirtualMouse`, and
//! `VirtualKeyboard` types so `InputHub` atomically merges them into the player pane
//! displayed on the Companion Screen.
//!
//! Held keys and connected virtual pad state live for the exact lifetime of the active
//! WebSocket session (cleared immediately on disconnect, blur, `set_enabled(false)`, or
//! explicit `clear_all`), avoiding premature key drops during long holds (e.g. sprinting).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use peerparty_base::sync::Mutex;
use peerparty_protocol::input_shm::{
    InputMode, KEY_WORDS, MOUSE_LEFT, MOUSE_MIDDLE, MOUSE_RIGHT, MOUSE_X1, MOUSE_X2,
    VirtualKeyboard, VirtualMouse, VirtualPad,
};

type WakeFn = Arc<dyn Fn() + Send + Sync>;

/// Remote gamepad packet fields mirroring `MSG_INPUT_PAD`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PadInput {
    /// XInput-compatible button bitmask.
    pub buttons: u32,
    /// Left trigger (`0..=255`).
    pub left_trigger: u8,
    /// Right trigger (`0..=255`).
    pub right_trigger: u8,
    /// Left stick X (`-32768..=32767`).
    pub thumb_lx: i16,
    /// Left stick Y (`-32768..=32767`).
    pub thumb_ly: i16,
    /// Right stick X (`-32768..=32767`).
    pub thumb_rx: i16,
    /// Right stick Y (`-32768..=32767`).
    pub thumb_ry: i16,
}

/// Remote mouse packet fields mirroring `MSG_INPUT_MOUSE`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MouseInput {
    /// True when pointer lock relative mode is active.
    pub is_relative: bool,
    /// Absolute cursor X in virtual display pixels.
    pub x: i32,
    /// Absolute cursor Y in virtual display pixels.
    pub y: i32,
    /// Relative X delta.
    pub dx: i16,
    /// Relative Y delta.
    pub dy: i16,
    /// Scroll wheel delta (Win32 WHEEL_DELTA units).
    pub wheel: i16,
    /// Mouse button bitmask (`bit0=L, bit1=R, bit2=M, bit3=X1, bit4=X2`).
    pub buttons_mask: u8,
}

/// Pending haptic rumble pulse to forward back to a Companion device's controller/phone.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RumbleCommand {
    /// Low-frequency motor strength (`0..=65535`).
    pub low_freq: u16,
    /// High-frequency motor strength (`0..=65535`).
    pub high_freq: u16,
    /// Duration in milliseconds.
    pub duration_ms: u16,
}

/// Snapshot of remote Companion Screen inputs consumed each tick by `SessionHost` / `InputHub`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CompanionInputSnapshot {
    /// Remote gamepad (physical Bluetooth controller on tablet/phone or virtual touch pad).
    pub pad: VirtualPad,
    /// Remote mouse (absolute pane coordinates or Pointer-Lock relative deltas).
    pub mouse: VirtualMouse,
    /// Remote keyboard state.
    pub keyboard: VirtualKeyboard,
    /// True if any remote input source is currently active in this session.
    pub any_active: bool,
}

#[derive(Default)]
struct Inner {
    pad: VirtualPad,
    mouse: VirtualMouse,
    keyboard: VirtualKeyboard,
    pending_rumble: Option<RumbleCommand>,
    wake: Option<WakeFn>,
    rumble_wake: Option<WakeFn>,
}

/// Lock-light shared remote input state updated by the Companion WebSocket reader thread
/// and sampled atomically by `InputHub`.
pub struct CompanionInputState {
    enabled: AtomicBool,
    has_pad: AtomicBool,
    has_rumble: AtomicBool,
    pad_packet: AtomicU32,
    inner: Mutex<Inner>,
}

impl Default for CompanionInputState {
    fn default() -> Self {
        Self::new(true)
    }
}

impl CompanionInputState {
    /// Creates a new remote input bridge with forwarding initially `enabled`.
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled: AtomicBool::new(enabled),
            has_pad: AtomicBool::new(false),
            has_rumble: AtomicBool::new(false),
            pad_packet: AtomicU32::new(1),
            inner: Mutex::new(Inner::default()),
        }
    }

    /// Registers or clears a wakeup callback invoked whenever remote input state changes
    /// (e.g. `desktop::notify_input()` so the host loop wakes in <1 ms).
    pub fn set_wake(&self, wake: Option<WakeFn>) {
        self.inner.lock().wake = wake;
    }

    /// Registers or clears a wakeup callback invoked whenever a host rumble command is queued
    /// so the active companion writer thread transmits it immediately without polling.
    pub fn set_rumble_wake(&self, wake: Option<WakeFn>) {
        self.inner.lock().rumble_wake = wake;
    }

    /// Returns whether remote input forwarding is enabled.
    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Acquire)
    }

    /// Enables or disables remote input forwarding. Disabling immediately clears active keys/buttons.
    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Release);
        if !enabled {
            self.clear_all();
        }
    }

    /// Returns a monotonic counter incremented on every remote gamepad / touch-pad packet
    /// (and when active pad state is cleared) so `SessionHost` can take the `<1 ms` pad fast path.
    pub fn pad_seq(&self) -> u32 {
        self.pad_packet.load(Ordering::Acquire)
    }

    /// Immediately clears all held buttons, sticks, keys, and mouse buttons (called on disconnect or blur).
    pub fn clear_all(&self) {
        let cb = {
            let mut g = self.inner.lock();
            let had_pad = g.pad.connected;
            g.pad = VirtualPad::default();
            self.has_pad.store(false, Ordering::Release);
            g.mouse.buttons = 0;
            g.mouse.delta_x = 0;
            g.mouse.delta_y = 0;
            g.mouse.wheel_delta = 0;
            g.mouse.active = false;
            g.keyboard = VirtualKeyboard::default();
            if had_pad {
                let next = self.pad_packet.load(Ordering::Relaxed).wrapping_add(1);
                self.pad_packet.store(next, Ordering::Release);
            }
            g.wake.clone()
        };
        if let Some(f) = cb {
            f();
        }
    }

    /// Applies a remote gamepad packet (XInput button bitmask + triggers + signed 16-bit sticks).
    pub fn apply_pad(&self, pad: PadInput) {
        if !self.is_enabled() {
            return;
        }
        let cb = {
            let mut g = self.inner.lock();
            let pkt = self.pad_packet.load(Ordering::Relaxed).wrapping_add(1);
            g.pad = VirtualPad {
                connected: true,
                buttons: pad.buttons,
                left_trigger: pad.left_trigger,
                right_trigger: pad.right_trigger,
                thumb_lx: pad.thumb_lx,
                thumb_ly: pad.thumb_ly,
                thumb_rx: pad.thumb_rx,
                thumb_ry: pad.thumb_ry,
                packet_number: pkt,
                xinput_slot: None,
                non_xinput_slot: None,
                hid_key: 0,
                wgi_id: 0,
            };
            self.has_pad.store(true, Ordering::Release);
            // Publish `pad_packet` after writing `g.pad` under lock so `SessionHost::step()`
            // can never observe the new sequence number ahead of the new pad state.
            self.pad_packet.store(pkt, Ordering::Release);
            g.wake.clone()
        };
        if let Some(f) = cb {
            f();
        }
    }

    /// Applies a remote mouse packet (either absolute pane pixel coords or relative deltas + buttons + wheel).
    pub fn apply_mouse(&self, mouse: MouseInput) {
        if !self.is_enabled() {
            return;
        }
        let mut buttons = 0u32;
        if (mouse.buttons_mask & 0x01) != 0 {
            buttons |= MOUSE_LEFT;
        }
        if (mouse.buttons_mask & 0x02) != 0 {
            buttons |= MOUSE_RIGHT;
        }
        if (mouse.buttons_mask & 0x04) != 0 {
            buttons |= MOUSE_MIDDLE;
        }
        if (mouse.buttons_mask & 0x08) != 0 {
            buttons |= MOUSE_X1;
        }
        if (mouse.buttons_mask & 0x10) != 0 {
            buttons |= MOUSE_X2;
        }
        let cb = {
            let mut g = self.inner.lock();
            g.mouse.active = true;
            g.mouse.virtual_cursor = true;
            if !mouse.is_relative {
                g.mouse.cursor_x = mouse.x;
                g.mouse.cursor_y = mouse.y;
            }
            g.mouse.delta_x = g.mouse.delta_x.wrapping_add(i32::from(mouse.dx));
            g.mouse.delta_y = g.mouse.delta_y.wrapping_add(i32::from(mouse.dy));
            g.mouse.wheel_delta = g.mouse.wheel_delta.wrapping_add(i32::from(mouse.wheel));
            g.mouse.buttons = buttons;
            g.wake.clone()
        };
        if let Some(f) = cb {
            f();
        }
    }

    /// Applies a remote keyboard key-down or key-up event using a Win32 VK code (`0..=255`).
    pub fn apply_key(&self, down: bool, vk: u16) {
        if !self.is_enabled() {
            return;
        }
        let vk = usize::from(vk);
        if vk / 32 >= KEY_WORDS {
            return;
        }
        let cb = {
            let mut g = self.inner.lock();
            g.keyboard.active = true;
            set_key_bit(&mut g.keyboard.keys, vk, down);
            // Mirror sided Shift/Ctrl/Alt (`VK_LSHIFT..=VK_RMENU`, `0xA0..=0xA5`) into the
            // generic modifier VK (`VK_SHIFT=0x10`, `VK_CONTROL=0x11`, `VK_MENU=0x12`),
            // matching `Kbm::apply` so both sided Win32/DirectInput queries and generic
            // modifier queries work, and generic stays held while either side is down.
            if matches!(vk, 0xA0..=0xA5) {
                let left = vk & !1;
                let generic = 0x10 + (vk - 0xA0) / 2;
                let either = key_bit_down(&g.keyboard.keys, left)
                    || key_bit_down(&g.keyboard.keys, left + 1);
                set_key_bit(&mut g.keyboard.keys, generic, either);
            } else if matches!(vk, 0x10..=0x12) {
                // Backwards-compatible fallback for clients sending generic `0x10..=0x12`:
                // mirror onto the left-side VK on press and clear both sides on release.
                let left = 0xA0 + (vk - 0x10) * 2;
                set_key_bit(&mut g.keyboard.keys, left, down);
                if !down {
                    set_key_bit(&mut g.keyboard.keys, left + 1, false);
                }
            }
            g.wake.clone()
        };
        if let Some(f) = cb {
            f();
        }
    }

    /// Queues a controller rumble command to send to the connected companion client.
    pub fn push_rumble(&self, cmd: RumbleCommand) {
        let cb = {
            let mut g = self.inner.lock();
            g.pending_rumble = Some(cmd);
            self.has_rumble.store(true, Ordering::Release);
            g.rumble_wake.clone()
        };
        if let Some(f) = cb {
            f();
        }
    }

    /// Takes any pending rumble command to transmit over the WebSocket.
    pub fn take_rumble(&self) -> Option<RumbleCommand> {
        if !self.has_rumble.load(Ordering::Relaxed) {
            return None;
        }
        let mut g = self.inner.lock();
        self.has_rumble.store(false, Ordering::Release);
        g.pending_rumble.take()
    }

    /// Returns whether a remote gamepad is actively connected.
    pub fn has_remote_gamepad(&self) -> bool {
        self.is_enabled() && self.has_pad.load(Ordering::Acquire)
    }

    /// Samples the current remote input state for atomic merging into a player's `InputSnapshot`.
    pub fn snapshot(&self) -> CompanionInputSnapshot {
        if !self.is_enabled() {
            return CompanionInputSnapshot::default();
        }
        let g = self.inner.lock();
        let any_active = g.pad.connected || g.mouse.active || g.keyboard.active;
        CompanionInputSnapshot {
            pad: g.pad,
            mouse: g.mouse,
            keyboard: g.keyboard,
            any_active,
        }
    }
}

/// Merges `remote` Companion Screen inputs into an instance's `InputSnapshot` without
/// overriding an active local host controller or keyboard/mouse (only in `InputMode::Virtual`).
pub fn merge_into_snapshot(
    dst: &mut peerparty_protocol::input_shm::InputSnapshot,
    remote: &CompanionInputSnapshot,
) {
    if !remote.any_active || dst.mode != InputMode::Virtual {
        return;
    }
    if remote.pad.connected {
        if !dst.pad.connected {
            dst.pad = remote.pad;
            dst.pads[0] = remote.pad;
            if dst.pad_count == 0 {
                dst.pad_count = 1;
            }
        } else {
            merge_pad(&mut dst.pad, &remote.pad);
            merge_pad(&mut dst.pads[0], &remote.pad);
        }
    }
    if remote.keyboard.active {
        dst.keyboard.active = true;
        for (dst_w, src_w) in dst
            .keyboard
            .keys
            .iter_mut()
            .zip(remote.keyboard.keys.iter())
        {
            *dst_w |= *src_w;
        }
    }
    if remote.mouse.active {
        if !dst.mouse.active {
            dst.mouse = remote.mouse;
        } else {
            dst.mouse.cursor_x = remote.mouse.cursor_x;
            dst.mouse.cursor_y = remote.mouse.cursor_y;
            dst.mouse.delta_x = dst.mouse.delta_x.wrapping_add(remote.mouse.delta_x);
            dst.mouse.delta_y = dst.mouse.delta_y.wrapping_add(remote.mouse.delta_y);
            dst.mouse.wheel_delta = dst.mouse.wheel_delta.wrapping_add(remote.mouse.wheel_delta);
            dst.mouse.buttons |= remote.mouse.buttons;
        }
    }
}

fn set_key_bit(keys: &mut [u32; KEY_WORDS], vk: usize, down: bool) {
    let word = vk / 32;
    let bit = 1u32 << (vk % 32);
    if let Some(slot) = keys.get_mut(word) {
        if down {
            *slot |= bit;
        } else {
            *slot &= !bit;
        }
    }
}

fn key_bit_down(keys: &[u32; KEY_WORDS], vk: usize) -> bool {
    let word = vk / 32;
    let bit = 1u32 << (vk % 32);
    keys.get(word).is_some_and(|&w| (w & bit) != 0)
}

fn merge_pad(dst: &mut VirtualPad, src: &VirtualPad) {
    dst.connected = true;
    dst.buttons |= src.buttons;
    dst.left_trigger = dst.left_trigger.max(src.left_trigger);
    dst.right_trigger = dst.right_trigger.max(src.right_trigger);
    if i32::from(src.thumb_lx).abs() > i32::from(dst.thumb_lx).abs() {
        dst.thumb_lx = src.thumb_lx;
    }
    if i32::from(src.thumb_ly).abs() > i32::from(dst.thumb_ly).abs() {
        dst.thumb_ly = src.thumb_ly;
    }
    if i32::from(src.thumb_rx).abs() > i32::from(dst.thumb_rx).abs() {
        dst.thumb_rx = src.thumb_rx;
    }
    if i32::from(src.thumb_ry).abs() > i32::from(dst.thumb_ry).abs() {
        dst.thumb_ry = src.thumb_ry;
    }
    dst.packet_number = dst.packet_number.wrapping_add(src.packet_number);
}

#[cfg(test)]
mod tests {
    use super::*;
    use peerparty_protocol::input_shm::InputSnapshot;

    #[test]
    fn pad_mouse_key_merge_and_clear() {
        let st = CompanionInputState::new(true);
        st.apply_pad(PadInput {
            buttons: 0x1000,
            left_trigger: 200,
            right_trigger: 50,
            thumb_lx: 12000,
            thumb_ly: -4000,
            thumb_rx: 0,
            thumb_ry: 0,
        });
        st.apply_mouse(MouseInput {
            is_relative: false,
            x: 640,
            y: 360,
            dx: 10,
            dy: -5,
            wheel: 120,
            buttons_mask: 0x01,
        });
        st.apply_key(true, 0x57); // 'W'
        let snap = st.snapshot();
        assert!(snap.any_active);
        assert!(snap.pad.connected);
        assert_eq!(snap.pad.buttons, 0x1000);
        assert_eq!(snap.mouse.cursor_x, 640);
        assert_eq!(snap.mouse.buttons, MOUSE_LEFT);

        // Ignored when snapshot is BlockAll (overlay open).
        let mut blocked = InputSnapshot {
            mode: InputMode::BlockAll,
            ..Default::default()
        };
        merge_into_snapshot(&mut blocked, &snap);
        assert!(!blocked.pad.connected);
        assert!(!blocked.keyboard.active);

        // Applied cleanly when Virtual.
        let mut dst = InputSnapshot {
            mode: InputMode::Virtual,
            ..Default::default()
        };
        merge_into_snapshot(&mut dst, &snap);
        assert!(dst.pad.connected);
        assert_eq!(dst.pad_count, 1);
        assert_eq!(dst.pad.buttons, 0x1000);
        assert!(dst.keyboard.active);
        assert_ne!(dst.keyboard.keys[0x57 / 32] & (1 << (0x57 % 32)), 0);
        assert!(dst.mouse.active);
        assert_eq!(dst.mouse.delta_x, 10);

        st.clear_all();
        let after = st.snapshot();
        assert!(!after.any_active);
        assert!(!after.pad.connected);
        assert_eq!(after.mouse.buttons, 0);
        assert_eq!(after.mouse.delta_x, 0);
        assert_eq!(after.mouse.delta_y, 0);
        assert_eq!(after.mouse.wheel_delta, 0);
    }

    #[test]
    fn sided_modifiers_mirror_generic_and_survive_single_side_release() {
        let st = CompanionInputState::new(true);
        // Press LShift (0xA0) -> both LShift (0xA0) and generic Shift (0x10) are down.
        st.apply_key(true, 0xA0);
        let s1 = st.snapshot();
        assert!(key_bit_down(&s1.keyboard.keys, 0xA0));
        assert!(!key_bit_down(&s1.keyboard.keys, 0xA1));
        assert!(key_bit_down(&s1.keyboard.keys, 0x10));

        // Press RShift (0xA1) as well, then release LShift (0xA0): RShift & generic stay down.
        st.apply_key(true, 0xA1);
        st.apply_key(false, 0xA0);
        let s2 = st.snapshot();
        assert!(!key_bit_down(&s2.keyboard.keys, 0xA0));
        assert!(key_bit_down(&s2.keyboard.keys, 0xA1));
        assert!(key_bit_down(&s2.keyboard.keys, 0x10));

        // Release RShift -> both RShift and generic Shift clear.
        st.apply_key(false, 0xA1);
        let s3 = st.snapshot();
        assert!(!key_bit_down(&s3.keyboard.keys, 0xA1));
        assert!(!key_bit_down(&s3.keyboard.keys, 0x10));

        // Ctrl (0xA2/0xA3 -> 0x11) and Alt (0xA4/0xA5 -> 0x12).
        st.apply_key(true, 0xA3);
        st.apply_key(true, 0xA4);
        let s4 = st.snapshot();
        assert!(key_bit_down(&s4.keyboard.keys, 0xA3));
        assert!(key_bit_down(&s4.keyboard.keys, 0x11));
        assert!(key_bit_down(&s4.keyboard.keys, 0xA4));
        assert!(key_bit_down(&s4.keyboard.keys, 0x12));

        // Legacy generic VK_CONTROL (0x11) release clears both sides.
        st.apply_key(false, 0x11);
        let s5 = st.snapshot();
        assert!(!key_bit_down(&s5.keyboard.keys, 0x11));
        assert!(!key_bit_down(&s5.keyboard.keys, 0xA2));
        assert!(!key_bit_down(&s5.keyboard.keys, 0xA3));
    }

    #[test]
    fn has_remote_gamepad_tracks_atomic_pad_transitions() {
        let st = CompanionInputState::new(true);
        assert!(!st.has_remote_gamepad());

        st.apply_pad(PadInput {
            buttons: 0x1000,
            left_trigger: 0,
            right_trigger: 0,
            thumb_lx: 0,
            thumb_ly: 0,
            thumb_rx: 0,
            thumb_ry: 0,
        });
        assert!(st.has_remote_gamepad());

        // Disabling clears active pad state so re-enabling stays false until a new packet arrives.
        st.set_enabled(false);
        assert!(!st.has_remote_gamepad());
        st.set_enabled(true);
        assert!(!st.has_remote_gamepad());

        st.apply_pad(PadInput {
            buttons: 0x2000,
            left_trigger: 0,
            right_trigger: 0,
            thumb_lx: 0,
            thumb_ly: 0,
            thumb_rx: 0,
            thumb_ry: 0,
        });
        assert!(st.has_remote_gamepad());

        st.clear_all();
        assert!(!st.has_remote_gamepad());
    }
}
