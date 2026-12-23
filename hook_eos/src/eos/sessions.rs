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

#![expect(
    non_snake_case,
    reason = "EOS C ABI exports follow vendor PascalCase naming"
)]

use peerparty_core::sync::traced::Mutex;
use std::collections::{HashMap, HashSet};
use std::ffi::c_char;
use std::sync::LazyLock;

use peerparty_core::{Attr, Lobby, LobbyError, Permission, Value};

use super::abi::{self, result::*};
use super::ids::{self, intern, text};
use super::shared_handles::{AttrCopy, InviteQueue, SearchStore, eos_fn, handle_key};
use super::{call, lan, later, trace};

#[path = "sessions_query_events.rs"]
mod query_events;

pub use query_events::on_event;
use query_events::{
    active_copy_info, active_player_by_index, active_player_count, active_release, copy_active,
    copy_by_invite, copy_by_ui_event, copy_for_presence, create_search, details_attr_by_index,
    details_attr_by_key, details_attr_count, details_copy_info, details_release, dump_state, free,
    invite_count, invite_id_by_index, is_user_in_session, mod_release, notify_invite_accepted,
    notify_invite_received, notify_join_accepted, notify_never, query_invites, reject_invite,
    remove_notify, search_copy, search_count, search_find, search_release, search_remove_parameter,
    search_set_id, search_set_max, search_set_parameter, search_set_target, send_invite,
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

#[repr(C)]
struct JoinOptions {
    ApiVersion: i32,
    SessionName: *const c_char,
    SessionHandle: usize,
    LocalUserId: usize,
    bPresenceEnabled: i32,
}

#[repr(C)]
struct PlayersOptions {
    ApiVersion: i32,
    SessionName: *const c_char,
    Players: *const usize,
    Count: u32,
}

#[repr(C)]
struct SendInviteOptions {
    ApiVersion: i32,
    SessionName: *const c_char,
    LocalUserId: usize,
    TargetUserId: usize,
}

#[repr(C)]
struct RejectInviteOptions {
    ApiVersion: i32,
    LocalUserId: usize,
    InviteId: *const c_char,
}

#[repr(C)]
struct NameAndUser {
    ApiVersion: i32,
    SessionName: *const c_char,
    TargetUserId: usize,
}

#[repr(C)]
struct RemoveParameterOptions {
    ApiVersion: i32,
    Key: *const c_char,
    ComparisonOp: i32,
}

#[repr(C)]
struct UpdateInfo {
    ResultCode: i32,
    ClientData: usize,
    SessionName: *const c_char,
    SessionId: *const c_char,
}

#[repr(C)]
struct RegisterInfo {
    ResultCode: i32,
    ClientData: usize,
    Players: *const usize,
    Count: u32,
    Sanctioned: *const usize,
    SanctionedCount: u32,
}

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

#[repr(C)]
struct ActiveInfo {
    ApiVersion: i32,
    SessionName: *const c_char,
    LocalUserId: usize,
    State: i32,
    SessionDetails: *const DetailsInfo,
}

#[repr(C)]
struct InviteReceivedInfo {
    ClientData: usize,
    LocalUserId: usize,
    TargetUserId: usize,
    InviteId: *const c_char,
}

#[repr(C)]
struct InviteAcceptedInfo {
    ClientData: usize,
    SessionId: *const c_char,
    LocalUserId: usize,
    TargetUserId: usize,
    InviteId: *const c_char,
}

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
    // SAFETY: `ids::text` handles null and expects a NUL-terminated C string when non-null.
    unsafe { text(p) }.filter(|s| !s.is_empty())
}

/// Reads `(*o).Value` as a non-empty C string when `o` is non-null.
///
/// # Safety
/// If `o` is non-null, it must point to a valid `abi::PtrOptions` whose `Value` is null
/// or a valid NUL-terminated C string pointer.
unsafe fn ptr_text(o: *const abi::PtrOptions) -> Option<String> {
    if o.is_null() {
        return None;
    }
    // SAFETY: `o` is checked non-null above; caller guarantees valid `PtrOptions`.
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
        // SAFETY: `cb` is the game-supplied EOS completion callback accepting `*const Completion`.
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
        // SAFETY: `out` is checked non-null above.
        unsafe { *out = 0 };
        // SAFETY: `o` is checked non-null above; v1 fields are present in all versions of `CreateOptions`.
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
        // SAFETY: `text` handles null and expects a NUL-terminated C string when non-null.
        l.bucket = unsafe { text(bucket_ptr) }.unwrap_or_default();
        l.max_members = max_players.max(1);
        l.join_by_id = true;
        l.host_migration = false;
        let presence = api_version >= 2
            // SAFETY: `api_version >= 2` guarantees `bPresenceEnabled` is in bounds.
            && unsafe { std::ptr::addr_of!((*o).bPresenceEnabled).read() } != 0;
        if api_version >= 3 {
            // SAFETY: `api_version >= 3` guarantees `SessionId` is in bounds.
            let sid_ptr = unsafe { std::ptr::addr_of!((*o).SessionId).read() };
            // SAFETY: `text` handles null and expects a NUL-terminated C string when non-null.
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
        // SAFETY: `out` is checked non-null above.
        unsafe { *out = k };
        SUCCESS
    };
    update_modification(_h: usize, o: *const abi::PtrOptions, out: *mut usize) -> i32 => {
        if out.is_null() { return INVALID_PARAMETERS; }
        // SAFETY: `out` is checked non-null above.
        unsafe { *out = 0 };
        // SAFETY: `ptr_text` checks `o` for null before reading `Value`.
        let Some(name) = (unsafe { ptr_text(o) }) else { return INVALID_PARAMETERS; };
        let Some(l) = session_id(&name).and_then(|id| lan()?.lobby(&id)) else { return NOT_FOUND; };
        let m = Box::new(ModObj { name, creating: false, edited: l, presence: false });
        let k = handle_key(&*m);
        super::lock_sdk(&H, "eos.sessions.h").mods.insert(k, m);
        // SAFETY: `out` is checked non-null above.
        unsafe { *out = k };
        SUCCESS
    };
    mod_set_bucket(h: usize, o: *const abi::PtrOptions) -> i32 => {
        // SAFETY: `ptr_text` checks `o` for null before reading `Value`.
        let Some(b) = (unsafe { ptr_text(o) }) else { return INVALID_PARAMETERS; };
        with_mod(h, |m| { m.edited.bucket = b; SUCCESS })
    };
    mod_set_host(h: usize, o: *const abi::PtrOptions) -> i32 => {
        // SAFETY: `ptr_text` checks `o` for null before reading `Value`.
        let Some(a) = (unsafe { ptr_text(o) }) else { return INVALID_PARAMETERS; };
        with_mod(h, |m| { set_hidden(&mut m.edited, KEY_HOST, a); SUCCESS })
    };
    mod_set_permission(h: usize, o: *const abi::I32Options) -> i32 => {
        if o.is_null() { return INVALID_PARAMETERS; }
        // SAFETY: `o` is checked non-null above.
        let Some(p) = u8::try_from(unsafe { (*o).Value }).ok().and_then(Permission::from_u8) else {
            return INVALID_PARAMETERS;
        };
        with_mod(h, |m| { m.edited.permission = p; SUCCESS })
    };
    mod_set_jip(h: usize, o: *const abi::I32Options) -> i32 => {
        if o.is_null() { return INVALID_PARAMETERS; }
        // SAFETY: `o` is checked non-null above.
        let allow = unsafe { (*o).Value } != 0;
        with_mod(h, |m| { set_hidden(&mut m.edited, KEY_JIP, (allow as u8).to_string()); SUCCESS })
    };
    mod_set_max(h: usize, o: *const abi::U32Options) -> i32 => {
        if o.is_null() { return INVALID_PARAMETERS; }
        // SAFETY: `o` is checked non-null above.
        let n = unsafe { (*o).Value };
        with_mod(h, |m| { m.edited.max_members = n.max(1); SUCCESS })
    };
    mod_set_invites(h: usize, o: *const abi::I32Options) -> i32 => {
        if o.is_null() { return INVALID_PARAMETERS; }
        // SAFETY: `o` is checked non-null above.
        let allow = unsafe { (*o).Value } != 0;
        with_mod(h, |m| { m.edited.allow_invites = allow; SUCCESS })
    };
    mod_ignore(h: usize, _o: usize) -> i32 => with_mod(h, |_| SUCCESS);
    mod_add_attribute(h: usize, o: *const abi::AddAttributeOptions) -> i32 => {
        // Sessions advertise with 1 and keep private with 0: the lobby's visibility the other way round.
        let Some(a) = (!o.is_null())
            // SAFETY: `o` is checked non-null above before reading `Visibility` and `Attribute`.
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
        // SAFETY: `o` is checked non-null before reading `Key` as an optional C string.
        let Some(k) = (!o.is_null()).then(|| unsafe { text((*o).Key) }).flatten().filter(|k| !is_hidden(k)) else {
            return INVALID_PARAMETERS;
        };
        with_mod(h, |m| { peerparty_core::remove_attr(&mut m.edited.attrs, &k); SUCCESS })
    };
    update_session(_h: usize, o: *const abi::PtrOptions, cd: usize, cb: usize) => {
        let m = (!o.is_null())
            .then(|| {
                let h = super::lock_sdk(&H, "eos.sessions.h");
                // SAFETY: `o` is checked non-null above.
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
                // SAFETY: `cb` is the game-supplied EOS completion callback for `update_session`.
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
        // SAFETY: `ptr_text` checks `o` for null before reading `Value`.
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
        // SAFETY: `o` is checked non-null above; v1 fields exist in all versions of `JoinOptions`.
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
            // SAFETY: `api_version >= 2` guarantees `bPresenceEnabled` is in bounds.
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
    // SAFETY: `ptr_text` checks `o` for null before reading `Value`.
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
    // SAFETY: `read_unaligned_vec` bounds-checks count and handles null `o.Players`.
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
        // SAFETY: `cb` is the game-supplied EOS completion callback accepting `*const RegisterInfo`.
        unsafe { call(cb, &info) };
    });
}

fn change_registration(o: *const PlayersOptions, cd: usize, cb: usize, add: bool) {
    if o.is_null() {
        return players_done(cb, cd, INVALID_PARAMETERS, Vec::new());
    }
    // SAFETY: `o` is checked non-null above.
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

#[cfg(test)]
#[path = "sessions_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "sessions_tests_extra.rs"]
mod tests_extra;
