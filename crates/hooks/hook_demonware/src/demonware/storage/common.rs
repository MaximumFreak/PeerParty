//! Shared leaf constants and filesystem helpers for `demonware::storage`.
//!
//! Zero `super::` imports so `storage` and `storage::harvest` both depend downward on `common`.

use std::path::{Path, PathBuf};

use crate::util::local_store;

/// Largest single publisher or user file read or stored (16 MiB).
pub const MAX_FILE_SIZE: usize = 16 << 20;

/// Root folder for Demonware storage: `PEERPARTY_DEMONWARE_DIR`, else
/// `%LOCALAPPDATA%\peerparty\demonware`.
pub fn root() -> Option<PathBuf> {
    if let Some(d) = crate::config::HookConfig::global().demonware_dir() {
        return Some(d);
    }
    local_store::sdk_dir("demonware")
}

/// The game's own install folder (`PEERPARTY_GAME_ROOT`, else the executable's folder).
pub(super) fn game_dir() -> Option<PathBuf> {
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

pub(super) fn is_ignored_cache_file(name: &str) -> bool {
    name.is_empty()
        || name.starts_with('.')
        || name
            .as_bytes()
            .last_chunk::<4>()
            .is_some_and(|s| s.eq_ignore_ascii_case(b".tmp"))
}

pub(super) fn write_atomic_seq(dir: &Path, safe: &str, data: &[u8]) -> bool {
    local_store::write_atomic(&dir.join(safe), data).is_ok()
}

#[cfg(test)]
mod tests {
    use super::is_ignored_cache_file;

    #[test]
    fn is_ignored_cache_file_handles_case_short_and_utf8() {
        assert!(is_ignored_cache_file(""));
        assert!(is_ignored_cache_file(".hidden"));
        assert!(is_ignored_cache_file("foo.tmp"));
        assert!(is_ignored_cache_file("FOO.TMP"));
        assert!(is_ignored_cache_file("café.TmP"));
        assert!(!is_ignored_cache_file("tmp"));
        assert!(!is_ignored_cache_file("a.tm"));
        assert!(!is_ignored_cache_file("café.bin"));
        assert!(!is_ignored_cache_file("save.tmp.bak"));
    }
}
