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

use windows_sys::Win32::Security::Authentication::Identity::{SCHANNEL_CRED, SecBufferDesc};
use windows_sys::Win32::Security::Credentials::SecHandle;

use crate::log;
use crate::sys::detour::DetourSlot;
use crate::sys::pe::Export;
use crate::sys::win::LastErrorGuard;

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

static ACQ_A: DetourSlot<AcquireA> = DetourSlot::new();
static FREE_CRED: DetourSlot<FreeHandle> = DetourSlot::new();
static DELETE_CTX: DetourSlot<FreeHandle> = DetourSlot::new();
static ACQ_W: DetourSlot<AcquireW> = DetourSlot::new();
static ISC_A: DetourSlot<IscA> = DetourSlot::new();
static ISC_W: DetourSlot<IscW> = DetourSlot::new();

const SECPKG_CRED_OUTBOUND: u32 = 2;
const SCHANNEL_CRED_VERSION: u32 = 4;
const SCH_CREDENTIALS_VERSION: u32 = 5;
const SCH_CRED_MANUAL_CRED_VALIDATION: u32 = 0x8;
const SCH_CRED_AUTO_CRED_VALIDATION: u32 = 0x20;
const SCH_CRED_REVOCATION_CHECK_END_CERT: u32 = 0x100;
const SCH_CRED_REVOCATION_CHECK_CHAIN: u32 = 0x200;
const SCH_CRED_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT: u32 = 0x400;
const SCH_CRED_IGNORE_NO_REVOCATION_CHECK: u32 = 0x800;
const SCH_CRED_IGNORE_REVOCATION_OFFLINE: u32 = 0x1000;

/// Windows `SCH_CREDENTIALS` (version 5, introduced in Windows 10 1809; used by modern
/// libcurl SChannel backends). Layout matches `<schannel.h>`.
#[repr(C)]
struct SchCredentials {
    dw_version: u32,
    dw_cred_format: u32,
    c_creds: u32,
    pa_cred: *mut *const c_void,
    h_root_store: *mut c_void,
    c_mappers: u32,
    aph_mappers: *mut *mut c_void,
    dw_session_lifespan: u32,
    dw_flags: u32,
    c_tls_parameters: u32,
    p_tls_parameters: *mut c_void,
}

enum TwinAuth {
    V4(SCHANNEL_CRED),
    V5(SchCredentials),
}

impl TwinAuth {
    fn as_ptr(&self) -> *const c_void {
        match self {
            Self::V4(sc) => sc as *const SCHANNEL_CRED as *const c_void,
            Self::V5(sc) => sc as *const SchCredentials as *const c_void,
        }
    }
}

pub(crate) type Handle = (usize, usize);

fn key(h: *const SecHandle) -> Option<Handle> {
    if h.is_null() {
        return None;
    }
    // SAFETY: Caller passes a non-null SSPI `SecHandle` pointer from the hook boundary or tests.
    let h = unsafe { std::ptr::read_unaligned(h) };
    (h.dwLower != 0 || h.dwUpper != 0).then_some((h.dwLower, h.dwUpper))
}

const MAX_TWINS: usize = 512;
const MAX_CONTEXTS: usize = 1024;

/// Per-instance SChannel credential-twin and context tracking state.
pub(crate) struct SchannelState {
    /// Credential -> its manual-validation twin.
    twins: Mutex<HashMap<Handle, SecHandle>>,
    /// Contexts started on a twin (their later calls use the twin too).
    ours: Mutex<HashSet<Handle>>,
}

impl SchannelState {
    pub(crate) fn new() -> Self {
        Self {
            twins: Mutex::new("demonware.schannel.twins", HashMap::new()),
            ours: Mutex::new("demonware.schannel.ours", HashSet::new()),
        }
    }

    pub(crate) fn remember_twin(&self, k: Handle, twin: SecHandle) -> Option<SecHandle> {
        let mut map = super::lock_sdk(&self.twins, "demonware.schannel.twins");
        if map.len() >= MAX_TWINS && !map.contains_key(&k) {
            return Some(twin);
        }
        map.insert(k, twin)
    }

    pub(crate) fn get_twin(&self, k: Handle) -> Option<SecHandle> {
        super::lock_sdk(&self.twins, "demonware.schannel.twins")
            .get(&k)
            .copied()
    }

    pub(crate) fn take_twin(&self, k: Handle) -> Option<SecHandle> {
        super::lock_sdk(&self.twins, "demonware.schannel.twins").remove(&k)
    }

    pub(crate) fn note_context(&self, c: Handle) {
        let mut set = super::lock_sdk(&self.ours, "demonware.schannel.ours");
        if set.len() < MAX_CONTEXTS || set.contains(&c) {
            set.insert(c);
        }
    }

    pub(crate) fn is_ours(&self, c: Handle) -> bool {
        super::lock_sdk(&self.ours, "demonware.schannel.ours").contains(&c)
    }

    pub(crate) fn remove_context(&self, c: Handle) {
        super::lock_sdk(&self.ours, "demonware.schannel.ours").remove(&c);
    }
}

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

/// The twin's `SCHANNEL_CRED` (v4) or `SCH_CREDENTIALS` (v5) for `auth`, if it's an
/// outbound credential with automatic validation.
fn twin_cred(use_: u32, auth: *const c_void) -> Option<TwinAuth> {
    if use_ & SECPKG_CRED_OUTBOUND == 0 || auth.is_null() || !is_target_active() {
        return None;
    }
    // SAFETY: `auth` is non-null and points to an outbound SChannel credential struct starting with `dwVersion`.
    let version = unsafe { std::ptr::read_unaligned(auth as *const u32) };
    match version {
        SCHANNEL_CRED_VERSION => {
            // SAFETY: `version == SCHANNEL_CRED_VERSION` (4) guarantees the struct is `SCHANNEL_CRED`.
            let mut sc: SCHANNEL_CRED =
                unsafe { std::ptr::read_unaligned(auth as *const SCHANNEL_CRED) };
            sc.dwFlags = twin_flags(sc.dwFlags)?;
            Some(TwinAuth::V4(sc))
        }
        SCH_CREDENTIALS_VERSION => {
            // SAFETY: `version == SCH_CREDENTIALS_VERSION` (5) guarantees the struct is `SchCredentials`.
            let mut sc: SchCredentials =
                unsafe { std::ptr::read_unaligned(auth as *const SchCredentials) };
            sc.dw_flags = twin_flags(sc.dw_flags)?;
            Some(TwinAuth::V5(sc))
        }
        _ => None,
    }
}

fn remember_twin(real: *const SecHandle, twin: SecHandle) {
    let displaced = if let Some(k) = key(real) {
        super::state().schannel.remember_twin(k, twin)
    } else {
        Some(twin)
    };
    if let Some(mut old) = displaced {
        if let Some(orig) = FREE_CRED.get() {
            // SAFETY: `orig` is the real `FreeCredentialsHandle` and `old` is an owned displaced twin handle.
            unsafe { orig.call(&mut old) };
        } else {
            log!(
                "schannel: displaced twin ({:#x}, {:#x}) leaked because FreeCredentialsHandle is unarmed",
                old.dwLower,
                old.dwUpper
            );
        }
    }
}

/// # Safety
/// `p` must be null or point to a readable NUL-terminated ASCII/UTF-8 C string.
unsafe fn c_text(p: *const i8) -> String {
    if p.is_null() {
        return String::new();
    }
    crate::sys::read::utf8(p as usize, 4096).unwrap_or_default()
}

/// # Safety
/// `p` must be null or point to a readable NUL-terminated UTF-16 string (up to 4096 code units).
unsafe fn w_text(p: *const u16) -> String {
    if p.is_null() {
        return String::new();
    }
    let mut stack = [0u16; 256];
    let mut len = 0;
    while let Some(slot) = stack.get_mut(len) {
        // SAFETY: Caller guarantees `p` is valid up to the NUL terminator or 4096 UTF-16 code units.
        let u = unsafe { p.add(len).read_unaligned() };
        if u == 0 {
            return String::from_utf16_lossy(stack.get(..len).unwrap_or_default());
        }
        *slot = u;
        len += 1;
    }
    let mut units = Vec::with_capacity(512);
    units.extend_from_slice(&stack);
    while units.len() < 4096 {
        // SAFETY: Caller guarantees `p` is valid up to the NUL terminator or 4096 UTF-16 code units.
        let u = unsafe { p.add(units.len()).read_unaligned() };
        if u == 0 {
            break;
        }
        units.push(u);
    }
    String::from_utf16_lossy(&units)
}

/// Acquires a manual-validation twin credential when `package` is Schannel and
/// remembers it against `cred`.
///
/// # Safety
/// `cred` must be a valid credential out-pointer from the preceding
/// `AcquireCredentialsHandle{A,W}` call, and `call_orig` must invoke the matching
/// real export with valid forwarded arguments.
unsafe fn acquire_twin<F>(
    r: i32,
    is_pkg_schannel: impl FnOnce() -> bool,
    use_: u32,
    auth: *const c_void,
    cred: *mut SecHandle,
    call_orig: F,
) where
    F: FnOnce(*const c_void, *mut SecHandle) -> i32,
{
    if r == 0 {
        let _err = LastErrorGuard::new();
        if is_pkg_schannel()
            && let Some(sc) = twin_cred(use_, auth)
        {
            // SAFETY: `SecHandle` is plain integer fields; zero is a valid uninitialized handle.
            let mut twin: SecHandle = unsafe { std::mem::zeroed() };
            if call_orig(sc.as_ptr(), &mut twin) == 0 {
                remember_twin(cred, twin);
            }
        }
    }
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
        // SAFETY: Forwards the caller's exact `AcquireCredentialsHandleA` arguments to the real sspicli export.
        let r = unsafe { orig.call(principal, package, use_, logon, auth, get_key, arg, cred, expiry) };
        // SAFETY: `package` is a readable NUL-terminated ANSI string (or null) passed to `AcquireCredentialsHandleA`.
        unsafe {
            acquire_twin(
                r,
                || is_schannel(&c_text(package)),
                use_,
                auth,
                cred,
                |sc, twin| {
                    orig.call(
                        principal,
                        package,
                        use_,
                        logon,
                        sc,
                        get_key,
                        arg,
                        twin,
                        std::ptr::null_mut(),
                    )
                },
            );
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
        // SAFETY: Forwards the caller's exact `AcquireCredentialsHandleW` arguments to the real sspicli export.
        let r = unsafe { orig.call(principal, package, use_, logon, auth, get_key, arg, cred, expiry) };
        // SAFETY: `package` is a readable NUL-terminated UTF-16 string (or null) passed to `AcquireCredentialsHandleW`.
        unsafe {
            acquire_twin(
                r,
                || is_schannel(&w_text(package)),
                use_,
                auth,
                cred,
                |sc, twin| {
                    orig.call(
                        principal,
                        package,
                        use_,
                        logon,
                        sc,
                        get_key,
                        arg,
                        twin,
                        std::ptr::null_mut(),
                    )
                },
            );
        }
        r
    }
}

/// The credential a context call should use: the twin for a connection to a
/// Demonware host (or a context already started on the twin), else `None` for `cred`
/// itself. A copy of the twin: a pointer into TWINS would outlive the lock, and another
/// credential's insert can move the map's entries while SSPI still reads it.
fn credential_for(
    cred: *mut SecHandle,
    ctx: *mut SecHandle,
    target_fn: impl FnOnce() -> String,
) -> Option<SecHandle> {
    let k = key(cred)?;
    let ctx_key = key(ctx);
    let started_here = ctx_key.is_some_and(|c| super::state().schannel.is_ours(c));
    if !started_here && ctx_key.is_some() {
        return None;
    }
    let t = super::state().schannel.get_twin(k)?;
    if !started_here {
        let target = target_fn();
        if !is_target_host(&target) {
            return None;
        }
        crate::log::throttled_key(("schannel tls", &target), 2, |n| {
            log!(
                "schannel tls: {target} is PeerParty's own server; the game's certificate check for it is PeerParty's n={n}"
            );
        });
    }
    Some(t)
}

crate::sys::ffi::ffi_fn! {
    /// A credential freed: its twin goes with it, and its handle is forgotten before
    /// Windows can hand the same values out again.
    unsafe extern "system" fn free_cred(cred: *mut SecHandle) -> i32 {
        let Some(orig) = FREE_CRED.get() else {
            return -1;
        };
        {
            let _err = LastErrorGuard::new();
            let twin = key(cred).and_then(|k| super::state().schannel.take_twin(k));
            if let Some(mut twin) = twin {
                // SAFETY: `orig` is the real `FreeCredentialsHandle` and `twin` is the owned twin handle removed from the map.
                unsafe { orig.call(&mut twin) };
            }
        }
        // SAFETY: Forwards the caller's exact `SecHandle` pointer to the real `FreeCredentialsHandle`.
        unsafe { orig.call(cred) }
    }
}

crate::sys::ffi::ffi_fn! {
    /// A context deleted: forgotten before its handle's values can come back.
    unsafe extern "system" fn delete_ctx(ctx: *mut SecHandle) -> i32 {
        {
            let _err = LastErrorGuard::new();
            if let Some(k) = key(ctx) {
                super::state().schannel.remove_context(k);
            }
        }
        // SAFETY: Forwards the caller's exact `SecHandle` pointer to the real `DeleteSecurityContext`.
        DELETE_CTX.call_or(-1, |orig| unsafe { orig.call(ctx) })
    }
}

fn note_context(new_ctx: *mut SecHandle) {
    if let Some(c) = key(new_ctx) {
        super::state().schannel.note_context(c);
    }
}

/// Runs an `InitializeSecurityContext{A,W}` call using the twin credential when
/// targeting a Demonware host and records the resulting context handle.
fn call_isc_with_twin(
    cred: *mut SecHandle,
    ctx: *mut SecHandle,
    new_ctx: *mut SecHandle,
    target_fn: impl FnOnce() -> String,
    call_orig: impl FnOnce(*mut SecHandle) -> i32,
) -> i32 {
    let mut twin_handle = {
        let _err = LastErrorGuard::new();
        credential_for(cred, ctx, target_fn)
    };
    let twin = twin_handle.is_some();
    let use_cred = twin_handle.as_mut().map_or(cred, |t| t as *mut SecHandle);
    let r = call_orig(use_cred);
    if twin && r >= 0 {
        let _err = LastErrorGuard::new();
        note_context(new_ctx);
    }
    r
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
        call_isc_with_twin(
            cred,
            ctx,
            new_ctx,
            // SAFETY: `target` is a readable NUL-terminated ANSI string (or null) passed to `InitializeSecurityContextA`.
            || unsafe { c_text(target) },
            // SAFETY: Forwards the caller's `InitializeSecurityContextA` arguments, substituting our stack-local twin handle copy if active.
            |use_cred| ISC_A.call_or(-1, |orig| unsafe {
                orig.call(use_cred, ctx, target, req, reserved, rep, input, reserved2, new_ctx, output, attrs, expiry)
            }),
        )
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
        call_isc_with_twin(
            cred,
            ctx,
            new_ctx,
            // SAFETY: `target` is a readable NUL-terminated UTF-16 string (or null) passed to `InitializeSecurityContextW`.
            || unsafe { w_text(target) },
            // SAFETY: Forwards the caller's `InitializeSecurityContextW` arguments, substituting our stack-local twin handle copy if active.
            |use_cred| ISC_W.call_or(-1, |orig| unsafe {
                orig.call(use_cred, ctx, target, req, reserved, rep, input, reserved2, new_ctx, output, attrs, expiry)
            }),
        )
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
    macro_rules! hook {
        ($cell:ident, $name:literal, $detour:ident) => {
            if !$cell.is_armed()
                && let Some(addr) = find($name)
            {
                // SAFETY: `addr` is the named SSP/Schannel export matching `$detour`'s signature.
                if unsafe { $cell.arm_at(addr, $detour, "schannel", $name) } {
                    n += 1;
                }
            }
        };
    }
    hook!(ACQ_A, "AcquireCredentialsHandleA", acquire_a);
    hook!(ACQ_W, "AcquireCredentialsHandleW", acquire_w);
    hook!(ISC_A, "InitializeSecurityContextA", isc_a);
    hook!(ISC_W, "InitializeSecurityContextW", isc_w);
    hook!(FREE_CRED, "FreeCredentialsHandle", free_cred);
    hook!(DELETE_CTX, "DeleteSecurityContext", delete_ctx);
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
        let c = credential_for(&mut cred, &mut none, || {
            "title-pc-auth3.prod.demonware.net".to_string()
        });
        assert_eq!(c.map(|c| c.dwLower), Some(0x3333));
        assert!(credential_for(&mut cred, &mut none, || "www.example.com".to_string()).is_none());
        // A context started on the twin keeps it, whatever name its later calls give.
        let mut ctx = SecHandle {
            dwLower: 0x5555,
            dwUpper: 1,
        };
        note_context(&mut ctx);
        assert_eq!(
            credential_for(&mut cred, &mut ctx, String::new).map(|c| c.dwLower),
            Some(0x3333)
        );
    }

    #[test]
    fn w_text_reads_unaligned_and_bounded_utf16() {
        let wide: Vec<u16> = "Schannel\0".encode_utf16().collect();
        let mut backing = vec![0u16; wide.len() + 1];
        let raw = backing.as_mut_ptr().cast::<u8>();
        // SAFETY: `backing` has `wide.len() + 1` u16s so writing at byte offset 1 stays in bounds.
        unsafe {
            std::ptr::copy_nonoverlapping(wide.as_ptr().cast::<u8>(), raw.add(1), wide.len() * 2);
            assert_eq!(w_text(raw.add(1).cast::<u16>()), "Schannel");
            let empty = [0u16; 2];
            assert_eq!(w_text(empty.as_ptr().cast::<u8>().add(1).cast::<u16>()), "");
            assert_eq!(w_text(std::ptr::null()), "");
        }
        let long = vec![u16::from(b'a'); 5000];
        // SAFETY: `long` holds 5000 initialized UTF-16 code units, exceeding the 4096-unit cap in `w_text`.
        assert_eq!(unsafe { w_text(long.as_ptr()) }.len(), 4096);
    }

    #[test]
    fn twin_cred_supports_v5_and_rejects_unknown_versions() {
        crate::demonware::set_active();
        // Unknown version (e.g. 6) is rejected without over-reading past dwVersion.
        let version: u32 = 6;
        assert!(twin_cred(SECPKG_CRED_OUTBOUND, (&raw const version).cast()).is_none());

        // SCH_CREDENTIALS (version 5) with auto validation produces a manual-validation v5 twin.
        // SAFETY: `SchCredentials` is a plain C struct of integers and pointers; zeroing is valid.
        let mut v5: SchCredentials = unsafe { std::mem::zeroed() };
        v5.dw_version = SCH_CREDENTIALS_VERSION;
        v5.dw_flags = SCH_CRED_AUTO_CRED_VALIDATION | SCH_CRED_REVOCATION_CHECK_CHAIN;
        let Some(TwinAuth::V5(twin)) = twin_cred(SECPKG_CRED_OUTBOUND, (&raw const v5).cast())
        else {
            panic!("expected V5 twin");
        };
        assert_eq!(twin.dw_version, SCH_CREDENTIALS_VERSION);
        assert_eq!(twin.dw_flags & SCH_CRED_AUTO_CRED_VALIDATION, 0);
        assert_ne!(twin.dw_flags & SCH_CRED_MANUAL_CRED_VALIDATION, 0);
    }
}
