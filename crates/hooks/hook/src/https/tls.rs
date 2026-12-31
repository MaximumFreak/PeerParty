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

use std::collections::BTreeMap;
use std::io;
use std::sync::{Arc, LazyLock, OnceLock};

use peerparty_core::sync::traced::Mutex;

use windows_sys::Win32::Security::Authentication::Identity::FreeCredentialsHandle;
use windows_sys::Win32::Security::Credentials::SecHandle;
use windows_sys::Win32::Security::Cryptography::{CERT_CONTEXT, CertFreeCertificateContext};

use crate::log;
use crate::sys::detour::DetourSlot;

mod ca_bundle;
mod mint;
mod root_store;
mod stream;
#[cfg(test)]
mod tests;
mod trust;

use ca_bundle::export_ca_bundle;
pub(crate) use ca_bundle::{preseed_ca_bundle_env, session_ca_pem_path};
use mint::{CONTAINER, CONTAINER_MUTEX, CONTAINER_MUTEX_TIMEOUT_MS, make_leaf_cert, make_root_ca};
use root_store::OpenStoreFn;
pub(crate) use root_store::{arm_root_store, note_open_store};
pub(crate) use stream::TlsStream;
pub(super) use stream::{buf, desc, read_more};
use trust::GetChainFn;
pub(crate) use trust::{arm_crypt32, curl_pin, is_peerparty, note_crypt32};

pub(super) const MAX_DYNAMIC_CERTS: usize = 64;

pub(super) const X509_ASN_ENCODING: u32 = 1;
pub(super) const CERT_STORE_PROV_MEMORY: usize = 2;
pub(super) const CERT_STORE_ADD_ALWAYS: u32 = 4;
pub(super) const SECPKG_ATTR_STREAM_SIZES: u32 = 4;

pub(super) const SECBUFFER_EMPTY: u32 = 0;
pub(super) const SECBUFFER_DATA: u32 = 1;
pub(super) const SECBUFFER_TOKEN: u32 = 2;
pub(super) const SECBUFFER_EXTRA: u32 = 5;
pub(super) const SECBUFFER_STREAM_TRAILER: u32 = 6;
pub(super) const SECBUFFER_STREAM_HEADER: u32 = 7;

pub(super) const ASC_FLAGS: u32 = 0x4 // replay detect
    | 0x8 // sequence detect
    | 0x10 // confidentiality
    | 0x100 // allocate memory
    | 0x8000 // extended error
    | 0x10000; // stream

pub(super) const SEC_E_OK: i32 = 0;
pub(super) const SEC_I_CONTINUE_NEEDED: i32 = 0x0009_0312;
pub(super) const SEC_I_CONTEXT_EXPIRED: i32 = 0x0009_0317;
pub(super) const SEC_E_INCOMPLETE_MESSAGE: i32 = 0x8009_0318_u32 as i32;
/// DecryptMessage: a handshake message came (TLS 1.3's key updates and tickets, a TLS
/// 1.2 renegotiation): it goes back through AcceptSecurityContext.
pub(super) const SEC_I_RENEGOTIATE: i32 = 0x0009_0321;
/// The most handshake bytes held while waiting for a message to be whole.
pub(super) const MAX_HANDSHAKE: usize = 64 * 1024;

/// Single per-process self-signed Root CA trusted in-process via `CertOpenStore("ROOT")`
/// and `CertGetCertificateChain`'s exclusive chain engine. All server leaf certs (base and
/// per-SNI dynamic certs) are signed by this CA so `reads_root_early` clients (UnityTls)
/// trust newly learned or probed hosts without re-reading the ROOT store.
pub(super) struct RootCa {
    pub(super) context: *mut CERT_CONTEXT,
    pub(super) encoded: Vec<u8>,
    pub(super) engine: isize,
}

// SAFETY: Read-only after creation; crypt32 certificate contexts and engine handles are thread-safe.
unsafe impl Send for RootCa {}
// SAFETY: Read-only after creation; crypt32 certificate contexts and engine handles are thread-safe.
unsafe impl Sync for RootCa {}

pub(super) struct Cert {
    context: *mut CERT_CONTEXT,
    pub(super) encoded: Vec<u8>,
    /// Borrowed from `RootCa` (never freed per leaf cert).
    pub(super) engine: isize,
    pub(super) credentials: SecHandle,
}

// SAFETY: Read-only after creation; SChannel and crypt32 handles are usable from any thread.
unsafe impl Send for Cert {}
// SAFETY: Read-only after creation; SChannel and crypt32 handles are usable from any thread.
unsafe impl Sync for Cert {}

impl Drop for Cert {
    fn drop(&mut self) {
        if !self.context.is_null() {
            // SAFETY: `self.credentials` and `self.context` are owned by this `Cert` and released once on drop.
            unsafe {
                FreeCredentialsHandle(&self.credentials);
                CertFreeCertificateContext(self.context);
            }
        }
    }
}

pub(super) struct CertCache {
    current: Option<(u64, Arc<Cert>)>,
    previous: std::collections::VecDeque<Arc<Cert>>,
    /// Per-SNI leaf certs signed by `RootCa` for offline-probed or dynamically learned hosts.
    by_host: BTreeMap<String, Arc<Cert>>,
}

impl CertCache {
    pub(super) const fn new() -> Self {
        Self {
            current: None,
            previous: std::collections::VecDeque::new(),
            by_host: BTreeMap::new(),
        }
    }

    pub(super) fn current_if_fresh(&self, target_gen: u64) -> Option<Arc<Cert>> {
        let (cert_gen, cert) = self.current.as_ref()?;
        (*cert_gen >= target_gen).then(|| Arc::clone(cert))
    }

    pub(super) fn store(&mut self, target_gen: u64, cert: Arc<Cert>) -> Arc<Cert> {
        if let Some(existing) = self.current_if_fresh(target_gen) {
            return existing;
        }
        if let Some((_, old)) = self.current.replace((target_gen, Arc::clone(&cert))) {
            self.push_previous(old);
        }
        cert
    }

    pub(super) fn push_previous(&mut self, cert: Arc<Cert>) {
        if self.previous.len() >= MAX_DYNAMIC_CERTS {
            self.previous.pop_front();
        }
        self.previous.push_back(cert);
    }

    pub(super) fn get_host(&self, host: &str) -> Option<Arc<Cert>> {
        self.by_host.get(host).cloned()
    }

    pub(super) fn store_host(&mut self, host: String, cert: Arc<Cert>) -> Arc<Cert> {
        if let Some(existing) = self.by_host.get(&host) {
            return Arc::clone(existing);
        }
        if self.by_host.len() >= MAX_DYNAMIC_CERTS
            && let Some((_, evicted)) = self.by_host.pop_first()
        {
            self.push_previous(evicted);
        }
        self.by_host.insert(host, Arc::clone(&cert));
        cert
    }

    pub(super) fn match_encoded(&self, bytes: &[u8]) -> Option<isize> {
        if let Some((_, ref c)) = self.current
            && c.encoded.as_slice() == bytes
        {
            return Some(c.engine);
        }
        for c in self.by_host.values() {
            if c.encoded.as_slice() == bytes {
                return Some(c.engine);
            }
        }
        for c in self.previous.iter().rev() {
            if c.encoded.as_slice() == bytes {
                return Some(c.engine);
            }
        }
        None
    }
}

/// Consolidated process-wide TLS certificate and crypt32 hook state.
///
/// Lock discipline: `cert` is a leaf `Mutex<CertCache>` held only to inspect/clone `Arc<Cert>`
/// entries; never hold it across cert minting, SChannel I/O, or crypt32 callbacks. Detour
/// installation is serialized by `detour::arm_at`.
pub(super) struct TlsState {
    ca: OnceLock<Option<RootCa>>,
    ca_bundle: OnceLock<Option<std::path::PathBuf>>,
    cert: LazyLock<Mutex<CertCache>>,
    pin: OnceLock<Option<std::ffi::CString>>,
    pub(super) get_chain: DetourSlot<GetChainFn>,
    /// Where crypt32's `CertGetCertificateChain` is, noted when crypt32 loads.
    chain_target: std::sync::atomic::AtomicUsize,
    pub(super) open_store: DetourSlot<OpenStoreFn>,
    /// Where crypt32's `CertOpenStore` is, noted when crypt32 loads.
    open_store_target: std::sync::atomic::AtomicUsize,
}

impl TlsState {
    const fn new() -> Self {
        Self {
            ca: OnceLock::new(),
            ca_bundle: OnceLock::new(),
            cert: LazyLock::new(|| Mutex::new("https.tls.cert", CertCache::new())),
            pin: OnceLock::new(),
            get_chain: DetourSlot::new(),
            chain_target: std::sync::atomic::AtomicUsize::new(0),
            open_store: DetourSlot::new(),
            open_store_target: std::sync::atomic::AtomicUsize::new(0),
        }
    }
}

pub(super) static STATE: TlsState = TlsState::new();

#[derive(Debug, thiserror::Error)]
pub(super) enum TlsError {
    #[error("{what}: {err}")]
    Os { what: &'static str, err: io::Error },
    #[error(
        "WaitForSingleObject({CONTAINER_MUTEX}) timed out after {CONTAINER_MUTEX_TIMEOUT_MS}ms"
    )]
    MutexTimeout,
    #[error("WaitForSingleObject({CONTAINER_MUTEX}) failed ({wait:#x}): {err}")]
    MutexWait { wait: u32, err: io::Error },
    #[error("CryptAcquireContext: {0}")]
    CryptAcquireContext(io::Error),
    #[error("CertCreateSelfSignCertificate(RootCA) made an empty certificate")]
    EmptyRootCert,
    #[error("AcquireCredentialsHandle {0}")]
    AcquireCredentials(String),
}

pub(super) fn os_error(what: &'static str) -> TlsError {
    TlsError::Os {
        what,
        err: io::Error::last_os_error(),
    }
}

/// The single per-process session Root CA, created once on first use.
pub(super) fn root_ca() -> Option<&'static RootCa> {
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

/// The base server leaf certificate and credentials, signed by `root_ca()`, minted on first
/// use and refreshed whenever `learn::generation()` advances.
pub(super) fn cert() -> Option<Arc<Cert>> {
    let ca = root_ca()?;
    let target_gen = super::learn::generation();
    if let Some(c) = crate::sys::lock(&STATE.cert).current_if_fresh(target_gen) {
        return Some(c);
    }
    let names = super::cert_names_owned();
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
pub(super) fn cert_for_host(host: &str) -> Option<Arc<Cert>> {
    let ca = root_ca()?;
    let norm = super::learn::normalize_host(host);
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

pub fn ready() -> bool {
    cert().is_some()
}
