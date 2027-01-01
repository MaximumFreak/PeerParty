//! File-tree copying, backup rotation, and atomic store writes for `saves`.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use crate::log;

use super::state::STATE;

/// Marker error returned when a bounded save copy exceeds `max_bytes`.
#[derive(Debug)]
struct OverLimit;

impl std::fmt::Display for OverLimit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("save exceeds copy size limit")
    }
}

impl std::error::Error for OverLimit {}

/// Returns `true` when `err` came from exceeding the byte budget in a bounded copy.
pub(super) fn is_over_limit(err: &std::io::Error) -> bool {
    err.get_ref().is_some_and(|r| r.is::<OverLimit>())
}

/// Copies what is newer under `from` to `to`. A link or junction (including `from`
/// itself) is left out: following one would copy what `size_of_tree` didn't count, and
/// one pointing back up would never end.
#[cfg(test)]
pub(super) fn copy_newer(from: &Path, to: &Path) -> std::io::Result<usize> {
    copy_newer_inner(from, to, None, None, true)
}

fn copy_newer_inner(
    from: &Path,
    to: &Path,
    mut remaining: Option<&mut u64>,
    known_meta: Option<std::fs::Metadata>,
    ensure_parent: bool,
) -> std::io::Result<usize> {
    let meta = match known_meta {
        Some(m) => m,
        None => std::fs::symlink_metadata(from)?,
    };
    if meta.file_type().is_symlink() {
        log!("saves: {} is a link; not copied", from.display());
        return Ok(0);
    }
    if meta.is_dir() {
        std::fs::create_dir_all(to)?;
        let mut n = 0;
        for entry in std::fs::read_dir(from)? {
            let entry = entry?;
            let entry_path = entry.path();
            let entry_meta = std::fs::symlink_metadata(&entry_path)?;
            if entry_meta.file_type().is_symlink() {
                log!("saves: {} is a link; not copied", entry_path.display());
                continue;
            }
            n += copy_newer_inner(
                &entry_path,
                &to.join(entry.file_name()),
                remaining.as_deref_mut(),
                Some(entry_meta),
                false,
            )?;
        }
        return Ok(n);
    }
    let newer = match std::fs::metadata(to) {
        Ok(dest) => match (meta.modified(), dest.modified()) {
            (Ok(a), Ok(b)) => a > b || (a == b && meta.len() != dest.len()),
            (Ok(_), Err(_)) => true,
            (Err(_), _) => false,
        },
        Err(_) => true,
    };
    if !newer {
        return Ok(0);
    }
    if let Some(rem) = remaining {
        let len = meta.len();
        if len > *rem {
            return Err(std::io::Error::other(OverLimit));
        }
        *rem -= len;
    }
    if ensure_parent && let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::copy(from, to)?;
    Ok(1)
}

/// Bytes under `p`, stopping once past `cap`. Skips symlinks/junctions (including `p`
/// itself), matching `copy_newer`.
#[cfg(test)]
pub(super) fn size_of_tree(p: &Path, cap: u64) -> u64 {
    fn walk(p: &Path, cap: u64) -> u64 {
        let Ok(meta) = std::fs::symlink_metadata(p) else {
            return 0;
        };
        if meta.file_type().is_symlink() {
            return 0;
        }
        if !meta.is_dir() {
            return meta.len();
        }
        let mut total = 0;
        for entry in std::fs::read_dir(p).into_iter().flatten().flatten() {
            total += walk(&entry.path(), cap.saturating_sub(total));
            if total > cap {
                break;
            }
        }
        total
    }
    walk(p, cap)
}

/// Copies `from` to `to`, which doesn't exist: into a temporary name beside it first, so
/// a copy cut short (the game closed mid-way) never passes for a finished one.
pub(super) fn copy_fresh(from: &Path, to: &Path) -> std::io::Result<usize> {
    copy_fresh_inner(from, to, None)
}

/// As [`copy_fresh`], aborting cleanly and removing the staged copy if the copied bytes
/// exceed `max_bytes`.
pub(super) fn copy_fresh_bounded(from: &Path, to: &Path, max_bytes: u64) -> std::io::Result<usize> {
    copy_fresh_inner(from, to, Some(max_bytes))
}

fn copy_fresh_inner(from: &Path, to: &Path, max_bytes: Option<u64>) -> std::io::Result<usize> {
    let (tmp, n) = stage_copy(from, to, max_bytes)?;
    if let Err(e) = std::fs::rename(&tmp, to) {
        drop_staged(&tmp);
        return Err(e);
    }
    Ok(n)
}

/// All of `from` copied to `<to>.peerparty-copy`, for a rename onto `to` once it's
/// whole: (that path, the files copied).
fn stage_copy(from: &Path, to: &Path, max_bytes: Option<u64>) -> std::io::Result<(PathBuf, usize)> {
    let mut tmp = to.as_os_str().to_owned();
    tmp.push(".peerparty-copy");
    let tmp = PathBuf::from(tmp);
    remove_staged(&tmp)?;
    let mut remaining = max_bytes;
    match copy_newer_inner(from, &tmp, remaining.as_mut(), None, true) {
        Ok(n) => Ok((tmp, n)),
        Err(e) => {
            drop_staged(&tmp);
            Err(e)
        }
    }
}

fn remove_entry(p: &Path, clear_readonly: bool) -> std::io::Result<()> {
    match std::fs::symlink_metadata(p) {
        Ok(m) if m.is_dir() => std::fs::remove_dir_all(p),
        // A link to a folder (a junction too) goes as a folder; what it points to stays.
        Ok(m) if m.is_symlink() && std::fs::metadata(p).is_ok_and(|t| t.is_dir()) => {
            std::fs::remove_dir(p)
        }
        Ok(_) if clear_readonly => remove_staged_file(p),
        Ok(_) => std::fs::remove_file(p),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

fn remove_staged(p: &Path) -> std::io::Result<()> {
    remove_entry(p, true)
}

#[expect(
    clippy::permissions_set_readonly_false,
    reason = "Windows-only staged file removal clears read-only attribute before retry"
)]
fn remove_staged_file(p: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(p) {
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            if let Ok(meta) = std::fs::symlink_metadata(p) {
                let mut perms = meta.permissions();
                if perms.readonly() {
                    perms.set_readonly(false);
                    let _ = std::fs::set_permissions(p, perms);
                    return std::fs::remove_file(p);
                }
            }
            Err(e)
        }
        other => other,
    }
}

fn drop_staged(tmp: &Path) {
    let _ = remove_staged(tmp);
}

/// How many of a save's earlier versions `replace` keeps beside it.
const BACKUPS: usize = 3;

/// `<save>.peerparty-before`, then `-2`, `-3`: the save `replace` moved aside, newest
/// first.
fn backup_name(save: &Path, n: usize) -> PathBuf {
    let mut name = save.as_os_str().to_owned();
    if n <= 1 {
        name.push(".peerparty-before");
    } else {
        name.push(format!(".peerparty-before-{n}"));
    }
    PathBuf::from(name)
}

pub(super) fn remove_any(p: &Path) -> std::io::Result<()> {
    remove_entry(p, false)
}

/// `--copy-saves`: `to` becomes a copy of all of `from`. What was at `to` is moved
/// aside first (`backup_name`, the older backups shifted along and the oldest dropped);
/// if it can't be, nothing is copied and `to` stays as it was. Returns the files copied
/// and the backup made, if there was anything to back up.
#[cfg(test)]
pub(super) fn replace(from: &Path, to: &Path) -> std::io::Result<(usize, Option<PathBuf>)> {
    replace_inner(from, to, None)
}

/// As `replace`, aborting cleanly and dropping the staged copy before touching `to` or
/// its backups if the copied bytes exceed `max_bytes`.
pub(super) fn replace_bounded(
    from: &Path,
    to: &Path,
    max_bytes: u64,
) -> std::io::Result<(usize, Option<PathBuf>)> {
    replace_inner(from, to, Some(max_bytes))
}

fn replace_inner(
    from: &Path,
    to: &Path,
    max_bytes: Option<u64>,
) -> std::io::Result<(usize, Option<PathBuf>)> {
    // The copy is made whole first: one that fails (a full disk, a locked file) leaves
    // the save and its backups as they were, none shifted along or dropped.
    let (tmp, n) = stage_copy(from, to, max_bytes)?;
    let mut backup = None;
    if std::fs::symlink_metadata(to).is_ok() {
        let rotate = || -> std::io::Result<PathBuf> {
            remove_any(&backup_name(to, BACKUPS))?;
            for n in (1..BACKUPS).rev() {
                let older = backup_name(to, n);
                if std::fs::symlink_metadata(&older).is_ok() {
                    std::fs::rename(&older, backup_name(to, n + 1))?;
                }
            }
            let first = backup_name(to, 1);
            std::fs::rename(to, &first)?;
            Ok(first)
        };
        match rotate() {
            Ok(first) => backup = Some(first),
            Err(e) => {
                drop_staged(&tmp);
                return Err(e);
            }
        }
    }
    if let Err(e) = std::fs::rename(&tmp, to) {
        // What was there goes back.
        drop_staged(&tmp);
        if let Some(b) = &backup {
            let _ = remove_any(to);
            let _ = std::fs::rename(b, to);
        }
        return Err(e);
    }
    Ok((n, backup))
}

/// Whether a root `sources_of` found can be a save to copy. Not a device path (a named
/// pipe can carry an id, and even looking at one opens it), not Steam's own folder for
/// an account (`userdata\<account id>`: every game's cloud files and settings, not
/// this game's save), not PeerParty's own peer board or identity slots (a copy's
/// `.peer` file carries its hex peer id), and not under the temp folder.
pub(super) fn worth_copying(root: &str, temp: Option<&str>) -> bool {
    let mut lower = root.replace('/', "\\");
    lower.make_ascii_lowercase();
    if lower.starts_with(r"\\.\")
        || lower.starts_with(r"\\?\globalroot")
        || lower.starts_with(r"\\?\pipe\")
        || lower.starts_with(r"\\?\unc\.\")
    {
        return false;
    }
    let trimmed = lower.trim_end_matches('\\');
    if trimmed.rsplit('\\').nth(1) == Some("userdata") {
        return false;
    }
    let mut prev: Option<&str> = None;
    for part in trimmed.split('\\') {
        if prev == Some("peerparty") && (part == "peers" || part == "identity") {
            return false;
        }
        prev = Some(part);
    }
    let temp = temp
        .map(|t| {
            let mut s = t.replace('/', "\\");
            s.make_ascii_lowercase();
            s.truncate(s.trim_end_matches('\\').len());
            s
        })
        .filter(|t| !t.is_empty());
    !temp.is_some_and(|t| {
        lower
            .strip_prefix(&t)
            .is_some_and(|rest| rest.starts_with('\\'))
    })
}

pub(super) fn is_empty_dir(p: &Path) -> bool {
    std::fs::read_dir(p).is_ok_and(|mut d| d.next().is_none())
}

/// A store file that is there but can't be read as one (damaged, or not ours) is moved
/// aside to `<name>.unreadable-<seconds>`, so the empty store that replaces it doesn't
/// overwrite what may still be recovered by hand. Logged with `what`.
pub fn set_aside_unreadable(path: &Path, what: &str) {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".unreadable-{secs}"));
    let aside = path.with_file_name(name);
    match std::fs::rename(path, &aside) {
        Ok(()) => log!(
            "{what}: {} couldn't be read; kept as {} and started empty",
            path.display(),
            aside.display()
        ),
        Err(e) => log!(
            "{what}: {} couldn't be read, nor moved aside ({e})",
            path.display()
        ),
    }
}

/// Writes a whole file (a save store) so that a crash, a power cut or a full disk
/// mid-write leaves the old one whole: the data goes to a file in a `.peerparty-writing`
/// folder beside it, is flushed to the disk, then takes the old one's place in one step
/// (a rename within the volume). Listings of the store see files only, not that folder.
pub fn write_whole(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let dir = path.parent().ok_or(std::io::ErrorKind::InvalidInput)?;
    let name = path.file_name().ok_or(std::io::ErrorKind::InvalidInput)?;
    let work = dir.join(".peerparty-writing");
    std::fs::create_dir_all(&work)?;
    let mut tmp_name = std::ffi::OsString::from(format!(
        "{}-{}-",
        std::process::id(),
        STATE.write_next.fetch_add(1, Ordering::Relaxed)
    ));
    tmp_name.push(name);
    let tmp = work.join(tmp_name);
    let written = std::fs::File::create(&tmp).and_then(|mut f| {
        f.write_all(data)?;
        f.sync_all()
    });
    let done = written.and_then(|()| std::fs::rename(&tmp, path));
    if done.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    let _ = std::fs::remove_dir(&work);
    done
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worth_copying_rejects_userdata_and_peerparty_paths() {
        assert!(!worth_copying(r"C:\Steam\userdata\12345\", None));
        assert!(!worth_copying(r"userdata\12345", None));
        assert!(!worth_copying(r"C:\App\PeerParty\Peers\abc", None));
        assert!(!worth_copying(r"C:\App\peerparty\identity\key", None));
        assert!(worth_copying(r"userdata", None));
        assert!(worth_copying(r"C:\PeerParty\Other\Peers\abc", None));
        assert!(worth_copying("", None));
        assert!(worth_copying(r"C:\Games\SaveData", Some(r"C:\Temp")));
        assert!(!worth_copying(r"C:\Temp\sub\save", Some(r"C:\Temp\")));
    }

    #[cfg(unix)]
    #[test]
    fn copy_newer_skips_root_symlink() {
        let base = std::env::temp_dir().join(format!("peerparty-copy-sym-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let target = base.join("target.dat");
        std::fs::write(&target, b"target-data").unwrap();
        let link = base.join("link.dat");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let dest = base.join("dest.dat");
        assert_eq!(copy_newer(&link, &dest).unwrap(), 0);
        assert_eq!(size_of_tree(&link, u64::MAX), 0);
        assert!(!dest.exists());
        let _ = std::fs::remove_dir_all(&base);
    }
}
