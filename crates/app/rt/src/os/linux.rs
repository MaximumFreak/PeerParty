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

#[cfg(unix)]
fn is_owned_private_dir(path: &Path, uid: u32) -> bool {
    use std::os::unix::fs::MetadataExt;
    path.is_absolute()
        && std::fs::symlink_metadata(path)
            .is_ok_and(|m| m.file_type().is_dir() && m.uid() == uid && (m.mode() & 0o077) == 0)
}

/// Resolves the user's existing tmpfs runtime directory (`$XDG_RUNTIME_DIR`, or
/// `/run/user/<euid>` if it exists as a private directory owned by the effective user).
#[cfg(unix)]
pub fn existing_runtime_dir() -> Option<PathBuf> {
    let uid = effective_user_id();
    if let Some(v) = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        let p = PathBuf::from(v);
        if is_owned_private_dir(&p, uid) {
            return Some(p);
        }
    }
    let p = PathBuf::from(format!("/run/user/{uid}"));
    is_owned_private_dir(&p, uid).then_some(p)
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
    make_private_dir(&dir)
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
    make_private_dir(&dir)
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

/// Ensures `dir` exists as a private directory (mode 0700 on Unix) owned by this user.
/// Rejects pre-existing symlinks, non-directories, or directories owned by another user,
/// falling back to a unique private sibling directory (`peerparty-<uid>-<pid>-<counter>`)
/// that is cached per requested path for the lifetime of the process.
fn make_private_dir(dir: &Path) -> PathBuf {
    #[cfg(unix)]
    {
        use std::collections::HashMap;
        use std::io::ErrorKind;
        use std::os::unix::fs::DirBuilderExt;
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::sync::{Mutex, OnceLock};

        if ensure_owned_private_dir(dir) {
            return dir.to_path_buf();
        }
        static FALLBACK_DIRS: OnceLock<Mutex<HashMap<PathBuf, PathBuf>>> = OnceLock::new();
        static FALLBACK_COUNTER: AtomicU64 = AtomicU64::new(0);
        let cache = FALLBACK_DIRS.get_or_init(|| Mutex::new(HashMap::new()));
        let cached = cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(dir)
            .cloned();
        if let Some(prev) = cached
            && ensure_owned_private_dir(&prev)
        {
            return prev;
        }
        let uid = user_id();
        let pid = std::process::id();
        let temp_dir = std::env::temp_dir();
        let mut bases = Vec::with_capacity(2);
        if let Some(parent) = dir.parent()
            && !parent.as_os_str().is_empty()
        {
            bases.push(parent.to_path_buf());
        }
        if bases.first().map(PathBuf::as_path) != Some(temp_dir.as_path()) {
            bases.push(temp_dir);
        }
        let mut last = dir.to_path_buf();
        for base in bases {
            for _ in 0..64 {
                let n = FALLBACK_COUNTER.fetch_add(1, Ordering::Relaxed);
                let candidate = base.join(format!("peerparty-{uid}-{pid}-{n}"));
                last = candidate.clone();
                match std::fs::DirBuilder::new().mode(0o700).create(&candidate) {
                    Ok(()) => {
                        if ensure_owned_private_dir(&candidate) {
                            cache
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .insert(dir.to_path_buf(), candidate.clone());
                            return candidate;
                        }
                        let _ = std::fs::remove_dir(&candidate);
                    }
                    Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                    Err(_) => break,
                }
            }
        }
        last
    }
    #[cfg(not(unix))]
    {
        let _ = std::fs::create_dir_all(dir);
        dir.to_path_buf()
    }
}

#[cfg(unix)]
fn ensure_owned_private_dir(dir: &Path) -> bool {
    use std::ffi::CString;
    use std::io::ErrorKind;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::DirBuilderExt;

    match std::fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
        Err(e) if e.kind() == ErrorKind::NotFound => {
            let Some(parent) = dir.parent() else {
                return false;
            };
            if std::fs::create_dir_all(parent).is_err() {
                return false;
            }
            match std::fs::DirBuilder::new().mode(0o700).create(dir) {
                Ok(()) => {}
                Err(e2) if e2.kind() == ErrorKind::AlreadyExists => {}
                Err(_) => return false,
            }
        }
        Err(_) => return false,
    }
    let Ok(c_path) = CString::new(dir.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `c_path` is a valid NUL-terminated string; `O_DIRECTORY | O_NOFOLLOW`
    // ensures we never follow a symlink swapped in after `create`.
    let fd = unsafe {
        libc::open(
            c_path.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return false;
    }
    // SAFETY: `libc::stat` is plain-old-data and populated by `fstat` on success.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `fd` is an open directory descriptor and `st` is valid writable storage.
    let ok = unsafe { libc::fstat(fd, &mut st) } == 0
        && (st.st_mode & libc::S_IFMT) == libc::S_IFDIR
        && st.st_uid == user_id()
        && unsafe { libc::fchmod(fd, 0o700) } == 0;
    // SAFETY: `fd` is owned solely by this function and closed once.
    unsafe { libc::close(fd) };
    ok
}

/// The program process `pid` runs (`/proc/<pid>/exe`).
pub fn process_exe(pid: u32) -> Option<PathBuf> {
    std::fs::read_link(format!("/proc/{pid}/exe")).ok()
}

/// Parses the parent PID (`ppid`, field 4) from a Linux `/proc/<pid>/stat` line, handling
/// process names that contain spaces or nested parentheses.
pub fn parse_proc_ppid(stat: &str) -> Option<u32> {
    let after_comm = stat.rsplit_once(')')?.1;
    after_comm
        .split_whitespace()
        .nth(1)?
        .parse::<u32>()
        .ok()
        .filter(|&p| p > 0)
}

/// Parses process `starttime` (field 22 of `/proc/<pid>/stat`, 19th token after `)`).
pub fn parse_proc_starttime(stat: &str) -> Option<u64> {
    let after_comm = stat.rsplit_once(')')?.1;
    after_comm.split_whitespace().nth(19)?.parse::<u64>().ok()
}

/// Sends `sig` to any live Linux descendant processes of `root_pid` discovered via `/proc`,
/// verifying each descendant's `/proc/<pid>/stat` `starttime` before signaling to prevent
/// PID-reuse races.
#[cfg(target_os = "linux")]
pub fn signal_descendants(root_pid: u32, sig: libc::c_int) {
    let self_pid = std::process::id();
    let Ok(rd) = std::fs::read_dir("/proc") else {
        return;
    };
    let mut children: std::collections::HashMap<u32, Vec<u32>> = std::collections::HashMap::new();
    let mut start_times: std::collections::HashMap<u32, u64> = std::collections::HashMap::new();
    for entry in rd.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        if pid <= 1 || pid == self_pid {
            continue;
        }
        if let Ok(stat) = std::fs::read_to_string(entry.path().join("stat"))
            && let Some(ppid) = parse_proc_ppid(&stat)
        {
            children.entry(ppid).or_default().push(pid);
            if let Some(starttime) = parse_proc_starttime(&stat) {
                start_times.insert(pid, starttime);
            }
        }
    }
    for k in collect_descendants(root_pid, self_pid, &children) {
        let Ok(k_pid) = libc::pid_t::try_from(k) else {
            continue;
        };
        let Some(&expected_start) = start_times.get(&k) else {
            continue;
        };
        let Ok(cur_stat) = std::fs::read_to_string(format!("/proc/{k}/stat")) else {
            continue;
        };
        if parse_proc_starttime(&cur_stat) != Some(expected_start) {
            continue;
        }
        // SAFETY: `k_pid` is a positive descendant PID (> 1, != `self_pid`) fitting in
        // `libc::pid_t` whose `/proc/<pid>/stat` starttime still matches the initial scan.
        unsafe { libc::kill(k_pid, sig) };
    }
}

/// Collects all descendant PIDs of `root_pid` from a `ppid -> children` map, skipping
/// PIDs `<= 1`, `self_pid`, and cycles.
pub fn collect_descendants(
    root_pid: u32,
    self_pid: u32,
    children: &std::collections::HashMap<u32, Vec<u32>>,
) -> Vec<u32> {
    let mut stack = vec![root_pid];
    let mut seen = std::collections::HashSet::from([root_pid]);
    let mut out = Vec::new();
    while let Some(p) = stack.pop() {
        if let Some(kids) = children.get(&p) {
            for &k in kids {
                if k > 1 && k != self_pid && seen.insert(k) {
                    out.push(k);
                    stack.push(k);
                }
            }
        }
    }
    out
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
    let mut out = Vec::new();
    for var in ["LC_ALL", "LC_MESSAGES", "LANG", "LANGUAGE"] {
        let Ok(value) = std::env::var(var) else {
            continue;
        };
        for part in value.split(':') {
            let tag = part.split(['.', '@']).next().unwrap_or_default();
            if !tag.is_empty() && tag != "C" && tag != "POSIX" {
                out.push(tag.replace('_', "-"));
            }
        }
    }
    out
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

    #[cfg(target_os = "linux")]
    #[test]
    fn make_private_dir_rejects_symlink_and_falls_back() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};

        let root =
            std::env::temp_dir().join(format!("peerparty-test-privdir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("create test root");
        let target = root.join("target");
        std::fs::create_dir(&target).expect("create target dir");
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755))
            .expect("set target mode");
        let link = root.join("peerparty-link");
        symlink(&target, &link).expect("create symlink");

        let got = make_private_dir(&link);
        assert_ne!(got, link, "symlink path must not be accepted");
        assert_eq!(
            make_private_dir(&link),
            got,
            "fallback directory must remain stable across repeated calls"
        );

        let link_meta = std::fs::symlink_metadata(&link).expect("link metadata");
        assert!(
            link_meta.file_type().is_symlink(),
            "symlink must remain untouched"
        );

        let target_meta = std::fs::symlink_metadata(&target).expect("target metadata");
        assert_eq!(
            target_meta.permissions().mode() & 0o777,
            0o755,
            "symlink target permissions must not be modified"
        );

        let got_meta = std::fs::symlink_metadata(&got).expect("fallback metadata");
        assert!(got_meta.file_type().is_dir());
        assert_eq!(got_meta.uid(), user_id());
        assert_eq!(got_meta.permissions().mode() & 0o777, 0o700);

        let _ = std::fs::remove_dir_all(&got);
        let _ = std::fs::remove_dir_all(&root);
    }
}
