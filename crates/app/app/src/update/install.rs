//! Replacing the running PeerParty binary with a verified update and cleaning up `.old`.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering as AtomicOrdering;
use std::time::{Duration, SystemTime};

use peerparty_rt::t;

use super::state::{
    DOWNLOAD_GEN, Release, Status, UpdateError, cancel_active_download, set, state, verify,
};

/// Cancels an in-flight download or discards a staged update, returning to [`Status::Available`].
pub fn cancel() {
    cancel_active_download();
    let ready_path = {
        let mut guard = state().lock();
        DOWNLOAD_GEN.fetch_add(1, AtomicOrdering::SeqCst);
        match guard.take() {
            Some(Status::Downloading(r, ..)) => {
                *guard = Some(Status::Available(r));
                None
            }
            Some(Status::Ready(r, path)) => {
                *guard = Some(Status::Available(r));
                Some(path)
            }
            other => {
                *guard = other;
                None
            }
        }
    };
    if let Some(path) = ready_path {
        let _ = std::fs::remove_file(path);
    }
}

/// Puts the downloaded `file` in place of the running binary and starts it. On success the
/// window closes; on failure everything is as it was and [`Status`] says why.
pub fn install(r: Release, file: PathBuf) -> bool {
    if !matches!(status_snapshot(), Some(Status::Ready(..))) {
        return false;
    }
    if other_copies().is_some() {
        let mut guard = state().lock();
        if matches!(*guard, Some(Status::Ready(..))) {
            *guard = Some(Status::Failed(t!(
                "update.install_failed",
                why = t!("update.err_games")
            )));
        }
        return false;
    }
    {
        let mut guard = state().lock();
        if !matches!(*guard, Some(Status::Ready(..))) {
            return false;
        }
        *guard = Some(Status::Restarting);
    }
    match swap_in(&r, &file) {
        Ok(()) => true,
        Err(e) => {
            set(Status::Failed(t!("update.install_failed", why = e)));
            false
        }
    }
}

fn status_snapshot() -> Option<Status> {
    state().lock().clone()
}

#[cfg(not(target_os = "linux"))]
fn swap_in(r: &Release, file: &Path) -> Result<(), UpdateError> {
    // Checked again: the file may have changed since it was found.
    verify(r, file)?;
    let exe = std::env::current_exe().map_err(|e| UpdateError(e.to_string()))?;
    let old = old_path(&exe);
    let _ = std::fs::remove_file(&old);
    let cant = |e: std::io::Error| {
        UpdateError(t!(
            "update.err_replace",
            folder = exe.parent().unwrap_or(Path::new("")).display(),
            error = e,
            file = file.display()
        ))
    };
    let staged = peerparty_rt::store::unique_tmp_path(&exe);
    let copy_res = (|| -> std::io::Result<()> {
        let mut src = std::fs::File::open(file)?;
        let mut dst = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&staged)?;
        std::io::copy(&mut src, &mut dst)?;
        dst.sync_all()?;
        Ok(())
    })();
    if let Err(e) = copy_res {
        let _ = std::fs::remove_file(&staged);
        return Err(cant(e));
    }
    // The staged copy must be the checked file, byte for byte.
    if verify(r, &staged).is_err() {
        let _ = std::fs::remove_file(&staged);
        return Err(UpdateError(t!("update.err_copy").into()));
    }
    std::fs::rename(&exe, &old).map_err(|e| {
        let _ = std::fs::remove_file(&staged);
        cant(e)
    })?;
    let back = || -> Option<String> {
        let _ = std::fs::remove_file(&exe);
        if let Err(re) = std::fs::rename(&old, &exe) {
            let rollback = format!(
                "rollback of {} from {} failed: {re}",
                exe.display(),
                old.display()
            );
            peerparty_rt::logging::shell_note(&format!("update: {rollback}"));
            return Some(rollback);
        }
        None
    };
    if let Err(e) = std::fs::rename(&staged, &exe) {
        let _ = std::fs::remove_file(&staged);
        let err = cant(e);
        return Err(match back() {
            Some(rollback) => UpdateError(format!("{err}; {rollback}")),
            None => err,
        });
    }
    if let Err(e) = std::process::Command::new(&exe).arg("--updated").spawn() {
        let err = t!("update.err_start", error = e);
        return Err(UpdateError(match back() {
            Some(rollback) => format!("{err}; {rollback}"),
            None => err,
        }));
    }
    // Remove the temporary staging file once the new binary has started.
    let _ = std::fs::remove_file(file);
    Ok(())
}

#[cfg(target_os = "linux")]
pub(super) fn linux_install_target() -> Result<PathBuf, UpdateError> {
    if let Some(appimage) = std::env::var_os("APPIMAGE")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
    {
        return Ok(appimage);
    }
    std::env::current_exe().map_err(|e| UpdateError(e.to_string()))
}

#[cfg(target_os = "linux")]
pub(super) fn remove_old_file(old: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(old) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

#[cfg(target_os = "linux")]
pub(super) fn copy_target_no_follow(target: &Path, old: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;

    let mut src = std::fs::File::open(target)?;
    let mut dst = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o755)
        .open(old)?;
    if let Err(e) = std::io::copy(&mut src, &mut dst).and_then(|_| dst.sync_all()) {
        let _ = std::fs::remove_file(old);
        return Err(e);
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn swap_in(r: &Release, file: &Path) -> Result<(), UpdateError> {
    use std::os::unix::fs::OpenOptionsExt;

    verify(r, file)?;
    let target = linux_install_target()?;
    let dir = target
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .ok_or_else(|| UpdateError("cannot resolve install directory".to_string()))?;
    let cant = |e: std::io::Error| {
        UpdateError(t!(
            "update.err_replace",
            folder = dir.display(),
            error = e,
            file = file.display()
        ))
    };

    let staged = peerparty_rt::store::unique_tmp_path(&target);
    let copy_res = (|| -> std::io::Result<()> {
        let mut src = std::fs::File::open(file)?;
        let mut dst = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o755)
            .open(&staged)?;
        std::io::copy(&mut src, &mut dst)?;
        dst.sync_all()?;
        Ok(())
    })();
    if let Err(e) = copy_res {
        let _ = std::fs::remove_file(&staged);
        return Err(cant(e));
    }
    if verify(r, &staged).is_err() {
        let _ = std::fs::remove_file(&staged);
        return Err(UpdateError(t!("update.err_copy").into()));
    }
    let old = old_path(&target);
    if let Err(e) = remove_old_file(&old) {
        let _ = std::fs::remove_file(&staged);
        return Err(cant(e));
    }
    if let Err(e) =
        std::fs::hard_link(&target, &old).or_else(|_| copy_target_no_follow(&target, &old))
    {
        let _ = std::fs::remove_file(&staged);
        return Err(cant(e));
    }
    if let Err(e) = std::fs::rename(&staged, &target) {
        let _ = std::fs::remove_file(&staged);
        let _ = std::fs::remove_file(&old);
        return Err(cant(e));
    }
    if let Err(e) = std::process::Command::new(&target).arg("--updated").spawn() {
        let msg = if let Err(re) = std::fs::rename(&old, &target) {
            let rollback = format!(
                "rollback of {} from {} failed: {re}",
                target.display(),
                old.display()
            );
            peerparty_rt::logging::shell_note(&format!("update: {rollback}"));
            format!("{}; {rollback}", t!("update.err_start", error = e))
        } else {
            t!("update.err_start", error = e)
        };
        return Err(UpdateError(msg));
    }
    let _ = std::fs::remove_file(file);
    Ok(())
}

pub(super) fn old_path(exe: &Path) -> PathBuf {
    let mut name = exe.file_name().unwrap_or_default().to_os_string();
    name.push(".old");
    exe.with_file_name(name)
}

/// Grace window before deleting a `peerparty-update-*.tmp` file whose PID cannot be
/// parsed, avoiding races with active downloads from ambiguous or legacy filenames.
const STAGING_GRACE_WINDOW: Duration = Duration::from_secs(60 * 60);

/// Extracts the owning process ID from a staging filename shaped like
/// `peerparty-update-<pid>-<gen>.tmp` (matching `update.rs`).
pub(super) fn staging_pid(name: &str) -> Option<u32> {
    let rest = name
        .strip_prefix("peerparty-update-")?
        .strip_suffix(".tmp")?;
    let (pid_str, gen_str) = rest.split_once('-')?;
    if pid_str.is_empty() || gen_str.is_empty() || !gen_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    pid_str.parse::<u32>().ok().filter(|&pid| pid > 0)
}

fn pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    if pid == std::process::id() {
        return true;
    }
    peerparty_rt::os::process_exe(pid).is_some()
}

pub(super) fn clean_up_staging_in(dir: &Path, now: SystemTime, is_pid_alive: impl Fn(u32) -> bool) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let s = name.to_string_lossy();
        if !s.starts_with("peerparty-update-") || !s.ends_with(".tmp") {
            continue;
        }
        let remove = if let Some(pid) = staging_pid(&s) {
            !is_pid_alive(pid)
        } else {
            entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|m| now.duration_since(m).ok())
                .is_some_and(|age| age >= STAGING_GRACE_WINDOW)
        };
        if remove {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// The binary an update replaced: deleted once nothing runs from it (the old window may
/// still be closing; a game started from it keeps it until the game ends, and then the
/// next start deletes it).
pub fn clean_up() {
    // Sweep any leftover staged update downloads from prior runs without deleting
    // active staging files belonging to another live instance.
    let data_dir = crate::platform::data_dir();
    clean_up_staging_in(&data_dir, SystemTime::now(), pid_alive);
    #[cfg(target_os = "linux")]
    let Ok(exe) = linux_install_target() else {
        return;
    };
    #[cfg(not(target_os = "linux"))]
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let old = old_path(&exe);
    if !old.exists() {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("peerparty-update-cleanup".into())
        .spawn(move || {
            for _ in 0..30 {
                if std::fs::remove_file(&old).is_ok() || !old.exists() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(500));
            }
        });
}

/// Other running copies of this binary (games started from here, from a game library or
/// from a .bat), if any.
pub fn other_copies() -> Option<usize> {
    let me = std::env::current_exe().ok()?;
    let n = crate::platform::copies_running(&me);
    (n > 0).then_some(n)
}
