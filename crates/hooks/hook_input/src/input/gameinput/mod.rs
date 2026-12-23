//! GameInput (the GDK's input API, so most Microsoft Store games): driven by `input::policy()`.
//!
//! While the overlay has the controllers (`Policy::BlockAll`), `IGameInput::GetCurrentReading`
//! keeps returning the reading it gave when held, `GetNextReading` finds nothing newer,
//! and reading callbacks aren't called.
//!
//! In a split-screen copy (`Policy::Virtual`) a controller reading reaches the game only
//! when it's the copy's own controller's. GameInput doesn't say which device is which
//! player's, so the copy's own is learnt: the device whose gamepad buttons go down with
//! the copy's controller's (the session's state of it, or its XInput slot read here).
//! Until then its controller readings aren't there; after, a reading of another device
//! is skipped over (the copy's own latest one found further back, `GetPreviousReading`,
//! or the next one of its own, `GetNextReading`), callbacks for other devices aren't
//! called, and rumble reaches the copy's own device alone. The device and its readings
//! are asked through the interfaces the Windows SDK's GameInput.h describes (v0), which
//! the later versions' objects answer too; where they don't, the copy's controller
//! readings are held at rest, and the log says so.
//!
//! Nothing here calls into GameInput from a load notification: `GameInputCreate` and
//! `GameInputInitialize` are hooked by export, and the objects they return give the rest.

mod abi;
mod callbacks;
mod device;
mod hooks;
mod reading;
mod state;
#[cfg(test)]
mod tests;

use peerparty_protocol::input_shm::InputSnapshot;

use super::{Policy, policy, release};
use abi::{KEYBOARD, MOUSE};
use state::STATE;

#[cfg(test)]
pub(super) use hooks::reads_hooked;
pub use hooks::{install, module_loaded};

/// A reading of `kind` goes to the game: counted while the overlay shows. `newer_only`
/// (`current`, which a game polls every frame) counts a reading other than the last one
/// handed out for that kind: its address says, with no call into GameInput.
pub(super) fn note_reached(kind: u32, reading: usize, newer_only: bool) {
    if !crate::overlay::visible() || !matches!(policy(), Policy::BlockAll) {
        return;
    }
    for (i, asked) in [kind & KEYBOARD != 0, kind & MOUSE != 0, held_kind(kind)]
        .into_iter()
        .enumerate()
    {
        if asked {
            STATE.reached.note(i, reading, newer_only);
        }
    }
}

/// The counts of `note_reached` (keyboard, mouse, controllers) for the opening that ended;
/// the next starts from none.
pub(super) fn take_reached() -> [u32; 3] {
    STATE.reached.take()
}

/// Whether reads of `kind` are held back under `BlockAll` (anything but keyboard and
/// mouse alone; 0 is "any kind", so held).
pub(super) fn held_kind(kind: u32) -> bool {
    kind == 0 || kind & !(KEYBOARD | MOUSE) != 0
}

/// Whether `kind` should be held under the current `Policy` (a split-screen copy's
/// controller readings are filtered by device instead: `own_reading`).
pub(super) fn should_hold(kind: u32) -> bool {
    match policy() {
        Policy::PassThrough => false,
        Policy::BlockAll => held_kind(kind),
        Policy::Virtual(snap) => {
            if held_kind(kind) {
                return false;
            }
            let wants_kb = kind & KEYBOARD != 0;
            let wants_mouse = kind & MOUSE != 0;
            (wants_kb && !snap.keyboard.active) || (wants_mouse && !snap.mouse.active)
        }
    }
}

/// In a split-screen copy, the snapshot when `kind` reads controllers (their readings
/// are the copy's own device's alone).
pub(super) fn filtered(kind: u32) -> Option<InputSnapshot> {
    match policy() {
        Policy::Virtual(snap) if held_kind(kind) => {
            super::first_use(
                &super::GLOBALS.api_usage.gameinput,
                "GameInput controllers (its own device's readings only)",
            );
            Some(snap)
        }
        _ => None,
    }
}

/// In a split-screen copy with dedicated physical KBM (`device_key != 0`), the snapshot
/// when `kind` reads keyboard/mouse so only the seat's pinned physical device reaches it.
pub(super) fn filtered_kbm(kind: u32) -> Option<InputSnapshot> {
    match policy() {
        Policy::Virtual(snap) if !held_kind(kind) => {
            let filter_kb =
                kind & KEYBOARD != 0 && snap.keyboard.active && snap.keyboard.device_key != 0;
            let filter_mouse = kind & MOUSE != 0 && snap.mouse.active && snap.mouse.device_key != 0;
            (filter_kb || filter_mouse).then_some(snap)
        }
        _ => None,
    }
}

pub fn hidden() {
    let held: Vec<(u32, usize, usize)> =
        crate::input::lock_state(&STATE.held, "input.gameinput.held").drain_and_bump();
    for (_, _, r) in held {
        release(r);
    }
}

/// Controllers changed: the copy's own device is learnt again.
pub(super) fn devices_changed() {
    crate::input::lock_state(&STATE.own, "input.gameinput.own").clear();
    if !STATE.device_relays.lock().is_empty() && !STATE.seen_devices.lock().is_empty() {
        callbacks::wake_probe();
    }
}
