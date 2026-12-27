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
use std::ffi::c_char;
use std::sync::LazyLock;

use peerparty_core::{Attr, Lobby, LobbyError, Value};

use super::abi::{self, result::*};
#[cfg(test)]
use super::ids;
use super::ids::text;
#[cfg(test)]
use super::shared_handles::handle_key;
use super::shared_handles::{InviteQueue, SearchStore};
use super::{call, lan, later, trace};

mod lifecycle;
#[path = "sessions_query_events.rs"]
mod query_events;

#[cfg(test)]
use lifecycle::{players, players_done};

use lifecycle::{
    create_modification, destroy_session, end_session, join_session, mod_add_attribute, mod_ignore,
    mod_remove_attribute, mod_set_bucket, mod_set_host, mod_set_invites, mod_set_jip, mod_set_max,
    mod_set_permission, register_players, start_session, unregister_players, update_modification,
    update_session,
};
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

#[expect(non_snake_case, reason = "EOS C ABI struct fields")]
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

#[expect(non_snake_case, reason = "EOS C ABI struct fields")]
#[repr(C)]
struct JoinOptions {
    ApiVersion: i32,
    SessionName: *const c_char,
    SessionHandle: usize,
    LocalUserId: usize,
    bPresenceEnabled: i32,
}

#[expect(non_snake_case, reason = "EOS C ABI struct fields")]
#[repr(C)]
struct PlayersOptions {
    ApiVersion: i32,
    SessionName: *const c_char,
    Players: *const usize,
    Count: u32,
}

#[expect(non_snake_case, reason = "EOS C ABI struct fields")]
#[repr(C)]
struct SendInviteOptions {
    ApiVersion: i32,
    SessionName: *const c_char,
    LocalUserId: usize,
    TargetUserId: usize,
}

#[expect(non_snake_case, reason = "EOS C ABI struct fields")]
#[repr(C)]
struct RejectInviteOptions {
    ApiVersion: i32,
    LocalUserId: usize,
    InviteId: *const c_char,
}

#[expect(non_snake_case, reason = "EOS C ABI struct fields")]
#[repr(C)]
struct NameAndUser {
    ApiVersion: i32,
    SessionName: *const c_char,
    TargetUserId: usize,
}

#[expect(non_snake_case, reason = "EOS C ABI struct fields")]
#[repr(C)]
struct RemoveParameterOptions {
    ApiVersion: i32,
    Key: *const c_char,
    ComparisonOp: i32,
}

#[expect(non_snake_case, reason = "EOS C ABI struct fields")]
#[repr(C)]
struct UpdateInfo {
    ResultCode: i32,
    ClientData: usize,
    SessionName: *const c_char,
    SessionId: *const c_char,
}

#[expect(non_snake_case, reason = "EOS C ABI struct fields")]
#[repr(C)]
struct RegisterInfo {
    ResultCode: i32,
    ClientData: usize,
    Players: *const usize,
    Count: u32,
    Sanctioned: *const usize,
    SanctionedCount: u32,
}

#[expect(non_snake_case, reason = "EOS C ABI struct fields")]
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

#[expect(non_snake_case, reason = "EOS C ABI struct fields")]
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

#[expect(non_snake_case, reason = "EOS C ABI struct fields")]
#[repr(C)]
struct ActiveInfo {
    ApiVersion: i32,
    SessionName: *const c_char,
    LocalUserId: usize,
    State: i32,
    SessionDetails: *const DetailsInfo,
}

#[expect(non_snake_case, reason = "EOS C ABI struct fields")]
#[repr(C)]
struct InviteReceivedInfo {
    ClientData: usize,
    LocalUserId: usize,
    TargetUserId: usize,
    InviteId: *const c_char,
}

#[expect(non_snake_case, reason = "EOS C ABI struct fields")]
#[repr(C)]
struct InviteAcceptedInfo {
    ClientData: usize,
    SessionId: *const c_char,
    LocalUserId: usize,
    TargetUserId: usize,
    InviteId: *const c_char,
}

#[expect(non_snake_case, reason = "EOS C ABI struct fields")]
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
    ids_order: std::collections::VecDeque<String>,
    mods: HashMap<usize, Box<ModObj>>,
    mods_order: std::collections::VecDeque<usize>,
    search: SearchStore<bool>,
    details: HashMap<usize, Box<Lobby>>,
    details_order: std::collections::VecDeque<usize>,
    // Box keeps the String's heap address stable for the FFI handle key.
    #[expect(
        clippy::box_collection,
        reason = "Box keeps the String heap address stable for the FFI handle key"
    )]
    actives: HashMap<usize, Box<String>>,
    actives_order: std::collections::VecDeque<usize>,
    /// core id -> waiters for a join in flight.
    joins: HashMap<String, Vec<PendingJoin>>,
    joins_order: std::collections::VecDeque<String>,
    /// Join answers received from the LAN and waiting out JOIN_LATENCY before firing,
    /// keyed by a monotonic token so DestroySession or MemberStatus::Closed can still
    /// cancel them instead of letting a stale timer fire SUCCESS.
    next_delivery: u64,
    delivering: HashMap<u64, (String, Vec<PendingJoin>)>,
    invites: InviteQueue,
    /// Registered players of sessions we joined, as we registered them.
    registered: HashMap<String, Vec<peerparty_core::PeerId>>,
}

pub(super) const MAX_SESSION_IDS: usize = 512;

impl Handles {
    fn record_invite(&mut self, lobby: Lobby, from: peerparty_core::PeerId) -> (String, u64) {
        crate::eos::shared_handles::fifo_insert_set(
            &mut self.ids,
            &mut self.ids_order,
            lobby.id.clone(),
            MAX_SESSION_IDS,
        );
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
        .map(peerparty_core::PeerId::hex)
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

#[cfg(test)]
#[path = "sessions_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "sessions_tests_extra.rs"]
mod tests_extra;
