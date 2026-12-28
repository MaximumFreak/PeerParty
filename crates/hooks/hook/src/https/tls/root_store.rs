use std::ptr;

use windows_sys::Win32::Security::Cryptography::{
    CERT_CONTEXT, CertAddCertificateContextToStore, CertCloseStore, CertOpenStore,
};

use crate::log;
use crate::sys::pe::Export;
use crate::sys::win::LastErrorGuard;

use super::{CERT_STORE_ADD_ALWAYS, CERT_STORE_PROV_MEMORY, RootCa, STATE, root_ca};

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

pub(super) type OpenStoreFn = unsafe extern "system" fn(
    *const u8,
    u32,
    usize,
    u32,
    *const core::ffi::c_void,
) -> *mut core::ffi::c_void;

pub(super) const CERT_STORE_PROV_SYSTEM_A: usize = 9;
pub(super) const CERT_STORE_PROV_SYSTEM_W: usize = 10;
const CERT_STORE_PROV_COLLECTION: usize = 11;
const CERT_STORE_PROV_SYSTEM_REGISTRY_A: usize = 12;
const CERT_STORE_PROV_SYSTEM_REGISTRY_W: usize = 13;
const CERT_SYSTEM_STORE_RELOCATE_FLAG: u32 = 0x8000_0000;
const CERT_STORE_DELETE_FLAG: u32 = 0x10;
const CERT_PHYSICAL_STORE_ADD_ENABLE_FLAG: u32 = 0x1;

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

/// Notes crypt32's `CertOpenStore` without touching it.
pub(crate) fn note_open_store(exports: &[Export]) -> bool {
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
pub(crate) fn arm_root_store() -> usize {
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
pub(super) fn opens_root(provider: *const u8, flags: u32, para: *const core::ffi::c_void) -> bool {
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
        // SAFETY: `readable(addr, unit_size)` verified the memory is mapped and readable for `unit_size` bytes.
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
    // SAFETY: `real` is a valid open store handle and `ca.context` is a valid long-lived Root CA cert context; handles are closed along every path.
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
        // A system store opens its physical stores (.Default, .LocalMachine, .GroupPolicy and
        // so on) through CertOpenStore again: only the outermost call is the game's.
        let (_guard, nested) = enter_making_guard();
        // SAFETY: Forwards caller-provided `CertOpenStore` arguments unchanged to the original function.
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
            log!("tls: the game read the ROOT certificate store n={n}; PeerParty's Root CA listed in this process only");
        });
        with_our_root(store, ca)
    }
}
