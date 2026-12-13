//! Windows.Gaming.Input: the controller classes' `GetCurrentReading` (Gamepad,
//! RawGameController, UINavigationController, ArcadeStick, FlightStick, RacingWheel) and
//! `Gamepad.Vibration`, driven by `input::policy()`. Their interfaces' method order and
//! the readings' layouts are Windows' own metadata's (Windows.Gaming.winmd).
//!
//! - `Policy::PassThrough`: passes through and learns raw controller axis rest positions.
//! - `Policy::BlockAll`: every reading at rest (timestamp kept): no buttons, hats
//!   centred, axes at their learnt rest.
//! - `Policy::Virtual(snap)`: Windows lists every controller on the PC, but a copy has
//!   one. One gamepad carries the copy's controller (`VirtualPad` into its reading) and
//!   the others read at rest; the copy's own physical pad is learnt as the one whose
//!   buttons go down with the copy's controller's, and until then the first one read
//!   stands in. The same goes for UINavigationController (menus) and RawGameController
//!   (its own reads as it is). Arcade sticks, flight sticks and wheels are no copy's
//!   (split screen seats gamepads) and read at rest. Vibration reaches the copy's own
//!   controller alone: its gamepad once learnt, else its XInput slot.

mod abi;
mod gamepad;
mod hooks;
mod raw_controller;
mod state;
#[cfg(test)]
mod tests;

pub(super) use gamepad::wgi_buttons;
pub use hooks::install;
pub(super) use hooks::{hook_factory, status};
pub use state::hidden;
pub(super) use state::{devices_changed, take_reads};

#[cfg(test)]
pub use hooks::hooked;
