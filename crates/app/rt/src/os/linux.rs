//! Linux/Unix OS helpers (XDG paths, process inspection, FIFO creation, and locale tags).

use std::path::{Path, PathBuf};

/// The user's home folder (`$HOME`).
pub fn home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|h| h.is_absolute())
}

/// An XDG base folder: `$<var>` when it's an absolute path, else `$HOME/<fallback>`.
pub fn xdg_dir(var: &str, fallback: &str) -> Option<PathBuf> {
    std::env::var_os(var)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| home().map(|h| h.join(fallback)))
}

/// Where this run's private files go (control sockets, launcher lock):
/// `$XDG_RUNTIME_DIR/peerparty`, only this user's (mode 0700), made if need be. Without
/// a runtime folder, a folder of this user's own in the temp folder.
pub fn runtime_dir() -> PathBuf {
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute());
    let dir = match base {
        Some(b) => b.join("peerparty"),
        None => std::env::temp_dir().join(format!("peerparty-{}", user_id())),
    };
    make_private_dir(&dir);
    dir
}

fn resolve_shared_frame_dir(
    runtime_dir_env: Option<PathBuf>,
    temp_dir: &Path,
    uid: u32,
) -> PathBuf {
    if let Some(p) = runtime_dir_env.filter(|p| p.is_absolute()) {
        return p;
    }
    let temp_str = temp_dir.to_string_lossy();
    let base = if temp_str == "/run/user" || temp_str.starts_with("/run/user/") {
        Path::new("/tmp")
    } else {
        temp_dir
    };
    base.join(format!("peerparty-{uid}"))
}

/// Container-safe runtime directory for `FileMmap` files shared between the native Linux
/// host and Windows hooks running inside Proton's `SteamLinuxRuntime_sniper` /
/// `pressure-vessel` sandbox (`overlay`, `input_shm`, `frame_ring`, `pixels`).
///
/// `pressure-vessel` selectively filters `/run/user/$UID` (`$XDG_RUNTIME_DIR`) and
/// refuses to bind-mount `$TMPDIR` when it points under `/run/user/` (e.g. Snap Steam
/// or custom session `TMPDIR`), whereas `/tmp` (and `$HOME`) are consistently visible.
/// `PEERPARTY_RUNTIME_DIR` overrides this path if set.
pub fn shared_frame_dir() -> PathBuf {
    let dir = resolve_shared_frame_dir(
        std::env::var_os(peerparty_protocol::env::RUNTIME_DIR).map(PathBuf::from),
        &std::env::temp_dir(),
        user_id(),
    );
    make_private_dir(&dir);
    dir
}

/// The user's numeric id (0 off Unix, where nothing asks).
pub fn user_id() -> u32 {
    #[cfg(unix)]
    {
        // SAFETY: `getuid` has no preconditions and cannot fail.
        unsafe { libc::getuid() }
    }
    #[cfg(not(unix))]
    {
        0
    }
}

/// The process's effective numeric user id (0 off Unix).
pub fn effective_user_id() -> u32 {
    #[cfg(unix)]
    {
        // SAFETY: `geteuid` has no preconditions and cannot fail.
        unsafe { libc::geteuid() }
    }
    #[cfg(not(unix))]
    {
        0
    }
}

/// Creates a named pipe (FIFO) at `path` with permissions `mode`.
#[cfg(unix)]
pub fn make_fifo(path: &Path, mode: libc::mode_t) -> std::io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let c_path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "NUL in FIFO path"))?;
    // SAFETY: `c_path` is a valid NUL-terminated string for the duration of the call.
    let rc = unsafe { libc::mkfifo(c_path.as_ptr(), mode) };
    if rc == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// Makes `dir` (mode 0700 on Unix), and takes back a folder of that name another user
/// left open to everyone: only this user's processes may reach what goes in it.
fn make_private_dir(dir: &Path) {
    let _ = std::fs::create_dir_all(dir);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
}

/// The program process `pid` runs (`/proc/<pid>/exe`).
pub fn process_exe(pid: u32) -> Option<PathBuf> {
    std::fs::read_link(format!("/proc/{pid}/exe")).ok()
}

/// Every running process's id (`/proc`).
pub fn processes() -> Vec<u32> {
    std::fs::read_dir("/proc")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.parse().ok())
        .collect()
}

/// PeerParty's default data directory on Linux (`~/.local/share/peerparty`).
pub fn usual_data_dir() -> PathBuf {
    xdg_dir("XDG_DATA_HOME", ".local/share")
        .unwrap_or_else(std::env::temp_dir)
        .join("peerparty")
}

/// The game folder the window starts with: `~/Games`, where Heroic and Lutris put
/// games too.
pub fn default_games_dir() -> PathBuf {
    home().unwrap_or_else(|| PathBuf::from("/")).join("Games")
}

/// The user's languages from the usual locale variables ("de_DE.UTF-8" reads as "de-DE").
pub fn languages() -> Vec<String> {
    ["LC_ALL", "LC_MESSAGES", "LANG", "LANGUAGE"]
        .iter()
        .filter_map(|v| std::env::var(v).ok())
        .flat_map(|v| {
            v.split(':')
                .map(|s| {
                    s.split(['.', '@'])
                        .next()
                        .unwrap_or_default()
                        .replace('_', "-")
                })
                .collect::<Vec<_>>()
        })
        .filter(|s| !s.is_empty() && s != "C" && s != "POSIX")
        .collect()
}

/// The current user's login name from `$USER` or `$LOGNAME`.
pub fn user_name() -> String {
    std::env::var("USER")
        .or_else(|_| std::env::var("LOGNAME"))
        .unwrap_or_default()
}

/// Where PeerParty's logs go (the hook's too, through Wine's drive Z:).
/// Stored under PeerParty's persistent data directory (`~/.local/share/peerparty/logs`)
/// rather than `/tmp` (which is RAM-backed tmpfs on SteamOS and wiped on reboot).
pub fn logs_dir() -> PathBuf {
    super::data_dir().join("logs")
}

/// Returns `cmd` unchanged on Unix (no console window flag is needed).
pub fn quiet(cmd: &mut std::process::Command) -> &mut std::process::Command {
    cmd
}

/// Returns the current local wall-clock time as `[year, month, day, hour, minute, second]`.
#[cfg(unix)]
pub fn local_time() -> [u16; 6] {
    // SAFETY: Passing null to `libc::time` simply returns the current epoch time.
    let now = unsafe { libc::time(std::ptr::null_mut()) };
    // SAFETY: `libc::tm` is a plain-old-data C struct initialized by `localtime_r` below.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: `now` and `tm` are valid aligned pointers for the duration of the call.
    let tm_ptr = unsafe { libc::localtime_r(&now, &mut tm) };
    if tm_ptr.is_null() {
        return [1970, 1, 1, 0, 0, 0];
    }
    let n = |v: libc::c_int| v.clamp(0, i32::from(u16::MAX)) as u16;
    [
        n(tm.tm_year + 1900),
        n(tm.tm_mon + 1),
        n(tm.tm_mday),
        n(tm.tm_hour),
        n(tm.tm_min),
        n(tm.tm_sec),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xdg_folders_fall_back_to_home() {
        let got = xdg_dir("PEERPARTY_TEST_UNSET_XDG", ".local/share");
        if let Some(h) = home() {
            assert_eq!(got, Some(h.join(".local/share")));
        }
    }

    #[test]
    fn shared_frame_dir_avoids_run_user_tmpdir_and_honors_override() {
        assert_eq!(
            resolve_shared_frame_dir(None, Path::new("/run/user/1000"), 1000),
            Path::new("/tmp").join("peerparty-1000")
        );
        assert_eq!(
            resolve_shared_frame_dir(None, Path::new("/run/user/1000/snap.steam"), 1000),
            Path::new("/tmp").join("peerparty-1000")
        );
        assert_eq!(
            resolve_shared_frame_dir(None, Path::new("/tmp"), 1000),
            Path::new("/tmp").join("peerparty-1000")
        );
        #[cfg(unix)]
        assert_eq!(
            resolve_shared_frame_dir(
                Some(PathBuf::from("/mnt/fast/peerparty-rt")),
                Path::new("/run/user/1000"),
                1000
            ),
            PathBuf::from("/mnt/fast/peerparty-rt")
        );
        assert_eq!(
            resolve_shared_frame_dir(
                Some(PathBuf::from("relative/rt")),
                Path::new("/run/user/1000"),
                1000
            ),
            Path::new("/tmp").join("peerparty-1000")
        );
    }
}
