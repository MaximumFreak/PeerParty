use peerparty_base::sync::traced;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, UNIX_EPOCH};

use crate::log;
use crate::util::local_store;

use super::super::wire::lock_sdk;
use super::common::{MAX_FILE_SIZE, game_dir, is_ignored_cache_file, root, write_atomic_seq};

/// Per-instance LPC harvester state.
pub(crate) struct StorageState {
    /// Previously copied LPC files: lowercase filename -> (len, mtime secs).
    harvested: traced::Mutex<HashMap<String, (u64, u32)>>,
    sweep_pending: AtomicBool,
}

impl StorageState {
    pub(crate) fn new() -> Self {
        Self {
            harvested: traced::Mutex::new("demonware.storage.harvested", HashMap::new()),
            sweep_pending: AtomicBool::new(false),
        }
    }

    fn copy_lpc_file_to(&self, lpc_dir: &Path, name: &str, dw: Option<&Path>) -> bool {
        if is_ignored_cache_file(name) {
            return false;
        }
        let Some(safe) = local_store::file_name(name) else {
            return false;
        };
        let src = lpc_dir.join(&safe);
        let Ok(meta) = fs::metadata(&src) else {
            return false;
        };
        if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_FILE_SIZE as u64 {
            return false;
        }
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as u32)
            .unwrap_or(0);
        let stamp = (meta.len(), mtime);
        let key = safe.to_ascii_lowercase();
        if lock_sdk(&self.harvested, "demonware.storage.harvested").get(&key) == Some(&stamp) {
            return false;
        }
        let Some(dst_dir) =
            dw.and_then(|r| Some(r.join("publisher").join(local_store::game_name()?)))
        else {
            return false;
        };
        let Ok(bytes) = local_store::read_bounded(&src, MAX_FILE_SIZE as u64) else {
            return false;
        };
        if bytes.is_empty() || bytes.len() > MAX_FILE_SIZE || bytes.len() as u64 != meta.len() {
            return false;
        }
        let dst = dst_dir.join(&safe);
        if !write_atomic_seq(&dst_dir, &safe, &bytes) {
            return false;
        }
        lock_sdk(&self.harvested, "demonware.storage.harvested").insert(key, stamp);
        log!(
            "demonware storage: cached publisher file {safe} ({} bytes) from official session into {}",
            bytes.len(),
            dst.display()
        );
        true
    }

    pub(crate) fn harvest_lpc_dir_to(&self, lpc_dir: &Path, dw: Option<&Path>) -> usize {
        let Ok(rd) = fs::read_dir(lpc_dir) else {
            return 0;
        };
        let mut n = 0;
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if self.copy_lpc_file_to(lpc_dir, &name, dw) {
                n += 1;
            }
        }
        n
    }

    fn claim_sweep(&self) -> bool {
        !self.sweep_pending.swap(true, Ordering::AcqRel)
    }

    fn finish_sweep(&self) {
        self.sweep_pending.store(false, Ordering::Release);
    }
}

/// Whether the Demonware layer is running against official servers and should snapshot
/// verified files the game writes into its `LPC\` folder into PeerParty's publisher cache.
pub fn harvest_wanted() -> bool {
    crate::net::enabled() && !crate::net::skip("demonware") && crate::modes::official("demonware")
}

/// Whether `path` is a file directly inside `<game_dir>\LPC\`.
fn lpc_file_in_game_dir(path: &str) -> Option<(PathBuf, String)> {
    let trimmed = path.trim().trim_matches('"');
    if !trimmed
        .as_bytes()
        .windows(3)
        .any(|w| w.eq_ignore_ascii_case(b"lpc"))
    {
        return None;
    }
    let norm = trimmed.replace('/', "\\");
    let lower = norm.to_ascii_lowercase();
    let idx = lower.rfind("\\lpc\\")?;
    let name = &norm[idx + 5..];
    if name.is_empty() || name.contains('\\') {
        return None;
    }
    let g = game_dir()?;
    let g_norm = g
        .to_string_lossy()
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_ascii_lowercase();
    let p_norm = lower.get(..idx)?.trim_end_matches('\\');
    let p_norm = p_norm.strip_prefix(r"\\?\").unwrap_or(p_norm);
    let g_norm = g_norm.strip_prefix(r"\\?\").unwrap_or(&g_norm);
    if p_norm != g_norm {
        return None;
    }
    Some((PathBuf::from(&norm[..idx + 4]), name.to_string()))
}

/// Copies one finalized file from `lpc_dir\name` into `<root>\publisher\<game_name>\name`.
fn copy_lpc_file(lpc_dir: &Path, name: &str) -> bool {
    super::super::state()
        .storage
        .copy_lpc_file_to(lpc_dir, name, root().as_deref())
}

/// Scans an `LPC\` folder and caches any finalized publisher files not yet saved.
pub fn harvest_lpc_dir(lpc_dir: &Path) -> usize {
    super::super::state()
        .storage
        .harvest_lpc_dir_to(lpc_dir, root().as_deref())
}

/// Called from the file hooks after a write or rename touches a path while Demonware is
/// in `official` mode: snapshots finalized `LPC\` files into PeerParty's publisher cache.
pub fn note_lpc_write(path: &str, finalized: bool) {
    if !harvest_wanted() {
        return;
    }
    let Some((lpc_dir, name)) = lpc_file_in_game_dir(path) else {
        return;
    };
    if finalized && !is_ignored_cache_file(&name) {
        copy_lpc_file(&lpc_dir, &name);
        return;
    }
    // Direct writes (without rename) finish after CreateFile returns: sweep shortly after.
    if super::super::state().storage.claim_sweep()
        && std::thread::Builder::new()
            .name("peerparty-dw-harvest".into())
            .spawn(move || {
                struct SweepGuard;
                impl Drop for SweepGuard {
                    fn drop(&mut self) {
                        super::super::state().storage.finish_sweep();
                    }
                }
                let _guard = SweepGuard;
                std::thread::sleep(Duration::from_millis(600));
                let _ = harvest_lpc_dir(&lpc_dir);
            })
            .is_err()
    {
        super::super::state().storage.finish_sweep();
    }
}
