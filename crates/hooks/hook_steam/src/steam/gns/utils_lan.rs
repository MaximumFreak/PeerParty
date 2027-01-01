use super::messages::*;
use super::sockets::*;
use super::*;

// ---- ISteamNetworkingUtils ----

/// SteamRelayNetworkStatus_t, all available.
const fn relay_array() -> [u8; 16 + 256] {
    let avail = AVAILABLE.to_le_bytes();
    let mut b = [0u8; 16 + 256];
    b[0] = avail[0];
    b[1] = avail[1];
    b[2] = avail[2];
    b[3] = avail[3];
    b[8] = avail[0];
    b[9] = avail[1];
    b[10] = avail[2];
    b[11] = avail[3];
    b[12] = avail[0];
    b[13] = avail[1];
    b[14] = avail[2];
    b[15] = avail[3];
    b
}

pub(super) fn relay_bytes() -> Vec<u8> {
    relay_array().to_vec()
}

pub(super) fn pending_relay_bits(server: bool, server_used: bool) -> u8 {
    let mut bits = if server {
        PENDING_RELAY_SERVER
    } else {
        PENDING_RELAY_CLIENT
    };
    // `ISteamNetworkingUtils` is a process-global singleton (`server == false`), so when a
    // game server is active also queue its relay callback.
    if server_used {
        bits |= PENDING_RELAY_SERVER;
    }
    bits
}

vtable_group! {
    pub fn utils() {
        "AllocateMessage" fn allocate_message_vmethod(_this: usize, cb: i32) -> *mut Message {
            allocate_message(cb)
        }
        "GetRelayNetworkStatus" pub(super) fn relay_status(this: usize, out: *mut u8) -> i32 {
            if !out.is_null() {
                let b = relay_array();
                // SAFETY: Non-null `out` points to a caller-allocated `SteamRelayNetworkStatus_t` buffer (`b.len()` bytes).
                unsafe { std::ptr::copy_nonoverlapping(b.as_ptr(), out, b.len()) };
            } else {
                // `InitRelayNetworkAccess()` is an inline helper that calls
                // `GetRelayNetworkStatus(nullptr)`: queue a status callback on the next tick.
                let bits = pending_relay_bits(
                    server_side(this),
                    STATE.server_used.load(Ordering::Relaxed),
                );
                STATE.pending_ready.fetch_or(bits, Ordering::Release);
            }
            AVAILABLE
        }
        "GetLocalPingLocation" fn local_ping_location(_this: usize, out: *mut u8) -> f32 {
            if !out.is_null() {
                // SAFETY: Non-null `out` points to a 512-byte `SteamNetworkPingLocation_t` buffer.
                unsafe { std::ptr::write_bytes(out, 0, 512) };
            }
            1.0
        }
        "EstimatePingTimeBetweenTwoLocations" fn ping_between(_this: usize, _a: *const u8, _b: *const u8) -> i32 { 1 }
        "EstimatePingTimeFromLocalHost" fn ping_from_here(_this: usize, _a: *const u8) -> i32 { 1 }
        "ConvertPingLocationToString" fn ping_location_string(_this: usize, _loc: *const u8, buf: *mut c_char, len: i32) {
            if let Ok(n) = usize::try_from(len)
                && n > 0
                && let Some(dst) = (
                    // SAFETY: `bounded_bytes_mut` checks for null and caps length at 65536.
                    unsafe { crate::sys::ffi::bounded_bytes_mut(buf as *mut u8, n.min(65536), 65536) }
                )
            {
                text_into(dst, "lan");
            }
        }
        "ParsePingLocationString" fn parse_ping_location(_this: usize, _s: *const c_char, out: *mut u8) -> bool {
            if !out.is_null() {
                // SAFETY: Non-null `out` points to a 512-byte `SteamNetworkPingLocation_t` buffer.
                unsafe { std::ptr::write_bytes(out, 0, 512) };
            }
            true
        }
        "CheckPingDataUpToDate" pub(super) fn ping_up_to_date(this: usize, age: f32) -> bool {
            // `ISteamNetworkingUtils::InitRelayNetworkAccess()` inlines to
            // `CheckPingDataUpToDate(1e10f)` in Valve's headers.
            if age >= 1e9 {
                let bits = pending_relay_bits(
                    server_side(this),
                    STATE.server_used.load(Ordering::Relaxed),
                );
                STATE.pending_ready.fetch_or(bits, Ordering::Release);
            }
            true
        }
        "GetPingToDataCenter" fn ping_to_data_center(_this: usize, _pop: u32, via: *mut u32) -> i32 {
            if !via.is_null() {
                // SAFETY: Non-null `via` points to a writable `SteamNetworkingPOPID`.
                unsafe { *via = 0 };
            }
            1
        }
        "GetDirectPingToPOP" fn ping_to_pop(_this: usize, _pop: u32) -> i32 { 1 }
        "GetLocalTimestamp" fn local_timestamp(_this: usize) -> i64 { now_us() }
        /// Callback functions for our objects (or global ones) are kept here; everything
        /// else, and the global ones too, still goes to Steam.
        "SetConfigValue" pub(super) fn set_config_value(this: usize, value: i32, scope: i32, obj: isize, kind: i32, arg: *const u8) -> bool {
            if (CB_STATUS..=CB_SESSION_FAILED).contains(&value) && kind == CONFIG_PTR {
                let f = if arg.is_null() {
                    0
                } else {
                    // SAFETY: When `kind == CONFIG_PTR` and `arg` is non-null, it points to a function pointer.
                    unsafe { std::ptr::read_unaligned(arg as *const usize) }
                };
                let mut s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
                let h = obj as u32;
                match scope {
                    SCOPE_GLOBAL => {
                        s.global.insert(value, f);
                    }
                    SCOPE_LISTEN => {
                        if let Some(l) = s.listens.get_mut(&h) {
                            if value == CB_STATUS {
                                l.status_cb = f;
                            }
                            return true;
                        }
                    }
                    SCOPE_CONNECTION => {
                        if let Some(c) = s.conns.get_mut(&h) {
                            if value == CB_STATUS {
                                c.status_cb = f;
                            }
                            return true;
                        }
                    }
                    _ => {}
                }
            } else if value == CONFIG_USER_DATA
                && (kind == CONFIG_INT64 || kind == CONFIG_INT32 || arg.is_null())
            {
                let v = (!arg.is_null()).then(|| {
                    // SAFETY: `arg` is non-null and `kind` specifies an `i32` or `i64` config value.
                    unsafe {
                        if kind == CONFIG_INT32 {
                            i64::from(std::ptr::read_unaligned(arg as *const i32))
                        } else {
                            std::ptr::read_unaligned(arg as *const i64)
                        }
                    }
                });
                let mut s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
                let h = obj as u32;
                match scope {
                    SCOPE_GLOBAL => {
                        s.default_user_data = v;
                    }
                    SCOPE_LISTEN => {
                        if let Some(l) = s.listens.get_mut(&h) {
                            l.user_data = v;
                            return true;
                        }
                    }
                    SCOPE_CONNECTION => {
                        if let Some(c) = s.conns.get_mut(&h) {
                            let Some(v) = v else {
                                return false;
                            };
                            c.user_data = v;
                            return true;
                        }
                    }
                    _ => {}
                }
            }
            call_real!(this, "SetConfigValue", fn(i32, i32, isize, i32, *const u8) -> bool, true, value, scope, obj, kind, arg)
        }
    }
}

// ---- LAN events ----

/// The game-side callback for `which`, set globally, or 0 for Steam's callback.
pub(super) fn global_cb(which: i32) -> usize {
    crate::steam::lock_sdk(&STATE.inner, "steam.gns.s")
        .global
        .get(&which)
        .copied()
        .unwrap_or(0)
}

/// Sends a GNS callback to the game's global handler or Steam's dispatch (`server` selects game server).
pub(super) fn post_to(server: bool, which: i32, id: i32, mut data: Vec<u8>) {
    let f = global_cb(which);
    if f != 0 {
        // SAFETY: `f` is a non-zero callback function pointer registered by the game via `SetConfigValue`.
        let f: unsafe extern "C" fn(*mut u8) = unsafe { std::mem::transmute(f) };
        // SAFETY: `data` is a valid mutable buffer matching the expected callback struct layout.
        unsafe { f(data.as_mut_ptr()) };
    } else {
        crate::steam::inject_to(server, id, data);
    }
}

pub(super) fn auth_bytes() -> Vec<u8> {
    let mut auth = Vec::with_capacity(260);
    auth.extend_from_slice(&AVAILABLE.to_le_bytes());
    auth.resize(260, 0);
    auth
}

pub(super) fn announce_ready(server: bool) {
    post_to(server, CB_RELAY, RELAY_STATUS, relay_bytes());
    post_to(server, CB_AUTH, AUTH_STATUS, auth_bytes());
}

/// Resets game-server GNS state when the local game server logs off or shuts down so a
/// restarted listen server in the same process receives ready callbacks again and stale
/// server listen sockets don't linger.
pub(super) fn cleanup_server(s: &mut State) -> (bool, Vec<CloseLanAction>) {
    let conns: Vec<u32> = s
        .conns
        .iter()
        .filter(|(_, c)| c.server)
        .map(|(h, _)| *h)
        .collect();
    let mut actions = Vec::new();
    for h in conns {
        if let (_, Some(action)) = close_conn(s, h, END_APP_GENERIC, "server shut down") {
            actions.push(action);
        }
    }
    let had_ip = s.listens.values().any(|l| l.server && l.ip_port.is_some());
    s.listens.retain(|_, l| !l.server);
    (had_ip, actions)
}

pub fn on_server_shutdown() {
    STATE.server_used.store(false, Ordering::Relaxed);
    STATE.server_announced.store(false, Ordering::Relaxed);
    STATE.pending_ready.fetch_and(
        !(PENDING_AUTH_SERVER | PENDING_RELAY_SERVER),
        Ordering::AcqRel,
    );
    let (kv, lan_actions) = {
        let mut s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
        let (had_ip, actions) = cleanup_server(&mut s);
        let kv = had_ip.then(|| ports_presence(s.listens.values()));
        (kv, actions)
    };
    for action in lan_actions {
        action.execute();
    }
    if let Some(kv) = kv {
        net::set_presence("gns", kv);
    }
}

/// Runs from the game's Steam dispatch: close reasons that arrived, then status
/// changes waiting for the game.
pub fn tick() {
    let mut announced_client = false;
    if !STATE.announced.load(Ordering::Relaxed)
        && (crate::steam::obj::seen("SteamNetworkingSockets").is_some()
            || crate::steam::obj::seen("SteamNetworkingUtils").is_some())
    {
        STATE.announced.store(true, Ordering::Relaxed);
        announce_ready(false);
        announced_client = true;
    }
    // A dedicated server never fetches the game's interfaces: tell its own dispatch.
    let mut announced_server = false;
    if STATE.server_used.load(Ordering::Relaxed)
        && !STATE.server_announced.swap(true, Ordering::Relaxed)
    {
        announce_ready(true);
        announced_server = true;
    }
    let mut pending = STATE.pending_ready.swap(0, Ordering::AcqRel);
    if announced_client {
        pending &= !(PENDING_AUTH_CLIENT | PENDING_RELAY_CLIENT);
    }
    if announced_server {
        pending &= !(PENDING_AUTH_SERVER | PENDING_RELAY_SERVER);
    }
    let relay_client = pending & PENDING_RELAY_CLIENT != 0;
    let relay_server = pending & PENDING_RELAY_SERVER != 0;
    if relay_client && relay_server && global_cb(CB_RELAY) != 0 {
        post_to(false, CB_RELAY, RELAY_STATUS, relay_bytes());
    } else {
        if relay_client {
            post_to(false, CB_RELAY, RELAY_STATUS, relay_bytes());
        }
        if relay_server {
            post_to(true, CB_RELAY, RELAY_STATUS, relay_bytes());
        }
    }
    if pending & PENDING_AUTH_CLIENT != 0 {
        post_to(false, CB_AUTH, AUTH_STATUS, auth_bytes());
    }
    if pending & PENDING_AUTH_SERVER != 0 {
        post_to(true, CB_AUTH, AUTH_STATUS, auth_bytes());
    }
    if let Some(lan) = lan() {
        const BATCH_LIMIT: usize = 256;
        let mut batch = Vec::new();
        loop {
            batch.clear();
            if lan.receive_batch_where_channel(
                BATCH_LIMIT,
                |ch, s| ch == CONTROL && s.starts_with(PREFIX),
                &mut batch,
            ) == 0
            {
                break;
            }
            let mut s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
            for p in batch.drain(..) {
                let h = s
                    .conns
                    .iter()
                    .find(|(_, c)| c.peer == Some(p.peer) && c.socket == p.socket)
                    .map(|(h, _)| *h);
                if let Some(h) = h
                    && let Some((hdr, rest)) = p.data.split_first_chunk::<4>()
                    && let Some(c) = s.conns.get_mut(&h)
                {
                    c.end_reason = i32::from_le_bytes(*hdr);
                    c.end_debug = String::from_utf8_lossy(rest).into_owned();
                }
            }
        }
    }
    retry_waiting();
    flush();
}

pub fn on_event(ev: &Event) {
    match ev {
        Event::ChanRequest { peer, socket } if socket.starts_with(PREFIX) => {
            incoming(*peer, socket);
        }
        Event::ChanOpen { peer, socket } if socket.starts_with(PREFIX) => {
            let mut s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
            if let Some(h) = find(&s, *peer, socket) {
                set_state(&mut s, h, CONNECTED);
            }
        }
        Event::ChanClosed {
            peer,
            socket,
            reason,
        } if socket.starts_with(PREFIX) => {
            let mut s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
            let Some(h) = find(&s, *peer, socket) else {
                return;
            };
            let Some(c) = s.conns.get_mut(&h) else { return };
            let (state, end) = match reason {
                CloseReason::Lost => (PROBLEM, END_REMOTE_TIMEOUT),
                _ if c.state == CONNECTING && c.listen == 0 => (CLOSED_BY_PEER, END_NO_CONNECTION),
                _ => (CLOSED_BY_PEER, END_APP_GENERIC),
            };
            if c.end_reason == 0 {
                c.end_reason = end;
            }
            set_state(&mut s, h, state);
        }
        Event::ChanRequest { peer, socket } if socket == MSG_SOCKET => {
            log!("steam-lan messages session request from {peer}");
            post_to(
                false,
                CB_SESSION_REQUEST,
                SESSION_REQUEST,
                bytes(&steam_identity(steam_id(*peer))),
            );
        }
        Event::ChanClosed {
            peer,
            socket,
            reason,
        } if socket == MSG_SOCKET => {
            crate::steam::lock_sdk(&STATE.inner, "steam.gns.s").remove_session(peer);
            if matches!(reason, CloseReason::Lost) {
                log!(
                    "steam-lan messages session with {} failed: PeerParty lost the player (SteamNetworkingMessagesSessionFailed_t to the game)",
                    steam_id(*peer)
                );
                let mut info = session_conn_info(*peer, PROBLEM);
                info.end_reason = END_REMOTE_TIMEOUT;
                post_to(false, CB_SESSION_FAILED, SESSION_FAILED, bytes(&info));
            }
        }
        Event::PeerLeft(peer) => {
            crate::steam::lock_sdk(&STATE.inner, "steam.gns.s").remove_session(peer);
        }
        _ => {}
    }
}

pub(super) fn find(s: &State, peer: PeerId, socket: &str) -> Option<u32> {
    s.conns
        .iter()
        .find(|(_, c)| c.peer == Some(peer) && c.socket.as_ref() == socket)
        .map(|(h, _)| *h)
}

/// A LAN player connecting to one of our listen sockets: a Connecting connection
/// until the game accepts it, or turned away if nothing listens there.
pub(super) fn incoming(peer: PeerId, socket: &str) {
    let Some(lan) = lan() else { return };
    let mut parts = socket.get(PREFIX.len()..).unwrap_or("").split(':');
    let (kind, port) = (
        parts.next().unwrap_or(""),
        parts.next().and_then(|p| p.parse::<i64>().ok()),
    );
    let prefer_server = if kind == "p2p" && parts.next() == Some("gs") {
        Some(true)
    } else {
        None
    };
    let _ = my_steam_id();
    let mut s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
    let listen = port.and_then(|p| find_local_listen(&s, kind, p, prefer_server, true));
    let Some((listen, cb, listen_user_data, server)) = listen else {
        drop(s);
        log!("steam-lan gns {peer} asked for {socket}; nothing listens there");
        lan.close(peer, Some(socket));
        return;
    };
    let cb = if cb != 0 {
        cb
    } else {
        s.global.get(&CB_STATUS).copied().unwrap_or(0)
    };
    let addr = ip_addr(
        lan.peer_ip(peer),
        if kind == "ip" {
            port.unwrap_or(0) as u16
        } else {
            0
        },
    );
    let h = new_handle(&mut s);
    if h == 0 {
        drop(s);
        log!(
            "steam-lan gns: connection handle table full; dropping incoming from {peer} on {socket}"
        );
        lan.close(peer, Some(socket));
        return;
    }
    let mut c = new_conn(
        Some(peer),
        std::sync::Arc::<str>::from(socket),
        listen,
        cb,
        addr,
    );
    c.user_data = listen_user_data.or(s.default_user_data).unwrap_or(-1);
    c.server = server;
    s.conns.insert(h, c);
    set_state(&mut s, h, CONNECTING);
    log!(
        "steam-lan gns incoming {h:#x} from {peer} on {socket}{}",
        if server { " (game server)" } else { "" }
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_batch_filter_matches_channel_and_prefix() {
        let ok_socket = format!("{PREFIX}p2p:1");
        assert!(ok_socket.starts_with(PREFIX));
        assert!(!"other:p2p:1".starts_with(PREFIX));
        let ch_ok = |ch: u8, s: &str| ch == CONTROL && s.starts_with(PREFIX);
        assert!(ch_ok(CONTROL, &ok_socket));
        assert!(!ch_ok(CONTROL.wrapping_add(1), &ok_socket));
        assert!(!ch_ok(CONTROL, "other:p2p:1"));
    }
}
