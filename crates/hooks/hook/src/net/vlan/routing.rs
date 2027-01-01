use peerparty_core::{fwd, redact};

use super::board::{board_port_op, with_snapshot};
use super::caller::real_interfaces;
use super::ext_udp::get_or_create_ext_udp;
use super::state::HOOKS as VLAN_HOOKS;
use super::state::*;

// --- Address parsing & helpers --------------------------------------------------------

/// # Safety
/// If `sa` is non-null, it must be valid for reads of at least `len.min(28)` bytes.
pub(super) unsafe fn parse_sa(sa: *const u8, len: i32) -> Option<(SocketAddrV4, bool)> {
    if sa.is_null() || len < 16 {
        return None;
    }
    // SAFETY: Caller guarantees `sa` is valid for reads of `len.min(28)` bytes (and `len >= 16`).
    let b = unsafe { std::slice::from_raw_parts(sa, (len as usize).min(28)) };
    let &[b0, b1, b2, b3, b4, b5, b6, b7, ..] = b else {
        return None;
    };
    let port = u16::from_be_bytes([b2, b3]);
    match u16::from_le_bytes([b0, b1]) {
        AF_INET => Some((
            SocketAddrV4::new(Ipv4Addr::new(b4, b5, b6, b7), port),
            false,
        )),
        AF_INET6 => {
            let a: [u8; 16] = b.get(8..24)?.try_into().ok()?;
            let ip6 = std::net::Ipv6Addr::from(a);
            if ip6.is_unspecified() {
                Some((SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port), true))
            } else {
                ip6.to_ipv4_mapped()
                    .map(|v4| (SocketAddrV4::new(v4, port), true))
            }
        }
        _ => None,
    }
}

/// # Safety
/// `sa` must be non-null and valid for writes of at least `len.min(28)` bytes (8 for IPv4, 24/28 for IPv6).
pub(super) unsafe fn write_sa(sa: *mut u8, addr: SocketAddrV4, v6: bool, len: i32) {
    // SAFETY: Caller guarantees `sa` is valid for writes; preserves `::` for unspecified IPv6.
    unsafe { crate::net::ipfwd::addr::put_with(sa, addr, v6, len, true) };
}

/// # Safety
/// `sa` must be valid for reads of `len.min(28)` bytes and compatible with `write_sa` for `(to, v6)`.
pub(super) unsafe fn copy_with_addr(
    sa: *const u8,
    len: i32,
    to: SocketAddrV4,
    v6: bool,
) -> [u8; 28] {
    // SAFETY: Caller guarantees `sa` is readable for `len.min(28)` bytes; preserves `::` for unspecified IPv6.
    unsafe { crate::net::ipfwd::addr::rewritten_with(sa, len, to, v6, true) }
}

pub(super) fn build_sa(addr: SocketAddrV4, v6: bool) -> ([u8; 28], i32) {
    let mut buf = [0u8; 28];
    if v6 {
        buf[0..2].copy_from_slice(&AF_INET6.to_le_bytes());
        buf[2..4].copy_from_slice(&addr.port().to_be_bytes());
        if !addr.ip().is_unspecified() {
            buf[8..24].copy_from_slice(&addr.ip().to_ipv6_mapped().octets());
        }
        (buf, 28)
    } else {
        buf[0..2].copy_from_slice(&AF_INET.to_le_bytes());
        buf[2..4].copy_from_slice(&addr.port().to_be_bytes());
        buf[4..8].copy_from_slice(&addr.ip().octets());
        (buf, 16)
    }
}

/// # Safety
/// `s` must be a valid WinSock socket handle (or invalid, in which case `getsockopt` fails cleanly).
pub(super) unsafe fn is_udp_socket(s: usize) -> bool {
    // SAFETY: Caller guarantees `s` is a valid socket handle (or invalid, handled by `getsockopt`).
    unsafe { crate::net::ipfwd::addr::is_datagram(s) }
}

/// # Safety
/// `s` must be a valid WinSock socket handle.
pub(super) unsafe fn is_ipv6_only(s: usize) -> bool {
    let mut v = 0i32;
    let mut n = size_of::<i32>() as i32;
    // SAFETY: `v` is a valid writable `i32` and `n` holds its byte size.
    unsafe {
        getsockopt(
            s,
            IPPROTO_IPV6,
            IPV6_V6ONLY,
            (&mut v as *mut i32).cast(),
            &mut n,
        ) == 0
            && v != 0
    }
}

/// Gets the kernel local address of socket `s` (calling the real unhooked `getsockname`).
///
/// # Safety
/// `s` must be a valid WinSock socket handle.
pub(super) unsafe fn real_sockname(s: usize) -> Option<(SocketAddrV4, bool)> {
    let mut buf = [0u8; 28];
    let mut len = 28i32;
    let rc = match VLAN_HOOKS.getsockname.get() {
        // SAFETY: `buf` is a writable 28-byte buffer and `len` holds its size.
        Some(real) => unsafe { real.call(s, buf.as_mut_ptr(), &mut len) },
        // SAFETY: `buf` is a writable 28-byte buffer and `len` holds its size.
        None => unsafe { getsockname(s, buf.as_mut_ptr().cast::<SOCKADDR>(), &mut len) },
    };
    if rc != 0 {
        return None;
    }
    // SAFETY: `buf` contains `len` bytes written by `getsockname`.
    unsafe { parse_sa(buf.as_ptr(), len) }
}

/// # Safety
/// `s` must be a valid WinSock socket handle.
pub(super) unsafe fn real_bind_addr(s: usize, addr: SocketAddrV4, v6: bool) -> i32 {
    let (buf, len) = build_sa(addr, v6);
    match VLAN_HOOKS.bind.get() {
        // SAFETY: `buf` holds a valid `len`-byte `SOCKADDR`.
        Some(real) => unsafe { real.call(s, buf.as_ptr(), len) },
        // SAFETY: `buf` holds a valid `len`-byte `SOCKADDR`.
        None => unsafe {
            windows_sys::Win32::Networking::WinSock::bind(s, buf.as_ptr().cast::<SOCKADDR>(), len)
        },
    }
}

/// Ensures socket `s` is bound to this slot's virtual LAN backing IP (`127.100.0.<slot+1>:0`)
/// before talking to a local virtual LAN peer so the peer sees our distinct IP.
///
/// # Safety
/// `s` must be a valid WinSock socket handle.
pub(super) unsafe fn ensure_bound_vlan(
    s: usize,
    st: &State,
    is_udp: bool,
    v6: bool,
) -> Option<u16> {
    let existing = RUNTIME.sockets.read().get(&s).copied();
    match existing {
        Some(SockKind::VlanBound { port, .. }) => return Some(port),
        Some(SockKind::NativeLoopback { port, .. } | SockKind::LoopbackBound { port, .. })
            if port != 0 =>
        {
            return Some(port);
        }
        Some(SockKind::DeferredTcp { v6: dv6 }) => {
            // SAFETY: Caller guarantees `s` is a valid socket handle.
            if unsafe { real_bind_addr(s, SocketAddrV4::new(st.backing_ip, 0), dv6) } == 0 {
                // SAFETY: Caller guarantees `s` is a valid socket handle.
                let port = unsafe { real_sockname(s) }
                    .map(|(a, _)| a.port())
                    .unwrap_or(0);
                insert_socket(
                    s,
                    SockKind::VlanBound {
                        is_udp: false,
                        port,
                        v6: dv6,
                        mcast_loop: false,
                    },
                );
                return Some(port);
            }
            return None;
        }
        _ => {}
    }
    // SAFETY: Caller guarantees `s` is a valid socket handle.
    if let Some((cur, _)) = unsafe { real_sockname(s) } {
        return Some(cur.port());
    }
    // SAFETY: Caller guarantees `s` is a valid socket handle.
    if unsafe { real_bind_addr(s, SocketAddrV4::new(st.backing_ip, 0), v6) } == 0 {
        // SAFETY: Caller guarantees `s` is a valid socket handle.
        let port = unsafe { real_sockname(s) }
            .map(|(a, _)| a.port())
            .unwrap_or(0);
        insert_socket(
            s,
            SockKind::VlanBound {
                is_udp,
                port,
                v6,
                mcast_loop: false,
            },
        );
        if is_udp && port != 0 {
            board_port_op(st, true, false, port, true);
        }
        Some(port)
    } else {
        None
    }
}

/// Flushes a deferred TCP `bind(0.0.0.0:0)` with real `0.0.0.0:0` before connecting to an
/// external host (or `198.18.x.y` via `ipfwd`).
///
/// # Safety
/// `s` must be a valid WinSock socket handle.
pub(super) unsafe fn flush_deferred_tcp_external(s: usize) {
    if !matches!(
        RUNTIME.sockets.read().get(&s),
        Some(SockKind::DeferredTcp { .. })
    ) {
        return;
    }
    let deferred = {
        let mut m = RUNTIME.sockets.write();
        if let std::collections::hash_map::Entry::Occupied(e) = m.entry(s)
            && let SockKind::DeferredTcp { v6 } = *e.get()
        {
            e.remove();
            Some(v6)
        } else {
            None
        }
    };
    if let Some(v6) = deferred {
        // SAFETY: Caller guarantees `s` is a valid socket handle.
        let _ = unsafe { real_bind_addr(s, SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0), v6) };
    }
}

pub(super) fn is_real_private_lan(ip: Ipv4Addr) -> bool {
    if fwd::is_vlan_ip(ip) || fwd::is_stand_in(ip) || ip.is_loopback() || ip.is_unspecified() {
        return false;
    }
    ip.is_private() || ip.is_link_local() || (ip.octets()[0] == 100 && ip.octets()[1] & 0xC0 == 64)
}

/// Public Sessions SSRF guard: when Public Sessions is enabled, a virtual-LAN-bound socket
/// refuses unsolicited outbound traffic to real private LAN devices (`192.168.x`, etc.) or
/// arbitrary raw external IPs that were never resolved through DNS.
pub(super) fn external_allowed_in_public(ip: Ipv4Addr) -> bool {
    if crate::config::HookConfig::global().net.public != Some(true) {
        return true;
    }
    if is_real_private_lan(ip) {
        return false;
    }
    dns_resolved(ip)
}

fn slot_backing_for_vlan_ip(st: &State, ip: Ipv4Addr) -> Option<Ipv4Addr> {
    if ip == st.virtual_ip {
        return Some(st.backing_ip);
    }
    with_snapshot(st, false, |snap| {
        snap.iter()
            .find(|e| e.virtual_ip == ip)
            .map(|e| e.backing_ip)
    })
    .or_else(|| {
        with_snapshot(st, true, |snap| {
            snap.iter()
                .find(|e| e.virtual_ip == ip)
                .map(|e| e.backing_ip)
        })
    })
}

fn host_backing_for_port(st: &State, is_udp: bool, port: u16) -> Option<(usize, Ipv4Addr)> {
    with_snapshot(st, false, |snap| {
        snap.iter()
            .filter(|e| {
                if is_udp {
                    e.udp_ports.contains(&port)
                } else {
                    e.tcp_ports.contains(&port)
                }
            })
            .min_by_key(|e| e.slot)
            .map(|e| (e.slot, e.backing_ip))
    })
}

// --- Outbound / Inbound hooks shared with ipfwd.rs ------------------------------------

/// What `vlan` decided for a `connect` / `WSAConnect` / `ConnectEx` call.
pub enum ConnectAction {
    /// Leave unchanged (caller may still pass to `ipfwd` or the OS).
    Pass,
    /// Rewrite destination to this buffer (`len.min(28)`).
    Rewrite([u8; 28]),
    /// Refuse with WSA error code (e.g. Public Sessions SSRF guard).
    Refuse(i32),
}

/// Translates `connect` / `WSAConnect` / `ConnectEx` destinations for virtual LAN &
/// per-slot loopback isolation. Runs before `ipfwd` so local split-screen copies talk
/// directly over kernel loopback, while remote PeerParty peers fall through to `ipfwd`.
///
/// # Safety
/// `s` must be a valid socket handle; if `to` is non-null, it must be readable for `len.min(28)` bytes.
pub unsafe fn rewrite_connect(s: usize, to: *const u8, len: i32, is_udp: bool) -> ConnectAction {
    let Some(st) = state() else {
        return ConnectAction::Pass;
    };
    if bypassed() {
        return ConnectAction::Pass;
    }
    // SAFETY: Caller guarantees `to` (if non-null) is readable for `len.min(28)` bytes.
    let Some((dest, v6)) = (unsafe { parse_sa(to, len) }) else {
        // SAFETY: Caller guarantees `s` is a valid socket handle.
        unsafe { flush_deferred_tcp_external(s) };
        return ConnectAction::Pass;
    };
    let ip = *dest.ip();
    let port = dest.port();

    // 1. Virtual LAN address (`10.240.0.0/12`): check local `VlanBoard` first (direct
    //    kernel loopback). If not a local slot, fall through to `ipfwd` for remote peers!
    //    Photon server endpoints (UDP, TCP, `ws://`, `wss://`) must pass through to
    //    `ipfwd` because PeerParty's Photon sockets bind `0.0.0.0` (not `127.100.0.x`),
    //    and `wss://` must terminate on this process's local HTTPS server.
    if fwd::is_vlan_ip(ip) {
        if crate::photon::is_server_target(dest, is_udp) {
            // SAFETY: Caller guarantees `s` is a valid socket handle.
            unsafe { flush_deferred_tcp_external(s) };
            return ConnectAction::Pass;
        }
        mark_lan_wanted();
        let backing = slot_backing_for_vlan_ip(st, ip);
        if let Some(backing) = backing {
            // SAFETY: Caller guarantees `s` is a valid socket handle.
            unsafe { ensure_bound_vlan(s, st, is_udp, v6) };
            // SAFETY: `to` was validated by `parse_sa` above.
            let buf = unsafe { copy_with_addr(to, len, SocketAddrV4::new(backing, port), v6) };
            return ConnectAction::Rewrite(buf);
        }
        // Not a local slot: remote PeerParty peer -> flush deferred TCP as normal so
        // `ipfwd` can redirect it to its loopback stream listener.
        // SAFETY: Caller guarantees `s` is a valid socket handle.
        unsafe { flush_deferred_tcp_external(s) };
        return ConnectAction::Pass;
    }

    // 2. PeerParty `198.18.0.0/15` stand-in -> flush deferred TCP, let `ipfwd` handle.
    if fwd::is_stand_in(ip) {
        // SAFETY: Caller guarantees `s` is a valid socket handle.
        unsafe { flush_deferred_tcp_external(s) };
        return ConnectAction::Pass;
    }

    // 3. Explicit loopback (`127.0..span.x.y`):
    if ip.is_loopback() {
        if peerparty_core::own::is_held(!is_udp, port) {
            // SAFETY: Caller guarantees `s` is a valid socket handle.
            unsafe { flush_deferred_tcp_external(s) };
            return ConnectAction::Pass;
        }
        if ip == Ipv4Addr::LOCALHOST {
            // Native ephemeral `127.0.0.1:0` binds are not registered on the board, so
            // keep traffic to them native instead of misrouting to another slot's virtual
            // LAN port or this slot's namespaced loopback address.
            if has_native_loopback(is_udp, port) {
                // SAFETY: Caller guarantees `s` is a valid socket handle.
                unsafe { flush_deferred_tcp_external(s) };
                return ConnectAction::Pass;
            }
            // 3-way rule for 127.0.0.1:P:
            // (a) Own slot bound 127.0.0.1:P -> own namespaced loopback (internal IPC).
            let (own_has, host_backing) = with_snapshot(st, false, |snap| {
                let own_has = snap
                    .iter()
                    .find(|e| e.slot == st.slot as usize)
                    .is_some_and(|e| {
                        if is_udp {
                            e.loopback_udp_ports.contains(&port)
                        } else {
                            e.loopback_tcp_ports.contains(&port)
                        }
                    });
                let host_backing = if own_has {
                    None
                } else {
                    snap.iter()
                        .filter(|e| {
                            if is_udp {
                                e.udp_ports.contains(&port)
                            } else {
                                e.tcp_ports.contains(&port)
                            }
                        })
                        .min_by_key(|e| e.slot)
                        .map(|e| e.backing_ip)
                };
                (own_has, host_backing)
            });
            if own_has {
                if let Some(ns) = to_slot_loopback(ip, st.loopback_base, st.loopback_span)
                    && ns != ip
                {
                    // SAFETY: Caller guarantees `s` is a valid socket handle.
                    unsafe { flush_deferred_tcp_external(s) };
                    // SAFETY: `to` was validated by `parse_sa` above.
                    let buf = unsafe { copy_with_addr(to, len, SocketAddrV4::new(ns, port), v6) };
                    return ConnectAction::Rewrite(buf);
                }
                // SAFETY: Caller guarantees `s` is a valid socket handle.
                unsafe { flush_deferred_tcp_external(s) };
                return ConnectAction::Pass;
            }
            // (b) Another local slot (preferring Slot 0) hosts port P on virtual LAN ->
            //     bind our socket to our backing IP and route to that slot's backing IP so
            //     the host sees us with our unique virtual IP!
            if let Some(backing_ip) = host_backing {
                // SAFETY: Caller guarantees `s` is a valid socket handle.
                unsafe { ensure_bound_vlan(s, st, is_udp, v6) };
                note_aliased_peer(s, SocketAddrV4::new(backing_ip, port), ip);
                // SAFETY: `to` was validated by `parse_sa` above.
                let buf =
                    unsafe { copy_with_addr(to, len, SocketAddrV4::new(backing_ip, port), v6) };
                return ConnectAction::Rewrite(buf);
            }
            // (c) Host-PC localhost service (not owned by any slot): untouched!
            // SAFETY: Caller guarantees `s` is a valid socket handle.
            unsafe { flush_deferred_tcp_external(s) };
            return ConnectAction::Pass;
        }
        // Non-127.0.0.1 loopback (e.g. 127.0.1.x, 127.3.1.x, 127.3.2.x): always namespace
        // per slot so hardcoded loopback bridges never collide across copies!
        if let Some(ns) = to_slot_loopback(ip, st.loopback_base, st.loopback_span)
            && ns != ip
        {
            // SAFETY: Caller guarantees `s` is a valid socket handle.
            unsafe { flush_deferred_tcp_external(s) };
            // SAFETY: `to` was validated by `parse_sa` above.
            let buf = unsafe { copy_with_addr(to, len, SocketAddrV4::new(ns, port), v6) };
            return ConnectAction::Rewrite(buf);
        }
        // SAFETY: Caller guarantees `s` is a valid socket handle.
        unsafe { flush_deferred_tcp_external(s) };
        return ConnectAction::Pass;
    }

    // 4. PC's real LAN IP: if a local slot owns this port, route to it with our unique IP.
    if real_interfaces(st).0.contains(&ip) && !peerparty_core::own::is_held(!is_udp, port) {
        let host_backing = host_backing_for_port(st, is_udp, port).map(|(_, b)| b);
        if let Some(backing_ip) = host_backing {
            // SAFETY: Caller guarantees `s` is a valid socket handle.
            unsafe { ensure_bound_vlan(s, st, is_udp, v6) };
            note_aliased_peer(s, SocketAddrV4::new(backing_ip, port), ip);
            // SAFETY: `to` was validated by `parse_sa` above.
            let buf = unsafe { copy_with_addr(to, len, SocketAddrV4::new(backing_ip, port), v6) };
            return ConnectAction::Rewrite(buf);
        }
    }

    // 5. External IP: flush deferred TCP as normal `0.0.0.0:0` and pass straight to OS.
    //    If a UDP socket was already bound to `backing_ip`, proxy `connect()` through its
    //    companion external UDP socket so `send()`/`recv()` to external servers work too!
    if ip.is_unspecified() {
        // SAFETY: Caller guarantees `s` is a valid socket handle.
        unsafe { flush_deferred_tcp_external(s) };
        return ConnectAction::Pass;
    }
    let vlan_bound = match RUNTIME.sockets.read().get(&s).copied() {
        Some(SockKind::VlanBound {
            is_udp: bound_udp,
            port,
            ..
        }) => Some((bound_udp, port)),
        _ => None,
    };
    if let Some((bound_udp, local_port)) = vlan_bound {
        if !external_allowed_in_public(ip) {
            crate::log_throttled!(4, |n| {
                log!(
                    "vlan: refused external connect from virtual LAN socket while public sessions are on (n={n})"
                );
            });
            return ConnectAction::Refuse(10013); // WSAEACCES
        }
        if bound_udp
            && is_udp
            && local_port != 0
            && let Some(ext) =
                get_or_create_ext_udp(s, st.slot, SocketAddrV4::new(st.backing_ip, local_port))
            && let Some(alocal) = ext.connect_alias(dest)
        {
            crate::log::throttled_key(("vlan ext connect", &local_port), 2, |n| {
                log!(
                    "vlan: proxied connected UDP on slot {} port {local_port} via external companion (n={n})",
                    st.slot
                );
            });
            // SAFETY: `to` was validated by `parse_sa` above.
            let buf = unsafe { copy_with_addr(to, len, alocal, v6) };
            return ConnectAction::Rewrite(buf);
        }
    }
    // SAFETY: Caller guarantees `s` is a valid socket handle.
    unsafe { flush_deferred_tcp_external(s) };
    ConnectAction::Pass
}

/// What `vlan` decided for an outbound UDP send (`sendto` / `WSASendTo` / `WSASendMsg`).
pub enum UdpSendAction {
    /// Leave unchanged (caller may still check `ipfwd` or OS).
    Pass,
    /// Rewrite single destination to this buffer.
    Rewrite([u8; 28]),
    /// Fan out broadcast/multicast to these local backing targets (from socket `s`, which
    /// is now guaranteed bound to our backing IP). Also returns `local_port` so `ipfwd`
    /// can relay a copy to remote PeerParty peers!
    FanOut {
        targets: FanOutTargets,
        v6: bool,
        local_port: u16,
        dest: SocketAddrV4,
    },
    /// Socket `s` is bound to `127.100.0.k` (loopback) and sending to an external IP:
    /// send via the lazy companion external UDP socket instead!
    ExternalVia(Arc<ExtUdp>, SocketAddrV4, bool),
    /// Refuse with WSA error code.
    Refuse(i32),
}

/// Plans a virtual-LAN UDP send after the top-level WinSock detour has already verified
/// that `s` is not one of PeerParty's own sockets (`resolve_udp_own_in_detour`).
///
/// # Safety
/// `s` must be a valid socket handle; if `to` is non-null, it must be readable for `len.min(28)` bytes.
pub unsafe fn plan_udp_send(s: usize, to: *const u8, len: i32) -> UdpSendAction {
    let Some(st) = state() else {
        return UdpSendAction::Pass;
    };
    if bypassed() {
        return UdpSendAction::Pass;
    }
    // SAFETY: Caller guarantees `s` is valid and `to` (if non-null) is readable for `len.min(28)` bytes.
    unsafe { plan_udp_send_body(st, s, to, len) }
}

/// # Safety
/// `s` must be a valid socket handle; if `to` is non-null, it must be readable for `len.min(28)` bytes.
#[cfg(test)]
pub(super) unsafe fn plan_udp_send_in(
    st: &State,
    s: usize,
    to: *const u8,
    len: i32,
) -> UdpSendAction {
    if bypassed() || is_own_socket(s) {
        return UdpSendAction::Pass;
    }
    // SAFETY: Caller guarantees `s` is valid and `to` (if non-null) is readable for `len.min(28)` bytes.
    unsafe { plan_udp_send_body(st, s, to, len) }
}

/// # Safety
/// `s` must be a valid socket handle.
unsafe fn fanout_udp_send(st: &State, s: usize, dest: SocketAddrV4, v6: bool) -> UdpSendAction {
    let ip = *dest.ip();
    let port = dest.port();
    mark_lan_wanted();
    // SAFETY: Caller guarantees `s` is a valid socket handle.
    let local_port = unsafe { ensure_bound_vlan(s, st, true, v6) }.unwrap_or(0);
    let is_mcast = ip.is_multicast();
    let mcast_loop = is_mcast
        && matches!(
            RUNTIME.sockets.read().get(&s),
            Some(SockKind::VlanBound {
                mcast_loop: true,
                ..
            })
        );
    let targets = with_snapshot(st, false, |snap| {
        let mut targets = FanOutTargets::new();
        for entry in snap {
            if entry.slot == st.slot as usize && !(is_mcast && mcast_loop) {
                continue;
            }
            let wants = if is_mcast {
                entry.mcast.iter().any(|&(g, p)| g == ip && p == port)
                    || entry.udp_ports.contains(&port)
            } else {
                entry.udp_ports.contains(&port)
            };
            if wants {
                targets.push(SocketAddrV4::new(entry.backing_ip, port));
            }
        }
        targets
    });
    UdpSendAction::FanOut {
        targets,
        v6,
        local_port,
        dest,
    }
}

/// # Safety
/// `s` must be a valid socket handle; if `to` is non-null, it must be readable for `len.min(28)` bytes.
unsafe fn plan_udp_send_body(st: &State, s: usize, to: *const u8, len: i32) -> UdpSendAction {
    // SAFETY: Caller guarantees `to` (if non-null) is readable for `len.min(28)` bytes.
    let Some((dest, v6)) = (unsafe { parse_sa(to, len) }) else {
        return UdpSendAction::Pass;
    };
    let ip = *dest.ip();
    let port = dest.port();

    // 1. Global broadcast/multicast (including VLAN_BROADCAST `10.255.255.255`, which sits
    //    inside `10.240.0.0/12` so this must run before `fwd::is_vlan_ip`).
    if (ip.is_broadcast() || ip.is_multicast() || ip == VLAN_BROADCAST)
        && !fwd::is_excluded_broadcast(dest)
    {
        // SAFETY: Caller guarantees `s` is a valid socket handle.
        return unsafe { fanout_udp_send(st, s, dest, v6) };
    }

    // 2. Virtual LAN address (`10.240.0.0/12`): check local slots first; if remote (or
    //    a PeerParty Photon server endpoint), Pass to `ipfwd`.
    if fwd::is_vlan_ip(ip) {
        if crate::photon::is_server_target(dest, true) {
            return UdpSendAction::Pass;
        }
        mark_lan_wanted();
        let target = if ip == st.virtual_ip {
            Some((st.slot as usize, st.backing_ip))
        } else {
            // Do not force a cross-process board refresh on miss: remote PeerParty peers
            // are never on the local board, and the 50 ms snapshot TTL already picks up
            // newly launched local slots without serializing every remote packet on the
            // named board mutex.
            with_snapshot(st, false, |snap| {
                snap.iter()
                    .find(|e| e.virtual_ip == ip)
                    .map(|e| (e.slot, e.backing_ip))
            })
        };
        if let Some((target_slot, backing)) = target {
            // SAFETY: Caller guarantees `s` is a valid socket handle.
            unsafe { ensure_bound_vlan(s, st, true, v6) };
            if should_log_udp_route(0, target_slot, port) {
                log!(
                    "vlan: udp route slot {} -> slot {target_slot} ({ip}:{port} -> {backing}:{port})",
                    st.slot
                );
            }
            // SAFETY: `to` was validated by `parse_sa` above.
            let buf = unsafe { copy_with_addr(to, len, SocketAddrV4::new(backing, port), v6) };
            return UdpSendAction::Rewrite(buf);
        }
        return UdpSendAction::Pass;
    }

    // 3. `198.18.0.0/15` stand-in -> let `ipfwd` handle.
    if fwd::is_stand_in(ip) {
        return UdpSendAction::Pass;
    }

    // 4. Loopback (`127.0..span.x.y`):
    if ip.is_loopback() {
        if peerparty_core::own::is_held(false, port) {
            return UdpSendAction::Pass;
        }
        if ip == Ipv4Addr::LOCALHOST {
            if has_native_loopback(true, port) {
                return UdpSendAction::Pass;
            }
            let (own_has, host) = with_snapshot(st, false, |snap| {
                let own_has = snap
                    .iter()
                    .find(|e| e.slot == st.slot as usize)
                    .is_some_and(|e| e.loopback_udp_ports.contains(&port));
                let host = if own_has {
                    None
                } else {
                    snap.iter()
                        .filter(|e| e.udp_ports.contains(&port))
                        .min_by_key(|e| e.slot)
                        .map(|e| (e.slot, e.backing_ip))
                };
                (own_has, host)
            });
            if own_has {
                if let Some(ns) = to_slot_loopback(ip, st.loopback_base, st.loopback_span)
                    && ns != ip
                {
                    // SAFETY: `to` was validated by `parse_sa` above.
                    let buf = unsafe { copy_with_addr(to, len, SocketAddrV4::new(ns, port), v6) };
                    return UdpSendAction::Rewrite(buf);
                }
                return UdpSendAction::Pass;
            }
            if let Some((host_slot, backing_ip)) = host {
                // SAFETY: Caller guarantees `s` is a valid socket handle.
                unsafe { ensure_bound_vlan(s, st, true, v6) };
                note_aliased_peer(s, SocketAddrV4::new(backing_ip, port), ip);
                if should_log_udp_route(1, host_slot, port) {
                    log!(
                        "vlan: udp route slot {} -> slot {host_slot} (127.0.0.1:{port} -> {backing_ip}:{port})",
                        st.slot
                    );
                }
                // SAFETY: `to` was validated by `parse_sa` above.
                let buf =
                    unsafe { copy_with_addr(to, len, SocketAddrV4::new(backing_ip, port), v6) };
                return UdpSendAction::Rewrite(buf);
            }
            return UdpSendAction::Pass;
        }
        if let Some(ns) = to_slot_loopback(ip, st.loopback_base, st.loopback_span)
            && ns != ip
        {
            // SAFETY: `to` was validated by `parse_sa` above.
            let buf = unsafe { copy_with_addr(to, len, SocketAddrV4::new(ns, port), v6) };
            return UdpSendAction::Rewrite(buf);
        }
        return UdpSendAction::Pass;
    }

    // 5. Real interface subnet broadcast or PC's real LAN IP (single `real_interfaces` lookup).
    let (lan_ips, lan_bcasts) = real_interfaces(st);
    if lan_bcasts.contains(&ip) && !fwd::is_excluded_broadcast(dest) {
        // SAFETY: Caller guarantees `s` is a valid socket handle.
        return unsafe { fanout_udp_send(st, s, dest, v6) };
    }
    if lan_ips.contains(&ip) && !peerparty_core::own::is_held(false, port) {
        let host = host_backing_for_port(st, true, port);
        if let Some((host_slot, backing_ip)) = host {
            // SAFETY: Caller guarantees `s` is a valid socket handle.
            unsafe { ensure_bound_vlan(s, st, true, v6) };
            note_aliased_peer(s, SocketAddrV4::new(backing_ip, port), ip);
            if should_log_udp_route(2, host_slot, port) {
                log!(
                    "vlan: udp route slot {} -> slot {host_slot} (lan:{port} -> {backing_ip}:{port})",
                    st.slot
                );
            }
            // SAFETY: `to` was validated by `parse_sa` above.
            let buf = unsafe { copy_with_addr(to, len, SocketAddrV4::new(backing_ip, port), v6) };
            return UdpSendAction::Rewrite(buf);
        }
    }

    // 6. External IP: if `s` is NOT bound to `backing_ip`, leave untouched (zero overhead!).
    //    If `s` WAS bound to `backing_ip`, route out via a lazy companion OS UDP socket!
    let bound_port = match RUNTIME.sockets.read().get(&s).copied() {
        Some(SockKind::VlanBound {
            is_udp: true, port, ..
        }) => Some(port),
        _ => None,
    };
    let Some(local_port) = bound_port else {
        return UdpSendAction::Pass;
    };
    if !external_allowed_in_public(ip) {
        crate::log_throttled!(4, |n| {
            log!(
                "vlan: refused external UDP send from virtual LAN socket while public sessions are on (n={n})"
            );
        });
        return UdpSendAction::Refuse(10013);
    }
    match get_or_create_ext_udp(s, st.slot, SocketAddrV4::new(st.backing_ip, local_port)) {
        Some(ext) => UdpSendAction::ExternalVia(ext, dest, v6),
        None => UdpSendAction::Pass,
    }
}

/// Rewrites an inbound peer address (`recvfrom`, `WSARecvFrom`, `WSARecvMsg`, `accept`,
/// `WSAAccept`, `GetAcceptExSockaddrs`, `getpeername`) from a kernel loopback address
/// back into the virtual LAN IP, slot-unshifted loopback IP, or external companion sender.
///
/// # Safety
/// If non-null, `salen` must be readable and `sa` must be writable for `*salen.min(28)` bytes.
pub unsafe fn rewrite_inbound_addr(s: usize, sa: *mut u8, salen: *mut i32) {
    let Some(st) = state() else { return };
    if sa.is_null() || salen.is_null() || bypassed() {
        return;
    }
    // SAFETY: Caller guarantees `salen` is non-null and readable.
    let len = unsafe { *salen };
    // SAFETY: Caller guarantees `sa` is valid for `len.min(28)` bytes.
    let Some((src, v6)) = (unsafe { parse_sa(sa, len) }) else {
        return;
    };
    let ip = *src.ip();
    if !ip.is_loopback() || is_own_socket(s) {
        return;
    }

    // 1. Reply from our companion external UDP alias -> restore real external sender.
    if ip == Ipv4Addr::LOCALHOST
        && RUNTIME.ext_by_local_count.load(Ordering::Acquire) > 0
        && let Some(ext_from) = crate::sys::lock(&RUNTIME.ext_by_local).get(&src).copied()
    {
        // SAFETY: `sa` was validated for `len` bytes by `parse_sa`.
        unsafe { write_sa(sa, ext_from, v6, len) };
        return;
    }

    // 2. Peer on kernel virtual LAN backing (`127.100.0.1..16`) -> show virtual IP (or
    //    the dialed `127.0.0.1` / real LAN IP if the socket used `ALIASED_PEERS`).
    if let Some(peer_slot) = slot_of_backing(ip) {
        let shown = if let Some(shown_ip) = aliased_peer_ip(s, src) {
            Some(shown_ip)
        } else if peer_slot == st.slot as usize {
            Some(st.virtual_ip)
        } else {
            with_snapshot(st, false, |snap| {
                snap.iter()
                    .find(|e| e.slot == peer_slot)
                    .map(|e| e.virtual_ip)
            })
        };
        if let Some(shown_ip) = shown {
            // SAFETY: `sa` was validated for `len` bytes by `parse_sa`.
            unsafe { write_sa(sa, SocketAddrV4::new(shown_ip, src.port()), v6, len) };
            if peer_slot < 32 {
                let bit = 1u32 << (peer_slot as u32);
                if RUNTIME.inbound_logged.fetch_or(bit, Ordering::Relaxed) & bit == 0 {
                    let shown_label = if fwd::is_vlan_ip(shown_ip) || shown_ip.is_loopback() {
                        format!("{shown_ip}:{}", src.port())
                    } else {
                        redact::RedactedLanAddr::new(SocketAddr::V4(SocketAddrV4::new(
                            shown_ip,
                            src.port(),
                        )))
                        .to_string()
                    };
                    log!(
                        "vlan: inbound rewrite on slot {} from peer slot {peer_slot} ({src} -> {shown_label})",
                        st.slot
                    );
                }
            }
        }
        return;
    }

    // 3. Slot-namespaced loopback (`127.(base+a).b.c`) -> restore `127.a.b.c`.
    if let Some(orig) = from_slot_loopback(ip, st.loopback_base, st.loopback_span) {
        // SAFETY: `sa` was validated for `len` bytes by `parse_sa`.
        unsafe { write_sa(sa, SocketAddrV4::new(orig, src.port()), v6, len) };
    }
}

/// Rewrites a local address (`getsockname`, `GetAcceptExSockaddrs`'s `local_sa`).
///
/// # Safety
/// If non-null, `salen` must be readable and `sa` must be writable for `*salen.min(28)` bytes.
pub unsafe fn rewrite_local_addr(s: usize, sa: *mut u8, salen: *mut i32) {
    let Some(st) = state() else { return };
    if sa.is_null() || salen.is_null() || bypassed() || is_own_socket(s) {
        return;
    }
    // SAFETY: Caller guarantees `salen` is non-null and readable.
    let len = unsafe { *salen };
    // SAFETY: Caller guarantees `sa` is valid for `len.min(28)` bytes.
    let Some((local, v6)) = (unsafe { parse_sa(sa, len) }) else {
        return;
    };
    let ip = *local.ip();

    if ip == st.backing_ip {
        // SAFETY: `sa` was validated for `len` bytes by `parse_sa`.
        unsafe { write_sa(sa, SocketAddrV4::new(st.virtual_ip, local.port()), v6, len) };
        return;
    }
    if let Some(orig) = from_slot_loopback(ip, st.loopback_base, st.loopback_span) {
        // SAFETY: `sa` was validated for `len` bytes by `parse_sa`.
        unsafe { write_sa(sa, SocketAddrV4::new(orig, local.port()), v6, len) };
        return;
    }
    // Common local-IP discovery trick: UDP `connect(8.8.8.8:80)` -> `getsockname()` returns
    // the PC's real LAN IP; return our virtual LAN IP so each copy discovers its own IP!
    // SAFETY: Caller guarantees `s` is a valid socket handle.
    if real_interfaces(st).0.contains(&ip) && unsafe { is_udp_socket(s) } {
        // SAFETY: `sa` was validated for `len` bytes by `parse_sa`.
        unsafe { write_sa(sa, SocketAddrV4::new(st.virtual_ip, local.port()), v6, len) };
    }
}

/// Answers local-hostname lookups (`""` or this PC's hostname / synthetic hostname) with
/// this slot's virtual LAN IP. Called from `dns.rs` (and directly when `dns` is skipped).
pub fn local_dns_ip(host: &str) -> Option<String> {
    local_dns_ip_in(state()?, host)
}

pub(super) fn local_dns_ip_in(st: &State, host: &str) -> Option<String> {
    if host.is_empty() {
        return Some(st.virtual_ip.to_string());
    }
    let h = host.trim().trim_end_matches('.').to_ascii_lowercase();
    let matches_real = !st.hostname_lower.is_empty()
        && (h == st.hostname_lower
            || h.strip_prefix(&st.hostname_lower)
                .is_some_and(|r| r.starts_with('.')));
    let matches_synth = st
        .synthetic_hostname
        .as_deref()
        .is_some_and(|s| !s.is_empty() && h.eq_ignore_ascii_case(s));
    if matches_real || matches_synth {
        Some(st.virtual_ip.to_string())
    } else {
        None
    }
}

/// Size of WinSock's `INTERFACE_INFO` (`u32` flags + three 24-byte `sockaddr_gen`s).
pub(super) const INTERFACE_INFO_SIZE: usize = 4 + 24 * 3;

/// Rewrites the first active non-loopback IPv4 entry in a raw `INTERFACE_INFO` byte buffer
/// without requiring struct alignment on the caller's `WSAIoctl` output buffer.
pub(super) fn rewrite_interface_list_bytes(bytes: &mut [u8], virtual_ip: Ipv4Addr) {
    let mut set_primary = false;
    for chunk in bytes.as_chunks_mut::<INTERFACE_INFO_SIZE>().0 {
        let flags = u32::from_ne_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        if flags & IFF_LOOPBACK != 0 {
            continue;
        }
        let fam = u16::from_le_bytes([chunk[4], chunk[5]]);
        if fam != AF_INET {
            continue;
        }
        if !set_primary && flags & IFF_UP != 0 {
            // addr at offset 4 (sin_addr at +4 => 8..12)
            chunk[8..12].copy_from_slice(&virtual_ip.octets());
            // bcast at offset 28 (sin_addr at +4 => 32..36)
            chunk[32..36].copy_from_slice(&VLAN_BROADCAST.octets());
            // mask at offset 52 (sin_addr at +4 => 56..60)
            chunk[56..60].copy_from_slice(&VLAN_MASK.octets());
            set_primary = true;
        } else if set_primary {
            let down = flags & !IFF_UP;
            chunk[0..4].copy_from_slice(&down.to_ne_bytes());
        }
    }
}

/// Handles `WSAIoctl(SIO_GET_INTERFACE_LIST)` after the real call succeeds, rewriting the
/// first active non-loopback IPv4 interface to this slot's virtual LAN IP/mask/broadcast.
///
/// # Safety
/// If `outbuf` and `returned` are non-null, `returned` must be readable and `outbuf` must be writable for `*returned` bytes.
pub unsafe fn fix_interface_list(code: u32, outbuf: *mut u8, returned: *mut u32) {
    if code != SIO_GET_INTERFACE_LIST || outbuf.is_null() || returned.is_null() || bypassed() {
        return;
    }
    let Some(st) = state() else { return };
    // SAFETY: Caller guarantees `returned` is non-null and readable.
    let total = unsafe { *returned } as usize;
    let count = total / INTERFACE_INFO_SIZE;
    if count == 0 {
        return;
    }
    // SAFETY: Caller guarantees `outbuf` is writable for at least `total` bytes.
    let bytes = unsafe { std::slice::from_raw_parts_mut(outbuf, count * INTERFACE_INFO_SIZE) };
    rewrite_interface_list_bytes(bytes, st.virtual_ip);
}
