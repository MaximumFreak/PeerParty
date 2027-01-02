//! Filesystem helpers, per-player lock files, and known/Wine save roots.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use peerparty_protocol::saves::{self as layout, Roots, Zone};
use peerparty_rt::store::atomic_write;

/// A player's saves bigger than this aren't copied.
pub const MAX_COPY: u64 = 1 << 30;
/// Maximum directory recursion depth when walking save trees.
const MAX_SAVE_DEPTH: usize = 32;

/// Error returned by save-management operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveError {
    /// A copy of the game is running (as this player, 1-based).
    Running(u32),
    /// Source and destination refer to the same player slot.
    Same,
    /// Player number is outside `1..=MAX_PLAYERS`.
    BadPlayer(u32),
    /// Save data exceeds the maximum copy size limit.
    TooBig {
        /// Human-readable description of the oversized save source.
        what: String,
        /// Size limit in megabytes.
        mb: u64,
    },
    /// The requested backup ID does not exist.
    NoBackup(String),
    /// Filesystem or serialization error message.
    Io(String),
}

impl std::fmt::Display for SaveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SaveError::Running(p) => write!(
                f,
                "the game is running as player {p}: close it to manage saves"
            ),
            SaveError::Same => write!(f, "that's the same player"),
            SaveError::BadPlayer(p) => write!(
                f,
                "no player {p} (players are 1 to {})",
                layout::MAX_PLAYERS
            ),
            SaveError::TooBig { what, mb } => write!(f, "{what} is over {mb} MB; not copied"),
            SaveError::NoBackup(id) => write!(f, "no backup {id:?}"),
            SaveError::Io(e) => write!(f, "{e}"),
        }
    }
}

pub(super) fn io(what: &str, p: &Path, e: std::io::Error) -> SaveError {
    SaveError::Io(format!("{what} {}: {e}", p.display()))
}

/// The launcher's note of a game (`manifest.json`).
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub(super) struct Manifest {
    pub(super) exe: String,
    pub(super) game_root: Option<String>,
    pub(super) save_paths: Vec<String>,
}

impl Manifest {
    pub(super) fn read(dir: &Path) -> Option<Manifest> {
        let text =
            crate::read_to_string_bounded(&dir.join(layout::MANIFEST), crate::MAX_SCAN_FILE_BYTES)
                .ok()?;
        serde_json::from_str(&text).ok()
    }

    pub(super) fn write(&self, dir: &Path) {
        if std::fs::create_dir_all(dir).is_ok()
            && let Ok(text) = serde_json::to_string_pretty(self)
        {
            let _ = atomic_write(&dir.join(layout::MANIFEST), text.as_bytes());
        }
    }
}

/// A run's hold on a player: an open lock file no one else may open.
pub struct PlayerLock {
    _file: std::fs::File,
}

impl PlayerLock {
    pub(super) fn take(path: &Path) -> Option<PlayerLock> {
        let mut o = std::fs::OpenOptions::new();
        o.read(true).write(true).create(true).truncate(false);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            o.share_mode(0);
        }
        let f = o.open(path).ok()?;
        #[cfg(unix)]
        if !peerparty_sys::linux_fs::try_flock_exclusive(&f) {
            return None;
        }
        Some(PlayerLock { _file: f })
    }
}

/// Windows' folders for programs' data, as Explorer has them.
pub fn known_roots() -> Roots {
    #[cfg(windows)]
    {
        use peerparty_sys::win_shell::{KnownFolder, known_folder_path};
        let get = |folder: KnownFolder| -> Option<String> {
            known_folder_path(folder).map(|p| p.to_string_lossy().into_owned())
        };
        Roots {
            local_low: get(KnownFolder::LocalAppDataLow),
            local: get(KnownFolder::LocalAppData),
            roaming: get(KnownFolder::RoamingAppData),
            documents: get(KnownFolder::Documents),
            saved_games: get(KnownFolder::SavedGames),
            ..Roots::default()
        }
    }
    #[cfg(not(windows))]
    {
        wine_prefix_roots(
            std::env::var_os("STEAM_COMPAT_DATA_PATH")
                .map(PathBuf::from)
                .as_deref(),
            std::env::var_os("WINEPREFIX").map(PathBuf::from).as_deref(),
            std::env::var("USER").ok().as_deref(),
        )
    }
}

/// Resolves Windows user-profile save folders inside a Proton `compatdata` or Wine prefix
/// (`drive_c/users/steamuser` or `drive_c/users/<USER>`) so save isolation & backup work
/// natively on Linux and SteamOS.
#[cfg_attr(
    all(windows, not(test)),
    expect(dead_code, reason = "used only on non-Windows or in unit tests")
)]
pub(super) fn wine_prefix_roots(
    compat_data: Option<&Path>,
    wineprefix: Option<&Path>,
    user: Option<&str>,
) -> Roots {
    let pfx = wineprefix
        .filter(|p| !p.as_os_str().is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            compat_data
                .filter(|p| !p.as_os_str().is_empty())
                .map(|d| d.join("pfx"))
        });
    let Some(pfx) = pfx else {
        return Roots::default();
    };
    let users = pfx.join("drive_c").join("users");
    let Some(home) = [
        Some("steamuser"),
        user.filter(|u| !u.is_empty()),
        Some("Public"),
    ]
    .into_iter()
    .flatten()
    .map(|name| users.join(name))
    .find(|p| p.is_dir()) else {
        return Roots::default();
    };
    let dir = |p: PathBuf| p.is_dir().then(|| p.to_string_lossy().into_owned());
    Roots {
        local_low: dir(home.join("AppData/LocalLow")),
        local: dir(home.join("AppData/Local")),
        roaming: dir(home.join("AppData/Roaming")),
        documents: dir(home.join("Documents")),
        saved_games: dir(home.join("Saved Games")),
        ..Roots::default()
    }
}

fn is_staging_name(name: &std::ffi::OsStr) -> bool {
    name.as_encoded_bytes().ends_with(b".peerparty-copy")
}

/// Leftover atomic copy-up/seed staging files (`*.peerparty-copy`) from an interrupted
/// copy must never be counted, snapshotted, or installed as player saves.
pub(super) fn is_staging_copy(path: &Path) -> bool {
    path.file_name().is_some_and(is_staging_name)
}

/// The game folders (`seed_root`s) a snapshot's `fs` holds, by zone.
pub(super) fn seed_entries(fs: &Path) -> Vec<(Zone, String)> {
    let mut out = Vec::new();
    for zone in Zone::ALL {
        let base = fs.join(zone.dir_name());
        // Down to the seed depth (the game's folder in the zone); in the game's own
        // folder, each file.
        fn walk(base: &Path, p: &Path, zone: Zone, depth: usize, out: &mut Vec<(Zone, String)>) {
            if depth >= MAX_SAVE_DEPTH {
                return;
            }
            for e in std::fs::read_dir(p).into_iter().flatten().flatten() {
                if is_staging_name(&e.file_name()) {
                    continue;
                }
                let Ok(t) = e.file_type() else { continue };
                let path = e.path();
                if t.is_symlink() || is_junction(&path) {
                    continue;
                }
                let rel = path
                    .strip_prefix(base)
                    .map(|r| r.to_string_lossy().replace('/', "\\"))
                    .unwrap_or_default();
                let is_dir = t.is_dir();
                let deep_enough = if zone == Zone::GameDir {
                    !is_dir
                } else {
                    rel.split('\\').count() >= zone.seed_depth(&rel)
                };
                if deep_enough || !is_dir {
                    out.push((zone, rel));
                } else {
                    walk(base, &path, zone, depth + 1, out);
                }
            }
        }
        walk(&base, &base, zone, 0, &mut out);
    }
    out
}

/// Files, bytes and the newest file's time under `p` (looking at no more than 50,000).
pub(super) fn tree_stats(p: &Path) -> (usize, u64, Option<SystemTime>) {
    fn walk_dir(dir: &Path, acc: &mut (usize, u64, Option<SystemTime>), seen: &mut usize) {
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            if is_staging_name(&e.file_name()) {
                continue;
            }
            let Ok(ft) = e.file_type() else {
                continue;
            };
            *seen += 1;
            if *seen > 50_000 || ft.is_symlink() {
                continue;
            }
            if ft.is_dir() {
                #[cfg(windows)]
                if e.metadata().is_ok_and(|m| is_junction_meta(&m)) {
                    continue;
                }
                walk_dir(&e.path(), acc, seen);
            } else if let Ok(meta) = e.metadata() {
                if is_junction_meta(&meta) {
                    continue;
                }
                acc.0 += 1;
                acc.1 += meta.len();
                acc.2 = acc.2.max(meta.modified().ok());
            }
        }
    }
    let mut acc = (0, 0, None);
    if is_staging_copy(p) {
        return acc;
    }
    let Ok(meta) = std::fs::symlink_metadata(p) else {
        return acc;
    };
    let mut seen = 1usize;
    if meta.file_type().is_symlink() || is_junction_meta(&meta) {
        return acc;
    }
    if meta.is_dir() {
        walk_dir(p, &mut acc, &mut seen);
    } else {
        acc.0 += 1;
        acc.1 += meta.len();
        acc.2 = acc.2.max(meta.modified().ok());
    }
    acc
}

/// Copies `from` (a file or a folder) to `to`, links and junctions left out; `budget` is
/// what may still be copied. Returns `Ok(0)` when `from` does not exist.
pub(super) fn copy_tree_if_exists(
    from: &Path,
    to: &Path,
    budget: &mut u64,
    what: &str,
) -> Result<usize, SaveError> {
    if is_staging_copy(from) {
        return Ok(0);
    }
    let meta = match std::fs::symlink_metadata(from) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(io("reading", from, e)),
    };
    copy_tree_inner(from, to, budget, what, 0, false, &meta)
}

/// Copies `from` (a file or a folder) to `to`, links and junctions left out; `budget` is
/// what may still be copied. The files copied.
pub(super) fn copy_tree(
    from: &Path,
    to: &Path,
    budget: &mut u64,
    what: &str,
) -> Result<usize, SaveError> {
    if is_staging_copy(from) {
        return Ok(0);
    }
    let meta = std::fs::symlink_metadata(from).map_err(|e| io("reading", from, e))?;
    copy_tree_inner(from, to, budget, what, 0, false, &meta)
}

/// Like [`copy_tree`], but returns `Ok(None)` when `from` does not exist instead of
/// requiring a separate `exists()` stat before calling.
pub(super) fn copy_tree_if_exists(
    from: &Path,
    to: &Path,
    budget: &mut u64,
    what: &str,
) -> Result<Option<usize>, SaveError> {
    if is_staging_copy(from) {
        return Ok(Some(0));
    }
    match std::fs::symlink_metadata(from) {
        Ok(meta) => copy_tree_inner(from, to, budget, what, 0, false, &meta).map(Some),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io("reading", from, e)),
    }
}

fn copy_tree_inner(
    from: &Path,
    to: &Path,
    budget: &mut u64,
    what: &str,
    depth: usize,
    parent_exists: bool,
    meta: &std::fs::Metadata,
) -> Result<usize, SaveError> {
    if depth > MAX_SAVE_DEPTH {
        return Ok(0);
    }
    if meta.file_type().is_symlink() || is_junction_meta(meta) {
        return Ok(0);
    }
    if meta.is_dir() {
        std::fs::create_dir_all(to).map_err(|e| io("making", to, e))?;
        let mut n = 0;
        for e in std::fs::read_dir(from)
            .map_err(|e| io("reading", from, e))?
            .flatten()
        {
            let name = e.file_name();
            if is_staging_name(&name) {
                continue;
            }
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_symlink() {
                continue;
            }
            let Ok(child_meta) = e.metadata() else {
                continue;
            };
            if is_junction_meta(&child_meta) {
                continue;
            }
            n += copy_tree_inner(
                &e.path(),
                &to.join(name),
                budget,
                what,
                depth + 1,
                true,
                &child_meta,
            )?;
        }
        return Ok(n);
    }
    if meta.len() > *budget {
        return Err(SaveError::TooBig {
            what: what.to_string(),
            mb: MAX_COPY >> 20,
        });
    }
    *budget -= meta.len();
    if !parent_exists && let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent).map_err(|e| io("making", parent, e))?;
    }
    std::fs::copy(from, to).map_err(|e| io("copying", from, e))?;
    Ok(1)
}

#[cfg(windows)]
pub(super) fn is_junction_meta(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const DIR: u32 = 0x10;
    const REPARSE: u32 = 0x400;
    (meta.file_attributes() & (DIR | REPARSE)) == (DIR | REPARSE)
}

#[cfg(not(windows))]
pub(super) fn is_junction_meta(_: &std::fs::Metadata) -> bool {
    false
}

pub(super) fn is_junction(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok_and(|m| is_junction_meta(&m))
}

pub(super) fn remove_any(p: &Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(p) {
        Ok(m) if m.is_dir() && !m.file_type().is_symlink() && !is_junction_meta(&m) => {
            std::fs::remove_dir_all(p)
        }
        Ok(m) if m.is_dir() || is_junction_meta(&m) => std::fs::remove_dir(p),
        Ok(_) => std::fs::remove_file(p),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// Renames entries under `dir` whose names hold one of `from`'s tokens to `to`'s
/// (deepest first). The entries renamed.
pub(super) fn rename_tokens(
    dir: &Path,
    from: &[String],
    to: &[String],
) -> Result<usize, SaveError> {
    rename_tokens_inner(dir, from, to, 0)
}

fn rename_tokens_inner(
    dir: &Path,
    from: &[String],
    to: &[String],
    depth: usize,
) -> Result<usize, SaveError> {
    if depth >= MAX_SAVE_DEPTH {
        return Ok(0);
    }
    let mut n = 0;
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Ok(0);
    };
    for e in entries.flatten() {
        let path = e.path();
        let Ok(t) = e.file_type() else { continue };
        if t.is_symlink() || is_junction(&path) {
            continue;
        }
        if t.is_dir() {
            n += rename_tokens_inner(&path, from, to, depth + 1)?;
        }
        let os_name = e.file_name();
        let name = os_name.to_string_lossy();
        if let Some(new) = layout::remap_name(&name, from, to) {
            let dest = path.with_file_name(&new);
            // On case-insensitive filesystems (Windows), removing `dest` when only case
            // differs would delete `path` itself before the rename. On case-sensitive
            // filesystems, remove any distinct existing `dest` before renaming.
            if name != new.as_str() && (!cfg!(windows) || !name.eq_ignore_ascii_case(&new)) {
                remove_any(&dest).map_err(|e| io("replacing", &dest, e))?;
            }
            std::fs::rename(&path, &dest).map_err(|e| io("renaming", &path, e))?;
            n += 1;
        }
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rename_tokens_replaces_existing_dest() {
        let dir = std::env::temp_dir().join(format!("pp-rename-tokens-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("save_abc.dat");
        let dest = dir.join("save_xyz.dat");
        std::fs::write(&src, b"new").unwrap();
        std::fs::write(&dest, b"old").unwrap();
        let n = rename_tokens(&dir, &["abc".to_string()], &["xyz".to_string()]).unwrap();
        assert_eq!(n, 1);
        assert_eq!(std::fs::read(&dest).unwrap(), b"new");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
