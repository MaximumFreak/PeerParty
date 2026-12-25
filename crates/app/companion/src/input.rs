//! Thread-safe remote input bridge for Companion Screen devices.
//!
//! Converts incoming compact binary WebSocket input packets (standard W3C Gamepad API,
//! built-in multi-touch virtual controller, mouse absolute/Pointer-Lock deltas, and
//! keyboard key presses) into PeerParty's `VirtualPad`, `VirtualMouse`, and
//! `VirtualKeyboard` types so `SessionHost` can seamlessly merge them into the player
//! pane(s) displayed on the Companion Screen.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use peerparty_base::sync::Mutex;
use peerparty_protocol::input_shm::{
    KEY_WORDS, MOUSE_LEFT, MOUSE_MIDDLE, MOUSE_RIGHT, MOUSE_X1, MOUSE_X2, VirtualKeyboard,
    VirtualMouse, VirtualPad,
};

/// How long remote gamepad/mouse/keyboard state stays latched after the last packet if
/// the browser disconnects unexpectedly (prevents stuck sticks or held keys).
const STALE_TIMEOUT: Duration = Duration::from_secs(3);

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

/// Snapshot of remote Companion Screen inputs consumed each tick by `SessionHost`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CompanionInputSnapshot {
    /// Remote gamepad (physical Bluetooth controller on tablet/phone or virtual touch pad).
    pub pad: VirtualPad,
    /// Remote mouse (absolute pane coordinates or Pointer-Lock relative deltas).
    pub mouse: VirtualMouse,
    /// Remote keyboard state.
    pub keyboard: VirtualKeyboard,
    /// True if any remote input source has sent activity recently.
    pub any_active: bool,
}

#[derive(Default)]
struct Inner {
    pad: VirtualPad,
    pad_seen_at: Option<Instant>,
    mouse: VirtualMouse,
    mouse_seen_at: Option<Instant>,
    keyboard: VirtualKeyboard,
    kb_seen_at: Option<Instant>,
    pending_rumble: Option<RumbleCommand>,
}

/// Lock-light shared remote input state updated by the Companion WebSocket thread
/// and sampled by `SessionHost`.
pub struct CompanionInputState {
    enabled: AtomicBool,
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
            pad_packet: AtomicU32::new(1),
            inner: Mutex::new(Inner::default()),
        }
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

    /// Immediately clears all held buttons, sticks, keys, and mouse buttons (called on disconnect or blur).
    pub fn clear_all(&self) {
        let mut g = self.inner.lock();
        g.pad = VirtualPad::default();
        g.pad_seen_at = None;
        g.mouse.buttons = 0;
        g.mouse.active = false;
        g.mouse_seen_at = None;
        g.keyboard = VirtualKeyboard::default();
        g.kb_seen_at = None;
    }

    /// Applies a remote gamepad packet (XInput button bitmask + triggers + signed 16-bit sticks).
    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors MSG_INPUT_PAD wire fields"
    )]
    pub fn apply_pad(
        &self,
        buttons: u32,
        left_trigger: u8,
        right_trigger: u8,
        thumb_lx: i16,
        thumb_ly: i16,
        thumb_rx: i16,
        thumb_ry: i16,
    ) {
        if !self.is_enabled() {
            return;
        }
        let pkt = self
            .pad_packet
            .fetch_add(1, Ordering::AcqRel)
            .wrapping_add(1);
        let mut g = self.inner.lock();
        g.pad = VirtualPad {
            connected: true,
            buttons,
            left_trigger,
            right_trigger,
            thumb_lx,
            thumb_ly,
            thumb_rx,
            thumb_ry,
            packet_number: pkt,
            xinput_slot: None,
            non_xinput_slot: None,
            hid_key: 0,
            wgi_id: 0,
        };
        g.pad_seen_at = Some(Instant::now());
    }

    /// Applies a remote mouse packet (either absolute pane pixel coords or relative deltas + buttons + wheel).
    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors MSG_INPUT_MOUSE wire fields"
    )]
    pub fn apply_mouse(
        &self,
        is_relative: bool,
        x: i32,
        y: i32,
        dx: i16,
        dy: i16,
        wheel: i16,
        buttons_mask: u8,
    ) {
        if !self.is_enabled() {
            return;
        }
        let mut buttons = 0u32;
        if (buttons_mask & 0x01) != 0 {
            buttons |= MOUSE_LEFT;
        }
        if (buttons_mask & 0x02) != 0 {
            buttons |= MOUSE_RIGHT;
        }
        if (buttons_mask & 0x04) != 0 {
            buttons |= MOUSE_MIDDLE;
        }
        if (buttons_mask & 0x08) != 0 {
            buttons |= MOUSE_X1;
        }
        if (buttons_mask & 0x10) != 0 {
            buttons |= MOUSE_X2;
        }
        let mut g = self.inner.lock();
        g.mouse.active = true;
        if !is_relative {
            g.mouse.cursor_x = x;
            g.mouse.cursor_y = y;
        }
        g.mouse.delta_x = g.mouse.delta_x.wrapping_add(i32::from(dx));
        g.mouse.delta_y = g.mouse.delta_y.wrapping_add(i32::from(dy));
        g.mouse.wheel_delta = g.mouse.wheel_delta.wrapping_add(i32::from(wheel));
        g.mouse.buttons = buttons;
        g.mouse_seen_at = Some(Instant::now());
    }

    /// Applies a remote keyboard key-down or key-up event using a Win32 VK code (`0..=255`).
    pub fn apply_key(&self, down: bool, vk: u16) {
        if !self.is_enabled() {
            return;
        }
        let vk = usize::from(vk);
        let word = vk / 32;
        let bit = 1u32 << (vk % 32);
        if word >= KEY_WORDS {
            return;
        }
        let mut g = self.inner.lock();
        g.keyboard.active = true;
        if down {
            g.keyboard.keys[word] |= bit;
        } else {
            g.keyboard.keys[word] &= !bit;
        }
        g.kb_seen_at = Some(Instant::now());
    }

    /// Queues a controller rumble command to send to the connected companion client.
    pub fn push_rumble(&self, cmd: RumbleCommand) {
        self.inner.lock().pending_rumble = Some(cmd);
    }

    /// Takes any pending rumble command to transmit over the WebSocket.
    pub fn take_rumble(&self) -> Option<RumbleCommand> {
        self.inner.lock().pending_rumble.take()
    }

    /// Returns whether a remote gamepad is actively connected.
    pub fn has_remote_gamepad(&self) -> bool {
        if !self.is_enabled() {
            return false;
        }
        let g = self.inner.lock();
        g.pad.connected && g.pad_seen_at.is_some_and(|t| t.elapsed() < STALE_TIMEOUT)
    }

    /// Samples the current remote input state for merging into a player's `InputSnapshot`.
    pub fn snapshot(&self) -> CompanionInputSnapshot {
        if !self.is_enabled() {
            return CompanionInputSnapshot::default();
        }
        let now = Instant::now();
        let mut g = self.inner.lock();
        let pad_live = g
            .pad_seen_at
            .is_some_and(|t| now.saturating_duration_since(t) < STALE_TIMEOUT);
        if !pad_live && g.pad.connected {
            g.pad = VirtualPad::default();
        }
        let mouse_live = g
            .mouse_seen_at
            .is_some_and(|t| now.saturating_duration_since(t) < STALE_TIMEOUT);
        if !mouse_live && g.mouse.active {
            g.mouse.buttons = 0;
            g.mouse.active = false;
        }
        let kb_live = g
            .kb_seen_at
            .is_some_and(|t| now.saturating_duration_since(t) < STALE_TIMEOUT);
        if !kb_live && g.keyboard.active {
            g.keyboard = VirtualKeyboard::default();
        }
        CompanionInputSnapshot {
            pad: g.pad,
            mouse: g.mouse,
            keyboard: g.keyboard,
            any_active: pad_live || mouse_live || kb_live,
        }
    }
}

/// Merges `remote` Companion Screen inputs into an instance's `InputSnapshot` without
/// overriding an active local host controller or keyboard/mouse (logical OR + axis merge).
pub fn merge_into_snapshot(
    dst: &mut peerparty_protocol::input_shm::InputSnapshot,
    remote: &CompanionInputSnapshot,
) {
    if !remote.any_active {
        return;
    }
    if remote.pad.connected {
        if !dst.pad.connected {
            dst.pad = remote.pad;
        } else {
            dst.pad.buttons |= remote.pad.buttons;
            dst.pad.left_trigger = dst.pad.left_trigger.max(remote.pad.left_trigger);
            dst.pad.right_trigger = dst.pad.right_trigger.max(remote.pad.right_trigger);
            if remote.pad.thumb_lx.unsigned_abs() > dst.pad.thumb_lx.unsigned_abs() {
                dst.pad.thumb_lx = remote.pad.thumb_lx;
            }
            if remote.pad.thumb_ly.unsigned_abs() > dst.pad.thumb_ly.unsigned_abs() {
                dst.pad.thumb_ly = remote.pad.thumb_ly;
            }
            if remote.pad.thumb_rx.unsigned_abs() > dst.pad.thumb_rx.unsigned_abs() {
                dst.pad.thumb_rx = remote.pad.thumb_rx;
            }
            if remote.pad.thumb_ry.unsigned_abs() > dst.pad.thumb_ry.unsigned_abs() {
                dst.pad.thumb_ry = remote.pad.thumb_ry;
            }
            dst.pad.packet_number = dst.pad.packet_number.wrapping_add(remote.pad.packet_number);
        }
        dst.pads[0] = dst.pad;
    }
    if remote.keyboard.active {
        dst.keyboard.active = true;
        for (d, s) in dst.keyboard.keys.iter_mut().zip(&remote.keyboard.keys) {
            *d |= *s;
        }
    }
    if remote.mouse.active {
        dst.mouse.active = true;
        dst.mouse.buttons |= remote.mouse.buttons;
        dst.mouse.delta_x = dst.mouse.delta_x.wrapping_add(remote.mouse.delta_x);
        dst.mouse.delta_y = dst.mouse.delta_y.wrapping_add(remote.mouse.delta_y);
        dst.mouse.wheel_delta = dst.mouse.wheel_delta.wrapping_add(remote.mouse.wheel_delta);
        if remote.mouse.cursor_x != 0 || remote.mouse.cursor_y != 0 {
            dst.mouse.cursor_x = remote.mouse.cursor_x;
            dst.mouse.cursor_y = remote.mouse.cursor_y;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use peerparty_protocol::input_shm::InputSnapshot;

    #[test]
    fn pad_mouse_key_merge_and_clear() {
        let state = CompanionInputState::new(true);
        state.apply_pad(0x1000, 200, 0, 16000, -12000, 0, 0);
        state.apply_mouse(false, 640, 360, 12, -8, 120, 0x01);
        state.apply_key(true, 0x57); // 'W'

        let snap = state.snapshot();
        assert!(snap.any_active);
        assert!(snap.pad.connected);
        assert_eq!(snap.pad.buttons, 0x1000);
        assert_eq!(snap.mouse.cursor_x, 640);
        assert_eq!(snap.mouse.buttons, MOUSE_LEFT);
        assert_ne!(snap.keyboard.keys[0x57 / 32] & (1 << (0x57 % 32)), 0);

        let mut dst = InputSnapshot::default();
        merge_into_snapshot(&mut dst, &snap);
        assert!(dst.pad.connected);
        assert_eq!(dst.pad.thumb_lx, 16000);
        assert!(dst.keyboard.active);
        assert!(dst.mouse.active);

        state.set_enabled(false);
        let cleared = state.snapshot();
        assert!(!cleared.any_active);
        assert!(!cleared.pad.connected);
    }
}
