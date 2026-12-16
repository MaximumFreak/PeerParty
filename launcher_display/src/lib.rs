//! Display, windowing, and Linux presentation backends extracted from `launcher`:
//! X11/Gamescope compositor and focus management, native Wayland surface & curtain
//! windows, Linux Vulkan presentation, Win32 layered overlay window, desktop geometry,
//! and Unix overlay input/window shims.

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
