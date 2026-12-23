//! Shared low-level OS primitives (paths, locale tags, timestamps, process lookup,
//! Win32 UTF-16/SDDL/COM helpers, and XDG/Unix runtime dirs) used across launcher crates.

use std::path::PathBuf;

pub mod linux;
#[cfg(windows)]
pub mod windows;

/// PeerParty's own folder: the one `PEERPARTY_DATA_DIR` names when it's an absolute path
/// (`peerparty-data` beside the exe, which portable.rs puts there, or a test run's own),
/// else the usual one (`usual_data_dir`). Once this process has moved the files
/// (`portable::switch`), where they went.
pub fn data_dir() -> PathBuf {
    crate::portable::moved_to()
        .or_else(|| {
            std::env::var_os(peerparty_protocol::env::DATA_DIR)
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
        })
        .unwrap_or_else(usual_data_dir)
}

#[cfg(windows)]
pub use windows::{
    default_games_dir, languages, local_time, logs_dir, process_exe, quiet, user_name,
    usual_data_dir,
};

#[cfg(unix)]
pub use linux::{
    default_games_dir, languages, local_time, logs_dir, process_exe, quiet, user_name,
    usual_data_dir,
};
