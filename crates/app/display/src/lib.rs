//! Display, windowing, and Linux presentation backends modularized from `app`:
//! X11/Gamescope compositor and focus management, native Wayland surface & curtain
//! windows, Linux Vulkan presentation, Win32 layered overlay window, desktop geometry,
//! and Unix overlay input/window shims.

#![deny(
    missing_docs,
    clippy::undocumented_unsafe_blocks,
    clippy::missing_safety_doc
)]

pub mod desktop;
pub mod lifecycle;
#[cfg(unix)]
pub mod linux_present;
#[cfg(unix)]
pub mod unix;
pub mod wayland;
pub mod wayland_curtain;
#[cfg(windows)]
pub mod win_dwm;
#[cfg(windows)]
pub mod window;
#[cfg(unix)]
pub mod x11;
