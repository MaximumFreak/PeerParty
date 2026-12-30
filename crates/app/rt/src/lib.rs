//! Shared PeerParty runtime, configuration, localization, OS primitives, display
//! discovery, and logging modularized from `app` so heavy subsystems (`input`,
//! `gfx`, `backend`) can compile as separate workspace crates without circular
//! dependencies.

#![deny(clippy::undocumented_unsafe_blocks)]
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::panic, clippy::unreachable)
)]

pub mod crash_report;
pub mod display;
mod display_types;
mod exit_status;
pub mod game_state;
pub mod i18n;
pub use peerparty_protocol::icon_art;
mod launch_inputs;
pub mod launch_types;
pub mod linux_display;
pub mod logging;
#[cfg(unix)]
pub mod mmap;
pub mod os;
pub mod pin;
pub mod portable;
pub mod shell_state;
pub mod steamos;
pub mod store;

pub use pin::DevicePin;
pub use store::UpdateChannel;
