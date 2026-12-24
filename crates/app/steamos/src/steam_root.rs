//! Steam root and user profile directory discovery on Linux/SteamOS.

use std::fs;
use std::path::{Path, PathBuf};

/// Discovers candidate Steam roots containing a `userdata` folder, deduplicated by
/// canonical path.
pub fn steam_roots_from(home: &Path, xdg_data_home: Option<&Path>) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(xdg) = xdg_data_home {
        candidates.push(xdg.join("Steam"));
    }
    candidates.push(home.join(".local/share/Steam"));
    candidates.push(home.join(".steam/steam"));
    candidates.push(home.join(".steam/root"));
    candidates.push(home.join(".var/app/com.valvesoftware.Steam/.local/share/Steam"));
    let mut out = Vec::new();
    for dir in candidates {
        if !dir.join("userdata").is_dir() {
            continue;
        }
        let real = fs::canonicalize(&dir).unwrap_or(dir);
        if !out.contains(&real) {
            out.push(real);
        }
    }
    out
}

/// Finds the active Steam root on Linux/SteamOS.
pub fn find_steam_root() -> Option<PathBuf> {
    #[cfg(unix)]
    {
        let home = peerparty_rt::os::linux::home()?;
        let xdg = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute());
        steam_roots_from(&home, xdg.as_deref()).into_iter().next()
    }
    #[cfg(not(unix))]
    {
        None
    }
}

/// Lists numeric Steam user profile directories under `<steam_root>/userdata` (skipping `0`).
pub fn steam_user_dirs(steam_root: &Path) -> Vec<PathBuf> {
    let userdata = steam_root.join("userdata");
    let mut dirs: Vec<PathBuf> = fs::read_dir(userdata)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_dir()
                && p.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
                    !n.is_empty() && n != "0" && n.bytes().all(|b| b.is_ascii_digit())
                })
        })
        .collect();
    dirs.sort();
    dirs
}
