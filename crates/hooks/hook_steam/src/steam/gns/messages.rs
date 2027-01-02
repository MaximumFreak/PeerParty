use super::state::{
    CONNECTED, CONNECTING, CONTROL, INVALID_PARAM, LIMIT_EXCEEDED, MAX_LANES, MAX_MESSAGE,
    MSG_SOCKET, NO_CONNECTION, NONE, OK, SEND_RELIABLE, STATE, State, info_of, lan, new_conn,
    now_us, remote_of,
};
use super::types::{
    ConnInfo, Identity, Message, RealTimeStatus, ip_addr, peer_of_identity, status_of,
    steam_identity,
};
use super::{PeerId, log, steam_id, vtable_group};
use peerparty_core::Packet;
use std::cell::RefCell;
use std::collections::HashMap;

// ---- messages handed to the game ----

crate::sys::ffi::ffi_fn! {
    /// No-op `m_pfnFreeData` for messages allocated with `AllocateMessage(cb > 0)`:
    /// `Owned.data` is freed when `release_message` drops `Box<Owned>`.
    unsafe extern "C" fn free_owned_data(_m: *mut Message) {}
}

crate::sys::ffi::ffi_fn! {
    /// # Safety
    /// `m` must be null or a pointer previously returned by `hand_out` or `allocate_message`
    /// that has not yet been released.
    pub(super) unsafe extern "C" fn release_message(m: *mut Message) {
        if !m.is_null() {
            // SAFETY: `m` is non-null and live until `Box::from_raw` drops it below.
            let free_data = unsafe { (*m).free_data.take() };
            if let Some(free_data) = free_data {
                crate::sys::ffi::catch_ffi((), || {
                    // SAFETY: `free_data` is the caller- or allocator-provided buffer destructor.
                    unsafe { free_data(m) };
                });
            }
            // SAFETY: Caller guarantees `m` was allocated by `Box::into_raw` as `Box<Owned>`
            // in `hand_out` or `allocate_message`.
            drop(unsafe { Box::from_raw(m as *mut Owned) });
        }
    }
}

pub(super) const MAX_ALLOCATE_MESSAGE: i32 = 16 * 1024 * 1024;

/// Allocates a zero-initialized `SteamNetworkingMessage_t` for `ISteamNetworkingUtils::AllocateMessage`.
/// When `cb == 0`, no payload buffer is allocated (`m_pData = null`, `m_pfnFreeData = null`) so
/// the caller can attach its own buffer and `m_pfnFreeData` callback before passing the message
/// to `ISteamNetworkingSockets::SendMessages`.
pub(super) fn allocate_message(cb: i32) -> *mut Message {
    if !(0..=MAX_ALLOCATE_MESSAGE).contains(&cb) {
        return std::ptr::null_mut();
    }
    let data = if cb == 0 {
        Vec::new()
    } else {
        vec![0u8; cb as usize]
    };
    let mut o = Box::new(Owned {
        msg: Message {
            data: std::ptr::null_mut(),
            size: cb,
            conn: 0,
            identity: Identity {
                kind: 0,
                size: 0,
                data: [0; 128],
            },
            conn_user_data: 0,
            time: 0,
            number: 0,
            free_data: (cb > 0).then_some(free_owned_data as unsafe extern "C" fn(*mut Message)),
            release: Some(release_message),
            channel: 0,
            flags: 0,
            user_data: 0,
            lane: 0,
            pad: 0,
        },
        data,
    });
    if cb > 0 {
        o.msg.data = o.data.as_mut_ptr();
    }
    Box::into_raw(o) as *mut Message
}

#[repr(C)]
pub(super) struct Owned {
    msg: Message,
    data: Vec<u8>,
}

pub(super) struct OutgoingMessage {
    pub data: Vec<u8>,
    pub conn: u32,
    pub peer: u64,
    pub channel: i32,
    pub number: i64,
    pub user: i64,
    pub lane: u16,
    pub flags: i32,
}

pub(super) fn hand_out(m: OutgoingMessage) -> *mut Message {
    let OutgoingMessage {
        data,
        conn,
        peer,
        channel,
        number,
        user,
        lane,
        flags,
    } = m;
    let mut o = Box::new(Owned {
        msg: Message {
            data: std::ptr::null_mut(),
            size: data.len() as i32,
            conn,
            identity: steam_identity(peer),
            conn_user_data: user,
            time: now_us(),
            number,
            free_data: None,
            release: Some(release_message),
            channel,
            flags: flags & SEND_RELIABLE,
            user_data: 0,
            lane,
            pad: 0,
        },
        data,
    });
    o.msg.data = o.data.as_mut_ptr();
    Box::into_raw(o) as *mut Message
}

#[inline]
fn cached_steam_id(last: &mut Option<(PeerId, u64)>, peer: PeerId) -> u64 {
    if let Some((prev, id)) = *last
        && prev == peer
    {
        return id;
    }
    let id = steam_id(peer);
    *last = Some((peer, id));
    id
}

/// # Safety
/// Caller must ensure `out` is non-null with capacity greater than `*n`.
unsafe fn emit_message(out: *mut *mut Message, n: &mut i32, m: OutgoingMessage) {
    // SAFETY: Caller guarantees `out.add(*n)` is in bounds and writable.
    unsafe {
        *out.add(*n as usize) = hand_out(m);
    }
    *n += 1;
}

/// # Safety
/// Caller must ensure `out` is non-null with capacity for at least `max` pointers.
unsafe fn drain_local_conn(
    c: &mut super::state::Conn,
    h: u32,
    out: *mut *mut Message,
    n: &mut i32,
    max: i32,
) {
    while *n < max {
        let Some((data, lane, flags)) = c.local.pop_front() else {
            break;
        };
        c.received += 1;
        let (num, user, from) = (c.received, c.user_data, remote_of(c));
        // SAFETY: Caller guarantees non-null `out` has capacity for at least `max` pointers, and `*n < max`.
        unsafe {
            emit_message(
                out,
                n,
                OutgoingMessage {
                    data,
                    conn: h,
                    peer: from,
                    channel: 0,
                    number: num,
                    user,
                    lane,
                    flags,
                },
            );
        }
    }
}

type MsgMeta = Option<(u32, i64, i64, u64)>;

thread_local! {
    static RECV_PKTS: RefCell<Vec<Packet>> = const { RefCell::new(Vec::new()) };
    static RECV_META: RefCell<Vec<MsgMeta>> = const { RefCell::new(Vec::new()) };
}

/// Single-connection fast path for `ReceiveMessagesOnConnection`: avoids `Vec`, `HashMap`,
/// and scanning `s.conns`, and drains LAN packets in one lock via `receive_batch_where_channel`.
pub(super) fn receive_conn(h: u32, out: *mut *mut Message, max: i32) -> i32 {
    let mut n = 0;
    let (lan, socket) = {
        let mut s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
        let Some(c) = s.conns.get_mut(&h) else {
            return -1;
        };
        if out.is_null() || max <= 0 {
            return 0;
        }
        // SAFETY: Checked non-null `out` and `max > 0`.
        unsafe { drain_local_conn(c, h, out, &mut n, max) };
        if n >= max || c.peer.is_none() {
            return n;
        }
        let Some(lan) = lan() else { return n };
        (lan, c.socket.clone())
    };
    let limit = (max - n) as usize;
    RECV_PKTS.with(|cell| {
        let mut local = Vec::new();
        let mut borrowed = cell.try_borrow_mut();
        let pkts: &mut Vec<Packet> = match borrowed {
            Ok(ref mut v) => v,
            Err(_) => &mut local,
        };
        pkts.clear();
        lan.receive_batch_where_channel(
            limit,
            |ch, sock| ch != CONTROL && sock == socket.as_ref(),
            pkts,
        );
        if pkts.is_empty() {
            return n;
        }
        for p in pkts.iter_mut() {
            crate::steam::lan::ids_in(p.peer, &mut p.data);
        }
        let (mut num, user, remote) = {
            let mut s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
            let Some(c) = s.conns.get_mut(&h) else {
                pkts.clear();
                return n;
            };
            let base = c.received;
            c.received += pkts.len() as i64;
            (base, c.user_data, c.remote_id)
        };
        let mut last_peer: Option<(PeerId, u64)> = None;
        for p in pkts.drain(..) {
            num += 1;
            let from = if remote != 0 {
                remote
            } else {
                cached_steam_id(&mut last_peer, p.peer)
            };
            let lane = u16::from(p.channel);
            let flags = if p.ordered { SEND_RELIABLE } else { 0 };
            // SAFETY: `pkts.len() <= limit == (max - n)`, so `n < max` and `out.add(n)` is in bounds.
            unsafe {
                emit_message(
                    out,
                    &mut n,
                    OutgoingMessage {
                        data: p.data,
                        conn: h,
                        peer: from,
                        channel: 0,
                        number: num,
                        user,
                        lane,
                        flags,
                    },
                );
            }
        }
        n
    })
}

/// Takes up to `max` data messages for the connections `pick` selects after checking
/// `valid` under the same `STATE.inner` lock (returning `-1` when `valid` returns `false`).
pub(super) fn receive(
    out: *mut *mut Message,
    max: i32,
    valid: impl FnOnce(&State) -> bool,
    pick: impl Fn(&State, u32) -> bool,
) -> i32 {
    enum TargetSockets {
        Empty,
        One(std::sync::Arc<str>, u32),
        Many(HashMap<std::sync::Arc<str>, u32>),
    }
    impl TargetSockets {
        fn lookup(&self, sock: &str) -> Option<u32> {
            match self {
                Self::Empty => None,
                Self::One(s, h) => (s.as_ref() == sock).then_some(*h),
                Self::Many(m) => m.get(sock).copied(),
            }
        }
    }
    let mut n = 0;
    // Validate the listen/group handle, drain socket pairs / loopback, and snapshot LAN
    // target sockets inside a single `STATE.inner` lock acquisition.
    let sockets = {
        let mut s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
        if !valid(&s) {
            return -1;
        }
        if out.is_null() || max <= 0 {
            return 0;
        }
        if s.conns.values().any(|c| !c.local.is_empty()) {
            let handles: Vec<u32> = s
                .conns
                .iter()
                .filter(|(h, c)| !c.local.is_empty() && pick(&s, **h))
                .map(|(h, _)| *h)
                .collect();
            for h in handles {
                if n >= max {
                    break;
                }
                let Some(c) = s.conns.get_mut(&h) else {
                    continue;
                };
                // SAFETY: Checked non-null `out` and `max > 0`.
                unsafe { drain_local_conn(c, h, out, &mut n, max) };
            }
        }
        if n >= max {
            return n;
        }
        let mut target = TargetSockets::Empty;
        for (h, c) in &s.conns {
            if c.peer.is_some() && pick(&s, *h) {
                let sock = c.socket.clone();
                target = match target {
                    TargetSockets::Empty => TargetSockets::One(sock, *h),
                    TargetSockets::One(s0, h0) => {
                        let mut m = HashMap::with_capacity(2);
                        m.insert(s0, h0);
                        m.insert(sock, *h);
                        TargetSockets::Many(m)
                    }
                    TargetSockets::Many(mut m) => {
                        m.insert(sock, *h);
                        TargetSockets::Many(m)
                    }
                };
            }
        }
        target
    };
    let Some(lan) = lan() else { return n };
    if matches!(sockets, TargetSockets::Empty) {
        return n;
    }
    let limit = (max - n) as usize;
    RECV_PKTS.with(|pkts_cell| {
        RECV_META.with(|meta_cell| {
            let mut local_pkts = Vec::new();
            let mut borrowed_pkts = pkts_cell.try_borrow_mut();
            let pkts: &mut Vec<Packet> = match borrowed_pkts {
                Ok(ref mut v) => v,
                Err(_) => &mut local_pkts,
            };
            pkts.clear();
            lan.receive_batch_where_channel(
                limit,
                |ch, sock| ch != CONTROL && sockets.lookup(sock).is_some(),
                pkts,
            );
            if pkts.is_empty() {
                return n;
            }
            for p in pkts.iter_mut() {
                crate::steam::lan::ids_in(p.peer, &mut p.data);
            }
            let mut local_meta = Vec::new();
            let mut borrowed_meta = meta_cell.try_borrow_mut();
            let meta: &mut Vec<MsgMeta> = match borrowed_meta {
                Ok(ref mut v) => v,
                Err(_) => &mut local_meta,
            };
            meta.clear();
            {
                let mut s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
                for p in pkts.iter() {
                    let Some(h) = sockets.lookup(p.socket.as_ref()) else {
                        meta.push(None);
                        continue;
                    };
                    let Some(c) = s.conns.get_mut(&h) else {
                        meta.push(None);
                        continue;
                    };
                    c.received += 1;
                    meta.push(Some((h, c.received, c.user_data, c.remote_id)));
                }
            }
            let mut last_peer: Option<(PeerId, u64)> = None;
            for (p, m) in pkts.drain(..).zip(meta.drain(..)) {
                let Some((h, num, user, remote)) = m else {
                    continue;
                };
                let from = if remote != 0 {
                    remote
                } else {
                    cached_steam_id(&mut last_peer, p.peer)
                };
                let lane = u16::from(p.channel);
                let flags = if p.ordered { SEND_RELIABLE } else { 0 };
                // SAFETY: `pkts.len() <= limit == (max - n)`, so `n < max` and `out.add(n)` is in bounds.
                unsafe {
                    emit_message(
                        out,
                        &mut n,
                        OutgoingMessage {
                            data: p.data,
                            conn: h,
                            peer: from,
                            channel: 0,
                            number: num,
                            user,
                            lane,
                            flags,
                        },
                    );
                }
            }
            n
        })
    })
}

/// Caps per-connection loopback messages queued by `CreateSocketPair` so an unread pair
/// cannot grow without bound.
pub(super) const MAX_LOCAL_QUEUE: usize = 4096;

/// Sends one message on a connection: (result, message number).
pub(super) fn send(h: u32, data: &[u8], flags: i32, lane: u16) -> (i32, i64) {
    if data.len() as u32 > MAX_MESSAGE || lane >= MAX_LANES {
        return (INVALID_PARAM, 0);
    }
    let mut s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
    let Some(c) = s.conns.get_mut(&h) else {
        return (INVALID_PARAM, 0);
    };
    if lane >= c.lanes {
        return (INVALID_PARAM, 0);
    }
    if c.state != CONNECTED && c.state != CONNECTING {
        return (NO_CONNECTION, 0);
    }
    let Some(other) = c.pair else {
        c.sent += 1;
        let number = c.sent;
        let (peer, socket) = (c.peer, c.socket.clone());
        drop(s);
        return match (peer, lan()) {
            (Some(p), Some(lan)) => {
                let data = crate::steam::lan::ids_out(p, data);
                lan.send(
                    p,
                    &socket,
                    lane as u8,
                    &data,
                    peerparty_core::SendOpts::reliable(flags & SEND_RELIABLE != 0)
                        .with_auto_accept(false),
                );
                (OK, number)
            }
            _ => (NO_CONNECTION, 0),
        };
    };
    if let Some(o) = s.conns.get(&other)
        && o.local.len() >= MAX_LOCAL_QUEUE
    {
        return (LIMIT_EXCEEDED, 0);
    }
    let number = if let Some(c) = s.conns.get_mut(&h) {
        c.sent += 1;
        c.sent
    } else {
        return (INVALID_PARAM, 0);
    };
    if let Some(o) = s.conns.get_mut(&other) {
        o.local
            .push_back((data.to_vec(), lane, flags & SEND_RELIABLE));
    }
    (OK, number)
}

// ---- ISteamNetworkingMessages ----

pub(super) fn session_conn_info(p: PeerId, state: i32) -> ConnInfo {
    let mut c = new_conn(
        Some(p),
        std::sync::Arc::<str>::from(MSG_SOCKET),
        0,
        0,
        ip_addr(lan().and_then(|l| l.peer_ip(p)), 0),
    );
    c.state = state;
    info_of(&c)
}

vtable_group! {
    pub fn messages() {
        "SendMessageToUser" fn send_to_user(_this: usize, who: *const Identity, data: *const u8, len: u32, flags: i32, channel: i32) -> i32 {
            crate::steam::gs::note_join_activity();
            let Ok(ch) = u8::try_from(channel) else {
                return INVALID_PARAM;
            };
            // SAFETY: Caller passes a valid or null `Identity` pointer at `who`.
            let peer = unsafe { peer_of_identity(who) };
            let (Some(peer), Some(lan)) = (peer, lan()) else { return NO_CONNECTION };
            if len > MAX_MESSAGE {
                return LIMIT_EXCEEDED;
            }
            // SAFETY: `bounded_bytes` rejects null pointers and caps length at `MAX_MESSAGE`.
            let Some(body) = (unsafe {
                crate::sys::ffi::bounded_bytes(data, len as usize, MAX_MESSAGE as usize)
            }) else {
                return INVALID_PARAM;
            };
            crate::steam::lock_sdk(&STATE.inner, "steam.gns.s").track_session(peer);
            let body = crate::steam::lan::ids_out(peer, body);
            lan.send(
                peer,
                MSG_SOCKET,
                ch,
                &body,
                peerparty_core::SendOpts::reliable(flags & SEND_RELIABLE != 0),
            );
            OK
        }
        "ReceiveMessagesOnChannel" fn receive_on_channel(_this: usize, channel: i32, out: *mut *mut Message, max: i32) -> i32 {
            let Ok(ch) = u8::try_from(channel) else {
                return 0;
            };
            let Some(lan) = lan() else { return 0 };
            if out.is_null() || max <= 0 {
                return 0;
            }
            let mut pkts = Vec::new();
            lan.receive_batch_where_channel(
                max as usize,
                |c, s| c == ch && s == MSG_SOCKET,
                &mut pkts,
            );
            if pkts.is_empty() {
                return 0;
            }
            let mut n = 0;
            let mut last_peer: Option<(PeerId, u64)> = None;
            for mut p in pkts {
                crate::steam::lan::ids_in(p.peer, &mut p.data);
                let flags = if p.ordered { SEND_RELIABLE } else { 0 };
                let from = cached_steam_id(&mut last_peer, p.peer);
                // SAFETY: Caller guarantees non-null `out` holds at least `max` pointers, and `n < max`.
                unsafe {
                    *out.add(n as usize) = hand_out(OutgoingMessage {
                        data: p.data,
                        conn: 0,
                        peer: from,
                        channel,
                        number: 0,
                        user: 0,
                        lane: 0,
                        flags,
                    });
                }
                n += 1;
            }
            n
        }
        "AcceptSessionWithUser" fn accept_session(_this: usize, who: *const Identity) -> bool {
            // SAFETY: Caller passes a valid or null `Identity` pointer at `who`.
            let peer = unsafe { peer_of_identity(who) };
            match (peer, lan()) {
                (Some(p), Some(lan)) => {
                    crate::steam::lock_sdk(&STATE.inner, "steam.gns.s").track_session(p);
                    lan.accept(p, MSG_SOCKET);
                    true
                }
                _ => false,
            }
        }
        "CloseSessionWithUser" fn close_session(_this: usize, who: *const Identity) -> bool {
            // SAFETY: Caller passes a valid or null `Identity` pointer at `who`.
            let peer = unsafe { peer_of_identity(who) };
            match (peer, lan()) {
                (Some(p), Some(lan)) => {
                    let had = {
                        let mut s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
                        let present = s.sessions.contains(&p);
                        s.remove_session(&p);
                        present
                    };
                    if had {
                        log!("steam-lan CloseSessionWithUser {}: the game ends its messages session; the link as it did: {}", steam_id(p), lan.describe_link(p));
                    }
                    lan.close(p, Some(MSG_SOCKET));
                    true
                }
                _ => false,
            }
        }
        "CloseChannelWithUser" fn close_channel(_this: usize, who: *const Identity, _channel: i32) -> bool {
            // SAFETY: Caller passes a valid or null `Identity` pointer at `who`.
            unsafe { peer_of_identity(who) }.is_some()
        }
        "GetSessionConnectionInfo" fn session_info(_this: usize, who: *const Identity, info: *mut ConnInfo, status: *mut RealTimeStatus) -> i32 {
            // SAFETY: Caller passes a valid or null `Identity` pointer at `who`.
            let Some(p) = (unsafe { peer_of_identity(who) }) else { return NONE };
            let state = if crate::steam::lock_sdk(&STATE.inner, "steam.gns.s").sessions.contains(&p) { CONNECTED } else { NONE };
            // SAFETY: Non-null `info` and `status` point to writable `ConnInfo` and `RealTimeStatus` structs.
            unsafe {
                if !info.is_null() {
                    info.write(session_conn_info(p, state));
                }
                if !status.is_null() {
                    status.write(status_of(state));
                }
            }
            state
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_rejects_out_of_range_channels() {
        let mut out = [std::ptr::null_mut(); 1];
        for bad in [-1, -128, 256, 1000] {
            // SAFETY: Out-of-range channel returns `INVALID_PARAM` before dereferencing `who`/`data`.
            let rc = unsafe { send_to_user(0, std::ptr::null(), std::ptr::null(), 0, 0, bad) };
            assert_eq!(rc, INVALID_PARAM, "send_to_user channel={bad}");
            // SAFETY: Out-of-range channel returns `0` before accessing `out`.
            let got = unsafe { receive_on_channel(0, bad, out.as_mut_ptr(), 1) };
            assert_eq!(got, 0, "receive_on_channel channel={bad}");
        }
    }
}
