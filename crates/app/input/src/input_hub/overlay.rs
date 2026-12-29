//! Atomic remote input overlay (e.g. Companion Screen gamepad/keyboard/mouse) merged
//! inside `InputHub` before each SHM snapshot publish so fast-path mouse/pad ticks never
//! wipe or oscillate remote state.

use peerparty_protocol::input_shm::{
    INPUT_FLAG_CLAIM_PRESS, INPUT_FLAG_PAD_HELD, InputMode, InputSnapshot, KEY_WORDS,
    VirtualKeyboard, VirtualMouse, VirtualPad, VirtualWheel,
};

/// Resolves pane `idx`'s compositor HWND from `pane_hwnds`, falling back to `fallback`
/// when `pane_hwnds` is empty, shorter than `idx + 1`, or holds `0`.
pub(super) fn pane_hwnd_for(pane_hwnds: &[u64], idx: usize, fallback: u64) -> u64 {
    pane_hwnds
        .get(idx)
        .copied()
        .filter(|&h| h != 0)
        .unwrap_or(fallback)
}

/// Holds all controller ports at rest after an overlay close or seat swap while keeping
/// `connected`, `xinput_slot`, `hid_key`, and `wgi_id` intact for seat tracking.
pub(super) fn apply_pad_held(snapshot: &mut InputSnapshot) {
    if snapshot.mode != InputMode::Virtual {
        return;
    }
    snapshot.flags |= INPUT_FLAG_PAD_HELD;
    snapshot.flags &= !INPUT_FLAG_CLAIM_PRESS;
    snapshot.pad_claim_mask = 0;
    let zero = |p: &mut VirtualPad| {
        p.buttons = 0;
        p.left_trigger = 0;
        p.right_trigger = 0;
        p.thumb_lx = 0;
        p.thumb_ly = 0;
        p.thumb_rx = 0;
        p.thumb_ry = 0;
    };
    zero(&mut snapshot.pad);
    for p in &mut snapshot.pads {
        zero(p);
    }
    snapshot.wheel = VirtualWheel::default();
}

/// Remote input overlay merged atomically into one split-screen instance's `InputSnapshot`
/// inside `InputHub` before each SHM publish.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RemoteInputOverlay {
    /// Target copy index (`0..instances.len()`).
    pub instance: usize,
    /// Remote gamepad state (merged when `connected == true`).
    pub pad: VirtualPad,
    /// Remote mouse state (merged when `active == true`).
    pub mouse: VirtualMouse,
    /// Remote keyboard state (merged when `active == true`).
    pub keyboard: VirtualKeyboard,
}

/// Merges the remote gamepad slice into `dst` (only when `dst.mode == InputMode::Virtual`).
pub(super) fn merge_overlay_pad(dst: &mut InputSnapshot, ov: &RemoteInputOverlay) {
    if dst.mode != InputMode::Virtual || !ov.pad.connected {
        return;
    }
    if !dst.pad.connected {
        dst.pad = ov.pad;
        dst.pads[0] = ov.pad;
        if dst.pad_count == 0 {
            dst.pad_count = 1;
        }
    } else {
        merge_pad(&mut dst.pad, &ov.pad);
        merge_pad(&mut dst.pads[0], &ov.pad);
    }
}

/// Merges the remote keyboard and mouse slices into `dst` (only when `dst.mode == InputMode::Virtual`).
pub(super) fn merge_overlay_kbm(dst: &mut InputSnapshot, ov: &RemoteInputOverlay) {
    if dst.mode != InputMode::Virtual {
        return;
    }
    if ov.keyboard.active {
        dst.keyboard.active = true;
        for (dst_w, &ov_w) in dst
            .keyboard
            .keys
            .iter_mut()
            .zip(ov.keyboard.keys.iter())
            .take(KEY_WORDS)
        {
            *dst_w |= ov_w;
        }
    }
    if ov.mouse.active {
        if !dst.mouse.active {
            dst.mouse = ov.mouse;
            dst.mouse.virtual_cursor = true;
        } else {
            dst.mouse.virtual_cursor = true;
            dst.mouse.cursor_x = ov.mouse.cursor_x;
            dst.mouse.cursor_y = ov.mouse.cursor_y;
            dst.mouse.delta_x = dst.mouse.delta_x.wrapping_add(ov.mouse.delta_x);
            dst.mouse.delta_y = dst.mouse.delta_y.wrapping_add(ov.mouse.delta_y);
            dst.mouse.wheel_delta = dst.mouse.wheel_delta.wrapping_add(ov.mouse.wheel_delta);
            dst.mouse.buttons |= ov.mouse.buttons;
        }
    }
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
    use peerparty_protocol::input_shm::MOUSE_LEFT;

    #[test]
    fn overlay_merges_only_in_virtual_mode_and_preserves_cumulative_deltas() {
        let ov = RemoteInputOverlay {
            instance: 1,
            pad: VirtualPad {
                connected: true,
                buttons: 0x1000,
                packet_number: 5,
                ..Default::default()
            },
            mouse: VirtualMouse {
                active: true,
                cursor_x: 320,
                cursor_y: 240,
                delta_x: 42,
                delta_y: -17,
                buttons: MOUSE_LEFT,
                ..Default::default()
            },
            keyboard: VirtualKeyboard {
                active: true,
                keys: [0, 0, 1 << (0x57 % 32), 0, 0, 0, 0, 0],
                ..Default::default()
            },
        };

        let mut blocked = InputSnapshot {
            mode: InputMode::BlockAll,
            ..Default::default()
        };
        merge_overlay_pad(&mut blocked, &ov);
        merge_overlay_kbm(&mut blocked, &ov);
        assert!(!blocked.pad.connected);
        assert!(!blocked.mouse.active);
        assert!(!blocked.keyboard.active);

        let mut virt = InputSnapshot {
            mode: InputMode::Virtual,
            ..Default::default()
        };
        merge_overlay_pad(&mut virt, &ov);
        merge_overlay_kbm(&mut virt, &ov);
        assert!(virt.pad.connected);
        assert_eq!(virt.pad_count, 1);
        assert_eq!(virt.pad.buttons, 0x1000);
        assert_eq!(virt.mouse.delta_x, 42);
        assert_eq!(virt.mouse.buttons, MOUSE_LEFT);
        assert!(virt.keyboard.active);
    }
}
