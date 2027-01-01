//! Display, windowing, and Linux presentation backends modularized from `app`:
//! X11/Gamescope compositor and focus management, native Wayland surface & curtain
//! windows, Linux Vulkan presentation, Win32 layered overlay window, desktop geometry,
//! and Unix overlay input/window shims.

#![deny(clippy::undocumented_unsafe_blocks)]
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::panic, clippy::unreachable)
)]

pub mod desktop;
pub mod lifecycle;
#[cfg(unix)]
pub mod linux_present;
pub mod rect;
#[cfg(unix)]
pub mod unix;
pub mod wayland;
pub mod wayland_curtain;
#[cfg(unix)]
pub mod wayland_outputs;
#[cfg(windows)]
pub mod win_dwm;
#[cfg(windows)]
pub mod window;
#[cfg(unix)]
pub mod x11;
