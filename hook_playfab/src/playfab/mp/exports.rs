use super::events::*;
use super::lobby::*;
use super::search::*;
use super::*;
use crate::playfab::{pf_exports, pf_getter, pf_stubs};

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
    pub(super) null_out(_0: usize, out: *mut usize) -> i32 => { unsafe { put(out, 0) }; S_OK };
    pub(super) zero_out(_0: usize, out: *mut u32) -> i32 => { unsafe { put(out, 0) }; S_OK };
    pub(super) zero_byte_out(_0: usize, out: *mut u8) -> i32 => { unsafe { put(out, 0) }; S_OK };
    pub(super) no_property(_0: usize, _1: *const c_char, value: *mut usize) -> i32 => { unsafe { put(value, 0) }; S_OK };
    pub(super) mp_set_entity_token(_0: usize, entity: *const EntityKey, _token: *const c_char) -> i32 => {
        let who = unsafe { entity_in(entity) };
        trace("PFMultiplayerSetEntityToken", || format!("{who:?}"));
        S_OK
    };
    pub(super) mp_listener_status(_0: usize, entity: *const EntityKey, out: *mut u32) -> i32 => {
        let Some(entity) = (unsafe { entity_in(entity) }) else { return E_INVALIDARG };
        let listening = crate::playfab::lock_sdk(&STATE, "playfab.mp.state").listening.contains(&entity);
        unsafe { put(out, u32::from(listening)) };
        S_OK
    };
    pub(super) mp_listener_status_with_entity_handle(_0: usize, entity: usize, out: *mut u32) -> i32 => {
        let Some(entity) = crate::playfab::resolve_entity_handle(entity) else { return E_INVALIDARG };
        let listening = crate::playfab::lock_sdk(&STATE, "playfab.mp.state").listening.contains(&entity);
        unsafe { put(out, u32::from(listening)) };
        S_OK
    };
    pub(super) ticket_status(ticket: usize, out: *mut u32) -> i32 => {
        let s = crate::playfab::lock_sdk(&STATE, "playfab.mp.state");
        let Some(t) = s.tickets.get(&ticket) else { return E_INVALIDARG };
        unsafe { put(out, t.status) };
        S_OK
    };
    pub(super) ticket_id(ticket: usize, out: *mut usize) -> i32 => {
        let s = crate::playfab::lock_sdk(&STATE, "playfab.mp.state");
        let Some(t) = s.tickets.get(&ticket) else { return E_INVALIDARG };
        unsafe { put(out, t.id_c.as_ptr() as usize) };
        S_OK
    };
    pub(super) ticket_match(ticket: usize, out: *mut usize) -> i32 => {
        let s = crate::playfab::lock_sdk(&STATE, "playfab.mp.state");
        let Some(t) = s.tickets.get(&ticket) else { return E_INVALIDARG };
        let Some(d) = &t.details else { return E_INVALIDARG };
        unsafe { put(out, &d.details as *const MatchDetails as usize) };
        S_OK
    };
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn mp_initialize(first: usize, out: *mut usize) -> i32 {
        if out.is_null() {
            return E_POINTER;
        }
        if first == 0 {
            return E_INVALIDARG;
        }
        let unified = UNIFIED.load(Ordering::Relaxed);
        let title_ptr = if unified {
            unsafe { (*(first as *const MpInitConfig)).title_id }
        } else {
            first as *const c_char
        };
        let title = unsafe { text(title_ptr) };
        {
            let mut s = crate::playfab::lock_sdk(&STATE, "playfab.mp.state");
            s.initialized = true;
        }
        net::subscribe(Front::PfLobby);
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
    pub(super) unsafe extern "system" fn mp_start_lobby(_0: usize, count: *mut u32, changes: *mut usize) -> i32 {
        let _ = std::panic::catch_unwind(|| {
            if net::lan().is_some() && TICKS.fetch_add(1, Ordering::Relaxed).is_multiple_of(256) {
                crate::host::swap::patch_imports();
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
        unsafe {
            put(count, n);
            put(changes, p);
        }
        S_OK
    }
}

crate::sys::ffi::ffi_fn! {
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

unsafe fn mp_create_and_join_impl(
    entity: (String, String),
    create: *const CreateConfig,
    join: *const JoinConfig,
    ctx: usize,
    out: *mut usize,
) -> i32 {
    let Some(lan) = net::lan() else { return E_FAIL };
    if create.is_null() {
        return E_INVALIDARG;
    }
    let c = unsafe { &*create };
    let search = unsafe { pairs(c.search_count, c.search_keys, c.search_values) };
    let props = unsafe { pairs(c.lobby_count, c.lobby_keys, c.lobby_values) };
    let mprops = if join.is_null() {
        Vec::new()
    } else {
        let j = unsafe { &*join };
        unsafe { pairs(j.member_count, j.member_keys, j.member_values) }
    };
    let mine = member_attrs(&entity, &mprops);
    let id = new_guid();
    let lobby = new_lobby(
        &id,
        lan,
        c.max_members,
        c.migration,
        c.access,
        &search,
        &props,
        mine.clone(),
    );
    log!(
        "pfmp-lan create lobby {id} max={} access={} search={search:?} props={props:?} member={mprops:?}",
        c.max_members,
        c.access
    );
    let h = handle();
    let mut s = crate::playfab::lock_sdk(&STATE, "playfab.mp.state");
    s.lobbies.insert(
        h,
        LobbyObj {
            id: id.clone(),
            entity: entity.0.clone(),
            ty: entity.1.clone(),
            member_attrs: mine,
            phase: Phase::Joining {
                kind: JoinKind::Join,
                ctx,
                until: Instant::now(),
                create: None,
                first_try: None,
            },
            view: Box::new(View::placeholder(&id)),
            dirty: false,
        },
    );
    match lan.create_lobby(lobby) {
        Ok(l) => {
            if let Some(entry) = s.lobbies.get_mut(&h) {
                entry.phase = Phase::Joined;
            }
            s.set_view(h, View::of(&l));
            let me = key(&entity.0, &entity.1);
            s.lobby_changes.push(
                MemberAdded {
                    ty: MEMBER_ADDED,
                    lobby: h,
                    member: me,
                },
                Vec::new(),
            );
            s.lobby_changes.push(
                LobbyCompleted {
                    ty: CREATE_AND_JOIN_COMPLETED,
                    result: S_OK,
                    ctx,
                    lobby: h,
                },
                Vec::new(),
            );
        }
        Err(e) => {
            log!("pfmp-lan could not create lobby: {e:?}");
            if let Some(entry) = s.lobbies.get_mut(&h) {
                entry.phase = Phase::Gone;
            }
            s.lobby_changes.push(
                LobbyCompleted {
                    ty: CREATE_AND_JOIN_COMPLETED,
                    result: E_FAIL,
                    ctx,
                    lobby: h,
                },
                Vec::new(),
            );
            s.lobby_changes.forget.push(h);
        }
    }
    unsafe { put(out, h) };
    S_OK
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn mp_create_and_join(
        _0: usize,
        creator: *const EntityKey,
        create: *const CreateConfig,
        join: *const JoinConfig,
        ctx: usize,
        out: *mut usize,
    ) -> i32 {
        let Some(entity) = (unsafe { entity_in(creator) }) else { return E_INVALIDARG };
        unsafe { mp_create_and_join_impl(entity, create, join, ctx, out) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn mp_create_and_join_with_entity_handle(
        _0: usize,
        creator: usize,
        create: *const CreateConfig,
        join: *const JoinConfig,
        ctx: usize,
        out: *mut usize,
    ) -> i32 {
        let Some(entity) = crate::playfab::resolve_entity_handle(creator) else { return E_INVALIDARG };
        unsafe { mp_create_and_join_impl(entity, create, join, ctx, out) }
    }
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

unsafe fn mp_join_impl(
    entity: (String, String),
    connection: *const c_char,
    config: *const JoinConfig,
    ctx: usize,
    out: *mut usize,
) -> i32 {
    let Some(lan) = net::lan() else { return E_FAIL };
    let connection = unsafe { text(connection) };
    let id = connection
        .strip_prefix(CONNECT_PREFIX)
        .unwrap_or(&connection)
        .to_string();
    if id.is_empty() {
        return E_INVALIDARG;
    }
    let props = if config.is_null() {
        Vec::new()
    } else {
        let j = unsafe { &*config };
        unsafe { pairs(j.member_count, j.member_keys, j.member_values) }
    };
    log!("pfmp-lan join lobby {id} as {} member={props:?}", entity.0);
    let mine = member_attrs(&entity, &props);
    let mut s = crate::playfab::lock_sdk(&STATE, "playfab.mp.state");
    let h = begin_join(&mut s, lan, &id, &entity, mine, JoinKind::Join, ctx, None);
    unsafe { put(out, h) };
    S_OK
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn mp_join(
        _0: usize,
        member: *const EntityKey,
        connection: *const c_char,
        config: *const JoinConfig,
        ctx: usize,
        out: *mut usize,
    ) -> i32 {
        let Some(entity) = (unsafe { entity_in(member) }) else { return E_INVALIDARG };
        unsafe { mp_join_impl(entity, connection, config, ctx, out) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn mp_join_with_entity_handle(
        _0: usize,
        member: usize,
        connection: *const c_char,
        config: *const JoinConfig,
        ctx: usize,
        out: *mut usize,
    ) -> i32 {
        let Some(entity) = crate::playfab::resolve_entity_handle(member) else { return E_INVALIDARG };
        unsafe { mp_join_impl(entity, connection, config, ctx, out) }
    }
}

unsafe fn mp_connect_to_lobby_impl(
    entity: (String, String),
    lobby_id: *const c_char,
    ctx: usize,
    out: *mut usize,
) -> i32 {
    let Some(lan) = net::lan() else { return E_FAIL };
    let raw = unsafe { text(lobby_id) };
    let id = raw.strip_prefix(CONNECT_PREFIX).unwrap_or(&raw).to_string();
    if id.is_empty() {
        return E_INVALIDARG;
    }
    log!("pfmp-lan connect to lobby {id} as {}", entity.0);
    let mine = member_attrs(&entity, &[]);
    let mut s = crate::playfab::lock_sdk(&STATE, "playfab.mp.state");
    let h = begin_join(
        &mut s,
        lan,
        &id,
        &entity,
        mine,
        JoinKind::Connect,
        ctx,
        None,
    );
    unsafe { put(out, h) };
    S_OK
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn mp_connect_to_lobby(
        _0: usize,
        member: *const EntityKey,
        lobby_id: *const c_char,
        ctx: usize,
        out: *mut usize,
    ) -> i32 {
        let Some(entity) = (unsafe { entity_in(member) }) else { return E_INVALIDARG };
        unsafe { mp_connect_to_lobby_impl(entity, lobby_id, ctx, out) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn mp_connect_to_lobby_with_entity_handle(
        _0: usize,
        member: usize,
        lobby_id: *const c_char,
        ctx: usize,
        out: *mut usize,
    ) -> i32 {
        let Some(entity) = crate::playfab::resolve_entity_handle(member) else { return E_INVALIDARG };
        unsafe { mp_connect_to_lobby_impl(entity, lobby_id, ctx, out) }
    }
}

unsafe fn mp_join_arranged_impl(
    entity: (String, String),
    arrangement: *const c_char,
    config: *const ArrangedConfig,
    ctx: usize,
    out: *mut usize,
) -> i32 {
    let Some(lan) = net::lan() else { return E_FAIL };
    if config.is_null() {
        return E_INVALIDARG;
    }
    let arrangement = unsafe { text(arrangement) };
    if arrangement.is_empty() {
        return E_INVALIDARG;
    }
    let c = unsafe { &*config };
    let props = unsafe { pairs(c.member_count, c.member_keys, c.member_values) };
    let mine = member_attrs(&entity, &props);
    // `LBA-<creator>-<match>` names who creates it; any other string, whoever finds
    // nobody there first.
    let (creator, id) = match arrangement
        .strip_prefix(ARRANGED_PREFIX)
        .and_then(|r| r.split_once('-'))
    {
        Some(("", _)) | Some((_, "")) => return E_INVALIDARG,
        Some((creator, m)) => (Some(creator.to_string()), format!("arranged-{m}")),
        None => (None, format!("arranged-{arrangement}")),
    };
    let lobby = new_lobby(
        &id,
        lan,
        c.max_members,
        c.migration,
        c.access,
        &[],
        &[],
        mine.clone(),
    );
    let we_create = creator
        .as_deref()
        .is_some_and(|cr| cr.eq_ignore_ascii_case(&entity.0));
    log!(
        "pfmp-lan join arranged lobby {id} as {} (creator {}) member={props:?}",
        entity.0,
        creator.as_deref().unwrap_or("whoever is first")
    );
    let mut s = crate::playfab::lock_sdk(&STATE, "playfab.mp.state");
    let h = if we_create {
        let h = insert_joining(&mut s, &id, &entity, mine, JoinKind::Arranged, ctx, None);
        match lan.create_lobby(lobby) {
            Ok(_) | Err(peerparty_core::LobbyError::AlreadyIn) => {
                s.joined(lan, h, JoinKind::Arranged, ctx)
            }
            Err(e) => {
                log!("pfmp-lan could not create arranged lobby: {e:?}");
                s.join_failed(h, JoinKind::Arranged, ctx, E_FAIL);
            }
        }
        h
    } else if creator.is_some() {
        // The creator is named: give it a head start, then join (pump makes the try).
        let h = insert_joining(&mut s, &id, &entity, mine, JoinKind::Arranged, ctx, None);
        if let Some(Phase::Joining { first_try, .. }) = s.lobbies.get_mut(&h).map(|l| &mut l.phase)
        {
            *first_try = Some(Instant::now() + ARRANGED_HEAD_START);
        }
        h
    } else {
        begin_join(
            &mut s,
            lan,
            &id,
            &entity,
            mine,
            JoinKind::Arranged,
            ctx,
            Some(lobby),
        )
    };
    unsafe { put(out, h) };
    S_OK
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn mp_join_arranged(
        _0: usize,
        member: *const EntityKey,
        arrangement: *const c_char,
        config: *const ArrangedConfig,
        ctx: usize,
        out: *mut usize,
    ) -> i32 {
        let Some(entity) = (unsafe { entity_in(member) }) else { return E_INVALIDARG };
        unsafe { mp_join_arranged_impl(entity, arrangement, config, ctx, out) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn mp_join_arranged_with_entity_handle(
        _0: usize,
        member: usize,
        arrangement: *const c_char,
        config: *const ArrangedConfig,
        ctx: usize,
        out: *mut usize,
    ) -> i32 {
        let Some(entity) = crate::playfab::resolve_entity_handle(member) else { return E_INVALIDARG };
        unsafe { mp_join_arranged_impl(entity, arrangement, config, ctx, out) }
    }
}

unsafe fn mp_find_lobbies_impl(
    entity: (String, String),
    config: *const SearchConfig,
    ctx: usize,
) -> i32 {
    let Some(lan) = net::lan() else { return E_FAIL };
    let (filter, sort, count, friends) = if config.is_null() {
        (String::new(), String::new(), 50, false)
    } else {
        let c = unsafe { &*config };
        let count = if c.count == 0 {
            50
        } else {
            (unsafe { *(c.count as *const u32) }) as usize
        };
        unsafe {
            (
                text(c.filter as *const c_char),
                text(c.sort as *const c_char),
                count,
                c.friends != 0,
            )
        }
    };
    log!("pfmp-lan find lobbies filter={filter:?} sort={sort:?} count={count} friends={friends}");
    let mut q = Query::new(NS);
    q.max_results = 200;
    let id = lan.search(q);
    crate::playfab::lock_sdk(&STATE, "playfab.mp.state")
        .searches
        .insert(
            id,
            Search {
                entity,
                ctx,
                filter: parse_filter(&filter),
                sort: parse_sort(&sort),
                count: count.clamp(1, 200),
                friends,
            },
        );
    S_OK
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn mp_find_lobbies(
        _0: usize,
        searcher: *const EntityKey,
        config: *const SearchConfig,
        ctx: usize,
    ) -> i32 {
        let Some(entity) = (unsafe { entity_in(searcher) }) else { return E_INVALIDARG };
        unsafe { mp_find_lobbies_impl(entity, config, ctx) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn mp_find_lobbies_with_entity_handle(
        _0: usize,
        searcher: usize,
        config: *const SearchConfig,
        ctx: usize,
    ) -> i32 {
        let Some(entity) = crate::playfab::resolve_entity_handle(searcher) else { return E_INVALIDARG };
        unsafe { mp_find_lobbies_impl(entity, config, ctx) }
    }
}

fn mp_start_listening_impl(entity: (String, String)) -> i32 {
    let mut s = crate::playfab::lock_sdk(&STATE, "playfab.mp.state");
    if s.listening.insert(entity.clone()) {
        log!("pfmp-lan listening for lobby invites as {}", entity.0);
        s.lobby_changes.push(
            ListenerChanged {
                ty: INVITE_LISTENER_CHANGED,
                listener: key(&entity.0, &entity.1),
            },
            Vec::new(),
        );
    }
    S_OK
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn mp_start_listening(_0: usize, entity: *const EntityKey) -> i32 {
        let Some(entity) = (unsafe { entity_in(entity) }) else { return E_INVALIDARG };
        mp_start_listening_impl(entity)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) extern "system" fn mp_start_listening_with_entity_handle(_0: usize, entity: usize) -> i32 {
        let Some(entity) = crate::playfab::resolve_entity_handle(entity) else { return E_INVALIDARG };
        mp_start_listening_impl(entity)
    }
}

fn mp_stop_listening_impl(entity: (String, String)) -> i32 {
    let mut s = crate::playfab::lock_sdk(&STATE, "playfab.mp.state");
    if s.listening.remove(&entity) {
        s.lobby_changes.push(
            ListenerChanged {
                ty: INVITE_LISTENER_CHANGED,
                listener: key(&entity.0, &entity.1),
            },
            Vec::new(),
        );
    }
    S_OK
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn mp_stop_listening(_0: usize, entity: *const EntityKey) -> i32 {
        let Some(entity) = (unsafe { entity_in(entity) }) else { return E_INVALIDARG };
        mp_stop_listening_impl(entity)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) extern "system" fn mp_stop_listening_with_entity_handle(_0: usize, entity: usize) -> i32 {
        let Some(entity) = crate::playfab::resolve_entity_handle(entity) else { return E_INVALIDARG };
        mp_stop_listening_impl(entity)
    }
}

unsafe fn open_and_watch_ticket(
    entity: &(String, String),
    queue: &str,
    data: &str,
    timeout: f64,
    ctx: usize,
    out: *mut usize,
) -> i32 {
    let id = match api::open_ticket(queue, &entity.0, data, timeout) {
        Ok(id) => id,
        Err(e) => {
            log!("pfmp-lan ticket not created: {e}");
            return E_FAIL;
        }
    };
    log!(
        "pfmp-lan ticket {id} queue={queue} entity={} attributes={data}",
        entity.0
    );
    let h = handle();
    crate::playfab::lock_sdk(&STATE, "playfab.mp.state")
        .tickets
        .insert(
            h,
            TicketObj {
                id_c: cstring(&id),
                id: id.clone(),
                ctx,
                status: TICKET_CREATING,
                outcome: None,
                done: false,
                details: None,
            },
        );
    watch_ticket(h, id);
    unsafe { put(out, h) };
    S_OK
}

unsafe fn mp_create_ticket_impl(
    entity: (String, String),
    attributes: *const usize,
    config: *const TicketConfig,
    ctx: usize,
    out: *mut usize,
) -> i32 {
    if config.is_null() {
        return E_INVALIDARG;
    }
    let data = if attributes.is_null() {
        String::new()
    } else {
        unsafe { text(*attributes as *const c_char) }
    };
    let c = unsafe { &*config };
    let queue = unsafe { text(c.queue as *const c_char) };
    let timeout = if c.timeout == 0 {
        120.0
    } else {
        f64::from(c.timeout)
    };
    unsafe { open_and_watch_ticket(&entity, &queue, &data, timeout, ctx, out) }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn mp_create_ticket(
        _0: usize,
        user_count: u32,
        users: *const EntityKey,
        attributes: *const usize,
        config: *const TicketConfig,
        ctx: usize,
        out: *mut usize,
    ) -> i32 {
        if user_count == 0 || users.is_null() || config.is_null() {
            return E_INVALIDARG;
        }
        if user_count > 1 {
            log!("pfmp-lan ticket for {user_count} local users: only the first is matched on the LAN");
        }
        let Some(entity) = (unsafe { entity_in(users) }) else { return E_INVALIDARG };
        unsafe { mp_create_ticket_impl(entity, attributes, config, ctx, out) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn mp_create_ticket_with_entity_handles(
        _0: usize,
        user_count: u32,
        users: *const usize,
        attributes: *const usize,
        config: *const TicketConfig,
        ctx: usize,
        out: *mut usize,
    ) -> i32 {
        if user_count == 0 || users.is_null() || config.is_null() {
            return E_INVALIDARG;
        }
        if user_count > 1 {
            log!("pfmp-lan ticket for {user_count} local users: only the first is matched on the LAN");
        }
        let first = unsafe { *users };
        let Some(entity) = crate::playfab::resolve_entity_handle(first) else { return E_INVALIDARG };
        unsafe { mp_create_ticket_impl(entity, attributes, config, ctx, out) }
    }
}

unsafe fn mp_join_ticket_from_id_impl(
    entity: (String, String),
    attributes: *const usize,
    ticket_id: *const c_char,
    queue_name: *const c_char,
    ctx: usize,
    out: *mut usize,
) -> i32 {
    let tid = unsafe { text(ticket_id) };
    let queue = unsafe { text(queue_name) };
    if tid.is_empty() || queue.is_empty() {
        return E_INVALIDARG;
    }
    let data = if attributes.is_null() {
        String::new()
    } else {
        unsafe { text(*attributes as *const c_char) }
    };
    log!("pfmp-lan join ticket {tid} queue={queue} as {}", entity.0);
    unsafe { open_and_watch_ticket(&entity, &queue, &data, 120.0, ctx, out) }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn mp_join_ticket_from_id(
        _0: usize,
        user_count: u32,
        users: *const EntityKey,
        attributes: *const usize,
        ticket_id: *const c_char,
        queue_name: *const c_char,
        ctx: usize,
        out: *mut usize,
    ) -> i32 {
        if user_count == 0 || users.is_null() {
            return E_INVALIDARG;
        }
        let Some(entity) = (unsafe { entity_in(users) }) else { return E_INVALIDARG };
        unsafe { mp_join_ticket_from_id_impl(entity, attributes, ticket_id, queue_name, ctx, out) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn mp_join_ticket_from_id_with_entity_handles(
        _0: usize,
        user_count: u32,
        users: *const usize,
        attributes: *const usize,
        ticket_id: *const c_char,
        queue_name: *const c_char,
        ctx: usize,
        out: *mut usize,
    ) -> i32 {
        if user_count == 0 || users.is_null() {
            return E_INVALIDARG;
        }
        let first = unsafe { *users };
        let Some(entity) = crate::playfab::resolve_entity_handle(first) else { return E_INVALIDARG };
        unsafe { mp_join_ticket_from_id_impl(entity, attributes, ticket_id, queue_name, ctx, out) }
    }
}

// ---- lobby getters ----

pub(super) fn with_view<R>(lobby: usize, f: impl FnOnce(&View) -> R) -> Option<R> {
    let s = crate::playfab::lock_sdk(&STATE, "playfab.mp.state");
    s.lobbies.get(&lobby).map(|l| f(&l.view))
}

unsafe fn put_view<T>(lobby: usize, out: *mut T, f: impl FnOnce(&View) -> T) -> i32 {
    match with_view(lobby, f) {
        Some(v) => {
            unsafe { put(out, v) };
            S_OK
        }
        None => E_INVALIDARG,
    }
}

unsafe fn put_keys(
    lobby: usize,
    count: *mut u32,
    out: *mut usize,
    f: impl FnOnce(&View) -> Option<&Vec<usize>>,
) -> i32 {
    match with_view(lobby, |v| f(v).map(|k| (k.len() as u32, ptr_of(k)))) {
        Some(Some((n, p))) => {
            unsafe {
                put(count, n);
                put(out, p);
            }
            S_OK
        }
        _ => E_INVALIDARG,
    }
}

unsafe fn put_value(
    lobby: usize,
    out: *mut usize,
    f: impl FnOnce(&View) -> Option<Option<usize>>,
) -> i32 {
    match with_view(lobby, f) {
        Some(Some(v)) => {
            unsafe { put(out, v.unwrap_or(0)) };
            S_OK
        }
        _ => E_INVALIDARG,
    }
}

pf_getter! {
    pub(super) lobby_id(lobby: usize, out: *mut usize) -> i32 => unsafe { put_view(lobby, out, |v| v.id.as_ptr() as usize) };
    pub(super) lobby_connection(lobby: usize, out: *mut usize) -> i32 => unsafe { put_view(lobby, out, |v| v.connection.as_ptr() as usize) };
    pub(super) lobby_max_members(lobby: usize, out: *mut u32) -> i32 => unsafe { put_view(lobby, out, |v| v.max_members) };
    pub(super) lobby_migration(lobby: usize, out: *mut u32) -> i32 => unsafe { put_view(lobby, out, |v| v.migration) };
    pub(super) lobby_access(lobby: usize, out: *mut u32) -> i32 => unsafe { put_view(lobby, out, |v| v.access) };
    pub(super) lobby_lock(lobby: usize, out: *mut u32) -> i32 => unsafe { put_view(lobby, out, |v| v.lock) };
    pub(super) lobby_owner(lobby: usize, out: *mut usize) -> i32 => unsafe {
        put_view(lobby, out, |v| v.owner.as_ref().map_or(0, |(e, t)| key_ref(e, t) as *const EntityKey as usize))
    };
    pub(super) lobby_members(lobby: usize, count: *mut u32, out: *mut usize) -> i32 => {
        match with_view(lobby, |v| (v.member_keys.len() as u32, ptr_of(&v.member_keys))) {
            Some((n, p)) => { unsafe { put(count, n); put(out, p); } S_OK }
            None => E_INVALIDARG,
        }
    };
    pub(super) lobby_search_keys(lobby: usize, count: *mut u32, out: *mut usize) -> i32 => unsafe { put_keys(lobby, count, out, |v| Some(&v.search_keys)) };
    pub(super) lobby_search_property(lobby: usize, k: *const c_char, out: *mut usize) -> i32 => {
        let k = unsafe { text(k) };
        unsafe { put_value(lobby, out, |v| Some(find_prop(&v.search, &k).map(|c| c.as_ptr() as usize))) }
    };
    pub(super) lobby_property_keys(lobby: usize, count: *mut u32, out: *mut usize) -> i32 => unsafe { put_keys(lobby, count, out, |v| Some(&v.prop_keys)) };
    pub(super) lobby_property(lobby: usize, k: *const c_char, out: *mut usize) -> i32 => {
        let k = unsafe { text(k) };
        unsafe { put_value(lobby, out, |v| Some(find_prop(&v.props, &k).map(|c| c.as_ptr() as usize))) }
    };
    pub(super) lobby_member_keys(lobby: usize, member: *const EntityKey, count: *mut u32, out: *mut usize) -> i32 => {
        let Some((entity, _)) = (unsafe { entity_in(member) }) else { return E_INVALIDARG };
        unsafe { put_keys(lobby, count, out, |v| v.member(&entity).map(|m| &m.prop_keys)) }
    };
    pub(super) lobby_member_property(lobby: usize, member: *const EntityKey, k: *const c_char, out: *mut usize) -> i32 => {
        let Some((entity, _)) = (unsafe { entity_in(member) }) else { return E_INVALIDARG };
        let k = unsafe { text(k) };
        unsafe { put_value(lobby, out, |v| v.member(&entity).map(|m| find_prop(&m.props, &k).map(|c| c.as_ptr() as usize))) }
    };
    pub(super) lobby_member_connection(lobby: usize, member: *const EntityKey, out: *mut u32) -> i32 => {
        let Some((entity, _)) = (unsafe { entity_in(member) }) else { return E_INVALIDARG };
        unsafe { put_view(lobby, out, |v| u32::from(v.member(&entity).is_some())) }
    };
}
