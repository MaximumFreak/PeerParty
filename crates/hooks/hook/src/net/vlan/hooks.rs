use super::board::{board_mcast_op, board_port_op};
use super::caller::{caller_is_peerparty, real_interfaces};
use super::init::init;
use super::routing::{
    copy_with_addr, is_ipv6_only, is_udp_socket, parse_sa, real_bind_addr, real_sockname,
    rewrite_local_addr,
};
use super::state::*;
use crate::sys::detour::DetourSlot;
use crate::sys::win::LastErrorGuard;

// --- Winsock detours (`bind`, `listen`, `getsockname`, `setsockopt`, `closesocket`, `gethostname`) ---

pub fn attach_winsock(exports: &[Export]) -> usize {
    if !enabled() {
        return 0;
    }
    init();
    let mut n = 0;
    n += hook_one(exports, "bind", |a| {
        arm(
            &HOOKS.bind,
            // SAFETY: `a` is the `bind` export from `ws2_32.dll`.
            unsafe { std::mem::transmute::<*const (), Bind>(a) },
            detour_bind,
            "bind",
        )
    });
    n += hook_one(exports, "listen", |a| {
        arm(
            &HOOKS.listen,
            // SAFETY: `a` is the `listen` export from `ws2_32.dll`.
            unsafe { std::mem::transmute::<*const (), Listen>(a) },
            detour_listen,
            "listen",
        )
    });
    n += hook_one(exports, "getsockname", |a| {
        arm(
            &HOOKS.getsockname,
            // SAFETY: `a` is the `getsockname` export from `ws2_32.dll`.
            unsafe { std::mem::transmute::<*const (), GetSockName>(a) },
            detour_getsockname,
            "getsockname",
        )
    });
    n += hook_one(exports, "setsockopt", |a| {
        arm(
            &HOOKS.setsockopt,
            // SAFETY: `a` is the `setsockopt` export from `ws2_32.dll`.
            unsafe { std::mem::transmute::<*const (), SetSockOpt>(a) },
            detour_setsockopt,
            "setsockopt",
        )
    });
    n += hook_one(exports, "closesocket", |a| {
        arm(
            &HOOKS.closesocket,
            // SAFETY: `a` is the `closesocket` export from `ws2_32.dll`.
            unsafe { std::mem::transmute::<*const (), CloseSocket>(a) },
            detour_closesocket,
            "closesocket",
        )
    });
    n += hook_one(exports, "gethostname", |a| {
        arm(
            &HOOKS.gethostname,
            // SAFETY: `a` is the `gethostname` export from `ws2_32.dll`.
            unsafe { std::mem::transmute::<*const (), GetHostName>(a) },
            detour_gethostname,
            "gethostname",
        )
    });
    n += hook_one(exports, "GetHostNameW", |a| {
        arm(
            &HOOKS.gethostnamew,
            // SAFETY: `a` is the `GetHostNameW` export from `ws2_32.dll`.
            unsafe { std::mem::transmute::<*const (), GetHostNameW>(a) },
            detour_gethostnamew,
            "GetHostNameW",
        )
    });
    n
}

crate::sys::ffi::ffi_fn! {
    #[inline(never)]
    pub(super) unsafe extern "system" fn detour_bind(s: usize, name: *const u8, len: i32) -> i32 {
        let Some(real) = HOOKS.bind.get() else { return -1; };
        if bypassed() {
            // SAFETY: Forwarding original `bind` arguments to the hooked real function.
            return unsafe { real.call(s, name, len) };
        }
        if caller_is_peerparty() {
            note_own_socket(s);
            // SAFETY: Forwarding original `bind` arguments to the hooked real function.
            return unsafe { real.call(s, name, len) };
        }
        // Defensive: overwrite any stale handle-reuse mark when a game thread binds `s`.
        note_socket_owner(s, false);
        crate::net::ipfwd::forget_local_port(s);
        let Some(st) = state() else {
            // SAFETY: Forwarding original `bind` arguments to the hooked real function.
            return unsafe { real.call(s, name, len) };
        };
        // SAFETY: Caller passed `name`/`len` from `bind`.
        let Some((addr, v6)) = (unsafe { parse_sa(name, len) }) else {
            // SAFETY: Forwarding original `bind` arguments to the hooked real function.
            return unsafe { real.call(s, name, len) };
        };
        let ip = *addr.ip();
        let port = addr.port();
        // Pure IPv6 sockets (`IPV6_V6ONLY = 1`, the Windows default) cannot bind an
        // IPv4-mapped address (`::ffff:127.100.0.x`), so leave `[::]` binds untouched.
        // SAFETY: `s` is a valid Winsock socket handle from `bind`.
        if v6 && ip.is_unspecified() && unsafe { is_ipv6_only(s) } {
            // SAFETY: Forwarding original `bind` arguments to the hooked real function.
            return unsafe { real.call(s, name, len) };
        }
        // SAFETY: `s` is a valid Winsock socket handle from `bind`.
        let is_udp = unsafe { is_udp_socket(s) };

        // 1. Unspecified (`0.0.0.0` / `[::]`), virtual LAN IP, or PC's real LAN IP:
        //    bind to this slot's kernel backing IP (`127.100.0.<slot+1>`).
        if ip.is_unspecified() || ip == st.virtual_ip || real_interfaces(st).0.contains(&ip) {
            // Defer TCP `bind(0.0.0.0:0)` (ConnectEx prerequisite) until connect/listen so
            // external ConnectEx binds `0.0.0.0:0` normally.
            if !is_udp && ip.is_unspecified() && port == 0 {
                RUNTIME.sockets.write().insert(s, SockKind::DeferredTcp { v6 });
                return 0;
            }
            mark_lan_wanted();
            // SAFETY: `parse_sa` succeeded so `name` is readable for `len.min(28)` bytes matching `v6`.
            let buf = unsafe { copy_with_addr(name, len, SocketAddrV4::new(st.backing_ip, port), v6) };
            // SAFETY: `buf` is a 28-byte local sockaddr and length is clamped to 28.
            let rc = unsafe { real.call(s, buf.as_ptr(), len.min(28)) };
            if rc == 0 {
                let _err = LastErrorGuard::new();
                // SAFETY: `s` is a valid bound socket handle.
                let bound_port = if port != 0 { port } else { unsafe { real_sockname(s) }.map(|(a, _)| a.port()).unwrap_or(0) };
                RUNTIME.sockets.write().insert(s, SockKind::VlanBound { is_udp, port: bound_port, v6, mcast_loop: false });
                crate::net::ipfwd::note_local_port(s, bound_port);
                board_port_op(st, is_udp, false, bound_port, true);
                crate::log::throttled_key(("vlan bind", &is_udp, &bound_port), 2, |n| {
                    log!(
                        "vlan: bound {} {ip}:{port} -> {}:{bound_port} (slot {}, n={n})",
                        if is_udp { "udp" } else { "tcp" },
                        st.backing_ip,
                        st.slot
                    );
                });
            }
            return rc;
        }

        // 2. Explicit loopback bind (`127.0..span.x.y`): namespace per slot so hardcoded
        //    loopback bridges (`127.0.1.x`, `127.3.1.x`, `127.3.2.x`, `127.0.0.1:fixed`)
        //    never collide across copies! Ephemeral `127.0.0.1:0` binds—and follow-up
        //    in-process binds reusing an OS-assigned port from an earlier `127.0.0.1:0`
        //    bind—stay native so loopback socketpairs never split across `127.0.0.1` and
        //    the slot namespace.
        if !should_isolate_loopback_bind(ip, port)
            || (ip == Ipv4Addr::LOCALHOST && is_native_loopback_port(is_udp, port))
        {
            // SAFETY: Forwarding original `bind` arguments to the hooked real function.
            let rc = unsafe { real.call(s, name, len) };
            if rc == 0 {
                let _err = LastErrorGuard::new();
                // SAFETY: `s` is a valid bound socket handle.
                let bound_port = unsafe { real_sockname(s) }
                    .map(|(a, _)| a.port())
                    .unwrap_or(0);
                if ip == Ipv4Addr::LOCALHOST && port == 0 && bound_port != 0 {
                    note_native_loopback_port(is_udp, bound_port);
                }
                RUNTIME.sockets.write().insert(
                    s,
                    SockKind::NativeLoopback {
                        is_udp,
                        port: bound_port,
                    },
                );
                crate::net::ipfwd::note_local_port(s, bound_port);
            }
            return rc;
        }
        if let Some(ns) = to_slot_loopback(ip, st.loopback_base, st.loopback_span) {
            let rc = if ns != ip {
                // SAFETY: `parse_sa` succeeded so `name` is readable for `len.min(28)` bytes matching `v6`.
                let buf = unsafe { copy_with_addr(name, len, SocketAddrV4::new(ns, port), v6) };
                // SAFETY: `buf` is a 28-byte local sockaddr and length is clamped to 28.
                unsafe { real.call(s, buf.as_ptr(), len.min(28)) }
            } else {
                // SAFETY: Forwarding original `bind` arguments to the hooked real function.
                unsafe { real.call(s, name, len) }
            };
            if rc == 0 {
                let _err = LastErrorGuard::new();
                // SAFETY: `s` is a valid bound socket handle.
                let bound_port = if port != 0 { port } else { unsafe { real_sockname(s) }.map(|(a, _)| a.port()).unwrap_or(0) };
                RUNTIME.sockets.write().insert(s, SockKind::LoopbackBound { is_udp, orig_ip: ip, port: bound_port });
                crate::net::ipfwd::note_local_port(s, bound_port);
                if ip == Ipv4Addr::LOCALHOST {
                    board_port_op(st, is_udp, true, bound_port, true);
                }
                if ns != ip {
                    crate::log::throttled_key(("vlan lo bind", &ip, &bound_port), 2, |n| {
                        log!("vlan: isolated loopback bind {ip}:{bound_port} -> {ns}:{bound_port} (slot {}, n={n})", st.slot);
                    });
                }
            }
            return rc;
        }

        // SAFETY: Forwarding original `bind` arguments to the hooked real function.
        unsafe { real.call(s, name, len) }
    }
}

/// Binds a `DeferredTcp` socket onto `backing_ip:0` and promotes its `SOCKETS` entry
/// to `VlanBound`. Drops `SOCKETS` before calling WinSock or updating the map.
///
/// # Safety
/// `s` must be a valid Winsock socket handle.
pub(super) unsafe fn materialize_deferred_tcp(
    s: usize,
    backing_ip: Ipv4Addr,
) -> Option<Result<u16, i32>> {
    let Some(SockKind::DeferredTcp { v6 }) = RUNTIME.sockets.read().get(&s).copied() else {
        return None;
    };
    // SAFETY: Caller guarantees `s` is a valid Winsock socket handle.
    let rc = unsafe { real_bind_addr(s, SocketAddrV4::new(backing_ip, 0), v6) };
    if rc != 0 {
        return Some(Err(rc));
    }
    // SAFETY: `s` is a valid bound socket handle.
    let port = unsafe { real_sockname(s) }
        .map(|(a, _)| a.port())
        .unwrap_or(0);
    let mut map = RUNTIME.sockets.write();
    if matches!(map.get(&s), Some(SockKind::DeferredTcp { .. })) {
        map.insert(
            s,
            SockKind::VlanBound {
                is_udp: false,
                port,
                v6,
                mcast_loop: false,
            },
        );
    }
    Some(Ok(port))
}

crate::sys::ffi::ffi_fn! {
    #[inline(never)]
    pub(super) unsafe extern "system" fn detour_listen(s: usize, backlog: i32) -> i32 {
        let Some(real) = HOOKS.listen.get() else { return -1; };
        if bypassed() {
            // SAFETY: Forwarding original `listen` arguments to the hooked real function.
            return unsafe { real.call(s, backlog) };
        }
        let own = match own_socket_cached(s) {
            Some(own) => own,
            None => {
                let is_own = !is_tracked_socket(s) && caller_is_peerparty();
                note_socket_owner(s, is_own);
                is_own
            }
        };
        if !own
            && let Some(st) = state()
        {
            // SAFETY: `s` is a valid Winsock socket handle from `listen`.
            if let Some(res) = unsafe { materialize_deferred_tcp(s, st.backing_ip) } {
                match res {
                    Ok(port) => {
                        mark_lan_wanted();
                        board_port_op(st, false, false, port, true);
                    }
                    Err(rc) => return rc,
                }
            } else {
                let bound_port = match RUNTIME.sockets.read().get(&s).copied() {
                    Some(SockKind::VlanBound { is_udp: false, port, .. }) if port != 0 => Some(port),
                    _ => None,
                };
                if let Some(port) = bound_port {
                    mark_lan_wanted();
                    board_port_op(st, false, false, port, true);
                }
            }
        }
        // SAFETY: Forwarding original `listen` arguments to the hooked real function.
        unsafe { real.call(s, backlog) }
    }
}

crate::sys::ffi::ffi_fn! {
    #[inline(never)]
    pub(super) unsafe extern "system" fn detour_getsockname(s: usize, name: *mut u8, namelen: *mut i32) -> i32 {
        let Some(real) = HOOKS.getsockname.get() else { return -1; };
        if bypassed() {
            // SAFETY: Forwarding original `getsockname` arguments to the hooked real function.
            return unsafe { real.call(s, name, namelen) };
        }
        let own = match own_socket_cached(s) {
            Some(own) => own,
            None => {
                let is_own = !is_tracked_socket(s) && caller_is_peerparty();
                note_socket_owner(s, is_own);
                is_own
            }
        };
        if own {
            // SAFETY: Forwarding original `getsockname` arguments to the hooked real function.
            return unsafe { real.call(s, name, namelen) };
        }
        // Leave `DeferredTcp` unbound until `listen` or local-peer `rewrite_connect`
        // commits the socket to `backing_ip`, so `bind(0.0.0.0:0) -> getsockname() ->
        // ConnectEx(external_ip:port)` stays native.
        // SAFETY: Forwarding original `getsockname` arguments to the hooked real function.
        let rc = unsafe { real.call(s, name, namelen) };
        if rc == 0 {
            let _err = LastErrorGuard::new();
            // SAFETY: `real.call` succeeded so `name` and `namelen` hold the local socket address.
            unsafe { rewrite_local_addr(s, name, namelen) };
            return rc;
        }
        // `detour_bind` returned 0 for TCP `bind(0.0.0.0:0)` / `bind([::]:0)` without binding in
        // the kernel so external `ConnectEx` stays native. If the caller calls `getsockname`
        // before connecting or listening, synthesize the deferred unspecified sockaddr instead of
        // leaking `WSAEINVAL` (10022) from the unbound kernel socket.
        // SAFETY: `WSAGetLastError` reads the calling thread's Winsock error code.
        let wsa_err = unsafe { windows_sys::Win32::Networking::WinSock::WSAGetLastError() };
        if wsa_err == WSAEINVAL
            && !bypassed()
            && let Some(SockKind::DeferredTcp { v6 }) = RUNTIME.sockets.read().get(&s).copied()
        {
            // SAFETY: Forwarding caller's `name`/`namelen` pointers to populate the deferred sockaddr.
            return unsafe { write_unspecified_sockaddr(name, namelen, v6) };
        }
        rc
    }
}

const WSAEINVAL: i32 = 10022;

/// Writes an unspecified `sockaddr_in` (16 bytes) or `sockaddr_in6` (28 bytes) with port 0.
///
/// # Safety
/// If non-null, `namelen` must be valid for read/write of one `i32`, and `name` must be writable
/// for at least `*namelen` bytes when `*namelen > 0`.
unsafe fn write_unspecified_sockaddr(name: *mut u8, namelen: *mut i32, v6: bool) -> i32 {
    let req: i32 = if v6 { 28 } else { 16 };
    // SAFETY: Caller guarantees `namelen` is readable when non-null.
    if name.is_null() || namelen.is_null() || unsafe { *namelen } < req {
        // SAFETY: `WSASetLastError` sets the calling thread's Winsock error code.
        unsafe { WSASetLastError(WSAEFAULT) };
        return -1;
    }
    let family = if v6 { AF_INET6 } else { AF_INET };
    let len = req as usize;
    // SAFETY: Checked `name` is non-null and `*namelen >= req`.
    unsafe {
        std::ptr::write_bytes(name, 0, len);
        std::ptr::copy_nonoverlapping(family.to_le_bytes().as_ptr(), name, 2);
        *namelen = req;
    }
    0
}

crate::sys::ffi::ffi_fn! {
    #[inline(never)]
    pub(super) unsafe extern "system" fn detour_setsockopt(s: usize, level: i32, optname: i32, optval: *const u8, optlen: i32) -> i32 {
        let Some(real) = HOOKS.setsockopt.get() else { return -1; };
        if bypassed() {
            // SAFETY: Forwarding original `setsockopt` arguments to the hooked real function.
            return unsafe { real.call(s, level, optname, optval, optlen) };
        }
        let own = match own_socket_cached(s) {
            Some(own) => own,
            None => {
                let is_own = !is_tracked_socket(s) && caller_is_peerparty();
                note_socket_owner(s, is_own);
                is_own
            }
        };
        if own {
            // SAFETY: Forwarding original `setsockopt` arguments to the hooked real function.
            return unsafe { real.call(s, level, optname, optval, optlen) };
        }
        let Some(st) = state() else {
            // SAFETY: Forwarding original `setsockopt` arguments to the hooked real function.
            return unsafe { real.call(s, level, optname, optval, optlen) };
        };
        let vlan_port = match RUNTIME.sockets.read().get(&s).copied() {
            Some(SockKind::VlanBound { is_udp: true, port, .. }) => Some(port),
            _ => None,
        };
        if let Some(port) = vlan_port {
            if level == IPPROTO_IP {
                // `ip_mreq`: `{ imr_multiaddr: in_addr, imr_interface: in_addr }` (8 bytes).
                if (optname == IP_ADD_MEMBERSHIP || optname == IP_DROP_MEMBERSHIP) && !optval.is_null() && optlen >= 8 {
                    // SAFETY: Checked `optval` is non-null and `optlen >= 8`.
                    let b = unsafe { std::slice::from_raw_parts(optval, 8) };
                    if let &[b0, b1, b2, b3, ..] = b {
                        let group = Ipv4Addr::new(b0, b1, b2, b3);
                        let add = optname == IP_ADD_MEMBERSHIP;
                        board_mcast_op(st, group, port, add);
                        mark_lan_wanted();
                        crate::log::throttled_key(("vlan mcast", &group, &port), 2, |n| {
                            log!("vlan: {} multicast {group}:{port} on slot {} (n={n})", if add { "joined" } else { "left" }, st.slot);
                        });
                    }
                    return 0;
                }
                if optname == IP_MULTICAST_IF && !optval.is_null() && optlen >= 4 {
                    // SAFETY: Checked `optval` is non-null and `optlen >= 4`.
                    let b = unsafe { std::slice::from_raw_parts(optval, 4) };
                    if let &[b0, b1, b2, b3] = b {
                        let ip = Ipv4Addr::new(b0, b1, b2, b3);
                        if ip == st.virtual_ip {
                            let backing = st.backing_ip.octets();
                            // SAFETY: `backing` is a 4-byte local `in_addr` matching `optlen = 4`.
                            return unsafe { real.call(s, level, optname, backing.as_ptr(), 4) };
                        }
                    }
                }
                if optname == IP_MULTICAST_LOOP && !optval.is_null() && optlen >= 1 {
                    // SAFETY: Checked `optval` is non-null and `optlen >= 1`.
                    let bytes = unsafe { std::slice::from_raw_parts(optval, (optlen as usize).min(4)) };
                    let on = bytes.iter().any(|&b| b != 0);
                    if let Some(SockKind::VlanBound { mcast_loop, .. }) = RUNTIME.sockets.write().get_mut(&s) {
                        *mcast_loop = on;
                    }
                }
            }
            if level == SOL_SOCKET && optname == SO_BROADCAST {
                mark_lan_wanted();
            }
        }
        // SAFETY: Forwarding original `setsockopt` arguments to the hooked real function.
        unsafe { real.call(s, level, optname, optval, optlen) }
    }
}

crate::sys::ffi::ffi_fn! {
    #[inline(never)]
    pub(super) unsafe extern "system" fn detour_closesocket(s: usize) -> i32 {
        let Some(real) = HOOKS.closesocket.get() else { return -1; };
        // Always clear `OWN_SOCKETS`, `ipfwd`'s local port cache, and pending overlapped
        // receives even when bypassed so recycled Windows SOCKET handles never linger.
        // Forget pending receives *before* `real.call(s)` so Windows handle reuse cannot
        // drop a newly opened socket's entries; keep `own_sockets` and local-port cleanup
        // after `real.call(s)` so a concurrent `sendto` on the closing socket cannot
        // repopulate stale entries before the handle closes.
        if bypassed() {
            crate::net::ipfwd::forget_pending_socket(s);
            // SAFETY: Forwarding original `closesocket` argument to the hooked real function.
            let rc = unsafe { real.call(s) };
            let _err = LastErrorGuard::new();
            RUNTIME.own_sockets.write().remove(&s);
            crate::net::ipfwd::forget_local_port(s);
            return rc;
        }
        clear_aliased_peers(s);
        if let Some(st) = state() {
            let removed = {
                let mut m = RUNTIME.sockets.write();
                let k = m.remove(&s);
                let still_held = match k {
                    Some(SockKind::VlanBound { is_udp, port, .. }) => m
                        .values()
                        .any(|v| matches!(v, SockKind::VlanBound { is_udp: u, port: p, .. } if *u == is_udp && *p == port)),
                    Some(SockKind::LoopbackBound { is_udp, orig_ip, port }) if orig_ip == Ipv4Addr::LOCALHOST => m
                        .values()
                        .any(|v| matches!(v, SockKind::LoopbackBound { is_udp: u, orig_ip: ip, port: p } if *u == is_udp && *ip == Ipv4Addr::LOCALHOST && *p == port)),
                    _ => true,
                };
                k.filter(|_| !still_held)
            };
            if let Some(kind) = removed {
                match kind {
                    SockKind::VlanBound { is_udp, port, .. } => board_port_op(st, is_udp, false, port, false),
                    SockKind::LoopbackBound { is_udp, orig_ip, port } if orig_ip == Ipv4Addr::LOCALHOST => {
                        board_port_op(st, is_udp, true, port, false);
                    }
                    _ => {}
                }
            }
            // Release `EXT_UDP` lock before dropping `ext`: `ExtUdp` owns a `UdpSocket` whose
            // `Drop` calls `closesocket`, which would deadlock if `EXT_UDP` were still held.
            let ext = crate::sys::lock(&RUNTIME.ext_udp).remove(&s);
            if let Some(ext) = ext {
                ext.dead.store(true, Ordering::Relaxed);
                let _bypass = BypassGuard::enter();
                drop(ext);
            }
        }
        crate::net::ipfwd::forget_pending_socket(s);
        // SAFETY: Forwarding original `closesocket` argument to the hooked real function.
        let rc = unsafe { real.call(s) };
        let _err = LastErrorGuard::new();
        RUNTIME.own_sockets.write().remove(&s);
        crate::net::ipfwd::forget_local_port(s);
        rc
    }
}

const WSAEFAULT: i32 = 10014;

unsafe fn write_synthetic_hostname<T: Copy>(src: &[T], name: *mut T, namelen: i32, zero: T) -> i32 {
    if !name.is_null() && namelen > 0 && src.len() < namelen as usize {
        // SAFETY: Checked `name` is non-null and `src.len() + 1 <= namelen`.
        unsafe {
            std::ptr::copy_nonoverlapping(src.as_ptr(), name, src.len());
            *name.add(src.len()) = zero;
        }
        return 0;
    }
    // SAFETY: `WSASetLastError` sets the calling thread's Winsock error code.
    unsafe { WSASetLastError(WSAEFAULT) };
    -1
}

/// Writes a synthetic ANSI hostname into `name` if it fits with a NUL terminator.
///
/// # Safety
/// If `name` is non-null and `namelen > 0`, `name` must be writable for `namelen` bytes.
pub(super) unsafe fn write_synthetic_hostname_a(synth: &str, name: *mut u8, namelen: i32) -> i32 {
    // SAFETY: Caller upholds writability contract for `name` and `namelen`.
    unsafe { write_synthetic_hostname(synth.as_bytes(), name, namelen, 0u8) }
}

/// Writes a synthetic UTF-16 hostname into `name` if it fits with a NUL terminator.
///
/// # Safety
/// If `name` is non-null and `namelen > 0`, `name` must be writable for `namelen` `u16` code units.
pub(super) unsafe fn write_synthetic_hostname_w(synth: &str, name: *mut u16, namelen: i32) -> i32 {
    if !name.is_null() && namelen > 0 {
        let cap = namelen as usize;
        if synth.encode_utf16().count() < cap {
            let mut n = 0usize;
            for u in synth.encode_utf16() {
                // SAFETY: Checked `name` is non-null and total UTF-16 length + NUL fits in `cap`.
                unsafe { *name.add(n) = u };
                n += 1;
            }
            // SAFETY: Checked `name` is non-null and `n < cap` (`namelen`).
            unsafe { *name.add(n) = 0u16 };
            return 0;
        }
    }
    // SAFETY: `WSASetLastError` sets the calling thread's Winsock error code.
    unsafe { WSASetLastError(WSAEFAULT) };
    -1
}

crate::sys::ffi::ffi_fn! {
    #[inline(never)]
    pub(super) unsafe extern "system" fn detour_gethostname(name: *mut u8, namelen: i32) -> i32 {
        let Some(real) = HOOKS.gethostname.get() else { return -1; };
        if !caller_is_peerparty()
            && let Some(st) = state()
            && let Some(synth) = st.synthetic_hostname.as_deref()
        {
            // SAFETY: Caller passed `name`/`namelen` from `gethostname`.
            return unsafe { write_synthetic_hostname_a(synth, name, namelen) };
        }
        // SAFETY: Forwarding original `gethostname` arguments to the hooked real function.
        unsafe { real.call(name, namelen) }
    }
}

crate::sys::ffi::ffi_fn! {
    #[inline(never)]
    pub(super) unsafe extern "system" fn detour_gethostnamew(name: *mut u16, namelen: i32) -> i32 {
        let Some(real) = HOOKS.gethostnamew.get() else { return -1; };
        if !caller_is_peerparty()
            && let Some(st) = state()
            && let Some(synth) = st.synthetic_hostname.as_deref()
        {
            // SAFETY: Caller passed `name`/`namelen` from `GetHostNameW`.
            return unsafe { write_synthetic_hostname_w(synth, name, namelen) };
        }
        // SAFETY: Forwarding original `GetHostNameW` arguments to the hooked real function.
        unsafe { real.call(name, namelen) }
    }
}

// --- iphlpapi.dll adapter enumeration hooks -------------------------------------------

pub fn attach_iphlpapi(exports: &[Export]) -> usize {
    if !enabled() {
        return 0;
    }
    init();
    let mut n = 0;
    n += hook_one(exports, "GetAdaptersAddresses", |a| {
        arm(
            &HOOKS.get_adapters_addresses,
            // SAFETY: `a` is the `GetAdaptersAddresses` export from `iphlpapi.dll`.
            unsafe { std::mem::transmute::<*const (), GetAdaptersAddressesFn>(a) },
            detour_get_adapters_addresses,
            "GetAdaptersAddresses",
        )
    });
    n += hook_one(exports, "GetAdaptersInfo", |a| {
        arm(
            &HOOKS.get_adapters_info,
            // SAFETY: `a` is the `GetAdaptersInfo` export from `iphlpapi.dll`.
            unsafe { std::mem::transmute::<*const (), GetAdaptersInfoFn>(a) },
            detour_get_adapters_info,
            "GetAdaptersInfo",
        )
    });
    n += hook_one(exports, "GetIpAddrTable", |a| {
        arm(
            &HOOKS.get_ip_addr_table,
            // SAFETY: `a` is the `GetIpAddrTable` export from `iphlpapi.dll`.
            unsafe { std::mem::transmute::<*const (), GetIpAddrTableFn>(a) },
            detour_get_ip_addr_table,
            "GetIpAddrTable",
        )
    });
    n
}

pub(super) fn write_ip_str(dst: &mut [i8; 16], ip: Ipv4Addr) {
    use std::io::Write;
    let mut buf = [0u8; 15];
    let mut cur = &mut buf[..];
    let _ = write!(cur, "{ip}");
    let n = 15 - cur.len();
    dst.fill(0);
    for (d, b) in dst.iter_mut().zip(buf.iter().take(n)) {
        *d = *b as i8;
    }
}

fn array_elem_mut_ptr<T, const N: usize>(p: *mut [T; N]) -> *mut T {
    p.cast::<T>()
}

/// Rewrites `GetAdaptersAddresses` output so the primary non-loopback IPv4 adapter presents `virtual_ip` and `virtual_mac`.
///
/// # Safety
/// If `buf` is non-null, it must be the head of a valid linked list returned by `GetAdaptersAddresses`.
pub(super) unsafe fn rewrite_adapters_addresses(
    buf: *mut IP_ADAPTER_ADDRESSES_LH,
    virtual_ip: Ipv4Addr,
    virtual_mac: [u8; 6],
) {
    let mut primary_done = false;
    let mut p = buf;
    while !p.is_null() {
        // SAFETY: Linked-list node from `GetAdaptersAddresses` is valid and exclusively owned by caller.
        let a = unsafe { &mut *p };
        if a.IfType != IF_TYPE_SOFTWARE_LOOPBACK {
            let mut has_v4 = false;
            let mut u = a.FirstUnicastAddress;
            while !u.is_null() {
                // SAFETY: Unicast address list node from `GetAdaptersAddresses` is valid.
                let ua = unsafe { &mut *u };
                if !ua.Address.lpSockaddr.is_null()
                    && ua.Address.iSockaddrLength >= size_of::<SOCKADDR_IN>() as i32
                {
                    let sin_ptr = ua.Address.lpSockaddr.cast::<SOCKADDR_IN>();
                    // SAFETY: Checked `lpSockaddr` is non-null and length is at least `sizeof(SOCKADDR_IN)`.
                    let mut sin = unsafe { sin_ptr.read_unaligned() };
                    if sin.sin_family == AF_INET {
                        has_v4 = true;
                        sin.sin_addr = IN_ADDR {
                            S_un: windows_sys::Win32::Networking::WinSock::IN_ADDR_0 {
                                S_addr: u32::from_ne_bytes(virtual_ip.octets()),
                            },
                        };
                        // SAFETY: Checked `lpSockaddr` is non-null and length is at least `sizeof(SOCKADDR_IN)`.
                        unsafe { sin_ptr.write_unaligned(sin) };
                        ua.OnLinkPrefixLength = 12;
                    }
                }
                u = ua.Next;
            }
            if has_v4 {
                if !primary_done && a.OperStatus == IF_OPER_STATUS_UP {
                    a.PhysicalAddress[..6].copy_from_slice(&virtual_mac);
                    a.PhysicalAddressLength = 6;
                    let mut gw = a.FirstGatewayAddress;
                    while !gw.is_null() {
                        // SAFETY: Gateway address list node from `GetAdaptersAddresses` is valid.
                        let g = unsafe { &mut *gw };
                        if !g.Address.lpSockaddr.is_null()
                            && g.Address.iSockaddrLength >= size_of::<SOCKADDR_IN>() as i32
                        {
                            let sin_ptr = g.Address.lpSockaddr.cast::<SOCKADDR_IN>();
                            // SAFETY: Checked `lpSockaddr` is non-null and length is at least `sizeof(SOCKADDR_IN)`.
                            let mut sin = unsafe { sin_ptr.read_unaligned() };
                            if sin.sin_family == AF_INET {
                                sin.sin_addr = IN_ADDR {
                                    S_un: windows_sys::Win32::Networking::WinSock::IN_ADDR_0 {
                                        S_addr: u32::from_ne_bytes(VLAN_GATEWAY.octets()),
                                    },
                                };
                                // SAFETY: Checked `lpSockaddr` is non-null and length is at least `sizeof(SOCKADDR_IN)`.
                                unsafe { sin_ptr.write_unaligned(sin) };
                            }
                        }
                        gw = g.Next;
                    }
                    primary_done = true;
                } else if primary_done && a.OperStatus == IF_OPER_STATUS_UP {
                    a.OperStatus = IF_OPER_STATUS_DOWN;
                }
            }
        }
        p = a.Next;
    }
}

/// Rewrites `GetAdaptersInfo` output so only loopback and one virtual adapter are visible.
///
/// # Safety
/// If `buf` is non-null, it must be the head of a valid linked list returned by `GetAdaptersInfo`.
pub(super) unsafe fn rewrite_adapters_info(
    buf: *mut IP_ADAPTER_INFO,
    virtual_ip: Ipv4Addr,
    virtual_mac: [u8; 6],
) {
    let mut primary_done = false;
    let mut prev: *mut IP_ADAPTER_INFO = std::ptr::null_mut();
    let mut p = buf;
    while !p.is_null() {
        // SAFETY: Linked-list node from `GetAdaptersInfo` is valid and exclusively owned by caller.
        let a = unsafe { &mut *p };
        let next = a.Next;
        if a.Type == IF_TYPE_SOFTWARE_LOOPBACK {
            prev = p;
        } else if !primary_done {
            write_ip_str(&mut a.IpAddressList.IpAddress.String, virtual_ip);
            write_ip_str(&mut a.IpAddressList.IpMask.String, VLAN_MASK);
            a.IpAddressList.Next = std::ptr::null_mut();
            write_ip_str(&mut a.GatewayList.IpAddress.String, VLAN_GATEWAY);
            a.GatewayList.Next = std::ptr::null_mut();
            a.Address[..6].copy_from_slice(&virtual_mac);
            a.AddressLength = 6;
            primary_done = true;
            prev = p;
        } else if !prev.is_null() {
            // SAFETY: `prev` points to an earlier valid node in the same list.
            unsafe { (*prev).Next = next };
        }
        p = next;
    }
}

/// Rewrites `GetIpAddrTable` output to keep loopback/unspecified entries plus one virtual LAN entry.
///
/// # Safety
/// If `table` is non-null, it must point to a writable buffer of at least `buf_bytes` bytes containing a `MIB_IPADDRTABLE`.
pub(super) unsafe fn rewrite_ip_addr_table(
    table: *mut MIB_IPADDRTABLE,
    buf_bytes: usize,
    virtual_ip: Ipv4Addr,
) {
    let header_size = core::mem::offset_of!(MIB_IPADDRTABLE, table);
    if table.is_null() || buf_bytes < header_size {
        return;
    }
    // SAFETY: Checked `table` is non-null and `buf_bytes >= header_size`.
    let count = unsafe { (*table).dwNumEntries } as usize;
    if count == 0 {
        return;
    }
    let row_size = size_of::<windows_sys::Win32::NetworkManagement::IpHelper::MIB_IPADDRROW_XP>();
    let max_entries = (buf_bytes - header_size) / row_size;
    if max_entries == 0 {
        // SAFETY: Checked `table` is non-null and `buf_bytes >= header_size`.
        unsafe { (*table).dwNumEntries = 0 };
        return;
    }
    let count = count.min(max_entries);
    // SAFETY: Taking pointer to the flexible `table` array field within the valid buffer.
    let rows_ptr = array_elem_mut_ptr(unsafe { std::ptr::addr_of_mut!((*table).table) });
    // SAFETY: `count <= max_entries` fits within `buf_bytes - header_size`.
    let Some(rows) = (unsafe { crate::sys::ffi::bounded_slice_mut(rows_ptr, count, max_entries) })
    else {
        return;
    };
    let mut write_idx = 0usize;
    let mut done = false;
    for read_idx in 0..rows.len() {
        let Some(mut row) = rows.get(read_idx).copied() else {
            continue;
        };
        let ip = Ipv4Addr::from(row.dwAddr.to_ne_bytes());
        if ip.is_loopback() || ip.is_unspecified() {
            if let Some(slot) = rows.get_mut(write_idx) {
                *slot = row;
                write_idx += 1;
            }
        } else if !done {
            row.dwAddr = u32::from_ne_bytes(virtual_ip.octets());
            row.dwMask = u32::from_ne_bytes(VLAN_MASK.octets());
            if let Some(slot) = rows.get_mut(write_idx) {
                *slot = row;
                write_idx += 1;
            }
            done = true;
        }
    }
    // SAFETY: Checked `table` is non-null and `buf_bytes >= header_size`.
    unsafe { (*table).dwNumEntries = write_idx as u32 };
}

crate::sys::ffi::ffi_fn! {
    #[inline(never)]
    pub(super) unsafe extern "system" fn detour_get_adapters_addresses(
        family: u32,
        flags: u32,
        reserved: *mut core::ffi::c_void,
        buf: *mut IP_ADAPTER_ADDRESSES_LH,
        size: *mut u32,
    ) -> u32  {
        let Some(real) = HOOKS.get_adapters_addresses.get() else { return 1; };
        // SAFETY: Forwarding original `GetAdaptersAddresses` arguments to the hooked real function.
        let rc = unsafe { real.call(family, flags, reserved, buf, size) };
        if rc != 0 || buf.is_null() || caller_is_peerparty() {
            return rc;
        }
        let Some(st) = state() else { return rc };
        let _err = LastErrorGuard::new();
        // SAFETY: `real.call` succeeded and `buf` is non-null.
        unsafe { rewrite_adapters_addresses(buf, st.virtual_ip, st.virtual_mac) };
        rc
    }
}

crate::sys::ffi::ffi_fn! {
    #[inline(never)]
    pub(super) unsafe extern "system" fn detour_get_adapters_info(buf: *mut IP_ADAPTER_INFO, size: *mut u32) -> u32 {
        let Some(real) = HOOKS.get_adapters_info.get() else { return 1; };
        // SAFETY: Forwarding original `GetAdaptersInfo` arguments to the hooked real function.
        let rc = unsafe { real.call(buf, size) };
        if rc != 0 || buf.is_null() || caller_is_peerparty() {
            return rc;
        }
        let Some(st) = state() else { return rc };
        let _err = LastErrorGuard::new();
        // SAFETY: `real.call` succeeded and `buf` is non-null.
        unsafe { rewrite_adapters_info(buf, st.virtual_ip, st.virtual_mac) };
        rc
    }
}

crate::sys::ffi::ffi_fn! {
    #[inline(never)]
    pub(super) unsafe extern "system" fn detour_get_ip_addr_table(table: *mut MIB_IPADDRTABLE, size: *mut u32, order: i32) -> u32 {
        let Some(real) = HOOKS.get_ip_addr_table.get() else { return 1; };
        // SAFETY: Forwarding original `GetIpAddrTable` arguments to the hooked real function.
        let rc = unsafe { real.call(table, size, order) };
        if rc != 0 || table.is_null() || size.is_null() || caller_is_peerparty() {
            return rc;
        }
        // SAFETY: Checked `size` is non-null.
        let buf_bytes = unsafe { *size } as usize;
        let Some(st) = state() else { return rc };
        let _err = LastErrorGuard::new();
        // SAFETY: `real.call` succeeded and `table` is valid for `buf_bytes`.
        unsafe { rewrite_ip_addr_table(table, buf_bytes, st.virtual_ip) };
        rc
    }
}

pub(super) fn hook_one(
    exports: &[Export],
    name: &str,
    install: impl FnOnce(*const ()) -> bool,
) -> usize {
    crate::sys::detour::hook_one(exports, "vlan", name, install)
}

pub(super) fn arm<T>(slot: &DetourSlot<T>, target: T, detour: T, label: &str) -> bool
where
    T: retour::Function + Copy + Send + Sync + 'static,
{
    slot.arm(target, detour, "vlan", label)
}
