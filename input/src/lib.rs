//! Controller polling, HID/WGI/evdev/Steam Deck hidraw drivers, Windows low-level
//! keyboard/mouse hooks, and multi-instance Raw Input / SHM routing modularized from `app`.

#[cfg(windows)]
pub mod input;
pub mod input_hub;
#[cfg_attr(not(unix), allow(dead_code, reason = "used only on Unix targets"))]
pub mod linux_pads;
pub mod pad;
pub mod stage;
pub mod steamdeck_hid;
#[cfg(windows)]
pub mod wake;
pub mod wgi_pads;

#[cfg(windows)]
pub use wake::WakeHandle;
