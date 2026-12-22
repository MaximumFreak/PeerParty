#![expect(non_snake_case, reason = "vendor C ABI PascalCase naming")]

use super::*;

// ============================================================================
// Relationships & Users
// ============================================================================

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_GetUser(
        client: *mut Discord_Client,
        user_id: u64,
        out: *mut Discord_UserHandle,
    ) -> bool {
        let Some(state) = client_state(client) else {
            return false;
        };
        let mut st = lock_social(&state, "discord.social.user");
        st.refresh_relationships();
        let Some(user) = st.find_user(user_id) else {
            return false;
        };
        // SAFETY: Caller passed a valid `out` handle pointer (checked for null inside `write_handle`).
        unsafe { write_handle(out, user, |dst, p| dst.opaque = p) };
        true
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_GetRelationshipHandle(
        client: *mut Discord_Client,
        user_id: u64,
        out: *mut Discord_RelationshipHandle,
    ) {
        let rel = if let Some(state) = client_state(client) {
            let mut st = lock_social(&state, "discord.social.rel");
            st.refresh_relationships();
            st.find_user(user_id)
                .map(|u| u.relationship())
                .unwrap_or_default()
        } else {
            super::super::state::RelationshipData::default()
        };
        // SAFETY: Caller passed a valid `out` handle pointer (checked for null inside `write_handle`).
        unsafe { write_handle(out, rel, |dst, p| dst.opaque = p) };
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_GetRelationships(
        client: *mut Discord_Client,
        out: *mut Discord_RelationshipHandleSpan,
    ) {
        if out.is_null() {
            return;
        }
        let Some(state) = client_state(client) else {
            // SAFETY: `out` was checked non-null and is valid for writing a span.
            unsafe { *out = Discord_RelationshipHandleSpan::default() };
            return;
        };
        let mut st = lock_social(&state, "discord.social.rels");
        st.refresh_relationships();
        let handles: Vec<Discord_RelationshipHandle> = st
            .relationships
            .iter()
            .map(|u| Discord_RelationshipHandle {
                opaque: box_opaque(u.relationship()),
            })
            .collect();
        let (ptr, size) = alloc_span_raw(&handles);
        // SAFETY: `out` was checked non-null and is valid for writing a span.
        unsafe { *out = Discord_RelationshipHandleSpan { ptr, size } };
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_GetRelationshipsByGroup(
        client: *mut Discord_Client,
        group_type: i32,
        out: *mut Discord_RelationshipHandleSpan,
    ) {
        if out.is_null() {
            return;
        }
        if group_type == RELATIONSHIP_GROUP_OFFLINE
            || group_type == RELATIONSHIP_GROUP_ONLINE_ELSEWHERE
        {
            // SAFETY: `out` was checked non-null and is valid for writing a span.
            unsafe { *out = Discord_RelationshipHandleSpan::default() };
            return;
        }
        if group_type == RELATIONSHIP_GROUP_ONLINE_PLAYING_GAME {
            // SAFETY: `client` and `out` are forwarded unchanged from the C caller.
            unsafe { Discord_Client_GetRelationships(client, out) };
        } else {
            // SAFETY: `out` was checked non-null and is valid for writing a span.
            unsafe { *out = Discord_RelationshipHandleSpan::default() };
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SearchFriendsByUsername(
        client: *mut Discord_Client,
        search_str: Discord_String,
        out: *mut Discord_UserHandleSpan,
    ) {
        if out.is_null() {
            return;
        }
        let Some(state) = client_state(client) else {
            // SAFETY: `out` was checked non-null and is valid for writing a span.
            unsafe { *out = Discord_UserHandleSpan::default() };
            return;
        };
        let needle = read_string(search_str).to_ascii_lowercase();
        let mut st = lock_social(&state, "discord.social.search");
        st.refresh_relationships();
        let handles: Vec<Discord_UserHandle> = st
            .relationships
            .iter()
            .filter(|u| {
                needle.is_empty()
                    || u.username.to_ascii_lowercase().contains(&needle)
                    || u.display_name.to_ascii_lowercase().contains(&needle)
            })
            .map(|u| Discord_UserHandle {
                opaque: box_opaque(u.clone()),
            })
            .collect();
        let (ptr, size) = alloc_span_raw(&handles);
        // SAFETY: `out` was checked non-null and is valid for writing a span.
        unsafe { *out = Discord_UserHandleSpan { ptr, size } };
    }
}

macro_rules! impl_rel_ok_by_id {
    ($($fn_name:ident),* $(,)?) => {
        $(
            ffi_fn! {
                pub unsafe extern "C" fn $fn_name(
                    client: *mut Discord_Client,
                    _user_id: u64,
                    cb: ResultCb,
                    free: Discord_FreeFn,
                    ud: *mut c_void,
                ) {
                    queue_result_cb(client, cb, free, ud, ClientResultData::ok());
                }
            }
        )*
    };
}

impl_rel_ok_by_id!(
    Discord_Client_AcceptDiscordFriendRequest,
    Discord_Client_AcceptGameFriendRequest,
    Discord_Client_BlockUser,
    Discord_Client_CancelDiscordFriendRequest,
    Discord_Client_CancelGameFriendRequest,
    Discord_Client_RejectDiscordFriendRequest,
    Discord_Client_RejectGameFriendRequest,
    Discord_Client_RemoveDiscordAndGameFriend,
    Discord_Client_RemoveGameFriend,
    Discord_Client_SendDiscordFriendRequestById,
    Discord_Client_SendGameFriendRequestById,
    Discord_Client_UnblockUser,
);

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SendDiscordFriendRequest(
        client: *mut Discord_Client,
        _username: Discord_String,
        cb: ResultCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        queue_result_cb(client, cb, free, ud, ClientResultData::ok());
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SendGameFriendRequest(
        client: *mut Discord_Client,
        _username: Discord_String,
        cb: ResultCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        queue_result_cb(client, cb, free, ud, ClientResultData::ok());
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetRelationshipCreatedCallback(
        client: *mut Discord_Client,
        cb: U64BoolCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = Arc::new(CallbackBox::new(cb, free, ud));
        let _old = client_state(client)
            .and_then(|state| lock_social(&state, "discord.social.cb").on_relationship_created.replace(boxed));
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetRelationshipDeletedCallback(
        client: *mut Discord_Client,
        cb: U64BoolCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = Arc::new(CallbackBox::new(cb, free, ud));
        let _old = client_state(client)
            .and_then(|state| lock_social(&state, "discord.social.cb").on_relationship_deleted.replace(boxed));
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetRelationshipGroupsUpdatedCallback(
        client: *mut Discord_Client,
        cb: U64Cb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = Arc::new(CallbackBox::new(cb, free, ud));
        let _old = client_state(client)
            .and_then(|state| lock_social(&state, "discord.social.cb").on_relationship_groups_updated.replace(boxed));
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetUserUpdatedCallback(
        client: *mut Discord_Client,
        cb: U64Cb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = Arc::new(CallbackBox::new(cb, free, ud));
        let _old = client_state(client)
            .and_then(|state| lock_social(&state, "discord.social.cb").on_user_updated.replace(boxed));
    }
}

// ============================================================================
// Rich Presence & Activity Invites
// ============================================================================

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_UpdateRichPresence(
        client: *mut Discord_Client,
        activity: *mut Discord_Activity,
        cb: ResultCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        if let Some(state) = client_state(client) {
            let act = (!activity.is_null())
                // SAFETY: Non-null `activity` points to a valid `Discord_Activity` handle.
                .then(|| unsafe { ref_opaque::<ActivityData>((*activity).opaque) })
                .flatten()
                .cloned();
            let mut st = lock_social(&state, "discord.social.presence");
            st.activity = act;
            if lan().is_some() {
                st.publish_presence();
            }
        }
        queue_result_cb(client, cb, free, ud, ClientResultData::ok());
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_ClearRichPresence(client: *mut Discord_Client) {
        if let Some(state) = client_state(client) {
            let mut st = lock_social(&state, "discord.social.presence");
            st.activity = None;
            if lan().is_some() {
                st.publish_presence();
            }
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetOnlineStatus(
        client: *mut Discord_Client,
        status: i32,
        cb: ResultCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.status").online_status = status;
        }
        queue_result_cb(client, cb, free, ud, ClientResultData::ok());
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_RegisterLaunchCommand(
        _client: *mut Discord_Client,
        _app_id: u64,
        _command: Discord_String,
    ) -> bool {
        true
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_RegisterLaunchSteamApplication(
        _client: *mut Discord_Client,
        _app_id: u64,
        _steam_app_id: u32,
    ) -> bool {
        true
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SendActivityInvite(
        client: *mut Discord_Client,
        user_id: u64,
        _content: Discord_String,
        cb: ResultCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let Some(state) = client_state(client) else {
            queue_result_cb(
                client,
                cb,
                free,
                ud,
                ClientResultData::err(ERROR_TYPE_CLIENT_NOT_READY, 400, "no client"),
            );
            return;
        };
        let mut st = lock_social(&state, "discord.social.invite");
        let secret = st
            .activity
            .as_ref()
            .and_then(|a| a.secrets.as_ref())
            .map(|s| s.join.clone())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                st.lobbies
                    .values()
                    .next()
                    .map(|l| l.secret.clone())
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or_default();
        let lan_lobby_id = st.lobbies.values().next().map(|l| l.lan_id.clone());
        if let Some(peer) = st.peer_of_user(user_id)
            && let Some(lan_ref) = lan()
        {
            let lan_lobby = lan_lobby_id.as_deref().and_then(|id| lan_ref.lobby(id));
            let _ = lan_ref.invite(Some(peer), &secret, lan_lobby.as_ref());
        }
        let boxed = CallbackBox::new(cb, free, ud);
        st.push_cb(move || call_result_cb(boxed, ClientResultData::ok()));
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SendActivityJoinRequest(
        client: *mut Discord_Client,
        _user_id: u64,
        cb: ResultCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        queue_result_cb(client, cb, free, ud, ClientResultData::ok());
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SendActivityJoinRequestReply(
        client: *mut Discord_Client,
        invite_ptr: *mut Discord_ActivityInvite,
        cb: ResultCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        if let Some(inv) = (!invite_ptr.is_null())
            // SAFETY: Non-null `invite_ptr` points to a valid `Discord_ActivityInvite` handle.
            .then(|| unsafe { ref_opaque::<ActivityInviteData>((*invite_ptr).opaque) })
            .flatten()
        {
            let sender = inv.sender_id;
            // SAFETY: Arguments are forwarded unchanged from the C caller.
            unsafe {
                Discord_Client_SendActivityInvite(
                    client,
                    sender,
                    Discord_String::default(),
                    cb,
                    free,
                    ud,
                );
            }
            return;
        }
        queue_result_cb(client, cb, free, ud, ClientResultData::ok());
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_AcceptActivityInvite(
        client: *mut Discord_Client,
        invite_ptr: *mut Discord_ActivityInvite,
        cb: ResultStringCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        let Some(state) = client_state(client) else {
            if let Some(f) = boxed.func {
                let mut res = Discord_ClientResult {
                    opaque: box_opaque(ClientResultData::err(
                        ERROR_TYPE_CLIENT_NOT_READY,
                        400,
                        "no client",
                    )),
                };
                // SAFETY: `f` is the caller-supplied C callback expecting a valid result pointer and string.
                unsafe { f(&mut res, Discord_String::default(), boxed.user_data()) };
            }
            return;
        };
        let inv = (!invite_ptr.is_null())
            // SAFETY: Non-null `invite_ptr` points to a valid `Discord_ActivityInvite` handle.
            .then(|| unsafe { ref_opaque::<ActivityInviteData>((*invite_ptr).opaque) })
            .flatten()
            .cloned();
        let mut st = lock_social(&state, "discord.social.accept");
        let secret = inv.as_ref().and_then(|i| {
            st.invite_secrets_by_msg
                .get(&i.message_id)
                .cloned()
                .or_else(|| st.invite_secrets_by_sender.get(&i.sender_id).cloned())
                .or_else(|| (!i.session_id.is_empty()).then(|| i.session_id.clone()))
        });
        let Some(secret) = secret else {
            st.push_cb(move || {
                if let Some(f) = boxed.func {
                    let mut res = Discord_ClientResult {
                        opaque: box_opaque(ClientResultData::err(
                            ERROR_TYPE_NETWORK_ERROR,
                            HTTP_STATUS_NOT_FOUND,
                            "invite not found",
                        )),
                    };
                    // SAFETY: `f` is the caller-supplied C callback expecting a valid result pointer and string.
                    unsafe { f(&mut res, Discord_String::default(), boxed.user_data()) };
                }
            });
            return;
        };
        let s_cb = secret.clone();
        st.push_cb(move || {
            if let Some(f) = boxed.func {
                let mut res = Discord_ClientResult {
                    opaque: box_opaque(ClientResultData::ok()),
                };
                // SAFETY: `f` is the caller-supplied C callback; `borrowed_string(&s_cb)` lives for the call.
                unsafe { f(&mut res, borrowed_string(&s_cb), boxed.user_data()) };
            }
        });
        if let Some(join_cb) = st.on_activity_join.clone()
            && let Some(f) = join_cb.func
        {
            let s_join = secret.clone();
            // SAFETY: `f` is the registered C callback; `borrowed_string(&s_join)` lives for the call.
            st.push_cb(move || unsafe { f(borrowed_string(&s_join), join_cb.user_data()) });
        }
        if let Some(join_app_cb) = st.on_activity_join_with_app.clone()
            && let Some(f) = join_app_cb.func
        {
            let app_id = st.application_id;
            // SAFETY: `f` is the registered C callback; `borrowed_string(&secret)` lives for the call.
            st.push_cb(move || unsafe { f(app_id, borrowed_string(&secret), join_app_cb.user_data()) });
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetActivityInviteCreatedCallback(
        client: *mut Discord_Client,
        cb: ActivityInviteCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = Arc::new(CallbackBox::new(cb, free, ud));
        let _old = client_state(client)
            .and_then(|state| lock_social(&state, "discord.social.cb").on_activity_invite_created.replace(boxed));
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetActivityInviteUpdatedCallback(
        client: *mut Discord_Client,
        cb: ActivityInviteCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = Arc::new(CallbackBox::new(cb, free, ud));
        let _old = client_state(client)
            .and_then(|state| lock_social(&state, "discord.social.cb").on_activity_invite_updated.replace(boxed));
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetActivityJoinCallback(
        client: *mut Discord_Client,
        cb: StringCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = Arc::new(CallbackBox::new(cb, free, ud));
        let _old = client_state(client)
            .and_then(|state| lock_social(&state, "discord.social.cb").on_activity_join.replace(boxed));
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetActivityJoinWithApplicationCallback(
        client: *mut Discord_Client,
        cb: U64StringCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = Arc::new(CallbackBox::new(cb, free, ud));
        let _old = client_state(client)
            .and_then(|state| lock_social(&state, "discord.social.cb").on_activity_join_with_app.replace(boxed));
    }
}
