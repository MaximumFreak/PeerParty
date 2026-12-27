//! Local persistence for the GitHub `gist`-only OAuth token (DPAPI on Windows,
//! `0600` atomic file on Unix) and HTTP 401/403 status classification.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub(super) fn token_path() -> PathBuf {
    crate::platform::data_dir().join("github-gist-token")
}

/// True when a saved GitHub `gist`-only token file exists locally.
pub fn has_saved_token() -> bool {
    token_path().is_file()
}

/// Deletes the saved GitHub token (if any) and clears any in-progress upload state.
pub fn forget_saved_token() {
    let _ = fs::remove_file(token_path());
    super::cancel();
}

pub(super) fn load_saved_token() -> Option<String> {
    load_token_from(&token_path())
}

pub(super) fn save_token(token: &str) {
    if let Err(e) = save_token_to(&token_path(), token) {
        peerparty_rt::logging::shell_note(&format!("log_upload: failed to save token: {e}"));
    }
}

fn unique_temp_path(path: &Path) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(
        ".{}.{}.tmp",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    path.with_file_name(name)
}

#[cfg(unix)]
pub(super) fn save_token_to(path: &Path, token: &str) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = unique_temp_path(path);
    let write_res = (|| -> std::io::Result<()> {
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(token.trim().as_bytes())?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

#[cfg(unix)]
pub(super) fn load_token_from(path: &Path) -> Option<String> {
    let raw = fs::read_to_string(path).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

#[cfg(windows)]
pub(super) fn save_token_to(path: &Path, token: &str) -> std::io::Result<()> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData,
    };

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let plain = token.trim().as_bytes();
    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: plain.len() as u32,
        pbData: plain.as_ptr() as *mut u8,
    };
    let mut out_blob = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    // SAFETY: `in_blob` points to the live `plain` slice for the call duration and `out_blob`
    // is a valid writable output struct; optional pointers are null.
    let ok = unsafe {
        CryptProtectData(
            &in_blob,
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
    };
    if ok == 0 || out_blob.pbData.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    let protected =
        // SAFETY: `CryptProtectData` succeeded and guarantees `pbData` is valid for `cbData` bytes until `LocalFree`.
        unsafe { std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize) }.to_vec();
    // SAFETY: `out_blob.pbData` was allocated by `CryptProtectData` and is freed once after copying.
    unsafe { LocalFree(out_blob.pbData.cast()) };
    let tmp = unique_temp_path(path);
    let write_res = (|| -> std::io::Result<()> {
        use std::io::Write;
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        f.write_all(&protected)?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

#[cfg(windows)]
pub(super) fn load_token_from(path: &Path) -> Option<String> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptUnprotectData,
    };

    let protected = fs::read(path).ok()?;
    if protected.is_empty() {
        return None;
    }
    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: protected.len() as u32,
        pbData: protected.as_ptr() as *mut u8,
    };
    let mut out_blob = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    // SAFETY: `in_blob` points to the live `protected` slice for the call duration and `out_blob`
    // is a valid writable output struct; optional pointers are null.
    let ok = unsafe {
        CryptUnprotectData(
            &in_blob,
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
    };
    if ok == 0 || out_blob.pbData.is_null() {
        return None;
    }
    let bytes =
        // SAFETY: `CryptUnprotectData` succeeded and guarantees `pbData` is valid for `cbData` bytes until `LocalFree`.
        unsafe { std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize) }.to_vec();
    // SAFETY: `out_blob.pbData` was allocated by `CryptUnprotectData` and is freed once after copying.
    unsafe { LocalFree(out_blob.pbData.cast()) };
    let text = String::from_utf8(bytes).ok()?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Matches an HTTP status code reported by WinHTTP (`HTTP <code>`) or `curl --fail`
/// (`returned error: <code>`) without matching unrelated numbers (ports, timeouts, OS error codes).
fn has_http_status(err: &str, code: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    for prefix in ["http ", "error: "] {
        let needle = format!("{prefix}{code}");
        let mut start = 0;
        while let Some(pos) = lower[start..].find(&needle) {
            let after = start + pos + needle.len();
            if lower[after..]
                .bytes()
                .next()
                .is_none_or(|b| !b.is_ascii_digit())
            {
                return true;
            }
            start = after;
        }
    }
    false
}

/// Only HTTP 401 indicates an invalid, expired, or revoked OAuth token. HTTP 403 on
/// `POST /gists` is commonly a GitHub secondary/abuse rate limit and must not wipe a
/// valid saved sign-in.
pub(super) fn is_auth_error(err: &str) -> bool {
    has_http_status(err, "401")
}

pub(super) fn is_forbidden_error(err: &str) -> bool {
    has_http_status(err, "403")
}
