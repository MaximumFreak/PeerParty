//! Game library discovery, shortcut/LNK parsing, main executable detection,
//! Steam AppID lookup, compatibility inspection, and per-slot save isolation
//! modularized from `app`.

#![forbid(unsafe_code)]
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::panic, clippy::unreachable)
)]

pub mod compat;
pub mod heroic;
pub mod linux_scan;
pub mod lnk;
pub mod mainexe;
pub mod saves;
pub mod scan;
pub mod steamid;
#[cfg(windows)]
pub mod win_scan;
pub mod xml_config;

/// Maximum size for bounded metadata/config/manifest reads in `scan` (4 MiB).
pub(crate) const MAX_SCAN_FILE_BYTES: u64 = 4 * 1024 * 1024;
/// Maximum size for `steam_appid.txt` reads (4 KiB).
pub(crate) const MAX_APPID_FILE_BYTES: u64 = 4 * 1024;

/// Reads a file's raw bytes, rejecting files larger than `max_bytes` both before
/// allocating (via `metadata().len()`) and while reading (via `Read::take`).
pub(crate) fn read_bytes_bounded(
    path: &std::path::Path,
    max_bytes: u64,
) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let file = std::fs::File::open(path)?;
    let len = file.metadata()?.len();
    if len > max_bytes {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "file exceeds maximum allowed size",
        ));
    }
    let mut bytes = Vec::with_capacity(usize::try_from(len).unwrap_or(0));
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max_bytes {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "file exceeds maximum allowed size",
        ));
    }
    Ok(bytes)
}

/// Reads a UTF-8 file, rejecting files larger than `max_bytes`.
pub(crate) fn read_to_string_bounded(
    path: &std::path::Path,
    max_bytes: u64,
) -> std::io::Result<String> {
    let bytes = read_bytes_bounded(path, max_bytes)?;
    String::from_utf8(bytes).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

/// Scans installed games from the current platform's game stores.
pub fn scan_installed_games(add: &dyn Fn(scan::Game)) {
    #[cfg(windows)]
    win_scan::scan_installed_games(add);
    #[cfg(unix)]
    linux_scan::scan_installed_games(add);
}

/// Steam's installation directory on the current platform, if found.
pub fn steam_dir() -> Option<std::path::PathBuf> {
    #[cfg(windows)]
    {
        win_scan::steam_dir()
    }
    #[cfg(unix)]
    {
        linux_scan::steam_dir()
    }
}
