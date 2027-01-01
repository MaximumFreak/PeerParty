//! Everything the launcher window and the overlay's drawing ask of the operating
//! system: `windows.rs` on Windows and `linux.rs` on Unix (Linux and other Unix
//! systems). Starting and hosting games lives in `backend`; these meet it for process
//! lookups, game libraries, and Close all.
//!
//! ## Shared cross-platform API
//! `background`, `close_game`, `copies_running`, `data_dir`, `exe_icon`,
//! `first_instance`, `in_front`, `local_time`, `logs_dir`, `open_url`, `quiet`,
//! `reveal`, `Rgba`, and `user_name`.
//!
//! ## Platform-specific exports
//! - Windows (`#[cfg(windows)]`): `physical_on_screen`
//! - Unix (`#[cfg(unix)]`): `ensure_desktop_entry`, `on_screen`

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::physical_on_screen;
#[cfg(windows)]
pub use windows::{
    background, close_game, copies_running, exe_icon, first_instance, in_front, local_time,
    logs_dir, open_url, quiet, reveal, user_name,
};

#[cfg(unix)]
mod linux;
#[cfg(unix)]
pub use linux::{
    background, close_game, copies_running, exe_icon, first_instance, in_front, local_time,
    logs_dir, open_url, quiet, reveal, user_name,
};
#[cfg(unix)]
pub use linux::{ensure_desktop_entry, on_screen};

#[cfg(unix)]
use peerparty_sys::pe_icon;

pub use peerparty_rt::os::data_dir;
pub use peerparty_sys::Rgba;
