//! Shared low-level OS primitives (paths, locale tags, timestamps, process lookup,
//! Win32 UTF-16/SDDL/COM helpers, and XDG/Unix runtime dirs) used across launcher crates.

use std::path::PathBuf;
use std::sync::OnceLock;

pub mod linux;
#[cfg(windows)]
pub mod windows;

/// The folder this process moved PeerParty's files to: its writes until it quits go
/// there, never to a new copy of the folder they left (which, beside the exe, would
/// make the next start portable again).
static MOVED_TO: OnceLock<PathBuf> = OnceLock::new();

/// Returns the destination folder if this process migrated PeerParty's files via
/// `portable::switch`.
pub fn moved_to() -> Option<PathBuf> {
    MOVED_TO.get().cloned()
}

/// Records the destination folder after `portable::switch` moves PeerParty's files.
pub(crate) fn set_moved_to(path: PathBuf) {
    let _ = MOVED_TO.set(path);
}

/// PeerParty's own folder: the one `PEERPARTY_DATA_DIR` names when it's an absolute path
/// (`peerparty-data` beside the exe, which portable.rs puts there, or a test run's own),
/// else the usual one (`usual_data_dir`). Once this process has moved the files
/// (`portable::switch`), where they went.
pub fn data_dir() -> PathBuf {
    moved_to()
        .or_else(|| {
            std::env::var_os(peerparty_protocol::env::DATA_DIR)
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
        })
        .unwrap_or_else(usual_data_dir)
}

/// Current Unix timestamp in seconds, or `0` if the system clock precedes the epoch.
pub fn now_unix_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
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
