//! Shared TLS constants, certificate/cache types, error type, and process-wide hook state.
//!
//! Leaf module imported one-way by `tls.rs` and its submodules so shared definitions never
//! create parent/child import cycles.

use std::collections::{BTreeMap, VecDeque};
use std::io;
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, LazyLock, OnceLock};

use peerparty_core::sync::traced::Mutex;
use windows_sys::Win32::Security::Authentication::Identity::FreeCredentialsHandle;
use windows_sys::Win32::Security::Credentials::SecHandle;
use windows_sys::Win32::Security::Cryptography::{CERT_CONTEXT, CertFreeCertificateContext};

use crate::sys::detour::DetourSlot;

pub(super) const MAX_DYNAMIC_CERTS: usize = 64;

pub(super) const X509_ASN_ENCODING: u32 = 1;
pub(super) const CERT_STORE_PROV_MEMORY: usize = 2;
pub(super) const CERT_STORE_PROV_SYSTEM_W: usize = 10;
pub(super) const CERT_STORE_ADD_ALWAYS: u32 = 4;

thread_local! {
    /// Set while this thread is in CertOpenStore or making the certificate: store opens
    /// from inside those are crypt32's or ours, and pass through.
    pub(super) static MAKING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(super) struct MakingGuard(bool);
impl Drop for MakingGuard {
    fn drop(&mut self) {
        MAKING.with(|m| m.set(self.0));
    }
}

pub(super) fn enter_making_guard() -> (MakingGuard, bool) {
    let nested = MAKING.with(|m| m.replace(true));
    (MakingGuard(nested), nested)
}
pub(in crate::https) const SECPKG_ATTR_STREAM_SIZES: u32 = 4;

pub(in crate::https) const SECBUFFER_EMPTY: u32 = 0;
pub(super) const SECBUFFER_DATA: u32 = 1;
pub(in crate::https) const SECBUFFER_TOKEN: u32 = 2;
pub(in crate::https) const SECBUFFER_EXTRA: u32 = 5;
pub(super) const SECBUFFER_STREAM_TRAILER: u32 = 6;
pub(super) const SECBUFFER_STREAM_HEADER: u32 = 7;

pub(super) const ASC_FLAGS: u32 = 0x4 // replay detect
    | 0x8 // sequence detect
    | 0x10 // confidentiality
    | 0x100 // allocate memory
    | 0x8000 // extended error
    | 0x10000; // stream

pub(in crate::https) const SEC_E_OK: i32 = 0;
pub(in crate::https) const SEC_I_CONTINUE_NEEDED: i32 = 0x0009_0312;
pub(super) const SEC_I_CONTEXT_EXPIRED: i32 = 0x0009_0317;
pub(in crate::https) const SEC_E_INCOMPLETE_MESSAGE: i32 = 0x8009_0318_u32 as i32;
/// DecryptMessage: a handshake message came (TLS 1.3's key updates and tickets, a TLS
/// 1.2 renegotiation): it goes back through AcceptSecurityContext.
pub(super) const SEC_I_RENEGOTIATE: i32 = 0x0009_0321;
/// The most handshake bytes held while waiting for a message to be whole.
pub(in crate::https) const MAX_HANDSHAKE: usize = 64 * 1024;

pub(super) const CONTAINER: &str = "peerparty-playfab";
/// Cross-process mutex serializing initialization of the shared `CONTAINER` key set.
/// Starts with `peerparty` (after `Local\`) so `instance.rs`'s `shared_on_purpose()`
/// prefix match never renames it per process.
pub(super) const CONTAINER_MUTEX: &str = "Local\\peerparty-tls-key-init";
pub(super) const CONTAINER_MUTEX_TIMEOUT_MS: u32 = 30_000;

pub(super) type GetChainFn = unsafe extern "system" fn(
    isize,
    *const CERT_CONTEXT,
    *const core::ffi::c_void,
    *mut core::ffi::c_void,
    *const core::ffi::c_void,
    u32,
    *const core::ffi::c_void,
    *mut *mut core::ffi::c_void,
) -> i32;

pub(super) type OpenStoreFn = unsafe extern "system" fn(
    *const u8,
    u32,
    usize,
    u32,
    *const core::ffi::c_void,
) -> *mut core::ffi::c_void;

/// Single per-process self-signed Root CA trusted in-process via `CertOpenStore("ROOT")`
/// and `CertGetCertificateChain`'s exclusive chain engine. All server leaf certs (base and
/// per-SNI dynamic certs) are signed by this CA so `reads_root_early` clients (UnityTls)
/// trust newly learned or probed hosts without re-reading the ROOT store.
pub(in crate::https) struct RootCa {
    pub(super) context: *mut CERT_CONTEXT,
    pub(super) encoded: Vec<u8>,
    pub(super) engine: isize,
}

// SAFETY: Read-only after creation; crypt32 certificate contexts and engine handles are thread-safe.
unsafe impl Send for RootCa {}
// SAFETY: Read-only after creation; crypt32 certificate contexts and engine handles are thread-safe.
unsafe impl Sync for RootCa {}

pub(in crate::https) struct Cert {
    pub(super) context: *mut CERT_CONTEXT,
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
    pub(super) current: Option<(u64, Arc<Cert>)>,
    pub(super) previous: VecDeque<Arc<Cert>>,
    /// Per-SNI leaf certs signed by `RootCa` for offline-probed or dynamically learned hosts.
    pub(super) by_host: BTreeMap<String, Arc<Cert>>,
}

impl CertCache {
    pub(super) const fn new() -> Self {
        Self {
            current: None,
            previous: VecDeque::new(),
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
    pub(super) ca: OnceLock<Option<RootCa>>,
    pub(super) ca_bundle: OnceLock<Option<std::path::PathBuf>>,
    pub(super) cert: LazyLock<Mutex<CertCache>>,
    pub(super) pin: OnceLock<Option<std::ffi::CString>>,
    pub(super) get_chain: DetourSlot<GetChainFn>,
    /// Where crypt32's `CertGetCertificateChain` is, noted when crypt32 loads.
    pub(super) chain_target: AtomicUsize,
    pub(super) open_store: DetourSlot<OpenStoreFn>,
    /// Where crypt32's `CertOpenStore` is, noted when crypt32 loads.
    pub(super) open_store_target: AtomicUsize,
}

impl TlsState {
    const fn new() -> Self {
        Self {
            ca: OnceLock::new(),
            ca_bundle: OnceLock::new(),
            cert: LazyLock::new(|| Mutex::new("https.tls.cert", CertCache::new())),
            pin: OnceLock::new(),
            get_chain: DetourSlot::new(),
            chain_target: AtomicUsize::new(0),
            open_store: DetourSlot::new(),
            open_store_target: AtomicUsize::new(0),
        }
    }
}

pub(super) static STATE: TlsState = TlsState::new();

#[derive(Debug, thiserror::Error)]
pub(in crate::https) enum TlsError {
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

pub(in crate::https) fn os_error(what: &'static str) -> TlsError {
    TlsError::Os {
        what,
        err: io::Error::last_os_error(),
    }
}
