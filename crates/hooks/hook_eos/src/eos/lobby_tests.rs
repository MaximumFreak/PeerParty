//! Tests for EOS Lobby lifecycle, modification handles, and search parameters.

use super::super::shared_handles::{MAX_INVITES, handle_key};
use super::*;

/// A second JoinLobby for a lobby already being joined waits on the same join (it
/// used to replace the first call's callback, which then never came), and the
/// lobby's notifications are held until the join is answered.
#[test]
fn joins_in_flight_hold_their_lobbys_notifications() {
    let _guard = super::super::test_lock();
    let id = "test-join-in-flight".to_string();
    let mut started = 0;
    begin_join(id.clone(), 1, 10, || {
        started += 1;
        Ok(())
    });
    begin_join(id.clone(), 2, 20, || {
        started += 1;
        Ok(())
    });
    assert_eq!(started, 1, "one join for both calls");
    assert_eq!(
        crate::eos::lock_sdk(&H, "eos.lobby.h").joins[&id],
        vec![(1, 10), (2, 20)]
    );
    let ev = Event::MemberStatus {
        lobby: id.clone(),
        member: peerparty_core::PeerId([4; 16]),
        status: MemberStatus::Joined,
    };
    assert!(hold(&ev));
    assert!(!hold(&Event::LobbyUpdated {
        lobby: "another".into()
    }));
    assert_eq!(crate::eos::lock_sdk(&H, "eos.lobby.h").held[&id], vec![ev]);
    // Given up on (left before the answer): nothing stays held or waiting.
    {
        let mut h = crate::eos::lock_sdk(&H, "eos.lobby.h");
        h.joins.get_mut(&id).unwrap().clear();
    }
    drop_join(&id);
    assert!(
        !crate::eos::lock_sdk(&H, "eos.lobby.h")
            .joins
            .contains_key(&id)
            && !crate::eos::lock_sdk(&H, "eos.lobby.h")
                .held
                .contains_key(&id)
    );
    assert!(!hold(&Event::LobbyUpdated { lobby: id }));
}

#[test]
fn deliver_join_token_invokes_callbacks_and_drains_held() {
    use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};
    static CALLS: AtomicUsize = AtomicUsize::new(0);
    static CODE: AtomicI32 = AtomicI32::new(-1);
    static CD: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "system" fn cb(info: *const abi::CompletionId) {
        // SAFETY: `deliver_join_token` passes a valid stack reference to `CompletionId`.
        let info = unsafe { &*info };
        CALLS.fetch_add(1, Ordering::SeqCst);
        CODE.store(info.ResultCode, Ordering::SeqCst);
        CD.store(info.ClientData, Ordering::SeqCst);
    }

    let _guard = super::super::test_lock();
    CALLS.store(0, Ordering::SeqCst);
    CODE.store(-1, Ordering::SeqCst);
    CD.store(0, Ordering::SeqCst);

    let lobby = "test-lobby-deliver-direct".to_string();
    let token = 0x10B0_0001;
    {
        let mut h = crate::eos::lock_sdk(&H, "eos.lobby.h");
        h.delivering.insert(
            token,
            (
                lobby.clone(),
                true,
                vec![(cb as *const () as usize, 0xABCD)],
            ),
        );
        h.held_order.push_back(lobby.clone());
        h.held.insert(lobby.clone(), VecDeque::new());
    }

    deliver_join_token(token, &lobby, true, SUCCESS, 0);
    assert_eq!(CALLS.load(Ordering::SeqCst), 1);
    assert_eq!(CODE.load(Ordering::SeqCst), SUCCESS);
    assert_eq!(CD.load(Ordering::SeqCst), 0xABCD);
    {
        let h = crate::eos::lock_sdk(&H, "eos.lobby.h");
        assert!(!h.delivering.contains_key(&token));
        assert!(!h.held.contains_key(&lobby));
    }

    // Second invocation is a no-op.
    deliver_join_token(token, &lobby, true, LIMIT_EXCEEDED, 0);
    assert_eq!(CALLS.load(Ordering::SeqCst), 1);
}

#[test]
fn invites_and_ui_events_are_bounded() {
    let mut h = Handles::default();
    let from = peerparty_core::PeerId([5; 16]);
    let mut last = (String::new(), 0);
    for _ in 0..100 {
        last = h.invites.record("peerparty-invite-", Lobby::new(NS), from);
    }
    assert_eq!(h.invites.invites.len(), MAX_INVITES);
    assert_eq!(h.invites.ui_events.len(), MAX_INVITES);
    assert!(h.invites.ui_events.contains_key(&last.1));
    assert!(!h.invites.ui_events.contains_key(&1));
}

#[test]
fn resolve_and_error_and_event_filter_mappings() {
    for name in [
        "EOS_Lobby_CreateLobby",
        "EOS_Lobby_JoinLobby",
        "EOS_Lobby_JoinLobbyById",
        "EOS_Lobby_LeaveLobby",
        "EOS_Lobby_DestroyLobby",
        "EOS_Lobby_UpdateLobbyModification",
        "EOS_Lobby_UpdateLobby",
        "EOS_Lobby_CreateLobbySearch",
        "EOS_Lobby_CopyLobbyDetailsHandle",
        "EOS_Lobby_RemoveNotifyLobbyUpdateReceived",
        "EOS_LobbyModification_AddAttribute",
        "EOS_LobbySearch_SetParameter",
        "EOS_LobbyDetails_CopyInfo",
    ] {
        assert!(resolve(name).is_some(), "missing {name}");
    }
    assert!(resolve("EOS_Lobby_Unknown").is_none());

    assert_eq!(join_result(JoinResult::Ok), SUCCESS);
    assert_eq!(join_result(JoinResult::Full), LOBBY_TOO_MANY_PLAYERS);
    assert_eq!(join_result(JoinResult::NotFound), NOT_FOUND);
    assert_eq!(join_result(JoinResult::NotAllowed), LOBBY_NOT_ALLOWED);
    assert_eq!(join_result(JoinResult::WrongSecret), LOBBY_NOT_ALLOWED);
    assert_eq!(join_result(JoinResult::TimedOut), TIMED_OUT);

    assert_eq!(lobby_error(LobbyError::NotFound), NOT_FOUND);
    assert_eq!(lobby_error(LobbyError::NotMember), NOT_FOUND);
    assert_eq!(lobby_error(LobbyError::OwnerUnknown), NOT_FOUND);
    assert_eq!(
        lobby_error(LobbyError::AlreadyIn),
        LOBBY_PRESENCE_LOBBY_EXISTS
    );
    assert_eq!(lobby_error(LobbyError::NotOwner), LOBBY_NOT_OWNER);

    assert!(not_ours(&Event::LobbyUpdated {
        lobby: "steam:123".into()
    }));
    assert!(!not_ours(&Event::LobbyUpdated {
        lobby: "plain-lobby".into()
    }));
    assert!(!not_ours(&Event::PeerJoined(peerparty_core::PeerId(
        [1; 16]
    ))));
}

#[test]
fn create_lobby_with_null_options_completes_with_invalid_parameters() {
    let _guard = super::super::test_lock();
    use std::sync::atomic::{AtomicI32, Ordering};
    static GOT_RES: AtomicI32 = AtomicI32::new(-1);
    unsafe extern "system" fn cb(info: *const abi::CompletionId) {
        // SAFETY: Test harness passes a valid `CompletionId` pointer.
        GOT_RES.store(unsafe { (*info).ResultCode }, Ordering::SeqCst);
    }
    // SAFETY: Null options path is explicitly handled and completes with `INVALID_PARAMETERS`.
    unsafe { create_lobby(0, std::ptr::null(), 1, cb as *const () as usize) };
    super::super::run_later();
    assert_eq!(GOT_RES.load(Ordering::SeqCst), INVALID_PARAMETERS);
}

#[test]
fn lobby_modification_handles_setters_bounds_and_internal_flags() {
    let mut l = Lobby::new(NS);
    l.id = "mod-test-lobby".into();
    let m = Box::new(ModObj {
        lobby_id: l.id.clone(),
        edited: l,
        lobby_changed: false,
        member_set: Vec::new(),
        member_remove: Vec::new(),
    });
    let mh = handle_key(&*m);
    crate::eos::lock_sdk(&H, "eos.lobby.h").mods.insert(mh, m);

    // Null option guards and invalid handle.
    assert_eq!(
        // SAFETY: Null options pointer is rejected cleanly.
        unsafe { mod_set_bucket(mh, std::ptr::null()) },
        INVALID_PARAMETERS
    );
    assert_eq!(
        // SAFETY: Null options pointer is rejected cleanly.
        unsafe { mod_set_permission(mh, std::ptr::null()) },
        INVALID_PARAMETERS
    );
    assert_eq!(
        // SAFETY: Null options pointer is rejected cleanly.
        unsafe { mod_set_max_members(mh, std::ptr::null()) },
        INVALID_PARAMETERS
    );
    assert_eq!(
        // SAFETY: Null options pointer is rejected cleanly.
        unsafe { mod_set_invites(mh, std::ptr::null()) },
        INVALID_PARAMETERS
    );
    // SAFETY: Unknown handle returns `INVALID_PARAMETERS`.
    assert_eq!(unsafe { mod_ignore(0xBAD, 0) }, INVALID_PARAMETERS);
    // SAFETY: Valid handle `mh` returns `SUCCESS`.
    assert_eq!(unsafe { mod_ignore(mh, 0) }, SUCCESS);

    let bucket_opts = abi::PtrOptions {
        ApiVersion: 1,
        Value: c"region:eu".as_ptr() as usize,
    };
    // SAFETY: `mh` is valid and `bucket_opts` lives for the call.
    assert_eq!(unsafe { mod_set_bucket(mh, &bucket_opts) }, SUCCESS);

    // Invalid permission rejected; valid permission applied.
    assert_eq!(
        // SAFETY: Stack-allocated `I32Options` lives for the call.
        unsafe {
            mod_set_permission(
                mh,
                &abi::I32Options {
                    ApiVersion: 1,
                    Value: 99,
                },
            )
        },
        INVALID_PARAMETERS
    );
    assert_eq!(
        // SAFETY: Stack-allocated `I32Options` lives for the call.
        unsafe {
            mod_set_permission(
                mh,
                &abi::I32Options {
                    ApiVersion: 1,
                    Value: -1,
                },
            )
        },
        INVALID_PARAMETERS
    );
    assert_eq!(
        // SAFETY: Stack-allocated `I32Options` lives for the call.
        unsafe {
            mod_set_permission(
                mh,
                &abi::I32Options {
                    ApiVersion: 1,
                    Value: 1,
                },
            )
        },
        SUCCESS
    );

    // Max members 0 clamps to 1.
    assert_eq!(
        // SAFETY: Stack-allocated `U32Options` lives for the call.
        unsafe {
            mod_set_max_members(
                mh,
                &abi::U32Options {
                    ApiVersion: 1,
                    Value: 0,
                },
            )
        },
        SUCCESS
    );
    assert_eq!(
        crate::eos::lock_sdk(&H, "eos.lobby.h").mods[&mh]
            .edited
            .max_members,
        1
    );
    assert_eq!(
        // SAFETY: Stack-allocated `U32Options` lives for the call.
        unsafe {
            mod_set_max_members(
                mh,
                &abi::U32Options {
                    ApiVersion: 1,
                    Value: 8,
                },
            )
        },
        SUCCESS
    );
    assert_eq!(
        // SAFETY: Stack-allocated `I32Options` lives for the call.
        unsafe {
            mod_set_invites(
                mh,
                &abi::I32Options {
                    ApiVersion: 1,
                    Value: 0,
                },
            )
        },
        SUCCESS
    );

    // Internal '\x01' flag keys cannot be added or removed by the game.
    let bad_attr_data = abi::AttributeData {
        ApiVersion: 1,
        Key: c"\x01eos:rtc".as_ptr(),
        Value: abi::AttrValue { AsBool: 1 },
        ValueType: abi::ATTR_BOOL,
    };
    assert_eq!(
        // SAFETY: Stack-allocated options and attribute data live for the call.
        unsafe {
            mod_add_attribute(
                mh,
                &abi::AddAttributeOptions {
                    ApiVersion: 1,
                    Attribute: &bad_attr_data,
                    Visibility: 0,
                },
            )
        },
        INVALID_PARAMETERS
    );
    assert_eq!(
        // SAFETY: Stack-allocated options and static C string live for the call.
        unsafe {
            mod_remove_attribute(
                mh,
                &abi::KeyOptions {
                    ApiVersion: 1,
                    Key: c"\x01eos:rtc".as_ptr(),
                },
            )
        },
        INVALID_PARAMETERS
    );

    // Normal lobby and member attributes.
    let good_attr = abi::AttributeData {
        ApiVersion: 1,
        Key: c"map".as_ptr(),
        Value: abi::AttrValue {
            AsUtf8: c"arena".as_ptr(),
        },
        ValueType: abi::ATTR_STRING,
    };
    assert_eq!(
        // SAFETY: Stack-allocated options and attribute data live for the call.
        unsafe {
            mod_add_attribute(
                mh,
                &abi::AddAttributeOptions {
                    ApiVersion: 1,
                    Attribute: &good_attr,
                    Visibility: 0,
                },
            )
        },
        SUCCESS
    );
    assert_eq!(
        // SAFETY: Stack-allocated options and attribute data live for the call.
        unsafe {
            mod_add_member_attribute(
                mh,
                &abi::AddAttributeOptions {
                    ApiVersion: 1,
                    Attribute: &good_attr,
                    Visibility: 0,
                },
            )
        },
        SUCCESS
    );
    assert_eq!(
        // SAFETY: Stack-allocated options and static C string live for the call.
        unsafe {
            mod_remove_member_attribute(
                mh,
                &abi::KeyOptions {
                    ApiVersion: 1,
                    Key: c"MAP".as_ptr(),
                },
            )
        },
        SUCCESS
    );
    {
        let h = crate::eos::lock_sdk(&H, "eos.lobby.h");
        let obj = &h.mods[&mh];
        assert_eq!(obj.edited.bucket, "region:eu");
        assert_eq!(obj.edited.max_members, 8);
        assert!(!obj.edited.allow_invites);
        assert!(obj.lobby_changed);
        assert!(obj.member_set.is_empty());
        assert_eq!(obj.member_remove, vec!["MAP".to_string()]);
    }
    // SAFETY: Releases the modification handle created above.
    unsafe { mod_release(mh) };
    assert!(
        !crate::eos::lock_sdk(&H, "eos.lobby.h")
            .mods
            .contains_key(&mh)
    );
}

#[test]
fn lobby_search_parameters_filters_bounds_and_copy_result() {
    let mut sh = 0usize;
    assert_eq!(
        // SAFETY: Stack-allocated `U32Options` and `&mut sh` live for the call.
        unsafe {
            create_search(
                0,
                &abi::U32Options {
                    ApiVersion: 1,
                    Value: 10,
                },
                &mut sh,
            )
        },
        SUCCESS
    );
    assert_ne!(sh, 0);

    // Max results bounds: 0 and >200 rejected.
    assert_eq!(
        // SAFETY: Null options pointer is rejected cleanly.
        unsafe { search_set_max(sh, std::ptr::null()) },
        INVALID_PARAMETERS
    );
    assert_eq!(
        // SAFETY: Stack-allocated `U32Options` lives for the call.
        unsafe {
            search_set_max(
                sh,
                &abi::U32Options {
                    ApiVersion: 1,
                    Value: 0,
                },
            )
        },
        INVALID_PARAMETERS
    );
    assert_eq!(
        // SAFETY: Stack-allocated `U32Options` lives for the call.
        unsafe {
            search_set_max(
                sh,
                &abi::U32Options {
                    ApiVersion: 1,
                    Value: 201,
                },
            )
        },
        INVALID_PARAMETERS
    );
    assert_eq!(
        // SAFETY: Stack-allocated `U32Options` lives for the call.
        unsafe {
            search_set_max(
                sh,
                &abi::U32Options {
                    ApiVersion: 1,
                    Value: 50,
                },
            )
        },
        SUCCESS
    );

    // Set bucket, mincurrentmembers, minslotsavailable, and custom attribute.
    let bucket_param = abi::AttributeData {
        ApiVersion: 1,
        Key: c"bucket".as_ptr(),
        Value: abi::AttrValue {
            AsUtf8: c"coop".as_ptr(),
        },
        ValueType: abi::ATTR_STRING,
    };
    let min_m = abi::AttributeData {
        ApiVersion: 1,
        Key: c"MinCurrentMembers".as_ptr(),
        Value: abi::AttrValue { AsInt64: 2 },
        ValueType: abi::ATTR_INT64,
    };
    let min_s = abi::AttributeData {
        ApiVersion: 1,
        Key: c"MinSlotsAvailable".as_ptr(),
        Value: abi::AttrValue { AsDouble: 3.0 },
        ValueType: abi::ATTR_DOUBLE,
    };
    assert_eq!(
        // SAFETY: Stack-allocated options and attribute data live for the call.
        unsafe {
            search_set_parameter(
                sh,
                &abi::SetParameterOptions {
                    ApiVersion: 1,
                    Parameter: &bucket_param,
                    ComparisonOp: 0,
                },
            )
        },
        SUCCESS
    );
    assert_eq!(
        // SAFETY: Stack-allocated options and attribute data live for the call.
        unsafe {
            search_set_parameter(
                sh,
                &abi::SetParameterOptions {
                    ApiVersion: 1,
                    Parameter: &min_m,
                    ComparisonOp: 3,
                },
            )
        },
        SUCCESS
    );
    assert_eq!(
        // SAFETY: Stack-allocated options and attribute data live for the call.
        unsafe {
            search_set_parameter(
                sh,
                &abi::SetParameterOptions {
                    ApiVersion: 1,
                    Parameter: &min_s,
                    ComparisonOp: 3,
                },
            )
        },
        SUCCESS
    );
    // Setting bucket again overwrites instead of duplicating.
    assert_eq!(
        // SAFETY: Stack-allocated options and attribute data live for the call.
        unsafe {
            search_set_parameter(
                sh,
                &abi::SetParameterOptions {
                    ApiVersion: 1,
                    Parameter: &bucket_param,
                    ComparisonOp: 0,
                },
            )
        },
        SUCCESS
    );
    assert_eq!(
        crate::eos::lock_sdk(&H, "eos.lobby.h").search.searches[&sh]
            .query
            .filters
            .len(),
        3
    );

    // Remove parameter (case-insensitive) -> SUCCESS then NOT_FOUND.
    assert_eq!(
        // SAFETY: Stack-allocated options and static C string live for the call.
        unsafe {
            search_remove_parameter(
                sh,
                &abi::RemoveParameterOptions {
                    ApiVersion: 1,
                    Key: c"BUCKET".as_ptr(),
                    ComparisonOp: 0,
                },
            )
        },
        SUCCESS
    );
    assert_eq!(
        // SAFETY: Stack-allocated options and static C string live for the call.
        unsafe {
            search_remove_parameter(
                sh,
                &abi::RemoveParameterOptions {
                    ApiVersion: 1,
                    Key: c"BUCKET".as_ptr(),
                    ComparisonOp: 0,
                },
            )
        },
        NOT_FOUND
    );

    // Inject a result and copy details handle.
    let mut found = Lobby::new(NS);
    found.id = "search-hit-1".into();
    if let Some(entry) = crate::eos::lock_sdk(&H, "eos.lobby.h")
        .search
        .searches
        .get_mut(&sh)
    {
        entry.results.push(found);
    }
    // SAFETY: `search_count` ignores the options pointer.
    assert_eq!(unsafe { search_count(sh, 0) }, 1);
    let mut dh = 0usize;
    assert_eq!(
        // SAFETY: Stack-allocated `U32Options` and `&mut dh` live for the call.
        unsafe {
            search_copy_result(
                sh,
                &abi::U32Options {
                    ApiVersion: 1,
                    Value: 1,
                },
                &mut dh,
            )
        },
        INVALID_PARAMETERS
    );
    assert_eq!(
        // SAFETY: Stack-allocated `U32Options` and `&mut dh` live for the call.
        unsafe {
            search_copy_result(
                sh,
                &abi::U32Options {
                    ApiVersion: 1,
                    Value: 0,
                },
                &mut dh,
            )
        },
        SUCCESS
    );
    assert_ne!(dh, 0);
    // SAFETY: Releases the details and search handles created above.
    unsafe {
        details_release(dh);
        search_release(sh);
    }
}
