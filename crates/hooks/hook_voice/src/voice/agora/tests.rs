use peerparty_core::PeerId;
use peerparty_hook_rt::util::json::Json;

use super::api::{handle_call, normalize_api_name};
use super::state::{
    AgoraState, SpatialState, account_uid, decode_hello, decode_mute_audio, decode_stream_msg,
    encode_hello, encode_mute_audio, encode_stream_msg, events, peer_uid,
};

#[test]
fn normalize_strips_seven_hex_overload_hash() {
    assert_eq!(
        normalize_api_name("RtcEngine_joinChannel_cdbb747"),
        "RtcEngine_joinChannel"
    );
    assert_eq!(
        normalize_api_name("RtcEngine_leaveChannel"),
        "RtcEngine_leaveChannel"
    );
    assert_eq!(
        normalize_api_name("LocalSpatialAudioEngine_updateRemotePositionEx_f0252d9"),
        "LocalSpatialAudioEngine_updateRemotePositionEx"
    );
    assert_eq!(
        normalize_api_name("RtcEngine_not_hex_zzzzzzz"),
        "RtcEngine_not_hex_zzzzzzz"
    );
}

#[test]
fn wire_codecs_round_trip() {
    let hello = encode_hello(42, "player-one");
    assert_eq!(decode_hello(&hello), Some((42, "player-one".to_string())));

    let mute = encode_mute_audio(99, true);
    assert_eq!(decode_mute_audio(&mute), Some((99, true)));

    let msg = encode_stream_msg(3, 123456, b"hello agora");
    let (sid, ts, body) = decode_stream_msg(&msg).expect("valid stream msg");
    assert_eq!(sid, 3);
    assert_eq!(ts, 123456);
    assert_eq!(body, b"hello agora");
}

#[test]
fn uid_derivation_is_deterministic_and_nonzero() {
    let p = PeerId([0u8; 16]);
    assert_ne!(peer_uid(p), 0);
    assert_eq!(peer_uid(p), peer_uid(p));
    assert_ne!(account_uid("alice"), 0);
    assert_eq!(account_uid("alice"), account_uid("alice"));
    assert_ne!(account_uid("alice"), account_uid("bob"));
}

#[test]
fn spatial_audio_gain_and_pan() {
    let sp = SpatialState {
        recv_range: 100.0,
        distance_unit: 1.0,
        ..Default::default()
    };

    // Directly to the right at half range with full attenuation.
    let (gain, pan) = sp.compute_gain_pan([50.0, 0.0, 0.0], 1.0);
    assert!((gain - 0.5).abs() < 1e-4);
    assert!((pan - 1.0).abs() < 1e-4);

    // Directly to the left at quarter range.
    let (gain_l, pan_l) = sp.compute_gain_pan([-25.0, 0.0, 0.0], 1.0);
    assert!((gain_l - 0.75).abs() < 1e-4);
    assert!((pan_l + 1.0).abs() < 1e-4);

    // Beyond range -> silent.
    let (gain_far, _) = sp.compute_gain_pan([150.0, 0.0, 0.0], 0.5);
    assert_eq!(gain_far, 0.0);
}

#[test]
fn call_iris_api_lifecycle_and_events() {
    let mut st = AgoraState::default();

    let (rc, res, _) = handle_call(&mut st, 0x1234, "RtcEngine_getNativeHandle", "{}", &[], &[]);
    assert_eq!(rc, 0);
    assert_eq!(
        Json::parse(&res).expect("json").get_u64("result"),
        Some(0x1234)
    );

    let (rc, _, _) = handle_call(
        &mut st,
        0x1234,
        "RtcEngine_initialize_0320339",
        r#"{"context":{"appId":"test-app","channelProfile":1}}"#,
        &[],
        &[],
    );
    assert_eq!(rc, 0);
    assert!(st.initialized);
    assert_eq!(st.channel_profile, 1);

    let (rc, _, evs) = handle_call(
        &mut st,
        0x1234,
        "RtcEngine_joinChannel_cdbb747",
        r#"{"token":"","channelId":"lobby-1","uid":77,"options":{"publishMicrophoneTrack":true,"autoSubscribeAudio":true}}"#,
        &[],
        &[],
    );
    assert_eq!(rc, 0);
    assert!(st.channels.contains_key("lobby-1"));
    assert!(
        evs.iter()
            .any(|e| e.name == events::ON_JOIN_CHANNEL_SUCCESS)
    );
    assert!(
        evs.iter()
            .any(|e| e.name == events::ON_CONNECTION_STATE_CHANGED)
    );

    let (rc, res, _) = handle_call(
        &mut st,
        0x1234,
        "RtcEngine_getConnectionState",
        "{}",
        &[],
        &[],
    );
    assert_eq!(rc, 0);
    assert_eq!(
        Json::parse(&res).expect("json").get("result").as_i64(),
        Some(3)
    );

    let (rc, res, _) = handle_call(
        &mut st,
        0x1234,
        "RtcEngine_createDataStream_5862815",
        r#"{"config":{"ordered":true,"syncWithAudio":false}}"#,
        &[],
        &[],
    );
    assert_eq!(rc, 0);
    assert_eq!(
        Json::parse(&res).expect("json").get("streamId").as_i64(),
        Some(1)
    );

    let (rc, _, evs) = handle_call(&mut st, 0x1234, "RtcEngine_leaveChannel", "{}", &[], &[]);
    assert_eq!(rc, 0);
    assert!(st.channels.is_empty());
    assert!(evs.iter().any(|e| e.name == events::ON_LEAVE_CHANNEL));

    let (rc, _, _) = handle_call(&mut st, 0x1234, "RtcEngine_release", "{}", &[], &[]);
    assert_eq!(rc, 0);
    assert!(!st.initialized);
}

#[test]
fn shared_event_handler_callback_survives_single_unregister() {
    use super::state::IrisRtcCEventParam;

    unsafe extern "C" fn shared_cb(_param: *const IrisRtcCEventParam) {}

    let mut st = AgoraState::default();
    st.event_handler_handles.insert(1, shared_cb);
    st.event_handler_handles.insert(2, shared_cb);

    let h1 = std::ptr::without_provenance_mut::<std::ffi::c_void>(1);
    let h2 = std::ptr::without_provenance_mut::<std::ffi::c_void>(2);
    handle_call(
        &mut st,
        0x1234,
        "RtcEngine_registerEventHandler",
        "{}",
        &[h1],
        &[],
    );
    handle_call(
        &mut st,
        0x1234,
        "RtcEngine_registerEventHandler",
        "{}",
        &[h2],
        &[],
    );
    assert_eq!(st.active_callbacks().len(), 1);

    handle_call(
        &mut st,
        0x1234,
        "RtcEngine_unregisterEventHandler",
        "{}",
        &[h1],
        &[],
    );
    assert_eq!(st.active_callbacks().len(), 1);

    handle_call(
        &mut st,
        0x1234,
        "RtcEngine_unregisterEventHandler",
        "{}",
        &[h2],
        &[],
    );
    assert!(st.active_callbacks().is_empty());
}

#[cfg(target_arch = "x86_64")]
#[test]
fn iris_exports_resolve_and_struct_sizes_match_abi() {
    use super::iris::{IrisAudioFrame, IrisRtcCApiParam, IrisSpatialAudioZone, resolve};
    use super::state::IrisRtcCEventParam;

    assert!(resolve("CreateIrisApiEngine").is_some());
    assert!(resolve("CallIrisApi").is_some());
    assert!(resolve("ILocalSpatialAudioEngine_UpdateRemotePositionEx").is_some());
    assert!(resolve("IMediaEngine_PushAudioFrame").is_some());
    assert!(resolve("NonExistentExport").is_none());
    assert_eq!(
        std::mem::size_of::<IrisRtcCApiParam>(),
        std::mem::size_of::<IrisRtcCEventParam>()
    );
    assert_eq!(std::mem::size_of::<IrisSpatialAudioZone>(), 68);
    assert!(std::mem::size_of::<IrisAudioFrame>() >= 56);
}
