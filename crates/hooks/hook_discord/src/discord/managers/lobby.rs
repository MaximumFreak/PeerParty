use super::lobby_ops::*;
use super::social::{lobby_txn_vtable, member_txn_vtable};
use super::*;

// ============================================================================
// IDiscordLobbyManager
// ============================================================================

pub fn lobby_vtable() -> IDiscordLobbyManager {
    IDiscordLobbyManager {
        get_lobby_create_transaction: lobby_get_create_txn,
        get_lobby_update_transaction: lobby_get_update_txn,
        get_member_update_transaction: lobby_get_member_update_txn,
        create_lobby: lobby_create,
        update_lobby: lobby_update,
        delete_lobby: lobby_delete,
        connect_lobby: lobby_connect,
        connect_lobby_with_activity_secret: lobby_connect_with_activity_secret,
        disconnect_lobby: lobby_disconnect,
        get_lobby: lobby_get,
        get_lobby_activity_secret: lobby_get_activity_secret,
        get_lobby_metadata_value: lobby_get_metadata_value,
        get_lobby_metadata_key: lobby_get_metadata_key,
        lobby_metadata_count,
        member_count: lobby_member_count,
        get_member_user_id: lobby_get_member_user_id,
        get_member_user: lobby_get_member_user,
        get_member_metadata_value: lobby_get_member_metadata_value,
        get_member_metadata_key: lobby_get_member_metadata_key,
        member_metadata_count: lobby_member_metadata_count,
        update_member: lobby_update_member,
        send_lobby_message: lobby_send_message,
        get_search_query: lobby_get_search_query,
        search: lobby_search,
        lobby_count,
        get_lobby_id: lobby_get_lobby_id,
        connect_voice: lobby_connect_voice,
        disconnect_voice: lobby_disconnect_voice,
        connect_network: lobby_connect_network,
        disconnect_network: lobby_disconnect_network,
        flush_network: lobby_flush_network,
        open_network_channel: lobby_open_network_channel,
        send_network_message: lobby_send_network_message,
    }
}

ffi_fn! {
    unsafe extern "C" fn lobby_get_create_txn(
        _mgr: *mut IDiscordLobbyManager,
        transaction: *mut *mut IDiscordLobbyTransaction,
    ) -> i32 {
        if transaction.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        let obj = Box::new(LobbyTransactionObj {
            vtable: lobby_txn_vtable(),
            lobby_type: None,
            owner_id: None,
            capacity: None,
            locked: None,
            meta_ops: Vec::new(),
        });
        // SAFETY: Non-null `transaction` is the out-parameter provided by the caller.
        unsafe { *transaction = Box::into_raw(obj).cast() };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn lobby_get_update_txn(
        _mgr: *mut IDiscordLobbyManager,
        _lobby_id: DiscordLobbyId,
        transaction: *mut *mut IDiscordLobbyTransaction,
    ) -> i32 {
        // SAFETY: Forwards caller-supplied arguments directly to `lobby_get_create_txn`.
        unsafe { lobby_get_create_txn(_mgr, transaction) }
    }
}

ffi_fn! {
    unsafe extern "C" fn lobby_get_member_update_txn(
        _mgr: *mut IDiscordLobbyManager,
        _lobby_id: DiscordLobbyId,
        _user_id: DiscordUserId,
        transaction: *mut *mut IDiscordLobbyMemberTransaction,
    ) -> i32 {
        if transaction.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        let obj = Box::new(LobbyMemberTransactionObj {
            vtable: member_txn_vtable(),
            meta_ops: Vec::new(),
        });
        // SAFETY: Non-null `transaction` is the out-parameter provided by the caller.
        unsafe { *transaction = Box::into_raw(obj).cast() };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn lobby_create(
        mgr: *mut IDiscordLobbyManager,
        transaction: *mut IDiscordLobbyTransaction,
        callback_data: *mut c_void,
        callback: LobbyCallback,
    ) {
        let txn = (!transaction.is_null())
            // SAFETY: Non-null `transaction` was allocated by `lobby_get_create_txn` and consumed here.
            .then(|| unsafe { Box::from_raw(transaction.cast::<LobbyTransactionObj>()) });
        // SAFETY: `mgr` is the `LobbyManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<LobbyManagerObj>(), |m| m.core) }) else {
            return;
        };
        let data = callback_data as usize;
        let Some(txn) = txn else {
            lock_sdk(&core.state, "discord.lobby").push_cb(move || {
                if let Some(f) = callback {
                    let mut l = DiscordLobby::default();
                    // SAFETY: Callback pointer and `data` come from the game; `l` is live.
                    unsafe { f(data as *mut c_void, DISCORD_RESULT_INVALID_PAYLOAD, &mut l) };
                }
            });
            return;
        };
        let lobby_type = txn.lobby_type.unwrap_or(DISCORD_LOBBY_TYPE_PUBLIC);
        let capacity = txn.capacity.unwrap_or(16).max(1);
        let locked = txn.locked.unwrap_or(false);
        let mut metadata = BTreeMap::new();
        for op in txn.meta_ops {
            match op {
                MetaOp::Set(k, v) => {
                    metadata.insert(k, v);
                }
                MetaOp::Delete(k) => {
                    metadata.remove(&k);
                }
            }
        }

        let me_id = my_user_id();
        let me_name = my_username();
        let mut st = lock_sdk(&core.state, "discord.lobby");
        let seq = st.lobby_seq;
        st.lobby_seq = st.lobby_seq.wrapping_add(1);
        let lid = generate_lobby_id(seq);
        let secret = generate_lobby_secret(lid);

        let mut local = LocalLobby {
            id: lid,
            lan_id: lid.to_string(),
            r#type: lobby_type,
            owner_id: me_id,
            secret,
            capacity,
            locked,
            metadata,
            members: vec![me_id],
            member_names: [(me_id, me_name)].into_iter().collect(),
            member_metadata: [(me_id, BTreeMap::new())].into_iter().collect(),
            connected: true,
        };

        if let Some(lan) = lan() {
            drop(st);
            let lan_lobby = Lobby {
                id: local.lan_id.clone(),
                namespace: NS.into(),
                owner: lan.me(),
                bucket: String::new(),
                max_members: capacity,
                permission: if lobby_type == DISCORD_LOBBY_TYPE_PUBLIC {
                    Permission::Public
                } else {
                    Permission::InviteOnly
                },
                allow_invites: true,
                host_migration: true,
                join_by_id: true,
                attrs: local.build_lan_attrs(),
                members: Vec::new(),
                claim: Default::default(),
            };
            match lan.create_lobby(lan_lobby) {
                Ok(created) => {
                    let id_changed = created.id != local.lan_id;
                    local.lan_id = created.id.clone();
                    local.id = discord_lobby_id(&created.id);
                    // Re-sync attrs only if lan assigned a different id
                    if id_changed {
                        let created_id = created.id.clone();
                        if let Err(e) = lan.update(
                            &created_id,
                            Some(&Lobby {
                                attrs: local.build_lan_attrs(),
                                ..created
                            }),
                            &[],
                            &[],
                        ) {
                            log!(
                                "discord: create_lobby attr sync failed for {created_id}: {e:?}"
                            );
                            let _ = lan.leave(&created_id);
                            lock_sdk(&core.state, "discord.lobby").push_cb(move || {
                                if let Some(f) = callback {
                                    let mut out = DiscordLobby::default();
                                    // SAFETY: Callback pointer and `data` come from the game; `out` is live.
                                    unsafe {
                                        f(
                                            data as *mut c_void,
                                            DISCORD_RESULT_INTERNAL_ERROR,
                                            &mut out,
                                        );
                                    };
                                }
                            });
                            return;
                        }
                    }
                }
                Err(e) => {
                    log!("discord: create_lobby LAN error: {e:?}");
                    lock_sdk(&core.state, "discord.lobby").push_cb(move || {
                        if let Some(f) = callback {
                            let mut out = DiscordLobby::default();
                            // SAFETY: Callback pointer and `data` come from the game; `out` is live.
                            unsafe { f(data as *mut c_void, DISCORD_RESULT_INTERNAL_ERROR, &mut out) };
                        }
                    });
                    return;
                }
            }
            st = lock_sdk(&core.state, "discord.lobby");
        }

        let c_lobby = local.to_c();
        st.insert_lobby_map(local.lan_id.clone(), local.id);
        st.insert_lobby(local.id, local);
        st.push_cb(move || {
            if let Some(f) = callback {
                let mut out = c_lobby;
                // SAFETY: Callback pointer and `data` come from the game; `out` is live.
                unsafe { f(data as *mut c_void, DISCORD_RESULT_OK, &mut out) };
            }
        });
    }
}

struct LobbyUpdateUndo {
    /// `(previous, written)` for `r#type`, present only if modified by the transaction.
    lobby_type: Option<(i32, i32)>,
    /// `(previous, written)` for `capacity`, present only if modified by the transaction.
    capacity: Option<(u32, u32)>,
    /// `(previous, written)` for `locked`, present only if modified by the transaction.
    locked: Option<(bool, bool)>,
    /// `(previous, written)` for `owner_id`, present only if modified by the transaction.
    owner_id: Option<(DiscordUserId, DiscordUserId)>,
    /// `key -> (previous, written)` for metadata keys modified by the transaction.
    metadata: BTreeMap<String, (Option<String>, Option<String>)>,
}

fn apply_lobby_update(local: &mut LocalLobby, txn: LobbyTransactionObj) -> LobbyUpdateUndo {
    let lobby_type = txn.lobby_type.map(|t| {
        let prev = local.r#type;
        local.r#type = t;
        (prev, t)
    });
    let capacity = txn.capacity.map(|raw| {
        let prev = local.capacity;
        let next = raw.max(1);
        local.capacity = next;
        (prev, next)
    });
    let locked = txn.locked.map(|lk| {
        let prev = local.locked;
        local.locked = lk;
        (prev, lk)
    });
    let owner_id = txn.owner_id.map(|uid| {
        let prev = local.owner_id;
        local.owner_id = uid;
        (prev, uid)
    });
    let mut metadata: BTreeMap<String, (Option<String>, Option<String>)> = BTreeMap::new();
    for op in txn.meta_ops {
        match op {
            MetaOp::Set(k, v) => {
                let entry = metadata
                    .entry(k.clone())
                    .or_insert_with(|| (local.metadata.get(&k).cloned(), None));
                entry.1 = Some(v.clone());
                local.metadata.insert(k, v);
            }
            MetaOp::Delete(k) => {
                let entry = metadata
                    .entry(k.clone())
                    .or_insert_with(|| (local.metadata.get(&k).cloned(), None));
                entry.1 = None;
                local.metadata.remove(&k);
            }
        }
    }
    LobbyUpdateUndo {
        lobby_type,
        capacity,
        locked,
        owner_id,
        metadata,
    }
}

fn rollback_lobby_update(local: &mut LocalLobby, undo: LobbyUpdateUndo) {
    if let Some((prev, written)) = undo.lobby_type
        && local.r#type == written
    {
        local.r#type = prev;
    }
    if let Some((prev, written)) = undo.capacity
        && local.capacity == written
    {
        local.capacity = prev;
    }
    if let Some((prev, written)) = undo.locked
        && local.locked == written
    {
        local.locked = prev;
    }
    if let Some((prev, written)) = undo.owner_id
        && local.owner_id == written
    {
        local.owner_id = prev;
    }
    for (k, (prev, written)) in undo.metadata {
        if local.metadata.get(&k) == written.as_ref() {
            match prev {
                Some(v) => {
                    local.metadata.insert(k, v);
                }
                None => {
                    local.metadata.remove(&k);
                }
            }
        }
    }
}

ffi_fn! {
    unsafe extern "C" fn lobby_update(
        mgr: *mut IDiscordLobbyManager,
        lobby_id: DiscordLobbyId,
        transaction: *mut IDiscordLobbyTransaction,
        callback_data: *mut c_void,
        callback: ResultCallback,
    ) {
        let txn = (!transaction.is_null())
            // SAFETY: Non-null `transaction` was allocated by `lobby_get_update_txn` and consumed here.
            .then(|| unsafe { Box::from_raw(transaction.cast::<LobbyTransactionObj>()) });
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
        let new_owner_peer = txn.owner_id.and_then(|uid| peer_of_user(&mut st, uid));
        let res = if let Some(local) = st.lobbies.get_mut(&lobby_id) {
            let prev_type = local.r#type;
            let prev_capacity = local.capacity;
            let prev_attrs = new_owner_peer.is_some().then(|| local.build_lan_attrs());
            let undo = apply_lobby_update(local, *txn);
            let lan_id = local.lan_id.clone();
            let capacity = local.capacity;
            let lobby_type = local.r#type;
            let attrs = local.build_lan_attrs();
            drop(st);
            if let Some(lan) = lan() {
                let mut updated_lan = false;
                if let Some(mut cur) = lan.lobby(&lan_id) {
                    cur.max_members = capacity;
                    cur.permission = if lobby_type == DISCORD_LOBBY_TYPE_PUBLIC {
                        Permission::Public
                    } else {
                        Permission::InviteOnly
                    };
                    cur.attrs = attrs;
                    if let Err(e) = lan.update(&lan_id, Some(&cur), &[], &[]) {
                        log!("discord: lobby_update lan.update failed for {lan_id}: {e:?}");
                        let mut st = lock_sdk(&core.state, "discord.lobby");
                        if let Some(local) = st.lobbies.get_mut(&lobby_id) {
                            rollback_lobby_update(local, undo);
                        }
                        st.push_cb(move || {
                            invoke_result(callback, data, DISCORD_RESULT_INTERNAL_ERROR);
                        });
                        return;
                    }
                    updated_lan = true;
                }
                if let Some(owner_peer) = new_owner_peer
                    && owner_peer != lan.me()
                    && let Err(e) = lan.promote(&lan_id, owner_peer)
                {
                    log!("discord: lobby_update lan.promote failed for {lan_id}: {e:?}");
                    if updated_lan
                        && let Some(prev_attrs) = prev_attrs
                        && let Some(mut prev_cur) = lan.lobby(&lan_id)
                    {
                        prev_cur.max_members = prev_capacity;
                        prev_cur.permission = if prev_type == DISCORD_LOBBY_TYPE_PUBLIC {
                            Permission::Public
                        } else {
                            Permission::InviteOnly
                        };
                        prev_cur.attrs = prev_attrs;
                        if let Err(e2) = lan.update(&lan_id, Some(&prev_cur), &[], &[]) {
                            log!(
                                "discord: lobby_update rollback lan.update failed for {lan_id}: {e2:?}"
                            );
                        }
                    }
                    let mut st = lock_sdk(&core.state, "discord.lobby");
                    if let Some(local) = st.lobbies.get_mut(&lobby_id) {
                        rollback_lobby_update(local, undo);
                    }
                    st.push_cb(move || {
                        invoke_result(callback, data, DISCORD_RESULT_INTERNAL_ERROR);
                    });
                    return;
                }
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
    unsafe extern "C" fn lobby_delete(
        mgr: *mut IDiscordLobbyManager,
        lobby_id: DiscordLobbyId,
        callback_data: *mut c_void,
        callback: ResultCallback,
    ) {
        // SAFETY: `mgr` is the `LobbyManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<LobbyManagerObj>(), |m| m.core) }) else {
            return;
        };
        let data = callback_data as usize;
        let removed_lan_id = {
            let mut st = lock_sdk(&core.state, "discord.lobby");
            if let Some(local) = st.lobbies.remove(&lobby_id) {
                st.order.lobbies.retain(|&id| id != lobby_id);
                st.lan_to_discord_lobby.remove(&local.lan_id);
                st.order.lan_to_discord_lobby.retain(|k| k != &local.lan_id);
                st.lobby_network_connected.remove(&lobby_id);
                st.order
                    .lobby_network_connected
                    .retain(|&id| id != lobby_id);
                st.lobby_channels.retain(|&(lid, _), _| lid != lobby_id);
                st.order.lobby_channels.retain(|&(lid, _)| lid != lobby_id);
                Some(local.lan_id)
            } else {
                None
            }
        };
        let res = if let Some(lan_id) = removed_lan_id {
            if let Some(lan) = lan() {
                let _ = lan.destroy(&lan_id);
            }
            DISCORD_RESULT_OK
        } else {
            DISCORD_RESULT_NOT_FOUND
        };
        lock_sdk(&core.state, "discord.lobby").push_cb(move || invoke_result(callback, data, res));
    }
}

ffi_fn! {
    unsafe extern "C" fn lobby_connect(
        mgr: *mut IDiscordLobbyManager,
        lobby_id: DiscordLobbyId,
        secret: *const c_char,
        callback_data: *mut c_void,
        callback: LobbyCallback,
    ) {
        // SAFETY: `mgr` is the `LobbyManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<LobbyManagerObj>(), |m| m.core) }) else {
            return;
        };
        let data = callback_data as usize;
        let secret_str = read_cstr(secret);
        let mut st = lock_sdk(&core.state, "discord.lobby");

        // If already known locally (e.g. search result or local test), validate secret & connect.
        if let Some(existing) = st.lobbies.get_mut(&lobby_id) {
            if !existing.secret.is_empty() && existing.secret != secret_str {
                st.push_cb(move || {
                    if let Some(f) = callback {
                        let mut l = DiscordLobby::default();
                        // SAFETY: Callback pointer and `data` come from the game; `l` is live.
                        unsafe { f(data as *mut c_void, DISCORD_RESULT_INVALID_LOBBY_SECRET, &mut l) };
                    }
                });
                return;
            }
            if existing.connected {
                let c_lobby = existing.to_c();
                st.push_cb(move || {
                    if let Some(f) = callback {
                        let mut out = c_lobby;
                        // SAFETY: Callback pointer and `data` come from the game; `out` is live.
                        unsafe { f(data as *mut c_void, DISCORD_RESULT_OK, &mut out) };
                    }
                });
                return;
            }
            let lan_id = existing.lan_id.clone();
            if let Some(lan) = lan() {
                drop(st);
                if lan.join_by_id_with(NS, &lan_id, &secret_str).is_ok() {
                    lock_sdk(&core.state, "discord.lobby").push_pending_join(
                        lan_id,
                        PendingJoin {
                            discord_id: lobby_id,
                            callback_data: data,
                            callback,
                        },
                    );
                    return;
                }
                lock_sdk(&core.state, "discord.lobby").push_cb(move || {
                    if let Some(f) = callback {
                        let mut l = DiscordLobby::default();
                        // SAFETY: Callback pointer and `data` come from the game; `l` is live.
                        unsafe { f(data as *mut c_void, DISCORD_RESULT_NOT_FOUND, &mut l) };
                    }
                });
                return;
            }
            existing.connected = true;
            let me = my_user_id();
            if !existing.members.contains(&me) {
                existing.members.push(me);
                existing.member_names.insert(me, my_username());
                existing.member_metadata.entry(me).or_default();
            }
            let c_lobby = existing.to_c();
            st.push_cb(move || {
                if let Some(f) = callback {
                    let mut out = c_lobby;
                    // SAFETY: Callback pointer and `data` come from the game; `out` is live.
                    unsafe { f(data as *mut c_void, DISCORD_RESULT_OK, &mut out) };
                }
            });
            return;
        }

        // Not yet known locally: ask LAN to join by id.
        let lan_id = lobby_id.to_string();
        drop(st);
        if let Some(lan) = lan()
            && lan.join_by_id_with(NS, &lan_id, &secret_str).is_ok()
        {
            lock_sdk(&core.state, "discord.lobby").push_pending_join(
                lan_id,
                PendingJoin {
                    discord_id: lobby_id,
                    callback_data: data,
                    callback,
                },
            );
            return;
        }

        lock_sdk(&core.state, "discord.lobby").push_cb(move || {
            if let Some(f) = callback {
                let mut l = DiscordLobby::default();
                // SAFETY: Callback pointer and `data` come from the game; `l` is live.
                unsafe { f(data as *mut c_void, DISCORD_RESULT_NOT_FOUND, &mut l) };
            }
        });
    }
}

ffi_fn! {
    unsafe extern "C" fn lobby_connect_with_activity_secret(
        mgr: *mut IDiscordLobbyManager,
        activity_secret: *const c_char,
        callback_data: *mut c_void,
        callback: LobbyCallback,
    ) {
        // SAFETY: `mgr` is the `LobbyManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<LobbyManagerObj>(), |m| m.core) }) else {
            return;
        };
        let raw = read_cstr(activity_secret);
        let Some((lid, sec)) = parse_activity_secret(&raw) else {
            let data = callback_data as usize;
            lock_sdk(&core.state, "discord.lobby").push_cb(move || {
                if let Some(f) = callback {
                    let mut l = DiscordLobby::default();
                    // SAFETY: Callback pointer and `data` come from the game; `l` is live.
                    unsafe { f(data as *mut c_void, DISCORD_RESULT_INVALID_LOBBY_SECRET, &mut l) };
                }
            });
            return;
        };
        if let Ok(c_sec) = CString::new(sec) {
            // SAFETY: Forwards valid `mgr`, parsed `lid`, NUL-terminated `c_sec`, and callback args.
            unsafe { lobby_connect(mgr, lid, c_sec.as_ptr(), callback_data, callback) };
        } else {
            let data = callback_data as usize;
            lock_sdk(&core.state, "discord.lobby").push_cb(move || {
                if let Some(f) = callback {
                    let mut l = DiscordLobby::default();
                    // SAFETY: Callback pointer and `data` come from the game; `l` is live.
                    unsafe { f(data as *mut c_void, DISCORD_RESULT_INVALID_LOBBY_SECRET, &mut l) };
                }
            });
        }
    }
}

ffi_fn! {
    unsafe extern "C" fn lobby_disconnect(
        mgr: *mut IDiscordLobbyManager,
        lobby_id: DiscordLobbyId,
        callback_data: *mut c_void,
        callback: ResultCallback,
    ) {
        // SAFETY: `mgr` is the `LobbyManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<LobbyManagerObj>(), |m| m.core) }) else {
            return;
        };
        let data = callback_data as usize;
        let lan_id = {
            let mut st = lock_sdk(&core.state, "discord.lobby");
            if let Some(local) = st.lobbies.get_mut(&lobby_id) {
                local.connected = false;
                let lan_id = local.lan_id.clone();
                st.lobby_network_connected.remove(&lobby_id);
                st.order.lobby_network_connected.retain(|&id| id != lobby_id);
                st.lobby_channels.retain(|&(lid, _), _| lid != lobby_id);
                st.order.lobby_channels.retain(|&(lid, _)| lid != lobby_id);
                Some(lan_id)
            } else {
                None
            }
        };
        let res = if let Some(lan_id) = lan_id {
            if let Some(lan) = lan() {
                let _ = lan.leave(&lan_id);
            }
            DISCORD_RESULT_OK
        } else {
            DISCORD_RESULT_NOT_FOUND
        };
        lock_sdk(&core.state, "discord.lobby").push_cb(move || invoke_result(callback, data, res));
    }
}

ffi_fn! {
    unsafe extern "C" fn lobby_get(
        mgr: *mut IDiscordLobbyManager,
        lobby_id: DiscordLobbyId,
        lobby: *mut DiscordLobby,
    ) -> i32 {
        if lobby.is_null() {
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
        // SAFETY: Non-null `lobby` is the out-parameter provided by the caller.
        unsafe { *lobby = local.to_c() };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn lobby_get_activity_secret(
        mgr: *mut IDiscordLobbyManager,
        lobby_id: DiscordLobbyId,
        secret: *mut c_char,
    ) -> i32 {
        if secret.is_null() {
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
        copy_cstr_out(secret, DISCORD_LOBBY_SECRET_LEN, &local.activity_secret());
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn lobby_get_metadata_value(
        mgr: *mut IDiscordLobbyManager,
        lobby_id: DiscordLobbyId,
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
        let Some(v) = local.metadata.get(&k) else {
            return DISCORD_RESULT_NOT_FOUND;
        };
        copy_cstr_out(value, DISCORD_METADATA_VALUE_LEN, v);
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn lobby_get_metadata_key(
        mgr: *mut IDiscordLobbyManager,
        lobby_id: DiscordLobbyId,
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
        let Some(k) = local.metadata.keys().nth(index as usize) else {
            return DISCORD_RESULT_NOT_FOUND;
        };
        copy_cstr_out(key, DISCORD_METADATA_KEY_LEN, k);
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn lobby_metadata_count(
        mgr: *mut IDiscordLobbyManager,
        lobby_id: DiscordLobbyId,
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
        // SAFETY: Non-null `count` is the out-parameter provided by the caller.
        unsafe { *count = local.metadata.len() as i32 };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn lobby_member_count(
        mgr: *mut IDiscordLobbyManager,
        lobby_id: DiscordLobbyId,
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
        // SAFETY: Non-null `count` is the out-parameter provided by the caller.
        unsafe { *count = local.members.len() as i32 };
        DISCORD_RESULT_OK
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::discord::abi::DISCORD_LOBBY_TYPE_PRIVATE;
    use std::collections::HashMap;

    fn sample_lobby() -> LocalLobby {
        let mut metadata = BTreeMap::new();
        metadata.insert("mode".into(), "coop".into());
        metadata.insert("map".into(), "forest".into());
        metadata.insert("region".into(), "eu".into());
        LocalLobby {
            id: 7,
            lan_id: "7".into(),
            r#type: DISCORD_LOBBY_TYPE_PUBLIC,
            owner_id: 100,
            secret: "sec".into(),
            capacity: 4,
            locked: false,
            metadata,
            members: vec![100],
            member_names: HashMap::new(),
            member_metadata: HashMap::new(),
            connected: true,
        }
    }

    #[test]
    fn rollback_lobby_update_preserves_concurrent_field_and_key_mutations() {
        let mut lobby = sample_lobby();
        let txn = LobbyTransactionObj {
            vtable: lobby_txn_vtable(),
            lobby_type: Some(DISCORD_LOBBY_TYPE_PRIVATE),
            owner_id: None,
            capacity: Some(8),
            locked: Some(true),
            meta_ops: vec![
                MetaOp::Set("mode".into(), "versus".into()),
                MetaOp::Set("difficulty".into(), "hard".into()),
                MetaOp::Delete("region".into()),
            ],
        };

        let undo = apply_lobby_update(&mut lobby, txn);

        // Concurrent edits while core.state is unlocked:
        // - `owner_id` was untouched by txn -> must stay 200.
        lobby.owner_id = 200;
        // - `capacity` was modified by txn (4 -> 8), then concurrently updated to 12 -> must stay 12.
        lobby.capacity = 12;
        // - `map` metadata key was untouched by txn -> must stay "desert".
        lobby.metadata.insert("map".into(), "desert".into());
        // - `mode` was modified by txn ("coop" -> "versus"), then concurrently set to "ranked" -> must stay "ranked".
        lobby.metadata.insert("mode".into(), "ranked".into());
        // - `region` was deleted by txn, then concurrently re-added as "us" -> must stay "us".
        lobby.metadata.insert("region".into(), "us".into());
        // - `extra` was added concurrently -> must stay "keep".
        lobby.metadata.insert("extra".into(), "keep".into());

        rollback_lobby_update(&mut lobby, undo);

        // Still-matching txn writes roll back.
        assert_eq!(lobby.r#type, DISCORD_LOBBY_TYPE_PUBLIC);
        assert!(!lobby.locked);
        assert!(!lobby.metadata.contains_key("difficulty"));

        // Concurrent mutations are preserved.
        assert_eq!(lobby.owner_id, 200);
        assert_eq!(lobby.capacity, 12);
        assert_eq!(
            lobby.metadata.get("map").map(String::as_str),
            Some("desert")
        );
        assert_eq!(
            lobby.metadata.get("mode").map(String::as_str),
            Some("ranked")
        );
        assert_eq!(lobby.metadata.get("region").map(String::as_str), Some("us"));
        assert_eq!(
            lobby.metadata.get("extra").map(String::as_str),
            Some("keep")
        );
    }

    #[test]
    fn rollback_lobby_update_restores_key_set_then_deleted_in_same_txn() {
        let mut lobby = sample_lobby();
        let txn = LobbyTransactionObj {
            vtable: lobby_txn_vtable(),
            lobby_type: None,
            owner_id: None,
            capacity: None,
            locked: None,
            meta_ops: vec![
                MetaOp::Set("mode".into(), "tmp".into()),
                MetaOp::Delete("mode".into()),
            ],
        };

        let undo = apply_lobby_update(&mut lobby, txn);
        assert!(!lobby.metadata.contains_key("mode"));

        rollback_lobby_update(&mut lobby, undo);
        assert_eq!(lobby.metadata.get("mode").map(String::as_str), Some("coop"));
    }
}
