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

    let (rc, res, _, _) = handle_call(&mut st, 0x1234, "RtcEngine_getNativeHandle", "{}", &[], &[]);
    assert_eq!(rc, 0);
    assert_eq!(
        Json::parse(&res).expect("json").get_u64("result"),
        Some(0x1234)
    );

    let (rc, _, _, _) = handle_call(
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

    let (rc, _, evs, ops) = handle_call(
        &mut st,
        0x1234,
        "RtcEngine_joinChannel_cdbb747",
        r#"{"token":"","channelId":"lobby-1","uid":77,"options":{"publishMicrophoneTrack":true,"autoSubscribeAudio":true}}"#,
        &[],
        &[],
    );
    assert_eq!(rc, 0);
    assert_eq!(ops.joins.len(), 1);
    assert!(st.channels.contains_key("lobby-1"));
    assert!(
        evs.iter()
            .any(|e| e.name == events::ON_JOIN_CHANNEL_SUCCESS)
    );
    assert!(
        evs.iter()
            .any(|e| e.name == events::ON_CONNECTION_STATE_CHANGED)
    );

    let (rc, res, _, _) = handle_call(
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

    let (rc, res, _, _) = handle_call(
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

    let (rc, _, evs, ops) = handle_call(&mut st, 0x1234, "RtcEngine_leaveChannel", "{}", &[], &[]);
    assert_eq!(rc, 0);
    assert_eq!(ops.leaves.len(), 1);
    assert!(st.channels.is_empty());
    assert!(evs.iter().any(|e| e.name == events::ON_LEAVE_CHANNEL));

    let (rc, _, _, ops) = handle_call(&mut st, 0x1234, "RtcEngine_release", "{}", &[], &[]);
    assert_eq!(rc, 0);
    assert!(ops.stop_pump);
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

#[cfg(target_arch = "x86_64")]
#[test]
fn iris_ffi_rejects_null_unreadable_and_unwritable_pointers() {
    use super::iris::{
        IrisAudioFrame, IrisRtcCApiParam, call_iris_api_inner, pull_audio_frame_inner,
        push_audio_frame_inner, write_result_buf,
    };

    let bad_ptr = 0x1000usize;
    let code_ro_ptr = call_iris_api_inner as *const () as usize;

    // write_result_buf ignores null and read-only destination pointers.
    write_result_buf(std::ptr::null_mut(), r#"{"result":0}"#);
    write_result_buf(
        std::ptr::without_provenance_mut(code_ro_ptr),
        r#"{"result":0}"#,
    );

    let mut out = [0u8; 64];
    write_result_buf(out.as_mut_ptr().cast(), r#"{"ok":true}"#);
    let end = out.iter().position(|&b| b == 0).expect("nul terminator");
    assert_eq!(&out[..end], br#"{"ok":true}"#);

    // CallIrisApi rejects null and unreadable api_param structs.
    assert_eq!(
        call_iris_api_inner(std::ptr::null_mut(), std::ptr::null_mut()),
        -2
    );
    assert_eq!(
        call_iris_api_inner(
            std::ptr::null_mut(),
            std::ptr::without_provenance_mut(bad_ptr),
        ),
        -2
    );

    // Unreadable event/data/buffer/length pointers and read-only result must not fault.
    let mut param = IrisRtcCApiParam {
        event: std::ptr::without_provenance(bad_ptr),
        data: std::ptr::without_provenance(bad_ptr),
        data_size: 16,
        result: std::ptr::without_provenance_mut(code_ro_ptr),
        buffer: std::ptr::without_provenance_mut(bad_ptr),
        length: std::ptr::without_provenance_mut(bad_ptr),
        buffer_count: 4,
    };
    assert_eq!(call_iris_api_inner(std::ptr::null_mut(), &raw mut param), 0);

    // Audio frame push/pull reject null/unreadable frame pointers and bad buffers.
    assert_eq!(push_audio_frame_inner(std::ptr::null_mut()), -2);
    assert_eq!(
        push_audio_frame_inner(std::ptr::without_provenance_mut(bad_ptr)),
        -2
    );
    assert_eq!(pull_audio_frame_inner(std::ptr::null_mut()), -2);
    assert_eq!(
        pull_audio_frame_inner(std::ptr::without_provenance_mut(bad_ptr)),
        -2
    );

    let mut bad_push = IrisAudioFrame {
        frame_type: 0,
        samples_per_channel: 480,
        bytes_per_sample: 2,
        channels: 1,
        samples_per_sec: 48_000,
        buffer: std::ptr::without_provenance_mut(bad_ptr),
        render_time_ms: 0,
        avsync_type: 0,
        presentation_ms: 0,
        audio_track_number: 0,
        rtp_timestamp: 0,
    };
    assert_eq!(push_audio_frame_inner(&raw mut bad_push), -2);

    // Pull must reject a readable-but-unwritable code pointer.
    let mut ro_pull = IrisAudioFrame {
        buffer: std::ptr::without_provenance_mut(code_ro_ptr),
        ..bad_push
    };
    assert_eq!(pull_audio_frame_inner(&raw mut ro_pull), -2);
}

#[test]
fn device_volume_is_separate_from_signal_volume() {
    let mut st = AgoraState::default();
    let doc_sig_play = Json::parse(r#"{"volume":250}"#).unwrap();
    let doc_sig_rec = Json::parse(r#"{"volume":320}"#).unwrap();
    let (rc, _, _, _) = handle_call(
        &mut st,
        1,
        "RtcEngine_adjustPlaybackSignalVolume",
        &doc_sig_play.to_string(),
        &[],
        &[],
    );
    assert_eq!(rc, 0);
    let (rc, _, _, _) = handle_call(
        &mut st,
        1,
        "RtcEngine_adjustRecordingSignalVolume",
        &doc_sig_rec.to_string(),
        &[],
        &[],
    );
    assert_eq!(rc, 0);
    assert_eq!(st.playback_volume, 250);
    assert_eq!(st.recording_volume, 320);

    // Reading device volume must report default 255 (100%), not truncated signal volume.
    let (rc, res, _, _) = handle_call(
        &mut st,
        1,
        "AudioDeviceManager_getPlaybackDeviceVolume",
        "{}",
        &[],
        &[],
    );
    assert_eq!(rc, 0);
    assert_eq!(Json::parse(&res).unwrap().get("volume").as_i64(), Some(255));

    // Setting device volume must not overwrite >100% signal boost.
    let (rc, _, _, _) = handle_call(
        &mut st,
        1,
        "AudioDeviceManager_setPlaybackDeviceVolume",
        r#"{"volume":128}"#,
        &[],
        &[],
    );
    assert_eq!(rc, 0);
    assert_eq!(st.playback_device_volume, 50);
    assert_eq!(st.playback_volume, 250);

    let (rc, _, _, _) = handle_call(
        &mut st,
        1,
        "AudioDeviceManager_setRecordingDeviceVolume",
        r#"{"volume":64}"#,
        &[],
        &[],
    );
    assert_eq!(rc, 0);
    assert_eq!(st.recording_device_volume, 25);
    assert_eq!(st.recording_volume, 320);
}

#[test]
fn spatial_muted_remotes_is_capped() {
    use super::state::MAX_SPATIAL_REMOTES;

    let mut sp = SpatialState::default();
    for uid in 0..(MAX_SPATIAL_REMOTES as u32 + 32) {
        sp.set_remote_muted(uid, true);
    }
    assert_eq!(sp.muted_remotes.len(), MAX_SPATIAL_REMOTES);

    // Re-muting an existing uid stays valid and unmuting frees a slot.
    sp.set_remote_muted(0, true);
    assert_eq!(sp.muted_remotes.len(), MAX_SPATIAL_REMOTES);
    sp.set_remote_muted(0, false);
    assert_eq!(sp.muted_remotes.len(), MAX_SPATIAL_REMOTES - 1);
}

#[cfg(target_arch = "x86_64")]
#[test]
fn destroy_engine_tracks_active_handles_and_ignores_unknown() {
    let mut st = AgoraState {
        initialized: true,
        ..Default::default()
    };
    super::iris::register_engine(&mut st, 0x1001);
    super::iris::register_engine(&mut st, 0x1002);

    // Unknown pointer must not reset state or stop pump.
    assert!(super::iris::destroy_engine(&mut st, 0xDEAD).is_none());
    assert!(st.initialized);
    assert_eq!(st.active_engines.len(), 2);

    // Destroying one of two active engines must leave state initialized.
    assert!(super::iris::destroy_engine(&mut st, 0x1001).is_none());
    assert!(st.initialized);
    assert_eq!(st.active_engines.len(), 1);

    // Destroying the last active engine resets state and returns rooms to leave.
    assert!(super::iris::destroy_engine(&mut st, 0x1002).is_some());
    assert!(!st.initialized);
    assert!(st.active_engines.is_empty());
}

#[cfg(target_arch = "x86_64")]
#[test]
fn drain_pull_ring_handles_empty_partial_full_and_wrapped() {
    use std::collections::VecDeque;

    let mut ring = VecDeque::new();
    let mut out = [9i16; 5];
    assert_eq!(super::iris::drain_pull_ring(&mut ring, &mut out), 0);
    assert_eq!(out, [0, 0, 0, 0, 0]);

    // Partial fill zero-pads only the tail.
    ring.extend([1, 2, 3]);
    out = [9; 5];
    assert_eq!(super::iris::drain_pull_ring(&mut ring, &mut out), 3);
    assert_eq!(out, [1, 2, 3, 0, 0]);
    assert!(ring.is_empty());

    // Force a wrapped ring buffer (two non-contiguous slices) and drain fully then across boundary.
    let mut wrapped = VecDeque::with_capacity(6);
    wrapped.extend([10, 20, 30, 40, 50]);
    wrapped.pop_front();
    wrapped.pop_front();
    wrapped.push_back(60);
    wrapped.push_back(70);
    let (_, s2) = wrapped.as_slices();
    assert!(!s2.is_empty());

    let mut out4 = [0i16; 4];
    assert_eq!(super::iris::drain_pull_ring(&mut wrapped, &mut out4), 4);
    assert_eq!(out4, [30, 40, 50, 60]);
    assert_eq!(wrapped.len(), 1);

    let mut out3 = [9i16; 3];
    assert_eq!(super::iris::drain_pull_ring(&mut wrapped, &mut out3), 1);
    assert_eq!(out3, [70, 0, 0]);
    assert!(wrapped.is_empty());
}

#[cfg(target_arch = "x86_64")]
static DISPATCH_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(target_arch = "x86_64")]
#[test]
fn destroy_event_handler_waits_for_in_flight_dispatch() {
    let _test_guard = DISPATCH_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use super::iris::destroy_event_handler;
    use super::state::{IrisRtcCEventParam, PendingEvent, STATE, begin_dispatch, dispatch_event};

    unsafe extern "C" fn noop_cb(_param: *const IrisRtcCEventParam) {}

    let handle = 0x7777_0001usize;
    let ev = PendingEvent {
        name: events::ON_USER_JOINED,
        data: "{}".to_string(),
        pinned_bytes: None,
    };
    let guard = {
        let mut st = crate::sys::lock(&STATE);
        st.event_handler_handles.insert(handle, noop_cb);
        st.active_event_handlers.insert(handle);
        let cbs = st.active_callbacks();
        begin_dispatch(&mut st, &cbs, std::slice::from_ref(&ev)).expect("dispatch guard")
    };

    let finished = Arc::new(AtomicBool::new(false));
    let finished_bg = Arc::clone(&finished);
    let waiter = std::thread::spawn(move || {
        destroy_event_handler(handle);
        finished_bg.store(true, Ordering::Release);
    });

    // While the dispatch guard is still held, teardown must remain blocked.
    std::thread::sleep(Duration::from_millis(50));
    assert!(!finished.load(Ordering::Acquire));

    // Dropping the guard decrements the counter to zero and wakes the waiter.
    drop(guard);
    waiter.join().expect("waiter thread panicked");
    assert!(finished.load(Ordering::Acquire));

    let st = crate::sys::lock(&STATE);
    assert!(!st.event_handler_handles.contains_key(&handle));
    assert!(!st.active_event_handlers.contains(&handle));
    assert_eq!(st.in_flight_dispatches, 0);
    drop(st);

    // Ensure dispatch_event itself succeeds with no panic and leaves depth at zero.
    dispatch_event(&[noop_cb], ev);
    assert!(!super::state::in_callback());
}

#[cfg(target_arch = "x86_64")]
#[test]
fn destroy_event_handler_inside_callback_does_not_deadlock() {
    let _test_guard = DISPATCH_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use super::iris::destroy_event_handler;
    use super::state::{IrisRtcCEventParam, PendingEvent, STATE, begin_dispatch, dispatch_event};

    static SELF_HANDLE: AtomicUsize = AtomicUsize::new(0);
    static CALLED: AtomicBool = AtomicBool::new(false);

    unsafe extern "C" fn self_destroying_cb(_param: *const IrisRtcCEventParam) {
        CALLED.store(true, Ordering::Release);
        let h = SELF_HANDLE.load(Ordering::Acquire);
        destroy_event_handler(h);
    }

    let handle = 0x7777_0002usize;
    SELF_HANDLE.store(handle, Ordering::Release);
    CALLED.store(false, Ordering::Release);

    let ev = PendingEvent {
        name: events::ON_USER_OFFLINE,
        data: "{}".to_string(),
        pinned_bytes: None,
    };
    let guard = {
        let mut st = crate::sys::lock(&STATE);
        st.event_handler_handles.insert(handle, self_destroying_cb);
        st.active_event_handlers.insert(handle);
        let cbs = st.active_callbacks();
        begin_dispatch(&mut st, &cbs, std::slice::from_ref(&ev)).expect("dispatch guard")
    };

    dispatch_event(&[self_destroying_cb], ev);
    drop(guard);

    assert!(CALLED.load(Ordering::Acquire));
    assert!(!super::state::in_callback());
    let st = crate::sys::lock(&STATE);
    assert!(!st.event_handler_handles.contains_key(&handle));
    assert!(!st.active_event_handlers.contains(&handle));
    assert_eq!(st.in_flight_dispatches, 0);
}
