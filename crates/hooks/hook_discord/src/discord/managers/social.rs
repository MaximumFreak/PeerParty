use super::*;

// ============================================================================
// IDiscordActivityManager
// ============================================================================

pub fn activity_vtable() -> IDiscordActivityManager {
    IDiscordActivityManager {
        register_command: activity_register_command,
        register_steam: activity_register_steam,
        update_activity: activity_update_activity,
        clear_activity: activity_clear_activity,
        send_request_reply: activity_send_request_reply,
        send_invite: activity_send_invite,
        accept_invite: activity_accept_invite,
    }
}

ffi_fn! {
    unsafe extern "C" fn activity_register_command(
        _mgr: *mut IDiscordActivityManager,
        _command: *const c_char,
    ) -> i32 {
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn activity_register_steam(
        _mgr: *mut IDiscordActivityManager,
        _steam_id: u32,
    ) -> i32 {
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn activity_update_activity(
        mgr: *mut IDiscordActivityManager,
        activity: *mut c_void,
        callback_data: *mut c_void,
        callback: ResultCallback,
    ) {
        // SAFETY: `mgr` is the `ActivityManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<ActivityManagerObj>(), |m| m.core) }) else {
            return;
        };
        let data = callback_data as usize;
        let mut st = lock_sdk(&core.state, "discord.activity");
        // SAFETY: Caller passes a valid activity struct matching `st.version`, or null.
        let parsed = unsafe { ActivityData::from_ptr(activity, st.version) };
        let res = match parsed {
            Some(act) => {
                st.activity = Some(act);
                st.publish_presence();
                DISCORD_RESULT_OK
            }
            None => DISCORD_RESULT_INVALID_PAYLOAD,
        };
        st.push_cb(move || invoke_result(callback, data, res));
    }
}

ffi_fn! {
    unsafe extern "C" fn activity_clear_activity(
        mgr: *mut IDiscordActivityManager,
        callback_data: *mut c_void,
        callback: ResultCallback,
    ) {
        // SAFETY: `mgr` is the `ActivityManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<ActivityManagerObj>(), |m| m.core) }) else {
            return;
        };
        let data = callback_data as usize;
        let mut st = lock_sdk(&core.state, "discord.activity");
        st.activity = None;
        st.publish_presence();
        st.push_cb(move || invoke_result(callback, data, DISCORD_RESULT_OK));
    }
}

ffi_fn! {
    unsafe extern "C" fn activity_send_request_reply(
        mgr: *mut IDiscordActivityManager,
        user_id: DiscordUserId,
        reply: i32,
        callback_data: *mut c_void,
        callback: ResultCallback,
    ) {
        // SAFETY: `mgr` is the `ActivityManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<ActivityManagerObj>(), |m| m.core) }) else {
            return;
        };
        let data = callback_data as usize;
        let to_send = {
            let mut st = lock_sdk(&core.state, "discord.activity");
            let pair = if reply == super::super::abi::DISCORD_ACTIVITY_JOIN_REQUEST_YES
                && let Some(peer) = peer_of_user(&mut st, user_id)
                && let Some(secret) = st
                    .activity
                    .as_ref()
                    .map(|a| a.secret_join.clone())
                    .filter(|s| !s.is_empty())
            {
                Some((peer, secret))
            } else {
                None
            };
            st.push_cb(move || invoke_result(callback, data, DISCORD_RESULT_OK));
            pair
        };
        // Send outside `core.state` so `invite::send` can query other SDK carriers safely.
        if let Some((peer, secret)) = to_send {
            invite::send(Some(peer), &secret);
        }
    }
}

ffi_fn! {
    unsafe extern "C" fn activity_send_invite(
        mgr: *mut IDiscordActivityManager,
        user_id: DiscordUserId,
        _action_type: i32,
        _content: *const c_char,
        callback_data: *mut c_void,
        callback: ResultCallback,
    ) {
        // SAFETY: `mgr` is the `ActivityManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<ActivityManagerObj>(), |m| m.core) }) else {
            return;
        };
        let data = callback_data as usize;
        let to_send = {
            let mut st = lock_sdk(&core.state, "discord.activity");
            let secret = st
                .activity
                .as_ref()
                .map(|a| a.secret_join.clone())
                .filter(|s| !s.is_empty());
            let (res, pair) = match secret {
                None => (DISCORD_RESULT_NO_ELIGIBLE_ACTIVITY, None),
                Some(sec) => match peer_of_user(&mut st, user_id) {
                    Some(peer) => (DISCORD_RESULT_OK, Some((peer, sec))),
                    None => (DISCORD_RESULT_NOT_FOUND, None),
                },
            };
            st.push_cb(move || invoke_result(callback, data, res));
            pair
        };
        if let Some((peer, sec)) = to_send {
            invite::send(Some(peer), &sec);
        }
    }
}

ffi_fn! {
    unsafe extern "C" fn activity_accept_invite(
        mgr: *mut IDiscordActivityManager,
        user_id: DiscordUserId,
        callback_data: *mut c_void,
        callback: ResultCallback,
    ) {
        // SAFETY: `mgr` is the `ActivityManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<ActivityManagerObj>(), |m| m.core) }) else {
            return;
        };
        let data = callback_data as usize;
        let mut st = lock_sdk(&core.state, "discord.activity");
        let secret = st.pending_invites.remove(&user_id);
        let events_cached = st.activity_events;
        let events_ptr = st.activity_events_ptr;
        let event_data = st.event_data;
        let res = if secret.is_some() {
            DISCORD_RESULT_OK
        } else {
            DISCORD_RESULT_NOT_FOUND
        };
        st.push_cb(move || {
            invoke_result(callback, data, res);
            if let Some(sec) = secret
                && let Some(on_join) = State::resolve_events(events_cached, events_ptr)
                    .and_then(|e| e.on_activity_join)
                && let Ok(c) = CString::new(sec)
            {
                // SAFETY: Callback receives valid `event_data` and NUL-terminated secret string.
                unsafe { on_join(event_data as *mut c_void, c.as_ptr()) };
            }
        });
    }
}

// ============================================================================
// IDiscordRelationshipManager
// ============================================================================

pub fn relationship_vtable() -> IDiscordRelationshipManager {
    IDiscordRelationshipManager {
        filter: rel_filter,
        count: rel_count,
        get: rel_get,
        get_at: rel_get_at,
    }
}

ffi_fn! {
    unsafe extern "C" fn rel_filter(
        mgr: *mut IDiscordRelationshipManager,
        filter_data: *mut c_void,
        filter: RelationshipFilterFn,
    ) {
        // SAFETY: `mgr` is the `RelationshipManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<RelationshipManagerObj>(), |m| m.core) }) else {
            return;
        };
        let (all, version, app_id) = {
            let st = lock_sdk(&core.state, "discord.rel");
            (st.relationships.clone(), st.version, st.client_id)
        };
        let kept = match filter {
            None => all,
            Some(f) => all
                .into_iter()
                .filter(|r| {
                    if version >= DISCORD_VERSION_3 {
                        let mut c = r.to_v3(app_id);
                        // SAFETY: `c` matches the v3 layout expected by the filter callback.
                        unsafe { f(filter_data, (&mut c as *mut super::super::abi::DiscordRelationshipV3).cast()) }
                    } else {
                        let mut c = r.to_v2(app_id);
                        // SAFETY: `c` matches the v2 layout expected by the filter callback.
                        unsafe { f(filter_data, (&mut c as *mut super::super::abi::DiscordRelationshipV2).cast()) }
                    }
                })
                .collect(),
        };
        lock_sdk(&core.state, "discord.rel").filtered_relationships = kept;
    }
}

ffi_fn! {
    unsafe extern "C" fn rel_count(
        mgr: *mut IDiscordRelationshipManager,
        count: *mut i32,
    ) -> i32 {
        if count.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        // SAFETY: `mgr` is the `RelationshipManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<RelationshipManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        let n = lock_sdk(&core.state, "discord.rel").filtered_relationships.len() as i32;
        // SAFETY: Non-null `count` is the out-parameter provided by the caller.
        unsafe { *count = n };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn rel_get(
        mgr: *mut IDiscordRelationshipManager,
        user_id: DiscordUserId,
        relationship: *mut c_void,
    ) -> i32 {
        if relationship.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        // SAFETY: `mgr` is the `RelationshipManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<RelationshipManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        let st = lock_sdk(&core.state, "discord.rel");
        let Some(r) = st.relationships.iter().find(|r| r.user_id == user_id) else {
            return DISCORD_RESULT_NOT_FOUND;
        };
        // SAFETY: Non-null `relationship` is the out-parameter matching `st.version`.
        unsafe { r.write_to(relationship, st.version, st.client_id) };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn rel_get_at(
        mgr: *mut IDiscordRelationshipManager,
        index: u32,
        relationship: *mut c_void,
    ) -> i32 {
        if relationship.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        // SAFETY: `mgr` is the `RelationshipManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<RelationshipManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        let st = lock_sdk(&core.state, "discord.rel");
        let Some(r) = st.filtered_relationships.get(index as usize) else {
            return DISCORD_RESULT_NOT_FOUND;
        };
        // SAFETY: Non-null `relationship` is the out-parameter matching `st.version`.
        unsafe { r.write_to(relationship, st.version, st.client_id) };
        DISCORD_RESULT_OK
    }
}

// ============================================================================
// IDiscordLobbyTransaction / IDiscordLobbyMemberTransaction / IDiscordLobbySearchQuery
// ============================================================================

pub(super) fn lobby_txn_vtable() -> IDiscordLobbyTransaction {
    IDiscordLobbyTransaction {
        set_type: ltxn_set_type,
        set_owner: ltxn_set_owner,
        set_capacity: ltxn_set_capacity,
        set_metadata: ltxn_set_metadata,
        delete_metadata: ltxn_delete_metadata,
        set_locked: ltxn_set_locked,
    }
}

ffi_fn! {
    unsafe extern "C" fn ltxn_set_type(txn: *mut IDiscordLobbyTransaction, lobby_type: i32) -> i32 {
        if txn.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        // SAFETY: Non-null `txn` points to a live `LobbyTransactionObj` created by this module.
        unsafe { (*txn.cast::<LobbyTransactionObj>()).lobby_type = Some(lobby_type) };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn ltxn_set_owner(txn: *mut IDiscordLobbyTransaction, owner_id: DiscordUserId) -> i32 {
        if txn.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        // SAFETY: Non-null `txn` points to a live `LobbyTransactionObj` created by this module.
        unsafe { (*txn.cast::<LobbyTransactionObj>()).owner_id = Some(owner_id) };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn ltxn_set_capacity(txn: *mut IDiscordLobbyTransaction, capacity: u32) -> i32 {
        if txn.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        // SAFETY: Non-null `txn` points to a live `LobbyTransactionObj` created by this module.
        unsafe { (*txn.cast::<LobbyTransactionObj>()).capacity = Some(capacity) };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn ltxn_set_metadata(
        txn: *mut IDiscordLobbyTransaction,
        key: *const c_char,
        value: *const c_char,
    ) -> i32 {
        if txn.is_null() || key.is_null() || value.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        let k = read_cstr(key);
        if k.is_empty() || k.starts_with(HIDDEN_PREFIX) {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        let v = read_cstr(value);
        // SAFETY: Non-null `txn` points to a live `LobbyTransactionObj` created by this module.
        unsafe { (*txn.cast::<LobbyTransactionObj>()).meta_ops.push(MetaOp::Set(k, v)) };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn ltxn_delete_metadata(
        txn: *mut IDiscordLobbyTransaction,
        key: *const c_char,
    ) -> i32 {
        if txn.is_null() || key.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        let k = read_cstr(key);
        if k.is_empty() || k.starts_with(HIDDEN_PREFIX) {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        // SAFETY: Non-null `txn` points to a live `LobbyTransactionObj` created by this module.
        unsafe { (*txn.cast::<LobbyTransactionObj>()).meta_ops.push(MetaOp::Delete(k)) };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn ltxn_set_locked(txn: *mut IDiscordLobbyTransaction, locked: bool) -> i32 {
        if txn.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        // SAFETY: Non-null `txn` points to a live `LobbyTransactionObj` created by this module.
        unsafe { (*txn.cast::<LobbyTransactionObj>()).locked = Some(locked) };
        DISCORD_RESULT_OK
    }
}

pub(super) fn member_txn_vtable() -> IDiscordLobbyMemberTransaction {
    IDiscordLobbyMemberTransaction {
        set_metadata: mtxn_set_metadata,
        delete_metadata: mtxn_delete_metadata,
    }
}

ffi_fn! {
    unsafe extern "C" fn mtxn_set_metadata(
        txn: *mut IDiscordLobbyMemberTransaction,
        key: *const c_char,
        value: *const c_char,
    ) -> i32 {
        if txn.is_null() || key.is_null() || value.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        let k = read_cstr(key);
        if k.is_empty() || k.starts_with(HIDDEN_PREFIX) {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        let v = read_cstr(value);
        // SAFETY: Non-null `txn` points to a live `LobbyMemberTransactionObj` created by this module.
        unsafe { (*txn.cast::<LobbyMemberTransactionObj>()).meta_ops.push(MetaOp::Set(k, v)) };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn mtxn_delete_metadata(
        txn: *mut IDiscordLobbyMemberTransaction,
        key: *const c_char,
    ) -> i32 {
        if txn.is_null() || key.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        let k = read_cstr(key);
        if k.is_empty() || k.starts_with(HIDDEN_PREFIX) {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        // SAFETY: Non-null `txn` points to a live `LobbyMemberTransactionObj` created by this module.
        unsafe { (*txn.cast::<LobbyMemberTransactionObj>()).meta_ops.push(MetaOp::Delete(k)) };
        DISCORD_RESULT_OK
    }
}

pub(super) fn search_query_vtable() -> IDiscordLobbySearchQuery {
    IDiscordLobbySearchQuery {
        filter: lsq_filter,
        sort: lsq_sort,
        limit: lsq_limit,
        distance: lsq_distance,
    }
}

ffi_fn! {
    unsafe extern "C" fn lsq_filter(
        q: *mut IDiscordLobbySearchQuery,
        key: *const c_char,
        comparison: i32,
        cast: i32,
        value: *const c_char,
    ) -> i32 {
        if q.is_null() || key.is_null() || value.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        // SAFETY: Non-null `q` points to a live `LobbySearchQueryObj` created by this module.
        unsafe {
            (*q.cast::<LobbySearchQueryObj>()).filters.push(SearchFilter {
                key: read_cstr(key),
                comparison,
                cast,
                value: read_cstr(value),
            });
        }
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn lsq_sort(
        q: *mut IDiscordLobbySearchQuery,
        key: *const c_char,
        cast: i32,
        value: *const c_char,
    ) -> i32 {
        if q.is_null() || key.is_null() || value.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        // SAFETY: Non-null `q` points to a live `LobbySearchQueryObj` created by this module.
        unsafe {
            (*q.cast::<LobbySearchQueryObj>()).sort = Some(SearchSort {
                key: read_cstr(key),
                cast,
                target: read_cstr(value),
            });
        }
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn lsq_limit(q: *mut IDiscordLobbySearchQuery, limit: u32) -> i32 {
        if q.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        // SAFETY: Non-null `q` points to a live `LobbySearchQueryObj` created by this module.
        unsafe { (*q.cast::<LobbySearchQueryObj>()).limit = Some(limit) };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn lsq_distance(q: *mut IDiscordLobbySearchQuery, distance: i32) -> i32 {
        if q.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        // SAFETY: Non-null `q` points to a live `LobbySearchQueryObj` created by this module.
        unsafe { (*q.cast::<LobbySearchQueryObj>()).distance = distance };
        DISCORD_RESULT_OK
    }
}
