//! Where a stand-in keeps a game's data on this PC: `%LOCALAPPDATA%\peerparty\<sdk>\<game>`
//! (the game being the exe's name, lowercase), and names from a game kept to one
//! ordinary file there. PlayFab's saved player (playfab/api.rs), Unity's Cloud Save and
//! Remote Config (ugs/data.rs), EOS's title and player storage (eos/storage.rs) and
//! Galaxy's stats and storage (galaxy/ext.rs) all live under it. A test names a folder
//! of its own instead with the layer's `PEERPARTY_*_DIR` variable (config/mod.rs).
//!
//! saves.rs keeps a second copy's own saves out of these folders (`peerparty_dir`).

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Reads at most `max_bytes` from `path` using a single open file handle.
/// Returns `ErrorKind::InvalidData` if the file contains more than `max_bytes`.
pub fn read_bounded(path: &Path, max_bytes: u64) -> std::io::Result<Vec<u8>> {
    let file = std::fs::File::open(path)?;
    let mut buf = Vec::new();
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut buf)?;
    if (buf.len() as u64) > max_bytes {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "file exceeds maximum allowed size",
        ));
    }
    Ok(buf)
}

/// Reads at most `max_bytes` of UTF-8 text from `path` using a single open file handle.
/// Returns `ErrorKind::InvalidData` if the file exceeds `max_bytes` or is not valid UTF-8.
pub fn read_to_string_bounded(path: &Path, max_bytes: u64) -> std::io::Result<String> {
    let bytes = read_bounded(path, max_bytes)?;
    String::from_utf8(bytes).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

/// Writes `bytes` to `path` via a unique sibling temp file, creating parent directories
/// as needed. Removes the temp file on failure and atomically renames it into place
/// (retrying briefly on transient Windows lock errors) instead of falling back to a
/// non-atomic copy.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy())
        .unwrap_or_default();
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_file_name(format!(".{name}.{}.{seq}.tmp", std::process::id()));
    if let Err(e) = std::fs::write(&tmp, bytes) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    let mut attempt = 0u64;
    loop {
        match std::fs::rename(&tmp, path) {
            Ok(()) => return Ok(()),
            Err(e) => {
                let retryable = e.kind() == std::io::ErrorKind::PermissionDenied
                    || matches!(e.raw_os_error(), Some(5 | 32));
                if !retryable || attempt == 4 {
                    let _ = std::fs::remove_file(&tmp);
                    return Err(e);
                }
                attempt += 1;
                std::thread::sleep(std::time::Duration::from_millis(2 * attempt));
            }
        }
    }
}

/// Persists `payload` to `path` only if `rev` is strictly greater than the last persisted
/// revision stored in `lock` (monotonic-`rev` guard).
///
/// Enforces `max_bytes` before writing atomically via [`write_atomic`]. Returns `Ok(true)`
/// if the new revision was written, or `Ok(false)` if an equal or newer revision has
/// already been persisted.
pub fn write_json_rev_atomic(
    path: &Path,
    lock: &peerparty_core::sync::traced::Mutex<u64>,
    lock_name: &'static str,
    rev: u64,
    payload: &[u8],
    max_bytes: u64,
) -> std::io::Result<bool> {
    let mut last_rev = crate::sys::lock_order::lock_ordered(
        lock,
        crate::sys::lock_order::LockLevel::SdkState,
        lock_name,
    );
    if rev <= *last_rev {
        return Ok(false);
    }
    if payload.len() as u64 > max_bytes {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "snapshot exceeds maximum allowed size",
        ));
    }
    write_atomic(path, payload)?;
    *last_rev = rev;
    Ok(true)
}

/// Writes `bytes` atomically to `path` after enforcing `bytes.len() <= max_bytes`.
/// Returns `ErrorKind::InvalidData` if the payload exceeds `max_bytes`.
pub fn write_atomic_bounded(path: &Path, bytes: &[u8], max_bytes: usize) -> std::io::Result<()> {
    if bytes.len() > max_bytes {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!(
                "persist payload exceeds max size ({} > {max_bytes})",
                bytes.len()
            ),
        ));
    }
    write_atomic(path, bytes)
}

/// Acquires `mutex` at [`crate::sys::lock_order::LockLevel::SdkState`], performing a double-checked lazy disk
/// load outside the lock when `is_loaded(&st)` returns `false`.
pub fn lock_loaded<'a, T, L>(
    mutex: &'a peerparty_core::sync::traced::Mutex<T>,
    lock_name: &'static str,
    is_loaded: impl Fn(&T) -> bool,
    load: impl FnOnce() -> L,
    apply: impl FnOnce(&mut T, L),
) -> crate::sys::lock_order::OrderedGuard<peerparty_core::sync::traced::MutexGuard<'a, T>> {
    let needs_load = {
        let st = crate::sys::lock_order::lock_ordered(
            mutex,
            crate::sys::lock_order::LockLevel::SdkState,
            lock_name,
        );
        !is_loaded(&st)
    };
    let loaded = needs_load.then(load);
    let mut st = crate::sys::lock_order::lock_ordered(
        mutex,
        crate::sys::lock_order::LockLevel::SdkState,
        lock_name,
    );
    if let Some(data) = loaded
        && !is_loaded(&st)
    {
        apply(&mut st, data);
    }
    st
}

/// A JSON payload guaranteed to be valid JSON syntax by construction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidatedJson(String);

impl ValidatedJson {
    /// Serializes a validated [`Json`](crate::util::json::Json) value.
    pub fn from_json(v: &crate::util::json::Json) -> Self {
        Self(v.to_string())
    }

    /// Parses `raw` and returns `Some` only if it is valid JSON syntax.
    pub fn try_parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        crate::util::json::Json::parse(trimmed).map(|_| Self(trimmed.to_string()))
    }

    /// Parses `raw`, falling back to `"{}"` when invalid.
    pub fn parse_or_empty(raw: &str) -> Self {
        Self::try_parse(raw).unwrap_or_else(|| Self("{}".to_string()))
    }

    /// Borrows the underlying JSON string.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Byte length of the underlying JSON string.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether the underlying JSON string is empty.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// Error returned when persisting a bounded storage snapshot to disk fails.
#[derive(Debug)]
pub enum StoragePersistError {
    /// Serialized storage document exceeded `max_bytes`.
    TooLarge {
        /// Actual serialized byte length.
        len: usize,
        /// Maximum allowed byte length.
        max_bytes: usize,
    },
    /// Failed to create the parent directory for the store file.
    CreateDir(std::io::Error),
    /// Atomic file write failed.
    Write(std::io::Error),
}

impl std::fmt::Display for StoragePersistError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooLarge { len, max_bytes } => {
                write!(f, "storage snapshot exceeds max size ({len} > {max_bytes})")
            }
            Self::CreateDir(err) => write!(f, "create_dir_all: {err}"),
            Self::Write(err) => write!(f, "write_atomic: {err}"),
        }
    }
}

impl std::error::Error for StoragePersistError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::TooLarge { .. } => None,
            Self::CreateDir(err) | Self::Write(err) => Some(err),
        }
    }
}

/// `%LOCALAPPDATA%\peerparty`, PeerParty's folder for the player's data, or the folder
/// `PEERPARTY_DATA_DIR` names (tests give each run one of its own).
pub fn peerparty_dir() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os(peerparty_protocol::env::DATA_DIR)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
    {
        return Some(d);
    }
    Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("peerparty"))
}

/// `%LOCALAPPDATA%\peerparty\<sdk>`.
pub fn sdk_dir(sdk: &str) -> Option<PathBuf> {
    Some(peerparty_dir()?.join(sdk))
}

/// This game's name for its folders: the exe's file name without `.exe`, lowercase.
pub fn game_name() -> Option<String> {
    Some(
        std::env::current_exe()
            .ok()?
            .file_stem()?
            .to_string_lossy()
            .to_ascii_lowercase(),
    )
}

/// `%LOCALAPPDATA%\peerparty\<sdk>\<game>`.
pub fn game_dir(sdk: &str) -> Option<PathBuf> {
    Some(sdk_dir(sdk)?.join(game_name()?))
}

/// A name from a request (an owner, an access class) as one path component: anything
/// but ASCII letters, digits, `-` and `_` becomes `_`.
pub fn component(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// A file name a game gave (a cloud-storage file), as one file in one folder: path
/// separators, `:` and characters Windows refuses become `_`, a trailing dot or space
/// (which Windows drops, so two names would share a file) gets a `_` after it, and a
/// device name (`CON`, `NUL`, `COM1.sav`...), which would open the device instead of a
/// file, gets one in front. Empty, `.` and `..` are no name.
pub fn file_name(name: &str) -> Option<String> {
    let mut n: String = name
        .chars()
        .map(|c| {
            if c < ' ' || "/\\:<>\"|?*".contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    if n.is_empty() || n == "." || n == ".." {
        return None;
    }
    if n.ends_with(['.', ' ']) {
        n.push('_');
    }
    let stem = n
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_uppercase();
    let device = matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
        .is_some_and(|rest| {
            let mut rc = rest.chars();
            matches!(
                (rc.next(), rc.next()),
                (Some(c), None) if c.is_ascii_digit() || "¹²³".contains(c)
            )
        });
    if device {
        n.insert(0, '_');
    }
    Some(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_file_names_stay_one_ordinary_file() {
        assert_eq!(file_name("../save.dat").as_deref(), Some(".._save.dat"));
        assert_eq!(file_name(r"a\b:c").as_deref(), Some("a_b_c"));
        assert_eq!(
            file_name("what?<x>|\"*\u{1}").as_deref(),
            Some("what__x_____")
        );
        assert_eq!(file_name("slot1.").as_deref(), Some("slot1._"));
        assert_eq!(file_name("slot1 ").as_deref(), Some("slot1 _"));
        assert_eq!(file_name("CON").as_deref(), Some("_CON"));
        assert_eq!(file_name("nul.sav").as_deref(), Some("_nul.sav"));
        assert_eq!(file_name("com1.dat").as_deref(), Some("_com1.dat"));
        assert_eq!(file_name("LPT¹").as_deref(), Some("_LPT¹"));
        assert_eq!(file_name("console.sav").as_deref(), Some("console.sav"));
        assert_eq!(file_name("com10").as_deref(), Some("com10"));
        assert_eq!(file_name(".."), None);
        assert_eq!(file_name(""), None);
    }

    #[test]
    fn components_and_folders() {
        assert_eq!(component(r"../a b\c:d"), "___a_b_c_d");
        assert_eq!(component("ok-Name_1"), "ok-Name_1");
        let game = game_name().unwrap();
        assert!(!game.is_empty() && game == game.to_ascii_lowercase());
        if let Some(d) = game_dir("ugs") {
            // PeerParty's folder is the test one under cargo (PEERPARTY_DATA_DIR).
            assert_eq!(d, peerparty_dir().unwrap().join("ugs").join(&game));
        }
    }

    #[test]
    fn write_atomic_creates_parents_overwrites_and_cleans_tmp() {
        let dir = std::env::temp_dir().join(format!(
            "pp_write_atomic_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = dir.join("nested").join("state.json");
        write_atomic(&path, b"first").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"first");
        write_atomic(&path, b"second").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"second");
        let entries: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec!["state.json"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_bounded_and_string_enforce_limit_and_utf8() {
        let dir = std::env::temp_dir().join(format!(
            "pp_read_bounded_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sample.txt");
        std::fs::write(&path, b"hello").unwrap();
        assert_eq!(read_bounded(&path, 5).unwrap(), b"hello");
        assert_eq!(read_to_string_bounded(&path, 5).unwrap(), "hello");
        let err = read_bounded(&path, 4).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
        let err = read_to_string_bounded(&path, 4).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);

        let bad_utf8 = dir.join("bad.bin");
        std::fs::write(&bad_utf8, [0xff, 0xfe]).unwrap();
        assert_eq!(read_bounded(&bad_utf8, 8).unwrap(), vec![0xff, 0xfe]);
        let err = read_to_string_bounded(&bad_utf8, 8).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_json_rev_atomic_enforces_monotonic_rev_and_max_bytes() {
        let dir = std::env::temp_dir().join(format!(
            "pp_write_rev_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = dir.join("store.json");
        let rev_lock = peerparty_core::sync::traced::Mutex::new("test.store.rev", 0u64);

        assert!(!write_json_rev_atomic(&path, &rev_lock, "test.store.rev", 0, b"{}", 64).unwrap());
        assert!(
            write_json_rev_atomic(&path, &rev_lock, "test.store.rev", 1, b"{\"v\":1}", 64).unwrap()
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"{\"v\":1}");

        // Equal or older revision is skipped without overwriting.
        assert!(
            !write_json_rev_atomic(&path, &rev_lock, "test.store.rev", 1, b"{\"v\":9}", 64)
                .unwrap()
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"{\"v\":1}");

        // Oversized payload errors without advancing revision or overwriting.
        let err = write_json_rev_atomic(&path, &rev_lock, "test.store.rev", 2, b"123456789", 4)
            .unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
        assert_eq!(std::fs::read(&path).unwrap(), b"{\"v\":1}");

        // Subsequent valid write at rev 2 succeeds.
        assert!(
            write_json_rev_atomic(&path, &rev_lock, "test.store.rev", 2, b"{\"v\":2}", 64).unwrap()
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"{\"v\":2}");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
