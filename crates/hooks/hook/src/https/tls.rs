//! TLS for the local HTTPS server (mod.rs), with nothing but Windows' own crypto.
//!
//! - A self-signed certificate for every name the services on the server answer for
//!   (`HttpsService::cert_names`: `*.playfabapi.com`, Unity Gaming Services' hosts,
//!   Demonware's sign-in hosts, the Xbox Live friends hosts), made once per process. Its
//!   RSA key lives in the user's key container `peerparty-playfab` (SChannel needs a
//!   persisted key; it's reused on later runs).
//! - An SChannel server stream (`AcceptSecurityContext` / `EncryptMessage` /
//!   `DecryptMessage`) over a loopback TCP connection; the client side (client.rs) uses
//!   the same stream.
//! - Trust: crypt32's `CertGetCertificateChain` is hooked, and only for that exact
//!   certificate it builds the chain with an engine whose sole root is the certificate
//!   itself. Every other chain, and every other process, is untouched; nothing goes into
//!   a certificate store.
//! - Trust for Unity's TLS (UnityTls verifies against the root list it reads itself):
//!   crypt32's `CertOpenStore` is hooked, and a ROOT system store the game opens comes
//!   back as a collection of the real store and an in-memory store with the certificate.
//!   Windows' stores aren't written; see "trust for Unity's own TLS" below.

use std::sync::Arc;

use crate::log;

mod ca_bundle;
mod mint;
mod root_store;
mod stream;
#[cfg(test)]
mod tests;
mod trust;
mod types;

pub(crate) use ca_bundle::{preseed_ca_bundle_env, session_ca_pem_path};
pub(crate) use root_store::{arm_root_store, note_open_store};
pub(crate) use stream::TlsStream;
pub(super) use stream::{buf, desc, read_more};
pub(crate) use trust::{arm_crypt32, curl_pin, is_peerparty, note_crypt32};
pub(super) use types::*;

/// The single per-process session Root CA, created once on first use.
pub(super) fn root_ca() -> Option<&'static RootCa> {
    let ca = STATE
        .ca
        .get_or_init(|| match mint::make_root_ca() {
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
    STATE
        .ca_bundle
        .get_or_init(|| match ca_bundle::export_ca_bundle(ca) {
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

/// The base server leaf certificate and credentials, signed by `root_ca()`, minted on first
/// use and refreshed whenever `learn::generation()` advances.
pub(super) fn cert() -> Option<Arc<Cert>> {
    let ca = root_ca()?;
    let target_gen = super::learn::generation();
    if let Some(c) = crate::sys::lock(&STATE.cert).current_if_fresh(target_gen) {
        return Some(c);
    }
    let names = super::cert_names_owned();
    let minted = match mint::make_leaf_cert(ca, "*.playfabapi.com", &names) {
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
pub(super) fn cert_for_host(host: &str) -> Option<Arc<Cert>> {
    let ca = root_ca()?;
    let norm = super::learn::normalize_host(host);
    if norm.is_empty() {
        return cert();
    }
    if let Some(c) = crate::sys::lock(&STATE.cert).get_host(&norm) {
        return Some(c);
    }
    let minted = match mint::make_leaf_cert(ca, &norm, std::slice::from_ref(&norm)) {
        Ok(c) => Arc::new(c),
        Err(e) => {
            log!("https tls dynamic cert for {norm} failed: {e}");
            return cert();
        }
    };
    let stored = crate::sys::lock(&STATE.cert).store_host(norm, Arc::clone(&minted));
    Some(stored)
}

pub fn ready() -> bool {
    cert().is_some()
}
