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
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, OnceLock};

use peerparty_core::sync::traced::Mutex;

use windows_sys::Win32::Foundation::{
    CloseHandle, HANDLE, INVALID_HANDLE_VALUE, WAIT_ABANDONED, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::Authentication::Identity::{
    AcceptSecurityContext, AcquireCredentialsHandleW, DecryptMessage, DeleteSecurityContext,
    EncryptMessage, FreeContextBuffer, FreeCredentialsHandle, QueryContextAttributesW,
    SCHANNEL_CRED, SecBuffer, SecBufferDesc, SecPkgContext_StreamSizes, UNISP_NAME_W,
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
use crate::sys::pe::Export;
use crate::sys::win::{LastErrorGuard, wide};

const ROOT_CA_SUBJECT: &str = "CN=PeerParty Local Root CA";
const CONTAINER: &str = "peerparty-playfab";
/// Cross-process mutex serializing initialization of the shared `CONTAINER` key set.
/// Starts with `peerparty` (after `Local\`) so `instance.rs`'s `shared_on_purpose()`
/// prefix match never renames it per process.
const CONTAINER_MUTEX: &str = "Local\\peerparty-tls-key-init";
const CONTAINER_MUTEX_TIMEOUT_MS: u32 = 30_000;
const MAX_DYNAMIC_CERTS: usize = 64;

const X509_ASN_ENCODING: u32 = 1;
const CERT_V3: u32 = 2;
const CERT_KEY_PROV_INFO_PROP_ID: u32 = 2;
const CERT_X500_NAME_STR: u32 = 3;
const PROV_RSA_AES: u32 = 24;
const CRYPT_NEWKEYSET: u32 = 0x8;
/// NTE_EXISTS: the key set is already there.
const NTE_EXISTS: i32 = 0x8009000F_u32 as i32;
const AT_KEYEXCHANGE: u32 = 1;
const CERT_ALT_NAME_DNS_NAME: u32 = 3;
const CERT_STORE_PROV_MEMORY: usize = 2;
const CERT_STORE_ADD_ALWAYS: u32 = 4;
const SECPKG_CRED_INBOUND: u32 = 1;
const SP_PROT_TLS1_2_SERVER: u32 = 0x400;
pub(super) const SECPKG_ATTR_STREAM_SIZES: u32 = 4;

pub(super) const SECBUFFER_EMPTY: u32 = 0;
const SECBUFFER_DATA: u32 = 1;
pub(super) const SECBUFFER_TOKEN: u32 = 2;
pub(super) const SECBUFFER_EXTRA: u32 = 5;
const SECBUFFER_STREAM_TRAILER: u32 = 6;
const SECBUFFER_STREAM_HEADER: u32 = 7;

const ASC_FLAGS: u32 = 0x4 // replay detect
    | 0x8 // sequence detect
    | 0x10 // confidentiality
    | 0x100 // allocate memory
    | 0x8000 // extended error
    | 0x10000; // stream

pub(super) const SEC_E_OK: i32 = 0;
pub(super) const SEC_I_CONTINUE_NEEDED: i32 = 0x0009_0312;
const SEC_I_CONTEXT_EXPIRED: i32 = 0x0009_0317;
pub(super) const SEC_E_INCOMPLETE_MESSAGE: i32 = 0x8009_0318_u32 as i32;
/// DecryptMessage: a handshake message came (TLS 1.3's key updates and tickets, a TLS
/// 1.2 renegotiation): it goes back through AcceptSecurityContext.
const SEC_I_RENEGOTIATE: i32 = 0x0009_0321;
/// The most handshake bytes held while waiting for a message to be whole.
pub(super) const MAX_HANDSHAKE: usize = 64 * 1024;

/// Monotonic serial number for leaf certificates signed by the session Root CA.
static NEXT_SERIAL: AtomicU64 = AtomicU64::new(0x1000);

/// Single per-process self-signed Root CA trusted in-process via `CertOpenStore("ROOT")`
/// and `CertGetCertificateChain`'s exclusive chain engine. All server leaf certs (base and
/// per-SNI dynamic certs) are signed by this CA so `reads_root_early` clients (UnityTls)
/// trust newly learned or probed hosts without re-reading the ROOT store.
struct RootCa {
    context: *mut CERT_CONTEXT,
    encoded: Vec<u8>,
    engine: isize,
}

unsafe impl Send for RootCa {}
unsafe impl Sync for RootCa {}

struct Cert {
    #[cfg_attr(not(test), allow(dead_code))]
    context: *mut CERT_CONTEXT,
    encoded: Vec<u8>,
    /// Borrowed from `RootCa` (never freed per leaf cert).
    engine: isize,
    credentials: SecHandle,
}

// Read-only after creation; SChannel and crypt32 handles are usable from any thread.
unsafe impl Send for Cert {}
unsafe impl Sync for Cert {}

impl Drop for Cert {
    fn drop(&mut self) {
        if !self.context.is_null() {
            unsafe {
                FreeCredentialsHandle(&self.credentials);
                CertFreeCertificateContext(self.context);
            }
        }
    }
}

struct CertCache {
    current: Option<(u64, Arc<Cert>)>,
    previous: Vec<Arc<Cert>>,
    /// Per-SNI leaf certs signed by `RootCa` for offline-probed or dynamically learned hosts.
    by_host: BTreeMap<String, Arc<Cert>>,
}

impl CertCache {
    const fn new() -> Self {
        Self {
            current: None,
            previous: Vec::new(),
            by_host: BTreeMap::new(),
        }
    }

    fn current_if_fresh(&self, target_gen: u64) -> Option<Arc<Cert>> {
        let (cert_gen, cert) = self.current.as_ref()?;
        (*cert_gen >= target_gen).then(|| Arc::clone(cert))
    }

    fn store(&mut self, target_gen: u64, cert: Arc<Cert>) -> Arc<Cert> {
        if let Some(existing) = self.current_if_fresh(target_gen) {
            return existing;
        }
        if let Some((_, old)) = self.current.replace((target_gen, Arc::clone(&cert))) {
            self.push_previous(old);
        }
        cert
    }

    fn push_previous(&mut self, cert: Arc<Cert>) {
        if self.previous.len() >= MAX_DYNAMIC_CERTS {
            self.previous.remove(0);
        }
        self.previous.push(cert);
    }

    fn get_host(&self, host: &str) -> Option<Arc<Cert>> {
        self.by_host.get(host).cloned()
    }

    fn store_host(&mut self, host: String, cert: Arc<Cert>) -> Arc<Cert> {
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

    fn match_encoded(&self, bytes: &[u8]) -> Option<isize> {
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
struct TlsState {
    ca: OnceLock<Option<RootCa>>,
    ca_bundle: OnceLock<Option<std::path::PathBuf>>,
    cert: LazyLock<Mutex<CertCache>>,
    pin: OnceLock<Option<std::ffi::CString>>,
    get_chain: DetourSlot<GetChainFn>,
    /// Where crypt32's `CertGetCertificateChain` is, noted when crypt32 loads.
    chain_target: std::sync::atomic::AtomicUsize,
    open_store: DetourSlot<OpenStoreFn>,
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

static STATE: TlsState = TlsState::new();

pub(super) fn os_error(what: &str) -> String {
    format!("{what}: {}", io::Error::last_os_error())
}

/// The single per-process session Root CA, created once on first use.
fn root_ca() -> Option<&'static RootCa> {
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
fn cert() -> Option<Arc<Cert>> {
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
fn cert_for_host(host: &str) -> Option<Arc<Cert>> {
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
    fn acquire() -> Result<Option<Self>, String> {
        let name = wide(CONTAINER_MUTEX);
        let handle = unsafe { CreateMutexW(ptr::null(), 0, name.as_ptr()) };
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            log!(
                "https: CreateMutexW({CONTAINER_MUTEX}) failed ({}); continuing without cross-process lock",
                io::Error::last_os_error()
            );
            return Ok(None);
        }
        let wait = unsafe { WaitForSingleObject(handle, CONTAINER_MUTEX_TIMEOUT_MS) };
        if wait == WAIT_OBJECT_0 || wait == WAIT_ABANDONED {
            if wait == WAIT_ABANDONED {
                log!("https: recovered abandoned TLS key-container mutex");
            }
            Ok(Some(Self(handle)))
        } else if wait == WAIT_TIMEOUT {
            unsafe { CloseHandle(handle) };
            Err(format!(
                "WaitForSingleObject({CONTAINER_MUTEX}) timed out after {CONTAINER_MUTEX_TIMEOUT_MS}ms"
            ))
        } else {
            let err = io::Error::last_os_error();
            unsafe { CloseHandle(handle) };
            Err(format!(
                "WaitForSingleObject({CONTAINER_MUTEX}) failed ({wait:#x}): {err}"
            ))
        }
    }
}

impl Drop for KeyContainerLock {
    fn drop(&mut self) {
        unsafe {
            ReleaseMutex(self.0);
            CloseHandle(self.0);
        }
    }
}

struct Prov(usize);
impl Drop for Prov {
    fn drop(&mut self) {
        unsafe { CryptReleaseContext(self.0, 0) };
    }
}

fn acquire_key_provider() -> Result<Prov, String> {
    let container = wide(CONTAINER);
    let mut prov = 0usize;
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
                return Err(format!("CryptAcquireContext: {made}"));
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

fn encode_x500_name(subject_str: &str) -> Result<Vec<u8>, String> {
    let subject = wide(subject_str);
    let mut name_len = 0u32;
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

fn encode_san_extension(dns_names: &[String]) -> Result<Vec<u8>, String> {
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

fn make_root_ca() -> Result<RootCa, String> {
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
    let mut ext = CERT_EXTENSION {
        pszObjId: c"2.5.29.19".as_ptr() as *mut u8,
        fCritical: 1,
        Value: CRYPT_INTEGER_BLOB {
            cbData: bc_der.len() as u32,
            pbData: bc_der.as_mut_ptr(),
        },
    };
    let exts = CERT_EXTENSIONS {
        cExtension: 1,
        rgExtension: &mut ext,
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
    if unsafe {
        (*context).pbCertEncoded.is_null()
            || (*context).cbCertEncoded == 0
            || (*context).pCertInfo.is_null()
    } {
        unsafe { CertFreeCertificateContext(context) };
        return Err("CertCreateSelfSignCertificate(RootCA) made an empty certificate".into());
    }
    let encoded = unsafe {
        std::slice::from_raw_parts((*context).pbCertEncoded, (*context).cbCertEncoded as usize)
            .to_vec()
    };

    // A chain engine whose sole trusted root is this session Root CA.
    let store = unsafe { CertOpenStore(CERT_STORE_PROV_MEMORY as _, 0, 0, 0, ptr::null()) };
    if store.is_null() {
        let err = os_error("CertOpenStore");
        unsafe { CertFreeCertificateContext(context) };
        return Err(err);
    }
    if unsafe {
        CertAddCertificateContextToStore(store, context, CERT_STORE_ADD_ALWAYS, ptr::null_mut())
    } == 0
    {
        let err = os_error("CertAddCertificateContextToStore");
        unsafe {
            CertCloseStore(store, 0);
            CertFreeCertificateContext(context);
        }
        return Err(err);
    }
    let mut config: CERT_CHAIN_ENGINE_CONFIG = unsafe { std::mem::zeroed() };
    config.cbSize = std::mem::size_of::<CERT_CHAIN_ENGINE_CONFIG>() as u32;
    config.hExclusiveRoot = store;
    let mut engine = ptr::null_mut();
    if unsafe { CertCreateCertificateChainEngine(&config, &mut engine) } == 0 {
        let err = os_error("CertCreateCertificateChainEngine");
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

fn make_leaf_cert(ca: &RootCa, subject_cn: &str, dns_names: &[String]) -> Result<Cert, String> {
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

    let ca_info = unsafe { &*(*ca.context).pCertInfo };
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
        unsafe { CertFreeCertificateContext(context) };
        return Err(err);
    }

    // SChannel server credentials.
    let mut creds_cert = context;
    let mut sc: SCHANNEL_CRED = unsafe { std::mem::zeroed() };
    sc.dwVersion = 4;
    sc.cCreds = 1;
    sc.paCred = &mut creds_cert;
    sc.grbitEnabledProtocols = SP_PROT_TLS1_2_SERVER;
    let mut credentials = SecHandle {
        dwLower: 0,
        dwUpper: 0,
    };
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
        unsafe { CertFreeCertificateContext(context) };
        return Err(format!("AcquireCredentialsHandle {rc:#x}"));
    }
    Ok(Cert {
        context,
        encoded,
        engine: ca.engine,
        credentials,
    })
}

// ---- trust: crypt32's CertGetCertificateChain ----

type GetChainFn = unsafe extern "system" fn(
    isize,
    *const CERT_CONTEXT,
    *const core::ffi::c_void,
    *mut core::ffi::c_void,
    *const core::ffi::c_void,
    u32,
    *const core::ffi::c_void,
    *mut *mut core::ffi::c_void,
) -> i32;

/// Notes crypt32's `CertGetCertificateChain` without touching it; it's hooked only once
/// the local HTTPS server starts (`arm_crypt32`), for compatibility, and then changes
/// the chain only for PeerParty's own certificate.
pub fn note_crypt32(exports: &[Export]) -> bool {
    let Some(e) = exports.iter().find(|e| e.name == "CertGetCertificateChain") else {
        return false;
    };
    STATE
        .chain_target
        .store(e.addr as usize, std::sync::atomic::Ordering::Relaxed);
    true
}

/// Hooks the noted `CertGetCertificateChain` (once). 1 if it's hooked now.
pub fn arm_crypt32() -> usize {
    if STATE.get_chain.is_armed() {
        return 1;
    }
    let addr = STATE
        .chain_target
        .load(std::sync::atomic::Ordering::Relaxed);
    usize::from(
        STATE
            .get_chain
            .arm_at(addr, detour_get_chain, "https", "CertGetCertificateChain"),
    )
}

/// Whether a certificate is the server's own (for the GDK's pin check, xboxlive/ui.rs,
/// and the client's refusal to talk to itself).
pub fn is_peerparty(context: *const CERT_CONTEXT) -> bool {
    is_ours(context).is_some()
}

/// The certificate's public key as curl's `CURLOPT_PINNEDPUBLICKEY` takes it: `sha256//`
/// and the base64 of the SHA-256 of its DER SubjectPublicKeyInfo. A curl whose own
/// certificate checks are off for PeerParty's hosts still talks only to the server with
/// this key (curl/tls.rs).
pub fn curl_pin() -> Option<&'static std::ffi::CStr> {
    STATE
        .pin
        .get_or_init(|| {
            let c = cert()?;
            let der = public_key_info(&c)?;
            let hash = crate::util::crypto::sha256(&der);
            std::ffi::CString::new(format!("sha256//{}", crate::util::encoding::base64(&hash))).ok()
        })
        .as_deref()
}

/// The certificate's SubjectPublicKeyInfo, DER-encoded.
fn public_key_info(cert: &Cert) -> Option<Vec<u8>> {
    use windows_sys::Win32::Security::Cryptography::X509_PUBLIC_KEY_INFO;
    if cert.context.is_null() {
        return None;
    }
    // SAFETY: the context is the certificate made in make_cert, never freed.
    let info = unsafe { (*cert.context).pCertInfo };
    if info.is_null() {
        return None;
    }
    let spki = unsafe { &raw const (*info).SubjectPublicKeyInfo };
    let mut len = 0u32;
    unsafe {
        if CryptEncodeObjectEx(
            X509_ASN_ENCODING,
            X509_PUBLIC_KEY_INFO,
            spki.cast(),
            0,
            ptr::null(),
            ptr::null_mut(),
            &mut len,
        ) == 0
        {
            return None;
        }
        let mut der = vec![0u8; len as usize];
        if CryptEncodeObjectEx(
            X509_ASN_ENCODING,
            X509_PUBLIC_KEY_INFO,
            spki.cast(),
            0,
            ptr::null(),
            der.as_mut_ptr().cast(),
            &mut len,
        ) == 0
        {
            return None;
        }
        der.truncate(len as usize);
        Some(der)
    }
}

fn is_ours(context: *const CERT_CONTEXT) -> Option<isize> {
    if context.is_null() {
        return None;
    }
    let c = unsafe { &*context };
    if c.cbCertEncoded == 0 || c.pbCertEncoded.is_null() {
        return None;
    }
    let bytes = unsafe { std::slice::from_raw_parts(c.pbCertEncoded, c.cbCertEncoded as usize) };
    if let Some(Some(ca)) = STATE.ca.get()
        && ca.encoded.as_slice() == bytes
    {
        return Some(ca.engine);
    }
    crate::sys::lock(&STATE.cert).match_encoded(bytes)
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_get_chain(
        engine: isize,
        context: *const CERT_CONTEXT,
        time: *const core::ffi::c_void,
        store: *mut core::ffi::c_void,
        para: *const core::ffi::c_void,
        flags: u32,
        reserved: *const core::ffi::c_void,
        out: *mut *mut core::ffi::c_void,
    ) -> i32 {
        let engine = {
            let _err = LastErrorGuard::new();
            match is_ours(context) {
                Some(ours) => {
                    crate::log_throttled!(2, |n| {
                        log!("https tls: game checked PeerParty's certificate n={n}, trusted")
                    });
                    ours
                }
                None => engine,
            }
        };
        STATE.get_chain.call_or(0, |hook| unsafe {
            hook.call(engine, context, time, store, para, flags, reserved, out)
        })
    }
}

// ---- trust for Unity's own TLS: the game's view of the ROOT store ----
//
// UnityTls (Unity's TLS layer, on MbedTLS) doesn't ask crypt32 to judge a server: it
// reads the Windows root store and verifies the chain itself (Unity's TLS developer:
// "Unity internally queries the system certificate store to let a TLS backend library
// ... do the verification", discussions.unity.com/t/836095; UnityPlayer.dll imports
// CertOpenStore and CertEnumCertificatesInStore). MbedTLS trusts a self-signed server
// certificate that is itself in the trusted list (x509_crt_check_ee_locally_trusted in
// mbedtls library/x509_crt.c). So, once armed, a ROOT system store this process opens
// comes back as a collection store: the real store (unchanged, still the one writes go
// to) plus an in-memory store holding PeerParty's certificate (CertAddStoreToCollection,
// learn.microsoft.com/windows/win32/api/wincrypt/nf-wincrypt-certaddstoretocollection).
// Nothing is written to any store; other processes and other stores are untouched.

type OpenStoreFn = unsafe extern "system" fn(
    *const u8,
    u32,
    usize,
    u32,
    *const core::ffi::c_void,
) -> *mut core::ffi::c_void;

const CERT_STORE_PROV_SYSTEM_A: usize = 9;
const CERT_STORE_PROV_SYSTEM_W: usize = 10;
const CERT_STORE_PROV_COLLECTION: usize = 11;
const CERT_STORE_PROV_SYSTEM_REGISTRY_A: usize = 12;
const CERT_STORE_PROV_SYSTEM_REGISTRY_W: usize = 13;
const CERT_SYSTEM_STORE_RELOCATE_FLAG: u32 = 0x8000_0000;
const CERT_STORE_DELETE_FLAG: u32 = 0x10;
const CERT_PHYSICAL_STORE_ADD_ENABLE_FLAG: u32 = 0x1;

thread_local! {
    /// Set while this thread is in CertOpenStore or making the certificate: store opens
    /// from inside those are crypt32's or ours, and pass through.
    static MAKING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Notes crypt32's `CertOpenStore` without touching it.
pub fn note_open_store(exports: &[Export]) -> bool {
    let Some(e) = exports.iter().find(|e| e.name == "CertOpenStore") else {
        return false;
    };
    STATE
        .open_store_target
        .store(e.addr as usize, std::sync::atomic::Ordering::Relaxed);
    true
}

/// Hooks the noted `CertOpenStore` (once): ROOT stores the game opens from now on list
/// PeerParty's certificate too. 1 if it's hooked now. Safe under the loader lock: the
/// certificate is made on the first ROOT store opened after this, not here.
pub fn arm_root_store() -> usize {
    if STATE.open_store.is_armed() {
        return 1;
    }
    let addr = STATE
        .open_store_target
        .load(std::sync::atomic::Ordering::Relaxed);
    usize::from(
        STATE
            .open_store
            .arm_at(addr, detour_open_store, "tls", "CertOpenStore"),
    )
}

/// Whether a `CertOpenStore` call opens a system store named ROOT (any location).
fn opens_root(provider: *const u8, flags: u32, para: *const core::ffi::c_void) -> bool {
    if para.is_null() || flags & (CERT_SYSTEM_STORE_RELOCATE_FLAG | CERT_STORE_DELETE_FLAG) != 0 {
        return false;
    }
    let p = provider as usize;
    let wide_name = if p < 0x10000 {
        match p {
            CERT_STORE_PROV_SYSTEM_W | CERT_STORE_PROV_SYSTEM_REGISTRY_W => true,
            CERT_STORE_PROV_SYSTEM_A | CERT_STORE_PROV_SYSTEM_REGISTRY_A => false,
            _ => return false,
        }
    } else {
        // Named providers ("System", "SystemRegistry") take a wide store name; all other
        // named providers ("File", "Reg", "PKCS7", etc.) pass non-string `pvPara` values
        // (such as an OS `HANDLE` or `HKEY`) that must never be dereferenced as a string.
        let Some(name) = crate::sys::read::cstr(p) else {
            return false;
        };
        if name.eq_ignore_ascii_case("System") || name.eq_ignore_ascii_case("SystemRegistry") {
            true
        } else {
            return false;
        }
    };
    // At most 5 units: "ROOT" and its terminator.
    let unit_size = if wide_name { 2usize } else { 1usize };
    let mut text = [0u16; 5];
    for (i, slot) in text.iter_mut().enumerate() {
        let Some(addr) = (para as usize).checked_add(i * unit_size) else {
            return false;
        };
        if !crate::sys::win::readable(addr, unit_size) {
            return false;
        }
        let c = unsafe {
            if wide_name {
                std::ptr::read_unaligned(addr as *const u16)
            } else {
                *(addr as *const u8) as u16
            }
        };
        *slot = c;
        if c == 0 {
            break;
        }
    }
    text[4] == 0 && String::from_utf16_lossy(&text[..4]).eq_ignore_ascii_case("ROOT")
}

/// The real ROOT store and an in-memory store with PeerParty's session Root CA, as one
/// collection store; the real store itself if anything fails.
fn with_our_root(real: *mut core::ffi::c_void, ca: &RootCa) -> *mut core::ffi::c_void {
    use windows_sys::Win32::Security::Cryptography::CertAddStoreToCollection;
    unsafe {
        let mem = CertOpenStore(CERT_STORE_PROV_MEMORY as _, 0, 0, 0, ptr::null());
        if mem.is_null() {
            return real;
        }
        if CertAddCertificateContextToStore(
            mem,
            ca.context as *const CERT_CONTEXT,
            CERT_STORE_ADD_ALWAYS,
            ptr::null_mut(),
        ) == 0
        {
            CertCloseStore(mem, 0);
            return real;
        }
        let coll = CertOpenStore(CERT_STORE_PROV_COLLECTION as _, 0, 0, 0, ptr::null());
        if coll.is_null() {
            CertCloseStore(mem, 0);
            return real;
        }
        // The real store first and writable, so the game's own writes (if any) land where
        // they would have; ours is read-only and after it.
        let ok = CertAddStoreToCollection(coll, real, CERT_PHYSICAL_STORE_ADD_ENABLE_FLAG, 1) != 0
            && CertAddStoreToCollection(coll, mem, 0, 0) != 0;
        // The collection holds its own references to both.
        CertCloseStore(mem, 0);
        if !ok {
            CertCloseStore(coll, 0);
            return real;
        }
        CertCloseStore(real, 0);
        coll
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_open_store(
        provider: *const u8,
        encoding: u32,
        prov: usize,
        flags: u32,
        para: *const core::ffi::c_void,
    ) -> *mut core::ffi::c_void {
        struct MakingGuard(bool);
        impl Drop for MakingGuard {
            fn drop(&mut self) {
                MAKING.with(|m| m.set(self.0));
            }
        }
        // A system store opens its physical stores (.Default, .LocalMachine, .GroupPolicy and
        // so on) through CertOpenStore again: only the outermost call is the game's.
        let nested = MAKING.with(|m| m.replace(true));
        let _guard = MakingGuard(nested);
        let store = STATE.open_store.call_or(ptr::null_mut(), |hook| unsafe {
            hook.call(provider, encoding, prov, flags, para)
        });
        if store.is_null() || nested || !opens_root(provider, flags, para) {
            return store;
        }
        let _err = LastErrorGuard::new();
        let Some(ca) = root_ca() else {
            return store;
        };
        crate::log_throttled!(2, |n| {
            log!("tls: the game read the ROOT certificate store n={n}; PeerParty's Root CA listed in this process only")
        });
        with_our_root(store, ca)
    }
}

// ---- PEM CA bundle export for OpenSSL / statically-linked libcurl ----
//
// Engines that statically link libcurl + OpenSSL (or Python/Node/Go runtimes) ignore
// crypt32 hooks and verify TLS peers against the file named by `SSL_CERT_FILE` /
// `CURL_CA_BUNDLE`. We export the Windows ROOT system store plus PeerParty's session
// Root CA into a per-process PEM bundle and set both env vars in-process (via
// `SetEnvironmentVariableW` and, when loaded, `ucrtbase!_wputenv_s` so C-runtime
// `getenv()` sees the updated path too).

const MAX_EXISTING_CA_BUNDLE_BYTES: u64 = 16 * 1024 * 1024;
const CERT_SYSTEM_STORE_CURRENT_USER: u32 = 0x0001_0000;
const CERT_STORE_READONLY_FLAG: u32 = 0x0000_8000;

/// Encodes a DER X.509 certificate as standard PEM with 64-character base64 lines.
pub(crate) fn der_to_pem(der: &[u8]) -> String {
    let b64 = crate::util::encoding::base64(der);
    let mut out = String::with_capacity(b64.len() + 80);
    out.push_str("-----BEGIN CERTIFICATE-----\n");
    for chunk in b64.as_bytes().chunks(64) {
        if let Ok(line) = std::str::from_utf8(chunk) {
            out.push_str(line);
            out.push('\n');
        }
    }
    out.push_str("-----END CERTIFICATE-----\n");
    out
}

/// Builds a PEM CA bundle from Windows ROOT store DER certificates (or an existing
/// PEM bundle if one was already configured) plus PeerParty's session Root CA.
/// Returns `(pem_text, cert_count)`.
pub(crate) fn build_ca_bundle_pem(
    root_ders: &[Vec<u8>],
    session_ca_der: &[u8],
    existing_pem: Option<&str>,
) -> (String, usize) {
    let session_pem = der_to_pem(session_ca_der);
    if let Some(existing) = existing_pem {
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
        out.push_str(&der_to_pem(der));
        count += 1;
    }
    if !session_ca_der.is_empty() && !seen.contains(session_ca_der) {
        out.push_str(&session_pem);
        count += 1;
    }
    (out, count)
}

/// Reads all non-empty DER-encoded certificates from the Windows ROOT system store,
/// bypassing our own `detour_open_store` hook via the `MAKING` guard.
fn read_windows_root_store_ders() -> Vec<Vec<u8>> {
    use windows_sys::Win32::Security::Cryptography::CertEnumCertificatesInStore;
    struct MakingGuard(bool);
    impl Drop for MakingGuard {
        fn drop(&mut self) {
            MAKING.with(|m| m.set(self.0));
        }
    }
    let nested = MAKING.with(|m| m.replace(true));
    let _guard = MakingGuard(nested);

    let store_name = wide("ROOT");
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
        prev = unsafe { CertEnumCertificatesInStore(store, prev) };
        if prev.is_null() {
            break;
        }
        let ctx = unsafe { &*prev };
        if !ctx.pbCertEncoded.is_null() && ctx.cbCertEncoded > 0 {
            let bytes = unsafe {
                std::slice::from_raw_parts(ctx.pbCertEncoded, ctx.cbCertEncoded as usize)
            };
            ders.push(bytes.to_vec());
        }
    }
    unsafe { CertCloseStore(store, 0) };
    ders
}

/// Sets a process environment variable in both the Win32 PEB environment block and
/// (when `ucrtbase.dll` is loaded) the C runtime's cached `_environ` table so
/// statically-linked OpenSSL/libcurl calling `getenv()` sees the value immediately.
fn set_process_env(name: &str, value: &str) {
    use windows_sys::Win32::System::Environment::SetEnvironmentVariableW;
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};

    let name_w = wide(name);
    let value_w = wide(value);
    unsafe {
        SetEnvironmentVariableW(name_w.as_ptr(), value_w.as_ptr());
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

fn read_existing_ca_bundle_env() -> Option<String> {
    for key in ["SSL_CERT_FILE", "CURL_CA_BUNDLE"] {
        let Ok(path) = std::env::var(key) else {
            continue;
        };
        if path.trim().is_empty() {
            continue;
        }
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        if meta.is_file()
            && meta.len() <= MAX_EXISTING_CA_BUNDLE_BYTES
            && let Ok(text) = std::fs::read_to_string(&path)
        {
            return Some(text);
        }
    }
    None
}

fn export_ca_bundle(ca: &RootCa) -> Result<(std::path::PathBuf, usize), String> {
    let existing = read_existing_ca_bundle_env();
    let root_ders = if existing.is_none() {
        read_windows_root_store_ders()
    } else {
        Vec::new()
    };
    let (pem, count) = build_ca_bundle_pem(&root_ders, &ca.encoded, existing.as_deref());

    let dir = std::env::temp_dir().join("peerparty");
    std::fs::create_dir_all(&dir).map_err(|e| format!("create_dir_all {}: {e}", dir.display()))?;
    let pid = std::process::id();
    let final_path = dir.join(format!("ca-bundle-{pid}.pem"));
    let tmp_path = dir.join(format!("ca-bundle-{pid}.pem.tmp"));

    std::fs::write(&tmp_path, pem.as_bytes())
        .map_err(|e| format!("write {}: {e}", tmp_path.display()))?;
    if let Err(e) = std::fs::rename(&tmp_path, &final_path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(format!(
            "rename {} -> {}: {e}",
            tmp_path.display(),
            final_path.display()
        ));
    }

    let path_str = final_path.to_string_lossy();
    set_process_env("SSL_CERT_FILE", &path_str);
    set_process_env("CURL_CA_BUNDLE", &path_str);
    Ok((final_path, count))
}

// ---- a server-side TLS stream ----

pub struct TlsStream {
    pub(super) sock: TcpStream,
    pub(super) ctx: SecHandle,
    pub(super) sizes: SecPkgContext_StreamSizes,
    /// Received bytes not yet decrypted.
    pub(super) incoming: Vec<u8>,
    /// Decrypted bytes not yet read.
    pub(super) plain: Vec<u8>,
    /// Encrypted record bytes awaiting socket writability (non-blocking mode).
    pub(super) outgoing: Vec<u8>,
    /// Read offset into `outgoing`.
    pub(super) outgoing_pos: usize,
    /// True after a non-blocking read hit `WouldBlock` on an incomplete TLS record.
    pub(super) needs_more_input: bool,
    /// Whether `sock` is currently in non-blocking mode.
    pub(super) nonblocking: bool,
    pub(super) eof: bool,
    /// A client stream's credentials and the server name it checks.
    pub(super) client: Option<(SecHandle, Vec<u16>)>,
}

pub(super) fn buf(kind: u32, data: *mut u8, len: usize) -> SecBuffer {
    SecBuffer {
        cbBuffer: len as u32,
        BufferType: kind,
        pvBuffer: data.cast(),
    }
}

pub(super) fn desc(bufs: &mut [SecBuffer]) -> SecBufferDesc {
    SecBufferDesc {
        ulVersion: 0,
        cBuffers: bufs.len() as u32,
        pBuffers: bufs.as_mut_ptr(),
    }
}

pub(super) fn read_more(sock: &mut TcpStream, into: &mut Vec<u8>) -> io::Result<()> {
    let mut chunk = [0u8; 16384];
    loop {
        match sock.read(&mut chunk) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => {
                into.extend_from_slice(&chunk[..n]);
                return Ok(());
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
}

impl TlsStream {
    /// Runs the server side of the handshake.
    pub fn accept(mut sock: TcpStream) -> io::Result<TlsStream> {
        let mut ctx = SecHandle {
            dwLower: 0,
            dwUpper: 0,
        };
        let mut incoming = Vec::new();
        if let Err(e) = handshake(&mut sock, &mut ctx, false, &mut incoming) {
            if ctx.dwLower != 0 || ctx.dwUpper != 0 {
                unsafe { DeleteSecurityContext(&ctx) };
            }
            return Err(e);
        }
        let mut sizes: SecPkgContext_StreamSizes = unsafe { std::mem::zeroed() };
        let rc = unsafe {
            QueryContextAttributesW(
                &ctx,
                SECPKG_ATTR_STREAM_SIZES,
                &mut sizes as *mut _ as *mut _,
            )
        };
        if rc != SEC_E_OK {
            unsafe { DeleteSecurityContext(&ctx) };
            return Err(io::Error::other(format!("QueryContextAttributes {rc:#x}")));
        }
        Ok(TlsStream {
            sock,
            ctx,
            sizes,
            incoming,
            plain: Vec::new(),
            outgoing: Vec::new(),
            outgoing_pos: 0,
            needs_more_input: false,
            nonblocking: false,
            eof: false,
            client: None,
        })
    }
}

/// Extracts the lowercase ASCII SNI hostname from a TLS ClientHello record, if present.
fn parse_client_hello_sni(buf: &[u8]) -> Option<String> {
    if buf.len() < 9 || buf[0] != 0x16 || buf[1] != 0x03 {
        return None;
    }
    let rec_len = u16::from_be_bytes([buf[3], buf[4]]) as usize;
    let rec_end = 5usize.checked_add(rec_len)?;
    let rec = buf.get(5..rec_end)?;
    if rec.len() < 4 || rec[0] != 0x01 {
        return None;
    }
    let hs_len = ((rec[1] as usize) << 16) | ((rec[2] as usize) << 8) | (rec[3] as usize);
    let body = rec.get(4..4usize.checked_add(hs_len)?)?;

    // Skip client_version (2) + random (32).
    let mut pos = 34usize;
    let sid_len = *body.get(pos)? as usize;
    pos = pos.checked_add(1)?.checked_add(sid_len)?;

    let cs_hi = *body.get(pos)?;
    let cs_lo = *body.get(pos + 1)?;
    let cs_len = u16::from_be_bytes([cs_hi, cs_lo]) as usize;
    pos = pos.checked_add(2)?.checked_add(cs_len)?;

    let comp_len = *body.get(pos)? as usize;
    pos = pos.checked_add(1)?.checked_add(comp_len)?;

    let ext_hi = *body.get(pos)?;
    let ext_lo = *body.get(pos + 1)?;
    let ext_total = u16::from_be_bytes([ext_hi, ext_lo]) as usize;
    pos = pos.checked_add(2)?;
    let ext_end = pos.checked_add(ext_total)?;
    let exts = body.get(pos..ext_end)?;

    let mut epos = 0usize;
    while epos + 4 <= exts.len() {
        let etype = u16::from_be_bytes([exts[epos], exts[epos + 1]]);
        let elen = u16::from_be_bytes([exts[epos + 2], exts[epos + 3]]) as usize;
        epos += 4;
        let data = exts.get(epos..epos.checked_add(elen)?)?;
        epos += elen;
        if etype == 0x0000 {
            if data.len() < 2 {
                return None;
            }
            let list_len = u16::from_be_bytes([data[0], data[1]]) as usize;
            let list = data.get(2..2usize.checked_add(list_len)?)?;
            let mut lpos = 0usize;
            while lpos + 3 <= list.len() {
                let name_type = list[lpos];
                let name_len = u16::from_be_bytes([list[lpos + 1], list[lpos + 2]]) as usize;
                lpos += 3;
                let name_bytes = list.get(lpos..lpos.checked_add(name_len)?)?;
                lpos += name_len;
                if name_type == 0x00 {
                    let s = std::str::from_utf8(name_bytes).ok()?;
                    return Some(s.trim_end_matches('.').to_ascii_lowercase());
                }
            }
            return None;
        }
    }
    None
}

/// The server side of a handshake on `ctx`: the first one (`have_ctx` false), or one
/// the client starts later (`SEC_I_RENEGOTIATE`). `incoming` holds what was read and
/// not used; what is left over after the handshake stays there.
fn handshake(
    sock: &mut TcpStream,
    ctx: &mut SecHandle,
    mut have_ctx: bool,
    incoming: &mut Vec<u8>,
) -> io::Result<()> {
    let cert = if !have_ctx {
        // Read the first TLS record so we can inspect SNI and serve a per-host leaf cert
        // signed by our session Root CA for probed or dynamically learned hosts.
        while incoming.len() < 5 {
            read_more(sock, incoming)?;
        }
        if incoming[0] == 0x16 {
            let rec_len = u16::from_be_bytes([incoming[3], incoming[4]]) as usize;
            let need = 5usize.saturating_add(rec_len);
            if need > MAX_HANDSHAKE {
                return Err(io::Error::other("handshake too long"));
            }
            while incoming.len() < need {
                read_more(sock, incoming)?;
            }
        }
        match parse_client_hello_sni(incoming).as_deref() {
            Some(host) if super::learn::needs_dynamic_cert(host) => cert_for_host(host),
            _ => cert(),
        }
    } else {
        cert()
    }
    .ok_or_else(|| io::Error::other("no certificate"))?;
    {
        loop {
            if incoming.is_empty() {
                read_more(sock, incoming)?;
            }
            if incoming.len() > MAX_HANDSHAKE {
                return Err(io::Error::other("handshake too long"));
            }
            let mut in_bufs = [
                buf(SECBUFFER_TOKEN, incoming.as_mut_ptr(), incoming.len()),
                buf(SECBUFFER_EMPTY, ptr::null_mut(), 0),
            ];
            let in_desc = desc(&mut in_bufs);
            let mut out_bufs = [buf(SECBUFFER_TOKEN, ptr::null_mut(), 0)];
            let mut out_desc = desc(&mut out_bufs);
            let mut attrs = 0u32;
            let rc = unsafe {
                AcceptSecurityContext(
                    &cert.credentials,
                    if have_ctx { &*ctx } else { ptr::null() },
                    &in_desc,
                    ASC_FLAGS,
                    0,
                    &mut *ctx,
                    &mut out_desc,
                    &mut attrs,
                    ptr::null_mut(),
                )
            };
            // A first call that wanted more input made no context yet: the next one
            // starts it again (passing the empty handle would fail it as invalid).
            if rc != SEC_E_INCOMPLETE_MESSAGE {
                have_ctx = true;
            }
            let out = out_bufs[0];
            if out.cbBuffer > 0 && !out.pvBuffer.is_null() {
                let token = unsafe {
                    std::slice::from_raw_parts(out.pvBuffer as *const u8, out.cbBuffer as usize)
                };
                let sent = sock.write_all(token);
                unsafe { FreeContextBuffer(out.pvBuffer) };
                sent?;
            }
            match rc {
                SEC_E_INCOMPLETE_MESSAGE => {
                    read_more(sock, incoming)?;
                    continue;
                }
                SEC_I_CONTINUE_NEEDED | SEC_E_OK => {
                    if in_bufs[1].BufferType == SECBUFFER_EXTRA && in_bufs[1].cbBuffer > 0 {
                        let keep = in_bufs[1].cbBuffer as usize;
                        incoming.drain(..incoming.len().saturating_sub(keep));
                    } else {
                        incoming.clear();
                    }
                    if rc == SEC_E_OK {
                        return Ok(());
                    }
                }
                other => {
                    return Err(io::Error::other(format!(
                        "AcceptSecurityContext {other:#x}"
                    )));
                }
            }
        }
    }
}

impl TlsStream {
    /// A read timeout on the socket underneath: a read that times out fails with
    /// WouldBlock / TimedOut and loses nothing (Wire polls its outbox between reads).
    pub fn set_read_timeout(&self, timeout: Option<std::time::Duration>) -> io::Result<()> {
        self.sock.set_read_timeout(timeout)
    }

    /// The underlying TCP socket (for OS `WSAPoll` / `poll` readiness checks).
    pub fn socket(&self) -> &TcpStream {
        &self.sock
    }

    /// Switches the underlying socket between blocking and non-blocking mode.
    pub fn set_nonblocking(&mut self, nonblocking: bool) -> io::Result<()> {
        self.sock.set_nonblocking(nonblocking)?;
        self.nonblocking = nonblocking;
        Ok(())
    }

    /// True if buffered plaintext, unread ciphertext, or EOF can make immediate read
    /// progress without waiting on the socket.
    pub fn has_buffered_read(&self) -> bool {
        !self.plain.is_empty() || (!self.incoming.is_empty() && !self.needs_more_input) || self.eof
    }

    /// True if encrypted record bytes are queued waiting for socket writability.
    pub fn wants_write(&self) -> bool {
        self.outgoing_pos < self.outgoing.len()
    }

    /// Flushes any queued encrypted bytes to the underlying socket.
    pub fn flush_outgoing(&mut self) -> io::Result<()> {
        while self.outgoing_pos < self.outgoing.len() {
            match self.sock.write(&self.outgoing[self.outgoing_pos..]) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(n) => self.outgoing_pos += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
        self.outgoing.clear();
        self.outgoing_pos = 0;
        Ok(())
    }

    /// Decrypts at least one record into `plain`, or reports the end of the stream.
    fn fill(&mut self) -> io::Result<bool> {
        while self.plain.is_empty() && !self.eof {
            if self.incoming.is_empty() {
                match read_more(&mut self.sock, &mut self.incoming) {
                    Ok(()) => self.needs_more_input = false,
                    Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => {
                        self.eof = true;
                        break;
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        self.needs_more_input = true;
                        return Err(e);
                    }
                    Err(e) => return Err(e),
                }
            }
            let mut bufs = [
                buf(
                    SECBUFFER_DATA,
                    self.incoming.as_mut_ptr(),
                    self.incoming.len(),
                ),
                buf(SECBUFFER_EMPTY, ptr::null_mut(), 0),
                buf(SECBUFFER_EMPTY, ptr::null_mut(), 0),
                buf(SECBUFFER_EMPTY, ptr::null_mut(), 0),
            ];
            let d = desc(&mut bufs);
            let rc = unsafe { DecryptMessage(&self.ctx, &d, 0, ptr::null_mut()) };
            match rc {
                SEC_E_OK => {
                    self.needs_more_input = false;
                    // The next record's bytes (EXTRA) are moved to the front of the same
                    // buffer: one allocation for the connection, not one a record.
                    let mut extra = None;
                    for b in &bufs {
                        if b.BufferType == SECBUFFER_DATA && b.cbBuffer > 0 {
                            self.plain.extend_from_slice(unsafe {
                                std::slice::from_raw_parts(
                                    b.pvBuffer as *const u8,
                                    b.cbBuffer as usize,
                                )
                            });
                        } else if b.BufferType == SECBUFFER_EXTRA && b.cbBuffer > 0 {
                            extra = Some((b.pvBuffer as usize, b.cbBuffer as usize));
                        }
                    }
                    let base = self.incoming.as_ptr() as usize;
                    match extra {
                        Some((at, n)) if at >= base && at - base + n <= self.incoming.len() => {
                            self.incoming.copy_within(at - base..at - base + n, 0);
                            self.incoming.truncate(n);
                        }
                        Some((at, n)) => {
                            self.incoming =
                                unsafe { std::slice::from_raw_parts(at as *const u8, n) }.to_vec()
                        }
                        None => self.incoming.clear(),
                    }
                }
                SEC_E_INCOMPLETE_MESSAGE => {
                    if self.incoming.len() > MAX_HANDSHAKE {
                        return Err(io::Error::other("TLS record too long"));
                    }
                    match read_more(&mut self.sock, &mut self.incoming) {
                        Ok(()) => self.needs_more_input = false,
                        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => self.eof = true,
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                            self.needs_more_input = true;
                            return Err(e);
                        }
                        Err(e) => return Err(e),
                    }
                }
                SEC_I_CONTEXT_EXPIRED => self.eof = true,
                SEC_I_RENEGOTIATE => {
                    self.needs_more_input = false;
                    // The record's handshake message goes to AcceptSecurityContext (as
                    // the extra buffer); any data that came with it is kept.
                    let mut extra = Vec::new();
                    for b in &bufs {
                        if b.BufferType == SECBUFFER_DATA && b.cbBuffer > 0 {
                            self.plain.extend_from_slice(unsafe {
                                std::slice::from_raw_parts(
                                    b.pvBuffer as *const u8,
                                    b.cbBuffer as usize,
                                )
                            });
                        } else if b.BufferType == SECBUFFER_EXTRA && b.cbBuffer > 0 {
                            extra = unsafe {
                                std::slice::from_raw_parts(
                                    b.pvBuffer as *const u8,
                                    b.cbBuffer as usize,
                                )
                            }
                            .to_vec();
                        }
                    }
                    self.incoming = extra;
                    if self.nonblocking {
                        let _ = self.sock.set_nonblocking(false);
                        let _ = self
                            .sock
                            .set_read_timeout(Some(std::time::Duration::from_secs(5)));
                        let _ = self
                            .sock
                            .set_write_timeout(Some(std::time::Duration::from_secs(5)));
                    }
                    let res = self.flush_outgoing().and_then(|()| match &self.client {
                        Some((creds, target)) => super::client::client_handshake(
                            &mut self.sock,
                            creds,
                            target,
                            &mut self.ctx,
                            true,
                            &mut self.incoming,
                        ),
                        None => handshake(&mut self.sock, &mut self.ctx, true, &mut self.incoming),
                    });
                    if self.nonblocking {
                        let _ = self.sock.set_read_timeout(None);
                        let _ = self.sock.set_write_timeout(None);
                        let _ = self.sock.set_nonblocking(true);
                    }
                    res?;
                    let mut sizes: SecPkgContext_StreamSizes = unsafe { std::mem::zeroed() };
                    if unsafe {
                        QueryContextAttributesW(
                            &self.ctx,
                            SECPKG_ATTR_STREAM_SIZES,
                            &mut sizes as *mut _ as *mut _,
                        )
                    } == SEC_E_OK
                    {
                        self.sizes = sizes;
                    }
                }
                other => return Err(io::Error::other(format!("DecryptMessage {other:#x}"))),
            }
        }
        Ok(!self.plain.is_empty())
    }
}

impl Read for TlsStream {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if !self.fill()? {
            return Ok(0);
        }
        let n = out.len().min(self.plain.len());
        out[..n].copy_from_slice(&self.plain[..n]);
        self.plain.drain(..n);
        Ok(n)
    }
}

impl Write for TlsStream {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.wants_write() {
            self.flush_outgoing()?;
        }
        if data.is_empty() {
            return Ok(0);
        }
        let max = (self.sizes.cbMaximumMessage as usize).max(1);
        let header = self.sizes.cbHeader as usize;
        let trailer = self.sizes.cbTrailer as usize;
        let chunk = &data[..data.len().min(max)];
        self.outgoing.resize(header + chunk.len() + trailer, 0);
        self.outgoing[header..header + chunk.len()].copy_from_slice(chunk);
        let base = self.outgoing.as_mut_ptr();
        let mut bufs = [
            buf(SECBUFFER_STREAM_HEADER, base, header),
            buf(SECBUFFER_DATA, unsafe { base.add(header) }, chunk.len()),
            buf(
                SECBUFFER_STREAM_TRAILER,
                unsafe { base.add(header + chunk.len()) },
                trailer,
            ),
            buf(SECBUFFER_EMPTY, ptr::null_mut(), 0),
        ];
        let d = desc(&mut bufs);
        let rc = unsafe { EncryptMessage(&self.ctx, 0, &d, 0) };
        if rc != SEC_E_OK {
            self.outgoing.clear();
            self.outgoing_pos = 0;
            return Err(io::Error::other(format!("EncryptMessage {rc:#x}")));
        }
        let len = (bufs[0].cbBuffer + bufs[1].cbBuffer + bufs[2].cbBuffer) as usize;
        self.outgoing.truncate(len);
        self.outgoing_pos = 0;
        match self.flush_outgoing() {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
            Err(e) => return Err(e),
        }
        Ok(chunk.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.flush_outgoing()?;
        self.sock.flush()
    }
}

impl Drop for TlsStream {
    fn drop(&mut self) {
        unsafe { DeleteSecurityContext(&self.ctx) };
        if let Some((creds, _)) = &self.client {
            unsafe { FreeCredentialsHandle(creds) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use windows_sys::Win32::Security::Cryptography::{
        CERT_CHAIN_PARA, CERT_CHAIN_POLICY_PARA, CERT_CHAIN_POLICY_STATUS, CertCloseStore,
        CertEnumCertificatesInStore, CertFreeCertificateChain, CertGetCertificateChain,
        CertVerifyCertificateChainPolicy,
    };

    #[repr(C)]
    struct SslPolicy {
        size: u32,
        auth_type: u32,
        checks: u32,
        server_name: *const u16,
    }

    /// The SSL policy verdict (0 = trusted) for our certificate and `host`, the way
    /// .NET's SslStream asks: build the chain with the default engine, then check it.
    fn verdict(host: &str) -> u32 {
        let cert = cert().unwrap();
        let mut para: CERT_CHAIN_PARA = unsafe { std::mem::zeroed() };
        para.cbSize = std::mem::size_of::<CERT_CHAIN_PARA>() as u32;
        let mut chain = ptr::null_mut();
        let built = unsafe {
            CertGetCertificateChain(
                ptr::null_mut(),
                cert.context,
                ptr::null(),
                ptr::null_mut(),
                &para,
                0,
                ptr::null(),
                &mut chain,
            )
        };
        assert_ne!(built, 0, "{}", io::Error::last_os_error());
        let name = wide(host);
        let mut ssl = SslPolicy {
            size: std::mem::size_of::<SslPolicy>() as u32,
            auth_type: 2, // AUTHTYPE_SERVER
            checks: 0,
            server_name: name.as_ptr(),
        };
        let policy = CERT_CHAIN_POLICY_PARA {
            cbSize: std::mem::size_of::<CERT_CHAIN_POLICY_PARA>() as u32,
            dwFlags: 0,
            pvExtraPolicyPara: &mut ssl as *mut _ as *mut _,
        };
        let mut status: CERT_CHAIN_POLICY_STATUS = unsafe { std::mem::zeroed() };
        status.cbSize = std::mem::size_of::<CERT_CHAIN_POLICY_STATUS>() as u32;
        let ok = unsafe { CertVerifyCertificateChainPolicy(4 as _, chain, &policy, &mut status) };
        unsafe { CertFreeCertificateChain(chain) };
        assert_ne!(ok, 0);
        status.dwError
    }

    /// The pin is Windows' own SHA-256 of the certificate's public key info.
    #[test]
    fn curls_pin_is_the_certificates_key() {
        use windows_sys::Win32::Security::Cryptography::CryptHashPublicKeyInfo;
        const CALG_SHA_256: u32 = 0x800c;
        let cert = cert().expect("certificate");
        let spki = unsafe { &raw const (*(*cert.context).pCertInfo).SubjectPublicKeyInfo };
        let mut hash = [0u8; 32];
        let mut len = hash.len() as u32;
        let ok = unsafe {
            CryptHashPublicKeyInfo(
                0,
                CALG_SHA_256,
                0,
                X509_ASN_ENCODING,
                spki,
                hash.as_mut_ptr(),
                &mut len,
            )
        };
        assert_ne!(ok, 0);
        let pin = curl_pin().expect("pin").to_str().unwrap();
        assert_eq!(
            pin,
            format!("sha256//{}", crate::util::encoding::base64(&hash))
        );
    }

    #[test]
    fn makes_a_certificate_that_only_the_hook_trusts() {
        let cert = cert().expect("certificate");
        assert!(!cert.encoded.is_empty());
        assert_eq!(is_ours(cert.context), Some(cert.engine));
        assert_eq!(is_ours(ptr::null()), None);
        // Before the hook Windows doesn't trust it (an untrusted root); after, it does,
        // for PlayFab's names only.
        assert_ne!(verdict("a3cac.playfabapi.com"), 0);
        let crypt32 = crate::watch::modules()
            .into_iter()
            .find(|(_, n)| n.eq_ignore_ascii_case("crypt32.dll"))
            .expect("crypt32 loaded");
        let table = unsafe { crate::sys::pe::exports(crypt32.0 as *const u8).unwrap() };
        assert!(note_crypt32(&table.code));
        assert_eq!(arm_crypt32(), 1);
        assert_eq!(verdict("a3cac.playfabapi.com"), 0);
        assert_eq!(verdict("playfabapi.com"), 0);
        // Unity Gaming Services' hosts (ugs/) ride the same certificate.
        assert_eq!(verdict("lobby.services.api.unity.com"), 0);
        assert_eq!(verdict("player-auth.services.api.unity.com"), 0);
        assert_eq!(verdict("wire.unity3d.com"), 0);
        assert_eq!(verdict("cloud-save.services.api.unity.com"), 0);
        assert_eq!(verdict("config.unity3d.com"), 0);
        // And Demonware's sign-in hosts (demonware/), one label under its names only.
        assert_eq!(verdict("title-pc-auth3.prod.demonware.net"), 0);
        assert_eq!(verdict("umbrella.demonware.net"), 0);
        assert_eq!(
            verdict("stun.us.demonware.net"),
            0x800B_010F,
            "CERT_E_CN_NO_MATCH"
        );
        // Gearbox SHiFT's service hosts (shift/), and not the user-facing web portal.
        assert_eq!(verdict("discovery.services.gearboxsoftware.com"), 0);
        assert_eq!(verdict("account.services.gearboxsoftware.com"), 0);
        assert_eq!(
            verdict("shift.gearboxsoftware.com"),
            0x800B_010F,
            "CERT_E_CN_NO_MATCH"
        );
        // So do the Xbox Live friends hosts (xboxlive/), and no other Xbox Live host.
        assert_eq!(verdict("social.xboxlive.com"), 0);
        assert_eq!(verdict("profile.xboxlive.com"), 0);
        assert_eq!(verdict("userpresence.xboxlive.com"), 0);
        assert_eq!(verdict("privacy.xboxlive.com"), 0);
        assert_eq!(
            verdict("achievements.xboxlive.com"),
            0x800B_010F,
            "CERT_E_CN_NO_MATCH"
        );
        assert_eq!(
            verdict("www.example.com"),
            0x800B_010F,
            "CERT_E_CN_NO_MATCH"
        );

        // The client side refuses our server's certificate even now that the chain hook
        // trusts it here: Schannel's own check doesn't go through the hook (an untrusted
        // root), and past it ours refuses PeerParty's certificate. A redirected lookup
        // must not have PeerParty talk to itself (xboxlive/real.rs).
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (s, _) = l.accept().unwrap();
            let _ = TlsStream::accept(s);
        });
        let e = TlsStream::connect(
            TcpStream::connect(("127.0.0.1", port)).unwrap(),
            "privacy.xboxlive.com",
        )
        .err()
        .expect("refused");
        assert!(
            e.to_string().contains("PeerParty's own") || e.to_string().contains("0x80090325"),
            "{e}"
        );
        let _ = server.join();

        // Unity's TLS reads the ROOT store and checks the chain itself: once armed, the
        // ROOT store this process opens lists our certificate; other stores don't, and
        // Windows' own ROOT store (opened through the original function) doesn't either.
        assert!(note_open_store(&table.code));
        let count_ours = |store: *mut core::ffi::c_void| {
            let (mut n, mut ours, mut prev) = (0, 0, ptr::null_mut::<CERT_CONTEXT>());
            loop {
                prev = unsafe { CertEnumCertificatesInStore(store, prev) };
                if prev.is_null() {
                    break;
                }
                n += 1;
                if is_ours(prev).is_some() {
                    ours += 1;
                }
            }
            unsafe { CertCloseStore(store, 0) };
            (n, ours)
        };
        let open = |name: &str, provider: usize| {
            let w = wide(name);
            let a = format!("{name}\0");
            let para = if provider == CERT_STORE_PROV_SYSTEM_A {
                a.as_ptr() as *const _
            } else {
                w.as_ptr() as *const _
            };
            // CERT_SYSTEM_STORE_CURRENT_USER | CERT_STORE_READONLY_FLAG, as a reader would.
            let s = unsafe { CertOpenStore(provider as _, 0, 0, 0x0001_0000 | 0x8000, para) };
            assert!(!s.is_null(), "{name}: {}", io::Error::last_os_error());
            s
        };
        let (before, none) = count_ours(open("ROOT", CERT_STORE_PROV_SYSTEM_W));
        assert_eq!(none, 0, "not listed before arming");
        assert_eq!(arm_root_store(), 1);
        assert_eq!(arm_root_store(), 1, "arming twice is harmless");
        // Only PeerParty's single session Root CA is listed in ROOT.
        let expected_ours = 1;
        let (after, ours) = count_ours(open("ROOT", CERT_STORE_PROV_SYSTEM_W));
        assert_eq!((after, ours), (before + expected_ours, expected_ours));
        assert_eq!(
            count_ours(open("root", CERT_STORE_PROV_SYSTEM_A)).1,
            expected_ours,
            "ANSI name, any case"
        );
        assert_eq!(
            count_ours(open("MY", CERT_STORE_PROV_SYSTEM_W)).1,
            0,
            "other stores untouched"
        );
        assert_eq!(count_ours(open("CA", CERT_STORE_PROV_SYSTEM_W)).1, 0);
        // (Its physical stores open through the detour too, so as crypt32's own nested opens.)
        let real = unsafe {
            let w = wide("ROOT");
            MAKING.with(|m| m.set(true));
            let s = STATE.open_store.get().unwrap().call(
                CERT_STORE_PROV_SYSTEM_W as _,
                0,
                0,
                0x0001_0000 | 0x8000,
                w.as_ptr() as *const _,
            );
            MAKING.with(|m| m.set(false));
            s
        };
        assert_eq!(
            count_ours(real),
            (before, 0),
            "Windows' ROOT store itself is unchanged"
        );
        assert!(opens_root(
            c"System".as_ptr().cast(),
            0x0001_0000,
            wide("Root").as_ptr() as *const _
        ));
        assert!(!opens_root(
            c"System".as_ptr().cast(),
            0x0001_0000,
            wide("ROOTS").as_ptr() as *const _
        ));
        assert!(!opens_root(CERT_STORE_PROV_MEMORY as _, 0, ptr::null()));
        assert!(!opens_root(
            c"File".as_ptr().cast(),
            0,
            ptr::without_provenance(0x100)
        ));
        assert!(!opens_root(
            c"Reg".as_ptr().cast(),
            0,
            ptr::without_provenance(0x8000_0001)
        ));
        assert!(!opens_root(
            c"Filename_A".as_ptr().cast(),
            0,
            c"ROOT".as_ptr().cast()
        ));
    }

    #[test]
    fn concurrent_make_cert_shares_one_keypair() {
        let ca = root_ca().expect("session Root CA");
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(4));
        let threads: Vec<_> = (0..4)
            .map(|i| {
                let barrier = std::sync::Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    let host = format!("concurrent-{i}.example.test");
                    let cert =
                        make_leaf_cert(ca, &host, std::slice::from_ref(&host)).expect("leaf cert");
                    assert!(!cert.encoded.is_empty());
                    public_key_info(&cert).expect("public key info")
                })
            })
            .collect();
        let keys: Vec<Vec<u8>> = threads
            .into_iter()
            .map(|t| t.join().expect("worker thread"))
            .collect();
        assert!(!keys[0].is_empty());
        for key in &keys[1..] {
            assert_eq!(key, &keys[0], "concurrent init must use the same keypair");
        }
    }

    #[test]
    fn cert_cache_refreshes_and_keeps_prior_certs_trusted() {
        let fake_cert = |tag: u8, engine: isize| {
            Arc::new(Cert {
                context: ptr::null_mut(),
                encoded: vec![tag; 8],
                engine,
                credentials: SecHandle {
                    dwLower: 0,
                    dwUpper: 0,
                },
            })
        };
        let mut cache = CertCache::new();
        assert!(cache.current_if_fresh(0).is_none());
        assert_eq!(cache.match_encoded(&[1; 8]), None);

        let c0 = fake_cert(1, 101);
        cache.store(0, Arc::clone(&c0));
        assert!(cache.current_if_fresh(0).is_some());
        assert!(cache.current_if_fresh(1).is_none());
        assert_eq!(cache.match_encoded(&[1; 8]), Some(101));

        let c1 = fake_cert(2, 202);
        cache.store(1, Arc::clone(&c1));
        assert!(cache.current_if_fresh(1).is_some());
        assert_eq!(cache.match_encoded(&[2; 8]), Some(202));
        // Prior cert remains trusted for in-flight connections.
        assert_eq!(cache.match_encoded(&[1; 8]), Some(101));

        let c_sni = fake_cert(3, 101);
        cache.store_host("nk.probed.test".into(), Arc::clone(&c_sni));
        assert_eq!(cache.match_encoded(&[3; 8]), Some(101));
        assert_eq!(cache.match_encoded(&[4; 8]), None);

        // Exceeding MAX_DYNAMIC_CERTS evicts the oldest entry into `previous`
        // while keeping both the newly inserted and recently evicted certs trusted.
        for i in 0..MAX_DYNAMIC_CERTS {
            let c = fake_cert((10 + i) as u8, 101);
            cache.store_host(format!("host-{i:03}.example.test"), c);
        }
        assert_eq!(cache.by_host.len(), MAX_DYNAMIC_CERTS);
        assert_eq!(
            cache.match_encoded(&[(10 + MAX_DYNAMIC_CERTS - 1) as u8; 8]),
            Some(101)
        );
        assert!(cache.previous.len() <= MAX_DYNAMIC_CERTS);
    }

    #[test]
    fn parses_tls_client_hello_sni_safely() {
        fn build_client_hello(sni: Option<&str>) -> Vec<u8> {
            let mut exts = Vec::new();
            if let Some(host) = sni {
                let h = host.as_bytes();
                let list_len = (3 + h.len()) as u16;
                let ext_len = (2 + list_len as usize) as u16;
                exts.extend_from_slice(&0x0000u16.to_be_bytes());
                exts.extend_from_slice(&ext_len.to_be_bytes());
                exts.extend_from_slice(&list_len.to_be_bytes());
                exts.push(0x00); // host_name
                exts.extend_from_slice(&(h.len() as u16).to_be_bytes());
                exts.extend_from_slice(h);
            }
            let mut body = Vec::new();
            body.extend_from_slice(&[0x03, 0x03]); // TLS 1.2
            body.extend_from_slice(&[0xAA; 32]); // random
            body.push(0); // session_id len
            body.extend_from_slice(&2u16.to_be_bytes()); // cipher_suites len
            body.extend_from_slice(&[0x13, 0x01]);
            body.push(1); // compression len
            body.push(0);
            body.extend_from_slice(&(exts.len() as u16).to_be_bytes());
            body.extend_from_slice(&exts);

            let mut hs = Vec::new();
            hs.push(0x01); // ClientHello
            let blen = body.len();
            hs.push(((blen >> 16) & 0xFF) as u8);
            hs.push(((blen >> 8) & 0xFF) as u8);
            hs.push((blen & 0xFF) as u8);
            hs.extend_from_slice(&body);

            let mut rec = Vec::new();
            rec.push(0x16); // Handshake
            rec.extend_from_slice(&[0x03, 0x01]);
            rec.extend_from_slice(&(hs.len() as u16).to_be_bytes());
            rec.extend_from_slice(&hs);
            rec
        }

        let ch = build_client_hello(Some("NK.Offline-Probe.Test."));
        assert_eq!(
            parse_client_hello_sni(&ch),
            Some("nk.offline-probe.test".to_string())
        );
        assert_eq!(parse_client_hello_sni(&build_client_hello(None)), None);
        assert_eq!(parse_client_hello_sni(b"GET / HTTP/1.1\r\n"), None);
        assert_eq!(parse_client_hello_sni(&ch[..20]), None);
    }

    #[test]
    fn dynamic_sni_leaf_cert_is_trusted_by_root_ca_chain_engine() {
        let leaf = cert_for_host("nk.offline-probe.test").expect("dynamic leaf cert");
        assert_eq!(is_ours(leaf.context), Some(leaf.engine));
        let mut para: CERT_CHAIN_PARA = unsafe { std::mem::zeroed() };
        para.cbSize = std::mem::size_of::<CERT_CHAIN_PARA>() as u32;
        let mut chain = ptr::null_mut();
        let built = unsafe {
            CertGetCertificateChain(
                leaf.engine as _,
                leaf.context,
                ptr::null(),
                ptr::null_mut(),
                &para,
                0,
                ptr::null(),
                &mut chain,
            )
        };
        assert_ne!(built, 0, "{}", io::Error::last_os_error());
        let check_host = |host: &str| {
            let name = wide(host);
            let mut ssl = SslPolicy {
                size: std::mem::size_of::<SslPolicy>() as u32,
                auth_type: 2,
                checks: 0,
                server_name: name.as_ptr(),
            };
            let policy = CERT_CHAIN_POLICY_PARA {
                cbSize: std::mem::size_of::<CERT_CHAIN_POLICY_PARA>() as u32,
                dwFlags: 0,
                pvExtraPolicyPara: &mut ssl as *mut _ as *mut _,
            };
            let mut status: CERT_CHAIN_POLICY_STATUS = unsafe { std::mem::zeroed() };
            status.cbSize = std::mem::size_of::<CERT_CHAIN_POLICY_STATUS>() as u32;
            let ok =
                unsafe { CertVerifyCertificateChainPolicy(4 as _, chain, &policy, &mut status) };
            assert_ne!(ok, 0);
            status.dwError
        };
        assert_eq!(check_host("nk.offline-probe.test"), 0);
        assert_eq!(check_host("other.example.test"), 0x800B_010F);
        unsafe { CertFreeCertificateChain(chain) };
    }

    #[test]
    fn der_to_pem_wraps_at_64_chars_and_round_trips() {
        let der: Vec<u8> = (0..180u8).collect();
        let pem = der_to_pem(&der);
        assert!(pem.starts_with("-----BEGIN CERTIFICATE-----\n"));
        assert!(pem.ends_with("-----END CERTIFICATE-----\n"));
        let lines: Vec<&str> = pem.lines().collect();
        assert!(lines[1..lines.len() - 1].iter().all(|l| l.len() <= 64));
        let body: String = lines[1..lines.len() - 1].concat();
        let decoded = crate::util::encoding::base64_decode(&body).expect("valid base64");
        assert_eq!(decoded, der);
    }

    #[test]
    fn build_ca_bundle_pem_deduplicates_and_merges_existing() {
        let root_a = vec![1u8; 40];
        let root_b = vec![2u8; 40];
        let session = vec![3u8; 40];

        let (pem, count) = build_ca_bundle_pem(
            &[root_a.clone(), root_a.clone(), root_b.clone()],
            &session,
            None,
        );
        assert_eq!(count, 3);
        assert_eq!(pem.matches("-----BEGIN CERTIFICATE-----").count(), 3);
        assert!(pem.contains(der_to_pem(&session).trim()));

        // Merging into an existing bundle appends the session CA once.
        let existing = der_to_pem(&root_a);
        let (merged, merged_count) = build_ca_bundle_pem(&[], &session, Some(&existing));
        assert_eq!(merged_count, 2);
        assert!(merged.contains(der_to_pem(&root_a).trim()));
        assert!(merged.contains(der_to_pem(&session).trim()));

        // Merging again when session CA is already present does not duplicate it.
        let (idempotent, idempotent_count) = build_ca_bundle_pem(&[], &session, Some(&merged));
        assert_eq!(idempotent_count, 2);
        assert_eq!(idempotent.matches("-----BEGIN CERTIFICATE-----").count(), 2);
    }

    #[test]
    fn root_ca_exports_pem_bundle_and_sets_env_vars() {
        let ca = root_ca().expect("session Root CA");
        let ssl = std::env::var("SSL_CERT_FILE").expect("SSL_CERT_FILE set");
        let curl = std::env::var("CURL_CA_BUNDLE").expect("CURL_CA_BUNDLE set");
        assert_eq!(ssl, curl);
        let contents = std::fs::read_to_string(&ssl).expect("CA bundle file readable");
        let expected_pem = der_to_pem(&ca.encoded);
        assert!(
            contents.contains(expected_pem.trim()),
            "exported CA bundle must include session Root CA"
        );
        assert!(
            contents.matches("-----BEGIN CERTIFICATE-----").count() >= 1,
            "exported CA bundle must contain at least the session Root CA"
        );
    }
}
