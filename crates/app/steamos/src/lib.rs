//! SteamOS / Linux Gaming Mode self-installation:
//!
//! - Detects SteamOS (`/etc/os-release` `ID=steamos` or Steam Deck hardware/env).
//! - Reads and writes Steam's binary `userdata/*/config/shortcuts.vdf` without forcing
//!   Proton, preserving every existing Non-Steam shortcut and backing up the file first.
//! - Installs PeerParty cleanly under `~/.local/share/peerparty` (no root/sudo),
//!   symlinks `~/.local/bin/peerparty`, writes `~/.local/share/applications/peerparty.desktop`,
//!   and generates PeerParty icon (`icon_art`) and Steam grid poster artwork (`steamos_art`) in code.
//!
//! All parsers, VDF round-tripping, SteamOS detection, and temp-directory installation
//! logic compile and run unit tests on both Windows and Linux.
#![forbid(unsafe_code)]
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::panic, clippy::unreachable)
)]

pub mod art;
mod artwork;
mod error;
pub mod handoff;
mod install;
mod prompt;
mod steam_root;
#[cfg(test)]
mod tests;
mod vdf;

pub use error::SteamosError;
pub(crate) use install::unique_tmp_path;
pub use install::{
    InstallPaths, InstallReport, install_self, install_to, is_older_semver,
    is_running_from_install_dir, should_sync_installed_copy, source_exe_for_install,
    sync_installed_binaries, sync_installed_self_if_needed,
};
pub use peerparty_rt::steamos::{is_steamos, open_steam_keyboard, should_open_steam_keyboard};
#[cfg(test)]
use peerparty_rt::steamos::{is_steamos_env, is_steamos_os_release};
pub use prompt::{
    PromptDecision, VERSION_FILE, current_build_id, is_prompt_dismissed, prompt_decision,
    set_current_build_id,
};
pub use steam_root::{find_steam_root, steam_roots_from, steam_user_dirs};
#[cfg(unix)]
pub use vdf::ensure_peerparty_gamepad_shortcut;
#[cfg(test)]
use vdf::{MAX_VDF_DEPTH, crc32_ieee};
pub use vdf::{
    VdfEntry, VdfError, VdfValue, find_peerparty_shortcut_in_vdf, is_peerparty_shortcut,
    is_registered, is_registered_in_steam_root, is_registered_in_vdf, parse_vdf_map,
    set_peerparty_allow_desktop_config, steam_shortcut_appid, steam_shortcut_rungameid,
    upsert_shortcuts_vdf, write_vdf_map,
};

#[cfg(test)]
use std::fs;
#[cfg(test)]
use std::path::{Path, PathBuf};
