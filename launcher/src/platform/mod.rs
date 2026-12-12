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

#[cfg(any(unix, test))]
mod pe_icon;

use std::path::PathBuf;

pub use peerparty_launcher_rt::os::data_dir;

/// One face in a font file (a `.ttc` holds several).
#[derive(Clone, Debug)]
pub struct FontFile {
    pub path: PathBuf,
    pub index: u32,
}

/// The interface fonts the system has (any may be missing: the regular face, or a
/// fallback font, fills in).
#[derive(Clone, Debug, Default)]
pub struct UiFonts {
    pub regular: Option<FontFile>,
    pub semibold: Option<FontFile>,
    /// For room codes and paths.
    pub mono: Option<FontFile>,
    /// An icon font with the code points `ui::icons` names.
    pub icons: Option<FontFile>,
}

/// An image's pixels, RGBA, row by row.
pub struct Rgba {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u8>,
}
