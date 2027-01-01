//! Save-slot inspection, backup, restore, swap, copy, and folder helpers
//! for [`super::AppBackendImpl`].

use std::path::Path;
use std::time::SystemTime;

use peerparty_shell_ui::backend::{SaveBackupInfo, SaveOpError, SavePlayerInfo, SaveSourceKind};

fn map_save_kind(k: peerparty_scan::saves::SourceKind) -> SaveSourceKind {
    use peerparty_scan::saves::SourceKind;
    match k {
        SourceKind::Files => SaveSourceKind::Files,
        SourceKind::Prefs => SaveSourceKind::Prefs,
        SourceKind::Steam => SaveSourceKind::Steam,
        SourceKind::Eos => SaveSourceKind::Eos,
        SourceKind::Galaxy => SaveSourceKind::Galaxy,
        SourceKind::PlayFab => SaveSourceKind::PlayFab,
        SourceKind::Ugs => SaveSourceKind::Ugs,
    }
}

fn map_save_err(e: peerparty_scan::saves::SaveError) -> SaveOpError {
    use peerparty_scan::saves::SaveError;
    match e {
        SaveError::Running(p) => SaveOpError::Running(p),
        SaveError::Same => SaveOpError::Same,
        SaveError::BadPlayer(p) => SaveOpError::BadPlayer(p),
        SaveError::TooBig { what, mb } => SaveOpError::TooBig { what, mb },
        SaveError::NoBackup(name) => SaveOpError::NoBackup(name),
        SaveError::Io(s) => SaveOpError::Io(s),
    }
}

fn game_saves_for(
    key: &str,
    exe: &Path,
    game_dir: Option<&Path>,
) -> peerparty_scan::saves::GameSaves {
    let listed = std::path::absolute(exe).unwrap_or_else(|_| exe.to_path_buf());
    let k = if key.is_empty() {
        peerparty_rt::store::key_of(&listed)
    } else {
        key.to_string()
    };
    peerparty_scan::saves::GameSaves::for_game(&k, Some(exe), game_dir)
}

fn backup_dir_size(path: &Path) -> u64 {
    let Ok(rd) = std::fs::read_dir(path) else {
        return std::fs::symlink_metadata(path)
            .ok()
            .filter(|m| m.is_file())
            .map_or(0, |m| m.len());
    };
    let mut total = 0u64;
    for entry in rd.flatten() {
        let entry_path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&entry_path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_file() {
            total = total.saturating_add(meta.len());
        } else if meta.is_dir() {
            total = total.saturating_add(backup_dir_size(&entry_path));
        }
    }
    total
}

fn backup_label(id: &str) -> String {
    // Backup IDs are formatted `<yyyymmdd-hhmmss>-<why>`.
    let bytes = id.as_bytes();
    if bytes.len() > 16
        && bytes.get(8) == Some(&b'-')
        && bytes.get(15) == Some(&b'-')
        && let (Some(date), Some(time), Some(why)) = (id.get(..8), id.get(9..15), id.get(16..))
        && date.bytes().all(|b| b.is_ascii_digit())
        && time.bytes().all(|b| b.is_ascii_digit())
        && !why.is_empty()
    {
        return format!(
            "{}-{}-{} {}:{} ({why})",
            &date[..4],
            &date[4..6],
            &date[6..8],
            &time[..2],
            &time[2..4]
        );
    }
    id.to_string()
}

pub(super) fn inspect_saves(
    key: &str,
    exe: &Path,
    game_dir: Option<&Path>,
) -> (Vec<SavePlayerInfo>, bool) {
    let saves = game_saves_for(key, exe, game_dir);
    let known = !saves.discovered().is_empty();
    let list = saves
        .inspect()
        .into_iter()
        .map(|p| SavePlayerInfo {
            slot: p.slot,
            files: p.files,
            bytes: p.bytes,
            newest: p.newest,
            kinds: p.kinds.into_iter().map(map_save_kind).collect(),
            backups: p
                .backups
                .into_iter()
                .map(|b| SaveBackupInfo {
                    label: backup_label(&b.id),
                    size: backup_dir_size(&b.path),
                    id: b.id,
                    created: b.when.unwrap_or(SystemTime::UNIX_EPOCH),
                })
                .collect(),
            folder: p.folder,
            running: p.running,
        })
        .collect();
    (list, known)
}

pub(super) fn has_later_player_saves(key: &str) -> bool {
    peerparty_scan::saves::GameSaves::has_later_players(key)
}

pub(super) fn copy_save(
    key: &str,
    exe: &Path,
    game_dir: Option<&Path>,
    from: u32,
    to: u32,
) -> Result<usize, SaveOpError> {
    game_saves_for(key, exe, game_dir)
        .copy(from, to)
        .map(|r| r.files)
        .map_err(map_save_err)
}

pub(super) fn swap_saves(
    key: &str,
    exe: &Path,
    game_dir: Option<&Path>,
    a: u32,
    b: u32,
) -> Result<(), SaveOpError> {
    game_saves_for(key, exe, game_dir)
        .swap(a, b)
        .map(|_| ())
        .map_err(map_save_err)
}

pub(super) fn reset_save(
    key: &str,
    exe: &Path,
    game_dir: Option<&Path>,
    slot: u32,
) -> Result<(), SaveOpError> {
    game_saves_for(key, exe, game_dir)
        .reset(slot)
        .map(|_| ())
        .map_err(map_save_err)
}

pub(super) fn restore_save(
    key: &str,
    exe: &Path,
    game_dir: Option<&Path>,
    slot: u32,
    id: &str,
) -> Result<(), SaveOpError> {
    game_saves_for(key, exe, game_dir)
        .restore(slot, id)
        .map(|_| ())
        .map_err(map_save_err)
}

pub(super) fn clean_save_backups(
    key: &str,
    exe: &Path,
    game_dir: Option<&Path>,
    slot: u32,
) -> usize {
    game_saves_for(key, exe, game_dir).clean_backups(slot)
}

pub(super) fn add_save_folder(
    key: &str,
    exe: &Path,
    game_dir: Option<&Path>,
    dir: &Path,
) -> Result<(), SaveOpError> {
    game_saves_for(key, exe, game_dir)
        .add_discovered_folder(dir)
        .map_err(map_save_err)
}
