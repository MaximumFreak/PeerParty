//! Flat free-function facade over the active `Host` capability implementation.

pub mod https;
mod hub_group;
pub mod net;
mod process;
pub mod saves;
pub mod sdk;
mod window_input;

pub use hub_group::{hub, invite, ipc, modes, overlay};
pub use process::{child, overlapped, screen_prefs, swap, watch};
pub use window_input::{input, window};
