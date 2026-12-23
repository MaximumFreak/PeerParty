//! Shared low-level OS primitives (paths, locale tags, timestamps, process lookup,
//! Win32 UTF-16/SDDL/COM helpers, and XDG/Unix runtime dirs) used across launcher crates.

use std::path::PathBuf;

/// PeerParty's own folder: the one `PEERPARTY_DATA_DIR` names when it's an absolute path
/// (`peerparty-data` beside the exe, which portable.rs puts there, or a test run's own),
/// else the usual one (`usual_data_dir`). Once this process has moved the files
/// (`portable::switch`), where they went.
pub fn data_dir() -> PathBuf {
    crate::portable::moved_to()
        .or_else(|| {
            std::env::var_os(peerparty_protocol::env::DATA_DIR)
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
        })
        .unwrap_or_else(usual_data_dir)
}

#[cfg(windows)]
pub use windows::{
    default_games_dir, languages, local_time, logs_dir, process_exe, quiet, user_name,
    usual_data_dir,
};

#[cfg(unix)]
pub use linux::{
    default_games_dir, languages, local_time, logs_dir, process_exe, quiet, user_name,
    usual_data_dir,
};

/// Linux/Unix OS helpers (XDG paths, process inspection, FIFO creation, and locale tags).
pub mod linux {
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

        let c_path = CString::new(path.as_os_str().as_bytes()).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "NUL in FIFO path")
        })?;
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
}

/// Windows OS helpers (UTF-16 strings, SDDL descriptors, COM release, and locale/time queries).
#[cfg(windows)]
pub mod windows {
    use std::ffi::OsStr;
    use std::mem;
    use std::os::windows::ffi::OsStrExt;
    use std::path::PathBuf;
    use std::ptr;

    use windows_sys::Win32::Foundation::{CloseHandle, LocalFree};
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::{
        GetTokenInformation, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const NORMAL_PRIORITY_CLASS: u32 = 0x0000_0020;

    /// A string as Windows takes it: UTF-16, ending in a zero.
    pub fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
        s.as_ref().encode_wide().chain(Some(0)).collect()
    }

    /// `wide`'s units as bytes, for writing into another process.
    pub fn wide_bytes(s: &OsStr) -> Vec<u8> {
        wide(s).iter().flat_map(|u| u.to_le_bytes()).collect()
    }

    /// "`what` failed: " and Windows' last error.
    pub fn os_error(what: &str) -> String {
        format!("{what} failed: {}", std::io::Error::last_os_error())
    }

    /// The exe a running process was started from.
    pub fn process_exe(pid: u32) -> Option<PathBuf> {
        use windows_sys::Win32::System::Threading::{
            OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
            QueryFullProcessImageNameW,
        };
        // SAFETY: `OpenProcess` takes scalar flags/pid and returns a handle or null on failure.
        let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if h.is_null() {
            return None;
        }
        let mut buf = vec![0u16; 1024];
        let mut len = buf.len() as u32;
        // SAFETY: `h` is a valid queryable process handle, `buf` holds `len` UTF-16 code units,
        // and `len` is initialized to the buffer capacity.
        let ok = unsafe {
            QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len)
        } != 0;
        // SAFETY: `h` is a non-null owned handle returned by `OpenProcess` above.
        unsafe { CloseHandle(h) };
        ok.then(|| PathBuf::from(String::from_utf16_lossy(&buf[..len as usize])))
    }

    /// A security descriptor (freed on drop).
    pub struct Descriptor(*mut core::ffi::c_void);

    impl Descriptor {
        /// Security attributes that hand this descriptor to a new object (not inherited).
        /// They point into `self`, so they live no longer than it.
        pub fn attributes(&self) -> SECURITY_ATTRIBUTES {
            SECURITY_ATTRIBUTES {
                nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: self.0,
                bInheritHandle: 0,
            }
        }
    }

    impl Drop for Descriptor {
        fn drop(&mut self) {
            // SAFETY: `self.0` was allocated by `ConvertStringSecurityDescriptorToSecurityDescriptorW`
            // and `Drop` frees it exactly once with `LocalFree`.
            unsafe { LocalFree(self.0) };
        }
    }

    /// A DACL letting only this process's user (and the system) at a pipe: the default one
    /// lets every user on the PC read it.
    pub fn owner_only() -> Option<Descriptor> {
        owner_and(&[])
    }

    /// `owner_only`, and the accounts or groups `others` names (SDDL's: `BA` is the
    /// Administrators group).
    pub fn owner_and(others: &[&str]) -> Option<Descriptor> {
        let sid = user_sid()?;
        let more: String = others.iter().map(|o| format!("(A;;GA;;;{o})")).collect();
        let sddl = wide(format!("D:P(A;;GA;;;{sid})(A;;GA;;;SY){more}"));
        let mut sd = ptr::null_mut();
        // SAFETY: `sddl` is a NUL-terminated UTF-16 string and `sd` is a valid out-pointer;
        // on success, `Descriptor::drop` frees `sd` via `LocalFree`.
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                ptr::null_mut(),
            )
        };
        (ok != 0 && !sd.is_null()).then_some(Descriptor(sd))
    }

    /// This process's user, as an SID string ("S-1-5-21-...").
    pub fn user_sid() -> Option<String> {
        // SAFETY: `GetCurrentProcess` returns a valid pseudo-handle; `buf` is 64 `u64`-aligned
        // words (512 bytes) passed with its exact byte length to `GetTokenInformation`; `token`
        // is closed before return; `text` is NUL-terminated and allocated by `LocalAlloc`, so we
        // copy it into a `String` before freeing it with `LocalFree`.
        unsafe {
            let mut token = ptr::null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return None;
            }
            let mut buf = vec![0u64; 64];
            let mut len = 0u32;
            let got = GetTokenInformation(
                token,
                TokenUser,
                buf.as_mut_ptr().cast(),
                (buf.len() * 8) as u32,
                &mut len,
            );
            CloseHandle(token);
            if got == 0 {
                return None;
            }
            let user = &*(buf.as_ptr() as *const TOKEN_USER);
            let mut text = ptr::null_mut();
            if ConvertSidToStringSidW(user.User.Sid, &mut text) == 0 {
                return None;
            }
            let n = (0..).take_while(|&i| *text.add(i) != 0).count();
            let sid = String::from_utf16_lossy(std::slice::from_raw_parts(text, n));
            LocalFree(text.cast());
            Some(sid)
        }
    }

    /// A COM class or interface id, laid out as Windows' `GUID`.
    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct Guid(pub u32, pub u16, pub u16, pub [u8; 8]);

    /// Calls `IUnknown::Release` (vtable slot 2) on a non-null raw COM object pointer.
    ///
    /// # Safety
    /// If non-zero, `obj` must be a valid, owned `IUnknown`-derived COM interface pointer
    /// whose reference count is released by this call.
    pub unsafe fn com_release(obj: usize) {
        if obj != 0 {
            // SAFETY: Caller guarantees non-zero `obj` points to a valid owned COM object
            // whose vtable slot 2 has the standard `IUnknown::Release` signature.
            unsafe {
                let vt = *(obj as *const *const usize);
                let f: unsafe extern "system" fn(usize) -> u32 = std::mem::transmute(*vt.add(2));
                f(obj);
            }
        }
    }

    /// PeerParty's default data directory on Windows (`%LOCALAPPDATA%\peerparty`).
    pub fn usual_data_dir() -> PathBuf {
        std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join("peerparty")
    }

    /// The game folder the window starts with.
    pub fn default_games_dir() -> PathBuf {
        PathBuf::from(r"C:\Games")
    }

    /// Configures `cmd` to launch without creating a console window.
    pub fn quiet(cmd: &mut std::process::Command) -> &mut std::process::Command {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW | NORMAL_PRIORITY_CLASS)
    }

    /// Returns the user's preferred UI language tags followed by the default locale name.
    pub fn languages() -> Vec<String> {
        use windows_sys::Win32::Globalization::{
            GetUserDefaultLocaleName, GetUserPreferredUILanguages, MUI_LANGUAGE_NAME,
        };
        let mut out = Vec::new();
        let (mut n, mut len) = (0u32, 0u32);
        // SAFETY: First call queries the required UTF-16 buffer length in `len`; second call
        // writes into `buf` sized to `len`; `GetUserDefaultLocaleName` writes at most 85 UTF-16
        // units into the stack array.
        unsafe {
            if GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut n, ptr::null_mut(), &mut len)
                != 0
                && len > 0
            {
                let mut buf = vec![0u16; len as usize];
                if GetUserPreferredUILanguages(
                    MUI_LANGUAGE_NAME,
                    &mut n,
                    buf.as_mut_ptr(),
                    &mut len,
                ) != 0
                {
                    out.extend(
                        buf.split(|c| *c == 0)
                            .filter(|s| !s.is_empty())
                            .map(String::from_utf16_lossy),
                    );
                }
            }
            let mut buf = [0u16; 85];
            let n = GetUserDefaultLocaleName(buf.as_mut_ptr(), buf.len() as i32);
            if n > 1 {
                out.push(String::from_utf16_lossy(&buf[..n as usize - 1]));
            }
        }
        out
    }

    /// The current user's name from `USERNAME`.
    pub fn user_name() -> String {
        std::env::var("USERNAME").unwrap_or_default()
    }

    /// Where PeerParty's logs go.
    pub fn logs_dir() -> PathBuf {
        std::env::temp_dir().join("peerparty").join("logs")
    }

    /// Windows' "Animation effects" (Settings > Accessibility > Visual effects).
    pub fn animations_enabled() -> bool {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            SPI_GETCLIENTAREAANIMATION, SystemParametersInfoW,
        };
        let mut on = 1i32;
        // SAFETY: `on` is a valid writable `BOOL` (4-byte `i32`) out-parameter for
        // `SPI_GETCLIENTAREAANIMATION`, and `fWinIni = 0` performs a read-only query.
        let ok = unsafe {
            SystemParametersInfoW(
                SPI_GETCLIENTAREAANIMATION,
                0,
                (&mut on as *mut i32).cast(),
                0,
            )
        };
        ok == 0 || on != 0
    }

    /// Returns the current local wall-clock time as `[year, month, day, hour, minute, second]`.
    pub fn local_time() -> [u16; 6] {
        // SAFETY: `SYSTEMTIME` is a plain-old-data Win32 struct where all zeros are valid.
        let mut t: windows_sys::Win32::Foundation::SYSTEMTIME = unsafe { mem::zeroed() };
        // SAFETY: `t` is a valid writable `SYSTEMTIME` out-parameter.
        unsafe { windows_sys::Win32::System::SystemInformation::GetLocalTime(&mut t) };
        [t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond]
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn strings_and_the_owner_descriptor() {
            assert_eq!(wide("ab"), [0x61, 0x62, 0]);
            assert_eq!(wide_bytes(OsStr::new("a")), [0x61, 0, 0, 0]);
            assert!(
                user_sid().is_some_and(|s| s.starts_with("S-1-")),
                "{:?}",
                user_sid()
            );
            let sd = owner_only().expect("a descriptor");
            assert!(!sd.attributes().lpSecurityDescriptor.is_null());
            let me = process_exe(std::process::id()).expect("our own program");
            assert_eq!(me.file_name(), std::env::current_exe().unwrap().file_name());
        }
    }
}
