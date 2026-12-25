use super::events::*;
use super::lobby::*;
use super::search::pump_tickets;
use super::*;
use crate::playfab::{pf_exports, pf_getter, pf_stubs};

mod getters;
mod ops;

use getters::*;
use ops::*;
pub(super) use ops::{mp_start_listening_with_entity_handle, mp_stop_listening_with_entity_handle};

// ---- the exports ----

pf_exports! {
    prefix: "PF";
    "PFMultiplayerInitialize" => mp_initialize,
    "PFMultiplayerUninitialize" => mp_uninitialize,
    "PFMultiplayerGetErrorMessage" => mp_error_message,
    "PFMultiplayerSetEntityToken" => mp_set_entity_token,
    "PFMultiplayerSetMemoryCallbacks" | "PFMultiplayerSetThreadAffinityMask" => ok2,
    "PFMultiplayerStartProcessingLobbyStateChanges" => mp_start_lobby,
    "PFMultiplayerFinishProcessingLobbyStateChanges" => mp_finish_lobby,
    "PFMultiplayerStartProcessingMatchmakingStateChanges" => mp_start_tickets,
    "PFMultiplayerFinishProcessingMatchmakingStateChanges" => mp_finish_tickets,
    "PFMultiplayerCreateAndJoinLobby" => mp_create_and_join,
    "PFMultiplayerCreateAndJoinLobbyWithEntityHandle" => mp_create_and_join_with_entity_handle,
    "PFMultiplayerJoinLobby" => mp_join,
    "PFMultiplayerJoinLobbyWithEntityHandle" => mp_join_with_entity_handle,
    "PFMultiplayerJoinArrangedLobby" => mp_join_arranged,
    "PFMultiplayerJoinArrangedLobbyWithEntityHandle" => mp_join_arranged_with_entity_handle,
    "PFMultiplayerConnectToLobby" => mp_connect_to_lobby,
    "PFMultiplayerConnectToLobbyWithEntityHandle" => mp_connect_to_lobby_with_entity_handle,
    "PFMultiplayerFindLobbies" => mp_find_lobbies,
    "PFMultiplayerFindLobbiesWithEntityHandle" => mp_find_lobbies_with_entity_handle,
    "PFMultiplayerStartListeningForLobbyInvites" => mp_start_listening,
    "PFMultiplayerStartListeningForLobbyInvitesWithEntityHandle" => mp_start_listening_with_entity_handle,
    "PFMultiplayerStopListeningForLobbyInvites" => mp_stop_listening,
    "PFMultiplayerStopListeningForLobbyInvitesWithEntityHandle" => mp_stop_listening_with_entity_handle,
    "PFMultiplayerGetLobbyInviteListenerStatus" => mp_listener_status,
    "PFMultiplayerGetLobbyInviteListenerStatusWithEntityHandle" => mp_listener_status_with_entity_handle,
    "PFMultiplayerCreateMatchmakingTicket" => mp_create_ticket,
    "PFMultiplayerCreateMatchmakingTicketWithEntityHandles" => mp_create_ticket_with_entity_handles,
    "PFMultiplayerJoinMatchmakingTicketFromId" => mp_join_ticket_from_id,
    "PFMultiplayerJoinMatchmakingTicketFromIdWithEntityHandles" => mp_join_ticket_from_id_with_entity_handles,
    "PFMultiplayerDestroyMatchmakingTicket" => mp_destroy_ticket,
    "PFMatchmakingTicketGetStatus" => ticket_status,
    "PFMatchmakingTicketCancel" => ticket_cancel,
    "PFMatchmakingTicketGetTicketId" => ticket_id,
    "PFMatchmakingTicketGetMatch" => ticket_match,
    "PFLobbyGetLobbyId" => lobby_id,
    "PFLobbyGetConnectionString" => lobby_connection,
    "PFLobbyGetMaxMemberCount" => lobby_max_members,
    "PFLobbyGetOwner" => lobby_owner,
    "PFLobbyGetOwnerMigrationPolicy" => lobby_migration,
    "PFLobbyGetAccessPolicy" => lobby_access,
    "PFLobbyGetMembershipLock" => lobby_lock,
    "PFLobbyGetMembers" => lobby_members,
    "PFLobbyGetSearchPropertyKeys" => lobby_search_keys,
    "PFLobbyGetSearchProperty" => lobby_search_property,
    "PFLobbyGetLobbyPropertyKeys" => lobby_property_keys,
    "PFLobbyGetLobbyProperty" => lobby_property,
    "PFLobbyGetMemberPropertyKeys" => lobby_member_keys,
    "PFLobbyGetMemberProperty" => lobby_member_property,
    "PFLobbyGetMemberConnectionStatus" => lobby_member_connection,
    "PFLobbyGetRestrictInvitesToLobbyOwner" => zero_byte_out,
    "PFLobbyGetServer" => null_out,
    "PFLobbyGetServerPropertyKeys" => no_items,
    "PFLobbyGetServerProperty" => no_property,
    "PFLobbyGetServerConnectionStatus" => zero_out,
    "PFLobbyAddMember" => lobby_add_member,
    "PFLobbyAddMemberWithEntityHandle" => lobby_add_member_with_entity_handle,
    "PFLobbyLeave" => lobby_leave,
    "PFLobbyLeaveWithEntityHandle" => lobby_leave_with_entity_handle,
    "PFLobbyPostUpdate" => lobby_post_update,
    "PFLobbyPostUpdateWithEntityHandle" => lobby_post_update_with_entity_handle,
    "PFLobbyForceRemoveMember" => lobby_force_remove,
    "PFLobbySendInvite" => lobby_send_invite,
    "PFLobbySendInviteWithEntityHandle" => lobby_send_invite_with_entity_handle;
    fallback |name| => {
        note(name);
        unsupported as *const () as usize
    }
}

pub(super) static NOTED: LazyLock<Mutex<HashSet<String>>> =
    LazyLock::new(|| Mutex::new("playfab.mp.noted", HashSet::new()));

pub(super) fn note(name: &str) {
    if crate::sys::lock(&NOTED).insert(name.to_string()) {
        crate::log::gap(
            "pfmp",
            &format!("{name} (not carried on the LAN, reports E_NOTIMPL)"),
        );
    }
}

pf_stubs!(ret: i32, ok: S_OK, unsupported: E_NOTIMPL, state: STATE);

pf_getter! {
    /// # Safety
    ///
    /// `out`, if non-null, must point to writable storage for a `usize`.
    pub(super) null_out(_0: usize, out: *mut usize) -> i32 => {
        // SAFETY: `put` checks for null; caller guarantees writable storage when non-null.
        unsafe { put(out, 0) };
        S_OK
    };
    /// # Safety
    ///
    /// `out`, if non-null, must point to writable storage for a `u32`.
    pub(super) zero_out(_0: usize, out: *mut u32) -> i32 => {
        // SAFETY: `put` checks for null; caller guarantees writable storage when non-null.
        unsafe { put(out, 0) };
        S_OK
    };
    /// # Safety
    ///
    /// `out`, if non-null, must point to writable storage for a `u8`.
    pub(super) zero_byte_out(_0: usize, out: *mut u8) -> i32 => {
        // SAFETY: `put` checks for null; caller guarantees writable storage when non-null.
        unsafe { put(out, 0) };
        S_OK
    };
    /// # Safety
    ///
    /// `value`, if non-null, must point to writable storage for a `usize`.
    pub(super) no_property(_0: usize, _1: *const c_char, value: *mut usize) -> i32 => {
        // SAFETY: `put` checks for null; caller guarantees writable storage when non-null.
        unsafe { put(value, 0) };
        S_OK
    };
    /// # Safety
    ///
    /// `entity`, if non-null, must point to a readable `EntityKey` with valid UTF-8 string pointers.
    pub(super) mp_set_entity_token(_0: usize, entity: *const EntityKey, _token: *const c_char) -> i32 => {
        // SAFETY: Caller guarantees `entity` is null or a readable `EntityKey`.
        let who = unsafe { entity_in(entity) };
        trace("PFMultiplayerSetEntityToken", || format!("{who:?}"));
        S_OK
    };
    /// # Safety
    ///
    /// `entity`, if non-null, must point to a readable `EntityKey`; `out`, if non-null, must
    /// point to writable storage for a `u32`.
    pub(super) mp_listener_status(_0: usize, entity: *const EntityKey, out: *mut u32) -> i32 => {
        // SAFETY: Caller guarantees `entity` is null or a readable `EntityKey`.
        let Some(entity) = (unsafe { entity_in(entity) }) else { return E_INVALIDARG };
        let listening = crate::playfab::lock_sdk(&STATE, "playfab.mp.state").listening.contains(&entity);
        // SAFETY: `put` checks for null; caller guarantees writable storage when non-null.
        unsafe { put(out, u32::from(listening)) };
        S_OK
    };
    /// # Safety
    ///
    /// `out`, if non-null, must point to writable storage for a `u32`.
    pub(super) mp_listener_status_with_entity_handle(_0: usize, entity: usize, out: *mut u32) -> i32 => {
        let Some(entity) = crate::playfab::resolve_entity_handle(entity) else { return E_INVALIDARG };
        let listening = crate::playfab::lock_sdk(&STATE, "playfab.mp.state").listening.contains(&entity);
        // SAFETY: `put` checks for null; caller guarantees writable storage when non-null.
        unsafe { put(out, u32::from(listening)) };
        S_OK
    };
    /// # Safety
    ///
    /// `out`, if non-null, must point to writable storage for a `u32`.
    pub(super) ticket_status(ticket: usize, out: *mut u32) -> i32 => {
        let s = crate::playfab::lock_sdk(&STATE, "playfab.mp.state");
        let Some(t) = s.tickets.get(&ticket) else { return E_INVALIDARG };
        // SAFETY: `put` checks for null; caller guarantees writable storage when non-null.
        unsafe { put(out, t.status) };
        S_OK
    };
    /// # Safety
    ///
    /// `out`, if non-null, must point to writable storage for a `usize`.
    pub(super) ticket_id(ticket: usize, out: *mut usize) -> i32 => {
        let s = crate::playfab::lock_sdk(&STATE, "playfab.mp.state");
        let Some(t) = s.tickets.get(&ticket) else { return E_INVALIDARG };
        // SAFETY: `put` checks for null; caller guarantees writable storage when non-null.
        unsafe { put(out, t.id_c.as_ptr() as usize) };
        S_OK
    };
    /// # Safety
    ///
    /// `out`, if non-null, must point to writable storage for a `usize`.
    pub(super) ticket_match(ticket: usize, out: *mut usize) -> i32 => {
        let s = crate::playfab::lock_sdk(&STATE, "playfab.mp.state");
        let Some(t) = s.tickets.get(&ticket) else { return E_INVALIDARG };
        let Some(d) = &t.details else { return E_INVALIDARG };
        // SAFETY: `put` checks for null; caller guarantees writable storage when non-null.
        unsafe { put(out, &d.details as *const MatchDetails as usize) };
        S_OK
    };
}

crate::sys::ffi::ffi_fn! {
    /// # Safety
    ///
    /// `out`, if non-null, must point to writable storage for a `usize`; `first` must be a
    /// valid title ID C string or initialization config pointer matching the SDK version.
    pub(super) unsafe extern "system" fn mp_initialize(first: usize, out: *mut usize) -> i32 {
        if out.is_null() {
            return E_POINTER;
        }
        if first == 0 {
            return E_INVALIDARG;
        }
        let unified = UNIFIED.load(Ordering::Relaxed);
        let title = crate::playfab::read_init_title(first, unified);
        {
            let mut s = crate::playfab::lock_sdk(&STATE, "playfab.mp.state");
            s.initialized = true;
        }
        net::subscribe(Front::PfLobby);
        // SAFETY: `out` was checked non-null; caller guarantees writable storage for `usize`.
        unsafe { put(out, MP_HANDLE) };
        let lan = net::lan().is_some();
        log!("pfmp-lan PFMultiplayerInitialize title={title} unified={unified} lan={lan}");
        S_OK
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) extern "system" fn mp_uninitialize(_0: usize) -> i32 {
        let cancel_ids: Vec<String> = {
            let mut s = crate::playfab::lock_sdk(&STATE, "playfab.mp.state");
            if let Some(lan) = net::lan() {
                for l in s.lobbies.values() {
                    if !matches!(l.phase, Phase::Gone) {
                        let _ = lan.leave(&l.id);
                    }
                }
            }
            let ids = s
                .tickets
                .values()
                .filter(|t| !t.done)
                .map(|t| t.id.clone())
                .collect();
            *s = State::default();
            ids
        };
        for id in cancel_ids {
            api::cancel_ticket(&id);
        }
        *crate::sys::lock(&JOINED) = None;
        log!("pfmp-lan PFMultiplayerUninitialize");
        S_OK
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) extern "system" fn mp_error_message(err: i32) -> *const c_char {
        let msg: &'static std::ffi::CStr = match err {
            S_OK => c"Success",
            E_NOTIMPL => c"Not carried on PeerParty's LAN (game-server lobbies and party tickets)",
            E_ABORT => c"The matchmaking ticket was canceled",
            E_TIMEOUT => c"Matchmaking timed out: no other player on the LAN matched",
            E_ACCESSDENIED => c"Only the lobby's owner can do that",
            E_LOBBY_NOT_FOUND => c"The lobby wasn't found on the LAN",
            E_LOBBY_FULL => c"The lobby is full",
            E_INVALIDARG => c"Invalid argument",
            _ => c"The operation failed",
        };
        msg.as_ptr()
    }
}

pub(super) static TICKS: AtomicUsize = AtomicUsize::new(0);

crate::sys::ffi::ffi_fn! {
    /// # Safety
    ///
    /// `count` and `changes`, if non-null, must point to writable storage for `u32` and `usize`.
    pub(super) unsafe extern "system" fn mp_start_lobby(_0: usize, count: *mut u32, changes: *mut usize) -> i32 {
        let _ = std::panic::catch_unwind(|| {
            if net::lan().is_some() && TICKS.fetch_add(1, Ordering::Relaxed).is_multiple_of(256) {
                crate::swap::patch_imports();
            }
        });
        let mut s = crate::playfab::lock_sdk(&STATE, "playfab.mp.state");
        s.retired.clear();
        pump(&mut s);
        let (n, p) = s.lobby_changes.start();
        if n > 0 {
            let kinds = s.lobby_changes.kinds();
            trace("lobby state changes", || format!("{kinds:?}"));
        } else {
            for h in s.lobby_changes.finish() {
                if let Some(l) = s.lobbies.remove(&h) {
                    s.retired.push(l.view);
                }
                s.contexts.remove(&h);
            }
        }
        // SAFETY: `put` checks for null; caller guarantees writable storage when non-null.
        unsafe {
            put(count, n);
            put(changes, p);
        }
        S_OK
    }
}

crate::sys::ffi::ffi_fn! {
    /// # Safety
    ///
    /// `count` and `changes`, if non-null, must point to writable storage for `u32` and `usize`.
    pub(super) unsafe extern "system" fn mp_start_tickets(_0: usize, count: *mut u32, changes: *mut usize) -> i32 {
        let mut s = crate::playfab::lock_sdk(&STATE, "playfab.mp.state");
        pump_tickets(&mut s);
        let (n, p) = s.ticket_changes.start();
        if n > 0 {
            let kinds = s.ticket_changes.kinds();
            trace("matchmaking state changes", || format!("{kinds:?}"));
        } else {
            for h in s.ticket_changes.finish() {
                s.tickets.remove(&h);
                s.contexts.remove(&h);
            }
        }
        // SAFETY: `put` checks for null; caller guarantees writable storage when non-null.
        unsafe {
            put(count, n);
            put(changes, p);
        }
        S_OK
    }
}

pf_getter! {
    safe;
    pub(super) mp_finish_lobby(_0: usize, _1: u32, _2: usize) -> i32 => {
        let mut s = crate::playfab::lock_sdk(&STATE, "playfab.mp.state");
        for h in s.lobby_changes.finish() {
            if let Some(l) = s.lobbies.remove(&h) {
                s.retired.push(l.view);
            }
            s.contexts.remove(&h);
        }
        S_OK
    };
    pub(super) mp_finish_tickets(_0: usize, _1: u32, _2: usize) -> i32 => {
        let mut s = crate::playfab::lock_sdk(&STATE, "playfab.mp.state");
        for h in s.ticket_changes.finish() {
            s.tickets.remove(&h);
            s.contexts.remove(&h);
        }
        S_OK
    };
    pub(super) mp_destroy_ticket(_0: usize, ticket: usize) -> i32 => {
        let cancel_id = {
            let mut s = crate::playfab::lock_sdk(&STATE, "playfab.mp.state");
            let Some(t) = s.tickets.get_mut(&ticket) else { return E_INVALIDARG };
            let id = (!t.done).then(|| {
                t.done = true;
                t.id.clone()
            });
            // The game destroys tickets while handling their completion; they last the batch.
            if !s.ticket_changes.forget_in_flight.contains(&ticket) {
                s.ticket_changes.forget.push(ticket);
            }
            id
        };
        if let Some(id) = cancel_id {
            api::cancel_ticket(&id);
        }
        S_OK
    };
    pub(super) ticket_cancel(ticket: usize) -> i32 => {
        let id = match crate::playfab::lock_sdk(&STATE, "playfab.mp.state").tickets.get(&ticket) {
            Some(t) if !t.done => t.id.clone(),
            Some(_) => return S_OK,
            None => return E_INVALIDARG,
        };
        api::cancel_ticket(&id);
        S_OK
    };
}

/// Our member attributes: our entity, then the game's member properties.
pub(super) fn member_attrs(
    entity: &(String, String),
    props: &[(String, Option<String>)],
) -> Vec<Attr> {
    let mut out = vec![
        str_attr("pf".into(), &entity.0, true),
        str_attr("pft".into(), &entity.1, true),
    ];
    for (k, v) in props {
        if let Some(v) = v {
            out.push(str_attr(format!("m:{k}"), v, false));
        }
    }
    out
}

/// A new LAN lobby holding a PlayFab lobby's settings, with us as its only member.
#[expect(
    clippy::too_many_arguments,
    reason = "PlayFab lobby creation parameters"
)]
pub(super) fn new_lobby(
    id: &str,
    lan: &Lan,
    max: u32,
    migration: u32,
    access: u32,
    search: &[(String, Option<String>)],
    props: &[(String, Option<String>)],
    mine: Vec<Attr>,
) -> Lobby {
    let mut l = Lobby::new(NS);
    l.id = id.to_string();
    l.max_members = max.clamp(2, 128);
    l.permission = permission_of(access);
    l.host_migration = true;
    l.join_by_id = true;
    l.attrs = vec![
        str_attr("acc".into(), &access.to_string(), true),
        str_attr("mig".into(), &migration.to_string(), true),
        str_attr("lock".into(), "0", true),
    ];
    for (k, v) in search {
        if let Some(v) = v {
            l.attrs.push(str_attr(format!("s:{k}"), v, true));
        }
    }
    for (k, v) in props {
        if let Some(v) = v {
            l.attrs.push(str_attr(format!("l:{k}"), v, false));
        }
    }
    l.members = vec![Member {
        id: lan.me(),
        attrs: mine,
    }];
    l
}

/// A lobby object for a lobby we're joining.
pub(super) fn insert_joining(
    s: &mut State,
    id: &str,
    entity: &(String, String),
    mine: Vec<Attr>,
    kind: JoinKind,
    ctx: usize,
    create: Option<Lobby>,
) -> usize {
    let h = handle();
    s.lobbies.insert(
        h,
        LobbyObj {
            id: id.to_string(),
            entity: entity.0.clone(),
            ty: entity.1.clone(),
            member_attrs: mine,
            phase: Phase::Joining {
                kind,
                ctx,
                until: Instant::now() + ARRANGED_WAIT,
                create,
                first_try: None,
            },
            view: Box::new(View::placeholder(id)),
            dirty: false,
        },
    );
    h
}

/// Starts joining a lobby by id; JoinDone finishes it.
#[expect(clippy::too_many_arguments, reason = "PlayFab lobby join parameters")]
pub(super) fn begin_join(
    s: &mut State,
    lan: &Lan,
    id: &str,
    entity: &(String, String),
    mine: Vec<Attr>,
    kind: JoinKind,
    ctx: usize,
    create: Option<Lobby>,
) -> usize {
    let h = insert_joining(s, id, entity, mine, kind, ctx, create);
    match lan.join_by_id(NS, id) {
        Ok(()) => {}
        // Already in it (say, a second join of the same lobby): done at once.
        Err(peerparty_core::LobbyError::AlreadyIn) => s.joined(lan, h, kind, ctx),
        Err(e) => {
            log!("pfmp-lan join {id}: {e:?}");
            s.join_failed(h, kind, ctx, E_LOBBY_NOT_FOUND);
        }
    }
    h
}
