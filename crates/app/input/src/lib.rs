//! Controller polling, HID/WGI/evdev/Steam Deck hidraw drivers, Windows low-level
//! keyboard/mouse hooks, and multi-instance Raw Input / SHM routing modularized from `app`.

#![deny(
    missing_docs,
    clippy::undocumented_unsafe_blocks,
    clippy::missing_safety_doc
)]

#[cfg(windows)]
pub mod input;
pub mod input_hub;
#[cfg_attr(not(unix), expect(dead_code, reason = "used only on Unix targets"))]
pub mod linux_pads;
pub mod pad;
pub mod stage;
pub mod steamdeck_hid;
#[cfg(windows)]
pub mod wake;
pub mod wgi_pads;

#[cfg(windows)]
pub use wake::WakeHandle;
