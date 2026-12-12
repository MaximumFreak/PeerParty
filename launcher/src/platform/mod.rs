//! Everything the launcher window and the overlay's drawing ask of the operating
//! system, behind one set of functions with the same names on every system:
//! `windows.rs` and `linux.rs` (which other Unix systems use too). Starting and hosting
//! games is `backend`'s; these use it where the two meet (process lookups, the game
//! libraries, Close all).

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;

#[cfg(unix)]
mod linux;
#[cfg(unix)]
pub use linux::*;

#[cfg(unix)]
use peerparty_launcher_sys::pe_icon;

pub use peerparty_launcher_rt::os::data_dir;
pub use peerparty_launcher_sys::Rgba;
