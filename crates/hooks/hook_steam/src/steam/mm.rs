//! ISteamMatchmaking's lobbies on the LAN core's lobbies (namespace "steam.lobby"),
//! following Valve's Steamworks documentation: what a call returns, which callbacks
//! follow it and in what order.
//!
//! A Steam lobby's SteamID (chat account, lobby instance flags) is part of its core id
//! (`"steam:<SteamID>"`), so every copy names a lobby the same way and a SteamID from an
//! invite or rich presence is enough to join it. Lobby data is all public, as on
//! Steam; member data only travels inside the lobby. PeerParty's own keys
//! ("peerparty:...", the game server and lobby type) never show up in the game's
//! lobby data.
//!
//! Search filters run here on every lobby the LAN returns, with Steam's comparisons
//! (lobby value against the filter's value).

mod events;
mod table;
#[cfg(test)]
mod tests;

pub use events::{on_event, tick};
pub use table::matchmaking;

#[cfg(test)]
use events::resolve_lobby_game_server_ip;
use events::resolve_server_ip_for_lobby;
#[cfg(test)]
use table::{
    get_lobby_by_index, get_lobby_chat_entry, get_lobby_data_by_index, get_lobby_member_by_index,
};

use peerparty_core::sync::traced::Mutex;
use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::c_char;
use std::sync::LazyLock;

use peerparty_core::{Attr, Lan, Lobby, PeerId, Permission, Value};

use crate::log;
use crate::net;
use crate::steam::abi::bytes;
use crate::steam::lan::publish_presence;

/// Lobby namespace used for Steam matchmaking lobbies.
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
    known_order: VecDeque<u64>,
    /// core lobby id -> our JoinLobby call.
    joins: HashMap<String, u64>,
    joins_order: VecDeque<String>,
    /// core search -> lobby, for RequestLobbyData.
    data_requests: HashMap<u64, u64>,
    data_requests_order: VecDeque<u64>,
    /// Lobby chat for the game to read: (SteamID, entry type, body) by lobby.
    chat: crate::invite::lobbychat::Log<(u64, u8, Vec<u8>)>,
    /// Chat from players not (yet) known to be members.
    chat_inbox: crate::invite::lobbychat::Inbox,
    /// The game server each lobby last announced, to spot a new one.
    servers: HashMap<u64, String>,
    servers_order: VecDeque<u64>,
    /// When RequestLobbyData last answered for a lobby we're in (`request_lobby_data`).
    data_answered: HashMap<u64, std::time::Instant>,
    data_answered_order: VecDeque<u64>,
    /// Members already exposed to the game for each joined/created lobby, so initial
    /// `Msg::State` snapshots on `JoinLobby` do not fire spurious `LobbyChatUpdate_t`
    /// (`ENTERED`) callbacks for pre-existing members or for ourselves.
    entered_members: HashMap<u64, HashSet<PeerId>>,
    entered_members_order: VecDeque<u64>,
    /// Joined lobbies whose `JoinDone(Ok)` arrived before the initial `Msg::State` roster
    /// included us: maps `lobby -> JoinLobby call` so `LobbyEnter_t` is held until the full
    /// member list is readable via `GetNumLobbyMembers` / `GetLobbyMemberByIndex`.
    pending_enter: HashMap<u64, u64>,
    pending_enter_order: VecDeque<u64>,
}

const MAX_TRACKED_LOBBIES: usize = 128;

impl State {
    fn note_lobby_entered(&mut self, lobby: u64, roster: impl IntoIterator<Item = PeerId>) {
        if self.pending_enter.remove(&lobby).is_some() {
            self.pending_enter_order.retain(|&id| id != lobby);
        }
        crate::util::baas::bounded_fifo_insert(
            &mut self.entered_members,
            &mut self.entered_members_order,
            lobby,
            roster.into_iter().collect(),
            MAX_TRACKED_LOBBIES,
            false,
        );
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
        crate::util::baas::bounded_fifo_insert(
            &mut self.entered_members,
            &mut self.entered_members_order,
            lobby,
            members,
            MAX_TRACKED_LOBBIES,
            false,
        );
        if ready {
            if self.pending_enter.remove(&lobby).is_some() {
                self.pending_enter_order.retain(|&id| id != lobby);
            }
        } else {
            crate::util::baas::bounded_fifo_insert(
                &mut self.pending_enter,
                &mut self.pending_enter_order,
                lobby,
                call,
                MAX_TRACKED_LOBBIES,
                false,
            );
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
        self.pending_enter_order.retain(|&id| id != lobby);
        crate::util::baas::bounded_fifo_insert(
            &mut self.entered_members,
            &mut self.entered_members_order,
            lobby,
            members,
            MAX_TRACKED_LOBBIES,
            false,
        );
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
        let mut st = crate::steam::lock_sdk(&STATE.inner, "steam.mm.s");
        let st = &mut *st;
        crate::util::baas::bounded_fifo_insert(
            &mut st.known,
            &mut st.known_order,
            id,
            lobby.clone(),
            MAX_TRACKED_LOBBIES,
            false,
        );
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
        .presence_value(peer, crate::steam::lan::KEY_STEAM_LOBBY)?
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
    let mut st = crate::steam::lock_sdk(&STATE.inner, "steam.mm.s");
    if !st.known.contains_key(&lobby) {
        let st = &mut *st;
        crate::util::baas::bounded_fifo_insert(
            &mut st.known,
            &mut st.known_order,
            lobby,
            found.clone(),
            MAX_TRACKED_LOBBIES,
            false,
        );
    }
    Some(found)
}

fn note_latest(lobby: u64) {
    *crate::steam::lock_sdk(&STATE.latest, "steam.mm.latest") = Some(lobby);
}

fn forget_lobby(lobby: u64) -> Option<u64> {
    let mut st = crate::steam::lock_sdk(&STATE.inner, "steam.mm.s");
    let core = core_id(lobby);
    if st.joins.remove(&core).is_some() {
        st.joins_order.retain(|id| id != &core);
    }
    st.chat.forget(lobby);
    if st.servers.remove(&lobby).is_some() {
        st.servers_order.retain(|&id| id != lobby);
    }
    if st.data_answered.remove(&lobby).is_some() {
        st.data_answered_order.retain(|&id| id != lobby);
    }
    if st.entered_members.remove(&lobby).is_some() {
        st.entered_members_order.retain(|&id| id != lobby);
    }
    let pending = st.pending_enter.remove(&lobby);
    if pending.is_some() {
        st.pending_enter_order.retain(|&id| id != lobby);
    }
    pending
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

/// Returns the local player's currently active Steam lobby, if any.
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
    key.as_bytes()
        .get(..HIDDEN.len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(HIDDEN.as_bytes()))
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

fn visible(attrs: &[Attr]) -> impl Iterator<Item = &Attr> {
    attrs.iter().filter(|a| !is_hidden(&a.key))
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
    let max = w.max_results.unwrap_or(50);
    let matches = results
        .iter()
        .filter(|l| w.filters.iter().all(|f| passes(l, f)))
        .filter(|l| w.slots.is_none_or(|n| l.open_slots() >= n));
    if w.near.is_empty() {
        return matches.take(max).cloned().collect();
    }
    let mut hits: Vec<Lobby> = matches.cloned().collect();
    // One stable sort on every near filter's distance in order (a lobby without the
    // key last), so the first filter added decides first.
    hits.sort_by_cached_key(|l| {
        w.near
            .iter()
            .map(|(k, target)| lobby_int(l, k).map_or(u64::MAX, |v| v.abs_diff(*target)))
            .collect::<Vec<u64>>()
    });
    hits.truncate(max);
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
            let st = &mut *st;
            crate::util::baas::bounded_fifo_insert(
                &mut st.known,
                &mut st.known_order,
                id,
                l,
                MAX_TRACKED_LOBBIES,
                false,
            );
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
        // SAFETY: `copy_cstr` checks for null and NUL-terminates within `cap` bytes.
        unsafe { crate::sys::ffi::copy_cstr(dst.cast::<u8>(), cap as usize, src) };
    }
}

fn chat_socket(lobby: u64) -> String {
    format!("{CHAT_SOCKET}{lobby}")
}

/// The longest lobby chat message Steam sends (and so the longest we take).
const CHAT_MAX: usize = 4096;

/// Maximum lobby chat packets drained in a single `events::tick` batch.
const CHAT_BATCH_MAX: usize = 256;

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
