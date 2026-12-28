//! PeerParty's PlayFab Lobby & Matchmaking layer (on in every game started through PeerParty): the game's PlayFab
//! lobbies and matchmaking tickets live on the LAN instead of PlayFab's services.
//!
//! Every `PF*` export of the game's PlayFab Multiplayer DLL is swapped by name
//! (swap.rs); the real library is never initialized. A PlayFab lobby is a LAN lobby
//! (namespace `playfab.lobby`) and its connection string is `LBL-<lobby id>`. Search
//! properties are public lobby attributes (`s:<key>`), lobby properties private ones
//! (`l:<key>`); each member carries its entity id (`pf`, `pft`) and its properties
//! (`m:<key>`). `PFMultiplayerFindLobbies` searches the LAN and applies PlayFab's
//! OData-style filter and sort strings itself.
//!
//! Matchmaking tickets go through the local PlayFab service's matchmaker (playfab/api.rs),
//! so both libraries pair tickets the same way. A match's lobby arrangement string is
//! `LBA-<creator entity>-<match id>`: the member whose ticket sorts first creates the
//! arranged lobby and the others join it.
//!
//! State changes queue up and reach the game through
//! `PFMultiplayerStartProcessing{Lobby,Matchmaking}StateChanges`, in the order the
//! library's header documents. Struct layouts follow PFLobby.h and PFMatchmaking.h
//! (github.com/PlayFab/PlayFabMultiplayerUnreal), checked against the C# interop of
//! the 1.7.2 Unity package. Game-server functions report E_NOTIMPL.

use peerparty_core::sync::traced::Mutex;
use std::any::Any;
use std::collections::{HashMap, HashSet};
use std::ffi::{CString, c_char};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use peerparty_core::{
    Attr, Event, JoinResult, Lan, Lobby, Member, MemberStatus, PeerId, Permission, Query, Value,
};

use crate::log;
use crate::net::{self, Front};
use crate::playfab::api::{self, Poll};
use crate::sys::pe::Export;

mod events;
mod exports;
mod lobby;
mod search;
#[cfg(test)]
mod tests;
mod types;

use exports::resolve;
pub(crate) use lobby::{
    RestCreate, RestUpdate, rest_create, rest_delete, rest_invite, rest_join, rest_join_arranged,
    rest_leave, rest_remove, rest_update,
};
use search::{Clause, SortKey};
pub(crate) use search::{rest_lobby, summaries};
use types::*;

/// Lobby namespace used for PlayFab Multiplayer lobbies.
pub const NS: &str = "playfab.lobby";
/// Prefix identifying PeerParty-issued PlayFab connection strings.
pub const CONNECT_PREFIX: &str = "LBL-";
const ARRANGED_PREFIX: &str = "LBA-";
const ENTITY_TYPE: &str = "title_player_account";
/// How long a member of a match keeps trying to join the lobby its creator makes.
const ARRANGED_WAIT: Duration = Duration::from_secs(30);
/// How long the other members give the creator before their first try: the creator
/// hears of the match up to a poll later, and a join that beats it waits out a timeout.
const ARRANGED_HEAD_START: Duration = Duration::from_secs(2);

const S_OK: i32 = 0;
const E_NOTIMPL: i32 = 0x8000_4001_u32 as i32;
const E_POINTER: i32 = 0x8000_4003_u32 as i32;
const E_ABORT: i32 = 0x8000_4004_u32 as i32;
const E_FAIL: i32 = 0x8000_4005_u32 as i32;
const E_ACCESSDENIED: i32 = 0x8007_0005_u32 as i32;
const E_INVALIDARG: i32 = 0x8007_0057_u32 as i32;
const E_TIMEOUT: i32 = 0x8007_05B4_u32 as i32;
const E_LOBBY_NOT_FOUND: i32 = 0x8007_0490_u32 as i32;
const E_LOBBY_FULL: i32 = 0x8007_0091_u32 as i32;

// PFLobbyStateChangeType
const CREATE_AND_JOIN_COMPLETED: u32 = 0;
const JOIN_COMPLETED: u32 = 1;
const MEMBER_ADDED: u32 = 2;
const ADD_MEMBER_COMPLETED: u32 = 3;
const MEMBER_REMOVED: u32 = 4;
const FORCE_REMOVE_COMPLETED: u32 = 5;
const LEAVE_COMPLETED: u32 = 6;
const UPDATED: u32 = 7;
const POST_UPDATE_COMPLETED: u32 = 8;
const DISCONNECTING: u32 = 9;
const DISCONNECTED: u32 = 10;
const JOIN_ARRANGED_COMPLETED: u32 = 11;
const FIND_LOBBIES_COMPLETED: u32 = 12;
const INVITE_RECEIVED: u32 = 13;
const INVITE_LISTENER_CHANGED: u32 = 14;
const SEND_INVITE_COMPLETED: u32 = 15;
const CONNECT_TO_LOBBY_COMPLETED: u32 = 23;

// PFLobbyMemberRemovedReason
const LOCAL_LEFT: u32 = 0;
const LOCAL_REMOVED: u32 = 1;
const REMOTE_LEFT: u32 = 2;

// PFLobbyDisconnectingReason
const NO_LOCAL_MEMBERS: u32 = 0;
const LOBBY_DELETED: u32 = 1;

// PFLobbyAccessPolicy
const ACCESS_FRIENDS: u32 = 1;
const ACCESS_PRIVATE: u32 = 2;

/// Who the lobby is open to. "Friends" is everyone the player plays with (the LAN, a
/// room), who find and join it as they would a public one; not public players.
fn permission_of(access: u32) -> Permission {
    match access {
        ACCESS_PRIVATE => Permission::InviteOnly,
        ACCESS_FRIENDS => Permission::Friends,
        _ => Permission::Public,
    }
}

// PFMatchmakingTicketStatus and PFMatchmakingStateChangeType
const TICKET_CREATING: u32 = 0;
const TICKET_WAITING: u32 = 3;
const TICKET_MATCHED: u32 = 4;
const TICKET_CANCELED: u32 = 5;
const TICKET_FAILED: u32 = 6;
const TICKET_STATUS_CHANGED: u32 = 0;
const TICKET_COMPLETED: u32 = 1;

// ---- entity keys ----

struct KeyStore {
    _id: CString,
    _ty: CString,
    key: EntityKey,
}

const MAX_KEYS: usize = 1024;

#[derive(Default)]
struct KeyCache {
    by_id: HashMap<String, HashMap<String, &'static KeyStore>>,
    count: usize,
}

/// Entity keys handed to the game, kept for the life of the process (bounded).
static KEYS: LazyLock<Mutex<KeyCache>> =
    LazyLock::new(|| Mutex::new("playfab.mp.keys", KeyCache::default()));

static EMPTY_KEY: EntityKey = EntityKey { id: 0, ty: 0 };

fn key_with(keys: &mut KeyCache, id: &str, ty: &str) -> &'static EntityKey {
    if let Some(store) = keys.by_id.get(id).and_then(|tys| tys.get(ty)) {
        return &store.key;
    }
    if keys.count >= MAX_KEYS {
        return &EMPTY_KEY;
    }
    let id_c = cstring(id);
    let ty_c = cstring(ty);
    let key = EntityKey {
        id: id_c.as_ptr() as usize,
        ty: ty_c.as_ptr() as usize,
    };
    let leaked: &'static KeyStore = Box::leak(Box::new(KeyStore {
        _id: id_c,
        _ty: ty_c,
        key,
    }));
    if let Some(tys) = keys.by_id.get_mut(id) {
        tys.insert(ty.to_string(), leaked);
    } else {
        let mut tys = HashMap::new();
        tys.insert(ty.to_string(), leaked);
        keys.by_id.insert(id.to_string(), tys);
    }
    keys.count += 1;
    &leaked.key
}

fn key_ref(id: &str, ty: &str) -> &'static EntityKey {
    let mut keys = crate::sys::lock(&KEYS);
    key_with(&mut keys, id, ty)
}

fn key(id: &str, ty: &str) -> EntityKey {
    *key_ref(id, ty)
}

/// # Safety
///
/// `p`, if non-null, must point to a readable `EntityKey` whose string pointers are either
/// null or valid readable NUL-terminated UTF-8 strings.
unsafe fn entity_in(p: *const EntityKey) -> Option<(String, String)> {
    if p.is_null() {
        return None;
    }
    // SAFETY: Caller guarantees `p` points to a readable `EntityKey` when non-null;
    // `read_unaligned` avoids alignment requirements.
    let k = unsafe { p.read_unaligned() };
    // SAFETY: Caller guarantees `k.id` is null or a readable NUL-terminated UTF-8 string.
    let id = unsafe { text(k.id as *const c_char) };
    // SAFETY: Caller guarantees `k.ty` is null or a readable NUL-terminated UTF-8 string.
    let ty = unsafe { text(k.ty as *const c_char) };
    (!id.is_empty()).then(|| {
        (
            id,
            if ty.is_empty() {
                ENTITY_TYPE.into()
            } else {
                ty
            },
        )
    })
}

// ---- helpers ----

pub(super) use crate::playfab::cstring;

/// # Safety
///
/// `p`, if non-null, must point to a readable NUL-terminated UTF-8 string.
unsafe fn text(p: *const c_char) -> String {
    if p.is_null() {
        String::new()
    } else {
        // Any UTF-8, and longer than a log line: names, JSON attributes, filters.
        crate::sys::read::utf8(p as usize, 64 * 1024).unwrap_or_default()
    }
}

/// # Safety
///
/// `out`, if non-null, must point to valid writable storage for `T`.
unsafe fn put<T>(out: *mut T, v: T) {
    if !out.is_null() {
        // SAFETY: Caller guarantees `out` points to writable storage for `T` when non-null;
        // `write_unaligned` avoids alignment requirements.
        unsafe { out.write_unaligned(v) };
    }
}

/// Key/value arrays from the game. A null value means "delete this key".
///
/// # Safety
///
/// `keys` must point to at least `count` readable `usize` string pointers; if `values`
/// is non-zero it must also point to at least `count` readable `usize` string pointers.
unsafe fn pairs(count: u32, keys: usize, values: usize) -> Vec<(String, Option<String>)> {
    const MAX_PAIRS: u32 = 4096;
    if keys == 0 || count == 0 {
        return Vec::new();
    }
    if count > MAX_PAIRS {
        log!("pfmp-lan ignoring implausible property count {count}");
        return Vec::new();
    }
    (0..count as usize)
        // SAFETY: `count <= MAX_PAIRS` and caller guarantees `keys` (and non-zero `values`)
        // hold `count` readable string pointers.
        .map(|i| unsafe {
            let k = *(keys as *const usize).add(i);
            let v = if values == 0 {
                0
            } else {
                *(values as *const usize).add(i)
            };
            (
                text(k as *const c_char),
                (v != 0).then(|| text(v as *const c_char)),
            )
        })
        .filter(|(k, _)| !k.is_empty())
        .collect()
}

/// Removes the lobby properties holding `value` from the lobbies this copy owns: a
/// network's descriptor once the network is gone (party/'s `end_network`). A game
/// that leaves its network when the last other player goes may leave the descriptor in
/// its lobby; a player coming back would read it, try the gone network and leave
/// before the owner sees it. Without it, they wait for the owner's next one, as on
/// their first join. The properties removed, for the log.
pub(crate) fn forget_value(lan: &Lan, value: &str) -> usize {
    let mut removed = 0;
    for mut l in lan.my_lobbies(NS) {
        if !lan.is_owner(&l.id) {
            continue;
        }
        let before = l.attrs.len();
        l.attrs
            .retain(|a| !(a.key.starts_with("l:") && a.value.text() == value));
        let n = before - l.attrs.len();
        if n > 0 && lan.update(&l.id, Some(&l), &[], &[]).is_ok() {
            removed += n;
        }
    }
    removed
}

fn str_attr(key: String, value: &str, public: bool) -> Attr {
    Attr {
        key,
        value: Value::Str(value.to_string()),
        public,
    }
}

fn attr_text(attrs: &[Attr], key: &str) -> Option<String> {
    peerparty_core::find_attr(attrs, key).map(|a| a.value.text())
}

pub(super) use crate::playfab::new_guid;

/// Text kept alive with a queued state change, plus a pointer array over it.
#[derive(Default)]
struct Strings {
    owned: Vec<CString>,
}

impl Strings {
    fn add(&mut self, s: &str) -> usize {
        self.add_cstring(cstring(s))
    }

    fn add_cstring(&mut self, c: CString) -> usize {
        let p = c.as_ptr() as usize;
        self.owned.push(c);
        p
    }

    fn array(&mut self, items: &[String]) -> Vec<usize> {
        items.iter().map(|s| self.add(s)).collect()
    }
}

fn ptr_of<T>(v: &[T]) -> usize {
    if v.is_empty() { 0 } else { v.as_ptr() as usize }
}

// ---- a lobby as the game sees it ----

struct ViewMember {
    peer: PeerId,
    entity: String,
    ty: String,
    props: Vec<(CString, CString)>,
    prop_keys: Vec<usize>,
}

/// A snapshot of a lobby. The game reads it through the PFLobbyGet* functions, so a
/// replaced snapshot stays alive until the next state-change batch.
#[derive(Default)]
struct View {
    id: CString,
    connection: CString,
    owner: Option<(String, String)>,
    max_members: u32,
    access: u32,
    lock: u32,
    migration: u32,
    search: Vec<(CString, CString)>,
    search_keys: Vec<usize>,
    props: Vec<(CString, CString)>,
    prop_keys: Vec<usize>,
    members: Vec<ViewMember>,
    member_keys: Vec<EntityKey>,
}

fn prefixed(attrs: &[Attr], prefix: &str) -> Vec<(CString, CString)> {
    attrs
        .iter()
        .filter_map(|a| {
            a.key
                .strip_prefix(prefix)
                .map(|k| (cstring(k), cstring(&a.value.text())))
        })
        .collect()
}

fn keys_of(props: &[(CString, CString)]) -> Vec<usize> {
    props.iter().map(|(k, _)| k.as_ptr() as usize).collect()
}

fn find_prop<'a>(props: &'a [(CString, CString)], key: &str) -> Option<&'a CString> {
    props
        .iter()
        .find(|(k, _)| k.to_bytes() == key.as_bytes())
        .map(|(_, v)| v)
}

/// The entity behind a LAN member, once its attributes have arrived. With PeerParty's
/// PlayFab answering here it is the one the member's PeerParty id gives, not what the
/// member says it is: no member can pass as another's entity (take its seat, have the
/// owner act on it). With the real PlayFab, entities are the service's own.
/// Whether every player's entity is the one their PeerParty id gives (this game's
/// PlayFab is PeerParty's). In a unit test, members' entities are as they sent them,
/// whatever service another test started in the same process.
fn entities_are_ours() -> bool {
    !cfg!(test) && crate::https::serving()
}

fn member_entity(m: &Member) -> Option<(String, String)> {
    let id = attr_text(&m.attrs, "pf")?;
    if entities_are_ours() {
        let real = api::entity_of(m.id);
        if id != real {
            crate::log::throttled_key(("pfmp-lan entity", m.id), 1, |_| {
                log!(
                    "pfmp-lan member {} says it is entity {id}; it is {real}",
                    m.id
                );
            });
        }
        return Some((real, ENTITY_TYPE.into()));
    }
    let ty = attr_text(&m.attrs, "pft").unwrap_or_else(|| ENTITY_TYPE.into());
    Some((id, ty))
}

fn num_attr(l: &Lobby, key: &str) -> u32 {
    l.attr(key)
        .and_then(|a| a.value.text().parse().ok())
        .unwrap_or(0)
}

impl View {
    fn placeholder(id: &str) -> View {
        View {
            id: cstring(id),
            connection: cstring(&format!("{CONNECT_PREFIX}{id}")),
            ..Default::default()
        }
    }

    fn of(l: &Lobby) -> View {
        let members: Vec<ViewMember> = l
            .members
            .iter()
            .filter_map(|m| {
                let (entity, ty) = member_entity(m)?;
                let props = prefixed(&m.attrs, "m:");
                let prop_keys = keys_of(&props);
                Some(ViewMember {
                    peer: m.id,
                    entity,
                    ty,
                    props,
                    prop_keys,
                })
            })
            .collect();
        let member_keys = {
            let mut keys = crate::sys::lock(&KEYS);
            members
                .iter()
                .map(|m| *key_with(&mut keys, &m.entity, &m.ty))
                .collect()
        };
        let owner = members
            .iter()
            .find(|m| m.peer == l.owner)
            .map(|m| (m.entity.clone(), m.ty.clone()));
        let search = prefixed(&l.attrs, "s:");
        let props = prefixed(&l.attrs, "l:");
        View {
            id: cstring(&l.id),
            connection: cstring(&format!("{CONNECT_PREFIX}{}", l.id)),
            owner,
            max_members: l.max_members,
            access: num_attr(l, "acc"),
            lock: num_attr(l, "lock"),
            migration: num_attr(l, "mig"),
            search_keys: keys_of(&search),
            search,
            prop_keys: keys_of(&props),
            props,
            members,
            member_keys,
        }
    }

    fn member(&self, entity: &str) -> Option<&ViewMember> {
        self.members
            .iter()
            .find(|m| m.entity.eq_ignore_ascii_case(entity))
    }
}

/// Keys added, changed or removed between two property lists.
fn changed_keys(old: &[(CString, CString)], new: &[(CString, CString)]) -> Vec<String> {
    let mut out: Vec<String> = new
        .iter()
        .filter(|(k, v)| {
            old.iter()
                .find(|(ok, _)| ok == k)
                .is_none_or(|(_, ov)| ov != v)
        })
        .map(|(k, _)| k.to_string_lossy().into_owned())
        .collect();
    out.extend(
        old.iter()
            .filter(|(k, _)| !new.iter().any(|(nk, _)| nk == k))
            .map(|(k, _)| k.to_string_lossy().into_owned()),
    );
    out
}

#[derive(Default, Debug, PartialEq)]
struct Diff {
    added: Vec<(String, String)>,
    removed: Vec<(String, String)>,
    owner: bool,
    max_members: bool,
    access: bool,
    lock: bool,
    search: Vec<String>,
    props: Vec<String>,
    /// Members in both snapshots whose properties changed.
    members: Vec<(String, String, Vec<String>)>,
}

impl Diff {
    fn updated(&self) -> bool {
        self.owner
            || self.max_members
            || self.access
            || self.lock
            || !self.search.is_empty()
            || !self.props.is_empty()
            || !self.members.is_empty()
    }
}

fn diff(old: &View, new: &View) -> Diff {
    let mut d = Diff {
        owner: old.owner != new.owner,
        max_members: old.max_members != new.max_members,
        access: old.access != new.access,
        lock: old.lock != new.lock,
        search: changed_keys(&old.search, &new.search),
        props: changed_keys(&old.props, &new.props),
        ..Default::default()
    };
    for m in &new.members {
        match old.member(&m.entity) {
            None => d.added.push((m.entity.clone(), m.ty.clone())),
            Some(o) => {
                let keys = changed_keys(&o.props, &m.props);
                if !keys.is_empty() {
                    d.members.push((m.entity.clone(), m.ty.clone(), keys));
                }
            }
        }
    }
    for o in &old.members {
        if new.member(&o.entity).is_none() {
            d.removed.push((o.entity.clone(), o.ty.clone()));
        }
    }
    d
}

// ---- PeerParty's objects ----

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum JoinKind {
    Join,
    Arranged,
    Connect,
}

#[expect(
    clippy::large_enum_variant,
    reason = "single active phase per lobby entry"
)]
enum Phase {
    Joining {
        kind: JoinKind,
        ctx: usize,
        /// For an arranged lobby: when to stop retrying, and the lobby to create if
        /// nobody has (None while someone else is expected to create it).
        until: Instant,
        create: Option<Lobby>,
        /// Set while the first try waits for the creator.
        first_try: Option<Instant>,
    },
    Joined,
    Gone,
}

struct LobbyObj {
    id: String,
    entity: String,
    ty: String,
    member_attrs: Vec<Attr>,
    phase: Phase,
    view: Box<View>,
    dirty: bool,
}

struct Search {
    entity: (String, String),
    ctx: usize,
    filter: Vec<Clause>,
    sort: Vec<SortKey>,
    count: usize,
    friends: bool,
}

/// What a match's details point into.
struct MatchMem {
    _strings: Strings,
    _members: Vec<MatchMember>,
    _regions: Vec<usize>,
    details: MatchDetails,
}

struct TicketObj {
    id: String,
    id_c: CString,
    queue: String,
    ctx: usize,
    status: u32,
    /// Set by the ticket's watcher thread; the next batch tells the game.
    outcome: Option<Poll>,
    done: bool,
    details: Option<Box<MatchMem>>,
}

/// One queued state change and the memory it points into.
struct Change {
    ptr: usize,
    _c: Box<dyn Any + Send>,
    _keep: Vec<Box<dyn Any + Send>>,
}

#[derive(Default)]
struct Batches {
    queue: Vec<Change>,
    in_flight: Vec<Change>,
    in_flight_ptrs: Vec<usize>,
    /// Handles to forget once the game has seen the changes ending them.
    forget: Vec<usize>,
    forget_in_flight: Vec<usize>,
}

impl Batches {
    fn push<T: Any + Send>(&mut self, c: T, keep: Vec<Box<dyn Any + Send>>) {
        const MAX_QUEUED_CHANGES: usize = 4096;
        if self.queue.len() >= MAX_QUEUED_CHANGES {
            return;
        }
        let b = Box::new(c);
        let ptr = &*b as *const T as usize;
        self.queue.push(Change {
            ptr,
            _c: b,
            _keep: keep,
        });
    }

    fn start(&mut self) -> (u32, usize) {
        let batch = std::mem::take(&mut self.queue);
        self.forget_in_flight
            .extend(std::mem::take(&mut self.forget));
        self.in_flight_ptrs.clear();
        self.in_flight_ptrs.extend(batch.iter().map(|c| c.ptr));
        self.in_flight = batch;
        (
            self.in_flight_ptrs.len() as u32,
            ptr_of(&self.in_flight_ptrs),
        )
    }

    fn finish(&mut self) -> Vec<usize> {
        self.in_flight.clear();
        self.in_flight_ptrs.clear();
        std::mem::take(&mut self.forget_in_flight)
    }

    fn kinds(&self) -> Vec<u32> {
        self.in_flight
            .iter()
            // SAFETY: Every state-change struct stored in `in_flight` is `#[repr(C)]` with a
            // leading `ty: u32` field and stays boxed in `_c` for the life of `in_flight`.
            .map(|c| unsafe { *(c.ptr as *const u32) })
            .collect()
    }
}

#[derive(Default)]
struct State {
    initialized: bool,
    lobbies: HashMap<usize, LobbyObj>,
    tickets: HashMap<usize, TicketObj>,
    contexts: HashMap<usize, usize>,
    searches: HashMap<u64, Search>,
    listening: HashSet<(String, String)>,
    lobby_changes: Batches,
    ticket_changes: Batches,
    /// Snapshots replaced since the last batch began.
    #[expect(
        clippy::vec_box,
        reason = "Box pins retired View snapshot addresses until the batch ends"
    )]
    retired: Vec<Box<View>>,
}

// SAFETY: Only plain data and handles; raw pointers are kept as usize.
unsafe impl Send for State {}

static STATE: LazyLock<Mutex<State>> =
    LazyLock::new(|| Mutex::new("playfab.mp.state", Default::default()));
static NEXT_HANDLE: AtomicUsize = AtomicUsize::new(0x504D_0000);
static LOADED: AtomicBool = AtomicBool::new(false);
static UNIFIED: AtomicBool = AtomicBool::new(false);
const MP_HANDLE: usize = 0x504D_5048;

fn handle() -> usize {
    NEXT_HANDLE.fetch_add(0x10, Ordering::Relaxed)
}

/// Whether the game has a PlayFab Multiplayer library loaded (and PeerParty took it over).
pub fn loaded() -> bool {
    LOADED.load(Ordering::Relaxed)
}

/// Attaches PlayFab Multiplayer stand-in exports on x64 targets.
pub fn attach(base: usize, module_name: &str, exports: &[Export]) -> HashSet<usize> {
    // The generic answers (one body for any number of arguments) are only right where
    // the caller cleans the stack (x64); in a 32-bit game's stdcall they would unbalance
    // it. Until those have exact signatures, a 32-bit game keeps its own SDK.
    if cfg!(target_arch = "x86") {
        log!(
            "pfmp-lan: off in 32-bit games (its stand-ins are x64-only for now): {module_name} runs as it is"
        );
        return HashSet::new();
    }
    let unified = exports
        .iter()
        .any(|e| e.name.ends_with("WithEntityHandle") || e.name.ends_with("WithEntityHandles"))
        || crate::playfab::imports_playfab_core(base);
    UNIFIED.store(unified, Ordering::Relaxed);
    crate::swap::register(base, module_name, resolve);
    net::subscribe(Front::PfLobby);
    LOADED.store(true, Ordering::Relaxed);
    let ours = exports.iter().filter(|e| e.name.starts_with("PF")).count();
    let abi = if unified {
        "Unified SDK v2"
    } else {
        "Standalone SDK v1"
    };
    log!(
        "pfmp-lan on for {module_name} ({abi}): {ours} PlayFab Lobby & Matchmaking functions are PeerParty's"
    );
    HashSet::new()
}

/// The connection string of a lobby we're in, for "invite everyone".
///
/// `net::take` asks while delivering an invite, and `pump` calls it holding STATE: then
/// the copy `pump` took just before answers (locking again would hang the game).
pub fn current_connect() -> Option<String> {
    match STATE.try_lock() {
        Some(s) => joined_connect(&s),
        None => crate::sys::lock(&JOINED).clone(),
    }
}

/// The connection string `current_connect` answers with while STATE is held.
static JOINED: Mutex<Option<String>> = Mutex::new("playfab.mp.joined", None);

fn joined_connect(s: &State) -> Option<String> {
    let c = s
        .lobbies
        .values()
        .find(|l| matches!(l.phase, Phase::Joined))
        .map(|l| format!("{CONNECT_PREFIX}{}", l.id));
    *crate::sys::lock(&JOINED) = c.clone();
    c
}

fn trace(name: &str, detail: impl FnOnce() -> String) {
    crate::log::throttled(name, 4, |n| log!("pfmp-lan call {name} n={n} {}", detail()));
}

#[cfg(test)]
mod key_cache_tests {
    use super::*;

    #[test]
    fn key_ref_returns_stable_pointer_on_cache_hit() {
        let a = key_ref("r164-test-entity-id", "title_player_account");
        let b = key_ref("r164-test-entity-id", "title_player_account");
        let c = key_ref("r164-test-entity-id", "master_player_account");
        assert!(std::ptr::eq(a, b));
        assert_eq!(a.id, b.id);
        assert_eq!(a.ty, b.ty);
        assert!(!std::ptr::eq(a, c));
        assert_ne!(a.ty, c.ty);
    }

    #[test]
    fn strings_add_cstring_preserves_pointer() {
        let mut s = Strings::default();
        let c = cstring("hello-r164");
        let raw = c.as_ptr() as usize;
        assert_eq!(s.add_cstring(c), raw);
        assert_eq!(s.owned.len(), 1);
    }
}
