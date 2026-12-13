#[allow(unused_imports)]
use super::matchmaking::*;
#[allow(unused_imports)]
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

/// Moves packets that have arrived into our per-channel queues, to be announced.
pub(super) fn take_packets() {
    let Some(lan) = lan() else { return };
    while let Some(p) = lan.receive_where(None, |s| s == P2P) {
        let from = galaxy_id(p.peer);
        let (channel, len) = (p.channel, p.data.len() as u32);
        let mut st = crate::sys::lock(&S);
        let st = &mut *st;
        let dropped = hold_packet(&mut st.packets, &mut st.packet_bytes, channel, from, p.data);
        if dropped > 0 {
            crate::log_throttled!(2, |n| {
                log!(
                    "galaxy: {P2P_HELD_PACKETS} packets / {} MiB unread; channel {channel}'s oldest dropped (n={n})",
                    P2P_HELD_BYTES >> 20
                )
            });
        }
        st.unannounced.push((channel, len));
    }
}

/// Queues a packet on its channel; returns how many oldest packets went to keep within
/// `P2P_HELD_*`: its own channel's first, then other channels' (the limits are for all
/// channels together, so a channel nobody reads can't hold the rest past them).
pub(super) fn hold_packet(
    packets: &mut HashMap<u8, VecDeque<(u64, Vec<u8>)>>,
    bytes: &mut usize,
    channel: u8,
    from: u64,
    data: Vec<u8>,
) -> usize {
    let mut held: usize = packets.values().map(VecDeque::len).sum();
    let len = data.len();
    let mut dropped = 0;
    while held + 1 > P2P_HELD_PACKETS || *bytes + len > P2P_HELD_BYTES {
        let from_channel = if packets.get(&channel).is_some_and(|q| !q.is_empty()) {
            Some(channel)
        } else {
            packets.iter().find(|(_, q)| !q.is_empty()).map(|(c, _)| *c)
        };
        let Some((_, old)) = from_channel
            .and_then(|c| packets.get_mut(&c))
            .and_then(VecDeque::pop_front)
        else {
            break;
        };
        *bytes -= old.len();
        held -= 1;
        dropped += 1;
    }
    *bytes += len;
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
        let body = if data.is_null() || size == 0 { &[][..] } else { unsafe { std::slice::from_raw_parts(data, size as usize) } };
        // P2P_SEND_UNRELIABLE 0, RELIABLE 1, UNRELIABLE_IMMEDIATE 2, RELIABLE_IMMEDIATE 3.
        let reliable = kind == 1 || kind == 3;
        let r = lan.send(peer, P2P, channel, body, reliable, true, true);
        crate::log_throttled!(4, |n| log!("galaxy SendP2PPacket n={n} to {id} {size} bytes ch={channel} -> {r:?}"));
        !matches!(r, peerparty_core::SendResult::Dropped | peerparty_core::SendResult::NoChannel)
    }
}

pub(super) fn front(channel: u8, take: bool) -> Option<(u64, Vec<u8>)> {
    take_packets();
    let mut st = crate::sys::lock(&S);
    let st = &mut *st;
    let q = st.packets.get_mut(&channel)?;
    if !take {
        return q.front().cloned();
    }
    let p = q.pop_front()?;
    st.packet_bytes -= p.1.len();
    Some(p)
}

pub(super) fn hand_out(
    p: Option<(u64, Vec<u8>)>,
    dest: *mut u8,
    cap: u32,
    size: *mut u32,
    from: *mut u64,
) -> bool {
    let Some((who, data)) = p else { return false };
    let n = data.len().min(cap as usize);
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

vmethod! {
    fn peek_p2p(_this: usize, dest: *mut u8, cap: u32, size: *mut u32, from: *mut u64, channel: u8) -> bool {
        ours();
        hand_out(front(channel, false), dest, cap, size, from)
    }
}

vmethod! {
    fn read_p2p(_this: usize, dest: *mut u8, cap: u32, size: *mut u32, from: *mut u64, channel: u8) -> bool {
        ours();
        hand_out(front(channel, true), dest, cap, size, from)
    }
}

vmethod! {
    fn p2p_available(_this: usize, size: *mut u32, channel: u8) -> bool {
        ours();
        let Some((_, data)) = front(channel, false) else { return false };
        if !size.is_null() {
            unsafe { *size = data.len() as u32 };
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

pub(super) fn on_event(ev: &Event) {
    match ev {
        Event::SearchDone { search, results } => search_done(*search, results),
        Event::JoinDone { lobby, result } => {
            let Some(id) = lobby_of(lobby) else { return };
            let listener = crate::sys::lock(&S).joins.remove(lobby).unwrap_or(0);
            // LOBBY_ENTER_RESULT_SUCCESS, DOES_NOT_EXIST, IS_FULL, ERROR.
            let code = match result {
                JoinResult::Ok => 0,
                JoinResult::NotFound => 1,
                JoinResult::Full => 2,
                _ => 3,
            };
            if code == 0 {
                if let Some(l) = lan().and_then(|lan| lan.lobby(lobby)) {
                    crate::sys::lock(&S).owners.insert(id, l.owner);
                }
            }
            log!("galaxy lobby {id} entered: {result:?}");
            let to = targets_locked(&crate::sys::lock(&S), LOBBY_ENTERED, listener);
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
                crate::sys::lock(&S)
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
            if me && *status == MemberStatus::Closed {
                let to = targets(LOBBY_LEFT, 0);
                // LOBBY_LEAVE_REASON_LOBBY_CLOSED, or no I/O failure before 1.133.
                let reason = if sdk() >= (1, 133, 0) { 2 } else { 0 };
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
            let c = CString::new(connect.clone()).unwrap_or_default();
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
    let mut st = crate::sys::lock(&S);
    if let Some((id, listener)) = st.data_requests.remove(&search) {
        let found = results
            .iter()
            .find(|l| lobby_of(&l.id) == Some(id))
            .cloned();
        if let Some(l) = &found {
            st.known.insert(id, l.clone());
        }
        let to = targets_locked(&st, LOBBY_DATA_RETRIEVE, listener);
        let data = if found.is_some() {
            targets_locked(&st, LOBBY_DATA, 0)
        } else {
            Vec::new()
        };
        st.queue.push_back(Box::new(move || {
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
        }));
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
            st.known.insert(id, l);
        }
    }
    let n = st.results.len() as u32;
    log!("galaxy lobby list: {n} lobbies");
    let to = targets_locked(&st, LOBBY_LIST, listener);
    st.queue.push_back(Box::new(move || {
        for l in to {
            // LOBBY_LIST_RESULT_SUCCESS
            virt!(l, 1, fn(u32, u32), n, 0);
        }
    }));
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
    if lan().is_none() {
        return;
    }
    for ev in net::take(Front::Galaxy) {
        on_event(&ev);
    }
    if let Some(lan) = lan() {
        let mut fresh = Vec::new();
        while let Some(p) = lan.receive_where(None, |s| s == CHAT) {
            if p.data.len() >= 8 {
                let lobby = u64::from_le_bytes(p.data[..8].try_into().unwrap());
                fresh.push((lobby, p.peer, p.data[8..].to_vec()));
            }
        }
        // Only from members of lobbies we're in (lobbychat.rs).
        let mut inbox = std::mem::take(&mut crate::sys::lock(&S).inbox);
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
        crate::sys::lock(&S).inbox = inbox;
        for (lobby, who, body) in heard {
            received_message(lobby, galaxy_id(who), body);
        }
    }
    ext::pump();
    take_packets();
    let fresh = std::mem::take(&mut crate::sys::lock(&S).unannounced);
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
    loop {
        let next = crate::sys::lock(&S).queue.pop_front();
        let Some(f) = next else { break };
        f();
    }
}

// ---- the DLL's exports ----

pub(super) type AccessorFn = unsafe extern "C" fn() -> usize;
pub(super) type VoidFn = unsafe extern "C" fn();
pub(super) type ErrorFn = unsafe extern "C" fn() -> usize;

pub(super) static ACCESSORS: OnceLock<Vec<(Iface, GenericDetour<AccessorFn>)>> = OnceLock::new();
pub(super) static PROCESS: OnceLock<GenericDetour<VoidFn>> = OnceLock::new();
pub(super) static GET_ERROR: OnceLock<GenericDetour<ErrorFn>> = OnceLock::new();

pub(super) fn accessor(iface: Iface) -> usize {
    let Some((_, h)) = ACCESSORS
        .get()
        .and_then(|v| v.iter().find(|(i, _)| *i == iface))
    else {
        return 0;
    };
    let real = unsafe { h.call() };
    wrap(real, iface)
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn detour_registrar() -> usize {
        accessor(Iface::Registrar)
    }
}
crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn detour_user() -> usize {
        accessor(Iface::User)
    }
}
crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn detour_friends() -> usize {
        accessor(Iface::Friends)
    }
}
crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn detour_matchmaking() -> usize {
        accessor(Iface::Matchmaking)
    }
}
crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn detour_networking() -> usize {
        accessor(Iface::Networking)
    }
}
crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn detour_stats() -> usize {
        accessor(Iface::Stats)
    }
}
crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn detour_utils() -> usize {
        accessor(Iface::Utils)
    }
}
crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn detour_apps() -> usize {
        accessor(Iface::Apps)
    }
}
crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn detour_storage() -> usize {
        accessor(Iface::Storage)
    }
}
crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn detour_cloud_storage() -> usize {
        accessor(Iface::CloudStorage)
    }
}
crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn detour_telemetry() -> usize {
        accessor(Iface::Telemetry)
    }
}
crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn detour_chat() -> usize {
        accessor(Iface::Chat)
    }
}
crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn detour_custom_networking() -> usize {
        accessor(Iface::CustomNetworking)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn detour_process() {
        if let Some(h) = PROCESS.get() {
            unsafe { h.call() };
        }
        let _ = std::panic::catch_unwind(pump);
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn detour_get_error() -> usize {
        if OURS_LAST.with(|c| c.replace(false)) {
            return 0;
        }
        let err = GET_ERROR.get().map_or(0, |h| unsafe { h.call() });
        if err != 0 && SIGNED_IN.load(Ordering::Relaxed) {
            // A call PeerParty left to Galaxy failed: IError's GetMsg (slot 2)
            // names it ("RequestUserData: not logged on").
            let msg = unsafe {
                let f = *(*(err as *const *const usize)).add(2);
                #[cfg(target_arch = "x86")]
                let f: unsafe extern "thiscall" fn(usize) -> *const c_char = std::mem::transmute(f);
                #[cfg(not(target_arch = "x86"))]
                let f: unsafe extern "C" fn(usize) -> *const c_char = std::mem::transmute(f);
                s(f(err))
            };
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
    let mut accessors = Vec::new();
    for (prefix, iface, f) in [
        (
            "?ListenerRegistrar@api@galaxy@@",
            Iface::Registrar,
            detour_registrar as AccessorFn,
        ),
        ("?User@api@galaxy@@", Iface::User, detour_user as AccessorFn),
        (
            "?Friends@api@galaxy@@",
            Iface::Friends,
            detour_friends as AccessorFn,
        ),
        (
            "?Matchmaking@api@galaxy@@",
            Iface::Matchmaking,
            detour_matchmaking as AccessorFn,
        ),
        (
            "?Networking@api@galaxy@@",
            Iface::Networking,
            detour_networking as AccessorFn,
        ),
        (
            "?Stats@api@galaxy@@",
            Iface::Stats,
            detour_stats as AccessorFn,
        ),
        (
            "?Utils@api@galaxy@@",
            Iface::Utils,
            detour_utils as AccessorFn,
        ),
        ("?Apps@api@galaxy@@", Iface::Apps, detour_apps as AccessorFn),
        (
            "?Storage@api@galaxy@@",
            Iface::Storage,
            detour_storage as AccessorFn,
        ),
        (
            "?CloudStorage@api@galaxy@@",
            Iface::CloudStorage,
            detour_cloud_storage as AccessorFn,
        ),
        (
            "?Telemetry@api@galaxy@@",
            Iface::Telemetry,
            detour_telemetry as AccessorFn,
        ),
        ("?Chat@api@galaxy@@", Iface::Chat, detour_chat as AccessorFn),
        (
            "?CustomNetworking@api@galaxy@@",
            Iface::CustomNetworking,
            detour_custom_networking as AccessorFn,
        ),
    ] {
        let Some(a) = find(prefix) else { continue };
        let target: AccessorFn = unsafe { std::mem::transmute(a) };
        let h = with_lock(|| unsafe {
            let h = GenericDetour::new(target, f).ok()?;
            h.enable().ok()?;
            Some(h)
        });
        match h {
            Some(h) => {
                accessors.push((iface, h));
                patched.push(a);
            }
            None => log!("galaxy {prefix}: not hooked"),
        }
    }
    let _ = ACCESSORS.set(accessors);
    if let Some(a) = find("?ProcessData@api@galaxy@@") {
        if arm(&PROCESS, a, detour_process as VoidFn) {
            patched.push(a);
        }
    }
    if let Some(a) = find("?GetError@api@galaxy@@") {
        if arm(&GET_ERROR, a, detour_get_error as ErrorFn) {
            patched.push(a);
        }
    }
    net::subscribe(Front::Galaxy);
    log!(
        "galaxy on for {name}: LAN players are friends, lobbies and P2P go over the LAN ({} exports hooked)",
        patched.len()
    );
    patched
}

pub(super) fn arm<T>(slot: &OnceLock<GenericDetour<T>>, addr: usize, detour: T) -> bool
where
    T: retour::Function + Copy + Send + Sync + 'static,
{
    crate::sys::detour::arm_at(slot, addr, detour, "galaxy", "detour")
}
