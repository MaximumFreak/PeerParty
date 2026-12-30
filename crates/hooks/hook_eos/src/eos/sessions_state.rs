//! Shared EOS Sessions constants, C ABI structs, handle store, and leaf helpers.

#![expect(
    non_snake_case,
    reason = "EOS C ABI struct/field names match the official SDK headers"
)]

use std::collections::{HashMap, HashSet};
use std::ffi::c_char;
use std::sync::LazyLock;

use peerparty_core::sync::traced::Mutex;
use peerparty_core::{Attr, Lobby, LobbyError, Value};

use crate::eos::abi::{self, result::*};
use crate::eos::ids::text;
use crate::eos::shared_handles::{InviteQueue, SearchStore};
use crate::eos::{call, lan, later};

pub(in crate::eos) const NS: &str = "eos.session";
const HIDDEN: &str = "peerparty:";
pub(super) const KEY_HOST: &str = "peerparty:host";
pub(super) const KEY_JIP: &str = "peerparty:joininprogress";
pub(super) const KEY_STATE: &str = "peerparty:state";
pub(super) const KEY_REGISTERED: &str = "peerparty:registered";

pub(super) const SESSION_ALREADY_EXISTS: i32 = 5003;
pub(super) const SESSION_INVALID: i32 = 5005;
pub(super) const SESSION_TOO_MANY_PLAYERS: i32 = 5001;
pub(super) const SESSION_NOT_ALLOWED: i32 = 5018;

// EOS_EOnlineSessionState
pub(super) const STATE_PENDING: i32 = 2;
pub(super) const STATE_IN_PROGRESS: i32 = 4;
pub(super) const STATE_ENDED: i32 = 6;

#[repr(C)]
pub(super) struct CreateOptions {
    pub(super) ApiVersion: i32,
    pub(super) SessionName: *const c_char,
    pub(super) BucketId: *const c_char,
    pub(super) MaxPlayers: u32,
    pub(super) LocalUserId: usize,
    pub(super) bPresenceEnabled: i32,
    pub(super) SessionId: *const c_char,
}

#[repr(C)]
pub(super) struct JoinOptions {
    pub(super) ApiVersion: i32,
    pub(super) SessionName: *const c_char,
    pub(super) SessionHandle: usize,
    pub(super) LocalUserId: usize,
    pub(super) bPresenceEnabled: i32,
}

#[repr(C)]
pub(super) struct PlayersOptions {
    pub(super) ApiVersion: i32,
    pub(super) SessionName: *const c_char,
    pub(super) Players: *const usize,
    pub(super) Count: u32,
}

#[repr(C)]
pub(super) struct SendInviteOptions {
    pub(super) ApiVersion: i32,
    pub(super) SessionName: *const c_char,
    pub(super) LocalUserId: usize,
    pub(super) TargetUserId: usize,
}

#[repr(C)]
pub(super) struct RejectInviteOptions {
    pub(super) ApiVersion: i32,
    pub(super) LocalUserId: usize,
    pub(super) InviteId: *const c_char,
}

#[repr(C)]
pub(super) struct NameAndUser {
    pub(super) ApiVersion: i32,
    pub(super) SessionName: *const c_char,
    pub(super) TargetUserId: usize,
}

#[repr(C)]
pub(super) struct RemoveParameterOptions {
    pub(super) ApiVersion: i32,
    pub(super) Key: *const c_char,
    pub(super) ComparisonOp: i32,
}

#[repr(C)]
pub(super) struct UpdateInfo {
    pub(super) ResultCode: i32,
    pub(super) ClientData: usize,
    pub(super) SessionName: *const c_char,
    pub(super) SessionId: *const c_char,
}

#[repr(C)]
pub(super) struct RegisterInfo {
    pub(super) ResultCode: i32,
    pub(super) ClientData: usize,
    pub(super) Players: *const usize,
    pub(super) Count: u32,
    pub(super) Sanctioned: *const usize,
    pub(super) SanctionedCount: u32,
}

#[repr(C)]
pub(super) struct Settings {
    pub(super) ApiVersion: i32,
    pub(super) BucketId: *const c_char,
    pub(super) NumPublicConnections: u32,
    pub(super) bAllowJoinInProgress: i32,
    pub(super) PermissionLevel: i32,
    pub(super) bInvitesAllowed: i32,
    pub(super) bSanctionsEnabled: i32,
    pub(super) AllowedPlatformIds: *const u32,
    pub(super) AllowedPlatformIdsCount: u32,
}

#[repr(C)]
pub(super) struct DetailsInfo {
    pub(super) ApiVersion: i32,
    pub(super) SessionId: *const c_char,
    pub(super) HostAddress: *const c_char,
    pub(super) NumOpenPublicConnections: u32,
    pub(super) Settings: *const Settings,
    pub(super) OwnerUserId: usize,
    pub(super) OwnerServerClientId: *const c_char,
}

#[repr(C)]
pub(super) struct ActiveInfo {
    pub(super) ApiVersion: i32,
    pub(super) SessionName: *const c_char,
    pub(super) LocalUserId: usize,
    pub(super) State: i32,
    pub(super) SessionDetails: *const DetailsInfo,
}

#[repr(C)]
pub(super) struct InviteReceivedInfo {
    pub(super) ClientData: usize,
    pub(super) LocalUserId: usize,
    pub(super) TargetUserId: usize,
    pub(super) InviteId: *const c_char,
}

#[repr(C)]
pub(super) struct InviteAcceptedInfo {
    pub(super) ClientData: usize,
    pub(super) SessionId: *const c_char,
    pub(super) LocalUserId: usize,
    pub(super) TargetUserId: usize,
    pub(super) InviteId: *const c_char,
}

#[repr(C)]
pub(super) struct JoinAcceptedInfo {
    pub(super) ClientData: usize,
    pub(super) LocalUserId: usize,
    pub(super) UiEventId: u64,
}

pub(super) struct Session {
    pub(super) id: String,
    pub(super) presence: bool,
}

pub(super) struct ModObj {
    pub(super) name: String,
    pub(super) creating: bool,
    pub(super) edited: Lobby,
    pub(super) presence: bool,
}

pub(super) struct PendingJoin {
    pub(super) name: String,
    pub(super) presence: bool,
    pub(super) cb: usize,
    pub(super) cd: usize,
}

#[derive(Default)]
pub(super) struct Handles {
    /// Our sessions by local name.
    pub(super) sessions: HashMap<String, Session>,
    /// Every core id known to be a session, ours or seen.
    pub(super) ids: HashSet<String>,
    pub(super) ids_order: std::collections::VecDeque<String>,
    pub(super) mods: HashMap<usize, Box<ModObj>>,
    pub(super) mods_order: std::collections::VecDeque<usize>,
    pub(super) search: SearchStore<bool>,
    pub(super) details: HashMap<usize, Box<Lobby>>,
    pub(super) details_order: std::collections::VecDeque<usize>,
    // Box keeps the String's heap address stable for the FFI handle key.
    #[expect(
        clippy::box_collection,
        reason = "Box keeps the String heap address stable for the FFI handle key"
    )]
    pub(super) actives: HashMap<usize, Box<String>>,
    pub(super) actives_order: std::collections::VecDeque<usize>,
    /// core id -> waiters for a join in flight.
    pub(super) joins: HashMap<String, Vec<PendingJoin>>,
    pub(super) joins_order: std::collections::VecDeque<String>,
    /// Join answers received from the LAN and waiting out JOIN_LATENCY before firing,
    /// keyed by a monotonic token so DestroySession or MemberStatus::Closed can still
    /// cancel them instead of letting a stale timer fire SUCCESS.
    pub(super) next_delivery: u64,
    pub(super) delivering: HashMap<u64, (String, Vec<PendingJoin>)>,
    pub(super) invites: InviteQueue,
    /// Registered players of sessions we joined, as we registered them.
    pub(super) registered: HashMap<String, Vec<peerparty_core::PeerId>>,
}

pub(super) const MAX_SESSION_IDS: usize = 512;

impl Handles {
    pub(super) fn record_invite(
        &mut self,
        lobby: Lobby,
        from: peerparty_core::PeerId,
    ) -> (String, u64) {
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

pub(super) static H: LazyLock<Mutex<Handles>> =
    LazyLock::new(|| Mutex::new("eos.sessions.h", Default::default()));

/// Whether a core lobby id is a session's.
pub(in crate::eos) fn is_session(id: &str) -> bool {
    crate::eos::lock_sdk(&H, "eos.sessions.h").ids.contains(id)
}

/// The presence-enabled session we're in, for invites.
pub(in crate::eos) fn current() -> Option<Lobby> {
    let id = {
        let h = crate::eos::lock_sdk(&H, "eos.sessions.h");
        let s = h
            .sessions
            .values()
            .find(|s| s.presence)
            .or_else(|| h.sessions.values().next())?;
        s.id.clone()
    };
    lan()?.lobby(&id)
}

pub(super) fn name_of(p: *const c_char) -> Option<String> {
    // SAFETY: `ids::text` handles null and expects a NUL-terminated C string when non-null.
    unsafe { text(p) }.filter(|s| !s.is_empty())
}

/// Reads `(*o).Value` as a non-empty C string when `o` is non-null.
///
/// # Safety
/// If `o` is non-null, it must point to a valid `abi::PtrOptions` whose `Value` is null
/// or a valid NUL-terminated C string pointer.
pub(super) unsafe fn ptr_text(o: *const abi::PtrOptions) -> Option<String> {
    if o.is_null() {
        return None;
    }
    // SAFETY: `o` is checked non-null above; caller guarantees valid `PtrOptions`.
    name_of(unsafe { (*o).Value } as *const c_char)
}

pub(super) fn session_id(name: &str) -> Option<String> {
    crate::eos::lock_sdk(&H, "eos.sessions.h")
        .sessions
        .get(name)
        .map(|s| s.id.clone())
}

/// PeerParty's own attributes, in any case (EOS attribute keys ignore case, so a game's
/// "PEERPARTY:..." would otherwise pass as one of ours, or ours as the game's).
pub(super) fn is_hidden(key: &str) -> bool {
    key.as_bytes()
        .get(..HIDDEN.len())
        .is_some_and(|p| p.eq_ignore_ascii_case(HIDDEN.as_bytes()))
}

pub(super) fn hidden(l: &Lobby, key: &str) -> Option<String> {
    l.attrs
        .iter()
        .find(|a| a.key == key)
        .map(|a| a.value.text())
}

pub(super) fn set_hidden(l: &mut Lobby, key: &str, value: String) {
    peerparty_core::set_attr(
        &mut l.attrs,
        Attr {
            key: key.into(),
            value: Value::Str(value),
            public: true,
        },
    );
}

pub(super) fn registered(l: &Lobby) -> Vec<peerparty_core::PeerId> {
    hidden(l, KEY_REGISTERED)
        .unwrap_or_default()
        .split(',')
        .filter_map(peerparty_core::PeerId::from_hex)
        .collect()
}

pub(super) fn set_registered(l: &mut Lobby, players: &[peerparty_core::PeerId]) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut v = String::with_capacity(players.len().saturating_mul(33));
    for (i, p) in players.iter().enumerate() {
        if i > 0 {
            v.push(',');
        }
        for b in p.0 {
            if let (Some(&hi), Some(&lo)) =
                (HEX.get(usize::from(b >> 4)), HEX.get(usize::from(b & 0x0f)))
            {
                v.push(hi as char);
                v.push(lo as char);
            }
        }
    }
    set_hidden(l, KEY_REGISTERED, v);
}

pub(super) fn state(l: &Lobby) -> i32 {
    hidden(l, KEY_STATE)
        .and_then(|v| v.parse().ok())
        .unwrap_or(STATE_PENDING)
}

pub(super) fn lobby_error(e: LobbyError) -> i32 {
    match e {
        LobbyError::NotFound | LobbyError::NotMember | LobbyError::OwnerUnknown => NOT_FOUND,
        LobbyError::AlreadyIn => SESSION_ALREADY_EXISTS,
        LobbyError::NotOwner => SESSION_NOT_ALLOWED,
    }
}

pub(super) fn done(cb: usize, cd: usize, result: i32) {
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
pub(super) fn preserve_live_session_attrs(edited: &mut Lobby, live: &Lobby) {
    for key in [KEY_STATE, KEY_REGISTERED] {
        if let Some(v) = hidden(live, key) {
            set_hidden(edited, key, v);
        } else {
            peerparty_core::remove_attr(&mut edited.attrs, key);
        }
    }
}

/// Applies an edit to a session we host.
pub(super) fn edit_hosted(name: &str, f: impl FnOnce(&mut Lobby)) -> Result<(), i32> {
    let id = session_id(name).ok_or(NOT_FOUND)?;
    let lan = lan().ok_or(NO_CONNECTION)?;
    let mut l = lan.lobby(&id).ok_or(NOT_FOUND)?;
    if !lan.is_owner(&id) {
        return Err(SESSION_NOT_ALLOWED);
    }
    f(&mut l);
    lan.update(&id, Some(&l), &[], &[]).map_err(lobby_error)
}

pub(super) fn with_mod(h: usize, f: impl FnOnce(&mut ModObj) -> i32) -> i32 {
    match crate::eos::lock_sdk(&H, "eos.sessions.h").mods.get_mut(&h) {
        Some(m) => f(m),
        None => INVALID_PARAMETERS,
    }
}
