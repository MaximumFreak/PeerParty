//! The game's own HTTPS client checking PeerParty's certificate, when that client is
//! Windows' SChannel with automatic validation (libcurl's SChannel back end asks for
//! `SCH_CRED_AUTO_CRED_VALIDATION` and a revocation check). That check doesn't go
//! through the in-process `CertGetCertificateChain` hook (playfab/tls.rs), so it
//! refuses PeerParty's self-signed certificate and the game hangs up.
//!
//! sspicli's `AcquireCredentialsHandleA/W` and `InitializeSecurityContextA/W` are
//! hooked. While the Demonware stand-in is in use, each outbound SChannel credential
//! with automatic validation gets a twin with manual validation (and no revocation
//! check). A connection to a Demonware host (whose lookups resolve to PeerParty's own
//! loopback server) uses the twin; every other connection, and every credential before
//! the stand-in is in use, is untouched and keeps Windows' check.
//!
//! `FreeCredentialsHandle` and `DeleteSecurityContext` are hooked too: a handle's
//! values come back for later credentials and contexts once it's freed, and one still
//! remembered here would put another host's connection on the twin.

use peerparty_base::sync::traced::Mutex;
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::sync::OnceLock;

use retour::GenericDetour;
use windows_sys::Win32::Security::Authentication::Identity::{SCHANNEL_CRED, SecBufferDesc};
use windows_sys::Win32::Security::Credentials::SecHandle;

use crate::log;
use crate::sys::hook::with_lock;
use crate::sys::pe::Export;

type AcquireA = unsafe extern "system" fn(
    *const i8,
    *const i8,
    u32,
    *const c_void,
    *const c_void,
    *const c_void,
    *const c_void,
    *mut SecHandle,
    *mut i64,
) -> i32;
type AcquireW = unsafe extern "system" fn(
    *const u16,
    *const u16,
    u32,
    *const c_void,
    *const c_void,
    *const c_void,
    *const c_void,
    *mut SecHandle,
    *mut i64,
) -> i32;
type IscA = unsafe extern "system" fn(
    *mut SecHandle,
    *mut SecHandle,
    *const i8,
    u32,
    u32,
    u32,
    *const SecBufferDesc,
    u32,
    *mut SecHandle,
    *mut SecBufferDesc,
    *mut u32,
    *mut i64,
) -> i32;
type IscW = unsafe extern "system" fn(
    *mut SecHandle,
    *mut SecHandle,
    *const u16,
    u32,
    u32,
    u32,
    *const SecBufferDesc,
    u32,
    *mut SecHandle,
    *mut SecBufferDesc,
    *mut u32,
    *mut i64,
) -> i32;

type FreeHandle = unsafe extern "system" fn(*mut SecHandle) -> i32;

static ACQ_A: OnceLock<GenericDetour<AcquireA>> = OnceLock::new();
static FREE_CRED: OnceLock<GenericDetour<FreeHandle>> = OnceLock::new();
static DELETE_CTX: OnceLock<GenericDetour<FreeHandle>> = OnceLock::new();
static ACQ_W: OnceLock<GenericDetour<AcquireW>> = OnceLock::new();
static ISC_A: OnceLock<GenericDetour<IscA>> = OnceLock::new();
static ISC_W: OnceLock<GenericDetour<IscW>> = OnceLock::new();

const SECPKG_CRED_OUTBOUND: u32 = 2;
const SCHANNEL_CRED_VERSION: u32 = 4;
const SCH_CRED_MANUAL_CRED_VALIDATION: u32 = 0x8;
const SCH_CRED_AUTO_CRED_VALIDATION: u32 = 0x20;
const SCH_CRED_REVOCATION_CHECK_END_CERT: u32 = 0x100;
const SCH_CRED_REVOCATION_CHECK_CHAIN: u32 = 0x200;
const SCH_CRED_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT: u32 = 0x400;
const SCH_CRED_IGNORE_NO_REVOCATION_CHECK: u32 = 0x800;
const SCH_CRED_IGNORE_REVOCATION_OFFLINE: u32 = 0x1000;

type Handle = (usize, usize);

fn key(h: *const SecHandle) -> Option<Handle> {
    if h.is_null() {
        return None;
    }
    let h = unsafe { std::ptr::read_unaligned(h) };
    (h.dwLower != 0 || h.dwUpper != 0).then_some((h.dwLower, h.dwUpper))
}

/// Credential -> its manual-validation twin.
static TWINS: Mutex<Option<HashMap<Handle, SecHandle>>> =
    Mutex::new("demonware.schannel.twins", None);
/// Contexts started on a twin (their later calls use the twin too).
static OURS: Mutex<Option<HashSet<Handle>>> = Mutex::new("demonware.schannel.ours", None);

/// The flags of an automatic-validation credential's twin: manual validation, no
/// revocation check.
pub fn twin_flags(flags: u32) -> Option<u32> {
    if flags & SCH_CRED_AUTO_CRED_VALIDATION == 0 {
        return None;
    }
    let off = SCH_CRED_AUTO_CRED_VALIDATION
        | SCH_CRED_REVOCATION_CHECK_END_CERT
        | SCH_CRED_REVOCATION_CHECK_CHAIN
        | SCH_CRED_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT;
    Some(
        flags & !off
            | SCH_CRED_MANUAL_CRED_VALIDATION
            | SCH_CRED_IGNORE_NO_REVOCATION_CHECK
            | SCH_CRED_IGNORE_REVOCATION_OFFLINE,
    )
}

fn is_schannel(package: &str) -> bool {
    package.eq_ignore_ascii_case("Microsoft Unified Security Protocol Provider")
        || package.eq_ignore_ascii_case("Schannel")
}

fn is_target_active() -> bool {
    super::active() || crate::https::schannel_active()
}

fn is_target_host(target: &str) -> bool {
    (super::active() && super::is_host(target)) || crate::https::schannel_host(target)
}

/// The twin's SCHANNEL_CRED for `auth`, if it's an outbound one with automatic validation.
fn twin_cred(use_: u32, auth: *const c_void) -> Option<SCHANNEL_CRED> {
    if use_ & SECPKG_CRED_OUTBOUND == 0 || auth.is_null() || !is_target_active() {
        return None;
    }
    let mut sc: SCHANNEL_CRED = unsafe { std::ptr::read_unaligned(auth as *const SCHANNEL_CRED) };
    if sc.dwVersion != SCHANNEL_CRED_VERSION {
        return None;
    }
    sc.dwFlags = twin_flags(sc.dwFlags)?;
    Some(sc)
}

fn remember_twin(real: *const SecHandle, twin: SecHandle) {
    let displaced = if let Some(k) = key(real) {
        crate::sys::lock(&TWINS)
            .get_or_insert_with(HashMap::new)
            .insert(k, twin)
    } else {
        Some(twin)
    };
    if let Some(mut old) = displaced
        && let Some(orig) = FREE_CRED.get()
    {
        unsafe { orig.call(&mut old) };
    }
}

unsafe fn c_text(p: *const i8) -> String {
    if p.is_null() {
        return String::new();
    }
    unsafe { std::ffi::CStr::from_ptr(p) }
        .to_string_lossy()
        .into_owned()
}

unsafe fn w_text(p: *const u16) -> String {
    if p.is_null() {
        return String::new();
    }
    let mut units = Vec::new();
    while units.len() < 4096 {
        let u = unsafe { p.add(units.len()).read_unaligned() };
        if u == 0 {
            break;
        }
        units.push(u);
    }
    String::from_utf16_lossy(&units)
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn acquire_a(
        principal: *const i8,
        package: *const i8,
        use_: u32,
        logon: *const c_void,
        auth: *const c_void,
        get_key: *const c_void,
        arg: *const c_void,
        cred: *mut SecHandle,
        expiry: *mut i64,
    ) -> i32 {
        let Some(orig) = ACQ_A.get() else {
            return -1;
        };
        let r = unsafe { orig.call(principal, package, use_, logon, auth, get_key, arg, cred, expiry) };
        if r == 0
            && is_schannel(&unsafe { c_text(package) })
            && let Some(sc) = twin_cred(use_, auth)
        {
            let mut twin: SecHandle = unsafe { std::mem::zeroed() };
            let ok = unsafe {
                orig.call(
                    principal,
                    package,
                    use_,
                    logon,
                    &sc as *const _ as *const c_void,
                    get_key,
                    arg,
                    &mut twin,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 {
                remember_twin(cred, twin);
            }
        }
        r
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn acquire_w(
        principal: *const u16,
        package: *const u16,
        use_: u32,
        logon: *const c_void,
        auth: *const c_void,
        get_key: *const c_void,
        arg: *const c_void,
        cred: *mut SecHandle,
        expiry: *mut i64,
    ) -> i32 {
        let Some(orig) = ACQ_W.get() else {
            return -1;
        };
        let r = unsafe { orig.call(principal, package, use_, logon, auth, get_key, arg, cred, expiry) };
        if r == 0
            && is_schannel(&unsafe { w_text(package) })
            && let Some(sc) = twin_cred(use_, auth)
        {
            let mut twin: SecHandle = unsafe { std::mem::zeroed() };
            let ok = unsafe {
                orig.call(
                    principal,
                    package,
                    use_,
                    logon,
                    &sc as *const _ as *const c_void,
                    get_key,
                    arg,
                    &mut twin,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 {
                remember_twin(cred, twin);
            }
        }
        r
    }
}

/// The credential a context call should use: the twin for a connection to a
/// Demonware host (or a context already started on the twin), else `None` for `cred`
/// itself. A copy of the twin: a pointer into TWINS would outlive the lock, and another
/// credential's insert can move the map's entries while SSPI still reads it.
fn credential_for(cred: *mut SecHandle, ctx: *mut SecHandle, target: &str) -> Option<SecHandle> {
    let k = key(cred)?;
    let started_here = key(ctx).is_some_and(|c| {
        crate::sys::lock(&OURS)
            .as_ref()
            .is_some_and(|s| s.contains(&c))
    });
    let first_to_ours = key(ctx).is_none() && is_target_host(target);
    if !(started_here || first_to_ours) {
        return None;
    }
    let twins = crate::sys::lock(&TWINS);
    match twins.as_ref().and_then(|t| t.get(&k)) {
        Some(t) => {
            if first_to_ours {
                crate::log::throttled_key(("schannel tls", &target), 2, |n| {
                    log!(
                        "schannel tls: {target} is PeerParty's own server; the game's certificate check for it is PeerParty's n={n}"
                    )
                });
            }
            Some(*t)
        }
        None => None,
    }
}

crate::sys::ffi::ffi_fn! {
    /// A credential freed: its twin goes with it, and its handle is forgotten before
    /// Windows can hand the same values out again.
    unsafe extern "system" fn free_cred(cred: *mut SecHandle) -> i32 {
        let Some(orig) = FREE_CRED.get() else {
            return -1;
        };
        let twin = key(cred).and_then(|k| crate::sys::lock(&TWINS).as_mut().and_then(|t| t.remove(&k)));
        if let Some(mut twin) = twin {
            unsafe { orig.call(&mut twin) };
        }
        unsafe { orig.call(cred) }
    }
}

crate::sys::ffi::ffi_fn! {
    /// A context deleted: forgotten before its handle's values can come back.
    unsafe extern "system" fn delete_ctx(ctx: *mut SecHandle) -> i32 {
        if let Some(k) = key(ctx)
            && let Some(s) = crate::sys::lock(&OURS).as_mut()
        {
            s.remove(&k);
        }
        let Some(orig) = DELETE_CTX.get() else {
            return -1;
        };
        unsafe { orig.call(ctx) }
    }
}

fn note_context(new_ctx: *mut SecHandle) {
    if let Some(c) = key(new_ctx) {
        crate::sys::lock(&OURS)
            .get_or_insert_with(HashSet::new)
            .insert(c);
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn isc_a(
        cred: *mut SecHandle,
        ctx: *mut SecHandle,
        target: *const i8,
        req: u32,
        reserved: u32,
        rep: u32,
        input: *const SecBufferDesc,
        reserved2: u32,
        new_ctx: *mut SecHandle,
        output: *mut SecBufferDesc,
        attrs: *mut u32,
        expiry: *mut i64,
    ) -> i32 {
        let mut twin_handle = credential_for(cred, ctx, &unsafe { c_text(target) });
        let twin = twin_handle.is_some();
        let use_cred = twin_handle.as_mut().map_or(cred, |t| t as *mut SecHandle);
        let Some(orig) = ISC_A.get() else {
            return -1;
        };
        let r = unsafe { orig.call(use_cred, ctx, target, req, reserved, rep, input, reserved2, new_ctx, output, attrs, expiry) };
        if twin && r >= 0 {
            note_context(new_ctx);
        }
        r
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn isc_w(
        cred: *mut SecHandle,
        ctx: *mut SecHandle,
        target: *const u16,
        req: u32,
        reserved: u32,
        rep: u32,
        input: *const SecBufferDesc,
        reserved2: u32,
        new_ctx: *mut SecHandle,
        output: *mut SecBufferDesc,
        attrs: *mut u32,
        expiry: *mut i64,
    ) -> i32 {
        let mut twin_handle = credential_for(cred, ctx, &unsafe { w_text(target) });
        let twin = twin_handle.is_some();
        let use_cred = twin_handle.as_mut().map_or(cred, |t| t as *mut SecHandle);
        let Some(orig) = ISC_W.get() else {
            return -1;
        };
        let r = unsafe { orig.call(use_cred, ctx, target, req, reserved, rep, input, reserved2, new_ctx, output, attrs, expiry) };
        if twin && r >= 0 {
            note_context(new_ctx);
        }
        r
    }
}

/// sspicli loaded: hooks its credential and client-context calls. How many are hooked.
pub fn attach(exports: &[Export]) -> usize {
    let find = |name: &str| {
        exports
            .iter()
            .find(|e| e.name == name)
            .map(|e| e.addr as usize)
    };
    let mut n = 0;
    with_lock(|| {
        macro_rules! hook {
            ($cell:ident, $ty:ty, $name:literal, $detour:ident) => {
                if $cell.get().is_none() {
                    if let Some(addr) = find($name) {
                        let target: $ty = unsafe { std::mem::transmute(addr) };
                        if let Ok(h) = unsafe { GenericDetour::new(target, $detour) } {
                            // Kept before it's on: the detour reads it at once, from
                            // whichever thread calls first.
                            if $cell.set(h).is_ok()
                                && let Some(detour) = $cell.get()
                                && unsafe { detour.enable() }.is_ok()
                            {
                                n += 1;
                            }
                        }
                    }
                }
            };
        }
        hook!(ACQ_A, AcquireA, "AcquireCredentialsHandleA", acquire_a);
        hook!(ACQ_W, AcquireW, "AcquireCredentialsHandleW", acquire_w);
        hook!(ISC_A, IscA, "InitializeSecurityContextA", isc_a);
        hook!(ISC_W, IscW, "InitializeSecurityContextW", isc_w);
        hook!(FREE_CRED, FreeHandle, "FreeCredentialsHandle", free_cred);
        hook!(DELETE_CTX, FreeHandle, "DeleteSecurityContext", delete_ctx);
    });
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_automatic_validation_gets_a_manual_twin() {
        // libcurl's SChannel with peer verification on.
        let twin =
            twin_flags(SCH_CRED_AUTO_CRED_VALIDATION | SCH_CRED_REVOCATION_CHECK_CHAIN).unwrap();
        assert_eq!(twin & SCH_CRED_AUTO_CRED_VALIDATION, 0);
        assert_eq!(twin & SCH_CRED_REVOCATION_CHECK_CHAIN, 0);
        assert_ne!(twin & SCH_CRED_MANUAL_CRED_VALIDATION, 0);
        assert_ne!(twin & SCH_CRED_IGNORE_NO_REVOCATION_CHECK, 0);
        // Other flags stay.
        assert_ne!(
            twin_flags(SCH_CRED_AUTO_CRED_VALIDATION | 0x4).unwrap() & 0x4,
            0
        );
        // A credential that already validates by hand is left alone.
        assert_eq!(twin_flags(SCH_CRED_MANUAL_CRED_VALIDATION), None);
    }

    #[test]
    fn only_demonware_connections_use_the_twin() {
        crate::demonware::set_active();
        let mut cred = SecHandle {
            dwLower: 0x1111,
            dwUpper: 0x2222,
        };
        let twin = SecHandle {
            dwLower: 0x3333,
            dwUpper: 0x4444,
        };
        remember_twin(&cred, twin);
        let mut none = SecHandle {
            dwLower: 0,
            dwUpper: 0,
        };
        let c = credential_for(&mut cred, &mut none, "title-pc-auth3.prod.demonware.net");
        assert_eq!(c.map(|c| c.dwLower), Some(0x3333));
        assert!(credential_for(&mut cred, &mut none, "www.example.com").is_none());
        // A context started on the twin keeps it, whatever name its later calls give.
        let mut ctx = SecHandle {
            dwLower: 0x5555,
            dwUpper: 1,
        };
        note_context(&mut ctx);
        assert_eq!(
            credential_for(&mut cred, &mut ctx, "").map(|c| c.dwLower),
            Some(0x3333)
        );
    }

    #[test]
    fn w_text_reads_unaligned_and_bounded_utf16() {
        let wide: Vec<u16> = "Schannel\0".encode_utf16().collect();
        let mut backing = vec![0u16; wide.len() + 1];
        let raw = backing.as_mut_ptr().cast::<u8>();
        unsafe {
            std::ptr::copy_nonoverlapping(wide.as_ptr().cast::<u8>(), raw.add(1), wide.len() * 2);
            assert_eq!(w_text(raw.add(1).cast::<u16>()), "Schannel");
            let empty = [0u16; 2];
            assert_eq!(w_text(empty.as_ptr().cast::<u8>().add(1).cast::<u16>()), "");
            assert_eq!(w_text(std::ptr::null()), "");
        }
        let long = vec![u16::from(b'a'); 5000];
        assert_eq!(unsafe { w_text(long.as_ptr()) }.len(), 4096);
    }
}
