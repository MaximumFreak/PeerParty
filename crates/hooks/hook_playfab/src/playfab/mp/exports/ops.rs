//! Lobby creation, joining, search, invite listener, and matchmaking ticket exports.

use super::super::lobby::{member_attrs, new_lobby};
use super::super::search::*;
use super::super::*;
use super::{begin_join, insert_joining};

/// # Safety
///
/// `create`, if non-null, must point to a readable `CreateConfig` with valid string arrays;
/// `join`, if non-null, must point to a readable `JoinConfig`; `out`, if non-null, must point
/// to writable storage for a `usize`.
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
    // SAFETY: `create` was checked non-null; caller guarantees a readable `CreateConfig`.
    let c = unsafe { &*create };
    // SAFETY: Caller guarantees `c.search_*` hold `c.search_count` readable string pointers.
    let search = unsafe { pairs(c.search_count, c.search_keys, c.search_values) };
    // SAFETY: Caller guarantees `c.lobby_*` hold `c.lobby_count` readable string pointers.
    let props = unsafe { pairs(c.lobby_count, c.lobby_keys, c.lobby_values) };
    let mprops = if join.is_null() {
        Vec::new()
    } else {
        // SAFETY: `join` is non-null; caller guarantees a readable `JoinConfig`.
        let j = unsafe { &*join };
        // SAFETY: Caller guarantees `j.member_*` hold `j.member_count` readable string pointers.
        unsafe { pairs(j.member_count, j.member_keys, j.member_values) }
    };
    let mine = member_attrs(&entity, &mprops);
    let id = new_guid();
    let lobby = new_lobby(
        &id,
        lan,
        (c.max_members, c.migration, c.access),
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
    {
        let mut s = crate::playfab::common::lock_sdk(&STATE, "playfab.mp.state");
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
    }
    let created = lan.create_lobby(lobby);
    let mut s = crate::playfab::common::lock_sdk(&STATE, "playfab.mp.state");
    match created {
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
    // SAFETY: `put` checks for null; caller guarantees writable storage when non-null.
    unsafe { put(out, h) };
    S_OK
}

crate::sys::ffi::ffi_fn! {
    /// # Safety
    ///
    /// `creator`, `create`, and `join`, if non-null, must point to readable ABI structs with
    /// valid nested string pointers; `out`, if non-null, must be writable for `usize`.
    pub(super) unsafe extern "system" fn mp_create_and_join(
        _0: usize,
        creator: *const EntityKey,
        create: *const CreateConfig,
        join: *const JoinConfig,
        ctx: usize,
        out: *mut usize,
    ) -> i32 {
        // SAFETY: Caller guarantees `creator` is null or a readable `EntityKey`.
        let Some(entity) = (unsafe { entity_in(creator) }) else { return E_INVALIDARG };
        // SAFETY: Caller guarantees `create`, `join`, and `out` satisfy `mp_create_and_join_impl`.
        unsafe { mp_create_and_join_impl(entity, create, join, ctx, out) }
    }
}

crate::sys::ffi::ffi_fn! {
    /// # Safety
    ///
    /// `create` and `join`, if non-null, must point to readable ABI structs with valid nested
    /// string pointers; `out`, if non-null, must be writable for `usize`.
    pub(super) unsafe extern "system" fn mp_create_and_join_with_entity_handle(
        _0: usize,
        creator: usize,
        create: *const CreateConfig,
        join: *const JoinConfig,
        ctx: usize,
        out: *mut usize,
    ) -> i32 {
        let Some(entity) = crate::playfab::common::resolve_entity_handle(creator) else { return E_INVALIDARG };
        // SAFETY: Caller guarantees `create`, `join`, and `out` satisfy `mp_create_and_join_impl`.
        unsafe { mp_create_and_join_impl(entity, create, join, ctx, out) }
    }
}

/// # Safety
///
/// `connection` must be null or a readable UTF-8 C string; `config` must be null or a readable
/// `JoinConfig`; `out` must be null or writable storage for a `usize`.
unsafe fn mp_join_impl(
    entity: (String, String),
    connection: *const c_char,
    config: *const JoinConfig,
    ctx: usize,
    out: *mut usize,
) -> i32 {
    let Some(lan) = net::lan() else { return E_FAIL };
    // SAFETY: Caller guarantees `connection` is null or a readable NUL-terminated UTF-8 string.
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
        // SAFETY: `config` is non-null; caller guarantees a readable `JoinConfig`.
        let j = unsafe { &*config };
        // SAFETY: Caller guarantees `j.member_*` hold `j.member_count` readable string pointers.
        unsafe { pairs(j.member_count, j.member_keys, j.member_values) }
    };
    log!("pfmp-lan join lobby {id} as {} member={props:?}", entity.0);
    let mine = member_attrs(&entity, &props);
    let mut s = crate::playfab::common::lock_sdk(&STATE, "playfab.mp.state");
    let h = begin_join(&mut s, lan, &id, &entity, mine, (JoinKind::Join, ctx, None));
    // SAFETY: `put` checks for null; caller guarantees writable storage when non-null.
    unsafe { put(out, h) };
    S_OK
}

crate::sys::ffi::ffi_fn! {
    /// # Safety
    ///
    /// `member`, `connection`, and `config`, if non-null, must point to readable ABI inputs;
    /// `out`, if non-null, must be writable storage for `usize`.
    pub(super) unsafe extern "system" fn mp_join(
        _0: usize,
        member: *const EntityKey,
        connection: *const c_char,
        config: *const JoinConfig,
        ctx: usize,
        out: *mut usize,
    ) -> i32 {
        // SAFETY: Caller guarantees `member` is null or a readable `EntityKey`.
        let Some(entity) = (unsafe { entity_in(member) }) else { return E_INVALIDARG };
        // SAFETY: Caller guarantees `connection`, `config`, and `out` satisfy `mp_join_impl`.
        unsafe { mp_join_impl(entity, connection, config, ctx, out) }
    }
}

crate::sys::ffi::ffi_fn! {
    /// # Safety
    ///
    /// `connection` and `config`, if non-null, must point to readable ABI inputs; `out`, if
    /// non-null, must be writable storage for `usize`.
    pub(super) unsafe extern "system" fn mp_join_with_entity_handle(
        _0: usize,
        member: usize,
        connection: *const c_char,
        config: *const JoinConfig,
        ctx: usize,
        out: *mut usize,
    ) -> i32 {
        let Some(entity) = crate::playfab::common::resolve_entity_handle(member) else { return E_INVALIDARG };
        // SAFETY: Caller guarantees `connection`, `config`, and `out` satisfy `mp_join_impl`.
        unsafe { mp_join_impl(entity, connection, config, ctx, out) }
    }
}

/// # Safety
///
/// `lobby_id` must be null or a readable UTF-8 C string; `out` must be null or writable storage
/// for a `usize`.
unsafe fn mp_connect_to_lobby_impl(
    entity: (String, String),
    lobby_id: *const c_char,
    ctx: usize,
    out: *mut usize,
) -> i32 {
    let Some(lan) = net::lan() else { return E_FAIL };
    // SAFETY: Caller guarantees `lobby_id` is null or a readable NUL-terminated UTF-8 string.
    let raw = unsafe { text(lobby_id) };
    let id = raw.strip_prefix(CONNECT_PREFIX).unwrap_or(&raw).to_string();
    if id.is_empty() {
        return E_INVALIDARG;
    }
    log!("pfmp-lan connect to lobby {id} as {}", entity.0);
    let mine = member_attrs(&entity, &[]);
    let mut s = crate::playfab::common::lock_sdk(&STATE, "playfab.mp.state");
    let h = begin_join(
        &mut s,
        lan,
        &id,
        &entity,
        mine,
        (JoinKind::Connect, ctx, None),
    );
    // SAFETY: `put` checks for null; caller guarantees writable storage when non-null.
    unsafe { put(out, h) };
    S_OK
}

crate::sys::ffi::ffi_fn! {
    /// # Safety
    ///
    /// `member` and `lobby_id`, if non-null, must point to readable ABI inputs; `out`, if
    /// non-null, must be writable storage for `usize`.
    pub(super) unsafe extern "system" fn mp_connect_to_lobby(
        _0: usize,
        member: *const EntityKey,
        lobby_id: *const c_char,
        ctx: usize,
        out: *mut usize,
    ) -> i32 {
        // SAFETY: Caller guarantees `member` is null or a readable `EntityKey`.
        let Some(entity) = (unsafe { entity_in(member) }) else { return E_INVALIDARG };
        // SAFETY: Caller guarantees `lobby_id` and `out` satisfy `mp_connect_to_lobby_impl`.
        unsafe { mp_connect_to_lobby_impl(entity, lobby_id, ctx, out) }
    }
}

crate::sys::ffi::ffi_fn! {
    /// # Safety
    ///
    /// `lobby_id`, if non-null, must point to a readable UTF-8 C string; `out`, if non-null,
    /// must be writable storage for `usize`.
    pub(super) unsafe extern "system" fn mp_connect_to_lobby_with_entity_handle(
        _0: usize,
        member: usize,
        lobby_id: *const c_char,
        ctx: usize,
        out: *mut usize,
    ) -> i32 {
        let Some(entity) = crate::playfab::common::resolve_entity_handle(member) else { return E_INVALIDARG };
        // SAFETY: Caller guarantees `lobby_id` and `out` satisfy `mp_connect_to_lobby_impl`.
        unsafe { mp_connect_to_lobby_impl(entity, lobby_id, ctx, out) }
    }
}

/// # Safety
///
/// `arrangement` must be null or a readable UTF-8 C string; `config` must be null or a readable
/// `ArrangedConfig`; `out` must be null or writable storage for `usize`.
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
    // SAFETY: Caller guarantees `arrangement` is null or a readable NUL-terminated UTF-8 string.
    let arrangement = unsafe { text(arrangement) };
    if arrangement.is_empty() {
        return E_INVALIDARG;
    }
    // SAFETY: `config` was checked non-null; caller guarantees a readable `ArrangedConfig`.
    let c = unsafe { &*config };
    // SAFETY: Caller guarantees `c.member_*` hold `c.member_count` readable string pointers.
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
        (c.max_members, c.migration, c.access),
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
    let h = if we_create {
        let h = {
            let mut s = crate::playfab::common::lock_sdk(&STATE, "playfab.mp.state");
            insert_joining(&mut s, &id, &entity, mine, JoinKind::Arranged, ctx, None)
        };
        let created = lan.create_lobby(lobby);
        let mut s = crate::playfab::common::lock_sdk(&STATE, "playfab.mp.state");
        match created {
            Ok(_) | Err(peerparty_core::LobbyError::AlreadyIn) => {
                s.joined(lan, h, JoinKind::Arranged, ctx);
            }
            Err(e) => {
                log!("pfmp-lan could not create arranged lobby: {e:?}");
                s.join_failed(h, JoinKind::Arranged, ctx, E_FAIL);
            }
        }
        h
    } else {
        let mut s = crate::playfab::common::lock_sdk(&STATE, "playfab.mp.state");
        if creator.is_some() {
            // The creator is named: give it a head start, then join (pump makes the try).
            let h = insert_joining(&mut s, &id, &entity, mine, JoinKind::Arranged, ctx, None);
            if let Some(Phase::Joining { first_try, .. }) =
                s.lobbies.get_mut(&h).map(|l| &mut l.phase)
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
                (JoinKind::Arranged, ctx, Some(lobby)),
            )
        }
    };
    // SAFETY: `put` checks for null; caller guarantees writable storage when non-null.
    unsafe { put(out, h) };
    S_OK
}

crate::sys::ffi::ffi_fn! {
    /// # Safety
    ///
    /// `member`, `arrangement`, and `config`, if non-null, must point to readable ABI inputs;
    /// `out`, if non-null, must be writable storage for `usize`.
    pub(super) unsafe extern "system" fn mp_join_arranged(
        _0: usize,
        member: *const EntityKey,
        arrangement: *const c_char,
        config: *const ArrangedConfig,
        ctx: usize,
        out: *mut usize,
    ) -> i32 {
        // SAFETY: Caller guarantees `member` is null or a readable `EntityKey`.
        let Some(entity) = (unsafe { entity_in(member) }) else { return E_INVALIDARG };
        // SAFETY: Caller guarantees `arrangement`, `config`, and `out` satisfy `mp_join_arranged_impl`.
        unsafe { mp_join_arranged_impl(entity, arrangement, config, ctx, out) }
    }
}

crate::sys::ffi::ffi_fn! {
    /// # Safety
    ///
    /// `arrangement` and `config`, if non-null, must point to readable ABI inputs; `out`, if
    /// non-null, must be writable storage for `usize`.
    pub(super) unsafe extern "system" fn mp_join_arranged_with_entity_handle(
        _0: usize,
        member: usize,
        arrangement: *const c_char,
        config: *const ArrangedConfig,
        ctx: usize,
        out: *mut usize,
    ) -> i32 {
        let Some(entity) = crate::playfab::common::resolve_entity_handle(member) else { return E_INVALIDARG };
        // SAFETY: Caller guarantees `arrangement`, `config`, and `out` satisfy `mp_join_arranged_impl`.
        unsafe { mp_join_arranged_impl(entity, arrangement, config, ctx, out) }
    }
}

/// # Safety
///
/// `config`, if non-null, must point to a readable `SearchConfig` with valid nested pointers.
unsafe fn mp_find_lobbies_impl(
    entity: (String, String),
    config: *const SearchConfig,
    ctx: usize,
) -> i32 {
    let Some(lan) = net::lan() else { return E_FAIL };
    let (filter, sort, count, friends) = if config.is_null() {
        (String::new(), String::new(), 50, false)
    } else {
        // SAFETY: `config` is non-null; caller guarantees a readable `SearchConfig`.
        let c = unsafe { &*config };
        let count = if c.count == 0 {
            50
        } else {
            // SAFETY: Non-zero `c.count` points to a readable `u32` per the PlayFab ABI.
            (unsafe { std::ptr::read_unaligned(c.count as *const u32) }) as usize
        };
        // SAFETY: Caller guarantees `c.filter` and `c.sort` are null or readable UTF-8 strings.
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
    let mut st = crate::playfab::common::lock_sdk(&STATE, "playfab.mp.state");
    if st.searches.len() >= 64
        && let Some(oldest) = st.searches.keys().next().copied()
    {
        st.searches.remove(&oldest);
    }
    st.searches.insert(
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
    /// # Safety
    ///
    /// `searcher` and `config`, if non-null, must point to readable ABI inputs.
    pub(super) unsafe extern "system" fn mp_find_lobbies(
        _0: usize,
        searcher: *const EntityKey,
        config: *const SearchConfig,
        ctx: usize,
    ) -> i32 {
        // SAFETY: Caller guarantees `searcher` is null or a readable `EntityKey`.
        let Some(entity) = (unsafe { entity_in(searcher) }) else { return E_INVALIDARG };
        // SAFETY: Caller guarantees `config` satisfies `mp_find_lobbies_impl`.
        unsafe { mp_find_lobbies_impl(entity, config, ctx) }
    }
}

crate::sys::ffi::ffi_fn! {
    /// # Safety
    ///
    /// `config`, if non-null, must point to a readable `SearchConfig`.
    pub(super) unsafe extern "system" fn mp_find_lobbies_with_entity_handle(
        _0: usize,
        searcher: usize,
        config: *const SearchConfig,
        ctx: usize,
    ) -> i32 {
        let Some(entity) = crate::playfab::common::resolve_entity_handle(searcher) else { return E_INVALIDARG };
        // SAFETY: Caller guarantees `config` satisfies `mp_find_lobbies_impl`.
        unsafe { mp_find_lobbies_impl(entity, config, ctx) }
    }
}

fn mp_start_listening_impl(entity: (String, String)) -> i32 {
    let mut s = crate::playfab::common::lock_sdk(&STATE, "playfab.mp.state");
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
    /// # Safety
    ///
    /// `entity`, if non-null, must point to a readable `EntityKey`.
    pub(super) unsafe extern "system" fn mp_start_listening(_0: usize, entity: *const EntityKey) -> i32 {
        // SAFETY: Caller guarantees `entity` is null or a readable `EntityKey`.
        let Some(entity) = (unsafe { entity_in(entity) }) else { return E_INVALIDARG };
        mp_start_listening_impl(entity)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(in crate::playfab::mp) extern "system" fn mp_start_listening_with_entity_handle(_0: usize, entity: usize) -> i32 {
        let Some(entity) = crate::playfab::common::resolve_entity_handle(entity) else { return E_INVALIDARG };
        mp_start_listening_impl(entity)
    }
}

fn mp_stop_listening_impl(entity: (String, String)) -> i32 {
    let mut s = crate::playfab::common::lock_sdk(&STATE, "playfab.mp.state");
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
    /// # Safety
    ///
    /// `entity`, if non-null, must point to a readable `EntityKey`.
    pub(super) unsafe extern "system" fn mp_stop_listening(_0: usize, entity: *const EntityKey) -> i32 {
        // SAFETY: Caller guarantees `entity` is null or a readable `EntityKey`.
        let Some(entity) = (unsafe { entity_in(entity) }) else { return E_INVALIDARG };
        mp_stop_listening_impl(entity)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(in crate::playfab::mp) extern "system" fn mp_stop_listening_with_entity_handle(_0: usize, entity: usize) -> i32 {
        let Some(entity) = crate::playfab::common::resolve_entity_handle(entity) else { return E_INVALIDARG };
        mp_stop_listening_impl(entity)
    }
}

/// # Safety
///
/// `out`, if non-null, must point to writable storage for a `usize`.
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
    crate::playfab::common::lock_sdk(&STATE, "playfab.mp.state")
        .tickets
        .insert(
            h,
            TicketObj {
                id_c: cstring(&id),
                id: id.clone(),
                queue: queue.to_string(),
                ctx,
                status: TICKET_CREATING,
                outcome: None,
                done: false,
                details: None,
            },
        );
    watch_ticket(h, id);
    // SAFETY: `put` checks for null; caller guarantees writable storage when non-null.
    unsafe { put(out, h) };
    S_OK
}

/// # Safety
///
/// `attributes` must be null or point to a readable UTF-8 C string pointer; `config` must be
/// non-null and point to a readable `TicketConfig`; `out` must be null or writable storage.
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
        // SAFETY: `attributes` is non-null; caller guarantees a readable pointer to a C string.
        unsafe { text(*attributes as *const c_char) }
    };
    // SAFETY: `config` was checked non-null; caller guarantees a readable `TicketConfig`.
    let c = unsafe { &*config };
    // SAFETY: Caller guarantees `c.queue` is null or a readable NUL-terminated UTF-8 string.
    let queue = unsafe { text(c.queue as *const c_char) };
    let timeout = if c.timeout == 0 {
        120.0
    } else {
        f64::from(c.timeout)
    };
    // SAFETY: Caller guarantees `out` is null or writable storage for `usize`.
    unsafe { open_and_watch_ticket(&entity, &queue, &data, timeout, ctx, out) }
}

crate::sys::ffi::ffi_fn! {
    /// # Safety
    ///
    /// `users`, `attributes`, and `config` must point to readable ABI inputs when non-null;
    /// `out`, if non-null, must be writable storage for `usize`.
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
        // SAFETY: `users` was checked non-null with `user_count > 0`.
        let Some(entity) = (unsafe { entity_in(users) }) else { return E_INVALIDARG };
        // SAFETY: Caller guarantees `attributes`, `config`, and `out` satisfy `mp_create_ticket_impl`.
        unsafe { mp_create_ticket_impl(entity, attributes, config, ctx, out) }
    }
}

crate::sys::ffi::ffi_fn! {
    /// # Safety
    ///
    /// `users`, `attributes`, and `config` must point to readable ABI inputs when non-null;
    /// `out`, if non-null, must be writable storage for `usize`.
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
        // SAFETY: `users` was checked non-null with `user_count > 0`.
        let first = unsafe { *users };
        let Some(entity) = crate::playfab::common::resolve_entity_handle(first) else { return E_INVALIDARG };
        // SAFETY: Caller guarantees `attributes`, `config`, and `out` satisfy `mp_create_ticket_impl`.
        unsafe { mp_create_ticket_impl(entity, attributes, config, ctx, out) }
    }
}

/// # Safety
///
/// `attributes`, `ticket_id`, and `queue_name`, if non-null, must point to readable ABI inputs;
/// `out`, if non-null, must be writable storage for `usize`.
unsafe fn mp_join_ticket_from_id_impl(
    entity: (String, String),
    attributes: *const usize,
    ticket_id: *const c_char,
    queue_name: *const c_char,
    ctx: usize,
    out: *mut usize,
) -> i32 {
    // SAFETY: Caller guarantees `ticket_id` is null or a readable UTF-8 C string.
    let tid = unsafe { text(ticket_id) };
    // SAFETY: Caller guarantees `queue_name` is null or a readable UTF-8 C string.
    let queue = unsafe { text(queue_name) };
    if tid.is_empty() || queue.is_empty() {
        return E_INVALIDARG;
    }
    let data = if attributes.is_null() {
        String::new()
    } else {
        // SAFETY: `attributes` is non-null; caller guarantees a readable pointer to a C string.
        unsafe { text(*attributes as *const c_char) }
    };
    log!("pfmp-lan join ticket {tid} queue={queue} as {}", entity.0);
    // Reuse an existing local ticket with the requested id when present so polling tracks `tid`
    // rather than silently minting an unrelated ticket. Check and insert under a single lock.
    let existing_handle = {
        let mut s = crate::playfab::common::lock_sdk(&STATE, "playfab.mp.state");
        if s.tickets.values().any(|t| t.id == tid && t.queue == queue) {
            let h = handle();
            s.tickets.insert(
                h,
                TicketObj {
                    id_c: cstring(&tid),
                    id: tid.clone(),
                    queue: queue.clone(),
                    ctx,
                    status: TICKET_CREATING,
                    outcome: None,
                    done: false,
                    details: None,
                },
            );
            Some(h)
        } else {
            None
        }
    };
    if let Some(h) = existing_handle {
        watch_ticket(h, tid);
        // SAFETY: `put` checks for null; caller guarantees writable storage when non-null.
        unsafe { put(out, h) };
        return S_OK;
    }
    let Some(lan) = net::lan() else {
        return E_FAIL;
    };
    let Some(lobby) = lan.lobby(&tid) else {
        log!("pfmp-lan join ticket {tid}: not found on LAN");
        return E_FAIL;
    };
    let h = handle();
    crate::playfab::common::lock_sdk(&STATE, "playfab.mp.state")
        .tickets
        .insert(
            h,
            TicketObj {
                id_c: cstring(&tid),
                id: tid.clone(),
                queue,
                ctx,
                status: TICKET_CREATING,
                outcome: None,
                done: false,
                details: None,
            },
        );
    let my_entity = entity.0;
    let peer_entity = lobby
        .attr("entity")
        .map(|a| a.value.text())
        .unwrap_or_default();
    let peer_data = lobby
        .attr("data")
        .map(|a| a.value.text())
        .unwrap_or_default();
    let set_outcome = move |outcome: Poll| {
        if let Some(t) = crate::playfab::common::lock_sdk(&STATE, "playfab.mp.state")
            .tickets
            .get_mut(&h)
            && t.outcome.is_none()
        {
            t.outcome = Some(outcome);
        }
    };
    crate::playfab::mp::search::spawn_watcher(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
        loop {
            std::thread::sleep(std::time::Duration::from_millis(750));
            let active = crate::playfab::common::lock_sdk(&STATE, "playfab.mp.state")
                .tickets
                .get(&h)
                .is_some_and(|t| !t.done && t.outcome.is_none());
            if !active {
                return;
            }
            let Some(lan) = net::lan() else {
                set_outcome(Poll::Ended("Lost"));
                return;
            };
            if let Some(l) = lan.lobby(&tid) {
                let mid = l.attr("match").map(|a| a.value.text()).unwrap_or_default();
                if !mid.is_empty() {
                    let members = if peer_entity.is_empty() {
                        vec![(my_entity, data)]
                    } else {
                        vec![(peer_entity, peer_data), (my_entity, data)]
                    };
                    set_outcome(Poll::Matched(mid, members));
                    return;
                }
            } else {
                set_outcome(Poll::Ended("Lost"));
                return;
            }
            if std::time::Instant::now() >= deadline {
                set_outcome(Poll::Ended("Timeout"));
                return;
            }
        }
    });
    // SAFETY: `put` checks for null; caller guarantees writable storage when non-null.
    unsafe { put(out, h) };
    S_OK
}

crate::sys::ffi::ffi_fn! {
    /// # Safety
    ///
    /// `users`, `attributes`, `ticket_id`, and `queue_name`, if non-null, must point to readable
    /// ABI inputs; `out`, if non-null, must be writable storage for `usize`.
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
        // SAFETY: `users` was checked non-null with `user_count > 0`.
        let Some(entity) = (unsafe { entity_in(users) }) else { return E_INVALIDARG };
        // SAFETY: Caller guarantees remaining pointers satisfy `mp_join_ticket_from_id_impl`.
        unsafe { mp_join_ticket_from_id_impl(entity, attributes, ticket_id, queue_name, ctx, out) }
    }
}

crate::sys::ffi::ffi_fn! {
    /// # Safety
    ///
    /// `users`, `attributes`, `ticket_id`, and `queue_name`, if non-null, must point to readable
    /// ABI inputs; `out`, if non-null, must be writable storage for `usize`.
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
        // SAFETY: `users` was checked non-null with `user_count > 0`.
        let first = unsafe { *users };
        let Some(entity) = crate::playfab::common::resolve_entity_handle(first) else { return E_INVALIDARG };
        // SAFETY: Caller guarantees remaining pointers satisfy `mp_join_ticket_from_id_impl`.
        unsafe { mp_join_ticket_from_id_impl(entity, attributes, ticket_id, queue_name, ctx, out) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CString;

    #[test]
    fn ticket_reuse_requires_matching_queue_name() {
        let tid = format!("tid-queue-test-{}", handle());
        let h = handle();
        crate::playfab::common::lock_sdk(&STATE, "playfab.mp.state")
            .tickets
            .insert(
                h,
                TicketObj {
                    id_c: cstring(&tid),
                    id: tid.clone(),
                    queue: "queue-a".into(),
                    ctx: 0,
                    status: TICKET_CREATING,
                    outcome: None,
                    done: false,
                    details: None,
                },
            );
        let tid_c = CString::new(tid.clone()).expect("cstring");
        let queue_a = CString::new("queue-a").expect("cstring");
        let queue_b = CString::new("queue-b").expect("cstring");
        let mut out_a = 0usize;
        let mut out_b = 0usize;
        // SAFETY: All CStrings and stack output pointers are valid for the duration of the calls.
        let (rc_a, rc_b) = unsafe {
            (
                mp_join_ticket_from_id_impl(
                    ("e1".into(), "title_player_account".into()),
                    std::ptr::null(),
                    tid_c.as_ptr(),
                    queue_a.as_ptr(),
                    0,
                    &mut out_a,
                ),
                mp_join_ticket_from_id_impl(
                    ("e1".into(), "title_player_account".into()),
                    std::ptr::null(),
                    tid_c.as_ptr(),
                    queue_b.as_ptr(),
                    0,
                    &mut out_b,
                ),
            )
        };
        assert_eq!(rc_a, S_OK);
        assert_ne!(out_a, 0);
        assert_eq!(rc_b, E_FAIL);
        assert_eq!(out_b, 0);
        let mut s = crate::playfab::common::lock_sdk(&STATE, "playfab.mp.state");
        s.tickets.remove(&h);
        s.tickets.remove(&out_a);
    }
}
