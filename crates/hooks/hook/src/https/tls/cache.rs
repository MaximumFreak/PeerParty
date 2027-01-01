//! Lazy per-process Root CA, CA bundle export, and leaf certificate caching.

use std::sync::{Arc, OnceLock};

use crate::log;

use super::ca_bundle::{der_to_pem, export_ca_bundle};
use super::mint::{make_leaf_cert, make_root_ca};
use super::types::{CONTAINER, Cert, RootCa, STATE};

static SESSION_CA_PEM_PATH: OnceLock<Option<std::ffi::CString>> = OnceLock::new();

/// The single per-process session Root CA, created once on first use.
pub(in crate::https) fn root_ca() -> Option<&'static RootCa> {
    let ca = STATE
        .ca
        .get_or_init(|| match make_root_ca() {
            Ok(ca) => {
                log!(
                    "https tls session Root CA ready ({} bytes, key container {CONTAINER})",
                    ca.encoded.len()
                );
                Some(ca)
            }
            Err(e) => {
                log!(
                    "https tls Root CA unavailable: {e}{}",
                    crate::sys::wine::tag()
                );
                None
            }
        })
        .as_ref()?;
    ensure_ca_bundle_for(ca);
    Some(ca)
}

/// Ensures the per-process PEM CA bundle containing Windows ROOT certs plus the session
/// Root CA has been written and exported via `SSL_CERT_FILE` and `CURL_CA_BUNDLE`.
fn ensure_ca_bundle_for(ca: &RootCa) {
    STATE.ca_bundle.get_or_init(|| match export_ca_bundle(ca) {
        Ok((path, count)) => {
            log!(
                "https tls CA bundle ready at {} ({count} certs, SSL_CERT_FILE/CURL_CA_BUNDLE set)",
                path.display()
            );
            Some(path)
        }
        Err(e) => {
            log!("https tls CA bundle export failed: {e}");
            None
        }
    });
}

/// Ensures PeerParty's session Root CA is written to a standalone per-PID PEM file
/// (`%TEMP%\peerparty\session-ca-<pid>.pem`) and returns its C string path for
/// statically-linked OpenSSL `SSL_CTX_load_verify_locations`.
pub(crate) fn session_ca_pem_path() -> Option<&'static std::ffi::CStr> {
    SESSION_CA_PEM_PATH
        .get_or_init(|| {
            let ca = root_ca()?;
            let dir = std::env::temp_dir().join("peerparty");
            std::fs::create_dir_all(&dir).ok()?;
            let pid = std::process::id();
            let final_path = dir.join(format!("session-ca-{pid}.pem"));
            let pem = der_to_pem(&ca.encoded);
            crate::util::local_store::write_atomic(&final_path, pem.as_bytes()).ok()?;
            std::ffi::CString::new(final_path.to_string_lossy().as_bytes()).ok()
        })
        .as_deref()
}

/// The base server leaf certificate and credentials, signed by `root_ca()`, minted on first
/// use and refreshed whenever `learn::generation()` advances.
pub(in crate::https) fn cert() -> Option<Arc<Cert>> {
    let ca = root_ca()?;
    let target_gen = crate::https::learn::generation();
    if let Some(c) = crate::sys::lock(&STATE.cert).current_if_fresh(target_gen) {
        return Some(c);
    }
    let names = crate::https::cert_names_owned();
    let minted = match make_leaf_cert(ca, "*.playfabapi.com", &names) {
        Ok(c) => {
            let arc = Arc::new(c);
            if target_gen == 0 {
                log!(
                    "https tls certificate ready ({} bytes, key container {CONTAINER})",
                    arc.encoded.len()
                );
            } else {
                log!(
                    "https tls certificate refreshed for learned hosts (gen={target_gen}, {} bytes, key container {CONTAINER})",
                    arc.encoded.len()
                );
            }
            arc
        }
        Err(e) => {
            log!("https tls unavailable: {e}{}", crate::sys::wine::tag());
            return crate::sys::lock(&STATE.cert)
                .current
                .as_ref()
                .map(|(_, c)| Arc::clone(c));
        }
    };
    let stored = crate::sys::lock(&STATE.cert).store(target_gen, Arc::clone(&minted));
    Some(stored)
}

/// Returns (or mints and caches) a per-SNI leaf certificate for `host` signed by `root_ca()`.
pub(in crate::https) fn cert_for_host(host: &str) -> Option<Arc<Cert>> {
    let ca = root_ca()?;
    let norm = crate::https::learn::normalize_host(host);
    if norm.is_empty() {
        return cert();
    }
    if let Some(c) = crate::sys::lock(&STATE.cert).get_host(&norm) {
        return Some(c);
    }
    let minted = match make_leaf_cert(ca, &norm, std::slice::from_ref(&norm)) {
        Ok(c) => Arc::new(c),
        Err(e) => {
            log!("https tls dynamic cert for {norm} failed: {e}");
            return cert();
        }
    };
    let stored = crate::sys::lock(&STATE.cert).store_host(norm, Arc::clone(&minted));
    Some(stored)
}
