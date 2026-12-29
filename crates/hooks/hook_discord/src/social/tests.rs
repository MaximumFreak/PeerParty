//! Unit tests for the Discord Social SDK (`discord_partner_sdk.dll`) stand-in.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};

use super::abi::{
    ACTIVITY_ACTION_JOIN, ACTIVITY_TYPE_PLAYING, AUTH_TOKEN_BEARER, CLIENT_STATUS_DISCONNECTED,
    CLIENT_STATUS_READY, Discord_Activity, Discord_ActivityAssets, Discord_ActivityInvite,
    Discord_ActivityParty, Discord_ActivitySecrets, Discord_ActivityTimestamps, Discord_Call,
    Discord_CallSpan, Discord_Client, Discord_ClientResult, Discord_LobbyHandle,
    Discord_MessageHandleSpan, Discord_Properties, Discord_String, Discord_UInt64Span,
    Discord_UserHandle, Discord_UserMessageSummarySpan, ERROR_TYPE_NONE, STATUS_ONLINE,
    alloc_string, free_bytes, read_string,
};
use super::client::{
    Discord_Client_AcceptActivityInvite, Discord_Client_ClearRichPresence, Discord_Client_Connect,
    Discord_Client_CreateOrJoinLobbyWithMetadata, Discord_Client_DeleteUserMessage,
    Discord_Client_Disconnect, Discord_Client_Drop, Discord_Client_EditUserMessage,
    Discord_Client_EndCall, Discord_Client_GetApplicationId, Discord_Client_GetCall,
    Discord_Client_GetCalls, Discord_Client_GetCurrentUserV2, Discord_Client_GetLobbyHandle,
    Discord_Client_GetLobbyIds, Discord_Client_GetLobbyMessagesWithLimit, Discord_Client_GetStatus,
    Discord_Client_GetUserMessageSummaries, Discord_Client_GetUserMessagesWithLimit,
    Discord_Client_Init, Discord_Client_SendLobbyMessageWithMetadata,
    Discord_Client_SendUserMessage, Discord_Client_SetActivityJoinCallback,
    Discord_Client_SetApplicationId, Discord_Client_SetInputVolume,
    Discord_Client_SetLobbyCreatedCallback, Discord_Client_SetMessageCreatedCallback,
    Discord_Client_SetOutputVolume, Discord_Client_SetSelfDeafAll, Discord_Client_SetSelfMuteAll,
    Discord_Client_SetStatusChangedCallback, Discord_Client_StartCall,
    Discord_Client_UpdateProvisionalAccountDisplayName, Discord_Client_UpdateRichPresence,
    Discord_Client_UpdateToken, Discord_RunCallbacks,
};
use super::handles::{
    Discord_Activity_Details, Discord_Activity_Drop, Discord_Activity_Init, Discord_Activity_Party,
    Discord_Activity_Secrets, Discord_Activity_SetDetails, Discord_Activity_SetParty,
    Discord_Activity_SetSecrets, Discord_Activity_SetState, Discord_Activity_SetType,
    Discord_Activity_State, Discord_Activity_Type, Discord_ActivityAssets_Drop,
    Discord_ActivityAssets_Init, Discord_ActivityAssets_LargeText,
    Discord_ActivityAssets_SetLargeText, Discord_ActivityParty_CurrentSize,
    Discord_ActivityParty_Drop, Discord_ActivityParty_Id, Discord_ActivityParty_Init,
    Discord_ActivityParty_MaxSize, Discord_ActivityParty_SetCurrentSize,
    Discord_ActivityParty_SetId, Discord_ActivityParty_SetMaxSize, Discord_ActivitySecrets_Drop,
    Discord_ActivitySecrets_Init, Discord_ActivitySecrets_Join, Discord_ActivitySecrets_SetJoin,
    Discord_ActivityTimestamps_Drop, Discord_ActivityTimestamps_Init,
    Discord_ActivityTimestamps_SetStart, Discord_ActivityTimestamps_Start, Discord_Call_Drop,
    Discord_Call_GetChannelId, Discord_ClientResult_Drop, Discord_ClientResult_Successful,
    Discord_ClientResult_Type, Discord_LobbyHandle_Drop, Discord_LobbyHandle_Id,
    Discord_LobbyHandle_Metadata, Discord_MessageHandle_Content, Discord_MessageHandle_Id,
    Discord_UserHandle_DisplayName, Discord_UserHandle_Drop, Discord_UserHandle_Id,
    Discord_UserHandle_Status, Discord_UserMessageSummary_UserId,
};
use std::collections::BTreeMap;

use super::state::{decode_wire_message, dm_channel_id, encode_wire_message, social_lobby_id};

fn str_arg(s: &str) -> Discord_String {
    Discord_String {
        ptr: s.as_ptr() as *mut u8,
        size: s.len(),
    }
}

fn take_string(s: Discord_String) -> String {
    let out = read_string(s);
    if !s.ptr.is_null() {
        free_bytes(s.ptr.cast());
    }
    out
}

#[test]
fn alloc_and_read_string_round_trip() {
    let ds = alloc_string("hello social sdk");
    assert_eq!(ds.size, 16);
    let got = take_string(ds);
    assert_eq!(got, "hello social sdk");
}

#[test]
fn wire_message_round_trip() {
    let mut meta = BTreeMap::new();
    meta.insert("k1".into(), "v1".into());
    meta.insert("k2".into(), "v2".into());
    let bytes = encode_wire_message(9001, 42, 123_456, "ready up!", &meta);
    let (channel_id, msg_id, ts, content, decoded_meta) =
        decode_wire_message(&bytes).expect("decode wire message");
    assert_eq!(channel_id, 9001);
    assert_eq!(msg_id, 42);
    assert_eq!(ts, 123_456);
    assert_eq!(content, "ready up!");
    assert_eq!(decoded_meta, meta);
}

#[test]
fn wire_message_truncates_on_utf8_char_boundaries() {
    let content = format!("{}{}", "a".repeat(65_534), "😀");
    let key = format!("{}{}", "k".repeat(255), "é");
    let val = format!("{}{}", "v".repeat(1023), "日");
    let mut meta = BTreeMap::new();
    meta.insert(key, val);

    let bytes = encode_wire_message(1, 2, 3, &content, &meta);
    let (_, _, _, decoded_content, decoded_meta) =
        decode_wire_message(&bytes).expect("decode truncated wire message");

    assert_eq!(decoded_content.len(), 65_534);
    assert!(!decoded_content.contains('\u{FFFD}'));
    assert_eq!(decoded_meta.len(), 1);
    let (dk, dv) = decoded_meta.iter().next().expect("metadata entry");
    assert_eq!(dk.len(), 255);
    assert!(!dk.contains('\u{FFFD}'));
    assert_eq!(dv.len(), 1023);
    assert!(!dv.contains('\u{FFFD}'));
}

#[test]
fn deterministic_ids_are_nonzero_and_symmetric() {
    assert_ne!(social_lobby_id("party-secret"), 0);
    assert_eq!(
        social_lobby_id("party-secret"),
        social_lobby_id("party-secret")
    );
    assert_ne!(
        social_lobby_id("party-secret-a"),
        social_lobby_id("party-secret-b")
    );
    assert_eq!(dm_channel_id(100, 200), dm_channel_id(200, 100));
    assert_ne!(dm_channel_id(100, 200), 0);
}

#[test]
fn activity_handle_getters_and_setters() {
    // SAFETY: Test exercises C ABI handle functions with valid stack-allocated structs.
    unsafe {
        let mut act = Discord_Activity::default();
        Discord_Activity_Init(&mut act);
        Discord_Activity_SetType(&mut act, ACTIVITY_TYPE_PLAYING);
        assert_eq!(Discord_Activity_Type(&mut act), ACTIVITY_TYPE_PLAYING);

        let details = str_arg("In Lobby");
        Discord_Activity_SetDetails(&mut act, &details);
        let mut out_details = Discord_String::default();
        assert!(Discord_Activity_Details(&mut act, &mut out_details));
        assert_eq!(take_string(out_details), "In Lobby");

        let state = str_arg("Waiting for players");
        Discord_Activity_SetState(&mut act, &state);
        let mut out_state = Discord_String::default();
        assert!(Discord_Activity_State(&mut act, &mut out_state));
        assert_eq!(take_string(out_state), "Waiting for players");

        let mut party = Discord_ActivityParty::default();
        Discord_ActivityParty_Init(&mut party);
        Discord_ActivityParty_SetId(&mut party, str_arg("party-1"));
        Discord_ActivityParty_SetCurrentSize(&mut party, 2);
        Discord_ActivityParty_SetMaxSize(&mut party, 4);
        Discord_Activity_SetParty(&mut act, &party);
        Discord_ActivityParty_Drop(&mut party);

        let mut out_party = Discord_ActivityParty::default();
        assert!(Discord_Activity_Party(&mut act, &mut out_party));
        let mut pid = Discord_String::default();
        Discord_ActivityParty_Id(&mut out_party, &mut pid);
        assert_eq!(take_string(pid), "party-1");
        assert_eq!(Discord_ActivityParty_CurrentSize(&mut out_party), 2);
        assert_eq!(Discord_ActivityParty_MaxSize(&mut out_party), 4);
        Discord_ActivityParty_Drop(&mut out_party);

        let mut secrets = Discord_ActivitySecrets::default();
        Discord_ActivitySecrets_Init(&mut secrets);
        Discord_ActivitySecrets_SetJoin(&mut secrets, str_arg("join-xyz"));
        Discord_Activity_SetSecrets(&mut act, &secrets);
        Discord_ActivitySecrets_Drop(&mut secrets);

        let mut out_secrets = Discord_ActivitySecrets::default();
        assert!(Discord_Activity_Secrets(&mut act, &mut out_secrets));
        let mut join = Discord_String::default();
        Discord_ActivitySecrets_Join(&mut out_secrets, &mut join);
        assert_eq!(take_string(join), "join-xyz");
        Discord_ActivitySecrets_Drop(&mut out_secrets);

        let mut assets = Discord_ActivityAssets::default();
        Discord_ActivityAssets_Init(&mut assets);
        let lt = str_arg("Arena");
        Discord_ActivityAssets_SetLargeText(&mut assets, &lt);
        let mut out_lt = Discord_String::default();
        assert!(Discord_ActivityAssets_LargeText(&mut assets, &mut out_lt));
        assert_eq!(take_string(out_lt), "Arena");
        Discord_ActivityAssets_Drop(&mut assets);

        let mut ts = Discord_ActivityTimestamps::default();
        Discord_ActivityTimestamps_Init(&mut ts);
        Discord_ActivityTimestamps_SetStart(&mut ts, 123_456);
        assert_eq!(Discord_ActivityTimestamps_Start(&mut ts), 123_456);
        Discord_ActivityTimestamps_Drop(&mut ts);

        Discord_Activity_Drop(&mut act);
    }
}

#[test]
fn client_connect_presence_lobbies_messages_and_calls() {
    let _g = crate::test_guard();
    static STATUS_SEEN: AtomicI32 = AtomicI32::new(-1);
    static LOBBY_CREATED_ID: AtomicU64 = AtomicU64::new(0);
    static JOIN_SEEN: AtomicBool = AtomicBool::new(false);
    static MSG_CREATED_ID: AtomicU64 = AtomicU64::new(0);
    static RESULT_OK: AtomicBool = AtomicBool::new(false);

    extern "C" fn on_status(status: i32, _err: i32, _err_detail: i32, _ud: *mut c_void) {
        STATUS_SEEN.store(status, Ordering::SeqCst);
    }
    extern "C" fn on_lobby_created(lobby_id: u64, _ud: *mut c_void) {
        LOBBY_CREATED_ID.store(lobby_id, Ordering::SeqCst);
    }
    extern "C" fn on_join(_secret: Discord_String, _ud: *mut c_void) {
        JOIN_SEEN.store(true, Ordering::SeqCst);
    }
    extern "C" fn on_msg_created(msg_id: u64, _ud: *mut c_void) {
        MSG_CREATED_ID.store(msg_id, Ordering::SeqCst);
    }
    extern "C" fn on_result(res: *mut Discord_ClientResult, _ud: *mut c_void) {
        // SAFETY: Callback receives a valid `Discord_ClientResult*` from the implementation.
        unsafe {
            if Discord_ClientResult_Successful(res)
                && Discord_ClientResult_Type(res) == ERROR_TYPE_NONE
            {
                RESULT_OK.store(true, Ordering::SeqCst);
            }
        }
    }
    extern "C" fn on_lobby_cb(res: *mut Discord_ClientResult, lobby_id: u64, _ud: *mut c_void) {
        // SAFETY: Callback receives a valid `Discord_ClientResult*` from the implementation.
        unsafe {
            if Discord_ClientResult_Successful(res) {
                LOBBY_CREATED_ID.store(lobby_id, Ordering::SeqCst);
            }
        }
    }
    extern "C" fn on_send_msg(res: *mut Discord_ClientResult, msg_id: u64, _ud: *mut c_void) {
        // SAFETY: Callback receives a valid `Discord_ClientResult*` from the implementation.
        unsafe {
            if Discord_ClientResult_Successful(res) {
                MSG_CREATED_ID.store(msg_id, Ordering::SeqCst);
            }
        }
    }
    extern "C" fn on_get_msgs(
        res: *mut Discord_ClientResult,
        msgs: Discord_MessageHandleSpan,
        ud: *mut c_void,
    ) {
        // SAFETY: Callback receives valid result, message span, and `AtomicU64` user data pointers.
        unsafe {
            if Discord_ClientResult_Successful(res) {
                let count = ud.cast::<AtomicU64>();
                if !count.is_null() {
                    (*count).store(msgs.size as u64, Ordering::SeqCst);
                }
            }
            for i in 0..msgs.size {
                let h = msgs.ptr.add(i);
                let mut content = Discord_String::default();
                Discord_MessageHandle_Content(h, &mut content);
                let _ = take_string(content);
                let _ = Discord_MessageHandle_Id(h);
            }
        }
    }
    extern "C" fn on_get_summaries(
        res: *mut Discord_ClientResult,
        summaries: Discord_UserMessageSummarySpan,
        ud: *mut c_void,
    ) {
        // SAFETY: Callback receives valid result, summary span, and `AtomicU64` user data pointers.
        unsafe {
            if Discord_ClientResult_Successful(res) {
                let count = ud.cast::<AtomicU64>();
                if !count.is_null() {
                    (*count).store(summaries.size as u64, Ordering::SeqCst);
                }
            }
            for i in 0..summaries.size {
                let s = summaries.ptr.add(i);
                let _ = Discord_UserMessageSummary_UserId(s);
            }
        }
    }

    STATUS_SEEN.store(-1, Ordering::SeqCst);
    LOBBY_CREATED_ID.store(0, Ordering::SeqCst);
    JOIN_SEEN.store(false, Ordering::SeqCst);
    MSG_CREATED_ID.store(0, Ordering::SeqCst);
    RESULT_OK.store(false, Ordering::SeqCst);

    // SAFETY: Test exercises C ABI client lifecycle, lobbies, messaging, and calls with valid local pointers.
    unsafe {
        let mut client = Discord_Client::default();
        Discord_Client_Init(&mut client);
        Discord_Client_SetApplicationId(&mut client, 1_234_567_890);
        assert_eq!(Discord_Client_GetApplicationId(&mut client), 1_234_567_890);

        Discord_Client_SetStatusChangedCallback(
            &mut client,
            Some(on_status),
            None,
            std::ptr::null_mut(),
        );
        Discord_Client_SetLobbyCreatedCallback(
            &mut client,
            Some(on_lobby_created),
            None,
            std::ptr::null_mut(),
        );
        Discord_Client_SetActivityJoinCallback(
            &mut client,
            Some(on_join),
            None,
            std::ptr::null_mut(),
        );
        Discord_Client_SetMessageCreatedCallback(
            &mut client,
            Some(on_msg_created),
            None,
            std::ptr::null_mut(),
        );
        assert!(super::takes_joins());

        Discord_Client_UpdateToken(
            &mut client,
            AUTH_TOKEN_BEARER,
            str_arg("fake-token"),
            Some(on_result),
            None,
            std::ptr::null_mut(),
        );
        Discord_Client_Connect(&mut client);
        Discord_RunCallbacks();
        assert!(RESULT_OK.load(Ordering::SeqCst));
        assert_eq!(Discord_Client_GetStatus(&mut client), CLIENT_STATUS_READY);
        assert_eq!(STATUS_SEEN.load(Ordering::SeqCst), CLIENT_STATUS_READY);

        // Provisional display name updates current user handle.
        RESULT_OK.store(false, Ordering::SeqCst);
        Discord_Client_UpdateProvisionalAccountDisplayName(
            &mut client,
            str_arg("GuestPlayer"),
            Some(on_result),
            None,
            std::ptr::null_mut(),
        );
        Discord_RunCallbacks();
        assert!(RESULT_OK.load(Ordering::SeqCst));

        let mut me = Discord_UserHandle::default();
        assert!(Discord_Client_GetCurrentUserV2(&mut client, &mut me));
        assert_ne!(Discord_UserHandle_Id(&mut me), 0);
        assert_eq!(Discord_UserHandle_Status(&mut me), STATUS_ONLINE);
        let mut dn = Discord_String::default();
        Discord_UserHandle_DisplayName(&mut me, &mut dn);
        assert_eq!(take_string(dn), "GuestPlayer");
        Discord_UserHandle_Drop(&mut me);

        // Rich presence exposes join secret to PeerParty's invite carrier.
        let mut act = Discord_Activity::default();
        Discord_Activity_Init(&mut act);
        let mut sec = Discord_ActivitySecrets::default();
        Discord_ActivitySecrets_Init(&mut sec);
        Discord_ActivitySecrets_SetJoin(&mut sec, str_arg("social-join-secret"));
        Discord_Activity_SetSecrets(&mut act, &sec);
        Discord_ActivitySecrets_Drop(&mut sec);

        RESULT_OK.store(false, Ordering::SeqCst);
        Discord_Client_UpdateRichPresence(
            &mut client,
            &mut act,
            Some(on_result),
            None,
            std::ptr::null_mut(),
        );
        Discord_Activity_Drop(&mut act);
        Discord_RunCallbacks();
        assert!(RESULT_OK.load(Ordering::SeqCst));
        assert_eq!(super::my_connect().as_deref(), Some("social-join-secret"));

        // Accepting an activity invite fires the activity join callback.
        let mut inv = Discord_ActivityInvite::default();
        super::handles::Discord_ActivityInvite_Init(&mut inv);
        super::handles::Discord_ActivityInvite_SetType(&mut inv, ACTIVITY_ACTION_JOIN);
        super::handles::Discord_ActivityInvite_SetPartyId(&mut inv, str_arg("party-42"));
        super::handles::Discord_ActivityInvite_SetSessionId(
            &mut inv,
            str_arg("social-join-secret"),
        );
        unsafe extern "C" fn on_accept(
            res: *mut Discord_ClientResult,
            _join_secret: Discord_String,
            _ud: *mut c_void,
        ) {
            // SAFETY: Callback receives a valid `Discord_ClientResult*` from the implementation.
            if unsafe { Discord_ClientResult_Successful(res) } {
                RESULT_OK.store(true, Ordering::SeqCst);
            }
        }
        Discord_Client_AcceptActivityInvite(
            &mut client,
            &mut inv,
            Some(on_accept),
            None,
            std::ptr::null_mut(),
        );
        super::handles::Discord_ActivityInvite_Drop(&mut inv);
        Discord_RunCallbacks();
        assert!(JOIN_SEEN.load(Ordering::SeqCst));

        Discord_Client_ClearRichPresence(&mut client);
        assert_eq!(super::my_connect(), None);

        // Lobby creation with metadata.
        let mut k = str_arg("map");
        let mut v = str_arg("arena");
        let meta = Discord_Properties {
            size: 1,
            keys: &mut k,
            values: &mut v,
        };
        let empty = Discord_Properties::default();
        Discord_Client_CreateOrJoinLobbyWithMetadata(
            &mut client,
            str_arg("lobby-secret-1"),
            meta,
            empty,
            Some(on_lobby_cb),
            None,
            std::ptr::null_mut(),
        );
        Discord_RunCallbacks();
        let lid = LOBBY_CREATED_ID.load(Ordering::SeqCst);
        assert_ne!(lid, 0);

        let mut ids = Discord_UInt64Span::default();
        Discord_Client_GetLobbyIds(&mut client, &mut ids);
        assert_eq!(ids.size, 1);
        assert_eq!(*ids.ptr, lid);
        free_bytes(ids.ptr.cast());

        let mut lh = Discord_LobbyHandle::default();
        assert!(Discord_Client_GetLobbyHandle(&mut client, lid, &mut lh));
        assert_eq!(Discord_LobbyHandle_Id(&mut lh), lid);
        let mut lmeta = Discord_Properties::default();
        Discord_LobbyHandle_Metadata(&mut lh, &mut lmeta);
        assert_eq!(lmeta.size, 1);
        assert_eq!(take_string(*lmeta.keys), "map");
        assert_eq!(take_string(*lmeta.values), "arena");
        free_bytes(lmeta.keys.cast());
        free_bytes(lmeta.values.cast());
        Discord_LobbyHandle_Drop(&mut lh);

        // Lobby messaging + retrieval.
        Discord_Client_SendLobbyMessageWithMetadata(
            &mut client,
            lid,
            str_arg("hello lobby"),
            empty,
            Some(on_send_msg),
            None,
            std::ptr::null_mut(),
        );
        Discord_RunCallbacks();
        assert_ne!(MSG_CREATED_ID.load(Ordering::SeqCst), 0);

        let lobby_msg_count = AtomicU64::new(0);
        Discord_Client_GetLobbyMessagesWithLimit(
            &mut client,
            lid,
            10,
            Some(on_get_msgs),
            None,
            (&lobby_msg_count as *const AtomicU64).cast_mut().cast(),
        );
        Discord_RunCallbacks();
        assert_eq!(lobby_msg_count.load(Ordering::SeqCst), 1);

        // Direct messaging + edit + summary + delete.
        let peer_uid = 999_888_777u64;
        Discord_Client_SendUserMessage(
            &mut client,
            peer_uid,
            str_arg("hey friend"),
            Some(on_send_msg),
            None,
            std::ptr::null_mut(),
        );
        Discord_RunCallbacks();
        let dm_id = MSG_CREATED_ID.load(Ordering::SeqCst);
        assert_ne!(dm_id, 0);

        Discord_Client_EditUserMessage(
            &mut client,
            peer_uid,
            dm_id,
            str_arg("hey friend (edited)"),
            Some(on_result),
            None,
            std::ptr::null_mut(),
        );
        Discord_RunCallbacks();

        let dm_count = AtomicU64::new(0);
        Discord_Client_GetUserMessagesWithLimit(
            &mut client,
            peer_uid,
            10,
            Some(on_get_msgs),
            None,
            (&dm_count as *const AtomicU64).cast_mut().cast(),
        );
        let summary_count = AtomicU64::new(0);
        Discord_Client_GetUserMessageSummaries(
            &mut client,
            Some(on_get_summaries),
            None,
            (&summary_count as *const AtomicU64).cast_mut().cast(),
        );
        Discord_RunCallbacks();
        assert_eq!(dm_count.load(Ordering::SeqCst), 1);
        assert_eq!(summary_count.load(Ordering::SeqCst), 1);

        Discord_Client_DeleteUserMessage(
            &mut client,
            peer_uid,
            dm_id,
            Some(on_result),
            None,
            std::ptr::null_mut(),
        );
        Discord_RunCallbacks();

        // Voice / calls.
        Discord_Client_SetSelfMuteAll(&mut client, true);
        Discord_Client_SetSelfDeafAll(&mut client, false);
        Discord_Client_SetInputVolume(&mut client, 80.0);
        Discord_Client_SetOutputVolume(&mut client, 90.0);

        let mut call = Discord_Call::default();
        assert!(Discord_Client_StartCall(&mut client, lid, &mut call));
        assert_eq!(Discord_Call_GetChannelId(&mut call), lid);
        Discord_Call_Drop(&mut call);

        let mut got_call = Discord_Call::default();
        assert!(Discord_Client_GetCall(&mut client, lid, &mut got_call));
        Discord_Call_Drop(&mut got_call);

        let mut calls = Discord_CallSpan::default();
        Discord_Client_GetCalls(&mut client, &mut calls);
        assert_eq!(calls.size, 1);
        let mut c0 = *calls.ptr;
        Discord_Call_Drop(&mut c0);
        free_bytes(calls.ptr.cast());

        Discord_Client_EndCall(
            &mut client,
            lid,
            Some(on_end_call),
            None,
            std::ptr::null_mut(),
        );
        Discord_RunCallbacks();

        // Disconnect + Drop.
        Discord_Client_Disconnect(&mut client);
        assert_eq!(
            Discord_Client_GetStatus(&mut client),
            CLIENT_STATUS_DISCONNECTED
        );
        Discord_Client_Drop(&mut client);
    }

    extern "C" fn on_end_call(_ud: *mut c_void) {}
}

#[test]
fn callback_client_result_survives_shallow_copy_and_deferred_drop() {
    static SAVED_OPAQUE: AtomicU64 = AtomicU64::new(0);

    unsafe extern "C" fn on_result(
        res: *mut Discord_ClientResult,
        _lobby_id: u64,
        _ud: *mut c_void,
    ) {
        // Simulate a managed binding that shallow-copies `{ opaque }` without nulling `*res`.
        // SAFETY: Callback receives a valid `Discord_ClientResult*`.
        let copy = unsafe { *res };
        SAVED_OPAQUE.store(copy.opaque as usize as u64, Ordering::SeqCst);
    }

    SAVED_OPAQUE.store(0, Ordering::SeqCst);
    // SAFETY: Test exercises null-client error result and deferred drop.
    unsafe {
        Discord_Client_CreateOrJoinLobbyWithMetadata(
            std::ptr::null_mut(),
            str_arg("shallow-copy-secret"),
            Discord_Properties::default(),
            Discord_Properties::default(),
            Some(on_result),
            None,
            std::ptr::null_mut(),
        );

        let opaque = SAVED_OPAQUE.load(Ordering::SeqCst) as usize as *mut c_void;
        assert!(
            !opaque.is_null(),
            "callback should receive live ClientResult"
        );
        let mut copy = Discord_ClientResult { opaque };
        assert!(!Discord_ClientResult_Successful(&mut copy));
        assert_eq!(
            Discord_ClientResult_Type(&mut copy),
            super::abi::ERROR_TYPE_CLIENT_NOT_READY
        );
        Discord_ClientResult_Drop(&mut copy);
        assert!(copy.opaque.is_null());
    }
}

#[test]
fn double_dropping_same_handle_pointer_is_noop() {
    // SAFETY: Testing idempotent drop guard on duplicated opaque handle pointer.
    unsafe {
        let mut a = Discord_ClientResult {
            opaque: super::handles::box_opaque(super::state::ClientResultData::ok()),
        };
        let mut b = Discord_ClientResult { opaque: a.opaque };
        Discord_ClientResult_Drop(&mut a);
        assert!(a.opaque.is_null());
        Discord_ClientResult_Drop(&mut b);
        assert!(b.opaque.is_null());
    }
}

#[test]
fn drop_opaque_rejects_mismatched_type_without_freeing_live_handle() {
    // SAFETY: Testing `TypeId` guard in `drop_opaque` with a mismatched then matching handle type.
    unsafe {
        let mut wrong = Discord_ClientResult {
            opaque: super::handles::box_opaque(super::state::ActivityData::default()),
        };
        let orig = wrong.opaque;
        // Dropping with the wrong type must not remove or free the live allocation.
        Discord_ClientResult_Drop(&mut wrong);
        assert!(wrong.opaque.is_null());

        let mut right = Discord_Activity { opaque: orig };
        Discord_Activity_Drop(&mut right);
        assert!(right.opaque.is_null());
    }
}

#[test]
fn persistent_callback_lifetime_and_reentrant_free() {
    let _g = crate::test_guard();
    struct Ctx {
        client: *mut Discord_Client,
        called: AtomicBool,
        freed: AtomicBool,
        status_during_free: AtomicI32,
    }

    unsafe extern "C" fn on_status(status: i32, _err: i32, _detail: i32, ud: *mut c_void) {
        // SAFETY: `ud` points to the live `Box<Ctx>` for the duration of the callback.
        let ctx = unsafe { &*(ud.cast::<Ctx>()) };
        assert!(
            !ctx.freed.load(Ordering::SeqCst),
            "userData must remain alive until queued persistent callback runs"
        );
        assert_eq!(status, CLIENT_STATUS_READY);
        ctx.called.store(true, Ordering::SeqCst);
    }

    unsafe extern "C" fn free_ctx(ud: *mut c_void) {
        // SAFETY: `ud` points to the live `Box<Ctx>` which outlives `Discord_RunCallbacks`.
        let ctx = unsafe { &*(ud.cast::<Ctx>()) };
        // Re-enter Discord_Client_* during userDataFree to verify lock_social is not held.
        // SAFETY: `ctx.client` points to the initialized stack `Discord_Client`.
        let st = unsafe { Discord_Client_GetStatus(ctx.client) };
        ctx.status_during_free.store(st, Ordering::SeqCst);
        ctx.freed.store(true, Ordering::SeqCst);
    }

    let mut client = Discord_Client::default();
    let mut ctx = Box::new(Ctx {
        client: std::ptr::null_mut(),
        called: AtomicBool::new(false),
        freed: AtomicBool::new(false),
        status_during_free: AtomicI32::new(-1),
    });

    // SAFETY: Test initializes a local client, registers/replaces a callback, runs callbacks, and drops.
    unsafe {
        Discord_Client_Init(&mut client);
        ctx.client = &mut client;

        // Verify Discord_Client_SetVoiceLogDir has void return type per cdiscord.h.
        let set_voice_log_dir: unsafe extern "C" fn(*mut Discord_Client, Discord_String, i32) =
            super::client::Discord_Client_SetVoiceLogDir;
        set_voice_log_dir(&mut client, Discord_String::default(), 0);

        Discord_Client_SetStatusChangedCallback(
            &mut client,
            Some(on_status),
            Some(free_ctx),
            (&mut *ctx as *mut Ctx).cast(),
        );
        Discord_Client_Connect(&mut client);

        // Overwrite the callback before Discord_RunCallbacks drains the queued Ready event.
        Discord_Client_SetStatusChangedCallback(&mut client, None, None, std::ptr::null_mut());
        assert!(
            !ctx.freed.load(Ordering::SeqCst),
            "userDataFree must wait for queued invocation to finish"
        );

        Discord_RunCallbacks();
        assert!(ctx.called.load(Ordering::SeqCst));
        assert!(ctx.freed.load(Ordering::SeqCst));
        assert_eq!(
            ctx.status_during_free.load(Ordering::SeqCst),
            CLIENT_STATUS_READY
        );

        Discord_Client_Drop(&mut client);
    }
}

#[test]
fn resolve_maps_client_handles_and_rejects_unknown() {
    assert!(super::resolve("Discord_Client_Init").is_some_and(|addr| addr != 0));
    assert!(super::resolve("Discord_RunCallbacks").is_some_and(|addr| addr != 0));
    assert!(super::resolve("Discord_UserHandle_DisplayName").is_some_and(|addr| addr != 0));
    assert!(super::resolve("Discord_VoiceStateHandle_SelfMute").is_some_and(|addr| addr != 0));
    assert_eq!(super::resolve("Discord_NonExistent_Export"), None);
}

#[test]
fn pump_wake_immediate_on_notify() {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    let wake = Arc::new(super::state::PumpWake::new());
    let running = Arc::new(AtomicBool::new(true));
    let seen = wake.current();

    let w = Arc::clone(&wake);
    let notifier = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(1));
        w.notify();
    });

    let start = Instant::now();
    let (next, timed_out) = wake.wait(seen, &running, Duration::from_millis(250));
    let elapsed = start.elapsed();
    let _ = notifier.join();

    assert!(!timed_out);
    assert_ne!(next, seen);
    assert!(
        elapsed < Duration::from_millis(100),
        "expected immediate notify wakeup, took {elapsed:?}"
    );
}

#[test]
fn pump_wake_immediate_on_stop_without_lost_wakeup() {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    let wake = Arc::new(super::state::PumpWake::new());
    let running = Arc::new(AtomicBool::new(true));
    let seen = wake.current();

    let w = Arc::clone(&wake);
    let r = Arc::clone(&running);
    let stopper = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(1));
        r.store(false, Ordering::Release);
        w.notify();
    });

    let start = Instant::now();
    let (_next, timed_out) = wake.wait(seen, &running, Duration::from_millis(250));
    let elapsed = start.elapsed();
    let _ = stopper.join();

    assert!(!timed_out);
    assert!(!running.load(Ordering::Acquire));
    assert!(
        elapsed < Duration::from_millis(100),
        "expected immediate stop wakeup, took {elapsed:?}"
    );

    // Pre-signaled notify before wait returns immediately (no lost wakeup).
    running.store(true, Ordering::Release);
    let pre_seen = wake.current();
    wake.notify();
    let pre_start = Instant::now();
    let (after_pre, pre_timed_out) = wake.wait(pre_seen, &running, Duration::from_millis(250));
    assert!(!pre_timed_out);
    assert_ne!(after_pre, pre_seen);
    assert!(pre_start.elapsed() < Duration::from_millis(50));
}

#[test]
fn pump_wake_respects_16ms_timeout_fallback() {
    use std::time::{Duration, Instant};

    let wake = super::state::PumpWake::new();
    let running = AtomicBool::new(true);
    let seen = wake.current();

    let start = Instant::now();
    let (next, timed_out) = wake.wait(seen, &running, super::state::FREE_THREADED_POLL_INTERVAL);
    let elapsed = start.elapsed();

    assert!(timed_out);
    assert_eq!(next, seen);
    assert!(
        elapsed >= Duration::from_millis(10),
        "expected bounded ~16ms fallback wait, returned after {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_millis(150),
        "timeout fallback took too long: {elapsed:?}"
    );
}

#[test]
fn revoke_token_clears_is_authenticated() {
    let _g = crate::test_guard();
    let mut client = Discord_Client::default();
    // SAFETY: Test exercises C ABI client lifecycle on a valid stack-allocated `Discord_Client`.
    unsafe {
        Discord_Client_Init(&mut client);
        assert!(!super::client::Discord_Client_IsAuthenticated(&mut client));

        Discord_Client_Connect(&mut client);
        assert_eq!(Discord_Client_GetStatus(&mut client), CLIENT_STATUS_READY);
        assert!(super::client::Discord_Client_IsAuthenticated(&mut client));

        super::client::Discord_Client_RevokeToken(
            &mut client,
            0,
            Discord_String::default(),
            None,
            None,
            std::ptr::null_mut(),
        );
        assert!(!super::client::Discord_Client_IsAuthenticated(&mut client));

        Discord_Client_UpdateToken(
            &mut client,
            AUTH_TOKEN_BEARER,
            str_arg("new-token"),
            None,
            None,
            std::ptr::null_mut(),
        );
        assert!(super::client::Discord_Client_IsAuthenticated(&mut client));

        Discord_RunCallbacks();
        Discord_Client_Drop(&mut client);
    }
}

#[test]
fn get_channel_handle_ignores_left_lobby_messages() {
    let _g = crate::test_guard();
    let mut client = Discord_Client::default();
    // SAFETY: Test exercises C ABI client lifecycle on a valid stack-allocated `Discord_Client`.
    unsafe {
        Discord_Client_Init(&mut client);
        let state = super::client::client_state(&mut client).expect("client state");
        {
            let mut st = super::state::lock_social(&state, "discord.social.test");
            st.messages.push_back(super::state::MessageData {
                id: 1,
                channel_id: 77,
                lobby_id: Some(77),
                author_id: 10,
                recipient_id: 20,
                application_id: None,
                content: "from left lobby".into(),
                metadata: BTreeMap::new(),
                sent_timestamp: 1,
                edited_timestamp: 0,
                sent_from_game: true,
                author: None,
                recipient: None,
                lobby: None,
            });
            st.messages.push_back(super::state::MessageData {
                id: 2,
                channel_id: 88,
                lobby_id: None,
                author_id: 10,
                recipient_id: 20,
                application_id: None,
                content: "direct message".into(),
                metadata: BTreeMap::new(),
                sent_timestamp: 2,
                edited_timestamp: 0,
                sent_from_game: true,
                author: None,
                recipient: None,
                lobby: None,
            });
        }

        let mut ch = super::abi::Discord_ChannelHandle::default();
        assert!(!super::client::Discord_Client_GetChannelHandle(
            &mut client,
            77,
            &mut ch
        ));
        assert!(super::client::Discord_Client_GetChannelHandle(
            &mut client,
            88,
            &mut ch
        ));
        assert_eq!(super::handles::Discord_ChannelHandle_Id(&mut ch), 88);
        assert_eq!(
            super::handles::Discord_ChannelHandle_Type(&mut ch),
            super::abi::CHANNEL_TYPE_DM
        );
        super::handles::Discord_ChannelHandle_Drop(&mut ch);
        Discord_Client_Drop(&mut client);
    }
}

#[test]
fn social_chan_request_accepts_only_social_sdk_sockets() {
    let _g = crate::test_guard();
    let mut st = super::state::SocialState::new();
    let mut pending_meta_updates = Vec::new();
    let mut pending_evicted_lan = Vec::new();
    let mut pending_accept = Vec::new();
    let peer = peerparty_core::PeerId([7; 16]);
    for sock in [
        super::state::SOCK_SOCIAL_LOBBY_MSG,
        super::state::SOCK_SOCIAL_DM,
        crate::discord::state::SOCK_NET,
        "foreign.socket",
    ] {
        super::client::handle_lan_event(
            &mut st,
            peerparty_core::Event::ChanRequest {
                peer,
                socket: sock.to_string(),
            },
            &mut pending_meta_updates,
            &mut pending_evicted_lan,
            &mut pending_accept,
        );
    }
    assert_eq!(
        pending_accept,
        vec![
            (peer, super::state::SOCK_SOCIAL_LOBBY_MSG.to_string()),
            (peer, super::state::SOCK_SOCIAL_DM.to_string()),
        ]
    );
    assert!(pending_meta_updates.is_empty());
    assert!(pending_evicted_lan.is_empty());
}

#[test]
fn get_lobby_handle_returns_false_for_null_out() {
    let _g = crate::test_guard();
    let mut client = Discord_Client::default();
    // SAFETY: Test exercises C ABI client lifecycle on a valid stack-allocated `Discord_Client`.
    unsafe {
        Discord_Client_Init(&mut client);
        let state = super::client::client_state(&mut client).expect("client state");
        {
            let mut st = super::state::lock_social(&state, "discord.social.test");
            let mut evicted = Vec::new();
            st.create_local_lobby(
                "secret-null-out".into(),
                42,
                BTreeMap::new(),
                BTreeMap::new(),
                &mut evicted,
            );
        }
        assert!(!super::client::Discord_Client_GetLobbyHandle(
            &mut client,
            42,
            std::ptr::null_mut(),
        ));
        Discord_Client_Drop(&mut client);
    }
}
