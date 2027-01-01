use std::ptr;
use std::sync::OnceLock;

use windows_sys::Win32::Security::Cryptography::{CERT_CONTEXT, CertCloseStore, CertOpenStore};

use crate::sys::win::wide;

use super::types::{CERT_STORE_PROV_SYSTEM_W, RootCa, enter_making_guard};

// ---- PEM CA bundle export for OpenSSL / statically-linked libcurl ----
//
// Engines that statically link libcurl + OpenSSL (or Python/Node/Go runtimes) ignore
// crypt32 hooks and verify TLS peers against the file named by `SSL_CERT_FILE` /
// `CURL_CA_BUNDLE`. We export the Windows ROOT system store plus PeerParty's session
// Root CA into a per-process PEM bundle and set both env vars in-process (via
// `SetEnvironmentVariableW` and, when loaded, `ucrtbase!_wputenv_s` so C-runtime
// `getenv()` sees the updated path too).

const MAX_EXISTING_CA_BUNDLE_BYTES: u64 = 16 * 1024 * 1024;
pub(super) const CERT_SYSTEM_STORE_CURRENT_USER: u32 = 0x0001_0000;
pub(super) const CERT_STORE_READONLY_FLAG: u32 = 0x0000_8000;

fn push_der_pem(out: &mut String, der: &[u8]) {
    let b64 = crate::util::encoding::base64(der);
    out.reserve(b64.len() + 80);
    out.push_str("-----BEGIN CERTIFICATE-----\n");
    for chunk in b64.as_bytes().chunks(64) {
        if let Ok(line) = std::str::from_utf8(chunk) {
            out.push_str(line);
            out.push('\n');
        }
    }
    out.push_str("-----END CERTIFICATE-----\n");
}

/// Encodes a DER X.509 certificate as standard PEM with 64-character base64 lines.
pub(super) fn der_to_pem(der: &[u8]) -> String {
    let mut out = String::new();
    push_der_pem(&mut out, der);
    out
}

/// Builds a PEM CA bundle from Windows ROOT store DER certificates (or an existing
/// PEM bundle if one was already configured) plus PeerParty's session Root CA.
/// Returns `(pem_text, cert_count)`.
pub(super) fn build_ca_bundle_pem(
    root_ders: &[Vec<u8>],
    session_ca_der: &[u8],
    existing_pem: Option<&str>,
) -> (String, usize) {
    if let Some(existing) = existing_pem {
        let session_pem = der_to_pem(session_ca_der);
        let mut out = String::with_capacity(existing.len() + session_pem.len() + 2);
        out.push_str(existing);
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        let mut count = existing.matches("-----BEGIN CERTIFICATE-----").count();
        if !existing.contains(session_pem.trim()) {
            out.push_str(&session_pem);
            count += 1;
        }
        return (out, count);
    }

    let mut seen: std::collections::HashSet<&[u8]> =
        std::collections::HashSet::with_capacity(root_ders.len() + 1);
    let mut out = String::with_capacity((root_ders.len() + 1) * 1600);
    let mut count = 0usize;
    for der in root_ders {
        if der.is_empty() || !seen.insert(der.as_slice()) {
            continue;
        }
        push_der_pem(&mut out, der);
        count += 1;
    }
    if !session_ca_der.is_empty() && !seen.contains(session_ca_der) {
        push_der_pem(&mut out, session_ca_der);
        count += 1;
    }
    (out, count)
}

/// Reads all non-empty DER-encoded certificates from the Windows ROOT system store,
/// bypassing our own `detour_open_store` hook via the `MAKING` guard.
fn read_windows_root_store_ders() -> Vec<Vec<u8>> {
    use windows_sys::Win32::Security::Cryptography::CertEnumCertificatesInStore;
    let (_guard, _) = enter_making_guard();

    let store_name = wide("ROOT");
    // SAFETY: `store_name` is a NUL-terminated UTF-16 system store name.
    let store = unsafe {
        CertOpenStore(
            CERT_STORE_PROV_SYSTEM_W as _,
            0,
            0,
            CERT_SYSTEM_STORE_CURRENT_USER | CERT_STORE_READONLY_FLAG,
            store_name.as_ptr().cast(),
        )
    };
    if store.is_null() {
        return Vec::new();
    }
    let mut ders = Vec::new();
    let mut prev: *mut CERT_CONTEXT = ptr::null_mut();
    loop {
        // SAFETY: `store` is a valid open cert store and `prev` is either null or the context returned by the prior call.
        prev = unsafe { CertEnumCertificatesInStore(store, prev) };
        if prev.is_null() {
            break;
        }
        // SAFETY: `prev` was verified non-null and stays valid until the next `CertEnumCertificatesInStore` call.
        let ctx = unsafe { &*prev };
        if !ctx.pbCertEncoded.is_null() && ctx.cbCertEncoded > 0 {
            // SAFETY: `ctx.pbCertEncoded` points to `ctx.cbCertEncoded` initialized DER bytes owned by `prev`.
            let bytes = unsafe {
                std::slice::from_raw_parts(ctx.pbCertEncoded, ctx.cbCertEncoded as usize)
            };
            ders.push(bytes.to_vec());
        }
    }
    // SAFETY: `store` is an owned store handle closed once here.
    unsafe { CertCloseStore(store, 0) };
    ders
}

/// Sets a process environment variable in the Win32 PEB environment block only.
/// Safe to call under the loader lock (`DllMain` / `attach_crypt32`).
fn set_process_env_peb(name: &str, value: &str) {
    use windows_sys::Win32::System::Environment::SetEnvironmentVariableW;

    let name_w = wide(name);
    let value_w = wide(value);
    // SAFETY: `name_w` and `value_w` are NUL-terminated UTF-16 strings.
    unsafe {
        SetEnvironmentVariableW(name_w.as_ptr(), value_w.as_ptr());
    }
}

/// Sets a process environment variable in both the Win32 PEB environment block and
/// (when `ucrtbase.dll` is loaded) the C runtime's cached `_environ` table so
/// statically-linked OpenSSL/libcurl calling `getenv()` sees the value immediately.
/// Call only outside the loader lock.
fn set_process_env(name: &str, value: &str) {
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};

    set_process_env_peb(name, value);
    let name_w = wide(name);
    let value_w = wide(value);
    // SAFETY: `name_w`, `value_w`, and `ucrt_name` are NUL-terminated UTF-16; `_wputenv_s` matches `extern "C" fn(*const u16, *const u16) -> i32`.
    unsafe {
        let ucrt_name = wide("ucrtbase.dll");
        let ucrt = GetModuleHandleW(ucrt_name.as_ptr());
        if !ucrt.is_null()
            && let Some(proc_addr) = GetProcAddress(ucrt, c"_wputenv_s".as_ptr().cast())
        {
            let wputenv_s: unsafe extern "C" fn(*const u16, *const u16) -> i32 =
                std::mem::transmute(proc_addr);
            let _ = wputenv_s(name_w.as_ptr(), value_w.as_ptr());
        }
    }
}

static PRESEEDED_EXISTING_CA: OnceLock<Option<String>> = OnceLock::new();

fn ca_bundle_path() -> std::path::PathBuf {
    std::env::temp_dir()
        .join("peerparty")
        .join(format!("ca-bundle-{}.pem", std::process::id()))
}

/// Pre-seeds `SSL_CERT_FILE` and `CURL_CA_BUNDLE` to this process's deterministic
/// per-PID CA bundle path before the game's C runtime snapshots the PEB environment
/// block during `mainCRTStartup`. Games that statically link the MSVC CRT ignore
/// later `SetEnvironmentVariableW` / `ucrtbase!_wputenv_s` updates.
///
/// Safe to call under the loader lock (`DllMain` / `attach_crypt32`): only reads
/// `GetTempPathW` / `GetCurrentProcessId` and updates the PEB environment block
/// via `SetEnvironmentVariableW` (`_wputenv_s` is deferred to `export_ca_bundle`).
pub fn preseed_ca_bundle_env() {
    let target = ca_bundle_path();
    let target_str = target.to_string_lossy().into_owned();
    PRESEEDED_EXISTING_CA.get_or_init(|| {
        for key in ["SSL_CERT_FILE", "CURL_CA_BUNDLE"] {
            if let Ok(val) = std::env::var(key) {
                let trimmed = val.trim();
                if !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case(&target_str) {
                    return Some(val);
                }
            }
        }
        None
    });
    set_process_env_peb("SSL_CERT_FILE", &target_str);
    set_process_env_peb("CURL_CA_BUNDLE", &target_str);
}

fn read_existing_ca_bundle_env() -> Option<String> {
    let target_str = ca_bundle_path().to_string_lossy().into_owned();
    let candidates: Vec<String> = if let Some(Some(prev)) = PRESEEDED_EXISTING_CA.get() {
        vec![prev.clone()]
    } else {
        ["SSL_CERT_FILE", "CURL_CA_BUNDLE"]
            .into_iter()
            .filter_map(|key| std::env::var(key).ok())
            .collect()
    };
    for path in candidates {
        if path.trim().is_empty() || path.trim().eq_ignore_ascii_case(&target_str) {
            continue;
        }
        if let Ok(text) = crate::util::local_store::read_to_string_bounded(
            std::path::Path::new(&path),
            MAX_EXISTING_CA_BUNDLE_BYTES,
        ) {
            return Some(text);
        }
    }
    None
}

#[derive(Debug, thiserror::Error)]
pub(super) enum CaBundleError {
    #[error("create_dir_all {path}: {err}")]
    CreateDir { path: String, err: std::io::Error },
    #[error("write {path}: {err}")]
    Write { path: String, err: std::io::Error },
}

pub(super) fn export_ca_bundle(ca: &RootCa) -> Result<(std::path::PathBuf, usize), CaBundleError> {
    let existing = read_existing_ca_bundle_env();
    let root_ders = if existing.is_none() {
        read_windows_root_store_ders()
    } else {
        Vec::new()
    };
    let (pem, count) = build_ca_bundle_pem(&root_ders, &ca.encoded, existing.as_deref());

    let dir = std::env::temp_dir().join("peerparty");
    std::fs::create_dir_all(&dir).map_err(|err| CaBundleError::CreateDir {
        path: dir.display().to_string(),
        err,
    })?;
    let pid = std::process::id();
    let final_path = dir.join(format!("ca-bundle-{pid}.pem"));
    crate::util::local_store::write_atomic(&final_path, pem.as_bytes()).map_err(|err| {
        CaBundleError::Write {
            path: final_path.display().to_string(),
            err,
        }
    })?;

    let path_str = final_path.to_string_lossy();
    set_process_env("SSL_CERT_FILE", &path_str);
    set_process_env("CURL_CA_BUNDLE", &path_str);
    Ok((final_path, count))
}
