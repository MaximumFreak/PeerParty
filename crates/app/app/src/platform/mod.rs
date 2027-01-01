//! Everything the launcher window and the overlay's drawing ask of the operating
//! system, behind one set of functions with the same names on every system:
//! `windows.rs` and `linux.rs` (which other Unix systems use too). Starting and hosting
//! games is `backend`'s; these use it where the two meet (process lookups, the game
//! libraries, Close all).

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::{
    background, close_game, copies_running, exe_icon, first_instance, in_front, local_time,
    logs_dir, open_url, physical_on_screen, quiet, reveal, user_name,
};

#[cfg(unix)]
mod linux;
#[cfg(unix)]
pub use linux::{
    background, close_game, copies_running, ensure_desktop_entry, exe_icon, first_instance,
    in_front, local_time, logs_dir, on_screen, open_url, quiet, reveal, user_name,
};

#[cfg(unix)]
use peerparty_sys::pe_icon;

pub use peerparty_rt::os::data_dir;
pub use peerparty_sys::Rgba;
