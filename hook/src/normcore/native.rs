//! Native Normcore client plugin hook (`MatcherCreate`).
//!
//! Normcore's native WebSocket client embeds a statically linked BoringSSL copy with a
//! hardcoded root CA bundle, so it ignores Windows' certificate store and `SSL_CERT_FILE`.
//! Hooking the exported `MatcherCreate(const char *url)` entry point rewrites `wss://` to
//! `ws://` strictly for hosts redirected to PeerParty's local loopback Matcher server
//! (port 3000/80 auto-detects plain WS vs TLS), leaving all non-Normcore URLs untouched.

use std::ffi::{CStr, CString, c_char, c_void};

use crate::config::HookConfig;
use crate::sys::detour::DetourSlot;
use crate::sys::pe::Export;

type MatcherCreateFn = unsafe extern "C" fn(*const c_char) -> *mut c_void;

static MATCHER_CREATE: DetourSlot<MatcherCreateFn> = DetourSlot::new();

/// Rewrites `wss://<host>...` to `ws://<host>...` when `<host>` is a Normcore Matcher
/// host handled by PeerParty's local stand-in. Strips an explicit `:443` port so plain
/// `ws://` connects to PeerParty's cleartext port-80 listener rather than the TLS-only
/// port-443 listener. Returns `None` for already-cleartext URLs or any host outside
/// Normcore's configured host set.
pub(crate) fn rewrite_matcher_url(url: &str) -> Option<String> {
    let trimmed = url.trim();
    if !trimmed
        .as_bytes()
        .get(..6)
        .is_some_and(|p| p.eq_ignore_ascii_case(b"wss://"))
    {
        return None;
    }
    let rest = &trimmed[6..];
    let (authority, tail) = match rest.find(['/', '?', '#']) {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    let (userinfo_prefix, host_port) = match authority.rsplit_once('@') {
        Some((user, hp)) => (&authority[..user.len() + 1], hp),
        None => ("", authority),
    };
    if !super::config::is_host(host_port) {
        return None;
    }
    let rewritten_host_port = host_port.strip_suffix(":443").unwrap_or(host_port);
    Some(format!("ws://{userinfo_prefix}{rewritten_host_port}{tail}"))
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn detour_matcher_create(url: *const c_char) -> *mut c_void {
        let c_new = if !url.is_null() {
            unsafe { CStr::from_ptr(url) }
                .to_str()
                .ok()
                .and_then(|s| rewrite_matcher_url(s).map(|r| (s, r)))
                .and_then(|(orig_url, new_url)| {
                    CString::new(new_url.as_str()).ok().inspect(|_| {
                        crate::log!("normcore: MatcherCreate {orig_url} -> {new_url}");
                    })
                })
        } else {
            None
        };
        let target = c_new.as_ref().map_or(url, |c| c.as_ptr());
        MATCHER_CREATE.call_or(std::ptr::null_mut(), |orig| unsafe { orig.call(target) })
    }
}

/// Hooks `MatcherCreate` in a loaded Normcore native plugin DLL.
pub fn attach_native(dll_name: &str, exports: &[Export]) -> usize {
    if !crate::net::enabled()
        || crate::net::skip("normcore")
        || crate::config::modes::official("normcore")
        || HookConfig::global().sdk.normcore == Some(false)
    {
        return 0;
    }
    if MATCHER_CREATE.is_armed() {
        return 1;
    }
    let Some(e) = exports.iter().find(|e| e.name == "MatcherCreate") else {
        return 0;
    };
    if MATCHER_CREATE.arm_at(
        e.addr as usize,
        detour_matcher_create,
        "normcore",
        "MatcherCreate",
    ) {
        crate::log!(
            "normcore: hooked MatcherCreate in {dll_name} (loopback ws:// for redirected matcher hosts)"
        );
        1
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrites_normcore_wss_to_ws() {
        assert_eq!(
            rewrite_matcher_url("wss://normcore-matcher.normcore.io:3000").as_deref(),
            Some("ws://normcore-matcher.normcore.io:3000")
        );
        assert_eq!(
            rewrite_matcher_url("WSS://normcore-matcher.normcore.io:3000/v1").as_deref(),
            Some("ws://normcore-matcher.normcore.io:3000/v1")
        );
        assert_eq!(
            rewrite_matcher_url("wss://normcore-matcher.normcore.io:443").as_deref(),
            Some("ws://normcore-matcher.normcore.io")
        );
        assert_eq!(
            rewrite_matcher_url("wss://normcore-matcher.normcore.io:443/v1?a=1").as_deref(),
            Some("ws://normcore-matcher.normcore.io/v1?a=1")
        );
    }

    #[test]
    fn leaves_ws_and_other_hosts_unchanged() {
        assert_eq!(
            rewrite_matcher_url("ws://normcore-matcher.normcore.io:3000"),
            None
        );
        assert_eq!(rewrite_matcher_url("wss://example.com:3000"), None);
        assert_eq!(rewrite_matcher_url("https://normcore.io"), None);
        // Multi-byte UTF-8 crossing byte index 6 must not panic.
        assert_eq!(rewrite_matcher_url("éé🔥://normcore.io"), None);
    }
}
