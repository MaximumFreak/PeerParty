use super::*;

// ---- IMatchmaking ----

pub(super) fn matchmaking() -> Vec<(&'static str, usize)> {
    vec![
        ("CreateLobby", create_lobby as *const () as usize),
        ("RequestLobbyList", request_lobby_list as *const () as usize),
        (
            "AddRequestLobbyListResultCountFilter",
            add_count_filter as *const () as usize,
        ),
        (
            "AddRequestLobbyListStringFilter",
            add_string_filter as *const () as usize,
        ),
        (
            "AddRequestLobbyListNumericalFilter",
            add_numerical_filter as *const () as usize,
        ),
        (
            "AddRequestLobbyListNearValueFilter",
            add_near_filter as *const () as usize,
        ),
        ("GetLobbyByIndex", get_lobby_by_index as *const () as usize),
        ("JoinLobby", join_lobby as *const () as usize),
        ("LeaveLobby", leave_lobby as *const () as usize),
        (
            "SetMaxNumLobbyMembers",
            set_max_members as *const () as usize,
        ),
        (
            "GetMaxNumLobbyMembers",
            get_max_members as *const () as usize,
        ),
        ("GetNumLobbyMembers", get_num_members as *const () as usize),
        (
            "GetLobbyMemberByIndex",
            get_member_by_index as *const () as usize,
        ),
        ("SetLobbyType", set_lobby_type as *const () as usize),
        ("GetLobbyType", get_lobby_type as *const () as usize),
        ("SetLobbyJoinable", set_lobby_joinable as *const () as usize),
        ("IsLobbyJoinable", is_lobby_joinable as *const () as usize),
        ("RequestLobbyData", request_lobby_data as *const () as usize),
        ("GetLobbyData", get_lobby_data as *const () as usize),
        (
            "GetLobbyDataCopy",
            get_lobby_data_copy as *const () as usize,
        ),
        ("SetLobbyData", set_lobby_data as *const () as usize),
        (
            "GetLobbyDataCount",
            get_lobby_data_count as *const () as usize,
        ),
        (
            "GetLobbyDataByIndex",
            get_lobby_data_by_index as *const () as usize,
        ),
        ("DeleteLobbyData", delete_lobby_data as *const () as usize),
        ("GetLobbyMemberData", get_member_data as *const () as usize),
        (
            "GetLobbyMemberDataCopy",
            get_member_data_copy as *const () as usize,
        ),
        ("SetLobbyMemberData", set_member_data as *const () as usize),
        (
            "GetLobbyMemberDataCount",
            get_member_data_count as *const () as usize,
        ),
        (
            "GetLobbyMemberDataByIndex",
            get_member_data_by_index as *const () as usize,
        ),
        (
            "DeleteLobbyMemberData",
            delete_member_data as *const () as usize,
        ),
        ("GetLobbyOwner", get_lobby_owner as *const () as usize),
        ("SendLobbyMessage", send_lobby_message as *const () as usize),
        ("GetLobbyMessage", get_lobby_message as *const () as usize),
    ]
}

pub(super) fn core_id(lobby: u64) -> String {
    format!("galaxy:{lobby}")
}

pub(super) fn lobby_of(core: &str) -> Option<u64> {
    core.strip_prefix("galaxy:")?.parse().ok()
}

pub(super) fn new_lobby_id() -> u64 {
    let raw = PeerId::random().0;
    let v = u64::from_le_bytes(std::array::from_fn(|i| raw[i])) & 0x007F_FFFF_FFFF_FFFF;
    (1u64 << 56) | (1u64 << 55) | v
}

pub(super) fn view(lobby: u64) -> Option<Lobby> {
    lan().and_then(|l| l.lobby(&core_id(lobby))).or_else(|| {
        crate::galaxy::lock_sdk(&S, "galaxy.s")
            .known
            .get(&lobby)
            .cloned()
    })
}

pub(super) fn is_hidden(key: &str) -> bool {
    key.len() >= HIDDEN.len()
        && key.as_bytes()[..HIDDEN.len()].eq_ignore_ascii_case(HIDDEN.as_bytes())
}

pub(super) fn text(l: &Lobby, key: &str) -> Option<String> {
    l.attrs
        .iter()
        .find(|a| a.key == key)
        .map(|a| a.value.text())
}

pub(super) fn visible_text(l: &Lobby, key: &str) -> Option<String> {
    (!is_hidden(key))
        .then(|| {
            l.attrs
                .iter()
                .find(|a| a.key.eq_ignore_ascii_case(key) && !is_hidden(&a.key))
                .map(|a| a.value.text())
        })
        .flatten()
}

pub(super) fn visible(attrs: &[Attr]) -> Vec<&Attr> {
    attrs.iter().filter(|a| !is_hidden(&a.key)).collect()
}

pub(super) fn permission(kind: u32, joinable: bool) -> Permission {
    match (kind, joinable) {
        (_, false) | (0, _) => Permission::InviteOnly,
        (1, _) => Permission::Presence,
        _ => Permission::Public,
    }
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

/// Applies an owner's edit to a lobby we host.
pub(super) fn edit(lobby: u64, f: impl FnOnce(&mut Lobby)) -> bool {
    let core = core_id(lobby);
    let Some(lan) = lan() else { return false };
    if !lan.is_owner(&core) {
        return false;
    }
    let Some(mut l) = lan.lobby(&core) else {
        return false;
    };
    f(&mut l);
    let joinable = text(&l, KEY_JOINABLE).is_none_or(|v| v != "0");
    let kind = text(&l, KEY_TYPE).and_then(|v| v.parse().ok()).unwrap_or(2);
    l.permission = permission(kind, joinable);
    lan.update(&core, Some(&l), &[], &[]).is_ok()
}

/// A lobby setting changed: the call's listener hears success (or failure), every
/// global data listener that the lobby's data changed.
pub(super) fn data_updated(lobby: u64, ok: bool, listener: usize) {
    listener_live(listener);
    let to = if listener != 0 {
        vec![listener]
    } else {
        targets(LOBBY_DATA_UPDATE, 0)
    };
    let data = targets(LOBBY_DATA, 0);
    later(move || {
        for l in to {
            if ok {
                virt!(l, 1, fn(*const u64), &lobby);
            } else {
                // FAILURE_REASON_LOBBY_DOES_NOT_EXIST
                virt!(l, 2, fn(*const u64, u32), &lobby, 1);
            }
        }
        if ok {
            let none = 0u64;
            for l in data {
                virt!(l, 1, fn(*const u64, *const u64), &lobby, &none);
            }
        }
    });
}

/// LobbyTopologyType: DEPRECATED_..._FCM_HOST_MIGRATION (0), FCM (1), STAR (2),
/// CONNECTIONLESS (3), FCM_OWNERSHIP_TRANSITION (4).
pub(super) const TOPOLOGY_HOST_MIGRATION: u32 = 0;

/// Whether a lobby of this topology gets a new owner when its owner leaves. In FCM and
/// STAR lobbies the SDK closes the lobby instead, and games of those kinds count on it
/// (the owner was the game's host). An unknown value keeps the lobby going.
pub(super) fn migrates(topology: u32) -> bool {
    !matches!(topology, 1 | 2)
}

/// Builds the deduplicated `LOBBY_ENTERED` listener list for one or more in-flight join
/// calls (call-specific listeners first, followed by registered global listeners).
pub(super) fn join_targets(st: &State, listeners: &[usize]) -> Vec<usize> {
    let mut to = Vec::new();
    for &l in listeners {
        if l != 0 && !to.contains(&l) {
            to.push(l);
        }
    }
    for l in targets_locked(st, LOBBY_ENTERED, 0) {
        if !to.contains(&l) {
            to.push(l);
        }
    }
    to
}

/// Completes any in-flight `JoinLobby` listeners for `lobby` with `LOBBY_ENTER_RESULT_ERROR`.
pub(super) fn cancel_pending_joins(st: &mut State, lobby: &str, id: u64) {
    let Some(listeners) = st.joins.remove(lobby) else {
        return;
    };
    st.joins_order.retain(|k| k != lobby);
    let to = join_targets(st, &listeners);
    push_cb(st, move || {
        for l in to {
            virt!(l, 1, fn(*const u64, u32), &id, 3);
        } // LOBBY_ENTER_RESULT_ERROR
    });
}

vmethod! {
    fn create_lobby(_this: usize, kind: u32, max: u32, joinable: bool, topology: u32, created: usize, entered: usize) {
        ours();
        let Some(lan) = lan() else {
            let c = targets(LOBBY_CREATED, created);
            later(move || {
                let lobby = 0u64;
                for l in c {
                    // LOBBY_CREATE_RESULT_ERROR
                    virt!(l, 1, fn(*const u64, u32), &lobby, 1);
                }
            });
            return;
        };
        let id = new_lobby_id();
        let mut l = Lobby::new(NS);
        l.id = core_id(id);
        l.max_members = max.clamp(1, 250);
        l.host_migration = migrates(topology);
        l.permission = permission(kind, joinable);
        set_hidden(&mut l, KEY_TYPE, kind.to_string());
        set_hidden(&mut l, KEY_JOINABLE, (joinable as u8).to_string());
        let ok = lan.create_lobby(l).is_ok();
        log!("galaxy lobby {id} created (type {kind}, max {max}, topology {topology}): {ok}");
        if ok {
            crate::galaxy::lock_sdk(&S, "galaxy.s").owners.insert(id, lan.me());
        }
        let c = targets(LOBBY_CREATED, created);
        let e = targets(LOBBY_ENTERED, entered);
        later(move || {
            // LOBBY_CREATE_RESULT_SUCCESS / ERROR, LOBBY_ENTER_RESULT_SUCCESS.
            let lobby = if ok { id } else { 0 };
            for l in c {
                virt!(l, 1, fn(*const u64, u32), &lobby, if ok { 0 } else { 1 });
            }
            if ok {
                for l in e {
                    virt!(l, 1, fn(*const u64, u32), &lobby, 0);
                }
            }
        });
    }
}

vmethod! {
    fn request_lobby_list(_this: usize, allow_full: bool, listener: usize) {
        ours();
        let Some(lan) = lan() else {
            let to = targets(LOBBY_LIST, listener);
            later(move || {
                for l in to {
                    // LOBBY_LIST_RESULT_ERROR
                    virt!(l, 1, fn(u32, u32), 0, 1);
                }
            });
            return;
        };
        let mut q = Query::new(NS);
        q.max_results = 500;
        let search = lan.search(q);
        listener_live(listener);
        const MAX_SEARCHES: usize = 64;
        let mut st = crate::galaxy::lock_sdk(&S, "galaxy.s");
        let filters = std::mem::take(&mut st.filters);
        let count = st.count.take();
        if st.searches.len() >= MAX_SEARCHES
            && let Some(&oldest) = st.searches.keys().min()
            && let Some(ev) = st.searches.remove(&oldest)
        {
            let to = targets_locked(&st, LOBBY_LIST, ev.listener);
            push_cb(&mut st, move || { for l in to { virt!(l, 1, fn(u32, u32), 0, 1); } });
        }
        st.searches.insert(search, Search { listener, allow_full, filters, count });
        log!("galaxy RequestLobbyList");
    }
}

vmethod! { fn add_count_filter(_this: usize, n: u32) { ours(); crate::galaxy::lock_sdk(&S, "galaxy.s").count = Some(n as usize); } }

const MAX_FILTERS: usize = 64;

vmethod! {
    fn add_string_filter(_this: usize, key: *const c_char, value: *const c_char, cmp: u32) {
        ours();
        let mut st = crate::galaxy::lock_sdk(&S, "galaxy.s");
        if st.filters.len() < MAX_FILTERS {
            st.filters.push(Filter::Str(s(key), s(value), cmp));
        }
    }
}

vmethod! {
    fn add_numerical_filter(_this: usize, key: *const c_char, value: i32, cmp: u32) {
        ours();
        let mut st = crate::galaxy::lock_sdk(&S, "galaxy.s");
        if st.filters.len() < MAX_FILTERS {
            st.filters.push(Filter::Num(s(key), value as i64, cmp));
        }
    }
}

vmethod! {
    fn add_near_filter(_this: usize, key: *const c_char, value: i32) {
        ours();
        let mut st = crate::galaxy::lock_sdk(&S, "galaxy.s");
        if st.filters.len() < MAX_FILTERS {
            st.filters.push(Filter::Near(s(key), value as i64));
        }
    }
}

/// Galaxy's LobbyComparisonType: how the lobby's value compares with the filter's.
pub(super) fn compare(ord: std::cmp::Ordering, cmp: u32) -> bool {
    use std::cmp::Ordering::*;
    match cmp {
        0 => ord == Equal,
        1 => ord != Equal,
        2 => ord == Greater,
        3 => ord != Less,
        4 => ord == Less,
        5 => ord != Greater,
        _ => true,
    }
}

pub(super) fn passes(l: &Lobby, f: &Filter) -> bool {
    match f {
        Filter::Str(k, v, cmp) => match visible_text(l, k) {
            Some(have) => compare(have.as_str().cmp(v.as_str()), *cmp),
            None => *cmp == 1,
        },
        Filter::Num(k, v, cmp) => {
            match visible_text(l, k).and_then(|t| t.trim().parse::<i64>().ok()) {
                Some(have) => compare(have.cmp(v), *cmp),
                None => *cmp == 1,
            }
        }
        Filter::Near(..) => true,
    }
}

vmethod! {
    fn get_lobby_by_index(_this: usize, ret: *mut u64, index: u32) -> *mut u64 {
        ours();
        let id = crate::galaxy::lock_sdk(&S, "galaxy.s").results.get(index as usize).copied().unwrap_or(0);
        if !ret.is_null() {
            // SAFETY: caller provides a writable `GalaxyID` out-pointer when non-null.
            unsafe { *ret = id };
        }
        ret
    }
}

vmethod! {
    fn join_lobby(_this: usize, lobby: Gid, listener: usize) {
        ours();
        let id = gid(lobby);
        let Some(lan) = lan() else {
            let to = targets(LOBBY_ENTERED, listener);
            later(move || {
                for l in to {
                    // LOBBY_ENTER_RESULT_ERROR
                    virt!(l, 1, fn(*const u64, u32), &id, 3);
                }
            });
            return;
        };
        let core = core_id(id);
        // Live from now; one unregistered before the join is done stays gone.
        listener_live(listener);
        const MAX_PENDING_JOINS: usize = 128;
        const MAX_LISTENERS_PER_JOIN: usize = 64;
        {
            let mut st = crate::galaxy::lock_sdk(&S, "galaxy.s");
            let evicted = if let Some(waiting) = st.joins.get_mut(&core) {
                if waiting.contains(&listener) { return; }
                let old = (waiting.len() >= MAX_LISTENERS_PER_JOIN).then(|| waiting.remove(0));
                waiting.push(listener);
                Some(old)
            } else { None };
            if let Some(old) = evicted {
                if let Some(old) = old.filter(|&l| l != 0) {
                    push_cb(&mut st, move || { virt!(old, 1, fn(*const u64, u32), &id, 3); });
                }
                return;
            }
        }
        let known = crate::galaxy::lock_sdk(&S, "galaxy.s").known.get(&id).cloned();
        let r = match &known {
            Some(l) => lan.join(l),
            None => lan.join_by_id(NS, &core),
        };
        log!("galaxy JoinLobby {id}: {r:?}");
        match r {
            Ok(()) => {
                let mut st = crate::galaxy::lock_sdk(&S, "galaxy.s");
                if !st.joins.contains_key(&core) {
                    while st.joins.len() >= MAX_PENDING_JOINS {
                        let Some(oldest) = st.joins_order.pop_front() else { break };
                        let oid = lobby_of(&oldest).unwrap_or(0);
                        cancel_pending_joins(&mut st, &oldest, oid);
                    }
                    st.joins_order.push_back(core.clone());
                }
                let q = st.joins.entry(core).or_default();
                if !q.contains(&listener) { q.push(listener); }
            }
            Err(e) => {
                // Already in it counts as entered.
                let result = if e == peerparty_core::LobbyError::AlreadyIn { 0 } else { 1 };
                let to = targets(LOBBY_ENTERED, listener);
                later(move || {
                    for l in to {
                        virt!(l, 1, fn(*const u64, u32), &id, result);
                    }
                });
            }
        }
    }
}

vmethod! {
    fn leave_lobby(_this: usize, lobby: Gid, listener: usize) {
        ours();
        let id = gid(lobby);
        let core = core_id(id);
        if let Some(lan) = lan() {
            let _ = lan.leave(&core);
        }
        {
            let mut st = crate::galaxy::lock_sdk(&S, "galaxy.s");
            st.owners.remove(&id);
            cancel_pending_joins(&mut st, &core, id);
            st.messages.forget(id);
        }
        log!("galaxy LeaveLobby {id}");
        let to = targets(LOBBY_LEFT, listener);
        // LOBBY_LEAVE_REASON_USER_LEFT; before 1.133 the argument was `bool ioFailure`.
        let reason = if sdk() >= (1, 133, 0) { 1 } else { 0 };
        later(move || {
            for l in to {
                virt!(l, 1, fn(*const u64, u32), &id, reason);
            }
        });
    }
}

vmethod! {
    fn set_max_members(_this: usize, lobby: Gid, max: u32, listener: usize) {
        ours();
        let id = gid(lobby);
        let ok = edit(id, |l| l.max_members = max.clamp(1, 250));
        data_updated(id, ok, listener);
    }
}

vmethod! { fn get_max_members(_this: usize, lobby: Gid) -> u32 { ours(); view(gid(lobby)).map_or(0, |l| l.max_members) } }
vmethod! { fn get_num_members(_this: usize, lobby: Gid) -> u32 { ours(); view(gid(lobby)).map_or(0, |l| l.members.len() as u32) } }

vmethod! {
    fn get_member_by_index(_this: usize, ret: *mut u64, lobby: Gid, index: u32) -> *mut u64 {
        ours();
        let id = view(gid(lobby)).and_then(|l| l.members.get(index as usize).map(|m| galaxy_id(m.id))).unwrap_or(0);
        if !ret.is_null() {
            // SAFETY: caller provides a writable `GalaxyID` out-pointer when non-null.
            unsafe { *ret = id };
        }
        ret
    }
}

vmethod! {
    fn set_lobby_type(_this: usize, lobby: Gid, kind: u32, listener: usize) {
        ours();
        let id = gid(lobby);
        let ok = edit(id, |l| set_hidden(l, KEY_TYPE, kind.to_string()));
        data_updated(id, ok, listener);
    }
}

vmethod! {
    fn get_lobby_type(_this: usize, lobby: Gid) -> u32 {
        ours();
        view(gid(lobby)).and_then(|l| text(&l, KEY_TYPE)).and_then(|v| v.parse().ok()).unwrap_or(2)
    }
}

vmethod! {
    fn set_lobby_joinable(_this: usize, lobby: Gid, joinable: bool, listener: usize) {
        ours();
        let id = gid(lobby);
        let ok = edit(id, |l| set_hidden(l, KEY_JOINABLE, (joinable as u8).to_string()));
        data_updated(id, ok, listener);
    }
}

vmethod! {
    fn is_lobby_joinable(_this: usize, lobby: Gid) -> bool {
        ours();
        view(gid(lobby)).and_then(|l| text(&l, KEY_JOINABLE)).is_none_or(|v| v != "0")
    }
}

vmethod! {
    fn request_lobby_data(_this: usize, lobby: Gid, listener: usize) {
        ours();
        let id = gid(lobby);
        let Some(lan) = lan() else {
            let to = targets(LOBBY_DATA_RETRIEVE, listener);
            later(move || {
                for l in to {
                    // FAILURE_REASON_LOBBY_DOES_NOT_EXIST
                    virt!(l, 2, fn(*const u64, u32), &id, 1);
                }
            });
            return;
        };
        if lan.lobby(&core_id(id)).is_some() {
            let to = targets(LOBBY_DATA_RETRIEVE, listener);
            later(move || {
                for l in to {
                    virt!(l, 1, fn(*const u64), &id);
                }
            });
            return;
        }
        let mut q = Query::new(NS);
        q.lobby_id = Some(core_id(id));
        q.max_results = 1;
        let search = lan.search(q);
        listener_live(listener);
        const MAX_DATA_REQUESTS: usize = 64;
        let mut st = crate::galaxy::lock_sdk(&S, "galaxy.s");
        if st.data_requests.len() >= MAX_DATA_REQUESTS
            && !st.data_requests.contains_key(&search)
            && let Some(&oldest) = st.data_requests.keys().min()
            && let Some((eid, el)) = st.data_requests.remove(&oldest)
        {
            let to = targets_locked(&st, LOBBY_DATA_RETRIEVE, el);
            push_cb(&mut st, move || { for l in to { virt!(l, 2, fn(*const u64, u32), &eid, 1); } });
        }
        st.data_requests.insert(search, (id, listener));
    }
}

vmethod! {
    fn get_lobby_data(_this: usize, lobby: Gid, key: *const c_char) -> *const c_char {
        ours();
        let v = view(gid(lobby)).and_then(|l| visible_text(&l, &s(key))).unwrap_or_default();
        c_str(&v)
    }
}

vmethod! {
    fn get_lobby_data_copy(_this: usize, lobby: Gid, key: *const c_char, buf: *mut c_char, len: u32) {
        ours();
        let v = view(gid(lobby)).and_then(|l| visible_text(&l, &s(key))).unwrap_or_default();
        copy_out(&v, buf, len);
    }
}

vmethod! {
    fn set_lobby_data(_this: usize, lobby: Gid, key: *const c_char, value: *const c_char, listener: usize) {
        ours();
        let id = gid(lobby);
        let (k, v) = (s(key), s(value));
        if k.is_empty() || is_hidden(&k) {
            data_updated(id, false, listener);
            return;
        }
        let ok = edit(id, |l| {
            if v.is_empty() {
                peerparty_core::remove_attr(&mut l.attrs, &k);
            } else {
                peerparty_core::set_attr(&mut l.attrs, Attr { key: k.clone(), value: Value::Str(v.clone()), public: true });
            }
        });
        data_updated(id, ok, listener);
    }
}

vmethod! { fn get_lobby_data_count(_this: usize, lobby: Gid) -> u32 { ours(); view(gid(lobby)).map_or(0, |l| visible(&l.attrs).len() as u32) } }

vmethod! {
    fn get_lobby_data_by_index(_this: usize, lobby: Gid, index: u32, key: *mut c_char, klen: u32, value: *mut c_char, vlen: u32) -> bool {
        ours();
        let Some(l) = view(gid(lobby)) else { return false };
        let attrs = visible(&l.attrs);
        let Some(a) = attrs.get(index as usize) else { return false };
        copy_out(&a.key, key, klen);
        copy_out(&a.value.text(), value, vlen);
        true
    }
}

vmethod! {
    fn delete_lobby_data(_this: usize, lobby: Gid, key: *const c_char, listener: usize) {
        ours();
        let id = gid(lobby);
        let k = s(key);
        if is_hidden(&k) {
            data_updated(id, false, listener);
            return;
        }
        let ok = edit(id, |l| {
            peerparty_core::remove_attr(&mut l.attrs, &k);
        });
        data_updated(id, ok, listener);
    }
}

pub(super) fn member_attr(lobby: u64, member: u64, key: &str) -> Option<String> {
    if is_hidden(key) {
        return None;
    }
    let l = view(lobby)?;
    let p = peer_of(member)?;
    l.member(p)?
        .attrs
        .iter()
        .find(|a| a.key.eq_ignore_ascii_case(key) && !is_hidden(&a.key))
        .map(|a| a.value.text())
}

pub(super) fn member_attrs(lobby: u64, member: u64) -> Vec<(String, String)> {
    let (Some(l), Some(p)) = (view(lobby), peer_of(member)) else {
        return Vec::new();
    };
    l.member(p)
        .map(|m| {
            m.attrs
                .iter()
                .filter(|a| !is_hidden(&a.key))
                .map(|a| (a.key.clone(), a.value.text()))
                .collect()
        })
        .unwrap_or_default()
}

vmethod! {
    fn get_member_data(_this: usize, lobby: Gid, member: Gid, key: *const c_char) -> *const c_char {
        ours();
        c_str(&member_attr(gid(lobby), gid(member), &s(key)).unwrap_or_default())
    }
}

vmethod! {
    fn get_member_data_copy(_this: usize, lobby: Gid, member: Gid, key: *const c_char, buf: *mut c_char, len: u32) {
        ours();
        copy_out(&member_attr(gid(lobby), gid(member), &s(key)).unwrap_or_default(), buf, len);
    }
}

pub(super) fn member_data_updated(lobby: u64, ok: bool, listener: usize) {
    let me = my_id();
    listener_live(listener);
    let to = if listener != 0 {
        vec![listener]
    } else {
        targets(LOBBY_MEMBER_DATA_UPDATE, 0)
    };
    later(move || {
        for l in to {
            if ok {
                virt!(l, 1, fn(*const u64, *const u64), &lobby, &me);
            } else {
                virt!(l, 2, fn(*const u64, *const u64, u32), &lobby, &me, 1);
            }
        }
    });
}

vmethod! {
    fn set_member_data(_this: usize, lobby: Gid, key: *const c_char, value: *const c_char, listener: usize) {
        ours();
        let id = gid(lobby);
        let (k, v) = (s(key), s(value));
        if k.is_empty() || is_hidden(&k) {
            member_data_updated(id, false, listener);
            return;
        }
        let ok = lan().is_some_and(|lan| {
            if v.is_empty() {
                lan.update(&core_id(id), None, &[], std::slice::from_ref(&k)).is_ok()
            } else {
                lan.update(&core_id(id), None, &[Attr { key: k.clone(), value: Value::Str(v.clone()), public: false }], &[]).is_ok()
            }
        });
        member_data_updated(id, ok, listener);
    }
}

vmethod! {
    fn get_member_data_count(_this: usize, lobby: Gid, member: Gid) -> u32 {
        ours();
        member_attrs(gid(lobby), gid(member)).len() as u32
    }
}

vmethod! {
    fn get_member_data_by_index(
        _this: usize,
        lobby: Gid,
        member: Gid,
        index: u32,
        key: *mut c_char,
        klen: u32,
        value: *mut c_char,
        vlen: u32,
    ) -> bool {
        ours();
        let attrs = member_attrs(gid(lobby), gid(member));
        let Some((k, v)) = attrs.get(index as usize) else { return false };
        copy_out(k, key, klen);
        copy_out(v, value, vlen);
        true
    }
}

vmethod! {
    fn delete_member_data(_this: usize, lobby: Gid, key: *const c_char, listener: usize) {
        ours();
        let id = gid(lobby);
        let k = s(key);
        if is_hidden(&k) {
            member_data_updated(id, false, listener);
            return;
        }
        let ok = lan().is_some_and(|lan| lan.update(&core_id(id), None, &[], std::slice::from_ref(&k)).is_ok());
        member_data_updated(id, ok, listener);
    }
}

vmethod! {
    fn get_lobby_owner(_this: usize, ret: *mut u64, lobby: Gid) -> *mut u64 {
        ours();
        let id = view(gid(lobby)).map_or(0, |l| galaxy_id(l.owner));
        if !ret.is_null() {
            // SAFETY: caller provides a writable `GalaxyID` out-pointer when non-null.
            unsafe { *ret = id };
        }
        ret
    }
}

vmethod! {
    fn send_lobby_message(_this: usize, lobby: Gid, data: *const u8, size: u32) -> bool {
        ours();
        let id = gid(lobby);
        let (Some(lan), Some(l)) = (lan(), view(id)) else { return false };
        // Longer than the others take (MESSAGE_MAX), it would reach only the sender.
        if l.member(lan.me()).is_none() || size as usize > MESSAGE_MAX {
            return false;
        }
        let body = if data.is_null() || size == 0 {
            Vec::new()
        } else {
            let len = size as usize;
            if !crate::sys::read::readable(data as usize, len) {
                return false;
            }
            // SAFETY: `data` was checked non-null, readable, and `len <= MESSAGE_MAX` above.
            match unsafe { crate::sys::ffi::bounded_bytes(data, len, MESSAGE_MAX) } {
                Some(slice) => slice.to_vec(),
                None => return false,
            }
        };
        let mut packet = id.to_le_bytes().to_vec();
        packet.extend_from_slice(&body);
        for m in l.members.iter().filter(|m| m.id != lan.me()) {
            lan.send(
                m.id,
                CHAT,
                0,
                &packet,
                peerparty_core::SendOpts::RELIABLE,
            );
        }
        // The sender hears its own message too.
        received_message(id, my_id(), body);
        true
    }
}

/// The longest lobby message taken from another player.
pub(super) const MESSAGE_MAX: usize = 64 * 1024;

pub(super) fn received_message(lobby: u64, sender: u64, body: Vec<u8>) {
    // A message's id is its place in the lobby's list (lobbychat.rs keeps the latest).
    let len = body.len() as u32;
    let msg = crate::galaxy::lock_sdk(&S, "galaxy.s")
        .messages
        .push(lobby, (sender, body));
    let to = targets(LOBBY_MESSAGE, 0);
    later(move || {
        for l in to {
            virt!(
                l,
                1,
                fn(*const u64, *const u64, u32, u32),
                &lobby,
                &sender,
                msg,
                len
            );
        }
    });
}

pub(super) fn read_lobby_message(
    lobby: u64,
    msg: u32,
    sender: *mut u64,
    buf: *mut c_char,
    len: u32,
) -> u32 {
    let st = crate::galaxy::lock_sdk(&S, "galaxy.s");
    let Some((from, body)) = st.messages.get(lobby, msg) else {
        return 0;
    };
    if !sender.is_null() {
        // SAFETY: caller provides a writable `GalaxyID` out-pointer when non-null.
        unsafe { *sender = *from };
    }
    if buf.is_null() || len == 0 {
        return body.len() as u32;
    }
    let n = body.len().min(len as usize);
    if n > 0 {
        // SAFETY: `buf` is non-null with caller-guaranteed capacity `len >= n`; `body` is a valid slice held under `st`.
        unsafe { std::ptr::copy_nonoverlapping(body.as_ptr(), buf as *mut u8, n) };
    }
    n as u32
}

vmethod! {
    fn get_lobby_message(_this: usize, lobby: Gid, msg: u32, sender: *mut u64, buf: *mut c_char, len: u32) -> u32 {
        ours();
        read_lobby_message(gid(lobby), msg, sender, buf, len)
    }
}

pub(super) fn matchmaking_old_shape(base: &str, args: usize) -> Option<usize> {
    let f: usize = match (base, args) {
        ("CreateLobby", 2) => create_lobby_2 as *const () as usize,
        ("CreateLobby", 4) => create_lobby_4 as *const () as usize,
        ("RequestLobbyList", 0) => request_lobby_list_0 as *const () as usize,
        ("RequestLobbyList", 1) => request_lobby_list_1 as *const () as usize,
        ("JoinLobby", 1) => join_lobby_1 as *const () as usize,
        ("LeaveLobby", 1) => leave_lobby_1 as *const () as usize,
        ("SetMaxNumLobbyMembers", 2) => set_max_members_2 as *const () as usize,
        ("SetLobbyType", 2) => set_lobby_type_2 as *const () as usize,
        ("SetLobbyJoinable", 2) => set_lobby_joinable_2 as *const () as usize,
        ("RequestLobbyData", 1) => request_lobby_data_1 as *const () as usize,
        ("SetLobbyData", 3) => set_lobby_data_3 as *const () as usize,
        ("DeleteLobbyData", 2) => delete_lobby_data_2 as *const () as usize,
        ("SetLobbyMemberData", 3) => set_member_data_3 as *const () as usize,
        ("DeleteLobbyMemberData", 2) => delete_member_data_2 as *const () as usize,
        ("SendLobbyMessage", 3) => send_lobby_message as *const () as usize,
        _ => return None,
    };
    Some(f)
}

// Older IMatchmaking and IFriends shapes: the same calls without listeners. Those that
// returned bool say it worked.
// SDKs before lobby topologies: the owner's leaving has always moved the lobby on here.
vmethod! {
    fn create_lobby_2(this: usize, kind: u32, max: u32) {
        // SAFETY: forwards caller arguments to `create_lobby` with default joinable/topology and no listeners.
        unsafe { create_lobby(this, kind, max, true, TOPOLOGY_HOST_MIGRATION, 0, 0) }
    }
}
vmethod! {
    fn create_lobby_4(this: usize, kind: u32, max: u32, joinable: bool, topology: u32) {
        // SAFETY: forwards caller arguments to `create_lobby` with no listeners.
        unsafe { create_lobby(this, kind, max, joinable, topology, 0, 0) }
    }
}
vmethod! {
    fn request_lobby_list_0(this: usize) {
        // SAFETY: forwards `this` to `request_lobby_list` with default `allow_full` and global listener 0.
        unsafe { request_lobby_list(this, false, 0) }
    }
}
vmethod! {
    fn request_lobby_list_1(this: usize, allow_full: bool) {
        // SAFETY: forwards `this` and `allow_full` to `request_lobby_list` with global listener 0.
        unsafe { request_lobby_list(this, allow_full, 0) }
    }
}
vmethod! {
    fn join_lobby_1(this: usize, lobby: Gid) {
        // SAFETY: forwards `this` and `lobby` to `join_lobby` with global listener 0.
        unsafe { join_lobby(this, lobby, 0) }
    }
}
vmethod! {
    fn leave_lobby_1(this: usize, lobby: Gid) {
        // SAFETY: forwards `this` and `lobby` to `leave_lobby` with global listener 0.
        unsafe { leave_lobby(this, lobby, 0) }
    }
}
vmethod! {
    fn set_max_members_2(this: usize, lobby: Gid, max: u32) -> bool {
        // SAFETY: forwards caller arguments to `set_max_members` with global listener 0.
        unsafe { set_max_members(this, lobby, max, 0) };
        true
    }
}
vmethod! {
    fn set_lobby_type_2(this: usize, lobby: Gid, kind: u32) -> bool {
        // SAFETY: forwards caller arguments to `set_lobby_type` with global listener 0.
        unsafe { set_lobby_type(this, lobby, kind, 0) };
        true
    }
}
vmethod! {
    fn set_lobby_joinable_2(this: usize, lobby: Gid, joinable: bool) -> bool {
        // SAFETY: forwards caller arguments to `set_lobby_joinable` with global listener 0.
        unsafe { set_lobby_joinable(this, lobby, joinable, 0) };
        true
    }
}
vmethod! {
    fn request_lobby_data_1(this: usize, lobby: Gid) -> bool {
        // SAFETY: forwards caller arguments to `request_lobby_data` with global listener 0.
        unsafe { request_lobby_data(this, lobby, 0) };
        true
    }
}
vmethod! {
    fn set_lobby_data_3(this: usize, lobby: Gid, key: *const c_char, value: *const c_char) -> bool {
        // SAFETY: `key` and `value` are passed directly from the caller's ABI call; listener 0 means global.
        unsafe { set_lobby_data(this, lobby, key, value, 0) };
        true
    }
}
vmethod! {
    fn delete_lobby_data_2(this: usize, lobby: Gid, key: *const c_char) -> bool {
        // SAFETY: `key` is passed directly from the caller's ABI call; listener 0 means global.
        unsafe { delete_lobby_data(this, lobby, key, 0) };
        true
    }
}
vmethod! {
    fn set_member_data_3(this: usize, lobby: Gid, key: *const c_char, value: *const c_char) {
        // SAFETY: `key` and `value` are passed directly from the caller's ABI call; listener 0 means global.
        unsafe { set_member_data(this, lobby, key, value, 0) }
    }
}
vmethod! {
    fn delete_member_data_2(this: usize, lobby: Gid, key: *const c_char) {
        // SAFETY: `key` is passed directly from the caller's ABI call; listener 0 means global.
        unsafe { delete_member_data(this, lobby, key, 0) }
    }
}
