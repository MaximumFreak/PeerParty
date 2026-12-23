#![expect(non_snake_case, reason = "vendor C ABI PascalCase naming")]

use super::*;

// ============================================================================
// Lobbies
// ============================================================================

pub(super) fn create_or_join_lobby_impl(
    client: *mut Discord_Client,
    secret_str: String,
    lobby_metadata: BTreeMap<String, String>,
    member_metadata: BTreeMap<String, String>,
    cb: ResultU64Cb,
    free: Discord_FreeFn,
    ud: *mut c_void,
) {
    let boxed = CallbackBox::new(cb, free, ud);
    let Some(state) = client_state(client) else {
        call_result_u64_cb(
            boxed,
            ClientResultData::err(ERROR_TYPE_CLIENT_NOT_READY, 400, "no client"),
            0,
        );
        return;
    };
    if secret_str.is_empty() {
        let mut st = lock_social(&state, "discord.social.lobby");
        st.push_cb(move || {
            call_result_u64_cb(boxed, ClientResultData::validation("empty lobby secret"), 0)
        });
        return;
    }
    let lid = social_lobby_id(&secret_str);
    let mut st = lock_social(&state, "discord.social.lobby");
    // Already in this lobby?
    if st.lobbies.contains_key(&lid) {
        st.push_cb(move || call_result_u64_cb(boxed, ClientResultData::ok(), lid));
        return;
    }
    // Search LAN first so peers using the same secret join the same lobby.
    if let Some(lan_ref) = lan() {
        let mut q = peerparty_core::Query::new(NS);
        q.max_results = 64;
        let search_id = lan_ref.search(q);
        st.pending_lobby_searches.insert(
            search_id,
            PendingLobbyOp {
                secret: secret_str,
                lobby_id: lid,
                lobby_metadata,
                member_metadata,
                callback: boxed,
            },
        );
        return;
    }
    // Offline / unit-test path: create locally immediately.
    st.create_local_lobby(secret_str, lid, lobby_metadata, member_metadata);
    if let Some(created_cb) = st.on_lobby_created.clone()
        && let Some(f) = created_cb.func
    {
        // SAFETY: `f` is the registered C callback invoked with its paired `user_data`.
        st.push_cb(move || unsafe { f(lid, created_cb.user_data()) });
    }
    st.push_cb(move || call_result_u64_cb(boxed, ClientResultData::ok(), lid));
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_CreateOrJoinLobby(
        client: *mut Discord_Client,
        secret: Discord_String,
        cb: ResultU64Cb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        create_or_join_lobby_impl(
            client,
            read_string(secret),
            BTreeMap::new(),
            BTreeMap::new(),
            cb,
            free,
            ud,
        );
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_CreateOrJoinLobbyWithMetadata(
        client: *mut Discord_Client,
        secret: Discord_String,
        lobby_metadata: Discord_Properties,
        member_metadata: Discord_Properties,
        cb: ResultU64Cb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        create_or_join_lobby_impl(
            client,
            read_string(secret),
            read_properties(lobby_metadata),
            read_properties(member_metadata),
            cb,
            free,
            ud,
        );
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_LeaveLobby(
        client: *mut Discord_Client,
        lobby_id: u64,
        cb: ResultCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        if let Some(state) = client_state(client) {
            let mut st = lock_social(&state, "discord.social.leave");
            if let Some(removed) = st.lobbies.remove(&lobby_id) {
                st.lan_to_social_lobby.remove(&removed.lan_id);
                if let Some(lan_ref) = lan() {
                    let _ = lan_ref.leave(&removed.lan_id);
                }
                if let Some(del_cb) = st.on_lobby_deleted.clone()
                    && let Some(f) = del_cb.func
                {
                    // SAFETY: `f` is the registered C callback invoked with its paired `user_data`.
                    st.push_cb(move || unsafe { f(lobby_id, del_cb.user_data()) });
                }
            }
            let boxed = CallbackBox::new(cb, free, ud);
            st.push_cb(move || call_result_cb(boxed, ClientResultData::ok()));
        } else {
            queue_result_cb(client, cb, free, ud, ClientResultData::ok());
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_GetLobbyHandle(
        client: *mut Discord_Client,
        lobby_id: u64,
        out: *mut Discord_LobbyHandle,
    ) -> bool {
        let Some(state) = client_state(client) else {
            return false;
        };
        let st = lock_social(&state, "discord.social.lobby");
        let Some(lobby) = st.lobbies.get(&lobby_id) else {
            return false;
        };
        // SAFETY: Caller passed a valid `out` handle pointer (checked for null inside `write_handle`).
        unsafe { write_handle(out, lobby.clone(), |dst, p| dst.opaque = p) };
        true
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_GetLobbyIds(
        client: *mut Discord_Client,
        out: *mut Discord_UInt64Span,
    ) {
        if out.is_null() {
            return;
        }
        let ids: Vec<u64> = client_state(client)
            .map(|s| {
                let st = lock_social(&s, "discord.social.lobbies");
                let mut v: Vec<u64> = st.lobbies.keys().copied().collect();
                v.sort_unstable();
                v
            })
            .unwrap_or_default();
        let (ptr, size) = alloc_span_raw(&ids);
        // SAFETY: `out` was checked non-null and is valid for writing a `Discord_UInt64Span`.
        unsafe { *out = Discord_UInt64Span { ptr, size } };
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_GetUserGuilds(
        client: *mut Discord_Client,
        cb: GetGuildsCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        let run = move || {
            if let Some(f) = boxed.func {
                let mut res = Discord_ClientResult {
                    opaque: box_opaque(ClientResultData::ok()),
                };
                // SAFETY: `f` is the caller-supplied C callback expecting a valid result pointer and span.
                unsafe { f(&mut res, Discord_GuildMinimalSpan::default(), boxed.user_data()) };
            }
        };
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.guilds").push_cb(run);
        } else {
            run();
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_GetGuildChannels(
        client: *mut Discord_Client,
        _guild_id: u64,
        cb: GetGuildChannelsCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        let run = move || {
            if let Some(f) = boxed.func {
                let mut res = Discord_ClientResult {
                    opaque: box_opaque(ClientResultData::ok()),
                };
                // SAFETY: `f` is the caller-supplied C callback expecting a valid result pointer and span.
                unsafe { f(&mut res, Discord_GuildChannelSpan::default(), boxed.user_data()) };
            }
        };
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.guilds").push_cb(run);
        } else {
            run();
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_JoinLinkedLobbyGuild(
        client: *mut Discord_Client,
        _lobby_id: u64,
        _merge_cb: VoidCb,
        merge_free: Discord_FreeFn,
        merge_ud: *mut c_void,
        cb: ResultStringCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let _merge = CallbackBox::new(_merge_cb, merge_free, merge_ud);
        let boxed = CallbackBox::new(cb, free, ud);
        let run = move || {
            if let Some(f) = boxed.func {
                let mut res = Discord_ClientResult {
                    opaque: box_opaque(ClientResultData::ok()),
                };
                // SAFETY: `f` is the caller-supplied C callback expecting a valid result pointer and string.
                unsafe { f(&mut res, Discord_String::default(), boxed.user_data()) };
            }
        };
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.guilds").push_cb(run);
        } else {
            run();
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_LinkChannelToLobby(
        client: *mut Discord_Client,
        _lobby_id: u64,
        _channel_id: u64,
        cb: ResultCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        queue_result_cb(client, cb, free, ud, ClientResultData::ok());
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_UnlinkChannelFromLobby(
        client: *mut Discord_Client,
        _lobby_id: u64,
        cb: ResultCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        queue_result_cb(client, cb, free, ud, ClientResultData::ok());
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetLobbyCreatedCallback(
        client: *mut Discord_Client,
        cb: U64Cb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = Arc::new(CallbackBox::new(cb, free, ud));
        let _old = client_state(client)
            .and_then(|state| lock_social(&state, "discord.social.cb").on_lobby_created.replace(boxed));
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetLobbyDeletedCallback(
        client: *mut Discord_Client,
        cb: U64Cb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = Arc::new(CallbackBox::new(cb, free, ud));
        let _old = client_state(client)
            .and_then(|state| lock_social(&state, "discord.social.cb").on_lobby_deleted.replace(boxed));
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetLobbyUpdatedCallback(
        client: *mut Discord_Client,
        cb: U64Cb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = Arc::new(CallbackBox::new(cb, free, ud));
        let _old = client_state(client)
            .and_then(|state| lock_social(&state, "discord.social.cb").on_lobby_updated.replace(boxed));
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetLobbyMemberAddedCallback(
        client: *mut Discord_Client,
        cb: U64U64Cb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = Arc::new(CallbackBox::new(cb, free, ud));
        let _old = client_state(client)
            .and_then(|state| lock_social(&state, "discord.social.cb").on_lobby_member_added.replace(boxed));
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetLobbyMemberRemovedCallback(
        client: *mut Discord_Client,
        cb: U64U64Cb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = Arc::new(CallbackBox::new(cb, free, ud));
        let _old = client_state(client)
            .and_then(|state| lock_social(&state, "discord.social.cb").on_lobby_member_removed.replace(boxed));
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetLobbyMemberUpdatedCallback(
        client: *mut Discord_Client,
        cb: U64U64Cb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = Arc::new(CallbackBox::new(cb, free, ud));
        let _old = client_state(client)
            .and_then(|state| lock_social(&state, "discord.social.cb").on_lobby_member_updated.replace(boxed));
    }
}
