//! GDK offline network-gate hooks (`IXNetworkingImpl`).
//!
//! - `XNetworkingGetConnectivityHint` upgrades local-only or uninitialized connectivity
//!   hints to `InternetAccess` so offline GDK titles do not gate multiplayer UI before
//!   reaching PeerParty's local stand-in.
//! - `XNetworkingQuerySecurityInformationForUrl[Utf16]Async` answers locally for
//!   PeerParty's Xbox Live stand-in hosts so GDK titles can reach PeerParty's loopback
//!   HTTPS server without live NSAL data.

use crate::log;
use crate::sys::detour::DetourSlot;
use crate::sys::win::LastErrorGuard;

use super::gdk_common::{AsyncWork, E_FAIL, SLOT_RUN, arm, done, method, threading};

/// `XNetworkingGetConnectivityHint(this, connectivityHint)`.
type GetConnectivityHint = unsafe extern "system" fn(usize, *mut ConnectivityHint) -> i32;
/// `XNetworkingConnectivityHintChangedCallback(context, connectivityHint)`.
type ConnectivityHintCallback = unsafe extern "system" fn(usize, *const ConnectivityHint);
/// `XNetworkingRegisterConnectivityHintChanged(this, queue, context, callback, token)`.
type RegConnectivityHintChanged = unsafe extern "system" fn(
    usize,
    usize,
    usize,
    Option<ConnectivityHintCallback>,
    *mut u64,
) -> i32;
/// `XNetworkingUnregisterConnectivityHintChanged(this, token, wait)`.
type UnregConnectivityHintChanged = unsafe extern "system" fn(usize, u64, u8) -> u8;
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
// XNetworkingVerifyServerCertificate (14), XNetworkingGetConnectivityHint (15),
// XNetworkingRegisterConnectivityHintChanged (16), XNetworkingUnregisterConnectivityHintChanged (17).
const SLOT_QUERY_SEC_A: usize = 8;
const SLOT_QUERY_SEC_A_SIZE: usize = 9;
const SLOT_QUERY_SEC_A_RESULT: usize = 10;
const SLOT_QUERY_SEC_W: usize = 11;
const SLOT_QUERY_SEC_W_SIZE: usize = 12;
const SLOT_QUERY_SEC_W_RESULT: usize = 13;
const SLOT_GET_CONNECTIVITY_HINT: usize = 15;
const SLOT_REG_CONNECTIVITY_HINT: usize = 16;
const SLOT_UNREG_CONNECTIVITY_HINT: usize = 17;

pub(super) const E_INVALIDARG: i32 = 0x8007_0057_u32 as i32;
pub(super) const HRESULT_INSUFFICIENT_BUFFER: i32 = 0x8007_007A_u32 as i32;
/// `WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2`.
const TLS_12_13_FLAGS: u32 = 0x0000_0800;
const CONNECTIVITY_INTERNET_ACCESS: u32 = 3;
const CONNECTIVITY_COST_UNRESTRICTED: u32 = 1;
const IANA_ETHERNET_CSMACD: u32 = 6;

static GET_HINT: DetourSlot<GetConnectivityHint> = DetourSlot::new();
static REG_HINT: DetourSlot<RegConnectivityHintChanged> = DetourSlot::new();
static UNREG_HINT: DetourSlot<UnregConnectivityHintChanged> = DetourSlot::new();
static QUERY_SEC_A: DetourSlot<QuerySecInfo> = DetourSlot::new();
static QUERY_SEC_A_SIZE: DetourSlot<QuerySecInfoSize> = DetourSlot::new();
static QUERY_SEC_A_RESULT: DetourSlot<QuerySecInfoResult> = DetourSlot::new();
static QUERY_SEC_W: DetourSlot<QuerySecInfo> = DetourSlot::new();
static QUERY_SEC_W_SIZE: DetourSlot<QuerySecInfoSize> = DetourSlot::new();
static QUERY_SEC_W_RESULT: DetourSlot<QuerySecInfoResult> = DetourSlot::new();

pub(super) fn networking_armed() -> bool {
    GET_HINT.is_armed()
}

/// Arms `slot` against `addr` (verified inside `xgameruntime.dll` by `method`) when present
/// and distinct from `skip_if_eq`.
///
/// # Safety
///
/// `addr` must be a valid function pointer with ABI matching `T`.
pub(super) unsafe fn arm_opt<T>(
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
        let target: T = unsafe { T::from_ptr(a as *const ()) };
        let _ = arm(slot, target, detour, label);
    }
}

/// Arms the ANSI and UTF-16 `(Async, ResultSize, Result)` vtable method triads on `obj`,
/// skipping any UTF-16 slot that aliases its ANSI counterpart.
///
/// # Safety
///
/// `obj` must be a valid COM-style object whose vtable contains all six slots with ABIs
/// matching `A`, `S`, and `R`.
#[expect(
    clippy::too_many_arguments,
    reason = "pairs ANSI/UTF-16 async triplets (slots, detour slots, detours, labels) without an extra wrapper struct"
)]
pub(super) unsafe fn arm_async_aw<A, S, R>(
    obj: usize,
    slots_a: (usize, usize, usize),
    slots_w: (usize, usize, usize),
    detour_slots_a: (&DetourSlot<A>, &DetourSlot<S>, &DetourSlot<R>),
    detour_slots_w: (&DetourSlot<A>, &DetourSlot<S>, &DetourSlot<R>),
    detours_a: (A, S, R),
    detours_w: (A, S, R),
    labels: (&str, &str, &str, &str, &str, &str),
) where
    A: retour::Function + Copy + Send + Sync + 'static,
    S: retour::Function + Copy + Send + Sync + 'static,
    R: retour::Function + Copy + Send + Sync + 'static,
{
    // SAFETY: Caller guarantees `obj` implements the interface containing all six slots.
    let (f_a, f_a_sz, f_a_res, f_w, f_w_sz, f_w_res) = unsafe {
        (
            method(obj, slots_a.0),
            method(obj, slots_a.1),
            method(obj, slots_a.2),
            method(obj, slots_w.0),
            method(obj, slots_w.1),
            method(obj, slots_w.2),
        )
    };
    if f_a.is_some() && f_a_sz.is_some() && f_a_res.is_some() {
        // SAFETY: `method` verified every address lies inside `xgameruntime.dll`.
        unsafe {
            arm_opt(detour_slots_a.0, f_a, None, detours_a.0, labels.0);
            arm_opt(detour_slots_a.1, f_a_sz, None, detours_a.1, labels.1);
            arm_opt(detour_slots_a.2, f_a_res, None, detours_a.2, labels.2);
        }
    }
    // SAFETY: `method` verified every address lies inside `xgameruntime.dll`.
    unsafe {
        arm_opt(detour_slots_w.0, f_w, f_a, detours_w.0, labels.3);
        arm_opt(detour_slots_w.1, f_w_sz, f_a_sz, detours_w.1, labels.4);
        arm_opt(detour_slots_w.2, f_w_res, f_a_res, detours_w.2, labels.5);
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
        let (f, f_reg, f_unreg) = unsafe {
            (
                method(obj, SLOT_GET_CONNECTIVITY_HINT),
                method(obj, SLOT_REG_CONNECTIVITY_HINT),
                method(obj, SLOT_UNREG_CONNECTIVITY_HINT),
            )
        };
        // SAFETY: `method` verified each address lies inside `xgameruntime.dll`.
        unsafe {
            arm_opt(
                &GET_HINT,
                f,
                None,
                get_connectivity_hint,
                "XNetworkingGetConnectivityHint",
            );
            arm_opt(
                &REG_HINT,
                f_reg,
                None,
                reg_connectivity_hint_changed,
                "XNetworkingRegisterConnectivityHintChanged",
            );
            arm_opt(
                &UNREG_HINT,
                f_unreg,
                None,
                unreg_connectivity_hint_changed,
                "XNetworkingUnregisterConnectivityHintChanged",
            );
        }
    }
    if !QUERY_SEC_A.is_armed() {
        // SAFETY: Caller guarantees `obj` implements `IXNetworkingImpl`.
        unsafe {
            arm_async_aw(
                obj,
                (
                    SLOT_QUERY_SEC_A,
                    SLOT_QUERY_SEC_A_SIZE,
                    SLOT_QUERY_SEC_A_RESULT,
                ),
                (
                    SLOT_QUERY_SEC_W,
                    SLOT_QUERY_SEC_W_SIZE,
                    SLOT_QUERY_SEC_W_RESULT,
                ),
                (&QUERY_SEC_A, &QUERY_SEC_A_SIZE, &QUERY_SEC_A_RESULT),
                (&QUERY_SEC_W, &QUERY_SEC_W_SIZE, &QUERY_SEC_W_RESULT),
                (query_sec_a, query_sec_a_size, query_sec_a_result),
                (query_sec_w, query_sec_w_size, query_sec_w_result),
                (
                    "QuerySecInfoA",
                    "QuerySecInfoASize",
                    "QuerySecInfoAResult",
                    "QuerySecInfoW",
                    "QuerySecInfoWSize",
                    "QuerySecInfoWResult",
                ),
            );
        }
    }
}

pub(super) fn run_local_async(async_block: usize) -> i32 {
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

struct HintReg {
    user_cb: ConnectivityHintCallback,
    user_ctx: usize,
    /// Cleared on unregister with `wait == 0`. Unregistered wrappers with `wait == 0` are
    /// intentionally kept alive for process lifetime (never freed) so a preempted OS callback
    /// thread can never hit a UAF before observing `active == false`.
    active: std::sync::atomic::AtomicBool,
}

fn retire_hint_reg(ptr: usize) {
    // SAFETY: `ptr` is a live `HintReg` allocation that stays leaked for process lifetime on
    // `wait == 0` unregister, matching reused-token (`None`) entries in `UiState::hint_regs`.
    unsafe { &*(ptr as *const HintReg) }
        .active
        .store(false, std::sync::atomic::Ordering::Release);
}

fn upgrade_connectivity_hint(h: &mut ConnectivityHint, force: bool) -> bool {
    if force || h.network_initialized == 0 || h.connectivity_level < CONNECTIVITY_INTERNET_ACCESS {
        h.connectivity_level = CONNECTIVITY_INTERNET_ACCESS;
        if h.connectivity_cost == 0 {
            h.connectivity_cost = CONNECTIVITY_COST_UNRESTRICTED;
        }
        if h.iana_interface_type <= 1 {
            h.iana_interface_type = IANA_ETHERNET_CSMACD;
        }
        h.network_initialized = 1;
        true
    } else {
        false
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn hint_changed_trampoline(
        ctx: usize, hint: *const ConnectivityHint,
    ) {
        if ctx == 0 {
            return;
        }
        // SAFETY: `ctx` is a valid `HintReg` allocated by `reg_connectivity_hint_changed`.
        // `wait == 0` unregisters leak it with `active = false` to prevent UAF on preempted
        // threads; `wait != 0` guarantees no callbacks run after unregister returns.
        let reg = unsafe { &*(ctx as *const HintReg) };
        if !reg.active.load(std::sync::atomic::Ordering::Acquire) {
            return;
        }
        let mut copy = if hint.is_null() {
            ConnectivityHint::default()
        } else {
            // SAFETY: `hint` was checked non-null and points to `ConnectivityHint`.
            unsafe { *hint }
        };
        if crate::xboxlive::wanted() {
            let _err = LastErrorGuard::new();
            let (orig_level, orig_init) = (copy.connectivity_level, copy.network_initialized);
            if upgrade_connectivity_hint(&mut copy, hint.is_null()) {
                crate::log::throttled_key(("xnet-hint-cb-up", orig_level, orig_init), 2, |n| {
                    log!(
                        "xgameui: XNetworkingConnectivityHintChanged callback upgraded (was level={orig_level} init={orig_init}) -> InternetAccess n={n}"
                    );
                });
            }
        }
        // SAFETY: Forwarding to the game's original callback with its original context and upgraded hint.
        unsafe { (reg.user_cb)(reg.user_ctx, &raw const copy) };
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn reg_connectivity_hint_changed(
        this: usize,
        queue: usize,
        context: usize,
        callback: Option<ConnectivityHintCallback>,
        token: *mut u64,
    ) -> i32 {
        let Some(user_cb) = callback else {
            // SAFETY: Forwarding null-callback error path verbatim to the original method.
            return REG_HINT.call_or(E_FAIL, |orig| unsafe {
                orig.call(this, queue, context, callback, token)
            });
        };
        if token.is_null() {
            // SAFETY: Forwarding null-token error path verbatim without allocating `HintReg`.
            return REG_HINT.call_or(E_FAIL, |orig| unsafe {
                orig.call(this, queue, context, Some(user_cb), token)
            });
        }
        if !crate::xboxlive::wanted() {
            // SAFETY: Forwarding caller's arguments verbatim when Xbox Live stand-in is inactive.
            return REG_HINT.call_or(E_FAIL, |orig| unsafe {
                orig.call(this, queue, context, Some(user_cb), token)
            });
        }
        let reg_ptr = Box::into_raw(Box::new(HintReg {
            user_cb,
            user_ctx: context,
            active: std::sync::atomic::AtomicBool::new(true),
        }));
        // SAFETY: Passing our static trampoline and boxed `HintReg` pointer to the original method.
        let hr = REG_HINT.call_or(E_FAIL, |orig| unsafe {
            orig.call(
                this,
                queue,
                reg_ptr as usize,
                Some(hint_changed_trampoline),
                token,
            )
        });
        let _err = LastErrorGuard::new();
        if hr >= 0 {
            // SAFETY: `token` was verified non-null above and initialized on a succeeding registration call.
            let tok = unsafe { *token };
            super::state().ui.insert_hint_reg(tok, reg_ptr as usize);
            log!("xgameui: XNetworkingRegisterConnectivityHintChanged wrapped (token={tok:#x})");
        } else {
            // SAFETY: Registration failed so ownership of `reg_ptr` is not retained by the runtime.
            unsafe { drop(Box::from_raw(reg_ptr)) };
        }
        hr
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn unreg_connectivity_hint_changed(
        this: usize,
        token: u64,
        wait: u8,
    ) -> u8 {
        // SAFETY: Forwarding caller's arguments verbatim to the original method.
        let ok = UNREG_HINT.call_or(0, |orig| unsafe { orig.call(this, token, wait) });
        if ok != 0
            && let Some(reg_ptr) = super::state().ui.take_hint_reg(token)
        {
            if wait != 0 {
                // SAFETY: `ok != 0 && wait != 0` and unique token ownership guarantee no in-flight callbacks remain.
                unsafe { drop(Box::from_raw(reg_ptr as *mut HintReg)) };
            } else {
                // Mark inactive and intentionally leak for process lifetime so a preempted
                // OS callback thread can never hit a UAF before checking `active`.
                retire_hint_reg(reg_ptr);
            }
        }
        ok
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
            if upgrade_connectivity_hint(h, hr < 0) {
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
pub(super) fn url_host(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host_port = authority.rsplit('@').next().unwrap_or_default();
    if host_port.starts_with('[') {
        return host_port
            .find(']')
            .map_or(host_port, |close| &host_port[..=close]);
    }
    host_port.split(':').next().unwrap_or_default()
}

/// Reads a URL pointer that may be either UTF-8 or UTF-16LE (some runtimes share a
/// single vtable entry between the UTF-8 and UTF-16 methods), returning `(url, is_utf16)`.
pub(super) fn read_url_with_kind(url: usize, utf16_hint: bool) -> (String, bool) {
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
    // SAFETY: `buf` and `out_info` were checked non-null, `buf_size >= need`, and `buf_used` is
    // checked non-null before writing. `write_unaligned` avoids UB if an FFI caller passes an
    // under-aligned out-pointer.
    unsafe {
        std::ptr::write_unaligned(buf.cast::<SecurityInformation>(), info);
        if !buf_used.is_null() {
            std::ptr::write_unaligned(buf_used, need);
        }
        std::ptr::write_unaligned(out_info, buf.cast::<SecurityInformation>());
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
    fn upgrade_connectivity_hint_promotes_local_and_leaves_internet_alone() {
        let mut h = ConnectivityHint {
            connectivity_level: 2,
            connectivity_cost: 0,
            iana_interface_type: 0,
            network_initialized: 1,
            ..ConnectivityHint::default()
        };
        assert!(upgrade_connectivity_hint(&mut h, false));
        assert_eq!(h.connectivity_level, CONNECTIVITY_INTERNET_ACCESS);
        assert_eq!(h.connectivity_cost, CONNECTIVITY_COST_UNRESTRICTED);
        assert_eq!(h.iana_interface_type, IANA_ETHERNET_CSMACD);
        assert_eq!(h.network_initialized, 1);
        assert!(!upgrade_connectivity_hint(&mut h, false));
    }

    #[test]
    fn hint_reg_deduplicates_reused_tokens() {
        let ui = super::super::ui::UiState::new();
        ui.insert_hint_reg(1, 0x1000);
        assert_eq!(ui.take_hint_reg(1), Some(0x1000));
        assert_eq!(ui.take_hint_reg(1), None);
        ui.insert_hint_reg(2, 0x2000);
        ui.insert_hint_reg(2, 0x3000);
        assert_eq!(ui.take_hint_reg(2), None);
    }

    #[test]
    fn retired_hint_reg_stays_readable_and_skips_callback() {
        static CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        unsafe extern "system" fn count_cb(_ctx: usize, _hint: *const ConnectivityHint) {
            CALLS.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        }

        let ui = super::super::ui::UiState::new();
        // Verify unregistering frees slots so > 1024 registrations never exhaust the cap.
        for tok in 0..1100u64 {
            ui.insert_hint_reg(tok, tok as usize + 1);
            assert_eq!(ui.take_hint_reg(tok), Some(tok as usize + 1));
        }

        let reg_ptr = Box::into_raw(Box::new(HintReg {
            user_cb: count_cb,
            user_ctx: 0,
            active: std::sync::atomic::AtomicBool::new(true),
        }));
        let addr = reg_ptr as usize;
        let before = CALLS.load(std::sync::atomic::Ordering::Acquire);
        let hint = ConnectivityHint::default();

        // Active wrapper forwards to the user callback.
        // SAFETY: `reg_ptr` is a live `HintReg` and `hint` is valid for the duration of the call.
        unsafe { hint_changed_trampoline(addr, &raw const hint) };
        assert_eq!(CALLS.load(std::sync::atomic::Ordering::Acquire), before + 1);

        // Retiring marks it inactive without freeing so a preempted thread can safely inspect `active`.
        retire_hint_reg(addr);
        // SAFETY: `reg_ptr` remains valid and readable after `retire_hint_reg`.
        let active = unsafe { &*reg_ptr }
            .active
            .load(std::sync::atomic::Ordering::Acquire);
        assert!(!active);
        // SAFETY: `reg_ptr` is still live; the trampoline observes `active == false` and returns early.
        unsafe { hint_changed_trampoline(addr, &raw const hint) };
        assert_eq!(CALLS.load(std::sync::atomic::Ordering::Acquire), before + 1);

        // SAFETY: Single-threaded test with no other references to `reg_ptr`.
        unsafe { drop(Box::from_raw(reg_ptr)) };
    }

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
        assert_eq!(url_host("https://[::1]:443/path"), "[::1]");
        assert_eq!(url_host("wss://[::1]/ws"), "[::1]");
        assert_eq!(
            url_host("https://user@[2001:db8::1]:8443/people?a=1#frag"),
            "[2001:db8::1]"
        );
        assert_eq!(url_host("[::1]:443"), "[::1]");
        assert_eq!(url_host("https://[::1"), "[::1");
        assert_eq!(url_host(""), "");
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
