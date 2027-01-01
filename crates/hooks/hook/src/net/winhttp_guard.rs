//! Cooperative WinHTTP guard for third-party patches on `winhttp.dll`.
//!
//! Some third-party mods or offline loaders patch `WinHttpConnect`, `WinHttpOpenRequest`,
//! or `WinHttpSendRequest` after PeerParty's early hooks are armed, blocking all outbound
//! WinHTTP requests. When that happens, [`rewrap_patched`] installs an outer detour on top
//! of the overwritten export that routes PeerParty-handled hosts (local/LAN/loopback and
//! DNS-redirected stand-in services) directly through PeerParty's clean initial trampoline
//! while chaining all other hosts through the third-party module untouched.

use std::collections::HashSet;
use std::net::{Ipv4Addr, Ipv6Addr};

use peerparty_core::fwd;
use peerparty_core::sync::traced::Mutex;

use crate::sys::detour::{DetourSlot, RewrapSlot};
use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::sys::pe::Export;
use crate::sys::read;

type WinHttpConnect = unsafe extern "system" fn(usize, *const u16, u16, u32) -> usize;
type WinHttpOpenRequest = unsafe extern "system" fn(
    usize,
    *const u16,
    *const u16,
    *const u16,
    *const u16,
    *const *const u16,
    u32,
) -> usize;
type WinHttpSendRequest = unsafe extern "system" fn(
    usize,
    *const u16,
    u32,
    *const core::ffi::c_void,
    u32,
    u32,
    usize,
) -> i32;
type WinHttpCloseHandle = unsafe extern "system" fn(usize) -> i32;

struct WinHttpGuardHooks {
    connect: RewrapSlot<WinHttpConnect>,
    open_request: RewrapSlot<WinHttpOpenRequest>,
    send_request: RewrapSlot<WinHttpSendRequest>,
    close_handle: DetourSlot<WinHttpCloseHandle>,
}

impl WinHttpGuardHooks {
    const fn new() -> Self {
        Self {
            connect: RewrapSlot::new(),
            open_request: RewrapSlot::new(),
            send_request: RewrapSlot::new(),
            close_handle: DetourSlot::new(),
        }
    }
}

struct HandleState {
    /// Active `WinHttpConnect` handles targeting PeerParty-handled or local hosts.
    conns: Mutex<HashSet<usize>>,
    /// Active `WinHttpOpenRequest` handles opened on a handle in `conns`.
    reqs: Mutex<HashSet<usize>>,
}

impl HandleState {
    fn new() -> Self {
        Self {
            conns: Mutex::new("winhttp_guard.conns", HashSet::new()),
            reqs: Mutex::new("winhttp_guard.reqs", HashSet::new()),
        }
    }
}

static HOOKS: WinHttpGuardHooks = WinHttpGuardHooks::new();
static HANDLES: std::sync::LazyLock<HandleState> = std::sync::LazyLock::new(HandleState::new);

const MAX_TRACKED_HANDLES: usize = 4096;

fn note_handle(set: &Mutex<HashSet<usize>>, label: &'static str, handle: usize, peerparty: bool) {
    if handle == 0 {
        return;
    }
    let mut guard = lock_ordered(set, LockLevel::Net, label);
    if peerparty {
        if guard.len() < MAX_TRACKED_HANDLES {
            guard.insert(handle);
        }
    } else {
        guard.remove(&handle);
    }
}

fn is_pp_handle(set: &Mutex<HashSet<usize>>, label: &'static str, handle: usize) -> bool {
    if handle == 0 {
        return false;
    }
    lock_ordered(set, LockLevel::Net, label).contains(&handle)
}

fn forget_handle(handle: usize) {
    if handle == 0 {
        return;
    }
    lock_ordered(&HANDLES.conns, LockLevel::Net, "winhttp_guard.conns").remove(&handle);
    lock_ordered(&HANDLES.reqs, LockLevel::Net, "winhttp_guard.reqs").remove(&handle);
}

/// Whether `host` is a local, LAN, stand-in, or PeerParty-redirected service host that
/// should bypass third-party WinHTTP blockers.
pub(crate) fn is_peerparty_host(host: &str) -> bool {
    let trimmed = host.trim().trim_end_matches('.');
    if trimmed.is_empty() {
        return false;
    }
    let bare = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(trimmed);
    let ip_bare = bare.split('%').next().unwrap_or(bare);
    if bare.eq_ignore_ascii_case("localhost") {
        return true;
    }
    if let Ok(v4) = bare.parse::<Ipv4Addr>() {
        return v4.is_loopback()
            || v4.is_private()
            || v4.is_link_local()
            || v4.is_unspecified()
            || fwd::is_routable(v4);
    }
    if let Ok(v6) = ip_bare.parse::<Ipv6Addr>() {
        return v6.is_loopback()
            || v6.is_unique_local()
            || v6.is_unicast_link_local()
            || v6.is_unspecified()
            || v6.to_ipv4_mapped().is_some_and(|v4| {
                v4.is_loopback() || v4.is_private() || v4.is_link_local() || fwd::is_routable(v4)
            });
    }
    crate::net::dns::is_redirected(bare)
}

/// Arms lightweight inner hooks on `winhttp.dll` (called last in `attach_winhttp` so the
/// clean `inner` trampoline still invokes PeerParty's own WinHTTP tracing/learning hooks).
pub(crate) fn attach(exports: &[Export]) -> usize {
    let mut n = 0;
    n += crate::sys::detour::hook_one(exports, "winhttp-guard", "WinHttpConnect", |addr| {
        // SAFETY: `addr` is the `WinHttpConnect` export from `winhttp.dll`.
        let target: WinHttpConnect = unsafe { std::mem::transmute(addr) };
        HOOKS.connect.arm(
            target,
            detour_connect_inner,
            "winhttp-guard",
            "WinHttpConnect",
        )
    });
    n += crate::sys::detour::hook_one(exports, "winhttp-guard", "WinHttpOpenRequest", |addr| {
        // SAFETY: `addr` is the `WinHttpOpenRequest` export from `winhttp.dll`.
        let target: WinHttpOpenRequest = unsafe { std::mem::transmute(addr) };
        HOOKS.open_request.arm(
            target,
            detour_open_request_inner,
            "winhttp-guard",
            "WinHttpOpenRequest",
        )
    });
    n += crate::sys::detour::hook_one(exports, "winhttp-guard", "WinHttpSendRequest", |addr| {
        // SAFETY: `addr` is the `WinHttpSendRequest` export from `winhttp.dll`.
        let target: WinHttpSendRequest = unsafe { std::mem::transmute(addr) };
        HOOKS.send_request.arm(
            target,
            detour_send_request_inner,
            "winhttp-guard",
            "WinHttpSendRequest",
        )
    });
    n += crate::sys::detour::hook_one(exports, "winhttp-guard", "WinHttpCloseHandle", |addr| {
        // SAFETY: `addr` is the `WinHttpCloseHandle` export from `winhttp.dll`.
        let target: WinHttpCloseHandle = unsafe { std::mem::transmute(addr) };
        HOOKS.close_handle.arm(
            target,
            detour_close_handle,
            "winhttp-guard",
            "WinHttpCloseHandle",
        )
    });
    n
}

/// Re-wraps any WinHTTP export whose prologue was overwritten by a later module.
pub(crate) fn rewrap_patched() -> usize {
    let mut n = 0;
    n += usize::from(HOOKS.connect.rewrap_if_overwritten(
        detour_connect_outer,
        "winhttp-guard",
        "WinHttpConnect",
    ));
    n += usize::from(HOOKS.open_request.rewrap_if_overwritten(
        detour_open_request_outer,
        "winhttp-guard",
        "WinHttpOpenRequest",
    ));
    n += usize::from(HOOKS.send_request.rewrap_if_overwritten(
        detour_send_request_outer,
        "winhttp-guard",
        "WinHttpSendRequest",
    ));
    n
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_connect_inner(
        session: usize,
        server_name: *const u16,
        port: u16,
        reserved: u32,
    ) -> usize {
        let pp = !server_name.is_null()
            && read::wstr(server_name as usize).is_some_and(|h| is_peerparty_host(&h));
        // SAFETY: Forwarding caller-provided `WinHttpConnect` arguments to the inner trampoline.
        let h = HOOKS
            .connect
            .call_real(0, |real| unsafe { real.call(session, server_name, port, reserved) });
        note_handle(&HANDLES.conns, "winhttp_guard.conns", h, pp);
        h
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_connect_outer(
        session: usize,
        server_name: *const u16,
        port: u16,
        reserved: u32,
    ) -> usize {
        let pp = !server_name.is_null()
            && read::wstr(server_name as usize).is_some_and(|h| is_peerparty_host(&h));
        let h = if pp {
            // SAFETY: Bypassing third-party patch for PeerParty-handled host via clean trampoline.
            HOOKS
                .connect
                .call_real(0, |real| unsafe { real.call(session, server_name, port, reserved) })
        } else {
            // SAFETY: Chaining non-PeerParty host through the third-party WinHTTP hook.
            HOOKS
                .connect
                .call_chained(0, |next| unsafe { next.call(session, server_name, port, reserved) })
        };
        note_handle(&HANDLES.conns, "winhttp_guard.conns", h, pp);
        h
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_open_request_inner(
        connect: usize,
        verb: *const u16,
        object_name: *const u16,
        version: *const u16,
        referrer: *const u16,
        accept_types: *const *const u16,
        flags: u32,
    ) -> usize {
        let pp = is_pp_handle(&HANDLES.conns, "winhttp_guard.conns", connect);
        // SAFETY: Forwarding caller-provided `WinHttpOpenRequest` arguments to the inner trampoline.
        let h = HOOKS.open_request.call_real(0, |real| unsafe {
            real.call(connect, verb, object_name, version, referrer, accept_types, flags)
        });
        note_handle(&HANDLES.reqs, "winhttp_guard.reqs", h, pp);
        h
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_open_request_outer(
        connect: usize,
        verb: *const u16,
        object_name: *const u16,
        version: *const u16,
        referrer: *const u16,
        accept_types: *const *const u16,
        flags: u32,
    ) -> usize {
        let pp = is_pp_handle(&HANDLES.conns, "winhttp_guard.conns", connect);
        let h = if pp {
            // SAFETY: Bypassing third-party patch for a PeerParty connection handle.
            HOOKS.open_request.call_real(0, |real| unsafe {
                real.call(connect, verb, object_name, version, referrer, accept_types, flags)
            })
        } else {
            // SAFETY: Chaining non-PeerParty connection through the third-party hook.
            HOOKS.open_request.call_chained(0, |next| unsafe {
                next.call(connect, verb, object_name, version, referrer, accept_types, flags)
            })
        };
        note_handle(&HANDLES.reqs, "winhttp_guard.reqs", h, pp);
        h
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_send_request_inner(
        request: usize,
        headers: *const u16,
        headers_len: u32,
        optional: *const core::ffi::c_void,
        optional_len: u32,
        total_len: u32,
        context: usize,
    ) -> i32 {
        // SAFETY: Forwarding caller-provided `WinHttpSendRequest` arguments to the inner trampoline.
        HOOKS.send_request.call_real(0, |real| unsafe {
            real.call(
                request,
                headers,
                headers_len,
                optional,
                optional_len,
                total_len,
                context,
            )
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_send_request_outer(
        request: usize,
        headers: *const u16,
        headers_len: u32,
        optional: *const core::ffi::c_void,
        optional_len: u32,
        total_len: u32,
        context: usize,
    ) -> i32 {
        if is_pp_handle(&HANDLES.reqs, "winhttp_guard.reqs", request) {
            // SAFETY: Bypassing third-party patch for a PeerParty request handle.
            HOOKS.send_request.call_real(0, |real| unsafe {
                real.call(
                    request,
                    headers,
                    headers_len,
                    optional,
                    optional_len,
                    total_len,
                    context,
                )
            })
        } else {
            // SAFETY: Chaining non-PeerParty request through the third-party hook.
            HOOKS.send_request.call_chained(0, |next| unsafe {
                next.call(
                    request,
                    headers,
                    headers_len,
                    optional,
                    optional_len,
                    total_len,
                    context,
                )
            })
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_close_handle(handle: usize) -> i32 {
        forget_handle(handle);
        // SAFETY: Forwarding `WinHttpCloseHandle` to the real export.
        HOOKS.close_handle.call_or(0, |real| unsafe { real.call(handle) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_local_and_private_hosts() {
        assert!(is_peerparty_host("localhost"));
        assert!(is_peerparty_host("LOCALHOST."));
        assert!(is_peerparty_host("127.0.0.1"));
        assert!(is_peerparty_host("[::1]"));
        assert!(is_peerparty_host("[fe80::1%12]"));
        assert!(is_peerparty_host("fe80::1%12"));
        assert!(is_peerparty_host("192.168.1.50"));
        assert!(is_peerparty_host("198.18.0.1"));
        assert!(!is_peerparty_host(""));
        assert!(!is_peerparty_host("example.invalid"));
        assert!(!is_peerparty_host("8.8.8.8"));
    }

    #[test]
    fn tracks_and_forgets_handles() {
        note_handle(&HANDLES.conns, "winhttp_guard.conns", 0x1001, true);
        assert!(is_pp_handle(&HANDLES.conns, "winhttp_guard.conns", 0x1001));
        note_handle(&HANDLES.reqs, "winhttp_guard.reqs", 0x2001, true);
        assert!(is_pp_handle(&HANDLES.reqs, "winhttp_guard.reqs", 0x2001));
        note_handle(&HANDLES.conns, "winhttp_guard.conns", 0x1001, false);
        assert!(!is_pp_handle(&HANDLES.conns, "winhttp_guard.conns", 0x1001));
        forget_handle(0x2001);
        assert!(!is_pp_handle(&HANDLES.reqs, "winhttp_guard.reqs", 0x2001));
    }
}
