//! ISteamMatchmaking's lobbies on the LAN core's lobbies (namespace "steam.lobby"),
//! following Valve's Steamworks documentation: what a call returns, which callbacks
//! follow it and in what order.
//!
//! A Steam lobby's SteamID (chat account, lobby instance flags) is part of its core id
//! ("steam:<SteamID>"), so every copy names a lobby the same way and a SteamID from an
//! invite or rich presence is enough to join it. Lobby data is all public, as on
//! Steam; member data only travels inside the lobby. PeerParty's own keys
//! ("PeerParty:...", the game server and lobby type) never show up in the game's
//! lobby data.
//!
//! Search filters run here on every lobby the LAN returns, with Steam's comparisons
//! (lobby value against the filter's value).

use peerparty_core::sync::traced::Mutex;
use std::collections::{HashMap, HashSet};
use std::ffi::c_char;
use std::sync::LazyLock;
use std::time::Instant;

use peerparty_core::{
    Attr, Event, JoinResult, Lan, Lobby, MemberStatus, PeerId, Permission, Query, Value,
};

use crate::log;
use crate::net;
use crate::steam::lan::{bytes, c_str, peer_of, publish_presence, steam_id};
use crate::steam::obj::vtable_group;

pub const NS: &str = "steam.lobby";
const CHAT_SOCKET: &str = "steam:chat:";
const HIDDEN: &str = "peerparty:";
const KEY_TYPE: &str = "peerparty:type";
const KEY_JOINABLE: &str = "peerparty:joinable";
const KEY_SERVER: &str = "peerparty:gameserver";

const LOBBY_KICKED: i32 = 512;
const LOBBY_ENTER: i32 = 504;
const LOBBY_DATA_UPDATE: i32 = 505;
const LOBBY_CHAT_UPDATE: i32 = 506;
const LOBBY_CHAT_MSG: i32 = 507;
const LOBBY_GAME_CREATED: i32 = 509;
const LOBBY_MATCH_LIST: i32 = 510;
const LOBBY_CREATED: i32 = 513;

// EChatRoomEnterResponse
const ENTER_SUCCESS: u32 = 1;
const ENTER_DOESNT_EXIST: u32 = 2;
const ENTER_NOT_ALLOWED: u32 = 3;
const ENTER_FULL: u32 = 4;
const ENTER_ERROR: u32 = 5;
// EChatMemberStateChange
const ENTERED: u32 = 0x01;
const LEFT: u32 = 0x02;
const DISCONNECTED: u32 = 0x04;
const KICKED: u32 = 0x08;

#[repr(C)]
struct LobbyEnterT {
    lobby: u64,
    permissions: u32,
    locked: bool,
    response: u32,
}

#[repr(C)]
struct LobbyCreatedT {
    result: i32,
    lobby: u64,
}

#[repr(C)]
struct LobbyMatchListT {
    count: u32,
}

#[repr(C)]
struct LobbyDataUpdateT {
    lobby: u64,
    member: u64,
    success: u8,
}

#[repr(C)]
struct LobbyChatUpdateT {
    lobby: u64,
    changed: u64,
    making_change: u64,
    state: u32,
}

#[repr(C)]
struct LobbyChatMsgT {
    lobby: u64,
    user: u64,
    kind: u8,
    chat_id: u32,
}

#[repr(C)]
struct LobbyGameCreatedT {
    lobby: u64,
    server: u64,
    ip: u32,
    port: u16,
}

#[repr(C)]
struct LobbyKickedT {
    lobby: u64,
    admin: u64,
    disconnected: u8,
}

enum Filter {
    Str(String, String, i32),
    Num(String, i64, i32),
}

/// A lobby list request's filters. Steam applies those added before RequestLobbyList
/// to that request, and starts the next one empty.
#[derive(Default)]
struct Wanted {
    filters: Vec<Filter>,
    /// Near-value filters, the first added sorting first.
    near: Vec<(String, i64)>,
    slots: Option<u32>,
    max_results: Option<usize>,
}

#[derive(Default)]
struct State {
    /// Filters for the next RequestLobbyList.
    next: Wanted,
    /// The lobby list search in flight: (core search, our call, its filters).
    search: Option<(u64, u64, Wanted)>,
    results: Vec<u64>,
    /// Lobbies seen in searches and invites.
    known: HashMap<u64, Lobby>,
    /// core lobby id -> our JoinLobby call.
    joins: HashMap<String, u64>,
    /// core search -> lobby, for RequestLobbyData.
    data_requests: HashMap<u64, u64>,
    /// Lobby chat for the game to read: (SteamID, entry type, body) by lobby.
    chat: crate::invite::lobbychat::Log<(u64, u8, Vec<u8>)>,
    /// Chat from players not (yet) known to be members.
    chat_inbox: crate::invite::lobbychat::Inbox,
    /// The game server each lobby last announced, to spot a new one.
    servers: HashMap<u64, String>,
    /// When RequestLobbyData last answered for a lobby we're in (`request_lobby_data`).
    data_answered: HashMap<u64, std::time::Instant>,
    /// Members already exposed to the game for each joined/created lobby, so initial
    /// `Msg::State` snapshots on `JoinLobby` do not fire spurious `LobbyChatUpdate_t`
    /// (`ENTERED`) callbacks for pre-existing members or for ourselves.
    entered_members: HashMap<u64, HashSet<PeerId>>,
    /// Joined lobbies whose `JoinDone(Ok)` arrived before the initial `Msg::State` roster
    /// included us: maps `lobby -> JoinLobby call` so `LobbyEnter_t` is held until the full
    /// member list is readable via `GetNumLobbyMembers` / `GetLobbyMemberByIndex`.
    pending_enter: HashMap<u64, u64>,
}

impl State {
    fn note_lobby_entered(&mut self, lobby: u64, roster: impl IntoIterator<Item = PeerId>) {
        self.pending_enter.remove(&lobby);
        self.entered_members
            .insert(lobby, roster.into_iter().collect());
    }

    /// Called on `Event::JoinDone(Ok)`. Returns `true` if `roster` already includes `me`
    /// (so `LobbyEnter_t` can fire immediately), or `false` if `LobbyEnter_t` is deferred
    /// until the initial `Msg::State` arrives with our membership.
    fn begin_join_enter(
        &mut self,
        lobby: u64,
        call: u64,
        me: PeerId,
        roster: impl IntoIterator<Item = PeerId>,
    ) -> bool {
        let members: HashSet<PeerId> = roster.into_iter().collect();
        let ready = members.contains(&me);
        self.entered_members.insert(lobby, members);
        if ready {
            self.pending_enter.remove(&lobby);
        } else {
            self.pending_enter.insert(lobby, call);
        }
        ready
    }

    /// Completes a deferred `LobbyEnter_t` once `roster` contains `me`, seeding
    /// `entered_members` with the full initial roster and returning the original call handle.
    fn finish_pending_enter(
        &mut self,
        lobby: u64,
        me: PeerId,
        roster: impl IntoIterator<Item = PeerId>,
    ) -> Option<u64> {
        if !self.pending_enter.contains_key(&lobby) {
            return None;
        }
        let members: HashSet<PeerId> = roster.into_iter().collect();
        if !members.contains(&me) {
            return None;
        }
        let call = self.pending_enter.remove(&lobby)?;
        self.entered_members.insert(lobby, members);
        Some(call)
    }

    /// Records `member` joining `lobby` and returns whether `LobbyChatUpdate_t(ENTERED)`
    /// should be emitted. Matches Valve's Steamworks spec: never fires for ourselves or for
    /// members who were already in the lobby when `JoinLobby` completed.
    fn on_member_joined(&mut self, lobby: u64, me: PeerId, member: PeerId) -> bool {
        if self.pending_enter.contains_key(&lobby) {
            if let Some(seen) = self.entered_members.get_mut(&lobby) {
                seen.insert(member);
            }
            return false;
        }
        let Some(seen) = self.entered_members.get_mut(&lobby) else {
            return false;
        };
        let is_new = seen.insert(member);
        is_new && member != me
    }

    fn on_member_left(&mut self, lobby: u64, member: PeerId) -> bool {
        if let Some(seen) = self.entered_members.get_mut(&lobby) {
            seen.remove(&member);
        }
        !self.pending_enter.contains_key(&lobby)
    }

    fn is_pending_enter(&self, lobby: u64) -> bool {
        self.pending_enter.contains_key(&lobby)
    }
}

fn init_mm_state() -> Mutex<State> {
    Mutex::new("steam.mm.s", State::default())
}

/// Consolidated runtime state for `ISteamMatchmaking` lobbies.
///
/// # Lock ordering
/// `inner` (`steam.mm.s`) and `latest` (`steam.mm.latest`) are independent leaf mutexes;
/// never hold both at the same time, and never hold either across Steam callback
/// injection (`crate::steam::inject` / `complete`) or `lan.*` calls.
struct MmState {
    inner: LazyLock<Mutex<State>>,
    /// The lobby the game most recently created or joined. A game can be in several at
    /// once (one makes a fresh lobby when a player joins, without leaving the last), and
    /// invites and the overlay's Join go to the newest.
    latest: Mutex<Option<u64>>,
}

impl MmState {
    const fn new() -> Self {
        Self {
            inner: LazyLock::new(init_mm_state),
            latest: Mutex::new("steam.mm.latest", None),
        }
    }

    #[cfg(test)]
    #[allow(dead_code, reason = "test-only reset helper")]
    fn reset(&self) {
        *crate::steam::lock_sdk(&self.inner, "steam.mm.s") = State::default();
        *crate::steam::lock_sdk(&self.latest, "steam.mm.latest") = None;
    }
}

static STATE: MmState = MmState::new();

fn lan() -> Option<&'static Lan> {
    net::lan()
}

// ---- ids ----

fn core_id(lobby: u64) -> String {
    format!("steam:{lobby}")
}

fn steam_lobby(core: &str) -> Option<u64> {
    core.strip_prefix("steam:")?.parse().ok()
}

fn new_lobby_id() -> u64 {
    let r = peerparty_core::PeerId::random().0;
    let account = u32::from_le_bytes([r[0], r[1], r[2], r[3]]) | 1;
    // Public universe, chat account, k_EChatInstanceFlagLobby | k_EChatInstanceFlagMMSLobby.
    (1u64 << 56) | (8u64 << 52) | (0x60000u64 << 32) | account as u64
}

/// Keeps a lobby from an invite or search; returns its SteamID.
pub fn remember(lobby: &Lobby) -> u64 {
    let id = steam_lobby(&lobby.id).unwrap_or(0);
    if id != 0 {
        crate::steam::lock_sdk(&STATE.inner, "steam.mm.s")
            .known
            .insert(id, lobby.clone());
    }
    id
}

/// Our latest view of a lobby: as a member, else from a search or invite.
fn view(lobby: u64) -> Option<Lobby> {
    let core = core_id(lobby);
    lan().and_then(|l| l.lobby(&core)).or_else(|| {
        crate::steam::lock_sdk(&STATE.inner, "steam.mm.s")
            .known
            .get(&lobby)
            .cloned()
    })
}

/// Builds a Lobby handle from a LAN peer's `peerparty:steamlobby` presence entry
/// (e.g. a companion server child process hosting a Steam lobby on the host's behalf).
fn peer_lobby_from_presence(lan: &Lan, peer: PeerId, wanted: Option<u64>) -> Option<Lobby> {
    let id: u64 = lan
        .presence(peer)
        .into_iter()
        .find(|(k, _)| k == crate::steam::lan::KEY_STEAM_LOBBY)?
        .1
        .trim()
        .parse()
        .ok()?;
    if id == 0 || wanted.is_some_and(|w| w != id) {
        return None;
    }
    let mut l = Lobby::new(NS);
    l.id = core_id(id);
    l.owner = peer;
    l.join_by_id = true;
    Some(l)
}

/// A LAN lobby by SteamID, for invites. Also resolves lobbies owned by a companion
/// server child (or another LAN peer) advertising the lobby in its presence.
pub fn lobby_for(lobby: u64) -> Option<Lobby> {
    if let Some(l) = view(lobby) {
        return Some(l);
    }
    let lan = net::lan_if_started()?;
    let found = net::my_companions()
        .into_iter()
        .find_map(|p| peer_lobby_from_presence(lan, p, Some(lobby)))
        .or_else(|| {
            lan.peers()
                .into_iter()
                .map(|(p, _)| p)
                .find_map(|p| peer_lobby_from_presence(lan, p, Some(lobby)))
        })?;
    crate::steam::lock_sdk(&STATE.inner, "steam.mm.s")
        .known
        .entry(lobby)
        .or_insert_with(|| found.clone());
    Some(found)
}

fn note_latest(lobby: u64) {
    *crate::steam::lock_sdk(&STATE.latest, "steam.mm.latest") = Some(lobby);
}

fn forget_lobby(lobby: u64) -> Option<u64> {
    let mut st = crate::steam::lock_sdk(&STATE.inner, "steam.mm.s");
    st.joins.remove(&core_id(lobby));
    st.chat.forget(lobby);
    st.servers.remove(&lobby);
    st.data_answered.remove(&lobby);
    st.entered_members.remove(&lobby);
    st.pending_enter.remove(&lobby)
}

/// k_ELobbyTypeInvisible: the one kind a player may be in besides a regular lobby.
const TYPE_INVISIBLE: i64 = 3;

fn lobby_type(l: &Lobby) -> i64 {
    text(l, KEY_TYPE).and_then(|v| v.parse().ok()).unwrap_or(2)
}

/// Steam keeps a player in one regular lobby at a time (isteammatchmaking.h: "a user can
/// be in only one regular lobby, and up to two invisible lobbies"): entering regular
/// lobby `kept` leaves any other regular one. A game that makes a fresh lobby without
/// leaving its last (one does each time a player joins) would otherwise leave this
/// player in both, and players it left behind would still show as in its lobby.
fn leave_other_regular(kept: u64) {
    let Some(lan) = lan() else { return };
    let mine: Vec<(u64, i64, String)> = lan
        .my_lobbies(NS)
        .iter()
        .filter_map(|l| Some((steam_lobby(&l.id)?, lobby_type(l), l.id.clone())))
        .collect();
    let kinds: Vec<(u64, i64)> = mine.iter().map(|(id, kind, _)| (*id, *kind)).collect();
    for id in regular_to_leave(&kinds, kept) {
        let Some((_, _, core)) = mine.iter().find(|(i, ..)| *i == id) else {
            continue;
        };
        let r = lan.leave(core);
        forget_lobby(id);
        log!(
            "steam-lan entering lobby {kept} leaves lobby {id} (one regular lobby at a time, as on Steam): {r:?}"
        );
    }
}

/// The lobbies (id, type) to leave on entering `kept`: every other regular one, none
/// when `kept` is invisible.
fn regular_to_leave(mine: &[(u64, i64)], kept: u64) -> Vec<u64> {
    if mine
        .iter()
        .any(|(id, kind)| *id == kept && *kind == TYPE_INVISIBLE)
    {
        return Vec::new();
    }
    mine.iter()
        .filter(|(id, kind)| *id != kept && *kind != TYPE_INVISIBLE)
        .map(|(id, _)| *id)
        .collect()
}

pub fn current_lobby() -> Option<Lobby> {
    let lan = net::lan_if_started()?;
    let mine = lan.my_lobbies(NS);
    if !mine.is_empty() {
        let latest = (*crate::steam::lock_sdk(&STATE.latest, "steam.mm.latest")).map(core_id);
        return match latest.and_then(|id| mine.iter().position(|l| l.id == id)) {
            Some(i) => mine.into_iter().nth(i),
            None => mine.into_iter().next(),
        };
    }
    net::my_companions()
        .into_iter()
        .find_map(|p| peer_lobby_from_presence(lan, p, None))
}

/// The Steam lobby this process itself hosts or joined (excluding companion servers'
/// lobbies), for publishing `peerparty:steamlobby` in this process's own presence.
pub fn own_lobby_id() -> Option<u64> {
    let lan = net::lan_if_started()?;
    let mine = lan.my_lobbies(NS);
    let latest = (*crate::steam::lock_sdk(&STATE.latest, "steam.mm.latest")).map(core_id);
    let lobby = match latest.and_then(|id| mine.iter().position(|l| l.id == id)) {
        Some(i) => mine.into_iter().nth(i),
        None => mine.into_iter().next(),
    }?;
    steam_lobby(&lobby.id)
}

fn is_hidden(key: &str) -> bool {
    key.len() >= HIDDEN.len()
        && key.as_bytes()[..HIDDEN.len()].eq_ignore_ascii_case(HIDDEN.as_bytes())
}

fn attr<'a>(l: &'a Lobby, key: &str) -> Option<&'a Attr> {
    l.attrs.iter().find(|a| a.key == key)
}

fn text(l: &Lobby, key: &str) -> Option<String> {
    attr(l, key).map(|a| a.value.text())
}

fn visible_text(l: &Lobby, key: &str) -> Option<String> {
    (!is_hidden(key))
        .then(|| {
            l.attrs
                .iter()
                .find(|a| a.key.eq_ignore_ascii_case(key) && !is_hidden(&a.key))
                .map(|a| a.value.text())
        })
        .flatten()
}

fn visible(attrs: &[Attr]) -> Vec<&Attr> {
    attrs.iter().filter(|a| !is_hidden(&a.key)).collect()
}

fn permission(kind: i64, joinable: bool) -> Permission {
    match (kind, joinable) {
        // 4, PrivateUnique, is as private as 0.
        (_, false) | (0, _) | (4, _) => Permission::InviteOnly,
        (1, _) => Permission::Presence,
        _ => Permission::Public,
    }
}

/// A string the game passed: lobby data is UTF-8 and up to 8 KB, which the ASCII-only
/// `read::cstr` (for logs) would turn into "".
fn s(p: *const c_char) -> String {
    crate::sys::read::utf8(p as usize, 64 * 1024).unwrap_or_default()
}

fn data_update(lobby: u64, member: u64, ok: bool) {
    crate::steam::inject(
        LOBBY_DATA_UPDATE,
        bytes(&LobbyDataUpdateT {
            lobby,
            member,
            success: ok as u8,
        }),
    );
}

/// Applies an owner's edit to a lobby we host.
fn edit(lobby: u64, f: impl FnOnce(&mut Lobby)) -> bool {
    let core = core_id(lobby);
    let Some(lan) = lan() else { return false };
    if !lan.is_owner(&core) {
        return false;
    }
    let Some(mut l) = lan.lobby(&core) else {
        return false;
    };
    let before = l.clone();
    f(&mut l);
    let joinable = text(&l, KEY_JOINABLE).is_none_or(|v| v != "0");
    let kind = lobby_type(&l);
    l.permission = permission(kind, joinable);
    // An edit that changes nothing sends no LobbyDataUpdate_t (as with member data). A
    // game that sets its lobby's values again on every update would otherwise make
    // another one each time, delivered in the same dispatch, in a loop.
    if l == before {
        crate::log_throttled!(2, |n| {
            log!("steam-lan a lobby edit changes nothing: no LobbyDataUpdate (n={n})");
        });
        return true;
    }
    let ok = lan.update(&core, Some(&l), &[], &[]).is_ok();
    if ok {
        data_update(lobby, lobby, true);
    }
    ok
}

fn set_hidden(l: &mut Lobby, key: &str, value: String) {
    peerparty_core::set_attr(
        &mut l.attrs,
        Attr {
            key: key.into(),
            value: Value::Str(value),
            public: true,
        },
    );
}

// ---- search ----

fn lobby_int(l: &Lobby, key: &str) -> Option<i64> {
    visible_text(l, key).and_then(|v| v.trim().parse().ok())
}

/// Steam's ELobbyComparison: how the lobby's value compares with the filter's.
fn compare(ord: std::cmp::Ordering, cmp: i32) -> bool {
    use std::cmp::Ordering::*;
    match cmp {
        -2 => ord != Greater,
        -1 => ord == Less,
        0 => ord == Equal,
        1 => ord == Greater,
        2 => ord != Less,
        3 => ord != Equal,
        _ => true,
    }
}

fn passes(l: &Lobby, f: &Filter) -> bool {
    match f {
        Filter::Str(k, v, cmp) => match visible_text(l, k) {
            Some(have) => compare(have.as_str().cmp(v.as_str()), *cmp),
            None => *cmp == 3,
        },
        Filter::Num(k, v, cmp) => match lobby_int(l, k) {
            Some(have) => compare(have.cmp(v), *cmp),
            None => *cmp == 3,
        },
    }
}

/// The lobbies a request's filters pass, nearest first, at most its count.
fn filtered(results: &[Lobby], w: &Wanted) -> Vec<Lobby> {
    let mut hits: Vec<Lobby> = results
        .iter()
        .filter(|l| w.filters.iter().all(|f| passes(l, f)))
        .filter(|l| w.slots.is_none_or(|n| l.open_slots() >= n))
        .cloned()
        .collect();
    // One stable sort on every near filter's distance in order (a lobby without the
    // key last), so the first filter added decides first.
    if !w.near.is_empty() {
        hits.sort_by_cached_key(|l| {
            w.near
                .iter()
                .map(|(k, target)| lobby_int(l, k).map_or(u64::MAX, |v| v.abs_diff(*target)))
                .collect::<Vec<u64>>()
        });
    }
    hits.truncate(w.max_results.unwrap_or(50));
    hits
}

fn finish_search(results: &[Lobby]) -> (u64, u32) {
    let mut st = crate::steam::lock_sdk(&STATE.inner, "steam.mm.s");
    let Some((_, call, wanted)) = st.search.take() else {
        return (0, 0);
    };
    let hits = filtered(results, &wanted);
    st.results = hits.iter().filter_map(|l| steam_lobby(&l.id)).collect();
    for l in hits {
        if let Some(id) = steam_lobby(&l.id) {
            st.known.insert(id, l);
        }
    }
    (call, st.results.len() as u32)
}

// ---- ISteamMatchmaking ----

fn enter_result(lobby: u64, call: u64, response: u32) {
    let e = LobbyEnterT {
        lobby,
        permissions: 0,
        locked: false,
        response,
    };
    if call != 0 {
        crate::steam::complete(call, LOBBY_ENTER, bytes(&e));
    }
    crate::steam::inject(LOBBY_ENTER, bytes(&e));
    if response == ENTER_SUCCESS {
        data_update(lobby, lobby, true);
        publish_presence();
    }
}

/// Copies `src` into a C buffer of `cap` bytes, always NUL-terminated at a UTF-8 boundary.
fn copy_out(dst: *mut c_char, cap: i32, src: &str) {
    if cap > 0 {
        unsafe { crate::sys::ffi::copy_cstr(dst.cast::<u8>(), cap as usize, src) };
    }
}

fn chat_socket(lobby: u64) -> String {
    format!("{CHAT_SOCKET}{lobby}")
}

/// The longest lobby chat message Steam sends (and so the longest we take).
const CHAT_MAX: usize = 4096;

fn add_chat(lobby: u64, user: u64, data: Vec<u8>) {
    let chat_id = crate::steam::lock_sdk(&STATE.inner, "steam.mm.s")
        .chat
        .push(lobby, (user, 1, data));
    crate::steam::inject(
        LOBBY_CHAT_MSG,
        bytes(&LobbyChatMsgT {
            lobby,
            user,
            kind: 1,
            chat_id,
        }),
    );
}

fn server_text(ip: u32, port: u16, server: u64) -> String {
    format!("{ip}:{port}:{server}")
}

fn parse_server(v: &str) -> Option<(u32, u16, u64)> {
    let mut it = v.split(':');
    Some((
        it.next()?.parse().ok()?,
        it.next()?.parse().ok()?,
        it.next()?.parse().ok()?,
    ))
}

vtable_group! {
    pub fn matchmaking() {
        "RequestLobbyList" fn request_lobby_list(_this: usize) -> u64 {
            let call = crate::steam::new_call();
            let Some(lan) = lan() else { return 0 };
            let mut q = Query::new(NS);
            q.max_results = 500;
            let search = lan.search(q);
            let mut st = crate::steam::lock_sdk(&STATE.inner, "steam.mm.s");
            let wanted = std::mem::take(&mut st.next);
            st.search = Some((search, call, wanted));
            log!("steam-lan RequestLobbyList call={call:#x}");
            call
        }
        "AddRequestLobbyListStringFilter" fn add_string_filter(_this: usize, key: *const c_char, value: *const c_char, cmp: i32) {
            crate::steam::lock_sdk(&STATE.inner, "steam.mm.s").next.filters.push(Filter::Str(s(key), s(value), cmp));
        }
        "AddRequestLobbyListNumericalFilter" fn add_numerical_filter(_this: usize, key: *const c_char, value: i32, cmp: i32) {
            crate::steam::lock_sdk(&STATE.inner, "steam.mm.s").next.filters.push(Filter::Num(s(key), value as i64, cmp));
        }
        "AddRequestLobbyListNearValueFilter" fn add_near_filter(_this: usize, key: *const c_char, value: i32) {
            crate::steam::lock_sdk(&STATE.inner, "steam.mm.s").next.near.push((s(key), value as i64));
        }
        "AddRequestLobbyListFilterSlotsAvailable" fn add_slots_filter(_this: usize, n: i32) {
            crate::steam::lock_sdk(&STATE.inner, "steam.mm.s").next.slots = Some(n.max(0) as u32);
        }
        "AddRequestLobbyListResultCountFilter" fn add_count_filter(_this: usize, n: i32) {
            crate::steam::lock_sdk(&STATE.inner, "steam.mm.s").next.max_results = Some(n.max(0) as usize);
        }
        "AddRequestLobbyListDistanceFilter" fn ignore_i32(_this: usize, _v: i32) {}
        "AddRequestLobbyListCompatibleMembersFilter" fn ignore_u64(_this: usize, _v: u64) {}
        "GetLobbyByIndex" fn get_lobby_by_index(_this: usize, ret: *mut u64, index: i32) -> *mut u64 {
            let id = usize::try_from(index)
                .ok()
                .and_then(|i| crate::steam::lock_sdk(&STATE.inner, "steam.mm.s").results.get(i).copied())
                .unwrap_or(0);
            if !ret.is_null() {
                unsafe { ret.write_unaligned(id) };
            }
            ret
        }
        "CreateLobby" fn create_lobby(_this: usize, kind: i32, max_members: i32) -> u64 {
            let call = crate::steam::new_call();
            let Some(lan) = lan() else { return 0 };
            let id = new_lobby_id();
            let mut l = Lobby::new(NS);
            l.id = core_id(id);
            l.max_members = max_members.clamp(1, 250) as u32;
            l.permission = permission(kind as i64, true);
            l.join_by_id = true;
            set_hidden(&mut l, KEY_TYPE, kind.to_string());
            let created = lan.create_lobby(l).is_ok();
            log!("steam-lan CreateLobby type={kind} max={max_members} -> {id} ({created})");
            if created {
                crate::steam::lock_sdk(&STATE.inner, "steam.mm.s").note_lobby_entered(id, [lan.me()]);
                note_latest(id);
                if i64::from(kind) != TYPE_INVISIBLE {
                    leave_other_regular(id);
                }
            }
            let result = LobbyCreatedT {
                result: if created { 1 } else { 2 },
                lobby: if created { id } else { 0 },
            };
            crate::steam::complete(call, LOBBY_CREATED, bytes(&result));
            crate::steam::inject(LOBBY_CREATED, bytes(&result));
            if created {
                crate::steam::inject(
                    LOBBY_ENTER,
                    bytes(&LobbyEnterT {
                        lobby: id,
                        permissions: 0,
                        locked: kind == 0,
                        response: ENTER_SUCCESS,
                    }),
                );
                data_update(id, id, true);
                publish_presence();
            }
            call
        }
        "JoinLobby" fn join_lobby(_this: usize, lobby: u64) -> u64 {
            crate::steam::gs::note_join_activity();
            let call = crate::steam::new_call();
            let Some(lan) = lan() else { return 0 };
            let core = core_id(lobby);
            if lan.lobby(&core).is_some() {
                note_latest(lobby);
                enter_result(lobby, call, ENTER_SUCCESS);
                return call;
            }
            let known = crate::steam::lock_sdk(&STATE.inner, "steam.mm.s").known.get(&lobby).cloned();
            let r = match &known {
                Some(l) => lan.join(l).or_else(|_| lan.join_by_id(NS, &core)),
                None => lan.join_by_id(NS, &core),
            };
            log!("steam-lan JoinLobby {lobby} -> {r:?}");
            match r {
                Ok(()) => {
                    crate::steam::lock_sdk(&STATE.inner, "steam.mm.s").joins.insert(core, call);
                }
                Err(_) => enter_result(lobby, call, ENTER_DOESNT_EXIST),
            }
            call
        }
        "LeaveLobby" fn leave_lobby(_this: usize, lobby: u64) {
            if let Some(lan) = lan() {
                let r = lan.leave(&core_id(lobby));
                log!("steam-lan LeaveLobby {lobby} -> {r:?}");
            }
            forget_lobby(lobby);
            publish_presence();
        }
        "InviteUserToLobby" fn invite_user_to_lobby(_this: usize, lobby: u64, user: u64) -> bool {
            match (lobby_for(lobby), peer_of(user)) {
                (Some(l), Some(p)) => crate::invite::send_lobby(Some(p), l) > 0,
                _ => false,
            }
        }
        "GetNumLobbyMembers" fn get_num_lobby_members(_this: usize, lobby: u64) -> i32 {
            view(lobby).map_or(0, |l| l.members.len() as i32)
        }
        "GetLobbyMemberByIndex" fn get_lobby_member_by_index(_this: usize, ret: *mut u64, lobby: u64, index: i32) -> *mut u64 {
            let id = usize::try_from(index)
                .ok()
                .and_then(|i| view(lobby).and_then(|l| l.members.get(i).map(|m| steam_id(m.id))))
                .unwrap_or(0);
            crate::steam::lan::dump_answer(&format!("member #{index}"), || id.to_string());
            crate::log::throttled_key(("steam-lan member", &lobby, &index, &id), 1, |_| log!("steam-lan GetLobbyMemberByIndex {lobby} #{index} -> {id}"));
            if !ret.is_null() {
                unsafe { ret.write_unaligned(id) };
            }
            ret
        }
        "GetLobbyData" fn get_lobby_data(_this: usize, lobby: u64, key: *const c_char) -> *const c_char {
            let k = s(key);
            let v = view(lobby)
                .and_then(|l| {
                    let v = visible_text(&l, &k)?;
                    let mapped = crate::steam::lan::ids_in_text(l.owner, v.clone());
                    if mapped != v {
                        crate::log::throttled_key(("steam-lan lobby data mapped", &k), 3, |n| {
                            log!("steam-lan GetLobbyData {k}: {v} is {mapped} here (SteamIDs as this copy knows them) n={n}")
                        });
                    }
                    Some(mapped)
                })
                .unwrap_or_default();
            c_str(&v)
        }
        "SetLobbyData" fn set_lobby_data(_this: usize, lobby: u64, key: *const c_char, value: *const c_char) -> bool {
            let (k, v) = (s(key), s(value));
            crate::steam::lan::dump("set-lobby-data", None, format!("{k}={v}").as_bytes());
            crate::log::throttled_key(("steam-lan set lobby data", &k), 3, |n| {
                log!("steam-lan SetLobbyData {k}={} n={n}", v.chars().take(120).collect::<String>())
            });
            if k.is_empty() || is_hidden(&k) {
                return false;
            }
            edit(lobby, |l| {
                peerparty_core::set_attr(&mut l.attrs, Attr { key: k, value: Value::Str(v), public: true })
            })
        }
        "GetLobbyDataCount" fn get_lobby_data_count(_this: usize, lobby: u64) -> i32 {
            view(lobby).map_or(0, |l| visible(&l.attrs).len() as i32)
        }
        "GetLobbyDataByIndex" fn get_lobby_data_by_index(
            _this: usize,
            lobby: u64,
            index: i32,
            key: *mut c_char,
            key_size: i32,
            value: *mut c_char,
            value_size: i32,
        ) -> bool {
            let Some(l) = view(lobby) else { return false };
            let attrs = visible(&l.attrs);
            let Some(a) = usize::try_from(index).ok().and_then(|i| attrs.get(i)) else { return false };
            copy_out(key, key_size, &a.key);
            copy_out(value, value_size, &crate::steam::lan::ids_in_text(l.owner, a.value.text()));
            true
        }
        "DeleteLobbyData" fn delete_lobby_data(_this: usize, lobby: u64, key: *const c_char) -> bool {
            let k = s(key);
            if is_hidden(&k) {
                return false;
            }
            edit(lobby, |l| {
                peerparty_core::remove_attr(&mut l.attrs, &k);
            })
        }
        "GetLobbyMemberData" fn get_lobby_member_data(_this: usize, lobby: u64, user: u64, key: *const c_char) -> *const c_char {
            let k = s(key);
            let v = (|| {
                let l = view(lobby)?;
                let p = peer_of(user)?;
                let a = l.member(p)?.attrs.iter().find(|a| a.key.eq_ignore_ascii_case(&k))?;
                Some(crate::steam::lan::ids_in_text(p, a.value.text()))
            })()
            .unwrap_or_default();
            c_str(&v)
        }
        "SetLobbyMemberData" fn set_lobby_member_data(_this: usize, lobby: u64, key: *const c_char, value: *const c_char) {
            let (k, v) = (s(key), s(value));
            crate::steam::lan::dump("set-member-data", None, format!("{k}={v}").as_bytes());
            if k.is_empty() || is_hidden(&k) {
                return;
            }
            let Some(lan) = lan() else { return };
            // The same value again changes nothing, and Steam says nothing about it: a game
            // that sets its member data on every LobbyDataUpdate_t would otherwise answer
            // its own update forever.
            let same = lan
                .lobby(&core_id(lobby))
                .and_then(|l| l.member(lan.me()).and_then(|m| m.attrs.iter().find(|a| a.key.eq_ignore_ascii_case(&k)).map(|a| a.value.text() == v)))
                .unwrap_or(false);
            crate::log_throttled!(4, |n| {
                log!("steam-lan SetLobbyMemberData n={n} {k}{}", if same { " (unchanged: no update)" } else { "" })
            });
            if same {
                return;
            }
            let a = Attr { key: k, value: Value::Str(v), public: false };
            if lan.update(&core_id(lobby), None, &[a], &[]).is_ok() {
                data_update(lobby, crate::steam::lan::my_steam_id(), true);
            }
        }
        "SendLobbyChatMsg" fn send_lobby_chat_msg(_this: usize, lobby: u64, body: *const u8, len: i32) -> bool {
            let (Some(lan), Some(l)) = (lan(), view(lobby)) else { return false };
            let Ok(n) = usize::try_from(len) else { return false };
            if n == 0 {
                return false;
            }
            let Some(data) = (unsafe { crate::sys::ffi::bounded_bytes(body, n, CHAT_MAX) }) else {
                return false;
            };
            let data = data.to_vec();
            let me = lan.me();
            for m in l.members.iter().filter(|m| m.id != me) {
                lan.send(m.id, &chat_socket(lobby), 0, &crate::steam::lan::ids_out(m.id, &data), true, true, true);
            }
            add_chat(lobby, crate::steam::lan::my_steam_id(), data);
            true
        }
        "GetLobbyChatEntry" fn get_lobby_chat_entry(
            _this: usize,
            lobby: u64,
            chat_id: i32,
            user: *mut u64,
            data: *mut u8,
            cap: i32,
            kind: *mut i32,
        ) -> i32 {
            let st = crate::steam::lock_sdk(&STATE.inner, "steam.mm.s");
            let Some((from, k, body)) = (chat_id >= 0).then(|| st.chat.get(lobby, chat_id as u32)).flatten() else {
                return 0;
            };
            let n = body.len().min(cap.max(0) as usize);
            unsafe {
                if !user.is_null() {
                    user.write_unaligned(*from);
                }
                if !kind.is_null() {
                    *kind = *k as i32;
                }
                if !data.is_null() {
                    std::ptr::copy_nonoverlapping(body.as_ptr(), data, n);
                }
            }
            n as i32
        }
        "RequestLobbyData" fn request_lobby_data(_this: usize, lobby: u64) -> bool {
            let Some(lan) = lan() else { return false };
            if lan.lobby(&core_id(lobby)).is_some() {
                // A lobby we're in is always up to date: answered, but at most once a second,
                // so a game that asks again on every LobbyDataUpdate_t isn't answered in a loop.
                let answer = {
                    let mut st = crate::steam::lock_sdk(&STATE.inner, "steam.mm.s");
                    let due = st.data_answered.get(&lobby).is_none_or(|t| t.elapsed() >= std::time::Duration::from_secs(1));
                    if due {
                        st.data_answered.insert(lobby, std::time::Instant::now());
                    }
                    due
                };
                crate::log_throttled!(4, |n| {
                    log!("steam-lan RequestLobbyData n={n} for a lobby we're in{}", if answer { "" } else { " (answered within the last second: not again)" })
                });
                if answer {
                    data_update(lobby, lobby, true);
                }
                return true;
            }
            let mut q = Query::new(NS);
            q.lobby_id = Some(core_id(lobby));
            q.max_results = 1;
            let search = lan.search(q);
            crate::steam::lock_sdk(&STATE.inner, "steam.mm.s").data_requests.insert(search, lobby);
            true
        }
        "SetLobbyGameServer" fn set_lobby_game_server(_this: usize, lobby: u64, ip: u32, port: u16, server: u64) {
            let v = server_text(ip, port, server);
            if edit(lobby, |l| set_hidden(l, KEY_SERVER, v.clone())) {
                crate::steam::lock_sdk(&STATE.inner, "steam.mm.s").servers.insert(lobby, v);
                crate::steam::inject(
                    LOBBY_GAME_CREATED,
                    bytes(&LobbyGameCreatedT { lobby, server, ip, port }),
                );
            }
        }
        "GetLobbyGameServer" fn get_lobby_game_server(_this: usize, lobby: u64, ip: *mut u32, port: *mut u16, server: *mut u64) -> bool {
            let Some(l) = view(lobby) else {
                return false;
            };
            let Some((raw_ip, b, c)) = text(&l, KEY_SERVER).and_then(|v| parse_server(&v)) else {
                return false;
            };
            let a = resolve_server_ip_for_lobby(&l, raw_ip, b);
            unsafe {
                if !ip.is_null() {
                    *ip = a;
                }
                if !port.is_null() {
                    *port = b;
                }
                if !server.is_null() {
                    server.write_unaligned(c);
                }
            }
            true
        }
        "SetLobbyMemberLimit" fn set_lobby_member_limit(_this: usize, lobby: u64, max: i32) -> bool {
            edit(lobby, |l| l.max_members = max.clamp(1, 250) as u32)
        }
        "GetLobbyMemberLimit" fn get_lobby_member_limit(_this: usize, lobby: u64) -> i32 {
            view(lobby).map_or(0, |l| l.max_members as i32)
        }
        "SetLobbyType" fn set_lobby_type(_this: usize, lobby: u64, kind: i32) -> bool {
            edit(lobby, |l| set_hidden(l, KEY_TYPE, kind.to_string()))
        }
        "SetLobbyJoinable" fn set_lobby_joinable(_this: usize, lobby: u64, joinable: bool) -> bool {
            edit(lobby, |l| set_hidden(l, KEY_JOINABLE, (joinable as u8).to_string()))
        }
        "GetLobbyOwner" fn get_lobby_owner(_this: usize, ret: *mut u64, lobby: u64) -> *mut u64 {
            let id = view(lobby).map_or(0, |l| steam_id(l.owner));
            crate::steam::lan::dump_answer("owner", || id.to_string());
            crate::log::throttled_key(("steam-lan owner", &lobby, &id), 1, |_| log!("steam-lan GetLobbyOwner {lobby} -> {id}"));
            if !ret.is_null() {
                unsafe { ret.write_unaligned(id) };
            }
            ret
        }
        "SetLobbyOwner" fn set_lobby_owner(_this: usize, lobby: u64, owner: u64) -> bool {
            match (lan(), peer_of(owner)) {
                (Some(lan), Some(p)) => lan.promote(&core_id(lobby), p).is_ok(),
                _ => false,
            }
        }
        "SetLinkedLobby" fn set_linked_lobby(_this: usize, _lobby: u64, _dependent: u64) -> bool { false }
    }
}

/// Resolves a lobby's advertised game server IPv4 address for a remote member (`l.owner != me`)
/// so both `GetLobbyGameServer` and `LobbyGameCreated_t` hand the game a reachable address.
fn resolve_server_ip_for_lobby(l: &Lobby, raw_ip: u32, port: u16) -> u32 {
    if port == 0 {
        return raw_ip;
    }
    let Some(lan) = lan() else {
        return raw_ip;
    };
    if l.owner == lan.me() {
        return raw_ip;
    }
    let owner_vlan_ip = crate::net::vlan::active()
        .then(|| crate::net::vlan::vlan_ip_for_peer(l.owner))
        .flatten();
    resolve_lobby_game_server_ip(
        raw_ip,
        port,
        false,
        owner_vlan_ip,
        lan.peer_ip(l.owner),
        lan.game_address(l.owner),
    )
}

// ---- LAN events -> Steam callbacks ----

fn chat_update(lobby: u64, changed: u64, making_change: u64, state: u32) {
    crate::log::throttled_key(
        ("steam-lan chat update", &lobby, &changed, &state),
        2,
        |n| {
            log!(
                "steam-lan LobbyChatUpdate lobby {lobby}: {changed} (by {making_change}) state {state:#x} n={n}"
            )
        },
    );
    crate::steam::inject(
        LOBBY_CHAT_UPDATE,
        bytes(&LobbyChatUpdateT {
            lobby,
            changed,
            making_change,
            state,
        }),
    );
}

/// Runs from the game's Steam dispatch before events: lobby chat that arrived, from
/// members of lobbies we're in (lobbychat.rs).
pub fn tick() {
    let Some(lan) = lan() else { return };
    let mut fresh = Vec::new();
    while let Some(mut p) = lan.receive_where(None, |s| s.starts_with(CHAT_SOCKET)) {
        if let Ok(lobby) = p.socket[CHAT_SOCKET.len()..].parse::<u64>() {
            crate::steam::lan::ids_in(p.peer, &mut p.data);
            fresh.push((lobby, p.peer, p.data));
        }
    }
    let mut inbox =
        std::mem::take(&mut crate::steam::lock_sdk(&STATE.inner, "steam.mm.s").chat_inbox);
    let me = lan.me();
    let heard = inbox.sort(fresh, Instant::now(), CHAT_MAX, |lobby, who| {
        lan.lobby(&core_id(lobby))
            .is_some_and(|l| l.member(me).is_some() && l.member(who).is_some())
    });
    crate::steam::lock_sdk(&STATE.inner, "steam.mm.s").chat_inbox = inbox;
    for (lobby, who, data) in heard {
        add_chat(lobby, steam_id(who), data);
    }
}

pub fn on_event(ev: &Event) {
    let Some(lan) = lan() else { return };
    match ev {
        Event::ChanRequest { peer, socket } if socket.starts_with(CHAT_SOCKET) => {
            lan.accept(*peer, socket);
        }
        Event::SearchDone { search, results } => {
            let mine = crate::steam::lock_sdk(&STATE.inner, "steam.mm.s")
                .search
                .as_ref()
                .is_some_and(|(s, _, _)| s == search);
            if mine {
                let (call, count) = finish_search(results);
                log!("steam-lan RequestLobbyList found {count}");
                let r = bytes(&LobbyMatchListT { count });
                crate::steam::complete(call, LOBBY_MATCH_LIST, r.clone());
                crate::steam::inject(LOBBY_MATCH_LIST, r);
                return;
            }
            let wanted = crate::steam::lock_sdk(&STATE.inner, "steam.mm.s")
                .data_requests
                .remove(search);
            if let Some(lobby) = wanted {
                let found = results.iter().find(|l| steam_lobby(&l.id) == Some(lobby));
                if let Some(l) = found {
                    remember(l);
                }
                data_update(lobby, lobby, found.is_some());
            }
        }
        Event::JoinDone {
            lobby: core,
            result,
        } => {
            let Some(lobby) = steam_lobby(core) else {
                return;
            };
            let call = crate::steam::lock_sdk(&STATE.inner, "steam.mm.s")
                .joins
                .remove(core)
                .unwrap_or(0);
            let response = match result {
                JoinResult::Ok => ENTER_SUCCESS,
                JoinResult::Full => ENTER_FULL,
                JoinResult::NotFound | JoinResult::TimedOut => ENTER_DOESNT_EXIST,
                JoinResult::NotAllowed => ENTER_NOT_ALLOWED,
                #[allow(
                    unreachable_patterns,
                    reason = "fallback for future JoinResult variants"
                )]
                _ => ENTER_ERROR,
            };
            log!("steam-lan JoinLobby {lobby} done: {result:?}");
            if matches!(result, JoinResult::Ok) {
                let roster: Vec<PeerId> = lan
                    .lobby(core)
                    .map(|l| l.members.iter().map(|m| m.id).collect())
                    .unwrap_or_default();
                if !crate::steam::lock_sdk(&STATE.inner, "steam.mm.s").begin_join_enter(
                    lobby,
                    call,
                    lan.me(),
                    roster,
                ) {
                    log!(
                        "steam-lan JoinLobby {lobby}: waiting for initial roster before LobbyEnter"
                    );
                    return;
                }
                note_latest(lobby);
                leave_other_regular(lobby);
            }
            enter_result(lobby, call, response);
        }
        Event::LobbyUpdated { lobby: core } => {
            let Some(lobby) = steam_lobby(core) else {
                return;
            };
            if crate::steam::lock_sdk(&STATE.inner, "steam.mm.s").is_pending_enter(lobby) {
                let roster: Vec<PeerId> = lan
                    .lobby(core)
                    .map(|l| l.members.iter().map(|m| m.id).collect())
                    .unwrap_or_default();
                if let Some(call) = crate::steam::lock_sdk(&STATE.inner, "steam.mm.s")
                    .finish_pending_enter(lobby, lan.me(), roster.iter().copied())
                {
                    log!(
                        "steam-lan JoinLobby {lobby}: initial roster ready ({} member(s)); delivering LobbyEnter",
                        roster.len()
                    );
                    note_latest(lobby);
                    leave_other_regular(lobby);
                    enter_result(lobby, call, ENTER_SUCCESS);
                } else {
                    return;
                }
            }
            data_update(lobby, lobby, true);
            // A game server the owner announced since we last looked.
            let Some(l) = lan.lobby(core) else { return };
            if let Some(v) = text(&l, KEY_SERVER) {
                let new = crate::steam::lock_sdk(&STATE.inner, "steam.mm.s")
                    .servers
                    .insert(lobby, v.clone())
                    .as_ref()
                    != Some(&v);
                if let (true, Some((raw_ip, port, server))) = (new, parse_server(&v)) {
                    let ip = resolve_server_ip_for_lobby(&l, raw_ip, port);
                    crate::steam::inject(
                        LOBBY_GAME_CREATED,
                        bytes(&LobbyGameCreatedT {
                            lobby,
                            server,
                            ip,
                            port,
                        }),
                    );
                }
            }
        }
        Event::MemberUpdated {
            lobby: core,
            member,
        } => {
            let Some(lobby) = steam_lobby(core) else {
                return;
            };
            if crate::steam::lock_sdk(&STATE.inner, "steam.mm.s").is_pending_enter(lobby) {
                return;
            }
            data_update(lobby, steam_id(*member), true);
        }
        Event::MemberStatus {
            lobby: core,
            member,
            status,
        } => {
            let Some(lobby) = steam_lobby(core) else {
                return;
            };
            let who = steam_id(*member);
            let owner = lan.lobby(core).map_or(who, |l| steam_id(l.owner));
            match status {
                MemberStatus::Joined => {
                    if crate::steam::lock_sdk(&STATE.inner, "steam.mm.s").is_pending_enter(lobby) {
                        let roster: Vec<PeerId> = lan
                            .lobby(core)
                            .map(|l| l.members.iter().map(|m| m.id).collect())
                            .unwrap_or_default();
                        if let Some(call) = crate::steam::lock_sdk(&STATE.inner, "steam.mm.s")
                            .finish_pending_enter(lobby, lan.me(), roster.iter().copied())
                        {
                            log!(
                                "steam-lan JoinLobby {lobby}: initial roster ready ({} member(s)); delivering LobbyEnter",
                                roster.len()
                            );
                            note_latest(lobby);
                            leave_other_regular(lobby);
                            enter_result(lobby, call, ENTER_SUCCESS);
                            return;
                        }
                    }
                    if crate::steam::lock_sdk(&STATE.inner, "steam.mm.s").on_member_joined(
                        lobby,
                        lan.me(),
                        *member,
                    ) {
                        chat_update(lobby, who, who, ENTERED);
                    }
                }
                MemberStatus::Left if *member == lan.me() => {
                    if let Some(call) = forget_lobby(lobby) {
                        enter_result(lobby, call, ENTER_DOESNT_EXIST);
                        return;
                    }
                    chat_update(lobby, who, who, LEFT);
                    publish_presence();
                }
                MemberStatus::Left => {
                    if crate::steam::lock_sdk(&STATE.inner, "steam.mm.s")
                        .on_member_left(lobby, *member)
                    {
                        chat_update(lobby, who, who, LEFT);
                    }
                }
                MemberStatus::Disconnected if *member == lan.me() => {
                    if let Some(call) = forget_lobby(lobby) {
                        enter_result(lobby, call, ENTER_DOESNT_EXIST);
                        return;
                    }
                    chat_update(lobby, who, who, DISCONNECTED);
                    publish_presence();
                }
                MemberStatus::Disconnected => {
                    if crate::steam::lock_sdk(&STATE.inner, "steam.mm.s")
                        .on_member_left(lobby, *member)
                    {
                        chat_update(lobby, who, who, DISCONNECTED);
                    }
                }
                MemberStatus::Kicked if *member == lan.me() => {
                    if let Some(call) = forget_lobby(lobby) {
                        enter_result(lobby, call, ENTER_NOT_ALLOWED);
                        return;
                    }
                    crate::steam::inject(
                        LOBBY_KICKED,
                        bytes(&LobbyKickedT {
                            lobby,
                            admin: owner,
                            disconnected: 0,
                        }),
                    );
                    publish_presence();
                }
                MemberStatus::Kicked => {
                    if crate::steam::lock_sdk(&STATE.inner, "steam.mm.s")
                        .on_member_left(lobby, *member)
                    {
                        chat_update(lobby, who, owner, KICKED);
                    }
                }
                MemberStatus::Promoted => {}
                MemberStatus::Closed => {
                    if let Some(call) = forget_lobby(lobby) {
                        enter_result(lobby, call, ENTER_DOESNT_EXIST);
                        return;
                    }
                    crate::steam::inject(
                        LOBBY_KICKED,
                        bytes(&LobbyKickedT {
                            lobby,
                            admin: 0,
                            disconnected: 1,
                        }),
                    );
                    publish_presence();
                }
            }
            data_update(lobby, lobby, true);
        }
        _ => {}
    }
}

fn resolve_lobby_game_server_ip(
    advertised_ip: u32,
    port: u16,
    is_own_lobby: bool,
    owner_vlan_ip: Option<std::net::Ipv4Addr>,
    owner_peer_ip: Option<std::net::IpAddr>,
    owner_game_address: Option<std::net::IpAddr>,
) -> u32 {
    if port == 0 || is_own_lobby {
        return advertised_ip;
    }
    if let Some(vip) = owner_vlan_ip {
        return u32::from(vip);
    }
    let rewrite = advertised_ip == 0
        || std::net::Ipv4Addr::from(advertised_ip).is_loopback()
        || peerparty_core::fwd::is_vlan_ip(std::net::Ipv4Addr::from(advertised_ip))
        || matches!(
            owner_peer_ip,
            Some(std::net::IpAddr::V4(ip)) if peerparty_core::fwd::is_stand_in(ip)
        );
    if rewrite && let Some(std::net::IpAddr::V4(v4)) = owner_game_address {
        return u32::from(v4);
    }
    advertised_ip
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn callback_structs_have_steams_layout() {
        assert_eq!(size_of::<LobbyEnterT>(), 24);
        assert_eq!(size_of::<LobbyCreatedT>(), 16);
        assert_eq!(size_of::<LobbyDataUpdateT>(), 24);
        assert_eq!(size_of::<LobbyChatUpdateT>(), 32);
        assert_eq!(size_of::<LobbyChatMsgT>(), 24);
        assert_eq!(size_of::<LobbyGameCreatedT>(), 24);
        assert_eq!(size_of::<LobbyKickedT>(), 24);
    }

    #[test]
    fn lobby_ids_are_lobby_chat_ids_and_round_trip() {
        let id = new_lobby_id();
        assert_eq!(id >> 56, 1);
        assert_eq!((id >> 52) & 0xf, 8, "chat account");
        assert_eq!((id >> 32) & 0xfffff, 0x60000, "lobby instance flags");
        assert_eq!(steam_lobby(&core_id(id)), Some(id));
        assert_eq!(
            steam_lobby("0123abcd"),
            None,
            "EOS lobby ids aren't Steam's"
        );
    }

    #[test]
    fn filters_compare_the_lobby_value_with_the_filters() {
        let mut l = Lobby::new(NS);
        l.attrs.push(Attr {
            key: "level".into(),
            value: Value::Str("5".into()),
            public: true,
        });
        l.attrs.push(Attr {
            key: "mode".into(),
            value: Value::Str("coop".into()),
            public: true,
        });
        let num = |v, c| passes(&l, &Filter::Num("level".into(), v, c));
        assert!(num(5, 0) && num(6, -1) && num(5, -2) && num(4, 1) && num(5, 2) && num(4, 3));
        assert!(!num(5, -1) && !num(5, 1) && !num(5, 3));
        assert!(passes(&l, &Filter::Str("mode".into(), "coop".into(), 0)));
        assert!(!passes(&l, &Filter::Str("mode".into(), "pvp".into(), 0)));
        assert!(!passes(&l, &Filter::Str("missing".into(), "x".into(), 0)));
        assert!(passes(&l, &Filter::Str("missing".into(), "x".into(), 3)));
    }

    #[test]
    fn the_first_near_filter_sorts_first_and_huge_values_dont_overflow() {
        let lobby = |id: &str, level: &str, region: &str| {
            let mut l = Lobby::new(NS);
            l.id = id.into();
            l.attrs.push(Attr {
                key: "level".into(),
                value: Value::Str(level.into()),
                public: true,
            });
            l.attrs.push(Attr {
                key: "region".into(),
                value: Value::Str(region.into()),
                public: true,
            });
            l
        };
        let all = [
            lobby("a", "10", "1"),
            lobby("b", "5", "9"),
            lobby("c", "5", "2"),
            lobby("d", "-9223372036854775808", "2"),
        ];
        let w = Wanted {
            near: vec![("level".into(), 5), ("region".into(), 1)],
            ..Default::default()
        };
        let ids: Vec<String> = filtered(&all, &w).into_iter().map(|l| l.id).collect();
        assert_eq!(ids, ["c", "b", "a", "d"]);
        let w = Wanted {
            max_results: Some(1),
            filters: vec![Filter::Num("region".into(), 2, 0)],
            ..Default::default()
        };
        let ids: Vec<String> = filtered(&all, &w).into_iter().map(|l| l.id).collect();
        assert_eq!(ids, ["c"]);
    }

    #[test]
    fn entering_a_regular_lobby_leaves_the_other_regular_ones() {
        // Private (0), friends-only (1), public (2) are regular; invisible (3) isn't.
        let mine = [(10, 0), (11, 2), (12, TYPE_INVISIBLE), (13, 1)];
        assert_eq!(regular_to_leave(&mine, 13), vec![10, 11]);
        // Entering an invisible lobby leaves nothing.
        assert!(regular_to_leave(&mine, 12).is_empty());
        assert!(regular_to_leave(&[(13, 0)], 13).is_empty());
    }

    #[test]
    fn private_unique_lobbies_are_invite_only() {
        assert_eq!(permission(4, true), Permission::InviteOnly);
        assert_eq!(permission(3, true), Permission::Public);
    }

    #[test]
    fn game_server_round_trips() {
        assert_eq!(
            parse_server(&server_text(0x0a000001, 27015, 42)),
            Some((0x0a000001, 27015, 42))
        );
    }

    #[test]
    fn join_lobby_waits_for_roster_and_suppresses_initial_chat_updates() {
        let host = PeerId::random();
        let me = PeerId::random();
        let third = PeerId::random();
        let lobby = 42u64;

        // Case 1: initial Msg::State already landed before JoinDone is processed.
        let mut st = State::default();
        assert!(st.begin_join_enter(lobby, 10, me, [host, me]));
        assert!(
            !st.on_member_joined(lobby, me, host),
            "existing host must not fire ENTERED"
        );
        assert!(
            !st.on_member_joined(lobby, me, me),
            "self must not fire ENTERED"
        );
        assert!(
            st.on_member_joined(lobby, me, third),
            "new peer after join fires ENTERED"
        );
        // Leaving and rejoining fires ENTERED again.
        st.on_member_left(lobby, third);
        assert!(
            st.on_member_joined(lobby, me, third),
            "rejoining peer fires ENTERED"
        );

        // Case 2: JoinDone arrived before Msg::State (only host or empty roster so far).
        let mut st = State::default();
        assert!(
            !st.begin_join_enter(lobby, 11, me, [host]),
            "LobbyEnter must wait for self in roster"
        );
        assert!(st.is_pending_enter(lobby));
        assert_eq!(
            st.finish_pending_enter(lobby, me, [host]),
            None,
            "still missing self"
        );
        assert!(
            !st.on_member_joined(lobby, me, host),
            "suppressed while pending enter"
        );
        assert!(
            !st.on_member_left(lobby, third),
            "leave suppressed while pending enter"
        );
        // Initial Msg::State arrives with [host, me]: releases LobbyEnter with call 11 and seeds roster.
        assert_eq!(st.finish_pending_enter(lobby, me, [host, me]), Some(11));
        assert!(!st.is_pending_enter(lobby));
        assert!(
            !st.on_member_joined(lobby, me, host),
            "host from initial snapshot suppressed"
        );
        assert!(
            !st.on_member_joined(lobby, me, me),
            "self from initial snapshot suppressed"
        );
        assert!(
            st.on_member_joined(lobby, me, third),
            "subsequent join fires ENTERED"
        );
        assert!(
            st.on_member_left(lobby, third),
            "leave after enter fires LEFT"
        );

        // Case 3: Host creates lobby, then a joiner arrives.
        let mut st = State::default();
        st.note_lobby_entered(lobby, [host]);
        assert!(!st.on_member_joined(lobby, host, host));
        assert!(st.on_member_joined(lobby, host, me));
    }

    #[test]
    fn negative_indices_and_forget_lobby_cleanup() {
        let lobby = 777_001u64;
        let mut l = Lobby::new(NS);
        l.id = core_id(lobby);
        l.attrs.push(Attr {
            key: "mode".into(),
            value: Value::Str("coop".into()),
            public: true,
        });
        l.members.push(peerparty_core::Member {
            id: PeerId::random(),
            attrs: Vec::new(),
        });
        {
            let mut st = crate::steam::lock_sdk(&STATE.inner, "steam.mm.s");
            st.results.push(lobby);
            st.known.insert(lobby, l);
            st.joins.insert(core_id(lobby), 99);
        }

        let mut out = 123u64;
        unsafe { get_lobby_by_index(0, &mut out, -1) };
        assert_eq!(out, 0);

        out = 123;
        unsafe { get_lobby_member_by_index(0, &mut out, lobby, -1) };
        assert_eq!(out, 0);

        let mut kbuf = [0 as c_char; 16];
        let mut vbuf = [0 as c_char; 16];
        assert_eq!(
            unsafe {
                get_lobby_data_by_index(0, lobby, -1, kbuf.as_mut_ptr(), 16, vbuf.as_mut_ptr(), 16)
            },
            0
        );
        assert_eq!(
            unsafe {
                get_lobby_data_by_index(0, lobby, 0, kbuf.as_mut_ptr(), 16, vbuf.as_mut_ptr(), 16)
            },
            1
        );

        forget_lobby(lobby);
        {
            let mut st = crate::steam::lock_sdk(&STATE.inner, "steam.mm.s");
            assert!(!st.joins.contains_key(&core_id(lobby)));
            st.results.retain(|id| *id != lobby);
            st.known.remove(&lobby);
        }
    }

    #[test]
    fn resolve_lobby_game_server_ip_prefers_virtual_lan_ip() {
        let vip = std::net::Ipv4Addr::new(10, 240, 0, 1);
        let loopback = u32::from(std::net::Ipv4Addr::LOCALHOST);
        let lan_ip = std::net::Ipv4Addr::new(192, 168, 1, 50);
        let stand_in = std::net::Ipv4Addr::new(198, 18, 0, 2);

        // Another local split-screen slot: always prefer its virtual LAN IP over 0, loopback,
        // physical LAN IP, or already-matching virtual IP.
        for advertised in [0, loopback, u32::from(lan_ip), u32::from(vip)] {
            assert_eq!(
                resolve_lobby_game_server_ip(
                    advertised,
                    27015,
                    false,
                    Some(vip),
                    Some(std::net::IpAddr::V4(lan_ip)),
                    Some(std::net::IpAddr::V4(lan_ip)),
                ),
                u32::from(vip)
            );
        }

        // Own lobby or zero port: leave advertised IP untouched.
        assert_eq!(
            resolve_lobby_game_server_ip(
                loopback,
                27015,
                true,
                Some(vip),
                Some(std::net::IpAddr::V4(lan_ip)),
                Some(std::net::IpAddr::V4(lan_ip)),
            ),
            loopback
        );
        assert_eq!(
            resolve_lobby_game_server_ip(
                loopback,
                0,
                false,
                Some(vip),
                Some(std::net::IpAddr::V4(lan_ip)),
                Some(std::net::IpAddr::V4(lan_ip)),
            ),
            loopback
        );

        // Without virtual LAN IP: rewrite 0, loopback, and stand-in peers to game_address;
        // preserve explicit non-loopback LAN IP for direct LAN peers.
        assert_eq!(
            resolve_lobby_game_server_ip(
                0,
                27015,
                false,
                None,
                Some(std::net::IpAddr::V4(lan_ip)),
                Some(std::net::IpAddr::V4(lan_ip)),
            ),
            u32::from(lan_ip)
        );
        assert_eq!(
            resolve_lobby_game_server_ip(
                loopback,
                27015,
                false,
                None,
                Some(std::net::IpAddr::V4(lan_ip)),
                Some(std::net::IpAddr::V4(lan_ip)),
            ),
            u32::from(lan_ip)
        );
        assert_eq!(
            resolve_lobby_game_server_ip(
                u32::from(lan_ip),
                27015,
                false,
                None,
                Some(std::net::IpAddr::V4(stand_in)),
                Some(std::net::IpAddr::V4(stand_in)),
            ),
            u32::from(stand_in)
        );
        // Remote LAN peer advertising its own split-screen virtual IP: rewrite to its LAN IP.
        assert_eq!(
            resolve_lobby_game_server_ip(
                u32::from(vip),
                27015,
                false,
                None,
                Some(std::net::IpAddr::V4(lan_ip)),
                Some(std::net::IpAddr::V4(lan_ip)),
            ),
            u32::from(lan_ip)
        );
        let other_ip = u32::from(std::net::Ipv4Addr::new(192, 168, 1, 99));
        assert_eq!(
            resolve_lobby_game_server_ip(
                other_ip,
                27015,
                false,
                None,
                Some(std::net::IpAddr::V4(lan_ip)),
                Some(std::net::IpAddr::V4(lan_ip)),
            ),
            other_ip
        );
    }

    #[test]
    fn copy_out_does_not_split_multibyte_utf8() {
        let mut buf = [0x7Fi8; 6];
        copy_out(buf.as_mut_ptr(), buf.len() as i32, "日本語");
        let bytes: Vec<u8> = buf.iter().map(|&b| b as u8).collect();
        let end = bytes.iter().position(|&b| b == 0).unwrap();
        assert_eq!(std::str::from_utf8(&bytes[..end]), Ok("日"));
    }

    #[test]
    fn get_lobby_chat_entry_handles_unaligned_csteamid_out_pointer() {
        let lobby = 0x0186_0000_0000_0854u64;
        let sender = 0x0110_0001_1234_5678u64;
        let chat_id = crate::steam::lock_sdk(&STATE.inner, "steam.mm.s")
            .chat
            .push(lobby, (sender, 1, b"hi".to_vec()));
        let mut user_buf = [0xAAu8; 16];
        let unaligned = unsafe { user_buf.as_mut_ptr().add(1) }.cast::<u64>();
        let mut data = [0u8; 8];
        let mut kind = 0i32;
        let n = unsafe {
            get_lobby_chat_entry(
                0,
                lobby,
                chat_id as i32,
                unaligned,
                data.as_mut_ptr(),
                data.len() as i32,
                &mut kind,
            )
        };
        crate::steam::lock_sdk(&STATE.inner, "steam.mm.s")
            .chat
            .forget(lobby);
        assert_eq!(n, 2);
        assert_eq!(&data[..2], b"hi");
        assert_eq!(kind, 1);
        assert_eq!(user_buf[0], 0xAA);
        assert_eq!(&user_buf[1..9], &sender.to_le_bytes());
        assert_eq!(user_buf[9], 0xAA);
    }
}
