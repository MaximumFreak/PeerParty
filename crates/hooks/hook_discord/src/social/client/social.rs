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
        let mut handles: Vec<Discord_RelationshipHandle> = st
            .relationships
            .iter()
            .map(|u| Discord_RelationshipHandle {
                opaque: box_opaque(u.relationship()),
            })
            .collect();
        let (ptr, size) = alloc_span_raw(&handles);
        if ptr.is_null() && !handles.is_empty() {
            for h in &mut handles {
                // SAFETY: `h.opaque` was just created by `box_opaque` above and not returned.
                unsafe {
                    super::super::handles::drop_opaque::<super::super::state::RelationshipData>(
                        &mut h.opaque,
                    );
                }
            }
        }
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

fn contains_ascii_ci(haystack: &str, needle: &str) -> bool {
    let nb = needle.as_bytes();
    if nb.is_empty() {
        return true;
    }
    haystack
        .as_bytes()
        .windows(nb.len())
        .any(|w| w.eq_ignore_ascii_case(nb))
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
        let needle = read_string(search_str);
        let mut st = lock_social(&state, "discord.social.search");
        st.refresh_relationships();
        let mut handles: Vec<Discord_UserHandle> = st
            .relationships
            .iter()
            .filter(|u| {
                contains_ascii_ci(&u.username, &needle)
                    || contains_ascii_ci(&u.display_name, &needle)
            })
            .map(|u| Discord_UserHandle {
                opaque: box_opaque(u.clone()),
            })
            .collect();
        let (ptr, size) = alloc_span_raw(&handles);
        if ptr.is_null() && !handles.is_empty() {
            for h in &mut handles {
                // SAFETY: `h.opaque` was just created by `box_opaque(UserData)` above and not returned.
                unsafe {
                    super::super::handles::drop_opaque::<super::super::state::UserData>(
                        &mut h.opaque,
                    );
                }
            }
        }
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

impl_client_cb_setters!(
    (
        Discord_Client_SetRelationshipCreatedCallback,
        U64BoolCb,
        on_relationship_created
    ),
    (
        Discord_Client_SetRelationshipDeletedCallback,
        U64BoolCb,
        on_relationship_deleted
    ),
    (
        Discord_Client_SetRelationshipGroupsUpdatedCallback,
        U64Cb,
        on_relationship_groups_updated
    ),
    (
        Discord_Client_SetUserUpdatedCallback,
        U64Cb,
        on_user_updated
    ),
);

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
        let min_lobby = st.lobbies.values().min_by_key(|l| l.id);
        let secret = st
            .activity
            .as_ref()
            .and_then(|a| a.secrets.as_ref())
            .map(|s| s.join.as_str())
            .filter(|s| !s.is_empty())
            .or_else(|| min_lobby.map(|l| l.secret.as_str()).filter(|s| !s.is_empty()))
            .map(str::to_owned)
            .unwrap_or_default();
        let lan_lobby_id = min_lobby.map(|l| l.lan_id.clone());
        let boxed = CallbackBox::new(cb, free, ud);
        if secret.is_empty() {
            st.push_cb(move || {
                call_result_cb(
                    boxed,
                    ClientResultData::err(ERROR_TYPE_CLIENT_NOT_READY, 400, "no activity secret"),
                );
            });
            return;
        }
        let Some(peer) = st.peer_of_user(user_id) else {
            st.push_cb(move || {
                call_result_cb(
                    boxed,
                    ClientResultData::err(ERROR_TYPE_CLIENT_NOT_READY, 404, "peer not found"),
                );
            });
            return;
        };
        let Some(lan_ref) = lan() else {
            st.push_cb(move || {
                call_result_cb(
                    boxed,
                    ClientResultData::err(ERROR_TYPE_CLIENT_NOT_READY, 503, "lan unavailable"),
                );
            });
            return;
        };
        st.push_cb(move || call_result_cb(boxed, ClientResultData::ok()));
        drop(st);
        let lan_lobby = lan_lobby_id.as_deref().and_then(|id| lan_ref.lobby(id));
        let _ = lan_ref.invite(Some(peer), &secret, lan_lobby.as_ref());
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
                // Ownership of `res.opaque` transfers to the callback (`cdiscord.h`).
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
                    // Ownership of `res.opaque` transfers to the callback (`cdiscord.h`).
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
                // Ownership of `res.opaque` transfers to the callback (`cdiscord.h`).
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

impl_client_cb_setters!(
    (
        Discord_Client_SetActivityInviteCreatedCallback,
        ActivityInviteCb,
        on_activity_invite_created
    ),
    (
        Discord_Client_SetActivityInviteUpdatedCallback,
        ActivityInviteCb,
        on_activity_invite_updated
    ),
    (
        Discord_Client_SetActivityJoinCallback,
        StringCb,
        on_activity_join
    ),
    (
        Discord_Client_SetActivityJoinWithApplicationCallback,
        U64StringCb,
        on_activity_join_with_app
    ),
);

#[cfg(test)]
mod tests {
    use super::contains_ascii_ci;

    fn matches_user(username: &str, display_name: &str, needle: &str) -> bool {
        contains_ascii_ci(username, needle) || contains_ascii_ci(display_name, needle)
    }

    #[test]
    fn empty_needle_matches_all() {
        assert!(contains_ascii_ci("alice", ""));
        assert!(contains_ascii_ci("", ""));
        assert!(matches_user("alice", "Alice", ""));
    }

    #[test]
    fn mixed_case_substring_matches_username_and_display_name() {
        assert!(matches_user("CoolUser42", "Plain Name", "oolu"));
        assert!(matches_user("CoolUser42", "Plain Name", "USER4"));
        assert!(matches_user("other_id", "Alpha Bravo", "lpha b"));
        assert!(matches_user("other_id", "Alpha Bravo", "BRAVO"));
    }

    #[test]
    fn non_match_returns_false() {
        assert!(!contains_ascii_ci("CoolUser42", "xyz"));
        assert!(!matches_user("alice", "Wonder", "bob"));
    }

    #[test]
    fn needle_longer_than_haystack_returns_false() {
        assert!(!contains_ascii_ci("ab", "abc"));
        assert!(!contains_ascii_ci("", "a"));
    }

    #[test]
    fn non_ascii_utf8_matches_ascii_ci_and_exact_non_ascii() {
        assert!(contains_ascii_ci("café_User", "CAFé_u"));
        assert!(contains_ascii_ci("日本語_Name", "日本語_name"));
        assert!(!contains_ascii_ci("café_User", "cafe_user"));
        assert!(!contains_ascii_ci("café", "CAFÉ"));
        assert!(matches_user("plain", "ÜberPlayer", "ÜBERp"));
    }
}
