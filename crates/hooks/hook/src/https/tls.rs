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
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, OnceLock};

use peerparty_core::sync::traced::Mutex;

use windows_sys::Win32::Foundation::{
    CloseHandle, HANDLE, INVALID_HANDLE_VALUE, WAIT_ABANDONED, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::Authentication::Identity::{
    AcquireCredentialsHandleW, FreeCredentialsHandle, SCHANNEL_CRED, UNISP_NAME_W,
};
use windows_sys::Win32::Security::Credentials::SecHandle;
use windows_sys::Win32::Security::Cryptography::{
    CERT_ALT_NAME_ENTRY, CERT_ALT_NAME_ENTRY_0, CERT_ALT_NAME_INFO, CERT_BASIC_CONSTRAINTS2_INFO,
    CERT_CHAIN_ENGINE_CONFIG, CERT_CONTEXT, CERT_EXTENSION, CERT_EXTENSIONS, CERT_INFO,
    CRYPT_ALGORITHM_IDENTIFIER, CRYPT_INTEGER_BLOB, CRYPT_KEY_PROV_INFO,
    CertAddCertificateContextToStore, CertCloseStore, CertCreateCertificateChainEngine,
    CertCreateCertificateContext, CertCreateSelfSignCertificate, CertFreeCertificateContext,
    CertOpenStore, CertSetCertificateContextProperty, CertStrToNameW, CryptAcquireContextW,
    CryptDestroyKey, CryptEncodeObjectEx, CryptGenKey, CryptGetUserKey, CryptReleaseContext,
    CryptSignAndEncodeCertificate, MS_ENH_RSA_AES_PROV_W, X509_ALTERNATE_NAME,
    X509_BASIC_CONSTRAINTS2, X509_CERT_TO_BE_SIGNED,
};
use windows_sys::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};

use crate::log;
use crate::sys::detour::DetourSlot;
use crate::sys::win::wide;

mod ca_bundle;
mod root_store;
mod stream;
#[cfg(test)]
mod tests;
mod trust;

use ca_bundle::export_ca_bundle;
pub(crate) use ca_bundle::{preseed_ca_bundle_env, session_ca_pem_path};
use root_store::OpenStoreFn;
pub(crate) use root_store::{arm_root_store, note_open_store};
pub(crate) use stream::TlsStream;
pub(super) use stream::{buf, desc, read_more};
use trust::GetChainFn;
pub(crate) use trust::{arm_crypt32, curl_pin, is_peerparty, note_crypt32};

const ROOT_CA_SUBJECT: &str = "CN=PeerParty Local Root CA";
const CONTAINER: &str = "peerparty-playfab";
/// Cross-process mutex serializing initialization of the shared `CONTAINER` key set.
/// Starts with `peerparty` (after `Local\`) so `instance.rs`'s `shared_on_purpose()`
/// prefix match never renames it per process.
const CONTAINER_MUTEX: &str = "Local\\peerparty-tls-key-init";
const CONTAINER_MUTEX_TIMEOUT_MS: u32 = 30_000;
pub(super) const MAX_DYNAMIC_CERTS: usize = 64;

pub(super) const X509_ASN_ENCODING: u32 = 1;
const CERT_V3: u32 = 2;
const CERT_KEY_PROV_INFO_PROP_ID: u32 = 2;
const CERT_X500_NAME_STR: u32 = 3;
const PROV_RSA_AES: u32 = 24;
const CRYPT_NEWKEYSET: u32 = 0x8;
/// NTE_EXISTS: the key set is already there.
const NTE_EXISTS: i32 = 0x8009000F_u32 as i32;
const AT_KEYEXCHANGE: u32 = 1;
const CERT_ALT_NAME_DNS_NAME: u32 = 3;
pub(super) const CERT_STORE_PROV_MEMORY: usize = 2;
pub(super) const CERT_STORE_ADD_ALWAYS: u32 = 4;
const SECPKG_CRED_INBOUND: u32 = 1;
const SP_PROT_TLS1_2_SERVER: u32 = 0x400;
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

/// Monotonic serial number for leaf certificates signed by the session Root CA.
static NEXT_SERIAL: AtomicU64 = AtomicU64::new(0x1000);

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
            && let Some(first_key) = self.by_host.keys().next().cloned()
            && let Some(evicted) = self.by_host.remove(&first_key)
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
    drop(minted);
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
    let names = vec![norm.clone()];
    let minted = match make_leaf_cert(ca, &norm, &names) {
        Ok(c) => Arc::new(c),
        Err(e) => {
            log!("https tls dynamic cert for {norm} failed: {e}");
            return cert();
        }
    };
    let stored = crate::sys::lock(&STATE.cert).store_host(norm, Arc::clone(&minted));
    drop(minted);
    Some(stored)
}

pub fn ready() -> bool {
    cert().is_some()
}

struct KeyContainerLock(HANDLE);

impl KeyContainerLock {
    fn acquire() -> Result<Option<Self>, TlsError> {
        let name = wide(CONTAINER_MUTEX);
        // SAFETY: `name` is a NUL-terminated UTF-16 mutex name.
        let handle = unsafe { CreateMutexW(ptr::null(), 0, name.as_ptr()) };
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            log!(
                "https: CreateMutexW({CONTAINER_MUTEX}) failed ({}); continuing without cross-process lock",
                io::Error::last_os_error()
            );
            return Ok(None);
        }
        // SAFETY: `handle` is a valid non-null mutex handle.
        let wait = unsafe { WaitForSingleObject(handle, CONTAINER_MUTEX_TIMEOUT_MS) };
        if wait == WAIT_OBJECT_0 || wait == WAIT_ABANDONED {
            if wait == WAIT_ABANDONED {
                log!("https: recovered abandoned TLS key-container mutex");
            }
            Ok(Some(Self(handle)))
        } else if wait == WAIT_TIMEOUT {
            // SAFETY: `handle` is an owned mutex handle closed once on timeout.
            unsafe { CloseHandle(handle) };
            Err(TlsError::MutexTimeout)
        } else {
            let err = io::Error::last_os_error();
            // SAFETY: `handle` is an owned mutex handle closed once on failure.
            unsafe { CloseHandle(handle) };
            Err(TlsError::MutexWait { wait, err })
        }
    }
}

impl Drop for KeyContainerLock {
    fn drop(&mut self) {
        // SAFETY: `self.0` is an owned acquired mutex handle released and closed once on drop.
        unsafe {
            ReleaseMutex(self.0);
            CloseHandle(self.0);
        }
    }
}

struct Prov(usize);
impl Drop for Prov {
    fn drop(&mut self) {
        // SAFETY: `self.0` is an owned crypto provider handle released once on drop.
        unsafe { CryptReleaseContext(self.0, 0) };
    }
}

fn acquire_key_provider() -> Result<Prov, TlsError> {
    let container = wide(CONTAINER);
    let mut prov = 0usize;
    // SAFETY: `container` and `MS_ENH_RSA_AES_PROV_W` are NUL-terminated UTF-16; `prov` and `key` are valid writable locals; `key` is destroyed before return.
    unsafe {
        let open = |prov: &mut usize, flags: u32| {
            CryptAcquireContextW(
                prov,
                container.as_ptr(),
                MS_ENH_RSA_AES_PROV_W,
                PROV_RSA_AES,
                flags,
            ) != 0
        };
        // The key set is the Windows account's, shared by every process: another one
        // (a second copy of the game, another test run) can make it between our open
        // and our create. Then it's there to open.
        if !open(&mut prov, 0) && !open(&mut prov, CRYPT_NEWKEYSET) {
            let made = io::Error::last_os_error();
            if made.raw_os_error() != Some(NTE_EXISTS) || !open(&mut prov, 0) {
                return Err(TlsError::CryptAcquireContext(made));
            }
            log!("https: another process made the key set at the same moment; using it");
        }
        let prov_guard = Prov(prov);
        let mut key = 0usize;
        if CryptGetUserKey(prov, AT_KEYEXCHANGE, &mut key) == 0
            && CryptGenKey(prov, AT_KEYEXCHANGE, 2048 << 16, &mut key) == 0
        {
            return Err(os_error("CryptGenKey"));
        }
        CryptDestroyKey(key);
        Ok(prov_guard)
    }
}

fn encode_x500_name(subject_str: &str) -> Result<Vec<u8>, TlsError> {
    let subject = wide(subject_str);
    let mut name_len = 0u32;
    // SAFETY: `subject` is NUL-terminated UTF-16; first call queries required length, second writes into `name`.
    unsafe {
        if CertStrToNameW(
            X509_ASN_ENCODING,
            subject.as_ptr(),
            CERT_X500_NAME_STR,
            ptr::null(),
            ptr::null_mut(),
            &mut name_len,
            ptr::null_mut(),
        ) == 0
        {
            return Err(os_error("CertStrToName"));
        }
        let mut name = vec![0u8; name_len as usize];
        if CertStrToNameW(
            X509_ASN_ENCODING,
            subject.as_ptr(),
            CERT_X500_NAME_STR,
            ptr::null(),
            name.as_mut_ptr(),
            &mut name_len,
            ptr::null_mut(),
        ) == 0
        {
            return Err(os_error("CertStrToName"));
        }
        name.truncate(name_len as usize);
        Ok(name)
    }
}

fn encode_san_extension(dns_names: &[String]) -> Result<Vec<u8>, TlsError> {
    let mut dns: Vec<Vec<u16>> = dns_names.iter().map(|n| wide(n)).collect();
    let mut entries: Vec<CERT_ALT_NAME_ENTRY> = dns
        .iter_mut()
        .map(|d| CERT_ALT_NAME_ENTRY {
            dwAltNameChoice: CERT_ALT_NAME_DNS_NAME,
            Anonymous: CERT_ALT_NAME_ENTRY_0 {
                pwszDNSName: d.as_mut_ptr(),
            },
        })
        .collect();
    let alt = CERT_ALT_NAME_INFO {
        cAltEntry: entries.len() as u32,
        rgAltEntry: entries.as_mut_ptr(),
    };
    let mut alt_len = 0u32;
    // SAFETY: `alt`, `entries`, and `dns` live across both calls; first queries length, second writes into `alt_der`.
    unsafe {
        if CryptEncodeObjectEx(
            X509_ASN_ENCODING,
            X509_ALTERNATE_NAME,
            &alt as *const _ as *const _,
            0,
            ptr::null(),
            ptr::null_mut(),
            &mut alt_len,
        ) == 0
        {
            return Err(os_error("CryptEncodeObjectEx(SAN)"));
        }
        let mut alt_der = vec![0u8; alt_len as usize];
        if CryptEncodeObjectEx(
            X509_ASN_ENCODING,
            X509_ALTERNATE_NAME,
            &alt as *const _ as *const _,
            0,
            ptr::null(),
            alt_der.as_mut_ptr().cast(),
            &mut alt_len,
        ) == 0
        {
            return Err(os_error("CryptEncodeObjectEx(SAN)"));
        }
        alt_der.truncate(alt_len as usize);
        Ok(alt_der)
    }
}

fn make_root_ca() -> Result<RootCa, TlsError> {
    let _container_lock = KeyContainerLock::acquire()?;
    let prov = acquire_key_provider()?;

    let mut name = encode_x500_name(ROOT_CA_SUBJECT)?;
    let name_blob = CRYPT_INTEGER_BLOB {
        cbData: name.len() as u32,
        pbData: name.as_mut_ptr(),
    };

    // BasicConstraints: CA=TRUE (critical) so both CryptoAPI and mbedTLS (UnityTls)
    // accept leaf certs signed by this Root CA.
    let bc = CERT_BASIC_CONSTRAINTS2_INFO {
        fCA: 1,
        fPathLenConstraint: 0,
        dwPathLenConstraint: 0,
    };
    let mut bc_len = 0u32;
    let mut bc_der;
    // SAFETY: `bc` is initialized for the duration of both calls, `bc_der` is sized to the
    // returned `bc_len`, and `bc_len` is valid for writing.
    unsafe {
        if CryptEncodeObjectEx(
            X509_ASN_ENCODING,
            X509_BASIC_CONSTRAINTS2,
            &bc as *const _ as *const _,
            0,
            ptr::null(),
            ptr::null_mut(),
            &mut bc_len,
        ) == 0
        {
            return Err(os_error("CryptEncodeObjectEx(BasicConstraints2)"));
        }
        bc_der = vec![0u8; bc_len as usize];
        if CryptEncodeObjectEx(
            X509_ASN_ENCODING,
            X509_BASIC_CONSTRAINTS2,
            &bc as *const _ as *const _,
            0,
            ptr::null(),
            bc_der.as_mut_ptr().cast(),
            &mut bc_len,
        ) == 0
        {
            return Err(os_error("CryptEncodeObjectEx(BasicConstraints2)"));
        }
        bc_der.truncate(bc_len as usize);
    }
    // DER BIT STRING for KeyUsage: keyCertSign (bit 5) | cRLSign (bit 6), 1 unused bit.
    // OpenSSL 1.0.2 with X509_V_FLAG_X509_STRICT rejects v3 CAs without KeyUsage (INVALID_CA).
    let mut ku_der: [u8; 4] = [0x03, 0x02, 0x01, 0x06];
    let mut ext_list = [
        CERT_EXTENSION {
            pszObjId: c"2.5.29.19".as_ptr() as *mut u8,
            fCritical: 1,
            Value: CRYPT_INTEGER_BLOB {
                cbData: bc_der.len() as u32,
                pbData: bc_der.as_mut_ptr(),
            },
        },
        CERT_EXTENSION {
            pszObjId: c"2.5.29.15".as_ptr() as *mut u8,
            fCritical: 1,
            Value: CRYPT_INTEGER_BLOB {
                cbData: ku_der.len() as u32,
                pbData: ku_der.as_mut_ptr(),
            },
        },
    ];
    let exts = CERT_EXTENSIONS {
        cExtension: ext_list.len() as u32,
        rgExtension: ext_list.as_mut_ptr(),
    };

    let mut container_w = wide(CONTAINER);
    let mut provider_w = wide("Microsoft Enhanced RSA and AES Cryptographic Provider");
    let key_info = CRYPT_KEY_PROV_INFO {
        pwszContainerName: container_w.as_mut_ptr(),
        pwszProvName: provider_w.as_mut_ptr(),
        dwProvType: PROV_RSA_AES,
        dwFlags: 0,
        cProvParam: 0,
        rgProvParam: ptr::null_mut(),
        dwKeySpec: AT_KEYEXCHANGE,
    };
    let alg = CRYPT_ALGORITHM_IDENTIFIER {
        pszObjId: c"1.2.840.113549.1.1.11".as_ptr() as *mut u8, // sha256RSA
        Parameters: CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: ptr::null_mut(),
        },
    };
    // SAFETY: `prov.0` is an open provider handle, and `name_blob`, `key_info`, `alg`, and
    // `exts` point to live local buffers for the duration of the call.
    let context = unsafe {
        CertCreateSelfSignCertificate(
            prov.0,
            &name_blob,
            0,
            &key_info,
            &alg,
            ptr::null(),
            ptr::null(),
            &exts,
        )
    };
    if context.is_null() {
        return Err(os_error("CertCreateSelfSignCertificate(RootCA)"));
    }
    // SAFETY: `context` was just checked to be non-null and is owned by this function.
    if unsafe {
        (*context).pbCertEncoded.is_null()
            || (*context).cbCertEncoded == 0
            || (*context).pCertInfo.is_null()
    } {
        // SAFETY: `context` is valid and owned by this function; we return immediately after.
        unsafe { CertFreeCertificateContext(context) };
        return Err(TlsError::EmptyRootCert);
    }
    // SAFETY: `pbCertEncoded` was just checked non-null and `cbCertEncoded` non-zero.
    let encoded = unsafe {
        std::slice::from_raw_parts((*context).pbCertEncoded, (*context).cbCertEncoded as usize)
            .to_vec()
    };

    // A chain engine whose sole trusted root is this session Root CA.
    // SAFETY: Opening an in-memory certificate store requires no extra parameters.
    let store = unsafe { CertOpenStore(CERT_STORE_PROV_MEMORY as _, 0, 0, 0, ptr::null()) };
    if store.is_null() {
        let err = os_error("CertOpenStore");
        // SAFETY: `context` is valid and owned by this function; we return immediately after.
        unsafe { CertFreeCertificateContext(context) };
        return Err(err);
    }
    // SAFETY: Both `store` and `context` are valid non-null handles.
    if unsafe {
        CertAddCertificateContextToStore(store, context, CERT_STORE_ADD_ALWAYS, ptr::null_mut())
    } == 0
    {
        let err = os_error("CertAddCertificateContextToStore");
        // SAFETY: `store` and `context` are valid and owned by this function on error.
        unsafe {
            CertCloseStore(store, 0);
            CertFreeCertificateContext(context);
        }
        return Err(err);
    }
    // SAFETY: `CERT_CHAIN_ENGINE_CONFIG` is a plain Win32 struct valid when zero-initialized.
    let mut config: CERT_CHAIN_ENGINE_CONFIG = unsafe { std::mem::zeroed() };
    config.cbSize = std::mem::size_of::<CERT_CHAIN_ENGINE_CONFIG>() as u32;
    config.hExclusiveRoot = store;
    let mut engine = ptr::null_mut();
    // SAFETY: `config` is initialized with `cbSize` and a valid `store` handle; `engine` is out.
    if unsafe { CertCreateCertificateChainEngine(&config, &mut engine) } == 0 {
        let err = os_error("CertCreateCertificateChainEngine");
        // SAFETY: `store` and `context` are valid and owned by this function on error.
        unsafe {
            CertCloseStore(store, 0);
            CertFreeCertificateContext(context);
        }
        return Err(err);
    }
    Ok(RootCa {
        context,
        encoded,
        engine: engine as isize,
    })
}

pub(super) fn make_leaf_cert(
    ca: &RootCa,
    subject_cn: &str,
    dns_names: &[String],
) -> Result<Cert, TlsError> {
    let _container_lock = KeyContainerLock::acquire()?;
    let prov = acquire_key_provider()?;

    let mut subject_der = encode_x500_name(&format!("CN={subject_cn}"))?;
    let mut alt_der = encode_san_extension(dns_names)?;
    let mut san_ext = CERT_EXTENSION {
        pszObjId: c"2.5.29.17".as_ptr() as *mut u8,
        fCritical: 0,
        Value: CRYPT_INTEGER_BLOB {
            cbData: alt_der.len() as u32,
            pbData: alt_der.as_mut_ptr(),
        },
    };
    let serial_num = NEXT_SERIAL.fetch_add(1, Ordering::Relaxed);
    let mut serial_bytes = serial_num.to_le_bytes();
    // Keep MSB clear so the ASN.1 INTEGER is strictly positive.
    serial_bytes[7] &= 0x7F;

    let alg = CRYPT_ALGORITHM_IDENTIFIER {
        pszObjId: c"1.2.840.113549.1.1.11".as_ptr() as *mut u8, // sha256RSA
        Parameters: CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: ptr::null_mut(),
        },
    };

    // SAFETY: `ca.context` is a valid root certificate context whose `pCertInfo` was verified
    // non-null when `RootCa` was constructed, and `ca` outlives this call.
    let ca_info = unsafe { &*(*ca.context).pCertInfo };
    // SAFETY: `CERT_INFO` is a plain Win32 struct valid when zero-initialized.
    let mut cert_info: CERT_INFO = unsafe { std::mem::zeroed() };
    cert_info.dwVersion = CERT_V3;
    cert_info.SerialNumber = CRYPT_INTEGER_BLOB {
        cbData: serial_bytes.len() as u32,
        pbData: serial_bytes.as_mut_ptr(),
    };
    cert_info.SignatureAlgorithm = alg;
    cert_info.Issuer = ca_info.Subject;
    cert_info.NotBefore = ca_info.NotBefore;
    cert_info.NotAfter = ca_info.NotAfter;
    cert_info.Subject = CRYPT_INTEGER_BLOB {
        cbData: subject_der.len() as u32,
        pbData: subject_der.as_mut_ptr(),
    };
    cert_info.SubjectPublicKeyInfo = ca_info.SubjectPublicKeyInfo;
    cert_info.cExtension = 1;
    cert_info.rgExtension = &mut san_ext;

    let mut encoded_len = 0u32;
    let mut encoded;
    // SAFETY: `prov.0` is an open provider handle, `cert_info` and `alg` reference live local
    // buffers, and `encoded` is allocated to the returned `encoded_len`.
    unsafe {
        if CryptSignAndEncodeCertificate(
            prov.0,
            AT_KEYEXCHANGE,
            X509_ASN_ENCODING,
            X509_CERT_TO_BE_SIGNED,
            &cert_info as *const _ as *const _,
            &alg,
            ptr::null(),
            ptr::null_mut(),
            &mut encoded_len,
        ) == 0
        {
            return Err(os_error("CryptSignAndEncodeCertificate"));
        }
        encoded = vec![0u8; encoded_len as usize];
        if CryptSignAndEncodeCertificate(
            prov.0,
            AT_KEYEXCHANGE,
            X509_ASN_ENCODING,
            X509_CERT_TO_BE_SIGNED,
            &cert_info as *const _ as *const _,
            &alg,
            ptr::null(),
            encoded.as_mut_ptr(),
            &mut encoded_len,
        ) == 0
        {
            return Err(os_error("CryptSignAndEncodeCertificate"));
        }
        encoded.truncate(encoded_len as usize);
    }

    // SAFETY: `encoded` contains a valid DER-encoded X.509 certificate of length `encoded.len()`.
    let context = unsafe {
        CertCreateCertificateContext(X509_ASN_ENCODING, encoded.as_ptr(), encoded.len() as u32)
    };
    if context.is_null() {
        return Err(os_error("CertCreateCertificateContext"));
    }

    let mut container_w = wide(CONTAINER);
    let mut provider_w = wide("Microsoft Enhanced RSA and AES Cryptographic Provider");
    let key_info = CRYPT_KEY_PROV_INFO {
        pwszContainerName: container_w.as_mut_ptr(),
        pwszProvName: provider_w.as_mut_ptr(),
        dwProvType: PROV_RSA_AES,
        dwFlags: 0,
        cProvParam: 0,
        rgProvParam: ptr::null_mut(),
        dwKeySpec: AT_KEYEXCHANGE,
    };
    // SAFETY: `context` is valid and non-null, and `key_info` points to live local buffers.
    if unsafe {
        CertSetCertificateContextProperty(
            context,
            CERT_KEY_PROV_INFO_PROP_ID,
            0,
            &key_info as *const _ as *const _,
        )
    } == 0
    {
        let err = os_error("CertSetCertificateContextProperty");
        // SAFETY: `context` is valid and owned by this function on error.
        unsafe { CertFreeCertificateContext(context) };
        return Err(err);
    }

    // SChannel server credentials.
    let mut creds_cert = context;
    // SAFETY: `SCHANNEL_CRED` is a plain Win32 struct valid when zero-initialized.
    let mut sc: SCHANNEL_CRED = unsafe { std::mem::zeroed() };
    sc.dwVersion = 4;
    sc.cCreds = 1;
    sc.paCred = &mut creds_cert;
    sc.grbitEnabledProtocols = SP_PROT_TLS1_2_SERVER;
    let mut credentials = SecHandle {
        dwLower: 0,
        dwUpper: 0,
    };
    // SAFETY: `UNISP_NAME_W` is a static wide string, `sc` and `creds_cert` live for the call,
    // and `credentials` is a valid out-parameter.
    let rc = unsafe {
        AcquireCredentialsHandleW(
            ptr::null(),
            UNISP_NAME_W,
            SECPKG_CRED_INBOUND,
            ptr::null(),
            &sc as *const _ as *const _,
            None,
            ptr::null(),
            &mut credentials,
            ptr::null_mut(),
        )
    };
    if rc != SEC_E_OK {
        // SAFETY: `context` is valid and owned by this function on error.
        unsafe { CertFreeCertificateContext(context) };
        return Err(TlsError::AcquireCredentials(format!("{rc:#x}")));
    }
    Ok(Cert {
        context,
        encoded,
        engine: ca.engine,
        credentials,
    })
}
