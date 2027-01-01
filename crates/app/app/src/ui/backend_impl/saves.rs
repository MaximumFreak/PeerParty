//! Save-slot inspection, backup, restore, swap, copy, and folder helpers
//! for [`super::AppBackendImpl`].

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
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

const BACKUP_SIZE_CACHE_CAP: usize = 512;

#[derive(Default)]
struct BackupSizeCache {
    entries: HashMap<PathBuf, (Option<SystemTime>, u64)>,
    order: std::collections::VecDeque<PathBuf>,
}

fn backup_size_cache() -> &'static Mutex<BackupSizeCache> {
    static CACHE: OnceLock<Mutex<BackupSizeCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(BackupSizeCache::default()))
}

fn backup_dir_size(path: &Path) -> u64 {
    let mtime = std::fs::symlink_metadata(path)
        .ok()
        .and_then(|m| m.modified().ok());
    backup_dir_size_with_mtime(path, mtime)
}

fn backup_dir_size_with_mtime(path: &Path, mtime: Option<SystemTime>) -> u64 {
    if mtime.is_some()
        && let Ok(cache) = backup_size_cache().lock()
        && let Some(&(cached_mtime, cached_size)) = cache.entries.get(path)
        && cached_mtime == mtime
    {
        return cached_size;
    }
    let total = backup_dir_size_uncached(path);
    if mtime.is_some()
        && let Ok(mut cache) = backup_size_cache().lock()
    {
        if !cache.entries.contains_key(path) {
            while cache.entries.len() >= BACKUP_SIZE_CACHE_CAP {
                let Some(oldest) = cache.order.pop_front() else {
                    break;
                };
                cache.entries.remove(&oldest);
            }
            cache.order.push_back(path.to_path_buf());
        }
        cache.entries.insert(path.to_path_buf(), (mtime, total));
    }
    total
}

fn backup_dir_size_uncached(path: &Path) -> u64 {
    let Ok(rd) = std::fs::read_dir(path) else {
        return std::fs::symlink_metadata(path)
            .ok()
            .filter(|m| m.is_file())
            .map_or(0, |m| m.len());
    };
    let mut total = 0u64;
    for entry in rd.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        if ft.is_file() {
            if let Ok(meta) = entry.metadata() {
                total = total.saturating_add(meta.len());
            }
        } else if ft.is_dir() {
            total = total.saturating_add(backup_dir_size_uncached(&entry.path()));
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
    let (players, known) = saves.inspect_with_known();
    let list = players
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backup_dir_size_sums_nested_files_and_skips_symlinks() {
        let root = std::env::temp_dir().join(format!("pp-saves-size-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let sub = root.join("nested");
        assert!(std::fs::create_dir_all(&sub).is_ok());

        let top_file = root.join("a.bin");
        let nested_file = sub.join("b.bin");
        assert!(std::fs::write(&top_file, b"12345").is_ok());
        assert!(std::fs::write(&nested_file, b"abcdefg").is_ok());

        #[cfg(unix)]
        {
            let link = root.join("loop-link");
            let _ = std::os::unix::fs::symlink(&root, &link);
            let file_link = root.join("a-link.bin");
            let _ = std::os::unix::fs::symlink(&top_file, &file_link);
        }

        assert_eq!(backup_dir_size(&root), 12);
        assert_eq!(backup_dir_size(&top_file), 5);
        assert_eq!(backup_dir_size(&root.join("missing")), 0);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn backup_dir_size_cache_hits_and_invalidates_on_mtime_change() {
        let root = std::env::temp_dir().join(format!("pp-saves-cache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let sub = root.join("nested");
        assert!(std::fs::create_dir_all(&sub).is_ok());
        assert!(std::fs::write(root.join("a.bin"), b"12345").is_ok());

        let t1 = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000);
        let t2 = t1 + std::time::Duration::from_secs(2);
        assert_eq!(backup_dir_size_with_mtime(&root, Some(t1)), 5);

        // Mutate contents while reusing t1: cache hit returns the stale 5 bytes.
        assert!(std::fs::write(sub.join("b.bin"), b"wxyz").is_ok());
        assert_eq!(backup_dir_size_with_mtime(&root, Some(t1)), 5);

        // Advancing mtime invalidates the cached entry and recomputes the full size.
        assert_eq!(backup_dir_size_with_mtime(&root, Some(t2)), 9);
        let _ = std::fs::remove_dir_all(&root);
    }
}
