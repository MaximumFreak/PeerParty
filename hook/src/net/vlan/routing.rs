use super::board::{board_port_op, with_snapshot};
use super::hooks::HOOKS as VLAN_HOOKS;
use super::*;

// --- Address parsing & helpers --------------------------------------------------------

pub(super) unsafe fn parse_sa(sa: *const u8, len: i32) -> Option<(SocketAddrV4, bool)> {
    if sa.is_null() || len < 16 {
        return None;
    }
    let b = unsafe { std::slice::from_raw_parts(sa, (len as usize).min(28)) };
    let port = u16::from_be_bytes([b[2], b[3]]);
    match u16::from_le_bytes([b[0], b[1]]) {
        AF_INET => Some((
            SocketAddrV4::new(Ipv4Addr::new(b[4], b[5], b[6], b[7]), port),
            false,
        )),
        AF_INET6 if b.len() >= 24 => {
            let a: [u8; 16] = b[8..24].try_into().ok()?;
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

pub(super) unsafe fn write_sa(sa: *mut u8, addr: SocketAddrV4, v6: bool, len: i32) {
    let n = if v6 {
        if len >= 28 { 28 } else { 24 }
    } else {
        8
    };
    let b = unsafe { std::slice::from_raw_parts_mut(sa, n) };
    b[2..4].copy_from_slice(&addr.port().to_be_bytes());
    if v6 {
        let octets = if addr.ip().is_unspecified() {
            std::net::Ipv6Addr::UNSPECIFIED.octets()
        } else {
            addr.ip().to_ipv6_mapped().octets()
        };
        b[8..24].copy_from_slice(&octets);
        if n >= 28 {
            b[24..28].copy_from_slice(&0u32.to_ne_bytes());
        }
    } else {
        b[4..8].copy_from_slice(&addr.ip().octets());
    }
}

pub(super) unsafe fn copy_with_addr(
    sa: *const u8,
    len: i32,
    to: SocketAddrV4,
    v6: bool,
) -> [u8; 28] {
    let mut buf = [0u8; 28];
    let n = (len as usize).min(28);
    unsafe {
        std::ptr::copy_nonoverlapping(sa, buf.as_mut_ptr(), n);
        write_sa(buf.as_mut_ptr(), to, v6, n as i32);
    }
    buf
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

pub(super) unsafe fn is_udp_socket(s: usize) -> bool {
    let mut t = 0i32;
    let mut n = size_of::<i32>() as i32;
    unsafe {
        getsockopt(s, SOL_SOCKET, SO_TYPE, (&mut t as *mut i32).cast(), &mut n) == 0
            && t == SOCK_DGRAM
    }
}

pub(super) unsafe fn is_ipv6_only(s: usize) -> bool {
    let mut v = 0i32;
    let mut n = size_of::<i32>() as i32;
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
pub(super) unsafe fn real_sockname(s: usize) -> Option<(SocketAddrV4, bool)> {
    let mut buf = [0u8; 28];
    let mut len = 28i32;
    let rc = match VLAN_HOOKS.getsockname.get() {
        Some(real) => unsafe { real.call(s, buf.as_mut_ptr(), &mut len) },
        None => unsafe { getsockname(s, buf.as_mut_ptr().cast::<SOCKADDR>(), &mut len) },
    };
    if rc != 0 {
        return None;
    }
    unsafe { parse_sa(buf.as_ptr(), len) }
}

pub(super) unsafe fn real_bind_addr(s: usize, addr: SocketAddrV4, v6: bool) -> i32 {
    let (buf, len) = build_sa(addr, v6);
    match VLAN_HOOKS.bind.get() {
        Some(real) => unsafe { real.call(s, buf.as_ptr(), len) },
        None => unsafe {
            windows_sys::Win32::Networking::WinSock::bind(s, buf.as_ptr().cast::<SOCKADDR>(), len)
        },
    }
}

/// Ensures socket `s` is bound to this slot's virtual LAN backing IP (`127.100.0.<slot+1>:0`)
/// before talking to a local virtual LAN peer so the peer sees our distinct IP.
pub(super) unsafe fn ensure_bound_vlan(
    s: usize,
    st: &State,
    is_udp: bool,
    v6: bool,
) -> Option<u16> {
    let existing = RUNTIME.sockets.read().get(&s).copied();
    match existing {
        Some(SockKind::VlanBound { port, .. }) => return Some(port),
        Some(SockKind::DeferredTcp { v6: dv6 }) => {
            if unsafe { real_bind_addr(s, SocketAddrV4::new(st.backing_ip, 0), dv6) } == 0 {
                let port = unsafe { real_sockname(s) }
                    .map(|(a, _)| a.port())
                    .unwrap_or(0);
                RUNTIME.sockets.write().insert(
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
    if let Some((cur, _)) = unsafe { real_sockname(s) } {
        return Some(cur.port());
    }
    if unsafe { real_bind_addr(s, SocketAddrV4::new(st.backing_ip, 0), v6) } == 0 {
        let port = unsafe { real_sockname(s) }
            .map(|(a, _)| a.port())
            .unwrap_or(0);
        RUNTIME.sockets.write().insert(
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
pub(super) unsafe fn flush_deferred_tcp_external(s: usize) {
    if !matches!(
        RUNTIME.sockets.read().get(&s),
        Some(SockKind::DeferredTcp { .. })
    ) {
        return;
    }
    let deferred = {
        let mut m = RUNTIME.sockets.write();
        match m.get(&s).copied() {
            Some(SockKind::DeferredTcp { v6 }) => {
                m.remove(&s);
                Some(v6)
            }
            _ => None,
        }
    };
    if let Some(v6) = deferred {
        let _ = unsafe { real_bind_addr(s, SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0), v6) };
    }
}

pub fn is_broadcast_or_multicast(ip: Ipv4Addr) -> bool {
    if ip.is_broadcast() || ip.is_multicast() || ip == VLAN_BROADCAST {
        return true;
    }
    state().is_some_and(|st| real_interfaces(st).1.contains(&ip))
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
pub unsafe fn rewrite_connect(s: usize, to: *const u8, len: i32, is_udp: bool) -> ConnectAction {
    let Some(st) = state() else {
        return ConnectAction::Pass;
    };
    if bypassed() {
        return ConnectAction::Pass;
    }
    let Some((dest, v6)) = (unsafe { parse_sa(to, len) }) else {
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
            unsafe { flush_deferred_tcp_external(s) };
            return ConnectAction::Pass;
        }
        mark_lan_wanted();
        let backing = if ip == st.virtual_ip {
            Some(st.backing_ip)
        } else {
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
        };
        if let Some(backing) = backing {
            unsafe { ensure_bound_vlan(s, st, is_udp, v6) };
            let buf = unsafe { copy_with_addr(to, len, SocketAddrV4::new(backing, port), v6) };
            return ConnectAction::Rewrite(buf);
        }
        // Not a local slot: remote PeerParty peer -> flush deferred TCP as normal so
        // `ipfwd` can redirect it to its loopback stream listener.
        unsafe { flush_deferred_tcp_external(s) };
        return ConnectAction::Pass;
    }

    // 2. PeerParty `198.18.0.0/15` stand-in -> flush deferred TCP, let `ipfwd` handle.
    if fwd::is_stand_in(ip) {
        unsafe { flush_deferred_tcp_external(s) };
        return ConnectAction::Pass;
    }

    // 3. Explicit loopback (`127.0..span.x.y`):
    if ip.is_loopback() {
        if peerparty_core::own::is_held(!is_udp, port) {
            unsafe { flush_deferred_tcp_external(s) };
            return ConnectAction::Pass;
        }
        if ip == Ipv4Addr::LOCALHOST {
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
                    unsafe { flush_deferred_tcp_external(s) };
                    let buf = unsafe { copy_with_addr(to, len, SocketAddrV4::new(ns, port), v6) };
                    return ConnectAction::Rewrite(buf);
                }
                unsafe { flush_deferred_tcp_external(s) };
                return ConnectAction::Pass;
            }
            // (b) Another local slot (preferring Slot 0) hosts port P on virtual LAN ->
            //     bind our socket to our backing IP and route to that slot's backing IP so
            //     the host sees us with our unique virtual IP!
            if let Some(backing_ip) = host_backing {
                unsafe { ensure_bound_vlan(s, st, is_udp, v6) };
                note_aliased_peer(s, SocketAddrV4::new(backing_ip, port), ip);
                let buf =
                    unsafe { copy_with_addr(to, len, SocketAddrV4::new(backing_ip, port), v6) };
                return ConnectAction::Rewrite(buf);
            }
            // (c) Host-PC localhost service (not owned by any slot): untouched!
            unsafe { flush_deferred_tcp_external(s) };
            return ConnectAction::Pass;
        }
        // Non-127.0.0.1 loopback (e.g. 127.0.1.x, 127.3.1.x, 127.3.2.x): always namespace
        // per slot so hardcoded loopback bridges never collide across copies!
        if let Some(ns) = to_slot_loopback(ip, st.loopback_base, st.loopback_span)
            && ns != ip
        {
            unsafe { flush_deferred_tcp_external(s) };
            let buf = unsafe { copy_with_addr(to, len, SocketAddrV4::new(ns, port), v6) };
            return ConnectAction::Rewrite(buf);
        }
        unsafe { flush_deferred_tcp_external(s) };
        return ConnectAction::Pass;
    }

    // 4. PC's real LAN IP: if a local slot owns this port, route to it with our unique IP.
    if real_interfaces(st).0.contains(&ip) && !peerparty_core::own::is_held(!is_udp, port) {
        let host_backing = with_snapshot(st, false, |snap| {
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
        });
        if let Some(backing_ip) = host_backing {
            unsafe { ensure_bound_vlan(s, st, is_udp, v6) };
            note_aliased_peer(s, SocketAddrV4::new(backing_ip, port), ip);
            let buf = unsafe { copy_with_addr(to, len, SocketAddrV4::new(backing_ip, port), v6) };
            return ConnectAction::Rewrite(buf);
        }
    }

    // 5. External IP: flush deferred TCP as normal `0.0.0.0:0` and pass straight to OS.
    //    If a UDP socket was already bound to `backing_ip`, proxy `connect()` through its
    //    companion external UDP socket so `send()`/`recv()` to external servers work too!
    if ip.is_unspecified() {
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
            let buf = unsafe { copy_with_addr(to, len, alocal, v6) };
            return ConnectAction::Rewrite(buf);
        }
    }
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
        targets: Vec<SocketAddrV4>,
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
pub unsafe fn plan_udp_send(s: usize, to: *const u8, len: i32) -> UdpSendAction {
    let Some(st) = state() else {
        return UdpSendAction::Pass;
    };
    if bypassed() {
        return UdpSendAction::Pass;
    }
    unsafe { plan_udp_send_body(st, s, to, len) }
}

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
    unsafe { plan_udp_send_body(st, s, to, len) }
}

unsafe fn plan_udp_send_body(st: &State, s: usize, to: *const u8, len: i32) -> UdpSendAction {
    let Some((dest, v6)) = (unsafe { parse_sa(to, len) }) else {
        return UdpSendAction::Pass;
    };
    let ip = *dest.ip();
    let port = dest.port();

    // 1. Broadcast or multicast: fan out directly to live local slots on `VlanBoard`!
    if is_broadcast_or_multicast(ip) && !fwd::is_excluded_broadcast(dest) {
        mark_lan_wanted();
        let local_port = unsafe { ensure_bound_vlan(s, st, true, v6) }.unwrap_or(0);
        let mcast_loop = matches!(
            RUNTIME.sockets.read().get(&s),
            Some(SockKind::VlanBound {
                mcast_loop: true,
                ..
            })
        );
        let is_mcast = ip.is_multicast();
        let targets = with_snapshot(st, false, |snap| {
            let mut targets = Vec::new();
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
        return UdpSendAction::FanOut {
            targets,
            v6,
            local_port,
            dest,
        };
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
            unsafe { ensure_bound_vlan(s, st, true, v6) };
            if should_log_udp_route(0, target_slot, port) {
                log!(
                    "vlan: udp route slot {} -> slot {target_slot} ({ip}:{port} -> {backing}:{port})",
                    st.slot
                );
            }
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
                    let buf = unsafe { copy_with_addr(to, len, SocketAddrV4::new(ns, port), v6) };
                    return UdpSendAction::Rewrite(buf);
                }
                return UdpSendAction::Pass;
            }
            if let Some((host_slot, backing_ip)) = host {
                unsafe { ensure_bound_vlan(s, st, true, v6) };
                note_aliased_peer(s, SocketAddrV4::new(backing_ip, port), ip);
                if should_log_udp_route(1, host_slot, port) {
                    log!(
                        "vlan: udp route slot {} -> slot {host_slot} (127.0.0.1:{port} -> {backing_ip}:{port})",
                        st.slot
                    );
                }
                let buf =
                    unsafe { copy_with_addr(to, len, SocketAddrV4::new(backing_ip, port), v6) };
                return UdpSendAction::Rewrite(buf);
            }
            return UdpSendAction::Pass;
        }
        if let Some(ns) = to_slot_loopback(ip, st.loopback_base, st.loopback_span)
            && ns != ip
        {
            let buf = unsafe { copy_with_addr(to, len, SocketAddrV4::new(ns, port), v6) };
            return UdpSendAction::Rewrite(buf);
        }
        return UdpSendAction::Pass;
    }

    // 5. PC's real LAN IP: route to owning local slot if any.
    if real_interfaces(st).0.contains(&ip) && !peerparty_core::own::is_held(false, port) {
        let host = with_snapshot(st, false, |snap| {
            snap.iter()
                .filter(|e| e.udp_ports.contains(&port))
                .min_by_key(|e| e.slot)
                .map(|e| (e.slot, e.backing_ip))
        });
        if let Some((host_slot, backing_ip)) = host {
            unsafe { ensure_bound_vlan(s, st, true, v6) };
            note_aliased_peer(s, SocketAddrV4::new(backing_ip, port), ip);
            if should_log_udp_route(2, host_slot, port) {
                log!(
                    "vlan: udp route slot {} -> slot {host_slot} (lan:{port} -> {backing_ip}:{port})",
                    st.slot
                );
            }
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

/// Finds, allocates, or reuses (LRU after `EXT_ALIAS_REUSE_IDLE`) a loopback alias socket
/// for an external sender `from`, updating `by_local` and `EXT_BY_LOCAL` atomically.
pub(super) fn get_or_alloc_ext_alias(
    aliases: &traced::Mutex<HashMap<SocketAddrV4, ExtAlias>>,
    by_local: &traced::Mutex<HashMap<SocketAddrV4, SocketAddrV4>>,
    from: SocketAddrV4,
    slot: u32,
    pin_connected: bool,
) -> Option<(Arc<UdpSocket>, SocketAddrV4, bool)> {
    let now = Instant::now();
    let mut a = crate::sys::lock(aliases);
    if let Some(e) = a.get_mut(&from) {
        e.last_used = now;
        let was_connected = e.connected;
        if pin_connected {
            e.connected = true;
        }
        return Some((e.sock.clone(), e.local, was_connected));
    }

    // Reuse the least-recently-used idle alias once we hit `MAX_EXT_ALIASES_PER_SOCK` so
    // large server browsers scanning hundreds of servers never starve or leak ports.
    if a.len() >= MAX_EXT_ALIASES_PER_SOCK
        && let Some((old_remote, old_ts)) = a
            .iter()
            .filter(|(_, e)| !e.connected)
            .min_by_key(|(_, e)| e.last_used)
            .map(|(&k, e)| (k, e.last_used))
        && now.duration_since(old_ts) >= EXT_ALIAS_REUSE_IDLE
        && let Some(mut entry) = a.remove(&old_remote)
    {
        entry.last_used = now;
        entry.connected = pin_connected;
        let sock = entry.sock.clone();
        let local = entry.local;
        crate::sys::lock(by_local).insert(local, from);
        crate::sys::lock(&RUNTIME.ext_by_local).insert(local, from);
        a.insert(from, entry);
        crate::log_throttled!(2, |n| {
            log!(
                "vlan: reused idle external UDP alias on slot {slot} (active={}, n={n})",
                a.len()
            );
        });
        return Some((sock, local, false));
    }

    if a.len() >= HARD_MAX_EXT_ALIASES_PER_SOCK {
        crate::log_throttled!(4, |n| {
            log!(
                "vlan: external UDP alias table full ({HARD_MAX_EXT_ALIASES_PER_SOCK}) on slot {slot}, dropping reply (n={n})"
            );
        });
        return None;
    }

    let _bypass = BypassGuard::enter();
    let asock = match UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)) {
        Ok(s) => s,
        Err(e) => {
            crate::log_throttled!(4, |n| {
                log!("vlan: failed to bind external UDP alias on slot {slot}: {e} (n={n})");
            });
            return None;
        }
    };
    let SocketAddr::V4(alocal) = asock.local_addr().ok()? else {
        return None;
    };
    let sock = Arc::new(asock);
    let own = peerparty_core::own::udp(alocal.port());
    a.insert(
        from,
        ExtAlias {
            sock: sock.clone(),
            local: alocal,
            _own: own,
            last_used: now,
            connected: pin_connected,
        },
    );
    crate::sys::lock(by_local).insert(alocal, from);
    crate::sys::lock(&RUNTIME.ext_by_local).insert(alocal, from);
    Some((sock, alocal, false))
}

pub(super) fn get_or_create_ext_udp(
    s: usize,
    slot: u32,
    target: SocketAddrV4,
) -> Option<Arc<ExtUdp>> {
    if let Some(e) = crate::sys::lock(&RUNTIME.ext_udp).get(&s) {
        return Some(e.clone());
    }
    let _bypass = BypassGuard::enter();
    let sock = match UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)) {
        Ok(s) => s,
        Err(e) => {
            crate::log_throttled!(4, |n| {
                log!("vlan: failed to bind external UDP companion on slot {slot}: {e} (n={n})");
            });
            return None;
        }
    };
    let own_port = sock.local_addr().ok()?.port();
    // Generous recv buffer + suppress Windows ICMP Port Unreachable WSAECONNRESET so
    // bursts of server-browser replies never drop or stall the reader loop.
    unsafe {
        let raw = sock.as_raw_socket() as usize;
        setsockopt(
            raw,
            SOL_SOCKET,
            SO_RCVBUF,
            (&EXT_UDP_RCVBUF_BYTES as *const i32).cast(),
            4,
        );
        let mut off: u32 = 0;
        let mut bytes: u32 = 0;
        WSAIoctl(
            raw,
            SIO_UDP_CONNRESET,
            (&mut off as *mut u32).cast(),
            size_of::<u32>() as u32,
            std::ptr::null_mut(),
            0,
            &mut bytes,
            std::ptr::null_mut(),
            None,
        );
    }
    let _ = sock.set_read_timeout(Some(Duration::from_millis(100)));
    let sock_reader = sock.try_clone().ok()?;
    let dead = Arc::new(AtomicBool::new(false));
    let aliases: Arc<traced::Mutex<HashMap<SocketAddrV4, ExtAlias>>> =
        Arc::new(traced::Mutex::new("vlan.ext_udp.aliases", HashMap::new()));
    let by_local: Arc<traced::Mutex<HashMap<SocketAddrV4, SocketAddrV4>>> =
        Arc::new(traced::Mutex::new("vlan.ext_udp.by_local", HashMap::new()));
    let ext = Arc::new(ExtUdp {
        slot,
        sock,
        dead: dead.clone(),
        aliases: aliases.clone(),
        by_local: by_local.clone(),
    });
    let mut map = crate::sys::lock(&RUNTIME.ext_udp);
    if let Some(prev) = map.get(&s) {
        return Some(prev.clone());
    }
    map.insert(s, ext.clone());
    drop(map);
    crate::log::throttled_key(("vlan ext udp", target.port()), 2, |n| {
        log!(
            "vlan: external UDP companion for slot {slot} port {} -> ext_port {own_port} (n={n})",
            target.port()
        );
    });
    if let Err(e) = std::thread::Builder::new()
        .name("peerparty-vlan-ext".into())
        .spawn(move || {
            let _bypass = BypassGuard::enter();
            let _own = peerparty_core::own::udp(own_port);
            let mut buf = vec![0u8; 65536];
            while !dead.load(Ordering::Relaxed) {
                let Ok((n, SocketAddr::V4(from))) = sock_reader.recv_from(&mut buf) else {
                    continue;
                };
                if let Some((asock, _, _)) =
                    get_or_alloc_ext_alias(&aliases, &by_local, from, slot, false)
                {
                    let _ = asock.send_to(&buf[..n], target);
                }
            }
            let locals: Vec<SocketAddrV4> = crate::sys::lock(&by_local).keys().copied().collect();
            let mut global = crate::sys::lock(&RUNTIME.ext_by_local);
            for l in locals {
                global.remove(&l);
            }
            drop(global);
            crate::sys::lock(&aliases).clear();
        })
    {
        crate::log_throttled!(4, |n| {
            log!("vlan: failed to spawn external UDP reader on slot {slot}: {e} (n={n})");
        });
        ext.dead.store(true, Ordering::Relaxed);
        let removed = {
            let mut map = crate::sys::lock(&RUNTIME.ext_udp);
            if map.get(&s).is_some_and(|cur| Arc::ptr_eq(cur, &ext)) {
                map.remove(&s)
            } else {
                None
            }
        };
        drop(removed);
        drop(ext);
        return None;
    }
    Some(ext)
}

/// Rewrites an inbound peer address (`recvfrom`, `WSARecvFrom`, `WSARecvMsg`, `accept`,
/// `WSAAccept`, `GetAcceptExSockaddrs`, `getpeername`) from a kernel loopback address
/// back into the virtual LAN IP, slot-unshifted loopback IP, or external companion sender.
pub unsafe fn rewrite_inbound_addr(s: usize, sa: *mut u8, salen: *mut i32) {
    let Some(st) = state() else { return };
    if sa.is_null() || salen.is_null() || bypassed() || is_own_socket(s) {
        return;
    }
    let len = unsafe { *salen };
    let Some((src, v6)) = (unsafe { parse_sa(sa, len) }) else {
        return;
    };
    let ip = *src.ip();

    // 1. Reply from our companion external UDP alias -> restore real external sender.
    if ip == Ipv4Addr::LOCALHOST
        && let Some(ext_from) = crate::sys::lock(&RUNTIME.ext_by_local).get(&src).copied()
    {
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
            .or_else(|| {
                with_snapshot(st, true, |snap| {
                    snap.iter()
                        .find(|e| e.slot == peer_slot)
                        .map(|e| e.virtual_ip)
                })
            })
        };
        if let Some(shown_ip) = shown {
            unsafe { write_sa(sa, SocketAddrV4::new(shown_ip, src.port()), v6, len) };
            if peer_slot < 32 {
                let bit = 1u32 << (peer_slot as u32);
                if RUNTIME.inbound_logged.fetch_or(bit, Ordering::Relaxed) & bit == 0 {
                    let shown_label = if fwd::is_vlan_ip(shown_ip) || shown_ip.is_loopback() {
                        format!("{shown_ip}:{}", src.port())
                    } else {
                        redact::lan(SocketAddr::V4(SocketAddrV4::new(shown_ip, src.port())))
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
        unsafe { write_sa(sa, SocketAddrV4::new(orig, src.port()), v6, len) };
    }
}

/// Rewrites a local address (`getsockname`, `GetAcceptExSockaddrs`'s `local_sa`).
pub unsafe fn rewrite_local_addr(s: usize, sa: *mut u8, salen: *mut i32) {
    let Some(st) = state() else { return };
    if sa.is_null() || salen.is_null() || bypassed() || is_own_socket(s) {
        return;
    }
    let len = unsafe { *salen };
    let Some((local, v6)) = (unsafe { parse_sa(sa, len) }) else {
        return;
    };
    let ip = *local.ip();

    if ip == st.backing_ip {
        unsafe { write_sa(sa, SocketAddrV4::new(st.virtual_ip, local.port()), v6, len) };
        return;
    }
    if let Some(orig) = from_slot_loopback(ip, st.loopback_base, st.loopback_span) {
        unsafe { write_sa(sa, SocketAddrV4::new(orig, local.port()), v6, len) };
        return;
    }
    // Common local-IP discovery trick: UDP `connect(8.8.8.8:80)` -> `getsockname()` returns
    // the PC's real LAN IP; return our virtual LAN IP so each copy discovers its own IP!
    if real_interfaces(st).0.contains(&ip) && unsafe { is_udp_socket(s) } {
        unsafe { write_sa(sa, SocketAddrV4::new(st.virtual_ip, local.port()), v6, len) };
    }
}

/// Answers local-hostname lookups (`""` or this PC's hostname / synthetic hostname) with
/// this slot's virtual LAN IP. Called from `dns.rs` (and directly when `dns` is skipped).
pub fn local_dns_ip(host: &str) -> Option<String> {
    local_dns_ip_in(state()?, host)
}

pub(super) fn local_dns_ip_in(st: &State, host: &str) -> Option<String> {
    let matches_empty = host.is_empty();
    let h = host.trim().trim_end_matches('.').to_ascii_lowercase();
    let matches_real = !st.hostname_lower.is_empty()
        && (h == st.hostname_lower
            || h.strip_prefix(&st.hostname_lower)
                .is_some_and(|r| r.starts_with('.')));
    let matches_synth = st
        .synthetic_hostname
        .as_deref()
        .is_some_and(|s| !s.is_empty() && h.eq_ignore_ascii_case(s));
    if matches_empty || matches_real || matches_synth {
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
pub unsafe fn fix_interface_list(code: u32, outbuf: *mut u8, returned: *mut u32) {
    if code != SIO_GET_INTERFACE_LIST || outbuf.is_null() || returned.is_null() || bypassed() {
        return;
    }
    let Some(st) = state() else { return };
    let total = unsafe { *returned } as usize;
    let count = total / INTERFACE_INFO_SIZE;
    if count == 0 {
        return;
    }
    let bytes = unsafe { std::slice::from_raw_parts_mut(outbuf, count * INTERFACE_INFO_SIZE) };
    rewrite_interface_list_bytes(bytes, st.virtual_ip);
}
