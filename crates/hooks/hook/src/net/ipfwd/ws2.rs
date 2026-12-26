use peerparty_core::fwd;

use super::addr::{
    ADDR_MAX, broadcast_target, connect_target, fix_accepted_peer, fix_from, fix_peer_name,
    is_datagram, parse, rewritten, udp_target,
};
use super::hooks::{Completion, HOOKS, INVALID_SOCKET, WSA_IO_PENDING};
use super::pending::{PENDING, Pending, completion_shim, ov_event};
use super::state::STATE;
use crate::log;
use crate::sys::win::LastErrorGuard;

#[repr(C)]
pub(super) struct WsaBuf {
    pub(super) len: u32,
    pub(super) buf: *const u8,
}

/// Gathers up to `max` bytes from a WSABUF array before an overlapped send can hand
/// the buffers back to the game's completion thread.
///
/// # Safety
/// If `bufs` is non-null and `1 <= count <= 64`, `bufs` must point to `count` readable `WsaBuf` entries whose non-null `buf` pointers are readable for `len` bytes.
pub(super) unsafe fn gather_wsabufs(bufs: *const u8, count: u32, max: usize) -> Option<Vec<u8>> {
    // SAFETY: Caller guarantees `bufs` and its referenced buffers satisfy `gather_wsabufs_any`'s contract.
    let out = unsafe { gather_wsabufs_any(bufs, count, max) }?;
    (!out.is_empty()).then_some(out)
}

/// Like `gather_wsabufs`, but also allows a 0-byte datagram.
///
/// # Safety
/// If `bufs` is non-null and `1 <= count <= 64`, `bufs` must point to `count` readable `WsaBuf` entries whose non-null `buf` pointers are readable for `len` bytes.
pub(super) unsafe fn gather_wsabufs_any(
    bufs: *const u8,
    count: u32,
    max: usize,
) -> Option<Vec<u8>> {
    if bufs.is_null() || count == 0 || count > 64 {
        return None;
    }
    let mut total = 0usize;
    for i in 0..count as usize {
        // SAFETY: Caller guarantees `bufs` points to `count` readable `WsaBuf` entries.
        let b = unsafe { std::ptr::read_unaligned(bufs.cast::<WsaBuf>().add(i)) };
        total = total.checked_add(b.len as usize)?;
        if total > max {
            return None;
        }
    }
    let mut out = Vec::with_capacity(total);
    for i in 0..count as usize {
        // SAFETY: Caller guarantees `bufs` points to `count` readable `WsaBuf` entries.
        let b = unsafe { std::ptr::read_unaligned(bufs.cast::<WsaBuf>().add(i)) };
        if b.len == 0 {
            continue;
        }
        if b.buf.is_null() {
            return None;
        }
        // SAFETY: Checked `b.buf` is non-null and caller guarantees it is readable for `b.len` bytes.
        out.extend_from_slice(unsafe { std::slice::from_raw_parts(b.buf, b.len as usize) });
    }
    Some(out)
}

/// Total byte length of a WSABUF array without copying its contents.
///
/// # Safety
/// If `bufs` is non-null and `count > 0`, `bufs` must point to at least `count.min(1024)` readable `WsaBuf` entries.
pub(super) unsafe fn wsabufs_total_len(bufs: *const u8, count: u32) -> u32 {
    if bufs.is_null() || count == 0 {
        return 0;
    }
    let mut total = 0u32;
    for i in 0..(count as usize).min(1024) {
        // SAFETY: Caller guarantees `bufs` points to at least `count.min(1024)` readable `WsaBuf` entries.
        let b = unsafe { std::ptr::read_unaligned(bufs.cast::<WsaBuf>().add(i)) };
        total = total.saturating_add(b.len);
    }
    total
}

pub(super) enum UdpSendKind {
    Sync {
        len: i32,
    },
    Wsa {
        sent: *mut u32,
        ov: *mut u8,
        done: *mut u8,
        bufs: *const u8,
        count: u32,
    },
}

/// Resolves whether UDP socket `s` belongs to PeerParty itself.
///
/// MUST be inlined directly into the top-level `#[inline(never)]` WinSock detours
/// (`detour_sendto`, `detour_wsasendto`, `detour_sendmsg`) so `caller_is_peerparty()`
/// inspects the detour's immediate caller rather than an intermediate hook helper frame.
#[inline(always)]
pub(super) fn resolve_udp_own_in_detour(s: usize, to: *const u8) -> bool {
    if !crate::net::vlan::active() || crate::net::vlan::bypassed() || to.is_null() {
        return false;
    }
    match crate::net::vlan::own_socket_cached(s) {
        Some(own) => own,
        None => {
            let own =
                !crate::net::vlan::is_tracked_socket(s) && crate::net::vlan::caller_is_peerparty();
            crate::net::vlan::note_socket_owner(s, own);
            own
        }
    }
}

pub(super) struct UdpSend {
    pub(super) socket: usize,
    pub(super) to: *const u8,
    pub(super) len: i32,
    pub(super) own_udp: bool,
    pub(super) kind: UdpSendKind,
}

/// Shared UDP VLAN/forwarder/broadcast dispatch for `WSASendMsg`, `sendto`, and `WSASendTo`.
///
/// # Safety
/// `send.socket` must be a valid Winsock socket handle; `send.to` (when non-null with `send.len >= 16`) must be readable for `send.len.min(28)` bytes; `UdpSendKind::Wsa` pointers must be valid for the duration of the call.
pub(super) unsafe fn dispatch_udp_send(
    send: UdpSend,
    gather: impl Fn(usize, bool) -> Option<Vec<u8>>,
    send_to: impl Fn(*const u8, i32, *mut u32, *mut u8, *mut u8) -> i32,
    send_orig: impl FnOnce() -> i32,
) -> i32 {
    let UdpSend {
        socket: s,
        to,
        len,
        own_udp,
        kind,
    } = send;
    let (wsa_sent, wsa_ov, wsa_done) = match kind {
        UdpSendKind::Sync { .. } => (
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        ),
        UdpSendKind::Wsa { sent, ov, done, .. } => (sent, ov, done),
    };
    if !own_udp && crate::net::vlan::active() && !crate::net::vlan::bypassed() && !to.is_null() {
        // SAFETY: Caller guarantees `s`, `to`, and `len` are valid Winsock send parameters.
        match unsafe { crate::net::vlan::plan_udp_send(s, to, len) } {
            crate::net::vlan::UdpSendAction::Pass => {}
            crate::net::vlan::UdpSendAction::Refuse(err) => {
                // SAFETY: `WSASetLastError` sets the calling thread's Winsock error code.
                unsafe { windows_sys::Win32::Networking::WinSock::WSASetLastError(err) };
                return -1;
            }
            crate::net::vlan::UdpSendAction::Rewrite(buf) => {
                return send_to(buf.as_ptr(), len.min(ADDR_MAX), wsa_sent, wsa_ov, wsa_done);
            }
            crate::net::vlan::UdpSendAction::FanOut {
                targets,
                v6,
                local_port,
                dest,
            } => {
                let need_payload = STATE.fwd().is_some_and(|f| f.has_relay_peers());
                let payload = if need_payload {
                    gather(fwd::MAX_BROADCAST_PAYLOAD, false)
                } else {
                    None
                };
                if let Some(f) = STATE.fwd()
                    && f.has_relay_peers()
                    && let Some(p) = &payload
                {
                    f.relay_broadcast(local_port, dest, p);
                }
                match kind {
                    UdpSendKind::Sync { len: sync_len } => {
                        let mut sent = sync_len;
                        for t in targets {
                            // SAFETY: `plan_udp_send` parsed `to` for `len.min(28)` bytes matching `v6`.
                            let buf = unsafe { rewritten(to, len, t, v6) };
                            let r = send_to(
                                buf.as_ptr(),
                                len.min(ADDR_MAX),
                                std::ptr::null_mut(),
                                std::ptr::null_mut(),
                                std::ptr::null_mut(),
                            );
                            if r >= 0 {
                                sent = r;
                            }
                        }
                        return sent;
                    }
                    UdpSendKind::Wsa {
                        sent,
                        ov,
                        done,
                        bufs,
                        count,
                    } => {
                        let mut last_rc = 0;
                        let mut dummy_sent = 0u32;
                        for (i, t) in targets.iter().enumerate() {
                            // SAFETY: `plan_udp_send` parsed `to` for `len.min(28)` bytes matching `v6`.
                            let buf = unsafe { rewritten(to, len, *t, v6) };
                            let (t_sent, t_ov, t_done) = if i + 1 == targets.len() {
                                (sent, ov, done)
                            } else {
                                (
                                    &mut dummy_sent as *mut u32,
                                    std::ptr::null_mut(),
                                    std::ptr::null_mut(),
                                )
                            };
                            last_rc =
                                send_to(buf.as_ptr(), len.min(ADDR_MAX), t_sent, t_ov, t_done);
                        }
                        if targets.is_empty() {
                            if (!ov.is_null() || !done.is_null())
                                && let Some(sink) = crate::net::vlan::overlapped_sink_addr()
                            {
                                // SAFETY: `plan_udp_send` parsed `to` for `len.min(28)` bytes matching `v6`.
                                let buf = unsafe { rewritten(to, len, sink, v6) };
                                return send_to(buf.as_ptr(), len.min(ADDR_MAX), sent, ov, done);
                            }
                            if !sent.is_null() {
                                // SAFETY: `sent` is non-null and caller guarantees `bufs`/`count` are valid WSABUFs.
                                unsafe { *sent = wsabufs_total_len(bufs, count) };
                            }
                        }
                        return last_rc;
                    }
                }
            }
            crate::net::vlan::UdpSendAction::ExternalVia(ext, dest, v6) => {
                if let Some(p) = gather(65_507, true) {
                    return match ext.send_to(&p, dest) {
                        Ok(n) => match kind {
                            UdpSendKind::Sync { .. } => n as i32,
                            UdpSendKind::Wsa { sent, ov, done, .. } => {
                                if (!ov.is_null() || !done.is_null())
                                    && let Some(sink) = crate::net::vlan::overlapped_sink_addr()
                                {
                                    // SAFETY: `plan_udp_send` parsed `to` for `len.min(28)` bytes matching `v6`.
                                    let buf = unsafe { rewritten(to, len, sink, v6) };
                                    return send_to(
                                        buf.as_ptr(),
                                        len.min(ADDR_MAX),
                                        sent,
                                        ov,
                                        done,
                                    );
                                }
                                if !sent.is_null() {
                                    // SAFETY: `sent` is non-null and writable for a `u32`.
                                    unsafe { *sent = n as u32 };
                                }
                                0
                            }
                        },
                        Err(e) => {
                            // SAFETY: `WSASetLastError` sets the calling thread's Winsock error code.
                            unsafe {
                                windows_sys::Win32::Networking::WinSock::WSASetLastError(
                                    e.raw_os_error().unwrap_or(10051),
                                )
                            };
                            -1
                        }
                    };
                }
            }
        }
    }
    // SAFETY: Caller guarantees `s`, `to`, and `len` are valid.
    if let Some(buf) = unsafe { udp_target(s, to, len) } {
        return send_to(buf.as_ptr(), len.min(ADDR_MAX), wsa_sent, wsa_ov, wsa_done);
    }
    match kind {
        UdpSendKind::Sync { .. } => {
            let r = send_orig();
            if r > 0 && (r as usize) <= fwd::MAX_BROADCAST_PAYLOAD {
                let _err = LastErrorGuard::new();
                // SAFETY: Caller guarantees `s`, `to`, and `len` are valid.
                if let Some((f, local, dest)) = unsafe { broadcast_target(s, to, len) }
                    && let Some(payload) = gather(r as usize, false)
                {
                    let n = (r as usize).min(payload.len());
                    f.relay_broadcast(local, dest, &payload[..n]);
                }
            }
            r
        }
        UdpSendKind::Wsa { .. } => {
            // SAFETY: Caller guarantees `s`, `to`, and `len` are valid.
            let bcast = unsafe { broadcast_target(s, to, len) }.and_then(|(f, local, dest)| {
                gather(fwd::MAX_BROADCAST_PAYLOAD, false).map(|p| (f, local, dest, p))
            });
            let r = send_orig();
            if let Some((f, local, dest, payload)) = bcast {
                let err = LastErrorGuard::new();
                if r == 0 || err.saved() == WSA_IO_PENDING as u32 {
                    f.relay_broadcast(local, dest, &payload);
                }
            }
            r
        }
    }
}

/// Outcome of deciding where a `connect` / `WSAConnect` / `ConnectEx` call should go.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum ConnectPlan {
    Pass,
    Rewrite([u8; 28]),
    Refuse(i32),
}

/// Applies virtual LAN rewriting (for game callers) and then PeerParty stand-in/virtual
/// LAN forwarding. PeerParty's own callers skip `vlan` rewriting (and mark their socket
/// as own) but still fall through to `ipfwd` so internal bridges such as the Photon
/// `wss://` proxy can dial `198.18.0.0/15` stand-ins in split-screen mode.
///
/// # Safety
/// `s` must be a valid Winsock socket handle and `name` (when non-null with `len >= 16`) must be readable for `len.min(28)` bytes.
pub(super) unsafe fn plan_connect_with(
    s: usize,
    name: *const u8,
    len: i32,
    vlan_active: bool,
    peerparty_caller: bool,
    tcp_only: bool,
    ipfwd_target: impl FnOnce() -> Option<[u8; 28]>,
) -> ConnectPlan {
    if vlan_active {
        if peerparty_caller {
            crate::net::vlan::note_own_socket(s);
        } else {
            // SAFETY: Caller guarantees `s` is a valid Winsock socket handle.
            let is_udp = !tcp_only && unsafe { is_datagram(s) };
            // SAFETY: Caller guarantees `s`, `name`, and `len` are valid.
            match unsafe { crate::net::vlan::rewrite_connect(s, name, len, is_udp) } {
                crate::net::vlan::ConnectAction::Pass => {}
                crate::net::vlan::ConnectAction::Rewrite(buf) => return ConnectPlan::Rewrite(buf),
                crate::net::vlan::ConnectAction::Refuse(err) => return ConnectPlan::Refuse(err),
            }
        }
    }
    match ipfwd_target() {
        Some(buf) => ConnectPlan::Rewrite(buf),
        None => ConnectPlan::Pass,
    }
}

/// Logs stand-in / Photon connect fallthroughs or unexpected failures while preserving
/// the thread's Winsock last error.
///
/// # Safety
/// `s` must be a valid Winsock socket handle and `name` (when non-null) must be readable for `len.min(28)` bytes.
unsafe fn log_connect_diag(
    api: &str,
    (s, name, len): (usize, *const u8, i32),
    own: bool,
    plan: &str,
    (rc, err): (i32, i32),
) {
    let failed = rc != 0 && err != 10035 && err != WSA_IO_PENDING;
    // SAFETY: Caller guarantees `name` is readable for `len.min(28)` bytes when non-null.
    if let Some((dest, v6)) = unsafe { parse(name, len) } {
        let ip = *dest.ip();
        let routable = fwd::is_routable(ip);
        let photon = crate::photon::gave(ip);
        if (routable && plan != "rewrite") || ((routable || photon) && failed) {
            // SAFETY: Caller guarantees `s` is a valid Winsock socket handle.
            let is_udp = unsafe { is_datagram(s) };
            let fwd_on = STATE.fwd().is_some();
            let show_ip = ip.is_loopback() || ip.is_private() || routable;
            let port = dest.port();
            crate::log::throttled_key(
                ("ipfwd diag", api, show_ip.then_some(ip), port, plan, err),
                4,
                |n| {
                    let shown_ip = if show_ip {
                        ip.to_string()
                    } else {
                        "<redacted>".to_string()
                    };
                    log!(
                        "ipfwd: diag {api} dest={shown_ip}:{port} v6={v6} udp={is_udp} own={own} fwd={fwd_on} plan={plan} rc={rc} wsa={err} (n={n})"
                    );
                },
            );
        }
    } else if !name.is_null() && len >= 4 && failed {
        // SAFETY: Caller guarantees `s` is a valid Winsock socket handle.
        let is_udp = unsafe { is_datagram(s) };
        // SAFETY: Checked `name` is non-null and `len >= 4`.
        let b = unsafe { std::slice::from_raw_parts(name, (len as usize).min(28)) };
        let family = u16::from_le_bytes([b[0], b[1]]);
        let port = u16::from_be_bytes([b[2], b[3]]);
        crate::log::throttled_key(
            ("ipfwd diag-unparsed", api, family, len, port, err),
            4,
            |n| {
                log!(
                    "ipfwd: diag {api} unparsed fam={family} len={len} port={port} udp={is_udp} own={own} rc={rc} wsa={err} (n={n})"
                );
            },
        );
    }
    if rc != 0 {
        // SAFETY: `WSASetLastError` restores the calling thread's Winsock error code.
        unsafe { windows_sys::Win32::Networking::WinSock::WSASetLastError(err) };
    }
}

thread_local! {
    /// Set while an outer cooperative `connect`/`WSAConnect` detour is chaining into a
    /// third-party patch so PeerParty's inner detour passes through without double-running.
    static IN_CONNECT_OUTER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether `name` targets a local, LAN, link-local, or PeerParty stand-in address that
/// should bypass third-party Winsock connect blockers.
///
/// # Safety
/// `name` (when non-null with `len >= 16`) must be readable for `len.min(28)` bytes.
unsafe fn is_local_or_lan_dest(name: *const u8, len: i32) -> bool {
    // SAFETY: Caller guarantees `name` is readable for `len.min(28)` bytes when non-null.
    if let Some((dest, _)) = unsafe { parse(name, len) } {
        let ip = *dest.ip();
        return ip.is_loopback()
            || ip.is_private()
            || ip.is_link_local()
            || ip.is_unspecified()
            || fwd::is_routable(ip)
            || crate::photon::gave(ip);
    }
    if !name.is_null() && len >= 24 {
        // SAFETY: Checked `name` is non-null and `len >= 24` for a `SOCKADDR_IN6` header+addr.
        let b = unsafe { std::slice::from_raw_parts(name, 24) };
        let family = u16::from_le_bytes([b[0], b[1]]);
        if family == 23 {
            let mut octets = [0u8; 16];
            octets.copy_from_slice(&b[8..24]);
            let v6 = std::net::Ipv6Addr::from(octets);
            return v6.is_loopback()
                || v6.is_unique_local()
                || v6.is_unicast_link_local()
                || v6.is_unspecified();
        }
    }
    false
}

crate::sys::ffi::ffi_fn! {
    #[inline(never)]
    pub(super) unsafe extern "system" fn detour_connect(s: usize, name: *const u8, len: i32) -> i32 {
        let Some(real) = HOOKS.connect.get() else {
            return -1;
        };
        if IN_CONNECT_OUTER.with(|f| f.get()) {
            // SAFETY: Inner pass-through while outer detour chains through a third-party hook.
            return unsafe { real.call(s, name, len) };
        }
        let vlan_active = crate::net::vlan::active();
        let own = vlan_active && crate::net::vlan::caller_is_peerparty();
        // SAFETY: Forwarding the caller's socket and address buffer from `connect`.
        let (plan_tag, rc, err) = match unsafe {
            plan_connect_with(s, name, len, vlan_active, own, false, || connect_target(s, name, len))
        } {
            ConnectPlan::Pass => {
                // SAFETY: Forwarding original `connect` arguments to the hooked real function.
                let rc = unsafe { real.call(s, name, len) };
                let err = if rc != 0 {
                    // SAFETY: `WSAGetLastError` reads the calling thread's Winsock error code.
                    unsafe { windows_sys::Win32::Networking::WinSock::WSAGetLastError() }
                } else {
                    0
                };
                ("pass", rc, err)
            }
            ConnectPlan::Rewrite(buf) => {
                // SAFETY: `buf` is a 28-byte local sockaddr and length is clamped to `ADDR_MAX`.
                let rc = unsafe { real.call(s, buf.as_ptr(), len.min(ADDR_MAX)) };
                let err = if rc != 0 {
                    // SAFETY: `WSAGetLastError` reads the calling thread's Winsock error code.
                    unsafe { windows_sys::Win32::Networking::WinSock::WSAGetLastError() }
                } else {
                    0
                };
                ("rewrite", rc, err)
            }
            ConnectPlan::Refuse(err) => ("refuse", -1, err),
        };
        // SAFETY: `s`, `name`, and `len` are the caller's `connect` arguments.
        unsafe { log_connect_diag("connect", (s, name, len), own, plan_tag, (rc, err)) };
        rc
    }
}

crate::sys::ffi::ffi_fn! {
    #[inline(never)]
    pub(super) unsafe extern "system" fn detour_connect_outer(
        s: usize,
        name: *const u8,
        len: i32,
    ) -> i32 {
        let Some(real) = HOOKS.connect.get() else {
            return -1;
        };
        if IN_CONNECT_OUTER.with(|f| f.get()) {
            // SAFETY: Pass-through if a third-party hook re-enters the exported `connect`.
            return unsafe { real.call(s, name, len) };
        }
        let vlan_active = crate::net::vlan::active();
        let pp_caller = crate::net::vlan::caller_is_peerparty();
        let own = vlan_active && pp_caller;
        // SAFETY: Forwarding the caller's socket and address buffer from `connect`.
        let (plan_tag, rc, err) = match unsafe {
            plan_connect_with(s, name, len, vlan_active, own, false, || connect_target(s, name, len))
        } {
            ConnectPlan::Pass => {
                // SAFETY: `name` and `len` are the caller's `connect` arguments.
                let bypass = pp_caller || unsafe { is_local_or_lan_dest(name, len) };
                let rc = if bypass {
                    // SAFETY: Local/LAN/PeerParty connect bypasses third-party patch via clean trampoline.
                    unsafe { real.call(s, name, len) }
                } else {
                    crate::sys::detour::with_reentry_guard(&IN_CONNECT_OUTER, || {
                        // SAFETY: External connect chains through the third-party hook.
                        HOOKS.connect.call_chained(-1, |next| unsafe { next.call(s, name, len) })
                    })
                };
                let err = if rc != 0 {
                    // SAFETY: `WSAGetLastError` reads the calling thread's Winsock error code.
                    unsafe { windows_sys::Win32::Networking::WinSock::WSAGetLastError() }
                } else {
                    0
                };
                ("pass", rc, err)
            }
            ConnectPlan::Rewrite(buf) => {
                // SAFETY: Rewritten PeerParty target bypasses third-party patch via clean trampoline.
                let rc = unsafe { real.call(s, buf.as_ptr(), len.min(ADDR_MAX)) };
                let err = if rc != 0 {
                    // SAFETY: `WSAGetLastError` reads the calling thread's Winsock error code.
                    unsafe { windows_sys::Win32::Networking::WinSock::WSAGetLastError() }
                } else {
                    0
                };
                ("rewrite", rc, err)
            }
            ConnectPlan::Refuse(err) => ("refuse", -1, err),
        };
        // SAFETY: `s`, `name`, and `len` are the caller's `connect` arguments.
        unsafe { log_connect_diag("connect", (s, name, len), own, plan_tag, (rc, err)) };
        rc
    }
}

crate::sys::ffi::ffi_fn! {
    #[inline(never)]
    pub(super) unsafe extern "system" fn detour_wsaconnect(
        s: usize,
        name: *const u8,
        len: i32,
        caller: *mut u8,
        callee: *mut u8,
        sqos: *mut u8,
        gqos: *mut u8,
    ) -> i32 {
        let Some(real) = HOOKS.wsaconnect.get() else {
            return -1;
        };
        if IN_CONNECT_OUTER.with(|f| f.get()) {
            // SAFETY: Inner pass-through while outer detour chains through a third-party hook.
            return unsafe { real.call(s, name, len, caller, callee, sqos, gqos) };
        }
        let vlan_active = crate::net::vlan::active();
        let own = vlan_active && crate::net::vlan::caller_is_peerparty();
        // SAFETY: Forwarding the caller's socket and address buffer from `WSAConnect`.
        let (plan_tag, rc, err) = match unsafe {
            plan_connect_with(s, name, len, vlan_active, own, false, || connect_target(s, name, len))
        } {
            ConnectPlan::Pass => {
                // SAFETY: Forwarding original `WSAConnect` arguments to the hooked real function.
                let rc = unsafe { real.call(s, name, len, caller, callee, sqos, gqos) };
                let err = if rc != 0 {
                    // SAFETY: `WSAGetLastError` reads the calling thread's Winsock error code.
                    unsafe { windows_sys::Win32::Networking::WinSock::WSAGetLastError() }
                } else {
                    0
                };
                ("pass", rc, err)
            }
            ConnectPlan::Rewrite(buf) => {
                // SAFETY: `buf` is a 28-byte local sockaddr and length is clamped to `ADDR_MAX`.
                let rc = unsafe {
                    real.call(s, buf.as_ptr(), len.min(ADDR_MAX), caller, callee, sqos, gqos)
                };
                let err = if rc != 0 {
                    // SAFETY: `WSAGetLastError` reads the calling thread's Winsock error code.
                    unsafe { windows_sys::Win32::Networking::WinSock::WSAGetLastError() }
                } else {
                    0
                };
                ("rewrite", rc, err)
            }
            ConnectPlan::Refuse(err) => ("refuse", -1, err),
        };
        // SAFETY: `s`, `name`, and `len` are the caller's `WSAConnect` arguments.
        unsafe { log_connect_diag("WSAConnect", (s, name, len), own, plan_tag, (rc, err)) };
        rc
    }
}

crate::sys::ffi::ffi_fn! {
    #[inline(never)]
    pub(super) unsafe extern "system" fn detour_wsaconnect_outer(
        s: usize,
        name: *const u8,
        len: i32,
        caller: *mut u8,
        callee: *mut u8,
        sqos: *mut u8,
        gqos: *mut u8,
    ) -> i32 {
        let Some(real) = HOOKS.wsaconnect.get() else {
            return -1;
        };
        if IN_CONNECT_OUTER.with(|f| f.get()) {
            // SAFETY: Pass-through if a third-party hook re-enters the exported `WSAConnect`.
            return unsafe { real.call(s, name, len, caller, callee, sqos, gqos) };
        }
        let vlan_active = crate::net::vlan::active();
        let pp_caller = crate::net::vlan::caller_is_peerparty();
        let own = vlan_active && pp_caller;
        // SAFETY: Forwarding the caller's socket and address buffer from `WSAConnect`.
        let (plan_tag, rc, err) = match unsafe {
            plan_connect_with(s, name, len, vlan_active, own, false, || connect_target(s, name, len))
        } {
            ConnectPlan::Pass => {
                // SAFETY: `name` and `len` are the caller's `WSAConnect` arguments.
                let bypass = pp_caller || unsafe { is_local_or_lan_dest(name, len) };
                let rc = if bypass {
                    // SAFETY: Local/LAN/PeerParty WSAConnect bypasses third-party patch via clean trampoline.
                    unsafe { real.call(s, name, len, caller, callee, sqos, gqos) }
                } else {
                    crate::sys::detour::with_reentry_guard(&IN_CONNECT_OUTER, || {
                        // SAFETY: External WSAConnect chains through the third-party hook.
                        HOOKS.wsaconnect.call_chained(-1, |next| unsafe {
                            next.call(s, name, len, caller, callee, sqos, gqos)
                        })
                    })
                };
                let err = if rc != 0 {
                    // SAFETY: `WSAGetLastError` reads the calling thread's Winsock error code.
                    unsafe { windows_sys::Win32::Networking::WinSock::WSAGetLastError() }
                } else {
                    0
                };
                ("pass", rc, err)
            }
            ConnectPlan::Rewrite(buf) => {
                // SAFETY: Rewritten PeerParty target bypasses third-party patch via clean trampoline.
                let rc = unsafe {
                    real.call(s, buf.as_ptr(), len.min(ADDR_MAX), caller, callee, sqos, gqos)
                };
                let err = if rc != 0 {
                    // SAFETY: `WSAGetLastError` reads the calling thread's Winsock error code.
                    unsafe { windows_sys::Win32::Networking::WinSock::WSAGetLastError() }
                } else {
                    0
                };
                ("rewrite", rc, err)
            }
            ConnectPlan::Refuse(err) => ("refuse", -1, err),
        };
        // SAFETY: `s`, `name`, and `len` are the caller's `WSAConnect` arguments.
        unsafe { log_connect_diag("WSAConnect", (s, name, len), own, plan_tag, (rc, err)) };
        rc
    }
}

crate::sys::ffi::ffi_fn! {
    #[inline(never)]
    pub(super) unsafe extern "system" fn detour_sendto(
        s: usize,
        data: *const u8,
        n: i32,
        flags: i32,
        to: *const u8,
        len: i32,
    ) -> i32 {
        let Some(real) = HOOKS.sendto.get() else {
            return -1;
        };
        let own_udp = resolve_udp_own_in_detour(s, to);
        // SAFETY: Forwarding caller's `sendto` pointers and buffer length through `dispatch_udp_send`.
        unsafe {
            dispatch_udp_send(
                UdpSend {
                    socket: s,
                    to,
                    len,
                    own_udp,
                    kind: UdpSendKind::Sync { len: n },
                },
                |max, allow_empty| {
                    if allow_empty {
                        (n >= 0 && (n as usize) <= max && (!data.is_null() || n == 0)).then(|| {
                            if n == 0 {
                                Vec::new()
                            } else {
                                std::slice::from_raw_parts(data, n as usize).to_vec()
                            }
                        })
                    } else {
                        (n > 0 && !data.is_null() && (n as usize) <= max)
                            .then(|| std::slice::from_raw_parts(data, n as usize).to_vec())
                    }
                },
                |addr, alen, _, _, _| real.call(s, data, n, flags, addr, alen),
                || real.call(s, data, n, flags, to, len),
            )
        }
    }
}

crate::sys::ffi::ffi_fn! {
    #[inline(never)]
    pub(super) unsafe extern "system" fn detour_wsasendto(
        s: usize,
        bufs: *const u8,
        count: u32,
        sent: *mut u32,
        flags: u32,
        to: *const u8,
        len: i32,
        ov: *mut u8,
        done: *mut u8,
    ) -> i32 {
        let Some(real) = HOOKS.wsasendto.get() else {
            return -1;
        };
        PENDING.overlapped_reused(ov as usize);
        let own_udp = resolve_udp_own_in_detour(s, to);
        // SAFETY: Forwarding caller's `WSASendTo` pointers and WSABUFs through `dispatch_udp_send`.
        unsafe {
            dispatch_udp_send(
                UdpSend {
                    socket: s,
                    to,
                    len,
                    own_udp,
                    kind: UdpSendKind::Wsa {
                        sent,
                        ov,
                        done,
                        bufs,
                        count,
                    },
                },
                |max, allow_empty| {
                    if allow_empty {
                        gather_wsabufs_any(bufs, count, max)
                    } else {
                        gather_wsabufs(bufs, count, max)
                    }
                },
                |addr, alen, t_sent, t_ov, t_done| {
                    real.call(s, bufs, count, t_sent, flags, addr, alen, t_ov, t_done)
                },
                || real.call(s, bufs, count, sent, flags, to, len, ov, done),
            )
        }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_recvfrom(
        s: usize,
        data: *mut u8,
        n: i32,
        flags: i32,
        from: *mut u8,
        fromlen: *mut i32,
    ) -> i32 {
        let Some(real) = HOOKS.recvfrom.get() else {
            return -1;
        };
        // SAFETY: Forwarding original `recvfrom` arguments to the hooked real function.
        let r = unsafe { real.call(s, data, n, flags, from, fromlen) };
        if r >= 0 {
            let _err = LastErrorGuard::new();
            // SAFETY: `real.call` succeeded so `from` and `fromlen` hold the peer address when non-null.
            unsafe { fix_from(s, from, fromlen) };
        }
        r
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_wsarecvfrom(
        s: usize,
        bufs: *const u8,
        count: u32,
        got: *mut u32,
        flags: *mut u32,
        from: *mut u8,
        fromlen: *mut i32,
        ov: *mut u8,
        done: *mut u8,
    ) -> i32 {
        let Some(real) = HOOKS.wsarecvfrom.get() else {
            return -1;
        };
        // Overlapped with a sender wanted: noted before the call, since another thread can
        // collect the completion before this one returns. A completion routine is swapped
        // for ours, which fixes the sender and then calls it (it runs even when the
        // receive completes at once).
        let track = !ov.is_null()
            && !from.is_null()
            && !fromlen.is_null()
            && (STATE.fwd().is_some() || crate::net::vlan::active());
        let mut routine = done;
        if track {
            // SAFETY: Checked `fromlen` is non-null.
            let cap = unsafe { *fromlen };
            let orig = (!done.is_null())
                // SAFETY: Non-null `done` is the caller's `LPWSAOVERLAPPED_COMPLETION_ROUTINE`.
                .then(|| unsafe { std::mem::transmute::<*mut u8, Completion>(done) });
            PENDING.note_pending(
                ov as usize,
                Pending {
                    socket: s,
                    from: from as usize,
                    cap,
                    routine: orig,
                    // SAFETY: `ov` is non-null and `ov_event` checks readability before reading.
                    event: unsafe { ov_event(ov) },
                },
            );
            if let Some(f) = orig {
                PENDING.insert_routine(ov as usize, f);
                routine = completion_shim as *const () as *mut u8;
            }
        } else {
            PENDING.overlapped_reused(ov as usize);
        }
        // SAFETY: Forwarding `WSARecvFrom` arguments with our optional completion routine shim.
        let r = unsafe { real.call(s, bufs, count, got, flags, from, fromlen, ov, routine) };
        let err = LastErrorGuard::new();
        // 0: it completed now and `from` is filled in (even when overlapped). For a
        // tracked overlapped call, claim `ov` from `PENDING` first so we never race with
        // an IOCP thread that already completed it and returned `from` to the game.
        if r == 0 {
            if !track || PENDING.take_pending(ov as usize).is_some() {
                // SAFETY: `from` and `fromlen` hold the completed `WSARecvFrom` sender address.
                unsafe { fix_from(s, from, fromlen) };
            }
        } else if track && err.saved() != WSA_IO_PENDING as u32 {
            // Failed at once: nothing completes later and no routine runs for it.
            PENDING.take_pending(ov as usize);
            if routine != done {
                PENDING.take_routine(ov as usize);
            }
        }
        r
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_accept(
        s: usize,
        addr: *mut u8,
        addrlen: *mut i32,
    ) -> usize {
        let Some(real) = HOOKS.accept.get() else {
            return INVALID_SOCKET;
        };
        // SAFETY: Forwarding original `accept` arguments to the hooked real function.
        let r = unsafe { real.call(s, addr, addrlen) };
        if r != INVALID_SOCKET {
            let _err = LastErrorGuard::new();
            // SAFETY: `real.call` succeeded so `addr` and `addrlen` hold the accepted peer address when non-null.
            unsafe { fix_accepted_peer(r, addr, addrlen) };
        }
        r
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_wsaaccept(
        s: usize,
        addr: *mut u8,
        addrlen: *mut i32,
        cond: *const u8,
        data: usize,
    ) -> usize {
        let Some(real) = HOOKS.wsaaccept.get() else {
            return INVALID_SOCKET;
        };
        // SAFETY: Forwarding original `WSAAccept` arguments to the hooked real function.
        let r = unsafe { real.call(s, addr, addrlen, cond, data) };
        if r != INVALID_SOCKET {
            let _err = LastErrorGuard::new();
            // SAFETY: `real.call` succeeded so `addr` and `addrlen` hold the accepted peer address when non-null.
            unsafe { fix_accepted_peer(r, addr, addrlen) };
        }
        r
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_getpeername(
        s: usize,
        name: *mut u8,
        namelen: *mut i32,
    ) -> i32 {
        let Some(real) = HOOKS.getpeername.get() else {
            return -1;
        };
        // SAFETY: Forwarding original `getpeername` arguments to the hooked real function.
        let r = unsafe { real.call(s, name, namelen) };
        if r == 0 {
            let _err = LastErrorGuard::new();
            // SAFETY: `real.call` succeeded so `name` and `namelen` hold the peer address.
            unsafe { fix_peer_name(s, name, namelen) };
        }
        r
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_closesocket(s: usize) -> i32 {
        let Some(real) = HOOKS.closesocket.get() else {
            return -1;
        };
        // SAFETY: Forwarding original `closesocket` argument to the hooked real function.
        let rc = unsafe { real.call(s) };
        let _err = LastErrorGuard::new();
        STATE.forget_local_port(s);
        rc
    }
}
