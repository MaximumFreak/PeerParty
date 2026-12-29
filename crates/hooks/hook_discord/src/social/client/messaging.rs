#![expect(non_snake_case, reason = "vendor C ABI PascalCase naming")]

use super::*;

// ============================================================================
// Messaging (Lobby & Direct Messages)
// ============================================================================

pub(super) fn send_lobby_message_impl(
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
            );
        });
        return;
    };
    let msg_id = st.next_message_id();
    let ts = now_unix_ms();
    let me = st.current_user();
    let me_id = me.id;
    let payload = encode_wire_message(lobby_id, msg_id, ts, &content, &metadata);
    let targets: Vec<peerparty_core::PeerId> = lobby
        .members
        .iter()
        .filter(|m| m.id != me_id)
        .filter_map(|m| st.peer_of_user(m.id))
        .collect();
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
    if let Some(created) = st.on_message_created.clone()
        && let Some(f) = created.func
    {
        // SAFETY: `f` is the registered C callback invoked with its paired `user_data`.
        st.push_cb(move || unsafe { f(msg_id, created.user_data()) });
    }
    st.push_cb(move || call_result_u64_cb(boxed, ClientResultData::ok(), msg_id));
    drop(st);
    if let Some(lan_ref) = lan() {
        for peer in targets {
            let _ = lan_ref.send(
                peer,
                SOCK_SOCIAL_LOBBY_MSG,
                0,
                &payload,
                peerparty_core::SendOpts::RELIABLE,
            );
        }
    }
}

pub(super) fn send_user_message_impl(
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
    let target = st.peer_of_user(recipient_id);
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
    if let Some(created) = st.on_message_created.clone()
        && let Some(f) = created.func
    {
        // SAFETY: `f` is the registered C callback invoked with its paired `user_data`.
        st.push_cb(move || unsafe { f(msg_id, created.user_data()) });
    }
    st.push_cb(move || call_result_u64_cb(boxed, ClientResultData::ok(), msg_id));
    drop(st);
    if let Some(peer) = target
        && let Some(lan_ref) = lan()
    {
        let _ = lan_ref.send(
            peer,
            SOCK_SOCIAL_DM,
            0,
            &payload,
            peerparty_core::SendOpts::RELIABLE,
        );
    }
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
            let me_id = st.current_user().id;
            if let Some(m) = st
                .messages
                .iter_mut()
                .find(|m| m.id == message_id && m.author_id == me_id)
            {
                m.content = new_content;
                m.edited_timestamp = now_unix_ms();
                if let Some(upd) = st.on_message_updated.clone()
                    && let Some(f) = upd.func
                {
                    // SAFETY: `f` is the registered C callback invoked with its paired `user_data`.
                    st.push_cb(move || unsafe { f(message_id, upd.user_data()) });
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
            let me_id = st.current_user().id;
            let chan = st
                .messages
                .iter()
                .find(|m| m.id == message_id && m.author_id == me_id)
                .map(|m| m.channel_id);
            st.messages
                .retain(|m| !(m.id == message_id && m.author_id == me_id));
            if let Some(cid) = chan
                && let Some(del) = st.on_message_deleted.clone()
                && let Some(f) = del.func
            {
                // SAFETY: `f` is the registered C callback invoked with its paired `user_data`.
                st.push_cb(move || unsafe { f(message_id, cid, del.user_data()) });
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
        // SAFETY: Caller passed a valid `out` handle pointer (checked for null inside `write_handle`).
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
                r#type: super::super::abi::CHANNEL_TYPE_LOBBY,
            };
            // SAFETY: Caller passed a valid `out` handle pointer (checked for null inside `write_handle`).
            unsafe { write_handle(out, ch, |dst, p| dst.opaque = p) };
            return true;
        }
        if let Some(msg) = st
            .messages
            .iter()
            .find(|m| m.lobby_id.is_none() && m.channel_id == channel_id)
        {
            let ch = ChannelData {
                id: channel_id,
                name: String::new(),
                recipients: vec![msg.author_id, msg.recipient_id],
                r#type: super::super::abi::CHANNEL_TYPE_DM,
            };
            // SAFETY: Caller passed a valid `out` handle pointer (checked for null inside `write_handle`).
            unsafe { write_handle(out, ch, |dst, p| dst.opaque = p) };
            return true;
        }
        false
    }
}

fn tail_messages(
    messages: &std::collections::VecDeque<MessageData>,
    cap: usize,
    pred: impl Fn(&MessageData) -> bool,
) -> Vec<MessageData> {
    let mut v: Vec<MessageData> = messages
        .iter()
        .rev()
        .filter(|m| pred(m))
        .take(cap)
        .cloned()
        .collect();
    v.reverse();
    v
}

fn collect_tail_messages(
    client: *mut Discord_Client,
    limit: i32,
    pred: impl Fn(&MessageData) -> bool,
) -> Vec<MessageData> {
    let cap = limit.max(0) as usize;
    client_state(client)
        .map(|s| {
            let st = lock_social(&s, "discord.social.msgs");
            tail_messages(&st.messages, cap, pred)
        })
        .unwrap_or_default()
}

struct ScopedResult(Discord_ClientResult);
impl Drop for ScopedResult {
    fn drop(&mut self) {
        // SAFETY: `self.0.opaque` was allocated via `box_opaque::<ClientResultData>` and borrowed
        // only for the duration of the synchronous C callback.
        unsafe { drop_opaque::<ClientResultData>(&mut self.0.opaque) };
    }
}

struct ScopedMessages(Vec<Discord_MessageHandle>);
impl Drop for ScopedMessages {
    fn drop(&mut self) {
        for h in &mut self.0 {
            // SAFETY: Each `h.opaque` was allocated via `box_opaque::<MessageData>` and borrowed
            // only for the duration of the synchronous C callback.
            unsafe { drop_opaque::<MessageData>(&mut h.opaque) };
        }
    }
}

struct ScopedSummaries(Vec<Discord_UserMessageSummary>);
impl Drop for ScopedSummaries {
    fn drop(&mut self) {
        for h in &mut self.0 {
            // SAFETY: Each `h.opaque` was allocated via `box_opaque::<UserMessageSummaryData>`
            // and borrowed only for the duration of the synchronous C callback.
            unsafe { drop_opaque::<UserMessageSummaryData>(&mut h.opaque) };
        }
    }
}

pub(super) fn deliver_messages_cb(
    client: *mut Discord_Client,
    msgs: Vec<MessageData>,
    cb: GetMessagesCb,
    free: Discord_FreeFn,
    ud: *mut c_void,
) {
    let boxed = CallbackBox::new(cb, free, ud);
    let run = move || {
        if let Some(f) = boxed.func {
            let mut res = ScopedResult(Discord_ClientResult {
                opaque: box_opaque(ClientResultData::ok()),
            });
            let mut handles = ScopedMessages(
                msgs.into_iter()
                    .map(|m| Discord_MessageHandle {
                        opaque: box_opaque(m),
                    })
                    .collect(),
            );
            let span = Discord_MessageHandleSpan {
                ptr: if handles.0.is_empty() {
                    std::ptr::null_mut()
                } else {
                    handles.0.as_mut_ptr()
                },
                size: handles.0.len(),
            };
            // SAFETY: `f` is the caller-supplied C callback; `handles` and `res` stay alive for the call.
            unsafe { f(&mut res.0, span, boxed.user_data()) };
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
        let msgs = collect_tail_messages(client, limit, |m| m.lobby_id == Some(lobby_id));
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
        let chan = dm_channel_id(my_social_user_id(), recipient_id);
        let msgs = collect_tail_messages(client, limit, |m| {
            m.lobby_id.is_none() && m.channel_id == chan
        });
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
                let mut res = ScopedResult(Discord_ClientResult {
                    opaque: box_opaque(ClientResultData::ok()),
                });
                let mut handles = ScopedSummaries(
                    summaries
                        .into_iter()
                        .map(|s| Discord_UserMessageSummary {
                            opaque: box_opaque(s),
                        })
                        .collect(),
                );
                let span = Discord_UserMessageSummarySpan {
                    ptr: if handles.0.is_empty() {
                        std::ptr::null_mut()
                    } else {
                        handles.0.as_mut_ptr()
                    },
                    size: handles.0.len(),
                };
                // SAFETY: `f` is the caller-supplied C callback; `handles` and `res` stay alive for the call.
                unsafe { f(&mut res.0, span, boxed.user_data()) };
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

impl_client_cb_setters!(
    (
        Discord_Client_SetMessageCreatedCallback,
        U64Cb,
        on_message_created
    ),
    (
        Discord_Client_SetMessageDeletedCallback,
        U64U64Cb,
        on_message_deleted
    ),
    (
        Discord_Client_SetMessageUpdatedCallback,
        U64Cb,
        on_message_updated
    ),
);

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_msg(id: u64, channel_id: u64) -> MessageData {
        MessageData {
            id,
            channel_id,
            lobby_id: None,
            author_id: 1,
            recipient_id: 2,
            application_id: None,
            content: String::new(),
            metadata: BTreeMap::new(),
            sent_timestamp: id,
            edited_timestamp: 0,
            sent_from_game: true,
            author: None,
            recipient: None,
            lobby: None,
        }
    }

    #[test]
    fn tail_messages_preserves_order_and_respects_cap() {
        let mut msgs = std::collections::VecDeque::new();
        for (id, ch) in [(1, 10), (2, 20), (3, 10), (4, 10), (5, 20), (6, 10)] {
            msgs.push_back(mk_msg(id, ch));
        }
        let got: Vec<u64> = tail_messages(&msgs, 2, |m| m.channel_id == 10)
            .into_iter()
            .map(|m| m.id)
            .collect();
        assert_eq!(got, vec![4, 6]);
        assert!(tail_messages(&msgs, 0, |m| m.channel_id == 10).is_empty());
        let all: Vec<u64> = tail_messages(&msgs, 10, |m| m.channel_id == 10)
            .into_iter()
            .map(|m| m.id)
            .collect();
        assert_eq!(all, vec![1, 3, 4, 6]);
    }

    #[test]
    fn deliver_messages_and_summaries_drop_borrowed_opaques_after_callback() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        static MSG_RES_PTR: AtomicUsize = AtomicUsize::new(0);
        static MSG_HANDLE_PTR: AtomicUsize = AtomicUsize::new(0);
        static SUM_RES_PTR: AtomicUsize = AtomicUsize::new(0);
        static SUM_HANDLE_PTR: AtomicUsize = AtomicUsize::new(0);

        unsafe extern "C" fn on_msgs(
            res: *mut Discord_ClientResult,
            span: Discord_MessageHandleSpan,
            _ud: *mut c_void,
        ) {
            // SAFETY: `res` and `span` are valid for the duration of the callback.
            unsafe {
                MSG_RES_PTR.store((*res).opaque as usize, Ordering::Relaxed);
                if span.size > 0 && !span.ptr.is_null() {
                    MSG_HANDLE_PTR.store((*span.ptr).opaque as usize, Ordering::Relaxed);
                }
            }
        }

        unsafe extern "C" fn on_sums(
            res: *mut Discord_ClientResult,
            span: Discord_UserMessageSummarySpan,
            _ud: *mut c_void,
        ) {
            // SAFETY: `res` and `span` are valid for the duration of the callback.
            unsafe {
                SUM_RES_PTR.store((*res).opaque as usize, Ordering::Relaxed);
                if span.size > 0 && !span.ptr.is_null() {
                    SUM_HANDLE_PTR.store((*span.ptr).opaque as usize, Ordering::Relaxed);
                }
            }
        }

        let _g = crate::test_guard();
        MSG_RES_PTR.store(0, Ordering::Relaxed);
        MSG_HANDLE_PTR.store(0, Ordering::Relaxed);
        SUM_RES_PTR.store(0, Ordering::Relaxed);
        SUM_HANDLE_PTR.store(0, Ordering::Relaxed);

        let msg = mk_msg(1, 2);
        deliver_messages_cb(
            std::ptr::null_mut(),
            vec![msg.clone()],
            Some(on_msgs),
            None,
            std::ptr::null_mut(),
        );
        let m_res = MSG_RES_PTR.load(Ordering::Relaxed) as *mut c_void;
        let m_h = MSG_HANDLE_PTR.load(Ordering::Relaxed) as *mut c_void;
        assert!(!m_res.is_null() && !m_h.is_null());
        assert!(!crate::social::handles::is_opaque_live(m_res));
        assert!(!crate::social::handles::is_opaque_live(m_h));

        // SAFETY: Testing `Discord_Client_GetUserMessageSummaries` opaque cleanup.
        unsafe {
            let mut client = Discord_Client::default();
            Discord_Client_Init(&mut client);
            if let Some(st) = client_state(&mut client) {
                st.lock().store_message(msg);
            }
            Discord_Client_GetUserMessageSummaries(
                &mut client,
                Some(on_sums),
                None,
                std::ptr::null_mut(),
            );
            Discord_RunCallbacks();
            Discord_Client_Drop(&mut client);
        }
        let s_res = SUM_RES_PTR.load(Ordering::Relaxed) as *mut c_void;
        let s_h = SUM_HANDLE_PTR.load(Ordering::Relaxed) as *mut c_void;
        assert!(!s_res.is_null() && !s_h.is_null());
        assert!(!crate::social::handles::is_opaque_live(s_res));
        assert!(!crate::social::handles::is_opaque_live(s_h));
    }

    #[test]
    fn reset_callbacks_joins_pump_thread_and_prevents_duplicates() {
        let _g = crate::test_guard();
        // SAFETY: Testing free-threaded pump lifecycle coordination.
        unsafe {
            Discord_ResetCallbacks();
            assert!(crate::social::state::PUMP_THREAD.lock().is_none());

            Discord_SetFreeThreaded();
            let first_id = crate::social::state::PUMP_THREAD
                .lock()
                .as_ref()
                .map(|h| h.thread().id());
            assert!(first_id.is_some());

            // Calling SetFreeThreaded again must keep the same thread rather than spawning a second.
            Discord_SetFreeThreaded();
            let second_id = crate::social::state::PUMP_THREAD
                .lock()
                .as_ref()
                .map(|h| h.thread().id());
            assert_eq!(first_id, second_id);

            Discord_ResetCallbacks();
            assert!(crate::social::state::PUMP_THREAD.lock().is_none());
            assert!(!crate::social::state::FREE_THREADED.load(Ordering::Acquire));
        }
    }
}
