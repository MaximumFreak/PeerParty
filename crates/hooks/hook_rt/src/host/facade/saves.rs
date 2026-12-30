//! Save-file isolation, adoption, and VFS facade.

use std::path::{Path, PathBuf};

use peerparty_core::PeerId;

use crate::host::traits::SavesHost;

/// Adopts legacy Steam saves mapped from `legacy` to `own`.
pub fn adopt_legacy_steam(own: u64, legacy: u64) {
    if let Some(h) = crate::host::host() {
        SavesHost::adopt_legacy_steam(h, own, legacy);
    }
}

/// Returns whether save adoption is enabled.
pub fn adopt_on() -> bool {
    crate::host::host().is_some_and(SavesHost::adopt_on)
}

/// Adopts Steam saves from `game` and `earlier` IDs into `own`.
pub fn adopt_steam(own: u64, game: u64, earlier: &[u64]) {
    if let Some(h) = crate::host::host() {
        SavesHost::adopt_steam(h, own, game, earlier);
    }
}

/// Arms save redirection immediately.
pub fn arm_now() {
    if let Some(h) = crate::host::host() {
        SavesHost::arm_now(h);
    }
}

/// Returns previously used SteamIDs owned by this slot.
pub fn earlier_own_steam_ids() -> Vec<u64> {
    crate::host::host().map_or_else(Vec::new, SavesHost::earlier_own_steam_ids)
}

/// Returns the `PeerId` of slot 0, if known.
pub fn first_slot() -> Option<PeerId> {
    crate::host::host().and_then(SavesHost::first_slot)
}

/// Records a mapping between a LAN identifier and the main profile identifier.
pub fn learn(lan: &str, main: &str) {
    if let Some(h) = crate::host::host() {
        SavesHost::learn(h, lan, main);
    }
}

/// Returns whether this process uses isolated saves.
pub fn own_saves() -> bool {
    crate::host::host().is_some_and(SavesHost::own_saves)
}

/// Moves an unreadable save file aside for safe recovery and logs `what`.
pub fn set_aside_unreadable(path: &Path, what: &str) {
    if let Some(h) = crate::host::host() {
        SavesHost::set_aside_unreadable(h, path, what);
    }
}

/// Returns whether save-path watching is active.
pub fn watching() -> bool {
    crate::host::host().is_some_and(SavesHost::watching)
}

/// Writes `data` atomically to `path`, falling back to `std::fs::write` without a host.
pub fn write_whole(path: &Path, data: &[u8]) -> std::io::Result<()> {
    if let Some(h) = crate::host::host() {
        SavesHost::write_whole(h, path, data)
    } else {
        std::fs::write(path, data)
    }
}

/// Returns `(slot, player_dir)` for save VFS redirection, if active.
pub fn vfs_slot_player_dir() -> Option<(u32, PathBuf)> {
    crate::host::host().and_then(SavesHost::vfs_slot_player_dir)
}

/// Notes that Steam remote storage was accessed by the game.
pub fn vfs_note_steam_remote() {
    if let Some(h) = crate::host::host() {
        SavesHost::vfs_note_steam_remote(h);
    }
}

/// Records observed frame dimensions `(width, height)` for screen-layout learning.
pub fn note_frames(w: u32, h: u32) {
    if let Some(host) = crate::host::host() {
        SavesHost::note_frames(host, w, h);
    }
}

/// Notifies the saves layer of the assigned split-screen slot and reason.
pub fn own_slot_from_host(slot: u32, why: &str) {
    if let Some(h) = crate::host::host() {
        SavesHost::own_slot_from_host(h, slot, why);
    }
}
