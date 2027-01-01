//! Steam root and user profile directory discovery on Linux/SteamOS.

use std::fs;
use std::path::{Path, PathBuf};

/// Discovers candidate Steam roots containing a `userdata` folder, deduplicated by
/// canonical path.
pub fn steam_roots_from(home: &Path, xdg_data_home: Option<&Path>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut push_if_valid = |dir: PathBuf| {
        if !dir.join("userdata").is_dir() {
            return;
        }
        let real = fs::canonicalize(&dir).unwrap_or(dir);
        if !out.contains(&real) {
            out.push(real);
        }
    };
    if let Some(xdg) = xdg_data_home {
        push_if_valid(xdg.join("Steam"));
    }
    push_if_valid(home.join(".local/share/Steam"));
    push_if_valid(home.join(".steam/steam"));
    push_if_valid(home.join(".steam/root"));
    push_if_valid(home.join(".var/app/com.valvesoftware.Steam/.local/share/Steam"));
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
        .filter_map(|e| {
            let fname = e.file_name();
            let n = fname.to_str()?;
            if n.is_empty() || n == "0" || !n.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let p = e.path();
            p.is_dir().then_some(p)
        })
        .collect();
    dirs.sort();
    dirs
}
