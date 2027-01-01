//! GDK `IXUserImpl` hooks for offline multiplayer/social privileges and local stand-in tokens.
//!
//! - `XUserCheckPrivilege`: grants multiplayer/social privileges (`CrossPlay`, `Sessions`,
//!   `UserGeneratedContent`, `Communications`, `Multiplayer`, `AddFriends`) when the
//!   runtime fails offline or reports missing subscription/unknown deny reason, while
//!   respecting explicit bans and parental restrictions.
//! - `XUserGetTokenAndSignature[Utf16]Async`: answers locally for PeerParty's Xbox Live
//!   stand-in hosts (leaving `privacy.xboxlive.com` on the runtime's real token when
//!   available, falling back locally on synchronous failure).

use crate::log;
use crate::sys::detour::DetourSlot;
use crate::sys::win::LastErrorGuard;

use super::gdk_common::{E_FAIL, method};
use super::gdk_net::{
    E_INVALIDARG, HRESULT_INSUFFICIENT_BUFFER, arm_opt, read_url_with_kind, run_local_async,
    url_host,
};

/// `XUserCheckPrivilege(this, user, options, privilege, hasPrivilege, reason)`.
type UserCheckPrivilege =
    unsafe extern "system" fn(usize, usize, u32, u32, *mut u8, *mut u32) -> i32;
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

// IXUserImpl: IUnknown (0-2), ..., XUserCheckPrivilege (20),
// XUserResolvePrivilegeWithUiAsync/Result (21-22),
// XUserGetTokenAndSignature[Utf16]Async/ResultSize/Result (23-28).
const SLOT_USER_CHECK_PRIVILEGE: usize = 20;
const SLOT_USER_GET_TOKEN_A: usize = 23;
const SLOT_USER_GET_TOKEN_A_SIZE: usize = 24;
const SLOT_USER_GET_TOKEN_A_RESULT: usize = 25;
const SLOT_USER_GET_TOKEN_W: usize = 26;
const SLOT_USER_GET_TOKEN_W_SIZE: usize = 27;
const SLOT_USER_GET_TOKEN_W_RESULT: usize = 28;

const LOCAL_XBL_TOKEN: &str = "XBL3.0 x=0;peerparty";

// `XUserPrivilege` (`XUser.h`) values relevant to LAN multiplayer & social UI.
const PRIV_CROSS_PLAY: u32 = 185;
const PRIV_SESSIONS: u32 = 189;
const PRIV_USER_GENERATED_CONTENT: u32 = 247;
const PRIV_COMMUNICATIONS: u32 = 252;
const PRIV_MULTIPLAYER: u32 = 254;
const PRIV_ADD_FRIENDS: u32 = 255;

// `XUserPrivilegeDenyReason` (`XUser.h`).
const DENY_NONE: u32 = 0;
const DENY_RESTRICTED: u32 = 2;
const DENY_BANNED: u32 = 3;

static USER_CHECK_PRIV: DetourSlot<UserCheckPrivilege> = DetourSlot::new();
static USER_TOKEN_A: DetourSlot<UserGetTokenAsync> = DetourSlot::new();
static USER_TOKEN_A_SIZE: DetourSlot<UserGetTokenSize> = DetourSlot::new();
static USER_TOKEN_A_RESULT: DetourSlot<UserGetTokenResult> = DetourSlot::new();
static USER_TOKEN_W: DetourSlot<UserGetTokenAsync> = DetourSlot::new();
static USER_TOKEN_W_SIZE: DetourSlot<UserGetTokenSize> = DetourSlot::new();
static USER_TOKEN_W_RESULT: DetourSlot<UserGetTokenResult> = DetourSlot::new();

pub(super) fn xuser_armed() -> bool {
    USER_TOKEN_A.is_armed() && USER_CHECK_PRIV.is_armed()
}

/// Hooks `IXUserImpl` privilege and token-and-signature calls so GDK titles can
/// reach PeerParty's local multiplayer stand-in offline.
///
/// # Safety
///
/// `obj` must be a valid `IXUserImpl` pointer returned by `xgameruntime.dll`.
pub(super) unsafe fn hook_xuser(obj: usize) {
    if !USER_CHECK_PRIV.is_armed() {
        // SAFETY: Caller guarantees `obj` implements `IXUserImpl`.
        let f_priv = unsafe { method(obj, SLOT_USER_CHECK_PRIVILEGE) };
        // SAFETY: `method` verified `f_priv` lies inside `xgameruntime.dll`.
        unsafe {
            arm_opt(
                &USER_CHECK_PRIV,
                f_priv,
                None,
                user_check_privilege,
                "XUserCheckPrivilege",
            );
        }
    }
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

fn is_multiplayer_privilege(privilege: u32) -> bool {
    matches!(
        privilege,
        PRIV_CROSS_PLAY
            | PRIV_SESSIONS
            | PRIV_USER_GENERATED_CONTENT
            | PRIV_COMMUNICATIONS
            | PRIV_MULTIPLAYER
            | PRIV_ADD_FRIENDS
    )
}

fn should_grant_privilege(privilege: u32, hr: i32, has_priv: u8, deny_reason: u32) -> bool {
    if !is_multiplayer_privilege(privilege) {
        return false;
    }
    if hr < 0 {
        return true;
    }
    has_priv == 0 && deny_reason != DENY_RESTRICTED && deny_reason != DENY_BANNED
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn user_check_privilege(
        this: usize,
        user: usize,
        options: u32,
        privilege: u32,
        has_privilege: *mut u8,
        reason: *mut u32,
    ) -> i32 {
        // SAFETY: Forwarding caller's arguments verbatim to the original method.
        let mut hr = USER_CHECK_PRIV.call_or(E_FAIL, |orig| unsafe {
            orig.call(this, user, options, privilege, has_privilege, reason)
        });
        let _err = LastErrorGuard::new();
        if !has_privilege.is_null() && crate::xboxlive::wanted() {
            let (orig_has, orig_reason) = if hr >= 0 {
                // SAFETY: `has_privilege` was checked non-null and initialized on success.
                let has = unsafe { *has_privilege };
                let r = if reason.is_null() {
                    DENY_NONE
                } else {
                    // SAFETY: `reason` was checked non-null and initialized on success.
                    unsafe { *reason }
                };
                (has, r)
            } else {
                (0, DENY_NONE)
            };
            if should_grant_privilege(privilege, hr, orig_has, orig_reason) {
                // SAFETY: `has_privilege` is non-null and writable.
                unsafe { *has_privilege = 1 };
                if !reason.is_null() {
                    // SAFETY: `reason` is non-null and writable.
                    unsafe { *reason = DENY_NONE };
                }
                let orig_hr = hr;
                hr = 0;
                crate::log::throttled_key(("xuser-priv-grant", privilege, orig_hr, orig_reason), 2, |n| {
                    log!(
                        "xgameui: XUserCheckPrivilege({privilege}) granted for PeerParty LAN (was hr={orig_hr:#x} has={orig_has} reason={orig_reason}) n={n}"
                    );
                });
            } else {
                crate::log::throttled_key(("xuser-priv-pass", privilege, hr, orig_has, orig_reason), 2, |n| {
                    log!(
                        "xgameui: XUserCheckPrivilege({privilege}) hr={hr:#x} has={orig_has} reason={orig_reason} n={n}"
                    );
                });
            }
        }
        hr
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

fn is_eos_token_host(host: &str) -> bool {
    let h = host.trim_end_matches('.');
    h.eq_ignore_ascii_case("api.epicgames.dev")
        || h.eq_ignore_ascii_case("eos.epicgames.com")
        || h.as_bytes().last_chunk::<14>().is_some_and(|s| {
            s.eq_ignore_ascii_case(b".epicgames.dev") || s.eq_ignore_ascii_case(b".epicgames.com")
        })
}

fn token_policy(host: &str) -> TokenPolicy {
    match super::service_of(host) {
        Some("privacy") => TokenPolicy::Fallback,
        Some(_) => TokenPolicy::Local,
        None if is_eos_token_host(host) && !crate::net::skip("eos") => TokenPolicy::Local,
        None => TokenPolicy::Passthrough,
    }
}

fn take_token_sig(host: &str, utf16: bool, async_block: usize) -> Option<i32> {
    if async_block == 0
        || !crate::xboxlive::wanted()
        || token_policy(host) == TokenPolicy::Passthrough
    {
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
            let mut units = [0u16; LOCAL_XBL_TOKEN.len() + 1];
            for (dst, b) in units.iter_mut().zip(LOCAL_XBL_TOKEN.bytes()) {
                *dst = u16::from(b);
            }
            let tok_bytes = units.len() * 2;
            std::ptr::copy_nonoverlapping(units.as_ptr().cast::<u8>(), tok_ptr, tok_bytes);
            let sig_ptr = tok_ptr.add(tok_bytes);
            std::ptr::write_bytes(sig_ptr, 0, 2);
            std::ptr::write_unaligned(
                data_ptr,
                TokenSigData {
                    token_len: tok_bytes,
                    signature_len: 2,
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
    } else if policy == TokenPolicy::Passthrough {
        let _err = LastErrorGuard::new();
        let host = url_host(&u);
        crate::log::throttled_key(("xuser-tok-pass", host, hr), 2, |n| {
            log!("xgameui: XUserGetTokenAndSignature passthrough host={host} hr={hr:#x} n={n}");
        });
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn privilege_grant_policy_handles_multiplayer_and_respects_restrictions() {
        assert!(should_grant_privilege(PRIV_MULTIPLAYER, -1, 0, DENY_NONE));
        assert!(should_grant_privilege(PRIV_CROSS_PLAY, 0, 0, 1));
        assert!(should_grant_privilege(PRIV_SESSIONS, 0, 0, u32::MAX));
        assert!(!should_grant_privilege(PRIV_MULTIPLAYER, 0, 1, DENY_NONE));
        assert!(!should_grant_privilege(
            PRIV_MULTIPLAYER,
            0,
            0,
            DENY_RESTRICTED
        ));
        assert!(!should_grant_privilege(PRIV_MULTIPLAYER, 0, 0, DENY_BANNED));
        assert!(!should_grant_privilege(190, -1, 0, DENY_NONE));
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
        assert_eq!(token_policy("api.epicgames.dev"), TokenPolicy::Local);
        assert_eq!(token_policy("eos.epicgames.com"), TokenPolicy::Local);
        assert_eq!(
            token_policy("achievements.xboxlive.com"),
            TokenPolicy::Passthrough
        );
        assert_eq!(token_policy("example.com"), TokenPolicy::Passthrough);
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
        let expected_tok_bytes = expected_units.len() * 2;
        assert_eq!(data.token_len, expected_tok_bytes);
        assert_eq!(data.signature_len, 2);
        // Per GDK spec, `tokenSize` and `signatureSize` are byte lengths, including the NUL terminator.
        // SAFETY: `data.token` points to `data.token_len` bytes inside `buf`.
        let tok_raw = unsafe { std::slice::from_raw_parts(data.token, data.token_len) };
        let tok_units: Vec<u16> = tok_raw
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        assert_eq!(tok_units, expected_units);
        // SAFETY: `data.signature` points to `data.signature_len` bytes inside `buf`.
        let sig_raw = unsafe { std::slice::from_raw_parts(data.signature, data.signature_len) };
        assert_eq!(sig_raw, &[0, 0]);
        assert_eq!(
            data.signature as usize,
            data.token as usize + data.token_len
        );
        assert_eq!(
            data.signature as usize + data.signature_len,
            buf.as_ptr() as usize + need
        );
        assert_eq!(super::super::state().ui.token_sig_utf16(block), None);
    }

    #[test]
    fn is_eos_token_host_mixed_case_short_and_utf8() {
        for (host, expected) in [
            ("api.epicgames.dev", true),
            ("API.EPICGAMES.DEV.", true),
            ("eos.epicgames.com", true),
            ("Foo.EpicGames.Dev", true),
            ("bar.EPICGAMES.COM..", true),
            (".epicgames.dev", true),
            ("epicgames.dev", false),
            ("", false),
            ("x", false),
            ("é.epicgames.dev", true),
            ("café.example.com", false),
        ] {
            assert_eq!(super::is_eos_token_host(host), expected, "{host}");
        }
    }
}
