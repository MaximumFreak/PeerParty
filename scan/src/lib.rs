//! Game library discovery, shortcut/LNK parsing, main executable detection,
//! Steam AppID lookup, compatibility inspection, and per-slot save isolation
//! modularized from `app`.

#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

pub mod compat;
pub mod heroic;
#[cfg_attr(not(unix), expect(dead_code, reason = "used only on Unix targets"))]
pub mod linux_scan;
pub mod lnk;
pub mod mainexe;
pub mod saves;
pub mod scan;
pub mod steamid;
#[cfg(windows)]
pub mod win_reg;
#[cfg(windows)]
pub mod win_scan;
pub mod xml_config;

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
