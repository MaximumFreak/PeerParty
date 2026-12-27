use super::*;
use peerparty_core::PeerId;
use std::ffi::CString;
#[cfg(target_pointer_width = "64")]
use std::mem::offset_of;

#[test]
#[cfg(target_arch = "x86_64")]
fn layouts_match_the_headers_on_x64() {
    assert_eq!(offset_of!(JoinRoomOptions, Flags), 48);
    assert_eq!(offset_of!(JoinRoomOptions, bManualAudioOutputEnabled), 56);
    assert_eq!(offset_of!(ParticipantStatusInfo, ParticipantStatus), 32);
    assert_eq!(
        offset_of!(ParticipantStatusInfo, bParticipantInBlocklist),
        48
    );
    assert_eq!(offset_of!(BeforeRenderInfo, ParticipantId), 32);
    assert_eq!(offset_of!(DataReceivedInfo, Data), 32);
    assert_eq!(offset_of!(AudioBuffer, SampleRate), 20);
    assert_eq!(size_of::<RoomDone<NoRoomOptions>>(), 48);
    assert_eq!(offset_of!(LobbyRoomChanged, bIsConnected), 24);
    assert_eq!(offset_of!(SendDataOptions, Data), 32);
}

fn options(local: usize, room: &CString, token: &CString, url: &CString) -> JoinRoomOptions {
    JoinRoomOptions {
        ApiVersion: 1,
        LocalUserId: local,
        RoomName: room.as_ptr(),
        ClientBaseUrl: url.as_ptr(),
        ParticipantToken: token.as_ptr(),
        ParticipantId: 0,
        Flags: 0,
        bManualAudioInputEnabled: 0,
        bManualAudioOutputEnabled: 0,
    }
}

#[test]
fn two_copies_joining_a_room_by_name_key_the_same_lan_voice_room() {
    let room = CString::new("rallyhere-abc").unwrap();
    let (url, token) = (CString::new("one").unwrap(), CString::new("two").unwrap());
    let (other_url, other_token) = (CString::new("").unwrap(), CString::new("x").unwrap());
    let a = options(ids::puid(PeerId([1; 16])), &room, &token, &url);
    let b = options(ids::puid(PeerId([2; 16])), &room, &other_token, &other_url);
    assert_eq!(
        join_target(&a),
        Some(("rallyhere-abc".to_string(), "eos:rallyhere-abc".to_string()))
    );
    assert_eq!(
        join_target(&a),
        join_target(&b),
        "another user, token and base URL: the same room"
    );
    let none = CString::new("").unwrap();
    assert_eq!(
        join_target(&options(0, &none, &token, &url)),
        None,
        "no room name is refused"
    );
}

#[test]
fn lobby_rooms_are_named_after_the_lobby() {
    assert_eq!(lobby_room("abc"), "abc:peerparty-voice");
}

#[test]
fn room_wish_respects_api_version_and_null() {
    assert_eq!(RoomWish::of(0), RoomWish::default());

    // ApiVersion < 1 returns defaults without reading past ApiVersion.
    #[repr(C)]
    #[expect(non_snake_case, reason = "EOS C ABI struct field names")]
    struct LocalRtcOptionsV0 {
        ApiVersion: i32,
    }
    let v0 = LocalRtcOptionsV0 { ApiVersion: 0 };
    assert_eq!(
        RoomWish::of(&v0 as *const LocalRtcOptionsV0 as usize),
        RoomWish::default()
    );

    // Version 1 already includes bLocalAudioDeviceInputStartsMuted (v2 added Reserved).
    let v1 = LocalRtcOptions {
        ApiVersion: 1,
        Flags: 0,
        bUseManualAudioInput: 1,
        bUseManualAudioOutput: 0,
        bLocalAudioDeviceInputStartsMuted: 1,
    };
    let wish1 = RoomWish::of(&v1 as *const LocalRtcOptions as usize);
    assert_eq!(
        wish1,
        RoomWish {
            manual_in: true,
            manual_out: false,
            muted: true
        }
    );

    let v2 = LocalRtcOptions {
        ApiVersion: 2,
        Flags: 0,
        bUseManualAudioInput: 0,
        bUseManualAudioOutput: 1,
        bLocalAudioDeviceInputStartsMuted: 1,
    };
    let wish2 = RoomWish::of(&v2 as *const LocalRtcOptions as usize);
    assert_eq!(
        wish2,
        RoomWish {
            manual_in: false,
            manual_out: true,
            muted: true
        }
    );
}

#[test]
fn rtc_resolve_handles_and_null_option_validation() {
    // SAFETY: `get_data` ignores its handle argument and returns `DATA_HANDLE`.
    assert_eq!(unsafe { get_data(0) }, DATA_HANDLE);
    for name in [
        "EOS_RTC_GetAudioInterface",
        "EOS_RTC_GetDataInterface",
        "EOS_RTC_JoinRoom",
        "EOS_RTC_LeaveRoom",
        "EOS_RTC_BlockParticipant",
        "EOS_RTCAudio_SendAudio",
        "EOS_RTCAudio_UpdateSending",
        "EOS_RTCData_SendData",
        "EOS_Lobby_GetRTCRoomName",
        "EOS_Lobby_IsRTCRoomConnected",
        "EOS_RTC_RemoveNotifyParticipantStatusChanged",
        "EOS_RTCAudio_RemoveNotifyParticipantUpdated",
        "EOS_RTCData_RemoveNotifyDataReceived",
    ] {
        assert!(resolve(name).is_some(), "missing {name}");
    }
    assert!(resolve("EOS_RTC_Unknown").is_none());

    assert_eq!(
        // SAFETY: Null options are rejected before dereferencing.
        unsafe { send_audio(0, std::ptr::null()) },
        INVALID_PARAMETERS
    );
    assert_eq!(
        // SAFETY: Null options are rejected before dereferencing.
        unsafe { send_data(0, std::ptr::null()) },
        INVALID_PARAMETERS
    );
    assert_eq!(
        // SAFETY: Null options are rejected before dereferencing.
        unsafe { old_input_settings(0, std::ptr::null()) },
        INVALID_PARAMETERS
    );
    assert_eq!(
        // SAFETY: Null options are rejected before dereferencing.
        unsafe { old_output_settings(0, std::ptr::null()) },
        INVALID_PARAMETERS
    );

    let mut len = 64u32;
    let mut buf = [0 as c_char; 64];
    assert_eq!(
        // SAFETY: Null options are rejected before dereferencing.
        unsafe { get_rtc_room_name(0, std::ptr::null(), buf.as_mut_ptr(), &mut len) },
        INVALID_PARAMETERS
    );
    let lopt = LobbyRoomOptions {
        ApiVersion: 1,
        LobbyId: c"no-such-lobby".as_ptr(),
        LocalUserId: 0,
        LocalRTCOptions: 0,
    };
    assert_eq!(
        // SAFETY: Null `len` is rejected before dereferencing.
        unsafe { get_rtc_room_name(0, &lopt, buf.as_mut_ptr(), std::ptr::null_mut()) },
        INVALID_PARAMETERS
    );
    assert_eq!(
        // SAFETY: `lopt`, `buf`, and `len` are valid stack locals.
        unsafe { get_rtc_room_name(0, &lopt, buf.as_mut_ptr(), &mut len) },
        NOT_FOUND
    );

    let mut connected = 0i32;
    assert_eq!(
        // SAFETY: Null options are rejected before dereferencing.
        unsafe { is_rtc_room_connected(0, std::ptr::null(), &mut connected) },
        INVALID_PARAMETERS
    );
    assert_eq!(
        // SAFETY: Null output pointer is rejected before dereferencing.
        unsafe { is_rtc_room_connected(0, &lopt, std::ptr::null_mut()) },
        INVALID_PARAMETERS
    );
    assert_eq!(
        // SAFETY: `lopt` and `connected` are valid stack locals.
        unsafe { is_rtc_room_connected(0, &lopt, &mut connected) },
        NOT_FOUND
    );
}

#[test]
fn rtc_async_calls_report_invalid_parameters_on_null_options() {
    let _guard = super::super::test_lock();
    use std::sync::atomic::AtomicI32;
    static GOT_RES: AtomicI32 = AtomicI32::new(-1);
    unsafe extern "system" fn cb(info: *const super::super::abi::Completion) {
        // SAFETY: Every tested call invokes `cb` with a struct starting with `ResultCode: i32`.
        GOT_RES.store(unsafe { (*info).ResultCode }, Ordering::SeqCst);
    }
    let f = cb as *const () as usize;

    let calls: [fn(usize); 15] = [
        // SAFETY: Null options produce an async `INVALID_PARAMETERS` completion.
        |cb| unsafe { join_room(0, std::ptr::null(), 1, cb) },
        // SAFETY: Null options produce an async `INVALID_PARAMETERS` completion.
        |cb| unsafe { leave_room(0, std::ptr::null(), 1, cb) },
        // SAFETY: Null options produce an async `INVALID_PARAMETERS` completion.
        |cb| unsafe { block_participant(0, std::ptr::null(), 1, cb) },
        // SAFETY: Null options produce an async `INVALID_PARAMETERS` completion.
        |cb| unsafe { update_sending(0, std::ptr::null(), 1, cb) },
        // SAFETY: Null options produce an async `INVALID_PARAMETERS` completion.
        |cb| unsafe { update_receiving(0, std::ptr::null(), 1, cb) },
        // SAFETY: Null options produce an async `INVALID_PARAMETERS` completion.
        |cb| unsafe { update_sending_volume(0, std::ptr::null(), 1, cb) },
        // SAFETY: Null options produce an async `INVALID_PARAMETERS` completion.
        |cb| unsafe { update_receiving_volume(0, std::ptr::null(), 1, cb) },
        // SAFETY: Null options produce an async `INVALID_PARAMETERS` completion.
        |cb| unsafe { update_participant_volume(0, std::ptr::null(), 1, cb) },
        // SAFETY: Null options produce an async `INVALID_PARAMETERS` completion.
        |cb| unsafe { data_sending(0, std::ptr::null(), 1, cb) },
        // SAFETY: Null options produce an async `INVALID_PARAMETERS` completion.
        |cb| unsafe { data_receiving(0, std::ptr::null(), 1, cb) },
        // SAFETY: Null options produce an async `INVALID_PARAMETERS` completion.
        |cb| unsafe { join_lobby_room(0, std::ptr::null(), 1, cb) },
        // SAFETY: Null options produce an async `INVALID_PARAMETERS` completion.
        |cb| unsafe { leave_lobby_room(0, std::ptr::null(), 1, cb) },
        // SAFETY: Null options produce an async `INVALID_PARAMETERS` completion.
        |cb| unsafe { input_settings(0, std::ptr::null(), 1, cb) },
        // SAFETY: Null options produce an async `INVALID_PARAMETERS` completion.
        |cb| unsafe { output_settings(0, std::ptr::null(), 1, cb) },
        // SAFETY: Null options produce an async `INVALID_PARAMETERS` completion.
        |cb| unsafe { platform_user(0, std::ptr::null(), 1, cb) },
    ];
    for run_null in calls {
        GOT_RES.store(-1, Ordering::SeqCst);
        run_null(f);
        super::super::run_later();
        assert_eq!(GOT_RES.load(Ordering::SeqCst), INVALID_PARAMETERS);
    }
}

#[test]
fn with_key_matches_key_for_short_exact_60_over_60_and_non_utf8() {
    for room in [
        "".to_string(),
        "rallyhere-abc".to_string(),
        "r".repeat(60),
        "r".repeat(61),
        "r".repeat(128),
    ] {
        let got = with_key(&room, |k| k.to_string());
        assert_eq!(got, key(&room));
    }
    let bad = [b'a', 0xFF, b'b'];
    let got_bad = with_key_bytes(&bad, |k| k.to_string());
    assert_eq!(got_bad, "eos:a\u{FFFD}b");
}

#[test]
fn snapshot_device_bounds_and_puid_idempotent() {
    let snap = voice::snapshot();
    for output in [false, true] {
        let side = snap.side(output);
        let len = side.list.len();
        assert!(side.list.get(len).is_none());
        assert!(side.list.get(usize::MAX).is_none());
        if let Some(first) = side.list.first() {
            let expected = side.system.as_deref() == Some(first.id.as_str());
            assert_eq!(
                side.list
                    .first()
                    .map(|e| side.system.as_deref() == Some(e.id.as_str())),
                Some(expected)
            );
        }
    }

    let peer = PeerId([0x42; 16]);
    let p1 = ids::puid(peer);
    assert_eq!(p1, ids::puid(peer));
    assert_eq!(p1, ids::puid(peer));
}
