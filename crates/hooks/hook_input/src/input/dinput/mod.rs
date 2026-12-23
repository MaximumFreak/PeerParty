//! DirectInput 8, in a split-screen copy and while the overlay has the controllers.
//!
//! Hooked without calling into DirectInput from a load notification or the hook's start
//! (the loader lock is held then): `DirectInput8Create` is hooked by its export, the
//! object it hands the game gives `IDirectInput8`'s methods (`CreateDevice`,
//! `EnumDevices`), and the first device made gives the device's (the A and W interfaces
//! each have their own). When DirectInput was in use before the hooks went in (the
//! overlay opening later), an object and a keyboard of the hook's own find them
//! (`hook_existing`), off the loader lock.
//!
//! In a split-screen copy (`Policy::Virtual`):
//! - another player's HID controller isn't listed (`EnumDevices`) and can't be made
//!   (`CreateDevice`, `DIERR_DEVICENOTREG`), as it can't be opened (device.rs);
//! - the copy's own HID controller reads as it is: state, buffered events, force feedback;
//! - one joystick (`bound`) carries the virtual pad when the copy's controller isn't a
//!   HID one the game reads itself (an XInput pad, whose HID side DirectInput lists too),
//!   the others read at rest and their buffers stay empty; force feedback reaches the
//!   copy's own controller alone;
//! - the keyboard and mouse read as the copy has them, buffered events too, and a key or
//!   button let go still reaches a copy that lost them while it was down;
//! - foreground access becomes background access, and a joystick that isn't the copy's
//!   own isn't taken exclusively (another copy may want it).
//!
//! A device's data format (`SetDataFormat`) says where each axis, hat and button is in
//! what it reads, so a custom format (SDL's has every axis and 128 buttons) reads right;
//! a device whose format was set before the hooks is taken as the standard joystick
//! format of its size.

mod abi;
mod binding;
mod device_hooks;
mod format;
mod hooks;
mod pack;
mod state;
#[cfg(test)]
mod tests;

pub(super) use hooks::module_loaded;
pub(super) use state::{COUNTERS, devices_changed, hidden};
