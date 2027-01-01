//! `Discord_Client_*` and global callback-pump FFI entry points for the
//! Discord Social SDK (`discord_partner_sdk.dll`).

pub(super) use std::collections::{BTreeMap, HashMap};
pub(super) use std::ffi::c_void;
pub(super) use std::sync::Arc;
pub(super) use std::sync::atomic::Ordering;

pub(super) use peerparty_core::sync::traced::Mutex;
pub(super) use peerparty_core::{Attr, Event, JoinResult, MemberStatus, Value};

pub(super) use crate::discord::NS;
pub(super) use crate::discord::state::lan;
pub(super) use crate::sys::ffi::ffi_fn;
pub(super) use crate::sys::win::LastErrorGuard;
pub(super) use crate::{invite, log, net};

pub(super) use super::abi::{
    ACTIVITY_ACTION_JOIN, AUTH_CHALLENGE_S256, AUTH_TOKEN_BEARER, ActivityInviteCb, AudioDeviceCb,
    AudioDeviceSpanCb, AuthorizationCb, BoolCb, CALL_STATUS_DISCONNECTED, CLIENT_ERROR_NONE,
    CLIENT_STATUS_DISCONNECTED, CLIENT_STATUS_READY, CallbackBox, DeviceChangeCb, Discord_Activity,
    Discord_ActivityInvite, Discord_AudioDevice, Discord_AudioDeviceSpan,
    Discord_AuthorizationArgs, Discord_AuthorizationCodeVerifier, Discord_Call, Discord_CallSpan,
    Discord_ChannelHandle, Discord_Client, Discord_ClientCreateOptions, Discord_ClientResult,
    Discord_DeviceAuthorizationArgs, Discord_DiscordClientGuildVoiceSnapshot, Discord_FreeFn,
    Discord_GuildChannelSpan, Discord_GuildMinimalSpan, Discord_LobbyHandle, Discord_MessageHandle,
    Discord_MessageHandleSpan, Discord_Properties, Discord_RelationshipHandle,
    Discord_RelationshipHandleSpan, Discord_String, Discord_UInt64Span, Discord_UserHandle,
    Discord_UserHandleSpan, Discord_UserMessageSummary, Discord_UserMessageSummarySpan,
    Discord_VoiceSettings, ERROR_TYPE_CLIENT_NOT_READY, ERROR_TYPE_NETWORK_ERROR,
    ExchangeChildTokenCb, FetchCurrentUserCb, GetConnectedUserCb, GetGuildChannelsCb,
    GetGuildVoiceChannelCb, GetGuildsCb, GetMessagesCb, GetSummariesCb, GetVoiceSettingsCb,
    GuildVoiceErrorCb, HTTP_STATUS_NOT_FOUND, LogCb, RELATIONSHIP_GROUP_OFFLINE,
    RELATIONSHIP_GROUP_ONLINE_ELSEWHERE, RELATIONSHIP_GROUP_ONLINE_PLAYING_GAME, ResultCb,
    ResultStringCb, ResultU64Cb, StatusChangedCb, StringCb, TokenExchangeCb, U64BoolCb, U64Cb,
    U64StringCb, U64U64BoolCb, U64U64Cb, UserAudioCapturedCb, UserAudioReceivedCb,
    VoiceSettingsUpdatedCb, VoidCb, alloc_span_raw, borrowed_string, read_properties, read_string,
};
pub(super) use super::handles::{box_opaque, drop_opaque, ref_opaque, write_handle};
pub(super) use super::state::{
    ActivityData, ActivityInviteData, AudioDeviceData, AuthCodeChallengeData, AuthCodeVerifierData,
    CallHandleData, CallInner, ChannelData, ClientHandle, ClientResultData, FREE_THREADED,
    GuildVoiceSnapshotData, KEY_SOCIAL_SECRET, MessageData, PUMP_WAKE, PendingLobbyOp,
    SOCK_SOCIAL_DM, SOCK_SOCIAL_LOBBY_MSG, SocialLobbyData, SocialState, UserMessageSummaryData,
    active_social, clear_active_social_if, decode_wire_message, dm_channel_id, encode_wire_message,
    lock_social, my_social_user_id, notify_pump_wake, now_unix_ms, set_active_social,
    social_lobby_id, social_user_id,
};

macro_rules! impl_client_cb_setters {
    ($( ($fn:ident, $cb_ty:ty, $field:ident) ),* $(,)?) => {
        $(
            ffi_fn! {
                pub unsafe extern "C" fn $fn(
                    client: *mut Discord_Client,
                    cb: $cb_ty,
                    free: Discord_FreeFn,
                    ud: *mut c_void,
                ) {
                    let boxed = Arc::new(CallbackBox::new(cb, free, ud));
                    let _old = client_state(client)
                        .and_then(|state| lock_social(&state, "discord.social.cb").$field.replace(boxed));
                }
            }
        )*
    };
}

mod lifecycle;
mod lobbies;
mod messaging;
mod social;
mod voice;

pub use lifecycle::{
    Discord_Client_AbortAuthorize, Discord_Client_AbortGetTokenFromDevice,
    Discord_Client_AddLogCallback, Discord_Client_AddVoiceLogCallback, Discord_Client_Authorize,
    Discord_Client_CloseAuthorizeDeviceScreen, Discord_Client_Connect,
    Discord_Client_CreateAuthorizationCodeVerifier, Discord_Client_Disconnect, Discord_Client_Drop,
    Discord_Client_ExchangeChildToken, Discord_Client_FetchCurrentUser,
    Discord_Client_GetApplicationId, Discord_Client_GetCurrentUser,
    Discord_Client_GetCurrentUserV2, Discord_Client_GetDiscordClientConnectedUser,
    Discord_Client_GetProvisionalToken, Discord_Client_GetStatus, Discord_Client_GetToken,
    Discord_Client_GetTokenFromDevice, Discord_Client_GetTokenFromDeviceProvisionalMerge,
    Discord_Client_GetTokenFromProvisionalMerge, Discord_Client_Init, Discord_Client_InitWithBases,
    Discord_Client_InitWithOptions, Discord_Client_IsAuthenticated,
    Discord_Client_IsDiscordAppInstalled, Discord_Client_OpenAuthorizeDeviceScreen,
    Discord_Client_OpenConnectedGamesSettingsInDiscord,
    Discord_Client_ProvisionalUserMergeCompleted, Discord_Client_RefreshToken,
    Discord_Client_RegisterAuthorizeRequestCallback, Discord_Client_RemoveAuthorizeRequestCallback,
    Discord_Client_RevokeToken, Discord_Client_SetApplicationId,
    Discord_Client_SetAuthorizeDeviceScreenClosedCallback, Discord_Client_SetGameWindowPid,
    Discord_Client_SetHttpRequestTimeout, Discord_Client_SetLogDir,
    Discord_Client_SetStatusChangedCallback, Discord_Client_SetThreadPriority,
    Discord_Client_SetTokenExpirationCallback, Discord_Client_SetVoiceLogDir,
    Discord_Client_UnmergeIntoProvisionalAccount,
    Discord_Client_UpdateProvisionalAccountDisplayName, Discord_Client_UpdateToken,
};
pub use lobbies::{
    Discord_Client_CreateOrJoinLobby, Discord_Client_CreateOrJoinLobbyWithMetadata,
    Discord_Client_GetGuildChannels, Discord_Client_GetLobbyHandle, Discord_Client_GetLobbyIds,
    Discord_Client_GetUserGuilds, Discord_Client_JoinLinkedLobbyGuild, Discord_Client_LeaveLobby,
    Discord_Client_LinkChannelToLobby, Discord_Client_SetLobbyCreatedCallback,
    Discord_Client_SetLobbyDeletedCallback, Discord_Client_SetLobbyMemberAddedCallback,
    Discord_Client_SetLobbyMemberRemovedCallback, Discord_Client_SetLobbyMemberUpdatedCallback,
    Discord_Client_SetLobbyUpdatedCallback, Discord_Client_UnlinkChannelFromLobby,
};
pub use messaging::{
    Discord_Client_CanOpenMessageInDiscord, Discord_Client_DeleteUserMessage,
    Discord_Client_EditUserMessage, Discord_Client_GetChannelHandle,
    Discord_Client_GetLobbyMessagesWithLimit, Discord_Client_GetMessageHandle,
    Discord_Client_GetUserMessageSummaries, Discord_Client_GetUserMessagesWithLimit,
    Discord_Client_OpenMessageInDiscord, Discord_Client_SendLobbyMessage,
    Discord_Client_SendLobbyMessageWithMetadata, Discord_Client_SendUserMessage,
    Discord_Client_SendUserMessageWithMetadata, Discord_Client_SetMessageCreatedCallback,
    Discord_Client_SetMessageDeletedCallback, Discord_Client_SetMessageUpdatedCallback,
    Discord_Client_SetShowingChat,
};
pub use social::{
    Discord_Client_AcceptActivityInvite, Discord_Client_AcceptDiscordFriendRequest,
    Discord_Client_AcceptGameFriendRequest, Discord_Client_BlockUser,
    Discord_Client_CancelDiscordFriendRequest, Discord_Client_CancelGameFriendRequest,
    Discord_Client_ClearRichPresence, Discord_Client_GetRelationshipHandle,
    Discord_Client_GetRelationships, Discord_Client_GetRelationshipsByGroup,
    Discord_Client_GetUser, Discord_Client_RegisterLaunchCommand,
    Discord_Client_RegisterLaunchSteamApplication, Discord_Client_RejectDiscordFriendRequest,
    Discord_Client_RejectGameFriendRequest, Discord_Client_RemoveDiscordAndGameFriend,
    Discord_Client_RemoveGameFriend, Discord_Client_SearchFriendsByUsername,
    Discord_Client_SendActivityInvite, Discord_Client_SendActivityJoinRequest,
    Discord_Client_SendActivityJoinRequestReply, Discord_Client_SendDiscordFriendRequest,
    Discord_Client_SendDiscordFriendRequestById, Discord_Client_SendGameFriendRequest,
    Discord_Client_SendGameFriendRequestById, Discord_Client_SetActivityInviteCreatedCallback,
    Discord_Client_SetActivityInviteUpdatedCallback, Discord_Client_SetActivityJoinCallback,
    Discord_Client_SetActivityJoinWithApplicationCallback, Discord_Client_SetOnlineStatus,
    Discord_Client_SetRelationshipCreatedCallback, Discord_Client_SetRelationshipDeletedCallback,
    Discord_Client_SetRelationshipGroupsUpdatedCallback, Discord_Client_SetUserUpdatedCallback,
    Discord_Client_UnblockUser, Discord_Client_UpdateRichPresence,
};
pub use voice::{
    Discord_Client_EndCall, Discord_Client_EndCalls, Discord_Client_GetCall,
    Discord_Client_GetCalls, Discord_Client_GetCurrentInputDevice,
    Discord_Client_GetCurrentOutputDevice, Discord_Client_GetDiscordClientGuildVoiceChannel,
    Discord_Client_GetDiscordClientGuildVoiceChannels, Discord_Client_GetInputDevices,
    Discord_Client_GetInputVolume, Discord_Client_GetOutputDevices, Discord_Client_GetOutputVolume,
    Discord_Client_GetSelfDeafAll, Discord_Client_GetSelfMuteAll, Discord_Client_GetVoiceSettings,
    Discord_Client_JoinDiscordClientGuildVoiceChannel,
    Discord_Client_LeaveDiscordClientGuildVoiceChannel, Discord_Client_SetAecDump,
    Discord_Client_SetAutomaticGainControl, Discord_Client_SetDeviceChangeCallback,
    Discord_Client_SetDiscordClientGuildVoiceChannelErrorCallback,
    Discord_Client_SetDiscordClientGuildVoiceMemberAddedCallback,
    Discord_Client_SetDiscordClientGuildVoiceMemberRemovedCallback,
    Discord_Client_SetDiscordClientGuildVoiceMemberUpdatedCallback,
    Discord_Client_SetDiscordClientGuildVoiceSpeakingStartedCallback,
    Discord_Client_SetDiscordClientGuildVoiceSpeakingStoppedCallback,
    Discord_Client_SetDiscordClientVoiceChannelSelectedCallback,
    Discord_Client_SetDiscordClientVoiceConnectionStatusChangedCallback,
    Discord_Client_SetEchoCancellation, Discord_Client_SetEngineManagedAudioSession,
    Discord_Client_SetInputDevice, Discord_Client_SetInputVolume,
    Discord_Client_SetNoAudioInputCallback, Discord_Client_SetNoAudioInputThreshold,
    Discord_Client_SetNoiseCancellation, Discord_Client_SetNoiseSuppression,
    Discord_Client_SetOpusHardwareCoding, Discord_Client_SetOutputDevice,
    Discord_Client_SetOutputVolume, Discord_Client_SetSelfDeafAll, Discord_Client_SetSelfMuteAll,
    Discord_Client_SetSpeakerMode, Discord_Client_SetVoiceParticipantChangedCallback,
    Discord_Client_SetVoiceSettingsUpdatedCallback, Discord_Client_ShowAudioRoutePicker,
    Discord_Client_StartCall, Discord_Client_StartCallWithAudioCallbacks,
    Discord_Client_SubscribeDiscordClientGuildVoiceChannel,
    Discord_Client_UnsubscribeDiscordClientGuildVoiceChannel,
};

// ---- Helpers ----

pub(super) fn client_state(client: *mut Discord_Client) -> Option<Arc<Mutex<SocialState>>> {
    if client.is_null() {
        return None;
    }
    // SAFETY: Caller passed a valid `Discord_Client` pointer whose `opaque` holds a `ClientHandle`.
    let h = unsafe { ref_opaque::<ClientHandle>((*client).opaque) }?;
    Some(Arc::clone(&h.0))
}

pub(super) fn call_result_cb(cb: CallbackBox<ResultCb>, res: ClientResultData) {
    if let Some(f) = cb.func {
        let mut h = Discord_ClientResult {
            opaque: box_opaque(res),
        };
        // Ownership of `h.opaque` transfers to the callback; managed bindings shallow-copy
        // the struct and invoke `Discord_ClientResult_Drop` later during finalization.
        // SAFETY: `f` is the caller-supplied C callback expecting a valid `Discord_ClientResult*` and `user_data`.
        unsafe { f(&mut h, cb.user_data()) };
    }
}

pub(super) fn queue_result_cb(
    client: *mut Discord_Client,
    cb: ResultCb,
    free: Discord_FreeFn,
    ud: *mut c_void,
    res: ClientResultData,
) {
    let boxed = CallbackBox::new(cb, free, ud);
    if let Some(state) = client_state(client) {
        lock_social(&state, "discord.social.cb").push_cb(move || call_result_cb(boxed, res));
    } else {
        call_result_cb(boxed, res);
    }
}

pub(super) fn call_result_u64_cb(cb: CallbackBox<ResultU64Cb>, res: ClientResultData, val: u64) {
    if let Some(f) = cb.func {
        let mut h = Discord_ClientResult {
            opaque: box_opaque(res),
        };
        // SAFETY: `f` is the caller-supplied C callback expecting a valid `Discord_ClientResult*`, `u64`, and `user_data`.
        unsafe { f(&mut h, val, cb.user_data()) };
    }
}

pub(super) fn call_token_exchange_cb(cb: CallbackBox<TokenExchangeCb>, scopes: String) {
    if let Some(f) = cb.func {
        let mut h = Discord_ClientResult {
            opaque: box_opaque(ClientResultData::ok()),
        };
        let access = "peerparty-social-access-token";
        let refresh = "peerparty-social-refresh-token";
        let scopes_str = if scopes.is_empty() {
            "openid sdk.social_layer"
        } else {
            scopes.as_str()
        };
        // SAFETY: `f` is the caller-supplied C callback; borrowed strings live for the duration of the call.
        unsafe {
            f(
                &mut h,
                borrowed_string(access),
                borrowed_string(refresh),
                AUTH_TOKEN_BEARER,
                86_400,
                borrowed_string(scopes_str),
                cb.user_data(),
            );
        }
    }
}

// ---- Global callback pump ----

ffi_fn! {
    #[expect(non_snake_case, reason = "vendor C ABI PascalCase naming")]
    pub unsafe extern "C" fn Discord_SetFreeThreaded() {
        let mut slot = super::state::PUMP_THREAD.lock();
        if slot.as_ref().is_some_and(|h| !h.is_finished()) {
            FREE_THREADED.store(true, Ordering::Release);
            return;
        }
        if let Some(old) = slot.take()
            && old.thread().id() != std::thread::current().id()
        {
            let _ = old.join();
        }
        FREE_THREADED.store(true, Ordering::Release);
        let res = std::thread::Builder::new()
            .name("peerparty-dsoc".into())
            .spawn(|| {
                let mut seen = PUMP_WAKE.current();
                while FREE_THREADED.load(Ordering::Acquire) {
                    if let Some(state) = active_social() {
                        pump_social(&state);
                    }
                    if !FREE_THREADED.load(Ordering::Acquire) {
                        break;
                    }
                    let (next, _) = PUMP_WAKE.wait(
                        seen,
                        &FREE_THREADED,
                        super::state::FREE_THREADED_POLL_INTERVAL,
                    );
                    seen = next;
                }
            });
        match res {
            Ok(handle) => *slot = Some(handle),
            Err(e) => {
                FREE_THREADED.store(false, Ordering::Release);
                notify_pump_wake();
                crate::log!("discord social: failed to spawn callback pump: {e}");
            }
        }
    }
}

ffi_fn! {
    #[expect(non_snake_case, reason = "vendor C ABI PascalCase naming")]
    pub unsafe extern "C" fn Discord_ResetCallbacks() {
        let handle = {
            let mut slot = super::state::PUMP_THREAD.lock();
            FREE_THREADED.store(false, Ordering::Release);
            notify_pump_wake();
            slot.take()
        };
        if let Some(h) = handle
            && h.thread().id() != std::thread::current().id()
        {
            let _ = h.join();
        }
        if let Some(state) = active_social() {
            lock_social(&state, "discord.social.reset").queue.clear();
        }
    }
}

ffi_fn! {
    #[expect(non_snake_case, reason = "vendor C ABI PascalCase naming")]
    pub unsafe extern "C" fn Discord_RunCallbacks() {
        let _err = LastErrorGuard::new();
        if let Some(state) = active_social() {
            pump_social(&state);
        }
    }
}

pub(crate) fn pump_social(state: &Arc<Mutex<SocialState>>) {
    // 1. Drain LAN events for Front::Discord via shared fan-out so Game SDK doesn't miss them.
    let events = crate::events::take(crate::events::Consumer::Social);
    if !events.is_empty() {
        let mut pending_meta_updates = Vec::new();
        let mut pending_evicted_lan = Vec::new();
        let mut pending_accept = Vec::new();
        let pending_creates = {
            let mut st = lock_social(state, "discord.social.pump");
            for ev in events {
                handle_lan_event(
                    &mut st,
                    ev,
                    &mut pending_meta_updates,
                    &mut pending_evicted_lan,
                    &mut pending_accept,
                );
            }
            pending_evicted_lan.retain(|id| !st.lan_to_social_lobby.contains_key(id));
            std::mem::take(&mut st.pending_lobby_creates)
        };
        super::state::drain_pending_lobby_creates(state, pending_creates, &mut pending_evicted_lan);
        if !pending_accept.is_empty()
            && let Some(ln) = lan()
        {
            for (peer, socket) in pending_accept {
                ln.accept(peer, &socket);
            }
        }
        if !pending_evicted_lan.is_empty()
            && let Some(ln) = lan()
        {
            for evicted_id in pending_evicted_lan {
                let _ = ln.leave(&evicted_id);
            }
        }
        if !pending_meta_updates.is_empty() {
            let lan_ref = lan();
            let mut results = Vec::with_capacity(pending_meta_updates.len());
            for (lobby_id, mattrs, cb, lid) in pending_meta_updates {
                let err = match lan_ref {
                    Some(ln) => ln.update(&lobby_id, None, &mattrs, &[]).err(),
                    None => None,
                };
                if let Some(ref e) = err {
                    crate::log!(
                        "discord social: join member metadata lan.update failed for {lobby_id}: {e:?}"
                    );
                }
                results.push((cb, lid, err.is_some()));
            }
            let mut st = lock_social(state, "discord.social.pump");
            for (cb, lid, failed) in results {
                if failed {
                    st.push_cb(move || {
                        call_result_u64_cb(
                            cb,
                            ClientResultData::err(
                                ERROR_TYPE_NETWORK_ERROR,
                                500,
                                "failed to update member metadata",
                            ),
                            0,
                        );
                    });
                } else {
                    st.push_cb(move || call_result_u64_cb(cb, ClientResultData::ok(), lid));
                }
            }
        }
    }

    // 2. Drain incoming LAN messages on Social SDK sockets.
    if let Some(lan_ref) = lan() {
        let mut pkts = Vec::new();
        lan_ref.receive_batch_where(
            None,
            128,
            |sock| sock == SOCK_SOCIAL_LOBBY_MSG || sock == SOCK_SOCIAL_DM,
            &mut pkts,
        );
        if !pkts.is_empty() {
            let mut st = lock_social(state, "discord.social.pump");
            let app_id = (st.application_id != 0).then_some(st.application_id);
            let me_id = my_social_user_id();
            let mut me_user = None;
            for pkt in pkts {
                let Some((chan_or_lobby, msg_id, ts, content, metadata)) =
                    decode_wire_message(&pkt.data)
                else {
                    continue;
                };
                let sender_id = social_user_id(pkt.peer);
                st.insert_id(sender_id, pkt.peer);
                let author = st.find_user(sender_id).or_else(|| {
                    lan_ref
                        .peer_name(pkt.peer)
                        .map(|n| super::state::UserData::peer(sender_id, &n, None))
                });
                let is_lobby = pkt.socket.as_ref() == SOCK_SOCIAL_LOBBY_MSG;
                let lobby = if is_lobby {
                    let Some(l) = st.lobbies.get(&chan_or_lobby) else {
                        continue;
                    };
                    if !l.members.iter().any(|m| m.id == sender_id) {
                        continue;
                    }
                    Some(l.clone())
                } else {
                    None
                };
                let channel_id = if is_lobby {
                    chan_or_lobby
                } else {
                    dm_channel_id(sender_id, me_id)
                };
                let msg = MessageData {
                    id: msg_id,
                    channel_id,
                    lobby_id: is_lobby.then_some(chan_or_lobby),
                    author_id: sender_id,
                    recipient_id: if is_lobby { 0 } else { me_id },
                    application_id: app_id,
                    content,
                    metadata,
                    sent_timestamp: ts,
                    edited_timestamp: 0,
                    sent_from_game: true,
                    author,
                    recipient: if is_lobby {
                        None
                    } else {
                        Some(me_user.get_or_insert_with(|| st.current_user()).clone())
                    },
                    lobby,
                };
                st.store_message(msg);
                if let Some(cb) = st.on_message_created.clone()
                    && let Some(f) = cb.func
                {
                    // SAFETY: `f` is the registered C callback invoked with its paired `user_data`.
                    st.push_cb(move || unsafe { f(msg_id, cb.user_data()) });
                }
            }
        }
    }

    // 3. Run queued callbacks with the state lock released so callbacks may re-enter.
    let pending = {
        let mut st = lock_social(state, "discord.social.pump");
        std::mem::take(&mut st.queue)
    };
    for cb in pending {
        cb();
    }
}

type PendingJoinMetaUpdate = (String, Vec<Attr>, CallbackBox<ResultU64Cb>, u64);

pub(crate) fn handle_lan_event(
    st: &mut SocialState,
    ev: Event,
    pending_meta_updates: &mut Vec<PendingJoinMetaUpdate>,
    pending_evicted_lan: &mut Vec<String>,
    pending_accept: &mut Vec<(peerparty_core::PeerId, String)>,
) {
    match ev {
        Event::PeerJoined(peer) => {
            st.refresh_relationships();
            let uid = social_user_id(peer);
            if let Some(cb) = st.on_relationship_created.clone()
                && let Some(f) = cb.func
            {
                // SAFETY: `f` is the registered C callback invoked with its paired `user_data`.
                st.push_cb(move || unsafe { f(uid, true, cb.user_data()) });
            }
            if let Some(cb) = st.on_relationship_groups_updated.clone()
                && let Some(f) = cb.func
            {
                // SAFETY: `f` is the registered C callback invoked with its paired `user_data`.
                st.push_cb(move || unsafe { f(uid, cb.user_data()) });
            }
        }
        Event::PeerLeft(peer) => {
            st.refresh_relationships();
            let uid = social_user_id(peer);
            if let Some(cb) = st.on_relationship_deleted.clone()
                && let Some(f) = cb.func
            {
                // SAFETY: `f` is the registered C callback invoked with its paired `user_data`.
                st.push_cb(move || unsafe { f(uid, true, cb.user_data()) });
            }
            if let Some(cb) = st.on_relationship_groups_updated.clone()
                && let Some(f) = cb.func
            {
                // SAFETY: `f` is the registered C callback invoked with its paired `user_data`.
                st.push_cb(move || unsafe { f(uid, cb.user_data()) });
            }
        }
        Event::PresenceChanged(peer) => {
            st.refresh_relationships();
            let uid = social_user_id(peer);
            if let Some(cb) = st.on_user_updated.clone()
                && let Some(f) = cb.func
            {
                // SAFETY: `f` is the registered C callback invoked with its paired `user_data`.
                st.push_cb(move || unsafe { f(uid, cb.user_data()) });
            }
        }
        Event::SearchDone { search, results } => {
            handle_search_done(st, search, results, pending_evicted_lan);
        }
        Event::JoinDone { lobby, result } => {
            handle_join_done(st, lobby, result, pending_meta_updates, pending_evicted_lan);
        }
        Event::LobbyUpdated { lobby } => handle_lobby_updated(st, lobby, pending_evicted_lan),
        Event::MemberStatus {
            lobby,
            member,
            status,
        } => handle_member_status(st, lobby, member, status, pending_evicted_lan),
        Event::MemberUpdated { lobby, member } => {
            handle_member_updated(st, lobby, member, pending_evicted_lan);
        }
        Event::Invite {
            from,
            connect,
            lobby,
        } => handle_invite(st, from, connect, lobby),
        Event::ChanRequest { peer, socket } => {
            if socket == SOCK_SOCIAL_LOBBY_MSG || socket == SOCK_SOCIAL_DM {
                pending_accept.push((peer, socket));
            }
        }
        Event::ChanOpen { .. } | Event::ChanClosed { .. } => {}
    }
}

pub(super) fn register_pending_search(
    st: &mut SocialState,
    search_id: u64,
    op: PendingLobbyOp,
    pending_evicted_lan: &mut Vec<String>,
) {
    if let Some(results) = st.take_early_search_result(search_id) {
        complete_pending_search(st, op, results, pending_evicted_lan);
        pending_evicted_lan.retain(|id| !st.lan_to_social_lobby.contains_key(id));
    } else {
        st.insert_pending_search(search_id, op);
    }
}

fn handle_search_done(
    st: &mut SocialState,
    search: u64,
    results: Vec<peerparty_core::Lobby>,
    pending_evicted_lan: &mut Vec<String>,
) {
    let Some(op) = st.pending_lobby_searches.remove(&search) else {
        st.insert_early_search_result(search, results);
        return;
    };
    st.order.pending_lobby_searches.retain(|&id| id != search);
    complete_pending_search(st, op, results, pending_evicted_lan);
}

fn complete_pending_search(
    st: &mut SocialState,
    op: PendingLobbyOp,
    results: Vec<peerparty_core::Lobby>,
    pending_evicted_lan: &mut Vec<String>,
) {
    let existing = results.iter().find(|l| {
        l.namespace == NS
            && l.attrs.iter().any(|a| {
                a.key == KEY_SOCIAL_SECRET && matches!(&a.value, Value::Str(s) if s == &op.secret)
            })
    });
    if let Some(found) = existing
        && let Some(lan_ref) = lan()
        && lan_ref.join(found).is_ok()
    {
        const MAX_PENDING_LOBBY_JOINS: usize = 128;
        let mut evicted_ops = Vec::new();
        if !st.pending_lobby_joins.contains_key(&found.id) {
            while st.pending_lobby_joins.len() >= MAX_PENDING_LOBBY_JOINS {
                let Some(oldest) = st.pending_lobby_joins_order.pop_front() else {
                    break;
                };
                if let Some(evicted) = st.pending_lobby_joins.remove(&oldest) {
                    evicted_ops.extend(evicted);
                }
            }
            st.pending_lobby_joins_order.push_back(found.id.clone());
        }
        const MAX_WAITERS_PER_JOIN: usize = 64;
        if let Some(eop) = st
            .pending_lobby_joins
            .get_mut(&found.id)
            .and_then(|v| (v.len() >= MAX_WAITERS_PER_JOIN).then(|| v.remove(0)))
        {
            evicted_ops.push(eop);
        }
        for eop in evicted_ops {
            let cb = eop.callback;
            st.push_cb(move || {
                call_result_u64_cb(
                    cb,
                    ClientResultData::err(
                        ERROR_TYPE_NETWORK_ERROR,
                        HTTP_STATUS_NOT_FOUND,
                        "join queue full",
                    ),
                    0,
                );
            });
        }
        st.pending_lobby_joins
            .entry(found.id.clone())
            .or_default()
            .push(op);
        return;
    }
    // No existing lobby with this secret: create one.
    let lid = op.lobby_id;
    st.create_local_lobby(
        op.secret,
        lid,
        op.lobby_metadata,
        op.member_metadata,
        pending_evicted_lan,
    );
    if let Some(cb) = st.on_lobby_created.clone()
        && let Some(f) = cb.func
    {
        // SAFETY: `f` is the registered C callback invoked with its paired `user_data`.
        st.push_cb(move || unsafe { f(lid, cb.user_data()) });
    }
    let cb = op.callback;
    st.push_cb(move || call_result_u64_cb(cb, ClientResultData::ok(), lid));
}

fn handle_join_done(
    st: &mut SocialState,
    lobby: String,
    result: JoinResult,
    pending_meta_updates: &mut Vec<PendingJoinMetaUpdate>,
    pending_evicted_lan: &mut Vec<String>,
) {
    let Some(ops) = st.pending_lobby_joins.remove(&lobby) else {
        return;
    };
    st.pending_lobby_joins_order.retain(|k| k != &lobby);
    let lan_ref = lan();
    let app_id = st.application_id;
    match result {
        JoinResult::Ok => {
            if let Some(l) = lan_ref.and_then(|ln| ln.lobby(&lobby)) {
                let local = SocialLobbyData::from_lan_lobby(&l, lan_ref, app_id);
                let lid = local.id;
                if let Some(ev) = st.insert_lobby_map(local.lan_id.clone(), lid) {
                    pending_evicted_lan.push(ev);
                }
                if let Some(ev) = st.insert_lobby(lid, local) {
                    pending_evicted_lan.push(ev);
                }
                if let Some(cb) = st.on_lobby_created.clone()
                    && let Some(f) = cb.func
                {
                    // SAFETY: `f` is the registered C callback invoked with its paired `user_data`.
                    st.push_cb(move || unsafe { f(lid, cb.user_data()) });
                }
                for op in ops {
                    if !op.member_metadata.is_empty() && lan_ref.is_some() {
                        let mattrs: Vec<Attr> = op
                            .member_metadata
                            .iter()
                            .map(|(k, v)| Attr {
                                key: k.clone(),
                                value: Value::Str(v.clone()),
                                public: true,
                            })
                            .collect();
                        pending_meta_updates.push((lobby.clone(), mattrs, op.callback, lid));
                    } else {
                        let cb = op.callback;
                        st.push_cb(move || call_result_u64_cb(cb, ClientResultData::ok(), lid));
                    }
                }
                return;
            }
            for op in ops {
                let cb = op.callback;
                st.push_cb(move || {
                    call_result_u64_cb(
                        cb,
                        ClientResultData::err(
                            ERROR_TYPE_NETWORK_ERROR,
                            HTTP_STATUS_NOT_FOUND,
                            "lobby disappeared",
                        ),
                        0,
                    );
                });
            }
        }
        _ => {
            for op in ops {
                let cb = op.callback;
                st.push_cb(move || {
                    call_result_u64_cb(
                        cb,
                        ClientResultData::err(
                            ERROR_TYPE_NETWORK_ERROR,
                            HTTP_STATUS_NOT_FOUND,
                            "failed to join lobby",
                        ),
                        0,
                    );
                });
            }
        }
    }
}

fn handle_lobby_updated(
    st: &mut SocialState,
    lobby: String,
    pending_evicted_lan: &mut Vec<String>,
) {
    let lan_ref = lan();
    let Some(l) = lan_ref.and_then(|ln| ln.lobby(&lobby)) else {
        return;
    };
    if l.namespace != NS {
        return;
    }
    let local = SocialLobbyData::from_lan_lobby(&l, lan_ref, st.application_id);
    let lid = local.id;
    if let Some(ev) = st.insert_lobby_map(local.lan_id.clone(), lid) {
        pending_evicted_lan.push(ev);
    }
    if let Some(ev) = st.insert_lobby(lid, local) {
        pending_evicted_lan.push(ev);
    }
    if let Some(cb) = st.on_lobby_updated.clone()
        && let Some(f) = cb.func
    {
        // SAFETY: `f` is the registered C callback invoked with its paired `user_data`.
        st.push_cb(move || unsafe { f(lid, cb.user_data()) });
    }
}

fn handle_member_status(
    st: &mut SocialState,
    lobby: String,
    member: peerparty_core::PeerId,
    status: MemberStatus,
    pending_evicted_lan: &mut Vec<String>,
) {
    let lan_ref = lan();
    let lan_lobby = lan_ref.and_then(|ln| ln.lobby(&lobby));
    let known = st.lan_to_social_lobby.contains_key(&lobby);
    let is_discord_ns = lan_lobby.as_ref().is_some_and(|l| l.namespace == NS);
    if !known && !is_discord_ns {
        return;
    }
    let uid = social_user_id(member);
    let lid = if let Some(l) = lan_lobby.as_ref()
        && l.namespace == NS
    {
        let local = SocialLobbyData::from_lan_lobby(l, lan_ref, st.application_id);
        let id = local.id;
        if let Some(ev) = st.insert_lobby_map(local.lan_id.clone(), id) {
            pending_evicted_lan.push(ev);
        }
        if let Some(ev) = st.insert_lobby(id, local) {
            pending_evicted_lan.push(ev);
        }
        id
    } else {
        st.lan_to_social_lobby
            .get(&lobby)
            .copied()
            .unwrap_or_else(|| social_lobby_id(&lobby))
    };
    match status {
        MemberStatus::Joined => {
            if let Some(cb) = st.on_lobby_member_added.clone()
                && let Some(f) = cb.func
            {
                // SAFETY: `f` is the registered C callback invoked with its paired `user_data`.
                st.push_cb(move || unsafe { f(lid, uid, cb.user_data()) });
            }
        }
        MemberStatus::Left | MemberStatus::Disconnected | MemberStatus::Kicked => {
            if lan_lobby.is_none()
                && let Some(local) = st.lobbies.get_mut(&lid)
            {
                local.members.retain(|m| m.id != uid);
            }
            if let Some(cb) = st.on_lobby_member_removed.clone()
                && let Some(f) = cb.func
            {
                // SAFETY: `f` is the registered C callback invoked with its paired `user_data`.
                st.push_cb(move || unsafe { f(lid, uid, cb.user_data()) });
            }
        }
        MemberStatus::Closed => {
            st.lobbies.remove(&lid);
            st.order.lobbies.retain(|&id| id != lid);
            st.lan_to_social_lobby.remove(&lobby);
            st.order.lan_to_social_lobby.retain(|k| k != &lobby);
            if let Some(cb) = st.on_lobby_deleted.clone()
                && let Some(f) = cb.func
            {
                // SAFETY: `f` is the registered C callback invoked with its paired `user_data`.
                st.push_cb(move || unsafe { f(lid, cb.user_data()) });
            }
        }
        MemberStatus::Promoted => {
            if let Some(cb) = st.on_lobby_updated.clone()
                && let Some(f) = cb.func
            {
                // SAFETY: `f` is the registered C callback invoked with its paired `user_data`.
                st.push_cb(move || unsafe { f(lid, cb.user_data()) });
            }
        }
    }
}

fn handle_member_updated(
    st: &mut SocialState,
    lobby: String,
    member: peerparty_core::PeerId,
    pending_evicted_lan: &mut Vec<String>,
) {
    let lan_ref = lan();
    let lan_lobby = lan_ref.and_then(|ln| ln.lobby(&lobby));
    if !st.lan_to_social_lobby.contains_key(&lobby)
        && !lan_lobby.as_ref().is_some_and(|l| l.namespace == NS)
    {
        return;
    }
    let uid = social_user_id(member);
    let lid = if let Some(l) = lan_lobby
        && l.namespace == NS
    {
        let local = SocialLobbyData::from_lan_lobby(&l, lan_ref, st.application_id);
        let id = local.id;
        if let Some(ev) = st.insert_lobby_map(local.lan_id.clone(), id) {
            pending_evicted_lan.push(ev);
        }
        if let Some(ev) = st.insert_lobby(id, local) {
            pending_evicted_lan.push(ev);
        }
        id
    } else {
        st.lan_to_social_lobby
            .get(&lobby)
            .copied()
            .unwrap_or_else(|| social_lobby_id(&lobby))
    };
    if let Some(cb) = st.on_lobby_member_updated.clone()
        && let Some(f) = cb.func
    {
        // SAFETY: `f` is the registered C callback invoked with its paired `user_data`.
        st.push_cb(move || unsafe { f(lid, uid, cb.user_data()) });
    }
}

fn handle_invite(
    st: &mut SocialState,
    from: peerparty_core::PeerId,
    connect: String,
    lobby: Option<peerparty_core::Lobby>,
) {
    if lobby.as_ref().is_some_and(|l| l.namespace != NS) {
        return;
    }
    let secret = if !connect.is_empty() {
        connect
    } else if let Some(l) = &lobby
        && l.namespace == NS
    {
        l.attrs
            .iter()
            .find_map(|a| {
                (a.key == KEY_SOCIAL_SECRET)
                    .then_some(&a.value)
                    .and_then(|v| match v {
                        Value::Str(s) => Some(s.clone()),
                        _ => None,
                    })
            })
            .unwrap_or_default()
    } else {
        return;
    };
    if secret.is_empty() {
        return;
    }
    let decision = invite::decision(from, &secret, lobby.as_ref());
    let sender_uid = social_user_id(from);
    st.insert_id(sender_uid, from);
    let msg_id = st.next_message_id();
    const MAX_INVITE_SECRETS: usize = 256;
    let SocialState {
        invite_secrets_by_msg,
        invite_secrets_by_msg_order,
        invite_secrets_by_sender,
        invite_secrets_by_sender_order,
        ..
    } = &mut *st;
    crate::util::baas::bounded_fifo_insert(
        invite_secrets_by_msg,
        invite_secrets_by_msg_order,
        msg_id,
        secret.clone(),
        MAX_INVITE_SECRETS,
        true,
    );
    crate::util::baas::bounded_fifo_insert(
        invite_secrets_by_sender,
        invite_secrets_by_sender_order,
        sender_uid,
        secret.clone(),
        MAX_INVITE_SECRETS,
        true,
    );

    let app_id = st.application_id;
    let inv = ActivityInviteData {
        sender_id: sender_uid,
        channel_id: dm_channel_id(sender_uid, my_social_user_id()),
        message_id: msg_id,
        r#type: ACTIVITY_ACTION_JOIN,
        application_id: app_id,
        parent_application_id: 0,
        party_id: String::new(),
        session_id: secret.clone(),
        is_valid: true,
    };
    if decision.received()
        && let Some(cb) = st.on_activity_invite_created.clone()
        && let Some(f) = cb.func
    {
        st.push_cb(move || {
            let mut h = Discord_ActivityInvite {
                opaque: box_opaque(inv),
            };
            // SAFETY: `f` is the registered C callback expecting a valid `Discord_ActivityInvite*` and `user_data`.
            unsafe { f(&mut h, cb.user_data()) };
        });
    }
    if decision.accept() {
        if let Some(cb) = st.on_activity_join.clone()
            && let Some(f) = cb.func
        {
            let s = secret.clone();
            // SAFETY: `f` is the registered C callback; `borrowed_string(&s)` lives for the duration of the call.
            st.push_cb(move || unsafe { f(borrowed_string(&s), cb.user_data()) });
        }
        if let Some(cb) = st.on_activity_join_with_app.clone()
            && let Some(f) = cb.func
        {
            let s = secret;
            // SAFETY: `f` is the registered C callback; `borrowed_string(&s)` lives for the duration of the call.
            st.push_cb(move || unsafe { f(app_id, borrowed_string(&s), cb.user_data()) });
        }
    }
}

#[cfg(test)]
mod tests;
