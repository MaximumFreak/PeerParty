//! EOS Sessions on the LAN core's lobbies (namespace "eos.session"). This layer's rules:
//!
//! - a new session is Pending; StartSession makes it InProgress and EndSession Ended.
//! - the host is registered in its own session; only a registered player registers
//!   others, and open connections are capacity minus registered players.
//! - destroying a session we host ends it for everyone; one we joined, we just leave.
//!
//! Sessions are named locally ("GameSession"); the core lobby id is the session id.
//! The host address, join-in-progress, state and registered players ride along as
//! hidden attributes ("PeerParty:..."), never listed to the game. A session whose
//! host never set an address reads as the host's LAN IP on the other copies.

use peerparty_core::sync::traced::Mutex;
use std::collections::{HashMap, HashSet};
use std::ffi::{CString, c_char};
use std::sync::LazyLock;

use peerparty_core::{
    Attr, Event, Filter, JoinResult, Lan, Lobby, LobbyError, Op, Permission, Value,
};

use super::abi::{self, result::*};
use super::ids::{self, intern, text};
use super::shared_handles::{
    AttrCopy, InviteQueue, NotifyRegistry, SearchStore, eos_count_fn, eos_fn, eos_notify_pair,
    eos_release, hand_out_details as insert_details, handle_key,
};
use super::{
    Kind, call, for_each_listener, hand_out, lan, later, later_after, owned_str, release, trace,
};

pub(super) const NS: &str = "eos.session";
const HIDDEN: &str = "peerparty:";
const KEY_HOST: &str = "peerparty:host";
const KEY_JIP: &str = "peerparty:joininprogress";
const KEY_STATE: &str = "peerparty:state";
const KEY_REGISTERED: &str = "peerparty:registered";

const SESSION_ALREADY_EXISTS: i32 = 5003;
const SESSION_INVALID: i32 = 5005;
const SESSION_TOO_MANY_PLAYERS: i32 = 5001;
const SESSION_NOT_ALLOWED: i32 = 5018;

// EOS_EOnlineSessionState
const STATE_PENDING: i32 = 2;
const STATE_IN_PROGRESS: i32 = 4;
const STATE_ENDED: i32 = 6;

#[allow(non_snake_case)]
#[repr(C)]
struct CreateOptions {
    ApiVersion: i32,
    SessionName: *const c_char,
    BucketId: *const c_char,
    MaxPlayers: u32,
    LocalUserId: usize,
    bPresenceEnabled: i32,
    SessionId: *const c_char,
}

#[allow(non_snake_case)]
#[repr(C)]
struct JoinOptions {
    ApiVersion: i32,
    SessionName: *const c_char,
    SessionHandle: usize,
    LocalUserId: usize,
    bPresenceEnabled: i32,
}

#[allow(non_snake_case)]
#[repr(C)]
struct PlayersOptions {
    ApiVersion: i32,
    SessionName: *const c_char,
    Players: *const usize,
    Count: u32,
}

#[allow(non_snake_case)]
#[repr(C)]
struct SendInviteOptions {
    ApiVersion: i32,
    SessionName: *const c_char,
    LocalUserId: usize,
    TargetUserId: usize,
}

#[allow(non_snake_case)]
#[repr(C)]
struct RejectInviteOptions {
    ApiVersion: i32,
    LocalUserId: usize,
    InviteId: *const c_char,
}

#[allow(non_snake_case)]
#[repr(C)]
struct NameAndUser {
    ApiVersion: i32,
    SessionName: *const c_char,
    TargetUserId: usize,
}

#[allow(non_snake_case)]
#[repr(C)]
struct RemoveParameterOptions {
    ApiVersion: i32,
    Key: *const c_char,
    ComparisonOp: i32,
}

#[allow(non_snake_case)]
#[repr(C)]
struct UpdateInfo {
    ResultCode: i32,
    ClientData: usize,
    SessionName: *const c_char,
    SessionId: *const c_char,
}

#[allow(non_snake_case)]
#[repr(C)]
struct RegisterInfo {
    ResultCode: i32,
    ClientData: usize,
    Players: *const usize,
    Count: u32,
    Sanctioned: *const usize,
    SanctionedCount: u32,
}

#[allow(non_snake_case)]
#[repr(C)]
struct Settings {
    ApiVersion: i32,
    BucketId: *const c_char,
    NumPublicConnections: u32,
    bAllowJoinInProgress: i32,
    PermissionLevel: i32,
    bInvitesAllowed: i32,
    bSanctionsEnabled: i32,
    AllowedPlatformIds: *const u32,
    AllowedPlatformIdsCount: u32,
}

#[allow(non_snake_case)]
#[repr(C)]
struct DetailsInfo {
    ApiVersion: i32,
    SessionId: *const c_char,
    HostAddress: *const c_char,
    NumOpenPublicConnections: u32,
    Settings: *const Settings,
    OwnerUserId: usize,
    OwnerServerClientId: *const c_char,
}

#[allow(non_snake_case)]
#[repr(C)]
struct ActiveInfo {
    ApiVersion: i32,
    SessionName: *const c_char,
    LocalUserId: usize,
    State: i32,
    SessionDetails: *const DetailsInfo,
}

#[allow(non_snake_case)]
#[repr(C)]
struct InviteReceivedInfo {
    ClientData: usize,
    LocalUserId: usize,
    TargetUserId: usize,
    InviteId: *const c_char,
}

#[allow(non_snake_case)]
#[repr(C)]
struct InviteAcceptedInfo {
    ClientData: usize,
    SessionId: *const c_char,
    LocalUserId: usize,
    TargetUserId: usize,
    InviteId: *const c_char,
}

#[allow(non_snake_case)]
#[repr(C)]
struct JoinAcceptedInfo {
    ClientData: usize,
    LocalUserId: usize,
    UiEventId: u64,
}

struct Session {
    id: String,
    presence: bool,
}

struct ModObj {
    name: String,
    creating: bool,
    edited: Lobby,
    presence: bool,
}

struct PendingJoin {
    name: String,
    presence: bool,
    cb: usize,
    cd: usize,
}

#[derive(Default)]
struct Handles {
    /// Our sessions by local name.
    sessions: HashMap<String, Session>,
    /// Every core id known to be a session, ours or seen.
    ids: HashSet<String>,
    mods: HashMap<usize, Box<ModObj>>,
    search: SearchStore<bool>,
    details: HashMap<usize, Box<Lobby>>,
    // Box keeps the String's heap address stable for the FFI handle key.
    #[expect(
        clippy::box_collection,
        reason = "Box keeps the String heap address stable for the FFI handle key"
    )]
    actives: HashMap<usize, Box<String>>,
    /// core id -> waiters for a join in flight.
    joins: HashMap<String, Vec<PendingJoin>>,
    /// Join answers received from the LAN and waiting out JOIN_LATENCY before firing,
    /// keyed by a monotonic token so DestroySession or MemberStatus::Closed can still
    /// cancel them instead of letting a stale timer fire SUCCESS.
    next_delivery: u64,
    delivering: HashMap<u64, (String, Vec<PendingJoin>)>,
    invites: InviteQueue,
    /// Registered players of sessions we joined, as we registered them.
    registered: HashMap<String, Vec<peerparty_core::PeerId>>,
}

impl Handles {
    fn record_invite(&mut self, lobby: Lobby, from: peerparty_core::PeerId) -> (String, u64) {
        self.ids.insert(lobby.id.clone());
        self.invites
            .record("peerparty-session-invite-", lobby, from)
    }
}

static H: LazyLock<Mutex<Handles>> =
    LazyLock::new(|| Mutex::new("eos.sessions.h", Default::default()));

/// Whether a core lobby id is a session's.
pub(super) fn is_session(id: &str) -> bool {
    super::lock_sdk(&H, "eos.sessions.h").ids.contains(id)
}

/// The presence-enabled session we're in, for invites.
pub(super) fn current() -> Option<Lobby> {
    let id = {
        let h = super::lock_sdk(&H, "eos.sessions.h");
        let s = h
            .sessions
            .values()
            .find(|s| s.presence)
            .or_else(|| h.sessions.values().next())?;
        s.id.clone()
    };
    lan()?.lobby(&id)
}

pub fn resolve(name: &str) -> Option<usize> {
    Some(match name {
        "EOS_Sessions_CreateSessionModification" => create_modification as *const () as usize,
        "EOS_Sessions_UpdateSessionModification" => update_modification as *const () as usize,
        "EOS_Sessions_UpdateSession" => update_session as *const () as usize,
        "EOS_Sessions_DestroySession" => destroy_session as *const () as usize,
        "EOS_Sessions_JoinSession" => join_session as *const () as usize,
        "EOS_Sessions_StartSession" => start_session as *const () as usize,
        "EOS_Sessions_EndSession" => end_session as *const () as usize,
        "EOS_Sessions_RegisterPlayers" => register_players as *const () as usize,
        "EOS_Sessions_UnregisterPlayers" => unregister_players as *const () as usize,
        "EOS_Sessions_SendInvite" => send_invite as *const () as usize,
        "EOS_Sessions_RejectInvite" => reject_invite as *const () as usize,
        "EOS_Sessions_QueryInvites" => query_invites as *const () as usize,
        "EOS_Sessions_GetInviteCount" => invite_count as *const () as usize,
        "EOS_Sessions_GetInviteIdByIndex" => invite_id_by_index as *const () as usize,
        "EOS_Sessions_CreateSessionSearch" => create_search as *const () as usize,
        "EOS_Sessions_CopyActiveSessionHandle" => copy_active as *const () as usize,
        "EOS_Sessions_CopySessionHandleByInviteId" => copy_by_invite as *const () as usize,
        "EOS_Sessions_CopySessionHandleByUiEventId" => copy_by_ui_event as *const () as usize,
        "EOS_Sessions_CopySessionHandleForPresence" => copy_for_presence as *const () as usize,
        "EOS_Sessions_IsUserInSession" => is_user_in_session as *const () as usize,
        "EOS_Sessions_DumpSessionState" => dump_state as *const () as usize,
        "EOS_Sessions_AddNotifySessionInviteReceived" => {
            notify_invite_received as *const () as usize
        }
        "EOS_Sessions_AddNotifySessionInviteAccepted" => {
            notify_invite_accepted as *const () as usize
        }
        "EOS_Sessions_AddNotifyJoinSessionAccepted" => notify_join_accepted as *const () as usize,
        n if n.starts_with("EOS_Sessions_AddNotify") => notify_never as *const () as usize,
        n if n.starts_with("EOS_Sessions_RemoveNotify") => remove_notify as *const () as usize,

        "EOS_SessionModification_SetBucketId" => mod_set_bucket as *const () as usize,
        "EOS_SessionModification_SetHostAddress" => mod_set_host as *const () as usize,
        "EOS_SessionModification_SetPermissionLevel" => mod_set_permission as *const () as usize,
        "EOS_SessionModification_SetJoinInProgressAllowed" => mod_set_jip as *const () as usize,
        "EOS_SessionModification_SetMaxPlayers" => mod_set_max as *const () as usize,
        "EOS_SessionModification_SetInvitesAllowed" => mod_set_invites as *const () as usize,
        "EOS_SessionModification_SetAllowedPlatformIds" => mod_ignore as *const () as usize,
        "EOS_SessionModification_AddAttribute" => mod_add_attribute as *const () as usize,
        "EOS_SessionModification_RemoveAttribute" => mod_remove_attribute as *const () as usize,
        "EOS_SessionModification_Release" => mod_release as *const () as usize,

        "EOS_SessionSearch_SetParameter" => search_set_parameter as *const () as usize,
        "EOS_SessionSearch_RemoveParameter" => search_remove_parameter as *const () as usize,
        "EOS_SessionSearch_SetSessionId" => search_set_id as *const () as usize,
        "EOS_SessionSearch_SetTargetUserId" => search_set_target as *const () as usize,
        "EOS_SessionSearch_SetMaxResults" => search_set_max as *const () as usize,
        "EOS_SessionSearch_Find" => search_find as *const () as usize,
        "EOS_SessionSearch_GetSearchResultCount" => search_count as *const () as usize,
        "EOS_SessionSearch_CopySearchResultByIndex" => search_copy as *const () as usize,
        "EOS_SessionSearch_Release" => search_release as *const () as usize,

        "EOS_SessionDetails_CopyInfo" => details_copy_info as *const () as usize,
        "EOS_SessionDetails_GetSessionAttributeCount" => details_attr_count as *const () as usize,
        "EOS_SessionDetails_CopySessionAttributeByIndex" => {
            details_attr_by_index as *const () as usize
        }
        "EOS_SessionDetails_CopySessionAttributeByKey" => details_attr_by_key as *const () as usize,
        "EOS_SessionDetails_Release" => details_release as *const () as usize,
        "EOS_SessionDetails_Info_Release"
        | "EOS_SessionDetails_Attribute_Release"
        | "EOS_ActiveSession_Info_Release" => free as *const () as usize,

        "EOS_ActiveSession_CopyInfo" => active_copy_info as *const () as usize,
        "EOS_ActiveSession_GetRegisteredPlayerCount" => active_player_count as *const () as usize,
        "EOS_ActiveSession_GetRegisteredPlayerByIndex" => {
            active_player_by_index as *const () as usize
        }
        "EOS_ActiveSession_Release" => active_release as *const () as usize,
        _ => return None,
    })
}

// ---- helpers ----

fn name_of(p: *const c_char) -> Option<String> {
    unsafe { text(p) }.filter(|s| !s.is_empty())
}

unsafe fn ptr_text(o: *const abi::PtrOptions) -> Option<String> {
    if o.is_null() {
        return None;
    }
    name_of(unsafe { (*o).Value } as *const c_char)
}

fn session_id(name: &str) -> Option<String> {
    super::lock_sdk(&H, "eos.sessions.h")
        .sessions
        .get(name)
        .map(|s| s.id.clone())
}

/// PeerParty's own attributes, in any case (EOS attribute keys ignore case, so a game's
/// "PEERPARTY:..." would otherwise pass as one of ours, or ours as the game's).
fn is_hidden(key: &str) -> bool {
    key.len() >= HIDDEN.len()
        && key.as_bytes()[..HIDDEN.len()].eq_ignore_ascii_case(HIDDEN.as_bytes())
}

fn hidden(l: &Lobby, key: &str) -> Option<String> {
    l.attrs
        .iter()
        .find(|a| a.key == key)
        .map(|a| a.value.text())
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

fn registered(l: &Lobby) -> Vec<peerparty_core::PeerId> {
    hidden(l, KEY_REGISTERED)
        .unwrap_or_default()
        .split(',')
        .filter_map(peerparty_core::PeerId::from_hex)
        .collect()
}

fn set_registered(l: &mut Lobby, players: &[peerparty_core::PeerId]) {
    let v = players
        .iter()
        .map(|p| p.hex())
        .collect::<Vec<_>>()
        .join(",");
    set_hidden(l, KEY_REGISTERED, v);
}

fn state(l: &Lobby) -> i32 {
    hidden(l, KEY_STATE)
        .and_then(|v| v.parse().ok())
        .unwrap_or(STATE_PENDING)
}

fn lobby_error(e: LobbyError) -> i32 {
    match e {
        LobbyError::NotFound | LobbyError::NotMember | LobbyError::OwnerUnknown => NOT_FOUND,
        LobbyError::AlreadyIn => SESSION_ALREADY_EXISTS,
        LobbyError::NotOwner => SESSION_NOT_ALLOWED,
    }
}

fn done(cb: usize, cd: usize, result: i32) {
    later(move || {
        let info = abi::Completion {
            ResultCode: result,
            ClientData: cd,
        };
        unsafe { call(cb, &info) };
    });
}

/// Refreshes session state and registered players from the live lobby so an update built
/// from an earlier `UpdateSessionModification` snapshot does not clobber concurrent
/// `StartSession`, `EndSession`, or `RegisterPlayers`/`UnregisterPlayers` changes.
fn preserve_live_session_attrs(edited: &mut Lobby, live: &Lobby) {
    for key in [KEY_STATE, KEY_REGISTERED] {
        if let Some(v) = hidden(live, key) {
            set_hidden(edited, key, v);
        } else {
            peerparty_core::remove_attr(&mut edited.attrs, key);
        }
    }
}

/// Applies an edit to a session we host.
fn edit_hosted(name: &str, f: impl FnOnce(&mut Lobby)) -> Result<(), i32> {
    let id = session_id(name).ok_or(NOT_FOUND)?;
    let lan = lan().ok_or(NO_CONNECTION)?;
    let mut l = lan.lobby(&id).ok_or(NOT_FOUND)?;
    if !lan.is_owner(&id) {
        return Err(SESSION_NOT_ALLOWED);
    }
    f(&mut l);
    lan.update(&id, Some(&l), &[], &[]).map_err(lobby_error)
}

fn with_mod(h: usize, f: impl FnOnce(&mut ModObj) -> i32) -> i32 {
    match super::lock_sdk(&H, "eos.sessions.h").mods.get_mut(&h) {
        Some(m) => f(m),
        None => INVALID_PARAMETERS,
    }
}

// ---- lifecycle & modification ----

eos_fn! {
    create_modification(_h: usize, o: *const CreateOptions, out: *mut usize) -> i32 => {
        if o.is_null() || out.is_null() { return INVALID_PARAMETERS; }
        unsafe { *out = 0 };
        let (api_version, name_ptr, bucket_ptr, max_players) = unsafe {
            (
                std::ptr::addr_of!((*o).ApiVersion).read(),
                std::ptr::addr_of!((*o).SessionName).read(),
                std::ptr::addr_of!((*o).BucketId).read(),
                std::ptr::addr_of!((*o).MaxPlayers).read(),
            )
        };
        let Some(name) = name_of(name_ptr) else { return INVALID_PARAMETERS; };
        let mut l = Lobby::new(NS);
        l.bucket = unsafe { text(bucket_ptr) }.unwrap_or_default();
        l.max_members = max_players.max(1);
        l.join_by_id = true;
        l.host_migration = false;
        let presence = api_version >= 2
            && unsafe { std::ptr::addr_of!((*o).bPresenceEnabled).read() } != 0;
        if api_version >= 3 {
            let sid_ptr = unsafe { std::ptr::addr_of!((*o).SessionId).read() };
            l.id = unsafe { text(sid_ptr) }.unwrap_or_default();
        }
        let m = Box::new(ModObj {
            name,
            creating: true,
            edited: l,
            presence,
        });
        let k = handle_key(&*m);
        super::lock_sdk(&H, "eos.sessions.h").mods.insert(k, m);
        unsafe { *out = k };
        SUCCESS
    };
    update_modification(_h: usize, o: *const abi::PtrOptions, out: *mut usize) -> i32 => {
        if out.is_null() { return INVALID_PARAMETERS; }
        unsafe { *out = 0 };
        let Some(name) = (unsafe { ptr_text(o) }) else { return INVALID_PARAMETERS; };
        let Some(l) = session_id(&name).and_then(|id| lan()?.lobby(&id)) else { return NOT_FOUND; };
        let m = Box::new(ModObj { name, creating: false, edited: l, presence: false });
        let k = handle_key(&*m);
        super::lock_sdk(&H, "eos.sessions.h").mods.insert(k, m);
        unsafe { *out = k };
        SUCCESS
    };
    mod_set_bucket(h: usize, o: *const abi::PtrOptions) -> i32 => {
        let Some(b) = (unsafe { ptr_text(o) }) else { return INVALID_PARAMETERS; };
        with_mod(h, |m| { m.edited.bucket = b; SUCCESS })
    };
    mod_set_host(h: usize, o: *const abi::PtrOptions) -> i32 => {
        let Some(a) = (unsafe { ptr_text(o) }) else { return INVALID_PARAMETERS; };
        with_mod(h, |m| { set_hidden(&mut m.edited, KEY_HOST, a); SUCCESS })
    };
    mod_set_permission(h: usize, o: *const abi::I32Options) -> i32 => {
        if o.is_null() { return INVALID_PARAMETERS; }
        let Some(p) = u8::try_from(unsafe { (*o).Value }).ok().and_then(Permission::from_u8) else {
            return INVALID_PARAMETERS;
        };
        with_mod(h, |m| { m.edited.permission = p; SUCCESS })
    };
    mod_set_jip(h: usize, o: *const abi::I32Options) -> i32 => {
        if o.is_null() { return INVALID_PARAMETERS; }
        let allow = unsafe { (*o).Value } != 0;
        with_mod(h, |m| { set_hidden(&mut m.edited, KEY_JIP, (allow as u8).to_string()); SUCCESS })
    };
    mod_set_max(h: usize, o: *const abi::U32Options) -> i32 => {
        if o.is_null() { return INVALID_PARAMETERS; }
        let n = unsafe { (*o).Value };
        with_mod(h, |m| { m.edited.max_members = n.max(1); SUCCESS })
    };
    mod_set_invites(h: usize, o: *const abi::I32Options) -> i32 => {
        if o.is_null() { return INVALID_PARAMETERS; }
        let allow = unsafe { (*o).Value } != 0;
        with_mod(h, |m| { m.edited.allow_invites = allow; SUCCESS })
    };
    mod_ignore(h: usize, _o: usize) -> i32 => with_mod(h, |_| SUCCESS);
    mod_add_attribute(h: usize, o: *const abi::AddAttributeOptions) -> i32 => {
        // Sessions advertise with 1 and keep private with 0: the lobby's visibility the other way round.
        let Some(a) = (!o.is_null())
            .then(|| unsafe {
                let advertise = (*o).Visibility == 1;
                AttrCopy::read((*o).Attribute, if advertise { abi::VISIBILITY_PUBLIC } else { 1 })
            })
            .flatten()
            .filter(|a| !is_hidden(&a.key))
        else {
            return INVALID_PARAMETERS;
        };
        with_mod(h, |m| { peerparty_core::set_attr(&mut m.edited.attrs, a); SUCCESS })
    };
    mod_remove_attribute(h: usize, o: *const abi::KeyOptions) -> i32 => {
        let Some(k) = (!o.is_null()).then(|| unsafe { text((*o).Key) }).flatten().filter(|k| !is_hidden(k)) else {
            return INVALID_PARAMETERS;
        };
        with_mod(h, |m| { peerparty_core::remove_attr(&mut m.edited.attrs, &k); SUCCESS })
    };
    update_session(_h: usize, o: *const abi::PtrOptions, cd: usize, cb: usize) => {
        let m = (!o.is_null())
            .then(|| {
                let h = super::lock_sdk(&H, "eos.sessions.h");
                h.mods.get(&unsafe { (*o).Value }).map(|m| (m.name.clone(), m.creating, m.edited.clone(), m.presence))
            })
            .flatten();
        let finish = move |result: i32, name: String, id: String| {
            later(move || {
                let info = UpdateInfo {
                    ResultCode: result,
                    ClientData: cd,
                    SessionName: intern(&name),
                    SessionId: intern(&id),
                };
                unsafe { call(cb, &info) };
            });
        };
        let (Some((name, creating, mut edited, presence)), Some(lan)) = (m, lan()) else {
            return finish(INVALID_PARAMETERS, String::new(), String::new());
        };
        if creating {
            if session_id(&name).is_some() {
                return finish(SESSION_ALREADY_EXISTS, name, String::new());
            }
            // The host is registered in its own session.
            set_registered(&mut edited, &[lan.me()]);
            set_hidden(&mut edited, KEY_STATE, STATE_PENDING.to_string());
            match lan.create_lobby(edited) {
                Ok(l) => {
                    trace("EOS_Sessions_UpdateSession", || {
                        format!("created {name} id={} bucket={} max={}", l.id, l.bucket, l.max_members)
                    });
                    let mut h = super::lock_sdk(&H, "eos.sessions.h");
                    h.ids.insert(l.id.clone());
                    h.sessions.insert(name.clone(), Session { id: l.id.clone(), presence });
                    drop(h);
                    finish(SUCCESS, name, l.id)
                }
                Err(e) => finish(lobby_error(e), name, String::new()),
            }
        } else {
            let id = edited.id.clone();
            if let Some(live) = lan.lobby(&id) {
                preserve_live_session_attrs(&mut edited, &live);
            }
            let r = lan.update(&id, Some(&edited), &[], &[]);
            trace("EOS_Sessions_UpdateSession", || format!("updated {name} -> {r:?}"));
            finish(r.map_or_else(lobby_error, |_| SUCCESS), name, id)
        }
    };
    destroy_session(_h: usize, o: *const abi::PtrOptions, cd: usize, cb: usize) => {
        let Some(name) = (unsafe { ptr_text(o) }) else { return done(cb, cd, INVALID_PARAMETERS); };
        let (s, cancelled_cbs, cancelled_ids) = {
            let mut h = super::lock_sdk(&H, "eos.sessions.h");
            let s = h.sessions.remove(&name);
            if let Some(s) = &s {
                h.registered.remove(&s.id);
            }
            let mut cancelled_cbs = Vec::new();
            let mut cancelled_ids = Vec::new();
            h.joins.retain(|id, waiters| {
                let before = waiters.len();
                let mut kept = Vec::with_capacity(before);
                for entry in std::mem::take(waiters) {
                    if entry.name == name {
                        cancelled_cbs.push((entry.cb, entry.cd));
                    } else {
                        kept.push(entry);
                    }
                }
                *waiters = kept;
                if waiters.is_empty() {
                    if before > 0 {
                        cancelled_ids.push(id.clone());
                    }
                    false
                } else {
                    true
                }
            });
            h.delivering.retain(|_, (id, waiters)| {
                let before = waiters.len();
                let mut kept = Vec::with_capacity(before);
                for entry in std::mem::take(waiters) {
                    if entry.name == name {
                        cancelled_cbs.push((entry.cb, entry.cd));
                    } else {
                        kept.push(entry);
                    }
                }
                *waiters = kept;
                if waiters.is_empty() {
                    if before > 0 {
                        cancelled_ids.push(id.clone());
                    }
                    false
                } else {
                    true
                }
            });
            (s, cancelled_cbs, cancelled_ids)
        };
        let had_pending = !cancelled_cbs.is_empty();
        for (wcb, wcd) in cancelled_cbs {
            done(wcb, wcd, NOT_FOUND);
        }
        if let Some(l) = lan() {
            for id in &cancelled_ids {
                let _ = l.leave(id);
            }
        }
        let Some(s) = s else {
            return done(cb, cd, if had_pending { SUCCESS } else { NOT_FOUND });
        };
        let r = lan().map_or(Err(LobbyError::NotFound), |l| l.leave(&s.id));
        trace("EOS_Sessions_DestroySession", || format!("{name} {} -> {r:?}", s.id));
        done(cb, cd, match r {
            Ok(()) | Err(LobbyError::NotFound) => SUCCESS,
            Err(e) => lobby_error(e),
        });
    };
    join_session(_h: usize, o: *const JoinOptions, cd: usize, cb: usize) => {
        if o.is_null() { return done(cb, cd, INVALID_PARAMETERS); }
        let (api_version, name_ptr, session_handle) = unsafe {
            (
                std::ptr::addr_of!((*o).ApiVersion).read(),
                std::ptr::addr_of!((*o).SessionName).read(),
                std::ptr::addr_of!((*o).SessionHandle).read(),
            )
        };
        let name = name_of(name_ptr).unwrap_or_default();
        let target = super::lock_sdk(&H, "eos.sessions.h").details.get(&session_handle).map(|l| (**l).clone());
        let (Some(lan), Some(target), false) = (lan(), target, name.is_empty()) else {
            return done(cb, cd, INVALID_PARAMETERS);
        };
        if session_id(&name).is_some() { return done(cb, cd, SESSION_ALREADY_EXISTS); }
        let presence = api_version >= 2
            && unsafe { std::ptr::addr_of!((*o).bPresenceEnabled).read() } != 0;
        trace("EOS_Sessions_JoinSession", || format!("{name} -> {} owner={}", target.id, target.owner));
        let err = {
            let mut h = super::lock_sdk(&H, "eos.sessions.h");
            h.ids.insert(target.id.clone());
            if let Some(waiting) = h.joins.get_mut(&target.id) {
                waiting.push(PendingJoin {
                    name,
                    presence,
                    cb,
                    cd,
                });
                return;
            }
            match lan.join(&target) {
                Ok(()) => {
                    h.joins.entry(target.id).or_default().push(PendingJoin {
                        name,
                        presence,
                        cb,
                        cd,
                    });
                    return;
                }
                Err(e) => e,
            }
        };
        done(cb, cd, lobby_error(err));
    };
    start_session(_h: usize, o: *const abi::PtrOptions, cd: usize, cb: usize) => {
        set_state(o, cd, cb, STATE_IN_PROGRESS, &[STATE_PENDING, STATE_ENDED]);
    };
    end_session(_h: usize, o: *const abi::PtrOptions, cd: usize, cb: usize) => {
        set_state(o, cd, cb, STATE_ENDED, &[STATE_IN_PROGRESS]);
    };
    register_players(_h: usize, o: *const PlayersOptions, cd: usize, cb: usize) => {
        change_registration(o, cd, cb, true);
    };
    unregister_players(_h: usize, o: *const PlayersOptions, cd: usize, cb: usize) => {
        // The unregister callback is the register one without the sanctioned list.
        change_registration(o, cd, cb, false);
    };
}

fn set_state(o: *const abi::PtrOptions, cd: usize, cb: usize, new: i32, allowed: &[i32]) {
    let Some(name) = (unsafe { ptr_text(o) }) else {
        return done(cb, cd, INVALID_PARAMETERS);
    };
    let Some(id) = session_id(&name) else {
        return done(cb, cd, NOT_FOUND);
    };
    let Some(lan) = lan() else {
        return done(cb, cd, NO_CONNECTION);
    };
    // Members follow the host's state; only the host moves it.
    if !lan.is_owner(&id) {
        return done(cb, cd, SUCCESS);
    }
    let now = lan.lobby(&id).map_or(STATE_PENDING, |l| state(&l));
    if !allowed.contains(&now) {
        return done(cb, cd, INVALID_PARAMETERS);
    }
    let r = edit_hosted(&name, |l| set_hidden(l, KEY_STATE, new.to_string()));
    done(cb, cd, r.err().unwrap_or(SUCCESS));
}

fn players(o: &PlayersOptions) -> Result<Vec<peerparty_core::PeerId>, i32> {
    let raw = unsafe { crate::sys::ffi::read_unaligned_vec(o.Players, o.Count as usize, 1024) }
        .ok_or(INVALID_PARAMETERS)?;
    Ok(raw.into_iter().filter_map(ids::peer_of_puid).collect())
}

/// Players a register call changed, echoed back in its callback.
fn players_done(cb: usize, cd: usize, result: i32, changed: Vec<peerparty_core::PeerId>) {
    later(move || {
        let ids: Vec<usize> = changed.iter().map(|p| ids::puid(*p)).collect();
        let info = RegisterInfo {
            ResultCode: result,
            ClientData: cd,
            Players: if ids.is_empty() {
                std::ptr::null()
            } else {
                ids.as_ptr()
            },
            Count: ids.len() as u32,
            Sanctioned: std::ptr::null(),
            SanctionedCount: 0,
        };
        unsafe { call(cb, &info) };
    });
}

fn change_registration(o: *const PlayersOptions, cd: usize, cb: usize, add: bool) {
    if o.is_null() {
        return players_done(cb, cd, INVALID_PARAMETERS, Vec::new());
    }
    let o = unsafe { &*o };
    let (Some(name), Some(lan)) = (name_of(o.SessionName), lan()) else {
        return players_done(cb, cd, INVALID_PARAMETERS, Vec::new());
    };
    let Some(id) = session_id(&name) else {
        return players_done(cb, cd, NOT_FOUND, Vec::new());
    };
    let Some(l) = lan.lobby(&id) else {
        return players_done(cb, cd, NOT_FOUND, Vec::new());
    };
    let hosting = lan.is_owner(&id);
    let mut list = if hosting {
        registered(&l)
    } else {
        super::lock_sdk(&H, "eos.sessions.h")
            .registered
            .get(&id)
            .cloned()
            .unwrap_or_else(|| registered(&l))
    };
    // Epic answers Success and echoes every player asked about, also those already
    // (un)registered: the host is registered here at creation, and Unreal's EOS
    // subsystem drops the session when registering itself answers anything else.
    let asked = match players(o) {
        Ok(list) => list,
        Err(code) => return players_done(cb, cd, code, Vec::new()),
    };
    let mut changed = Vec::new();
    for p in asked {
        let there = list.contains(&p);
        if add && !there {
            if list.len() as u32 >= l.max_members {
                return players_done(cb, cd, SESSION_TOO_MANY_PLAYERS, Vec::new());
            }
            list.push(p);
        } else if !add && there {
            list.retain(|x| *x != p);
        }
        changed.push(p);
    }
    let count = list.len();
    if hosting {
        let _ = edit_hosted(&name, |l| set_registered(l, &list));
    } else {
        super::lock_sdk(&H, "eos.sessions.h")
            .registered
            .insert(id, list);
    }
    crate::log!(
        "eos-lan call EOS_Sessions_{}RegisterPlayers {name}: {} asked, {} registered",
        if add { "" } else { "Un" },
        changed.len(),
        count
    );
    players_done(cb, cd, SUCCESS, changed);
}

// ---- invites & queries ----

/// A LAN invite to a session: the game hears it was received, then it is accepted once
/// the player accepts it (as lobby invites are).
fn receive_invite(from: peerparty_core::PeerId, connect: &str, lobby: Lobby) {
    let (invite_id, ui_event) =
        super::lock_sdk(&H, "eos.sessions.h").record_invite(lobby.clone(), from);
    let Some(me) = lan().map(|l| l.me()) else {
        return;
    };
    let (local, sender) = (ids::puid(me), ids::puid(from));
    trace("SessionInvite", || {
        format!("{invite_id} session={} from={from}", lobby.id)
    });
    let decision = crate::invite::decision(from, connect, Some(&lobby));
    if decision.received() {
        for_each_listener(Kind::SessionInviteReceived, None, |f, cd| {
            let info = InviteReceivedInfo {
                ClientData: cd,
                LocalUserId: local,
                TargetUserId: sender,
                InviteId: intern(&invite_id),
            };
            unsafe { call(f, &info) };
        });
    }
    if !decision.accept() {
        return;
    }
    if for_each_listener(Kind::SessionInviteAccepted, None, |f, cd| {
        let info = InviteAcceptedInfo {
            ClientData: cd,
            SessionId: intern(&lobby.id),
            LocalUserId: local,
            TargetUserId: sender,
            InviteId: intern(&invite_id),
        };
        unsafe { call(f, &info) };
    }) {
        return;
    }
    for_each_listener(Kind::JoinSessionAccepted, None, |f, cd| {
        let info = JoinAcceptedInfo {
            ClientData: cd,
            LocalUserId: local,
            UiEventId: ui_event,
        };
        unsafe { call(f, &info) };
    });
}

fn hand_out_details(l: Lobby, out: *mut usize) -> i32 {
    unsafe { insert_details(&mut super::lock_sdk(&H, "eos.sessions.h").details, l, out) }
}

eos_fn! {
    send_invite(_h: usize, o: *const SendInviteOptions, cd: usize, cb: usize) => {
        let (name, target) = if o.is_null() {
            (None, None)
        } else {
            unsafe { (name_of((*o).SessionName), ids::peer_of_puid((*o).TargetUserId)) }
        };
        let lobby = name.and_then(|n| session_id(&n)).and_then(|id| lan()?.lobby(&id));
        let r = match (lan(), lobby, target) {
            (Some(l), Some(lobby), Some(t)) if l.invite(Some(t), "", Some(&lobby)) > 0 => SUCCESS,
            (_, None, _) => NOT_FOUND,
            _ => INVALID_PARAMETERS,
        };
        done(cb, cd, r);
    };
    reject_invite(_h: usize, o: *const RejectInviteOptions, cd: usize, cb: usize) => {
        let id = (!o.is_null()).then(|| unsafe { text((*o).InviteId) }).flatten().unwrap_or_default();
        let r = super::lock_sdk(&H, "eos.sessions.h").invites.reject(&id);
        done(cb, cd, r);
    };
    query_invites(_h: usize, o: *const abi::PtrOptions, cd: usize, cb: usize) => {
        let local = if o.is_null() { 0 } else { unsafe { (*o).Value } };
        NotifyRegistry::complete_local_user(cb, cd, local);
    };
    invite_id_by_index(_h: usize, o: *const abi::IndexOptions, buf: *mut c_char, len: *mut i32) -> i32 => {
        unsafe { super::lock_sdk(&H, "eos.sessions.h").invites.copy_id_by_index(o, buf, len) }
    };
    copy_by_invite(_h: usize, o: *const abi::PtrOptions, out: *mut usize) -> i32 => {
        if out.is_null() || o.is_null() { return INVALID_PARAMETERS; }
        unsafe { *out = 0 };
        let id = unsafe { ptr_text(o) }.unwrap_or_default();
        let mut h = super::lock_sdk(&H, "eos.sessions.h");
        match h.invites.by_invite_id(&id) {
            Some(l) => unsafe { insert_details(&mut h.details, l, out) },
            None => NOT_FOUND,
        }
    };
    copy_by_ui_event(_h: usize, o: *const abi::UiEventIdOptions, out: *mut usize) -> i32 => {
        if out.is_null() || o.is_null() { return INVALID_PARAMETERS; }
        unsafe { *out = 0 };
        let ev = unsafe { (*o).UiEventId };
        let mut h = super::lock_sdk(&H, "eos.sessions.h");
        match h.invites.by_ui_event(ev) {
            Some(l) => unsafe { insert_details(&mut h.details, l, out) },
            None => NOT_FOUND,
        }
    };
    copy_for_presence(_h: usize, _o: usize, out: *mut usize) -> i32 => {
        if out.is_null() { return INVALID_PARAMETERS; }
        unsafe { *out = 0 };
        let id = super::lock_sdk(&H, "eos.sessions.h").sessions.values().find(|s| s.presence).map(|s| s.id.clone());
        match id.and_then(|id| lan()?.lobby(&id)) {
            Some(l) => hand_out_details(l, out),
            None => NOT_FOUND,
        }
    };
    is_user_in_session(_h: usize, o: *const NameAndUser) -> i32 => {
        if o.is_null() { return INVALID_PARAMETERS; }
        let Some(name) = (unsafe { name_of((*o).SessionName) }) else {
            return INVALID_PARAMETERS;
        };
        let user = ids::peer_of_puid(unsafe { (*o).TargetUserId });
        let l = session_id(&name).and_then(|id| lan()?.lobby(&id));
        match (l, user) {
            (Some(l), Some(u)) if l.member(u).is_some() || players_of(&l).contains(&u) => SUCCESS,
            (None, _) => SESSION_INVALID,
            _ => NOT_FOUND,
        }
    };
    dump_state(_h: usize, o: *const abi::PtrOptions) -> i32 => {
        let name = unsafe { ptr_text(o) }.unwrap_or_default();
        match session_id(&name).and_then(|id| lan()?.lobby(&id)) {
            Some(l) => { crate::log!("eos-lan session {name}: {l:?}"); SUCCESS }
            None => NOT_FOUND,
        }
    };
}

// ---- search ----

fn filter_matches(f: &Filter, key: &str, op: Op) -> bool {
    match f {
        Filter::Attr {
            key: k, op: fop, ..
        } => k.eq_ignore_ascii_case(key) && *fop == op,
        Filter::Bucket { op: fop, .. } => key.eq_ignore_ascii_case("bucket") && *fop == op,
        Filter::MinMembers(_) => key.eq_ignore_ascii_case("nonemptyonly"),
        Filter::MinSlots(_) => key.eq_ignore_ascii_case("minslotsavailable"),
    }
}

eos_fn! {
    create_search(_h: usize, o: *const abi::U32Options, out: *mut usize) -> i32 => {
        unsafe { super::lock_sdk(&H, "eos.sessions.h").search.create(NS, o, out) }
    };
    search_set_parameter(h: usize, o: *const abi::SetParameterOptions) -> i32 => {
        let Some(a) = (!o.is_null()).then(|| unsafe { AttrCopy::read((*o).Parameter, abi::VISIBILITY_PUBLIC) }).flatten() else {
            return INVALID_PARAMETERS;
        };
        let op = AttrCopy::op(unsafe { (*o).ComparisonOp });
        let as_int = |v: &Value| match v {
            Value::Int(i) => *i,
            Value::Double(d) => *d as i64,
            Value::Bool(b) => *b as i64,
            _ => 0,
        };
        let filter = match a.key.to_ascii_lowercase().as_str() {
            "bucket" => Filter::Bucket { op, value: a.value.text() },
            "minslotsavailable" => Filter::MinSlots(as_int(&a.value)),
            "nonemptyonly" => Filter::MinMembers(1),
            // Every session has its host in it.
            "emptyonly" => return super::lock_sdk(&H, "eos.sessions.h").search.with_mut(h, |_| SUCCESS),
            _ => Filter::Attr { key: a.key.clone(), op, value: a.value },
        };
        let key = a.key;
        super::lock_sdk(&H, "eos.sessions.h").search.with_mut(h, |s| {
            s.query.filters.retain(|f| !filter_matches(f, &key, op));
            s.query.filters.push(filter);
            SUCCESS
        })
    };
    search_remove_parameter(h: usize, o: *const RemoveParameterOptions) -> i32 => {
        let Some(k) = (!o.is_null()).then(|| unsafe { text((*o).Key) }).flatten() else {
            return INVALID_PARAMETERS;
        };
        let op = AttrCopy::op(unsafe { (*o).ComparisonOp });
        super::lock_sdk(&H, "eos.sessions.h").search.with_mut(h, |s| {
            let before = s.query.filters.len();
            s.query.filters.retain(|f| !filter_matches(f, &k, op));
            if s.query.filters.len() == before { NOT_FOUND } else { SUCCESS }
        })
    };
    search_set_id(h: usize, o: *const abi::PtrOptions) -> i32 => {
        super::lock_sdk(&H, "eos.sessions.h").search.set_id(h, unsafe { ptr_text(o) })
    };
    search_set_target(h: usize, o: *const abi::PtrOptions) -> i32 => {
        unsafe { super::lock_sdk(&H, "eos.sessions.h").search.set_target(h, o) }
    };
    search_set_max(h: usize, o: *const abi::U32Options) -> i32 => {
        if o.is_null() { return INVALID_PARAMETERS; }
        let n = unsafe { (*o).Value };
        super::lock_sdk(&H, "eos.sessions.h").search.with_mut(h, |s| { s.query.max_results = n.clamp(1, 200); SUCCESS })
    };
    search_find(h: usize, _o: usize, cd: usize, cb: usize) => {
        let Some(lan) = lan() else { return done(cb, cd, NO_CONNECTION); };
        let err = {
            let mut hs = super::lock_sdk(&H, "eos.sessions.h");
            match hs.search.searches.get_mut(&h) {
                Some(s) if s.searching => Some(ALREADY_PENDING),
                Some(s) => {
                    s.searching = true;
                    s.results.clear();
                    let query = s.query.clone();
                    // A search for one session or player that finds nothing is NotFound.
                    let specific = query.lobby_id.is_some() || query.member.is_some();
                    let search = lan.search(query);
                    hs.search.finds.insert(search, (h, cb, cd, specific));
                    None
                }
                None => Some(INVALID_PARAMETERS),
            }
        };
        if let Some(r) = err {
            done(cb, cd, r);
        }
    };
    search_copy(h: usize, o: *const abi::U32Options, out: *mut usize) -> i32 => {
        if out.is_null() || o.is_null() { return INVALID_PARAMETERS; }
        unsafe { *out = 0 };
        let mut hs = super::lock_sdk(&H, "eos.sessions.h");
        match unsafe { hs.search.get_result(h, o, NOT_FOUND) } {
            Ok(l) => unsafe { insert_details(&mut hs.details, l, out) },
            Err(code) => code,
        }
    };
}

// ---- details & active sessions ----

fn with_details<R>(h: usize, missing: R, f: impl FnOnce(&Lobby) -> R) -> R {
    match super::lock_sdk(&H, "eos.sessions.h").details.get(&h) {
        Some(l) => f(l),
        None => missing,
    }
}

fn resolve_host_address(
    configured: Option<String>,
    remote: bool,
    is_me: Option<bool>,
    own_vip: Option<std::net::Ipv4Addr>,
    peer_vip: Option<std::net::Ipv4Addr>,
    game_addr: Option<std::net::IpAddr>,
) -> String {
    if let Some(a) =
        configured.filter(|a| !(remote && peerparty_core::inet::redact::has_address(a)))
    {
        return a;
    }
    match is_me {
        None => "127.0.0.1".into(),
        Some(true) => own_vip.map_or_else(|| "127.0.0.1".into(), |ip| ip.to_string()),
        Some(false) => peer_vip
            .map(std::net::IpAddr::V4)
            .or(game_addr)
            .map_or_else(|| "127.0.0.1".into(), |ip| ip.to_string()),
    }
}

/// Where to reach a session's host: what it set, else its virtual or LAN IP.
fn host_address(l: &Lobby) -> String {
    let lan = lan();
    // A host across the internet: the address its game set is no use here and may be
    // its own (even public) IP, which games show; it gets the stand-in instead.
    let remote = lan.is_some_and(|lan| l.owner != lan.me() && lan.peer_is_internet(l.owner));
    let vlan_active = crate::net::vlan::active();
    let is_me = lan.map(|lan| l.owner == lan.me());
    let own_vip = if vlan_active && is_me == Some(true) {
        crate::net::vlan::own_virtual_ip()
    } else {
        None
    };
    let peer_vip = if vlan_active && is_me == Some(false) {
        crate::net::vlan::vlan_ip_for_peer(l.owner)
    } else {
        None
    };
    let game_addr = lan.and_then(|lan| {
        if l.owner == lan.me() {
            None
        } else {
            lan.game_address(l.owner)
        }
    });
    resolve_host_address(
        hidden(l, KEY_HOST),
        remote,
        is_me,
        own_vip,
        peer_vip,
        game_addr,
    )
}

fn hand_out_info(l: &Lobby) -> (DetailsInfo, Settings, Vec<CString>) {
    let mut keep = Vec::new();
    let settings = Settings {
        ApiVersion: 4,
        BucketId: owned_str(&mut keep, &l.bucket),
        NumPublicConnections: l.max_members,
        bAllowJoinInProgress: hidden(l, KEY_JIP).is_none_or(|v| v != "0") as i32,
        PermissionLevel: l.permission as i32,
        bInvitesAllowed: l.allow_invites as i32,
        bSanctionsEnabled: 0,
        AllowedPlatformIds: std::ptr::null(),
        AllowedPlatformIdsCount: 0,
    };
    let taken = registered(l).len().max(1) as u32;
    let info = DetailsInfo {
        ApiVersion: 2,
        SessionId: owned_str(&mut keep, &l.id),
        HostAddress: owned_str(&mut keep, &host_address(l)),
        NumOpenPublicConnections: l.max_members.saturating_sub(taken),
        Settings: std::ptr::null(),
        OwnerUserId: ids::puid(l.owner),
        OwnerServerClientId: std::ptr::null(),
    };
    (info, settings, keep)
}

struct InfoBlock {
    info: DetailsInfo,
    settings: Settings,
}

fn hand_out_details_info(l: &Lobby) -> usize {
    let (info, settings, keep) = hand_out_info(l);
    let p = hand_out(InfoBlock { info, settings }, keep) as *mut InfoBlock;
    unsafe {
        (*p).info.Settings = &(*p).settings;
        &(*p).info as *const DetailsInfo as usize
    }
}

fn visible(l: &Lobby) -> Vec<Attr> {
    l.attrs
        .iter()
        .filter(|a| !is_hidden(&a.key))
        .cloned()
        .collect()
}

fn hand_out_attr(a: &Attr) -> usize {
    // EOS_SAAT_Advertise (1) for what searchers see.
    AttrCopy::hand_out(a, a.public as i32)
}

fn active(h: usize) -> Option<(String, Lobby)> {
    let name = super::lock_sdk(&H, "eos.sessions.h")
        .actives
        .get(&h)
        .map(|n| (**n).clone())?;
    let l = session_id(&name).and_then(|id| lan()?.lobby(&id))?;
    Some((name, l))
}

fn players_of(l: &Lobby) -> Vec<peerparty_core::PeerId> {
    super::lock_sdk(&H, "eos.sessions.h")
        .registered
        .get(&l.id)
        .cloned()
        .unwrap_or_else(|| registered(l))
}

eos_count_fn! {
    invite_count(_h, _o) -> u32 => super::lock_sdk(&H, "eos.sessions.h").invites.count();
    search_count(h, _o) -> u32 => super::lock_sdk(&H, "eos.sessions.h").search.count(h);
    details_attr_count(h, _o) -> u32 => with_details(h, 0, |l| visible(l).len() as u32);
    active_player_count(h, _o) -> u32 => active(h).map_or(0, |(_, l)| players_of(&l).len() as u32);
}

eos_fn! {
    details_copy_info(h: usize, _o: usize, out: *mut usize) -> i32 => {
        if out.is_null() { return INVALID_PARAMETERS; }
        unsafe { *out = 0 };
        let p = with_details(h, 0, hand_out_details_info);
        if p == 0 { return INVALID_PARAMETERS; }
        unsafe { *out = p };
        SUCCESS
    };
    details_attr_by_index(h: usize, o: *const abi::U32Options, out: *mut usize) -> i32 => {
        if o.is_null() || out.is_null() { return INVALID_PARAMETERS; }
        unsafe { *out = 0 };
        let i = unsafe { (*o).Value } as usize;
        match with_details(h, None, |l| visible(l).get(i).cloned()) {
            Some(a) => { unsafe { *out = hand_out_attr(&a) }; SUCCESS }
            None => NOT_FOUND,
        }
    };
    details_attr_by_key(h: usize, o: *const abi::KeyOptions, out: *mut usize) -> i32 => {
        if o.is_null() || out.is_null() { return INVALID_PARAMETERS; }
        unsafe { *out = 0 };
        let Some(k) = (unsafe { text((*o).Key) }) else { return INVALID_PARAMETERS; };
        match with_details(h, None, |l| visible(l).into_iter().find(|a| a.key.eq_ignore_ascii_case(&k))) {
            Some(a) => { unsafe { *out = hand_out_attr(&a) }; SUCCESS }
            None => NOT_FOUND,
        }
    };
    copy_active(_h: usize, o: *const abi::PtrOptions, out: *mut usize) -> i32 => {
        if out.is_null() { return INVALID_PARAMETERS; }
        unsafe { *out = 0 };
        let Some(name) = (unsafe { ptr_text(o) }) else { return INVALID_PARAMETERS; };
        if session_id(&name).is_none() { return NOT_FOUND; }
        let a = Box::new(name);
        let k = handle_key(&*a);
        super::lock_sdk(&H, "eos.sessions.h").actives.insert(k, a);
        unsafe { *out = k };
        SUCCESS
    };
    active_copy_info(h: usize, _o: usize, out: *mut usize) -> i32 => {
        if out.is_null() { return INVALID_PARAMETERS; }
        unsafe { *out = 0 };
        let (Some((name, l)), Some(lan)) = (active(h), lan()) else { return INVALID_PARAMETERS; };
        let (details, settings, mut keep) = hand_out_info(&l);
        struct Block {
            info: ActiveInfo,
            details: DetailsInfo,
            settings: Settings,
        }
        let info = ActiveInfo {
            ApiVersion: 1,
            SessionName: owned_str(&mut keep, &name),
            LocalUserId: ids::puid(lan.me()),
            State: state(&l),
            SessionDetails: std::ptr::null(),
        };
        let p = hand_out(Block { info, details, settings }, keep) as *mut Block;
        unsafe {
            (*p).details.Settings = &(*p).settings;
            (*p).info.SessionDetails = &(*p).details;
            *out = &(*p).info as *const ActiveInfo as usize;
        }
        SUCCESS
    };
    active_player_by_index(h: usize, o: *const abi::U32Options) -> usize => {
        if o.is_null() { return 0; }
        let i = unsafe { (*o).Value } as usize;
        active(h).and_then(|(_, l)| players_of(&l).get(i).copied()).map_or(0, ids::puid)
    };
}

eos_release! {
    free(p) => release(p);
    mod_release(h) => { super::lock_sdk(&H, "eos.sessions.h").mods.remove(&h); };
    search_release(h) => { super::lock_sdk(&H, "eos.sessions.h").search.release(h); };
    details_release(h) => { super::lock_sdk(&H, "eos.sessions.h").details.remove(&h); };
    active_release(h) => { super::lock_sdk(&H, "eos.sessions.h").actives.remove(&h); };
}

// ---- notifications ----

eos_notify_pair! {
    remove: remove_notify;
    notify_invite_received => Kind::SessionInviteReceived,
    notify_invite_accepted => Kind::SessionInviteAccepted,
    notify_join_accepted => Kind::JoinSessionAccepted,
    notify_never => Kind::Never,
}

// ---- LAN events ----

pub fn on_event(lan: &Lan, ev: &Event) {
    match ev {
        Event::SearchDone { search, results } => {
            let found = super::lock_sdk(&H, "eos.sessions.h")
                .search
                .finds
                .remove(search);
            let Some((handle, cb, cd, specific)) = found else {
                return;
            };
            {
                let mut h = super::lock_sdk(&H, "eos.sessions.h");
                for l in results {
                    h.ids.insert(l.id.clone());
                }
                if let Some(s) = h.search.searches.get_mut(&handle) {
                    s.results = results.clone();
                    s.searching = false;
                }
            }
            trace("EOS_SessionSearch_Find(done)", || {
                format!("{} results", results.len())
            });
            let r = if specific && results.is_empty() {
                NOT_FOUND
            } else {
                SUCCESS
            };
            let info = abi::Completion {
                ResultCode: r,
                ClientData: cd,
            };
            unsafe { call(cb, &info) };
        }
        Event::JoinDone { lobby, result } => {
            let (token, count, code) = {
                let mut h = super::lock_sdk(&H, "eos.sessions.h");
                let Some(waiting) = h.joins.remove(lobby) else {
                    return;
                };
                let count = waiting.len();
                let code = match result {
                    JoinResult::Ok => {
                        for w in &waiting {
                            h.sessions.insert(
                                w.name.clone(),
                                Session {
                                    id: lobby.clone(),
                                    presence: w.presence,
                                },
                            );
                        }
                        SUCCESS
                    }
                    JoinResult::Full => SESSION_TOO_MANY_PLAYERS,
                    JoinResult::NotAllowed | JoinResult::WrongSecret => SESSION_NOT_ALLOWED,
                    JoinResult::NotFound | JoinResult::TimedOut => SESSION_INVALID,
                };
                let token = h.next_delivery;
                h.next_delivery = h.next_delivery.wrapping_add(1);
                h.delivering.insert(token, (lobby.clone(), waiting));
                (token, count, code)
            };
            trace("EOS_Sessions_JoinSession(done)", || {
                format!("{lobby} {result:?} ({count} call(s))")
            });
            // As with lobbies: a LAN join beats any game's "joining" screen otherwise.
            later_after(super::lobby::JOIN_LATENCY, move || {
                let Some((_, waiting)) = super::lock_sdk(&H, "eos.sessions.h")
                    .delivering
                    .remove(&token)
                else {
                    return;
                };
                for w in waiting {
                    let info = abi::Completion {
                        ResultCode: code,
                        ClientData: w.cd,
                    };
                    unsafe { call(w.cb, &info) };
                }
            });
        }
        Event::MemberStatus {
            lobby,
            member,
            status,
            ..
        } if should_drop_session(lan.me(), *member, *status) => {
            // The host ended the session or removed us from it: drop local session state
            // and cancel any in-flight join completions.
            for w in drop_local_session(lobby) {
                done(w.cb, w.cd, SESSION_INVALID);
            }
        }
        Event::Invite {
            from,
            lobby: Some(lobby),
            connect,
        } if lobby.namespace == NS => receive_invite(*from, connect, lobby.clone()),
        _ => {}
    }
}

fn should_drop_session(
    me: peerparty_core::PeerId,
    member: peerparty_core::PeerId,
    status: peerparty_core::MemberStatus,
) -> bool {
    matches!(status, peerparty_core::MemberStatus::Closed)
        || (member == me
            && matches!(
                status,
                peerparty_core::MemberStatus::Kicked
                    | peerparty_core::MemberStatus::Left
                    | peerparty_core::MemberStatus::Disconnected
            ))
}

fn drop_local_session(lobby: &str) -> Vec<PendingJoin> {
    let mut h = super::lock_sdk(&H, "eos.sessions.h");
    h.sessions.retain(|_, s| s.id != lobby);
    h.registered.remove(lobby);
    let mut out = h.joins.remove(lobby).unwrap_or_default();
    h.delivering.retain(|_, (id, waiters)| {
        if id == lobby {
            out.append(waiters);
            false
        } else {
            true
        }
    });
    out
}

#[cfg(test)]
mod tests {
    use super::super::shared_handles::{MAX_INVITES, SearchEntry};
    use super::*;
    use peerparty_core::Query;

    #[test]
    fn structs_match_the_sdk() {
        let p = size_of::<usize>();
        // ApiVersion, then pointer-sized fields.
        assert_eq!(std::mem::offset_of!(DetailsInfo, SessionId), p);
        assert_eq!(std::mem::offset_of!(ActiveInfo, SessionDetails), 4 * p);
        assert_eq!(
            std::mem::offset_of!(JoinAcceptedInfo, UiEventId),
            (2 * p).max(8)
        );
        assert_eq!(std::mem::offset_of!(UpdateInfo, SessionId), 3 * p);
    }

    #[test]
    fn registered_players_round_trip() {
        let mut l = Lobby::new(NS);
        let a = peerparty_core::PeerId::random();
        let b = peerparty_core::PeerId::random();
        set_registered(&mut l, &[a, b]);
        assert_eq!(registered(&l), vec![a, b]);
        assert!(visible(&l).is_empty(), "hidden from the game");
        assert_eq!(state(&l), STATE_PENDING);
    }

    #[test]
    fn hidden_attributes_cannot_be_removed_and_search_release_cancels_pending_finds() {
        let mut l = Lobby::new(NS);
        set_hidden(&mut l, KEY_STATE, STATE_IN_PROGRESS.to_string());
        let m = Box::new(ModObj {
            name: "test-session".into(),
            creating: false,
            edited: l,
            presence: false,
        });
        let mh = handle_key(&*m);
        crate::eos::lock_sdk(&H, "eos.sessions.h")
            .mods
            .insert(mh, m);
        let opts = abi::KeyOptions {
            ApiVersion: 1,
            Key: c"PEERPARTY:state".as_ptr(),
        };
        assert_eq!(
            unsafe { mod_remove_attribute(mh, &opts) },
            INVALID_PARAMETERS
        );
        assert_eq!(
            hidden(
                &crate::eos::lock_sdk(&H, "eos.sessions.h").mods[&mh].edited,
                KEY_STATE
            )
            .as_deref(),
            Some("4")
        );
        unsafe { mod_release(mh) };

        let s = Box::new(SearchEntry {
            query: Query::new(NS),
            results: Vec::new(),
            searching: false,
        });
        let sh = handle_key(&*s);
        {
            let mut h = crate::eos::lock_sdk(&H, "eos.sessions.h");
            h.search.searches.insert(sh, s);
            h.search.finds.insert(99_999, (sh, 1, 2, false));
        }
        unsafe { search_release(sh) };
        assert!(
            !crate::eos::lock_sdk(&H, "eos.sessions.h")
                .search
                .finds
                .contains_key(&99_999)
        );
    }

    #[test]
    fn invites_and_ui_events_are_bounded() {
        let mut h = Handles::default();
        let from = peerparty_core::PeerId([6; 16]);
        let mut last = (String::new(), 0);
        for _ in 0..100 {
            last = h.record_invite(Lobby::new(NS), from);
        }
        assert_eq!(h.invites.invites.len(), MAX_INVITES);
        assert_eq!(h.invites.ui_events.len(), MAX_INVITES);
        assert!(h.invites.ui_events.contains_key(&last.1));
        assert!(!h.invites.ui_events.contains_key(&1));
    }

    #[test]
    fn is_hidden_and_state_and_error_helpers() {
        assert!(is_hidden("peerparty:host"));
        assert!(is_hidden("PEERPARTY:STATE"));
        assert!(is_hidden("PeerParty:custom"));
        assert!(!is_hidden("peerparty"));
        assert!(!is_hidden("map"));

        let mut l = Lobby::new(NS);
        assert_eq!(state(&l), STATE_PENDING);
        set_hidden(&mut l, KEY_STATE, STATE_IN_PROGRESS.to_string());
        assert_eq!(state(&l), STATE_IN_PROGRESS);
        set_hidden(&mut l, KEY_STATE, STATE_ENDED.to_string());
        assert_eq!(state(&l), STATE_ENDED);
        set_hidden(&mut l, KEY_STATE, "corrupt".into());
        assert_eq!(state(&l), STATE_PENDING);

        assert_eq!(lobby_error(LobbyError::NotFound), NOT_FOUND);
        assert_eq!(lobby_error(LobbyError::NotMember), NOT_FOUND);
        assert_eq!(lobby_error(LobbyError::AlreadyIn), SESSION_ALREADY_EXISTS);
        assert_eq!(lobby_error(LobbyError::NotOwner), SESSION_NOT_ALLOWED);
    }

    #[test]
    fn create_modification_respects_api_versions_and_clamps_max_players() {
        // Null guards and empty session name.
        let mut mh = 0usize;
        assert_eq!(
            unsafe { create_modification(0, std::ptr::null(), &mut mh) },
            INVALID_PARAMETERS
        );
        assert_eq!(
            unsafe { create_modification(0, std::ptr::null(), std::ptr::null_mut()) },
            INVALID_PARAMETERS
        );

        // Version 1 struct: smaller layout without bPresenceEnabled or SessionId.
        #[allow(non_snake_case)]
        #[repr(C)]
        struct CreateOptionsV1 {
            ApiVersion: i32,
            SessionName: *const c_char,
            BucketId: *const c_char,
            MaxPlayers: u32,
            LocalUserId: usize,
        }
        let v1 = CreateOptionsV1 {
            ApiVersion: 1,
            SessionName: c"SessV1".as_ptr(),
            BucketId: c"bkt".as_ptr(),
            MaxPlayers: 0,
            LocalUserId: 0,
        };
        assert_eq!(
            unsafe { create_modification(0, (&v1 as *const CreateOptionsV1).cast(), &mut mh) },
            SUCCESS
        );
        {
            let h = crate::eos::lock_sdk(&H, "eos.sessions.h");
            let m = &h.mods[&mh];
            assert_eq!(m.name, "SessV1");
            assert_eq!(m.edited.bucket, "bkt");
            assert_eq!(m.edited.max_members, 1);
            assert!(!m.presence);
            assert!(m.edited.id.is_empty());
        }
        unsafe { mod_release(mh) };

        // Version 3 struct sets presence and custom SessionId.
        let v3 = CreateOptions {
            ApiVersion: 3,
            SessionName: c"SessV3".as_ptr(),
            BucketId: c"bkt3".as_ptr(),
            MaxPlayers: 6,
            LocalUserId: 0,
            bPresenceEnabled: 1,
            SessionId: c"custom-sid".as_ptr(),
        };
        assert_eq!(unsafe { create_modification(0, &v3, &mut mh) }, SUCCESS);
        {
            let h = crate::eos::lock_sdk(&H, "eos.sessions.h");
            let m = &h.mods[&mh];
            assert!(m.presence);
            assert_eq!(m.edited.id, "custom-sid");
            assert_eq!(m.edited.max_members, 6);
        }
        unsafe { mod_release(mh) };
    }

    #[test]
    fn session_modification_setters_and_visibility_mapping() {
        let v1 = CreateOptions {
            ApiVersion: 1,
            SessionName: c"ModSess".as_ptr(),
            BucketId: c"init".as_ptr(),
            MaxPlayers: 4,
            LocalUserId: 0,
            bPresenceEnabled: 0,
            SessionId: std::ptr::null(),
        };
        let mut mh = 0usize;
        assert_eq!(unsafe { create_modification(0, &v1, &mut mh) }, SUCCESS);

        assert_eq!(
            unsafe {
                mod_set_bucket(
                    mh,
                    &abi::PtrOptions {
                        ApiVersion: 1,
                        Value: c"new-bkt".as_ptr() as usize,
                    },
                )
            },
            SUCCESS
        );
        assert_eq!(
            unsafe {
                mod_set_host(
                    mh,
                    &abi::PtrOptions {
                        ApiVersion: 1,
                        Value: c"10.0.0.5:7777".as_ptr() as usize,
                    },
                )
            },
            SUCCESS
        );
        assert_eq!(
            unsafe {
                mod_set_permission(
                    mh,
                    &abi::I32Options {
                        ApiVersion: 1,
                        Value: 99,
                    },
                )
            },
            INVALID_PARAMETERS
        );
        assert_eq!(
            unsafe {
                mod_set_permission(
                    mh,
                    &abi::I32Options {
                        ApiVersion: 1,
                        Value: 2,
                    },
                )
            },
            SUCCESS
        );
        assert_eq!(
            unsafe {
                mod_set_jip(
                    mh,
                    &abi::I32Options {
                        ApiVersion: 1,
                        Value: 0,
                    },
                )
            },
            SUCCESS
        );
        assert_eq!(
            unsafe {
                mod_set_max(
                    mh,
                    &abi::U32Options {
                        ApiVersion: 1,
                        Value: 0,
                    },
                )
            },
            SUCCESS
        );
        assert_eq!(
            unsafe {
                mod_set_invites(
                    mh,
                    &abi::I32Options {
                        ApiVersion: 1,
                        Value: 0,
                    },
                )
            },
            SUCCESS
        );

        // Sessions visibility: 1 = advertise (public), 0 = private.
        let pub_attr = abi::AttributeData {
            ApiVersion: 1,
            Key: c"gamemode".as_ptr(),
            Value: abi::AttrValue {
                AsUtf8: c"dm".as_ptr(),
            },
            ValueType: abi::ATTR_STRING,
        };
        assert_eq!(
            unsafe {
                mod_add_attribute(
                    mh,
                    &abi::AddAttributeOptions {
                        ApiVersion: 1,
                        Attribute: &pub_attr,
                        Visibility: 1,
                    },
                )
            },
            SUCCESS
        );
        let priv_attr = abi::AttributeData {
            ApiVersion: 1,
            Key: c"secret".as_ptr(),
            Value: abi::AttrValue { AsInt64: 7 },
            ValueType: abi::ATTR_INT64,
        };
        assert_eq!(
            unsafe {
                mod_add_attribute(
                    mh,
                    &abi::AddAttributeOptions {
                        ApiVersion: 1,
                        Attribute: &priv_attr,
                        Visibility: 0,
                    },
                )
            },
            SUCCESS
        );
        // Hidden key rejected on add.
        let hidden_attr = abi::AttributeData {
            ApiVersion: 1,
            Key: c"PeerParty:host".as_ptr(),
            Value: abi::AttrValue {
                AsUtf8: c"evil".as_ptr(),
            },
            ValueType: abi::ATTR_STRING,
        };
        assert_eq!(
            unsafe {
                mod_add_attribute(
                    mh,
                    &abi::AddAttributeOptions {
                        ApiVersion: 1,
                        Attribute: &hidden_attr,
                        Visibility: 1,
                    },
                )
            },
            INVALID_PARAMETERS
        );

        {
            let h = crate::eos::lock_sdk(&H, "eos.sessions.h");
            let l = &h.mods[&mh].edited;
            assert_eq!(l.bucket, "new-bkt");
            assert_eq!(l.max_members, 1);
            assert!(!l.allow_invites);
            assert_eq!(hidden(l, KEY_HOST).as_deref(), Some("10.0.0.5:7777"));
            assert_eq!(hidden(l, KEY_JIP).as_deref(), Some("0"));
            assert!(l.attr("gamemode").unwrap().public);
            assert!(!l.attr("secret").unwrap().public);
        }
        unsafe { mod_release(mh) };
    }

    #[test]
    fn session_search_details_and_players_bounds() {
        let mut sh = 0usize;
        assert_eq!(
            unsafe {
                create_search(
                    0,
                    &abi::U32Options {
                        ApiVersion: 1,
                        Value: 10,
                    },
                    &mut sh,
                )
            },
            SUCCESS
        );
        assert_eq!(
            unsafe {
                search_set_max(
                    sh,
                    &abi::U32Options {
                        ApiVersion: 1,
                        Value: 0,
                    },
                )
            },
            SUCCESS
        );
        assert_eq!(
            crate::eos::lock_sdk(&H, "eos.sessions.h").search.searches[&sh]
                .query
                .max_results,
            1
        );
        assert_eq!(
            unsafe {
                search_set_max(
                    sh,
                    &abi::U32Options {
                        ApiVersion: 1,
                        Value: 999,
                    },
                )
            },
            SUCCESS
        );
        assert_eq!(
            crate::eos::lock_sdk(&H, "eos.sessions.h").search.searches[&sh]
                .query
                .max_results,
            200
        );

        let nonempty = abi::AttributeData {
            ApiVersion: 1,
            Key: c"nonemptyonly".as_ptr(),
            Value: abi::AttrValue { AsBool: 1 },
            ValueType: abi::ATTR_BOOL,
        };
        let emptyonly = abi::AttributeData {
            ApiVersion: 1,
            Key: c"emptyonly".as_ptr(),
            Value: abi::AttrValue { AsBool: 1 },
            ValueType: abi::ATTR_BOOL,
        };
        assert_eq!(
            unsafe {
                search_set_parameter(
                    sh,
                    &abi::SetParameterOptions {
                        ApiVersion: 1,
                        Parameter: &nonempty,
                        ComparisonOp: 0,
                    },
                )
            },
            SUCCESS
        );
        assert_eq!(
            unsafe {
                search_set_parameter(
                    sh,
                    &abi::SetParameterOptions {
                        ApiVersion: 1,
                        Parameter: &emptyonly,
                        ComparisonOp: 0,
                    },
                )
            },
            SUCCESS
        );
        assert_eq!(
            crate::eos::lock_sdk(&H, "eos.sessions.h").search.searches[&sh]
                .query
                .filters
                .len(),
            1
        );
        assert_eq!(
            unsafe {
                search_remove_parameter(
                    sh,
                    &RemoveParameterOptions {
                        ApiVersion: 1,
                        Key: c"NONEMPTYONLY".as_ptr(),
                        ComparisonOp: 0,
                    },
                )
            },
            SUCCESS
        );
        assert!(
            crate::eos::lock_sdk(&H, "eos.sessions.h").search.searches[&sh]
                .query
                .filters
                .is_empty()
        );
        unsafe { search_release(sh) };

        // Details copy info and visible attributes.
        let mut l = Lobby::new(NS);
        l.id = "sess-det-1".into();
        l.max_members = 4;
        let p1 = peerparty_core::PeerId([0x51; 16]);
        let p2 = peerparty_core::PeerId([0x52; 16]);
        set_registered(&mut l, &[p1, p2]);
        set_hidden(&mut l, KEY_HOST, "192.168.1.10".into());
        set_hidden(&mut l, KEY_JIP, "0".into());
        peerparty_core::set_attr(
            &mut l.attrs,
            Attr {
                key: "Map".into(),
                value: Value::Str("forest".into()),
                public: true,
            },
        );

        let mut dh = 0usize;
        assert_eq!(hand_out_details(l, &mut dh), SUCCESS);
        assert_eq!(unsafe { details_attr_count(dh, 0) }, 1);
        let mut info_ptr = 0usize;
        assert_eq!(unsafe { details_copy_info(dh, 0, &mut info_ptr) }, SUCCESS);
        let info = unsafe { &*(info_ptr as *const DetailsInfo) };
        assert_eq!(info.NumOpenPublicConnections, 2);
        let settings = unsafe { &*info.Settings };
        assert_eq!(settings.NumPublicConnections, 4);
        assert_eq!(settings.bAllowJoinInProgress, 0);
        unsafe { free(info_ptr) };

        let mut attr_ptr = 0usize;
        assert_eq!(
            unsafe {
                details_attr_by_key(
                    dh,
                    &abi::KeyOptions {
                        ApiVersion: 1,
                        Key: c"map".as_ptr(),
                    },
                    &mut attr_ptr,
                )
            },
            SUCCESS
        );
        unsafe { free(attr_ptr) };
        assert_eq!(
            unsafe {
                details_attr_by_index(
                    dh,
                    &abi::U32Options {
                        ApiVersion: 1,
                        Value: 1,
                    },
                    &mut attr_ptr,
                )
            },
            NOT_FOUND
        );
        unsafe { details_release(dh) };

        // Players helper bounds & filtering.
        let zero = PlayersOptions {
            ApiVersion: 1,
            SessionName: c"s".as_ptr(),
            Players: std::ptr::null(),
            Count: 0,
        };
        assert_eq!(players(&zero), Ok(Vec::new()));
        let null_nonzero = PlayersOptions {
            ApiVersion: 1,
            SessionName: c"s".as_ptr(),
            Players: std::ptr::null(),
            Count: 1,
        };
        assert_eq!(players(&null_nonzero), Err(INVALID_PARAMETERS));
        let overflow = PlayersOptions {
            ApiVersion: 1,
            SessionName: c"s".as_ptr(),
            Players: &0usize,
            Count: u32::MAX,
        };
        assert_eq!(players(&overflow), Err(INVALID_PARAMETERS));
        let mix = [ids::puid(p1), 0, 0xBAD, ids::puid(p2)];
        let valid = PlayersOptions {
            ApiVersion: 1,
            SessionName: c"s".as_ptr(),
            Players: mix.as_ptr(),
            Count: mix.len() as u32,
        };
        assert_eq!(players(&valid), Ok(vec![p1, p2]));
    }

    #[test]
    fn host_address_prefers_virtual_lan_ips_when_unset_or_redacted() {
        let own_vip = std::net::Ipv4Addr::new(10, 240, 0, 2);
        let peer_vip = std::net::Ipv4Addr::new(10, 240, 0, 3);
        let lan_ip = std::net::IpAddr::V4(std::net::Ipv4Addr::new(192, 168, 1, 25));

        assert_eq!(
            resolve_host_address(
                Some("192.168.1.10".into()),
                false,
                Some(false),
                None,
                Some(peer_vip),
                Some(lan_ip),
            ),
            "192.168.1.10"
        );
        assert_eq!(
            resolve_host_address(
                Some("203.0.113.9:7777".into()),
                true,
                Some(false),
                None,
                Some(peer_vip),
                Some(lan_ip),
            ),
            "10.240.0.3"
        );
        assert_eq!(
            resolve_host_address(None, false, Some(true), Some(own_vip), None, None),
            "10.240.0.2"
        );
        assert_eq!(
            resolve_host_address(None, false, Some(true), None, None, None),
            "127.0.0.1"
        );
        assert_eq!(
            resolve_host_address(None, false, Some(false), None, Some(peer_vip), Some(lan_ip)),
            "10.240.0.3"
        );
        assert_eq!(
            resolve_host_address(None, false, Some(false), None, None, Some(lan_ip)),
            "192.168.1.25"
        );
        assert_eq!(
            resolve_host_address(
                None,
                false,
                None,
                Some(own_vip),
                Some(peer_vip),
                Some(lan_ip)
            ),
            "127.0.0.1"
        );
    }

    #[test]
    fn copy_by_invite_and_ui_event_return_details_and_guard_nulls() {
        let _guard = super::super::test_lock();
        let mut out = 0x1234usize;
        assert_eq!(
            unsafe { copy_by_invite(0, std::ptr::null(), &mut out) },
            INVALID_PARAMETERS
        );
        assert_eq!(
            unsafe { copy_by_ui_event(0, std::ptr::null(), &mut out) },
            INVALID_PARAMETERS
        );

        let peer = peerparty_core::PeerId([0x55; 16]);
        let mut l = Lobby::new(NS);
        l.id = "inv-sess-1".into();
        let (inv_id, ui_ev) = super::super::lock_sdk(&H, "eos.sessions.h")
            .invites
            .record("sinv", l, peer);
        let c_id = std::ffi::CString::new(inv_id).unwrap();

        let mut h1 = 0usize;
        assert_eq!(
            unsafe {
                copy_by_invite(
                    0,
                    &abi::PtrOptions {
                        ApiVersion: 1,
                        Value: c_id.as_ptr() as usize,
                    },
                    &mut h1,
                )
            },
            SUCCESS
        );
        assert_ne!(h1, 0);
        unsafe { details_release(h1) };

        let mut h2 = 0usize;
        assert_eq!(
            unsafe {
                copy_by_ui_event(
                    0,
                    &abi::UiEventIdOptions {
                        ApiVersion: 1,
                        UiEventId: ui_ev,
                    },
                    &mut h2,
                )
            },
            SUCCESS
        );
        assert_ne!(h2, 0);
        unsafe { details_release(h2) };
    }

    #[test]
    fn destroy_session_cancels_pending_join_and_players_done_nulls_empty_slice() {
        let _guard = super::super::test_lock();
        use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};

        static PLAYERS_NULL: AtomicBool = AtomicBool::new(false);
        static PLAYERS_COUNT: AtomicU32 = AtomicU32::new(99);
        unsafe extern "system" fn on_players(info: *const RegisterInfo) {
            let info = unsafe { &*info };
            PLAYERS_NULL.store(info.Players.is_null(), Ordering::SeqCst);
            PLAYERS_COUNT.store(info.Count, Ordering::SeqCst);
        }
        players_done(on_players as *const () as usize, 0, SUCCESS, Vec::new());
        super::super::run_later();
        assert!(PLAYERS_NULL.load(Ordering::SeqCst));
        assert_eq!(PLAYERS_COUNT.load(Ordering::SeqCst), 0);

        static JOIN_A_RES: AtomicI32 = AtomicI32::new(-1);
        static DESTROY_RES: AtomicI32 = AtomicI32::new(-1);
        unsafe extern "system" fn on_join_a(info: *const abi::Completion) {
            JOIN_A_RES.store(unsafe { (*info).ResultCode }, Ordering::SeqCst);
        }
        unsafe extern "system" fn on_destroy(info: *const abi::Completion) {
            DESTROY_RES.store(unsafe { (*info).ResultCode }, Ordering::SeqCst);
        }

        {
            let mut h = super::super::lock_sdk(&H, "eos.sessions.h");
            h.joins.insert(
                "pending-sess-id".into(),
                vec![
                    PendingJoin {
                        name: "sess-a".into(),
                        presence: false,
                        cb: on_join_a as *const () as usize,
                        cd: 1,
                    },
                    PendingJoin {
                        name: "sess-b".into(),
                        presence: false,
                        cb: 0,
                        cd: 2,
                    },
                ],
            );
        }
        unsafe {
            destroy_session(
                0,
                &abi::PtrOptions {
                    ApiVersion: 1,
                    Value: c"sess-a".as_ptr() as usize,
                },
                0x10,
                on_destroy as *const () as usize,
            );
        }
        super::super::run_later();
        assert_eq!(JOIN_A_RES.load(Ordering::SeqCst), NOT_FOUND);
        assert_eq!(DESTROY_RES.load(Ordering::SeqCst), SUCCESS);

        let remaining = super::super::lock_sdk(&H, "eos.sessions.h")
            .joins
            .remove("pending-sess-id")
            .unwrap_or_default();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].name, "sess-b");
    }

    #[test]
    fn destroy_session_cancels_delivering_join_during_latency_window() {
        let _guard = super::super::test_lock();
        use std::sync::atomic::{AtomicI32, Ordering};

        static JOIN_RES: AtomicI32 = AtomicI32::new(-1);
        static DESTROY_RES: AtomicI32 = AtomicI32::new(-1);
        unsafe extern "system" fn on_join(info: *const abi::Completion) {
            JOIN_RES.store(unsafe { (*info).ResultCode }, Ordering::SeqCst);
        }
        unsafe extern "system" fn on_destroy(info: *const abi::Completion) {
            DESTROY_RES.store(unsafe { (*info).ResultCode }, Ordering::SeqCst);
        }

        let token = {
            let mut h = super::super::lock_sdk(&H, "eos.sessions.h");
            let token = h.next_delivery;
            h.next_delivery = h.next_delivery.wrapping_add(1);
            h.delivering.insert(
                token,
                (
                    "delivering-sess-id".into(),
                    vec![PendingJoin {
                        name: "delivering-sess".into(),
                        presence: false,
                        cb: on_join as *const () as usize,
                        cd: 1,
                    }],
                ),
            );
            token
        };

        unsafe {
            destroy_session(
                0,
                &abi::PtrOptions {
                    ApiVersion: 1,
                    Value: c"delivering-sess".as_ptr() as usize,
                },
                0x20,
                on_destroy as *const () as usize,
            );
        }
        super::super::run_later();
        assert_eq!(JOIN_RES.load(Ordering::SeqCst), NOT_FOUND);
        assert_eq!(DESTROY_RES.load(Ordering::SeqCst), SUCCESS);
        assert!(
            !super::super::lock_sdk(&H, "eos.sessions.h")
                .delivering
                .contains_key(&token)
        );
    }

    #[test]
    fn should_drop_session_on_closed_or_local_removal_only() {
        use peerparty_core::MemberStatus;
        let me = peerparty_core::PeerId([0x11; 16]);
        let other = peerparty_core::PeerId([0x22; 16]);
        assert!(should_drop_session(me, other, MemberStatus::Closed));
        assert!(should_drop_session(me, me, MemberStatus::Kicked));
        assert!(should_drop_session(me, me, MemberStatus::Left));
        assert!(should_drop_session(me, me, MemberStatus::Disconnected));
        assert!(!should_drop_session(me, me, MemberStatus::Joined));
        assert!(!should_drop_session(me, other, MemberStatus::Kicked));
        assert!(!should_drop_session(me, other, MemberStatus::Left));
        assert!(!should_drop_session(me, other, MemberStatus::Disconnected));
    }

    #[test]
    fn search_parameters_distinguish_comparison_ops_and_report_not_found() {
        let mut sh = 0usize;
        assert_eq!(
            unsafe {
                create_search(
                    0,
                    &abi::U32Options {
                        ApiVersion: 1,
                        Value: 10,
                    },
                    &mut sh,
                )
            },
            SUCCESS
        );
        let min_skill = abi::AttributeData {
            ApiVersion: 1,
            Key: c"skill".as_ptr(),
            Value: abi::AttrValue { AsInt64: 10 },
            ValueType: abi::ATTR_INT64,
        };
        let max_skill = abi::AttributeData {
            ApiVersion: 1,
            Key: c"skill".as_ptr(),
            Value: abi::AttrValue { AsInt64: 20 },
            ValueType: abi::ATTR_INT64,
        };
        assert_eq!(
            unsafe {
                search_set_parameter(
                    sh,
                    &abi::SetParameterOptions {
                        ApiVersion: 1,
                        Parameter: &min_skill,
                        ComparisonOp: 3, // Ge
                    },
                )
            },
            SUCCESS
        );
        assert_eq!(
            unsafe {
                search_set_parameter(
                    sh,
                    &abi::SetParameterOptions {
                        ApiVersion: 1,
                        Parameter: &max_skill,
                        ComparisonOp: 5, // Le
                    },
                )
            },
            SUCCESS
        );
        assert_eq!(
            crate::eos::lock_sdk(&H, "eos.sessions.h").search.searches[&sh]
                .query
                .filters
                .len(),
            2
        );
        assert_eq!(
            unsafe {
                search_remove_parameter(
                    sh,
                    &RemoveParameterOptions {
                        ApiVersion: 1,
                        Key: c"SKILL".as_ptr(),
                        ComparisonOp: 3, // Ge
                    },
                )
            },
            SUCCESS
        );
        assert_eq!(
            unsafe {
                search_remove_parameter(
                    sh,
                    &RemoveParameterOptions {
                        ApiVersion: 1,
                        Key: c"SKILL".as_ptr(),
                        ComparisonOp: 3, // Ge already removed
                    },
                )
            },
            NOT_FOUND
        );
        assert_eq!(
            crate::eos::lock_sdk(&H, "eos.sessions.h").search.searches[&sh]
                .query
                .filters
                .len(),
            1
        );
        unsafe { search_release(sh) };
    }

    #[test]
    fn preserve_live_session_attrs_keeps_state_and_registered_players() {
        let p1 = peerparty_core::PeerId([0x61; 16]);
        let p2 = peerparty_core::PeerId([0x62; 16]);

        let mut edited = Lobby::new(NS);
        set_hidden(&mut edited, KEY_STATE, STATE_PENDING.to_string());
        set_registered(&mut edited, &[p1]);
        peerparty_core::set_attr(
            &mut edited.attrs,
            Attr {
                key: "map".into(),
                value: Value::Str("arena".into()),
                public: true,
            },
        );

        let mut live = Lobby::new(NS);
        set_hidden(&mut live, KEY_STATE, STATE_IN_PROGRESS.to_string());
        set_registered(&mut live, &[p1, p2]);

        preserve_live_session_attrs(&mut edited, &live);
        assert_eq!(state(&edited), STATE_IN_PROGRESS);
        assert_eq!(registered(&edited), vec![p1, p2]);
        assert_eq!(
            edited.attr("map").map(|a| a.value.text()).as_deref(),
            Some("arena")
        );
    }

    #[test]
    fn drop_local_session_cancels_in_flight_joins_and_delivering() {
        let _guard = super::super::test_lock();
        let id = "drop-both-sess".to_string();
        let other = "keep-other-sess".to_string();
        let token = {
            let mut h = super::super::lock_sdk(&H, "eos.sessions.h");
            h.joins.insert(
                id.clone(),
                vec![PendingJoin {
                    name: "s1".into(),
                    presence: false,
                    cb: 11,
                    cd: 101,
                }],
            );
            h.joins.insert(
                other.clone(),
                vec![PendingJoin {
                    name: "s-other".into(),
                    presence: false,
                    cb: 33,
                    cd: 303,
                }],
            );
            let token = h.next_delivery;
            h.next_delivery = h.next_delivery.wrapping_add(1);
            h.delivering.insert(
                token,
                (
                    id.clone(),
                    vec![PendingJoin {
                        name: "s2".into(),
                        presence: false,
                        cb: 22,
                        cd: 202,
                    }],
                ),
            );
            token
        };
        let dropped = drop_local_session(&id);
        assert_eq!(dropped.len(), 2);
        let mut h = super::super::lock_sdk(&H, "eos.sessions.h");
        assert!(!h.joins.contains_key(&id));
        assert!(!h.delivering.contains_key(&token));
        assert!(h.joins.remove(&other).is_some());
    }

    #[test]
    fn is_user_in_session_rejects_null_and_empty_session_name() {
        assert_eq!(
            unsafe {
                is_user_in_session(
                    0,
                    &NameAndUser {
                        ApiVersion: 1,
                        SessionName: std::ptr::null(),
                        TargetUserId: 0,
                    },
                )
            },
            INVALID_PARAMETERS
        );
        assert_eq!(
            unsafe {
                is_user_in_session(
                    0,
                    &NameAndUser {
                        ApiVersion: 1,
                        SessionName: c"".as_ptr(),
                        TargetUserId: 0,
                    },
                )
            },
            INVALID_PARAMETERS
        );
    }
}
