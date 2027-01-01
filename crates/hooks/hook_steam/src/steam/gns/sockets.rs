use super::connect::{
    LoopbackConnectParams, connect, connect_loopback, find_ip_listener, find_local_listen,
    ip_listener_server, is_local_ip, ports_presence,
};
use super::messages::{receive, receive_conn, send};
use super::state::{
    AVAILABLE, CLOSED_BY_PEER, CONNECTED, CONNECTING, CONTROL, CreateOpts, END_APP_GENERIC,
    INVALID_PARAM, INVALID_STATE, Listen, MAX_LANES, MAX_MESSAGE, NO_CONNECTION, OK,
    PENDING_AUTH_CLIENT, PENDING_AUTH_SERVER, PREFIX, STATE, State, Wait, info_of, lan, local_id,
    new_conn, new_handle, nonce, read_create_opts, server_side, set_state, text_into,
};
use super::types::{
    ConfigValue, ConnInfo, Identity, IpAddr, Message, RealTimeStatus, identity_steam_id, ip_addr,
    ipv4_of, peer_of_identity, status_of, steam_identity,
};
use super::{PeerId, c_char, log, my_steam_id, net, vtable_group};
use std::sync::atomic::Ordering;

// ---- ISteamNetworkingSockets ----

pub fn sockets(version: &str) -> Vec<(&'static str, usize)> {
    // 001 predates identities and virtual ports; its slots stay Steam's.
    if version == "SteamNetworkingSockets001" {
        return Vec::new();
    }
    sockets_table()
}

pub(super) fn listen(
    p2p_port: Option<i32>,
    ip_port: Option<u16>,
    opts: CreateOpts,
    server: bool,
) -> u32 {
    let (h, kv) = {
        let mut s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
        let h = new_handle(&mut s);
        if h == 0 {
            return 0;
        }
        s.listens.insert(
            h,
            Listen {
                p2p_port,
                ip_port,
                status_cb: opts.status_cb,
                user_data: opts.user_data,
                server,
            },
        );
        let kv = ip_port.map(|_| ports_presence(s.listens.values()));
        (h, kv)
    };
    if let Some(kv) = kv {
        net::set_presence("gns", kv);
    }
    log!(
        "steam-lan gns listen {h:#x} p2p={p2p_port:?} ip={ip_port:?}{}",
        if server { " (game server)" } else { "" }
    );
    h
}

/// Deferred LAN-side cleanup returned by [`close_conn`] so callers release
/// `STATE.inner` before acquiring `Lan.state`.
pub(super) struct CloseLanAction {
    peer: PeerId,
    socket: std::sync::Arc<str>,
    reason_payload: Option<Vec<u8>>,
}

impl CloseLanAction {
    pub(super) fn execute(self) {
        let Some(lan) = lan() else {
            return;
        };
        if let Some(why) = self.reason_payload {
            lan.send(
                self.peer,
                &self.socket,
                CONTROL,
                &why,
                peerparty_core::SendOpts::RELIABLE_NO_ACCEPT.with_allow_delayed(false),
            );
        }
        lan.close(self.peer, Some(&self.socket));
        lan.clear(Some(self.peer), Some(&self.socket));
    }
}

/// Ends a connection from our side: the peer hears why, the handle is gone.
/// Returns whether the connection existed along with any deferred LAN cleanup
/// that the caller must run after dropping `STATE.inner`.
pub(super) fn close_conn(
    s: &mut State,
    h: u32,
    reason: i32,
    debug: &str,
) -> (bool, Option<CloseLanAction>) {
    let reason = if reason == 0 { END_APP_GENERIC } else { reason };
    let Some(c) = s.conns.remove(&h) else {
        return (false, None);
    };
    if let Some(other) = c.pair {
        if let Some(o) = s.conns.get_mut(&other) {
            o.pair = None;
            o.end_reason = reason;
            o.end_debug = debug.into();
            set_state(s, other, CLOSED_BY_PEER);
        }
        return (true, None);
    }
    let lan_action = c.peer.map(|peer| {
        let reason_payload = (c.state == CONNECTED || c.state == CONNECTING).then(|| {
            let mut why = Vec::with_capacity(4 + debug.len());
            why.extend_from_slice(&reason.to_le_bytes());
            why.extend_from_slice(debug.as_bytes());
            why
        });
        CloseLanAction {
            peer,
            socket: c.socket,
            reason_payload,
        }
    });
    (true, lan_action)
}

const MAX_SEND_MANY: usize = 4096;

/// SendMessages takes ownership of the messages: each is released once sent, and a
/// failed one too unless the game asked to keep failures.
pub(super) fn send_many(n: i32, msgs: *const *mut Message, out: *mut i64, release_failed: bool) {
    if msgs.is_null() || n <= 0 {
        return;
    }
    let count = (n as usize).min(MAX_SEND_MANY);
    for i in 0..count {
        // SAFETY: Caller passes an array of `n` readable `*mut Message` pointers.
        let m = unsafe { *msgs.add(i) };
        if m.is_null() {
            if !out.is_null() {
                // SAFETY: When non-null, `out` points to a writable array of `n` `i64` results.
                unsafe { *out.add(i) = -(INVALID_PARAM as i64) };
            }
            continue;
        }
        // SAFETY: `m` is non-null and points to a valid `Message` owned by the caller for this call.
        let (conn, data, size, flags, lane) =
            unsafe { ((*m).conn, (*m).data, (*m).size, (*m).flags, (*m).lane) };
        let (r, number) = match usize::try_from(size).ok().and_then(|n| {
            // SAFETY: `data` and `n` come from a live `Message`; `bounded_bytes` rejects null/oversized lengths.
            unsafe { crate::sys::ffi::bounded_bytes(data, n, MAX_MESSAGE as usize) }
        }) {
            Some(body) => send(conn, body, flags, lane),
            None => (INVALID_PARAM, 0),
        };
        if r == INVALID_PARAM {
            crate::log_throttled!(5, |_| {
                log!(
                    "steam-lan gns SendMessages invalid param: conn={conn:#x} size={size} lane={lane} flags={flags:#x}"
                );
            });
        }
        if !out.is_null() {
            // SAFETY: When non-null, `out` points to a writable array of `n` `i64` results.
            unsafe { *out.add(i) = if r == OK { number } else { -(r as i64) } };
        }
        if r == OK || release_failed {
            // SAFETY: `m` is non-null and valid until released below.
            let release = unsafe { (*m).release };
            if let Some(release) = release {
                crate::sys::ffi::catch_ffi((), || {
                    // SAFETY: `release` is the message's own destructor; releasing it transfers ownership back.
                    unsafe { release(m) };
                });
            }
        }
    }
}

pub(super) fn make_socket_pair(
    this: usize,
    a: *mut u32,
    b: *mut u32,
    ia: *const Identity,
    ib: *const Identity,
) -> bool {
    if a.is_null() || b.is_null() {
        return false;
    }
    let server = server_side(this);
    // SAFETY: Caller passes valid or null `Identity` pointers for `ia` and `ib`.
    let id_a = unsafe { identity_steam_id(ia) }.unwrap_or(0);
    // SAFETY: Caller passes valid or null `Identity` pointer for `ib`.
    let id_b = unsafe { identity_steam_id(ib) }.unwrap_or(0);
    let mut s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
    let (ha, hb) = (new_handle(&mut s), new_handle(&mut s));
    if ha == 0 || hb == 0 {
        return false;
    }
    // Valve's CreateSocketPair: pPeerIdentity1 is the remote identity observed by
    // connection 1, and pPeerIdentity2 is the remote identity observed by connection 2.
    let user_data = s.default_user_data.unwrap_or(-1);
    for (h, other, remote_id) in [(ha, hb, id_a), (hb, ha, id_b)] {
        let mut c = new_conn(None, format!("{PREFIX}pair:{h:x}"), 0, 0, IpAddr::default());
        c.user_data = user_data;
        c.pair = Some(other);
        c.state = CONNECTED;
        c.server = server;
        c.remote_id = remote_id;
        s.conns.insert(h, c);
    }
    // SAFETY: Both `a` and `b` were checked non-null above and point to writable `u32` out-parameters.
    unsafe {
        *a = ha;
        *b = hb;
    }
    true
}

pub(super) fn sockets_table() -> Vec<(&'static str, usize)> {
    let mut out = sockets_conn_table();
    out.extend(sockets_data_table());
    out
}

vtable_group! {
    pub(super) fn sockets_conn_table() {
        "CreateListenSocketIP" pub(super) fn create_listen_ip(this: usize, addr: *const IpAddr, n: i32, opts: *const ConfigValue) -> u32 {
            let port = if addr.is_null() {
                0
            } else {
                // SAFETY: Non-null `addr` points to a readable `IpAddr`.
                unsafe { std::ptr::read_unaligned(addr) }.port
            };
            // SAFETY: Caller provides `n` valid `ConfigValue` entries at `opts` (or null when `n <= 0`).
            let copts = unsafe { read_create_opts(n, opts) };
            listen(None, Some(port), copts, server_side(this))
        }
        "CreateListenSocketIP~1" fn create_listen_ip_1(this: usize, addr: *const IpAddr) -> u32 {
            // SAFETY: Forwarding to `create_listen_ip` with `n = 0` and null `opts`.
            unsafe { create_listen_ip(this, addr, 0, std::ptr::null()) }
        }
        "ConnectByIPAddress" pub(super) fn connect_ip(this: usize, addr: *const IpAddr, n: i32, opts: *const ConfigValue) -> u32 {
            let a = if addr.is_null() {
                IpAddr::default()
            } else {
                // SAFETY: Non-null `addr` points to a readable `IpAddr`.
                unsafe { std::ptr::read_unaligned(addr) }
            };
            let ip = ipv4_of(&a);
            let port = a.port;
            // SAFETY: Caller provides `n` valid `ConfigValue` entries at `opts` (or null when `n <= 0`).
            let copts = unsafe { read_create_opts(n, opts) };
            let client_server = server_side(this);
            let socket = format!("{PREFIX}ip:{port}:{}", nonce());
            let explicit_loopback = ip.is_none() || ip.is_some_and(|v| v.is_loopback() || v.is_unspecified());
            if explicit_loopback || ip.is_some_and(is_local_ip) {
                let _ = my_steam_id();
                let mut s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
                if let Some((lh, lcb, lud, lserver)) = find_local_listen(&s, "ip", port as i64, None, explicit_loopback) {
                    let h = connect_loopback(
                        &mut s,
                        LoopbackConnectParams {
                            socket,
                            client_opts: copts,
                            addr: a,
                            client_server,
                            remote_id: 0,
                            listen_h: lh,
                            listen_cb: lcb,
                            listen_user_data: lud,
                            listen_server: lserver,
                        },
                    );
                    drop(s);
                    crate::steam::gs::note_join_activity();
                    return h;
                }
            }
            let remote_ip = ip.filter(|ip| !ip.is_loopback() && !ip.is_unspecified());
            let peer = find_ip_listener(remote_ip, port);
            let remote = peer.map_or(0, |p| ip_listener_server(p, port));
            let wait = Some(Wait::Ip(remote_ip, port));
            connect(peer, socket, copts, a, client_server, remote, wait)
        }
        "ConnectByIPAddress~1" fn connect_ip_1(this: usize, addr: *const IpAddr) -> u32 {
            // SAFETY: Forwarding to `connect_ip` with `n = 0` and null `opts`.
            unsafe { connect_ip(this, addr, 0, std::ptr::null()) }
        }
        "CreateListenSocketP2P" fn create_listen_p2p(this: usize, port: i32, n: i32, opts: *const ConfigValue) -> u32 {
            // SAFETY: Caller provides `n` valid `ConfigValue` entries at `opts` (or null when `n <= 0`).
            let copts = unsafe { read_create_opts(n, opts) };
            listen(Some(port), None, copts, server_side(this))
        }
        "CreateListenSocketP2P~1" fn create_listen_p2p_1(this: usize, port: i32) -> u32 {
            // SAFETY: Forwarding to `create_listen_p2p` with `n = 0` and null `opts`.
            unsafe { create_listen_p2p(this, port, 0, std::ptr::null()) }
        }
        "ConnectP2P" fn connect_p2p(this: usize, who: *const Identity, port: i32, n: i32, opts: *const ConfigValue) -> u32 {
            // SAFETY: Caller provides a valid or null `Identity` pointer at `who`.
            let peer = unsafe { peer_of_identity(who) };
            let addr = ip_addr(peer.and_then(|p| lan()?.peer_ip(p)), 0);
            // A game server's SteamID: it, not its host player, is who answers.
            // SAFETY: Caller provides a valid or null `Identity` pointer at `who`.
            let who_id = unsafe { identity_steam_id(who) };
            let remote = who_id
                .filter(|id| crate::steam::gs::is_server(*id))
                .unwrap_or(0);
            // SAFETY: Caller provides `n` valid `ConfigValue` entries at `opts` (or null when `n <= 0`).
            let copts = unsafe { read_create_opts(n, opts) };
            let client_server = server_side(this);
            let socket = if remote != 0 {
                format!("{PREFIX}p2p:{port}:gs:{}", nonce())
            } else {
                format!("{PREFIX}p2p:{port}:{}", nonce())
            };
            if peer.is_some() && peer == lan().map(|l| l.me()) {
                let _ = my_steam_id();
                let mut s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
                if let Some((lh, lcb, lud, lserver)) = find_local_listen(&s, "p2p", port as i64, Some(remote != 0), false) {
                    let h = connect_loopback(
                        &mut s,
                        LoopbackConnectParams {
                            socket,
                            client_opts: copts,
                            addr,
                            client_server,
                            remote_id: remote,
                            listen_h: lh,
                            listen_cb: lcb,
                            listen_user_data: lud,
                            listen_server: lserver,
                        },
                    );
                    drop(s);
                    crate::steam::gs::note_join_activity();
                    return h;
                }
                drop(s);
                return connect(None, socket, copts, addr, client_server, remote, None);
            }
            // A SteamID not known yet (an invite read before its sender's presence came
            // in) waits for them a few seconds, as Steam would while it found the route.
            let wait = who_id.filter(|&id| id != 0).map(Wait::Steam);
            connect(peer, socket, copts, addr, client_server, remote, wait)
        }
        "ConnectP2P~2" fn connect_p2p_2(this: usize, who: *const Identity, port: i32) -> u32 {
            // SAFETY: Forwarding to `connect_p2p` with `n = 0` and null `opts`.
            unsafe { connect_p2p(this, who, port, 0, std::ptr::null()) }
        }
        "AcceptConnection" pub(super) fn accept_connection(_this: usize, h: u32) -> i32 {
            let mut s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
            let Some(c) = s.conns.get(&h) else { return INVALID_PARAM };
            if c.listen == 0 || c.state != CONNECTING {
                return INVALID_STATE;
            }
            if let Some(other) = c.pair {
                set_state(&mut s, h, CONNECTED);
                set_state(&mut s, other, CONNECTED);
                log!("steam-lan gns accepted loopback {h:#x} <-> {other:#x}");
                return OK;
            }
            let (peer, socket) = (c.peer, c.socket.clone());
            drop(s);
            match (peer, lan()) {
                (Some(p), Some(lan)) => {
                    lan.accept(p, &socket);
                    log!("steam-lan gns accepted {h:#x}");
                    OK
                }
                _ => NO_CONNECTION,
            }
        }
        "CloseConnection" fn close_connection(_this: usize, h: u32, reason: i32, debug: *const c_char, _linger: bool) -> bool {
            let debug = crate::sys::read::cstr(debug as usize).unwrap_or_default();
            let (closed, lan_action) = close_conn(
                &mut crate::steam::lock_sdk(&STATE.inner, "steam.gns.s"),
                h,
                reason,
                &debug,
            );
            if let Some(action) = lan_action {
                action.execute();
            }
            log!("steam-lan gns close {h:#x} reason={reason} {debug:?} -> {closed}");
            closed
        }
        "CloseListenSocket" fn close_listen(_this: usize, h: u32) -> bool {
            let (kv, lan_actions) = {
                let mut s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
                if s.listens.remove(&h).is_none() {
                    return false;
                }
                // Its accepted connections close with it.
                let mine: Vec<u32> = s.conns.iter().filter(|(_, c)| c.listen == h).map(|(k, _)| *k).collect();
                let mut actions = Vec::new();
                for c in mine {
                    if let (_, Some(action)) = close_conn(&mut s, c, END_APP_GENERIC, "Listen socket closed") {
                        actions.push(action);
                    }
                }
                (ports_presence(s.listens.values()), actions)
            };
            for action in lan_actions {
                action.execute();
            }
            net::set_presence("gns", kv);
            true
        }
        "SetConnectionUserData" fn set_user_data(_this: usize, h: u32, data: i64) -> bool {
            match crate::steam::lock_sdk(&STATE.inner, "steam.gns.s").conns.get_mut(&h) {
                Some(c) => {
                    c.user_data = data;
                    true
                }
                None => false,
            }
        }
        "GetConnectionUserData" pub(super) fn get_user_data(_this: usize, h: u32) -> i64 {
            crate::steam::lock_sdk(&STATE.inner, "steam.gns.s").conns.get(&h).map_or(-1, |c| c.user_data)
        }
        "SetConnectionName" fn set_name(_this: usize, h: u32, name: *const c_char) {
            if let Some(c) = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s").conns.get_mut(&h) {
                c.name = crate::sys::read::cstr(name as usize).unwrap_or_default();
            }
        }
        "GetConnectionName" fn get_name(_this: usize, h: u32, buf: *mut c_char, len: i32) -> bool {
            let Ok(n) = usize::try_from(len) else { return false };
            if n == 0 || buf.is_null() {
                return false;
            }
            let Some(name) = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s").conns.get(&h).map(|c| c.name.clone()) else { return false };
            // SAFETY: `bounded_bytes_mut` validates non-null and bounds the writable buffer to 65536 bytes.
            let Some(dst) = (unsafe { crate::sys::ffi::bounded_bytes_mut(buf as *mut u8, n.min(65536), 65536) }) else {
                return false;
            };
            text_into(dst, &name);
            true
        }
    }
}

vtable_group! {
    fn sockets_data_table() {
        "SendMessageToConnection" pub(super) fn send_message(_this: usize, h: u32, data: *const u8, len: u32, flags: i32, out: *mut i64) -> i32 {
            // SAFETY: `bounded_bytes` rejects null pointers and caps length at `MAX_MESSAGE`.
            let Some(body) = (unsafe {
                crate::sys::ffi::bounded_bytes(data, len as usize, MAX_MESSAGE as usize)
            }) else {
                if !out.is_null() {
                    // SAFETY: Non-null `out` points to a writable `int64`.
                    unsafe { *out = 0 };
                }
                return INVALID_PARAM;
            };
            let (r, number) = send(h, body, flags, 0);
            if !out.is_null() {
                // SAFETY: Non-null `out` points to a writable `int64`.
                unsafe { *out = number };
            }
            r
        }
        "SendMessageToConnection~4" fn send_message_4(this: usize, h: u32, data: *const u8, len: u32, flags: i32) -> i32 {
            // SAFETY: Forwarding to `send_message` with null `out`.
            unsafe { send_message(this, h, data, len, flags, std::ptr::null_mut()) }
        }
        "SendMessages" fn send_messages(_this: usize, n: i32, msgs: *const *mut Message, out: *mut i64, delete_failed: bool) {
            send_many(n, msgs, out, delete_failed);
        }
        "SendMessages~3" fn send_messages_3(_this: usize, n: i32, msgs: *const *mut Message, out: *mut i64) {
            send_many(n, msgs, out, true);
        }
        "FlushMessagesOnConnection" fn flush_messages(_this: usize, h: u32) -> i32 {
            if crate::steam::lock_sdk(&STATE.inner, "steam.gns.s").conns.contains_key(&h) { OK } else { INVALID_PARAM }
        }
        "ReceiveMessagesOnConnection" fn receive_on_connection(_this: usize, h: u32, out: *mut *mut Message, max: i32) -> i32 {
            receive_conn(h, out, max)
        }
        "ReceiveMessagesOnListenSocket~3" fn receive_on_listen(_this: usize, l: u32, out: *mut *mut Message, max: i32) -> i32 {
            if !crate::steam::lock_sdk(&STATE.inner, "steam.gns.s").listens.contains_key(&l) {
                return -1;
            }
            receive(out, max, |s, c| s.conns.get(&c).is_some_and(|c| c.listen == l))
        }
        "ReceiveMessagesOnPollGroup" fn receive_on_poll_group(_this: usize, g: u32, out: *mut *mut Message, max: i32) -> i32 {
            if !crate::steam::lock_sdk(&STATE.inner, "steam.gns.s").groups.contains(&g) {
                return -1;
            }
            receive(out, max, |s, c| s.conns.get(&c).is_some_and(|c| c.group == g))
        }
        "GetConnectionInfo" fn get_connection_info(_this: usize, h: u32, out: *mut ConnInfo) -> bool {
            let _ = my_steam_id();
            let Some(info) = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s").conns.get(&h).map(info_of) else { return false };
            if !out.is_null() {
                // SAFETY: Non-null `out` points to a writable `ConnInfo`.
                unsafe { out.write(info) };
            }
            true
        }
        "GetConnectionRealTimeStatus" fn get_realtime_status(_this: usize, h: u32, out: *mut RealTimeStatus, lanes: i32, lane_out: *mut u8) -> i32 {
            let Some(state) = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s").conns.get(&h).map(|c| c.state) else { return INVALID_PARAM };
            let lane_bytes = if !lane_out.is_null() && lanes > 0 {
                let Some(bytes) = (lanes as usize).checked_mul(64).filter(|&b| b <= isize::MAX as usize) else {
                    return INVALID_PARAM;
                };
                bytes
            } else {
                0
            };
            if !out.is_null() {
                // SAFETY: Non-null `out` points to a writable `RealTimeStatus`.
                unsafe { out.write(status_of(state)) };
            }
            // SteamNetConnectionRealTimeLaneStatus_t: 64 bytes each, all quiet.
            if lane_bytes > 0 {
                // SAFETY: `lane_out` is non-null and caller allocates `lanes * 64` bytes.
                unsafe { std::ptr::write_bytes(lane_out, 0, lane_bytes) };
            }
            OK
        }
        /// The older SteamNetworkingQuickConnectionStatus shares the real-time status's
        /// fields up to the queue time; only that much is written.
        "GetQuickConnectionStatus~2" fn get_quick_status(_this: usize, h: u32, out: *mut u8) -> bool {
            let Some(state) = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s").conns.get(&h).map(|c| c.state) else { return false };
            if !out.is_null() {
                let st = status_of(state);
                // SAFETY: `RealTimeStatus` is larger than 56 bytes and non-null `out` points to a writable quick status struct.
                unsafe { std::ptr::copy_nonoverlapping(&st as *const RealTimeStatus as *const u8, out, 56) };
            }
            true
        }
        "GetDetailedConnectionStatus" fn get_detailed_status(_this: usize, h: u32, buf: *mut c_char, len: i32) -> i32 {
            let Some(c) = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s").conns.get(&h).map(|c| format!("PeerParty LAN connection on {} (state {})", c.socket, c.state)) else {
                return -1;
            };
            if buf.is_null() || len <= c.len() as i32 {
                return c.len() as i32 + 1;
            }
            let Some(dst) = (
                // SAFETY: `bounded_bytes_mut` validates non-null and caps length at 65536 bytes.
                unsafe { crate::sys::ffi::bounded_bytes_mut(buf as *mut u8, (len as usize).min(65536), 65536) }
            ) else {
                return c.len() as i32 + 1;
            };
            text_into(dst, &c);
            0
        }
        "GetListenSocketAddress" fn get_listen_address(_this: usize, h: u32, out: *mut IpAddr) -> bool {
            let Some(port) = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s").listens.get(&h).and_then(|l| l.ip_port) else { return false };
            if !out.is_null() {
                let ip = std::net::IpAddr::V4(crate::steam::gs::local_ipv4());
                // SAFETY: Non-null `out` points to a writable `IpAddr`.
                unsafe { std::ptr::write_unaligned(out, ip_addr(Some(ip), port)) };
            }
            true
        }
        "CreateSocketPair" | "CreateSocketPair~5" pub(super) fn create_socket_pair(this: usize, a: *mut u32, b: *mut u32, _loopback: bool, ia: *const Identity, ib: *const Identity) -> bool {
            make_socket_pair(this, a, b, ia, ib)
        }
        "CreateSocketPair~3" fn create_socket_pair_3(this: usize, a: *mut u32, b: *mut u32, _loopback: bool) -> bool {
            make_socket_pair(this, a, b, std::ptr::null(), std::ptr::null())
        }
        "ConfigureConnectionLanes" pub(super) fn configure_lanes(_this: usize, h: u32, n: i32, _p: *const i32, _w: *const u16) -> i32 {
            let mut s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
            let Some(c) = s.conns.get_mut(&h) else {
                return NO_CONNECTION;
            };
            if c.state != CONNECTED && c.state != CONNECTING {
                return INVALID_STATE;
            }
            if n <= 0 || n > MAX_LANES as i32 || (n as u16) < c.lanes {
                return INVALID_PARAM;
            }
            c.lanes = n as u16;
            OK
        }
        "GetIdentity" fn get_identity(this: usize, out: *mut Identity) -> bool {
            let id = local_id(crate::steam::obj::is_server(this));
            if !out.is_null() {
                // SAFETY: Non-null `out` points to a writable `Identity`.
                unsafe { std::ptr::write_unaligned(out, steam_identity(id)) };
            }
            id != 0
        }
        "InitAuthentication" pub(super) fn init_authentication(this: usize) -> i32 {
            let bit = if server_side(this) {
                PENDING_AUTH_SERVER
            } else {
                PENDING_AUTH_CLIENT
            };
            STATE.pending_ready.fetch_or(bit, Ordering::Release);
            AVAILABLE
        }
        "GetAuthenticationStatus" fn get_auth_status(_this: usize, out: *mut u8) -> i32 {
            // SteamNetAuthenticationStatus_t: availability, then a 256-byte message.
            if !out.is_null() {
                // SAFETY: Non-null `out` points to a 260-byte `SteamNetAuthenticationStatus_t` buffer.
                unsafe {
                    std::ptr::write_bytes(out, 0, 260);
                    *(out as *mut i32) = AVAILABLE;
                }
            }
            AVAILABLE
        }
        "CreatePollGroup" fn create_poll_group(_this: usize) -> u32 {
            let mut s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
            let g = new_handle(&mut s);
            if g == 0 {
                return 0;
            }
            s.groups.insert(g);
            g
        }
        "DestroyPollGroup" fn destroy_poll_group(_this: usize, g: u32) -> bool {
            let mut s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
            if !s.groups.remove(&g) {
                return false;
            }
            for c in s.conns.values_mut().filter(|c| c.group == g) {
                c.group = 0;
            }
            true
        }
        "SetConnectionPollGroup" fn set_poll_group(_this: usize, h: u32, g: u32) -> bool {
            let mut s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
            if g != 0 && !s.groups.contains(&g) {
                return false;
            }
            match s.conns.get_mut(&h) {
                Some(c) => {
                    c.group = g;
                    true
                }
                None => false,
            }
        }
        "RunCallbacks" fn run_callbacks(_this: usize) { let _ = std::panic::catch_unwind(crate::steam::abi::pump); }
    }
}
