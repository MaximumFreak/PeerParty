//! Tests for EOS Lobby details, notifications, invites, connect strings, and join coalescing.

use peerparty_core::{Filter, Op};

use super::*;

#[test]
fn lobby_details_reports_flags_hides_internal_attrs_and_exposes_members() {
    let owner = peerparty_core::PeerId([0x41; 16]);
    let guest = peerparty_core::PeerId([0x42; 16]);
    let mut l = Lobby::new(NS);
    l.id = "det-lobby".into();
    l.owner = owner;
    l.bucket = "ranked".into();
    l.max_members = 4;
    l.join_by_id = true;
    peerparty_core::set_attr(
        &mut l.attrs,
        Attr {
            key: FLAG_PRESENCE.into(),
            value: Value::Bool(true),
            public: true,
        },
    );
    peerparty_core::set_attr(
        &mut l.attrs,
        Attr {
            key: FLAG_RTC.into(),
            value: Value::Bool(true),
            public: true,
        },
    );
    peerparty_core::set_attr(
        &mut l.attrs,
        Attr {
            key: FLAG_REJOIN.into(),
            value: Value::Bool(true),
            public: true,
        },
    );
    peerparty_core::set_attr(
        &mut l.attrs,
        Attr {
            key: "mode".into(),
            value: Value::Str("ctf".into()),
            public: true,
        },
    );
    l.members.push(peerparty_core::Member {
        id: owner,
        attrs: vec![Attr {
            key: "ready".into(),
            value: Value::Bool(true),
            public: true,
        }],
    });
    l.members.push(peerparty_core::Member {
        id: guest,
        attrs: Vec::new(),
    });

    let mut dh = 0usize;
    assert_eq!(mod_search::hand_out_details(l, &mut dh), SUCCESS);
    // SAFETY: `details_owner` ignores the options pointer.
    assert_eq!(unsafe { details_owner(dh, 0) }, ids::puid(owner));
    assert_eq!(
        // SAFETY: `details_attr_count` ignores the options pointer.
        unsafe { details_attr_count(dh, 0) },
        1,
        "internal flags hidden"
    );
    // SAFETY: `details_member_count` ignores the options pointer.
    assert_eq!(unsafe { details_member_count(dh, 0) }, 2);
    assert_eq!(
        // SAFETY: Stack-allocated `U32Options` lives for the call.
        unsafe {
            details_member_by_index(
                dh,
                &abi::U32Options {
                    ApiVersion: 1,
                    Value: 0,
                },
            )
        },
        ids::puid(owner)
    );
    assert_eq!(
        // SAFETY: Stack-allocated `U32Options` lives for the call.
        unsafe {
            details_member_by_index(
                dh,
                &abi::U32Options {
                    ApiVersion: 1,
                    Value: 5,
                },
            )
        },
        0
    );

    let mut info_ptr = 0usize;
    // SAFETY: `&mut info_ptr` is valid for writes.
    assert_eq!(unsafe { details_copy_info(dh, 0, &mut info_ptr) }, SUCCESS);
    // SAFETY: `details_copy_info` returned `SUCCESS` and allocated a valid `LobbyDetailsInfo`.
    let info = unsafe { &*(info_ptr as *const abi::LobbyDetailsInfo) };
    assert_eq!(info.MaxMembers, 4);
    assert_eq!(info.AvailableSlots, 2);
    assert_eq!(info.bPresenceEnabled, 1);
    assert_eq!(info.bRTCRoomEnabled, 1);
    assert_eq!(info.bRejoinAfterKickRequiresInvite, 1);
    assert_eq!(info.bAllowJoinById, 1);
    // SAFETY: Releases the `LobbyDetailsInfo` allocated by `details_copy_info`.
    unsafe { free(info_ptr) };

    // Internal flag lookup by key returns NOT_FOUND; game attr succeeds.
    let mut attr_ptr = 0usize;
    assert_eq!(
        // SAFETY: Stack-allocated `PtrOptions` and `&mut attr_ptr` live for the call.
        unsafe {
            details_attr_by_key(
                dh,
                &abi::PtrOptions {
                    ApiVersion: 1,
                    Value: c"\x01eos:rtc".as_ptr() as usize,
                },
                &mut attr_ptr,
            )
        },
        NOT_FOUND
    );
    assert_eq!(
        // SAFETY: Stack-allocated `PtrOptions` and `&mut attr_ptr` live for the call.
        unsafe {
            details_attr_by_key(
                dh,
                &abi::PtrOptions {
                    ApiVersion: 1,
                    Value: c"mode".as_ptr() as usize,
                },
                &mut attr_ptr,
            )
        },
        SUCCESS
    );
    // SAFETY: Releases the attribute allocated by `details_attr_by_key`.
    unsafe { free(attr_ptr) };
    assert_eq!(
        // SAFETY: Stack-allocated `U32Options` and `&mut attr_ptr` live for the call.
        unsafe {
            details_attr_by_index(
                dh,
                &abi::U32Options {
                    ApiVersion: 1,
                    Value: 0,
                },
                &mut attr_ptr,
            )
        },
        SUCCESS
    );
    // SAFETY: Releases the attribute allocated by `details_attr_by_index`.
    unsafe { free(attr_ptr) };
    assert_eq!(
        // SAFETY: Stack-allocated `U32Options` and `&mut attr_ptr` live for the call.
        unsafe {
            details_attr_by_index(
                dh,
                &abi::U32Options {
                    ApiVersion: 1,
                    Value: 1,
                },
                &mut attr_ptr,
            )
        },
        INVALID_PARAMETERS
    );

    // Member attributes and member info.
    assert_eq!(
        // SAFETY: Stack-allocated `PtrOptions` lives for the call.
        unsafe {
            details_member_attr_count(
                dh,
                &abi::PtrOptions {
                    ApiVersion: 1,
                    Value: ids::puid(owner),
                },
            )
        },
        1
    );
    assert_eq!(
        // SAFETY: Stack-allocated `TargetAttrKeyOptions` and `&mut attr_ptr` live for the call.
        unsafe {
            details_member_attr_by_key(
                dh,
                &abi::TargetAttrKeyOptions {
                    ApiVersion: 1,
                    TargetUserId: ids::puid(owner),
                    AttrKey: c"ready".as_ptr(),
                },
                &mut attr_ptr,
            )
        },
        SUCCESS
    );
    // SAFETY: Releases the attribute allocated by `details_member_attr_by_key`.
    unsafe { free(attr_ptr) };
    assert_eq!(
        // SAFETY: Stack-allocated `TargetAttrIndexOptions` and `&mut attr_ptr` live for the call.
        unsafe {
            details_member_attr_by_index(
                dh,
                &abi::TargetAttrIndexOptions {
                    ApiVersion: 1,
                    TargetUserId: ids::puid(owner),
                    AttrIndex: 0,
                },
                &mut attr_ptr,
            )
        },
        SUCCESS
    );
    // SAFETY: Releases the attribute allocated by `details_member_attr_by_index`.
    unsafe { free(attr_ptr) };
    assert_eq!(
        // SAFETY: Stack-allocated `TargetAttrIndexOptions` and `&mut attr_ptr` live for the call.
        unsafe {
            details_member_attr_by_index(
                dh,
                &abi::TargetAttrIndexOptions {
                    ApiVersion: 1,
                    TargetUserId: ids::puid(owner),
                    AttrIndex: 3,
                },
                &mut attr_ptr,
            )
        },
        INVALID_PARAMETERS
    );

    let mut minfo_ptr = 0usize;
    assert_eq!(
        // SAFETY: Stack-allocated `PtrOptions` and `&mut minfo_ptr` live for the call.
        unsafe {
            details_member_info(
                dh,
                &abi::PtrOptions {
                    ApiVersion: 1,
                    Value: ids::puid(guest),
                },
                &mut minfo_ptr,
            )
        },
        SUCCESS
    );
    // SAFETY: Releases the member info allocated by `details_member_info`.
    unsafe { free(minfo_ptr) };
    assert_eq!(
        // SAFETY: Stack-allocated `PtrOptions` and `&mut minfo_ptr` live for the call.
        unsafe {
            details_member_info(
                dh,
                &abi::PtrOptions {
                    ApiVersion: 1,
                    Value: 0xBAD,
                },
                &mut minfo_ptr,
            )
        },
        NOT_FOUND
    );

    // SAFETY: Releases the details handle created above.
    unsafe { details_release(dh) };
}

#[test]
fn notify_dispatches_all_member_status_codes() {
    let _guard = super::super::test_lock();
    use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};
    static LAST_STATUS: AtomicI32 = AtomicI32::new(-1);
    static COUNT: AtomicUsize = AtomicUsize::new(0);
    unsafe extern "system" fn on_status(info: *const abi::LobbyMemberStatusInfo) {
        // SAFETY: `notify` passes a valid `LobbyMemberStatusInfo` pointer.
        LAST_STATUS.store(unsafe { (*info).CurrentStatus }, Ordering::SeqCst);
        COUNT.fetch_add(1, Ordering::SeqCst);
    }
    // SAFETY: Registers `on_status` for `LobbyMemberStatus` notifications.
    let lid = unsafe { notify_member_status(0, 0, 1, on_status as *const () as usize) };
    let peer = peerparty_core::PeerId([0x43; 16]);
    for (status, expected) in [
        (MemberStatus::Joined, 0),
        (MemberStatus::Left, 1),
        (MemberStatus::Disconnected, 2),
        (MemberStatus::Kicked, 3),
        (MemberStatus::Promoted, 4),
        (MemberStatus::Closed, 5),
    ] {
        notify(&Event::MemberStatus {
            lobby: "status-lob".into(),
            member: peer,
            status,
        });
        assert_eq!(LAST_STATUS.load(Ordering::SeqCst), expected);
    }
    assert_eq!(COUNT.load(Ordering::SeqCst), 6);
    // SAFETY: Removes the notification registered above.
    unsafe { remove_notify(0, lid) };
}

#[test]
fn copy_by_invite_and_ui_event_return_details_without_deadlocking() {
    let _guard = super::super::test_lock();
    let peer = peerparty_core::PeerId([0x44; 16]);
    let mut l = Lobby::new(NS);
    l.id = "inv-lob-1".into();
    let (inv_id, ui_ev) = super::super::lock_sdk(&H, "eos.lobby.h")
        .invites
        .record("inv", l, peer);
    let c_id = std::ffi::CString::new(inv_id).unwrap();

    let mut h1 = 0usize;
    assert_eq!(
        // SAFETY: Stack-allocated `PtrOptions`, `c_id`, and `&mut h1` live for the call.
        unsafe {
            copy_by_invite(
                0,
                &abi::PtrOptions {
                    ApiVersion: 1,
                    Value: c_id.as_ptr() as usize,
                },
                &mut h1,
            )
        },
        SUCCESS
    );
    assert_ne!(h1, 0);
    // SAFETY: Releases the details handle returned above.
    unsafe { details_release(h1) };

    let mut h2 = 0usize;
    assert_eq!(
        // SAFETY: Stack-allocated `UiEventIdOptions` and `&mut h2` live for the call.
        unsafe {
            copy_by_ui_event(
                0,
                &abi::UiEventIdOptions {
                    ApiVersion: 1,
                    UiEventId: ui_ev,
                },
                &mut h2,
            )
        },
        SUCCESS
    );
    assert_ne!(h2, 0);
    // SAFETY: Releases the details handle returned above.
    unsafe { details_release(h2) };

    let mut missing = 0x1234usize;
    assert_eq!(
        // SAFETY: Stack-allocated `PtrOptions` and `&mut missing` live for the call.
        unsafe {
            copy_by_invite(
                0,
                &abi::PtrOptions {
                    ApiVersion: 1,
                    Value: c"no-such-invite".as_ptr() as usize,
                },
                &mut missing,
            )
        },
        NOT_FOUND
    );
    assert_eq!(missing, 0);
}

#[test]
fn drop_join_cancels_delivering_join_during_latency_window() {
    let _guard = super::super::test_lock();
    use std::sync::atomic::{AtomicI32, Ordering};

    static RESULT: AtomicI32 = AtomicI32::new(-1);
    unsafe extern "system" fn on_done(info: *const abi::CompletionId) {
        // SAFETY: `complete` passes a valid `CompletionId` pointer.
        RESULT.store(unsafe { (*info).ResultCode }, Ordering::SeqCst);
    }

    let id = "delivering-cancel-lobby".to_string();
    let token = {
        let mut h = super::super::lock_sdk(&H, "eos.lobby.h");
        let token = h.next_delivery;
        h.next_delivery = h.next_delivery.wrapping_add(1);
        h.delivering.insert(
            token,
            (id.clone(), true, vec![(on_done as *const () as usize, 7)]),
        );
        h.held.insert(
            id.clone(),
            std::collections::VecDeque::from([Event::LobbyUpdated { lobby: id.clone() }]),
        );
        token
    };

    drop_join(&id);
    super::super::run_later();
    assert_eq!(RESULT.load(Ordering::SeqCst), NOT_FOUND);
    let h = super::super::lock_sdk(&H, "eos.lobby.h");
    assert!(!h.delivering.contains_key(&token));
    assert!(!h.held.contains_key(&id));
}

#[test]
fn connect_string_parse_and_hard_mute_exports() {
    let _guard = super::super::test_lock();
    for name in [
        "EOS_Lobby_GetConnectString",
        "EOS_Lobby_ParseConnectString",
        "EOS_Lobby_HardMuteMember",
    ] {
        assert!(resolve(name).is_some(), "missing {name}");
    }

    // Parse prefixed connect string into buffer, including LIMIT_EXCEEDED sizing.
    let opts = abi::LobbyParseConnectStringOptions {
        ApiVersion: 1,
        ConnectString: c"peerparty:lobby:abc-123".as_ptr(),
    };
    let mut small = [0 as c_char; 4];
    let mut len = 4u32;
    assert_eq!(
        // SAFETY: `opts`, `small`, and `len` are valid stack allocations matching `len`.
        unsafe { parse_connect_string(0, &opts, small.as_mut_ptr(), &mut len) },
        LIMIT_EXCEEDED
    );
    assert_eq!(len, 8);
    let mut buf = [0 as c_char; 16];
    len = 16;
    assert_eq!(
        // SAFETY: `opts`, `buf`, and `len` are valid stack allocations matching `len`.
        unsafe { parse_connect_string(0, &opts, buf.as_mut_ptr(), &mut len) },
        SUCCESS
    );
    assert_eq!(len, 8);
    assert_eq!(
        // SAFETY: `parse_connect_string` wrote a NUL-terminated UTF-8 string into `buf`.
        unsafe { std::ffi::CStr::from_ptr(buf.as_ptr()) }
            .to_str()
            .unwrap(),
        "abc-123"
    );

    // Raw lobby IDs also parse cleanly; empty strings fail with INVALID_PARAMETERS.
    assert_eq!(parse_connect_lobby_id("raw-lobby-id"), Some("raw-lobby-id"));
    assert_eq!(parse_connect_lobby_id("peerparty:lobby:"), None);
    assert_eq!(parse_connect_lobby_id("   "), None);

    // Hard mute with null options completes with INVALID_PARAMETERS.
    use std::sync::atomic::{AtomicI32, Ordering};
    static MUTE_RES: AtomicI32 = AtomicI32::new(-1);
    unsafe extern "system" fn on_mute(info: *const abi::LobbyHardMuteMemberInfo) {
        // SAFETY: `hard_mute_member` passes a valid `LobbyHardMuteMemberInfo` pointer.
        MUTE_RES.store(unsafe { (*info).ResultCode }, Ordering::SeqCst);
    }
    // SAFETY: Null options path completes with `INVALID_PARAMETERS`.
    unsafe { hard_mute_member(0, std::ptr::null(), 1, on_mute as *const () as usize) };
    super::super::run_later();
    assert_eq!(MUTE_RES.load(Ordering::SeqCst), INVALID_PARAMETERS);
}

#[test]
fn search_parameters_distinguish_comparison_ops_on_same_key() {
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
    let min_lvl = abi::AttributeData {
        ApiVersion: 1,
        Key: c"level".as_ptr(),
        Value: abi::AttrValue { AsInt64: 5 },
        ValueType: abi::ATTR_INT64,
    };
    let max_lvl = abi::AttributeData {
        ApiVersion: 1,
        Key: c"level".as_ptr(),
        Value: abi::AttrValue { AsInt64: 10 },
        ValueType: abi::ATTR_INT64,
    };
    let min_lvl_updated = abi::AttributeData {
        ApiVersion: 1,
        Key: c"LEVEL".as_ptr(),
        Value: abi::AttrValue { AsInt64: 8 },
        ValueType: abi::ATTR_INT64,
    };
    assert_eq!(
        // SAFETY: Stack-allocated options and attribute data live for the call.
        unsafe {
            search_set_parameter(
                sh,
                &abi::SetParameterOptions {
                    ApiVersion: 1,
                    Parameter: &min_lvl,
                    ComparisonOp: 3, // Ge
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
                    Parameter: &max_lvl,
                    ComparisonOp: 5, // Le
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
                    Parameter: &min_lvl_updated,
                    ComparisonOp: 3, // Ge
                },
            )
        },
        SUCCESS
    );
    {
        let h = crate::eos::lock_sdk(&H, "eos.lobby.h");
        let filters = &h.search.searches[&sh].query.filters;
        assert_eq!(filters.len(), 2);
        assert!(filters.iter().any(|f| matches!(
            f,
            Filter::Attr {
                op: Op::Ge,
                value: Value::Int(8),
                ..
            }
        )));
        assert!(filters.iter().any(|f| matches!(
            f,
            Filter::Attr {
                op: Op::Le,
                value: Value::Int(10),
                ..
            }
        )));
    }
    assert_eq!(
        // SAFETY: Stack-allocated options and static C string live for the call.
        unsafe {
            search_remove_parameter(
                sh,
                &abi::RemoveParameterOptions {
                    ApiVersion: 1,
                    Key: c"level".as_ptr(),
                    ComparisonOp: 3, // Ge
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
                    Key: c"level".as_ptr(),
                    ComparisonOp: 3, // Ge already removed
                },
            )
        },
        NOT_FOUND
    );
    assert_eq!(
        crate::eos::lock_sdk(&H, "eos.lobby.h").search.searches[&sh]
            .query
            .filters
            .len(),
        1
    );
    // SAFETY: Releases the search handle created above.
    unsafe { search_release(sh) };
}

#[test]
fn begin_join_coalesces_with_delivering_and_join_by_id_rejects_empty() {
    let _guard = super::super::test_lock();
    let id = "delivering-coalesce-lobby".to_string();
    let token = {
        let mut h = super::super::lock_sdk(&H, "eos.lobby.h");
        let token = h.next_delivery;
        h.next_delivery = h.next_delivery.wrapping_add(1);
        h.delivering
            .insert(token, (id.clone(), true, vec![(1, 10)]));
        token
    };
    let mut started = 0;
    begin_join(id.clone(), 2, 20, || {
        started += 1;
        Ok(())
    });
    assert_eq!(started, 0);
    {
        let mut h = super::super::lock_sdk(&H, "eos.lobby.h");
        assert_eq!(h.delivering[&token].2, vec![(1, 10), (2, 20)]);
        h.delivering.remove(&token);
    }

    // A failed pending delivery does not swallow a retry.
    let fail_id = "delivering-fail-retry-lobby".to_string();
    let fail_token = {
        let mut h = super::super::lock_sdk(&H, "eos.lobby.h");
        let token = h.next_delivery;
        h.next_delivery = h.next_delivery.wrapping_add(1);
        h.delivering
            .insert(token, (fail_id.clone(), false, vec![(3, 30)]));
        token
    };
    let mut retried = 0;
    begin_join(fail_id.clone(), 4, 40, || {
        retried += 1;
        Ok(())
    });
    assert_eq!(retried, 1);
    {
        let mut h = super::super::lock_sdk(&H, "eos.lobby.h");
        assert_eq!(h.delivering[&fail_token].2, vec![(3, 30)]);
        assert_eq!(h.joins[&fail_id], vec![(4, 40)]);
        h.delivering.remove(&fail_token);
        h.joins.remove(&fail_id);
        h.held.remove(&fail_id);
    }

    use std::sync::atomic::{AtomicI32, Ordering};
    static EMPTY_RES: AtomicI32 = AtomicI32::new(-1);
    unsafe extern "system" fn on_empty(info: *const abi::CompletionId) {
        // SAFETY: `complete` passes a valid `CompletionId` pointer.
        EMPTY_RES.store(unsafe { (*info).ResultCode }, Ordering::SeqCst);
    }
    let opts = abi::JoinLobbyByIdOptions {
        ApiVersion: 1,
        LobbyId: c"".as_ptr(),
        LocalUserId: 0,
    };
    // SAFETY: Stack-allocated `opts` with empty lobby ID completes with `INVALID_PARAMETERS`.
    unsafe { join_lobby_by_id(0, &opts, 1, on_empty as *const () as usize) };
    super::super::run_later();
    assert_eq!(EMPTY_RES.load(Ordering::SeqCst), INVALID_PARAMETERS);
}
