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
mod rumble;
mod state;
#[cfg(test)]
mod tests;

use super::release;
use state::STATE;

#[cfg(test)]
pub(super) use hooks::reads_hooked;
pub use hooks::{install, module_loaded};
pub(super) use state::take_reached;

pub fn hidden() {
    let held: Vec<(u32, usize, usize)> =
        crate::input::lock_state(&STATE.held, "input.gameinput.held").drain_and_bump();
    for (_, _, r) in held {
        // SAFETY: `r` is a live held `IGameInputReading` COM pointer owned by `STATE.held`.
        unsafe { release(r) };
    }
}

/// Controllers changed: the copy's own device is learnt again.
pub(super) fn devices_changed() {
    {
        let mut own = crate::input::lock_state(&STATE.own, "input.gameinput.own");
        own.clear();
        STATE.own_primary.clear();
    }
    STATE.pnp_keys.lock().clear();
    if !STATE.device_relays.lock().is_empty() && !STATE.seen_devices.lock().is_empty() {
        callbacks::wake_probe();
    }
}
