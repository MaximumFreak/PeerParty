//! GDK offline network-gate hooks (`IXNetworkingImpl` and `IXUserImpl`).
//!
//! - `XNetworkingGetConnectivityHint` upgrades local-only or uninitialized connectivity
//!   hints to `InternetAccess` so offline GDK titles do not gate multiplayer UI before
//!   reaching PeerParty's local stand-in.
//! - `XNetworkingQuerySecurityInformationForUrl[Utf16]Async` and
//!   `XUserGetTokenAndSignature[Utf16]Async` answer locally for PeerParty's Xbox Live
//!   stand-in hosts (leaving `privacy.xboxlive.com` on the runtime's real token when
//!   available, falling back locally only if the runtime rejects it synchronously) so
//!   GDK titles can reach PeerParty's loopback HTTPS server without live Xbox auth/NSAL.

use crate::log;
use crate::sys::detour::DetourSlot;
use crate::sys::win::LastErrorGuard;

use super::ui::{AsyncWork, E_FAIL, SLOT_RUN, arm, done, method, threading};

/// `XNetworkingGetConnectivityHint(this, connectivityHint)`.
type GetConnectivityHint = unsafe extern "system" fn(usize, *mut ConnectivityHint) -> i32;
/// `XNetworkingQuerySecurityInformationForUrl[Utf16]Async(this, url, asyncBlock)`.
type QuerySecInfo = unsafe extern "system" fn(usize, usize, usize) -> i32;
/// `XNetworkingQuerySecurityInformationForUrl[Utf16]AsyncResultSize(this, asyncBlock, byteCount)`.
type QuerySecInfoSize = unsafe extern "system" fn(usize, usize, *mut usize) -> i32;
/// `XNetworkingQuerySecurityInformationForUrl[Utf16]AsyncResult(this, asyncBlock, bufSize, bufUsed, buf, outInfo)`.
type QuerySecInfoResult = unsafe extern "system" fn(
    usize,
    usize,
    usize,
    *mut usize,
    *mut u8,
    *mut *mut SecurityInformation,
) -> i32;
/// `XUserGetTokenAndSignature[Utf16]Async(this, user, options, method, url, headerCount, headers, bodySize, bodyBuffer, async)`.
type UserGetTokenAsync = unsafe extern "system" fn(
    usize,
    usize,
    u32,
    usize,
    usize,
    usize,
    usize,
    usize,
    usize,
    usize,
) -> i32;
/// `XUserGetTokenAndSignature[Utf16]ResultSize(this, async, bufferSize)`.
type UserGetTokenSize = unsafe extern "system" fn(usize, usize, *mut usize) -> i32;
/// `XUserGetTokenAndSignature[Utf16]Result(this, async, bufferSize, buffer, ptrToBuffer, bufferUsed)`.
type UserGetTokenResult = unsafe extern "system" fn(
    usize,
    usize,
    usize,
    *mut u8,
    *mut *mut TokenSigData,
    *mut usize,
) -> i32;

/// `XUserGetTokenAndSignatureData` / `XUserGetTokenAndSignatureUtf16Data` (`XUser.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct TokenSigData {
    token_len: usize,
    signature_len: usize,
    token: *const u8,
    signature: *const u8,
}

/// `XNetworkingConnectivityHint` (`XNetworking.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct ConnectivityHint {
    connectivity_level: u32,
    connectivity_cost: u32,
    iana_interface_type: u32,
    network_initialized: u8,
    approaching_data_limit: u8,
    over_data_limit: u8,
    roaming: u8,
}

/// `XNetworkingSecurityInformation` (`XNetworking.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct SecurityInformation {
    enabled_http_security_protocol_flags: u32,
    thumbprint_count: usize,
    thumbprints: *mut core::ffi::c_void,
}

// IXNetworkingImpl: IUnknown (0-2), UDP port calls (3-7), security information queries (8-13),
// XNetworkingVerifyServerCertificate (14), XNetworkingGetConnectivityHint (15).
const SLOT_QUERY_SEC_A: usize = 8;
const SLOT_QUERY_SEC_A_SIZE: usize = 9;
const SLOT_QUERY_SEC_A_RESULT: usize = 10;
const SLOT_QUERY_SEC_W: usize = 11;
const SLOT_QUERY_SEC_W_SIZE: usize = 12;
const SLOT_QUERY_SEC_W_RESULT: usize = 13;
const SLOT_GET_CONNECTIVITY_HINT: usize = 15;
// IXUserImpl: IUnknown (0-2), ..., XUserGetTokenAndSignature[Utf16]Async/ResultSize/Result (23-28).
const SLOT_USER_GET_TOKEN_A: usize = 23;
const SLOT_USER_GET_TOKEN_A_SIZE: usize = 24;
const SLOT_USER_GET_TOKEN_A_RESULT: usize = 25;
const SLOT_USER_GET_TOKEN_W: usize = 26;
const SLOT_USER_GET_TOKEN_W_SIZE: usize = 27;
const SLOT_USER_GET_TOKEN_W_RESULT: usize = 28;

const E_INVALIDARG: i32 = 0x8007_0057_u32 as i32;
const HRESULT_INSUFFICIENT_BUFFER: i32 = 0x8007_007A_u32 as i32;
/// `WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2`.
const TLS_12_13_FLAGS: u32 = 0x0000_0800;
const LOCAL_XBL_TOKEN: &str = "XBL3.0 x=0;peerparty";
const CONNECTIVITY_INTERNET_ACCESS: u32 = 3;
const CONNECTIVITY_COST_UNRESTRICTED: u32 = 1;
const IANA_ETHERNET_CSMACD: u32 = 6;

static GET_HINT: DetourSlot<GetConnectivityHint> = DetourSlot::new();
static QUERY_SEC_A: DetourSlot<QuerySecInfo> = DetourSlot::new();
static QUERY_SEC_A_SIZE: DetourSlot<QuerySecInfoSize> = DetourSlot::new();
static QUERY_SEC_A_RESULT: DetourSlot<QuerySecInfoResult> = DetourSlot::new();
static QUERY_SEC_W: DetourSlot<QuerySecInfo> = DetourSlot::new();
static QUERY_SEC_W_SIZE: DetourSlot<QuerySecInfoSize> = DetourSlot::new();
static QUERY_SEC_W_RESULT: DetourSlot<QuerySecInfoResult> = DetourSlot::new();
static USER_TOKEN_A: DetourSlot<UserGetTokenAsync> = DetourSlot::new();
static USER_TOKEN_A_SIZE: DetourSlot<UserGetTokenSize> = DetourSlot::new();
static USER_TOKEN_A_RESULT: DetourSlot<UserGetTokenResult> = DetourSlot::new();
static USER_TOKEN_W: DetourSlot<UserGetTokenAsync> = DetourSlot::new();
static USER_TOKEN_W_SIZE: DetourSlot<UserGetTokenSize> = DetourSlot::new();
static USER_TOKEN_W_RESULT: DetourSlot<UserGetTokenResult> = DetourSlot::new();

pub(super) fn networking_armed() -> bool {
    GET_HINT.is_armed()
}

pub(super) fn xuser_armed() -> bool {
    USER_TOKEN_A.is_armed()
}

/// Arms `slot` against `addr` (verified inside `xgameruntime.dll` by `method`) when present
/// and distinct from `skip_if_eq`.
///
/// # Safety
///
/// `addr` must be a valid function pointer with ABI matching `T`.
unsafe fn arm_opt<T>(
    slot: &DetourSlot<T>,
    addr: Option<usize>,
    skip_if_eq: Option<usize>,
    detour: T,
    label: &str,
) where
    T: retour::Function + Copy + Send + Sync + 'static,
{
    if let Some(a) = addr
        && addr != skip_if_eq
    {
        // SAFETY: Caller guarantees `a` is a verified `xgameruntime.dll` vtable entry for `T`.
        let target: T = unsafe { std::mem::transmute_copy(&a) };
        let _ = arm(slot, target, detour, label);
    }
}

/// Hooks `IXNetworkingImpl` connectivity hint and per-URL security info queries so
/// GDK titles reach PeerParty's local Xbox Live stand-in hosts even when the system
/// runtime reports local-only connectivity or lacks NSAL data for those hosts.
///
/// # Safety
///
/// `obj` must be a valid `IXNetworkingImpl` pointer returned by `xgameruntime.dll`.
pub(super) unsafe fn hook_networking(obj: usize) {
    if !GET_HINT.is_armed() {
        // SAFETY: Caller guarantees `obj` implements `IXNetworkingImpl`.
        let f = unsafe { method(obj, SLOT_GET_CONNECTIVITY_HINT) };
        // SAFETY: `method` verified `f` lies inside `xgameruntime.dll`.
        unsafe {
            arm_opt(
                &GET_HINT,
                f,
                None,
                get_connectivity_hint,
                "XNetworkingGetConnectivityHint",
            );
        }
    }
    if !QUERY_SEC_A.is_armed() {
        // SAFETY: Caller guarantees `obj` implements `IXNetworkingImpl`.
        let (f_a, f_a_sz, f_a_res, f_w, f_w_sz, f_w_res) = unsafe {
            (
                method(obj, SLOT_QUERY_SEC_A),
                method(obj, SLOT_QUERY_SEC_A_SIZE),
                method(obj, SLOT_QUERY_SEC_A_RESULT),
                method(obj, SLOT_QUERY_SEC_W),
                method(obj, SLOT_QUERY_SEC_W_SIZE),
                method(obj, SLOT_QUERY_SEC_W_RESULT),
            )
        };
        if f_a.is_some() && f_a_sz.is_some() && f_a_res.is_some() {
            // SAFETY: `method` verified every address lies inside `xgameruntime.dll`.
            unsafe {
                arm_opt(&QUERY_SEC_A, f_a, None, query_sec_a, "QuerySecInfoA");
                arm_opt(
                    &QUERY_SEC_A_SIZE,
                    f_a_sz,
                    None,
                    query_sec_a_size,
                    "QuerySecInfoASize",
                );
                arm_opt(
                    &QUERY_SEC_A_RESULT,
                    f_a_res,
                    None,
                    query_sec_a_result,
                    "QuerySecInfoAResult",
                );
            }
        }
        // SAFETY: `method` verified every address lies inside `xgameruntime.dll`.
        unsafe {
            arm_opt(&QUERY_SEC_W, f_w, f_a, query_sec_w, "QuerySecInfoW");
            arm_opt(
                &QUERY_SEC_W_SIZE,
                f_w_sz,
                f_a_sz,
                query_sec_w_size,
                "QuerySecInfoWSize",
            );
            arm_opt(
                &QUERY_SEC_W_RESULT,
                f_w_res,
                f_a_res,
                query_sec_w_result,
                "QuerySecInfoWResult",
            );
        }
    }
}

/// Hooks `IXUserImpl` token-and-signature calls so GDK titles can authenticate
/// against PeerParty's local Xbox Live stand-in hosts.
///
/// # Safety
///
/// `obj` must be a valid `IXUserImpl` pointer returned by `xgameruntime.dll`.
pub(super) unsafe fn hook_xuser(obj: usize) {
    if !USER_TOKEN_A.is_armed() {
        // SAFETY: Caller guarantees `obj` implements `IXUserImpl`.
        let (f_a, f_a_sz, f_a_res, f_w, f_w_sz, f_w_res) = unsafe {
            (
                method(obj, SLOT_USER_GET_TOKEN_A),
                method(obj, SLOT_USER_GET_TOKEN_A_SIZE),
                method(obj, SLOT_USER_GET_TOKEN_A_RESULT),
                method(obj, SLOT_USER_GET_TOKEN_W),
                method(obj, SLOT_USER_GET_TOKEN_W_SIZE),
                method(obj, SLOT_USER_GET_TOKEN_W_RESULT),
            )
        };
        if f_a.is_some() && f_a_sz.is_some() && f_a_res.is_some() {
            // SAFETY: `method` verified every address lies inside `xgameruntime.dll`.
            unsafe {
                arm_opt(&USER_TOKEN_A, f_a, None, user_token_a, "UserGetTokenA");
                arm_opt(
                    &USER_TOKEN_A_SIZE,
                    f_a_sz,
                    None,
                    user_token_a_size,
                    "UserGetTokenASize",
                );
                arm_opt(
                    &USER_TOKEN_A_RESULT,
                    f_a_res,
                    None,
                    user_token_a_result,
                    "UserGetTokenAResult",
                );
            }
        }
        // SAFETY: `method` verified every address lies inside `xgameruntime.dll`.
        unsafe {
            arm_opt(&USER_TOKEN_W, f_w, f_a, user_token_w, "UserGetTokenW");
            arm_opt(
                &USER_TOKEN_W_SIZE,
                f_w_sz,
                f_a_sz,
                user_token_w_size,
                "UserGetTokenWSize",
            );
            arm_opt(
                &USER_TOKEN_W_RESULT,
                f_w_res,
                f_a_res,
                user_token_w_result,
                "UserGetTokenWResult",
            );
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TokenPolicy {
    /// Purely local PeerParty Xbox Live host: answer locally right away.
    Local,
    /// Hybrid host (`privacy.xboxlive.com`): try the runtime first so real block/mute
    /// lists stay intact for signed-in online users, falling back locally on sync failure.
    Fallback,
    /// Not a PeerParty host: leave entirely to the runtime.
    Passthrough,
}

fn token_policy(host: &str) -> TokenPolicy {
    match super::service_of(host) {
        Some("privacy") => TokenPolicy::Fallback,
        Some(_) => TokenPolicy::Local,
        None => TokenPolicy::Passthrough,
    }
}

fn run_local_async(async_block: usize) -> i32 {
    // SAFETY: `threading` yields a valid `IXThreadingImpl` and `SLOT_RUN` is verified
    // inside `xgameruntime.dll` with the `XAsyncRun` signature.
    unsafe {
        threading(|t| {
            let Some(run_addr) = method(t, SLOT_RUN) else {
                return E_FAIL;
            };
            let run: unsafe extern "system" fn(usize, usize, AsyncWork) -> i32 =
                std::mem::transmute(run_addr);
            run(t, async_block, done)
        })
    }
    .unwrap_or(E_FAIL)
}

fn take_token_sig(host: &str, utf16: bool, async_block: usize) -> Option<i32> {
    if async_block == 0 || !crate::xboxlive::wanted() || !super::is_host(host) {
        return None;
    }
    super::state().ui.mark_token_sig(async_block, utf16);
    let hr = run_local_async(async_block);
    if hr < 0 {
        super::state().ui.take_token_sig(async_block);
        return None;
    }
    crate::log::throttled_key(("xuser-tok", host, utf16), 2, |n| {
        log!(
            "xgameui: XUserGetTokenAndSignature answered locally for {host} (utf16={utf16}) n={n}"
        );
    });
    Some(hr)
}

fn token_sig_buffer_bytes(utf16: bool) -> usize {
    if utf16 {
        let tok_units = LOCAL_XBL_TOKEN.encode_utf16().count() + 1;
        size_of::<TokenSigData>() + (tok_units + 1) * 2
    } else {
        size_of::<TokenSigData>() + (LOCAL_XBL_TOKEN.len() + 1) + 1
    }
}

fn token_sig_size(async_block: usize, buffer_size: *mut usize) -> Option<i32> {
    let utf16 = super::state().ui.token_sig_utf16(async_block)?;
    if buffer_size.is_null() {
        return Some(E_INVALIDARG);
    }
    // SAFETY: Caller provided a non-null `size_t*` out-pointer.
    unsafe { *buffer_size = token_sig_buffer_bytes(utf16) };
    Some(0)
}

fn token_sig_result(
    async_block: usize,
    buffer_size: usize,
    buffer: *mut u8,
    ptr_to_buffer: *mut *mut TokenSigData,
    buffer_used: *mut usize,
) -> Option<i32> {
    let utf16 = super::state().ui.token_sig_utf16(async_block)?;
    let need = token_sig_buffer_bytes(utf16);
    if buffer.is_null() || ptr_to_buffer.is_null() {
        return Some(E_INVALIDARG);
    }
    if buffer_size < need {
        return Some(HRESULT_INSUFFICIENT_BUFFER);
    }
    // SAFETY: `buffer` has at least `need` writable bytes; string pointers point
    // immediately after the `TokenSigData` header inside the caller's buffer.
    unsafe {
        let data_ptr = buffer.cast::<TokenSigData>();
        let tok_ptr = buffer.add(size_of::<TokenSigData>());
        if utf16 {
            let units: Vec<u16> = LOCAL_XBL_TOKEN.encode_utf16().chain(Some(0)).collect();
            let tok_bytes = units.len() * 2;
            std::ptr::copy_nonoverlapping(units.as_ptr().cast::<u8>(), tok_ptr, tok_bytes);
            let sig_ptr = tok_ptr.add(tok_bytes);
            std::ptr::write_bytes(sig_ptr, 0, 2);
            std::ptr::write_unaligned(
                data_ptr,
                TokenSigData {
                    token_len: units.len(),
                    signature_len: 1,
                    token: tok_ptr,
                    signature: sig_ptr,
                },
            );
        } else {
            let tok_len = LOCAL_XBL_TOKEN.len() + 1;
            std::ptr::copy_nonoverlapping(LOCAL_XBL_TOKEN.as_ptr(), tok_ptr, LOCAL_XBL_TOKEN.len());
            *tok_ptr.add(LOCAL_XBL_TOKEN.len()) = 0;
            let sig_ptr = tok_ptr.add(tok_len);
            *sig_ptr = 0;
            std::ptr::write_unaligned(
                data_ptr,
                TokenSigData {
                    token_len: tok_len,
                    signature_len: 1,
                    token: tok_ptr,
                    signature: sig_ptr,
                },
            );
        }
        *ptr_to_buffer = data_ptr;
        if !buffer_used.is_null() {
            *buffer_used = need;
        }
    }
    super::state().ui.take_token_sig(async_block);
    Some(0)
}

fn dispatch_user_token(
    utf16_hint: bool,
    url: usize,
    async_block: usize,
    call_orig: impl FnOnce() -> i32,
) -> i32 {
    let (u, utf16, policy) = {
        let _err = LastErrorGuard::new();
        let (u, utf16) = read_url_with_kind(url, utf16_hint);
        let policy = token_policy(url_host(&u));
        if policy == TokenPolicy::Local
            && let Some(hr) = take_token_sig(url_host(&u), utf16, async_block)
        {
            return hr;
        }
        (u, utf16, policy)
    };
    if async_block != 0 {
        super::state().ui.take_token_sig(async_block);
    }
    let hr = call_orig();
    if hr < 0 && policy == TokenPolicy::Fallback {
        let _err = LastErrorGuard::new();
        if let Some(fallback_hr) = take_token_sig(url_host(&u), utf16, async_block) {
            return fallback_hr;
        }
    }
    hr
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn user_token_a(
        this: usize, user: usize, options: u32, method_ptr: usize, url: usize,
        header_count: usize, headers: usize, body_size: usize, body_buffer: usize,
        async_block: usize,
    ) -> i32 {
        dispatch_user_token(false, url, async_block, || {
            // SAFETY: Forwarding caller's arguments verbatim to the original method.
            USER_TOKEN_A.call_or(E_FAIL, |orig| unsafe {
                orig.call(
                    this, user, options, method_ptr, url, header_count, headers, body_size,
                    body_buffer, async_block,
                )
            })
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn user_token_a_size(
        this: usize, async_block: usize, buffer_size: *mut usize,
    ) -> i32 {
        token_sig_size(async_block, buffer_size).unwrap_or_else(|| {
            // SAFETY: Forwarding caller's arguments verbatim to the original method.
            USER_TOKEN_A_SIZE.call_or(E_FAIL, |orig| unsafe {
                orig.call(this, async_block, buffer_size)
            })
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn user_token_a_result(
        this: usize, async_block: usize, buffer_size: usize, buffer: *mut u8,
        ptr_to_buffer: *mut *mut TokenSigData, buffer_used: *mut usize,
    ) -> i32 {
        token_sig_result(async_block, buffer_size, buffer, ptr_to_buffer, buffer_used)
            .unwrap_or_else(|| {
                // SAFETY: Forwarding caller's arguments verbatim to the original method.
                USER_TOKEN_A_RESULT.call_or(E_FAIL, |orig| unsafe {
                    orig.call(this, async_block, buffer_size, buffer, ptr_to_buffer, buffer_used)
                })
            })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn user_token_w(
        this: usize, user: usize, options: u32, method_ptr: usize, url: usize,
        header_count: usize, headers: usize, body_size: usize, body_buffer: usize,
        async_block: usize,
    ) -> i32 {
        dispatch_user_token(true, url, async_block, || {
            // SAFETY: Forwarding caller's arguments verbatim to the original method.
            USER_TOKEN_W.call_or(E_FAIL, |orig| unsafe {
                orig.call(
                    this, user, options, method_ptr, url, header_count, headers, body_size,
                    body_buffer, async_block,
                )
            })
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn user_token_w_size(
        this: usize, async_block: usize, buffer_size: *mut usize,
    ) -> i32 {
        token_sig_size(async_block, buffer_size).unwrap_or_else(|| {
            // SAFETY: Forwarding caller's arguments verbatim to the original method.
            USER_TOKEN_W_SIZE.call_or(E_FAIL, |orig| unsafe {
                orig.call(this, async_block, buffer_size)
            })
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn user_token_w_result(
        this: usize, async_block: usize, buffer_size: usize, buffer: *mut u8,
        ptr_to_buffer: *mut *mut TokenSigData, buffer_used: *mut usize,
    ) -> i32 {
        token_sig_result(async_block, buffer_size, buffer, ptr_to_buffer, buffer_used)
            .unwrap_or_else(|| {
                // SAFETY: Forwarding caller's arguments verbatim to the original method.
                USER_TOKEN_W_RESULT.call_or(E_FAIL, |orig| unsafe {
                    orig.call(this, async_block, buffer_size, buffer, ptr_to_buffer, buffer_used)
                })
            })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn get_connectivity_hint(
        this: usize, hint: *mut ConnectivityHint,
    ) -> i32 {
        // SAFETY: Forwarding caller's arguments verbatim to the original method.
        let mut hr = GET_HINT.call_or(E_FAIL, |orig| unsafe { orig.call(this, hint) });
        let _err = LastErrorGuard::new();
        if !hint.is_null() && crate::xboxlive::wanted() {
            // SAFETY: `hint` was checked non-null and points to caller-owned `ConnectivityHint`.
            let h = unsafe { &mut *hint };
            if hr < 0 {
                *h = ConnectivityHint::default();
            }
            let (orig_level, orig_init) = (h.connectivity_level, h.network_initialized);
            if hr < 0
                || h.network_initialized == 0
                || h.connectivity_level < CONNECTIVITY_INTERNET_ACCESS
            {
                h.connectivity_level = CONNECTIVITY_INTERNET_ACCESS;
                if h.connectivity_cost == 0 {
                    h.connectivity_cost = CONNECTIVITY_COST_UNRESTRICTED;
                }
                if h.iana_interface_type <= 1 {
                    h.iana_interface_type = IANA_ETHERNET_CSMACD;
                }
                h.network_initialized = 1;
                hr = 0;
                crate::log::throttled_key(("xnet-hint-up", orig_level, orig_init), 2, |n| {
                    log!(
                        "xgameui: XNetworkingGetConnectivityHint upgraded (was level={orig_level} init={orig_init}) -> InternetAccess n={n}"
                    );
                });
            }
        }
        hr
    }
}

/// Extracts the hostname from a URL (`https://host/...`, `wss://host/...`).
fn url_host(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host_port = authority.rsplit('@').next().unwrap_or_default();
    host_port.split(':').next().unwrap_or_default()
}

/// Reads a URL pointer that may be either UTF-8 or UTF-16LE (some runtimes share a
/// single vtable entry between the UTF-8 and UTF-16 methods), returning `(url, is_utf16)`.
fn read_url_with_kind(url: usize, utf16_hint: bool) -> (String, bool) {
    if url == 0 {
        return (String::new(), utf16_hint);
    }
    if utf16_hint {
        return (crate::sys::read::wstr(url).unwrap_or_default(), true);
    }
    // Check if the first two code units look like ASCII UTF-16LE (avoids misclassifying 1-char UTF-8).
    let mut head = [0u8; 4];
    if crate::sys::read::readable(url, 4) {
        // SAFETY: `readable` verified 4 bytes are readable at `url`.
        unsafe { std::ptr::copy_nonoverlapping(url as *const u8, head.as_mut_ptr(), 4) };
        if head[0] != 0 && head[1] == 0 && head[2] != 0 && head[3] == 0 {
            return (crate::sys::read::wstr(url).unwrap_or_default(), true);
        }
    }
    (crate::sys::read::utf8(url, 512).unwrap_or_default(), false)
}

/// Completes `XNetworkingQuerySecurityInformationForUrl*Async` via `XAsyncRun` for
/// PeerParty's own Xbox Live stand-in hosts so `XCurl`/`libHttpClient` proceed to
/// PeerParty's local HTTPS server.
fn take_sec_info(url: &str, async_block: usize) -> Option<i32> {
    if async_block == 0 {
        return None;
    }
    let host = url_host(url);
    if !crate::xboxlive::wanted() || !super::is_host(host) {
        super::state().ui.take_sec_info(async_block);
        return None;
    }
    super::state().ui.mark_sec_info(async_block);
    let hr = run_local_async(async_block);
    if hr < 0 {
        super::state().ui.take_sec_info(async_block);
        return None;
    }
    crate::log::throttled_key(("xnet-sec-info", host), 2, |n| {
        log!(
            "xgameui: XNetworkingQuerySecurityInformationForUrl answered for {host} (PeerParty host) n={n}"
        );
    });
    Some(hr)
}

fn sec_info_size(async_block: usize, byte_count: *mut usize) -> Option<i32> {
    if !super::state().ui.is_sec_info(async_block) {
        return None;
    }
    if byte_count.is_null() {
        return Some(E_INVALIDARG);
    }
    // SAFETY: Caller provided a non-null `size_t*` out-pointer.
    unsafe { *byte_count = size_of::<SecurityInformation>() };
    Some(0)
}

fn sec_info_result(
    async_block: usize,
    buf_size: usize,
    buf_used: *mut usize,
    buf: *mut u8,
    out_info: *mut *mut SecurityInformation,
) -> Option<i32> {
    if !super::state().ui.is_sec_info(async_block) {
        return None;
    }
    let need = size_of::<SecurityInformation>();
    if buf.is_null() || out_info.is_null() {
        return Some(E_INVALIDARG);
    }
    if buf_size < need {
        return Some(HRESULT_INSUFFICIENT_BUFFER);
    }
    let info = SecurityInformation {
        enabled_http_security_protocol_flags: TLS_12_13_FLAGS,
        thumbprint_count: 0,
        thumbprints: std::ptr::null_mut(),
    };
    // SAFETY: Caller provided a buffer of at least `size_of::<SecurityInformation>()` bytes.
    unsafe {
        std::ptr::write_unaligned(buf.cast::<SecurityInformation>(), info);
        if !buf_used.is_null() {
            *buf_used = need;
        }
        *out_info = buf.cast::<SecurityInformation>();
    }
    super::state().ui.take_sec_info(async_block);
    Some(0)
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn query_sec_a(this: usize, url: usize, async_block: usize) -> i32 {
        let taken = {
            let _err = LastErrorGuard::new();
            let (u, _) = read_url_with_kind(url, false);
            take_sec_info(&u, async_block)
        };
        taken.unwrap_or_else(|| {
            // SAFETY: Forwarding caller's arguments verbatim to the original method.
            QUERY_SEC_A.call_or(E_FAIL, |orig| unsafe { orig.call(this, url, async_block) })
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn query_sec_a_size(
        this: usize, async_block: usize, byte_count: *mut usize,
    ) -> i32 {
        sec_info_size(async_block, byte_count).unwrap_or_else(|| {
            // SAFETY: Forwarding caller's arguments verbatim to the original method.
            QUERY_SEC_A_SIZE.call_or(E_FAIL, |orig| unsafe {
                orig.call(this, async_block, byte_count)
            })
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn query_sec_a_result(
        this: usize, async_block: usize, buf_size: usize, buf_used: *mut usize, buf: *mut u8,
        out_info: *mut *mut SecurityInformation,
    ) -> i32 {
        sec_info_result(async_block, buf_size, buf_used, buf, out_info).unwrap_or_else(|| {
            // SAFETY: Forwarding caller's arguments verbatim to the original method.
            QUERY_SEC_A_RESULT.call_or(E_FAIL, |orig| unsafe {
                orig.call(this, async_block, buf_size, buf_used, buf, out_info)
            })
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn query_sec_w(this: usize, url: usize, async_block: usize) -> i32 {
        let taken = {
            let _err = LastErrorGuard::new();
            let (u, _) = read_url_with_kind(url, true);
            take_sec_info(&u, async_block)
        };
        taken.unwrap_or_else(|| {
            // SAFETY: Forwarding caller's arguments verbatim to the original method.
            QUERY_SEC_W.call_or(E_FAIL, |orig| unsafe { orig.call(this, url, async_block) })
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn query_sec_w_size(
        this: usize, async_block: usize, byte_count: *mut usize,
    ) -> i32 {
        sec_info_size(async_block, byte_count).unwrap_or_else(|| {
            // SAFETY: Forwarding caller's arguments verbatim to the original method.
            QUERY_SEC_W_SIZE.call_or(E_FAIL, |orig| unsafe {
                orig.call(this, async_block, byte_count)
            })
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn query_sec_w_result(
        this: usize, async_block: usize, buf_size: usize, buf_used: *mut usize, buf: *mut u8,
        out_info: *mut *mut SecurityInformation,
    ) -> i32 {
        sec_info_result(async_block, buf_size, buf_used, buf, out_info).unwrap_or_else(|| {
            // SAFETY: Forwarding caller's arguments verbatim to the original method.
            QUERY_SEC_W_RESULT.call_or(E_FAIL, |orig| unsafe {
                orig.call(this, async_block, buf_size, buf_used, buf, out_info)
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_host_extracts_hostname() {
        assert_eq!(
            url_host("https://userpresence.xboxlive.com/users/xuid(1)/devices"),
            "userpresence.xboxlive.com"
        );
        assert_eq!(
            url_host("wss://rta.xboxlive.com:443/connect?v=1"),
            "rta.xboxlive.com"
        );
        assert_eq!(
            url_host("https://user@Social.XboxLive.com:8443/people#frag"),
            "Social.XboxLive.com"
        );
        assert_eq!(
            url_host("sessiondirectory.xboxlive.com"),
            "sessiondirectory.xboxlive.com"
        );
        assert_eq!(url_host(""), "");
    }

    #[test]
    fn token_policy_routes_local_fallback_and_passthrough() {
        assert_eq!(token_policy("social.xboxlive.com"), TokenPolicy::Local);
        assert_eq!(token_policy("profile.xboxlive.com"), TokenPolicy::Local);
        assert_eq!(
            token_policy("userpresence.xboxlive.com"),
            TokenPolicy::Local
        );
        assert_eq!(
            token_policy("sessiondirectory.xboxlive.com"),
            TokenPolicy::Local
        );
        assert_eq!(token_policy("rta.xboxlive.com"), TokenPolicy::Local);
        assert_eq!(
            token_policy("multiplayeractivity.xboxlive.com"),
            TokenPolicy::Local
        );
        assert_eq!(token_policy("privacy.xboxlive.com"), TokenPolicy::Fallback);
        assert_eq!(
            token_policy("achievements.xboxlive.com"),
            TokenPolicy::Passthrough
        );
        assert_eq!(token_policy("example.com"), TokenPolicy::Passthrough);
    }

    #[test]
    fn sec_info_size_and_result_populate_tls_flags() {
        let block = 0x1001;
        super::super::state().ui.mark_sec_info(block);

        assert_eq!(
            sec_info_size(block, std::ptr::null_mut()),
            Some(E_INVALIDARG)
        );
        let mut need = 0usize;
        assert_eq!(sec_info_size(block, &raw mut need), Some(0));
        assert_eq!(need, size_of::<SecurityInformation>());

        let mut small = vec![0u8; need - 1];
        let mut used = 0usize;
        let mut out_ptr: *mut SecurityInformation = std::ptr::null_mut();
        assert_eq!(
            sec_info_result(
                block,
                small.len(),
                &raw mut used,
                small.as_mut_ptr(),
                &raw mut out_ptr,
            ),
            Some(HRESULT_INSUFFICIENT_BUFFER)
        );
        assert!(super::super::state().ui.is_sec_info(block));
        assert_eq!(
            sec_info_result(
                block,
                need,
                &raw mut used,
                std::ptr::null_mut(),
                &raw mut out_ptr,
            ),
            Some(E_INVALIDARG)
        );

        let mut buf = vec![0u8; need];
        assert_eq!(
            sec_info_result(
                block,
                buf.len(),
                &raw mut used,
                buf.as_mut_ptr(),
                &raw mut out_ptr,
            ),
            Some(0)
        );
        assert_eq!(used, need);
        assert_eq!(out_ptr, buf.as_mut_ptr().cast::<SecurityInformation>());
        // SAFETY: `sec_info_result` wrote a valid `SecurityInformation` into `buf`.
        let info = unsafe { std::ptr::read_unaligned(out_ptr) };
        assert_eq!(info.enabled_http_security_protocol_flags, TLS_12_13_FLAGS);
        assert_eq!(info.thumbprint_count, 0);
        assert!(info.thumbprints.is_null());
        assert!(!super::super::state().ui.is_sec_info(block));
        assert_eq!(sec_info_size(block, &raw mut need), None);
    }

    #[test]
    fn token_sig_size_and_result_utf8() {
        let block = 0x2001;
        super::super::state().ui.mark_token_sig(block, false);

        assert_eq!(
            token_sig_size(block, std::ptr::null_mut()),
            Some(E_INVALIDARG)
        );
        let mut need = 0usize;
        assert_eq!(token_sig_size(block, &raw mut need), Some(0));
        assert_eq!(need, size_of::<TokenSigData>() + LOCAL_XBL_TOKEN.len() + 2);

        let mut small = vec![0u8; need - 1];
        let mut used = 0usize;
        let mut out_ptr: *mut TokenSigData = std::ptr::null_mut();
        assert_eq!(
            token_sig_result(
                block,
                small.len(),
                small.as_mut_ptr(),
                &raw mut out_ptr,
                &raw mut used,
            ),
            Some(HRESULT_INSUFFICIENT_BUFFER)
        );
        assert_eq!(super::super::state().ui.token_sig_utf16(block), Some(false));

        let mut buf = vec![0u8; need];
        assert_eq!(
            token_sig_result(
                block,
                buf.len(),
                buf.as_mut_ptr(),
                &raw mut out_ptr,
                &raw mut used,
            ),
            Some(0)
        );
        assert_eq!(used, need);
        assert_eq!(out_ptr, buf.as_mut_ptr().cast::<TokenSigData>());
        // SAFETY: `token_sig_result` populated `TokenSigData` and UTF-8 strings inside `buf`.
        let data = unsafe { std::ptr::read_unaligned(out_ptr) };
        assert_eq!(data.token_len, LOCAL_XBL_TOKEN.len() + 1);
        assert_eq!(data.signature_len, 1);
        // SAFETY: `data.token` points to `data.token_len` bytes inside `buf`.
        let tok_bytes = unsafe { std::slice::from_raw_parts(data.token, data.token_len) };
        assert_eq!(
            &tok_bytes[..LOCAL_XBL_TOKEN.len()],
            LOCAL_XBL_TOKEN.as_bytes()
        );
        assert_eq!(tok_bytes[LOCAL_XBL_TOKEN.len()], 0);
        // SAFETY: `data.signature` points to `data.signature_len` bytes inside `buf`.
        let sig_bytes = unsafe { std::slice::from_raw_parts(data.signature, data.signature_len) };
        assert_eq!(sig_bytes, &[0]);
        assert_eq!(super::super::state().ui.token_sig_utf16(block), None);
    }

    #[test]
    fn token_sig_size_and_result_utf16() {
        let block = 0x2002;
        super::super::state().ui.mark_token_sig(block, true);

        let expected_units: Vec<u16> = LOCAL_XBL_TOKEN.encode_utf16().chain(Some(0)).collect();
        let mut need = 0usize;
        assert_eq!(token_sig_size(block, &raw mut need), Some(0));
        assert_eq!(
            need,
            size_of::<TokenSigData>() + (expected_units.len() + 1) * 2
        );

        let mut buf = vec![0u8; need];
        let mut used = 0usize;
        let mut out_ptr: *mut TokenSigData = std::ptr::null_mut();
        assert_eq!(
            token_sig_result(
                block,
                buf.len(),
                buf.as_mut_ptr(),
                &raw mut out_ptr,
                &raw mut used,
            ),
            Some(0)
        );
        assert_eq!(used, need);
        // SAFETY: `token_sig_result` populated `TokenSigData` and UTF-16LE strings inside `buf`.
        let data = unsafe { std::ptr::read_unaligned(out_ptr) };
        assert_eq!(data.token_len, expected_units.len());
        assert_eq!(data.signature_len, 1);
        // SAFETY: `data.token` points to `data.token_len * 2` bytes inside `buf`.
        let tok_raw = unsafe { std::slice::from_raw_parts(data.token, data.token_len * 2) };
        let tok_units: Vec<u16> = tok_raw
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        assert_eq!(tok_units, expected_units);
        // SAFETY: `data.signature` points to `2` NUL bytes inside `buf`.
        let sig_raw = unsafe { std::slice::from_raw_parts(data.signature, 2) };
        assert_eq!(sig_raw, &[0, 0]);
        assert_eq!(super::super::state().ui.token_sig_utf16(block), None);
    }

    #[test]
    fn read_url_handles_utf8_and_utf16_edge_cases() {
        let u = |b: &[u8]| read_url_with_kind(b.as_ptr() as usize, false);
        assert_eq!(u(b"a\0\0\0"), ("a".into(), false));
        assert_eq!(u(b"\0\0\0\0"), (String::new(), false));
        let utf8 = "https://social.xboxlive.com/q?x=caf\u{e9}\0";
        assert_eq!(u(utf8.as_bytes()), (utf8[..utf8.len() - 1].into(), false));
        let w: Vec<u16> = "https://social.xboxlive.com/\0".encode_utf16().collect();
        let got = read_url_with_kind(w.as_ptr() as usize, false);
        assert_eq!(got, ("https://social.xboxlive.com/".into(), true));
    }
}
