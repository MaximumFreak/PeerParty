use super::*;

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
    (max, migration, access): (u32, u32, u32),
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

// ---- lobby operations ----

fn lobby_leave_impl(lobby: usize, who: Option<(String, String)>, ctx: usize) -> i32 {
    let mut s = crate::playfab::common::lock_sdk(&STATE, "playfab.mp.state");
    let Some(l) = s.lobbies.get(&lobby) else {
        return E_INVALIDARG;
    };
    if matches!(l.phase, Phase::Gone) {
        return S_OK;
    }
    if let Some(lan) = net::lan() {
        let _ = lan.leave(&l.id);
    }
    let user_ptr = who.map_or(0, |(e, t)| key_ref(&e, &t) as *const EntityKey as usize);
    log!("pfmp-lan leave lobby {}", l.id);
    s.gone(lobby, Some(LOCAL_LEFT), Some((user_ptr, ctx)));
    S_OK
}

crate::sys::ffi::ffi_fn! {
    /// # Safety
    ///
    /// `user`, if non-null, must point to a readable `EntityKey` with valid UTF-8 string pointers.
    pub(super) unsafe extern "system" fn lobby_leave(lobby: usize, user: *const EntityKey, ctx: usize) -> i32 {
        // SAFETY: Caller guarantees `user` is null or a readable `EntityKey`.
        let who = unsafe { entity_in(user) };
        lobby_leave_impl(lobby, who, ctx)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) extern "system" fn lobby_leave_with_entity_handle(lobby: usize, user: usize, ctx: usize) -> i32 {
        let who = if user == 0 {
            None
        } else {
            let Some(entity) = crate::playfab::common::resolve_entity_handle(user) else {
                return E_INVALIDARG;
            };
            Some(entity)
        };
        lobby_leave_impl(lobby, who, ctx)
    }
}

/// # Safety
///
/// `prop_keys` (and non-zero `prop_values`) must point to at least `prop_count` readable
/// NUL-terminated UTF-8 string pointers.
unsafe fn lobby_add_member_impl(
    lobby: usize,
    entity: (String, String),
    prop_count: u32,
    prop_keys: usize,
    prop_values: usize,
    ctx: usize,
) -> i32 {
    let Some(lan) = net::lan() else { return E_FAIL };
    let mut s = crate::playfab::common::lock_sdk(&STATE, "playfab.mp.state");
    let Some(l) = s.lobbies.get(&lobby) else {
        return E_INVALIDARG;
    };
    if matches!(l.phase, Phase::Gone) {
        return E_INVALIDARG;
    }
    let id = l.id.clone();
    // SAFETY: Caller guarantees `prop_keys` and non-zero `prop_values` hold `prop_count` readable strings.
    let props = unsafe { pairs(prop_count, prop_keys, prop_values) };
    let set: Vec<Attr> = props
        .iter()
        .filter_map(|(k, v)| v.as_ref().map(|v| str_attr(format!("m:{k}"), v, false)))
        .collect();
    let mut result = S_OK;
    if !set.is_empty() {
        if lan.update(&id, None, &set, &[]).is_ok() {
            if let Some(obj) = s.lobbies.get_mut(&lobby) {
                for a in set {
                    peerparty_core::set_attr(&mut obj.member_attrs, a);
                }
                obj.dirty = true;
            }
        } else {
            result = E_LOBBY_NOT_FOUND;
        }
    }
    log!(
        "pfmp-lan add member {} to lobby {id}: {result:#x}",
        entity.0
    );
    s.lobby_changes.push(
        MemberOpCompleted {
            ty: ADD_MEMBER_COMPLETED,
            result,
            lobby,
            member: key(&entity.0, &entity.1),
            ctx,
        },
        Vec::new(),
    );
    S_OK
}

crate::sys::ffi::ffi_fn! {
    /// # Safety
    ///
    /// `user` must point to a readable `EntityKey`; `prop_keys` and non-zero `prop_values` must
    /// point to at least `prop_count` readable NUL-terminated UTF-8 string pointers.
    pub(super) unsafe extern "system" fn lobby_add_member(
        lobby: usize,
        user: *const EntityKey,
        prop_count: u32,
        prop_keys: usize,
        prop_values: usize,
        ctx: usize,
    ) -> i32 {
        // SAFETY: Caller guarantees `user` is null or a readable `EntityKey`.
        let Some(entity) = (unsafe { entity_in(user) }) else {
            return E_INVALIDARG;
        };
        // SAFETY: Caller guarantees the property arrays hold `prop_count` readable string pointers.
        unsafe { lobby_add_member_impl(lobby, entity, prop_count, prop_keys, prop_values, ctx) }
    }
}

crate::sys::ffi::ffi_fn! {
    /// # Safety
    ///
    /// `prop_keys` and non-zero `prop_values` must point to at least `prop_count` readable
    /// NUL-terminated UTF-8 string pointers.
    pub(super) unsafe extern "system" fn lobby_add_member_with_entity_handle(
        lobby: usize,
        user: usize,
        prop_count: u32,
        prop_keys: usize,
        prop_values: usize,
        ctx: usize,
    ) -> i32 {
        let Some(entity) = crate::playfab::common::resolve_entity_handle(user) else {
            return E_INVALIDARG;
        };
        // SAFETY: Caller guarantees the property arrays hold `prop_count` readable string pointers.
        unsafe { lobby_add_member_impl(lobby, entity, prop_count, prop_keys, prop_values, ctx) }
    }
}

/// What the REST API's `UpdateLobby` asks (playfab/api.rs). A None value deletes the key.
#[derive(Default)]
pub(crate) struct RestUpdate {
    pub max: Option<u32>,
    pub access: Option<String>,
    pub locked: Option<bool>,
    pub search: Vec<(String, Option<String>)>,
    pub props: Vec<(String, Option<String>)>,
    pub member: Vec<(String, Option<String>)>,
    pub owner: Option<String>,
}

fn split_member_changes(changes: &[(String, Option<String>)]) -> (Vec<Attr>, Vec<String>) {
    let set = changes
        .iter()
        .filter_map(|(k, v)| v.as_ref().map(|v| str_attr(format!("m:{k}"), v, false)))
        .collect();
    let remove = changes
        .iter()
        .filter(|(_, v)| v.is_none())
        .map(|(k, _)| format!("m:{k}"))
        .collect();
    (set, remove)
}

fn apply_member_attrs(obj: &mut LobbyObj, set: Vec<Attr>, remove: &[String]) {
    for a in set {
        peerparty_core::set_attr(&mut obj.member_attrs, a);
    }
    for k in remove {
        peerparty_core::remove_attr(&mut obj.member_attrs, k);
    }
}

fn apply_lobby_meta(
    now: &mut Lobby,
    max: Option<u32>,
    access: Option<u32>,
    lock: Option<&str>,
    search: &[(String, Option<String>)],
    props: &[(String, Option<String>)],
    owner: Option<&str>,
) -> Option<PeerId> {
    if let Some(m) = max {
        now.max_members = m.clamp(2, 128);
    }
    if let Some(a) = access {
        now.permission = permission_of(a);
        peerparty_core::set_attr(&mut now.attrs, str_attr("acc".into(), &a.to_string(), true));
    }
    if let Some(l) = lock {
        peerparty_core::set_attr(&mut now.attrs, str_attr("lock".into(), l, true));
    }
    apply(&mut now.attrs, "s:", true, search);
    apply(&mut now.attrs, "l:", false, props);
    owner.and_then(|o| {
        now.members
            .iter()
            .find(|m| member_entity(m).is_some_and(|(e, _)| e.eq_ignore_ascii_case(o)))
            .map(|m| m.id)
    })
}

/// The REST API's `UpdateLobby` on a lobby this copy is in: what `PFLobbyPostUpdate`
/// does, minus the completion (the HTTP answer is the result). Err: PlayFab's error name.
pub(crate) fn rest_update(id: &str, u: RestUpdate) -> Result<(), &'static str> {
    let lan = net::lan().ok_or("LobbyNotFound")?;
    let mut s = crate::playfab::common::lock_sdk(&STATE, "playfab.mp.state");
    // A lobby the library holds, or one the web API made or joined (no library object).
    let h = s.lobby_of(id);
    let mut fetched = None;
    if h.is_none() {
        let l = lan.lobby(id);
        if !l.as_ref().is_some_and(|l| l.namespace == NS) {
            return Err("LobbyNotFound");
        }
        fetched = l;
    }
    let mut edited = None;
    let mut promote = None;
    if u.max.is_some()
        || u.access.is_some()
        || u.locked.is_some()
        || !u.search.is_empty()
        || !u.props.is_empty()
        || u.owner.is_some()
    {
        if !lan.is_owner(id) {
            return Err("LobbyPlayerNotOwner");
        }
        let mut now = match fetched.take() {
            Some(l) => l,
            None => lan.lobby(id).ok_or("LobbyNotFound")?,
        };
        promote = apply_lobby_meta(
            &mut now,
            u.max,
            u.access.as_deref().map(access_of),
            u.locked.map(|locked| if locked { "1" } else { "0" }),
            &u.search,
            &u.props,
            u.owner.as_deref(),
        );
        trace("UpdateLobby (web API)", || {
            format!("{id} search={:?} props={:?}", u.search, u.props)
        });
        edited = Some(now);
    }
    let (set, remove) = split_member_changes(&u.member);
    lan.update(id, edited.as_ref(), &set, &remove)
        .map_err(|_| "LobbyNotFound")?;
    if let Some(obj) = h.and_then(|h| s.lobbies.get_mut(&h)) {
        apply_member_attrs(obj, set, &remove);
        obj.dirty = true;
    }
    if let Some(peer) = promote {
        let _ = lan.promote(id, peer);
    }
    Ok(())
}

// ---- the web API's lobby calls (playfab/api.rs) ----
//
// Games that make and join lobbies through PlayFab's REST API get the same LAN lobbies
// as the library's, so one copy can use the library and another the web API (or one
// game both). There's no library object for these: GetLobby, UpdateLobby, LeaveLobby
// and the rest work on the LAN lobby itself.

/// PFLobbyAccessPolicy from the web API's name.
pub(super) fn access_of(name: &str) -> u32 {
    match name {
        "Friends" => ACCESS_FRIENDS,
        "Private" => ACCESS_PRIVATE,
        _ => 0,
    }
}

/// PFLobbyOwnerMigrationPolicy from the web API's name.
pub(super) fn migration_of(name: &str) -> u32 {
    match name {
        "Manual" => 1,
        "None" => 2,
        "Server" => 3,
        _ => 0,
    }
}

/// The settings of a lobby the web API makes or joins.
pub(crate) struct RestCreate {
    pub member: (String, String),
    pub max: u32,
    pub access: String,
    pub migration: String,
    pub search: Vec<(String, Option<String>)>,
    pub props: Vec<(String, Option<String>)>,
    pub member_data: Vec<(String, Option<String>)>,
}

/// `CreateLobby`: a new LAN lobby with the creator in it. Its id.
pub(crate) fn rest_create(c: RestCreate) -> Result<String, &'static str> {
    let lan = net::lan().ok_or("ServiceUnavailable")?;
    let id = new_guid();
    let mine = member_attrs(&c.member, &c.member_data);
    let lobby = new_lobby(
        &id,
        lan,
        (c.max, migration_of(&c.migration), access_of(&c.access)),
        &c.search,
        &c.props,
        mine,
    );
    match lan.create_lobby(lobby) {
        Ok(_) => {
            log!(
                "pfmp-lan create lobby {id} through the web API max={} access={} search={:?}",
                c.max,
                c.access,
                c.search
            );
            Ok(id)
        }
        Err(e) => {
            log!("pfmp-lan could not create lobby through the web API: {e:?}");
            Err("LobbyCreateFailed")
        }
    }
}

/// Waits until this copy is in lobby `id`, or its join failed.
pub(super) fn wait_joined(lan: &Lan, id: &str, wait: Duration) -> Result<(), &'static str> {
    net::subscribe(net::Front::PlayFab);
    let deadline = Instant::now() + wait;
    let mut last_wait = None;
    loop {
        if lan
            .lobby(id)
            .is_some_and(|l| l.members.iter().any(|m| m.id == lan.me()))
        {
            return Ok(());
        }
        // Other requests' searches and joins wait in the same queue (net::take_one).
        let mine = |e: &Event| matches!(e, Event::JoinDone { lobby, .. } if lobby == id);
        if let Some(Event::JoinDone { result, .. }) =
            net::take_one(net::Front::PlayFab, mine, pf_common::waited_for)
            && result != JoinResult::Ok
        {
            return Err(match result {
                JoinResult::Full => "LobbyFull",
                JoinResult::NotAllowed => "LobbyNotJoinable",
                _ => "LobbyNotFound",
            });
        }
        let Some(elapsed) = pf_common::wait_after_miss(deadline, last_wait) else {
            break;
        };
        last_wait = Some(elapsed);
    }
    Err("LobbyNotFound")
}

/// `JoinLobby`: joins the LAN lobby a connection string names. Its id.
pub(crate) fn rest_join(
    connection: &str,
    member: (String, String),
    data: Vec<(String, Option<String>)>,
) -> Result<String, &'static str> {
    let lan = net::lan().ok_or("ServiceUnavailable")?;
    let id = connection
        .strip_prefix(CONNECT_PREFIX)
        .unwrap_or(connection)
        .to_string();
    if id.is_empty() {
        return Err("InvalidParams");
    }
    match lan.join_by_id(NS, &id) {
        Ok(()) | Err(peerparty_core::LobbyError::AlreadyIn) => {}
        Err(e) => {
            log!("pfmp-lan join {id} through the web API: {e:?}");
            return Err("LobbyNotFound");
        }
    }
    wait_joined(lan, &id, Duration::from_secs(10))?;
    let _ = lan.update(&id, None, &member_attrs(&member, &data), &[]);
    log!(
        "pfmp-lan joined lobby {id} through the web API as {}",
        member.0
    );
    Ok(id)
}

/// Parses a PlayFab arrangement string (`LBA-<creator>-<match>` or bare `<match>`)
/// into `(optional_creator, internal_lobby_id)`. Returns `None` for empty or malformed input.
pub(super) fn parse_arranged(arrangement: &str) -> Option<(Option<String>, String)> {
    if arrangement.is_empty() {
        return None;
    }
    match arrangement
        .strip_prefix(ARRANGED_PREFIX)
        .and_then(|r| r.split_once('-'))
    {
        Some(("", _)) | Some((_, "")) => None,
        Some((creator, m)) => Some((Some(creator.to_string()), format!("arranged-{m}"))),
        None => Some((None, format!("arranged-{arrangement}"))),
    }
}

/// `JoinArrangedLobby`: the lobby an arrangement string names, made by whoever the
/// string names (`LBA-<creator>-<match>`, as PeerParty's matches give) or by the first
/// copy to find nobody there.
pub(crate) fn rest_join_arranged(arrangement: &str, c: RestCreate) -> Result<String, &'static str> {
    let lan = net::lan().ok_or("ServiceUnavailable")?;
    let (creator, id) = parse_arranged(arrangement).ok_or("InvalidParams")?;
    let mine = member_attrs(&c.member, &c.member_data);
    let create = || {
        let lobby = new_lobby(
            &id,
            lan,
            (c.max, migration_of(&c.migration), access_of(&c.access)),
            &[],
            &[],
            mine.clone(),
        );
        match lan.create_lobby(lobby) {
            Ok(_) | Err(peerparty_core::LobbyError::AlreadyIn) => Ok(()),
            Err(_) => Err("LobbyCreateFailed"),
        }
    };
    log!(
        "pfmp-lan join arranged lobby {id} through the web API (creator {})",
        creator.as_deref().unwrap_or("whoever is first")
    );
    if creator
        .as_deref()
        .is_some_and(|cr| cr.eq_ignore_ascii_case(&c.member.0))
    {
        create()?;
        return Ok(id);
    }
    let deadline = Instant::now()
        + if creator.is_some() {
            ARRANGED_WAIT
        } else {
            ARRANGED_HEAD_START
        };
    let member = |lan: &Lan| {
        lan.lobby(&id)
            .is_some_and(|l| l.members.iter().any(|m| m.id == lan.me()))
    };
    loop {
        // A join still in flight from the last try is held as `AlreadyIn`: keep waiting
        // on it rather than skipping the wait until the deadline.
        let asked = matches!(
            lan.join_by_id(NS, &id),
            Ok(()) | Err(peerparty_core::LobbyError::AlreadyIn)
        );
        if asked && wait_joined(lan, &id, Duration::from_secs(1)).is_ok() {
            let _ = lan.update(&id, None, &mine, &[]);
            return Ok(id);
        }
        if Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    if member(lan) {
        let _ = lan.update(&id, None, &mine, &[]);
        return Ok(id);
    }
    if creator.is_some() {
        return Err("LobbyNotFound");
    }
    // A join nobody has answered yet still holds the id; drop it, or creating the
    // lobby would find it "already in" and this copy would host nothing.
    let _ = lan.leave(&id);
    create()?;
    Ok(id)
}

/// `DeleteLobby`: the owner ends the lobby for everyone.
pub(crate) fn rest_delete(id: &str) -> Result<(), &'static str> {
    let lan = net::lan().ok_or("ServiceUnavailable")?;
    if !lan.lobby(id).is_some_and(|l| l.namespace == NS) {
        return Err("LobbyNotFound");
    }
    if !lan.is_owner(id) {
        return Err("LobbyPlayerNotOwner");
    }
    lan.destroy(id).map_err(|_| "LobbyNotFound")?;
    let mut s = crate::playfab::common::lock_sdk(&STATE, "playfab.mp.state");
    if let Some(h) = s.lobby_of(id) {
        s.gone(h, Some(LOCAL_LEFT), None);
    }
    log!("pfmp-lan deleted lobby {id} through the web API");
    Ok(())
}

/// `RemoveMember`: the owner removes a member (a member removing itself leaves).
pub(crate) fn rest_remove(id: &str, entity: &str) -> Result<(), &'static str> {
    let lan = net::lan().ok_or("ServiceUnavailable")?;
    let l = lan
        .lobby(id)
        .filter(|l| l.namespace == NS)
        .ok_or("LobbyNotFound")?;
    let target = l
        .members
        .iter()
        .find(|m| member_entity(m).is_some_and(|(e, _)| e.eq_ignore_ascii_case(entity)))
        .map(|m| m.id)
        .ok_or("LobbyMemberNotFound")?;
    if target == lan.me() {
        rest_leave(id);
        return Ok(());
    }
    if !lan.is_owner(id) {
        return Err("LobbyPlayerNotOwner");
    }
    lan.kick(id, target).map_err(|_| "LobbyMemberNotFound")?;
    log!("pfmp-lan removed {entity} from lobby {id} through the web API");
    Ok(())
}

/// `InviteToLobby`: a LAN invite to the lobby for the player with that entity id.
pub(crate) fn rest_invite(id: &str, invitee: &str) -> Result<(), &'static str> {
    let lan = net::lan().ok_or("ServiceUnavailable")?;
    let want = pf_common::decode_entity_id(invitee).ok_or("InvalidParams")?;
    let peer = lan
        .peers()
        .into_iter()
        .map(|(p, _)| p)
        .find(|p| p.0[..8] == want)
        .ok_or("InvalidParams")?;
    let connect = format!("{CONNECT_PREFIX}{id}");
    lan.invite(Some(peer), &connect, None);
    log!("pfmp-lan invite {invitee} to {connect} through the web API");
    Ok(())
}

/// The REST API's `LeaveLobby`: this copy leaves the LAN lobby, and the library hears it
/// left (member removed, then disconnected), as PlayFab's own notifications would say.
pub(crate) fn rest_leave(id: &str) {
    if let Some(lan) = net::lan()
        && lan.lobby(id).is_some_and(|l| l.namespace == NS)
    {
        let _ = lan.leave(id);
    }
    let mut s = crate::playfab::common::lock_sdk(&STATE, "playfab.mp.state");
    if let Some(h) = s.lobby_of(id) {
        log!("pfmp-lan left lobby {id} through the web API");
        s.gone(h, Some(LOCAL_LEFT), None);
    }
}

pub(super) fn apply(
    attrs: &mut Vec<Attr>,
    prefix: &str,
    public: bool,
    changes: &[(String, Option<String>)],
) {
    for (k, v) in changes {
        let key = format!("{prefix}{k}");
        match v {
            Some(v) => peerparty_core::set_attr(attrs, str_attr(key, v, public)),
            None => {
                peerparty_core::remove_attr(attrs, &key);
            }
        }
    }
}

/// # Safety
///
/// `update`, if non-null, must point to a readable `DataUpdate` with valid nested pointers;
/// `member_update`, if non-null, must point to a readable `MemberDataUpdate` with valid arrays.
unsafe fn lobby_post_update_impl(
    lobby: usize,
    who: Option<(String, String)>,
    update: *const DataUpdate,
    member_update: *const MemberDataUpdate,
    ctx: usize,
) -> i32 {
    let Some(lan) = net::lan() else { return E_FAIL };
    let mut s = crate::playfab::common::lock_sdk(&STATE, "playfab.mp.state");
    let Some(l) = s.lobbies.get(&lobby) else {
        return E_INVALIDARG;
    };
    if matches!(l.phase, Phase::Gone) {
        return E_INVALIDARG;
    }
    let id = l.id.clone();
    let me = who.unwrap_or_else(|| (l.entity.clone(), l.ty.clone()));
    let member_changes = if member_update.is_null() {
        Vec::new()
    } else {
        // SAFETY: Caller guarantees `member_update` points to a readable `MemberDataUpdate`.
        let m = unsafe { &*member_update };
        // SAFETY: Caller guarantees `m.keys` and non-zero `m.values` hold `m.count` readable strings.
        unsafe { pairs(m.count, m.keys, m.values) }
    };
    let mut result = S_OK;
    let mut edited = None;
    let mut promote = None;
    if !update.is_null() {
        // SAFETY: Caller guarantees `update` points to a readable `DataUpdate`.
        let u = unsafe { &*update };
        if !lan.is_owner(&id) {
            result = E_ACCESSDENIED;
        } else if let Some(mut lobby_now) = lan.lobby(&id) {
            // SAFETY: Non-zero `u.max_members`, `u.access`, and `u.lock` point to readable `u32`s per the PlayFab ABI.
            let max = (u.max_members != 0)
                .then(|| unsafe { std::ptr::read_unaligned(u.max_members as *const u32) });
            // SAFETY: Same ABI contract for `u.access`.
            let access = (u.access != 0)
                .then(|| unsafe { std::ptr::read_unaligned(u.access as *const u32) });
            // SAFETY: Same ABI contract for `u.lock`.
            let lock = (u.lock != 0)
                .then(|| unsafe { std::ptr::read_unaligned(u.lock as *const u32) }.to_string());
            // SAFETY: Caller guarantees `u.search_*` and `u.lobby_*` hold valid readable string arrays.
            let search = unsafe { pairs(u.search_count, u.search_keys, u.search_values) };
            // SAFETY: Caller guarantees `u.lobby_keys` and non-zero `u.lobby_values` hold `u.lobby_count` strings.
            let props = unsafe { pairs(u.lobby_count, u.lobby_keys, u.lobby_values) };
            // SAFETY: Caller guarantees `u.new_owner` is null or a readable `EntityKey`.
            let owner = unsafe { entity_in(u.new_owner as *const EntityKey) }.map(|(o, _)| o);
            promote = apply_lobby_meta(
                &mut lobby_now,
                max,
                access,
                lock.as_deref(),
                &search,
                &props,
                owner.as_deref(),
            );
            trace("PFLobbyPostUpdate lobby", || {
                format!("{id} search={search:?} props={props:?}")
            });
            edited = Some(lobby_now);
        }
    }
    if result == S_OK {
        let (set, remove) = split_member_changes(&member_changes);
        if !member_changes.is_empty() {
            trace("PFLobbyPostUpdate member", || {
                format!("{id} {member_changes:?}")
            });
        }
        if lan.update(&id, edited.as_ref(), &set, &remove).is_ok() {
            if let Some(obj) = s.lobbies.get_mut(&lobby) {
                apply_member_attrs(obj, set, &remove);
            }
            if let Some(peer) = promote {
                let _ = lan.promote(&id, peer);
            }
        } else {
            result = E_LOBBY_NOT_FOUND;
        }
    }
    s.lobby_changes.push(
        MemberOpCompleted {
            ty: POST_UPDATE_COMPLETED,
            result,
            lobby,
            member: key(&me.0, &me.1),
            ctx,
        },
        Vec::new(),
    );
    // The owner's own edit raises no LAN event; members' do, but checking is cheap.
    if result == S_OK
        && let Some(obj) = s.lobbies.get_mut(&lobby)
    {
        obj.dirty = true;
    }
    S_OK
}

crate::sys::ffi::ffi_fn! {
    /// # Safety
    ///
    /// `user`, `update`, and `member_update`, if non-null, must point to readable ABI structs
    /// with valid nested string pointers.
    pub(super) unsafe extern "system" fn lobby_post_update(
        lobby: usize,
        user: *const EntityKey,
        update: *const DataUpdate,
        member_update: *const MemberDataUpdate,
        ctx: usize,
    ) -> i32 {
        // SAFETY: Caller guarantees `user` is null or a readable `EntityKey`.
        let who = unsafe { entity_in(user) };
        // SAFETY: Caller guarantees `update` and `member_update` are null or valid readable structs.
        unsafe { lobby_post_update_impl(lobby, who, update, member_update, ctx) }
    }
}

crate::sys::ffi::ffi_fn! {
    /// # Safety
    ///
    /// `update` and `member_update`, if non-null, must point to readable ABI structs with
    /// valid nested string pointers.
    pub(super) unsafe extern "system" fn lobby_post_update_with_entity_handle(
        lobby: usize,
        user: usize,
        update: *const DataUpdate,
        member_update: *const MemberDataUpdate,
        ctx: usize,
    ) -> i32 {
        let Some(who) = crate::playfab::common::resolve_entity_handle(user) else {
            return E_INVALIDARG;
        };
        // SAFETY: Caller guarantees `update` and `member_update` are null or valid readable structs.
        unsafe { lobby_post_update_impl(lobby, Some(who), update, member_update, ctx) }
    }
}

crate::sys::ffi::ffi_fn! {
    /// # Safety
    ///
    /// `target`, if non-null, must point to a readable `EntityKey` with valid UTF-8 string pointers.
    pub(super) unsafe extern "system" fn lobby_force_remove(lobby: usize, target: *const EntityKey, _prevent_rejoin: u8, ctx: usize) -> i32 {
        let Some(lan) = net::lan() else { return E_FAIL };
        // SAFETY: Caller guarantees `target` is null or a readable `EntityKey`.
        let Some(target) = (unsafe { entity_in(target) }) else { return E_INVALIDARG };
        let mut s = crate::playfab::common::lock_sdk(&STATE, "playfab.mp.state");
        let Some(l) = s.lobbies.get(&lobby) else { return E_INVALIDARG };
        if matches!(l.phase, Phase::Gone) {
            return E_INVALIDARG;
        }
        let peer = l.view.member(&target.0).map(|m| m.peer);
        let result = match peer {
            Some(p) if lan.kick(&l.id, p).is_ok() => S_OK,
            Some(_) => E_ACCESSDENIED,
            None => E_INVALIDARG,
        };
        log!("pfmp-lan remove {} from lobby {}: {result:#x}", target.0, l.id);
        s.lobby_changes.push(
            MemberOpCompleted {
                ty: FORCE_REMOVE_COMPLETED,
                result,
                lobby,
                member: key(&target.0, &target.1),
                ctx,
            },
            Vec::new(),
        );
        if let Some(obj) = s.lobbies.get_mut(&lobby) {
            obj.dirty = true;
        }
        S_OK
    }
}

fn lobby_send_invite_impl(
    lobby: usize,
    from: (String, String),
    to: (String, String),
    ctx: usize,
) -> i32 {
    let Some(lan) = net::lan() else { return E_FAIL };
    let mut s = crate::playfab::common::lock_sdk(&STATE, "playfab.mp.state");
    let Some(l) = s.lobbies.get(&lobby) else {
        return E_INVALIDARG;
    };
    if matches!(l.phase, Phase::Gone) {
        return E_INVALIDARG;
    }
    let connect = format!("{CONNECT_PREFIX}{}", l.id);
    let peer = pf_common::decode_entity_id(&to.0).and_then(|want| {
        lan.peers()
            .into_iter()
            .map(|(p, _)| p)
            .find(|p| p.0[..8] == want)
    });
    let result = match peer {
        Some(p) => {
            lan.invite(Some(p), &connect, None);
            S_OK
        }
        None => E_INVALIDARG,
    };
    log!("pfmp-lan invite {} to {connect}: {result:#x}", to.0);
    s.lobby_changes.push(
        SendInviteCompleted {
            ty: SEND_INVITE_COMPLETED,
            result,
            lobby,
            sender: key(&from.0, &from.1),
            invitee: key(&to.0, &to.1),
            ctx,
        },
        Vec::new(),
    );
    S_OK
}

crate::sys::ffi::ffi_fn! {
    /// # Safety
    ///
    /// `sender` and `invitee`, if non-null, must point to readable `EntityKey` structs with
    /// valid UTF-8 string pointers.
    pub(super) unsafe extern "system" fn lobby_send_invite(
        lobby: usize,
        sender: *const EntityKey,
        invitee: *const EntityKey,
        ctx: usize,
    ) -> i32 {
        // SAFETY: Caller guarantees `sender` and `invitee` are null or readable `EntityKey` structs.
        let (Some(from), Some(to)) = (unsafe { entity_in(sender) }, unsafe { entity_in(invitee) }) else {
            return E_INVALIDARG;
        };
        lobby_send_invite_impl(lobby, from, to, ctx)
    }
}

crate::sys::ffi::ffi_fn! {
    /// # Safety
    ///
    /// `invitee`, if non-null, must point to a readable `EntityKey` with valid UTF-8 string pointers.
    pub(super) unsafe extern "system" fn lobby_send_invite_with_entity_handle(
        lobby: usize,
        sender: usize,
        invitee: *const EntityKey,
        ctx: usize,
    ) -> i32 {
        // SAFETY: Caller guarantees `invitee` is null or a readable `EntityKey`.
        let (Some(from), Some(to)) = (
            crate::playfab::common::resolve_entity_handle(sender),
            unsafe { entity_in(invitee) },
        ) else {
            return E_INVALIDARG;
        };
        lobby_send_invite_impl(lobby, from, to, ctx)
    }
}
