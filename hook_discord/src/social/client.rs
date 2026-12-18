//! `Discord_Client_*` and global callback-pump FFI entry points for the
//! Discord Social SDK (`discord_partner_sdk.dll`).

#![allow(non_snake_case)]

use std::collections::{BTreeMap, HashMap};
use std::ffi::c_void;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use peerparty_core::sync::traced::Mutex;
use peerparty_core::{Attr, Event, JoinResult, MemberStatus, Value};

use crate::discord::NS;
use crate::discord::state::lan;
use crate::sys::ffi::ffi_fn;
use crate::sys::win::LastErrorGuard;
use crate::{invite, log, net};

use super::abi::{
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
use super::handles::{box_opaque, drop_opaque, ref_opaque, write_handle};
use super::state::{
    ActivityData, ActivityInviteData, AudioDeviceData, AuthCodeChallengeData, AuthCodeVerifierData,
    CallHandleData, CallInner, ChannelData, ClientHandle, ClientResultData, FREE_THREADED,
    GuildVoiceSnapshotData, KEY_SOCIAL_SECRET, MessageData, PendingLobbyOp, SOCK_SOCIAL_DM,
    SOCK_SOCIAL_LOBBY_MSG, SocialLobbyData, SocialState, UserMessageSummaryData, active_social,
    clear_active_social_if, decode_wire_message, dm_channel_id, encode_wire_message, lock_social,
    my_social_user_id, now_unix_ms, set_active_social, social_lobby_id, social_user_id,
};

// ---- Helpers ----

fn client_state(client: *mut Discord_Client) -> Option<Arc<Mutex<SocialState>>> {
    if client.is_null() {
        return None;
    }
    let h = unsafe { ref_opaque::<ClientHandle>((*client).opaque) }?;
    Some(Arc::clone(&h.0))
}

fn call_result_cb(cb: CallbackBox<ResultCb>, res: ClientResultData) {
    if let Some(f) = cb.func {
        let mut h = Discord_ClientResult {
            opaque: box_opaque(res),
        };
        unsafe { f(&mut h, cb.user_data()) };
        unsafe { drop_opaque::<ClientResultData>(&mut h.opaque) };
    }
}

fn queue_result_cb(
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

fn call_result_u64_cb(cb: CallbackBox<ResultU64Cb>, res: ClientResultData, val: u64) {
    if let Some(f) = cb.func {
        let mut h = Discord_ClientResult {
            opaque: box_opaque(res),
        };
        unsafe { f(&mut h, val, cb.user_data()) };
        unsafe { drop_opaque::<ClientResultData>(&mut h.opaque) };
    }
}

fn call_token_exchange_cb(cb: CallbackBox<TokenExchangeCb>, scopes: String) {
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
        unsafe { drop_opaque::<ClientResultData>(&mut h.opaque) };
    }
}

// ---- Global callback pump ----

ffi_fn! {
    pub unsafe extern "C" fn Discord_SetFreeThreaded() {
        let was = FREE_THREADED.swap(true, Ordering::AcqRel);
        if !was {
            let _ = std::thread::Builder::new()
                .name("peerparty-dsoc".into())
                .spawn(|| {
                    while FREE_THREADED.load(Ordering::Acquire) {
                        if let Some(state) = active_social() {
                            pump_social(&state);
                        }
                        std::thread::sleep(std::time::Duration::from_millis(16));
                    }
                });
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_ResetCallbacks() {
        FREE_THREADED.store(false, Ordering::Release);
        if let Some(state) = active_social() {
            lock_social(&state, "discord.social.reset").queue.clear();
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_RunCallbacks() {
        let _err = LastErrorGuard::new();
        if let Some(state) = active_social() {
            pump_social(&state);
        }
    }
}

pub(crate) fn pump_social(state: &Arc<Mutex<SocialState>>) {
    // 1. Drain LAN events for Front::Discord.
    let events = net::take(net::Front::Discord);
    if !events.is_empty() {
        let mut st = lock_social(state, "discord.social.pump");
        for ev in events {
            handle_lan_event(&mut st, ev);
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
            let me_user = st.current_user();
            for pkt in pkts {
                let Some((chan_or_lobby, msg_id, ts, content, metadata)) =
                    decode_wire_message(&pkt.data)
                else {
                    continue;
                };
                let sender_id = social_user_id(pkt.peer);
                st.ids.insert(sender_id, pkt.peer);
                let author = st.find_user(sender_id).or_else(|| {
                    lan_ref
                        .peer_name(pkt.peer)
                        .map(|n| super::state::UserData::peer(sender_id, &n, None))
                });
                let is_lobby = pkt.socket.as_ref() == SOCK_SOCIAL_LOBBY_MSG;
                let lobby = if is_lobby {
                    st.lobbies.get(&chan_or_lobby).cloned()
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
                        Some(me_user.clone())
                    },
                    lobby,
                };
                st.store_message(msg);
                if let Some(cb) = &st.on_message_created
                    && let Some(f) = cb.func
                {
                    let ud = cb.user_data() as usize;
                    st.push_cb(move || unsafe { f(msg_id, ud as *mut c_void) });
                }
            }
        }
    }

    // 3. Run queued callbacks with the state lock released so callbacks may re-enter.
    let pending: Vec<Box<dyn FnOnce() + Send>> = {
        let mut st = lock_social(state, "discord.social.pump");
        st.queue.drain(..).collect()
    };
    for cb in pending {
        cb();
    }
}

pub(crate) fn handle_lan_event(st: &mut SocialState, ev: Event) {
    match ev {
        Event::PeerJoined(peer) => {
            st.refresh_relationships();
            let uid = social_user_id(peer);
            if let Some(cb) = &st.on_relationship_created
                && let Some(f) = cb.func
            {
                let ud = cb.user_data() as usize;
                st.push_cb(move || unsafe { f(uid, true, ud as *mut c_void) });
            }
            if let Some(cb) = &st.on_relationship_groups_updated
                && let Some(f) = cb.func
            {
                let ud = cb.user_data() as usize;
                st.push_cb(move || unsafe { f(uid, ud as *mut c_void) });
            }
        }
        Event::PeerLeft(peer) => {
            st.refresh_relationships();
            let uid = social_user_id(peer);
            if let Some(cb) = &st.on_relationship_deleted
                && let Some(f) = cb.func
            {
                let ud = cb.user_data() as usize;
                st.push_cb(move || unsafe { f(uid, true, ud as *mut c_void) });
            }
            if let Some(cb) = &st.on_relationship_groups_updated
                && let Some(f) = cb.func
            {
                let ud = cb.user_data() as usize;
                st.push_cb(move || unsafe { f(uid, ud as *mut c_void) });
            }
        }
        Event::PresenceChanged(peer) => {
            st.refresh_relationships();
            let uid = social_user_id(peer);
            if let Some(cb) = &st.on_user_updated
                && let Some(f) = cb.func
            {
                let ud = cb.user_data() as usize;
                st.push_cb(move || unsafe { f(uid, ud as *mut c_void) });
            }
        }
        Event::SearchDone { search, results } => {
            let Some(op) = st.pending_lobby_searches.remove(&search) else {
                return;
            };
            let existing = results.iter().find(|l| {
                l.namespace == NS
                    && l.attrs.iter().any(|a| {
                        a.key == KEY_SOCIAL_SECRET
                            && matches!(&a.value, Value::Str(s) if s == &op.secret)
                    })
            });
            if let Some(found) = existing
                && let Some(lan_ref) = lan()
                && lan_ref.join(found).is_ok()
            {
                st.pending_lobby_joins
                    .entry(found.id.clone())
                    .or_default()
                    .push(op);
                return;
            }
            // No existing lobby with this secret: create one.
            let lid = op.lobby_id;
            st.create_local_lobby(op.secret, lid, op.lobby_metadata, op.member_metadata);
            if let Some(cb) = &st.on_lobby_created
                && let Some(f) = cb.func
            {
                let ud = cb.user_data() as usize;
                st.push_cb(move || unsafe { f(lid, ud as *mut c_void) });
            }
            let cb = op.callback;
            st.push_cb(move || call_result_u64_cb(cb, ClientResultData::ok(), lid));
        }
        Event::JoinDone { lobby, result } => {
            let Some(ops) = st.pending_lobby_joins.remove(&lobby) else {
                return;
            };
            let lan_ref = lan();
            let app_id = st.application_id;
            match result {
                JoinResult::Ok => {
                    if let Some(l) = lan_ref.and_then(|ln| ln.lobby(&lobby)) {
                        let local = SocialLobbyData::from_lan_lobby(&l, lan_ref, app_id);
                        let lid = local.id;
                        st.lan_to_social_lobby.insert(local.lan_id.clone(), lid);
                        st.lobbies.insert(lid, local);
                        if let Some(cb) = &st.on_lobby_created
                            && let Some(f) = cb.func
                        {
                            let ud = cb.user_data() as usize;
                            st.push_cb(move || unsafe { f(lid, ud as *mut c_void) });
                        }
                        for op in ops {
                            if !op.member_metadata.is_empty()
                                && let Some(ln) = lan_ref
                            {
                                let mattrs: Vec<Attr> = op
                                    .member_metadata
                                    .iter()
                                    .map(|(k, v)| Attr {
                                        key: k.clone(),
                                        value: Value::Str(v.clone()),
                                        public: true,
                                    })
                                    .collect();
                                let _ = ln.update(&lobby, None, &mattrs, &[]);
                            }
                            let cb = op.callback;
                            st.push_cb(move || call_result_u64_cb(cb, ClientResultData::ok(), lid));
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
        Event::LobbyUpdated { lobby } => {
            let lan_ref = lan();
            let Some(l) = lan_ref.and_then(|ln| ln.lobby(&lobby)) else {
                return;
            };
            if l.namespace != NS {
                return;
            }
            let local = SocialLobbyData::from_lan_lobby(&l, lan_ref, st.application_id);
            let lid = local.id;
            st.lan_to_social_lobby.insert(local.lan_id.clone(), lid);
            st.lobbies.insert(lid, local);
            if let Some(cb) = &st.on_lobby_updated
                && let Some(f) = cb.func
            {
                let ud = cb.user_data() as usize;
                st.push_cb(move || unsafe { f(lid, ud as *mut c_void) });
            }
        }
        Event::MemberStatus {
            lobby,
            member,
            status,
        } => {
            let lan_ref = lan();
            let lan_lobby = lan_ref.and_then(|ln| ln.lobby(&lobby));
            let known = st.lan_to_social_lobby.contains_key(&lobby);
            let is_discord_ns = lan_lobby.as_ref().is_some_and(|l| l.namespace == NS);
            if !known && !is_discord_ns {
                return;
            }
            let lid = st
                .lan_to_social_lobby
                .get(&lobby)
                .copied()
                .unwrap_or_else(|| social_lobby_id(&lobby));
            let uid = social_user_id(member);
            if let Some(l) = lan_lobby
                && l.namespace == NS
            {
                let local = SocialLobbyData::from_lan_lobby(&l, lan_ref, st.application_id);
                st.lan_to_social_lobby
                    .insert(local.lan_id.clone(), local.id);
                st.lobbies.insert(local.id, local);
            }
            match status {
                MemberStatus::Joined => {
                    if let Some(cb) = &st.on_lobby_member_added
                        && let Some(f) = cb.func
                    {
                        let ud = cb.user_data() as usize;
                        st.push_cb(move || unsafe { f(lid, uid, ud as *mut c_void) });
                    }
                }
                MemberStatus::Left | MemberStatus::Disconnected | MemberStatus::Kicked => {
                    if let Some(cb) = &st.on_lobby_member_removed
                        && let Some(f) = cb.func
                    {
                        let ud = cb.user_data() as usize;
                        st.push_cb(move || unsafe { f(lid, uid, ud as *mut c_void) });
                    }
                }
                MemberStatus::Closed => {
                    st.lobbies.remove(&lid);
                    st.lan_to_social_lobby.remove(&lobby);
                    if let Some(cb) = &st.on_lobby_deleted
                        && let Some(f) = cb.func
                    {
                        let ud = cb.user_data() as usize;
                        st.push_cb(move || unsafe { f(lid, ud as *mut c_void) });
                    }
                }
                MemberStatus::Promoted => {
                    if let Some(cb) = &st.on_lobby_updated
                        && let Some(f) = cb.func
                    {
                        let ud = cb.user_data() as usize;
                        st.push_cb(move || unsafe { f(lid, ud as *mut c_void) });
                    }
                }
            }
        }
        Event::MemberUpdated { lobby, member } => {
            let lan_ref = lan();
            let lan_lobby = lan_ref.and_then(|ln| ln.lobby(&lobby));
            if !st.lan_to_social_lobby.contains_key(&lobby)
                && !lan_lobby.as_ref().is_some_and(|l| l.namespace == NS)
            {
                return;
            }
            let lid = st
                .lan_to_social_lobby
                .get(&lobby)
                .copied()
                .unwrap_or_else(|| social_lobby_id(&lobby));
            let uid = social_user_id(member);
            if let Some(l) = lan_lobby
                && l.namespace == NS
            {
                let local = SocialLobbyData::from_lan_lobby(&l, lan_ref, st.application_id);
                st.lan_to_social_lobby
                    .insert(local.lan_id.clone(), local.id);
                st.lobbies.insert(local.id, local);
            }
            if let Some(cb) = &st.on_lobby_member_updated
                && let Some(f) = cb.func
            {
                let ud = cb.user_data() as usize;
                st.push_cb(move || unsafe { f(lid, uid, ud as *mut c_void) });
            }
        }
        Event::Invite {
            from,
            connect,
            lobby,
        } => {
            if lobby.as_ref().is_some_and(|l| l.namespace != NS) {
                return;
            }
            let secret = if !connect.is_empty() {
                connect.clone()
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
            st.ids.insert(sender_uid, from);
            let msg_id = st.next_message_id();
            st.invite_secrets_by_msg.insert(msg_id, secret.clone());
            st.invite_secrets_by_sender
                .insert(sender_uid, secret.clone());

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
                && let Some(cb) = &st.on_activity_invite_created
                && let Some(f) = cb.func
            {
                let ud = cb.user_data() as usize;
                st.push_cb(move || {
                    let mut h = Discord_ActivityInvite {
                        opaque: box_opaque(inv),
                    };
                    unsafe { f(&mut h, ud as *mut c_void) };
                    unsafe { drop_opaque::<ActivityInviteData>(&mut h.opaque) };
                });
            }
            if decision.accept() {
                if let Some(cb) = &st.on_activity_join
                    && let Some(f) = cb.func
                {
                    let ud = cb.user_data() as usize;
                    let s = secret.clone();
                    st.push_cb(move || unsafe { f(borrowed_string(&s), ud as *mut c_void) });
                }
                if let Some(cb) = &st.on_activity_join_with_app
                    && let Some(f) = cb.func
                {
                    let ud = cb.user_data() as usize;
                    let s = secret;
                    st.push_cb(move || unsafe {
                        f(app_id, borrowed_string(&s), ud as *mut c_void)
                    });
                }
            }
        }
        Event::ChanRequest { .. } | Event::ChanOpen { .. } | Event::ChanClosed { .. } => {}
    }
}

// ============================================================================
// Client Lifecycle
// ============================================================================

fn init_client_common(client: *mut Discord_Client) {
    if client.is_null() {
        return;
    }
    let state = Arc::new(Mutex::new("discord.social.state", SocialState::new()));
    set_active_social(Arc::clone(&state));
    unsafe { (*client).opaque = box_opaque(ClientHandle(state)) };
    log!("discord-social: created local Discord_Client");
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_Init(client: *mut Discord_Client) {
        init_client_common(client);
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_InitWithBases(
        client: *mut Discord_Client,
        _api_base: Discord_String,
        _web_base: Discord_String,
    ) {
        init_client_common(client);
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_InitWithOptions(
        client: *mut Discord_Client,
        _options: *mut Discord_ClientCreateOptions,
    ) {
        init_client_common(client);
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_Drop(client: *mut Discord_Client) {
        if client.is_null() {
            return;
        }
        let ptr = unsafe { (*client).opaque };
        if ptr.is_null() {
            return;
        }
        unsafe { (*client).opaque = std::ptr::null_mut() };
        let handle = unsafe { Box::from_raw(ptr.cast::<ClientHandle>()) };
        let lan_ids: Vec<String> = {
            let mut st = lock_social(&handle.0, "discord.social.drop");
            st.queue.clear();
            st.lobbies.values().map(|l| l.lan_id.clone()).collect()
        };
        if let Some(lan_ref) = lan() {
            for id in lan_ids {
                let _ = lan_ref.leave(&id);
            }
        }
        if clear_active_social_if(&handle.0) {
            net::set_presence("discord", Vec::new());
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetApplicationId(
        client: *mut Discord_Client,
        application_id: u64,
    ) {
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.appid").application_id = application_id;
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_GetApplicationId(client: *mut Discord_Client) -> u64 {
        client_state(client)
            .map_or(0, |s| lock_social(&s, "discord.social.appid").application_id)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_Connect(client: *mut Discord_Client) {
        let Some(state) = client_state(client) else {
            return;
        };
        let mut st = lock_social(&state, "discord.social.connect");
        st.authenticated = true;
        st.status = CLIENT_STATUS_READY;
        st.refresh_relationships();
        if lan().is_some() {
            st.publish_presence();
        }
        if let Some(cb) = &st.on_status_changed
            && let Some(f) = cb.func
        {
            let ud = cb.user_data() as usize;
            st.push_cb(move || unsafe {
                f(CLIENT_STATUS_READY, CLIENT_ERROR_NONE, 0, ud as *mut c_void);
            });
        }
        if let Some(cb) = &st.on_relationship_groups_updated
            && let Some(f) = cb.func
        {
            let ud = cb.user_data() as usize;
            let me = my_social_user_id();
            st.push_cb(move || unsafe { f(me, ud as *mut c_void) });
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_Disconnect(client: *mut Discord_Client) {
        let Some(state) = client_state(client) else {
            return;
        };
        let mut st = lock_social(&state, "discord.social.disconnect");
        st.status = CLIENT_STATUS_DISCONNECTED;
        if let Some(cb) = &st.on_status_changed
            && let Some(f) = cb.func
        {
            let ud = cb.user_data() as usize;
            st.push_cb(move || unsafe {
                f(
                    CLIENT_STATUS_DISCONNECTED,
                    CLIENT_ERROR_NONE,
                    0,
                    ud as *mut c_void,
                );
            });
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_GetStatus(client: *mut Discord_Client) -> i32 {
        client_state(client).map_or(CLIENT_STATUS_DISCONNECTED, |s| {
            lock_social(&s, "discord.social.status").status
        })
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetStatusChangedCallback(
        client: *mut Discord_Client,
        cb: StatusChangedCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.cb").on_status_changed = Some(boxed);
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetHttpRequestTimeout(
        _client: *mut Discord_Client,
        _ms: i32,
    ) {
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetLogDir(
        _client: *mut Discord_Client,
        _path: Discord_String,
        _min_severity: i32,
    ) -> bool {
        true
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetVoiceLogDir(
        _client: *mut Discord_Client,
        _path: Discord_String,
        _min_severity: i32,
    ) -> bool {
        true
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_AddLogCallback(
        client: *mut Discord_Client,
        cb: LogCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
        _min_severity: i32,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.log").on_log.push(boxed);
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_AddVoiceLogCallback(
        client: *mut Discord_Client,
        cb: LogCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
        _min_severity: i32,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.log").on_log.push(boxed);
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_OpenConnectedGamesSettingsInDiscord(
        client: *mut Discord_Client,
        cb: ResultCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        queue_result_cb(client, cb, free, ud, ClientResultData::ok());
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_IsDiscordAppInstalled(
        client: *mut Discord_Client,
        cb: BoolCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        let run = move || {
            if let Some(f) = boxed.func {
                unsafe { f(true, boxed.user_data()) };
            }
        };
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.installed").push_cb(run);
        } else {
            run();
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetGameWindowPid(
        _client: *mut Discord_Client,
        _pid: i32,
    ) {
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetThreadPriority(
        _client: *mut Discord_Client,
        _thread: i32,
        _priority: i32,
    ) {
    }
}

// ============================================================================
// Auth & Provisional Accounts
// ============================================================================

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_CreateAuthorizationCodeVerifier(
        _client: *mut Discord_Client,
        out: *mut Discord_AuthorizationCodeVerifier,
    ) {
        let verifier = AuthCodeVerifierData {
            challenge: AuthCodeChallengeData {
                method: AUTH_CHALLENGE_S256,
                challenge: "peerparty-pkce-challenge".into(),
            },
            verifier: "peerparty-pkce-verifier".into(),
        };
        unsafe { write_handle(out, verifier, |dst, p| dst.opaque = p) };
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_Authorize(
        client: *mut Discord_Client,
        _args: *mut Discord_AuthorizationArgs,
        cb: AuthorizationCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        let run = move || {
            if let Some(f) = boxed.func {
                let mut res = Discord_ClientResult {
                    opaque: box_opaque(ClientResultData::ok()),
                };
                unsafe {
                    f(
                        &mut res,
                        borrowed_string("peerparty-auth-code"),
                        borrowed_string("http://127.0.0.1/callback"),
                        boxed.user_data(),
                    );
                }
                unsafe { drop_opaque::<ClientResultData>(&mut res.opaque) };
            }
        };
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.auth").push_cb(run);
        } else {
            run();
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_AbortAuthorize(_client: *mut Discord_Client) {}
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_AbortGetTokenFromDevice(_client: *mut Discord_Client) {}
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_CloseAuthorizeDeviceScreen(
        _client: *mut Discord_Client,
    ) {
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_OpenAuthorizeDeviceScreen(
        _client: *mut Discord_Client,
        _client_id: u64,
        _user_code: Discord_String,
    ) {
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_GetToken(
        client: *mut Discord_Client,
        application_id: u64,
        _code: Discord_String,
        _verifier: Discord_String,
        _redirect_uri: Discord_String,
        cb: TokenExchangeCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        if let Some(state) = client_state(client) {
            let mut st = lock_social(&state, "discord.social.token");
            if application_id != 0 {
                st.application_id = application_id;
            }
            st.authenticated = true;
            st.push_cb(move || call_token_exchange_cb(boxed, String::new()));
        } else {
            call_token_exchange_cb(boxed, String::new());
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_GetTokenFromDevice(
        client: *mut Discord_Client,
        args: *mut Discord_DeviceAuthorizationArgs,
        cb: TokenExchangeCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let scopes = (!args.is_null())
            .then(|| unsafe { ref_opaque::<super::state::DeviceAuthorizationArgsData>((*args).opaque) })
            .flatten()
            .map(|a| a.scopes.clone())
            .unwrap_or_default();
        let boxed = CallbackBox::new(cb, free, ud);
        if let Some(state) = client_state(client) {
            let mut st = lock_social(&state, "discord.social.token");
            st.authenticated = true;
            st.push_cb(move || call_token_exchange_cb(boxed, scopes));
        } else {
            call_token_exchange_cb(boxed, scopes);
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_GetProvisionalToken(
        client: *mut Discord_Client,
        application_id: u64,
        _external_auth_type: i32,
        _external_auth_token: Discord_String,
        cb: TokenExchangeCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        if let Some(state) = client_state(client) {
            let mut st = lock_social(&state, "discord.social.token");
            if application_id != 0 {
                st.application_id = application_id;
            }
            st.authenticated = true;
            st.push_cb(move || call_token_exchange_cb(boxed, String::new()));
        } else {
            call_token_exchange_cb(boxed, String::new());
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_GetTokenFromProvisionalMerge(
        client: *mut Discord_Client,
        application_id: u64,
        _code: Discord_String,
        _verifier: Discord_String,
        _redirect_uri: Discord_String,
        _ext_type: i32,
        _ext_token: Discord_String,
        cb: TokenExchangeCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        if let Some(state) = client_state(client) {
            let mut st = lock_social(&state, "discord.social.token");
            if application_id != 0 {
                st.application_id = application_id;
            }
            st.authenticated = true;
            st.push_cb(move || call_token_exchange_cb(boxed, String::new()));
        } else {
            call_token_exchange_cb(boxed, String::new());
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_GetTokenFromDeviceProvisionalMerge(
        client: *mut Discord_Client,
        _args: *mut Discord_DeviceAuthorizationArgs,
        _ext_type: i32,
        _ext_token: Discord_String,
        cb: TokenExchangeCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        if let Some(state) = client_state(client) {
            let mut st = lock_social(&state, "discord.social.token");
            st.authenticated = true;
            st.push_cb(move || call_token_exchange_cb(boxed, String::new()));
        } else {
            call_token_exchange_cb(boxed, String::new());
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_RefreshToken(
        client: *mut Discord_Client,
        application_id: u64,
        _refresh_token: Discord_String,
        cb: TokenExchangeCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        if let Some(state) = client_state(client) {
            let mut st = lock_social(&state, "discord.social.token");
            if application_id != 0 {
                st.application_id = application_id;
            }
            st.authenticated = true;
            st.push_cb(move || call_token_exchange_cb(boxed, String::new()));
        } else {
            call_token_exchange_cb(boxed, String::new());
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_ExchangeChildToken(
        client: *mut Discord_Client,
        _parent_token: Discord_String,
        _child_app_id: u64,
        cb: ExchangeChildTokenCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        let run = move || {
            if let Some(f) = boxed.func {
                let mut res = Discord_ClientResult {
                    opaque: box_opaque(ClientResultData::ok()),
                };
                unsafe {
                    f(
                        &mut res,
                        borrowed_string("peerparty-social-child-token"),
                        AUTH_TOKEN_BEARER,
                        86_400,
                        borrowed_string("openid sdk.social_layer"),
                        boxed.user_data(),
                    );
                }
                unsafe { drop_opaque::<ClientResultData>(&mut res.opaque) };
            }
        };
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.token").push_cb(run);
        } else {
            run();
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_RevokeToken(
        client: *mut Discord_Client,
        _application_id: u64,
        _token: Discord_String,
        cb: ResultCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.token").authenticated = false;
        }
        queue_result_cb(client, cb, free, ud, ClientResultData::ok());
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_UpdateToken(
        client: *mut Discord_Client,
        _token_type: i32,
        _token: Discord_String,
        cb: ResultCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.token").authenticated = true;
        }
        queue_result_cb(client, cb, free, ud, ClientResultData::ok());
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_IsAuthenticated(client: *mut Discord_Client) -> bool {
        client_state(client).is_some_and(|s| {
            let st = lock_social(&s, "discord.social.auth");
            st.authenticated || st.status == CLIENT_STATUS_READY
        })
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_FetchCurrentUser(
        client: *mut Discord_Client,
        _token_type: i32,
        _token: Discord_String,
        cb: FetchCurrentUserCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        let (uid, name) = if let Some(state) = client_state(client) {
            let u = lock_social(&state, "discord.social.user").current_user();
            (u.id, u.display_name)
        } else {
            (my_social_user_id(), crate::discord::state::my_username())
        };
        let run = move || {
            if let Some(f) = boxed.func {
                let mut res = Discord_ClientResult {
                    opaque: box_opaque(ClientResultData::ok()),
                };
                unsafe { f(&mut res, uid, borrowed_string(&name), boxed.user_data()) };
                unsafe { drop_opaque::<ClientResultData>(&mut res.opaque) };
            }
        };
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.user").push_cb(run);
        } else {
            run();
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_GetCurrentUser(
        client: *mut Discord_Client,
        out: *mut Discord_UserHandle,
    ) {
        let user = if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.user").current_user()
        } else {
            super::state::UserData::local(None, super::abi::STATUS_ONLINE, None)
        };
        unsafe { write_handle(out, user, |dst, p| dst.opaque = p) };
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_GetCurrentUserV2(
        client: *mut Discord_Client,
        out: *mut Discord_UserHandle,
    ) -> bool {
        let Some(state) = client_state(client) else {
            return false;
        };
        let user = lock_social(&state, "discord.social.user").current_user();
        unsafe { write_handle(out, user, |dst, p| dst.opaque = p) };
        true
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_GetDiscordClientConnectedUser(
        client: *mut Discord_Client,
        _application_id: u64,
        cb: GetConnectedUserCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        let user = if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.user").current_user()
        } else {
            super::state::UserData::local(None, super::abi::STATUS_ONLINE, None)
        };
        let run = move || {
            if let Some(f) = boxed.func {
                let mut res = Discord_ClientResult {
                    opaque: box_opaque(ClientResultData::ok()),
                };
                let mut u = Discord_UserHandle {
                    opaque: box_opaque(user),
                };
                unsafe { f(&mut res, &mut u, boxed.user_data()) };
                unsafe { drop_opaque::<super::state::UserData>(&mut u.opaque) };
                unsafe { drop_opaque::<ClientResultData>(&mut res.opaque) };
            }
        };
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.user").push_cb(run);
        } else {
            run();
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_UpdateProvisionalAccountDisplayName(
        client: *mut Discord_Client,
        name: Discord_String,
        cb: ResultCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let display = read_string(name);
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.provisional").provisional_display_name =
                (!display.is_empty()).then_some(display);
        }
        queue_result_cb(client, cb, free, ud, ClientResultData::ok());
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_ProvisionalUserMergeCompleted(
        _client: *mut Discord_Client,
        _success: bool,
    ) {
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_UnmergeIntoProvisionalAccount(
        client: *mut Discord_Client,
        _app_id: u64,
        _ext_type: i32,
        _ext_token: Discord_String,
        cb: ResultCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        queue_result_cb(client, cb, free, ud, ClientResultData::ok());
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_RegisterAuthorizeRequestCallback(
        client: *mut Discord_Client,
        cb: VoidCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.cb").on_authorize_request = Some(boxed);
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_RemoveAuthorizeRequestCallback(
        client: *mut Discord_Client,
    ) {
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.cb").on_authorize_request = None;
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetAuthorizeDeviceScreenClosedCallback(
        client: *mut Discord_Client,
        cb: VoidCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.cb").on_authorize_device_closed = Some(boxed);
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetTokenExpirationCallback(
        client: *mut Discord_Client,
        cb: VoidCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.cb").on_token_expiration = Some(boxed);
        }
    }
}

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
            super::state::RelationshipData::default()
        };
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
            unsafe { *out = Discord_RelationshipHandleSpan::default() };
            return;
        }
        if group_type == RELATIONSHIP_GROUP_ONLINE_PLAYING_GAME {
            unsafe { Discord_Client_GetRelationships(client, out) };
        } else {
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
        let boxed = CallbackBox::new(cb, free, ud);
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.cb").on_relationship_created = Some(boxed);
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetRelationshipDeletedCallback(
        client: *mut Discord_Client,
        cb: U64BoolCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.cb").on_relationship_deleted = Some(boxed);
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetRelationshipGroupsUpdatedCallback(
        client: *mut Discord_Client,
        cb: U64Cb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.cb").on_relationship_groups_updated = Some(boxed);
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetUserUpdatedCallback(
        client: *mut Discord_Client,
        cb: U64Cb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.cb").on_user_updated = Some(boxed);
        }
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
            .then(|| unsafe { ref_opaque::<ActivityInviteData>((*invite_ptr).opaque) })
            .flatten()
        {
            let sender = inv.sender_id;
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
                unsafe { f(&mut res, Discord_String::default(), boxed.user_data()) };
                unsafe { drop_opaque::<ClientResultData>(&mut res.opaque) };
            }
            return;
        };
        let inv = (!invite_ptr.is_null())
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
                    unsafe { f(&mut res, Discord_String::default(), boxed.user_data()) };
                    unsafe { drop_opaque::<ClientResultData>(&mut res.opaque) };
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
                unsafe { f(&mut res, borrowed_string(&s_cb), boxed.user_data()) };
                unsafe { drop_opaque::<ClientResultData>(&mut res.opaque) };
            }
        });
        if let Some(join_cb) = &st.on_activity_join
            && let Some(f) = join_cb.func
        {
            let jud = join_cb.user_data() as usize;
            let s_join = secret.clone();
            st.push_cb(move || unsafe { f(borrowed_string(&s_join), jud as *mut c_void) });
        }
        if let Some(join_app_cb) = &st.on_activity_join_with_app
            && let Some(f) = join_app_cb.func
        {
            let jud = join_app_cb.user_data() as usize;
            let app_id = st.application_id;
            st.push_cb(move || unsafe { f(app_id, borrowed_string(&secret), jud as *mut c_void) });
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
        let boxed = CallbackBox::new(cb, free, ud);
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.cb").on_activity_invite_created = Some(boxed);
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetActivityInviteUpdatedCallback(
        client: *mut Discord_Client,
        cb: ActivityInviteCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.cb").on_activity_invite_updated = Some(boxed);
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetActivityJoinCallback(
        client: *mut Discord_Client,
        cb: StringCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.cb").on_activity_join = Some(boxed);
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetActivityJoinWithApplicationCallback(
        client: *mut Discord_Client,
        cb: U64StringCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.cb").on_activity_join_with_app = Some(boxed);
        }
    }
}

// ============================================================================
// Lobbies
// ============================================================================

fn create_or_join_lobby_impl(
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
    if let Some(created_cb) = &st.on_lobby_created
        && let Some(f) = created_cb.func
    {
        let cud = created_cb.user_data() as usize;
        st.push_cb(move || unsafe { f(lid, cud as *mut c_void) });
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
                if let Some(del_cb) = &st.on_lobby_deleted
                    && let Some(f) = del_cb.func
                {
                    let dud = del_cb.user_data() as usize;
                    st.push_cb(move || unsafe { f(lobby_id, dud as *mut c_void) });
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
                unsafe { f(&mut res, Discord_GuildMinimalSpan::default(), boxed.user_data()) };
                unsafe { drop_opaque::<ClientResultData>(&mut res.opaque) };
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
                unsafe { f(&mut res, Discord_GuildChannelSpan::default(), boxed.user_data()) };
                unsafe { drop_opaque::<ClientResultData>(&mut res.opaque) };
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
                unsafe { f(&mut res, Discord_String::default(), boxed.user_data()) };
                unsafe { drop_opaque::<ClientResultData>(&mut res.opaque) };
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
        let boxed = CallbackBox::new(cb, free, ud);
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.cb").on_lobby_created = Some(boxed);
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetLobbyDeletedCallback(
        client: *mut Discord_Client,
        cb: U64Cb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.cb").on_lobby_deleted = Some(boxed);
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetLobbyUpdatedCallback(
        client: *mut Discord_Client,
        cb: U64Cb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.cb").on_lobby_updated = Some(boxed);
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetLobbyMemberAddedCallback(
        client: *mut Discord_Client,
        cb: U64U64Cb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.cb").on_lobby_member_added = Some(boxed);
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetLobbyMemberRemovedCallback(
        client: *mut Discord_Client,
        cb: U64U64Cb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.cb").on_lobby_member_removed = Some(boxed);
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetLobbyMemberUpdatedCallback(
        client: *mut Discord_Client,
        cb: U64U64Cb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.cb").on_lobby_member_updated = Some(boxed);
        }
    }
}

// ============================================================================
// Messaging (Lobby & Direct Messages)
// ============================================================================

fn send_lobby_message_impl(
    client: *mut Discord_Client,
    lobby_id: u64,
    content: String,
    metadata: BTreeMap<String, String>,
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
    let mut st = lock_social(&state, "discord.social.msg");
    let Some(lobby) = st.lobbies.get(&lobby_id).cloned() else {
        st.push_cb(move || {
            call_result_u64_cb(
                boxed,
                ClientResultData::err(
                    ERROR_TYPE_NETWORK_ERROR,
                    HTTP_STATUS_NOT_FOUND,
                    "lobby not found",
                ),
                0,
            )
        });
        return;
    };
    let msg_id = st.next_message_id();
    let ts = now_unix_ms();
    let me = st.current_user();
    let me_id = me.id;
    let payload = encode_wire_message(lobby_id, msg_id, ts, &content, &metadata);
    if let Some(lan_ref) = lan() {
        for m in &lobby.members {
            if m.id == me_id {
                continue;
            }
            if let Some(peer) = st.peer_of_user(m.id) {
                let _ = lan_ref.send(peer, SOCK_SOCIAL_LOBBY_MSG, 0, &payload, true, true, true);
            }
        }
    }
    let msg = MessageData {
        id: msg_id,
        channel_id: lobby_id,
        lobby_id: Some(lobby_id),
        author_id: me_id,
        recipient_id: 0,
        application_id: (st.application_id != 0).then_some(st.application_id),
        content,
        metadata,
        sent_timestamp: ts,
        edited_timestamp: 0,
        sent_from_game: true,
        author: Some(me),
        recipient: None,
        lobby: Some(lobby),
    };
    st.store_message(msg);
    if let Some(created) = &st.on_message_created
        && let Some(f) = created.func
    {
        let cud = created.user_data() as usize;
        st.push_cb(move || unsafe { f(msg_id, cud as *mut c_void) });
    }
    st.push_cb(move || call_result_u64_cb(boxed, ClientResultData::ok(), msg_id));
}

fn send_user_message_impl(
    client: *mut Discord_Client,
    recipient_id: u64,
    content: String,
    metadata: BTreeMap<String, String>,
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
    let mut st = lock_social(&state, "discord.social.dm");
    let msg_id = st.next_message_id();
    let ts = now_unix_ms();
    let me = st.current_user();
    let me_id = me.id;
    let channel_id = dm_channel_id(me_id, recipient_id);
    let payload = encode_wire_message(channel_id, msg_id, ts, &content, &metadata);
    if let Some(peer) = st.peer_of_user(recipient_id)
        && let Some(lan_ref) = lan()
    {
        let _ = lan_ref.send(peer, SOCK_SOCIAL_DM, 0, &payload, true, true, true);
    }
    let recipient = st.find_user(recipient_id);
    let msg = MessageData {
        id: msg_id,
        channel_id,
        lobby_id: None,
        author_id: me_id,
        recipient_id,
        application_id: (st.application_id != 0).then_some(st.application_id),
        content,
        metadata,
        sent_timestamp: ts,
        edited_timestamp: 0,
        sent_from_game: true,
        author: Some(me),
        recipient,
        lobby: None,
    };
    st.store_message(msg);
    if let Some(created) = &st.on_message_created
        && let Some(f) = created.func
    {
        let cud = created.user_data() as usize;
        st.push_cb(move || unsafe { f(msg_id, cud as *mut c_void) });
    }
    st.push_cb(move || call_result_u64_cb(boxed, ClientResultData::ok(), msg_id));
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SendLobbyMessage(
        client: *mut Discord_Client,
        lobby_id: u64,
        content: Discord_String,
        cb: ResultU64Cb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        send_lobby_message_impl(
            client,
            lobby_id,
            read_string(content),
            BTreeMap::new(),
            cb,
            free,
            ud,
        );
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SendLobbyMessageWithMetadata(
        client: *mut Discord_Client,
        lobby_id: u64,
        content: Discord_String,
        metadata: Discord_Properties,
        cb: ResultU64Cb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        send_lobby_message_impl(
            client,
            lobby_id,
            read_string(content),
            read_properties(metadata),
            cb,
            free,
            ud,
        );
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SendUserMessage(
        client: *mut Discord_Client,
        recipient_id: u64,
        content: Discord_String,
        cb: ResultU64Cb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        send_user_message_impl(
            client,
            recipient_id,
            read_string(content),
            BTreeMap::new(),
            cb,
            free,
            ud,
        );
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SendUserMessageWithMetadata(
        client: *mut Discord_Client,
        recipient_id: u64,
        content: Discord_String,
        metadata: Discord_Properties,
        cb: ResultU64Cb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        send_user_message_impl(
            client,
            recipient_id,
            read_string(content),
            read_properties(metadata),
            cb,
            free,
            ud,
        );
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_EditUserMessage(
        client: *mut Discord_Client,
        _recipient_id: u64,
        message_id: u64,
        content: Discord_String,
        cb: ResultCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let new_content = read_string(content);
        if let Some(state) = client_state(client) {
            let mut st = lock_social(&state, "discord.social.edit");
            if let Some(m) = st.messages.iter_mut().find(|m| m.id == message_id) {
                m.content = new_content;
                m.edited_timestamp = now_unix_ms();
                if let Some(upd) = &st.on_message_updated
                    && let Some(f) = upd.func
                {
                    let uud = upd.user_data() as usize;
                    st.push_cb(move || unsafe { f(message_id, uud as *mut c_void) });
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
    pub unsafe extern "C" fn Discord_Client_DeleteUserMessage(
        client: *mut Discord_Client,
        _recipient_id: u64,
        message_id: u64,
        cb: ResultCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        if let Some(state) = client_state(client) {
            let mut st = lock_social(&state, "discord.social.del");
            let chan = st
                .messages
                .iter()
                .find(|m| m.id == message_id)
                .map(|m| m.channel_id);
            st.messages.retain(|m| m.id != message_id);
            if let Some(cid) = chan
                && let Some(del) = &st.on_message_deleted
                && let Some(f) = del.func
            {
                let dud = del.user_data() as usize;
                st.push_cb(move || unsafe { f(message_id, cid, dud as *mut c_void) });
            }
            let boxed = CallbackBox::new(cb, free, ud);
            st.push_cb(move || call_result_cb(boxed, ClientResultData::ok()));
        } else {
            queue_result_cb(client, cb, free, ud, ClientResultData::ok());
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_GetMessageHandle(
        client: *mut Discord_Client,
        message_id: u64,
        out: *mut Discord_MessageHandle,
    ) -> bool {
        let Some(state) = client_state(client) else {
            return false;
        };
        let st = lock_social(&state, "discord.social.msg");
        let Some(msg) = st.messages.iter().find(|m| m.id == message_id) else {
            return false;
        };
        unsafe { write_handle(out, msg.clone(), |dst, p| dst.opaque = p) };
        true
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_GetChannelHandle(
        client: *mut Discord_Client,
        channel_id: u64,
        out: *mut Discord_ChannelHandle,
    ) -> bool {
        let Some(state) = client_state(client) else {
            return false;
        };
        let st = lock_social(&state, "discord.social.chan");
        if let Some(lobby) = st.lobbies.get(&channel_id) {
            let ch = ChannelData {
                id: lobby.id,
                name: String::new(),
                recipients: lobby.members.iter().map(|m| m.id).collect(),
                r#type: super::abi::CHANNEL_TYPE_LOBBY,
            };
            unsafe { write_handle(out, ch, |dst, p| dst.opaque = p) };
            return true;
        }
        if let Some(msg) = st.messages.iter().find(|m| m.channel_id == channel_id) {
            let ch = ChannelData {
                id: channel_id,
                name: String::new(),
                recipients: vec![msg.author_id, msg.recipient_id],
                r#type: super::abi::CHANNEL_TYPE_DM,
            };
            unsafe { write_handle(out, ch, |dst, p| dst.opaque = p) };
            return true;
        }
        false
    }
}

fn deliver_messages_cb(
    client: *mut Discord_Client,
    msgs: Vec<MessageData>,
    cb: GetMessagesCb,
    free: Discord_FreeFn,
    ud: *mut c_void,
) {
    let boxed = CallbackBox::new(cb, free, ud);
    let run = move || {
        if let Some(f) = boxed.func {
            let mut res = Discord_ClientResult {
                opaque: box_opaque(ClientResultData::ok()),
            };
            let mut handles: Vec<Discord_MessageHandle> = msgs
                .into_iter()
                .map(|m| Discord_MessageHandle {
                    opaque: box_opaque(m),
                })
                .collect();
            let span = Discord_MessageHandleSpan {
                ptr: if handles.is_empty() {
                    std::ptr::null_mut()
                } else {
                    handles.as_mut_ptr()
                },
                size: handles.len(),
            };
            unsafe { f(&mut res, span, boxed.user_data()) };
            for h in &mut handles {
                unsafe { drop_opaque::<MessageData>(&mut h.opaque) };
            }
            unsafe { drop_opaque::<ClientResultData>(&mut res.opaque) };
        }
    };
    if let Some(state) = client_state(client) {
        lock_social(&state, "discord.social.msgs").push_cb(run);
    } else {
        run();
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_GetLobbyMessagesWithLimit(
        client: *mut Discord_Client,
        lobby_id: u64,
        limit: i32,
        cb: GetMessagesCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let cap = limit.max(0) as usize;
        let msgs: Vec<MessageData> = client_state(client)
            .map(|s| {
                let st = lock_social(&s, "discord.social.msgs");
                let mut v: Vec<MessageData> = st
                    .messages
                    .iter()
                    .filter(|m| m.lobby_id == Some(lobby_id))
                    .cloned()
                    .collect();
                if v.len() > cap {
                    let start = v.len() - cap;
                    v.drain(0..start);
                }
                v
            })
            .unwrap_or_default();
        deliver_messages_cb(client, msgs, cb, free, ud);
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_GetUserMessagesWithLimit(
        client: *mut Discord_Client,
        recipient_id: u64,
        limit: i32,
        cb: GetMessagesCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let cap = limit.max(0) as usize;
        let chan = dm_channel_id(my_social_user_id(), recipient_id);
        let msgs: Vec<MessageData> = client_state(client)
            .map(|s| {
                let st = lock_social(&s, "discord.social.msgs");
                let mut v: Vec<MessageData> = st
                    .messages
                    .iter()
                    .filter(|m| m.lobby_id.is_none() && m.channel_id == chan)
                    .cloned()
                    .collect();
                if v.len() > cap {
                    let start = v.len() - cap;
                    v.drain(0..start);
                }
                v
            })
            .unwrap_or_default();
        deliver_messages_cb(client, msgs, cb, free, ud);
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_GetUserMessageSummaries(
        client: *mut Discord_Client,
        cb: GetSummariesCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let me = my_social_user_id();
        let summaries: Vec<UserMessageSummaryData> = client_state(client)
            .map(|s| {
                let st = lock_social(&s, "discord.social.summaries");
                let mut by_peer: HashMap<u64, u64> = HashMap::new();
                for m in &st.messages {
                    if m.lobby_id.is_some() {
                        continue;
                    }
                    let peer = if m.author_id == me {
                        m.recipient_id
                    } else {
                        m.author_id
                    };
                    by_peer.insert(peer, m.id);
                }
                by_peer
                    .into_iter()
                    .map(|(user_id, last_message_id)| UserMessageSummaryData {
                        user_id,
                        last_message_id,
                    })
                    .collect()
            })
            .unwrap_or_default();
        let boxed = CallbackBox::new(cb, free, ud);
        let run = move || {
            if let Some(f) = boxed.func {
                let mut res = Discord_ClientResult {
                    opaque: box_opaque(ClientResultData::ok()),
                };
                let mut handles: Vec<Discord_UserMessageSummary> = summaries
                    .into_iter()
                    .map(|s| Discord_UserMessageSummary {
                        opaque: box_opaque(s),
                    })
                    .collect();
                let span = Discord_UserMessageSummarySpan {
                    ptr: if handles.is_empty() {
                        std::ptr::null_mut()
                    } else {
                        handles.as_mut_ptr()
                    },
                    size: handles.len(),
                };
                unsafe { f(&mut res, span, boxed.user_data()) };
                for h in &mut handles {
                    unsafe { drop_opaque::<UserMessageSummaryData>(&mut h.opaque) };
                }
                unsafe { drop_opaque::<ClientResultData>(&mut res.opaque) };
            }
        };
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.summaries").push_cb(run);
        } else {
            run();
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_CanOpenMessageInDiscord(
        _client: *mut Discord_Client,
        _message_id: u64,
    ) -> bool {
        false
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_OpenMessageInDiscord(
        client: *mut Discord_Client,
        _message_id: u64,
        _merge_cb: VoidCb,
        merge_free: Discord_FreeFn,
        merge_ud: *mut c_void,
        cb: ResultCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let _merge = CallbackBox::new(_merge_cb, merge_free, merge_ud);
        queue_result_cb(client, cb, free, ud, ClientResultData::ok());
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetShowingChat(
        _client: *mut Discord_Client,
        _showing: bool,
    ) {
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetMessageCreatedCallback(
        client: *mut Discord_Client,
        cb: U64Cb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.cb").on_message_created = Some(boxed);
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetMessageDeletedCallback(
        client: *mut Discord_Client,
        cb: U64U64Cb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.cb").on_message_deleted = Some(boxed);
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetMessageUpdatedCallback(
        client: *mut Discord_Client,
        cb: U64Cb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.cb").on_message_updated = Some(boxed);
        }
    }
}

// ============================================================================
// Voice / Calls & Audio Devices
// ============================================================================

fn start_call_impl(client: *mut Discord_Client, channel_id: u64, out: *mut Discord_Call) -> bool {
    let Some(state) = client_state(client) else {
        return false;
    };
    let mut st = lock_social(&state, "discord.social.call");
    let call = if let Some(existing) = st.calls.get(&channel_id) {
        Arc::clone(existing)
    } else {
        let participants = st
            .lobbies
            .get(&channel_id)
            .map(|l| l.members.iter().map(|m| m.id).collect())
            .unwrap_or_else(|| vec![my_social_user_id()]);
        let c = Arc::new(Mutex::new(
            "discord.social.call_inner",
            CallInner::new(channel_id, participants),
        ));
        st.calls.insert(channel_id, Arc::clone(&c));
        c
    };
    if !out.is_null() {
        unsafe {
            (*out).opaque = [
                box_opaque(CallHandleData(call)),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            ];
        }
    }
    true
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_StartCall(
        client: *mut Discord_Client,
        channel_id: u64,
        out: *mut Discord_Call,
    ) -> bool {
        start_call_impl(client, channel_id, out)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_StartCallWithAudioCallbacks(
        client: *mut Discord_Client,
        lobby_id: u64,
        _received_cb: UserAudioReceivedCb,
        received_free: Discord_FreeFn,
        received_ud: *mut c_void,
        _captured_cb: UserAudioCapturedCb,
        captured_free: Discord_FreeFn,
        captured_ud: *mut c_void,
        out: *mut Discord_Call,
    ) -> bool {
        let _r = CallbackBox::new(_received_cb, received_free, received_ud);
        let _c = CallbackBox::new(_captured_cb, captured_free, captured_ud);
        start_call_impl(client, lobby_id, out)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_EndCall(
        client: *mut Discord_Client,
        channel_id: u64,
        cb: VoidCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        if let Some(state) = client_state(client) {
            let mut st = lock_social(&state, "discord.social.call");
            if let Some(call) = st.calls.remove(&channel_id) {
                call.lock().status = CALL_STATUS_DISCONNECTED;
            }
            st.push_cb(move || {
                if let Some(f) = boxed.func {
                    unsafe { f(boxed.user_data()) };
                }
            });
        } else if let Some(f) = boxed.func {
            unsafe { f(boxed.user_data()) };
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_EndCalls(
        client: *mut Discord_Client,
        cb: VoidCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        if let Some(state) = client_state(client) {
            let mut st = lock_social(&state, "discord.social.call");
            for call in st.calls.values() {
                call.lock().status = CALL_STATUS_DISCONNECTED;
            }
            st.calls.clear();
            st.push_cb(move || {
                if let Some(f) = boxed.func {
                    unsafe { f(boxed.user_data()) };
                }
            });
        } else if let Some(f) = boxed.func {
            unsafe { f(boxed.user_data()) };
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_GetCall(
        client: *mut Discord_Client,
        channel_id: u64,
        out: *mut Discord_Call,
    ) -> bool {
        let Some(state) = client_state(client) else {
            return false;
        };
        let st = lock_social(&state, "discord.social.call");
        let Some(call) = st.calls.get(&channel_id) else {
            return false;
        };
        if !out.is_null() {
            unsafe {
                (*out).opaque = [
                    box_opaque(CallHandleData(Arc::clone(call))),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                ];
            }
        }
        true
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_GetCalls(
        client: *mut Discord_Client,
        out: *mut Discord_CallSpan,
    ) {
        if out.is_null() {
            return;
        }
        let handles: Vec<Discord_Call> = client_state(client)
            .map(|s| {
                let st = lock_social(&s, "discord.social.calls");
                st.calls
                    .values()
                    .map(|c| Discord_Call {
                        opaque: [
                            box_opaque(CallHandleData(Arc::clone(c))),
                            std::ptr::null_mut(),
                            std::ptr::null_mut(),
                        ],
                    })
                    .collect()
            })
            .unwrap_or_default();
        let (ptr, size) = alloc_span_raw(&handles);
        unsafe { *out = Discord_CallSpan { ptr, size } };
    }
}

fn deliver_default_device(
    client: *mut Discord_Client,
    cb: AudioDeviceCb,
    free: Discord_FreeFn,
    ud: *mut c_void,
) {
    let boxed = CallbackBox::new(cb, free, ud);
    let run = move || {
        if let Some(f) = boxed.func {
            let mut dev = Discord_AudioDevice {
                opaque: box_opaque(AudioDeviceData::default_device()),
            };
            unsafe { f(&dev, boxed.user_data()) };
            unsafe { drop_opaque::<AudioDeviceData>(&mut dev.opaque) };
        }
    };
    if let Some(state) = client_state(client) {
        lock_social(&state, "discord.social.audio").push_cb(run);
    } else {
        run();
    }
}

fn deliver_default_devices(
    client: *mut Discord_Client,
    cb: AudioDeviceSpanCb,
    free: Discord_FreeFn,
    ud: *mut c_void,
) {
    let boxed = CallbackBox::new(cb, free, ud);
    let run = move || {
        if let Some(f) = boxed.func {
            let mut dev = [Discord_AudioDevice {
                opaque: box_opaque(AudioDeviceData::default_device()),
            }];
            let span = Discord_AudioDeviceSpan {
                ptr: dev.as_mut_ptr(),
                size: 1,
            };
            unsafe { f(span, boxed.user_data()) };
            unsafe { drop_opaque::<AudioDeviceData>(&mut dev[0].opaque) };
        }
    };
    if let Some(state) = client_state(client) {
        lock_social(&state, "discord.social.audio").push_cb(run);
    } else {
        run();
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_GetCurrentInputDevice(
        client: *mut Discord_Client,
        cb: AudioDeviceCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        deliver_default_device(client, cb, free, ud);
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_GetCurrentOutputDevice(
        client: *mut Discord_Client,
        cb: AudioDeviceCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        deliver_default_device(client, cb, free, ud);
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_GetInputDevices(
        client: *mut Discord_Client,
        cb: AudioDeviceSpanCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        deliver_default_devices(client, cb, free, ud);
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_GetOutputDevices(
        client: *mut Discord_Client,
        cb: AudioDeviceSpanCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        deliver_default_devices(client, cb, free, ud);
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetInputDevice(
        client: *mut Discord_Client,
        device_id: Discord_String,
        cb: ResultCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let id = read_string(device_id);
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.audio").current_input_device = id;
        }
        queue_result_cb(client, cb, free, ud, ClientResultData::ok());
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetOutputDevice(
        client: *mut Discord_Client,
        device_id: Discord_String,
        cb: ResultCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let id = read_string(device_id);
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.audio").current_output_device = id;
        }
        queue_result_cb(client, cb, free, ud, ClientResultData::ok());
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_GetInputVolume(client: *mut Discord_Client) -> f32 {
        client_state(client)
            .map_or(100.0, |s| lock_social(&s, "discord.social.audio").voice_settings.input_volume)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetInputVolume(client: *mut Discord_Client, vol: f32) {
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.audio").voice_settings.input_volume = vol;
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_GetOutputVolume(client: *mut Discord_Client) -> f32 {
        client_state(client)
            .map_or(100.0, |s| lock_social(&s, "discord.social.audio").voice_settings.output_volume)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetOutputVolume(client: *mut Discord_Client, vol: f32) {
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.audio").voice_settings.output_volume = vol;
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_GetSelfMuteAll(client: *mut Discord_Client) -> bool {
        client_state(client)
            .is_some_and(|s| lock_social(&s, "discord.social.audio").voice_settings.self_mute)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetSelfMuteAll(client: *mut Discord_Client, mute: bool) {
        if let Some(state) = client_state(client) {
            let mut st = lock_social(&state, "discord.social.audio");
            st.voice_settings.self_mute = mute;
            for c in st.calls.values() {
                c.lock().self_mute = mute;
            }
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_GetSelfDeafAll(client: *mut Discord_Client) -> bool {
        client_state(client)
            .is_some_and(|s| lock_social(&s, "discord.social.audio").voice_settings.self_deaf)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetSelfDeafAll(client: *mut Discord_Client, deaf: bool) {
        if let Some(state) = client_state(client) {
            let mut st = lock_social(&state, "discord.social.audio");
            st.voice_settings.self_deaf = deaf;
            for c in st.calls.values() {
                c.lock().self_deaf = deaf;
            }
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_GetVoiceSettings(
        client: *mut Discord_Client,
        cb: GetVoiceSettingsCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let settings = client_state(client)
            .map(|s| lock_social(&s, "discord.social.audio").voice_settings.clone())
            .unwrap_or_default();
        let boxed = CallbackBox::new(cb, free, ud);
        let run = move || {
            if let Some(f) = boxed.func {
                let mut res = Discord_ClientResult {
                    opaque: box_opaque(ClientResultData::ok()),
                };
                let mut vs = Discord_VoiceSettings {
                    opaque: box_opaque(settings),
                };
                unsafe { f(&mut res, &mut vs, boxed.user_data()) };
                unsafe { drop_opaque::<super::state::VoiceSettingsData>(&mut vs.opaque) };
                unsafe { drop_opaque::<ClientResultData>(&mut res.opaque) };
            }
        };
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.audio").push_cb(run);
        } else {
            run();
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetAecDump(_client: *mut Discord_Client, _on: bool) {}
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetAutomaticGainControl(
        client: *mut Discord_Client,
        on: bool,
    ) {
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.audio").voice_settings.agc = on;
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetEchoCancellation(
        client: *mut Discord_Client,
        on: bool,
    ) {
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.audio").voice_settings.echo_cancellation = on;
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetEngineManagedAudioSession(
        _client: *mut Discord_Client,
        _is_engine_managed: bool,
    ) {
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetNoiseCancellation(
        client: *mut Discord_Client,
        on: bool,
    ) {
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.audio").voice_settings.noise_cancellation = on;
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetNoiseSuppression(
        client: *mut Discord_Client,
        on: bool,
    ) {
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.audio").voice_settings.noise_suppression = on;
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetOpusHardwareCoding(
        _client: *mut Discord_Client,
        _encode: bool,
        _decode: bool,
    ) {
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetNoAudioInputThreshold(
        _client: *mut Discord_Client,
        _db: f32,
    ) {
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetSpeakerMode(
        _client: *mut Discord_Client,
        _speaker_mode: bool,
    ) -> bool {
        true
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_ShowAudioRoutePicker(
        _client: *mut Discord_Client,
    ) -> bool {
        false
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetDeviceChangeCallback(
        client: *mut Discord_Client,
        cb: DeviceChangeCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.cb").on_device_change = Some(boxed);
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetNoAudioInputCallback(
        client: *mut Discord_Client,
        cb: BoolCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.cb").on_no_audio_input = Some(boxed);
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetVoiceParticipantChangedCallback(
        client: *mut Discord_Client,
        cb: U64U64BoolCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.cb").on_voice_participant_changed = Some(boxed);
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetVoiceSettingsUpdatedCallback(
        client: *mut Discord_Client,
        cb: VoiceSettingsUpdatedCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.cb").on_voice_settings_updated = Some(boxed);
        }
    }
}

// ============================================================================
// Discord Client Guild Voice (offline / empty stubs)
// ============================================================================

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_GetDiscordClientGuildVoiceChannel(
        client: *mut Discord_Client,
        _channel_id: u64,
        cb: GetGuildVoiceChannelCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        let run = move || {
            if let Some(f) = boxed.func {
                let mut res = Discord_ClientResult {
                    opaque: box_opaque(ClientResultData::err(
                        ERROR_TYPE_NETWORK_ERROR,
                        HTTP_STATUS_NOT_FOUND,
                        "offline",
                    )),
                };
                let mut snap = Discord_DiscordClientGuildVoiceSnapshot {
                    opaque: box_opaque(GuildVoiceSnapshotData::default()),
                };
                unsafe { f(&mut res, &mut snap, boxed.user_data()) };
                unsafe { drop_opaque::<GuildVoiceSnapshotData>(&mut snap.opaque) };
                unsafe { drop_opaque::<ClientResultData>(&mut res.opaque) };
            }
        };
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.gvoice").push_cb(run);
        } else {
            run();
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_GetDiscordClientGuildVoiceChannels(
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
                unsafe { f(&mut res, Discord_GuildChannelSpan::default(), boxed.user_data()) };
                unsafe { drop_opaque::<ClientResultData>(&mut res.opaque) };
            }
        };
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.gvoice").push_cb(run);
        } else {
            run();
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_JoinDiscordClientGuildVoiceChannel(
        client: *mut Discord_Client,
        _channel_id: u64,
        _force: bool,
        cb: ResultCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        queue_result_cb(client, cb, free, ud, ClientResultData::ok());
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_LeaveDiscordClientGuildVoiceChannel(
        client: *mut Discord_Client,
        _channel_id: u64,
        cb: ResultCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        queue_result_cb(client, cb, free, ud, ClientResultData::ok());
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SubscribeDiscordClientGuildVoiceChannel(
        client: *mut Discord_Client,
        _channel_id: u64,
        cb: ResultCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        queue_result_cb(client, cb, free, ud, ClientResultData::ok());
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_UnsubscribeDiscordClientGuildVoiceChannel(
        _client: *mut Discord_Client,
        _channel_id: u64,
    ) {
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetDiscordClientGuildVoiceChannelErrorCallback(
        client: *mut Discord_Client,
        cb: GuildVoiceErrorCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.cb").on_guild_voice_error = Some(boxed);
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetDiscordClientGuildVoiceMemberAddedCallback(
        client: *mut Discord_Client,
        cb: U64U64Cb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.cb").on_guild_voice_member_added = Some(boxed);
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetDiscordClientGuildVoiceMemberRemovedCallback(
        client: *mut Discord_Client,
        cb: U64U64Cb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.cb").on_guild_voice_member_removed = Some(boxed);
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetDiscordClientGuildVoiceMemberUpdatedCallback(
        client: *mut Discord_Client,
        cb: U64U64Cb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.cb").on_guild_voice_member_updated = Some(boxed);
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetDiscordClientGuildVoiceSpeakingStartedCallback(
        client: *mut Discord_Client,
        cb: U64U64Cb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.cb").on_guild_voice_speaking_started = Some(boxed);
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetDiscordClientGuildVoiceSpeakingStoppedCallback(
        client: *mut Discord_Client,
        cb: U64U64Cb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.cb").on_guild_voice_speaking_stopped = Some(boxed);
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetDiscordClientVoiceChannelSelectedCallback(
        client: *mut Discord_Client,
        cb: U64Cb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.cb").on_guild_voice_channel_selected = Some(boxed);
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetDiscordClientVoiceConnectionStatusChangedCallback(
        client: *mut Discord_Client,
        cb: StringCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.cb").on_guild_voice_conn_status = Some(boxed);
        }
    }
}
