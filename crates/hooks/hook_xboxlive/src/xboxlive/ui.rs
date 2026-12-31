//! The Xbox invite screens of Microsoft Store (GDK) games, answered by PeerParty's
//! overlay. A game's "Invite Friends" asks the Xbox runtime for its friends list;
//! with PeerParty's overlay running, the game gets the overlay's invite page instead
//! (inviting to the EOS lobby or whatever else invite.rs finds), and its request
//! completes at once as if the player closed Xbox's screen. Without a launcher to show
//! the overlay, Xbox's screen opens as usual.
//!
//! The GDK's functions reach `xgameruntime.dll` through its one real export,
//! `QueryApiImpl(clsid, iid, &object)`, then call a method of the object it hands back.
//! PeerParty hooks `QueryApiImpl`; the first time it hands out the XGameUi object, the
//! invite methods behind that object's vtable are hooked too. The async calls are
//! finished with the runtime's own `XAsyncRun` (IXThreadingImpl).
//!
//! The same hook hands PeerParty the XNetworking and XUser objects:
//! - `XNetworkingVerifyServerCertificate` (the GDK's certificate pin check, which XCurl
//!   and libHttpClient call for each HTTPS request) passes for PeerParty's own certificate
//!   only, so the Xbox Live hosts it answers (`xboxlive/`) are accepted; every other
//!   server's certificate is checked by the runtime as before.
//! - `gdk_net.rs` hooks `XNetworkingGetConnectivityHint`,
//!   `XNetworkingQuerySecurityInformationForUrl[Utf16]Async`, and
//!   `XUserGetTokenAndSignature[Utf16]Async` so offline GDK titles reach PeerParty's
//!   local Xbox Live stand-in hosts.
//!
//! Layouts: the interface ids and slot numbers of the XGameUI, XAsyncProvider,
//! XNetworking, and XUser objects are listed below; every hooked slot is checked to
//! point inside xgameruntime.dll before it is hooked.

use peerparty_core::sync::traced::Mutex;
use std::collections::{HashMap, VecDeque};
use std::sync::OnceLock;

use crate::sys::detour::DetourSlot;
use crate::sys::win::LastErrorGuard;

use crate::log;
use crate::sys::pe::Export;
use crate::sys::win::module_of;

type QueryApi = unsafe extern "system" fn(*const [u8; 16], *const [u8; 16], *mut usize) -> i32;
/// `XGameUiShowMultiplayerActivityGameInviteAsync(this, async, user)`.
type ActivityInvite = unsafe extern "system" fn(usize, usize, usize) -> i32;
/// `XGameUiShowSendGameInviteAsync(this, async, user, config, template, session, text, context)`.
type SendInvite =
    unsafe extern "system" fn(usize, usize, usize, usize, usize, usize, usize, usize) -> i32;
/// The matching `...Result(this, async)`.
type InviteResult = unsafe extern "system" fn(usize, usize) -> i32;
pub(super) type AsyncWork = unsafe extern "system" fn(usize) -> i32;
/// `XNetworkingVerifyServerCertificate(this, requestHandle, securityInformation)`.
type VerifyCert = unsafe extern "system" fn(usize, usize, usize) -> i32;

const fn guid(a: u32, b: u16, c: u16, d: [u8; 8]) -> [u8; 16] {
    let (a, b, c) = (a.to_le_bytes(), b.to_le_bytes(), c.to_le_bytes());
    [
        a[0], a[1], a[2], a[3], b[0], b[1], c[0], c[1], d[0], d[1], d[2], d[3], d[4], d[5], d[6],
        d[7],
    ]
}

const CLSID_UI: [u8; 16] = guid(
    0xdfcd4649,
    0x4ff8,
    0x4043,
    [0xba, 0x07, 0x35, 0xd6, 0x07, 0xdf, 0x98, 0xb0],
);
const IID_UI: [u8; 16] = guid(
    0x6eeaa73e,
    0x9669,
    0x43ad,
    [0xa2, 0xc7, 0xd0, 0xda, 0x4e, 0x1f, 0x50, 0xa1],
);
/// IXGameUiImpl2..4 each extend the one before, so any of them has the activity invite.
const IID_UI_2_TO_4: [[u8; 16]; 3] = [
    guid(
        0x36a03122,
        0x9ea3,
        0x4a3a,
        [0xa8, 0xa4, 0x89, 0x9c, 0xfd, 0x85, 0xd7, 0xdb],
    ),
    guid(
        0xade7eba1,
        0x2093,
        0x42ce,
        [0xa5, 0x44, 0xa5, 0x23, 0xa6, 0x67, 0x90, 0xe0],
    ),
    guid(
        0xeaf669df,
        0x5542,
        0x4590,
        [0x99, 0xa3, 0x8d, 0xc0, 0x61, 0xf8, 0x37, 0xcc],
    ),
];
/// XNetworkingImpl's class shares its GUID with IXNetworkingImpl; IXNetworkingImpl2 extends it.
const XNETWORKING: [u8; 16] = guid(
    0x37e56907,
    0x2f10,
    0x41e8,
    [0xb7, 0x2f, 0x36, 0xed, 0xb1, 0x85, 0x33, 0x1a],
);
const IID_XNETWORKING_2: [u8; 16] = guid(
    0xbf2346b2,
    0x39af,
    0x4658,
    [0xb5, 0xea, 0x44, 0x71, 0x3c, 0x7e, 0x83, 0xb3],
);
/// XThreadingImpl's class and interface share one GUID.
const THREADING: [u8; 16] = guid(
    0x073b7dcb,
    0x1fcf,
    0x4030,
    [0x94, 0xbe, 0xe3, 0xc9, 0xeb, 0x62, 0x34, 0x28],
);
/// XUserImpl's class and base interface share one GUID.
/// Only hook the base IID because sibling XUser interfaces (e.g. `{CEF4FAC0-...}`)
/// have distinct vtable layouts whose slots 20..28 point to unrelated functions inside
/// `xgameruntime.dll`.
const CLSID_XUSER: [u8; 16] = guid(
    0x01acd177,
    0x91f9,
    0x4763,
    [0xa3, 0x8e, 0xcc, 0xbb, 0x55, 0xce, 0x32, 0xe0],
);

// IXGameUiImpl: IUnknown's 3, then ShowMessageDialog Async/Result (3, 4), ShowSendGameInvite
// Async/Result (5, 6), ... 27 methods in all; IXGameUiImpl2 starts at 30.
const SLOT_SEND: usize = 5;
const SLOT_SEND_RESULT: usize = 6;
const SLOT_ACTIVITY: usize = 30;
const SLOT_ACTIVITY_RESULT: usize = 31;
// IXThreadingImpl: XAsyncGetStatus 3, XAsyncGetResultSize 4, XAsyncCancel 5, XAsyncRun 6.
// IXNetworkingImpl: IUnknown's 3, the UDP port calls (3-7), the security information
// queries (8-13), then XNetworkingVerifyServerCertificate.
const SLOT_VERIFY_CERT: usize = 14;
const SLOT_GET_STATUS: usize = 3;
pub(super) const SLOT_RUN: usize = 6;
pub(super) const E_FAIL: i32 = 0x8000_4005_u32 as i32;
const E_PENDING: i32 = 0x8000_000A_u32 as i32;
const SEC_INFO_KEEP: usize = 4096;

static QUERY: DetourSlot<QueryApi> = DetourSlot::new();
static SEND: DetourSlot<SendInvite> = DetourSlot::new();
static SEND_RESULT: DetourSlot<InviteResult> = DetourSlot::new();
static ACTIVITY: DetourSlot<ActivityInvite> = DetourSlot::new();
static ACTIVITY_RESULT: DetourSlot<InviteResult> = DetourSlot::new();
static VERIFY: DetourSlot<VerifyCert> = DetourSlot::new();

/// FIFO-bounded map for async block tracking.
struct FifoMap<V> {
    map: HashMap<usize, V>,
    order: VecDeque<usize>,
}

impl<V> Default for FifoMap<V> {
    fn default() -> Self {
        Self {
            map: HashMap::new(),
            order: VecDeque::new(),
        }
    }
}

impl<V> FifoMap<V> {
    fn insert(&mut self, async_block: usize, val: V) {
        crate::util::baas::bounded_fifo_insert(
            &mut self.map,
            &mut self.order,
            async_block,
            val,
            SEC_INFO_KEEP,
            true,
        );
    }

    fn contains(&self, async_block: usize) -> bool {
        self.map.contains_key(&async_block)
    }

    fn get(&self, async_block: usize) -> Option<&V> {
        self.map.get(&async_block)
    }

    fn remove(&mut self, async_block: usize) -> Option<V> {
        let val = self.map.remove(&async_block)?;
        self.order.retain(|k| *k != async_block);
        Some(val)
    }
}

/// Per-instance GDK UI module base and async-block tracking state.
pub(crate) struct UiState {
    /// xgameruntime.dll's base: every vtable entry hooked must point inside it.
    module: OnceLock<usize>,
    /// The async blocks PeerParty finished, until the game asks for their result.
    ours: Mutex<FifoMap<()>>,
    /// Async blocks for `XNetworkingQuerySecurityInformationForUrl*` answered by PeerParty.
    sec_info: Mutex<FifoMap<()>>,
    /// Async blocks for `XUserGetTokenAndSignature*` answered by PeerParty (`true` = UTF-16).
    token_sig: Mutex<FifoMap<bool>>,
    /// Boxed `XNetworkingRegisterConnectivityHintChanged` wrappers keyed by registration token.
    /// `Some(ptr)` when unique; `None` if a runtime reused the same token across registrations
    /// (kept alive until process exit to avoid freeing a still-active callback).
    hint_regs: Mutex<HashMap<u64, Option<usize>>>,
    /// `HintReg` wrappers unregistered with `wait == 0`, kept until no callback is in flight
    /// and a short grace period has passed so an already-dispatched callback cannot UAF.
    deferred_hint_regs: Mutex<VecDeque<(usize, std::time::Instant)>>,
}

/// Grace window before freeing a `HintReg` unregistered with `wait == 0` and zero in-flight callbacks.
pub(super) const HINT_REG_GRACE: std::time::Duration = std::time::Duration::from_secs(5);

impl UiState {
    pub(crate) fn new() -> Self {
        Self {
            module: OnceLock::new(),
            ours: Mutex::new("xboxlive.ui.ours", FifoMap::default()),
            sec_info: Mutex::new("xboxlive.ui.sec_info", FifoMap::default()),
            token_sig: Mutex::new("xboxlive.ui.token_sig", FifoMap::default()),
            hint_regs: Mutex::new("xboxlive.ui.hint_regs", HashMap::new()),
            deferred_hint_regs: Mutex::new("xboxlive.ui.deferred_hint_regs", VecDeque::new()),
        }
    }

    pub(crate) fn set_module(&self, base: usize) {
        let _ = self.module.set(base);
    }

    pub(crate) fn module(&self) -> Option<usize> {
        self.module.get().copied()
    }

    pub(crate) fn mark_ours(&self, async_block: usize) {
        super::lock_sdk(&self.ours, "xboxlive.ui.ours").insert(async_block, ());
    }

    pub(crate) fn is_ours(&self, async_block: usize) -> bool {
        super::lock_sdk(&self.ours, "xboxlive.ui.ours").contains(async_block)
    }

    pub(crate) fn take_ours(&self, async_block: usize) -> bool {
        super::lock_sdk(&self.ours, "xboxlive.ui.ours")
            .remove(async_block)
            .is_some()
    }

    pub(crate) fn mark_sec_info(&self, async_block: usize) {
        super::lock_sdk(&self.sec_info, "xboxlive.ui.sec_info").insert(async_block, ());
    }

    pub(crate) fn is_sec_info(&self, async_block: usize) -> bool {
        super::lock_sdk(&self.sec_info, "xboxlive.ui.sec_info").contains(async_block)
    }

    pub(crate) fn take_sec_info(&self, async_block: usize) -> bool {
        super::lock_sdk(&self.sec_info, "xboxlive.ui.sec_info")
            .remove(async_block)
            .is_some()
    }

    pub(crate) fn mark_token_sig(&self, async_block: usize, utf16: bool) {
        super::lock_sdk(&self.token_sig, "xboxlive.ui.token_sig").insert(async_block, utf16);
    }

    pub(crate) fn token_sig_utf16(&self, async_block: usize) -> Option<bool> {
        super::lock_sdk(&self.token_sig, "xboxlive.ui.token_sig")
            .get(async_block)
            .copied()
    }

    pub(crate) fn take_token_sig(&self, async_block: usize) -> Option<bool> {
        super::lock_sdk(&self.token_sig, "xboxlive.ui.token_sig").remove(async_block)
    }

    pub(crate) fn insert_hint_reg(&self, token: u64, ptr: usize) {
        const MAX_HINT_REGS: usize = 1024;
        let mut regs = super::lock_sdk(&self.hint_regs, "xboxlive.ui.hint_regs");
        if let Some(slot) = regs.get_mut(&token) {
            *slot = None;
        } else if regs.len() < MAX_HINT_REGS {
            regs.insert(token, Some(ptr));
        } else {
            crate::log::throttled("xboxlive.ui.hint_regs_full", 1, |n| {
                crate::log!(
                    "xboxlive hint_regs full ({MAX_HINT_REGS}), leaving token {token:#x} untracked (n={n})"
                );
            });
        }
    }

    pub(crate) fn take_hint_reg(&self, token: u64) -> Option<usize> {
        let mut regs = super::lock_sdk(&self.hint_regs, "xboxlive.ui.hint_regs");
        match regs.get(&token).copied() {
            Some(Some(ptr)) => {
                regs.remove(&token);
                Some(ptr)
            }
            _ => None,
        }
    }

    pub(crate) fn defer_hint_reg(&self, ptr: usize, now: std::time::Instant) {
        let mut deferred =
            super::lock_sdk(&self.deferred_hint_regs, "xboxlive.ui.deferred_hint_regs");
        deferred.push_back((ptr, now));
    }

    pub(crate) fn reap_hint_regs(
        &self,
        now: std::time::Instant,
        can_free: impl Fn(usize) -> bool,
    ) -> Vec<usize> {
        let mut deferred =
            super::lock_sdk(&self.deferred_hint_regs, "xboxlive.ui.deferred_hint_regs");
        let mut freed = Vec::new();
        deferred.retain(|&(ptr, retired_at)| {
            if now.saturating_duration_since(retired_at) >= HINT_REG_GRACE && can_free(ptr) {
                freed.push(ptr);
                false
            } else {
                true
            }
        });
        freed
    }
}

/// xgameruntime.dll loaded (watch.rs).
pub fn attach(exports: &[Export]) -> usize {
    let Some(e) = exports.iter().find(|e| e.name == "QueryApiImpl") else {
        log!("xgameui QueryApiImpl not exported");
        return 0;
    };
    super::state().ui.set_module(module_of(e.addr as usize));
    // SAFETY: `e.addr` is the `QueryApiImpl` export address from `xgameruntime.dll`,
    // matching the `QueryApi` system ABI signature.
    let target: QueryApi = unsafe { std::mem::transmute(e.addr) };
    usize::from(arm(&QUERY, target, query as QueryApi, "QueryApiImpl"))
}

pub(super) fn arm<T>(slot: &DetourSlot<T>, target: T, detour: T, label: &str) -> bool
where
    T: retour::Function + Copy + Send + Sync + 'static,
{
    slot.try_arm(target, detour, "xgameui", label, true) == crate::sys::detour::Armed::Hooked
}

/// # Safety
///
/// `obj` must be a valid pointer to a COM-style interface pointer whose vtable has at
/// least `i + 1` entries.
unsafe fn slot(obj: usize, i: usize) -> usize {
    // SAFETY: Per this function's contract, `obj` is a non-null, aligned pointer to a live
    // COM-style object whose first word is a readable vtable pointer (or null).
    let vtbl = unsafe { *(obj as *const *const usize) };
    if vtbl.is_null() {
        return 0;
    }
    // SAFETY: `vtbl` was checked non-null above, and per contract it points to an aligned,
    // readable function-pointer table containing at least `i + 1` initialized entries.
    unsafe { *vtbl.add(i) }
}

/// The method at `i`, if it's xgameruntime's (a sanity check on the slot numbers).
///
/// # Safety
///
/// `obj` must be a valid pointer to a COM-style interface pointer whose vtable has at
/// least `i + 1` entries.
pub(super) unsafe fn method(obj: usize, i: usize) -> Option<usize> {
    // SAFETY: Forwarded precondition: `obj` is a valid aligned pointer to a COM-style
    // interface object whose readable vtable contains at least `i + 1` entries.
    let f = unsafe { slot(obj, i) };
    (f != 0
        && super::state()
            .ui
            .module()
            .is_some_and(|m| m != 0 && module_of(f) == m))
    .then_some(f)
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn query(clsid: *const [u8; 16], iid: *const [u8; 16], out: *mut usize) -> i32 {
        // SAFETY: Forwarding the caller's pointers verbatim to the original `QueryApiImpl`.
        let hr = QUERY.call_or(-1, |orig| unsafe { orig.call(clsid, iid, out) });
        if hr >= 0 && !out.is_null() && !clsid.is_null() && !iid.is_null() {
            let _err = LastErrorGuard::new();
            // SAFETY: Non-null checks above guarantee `clsid`, `out`, and `iid` are readable
            // after `QueryApiImpl` returned success.
            let clsid_val = unsafe { *clsid };
            // SAFETY: `out` is non-null and initialized on a succeeding `QueryApiImpl`.
            let obj = unsafe { *out };
            // SAFETY: `iid` is non-null and valid for the duration of the call.
            let iid_val = unsafe { *iid };
            if clsid_val == CLSID_UI && obj != 0 && (iid_val == IID_UI || IID_UI_2_TO_4.contains(&iid_val)) {
                // SAFETY: `obj` is a valid `IXGameUiImpl*` interface returned by `QueryApiImpl`.
                unsafe { hook_methods(obj, iid_val != IID_UI) };
            }
            if clsid_val == XNETWORKING
                && obj != 0
                && !VERIFY.is_armed()
                && (iid_val == XNETWORKING || iid_val == IID_XNETWORKING_2)
                && crate::xboxlive::wanted()
                // SAFETY: `obj` is a valid `IXNetworkingImpl*` interface with `SLOT_VERIFY_CERT`.
                && let Some(f) = unsafe { method(obj, SLOT_VERIFY_CERT) }
                && arm(
                    &VERIFY,
                    // SAFETY: `method` verified `f` lies inside `xgameruntime.dll` at the
                    // `XNetworkingVerifyServerCertificate` vtable slot.
                    unsafe { std::mem::transmute::<usize, VerifyCert>(f) },
                    verify_cert,
                    "XNetworkingVerifyServerCertificate",
                )
            {
                log!("xgameui: the GDK's certificate pin check hooked (PeerParty's Xbox Live hosts pass it)");
            }
            if clsid_val == XNETWORKING
                && obj != 0
                && !super::gdk_net::networking_armed()
                && (iid_val == XNETWORKING || iid_val == IID_XNETWORKING_2)
                && crate::xboxlive::wanted()
            {
                // SAFETY: `obj` is a valid `IXNetworkingImpl*` interface returned by `QueryApiImpl`.
                unsafe { super::gdk_net::hook_networking(obj) };
            }
            if should_hook_xuser(clsid_val, iid_val, obj)
                && !super::gdk_user::xuser_armed()
                && crate::xboxlive::wanted()
            {
                // SAFETY: `obj` is a valid `IXUserImpl*` interface returned by `QueryApiImpl`.
                unsafe { super::gdk_user::hook_xuser(obj) };
            }
        }
        hr
    }
}

/// The server certificate of a WinHTTP request (`WINHTTP_OPTION_SERVER_CERT_CONTEXT`),
/// for the pin check; XCurl and libHttpClient both run on WinHTTP.
#[cfg(windows)]
fn server_cert(
    request: usize,
) -> Option<*const windows_sys::Win32::Security::Cryptography::CERT_CONTEXT> {
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    type QueryOption =
        unsafe extern "system" fn(usize, u32, *mut core::ffi::c_void, *mut u32) -> i32;
    const WINHTTP_OPTION_SERVER_CERT_CONTEXT: u32 = 78;
    const WINHTTP_DLL: [u16; 12] = [
        b'w' as u16,
        b'i' as u16,
        b'n' as u16,
        b'h' as u16,
        b't' as u16,
        b't' as u16,
        b'p' as u16,
        b'.' as u16,
        b'd' as u16,
        b'l' as u16,
        b'l' as u16,
        0,
    ];
    // SAFETY: `WINHTTP_DLL` is a NUL-terminated UTF-16 string literal.
    let module = unsafe { GetModuleHandleW(WINHTTP_DLL.as_ptr()) };
    if module.is_null() || request == 0 {
        return None;
    }
    // SAFETY: `WinHttpQueryOption` in `winhttp.dll` matches the `QueryOption` signature.
    let query: QueryOption = unsafe {
        std::mem::transmute(GetProcAddress(
            module,
            c"WinHttpQueryOption".as_ptr().cast(),
        )?)
    };
    let mut cert: *const windows_sys::Win32::Security::Cryptography::CERT_CONTEXT =
        std::ptr::null();
    let mut len = size_of::<usize>() as u32;
    // SAFETY: `cert` is a properly sized out-pointer for `WINHTTP_OPTION_SERVER_CERT_CONTEXT`.
    let ok = unsafe {
        query(
            request,
            WINHTTP_OPTION_SERVER_CERT_CONTEXT,
            (&raw mut cert).cast(),
            &mut len,
        )
    };
    (ok != 0 && !cert.is_null()).then_some(cert)
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn verify_cert(this: usize, request: usize, info: usize) -> i32 {
        #[cfg(windows)]
        let ours = {
            let _err = LastErrorGuard::new();
            if let Some(cert) = server_cert(request) {
                // SAFETY: `cert` is non-null and owned until `CertFreeCertificateContext` below;
                // `pbCertEncoded` and `cbCertEncoded` are checked before forming the slice.
                let matched = unsafe {
                    let c = &*cert;
                    if c.pbCertEncoded.is_null() || c.cbCertEncoded == 0 {
                        false
                    } else {
                        let der =
                            std::slice::from_raw_parts(c.pbCertEncoded, c.cbCertEncoded as usize);
                        crate::https::tls::is_peerparty(der)
                    }
                };
                // SAFETY: `cert` was returned by `WinHttpQueryOption(WINHTTP_OPTION_SERVER_CERT_CONTEXT)`
                // and must be freed via `CertFreeCertificateContext`.
                unsafe { windows_sys::Win32::Security::Cryptography::CertFreeCertificateContext(cert) };
                if matched {
                    crate::log_throttled!(2, |n| {
                        log!("xgameui: the pin check met PeerParty's certificate n={n}, passed");
                    });
                }
                matched
            } else {
                false
            }
        };
        #[cfg(not(windows))]
        let ours = false;
        if ours {
            return 0;
        }
        // SAFETY: Forwarding arguments verbatim to the original `XNetworkingVerifyServerCertificate`.
        VERIFY.call_or(-1, |orig| unsafe { orig.call(this, request, info) })
    }
}

/// # Safety
///
/// `obj` must be a valid `IXGameUiImpl` pointer (or `IXGameUiImpl2`..`4` when `extended`
/// is true) returned by `xgameruntime.dll`'s `QueryApiImpl`.
unsafe fn hook_methods(obj: usize, extended: bool) {
    let mut n = 0;
    if !SEND.is_armed()
        // SAFETY: Per `hook_methods`'s contract, `obj` is a non-null, aligned `IXGameUiImpl`
        // pointer from `QueryApiImpl`, whose readable vtable includes `SLOT_SEND` and
        // `SLOT_SEND_RESULT`.
        && let (Some(a), Some(r)) = unsafe {
            (method(obj, SLOT_SEND), method(obj, SLOT_SEND_RESULT))
        }
    {
        n += usize::from(arm(
            &SEND,
            // SAFETY: `method` verified `a` is inside `xgameruntime.dll` at `SLOT_SEND`.
            unsafe { std::mem::transmute::<usize, SendInvite>(a) },
            send_invite,
            "ShowSendGameInviteAsync",
        ));
        n += usize::from(arm(
            &SEND_RESULT,
            // SAFETY: `method` verified `r` is inside `xgameruntime.dll` at `SLOT_SEND_RESULT`.
            unsafe { std::mem::transmute::<usize, InviteResult>(r) },
            send_result,
            "ShowSendGameInviteResult",
        ));
    }
    if extended
        && !ACTIVITY.is_armed()
        // SAFETY: When `extended` is true, `query` verified `iid` is `IXGameUiImpl2`..`4`,
        // so `obj`'s readable vtable includes `SLOT_ACTIVITY` and `SLOT_ACTIVITY_RESULT`.
        && let (Some(a), Some(r)) = unsafe {
            (
                method(obj, SLOT_ACTIVITY),
                method(obj, SLOT_ACTIVITY_RESULT),
            )
        }
    {
        n += usize::from(arm(
            &ACTIVITY,
            // SAFETY: `method` verified `a` is inside `xgameruntime.dll` at `SLOT_ACTIVITY`.
            unsafe { std::mem::transmute::<usize, ActivityInvite>(a) },
            activity_invite,
            "ShowMultiplayerActivityGameInviteAsync",
        ));
        n += usize::from(arm(
            &ACTIVITY_RESULT,
            // SAFETY: `method` verified `r` is inside `xgameruntime.dll` at `SLOT_ACTIVITY_RESULT`.
            unsafe { std::mem::transmute::<usize, InviteResult>(r) },
            activity_result,
            "ShowMultiplayerActivityGameInviteResult",
        ));
    }
    if n > 0 {
        log!("xgameui: Xbox invite screens hooked ({n})");
    }
}

/// Calls method `i` of the runtime's threading object.
///
/// # Safety
///
/// Must be called after `QUERY` is armed; `f` receives a valid `IXThreadingImpl` pointer
/// that is released before returning.
pub(super) unsafe fn threading<R>(f: impl FnOnce(usize) -> R) -> Option<R> {
    let mut obj = 0usize;
    // SAFETY: `THREADING` GUID pointers and `&mut obj` are valid for `QueryApiImpl`.
    let hr = unsafe { QUERY.get()?.call(&THREADING, &THREADING, &mut obj) };
    if hr < 0 || obj == 0 {
        log!("xgameui: no XThreadingImpl ({hr:#x})");
        return None;
    }
    struct ReleaseGuard(usize);
    impl Drop for ReleaseGuard {
        fn drop(&mut self) {
            // SAFETY: `self.0` is a valid COM interface returned by `QueryApiImpl` with `Release` at slot 2.
            if let Some(rel) = unsafe { method(self.0, 2) } {
                // SAFETY: `method` verified slot 2 lies in `xgameruntime.dll` and matches `IUnknown::Release`.
                let release: unsafe extern "system" fn(usize) -> u32 =
                    unsafe { std::mem::transmute(rel) };
                // SAFETY: Releases the reference acquired from `QueryApiImpl` above.
                unsafe { release(self.0) };
            }
        }
    }
    let _guard = ReleaseGuard(obj);
    Some(f(obj))
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn done(_async: usize) -> i32 {
        0
    }
}

/// Shows the overlay's invite page and finishes the game's request. None when there's
/// no overlay (Xbox's screen is shown then).
fn take(async_block: usize, what: &str) -> Option<i32> {
    if async_block == 0 || !crate::ipc::connected() || !crate::overlay::page("invite", None) {
        if async_block != 0 {
            log!("xgameui: {what}: no peerparty overlay, Xbox's screen opens");
        }
        return None;
    }
    // Marked before it starts: the game may ask for the result as soon as it's done.
    super::state().ui.mark_ours(async_block);
    // SAFETY: `threading` yields a valid `IXThreadingImpl` and `SLOT_RUN` is verified
    // inside `xgameruntime.dll` with the `XAsyncRun` signature.
    let hr = unsafe {
        threading(|t| {
            let Some(run_addr) = method(t, SLOT_RUN) else {
                return E_FAIL;
            };
            let run: unsafe extern "system" fn(usize, usize, AsyncWork) -> i32 =
                std::mem::transmute(run_addr);
            run(t, async_block, done)
        })
    }
    .unwrap_or(E_FAIL);
    if hr < 0 {
        super::state().ui.take_ours(async_block);
    }
    log!("xgameui: {what}: PeerParty's invite page instead ({hr:#x})");
    Some(hr)
}

/// The result of a request PeerParty finished, or None for one Xbox's screen took.
fn result(async_block: usize) -> Option<i32> {
    if !super::state().ui.is_ours(async_block) {
        return None;
    }
    // SAFETY: `threading` yields a valid `IXThreadingImpl` and `SLOT_GET_STATUS` is
    // verified inside `xgameruntime.dll` with the `XAsyncGetStatus` signature.
    let hr = unsafe {
        threading(|t| {
            let Some(status_addr) = method(t, SLOT_GET_STATUS) else {
                return 0;
            };
            let status: unsafe extern "system" fn(usize, usize, u8) -> i32 =
                std::mem::transmute(status_addr);
            status(t, async_block, 0)
        })
    }
    .unwrap_or(0);
    if hr != E_PENDING {
        super::state().ui.take_ours(async_block);
    }
    Some(hr)
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn activity_invite(this: usize, async_block: usize, user: usize) -> i32 {
        take(async_block, "ShowMultiplayerActivityGameInvite").unwrap_or_else(|| {
            // SAFETY: Forwarding arguments verbatim to the original method.
            ACTIVITY
                .get()
                .map_or(-1, |orig| unsafe { orig.call(this, async_block, user) })
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn activity_result(this: usize, async_block: usize) -> i32 {
        result(async_block).unwrap_or_else(|| {
            // SAFETY: Forwarding arguments verbatim to the original method.
            ACTIVITY_RESULT
                .get()
                .map_or(-1, |orig| unsafe { orig.call(this, async_block) })
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn send_invite(
        this: usize,
        async_block: usize,
        user: usize,
        config: usize,
        template: usize,
        session: usize,
        text: usize,
        context: usize,
    ) -> i32 {
        take(async_block, "ShowSendGameInvite").unwrap_or_else(|| {
            // SAFETY: Forwarding arguments verbatim to the original method.
            SEND.get().map_or(-1, |orig| unsafe {
                orig.call(this, async_block, user, config, template, session, text, context)
            })
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn send_result(this: usize, async_block: usize) -> i32 {
        result(async_block).unwrap_or_else(|| {
            // SAFETY: Forwarding arguments verbatim to the original method.
            SEND_RESULT
                .get()
                .map_or(-1, |orig| unsafe { orig.call(this, async_block) })
        })
    }
}

/// Only hook `XUserImpl` on its base IID (`CLSID_XUSER`) with a non-null interface pointer.
/// Sibling XUser interfaces have different vtable layouts whose slots 20..28 point to
/// unrelated functions in `xgameruntime.dll`.
fn should_hook_xuser(clsid_val: [u8; 16], iid_val: [u8; 16], obj: usize) -> bool {
    clsid_val == CLSID_XUSER && iid_val == CLSID_XUSER && obj != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_hook_xuser_allows_only_base_clsid_iid_and_nonzero_obj() {
        let sibling_ext_1 = guid(
            0x26f3c674,
            0xa2fe,
            0x44fa,
            [0xb6, 0xc4, 0xa3, 0x23, 0xbc, 0x94, 0xff, 0x53],
        );
        let sibling_ext_2 = guid(
            0xcef4fac0,
            0x7676,
            0x4a94,
            [0xa1, 0x19, 0x4c, 0x43, 0xf9, 0xeb, 0x5b, 0x74],
        );
        assert!(should_hook_xuser(CLSID_XUSER, CLSID_XUSER, 0x1234));
        assert!(!should_hook_xuser(CLSID_XUSER, sibling_ext_1, 0x1234));
        assert!(!should_hook_xuser(CLSID_XUSER, sibling_ext_2, 0x1234));
        assert!(!should_hook_xuser(CLSID_XUSER, XNETWORKING, 0x1234));
        assert!(!should_hook_xuser(XNETWORKING, CLSID_XUSER, 0x1234));
        assert!(!should_hook_xuser(CLSID_XUSER, CLSID_XUSER, 0));
    }

    #[test]
    fn sec_info_and_token_sig_evict_oldest_not_all() {
        let ui = UiState::new();
        for i in 1..=SEC_INFO_KEEP {
            ui.mark_sec_info(i);
            ui.mark_token_sig(i, i % 2 == 0);
        }
        // Refresh entry 1 so entry 2 becomes the oldest.
        ui.mark_sec_info(1);
        ui.mark_token_sig(1, true);
        ui.mark_sec_info(SEC_INFO_KEEP + 1);
        ui.mark_token_sig(SEC_INFO_KEEP + 1, false);

        assert!(ui.is_sec_info(1));
        assert!(!ui.is_sec_info(2));
        assert!(ui.is_sec_info(SEC_INFO_KEEP));
        assert!(ui.is_sec_info(SEC_INFO_KEEP + 1));

        assert_eq!(ui.token_sig_utf16(1), Some(true));
        assert_eq!(ui.token_sig_utf16(2), None);
        assert_eq!(ui.token_sig_utf16(SEC_INFO_KEEP), Some(true));
        assert_eq!(ui.token_sig_utf16(SEC_INFO_KEEP + 1), Some(false));
    }
}
