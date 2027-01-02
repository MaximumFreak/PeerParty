//! Windows OS helpers (UTF-16 strings, SDDL descriptors, COM release, and locale/time queries).

use std::ffi::OsStr;
use std::mem;
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::ptr;

use windows_sys::Win32::Foundation::{CloseHandle, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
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
    let mut out = Vec::with_capacity((s.len() + 1) * 2);
    for u in s.encode_wide().chain(Some(0)) {
        out.extend_from_slice(&u.to_le_bytes());
    }
    out
}

/// "`what` failed: " and Windows' last error.
pub fn os_error(what: &str) -> String {
    format!("{what} failed: {}", std::io::Error::last_os_error())
}

/// The exe a running process was started from.
pub fn process_exe(pid: u32) -> Option<PathBuf> {
    use windows_sys::Win32::Foundation::ERROR_INSUFFICIENT_BUFFER;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    };
    // SAFETY: `OpenProcess` takes scalar flags/pid and returns a handle or null on failure.
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if h.is_null() {
        return None;
    }
    let mut cap = 1024usize;
    let mut result = None;
    for _ in 0..5 {
        let mut buf = vec![0u16; cap];
        let mut len = buf.len() as u32;
        // SAFETY: `h` is a valid queryable process handle, `buf` holds `len` UTF-16 code units,
        // and `len` is initialized to the buffer capacity.
        let ok = unsafe {
            QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len)
        } != 0;
        if ok {
            result = Some(PathBuf::from(String::from_utf16_lossy(
                buf.get(..len as usize).unwrap_or(&buf),
            )));
            break;
        }
        let err = std::io::Error::last_os_error().raw_os_error();
        if err != Some(ERROR_INSUFFICIENT_BUFFER as i32) {
            break;
        }
        cap = cap.saturating_mul(2);
    }
    // SAFETY: `h` is a non-null owned handle returned by `OpenProcess` above.
    unsafe { CloseHandle(h) };
    result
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
    let mut sddl_str =
        String::with_capacity(26 + sid.len() + others.iter().map(|o| 10 + o.len()).sum::<usize>());
    sddl_str.push_str("D:P(A;;GA;;;");
    sddl_str.push_str(&sid);
    sddl_str.push_str(")(A;;GA;;;SY)");
    for o in others {
        sddl_str.push_str("(A;;GA;;;");
        sddl_str.push_str(o);
        sddl_str.push(')');
    }
    let sddl = wide(sddl_str);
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
    static USER_SID: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    USER_SID
        .get_or_init(|| {
            // SAFETY: `GetCurrentProcess` returns a valid pseudo-handle; `buf` is 64 `u64`-aligned
            // words (512 bytes) passed with its exact byte length to `GetTokenInformation`; `token`
            // is closed before return; `text` is NUL-terminated and allocated by `LocalAlloc`, so we
            // copy it into a `String` before freeing it with `LocalFree`.
            unsafe {
                let mut token = ptr::null_mut();
                if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                    return None;
                }
                let mut buf = [0u64; 64];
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
                if ConvertSidToStringSidW(user.User.Sid, &mut text) == 0 || text.is_null() {
                    return None;
                }
                let n = (0..256).take_while(|&i| *text.add(i) != 0).count();
                let sid = String::from_utf16_lossy(std::slice::from_raw_parts(text, n));
                LocalFree(text.cast());
                Some(sid)
            }
        })
        .clone()
}

pub use peerparty_base::com::Guid;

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
        if GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut n, ptr::null_mut(), &mut len) != 0
            && len > 0
        {
            let mut buf = vec![0u16; len as usize];
            if GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut n, buf.as_mut_ptr(), &mut len)
                != 0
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
        if n > 1
            && let Some(slice) = buf.get(..(n as usize).saturating_sub(1))
        {
            out.push(String::from_utf16_lossy(slice));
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
