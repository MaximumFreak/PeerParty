use super::matchmaking::*;
use super::*;

// ---- INetworking ----

pub(super) fn networking() -> Vec<(&'static str, usize)> {
    vec![
        ("SendP2PPacket", send_p2p as *const () as usize),
        ("PeekP2PPacket", peek_p2p as *const () as usize),
        ("IsP2PPacketAvailable", p2p_available as *const () as usize),
        ("ReadP2PPacket", read_p2p as *const () as usize),
        ("PopP2PPacket", pop_p2p as *const () as usize),
        ("GetPingWith", ping_with as *const () as usize),
        (
            "RequestNatTypeDetection",
            nat_detection as *const () as usize,
        ),
        ("GetNatType", nat_type as *const () as usize),
        ("GetConnectionType", connection_type as *const () as usize),
    ]
}

/// What the per-channel queues hold at most, all channels together: past it a
/// channel's oldest packets go (the LAN's inbox has the same limits).
pub(super) const P2P_HELD_PACKETS: usize = 65_536;
pub(super) const P2P_HELD_BYTES: usize = 64 << 20;

/// Maximum packets drained per `receive_batch_where_channel` call.
const PACKET_BATCH_LIMIT: usize = 256;

pub(super) fn queue_packet(st: &mut State, channel: u8, from: u64, data: Vec<u8>) -> usize {
    let len = data.len();
    let dropped = hold_packet(
        &mut st.packets,
        &mut st.packet_bytes,
        &mut st.packet_count,
        channel,
        from,
        data,
    );
    if len <= P2P_HELD_BYTES {
        push_unannounced(&mut st.unannounced, channel, len as u32);
    }
    dropped
}

/// Moves packets that have arrived into our per-channel queues, to be announced.
pub(super) fn take_packets() {
    let Some(lan) = lan() else { return };
    let mut batch = Vec::new();
    let mut resolved = Vec::new();
    loop {
        batch.clear();
        if lan.receive_batch_where_channel(PACKET_BATCH_LIMIT, |_, s| s == P2P, &mut batch) == 0 {
            break;
        }
        resolved.clear();
        resolved.reserve(batch.len());
        for p in batch.drain(..) {
            let from = galaxy_id(p.peer);
            resolved.push((p.channel, from, p.data));
        }
        let mut st = crate::galaxy::lock_sdk(&S, "galaxy.s");
        for (channel, from, data) in resolved.drain(..) {
            let dropped = queue_packet(&mut st, channel, from, data);
            if dropped > 0 {
                crate::log_throttled!(2, |n| {
                    log!(
                        "galaxy: {P2P_HELD_PACKETS} packets / {} MiB unread; channel {channel}'s oldest dropped (n={n})",
                        P2P_HELD_BYTES >> 20
                    );
                });
            }
        }
    }
}

/// Appends an unannounced packet notification, dropping the oldest once `P2P_HELD_PACKETS`
/// are queued so games that poll without calling ProcessData cannot grow it unboundedly.
pub(super) fn push_unannounced(unannounced: &mut VecDeque<(u8, u32)>, channel: u8, len: u32) {
    if unannounced.len() >= P2P_HELD_PACKETS {
        unannounced.pop_front();
    }
    unannounced.push_back((channel, len));
}

/// Queues a packet on its channel; returns how many oldest packets went to keep within
/// `P2P_HELD_*`: its own channel's first, then other channels' (the limits are for all
/// channels together, so a channel nobody reads can't hold the rest past them).
pub(super) fn hold_packet(
    packets: &mut HashMap<u8, VecDeque<(u64, Vec<u8>)>>,
    bytes: &mut usize,
    count: &mut usize,
    channel: u8,
    from: u64,
    data: Vec<u8>,
) -> usize {
    let len = data.len();
    if len > P2P_HELD_BYTES {
        return 1;
    }
    let mut dropped = 0;
    while *count + 1 > P2P_HELD_PACKETS || *bytes + len > P2P_HELD_BYTES {
        let popped = if let Some(q) = packets.get_mut(&channel)
            && !q.is_empty()
        {
            q.pop_front()
        } else {
            packets
                .values_mut()
                .find(|q| !q.is_empty())
                .and_then(VecDeque::pop_front)
        };
        let Some((_, old)) = popped else {
            break;
        };
        *bytes -= old.len();
        *count -= 1;
        dropped += 1;
    }
    *bytes += len;
    *count += 1;
    packets.entry(channel).or_default().push_back((from, data));
    dropped
}

vmethod! {
    fn send_p2p(_this: usize, to: Gid, data: *const u8, size: u32, kind: u32, channel: u8) -> bool {
        ours();
        let id = gid(to);
        let (Some(lan), Some(peer)) = (lan(), peer_of(id)) else {
            crate::log::throttled_key(("galaxy p2p unknown", &id), 2, |_| log!("galaxy SendP2PPacket to {id}, who isn't on the LAN"));
            return false;
        };
        let len = size as usize;
        if len > MESSAGE_MAX {
            return false;
        }
        if len > 0 && !crate::sys::win::readable(data as usize, len) {
            return false;
        }
        // SAFETY: `len <= MESSAGE_MAX` and `data` was checked readable above when `len > 0`; `bounded_bytes` enforces null and `MESSAGE_MAX`.
        let Some(body) = (unsafe { crate::sys::ffi::bounded_bytes(data, len, MESSAGE_MAX) }) else {
            return false;
        };
        // P2P_SEND_UNRELIABLE 0, RELIABLE 1, UNRELIABLE_IMMEDIATE 2, RELIABLE_IMMEDIATE 3.
        let reliable = kind == 1 || kind == 3;
        let r = lan.send(
            peer,
            P2P,
            channel,
            body,
            peerparty_core::SendOpts::reliable(reliable),
        );
        crate::log_throttled!(4, |n| log!("galaxy SendP2PPacket n={n} to {id} {size} bytes ch={channel} -> {r:?}"));
        !matches!(r, peerparty_core::SendResult::Dropped | peerparty_core::SendResult::NoChannel)
    }
}

/// Drains arrived P2P packets and returns `galaxy.s` locked with them queued, avoiding
/// separate lock/unlock cycles for `front_len`, `front`, and `peek_p2p`.
fn take_packets_and_lock()
-> crate::sys::lock_order::OrderedGuard<peerparty_core::sync::traced::MutexGuard<'static, State>> {
    let Some(lan) = lan() else {
        return crate::galaxy::lock_sdk(&S, "galaxy.s");
    };
    let mut batch = Vec::new();
    let mut resolved = Vec::new();
    loop {
        batch.clear();
        if lan.receive_batch_where_channel(PACKET_BATCH_LIMIT, |_, s| s == P2P, &mut batch) == 0 {
            break;
        }
        resolved.reserve(batch.len());
        for p in batch.drain(..) {
            let from = galaxy_id(p.peer);
            resolved.push((p.channel, from, p.data));
        }
    }
    let mut st = crate::galaxy::lock_sdk(&S, "galaxy.s");
    for (channel, from, data) in resolved.drain(..) {
        let dropped = queue_packet(&mut st, channel, from, data);
        if dropped > 0 {
            crate::log_throttled!(2, |n| {
                log!(
                    "galaxy: {P2P_HELD_PACKETS} packets / {} MiB unread; channel {channel}'s oldest dropped (n={n})",
                    P2P_HELD_BYTES >> 20
                );
            });
        }
    }
    st
}

pub(super) fn front_len(channel: u8) -> Option<usize> {
    let st = take_packets_and_lock();
    st.packets
        .get(&channel)?
        .front()
        .map(|(_, data)| data.len())
}

pub(super) fn front(channel: u8, take: bool) -> Option<(u64, Vec<u8>)> {
    let mut st = take_packets_and_lock();
    let st = &mut *st;
    let q = st.packets.get_mut(&channel)?;
    if !take {
        return q.front().cloned();
    }
    let p = q.pop_front()?;
    st.packet_bytes -= p.1.len();
    st.packet_count -= 1;
    Some(p)
}

pub(super) fn hand_out(
    p: Option<(u64, &[u8])>,
    dest: *mut u8,
    cap: u32,
    size: *mut u32,
    from: *mut u64,
) -> bool {
    let Some((who, data)) = p else { return false };
    let n = data.len().min(cap as usize);
    // SAFETY: caller provides writable `dest` (capacity `cap`), `size`, and `from` pointers when non-null; `data` is a valid slice of length >= `n`.
    unsafe {
        if !dest.is_null() && n > 0 {
            std::ptr::copy_nonoverlapping(data.as_ptr(), dest, n);
        }
        if !size.is_null() {
            *size = n as u32;
        }
        if !from.is_null() {
            *from = who;
        }
    }
    true
}

pub(super) fn peek_front_into(
    st: &State,
    channel: u8,
    dest: *mut u8,
    cap: u32,
    size: *mut u32,
    from: *mut u64,
) -> bool {
    let p = st
        .packets
        .get(&channel)
        .and_then(VecDeque::front)
        .map(|(who, data)| (*who, data.as_slice()));
    hand_out(p, dest, cap, size, from)
}

vmethod! {
    fn peek_p2p(_this: usize, dest: *mut u8, cap: u32, size: *mut u32, from: *mut u64, channel: u8) -> bool {
        ours();
        let st = take_packets_and_lock();
        peek_front_into(&st, channel, dest, cap, size, from)
    }
}

vmethod! {
    fn read_p2p(_this: usize, dest: *mut u8, cap: u32, size: *mut u32, from: *mut u64, channel: u8) -> bool {
        ours();
        let p = front(channel, true);
        hand_out(
            p.as_ref().map(|(who, data)| (*who, data.as_slice())),
            dest,
            cap,
            size,
            from,
        )
    }
}

vmethod! {
    fn p2p_available(_this: usize, size: *mut u32, channel: u8) -> bool {
        ours();
        let Some(len) = front_len(channel) else { return false };
        if !size.is_null() {
            // SAFETY: caller provides a writable `u32` out-pointer when non-null.
            unsafe { *size = len as u32 };
        }
        true
    }
}

vmethod! { fn pop_p2p(_this: usize, channel: u8) { ours(); let _ = front(channel, true); } }
vmethod! { fn ping_with(_this: usize, _to: Gid) -> i32 { ours(); 1 } }

vmethod! {
    fn nat_detection(_this: usize) {
        ours();
        let to = targets(NAT_TYPE_DETECTION, 0);
        later(move || {
            for l in to {
                // NAT_TYPE_NONE: on a LAN everyone reaches everyone.
                virt!(l, 1, fn(u32), 0);
            }
        });
    }
}

vmethod! { fn nat_type(_this: usize) -> u32 { ours(); 0 } }
vmethod! { fn connection_type(_this: usize, _to: Gid) -> u32 { ours(); 1 } }

// ---- events ----

/// Maps a local player's lobby removal status to Galaxy's `LobbyLeaveReason` (or
/// pre-1.133 `bool ioFailure`). Returns `None` for non-departure statuses.
pub(super) fn local_leave_reason(status: MemberStatus, ver: (u32, u32, u32)) -> Option<u32> {
    match status {
        // LOBBY_LEAVE_REASON_LOBBY_CLOSED, or no I/O failure before 1.133.
        MemberStatus::Closed | MemberStatus::Kicked | MemberStatus::Left => {
            Some(if ver >= (1, 133, 0) { 2 } else { 0 })
        }
        // LOBBY_LEAVE_REASON_CONNECTION_LOST, or I/O failure before 1.133.
        MemberStatus::Disconnected => Some(if ver >= (1, 133, 0) { 3 } else { 1 }),
        _ => None,
    }
}

pub(super) fn on_event(ev: &Event) {
    match ev {
        Event::SearchDone { search, results } => search_done(*search, results),
        Event::JoinDone { lobby, result } => {
            let Some(id) = lobby_of(lobby) else { return };
            let Some(listeners) = ({
                let mut st = crate::galaxy::lock_sdk(&S, "galaxy.s");
                let r = st.joins.remove(lobby);
                if r.is_some() {
                    st.joins_order.retain(|k| k != lobby);
                }
                r
            }) else {
                return;
            };
            // LOBBY_ENTER_RESULT_SUCCESS, DOES_NOT_EXIST, IS_FULL, ERROR.
            let code = match result {
                JoinResult::Ok => 0,
                JoinResult::NotFound => 1,
                JoinResult::Full => 2,
                _ => 3,
            };
            if code == 0
                && let Some(l) = lan().and_then(|lan| lan.lobby(lobby))
            {
                crate::galaxy::lock_sdk(&S, "galaxy.s")
                    .owners
                    .insert(id, l.owner);
            }
            log!("galaxy lobby {id} entered: {result:?}");
            let to = join_targets(&crate::galaxy::lock_sdk(&S, "galaxy.s"), &listeners);
            later(move || {
                for l in to {
                    virt!(l, 1, fn(*const u64, u32), &id, code);
                }
            });
        }
        Event::LobbyUpdated { lobby } => {
            let Some(id) = lobby_of(lobby) else { return };
            let owner = lan().and_then(|l| l.lobby(lobby)).map(|l| l.owner);
            let changed = owner.is_some_and(|o| {
                crate::galaxy::lock_sdk(&S, "galaxy.s")
                    .owners
                    .insert(id, o)
                    .is_some_and(|was| was != o)
            });
            let data = targets(LOBBY_DATA, 0);
            let owners = if changed {
                targets(LOBBY_OWNER_CHANGE, 0)
            } else {
                Vec::new()
            };
            let new_owner = owner.map(galaxy_id).unwrap_or(0);
            later(move || {
                let none = 0u64;
                for l in data {
                    virt!(l, 1, fn(*const u64, *const u64), &id, &none);
                }
                for l in owners {
                    virt!(l, 1, fn(*const u64, *const u64), &id, &new_owner);
                }
            });
        }
        Event::MemberUpdated { lobby, member } => {
            let Some(id) = lobby_of(lobby) else { return };
            let who = galaxy_id(*member);
            let data = targets(LOBBY_DATA, 0);
            later(move || {
                for l in data {
                    virt!(l, 1, fn(*const u64, *const u64), &id, &who);
                }
            });
        }
        Event::MemberStatus {
            lobby,
            member,
            status,
        } => {
            let Some(id) = lobby_of(lobby) else { return };
            let who = galaxy_id(*member);
            let me = lan().map(|l| l.me()) == Some(*member);
            if me && let Some(reason) = local_leave_reason(*status, sdk()) {
                {
                    let mut st = crate::galaxy::lock_sdk(&S, "galaxy.s");
                    st.owners.remove(&id);
                    cancel_pending_joins(&mut st, lobby, id);
                    st.messages.forget(id);
                }
                let to = targets(LOBBY_LEFT, 0);
                later(move || {
                    for l in to {
                        virt!(l, 1, fn(*const u64, u32), &id, reason);
                    }
                });
                return;
            }
            let change = match status {
                MemberStatus::Joined => 0x1,
                MemberStatus::Left => 0x2,
                MemberStatus::Disconnected => 0x4,
                MemberStatus::Kicked => 0x8,
                _ => return,
            };
            if me {
                return;
            }
            let to = targets(LOBBY_MEMBER_STATE, 0);
            later(move || {
                for l in to {
                    virt!(l, 1, fn(*const u64, *const u64, u32), &id, &who, change);
                }
            });
        }
        Event::ChanRequest { peer, socket }
            if socket == P2P || socket == CHAT || socket == ext::IM =>
        {
            // Galaxy has no sessions to accept.
            if let Some(lan) = lan() {
                lan.accept(*peer, socket);
            }
        }
        Event::PeerJoined(p) | Event::PresenceChanged(p) => {
            let id = galaxy_id(*p);
            let persona = targets(PERSONA_DATA_CHANGED, 0);
            let rich = if matches!(ev, Event::PresenceChanged(_)) {
                targets(RICH_PRESENCE, 0)
            } else {
                Vec::new()
            };
            later(move || {
                for l in persona {
                    virt!(l, 1, fn(Gid, u32), by_value(&id), PERSONA_CHANGE_NAME);
                }
                for l in rich {
                    virt!(l, 1, fn(Gid), by_value(&id));
                }
            });
        }
        Event::Invite {
            from,
            connect,
            lobby,
        } if !connect.is_empty() => {
            let id = galaxy_id(*from);
            let decision = crate::invite::decision(*from, connect, lobby.as_ref());
            log!(
                "galaxy invite from {id} {}: connect={connect}",
                if decision.accept() {
                    "accepted"
                } else {
                    "passed to the game; waiting for the player"
                }
            );
            let to = targets(
                if decision.accept() {
                    GAME_JOIN_REQUESTED
                } else {
                    GAME_INVITATION_RECEIVED
                },
                0,
            );
            let c = CString::new(connect.replace('\0', "")).unwrap_or_default();
            later(move || {
                for l in to {
                    virt!(l, 1, fn(Gid, *const c_char), by_value(&id), c.as_ptr());
                }
            });
        }
        _ => {}
    }
}

pub(super) fn search_done(search: u64, results: &[Lobby]) {
    let mut st = crate::galaxy::lock_sdk(&S, "galaxy.s");
    if let Some((id, listener)) = st.data_requests.remove(&search) {
        let found = results
            .iter()
            .find(|l| lobby_of(&l.id) == Some(id))
            .cloned();
        if let Some(l) = &found {
            let st = &mut *st;
            fifo_insert(
                &mut st.known,
                &mut st.known_order,
                id,
                l.clone(),
                MAX_KNOWN_LOBBIES,
            );
        }
        let to = targets_locked(&st, LOBBY_DATA_RETRIEVE, listener);
        let data = if found.is_some() {
            targets_locked(&st, LOBBY_DATA, 0)
        } else {
            Vec::new()
        };
        push_cb(&mut st, move || {
            let none = 0u64;
            for l in to {
                if found.is_some() {
                    virt!(l, 1, fn(*const u64), &id);
                } else {
                    // FAILURE_REASON_LOBBY_DOES_NOT_EXIST
                    virt!(l, 2, fn(*const u64, u32), &id, 1);
                }
            }
            for l in data {
                virt!(l, 1, fn(*const u64, *const u64), &id, &none);
            }
        });
        return;
    }
    let Some(Search {
        listener,
        allow_full,
        filters,
        count,
    }) = st.searches.remove(&search)
    else {
        return;
    };
    let hits = list_hits(results, allow_full, &filters, count);
    st.results = hits.iter().filter_map(|l| lobby_of(&l.id)).collect();
    for l in hits {
        if let Some(id) = lobby_of(&l.id) {
            let st = &mut *st;
            fifo_insert(&mut st.known, &mut st.known_order, id, l, MAX_KNOWN_LOBBIES);
        }
    }
    let n = st.results.len() as u32;
    log!("galaxy lobby list: {n} lobbies");
    let to = targets_locked(&st, LOBBY_LIST, listener);
    push_cb(&mut st, move || {
        for l in to {
            // LOBBY_LIST_RESULT_SUCCESS
            virt!(l, 1, fn(u32, u32), n, 0);
        }
    });
}

/// A lobby list request's answer: the lobbies its filters pass, nearest first (the
/// first near filter deciding first), at most its count.
pub(super) fn list_hits(
    results: &[Lobby],
    allow_full: bool,
    filters: &[Filter],
    count: Option<usize>,
) -> Vec<Lobby> {
    let mut hits: Vec<Lobby> = results
        .iter()
        .filter(|l| l.namespace == NS && lobby_of(&l.id).is_some())
        .filter(|l| allow_full || l.open_slots() > 0)
        .filter(|l| text(l, KEY_JOINABLE).is_none_or(|v| v != "0"))
        .filter(|l| filters.iter().all(|f| passes(l, f)))
        .cloned()
        .collect();
    let near: Vec<(&String, i64)> = filters
        .iter()
        .filter_map(|f| match f {
            Filter::Near(k, target) => Some((k, *target)),
            _ => None,
        })
        .collect();
    if !near.is_empty() {
        hits.sort_by_cached_key(|l| {
            near.iter()
                .map(|(k, target)| {
                    visible_text(l, k)
                        .and_then(|t| t.trim().parse::<i64>().ok())
                        .map_or(u64::MAX, |v| v.abs_diff(*target))
                })
                .collect::<Vec<u64>>()
        });
    }
    hits.truncate(count.unwrap_or(100));
    hits
}

pub(super) fn targets_locked(st: &State, kind: &str, specific: usize) -> Vec<usize> {
    let mut v = Vec::new();
    if specific != 0 {
        v.push(specific);
    }
    let globals = listener_type(kind).and_then(|k| st.listeners.get(&k));
    for l in globals.into_iter().flatten() {
        if !v.contains(l) {
            v.push(*l);
        }
    }
    v
}

/// Runs from the game's ProcessData: LAN events, lobby messages and packets become
/// listener calls, made here on the game's thread.
pub(super) fn pump() {
    if let Some(lan) = lan() {
        for ev in net::take(Front::Galaxy) {
            on_event(&ev);
        }
        let mut fresh = Vec::new();
        let mut chat_batch = Vec::new();
        while lan.receive_batch_where_channel(PACKET_BATCH_LIMIT, |_, s| s == CHAT, &mut chat_batch)
            > 0
        {
            for p in chat_batch.drain(..) {
                if let (Some(lobby_bytes), Some(payload)) = (
                    p.data.get(..8).and_then(|s| s.try_into().ok()),
                    p.data.get(8..),
                ) {
                    let lobby = u64::from_le_bytes(lobby_bytes);
                    fresh.push((lobby, p.peer, payload.to_vec()));
                }
            }
        }
        // Only from members of lobbies we're in (lobbychat.rs).
        let mut inbox = std::mem::take(&mut crate::galaxy::lock_sdk(&S, "galaxy.s").inbox);
        let me = lan.me();
        let heard = inbox.sort(
            fresh,
            std::time::Instant::now(),
            MESSAGE_MAX,
            |lobby, who| {
                lan.lobby(&core_id(lobby))
                    .is_some_and(|l| l.member(me).is_some() && l.member(who).is_some())
            },
        );
        crate::galaxy::lock_sdk(&S, "galaxy.s").inbox = inbox;
        for (lobby, who, body) in heard {
            received_message(lobby, galaxy_id(who), body);
        }
        ext::pump();
        take_packets();
        let fresh = std::mem::take(&mut crate::galaxy::lock_sdk(&S, "galaxy.s").unannounced);
        if !fresh.is_empty() {
            let to = targets(NETWORKING, 0);
            later(move || {
                for (channel, size) in fresh {
                    for l in &to {
                        virt!(*l, 1, fn(u32, u8), size, channel);
                    }
                }
            });
        }
    }
    drain_queue();
}

pub(super) const MAX_PUMP_ROUNDS: usize = 8;

pub(super) fn drain_queue() {
    // A listener callback may re-issue an async Galaxy call and queue another callback;
    // bound the rounds per ProcessData() tick so a re-entrant loop cannot hang the frame.
    for _ in 0..MAX_PUMP_ROUNDS {
        let batch = std::mem::take(&mut crate::galaxy::lock_sdk(&S, "galaxy.s").queue);
        if batch.is_empty() {
            return;
        }
        for f in batch {
            f();
        }
    }
}

// ---- the DLL's exports ----

pub(super) type AccessorFn = unsafe extern "C" fn() -> usize;
pub(super) type VoidFn = unsafe extern "C" fn();
pub(super) type ErrorFn = unsafe extern "C" fn() -> usize;

pub(super) static PROCESS: DetourSlot<VoidFn> = DetourSlot::new();
pub(super) static GET_ERROR: DetourSlot<ErrorFn> = DetourSlot::new();

pub(super) fn accessor(slot: &DetourSlot<AccessorFn>, iface: Iface) -> usize {
    // SAFETY: invokes the hooked original Galaxy accessor trampoline stored in `slot`.
    let real = slot.call_or(0, |h| unsafe { h.call() });
    if real == 0 {
        return 0;
    }
    let _err = LastErrorGuard::new();
    wrap(real, iface)
}

macro_rules! galaxy_accessors {
    ($( ($slot:ident, $detour:ident, $iface:ident, $prefix:literal) ),* $(,)?) => {
        $(
            static $slot: DetourSlot<AccessorFn> = DetourSlot::new();
            crate::sys::ffi::ffi_fn! {
                pub(super) unsafe extern "C" fn $detour() -> usize {
                    accessor(&$slot, Iface::$iface)
                }
            }
        )*

        pub(super) const ACCESSOR_SPECS: &[(&str, &DetourSlot<AccessorFn>, AccessorFn)] = &[
            $( ($prefix, &$slot, $detour as AccessorFn), )*
        ];
    };
}

galaxy_accessors! {
    (ACC_REGISTRAR, detour_registrar, Registrar, "?ListenerRegistrar@api@galaxy@@"),
    (ACC_USER, detour_user, User, "?User@api@galaxy@@"),
    (ACC_FRIENDS, detour_friends, Friends, "?Friends@api@galaxy@@"),
    (ACC_MATCHMAKING, detour_matchmaking, Matchmaking, "?Matchmaking@api@galaxy@@"),
    (ACC_NETWORKING, detour_networking, Networking, "?Networking@api@galaxy@@"),
    (ACC_STATS, detour_stats, Stats, "?Stats@api@galaxy@@"),
    (ACC_UTILS, detour_utils, Utils, "?Utils@api@galaxy@@"),
    (ACC_APPS, detour_apps, Apps, "?Apps@api@galaxy@@"),
    (ACC_STORAGE, detour_storage, Storage, "?Storage@api@galaxy@@"),
    (ACC_CLOUD_STORAGE, detour_cloud_storage, CloudStorage, "?CloudStorage@api@galaxy@@"),
    (ACC_TELEMETRY, detour_telemetry, Telemetry, "?Telemetry@api@galaxy@@"),
    (ACC_CHAT, detour_chat, Chat, "?Chat@api@galaxy@@"),
    (ACC_CUSTOM_NETWORKING, detour_custom_networking, CustomNetworking, "?CustomNetworking@api@galaxy@@"),
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn detour_process() {
        // SAFETY: invokes the hooked original Galaxy `ProcessData` trampoline stored in `PROCESS`.
        PROCESS.call_or((), |h| unsafe { h.call() });
        let _err = LastErrorGuard::new();
        let _ = std::panic::catch_unwind(pump);
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn detour_get_error() -> usize {
        if OURS_LAST.with(|c| c.replace(false)) {
            return 0;
        }
        // SAFETY: invokes the hooked original Galaxy `GetError` trampoline stored in `GET_ERROR`.
        let err = GET_ERROR.call_or(0, |h| unsafe { h.call() });
        if err != 0 && SIGNED_IN.load(Ordering::Relaxed) {
            let _err = LastErrorGuard::new();
            // A call PeerParty left to Galaxy failed: IError's GetMsg (slot 2)
            // names it ("RequestUserData: not logged on").
            // SAFETY: `err` is a non-null `IError` returned by Galaxy's `GetError`, whose vtable slot 2 is `GetMsg`.
            let f = unsafe { *(*(err as *const *const usize)).add(2) };
            let msg = s(call_vmethod!(f, err, fn() -> *const c_char));
            crate::log::gap("galaxy", &format!("{msg} (left to Galaxy, which failed)"));
        }
        err
    }
}

/// Hooks Galaxy's accessors, ProcessData and GetError. Returns the addresses patched.
pub fn attach(base: usize, name: &str, exports: &[Export]) -> Vec<usize> {
    MODULE.store(base, Ordering::Relaxed);
    let find = |prefix: &str| {
        exports
            .iter()
            .find(|e| e.name.starts_with(prefix))
            .map(|e| e.addr as usize)
    };
    let mut patched = Vec::new();
    for &(prefix, slot, f) in ACCESSOR_SPECS {
        let Some(a) = find(prefix) else { continue };
        // SAFETY: `a` is the Galaxy accessor export matching `f`'s signature.
        if unsafe { slot.arm_at(a, f, "galaxy", prefix) } {
            patched.push(a);
        } else {
            log!("galaxy {prefix}: not hooked");
        }
    }
    if let Some(a) = find("?ProcessData@api@galaxy@@")
        && arm(&PROCESS, a, detour_process as VoidFn)
    {
        patched.push(a);
    }
    if let Some(a) = find("?GetError@api@galaxy@@")
        && arm(&GET_ERROR, a, detour_get_error as ErrorFn)
    {
        patched.push(a);
    }
    net::subscribe(Front::Galaxy);
    log!(
        "galaxy on for {name}: LAN players are friends, lobbies and P2P go over the LAN ({} exports hooked)",
        patched.len()
    );
    patched
}

pub(super) fn arm<T>(slot: &DetourSlot<T>, addr: usize, detour: T) -> bool
where
    T: retour::Function + Copy + Send + Sync + 'static,
{
    // SAFETY: Callers pass a resolved Galaxy export address matching `T`.
    unsafe { slot.arm_at(addr, detour, "galaxy", "detour") }
}
