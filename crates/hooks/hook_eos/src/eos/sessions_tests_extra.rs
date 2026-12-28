//! Additional tests for EOS Sessions host addresses, invites, destroy cancellation, and search ops.

use super::events::{drop_local_session, should_drop_session};
use super::query_events::resolve_host_address;
use super::*;

#[test]
fn host_address_prefers_virtual_lan_ips_when_unset_or_redacted() {
    let own_vip = std::net::Ipv4Addr::new(10, 240, 0, 2);
    let peer_vip = std::net::Ipv4Addr::new(10, 240, 0, 3);
    let lan_ip = std::net::IpAddr::V4(std::net::Ipv4Addr::new(192, 168, 1, 25));

    assert_eq!(
        resolve_host_address(
            Some("192.168.1.10".into()),
            false,
            Some(false),
            None,
            Some(peer_vip),
            Some(lan_ip),
        ),
        "192.168.1.10"
    );
    assert_eq!(
        resolve_host_address(
            Some("203.0.113.9:7777".into()),
            true,
            Some(false),
            None,
            Some(peer_vip),
            Some(lan_ip),
        ),
        "10.240.0.3"
    );
    assert_eq!(
        resolve_host_address(None, false, Some(true), Some(own_vip), None, None),
        "10.240.0.2"
    );
    assert_eq!(
        resolve_host_address(None, false, Some(true), None, None, None),
        "127.0.0.1"
    );
    assert_eq!(
        resolve_host_address(None, false, Some(false), None, Some(peer_vip), Some(lan_ip)),
        "10.240.0.3"
    );
    assert_eq!(
        resolve_host_address(None, false, Some(false), None, None, Some(lan_ip)),
        "192.168.1.25"
    );
    assert_eq!(
        resolve_host_address(
            None,
            false,
            None,
            Some(own_vip),
            Some(peer_vip),
            Some(lan_ip)
        ),
        "127.0.0.1"
    );
}

#[test]
fn copy_by_invite_and_ui_event_return_details_and_guard_nulls() {
    let _guard = super::super::test_lock();
    let mut out = 0x1234usize;
    assert_eq!(
        // SAFETY: Null options pointer is rejected cleanly.
        unsafe { copy_by_invite(0, std::ptr::null(), &mut out) },
        INVALID_PARAMETERS
    );
    assert_eq!(
        // SAFETY: Null options pointer is rejected cleanly.
        unsafe { copy_by_ui_event(0, std::ptr::null(), &mut out) },
        INVALID_PARAMETERS
    );

    let peer = peerparty_core::PeerId([0x55; 16]);
    let mut l = Lobby::new(NS);
    l.id = "inv-sess-1".into();
    let (inv_id, ui_ev) = super::super::lock_sdk(&H, "eos.sessions.h")
        .invites
        .record("sinv", l, peer);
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
}

#[test]
fn destroy_session_cancels_pending_join_and_players_done_nulls_empty_slice() {
    let _guard = super::super::test_lock();
    use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};

    static PLAYERS_NULL: AtomicBool = AtomicBool::new(false);
    static PLAYERS_COUNT: AtomicU32 = AtomicU32::new(99);
    unsafe extern "system" fn on_players(info: *const RegisterInfo) {
        // SAFETY: `players_done` passes a valid `RegisterInfo` pointer.
        let info = unsafe { &*info };
        PLAYERS_NULL.store(info.Players.is_null(), Ordering::SeqCst);
        PLAYERS_COUNT.store(info.Count, Ordering::SeqCst);
    }
    players_done(on_players as *const () as usize, 0, SUCCESS, Vec::new());
    super::super::run_later();
    assert!(PLAYERS_NULL.load(Ordering::SeqCst));
    assert_eq!(PLAYERS_COUNT.load(Ordering::SeqCst), 0);

    static JOIN_A_RES: AtomicI32 = AtomicI32::new(-1);
    static DESTROY_RES: AtomicI32 = AtomicI32::new(-1);
    unsafe extern "system" fn on_join_a(info: *const abi::Completion) {
        // SAFETY: `done` passes a valid `Completion` pointer.
        JOIN_A_RES.store(unsafe { (*info).ResultCode }, Ordering::SeqCst);
    }
    unsafe extern "system" fn on_destroy(info: *const abi::Completion) {
        // SAFETY: `done` passes a valid `Completion` pointer.
        DESTROY_RES.store(unsafe { (*info).ResultCode }, Ordering::SeqCst);
    }

    {
        let mut h = super::super::lock_sdk(&H, "eos.sessions.h");
        h.joins.insert(
            "pending-sess-id".into(),
            vec![
                PendingJoin {
                    name: "sess-a".into(),
                    presence: false,
                    cb: on_join_a as *const () as usize,
                    cd: 1,
                },
                PendingJoin {
                    name: "sess-b".into(),
                    presence: false,
                    cb: 0,
                    cd: 2,
                },
            ],
        );
    }
    // SAFETY: Stack-allocated `PtrOptions` and static C string live for the call.
    unsafe {
        destroy_session(
            0,
            &abi::PtrOptions {
                ApiVersion: 1,
                Value: c"sess-a".as_ptr() as usize,
            },
            0x10,
            on_destroy as *const () as usize,
        );
    }
    super::super::run_later();
    assert_eq!(JOIN_A_RES.load(Ordering::SeqCst), NOT_FOUND);
    assert_eq!(DESTROY_RES.load(Ordering::SeqCst), SUCCESS);

    let remaining = super::super::lock_sdk(&H, "eos.sessions.h")
        .joins
        .remove("pending-sess-id")
        .unwrap_or_default();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].name, "sess-b");
}

#[test]
fn destroy_session_cancels_delivering_join_during_latency_window() {
    let _guard = super::super::test_lock();
    use std::sync::atomic::{AtomicI32, Ordering};

    static JOIN_RES: AtomicI32 = AtomicI32::new(-1);
    static DESTROY_RES: AtomicI32 = AtomicI32::new(-1);
    unsafe extern "system" fn on_join(info: *const abi::Completion) {
        // SAFETY: `done` passes a valid `Completion` pointer.
        JOIN_RES.store(unsafe { (*info).ResultCode }, Ordering::SeqCst);
    }
    unsafe extern "system" fn on_destroy(info: *const abi::Completion) {
        // SAFETY: `done` passes a valid `Completion` pointer.
        DESTROY_RES.store(unsafe { (*info).ResultCode }, Ordering::SeqCst);
    }

    let token = {
        let mut h = super::super::lock_sdk(&H, "eos.sessions.h");
        let token = h.next_delivery;
        h.next_delivery = h.next_delivery.wrapping_add(1);
        h.delivering.insert(
            token,
            (
                "delivering-sess-id".into(),
                vec![PendingJoin {
                    name: "delivering-sess".into(),
                    presence: false,
                    cb: on_join as *const () as usize,
                    cd: 1,
                }],
            ),
        );
        token
    };

    // SAFETY: Stack-allocated `PtrOptions` and static C string live for the call.
    unsafe {
        destroy_session(
            0,
            &abi::PtrOptions {
                ApiVersion: 1,
                Value: c"delivering-sess".as_ptr() as usize,
            },
            0x20,
            on_destroy as *const () as usize,
        );
    }
    super::super::run_later();
    assert_eq!(JOIN_RES.load(Ordering::SeqCst), NOT_FOUND);
    assert_eq!(DESTROY_RES.load(Ordering::SeqCst), SUCCESS);
    assert!(
        !super::super::lock_sdk(&H, "eos.sessions.h")
            .delivering
            .contains_key(&token)
    );
}

#[test]
fn should_drop_session_on_closed_or_local_removal_only() {
    use peerparty_core::MemberStatus;
    let me = peerparty_core::PeerId([0x11; 16]);
    let other = peerparty_core::PeerId([0x22; 16]);
    assert!(should_drop_session(me, other, MemberStatus::Closed));
    assert!(should_drop_session(me, me, MemberStatus::Kicked));
    assert!(should_drop_session(me, me, MemberStatus::Left));
    assert!(should_drop_session(me, me, MemberStatus::Disconnected));
    assert!(!should_drop_session(me, me, MemberStatus::Joined));
    assert!(!should_drop_session(me, other, MemberStatus::Kicked));
    assert!(!should_drop_session(me, other, MemberStatus::Left));
    assert!(!should_drop_session(me, other, MemberStatus::Disconnected));
}

#[test]
fn search_parameters_distinguish_comparison_ops_and_report_not_found() {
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
    let min_skill = abi::AttributeData {
        ApiVersion: 1,
        Key: c"skill".as_ptr(),
        Value: abi::AttrValue { AsInt64: 10 },
        ValueType: abi::ATTR_INT64,
    };
    let max_skill = abi::AttributeData {
        ApiVersion: 1,
        Key: c"skill".as_ptr(),
        Value: abi::AttrValue { AsInt64: 20 },
        ValueType: abi::ATTR_INT64,
    };
    assert_eq!(
        // SAFETY: Stack-allocated options and attribute data live for the call.
        unsafe {
            search_set_parameter(
                sh,
                &abi::SetParameterOptions {
                    ApiVersion: 1,
                    Parameter: &min_skill,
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
                    Parameter: &max_skill,
                    ComparisonOp: 5, // Le
                },
            )
        },
        SUCCESS
    );
    assert_eq!(
        crate::eos::lock_sdk(&H, "eos.sessions.h").search.searches[&sh]
            .query
            .filters
            .len(),
        2
    );
    assert_eq!(
        // SAFETY: Stack-allocated options and static C string live for the call.
        unsafe {
            search_remove_parameter(
                sh,
                &RemoveParameterOptions {
                    ApiVersion: 1,
                    Key: c"SKILL".as_ptr(),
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
                &RemoveParameterOptions {
                    ApiVersion: 1,
                    Key: c"SKILL".as_ptr(),
                    ComparisonOp: 3, // Ge already removed
                },
            )
        },
        NOT_FOUND
    );
    assert_eq!(
        crate::eos::lock_sdk(&H, "eos.sessions.h").search.searches[&sh]
            .query
            .filters
            .len(),
        1
    );
    // SAFETY: Releases the search handle created above.
    unsafe { search_release(sh) };
}

#[test]
fn preserve_live_session_attrs_keeps_state_and_registered_players() {
    let p1 = peerparty_core::PeerId([0x61; 16]);
    let p2 = peerparty_core::PeerId([0x62; 16]);

    let mut edited = Lobby::new(NS);
    set_hidden(&mut edited, KEY_STATE, STATE_PENDING.to_string());
    set_registered(&mut edited, &[p1]);
    peerparty_core::set_attr(
        &mut edited.attrs,
        Attr {
            key: "map".into(),
            value: Value::Str("arena".into()),
            public: true,
        },
    );

    let mut live = Lobby::new(NS);
    set_hidden(&mut live, KEY_STATE, STATE_IN_PROGRESS.to_string());
    set_registered(&mut live, &[p1, p2]);

    preserve_live_session_attrs(&mut edited, &live);
    assert_eq!(state(&edited), STATE_IN_PROGRESS);
    assert_eq!(registered(&edited), vec![p1, p2]);
    assert_eq!(
        edited.attr("map").map(|a| a.value.text()).as_deref(),
        Some("arena")
    );
}

#[test]
fn drop_local_session_cancels_in_flight_joins_and_delivering() {
    let _guard = super::super::test_lock();
    let id = "drop-both-sess".to_string();
    let other = "keep-other-sess".to_string();
    let token = {
        let mut h = super::super::lock_sdk(&H, "eos.sessions.h");
        h.joins.insert(
            id.clone(),
            vec![PendingJoin {
                name: "s1".into(),
                presence: false,
                cb: 11,
                cd: 101,
            }],
        );
        h.joins.insert(
            other.clone(),
            vec![PendingJoin {
                name: "s-other".into(),
                presence: false,
                cb: 33,
                cd: 303,
            }],
        );
        let token = h.next_delivery;
        h.next_delivery = h.next_delivery.wrapping_add(1);
        h.delivering.insert(
            token,
            (
                id.clone(),
                vec![PendingJoin {
                    name: "s2".into(),
                    presence: false,
                    cb: 22,
                    cd: 202,
                }],
            ),
        );
        token
    };
    let dropped = drop_local_session(&id);
    assert_eq!(dropped.len(), 2);
    let mut h = super::super::lock_sdk(&H, "eos.sessions.h");
    assert!(!h.joins.contains_key(&id));
    assert!(!h.delivering.contains_key(&token));
    assert!(h.joins.remove(&other).is_some());
}

#[test]
fn is_user_in_session_rejects_null_and_empty_session_name() {
    assert_eq!(
        // SAFETY: Stack-allocated `NameAndUser` with null session name is rejected cleanly.
        unsafe {
            is_user_in_session(
                0,
                &NameAndUser {
                    ApiVersion: 1,
                    SessionName: std::ptr::null(),
                    TargetUserId: 0,
                },
            )
        },
        INVALID_PARAMETERS
    );
    assert_eq!(
        // SAFETY: Stack-allocated `NameAndUser` with empty session name is rejected cleanly.
        unsafe {
            is_user_in_session(
                0,
                &NameAndUser {
                    ApiVersion: 1,
                    SessionName: c"".as_ptr(),
                    TargetUserId: 0,
                },
            )
        },
        INVALID_PARAMETERS
    );
}

#[test]
fn resolve_players_prefers_replicated_list_for_owner_and_shadow_for_non_owner() {
    let p1 = peerparty_core::PeerId([0x11; 16]);
    let p2 = peerparty_core::PeerId([0x22; 16]);
    let p3 = peerparty_core::PeerId([0x33; 16]);

    let mut l = Lobby::new(NS);
    l.id = "sess-reg-1".into();
    set_registered(&mut l, &[p1, p2]);
    let shadow = vec![p1, p3];

    // Owner always uses host-replicated registered(l), ignoring stale shadow.
    assert_eq!(
        query_events::resolve_players(&l, true, Some(&shadow)),
        vec![p1, p2]
    );
    // Non-owner uses local shadow when present until cleared by host LobbyUpdated.
    assert_eq!(
        query_events::resolve_players(&l, false, Some(&shadow)),
        vec![p1, p3]
    );
    // Once shadow is cleared, non-owner observes host-replicated registered(l).
    assert_eq!(query_events::resolve_players(&l, false, None), vec![p1, p2]);
}

#[test]
fn set_registered_matches_hex_join_for_empty_single_and_multiple_peers() {
    let expected = |players: &[peerparty_core::PeerId]| {
        players
            .iter()
            .map(peerparty_core::PeerId::hex)
            .collect::<Vec<_>>()
            .join(",")
    };
    let p1 = peerparty_core::PeerId([
        0x00, 0x01, 0x0a, 0x0f, 0x10, 0x1a, 0x7f, 0x80, 0x99, 0xa0, 0xab, 0xcd, 0xef, 0xf0, 0xfe,
        0xff,
    ]);
    let p2 = peerparty_core::PeerId([0x11; 16]);
    let p3 = peerparty_core::PeerId([0x22; 16]);

    for players in [&[][..], &[p1][..], &[p1, p2, p3][..]] {
        let mut l = Lobby::new(NS);
        l.id = "sess-reg-hex".into();
        set_registered(&mut l, players);
        assert_eq!(
            hidden(&l, KEY_REGISTERED).as_deref(),
            Some(expected(players).as_str())
        );
        assert_eq!(registered(&l), players);
    }
}
