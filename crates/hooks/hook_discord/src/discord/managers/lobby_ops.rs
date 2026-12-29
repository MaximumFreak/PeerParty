use std::collections::HashMap;

use super::social::search_query_vtable;
use super::*;

ffi_fn! {
    pub(super) unsafe extern "C" fn lobby_get_member_user_id(
        mgr: *mut IDiscordLobbyManager,
        lobby_id: DiscordLobbyId,
        index: i32,
        user_id: *mut DiscordUserId,
    ) -> i32 {
        if user_id.is_null() || index < 0 {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        // SAFETY: `mgr` is the `LobbyManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<LobbyManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        let st = lock_sdk(&core.state, "discord.lobby");
        let Some(local) = st.lobbies.get(&lobby_id) else {
            return DISCORD_RESULT_NOT_FOUND;
        };
        let Some(uid) = local.members.get(index as usize).copied() else {
            return DISCORD_RESULT_NOT_FOUND;
        };
        // SAFETY: Non-null `user_id` is the out-parameter provided by the caller.
        unsafe { *user_id = uid };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    pub(super) unsafe extern "C" fn lobby_get_member_user(
        mgr: *mut IDiscordLobbyManager,
        lobby_id: DiscordLobbyId,
        user_id: DiscordUserId,
        user: *mut DiscordUser,
    ) -> i32 {
        if user.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        // SAFETY: `mgr` is the `LobbyManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<LobbyManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        let st = lock_sdk(&core.state, "discord.lobby");
        let Some(local) = st.lobbies.get(&lobby_id) else {
            return DISCORD_RESULT_NOT_FOUND;
        };
        if !local.members.contains(&user_id) {
            return DISCORD_RESULT_NOT_FOUND;
        }
        let name = local
            .member_names
            .get(&user_id)
            .map_or("Player", String::as_str);
        // SAFETY: Non-null `user` is the out-parameter provided by the caller.
        unsafe { *user = make_user(user_id, name) };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    pub(super) unsafe extern "C" fn lobby_get_member_metadata_value(
        mgr: *mut IDiscordLobbyManager,
        lobby_id: DiscordLobbyId,
        user_id: DiscordUserId,
        key: *const c_char,
        value: *mut c_char,
    ) -> i32 {
        if key.is_null() || value.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        // SAFETY: `mgr` is the `LobbyManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<LobbyManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        let k = read_cstr(key);
        let st = lock_sdk(&core.state, "discord.lobby");
        let Some(local) = st.lobbies.get(&lobby_id) else {
            return DISCORD_RESULT_NOT_FOUND;
        };
        let Some(v) = local.member_metadata.get(&user_id).and_then(|m| m.get(&k)) else {
            return DISCORD_RESULT_NOT_FOUND;
        };
        copy_cstr_out(value, DISCORD_METADATA_VALUE_LEN, v);
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    pub(super) unsafe extern "C" fn lobby_get_member_metadata_key(
        mgr: *mut IDiscordLobbyManager,
        lobby_id: DiscordLobbyId,
        user_id: DiscordUserId,
        index: i32,
        key: *mut c_char,
    ) -> i32 {
        if key.is_null() || index < 0 {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        // SAFETY: `mgr` is the `LobbyManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<LobbyManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        let st = lock_sdk(&core.state, "discord.lobby");
        let Some(local) = st.lobbies.get(&lobby_id) else {
            return DISCORD_RESULT_NOT_FOUND;
        };
        let Some(k) = local
            .member_metadata
            .get(&user_id)
            .and_then(|m| m.keys().nth(index as usize))
        else {
            return DISCORD_RESULT_NOT_FOUND;
        };
        copy_cstr_out(key, DISCORD_METADATA_KEY_LEN, k);
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    pub(super) unsafe extern "C" fn lobby_member_metadata_count(
        mgr: *mut IDiscordLobbyManager,
        lobby_id: DiscordLobbyId,
        user_id: DiscordUserId,
        count: *mut i32,
    ) -> i32 {
        if count.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        // SAFETY: `mgr` is the `LobbyManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<LobbyManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        let st = lock_sdk(&core.state, "discord.lobby");
        let Some(local) = st.lobbies.get(&lobby_id) else {
            return DISCORD_RESULT_NOT_FOUND;
        };
        let n = local
            .member_metadata
            .get(&user_id)
            .map_or(0, |m| m.len() as i32);
        // SAFETY: Non-null `count` is the out-parameter provided by the caller.
        unsafe { *count = n };
        DISCORD_RESULT_OK
    }
}

fn apply_member_meta_ops(
    member_metadata: &mut HashMap<DiscordUserId, BTreeMap<String, String>>,
    user_id: DiscordUserId,
    ops: Vec<MetaOp>,
) -> (
    BTreeMap<String, Option<String>>,
    BTreeMap<String, Option<String>>,
) {
    let entry = member_metadata.entry(user_id).or_default();
    let mut prev_keys: BTreeMap<String, Option<String>> = BTreeMap::new();
    let mut net_ops: BTreeMap<String, Option<String>> = BTreeMap::new();
    for op in ops {
        match op {
            MetaOp::Set(k, v) => {
                if !prev_keys.contains_key(&k) {
                    prev_keys.insert(k.clone(), entry.get(&k).cloned());
                }
                if let Some(slot) = entry.get_mut(&k) {
                    slot.clone_from(&v);
                } else {
                    entry.insert(k.clone(), v.clone());
                }
                net_ops.insert(k, Some(v));
            }
            MetaOp::Delete(k) => {
                let removed = entry.remove(&k);
                if !prev_keys.contains_key(&k) {
                    prev_keys.insert(k.clone(), removed);
                }
                net_ops.insert(k, None);
            }
        }
    }
    (prev_keys, net_ops)
}

fn rollback_member_meta_keys(
    member_metadata: &mut HashMap<DiscordUserId, BTreeMap<String, String>>,
    user_id: DiscordUserId,
    prev_keys: BTreeMap<String, Option<String>>,
) {
    let Some(entry) = member_metadata.get_mut(&user_id) else {
        return;
    };
    for (k, prev) in prev_keys {
        match prev {
            Some(v) => {
                entry.insert(k, v);
            }
            None => {
                entry.remove(&k);
            }
        }
    }
    if entry.is_empty() {
        member_metadata.remove(&user_id);
    }
}

ffi_fn! {
    pub(super) unsafe extern "C" fn lobby_update_member(
        mgr: *mut IDiscordLobbyManager,
        lobby_id: DiscordLobbyId,
        user_id: DiscordUserId,
        transaction: *mut IDiscordLobbyMemberTransaction,
        callback_data: *mut c_void,
        callback: ResultCallback,
    ) {
        let txn = (!transaction.is_null())
            // SAFETY: Non-null `transaction` was allocated by `lobby_get_member_update_txn`.
            .then(|| unsafe { Box::from_raw(transaction.cast::<LobbyMemberTransactionObj>()) });
        // SAFETY: `mgr` is the `LobbyManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<LobbyManagerObj>(), |m| m.core) }) else {
            return;
        };
        let data = callback_data as usize;
        let Some(txn) = txn else {
            lock_sdk(&core.state, "discord.lobby").push_cb(move || {
                invoke_result(callback, data, DISCORD_RESULT_INVALID_PAYLOAD);
            });
            return;
        };
        let mut st = lock_sdk(&core.state, "discord.lobby");
        let res = if user_id != my_user_id() {
            DISCORD_RESULT_INVALID_PERMISSIONS
        } else if let Some(local) = st.lobbies.get_mut(&lobby_id) {
            let (prev_keys, net_ops) =
                apply_member_meta_ops(&mut local.member_metadata, user_id, txn.meta_ops);
            let mut set_attrs = Vec::new();
            let mut del_keys = Vec::new();
            for (k, v) in net_ops {
                match v {
                    Some(val) => set_attrs.push(Attr {
                        key: k,
                        value: Value::Str(val),
                        public: true,
                    }),
                    None => del_keys.push(k),
                }
            }
            let lan_id = local.lan_id.clone();
            drop(st);
            if let Some(lan) = lan()
                && let Err(e) = lan.update(&lan_id, None, &set_attrs, &del_keys)
            {
                log!("discord: lobby_update_member lan.update failed for {lan_id}: {e:?}");
                let mut st = lock_sdk(&core.state, "discord.lobby");
                if let Some(local) = st.lobbies.get_mut(&lobby_id) {
                    rollback_member_meta_keys(&mut local.member_metadata, user_id, prev_keys);
                }
                st.push_cb(move || invoke_result(callback, data, DISCORD_RESULT_INTERNAL_ERROR));
                return;
            }
            lock_sdk(&core.state, "discord.lobby")
                .push_cb(move || invoke_result(callback, data, DISCORD_RESULT_OK));
            return;
        } else {
            DISCORD_RESULT_NOT_FOUND
        };
        st.push_cb(move || invoke_result(callback, data, res));
    }
}

ffi_fn! {
    pub(super) unsafe extern "C" fn lobby_send_message(
        mgr: *mut IDiscordLobbyManager,
        lobby_id: DiscordLobbyId,
        data_ptr: *mut u8,
        data_length: u32,
        callback_data: *mut c_void,
        callback: ResultCallback,
    ) {
        // SAFETY: `mgr` is the `LobbyManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<LobbyManagerObj>(), |m| m.core) }) else {
            return;
        };
        let cb_data = callback_data as usize;
        // SAFETY: `bounded_payload` checks null, length, and readability before creating a slice.
        let Some(payload) =
            (unsafe { bounded_payload(data_ptr, data_length, MAX_LOBBY_MESSAGE_LEN) })
        else {
            lock_sdk(&core.state, "discord.lobby").push_cb(move || {
                invoke_result(callback, cb_data, DISCORD_RESULT_INVALID_PAYLOAD);
            });
            return;
        };
        let payload = payload.to_vec();
        let mut st = lock_sdk(&core.state, "discord.lobby");
        let Some(local) = st.lobbies.get(&lobby_id) else {
            st.push_cb(move || invoke_result(callback, cb_data, DISCORD_RESULT_NOT_FOUND));
            return;
        };
        if !local.connected {
            st.push_cb(move || invoke_result(callback, cb_data, DISCORD_RESULT_NOT_FOUND));
            return;
        }
        let members = local.members.clone();
        let events_cached = st.lobby_events;
        let events_ptr = st.lobby_events_ptr;
        let event_data = st.event_data;
        let me = my_user_id();

        let targets: Vec<peerparty_core::PeerId> = members
            .into_iter()
            .filter(|&uid| uid != me)
            .filter_map(|uid| peer_of_user(&mut st, uid))
            .collect();
        // Echo to self as Discord Game SDK does for lobby messages.
        let echo = payload.clone();
        st.push_cb(move || {
            invoke_result(callback, cb_data, DISCORD_RESULT_OK);
            if let Some(on_msg) =
                State::resolve_events(events_cached, events_ptr).and_then(|e| e.on_lobby_message)
            {
                let mut buf = echo;
                // SAFETY: `buf` lives for the duration of the callback call.
                unsafe {
                    on_msg(
                        event_data as *mut c_void,
                        lobby_id,
                        me,
                        buf.as_mut_ptr(),
                        buf.len() as u32,
                    );
                }
            }
        });
        drop(st);

        if let Some(lan) = lan()
            && !targets.is_empty()
        {
            let mut framed = Vec::with_capacity(8 + payload.len());
            framed.extend_from_slice(&lobby_id.to_le_bytes());
            framed.extend_from_slice(&payload);
            for peer in targets {
                lan.send(
                    peer,
                    SOCK_LOBBY_CHAT,
                    0,
                    &framed,
                    peerparty_core::SendOpts::RELIABLE,
                );
            }
        }
    }
}

ffi_fn! {
    pub(super) unsafe extern "C" fn lobby_get_search_query(
        _mgr: *mut IDiscordLobbyManager,
        query: *mut *mut IDiscordLobbySearchQuery,
    ) -> i32 {
        if query.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        let obj = Box::new(LobbySearchQueryObj {
            vtable: search_query_vtable(),
            filters: Vec::new(),
            sort: None,
            limit: None,
            distance: 0,
        });
        // SAFETY: Non-null `query` is the out-parameter provided by the caller.
        unsafe { *query = Box::into_raw(obj).cast() };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    pub(super) unsafe extern "C" fn lobby_search(
        mgr: *mut IDiscordLobbyManager,
        query: *mut IDiscordLobbySearchQuery,
        callback_data: *mut c_void,
        callback: ResultCallback,
    ) {
        let q = (!query.is_null())
            // SAFETY: Non-null `query` was allocated by `lobby_get_search_query` and consumed here.
            .then(|| unsafe { Box::from_raw(query.cast::<LobbySearchQueryObj>()) });
        // SAFETY: `mgr` is the `LobbyManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<LobbyManagerObj>(), |m| m.core) }) else {
            return;
        };
        let data = callback_data as usize;
        let Some(q) = q else {
            lock_sdk(&core.state, "discord.lobby").push_cb(move || {
                invoke_result(callback, data, DISCORD_RESULT_INVALID_PAYLOAD);
            });
            return;
        };
        if let Some(lan) = lan() {
            // Always over-fetch before local filtering (which also drops locked/non-public lobbies)
            // and sorting, then truncate to `q.limit` in `Event::SearchDone`.
            let sid = lan.search(Query {
                namespace: NS.into(),
                lobby_id: None,
                member: None,
                filters: Vec::new(),
                max_results: 256,
            });
            lock_sdk(&core.state, "discord.lobby").insert_pending_search(
                sid,
                PendingSearch {
                    filters: q.filters,
                    sort: q.sort,
                    limit: q.limit,
                    callback_data: data,
                    callback,
                },
            );
        } else {
            let mut st = lock_sdk(&core.state, "discord.lobby");
            // Local/offline fallback (unit tests without LAN): filter known lobbies in memory.
            let mut matched: Vec<LocalLobby> = st
                .lobbies
                .values()
                .filter(|l| lobby_matches_filters(l, &q.filters))
                .cloned()
                .collect();
            sort_search_results(&mut matched, q.sort.as_ref());
            if let Some(lim) = q.limit {
                matched.truncate(lim as usize);
            }
            st.search_results = matched.into_iter().map(|l| l.id).collect();
            st.push_cb(move || invoke_result(callback, data, DISCORD_RESULT_OK));
        }
    }
}

ffi_fn! {
    pub(super) unsafe extern "C" fn lobby_count(mgr: *mut IDiscordLobbyManager, count: *mut i32) {
        if count.is_null() {
            return;
        }
        // SAFETY: `mgr` is the `LobbyManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<LobbyManagerObj>(), |m| m.core) }) else {
            // SAFETY: Non-null `count` is the out-parameter provided by the caller.
            unsafe { *count = 0 };
            return;
        };
        let n = lock_sdk(&core.state, "discord.lobby").search_results.len() as i32;
        // SAFETY: Non-null `count` is the out-parameter provided by the caller.
        unsafe { *count = n };
    }
}

ffi_fn! {
    pub(super) unsafe extern "C" fn lobby_get_lobby_id(
        mgr: *mut IDiscordLobbyManager,
        index: i32,
        lobby_id: *mut DiscordLobbyId,
    ) -> i32 {
        if lobby_id.is_null() || index < 0 {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        // SAFETY: `mgr` is the `LobbyManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<LobbyManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        let st = lock_sdk(&core.state, "discord.lobby");
        let Some(id) = st.search_results.get(index as usize).copied() else {
            return DISCORD_RESULT_NOT_FOUND;
        };
        // SAFETY: Non-null `lobby_id` is the out-parameter provided by the caller.
        unsafe { *lobby_id = id };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    pub(super) unsafe extern "C" fn lobby_connect_voice(
        mgr: *mut IDiscordLobbyManager,
        _lobby_id: DiscordLobbyId,
        callback_data: *mut c_void,
        callback: ResultCallback,
    ) {
        let data = callback_data as usize;
        // SAFETY: `mgr` is the `LobbyManagerObj` vtable pointer returned by `IDiscordCore`.
        if let Some(core) = unsafe { core_of_mgr(mgr.cast::<LobbyManagerObj>(), |m| m.core) } {
            lock_sdk(&core.state, "discord.lobby").push_cb(move || {
                invoke_result(callback, data, DISCORD_RESULT_OK);
            });
        }
    }
}

ffi_fn! {
    pub(super) unsafe extern "C" fn lobby_disconnect_voice(
        mgr: *mut IDiscordLobbyManager,
        _lobby_id: DiscordLobbyId,
        callback_data: *mut c_void,
        callback: ResultCallback,
    ) {
        let data = callback_data as usize;
        // SAFETY: `mgr` is the `LobbyManagerObj` vtable pointer returned by `IDiscordCore`.
        if let Some(core) = unsafe { core_of_mgr(mgr.cast::<LobbyManagerObj>(), |m| m.core) } {
            lock_sdk(&core.state, "discord.lobby").push_cb(move || {
                invoke_result(callback, data, DISCORD_RESULT_OK);
            });
        }
    }
}

ffi_fn! {
    pub(super) unsafe extern "C" fn lobby_connect_network(
        mgr: *mut IDiscordLobbyManager,
        lobby_id: DiscordLobbyId,
    ) -> i32 {
        // SAFETY: `mgr` is the `LobbyManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<LobbyManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        let mut st = lock_sdk(&core.state, "discord.lobby");
        if !st.lobbies.contains_key(&lobby_id) {
            return DISCORD_RESULT_NOT_FOUND;
        }
        st.mark_lobby_network_connected(lobby_id);
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    pub(super) unsafe extern "C" fn lobby_disconnect_network(
        mgr: *mut IDiscordLobbyManager,
        lobby_id: DiscordLobbyId,
    ) -> i32 {
        // SAFETY: `mgr` is the `LobbyManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<LobbyManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        let mut st = lock_sdk(&core.state, "discord.lobby");
        st.lobby_network_connected.remove(&lobby_id);
        st.order.lobby_network_connected.retain(|&id| id != lobby_id);
        st.lobby_channels.retain(|&(lid, _), _| lid != lobby_id);
        st.order.lobby_channels.retain(|&(lid, _)| lid != lobby_id);
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    pub(super) unsafe extern "C" fn lobby_flush_network(_mgr: *mut IDiscordLobbyManager) -> i32 {
        if let Some(lan) = lan() {
            lan.tick();
        }
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    pub(super) unsafe extern "C" fn lobby_open_network_channel(
        mgr: *mut IDiscordLobbyManager,
        lobby_id: DiscordLobbyId,
        channel_id: u8,
        reliable: bool,
    ) -> i32 {
        // SAFETY: `mgr` is the `LobbyManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<LobbyManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        let mut st = lock_sdk(&core.state, "discord.lobby");
        if !st.lobbies.contains_key(&lobby_id) {
            return DISCORD_RESULT_NOT_FOUND;
        }
        st.open_lobby_channel(lobby_id, channel_id, reliable);
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    pub(super) unsafe extern "C" fn lobby_send_network_message(
        mgr: *mut IDiscordLobbyManager,
        lobby_id: DiscordLobbyId,
        user_id: DiscordUserId,
        channel_id: u8,
        data: *mut u8,
        data_length: u32,
    ) -> i32 {
        // SAFETY: `mgr` is the `LobbyManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<LobbyManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        // SAFETY: `bounded_payload` checks null, length, and readability before creating a slice.
        let Some(payload) = (unsafe { bounded_payload(data, data_length, MAX_NETWORK_MESSAGE_LEN) })
        else {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        };
        let (reliable, peer) = {
            let mut st = lock_sdk(&core.state, "discord.lobby");
            if !st.lobbies.contains_key(&lobby_id)
                || !st.lobby_network_connected.contains(&lobby_id)
            {
                return DISCORD_RESULT_NOT_FOUND;
            }
            let Some(reliable) = st.lobby_channels.get(&(lobby_id, channel_id)).copied() else {
                return DISCORD_RESULT_NOT_FOUND;
            };
            let Some(peer) = peer_of_user(&mut st, user_id) else {
                return DISCORD_RESULT_NOT_FOUND;
            };
            (reliable, peer)
        };
        if let Some(lan) = lan() {
            let mut framed = Vec::with_capacity(8 + payload.len());
            framed.extend_from_slice(&lobby_id.to_le_bytes());
            framed.extend_from_slice(payload);
            lan.send(
                peer,
                SOCK_LOBBY_NET,
                channel_id,
                &framed,
                peerparty_core::SendOpts::reliable(reliable),
            );
        }
        DISCORD_RESULT_OK
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rollback_member_meta_preserves_concurrent_edits_to_other_keys() {
        let user_id: DiscordUserId = 42;
        let mut meta: HashMap<DiscordUserId, BTreeMap<String, String>> = HashMap::new();
        let mut initial = BTreeMap::new();
        initial.insert("role".into(), "scout".into());
        initial.insert("team".into(), "red".into());
        meta.insert(user_id, initial);

        let (prev_keys, _net_ops) = apply_member_meta_ops(
            &mut meta,
            user_id,
            vec![
                MetaOp::Set("role".into(), "sniper".into()),
                MetaOp::Set("role".into(), "medic".into()),
                MetaOp::Set("weapon".into(), "bow".into()),
                MetaOp::Delete("team".into()),
            ],
        );

        // Concurrent edit to an unrelated key while `core.state` is unlocked.
        let entry = meta.entry(user_id).or_default();
        entry.insert("skin".into(), "winter".into());

        rollback_member_meta_keys(&mut meta, user_id, prev_keys);

        let after = meta.get(&user_id).expect("member metadata entry present");
        assert_eq!(after.get("role").map(String::as_str), Some("scout"));
        assert_eq!(after.get("team").map(String::as_str), Some("red"));
        assert!(!after.contains_key("weapon"));
        assert_eq!(after.get("skin").map(String::as_str), Some("winter"));
    }

    #[test]
    fn rollback_member_meta_removes_empty_entry_when_no_concurrent_keys() {
        let user_id: DiscordUserId = 99;
        let mut meta: HashMap<DiscordUserId, BTreeMap<String, String>> = HashMap::new();

        let (prev_keys, _net_ops) = apply_member_meta_ops(
            &mut meta,
            user_id,
            vec![MetaOp::Set("temp".into(), "1".into())],
        );
        rollback_member_meta_keys(&mut meta, user_id, prev_keys);
        assert!(!meta.contains_key(&user_id));
    }
}
