//! Demonware's storage service (`bdStorage`, service 10): publisher files and per-player
//! user files kept locally under `%LOCALAPPDATA%\peerparty\demonware` (or
//! `PEERPARTY_DEMONWARE_DIR`).
//!
//! Publisher files (title updates, playlists, messages of the day) are often signed by
//! the publisher, so PeerParty ships none of them and never alters their bytes. A player
//! can place cached publisher files in `<demonware>\publisher\<title_id>\` or
//! `<demonware>\publisher\<game>\`, or keep them in the game's own `LPC\` folder; every
//! copy on this PC reads them verbatim so their signatures stay intact.
//!
//! When the Demonware layer runs in `official` mode, finalized files the game writes into
//! its `LPC\` folder are copied into `<demonware>\publisher\<game>\` automatically, so
//! later LAN or offline runs already have them.
//!
//! User files uploaded through `bdStorage` (tasks 10, 18, 24) are stored per title and
//! account under `<demonware>\user\<title>\<account>\` and returned on reads (tasks 12,
//! 13, 16), keeping each split-screen player's profile separate.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::log;
use crate::util::crypto::sha1;
use crate::util::local_store;

use super::lobby::typed;
use super::mm::{self, Reader};

mod harvest;
mod tasks;
#[cfg(test)]
mod tests;

pub(crate) use harvest::StorageState;
pub use harvest::{harvest_lpc_dir, harvest_wanted, note_lpc_write};

/// bdStorage's error for a file it doesn't have (`BD_NO_FILE`).
pub const NO_FILE: u32 = 1000;
/// Largest single publisher or user file read or stored (16 MiB).
pub const MAX_FILE_SIZE: usize = 16 << 20;
/// Most entries returned in one file listing or batch request.
const MAX_LIST: usize = 256;

/// Outcome of one `bdStorage` task call, with a short key (`detail`, usually the file
/// name) so the lobby logger throttles per file rather than hiding later file names.
pub enum StorageReply {
    /// Successful reply containing serialized result records.
    Results {
        /// Serialized result payloads returned to the game.
        results: Vec<Vec<u8>>,
        /// Short key (usually the file name) for log throttling.
        detail: String,
        /// Human-readable summary note for logging.
        note: String,
    },
    /// Error reply carrying a Demonware error code.
    Error {
        /// Demonware numeric error code.
        code: u32,
        /// Short key (usually the file name) for log throttling.
        detail: String,
        /// Human-readable reason for the error.
        why: String,
    },
    /// Task was not handled locally.
    Unhandled,
}

/// Root folder for Demonware storage: `PEERPARTY_DEMONWARE_DIR`, else
/// `%LOCALAPPDATA%\peerparty\demonware`.
pub fn root() -> Option<PathBuf> {
    if let Some(d) = crate::config::HookConfig::global().demonware_dir() {
        return Some(d);
    }
    local_store::sdk_dir("demonware")
}

/// The game's own install folder (`PEERPARTY_GAME_ROOT`, else the executable's folder).
fn game_dir() -> Option<PathBuf> {
    if let Some(r) = crate::config::HookConfig::global()
        .process
        .game_root
        .as_deref()
    {
        let p = PathBuf::from(r);
        if !r.is_empty() {
            return Some(p);
        }
    }
    std::env::current_exe()
        .ok()?
        .parent()
        .map(Path::to_path_buf)
}

struct StorageDirs {
    dw: Option<PathBuf>,
    game: Option<PathBuf>,
}

impl StorageDirs {
    fn from_config() -> Self {
        Self {
            dw: root(),
            game: game_dir(),
        }
    }
}

/// Candidate folders searched for publisher files, highest priority first:
/// 1. `<root>\publisher\<title_id>` (when a title id is known),
/// 2. `<root>\publisher\<game_name>` (also where official-mode harvesting writes),
/// 3. `<game_dir>\LPC` (the game's own local persistent cache, if present).
pub fn publisher_dirs() -> Vec<PathBuf> {
    publisher_dirs_in(&StorageDirs::from_config())
}

fn publisher_dirs_in(storage: &StorageDirs) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(r) = storage.dw.as_deref() {
        let pub_root = r.join("publisher");
        let title = super::auth::title();
        if title != 0 {
            dirs.push(pub_root.join(title.to_string()));
        }
        if let Some(game) = local_store::game_name() {
            let by_game = pub_root.join(game);
            if !dirs.contains(&by_game) {
                dirs.push(by_game);
            }
        }
    }
    if let Some(g) = storage.game.as_deref() {
        dirs.push(g.join("LPC"));
    }
    dirs
}

/// The preferred folder a player can place publisher files in for the current title.
pub fn publisher_hint_dir() -> Option<PathBuf> {
    publisher_hint_dir_in(root().as_deref())
}

fn publisher_hint_dir_in(dw: Option<&Path>) -> Option<PathBuf> {
    let pub_root = dw?.join("publisher");
    let title = super::auth::title();
    if title != 0 {
        return Some(pub_root.join(title.to_string()));
    }
    Some(pub_root.join(local_store::game_name()?))
}

/// Reads a publisher file verbatim from the first candidate folder that holds it.
pub fn read_publisher_file(name: &str) -> Option<(Vec<u8>, PathBuf)> {
    read_publisher_file_in(&StorageDirs::from_config(), name)
}

fn read_publisher_file_in(storage: &StorageDirs, name: &str) -> Option<(Vec<u8>, PathBuf)> {
    let safe = local_store::file_name(name)?;
    for dir in publisher_dirs_in(storage) {
        let path = dir.join(&safe);
        if let Some(bytes) = read_bounded(&path) {
            return Some((bytes, path));
        }
    }
    None
}

fn read_bounded(path: &Path) -> Option<Vec<u8>> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_FILE_SIZE as u64 {
        return None;
    }
    fs::read(path).ok().filter(|b| b.len() <= MAX_FILE_SIZE)
}

fn title_folder() -> String {
    let title = super::auth::title();
    if title != 0 {
        return title.to_string();
    }
    local_store::game_name().unwrap_or_else(|| "default".to_string())
}

fn account_for(owner: u64) -> u64 {
    if owner != 0 {
        return owner;
    }
    let signed = super::auth::signed_in();
    if signed != 0 {
        return signed;
    }
    crate::hub::accounts::my_steam_id()
}

fn user_dir_in(dw: Option<&Path>, owner: u64) -> Option<PathBuf> {
    Some(
        dw?.join("user")
            .join(title_folder())
            .join(account_for(owner).to_string()),
    )
}

fn user_file_path_in(dw: Option<&Path>, owner: u64, name: &str) -> Option<PathBuf> {
    Some(user_dir_in(dw, owner)?.join(local_store::file_name(name)?))
}

fn write_atomic(dir: &Path, safe: &str, data: &[u8]) -> bool {
    let _ = fs::create_dir_all(dir);
    let dst = dir.join(safe);
    let seq = super::state()
        .storage
        .tmp_seq
        .fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(".tmp-{safe}-{}-{seq}", std::process::id()));
    if fs::write(&tmp, data).is_err() {
        let _ = fs::remove_file(&tmp);
        return false;
    }
    if fs::rename(&tmp, &dst).is_err() {
        let copied = fs::copy(&tmp, &dst).is_ok();
        let _ = fs::remove_file(&tmp);
        if !copied {
            return false;
        }
    }
    true
}

fn write_user_file_in(dw: Option<&Path>, owner: u64, name: &str, data: &[u8]) -> Option<PathBuf> {
    if data.len() > MAX_FILE_SIZE {
        return None;
    }
    let dir = user_dir_in(dw, owner)?;
    let safe = local_store::file_name(name)?;
    if !write_atomic(&dir, &safe, data) {
        return None;
    }
    Some(dir.join(&safe))
}

fn read_user_file_in(dw: Option<&Path>, owner: u64, name: &str) -> Option<Vec<u8>> {
    read_bounded(&user_file_path_in(dw, owner, name)?)
}

fn file_id(name: &str) -> u64 {
    let h = sha1(name.as_bytes());
    u64::from_le_bytes([h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7]])
}

fn unix_now() -> u32 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as u32)
        .unwrap_or(0)
}

/// Serializes `bdFileData`: a single typed blob.
fn encode_file_data(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 8);
    mm::blob(&mut out, data);
    out
}

/// Serializes `bdFileInfo`: size, file_id, create_time, modified_time, priv, owner_id, filename.
fn encode_file_info(
    name: &str,
    size: u32,
    created: u32,
    modified: u32,
    priv_flag: bool,
    owner_id: u64,
) -> Vec<u8> {
    let mut out = Vec::new();
    typed::u32(&mut out, size);
    typed::u64(&mut out, file_id(name));
    typed::u32(&mut out, created);
    typed::u32(&mut out, modified);
    typed::bool(&mut out, priv_flag);
    typed::u64(&mut out, owner_id);
    typed::string(&mut out, name.as_bytes());
    out
}

/// Serializes `bdFileQueryResult`: user_id, platform, filename, error_code, data.
fn encode_query_result(
    user_id: u64,
    platform: &[u8],
    name: &str,
    err: u32,
    data: &[u8],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 32 + name.len());
    typed::u64(&mut out, user_id);
    typed::string(&mut out, platform);
    typed::string(&mut out, name.as_bytes());
    typed::u32(&mut out, err);
    mm::blob(&mut out, data);
    out
}

/// Serializes `bdContextUserStorageFileInfo`: create_time, modified_time, priv, owner_id, account_type, filename.
fn encode_context_file_info(
    created: u32,
    modified: u32,
    priv_flag: bool,
    owner_id: u64,
    platform: &[u8],
    name: &str,
) -> Vec<u8> {
    let mut out = Vec::new();
    typed::u32(&mut out, created);
    typed::u32(&mut out, modified);
    typed::bool(&mut out, priv_flag);
    typed::u64(&mut out, owner_id);
    typed::string(&mut out, platform);
    typed::string(&mut out, name.as_bytes());
    out
}

/// Serializes `bdFile2`: 3x u32, priv, owner_id, platform, filename, data.
fn encode_file2(
    priv_flag: bool,
    owner_id: u64,
    platform: &[u8],
    name: &str,
    data: &[u8],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 48 + name.len());
    typed::u32(&mut out, 0);
    typed::u32(&mut out, 0);
    typed::u32(&mut out, 0);
    typed::bool(&mut out, priv_flag);
    typed::u64(&mut out, owner_id);
    typed::string(&mut out, platform);
    typed::string(&mut out, name.as_bytes());
    mm::blob(&mut out, data);
    out
}

/// Simple case-insensitive `*` / `?` glob match for `listPublisherFiles`.
fn glob_match(pattern: &str, text: &str) -> bool {
    if pattern.is_empty() || pattern == "*" {
        return true;
    }
    let p: Vec<u8> = pattern.bytes().map(|b| b.to_ascii_lowercase()).collect();
    let t: Vec<u8> = text.bytes().map(|b| b.to_ascii_lowercase()).collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star, mut match_ti) = (None, 0usize);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == b'?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == b'*' {
            star = Some(pi);
            pi += 1;
            match_ti = ti;
        } else if let Some(sp) = star {
            pi = sp + 1;
            match_ti += 1;
            ti = match_ti;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == b'*' {
        pi += 1;
    }
    pi == p.len()
}

fn is_ignored_cache_file(name: &str) -> bool {
    name.is_empty() || name.starts_with('.') || name.to_ascii_lowercase().ends_with(".tmp")
}

/// Lists matching publisher files across candidate folders (deduplicated by lowercase name).
fn list_publisher_files_in(
    storage: &StorageDirs,
    pattern: &str,
    max_results: usize,
    offset: usize,
) -> Vec<Vec<u8>> {
    let cap = if max_results == 0 {
        MAX_LIST
    } else {
        max_results.min(MAX_LIST)
    };
    // Exact name (no wildcards): check metadata directly without reading the file body.
    if !pattern.is_empty() && !pattern.contains('*') && !pattern.contains('?') {
        if offset > 0 || is_ignored_cache_file(pattern) {
            return Vec::new();
        }
        let Some(safe) = local_store::file_name(pattern) else {
            return Vec::new();
        };
        for dir in publisher_dirs_in(storage) {
            let path = dir.join(&safe);
            let Ok(meta) = fs::metadata(&path) else {
                continue;
            };
            if !meta.is_file() || meta.len() > MAX_FILE_SIZE as u64 {
                continue;
            }
            let ts = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as u32)
                .unwrap_or(0);
            return vec![encode_file_info(
                pattern,
                meta.len() as u32,
                ts,
                ts,
                false,
                0,
            )];
        }
        return Vec::new();
    }
    let mut seen = HashSet::new();
    let mut entries = Vec::new();
    for dir in publisher_dirs_in(storage) {
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        for entry in rd.flatten() {
            let Ok(meta) = entry.metadata() else { continue };
            if !meta.is_file() || meta.len() > MAX_FILE_SIZE as u64 {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if is_ignored_cache_file(&name) || !glob_match(pattern, &name) {
                continue;
            }
            if !seen.insert(name.to_ascii_lowercase()) {
                continue;
            }
            let ts = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as u32)
                .unwrap_or(0);
            entries.push((name, meta.len() as u32, ts));
        }
    }
    entries.sort_by_key(|a| a.0.to_ascii_lowercase());
    entries
        .into_iter()
        .skip(offset)
        .take(cap)
        .map(|(name, size, ts)| encode_file_info(&name, size, ts, ts, false, 0))
        .collect()
}

fn log_missing_publisher_hint_in(dw: Option<&Path>) {
    crate::log::throttled_key(("demonware publisher hint", title_folder()), 1, |_| {
        if let Some(dir) = publisher_hint_dir_in(dw) {
            log!(
                "demonware storage: publisher files aren't bundled with PeerParty; place cached files in {} (or run once with Demonware set to official so PeerParty caches them from the game's LPC folder)",
                dir.display()
            );
        }
    });
}

/// Dispatches one `bdStorage` (service 10) task.
pub fn handle(task: u8, args: &[u8]) -> StorageReply {
    handle_in(&StorageDirs::from_config(), task, args)
}

fn handle_in(storage: &StorageDirs, task: u8, args: &[u8]) -> StorageReply {
    let dw = storage.dw.as_deref();
    let mut r = Reader::new(args);
    match task {
        10 => tasks::set_user_file(dw, &mut r),
        12 => tasks::get_user_file(dw, &mut r),
        13 => tasks::get_user_file_list(dw, &mut r),
        16 => tasks::get_files(dw, &mut r),
        18 | 24 => tasks::upload_files(dw, task, &mut r),
        20 => tasks::list_publisher_files(storage, &mut r),
        21 => tasks::get_publisher_file(storage, dw, &mut r),
        _ => StorageReply::Unhandled,
    }
}
