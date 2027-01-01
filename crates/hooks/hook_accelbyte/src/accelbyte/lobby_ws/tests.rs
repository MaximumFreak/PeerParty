use peerparty_core::{Lobby, Member, MemberStatus};

use super::super::GAME_SESSION_NS;
use super::pump::{bind_notif_sender, party_member_notif_kind};
use super::*;

static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn parses_and_encodes_lobby_text_frames() {
    let raw = "type: setSessionAttributeRequest\nid: req-1\nkey: map\nvalue: arena\n";
    let parsed = parse_lobby_message(raw);
    assert_eq!(
        parsed.get("type").map(String::as_str),
        Some("setSessionAttributeRequest")
    );
    assert_eq!(parsed.get("id").map(String::as_str), Some("req-1"));
    assert_eq!(parsed.get("key").map(String::as_str), Some("map"));
    assert_eq!(parsed.get("value").map(String::as_str), Some("arena"));

    let enc = encode_lobby_message(&[("type", "test"), ("val", "a\nb\rc")]);
    assert_eq!(enc, "type: test\nval: abc\n");
}

#[test]
fn session_attribute_and_channel_requests_reply_with_code_zero() {
    let _lock = TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let set_reply =
        handle_lobby_message("type: setSessionAttributeRequest\nid: 42\nkey: region\nvalue: lan\n")
            .unwrap();
    let p = parse_lobby_message(&set_reply);
    assert_eq!(
        p.get("type").map(String::as_str),
        Some("setSessionAttributeResponse")
    );
    assert_eq!(p.get("id").map(String::as_str), Some("42"));
    assert_eq!(p.get("code").map(String::as_str), Some("0"));

    let get_reply =
        handle_lobby_message("type: getSessionAttributeRequest\nid: 43\nkey: region\n").unwrap();
    let gp = parse_lobby_message(&get_reply);
    assert_eq!(gp.get("value").map(String::as_str), Some("lan"));
}

#[test]
fn waiters_clean_up_on_drop_and_deliver_early_search_results() {
    let _lock = TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let lobby_id = "waiter-drop-test-lobby";
    {
        let _w = register_join_waiter(lobby_id);
        let st = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws");
        assert!(st.join_waiters.contains_key(lobby_id));
    }
    {
        let st = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws");
        assert!(!st.join_waiters.contains_key(lobby_id));
    }

    let sid = 987_654_321u64;
    {
        let mut l = Lobby::new(GAME_SESSION_NS);
        l.id = "early-sess".into();
        searches().complete(sid, vec![l]);
    }
    let waiter = register_search_waiter(sid);
    let got = waiter.recv_timeout(Duration::from_millis(50)).unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].id, "early-sess");
}

#[test]
fn insert_match_ticket_prunes_matched_tickets_when_full() {
    let _lock = TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let prefix = "prune-test-";
    for i in 0..MAX_TICKETS {
        let tid = format!("{prefix}{i}");
        assert!(insert_match_ticket(MatchTicket {
            ticket_id: tid,
            match_pool: "quick".into(),
            namespace: "ns".into(),
            lobby_id: format!("mm-{i}"),
            created_at: String::new(),
            min_players: 2,
            max_players: 4,
            attributes_json: "{}".into(),
            matched_session_id: Some(format!("sess-{i}")),
        }));
    }
    let extra = format!("{prefix}extra");
    assert!(insert_match_ticket(MatchTicket {
        ticket_id: extra.clone(),
        match_pool: "quick".into(),
        namespace: "ns".into(),
        lobby_id: "mm-extra".into(),
        created_at: String::new(),
        min_players: 2,
        max_players: 4,
        attributes_json: "{}".into(),
        matched_session_id: None,
    }));
    assert!(remove_match_ticket(&extra).is_some());
}

#[test]
fn broadcast_raw_shares_arc_across_max_sockets_and_skips_dropped() {
    let mut txs = Vec::with_capacity(MAX_SOCKETS);
    let mut active_rxs = Vec::with_capacity(MAX_SOCKETS);
    for i in 0..MAX_SOCKETS {
        let (tx, rx) = mpsc::sync_channel(SOCKET_QUEUE_CAP);
        txs.push((i as u64, tx));
        active_rxs.push(rx);
    }

    let payload = format!("type: testNotif\npayload: {}\n", "a".repeat(4096));
    assert!(broadcast_to_sockets(&txs, payload.clone()).is_empty());
    let mut first: Option<Arc<str>> = None;
    for rx in &active_rxs {
        let Out::Text(msg) = rx.try_recv().expect("expected broadcast message");
        assert_eq!(&*msg, payload.as_str());
        if let Some(f) = &first {
            assert!(Arc::ptr_eq(f, &msg));
        } else {
            first = Some(msg);
        }
    }
    drop(first);

    // Drop half the receivers and verify active sockets still receive shared Arc<str>.
    let kept: Vec<_> = active_rxs
        .into_iter()
        .enumerate()
        .filter_map(|(i, rx)| if i % 2 == 0 { Some(rx) } else { None })
        .collect();
    let payload2 = format!("type: testNotif\npayload: {}\n", "b".repeat(4096));
    let dead = broadcast_to_sockets(&txs, payload2.clone());
    assert_eq!(dead.len(), MAX_SOCKETS - kept.len());
    let mut delivered = Vec::with_capacity(kept.len());
    for rx in &kept {
        let Out::Text(msg) = rx.try_recv().expect("active socket should receive message");
        assert_eq!(&*msg, payload2.as_str());
        delivered.push(msg);
    }
    if let Some(f) = delivered.first() {
        assert_eq!(Arc::strong_count(f), kept.len());
        assert!(delivered.iter().all(|m| Arc::ptr_eq(f, m)));
    }
}

#[test]
fn encode_lobby_message_handles_clean_dirty_utf8_and_empty() {
    assert_eq!(encode_lobby_message(&[]), "");

    let clean = encode_lobby_message(&[
        ("type", "messageNotif"),
        ("id", "req-100"),
        ("topic", "OnSessionMembersChanged"),
        ("payload", "eyJvayI6dHJ1ZX0="),
        ("sentAt", "2026-12-26T16:26:33Z"),
        ("code", "0"),
    ]);
    assert_eq!(
        clean,
        concat!(
            "type: messageNotif\n",
            "id: req-100\n",
            "topic: OnSessionMembersChanged\n",
            "payload: eyJvayI6dHJ1ZX0=\n",
            "sentAt: 2026-12-26T16:26:33Z\n",
            "code: 0\n",
        ),
    );
    assert_eq!(clean.capacity(), clean.len());

    let dirty = encode_lobby_message(&[
        ("cr", "ab\rcd"),
        ("lf", "ef\ngh"),
        ("crlf", "ij\r\nkl"),
        ("only", "\r\n\r\n"),
    ]);
    assert_eq!(dirty, "cr: abcd\nlf: efgh\ncrlf: ijkl\nonly: \n");

    let utf8 = encode_lobby_message(&[
        ("clean_utf8", "caf\u{00e9} \u{65e5}\u{672c}\u{8a9e}"),
        ("dirty_utf8", "h\u{00e9}\r\nllo \u{1f389}\rworld\n!"),
    ]);
    assert_eq!(
        utf8,
        concat!(
            "clean_utf8: caf\u{00e9} \u{65e5}\u{672c}\u{8a9e}\n",
            "dirty_utf8: h\u{00e9}llo \u{1f389}world!\n",
        ),
    );
}

#[test]
fn bracketed_helpers_match_join_for_empty_single_and_multiple() {
    assert_eq!(handlers::join_bracketed(&[]), "[]");
    let single = vec!["u1".to_string()];
    let single_out = handlers::join_bracketed(&single);
    assert_eq!(single_out, "[u1]");
    assert_eq!(single_out.capacity(), single_out.len());
    let multi = vec!["u1".to_string(), "u2".to_string(), "u3".to_string()];
    let joined = handlers::join_bracketed(&multi);
    assert_eq!(joined, "[u1,u2,u3]");
    assert_eq!(joined.capacity(), joined.len());

    assert_eq!(handlers::repeat_bracketed("online", 0), "[]");
    assert_eq!(handlers::repeat_bracketed("", 0), "[]");
    let one_online = handlers::repeat_bracketed("online", 1);
    assert_eq!(one_online, "[online]");
    assert_eq!(one_online.capacity(), one_online.len());
    let many_online = handlers::repeat_bracketed("online", 3);
    assert_eq!(many_online, "[online,online,online]");
    assert_eq!(many_online.capacity(), many_online.len());
    let one_empty = handlers::repeat_bracketed("", 1);
    assert_eq!(one_empty, "[]");
    assert_eq!(one_empty.capacity(), one_empty.len());
    let many_empty = handlers::repeat_bracketed("", 3);
    assert_eq!(many_empty, "[,,]");
    assert_eq!(many_empty.capacity(), many_empty.len());
}

#[test]
fn friends_list_and_status_requests_return_bracketed_fields() {
    let _lock = TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(list_reply) = handle_lobby_message("type: listOfFriendsRequest\nid: fl-1\n") else {
        panic!("expected listOfFriendsResponse");
    };
    let lp = parse_lobby_message(&list_reply);
    assert_eq!(
        lp.get("type").map(String::as_str),
        Some("listOfFriendsResponse")
    );
    assert_eq!(lp.get("id").map(String::as_str), Some("fl-1"));
    assert_eq!(lp.get("code").map(String::as_str), Some("0"));
    let Some(list_ids) = lp.get("friendsId") else {
        panic!("missing friendsId field");
    };
    assert!(list_ids.starts_with('[') && list_ids.ends_with(']'));

    let Some(status_reply) = handle_lobby_message("type: friendsStatusRequest\nid: fs-1\n") else {
        panic!("expected friendsStatusResponse");
    };
    let sp = parse_lobby_message(&status_reply);
    assert_eq!(
        sp.get("type").map(String::as_str),
        Some("friendsStatusResponse")
    );
    assert_eq!(sp.get("id").map(String::as_str), Some("fs-1"));
    assert_eq!(sp.get("code").map(String::as_str), Some("0"));
    for field in ["friendsId", "availability", "activity", "lastSeenAt"] {
        let Some(val) = sp.get(field) else {
            panic!("missing {field} field");
        };
        assert!(val.starts_with('[') && val.ends_with(']'));
    }
}

#[test]
fn party_info_fields_member_list_matches_legacy_for_empty_single_and_sixteen() {
    let make_member = |seed: u8| Member {
        id: peerparty_core::PeerId([seed; 16]),
        attrs: Vec::new(),
    };
    let legacy = |members: &[Member]| -> String {
        let ids: Vec<String> = members
            .iter()
            .map(|m| super::super::auth::peer_user_id(m.id))
            .collect();
        format!("[{}]", ids.join(","))
    };

    for count in [0usize, 1, 16] {
        let members: Vec<Member> = (0u8..16).take(count).map(make_member).collect();
        let expected = legacy(&members);
        let got = handlers::join_bracketed_members(&members);
        assert_eq!(got, expected);
        assert_eq!(got.capacity(), got.len());

        let mut lobby = Lobby::new(PARTY_NS);
        lobby.id = "party-1".into();
        lobby.owner = peerparty_core::PeerId([0xAB; 16]);
        lobby.members = members;

        let resp = handlers::party_info_fields("partyInfoResponse", "pi-1", &lobby);
        let parsed = parse_lobby_message(&resp);
        assert_eq!(
            parsed.get("type").map(String::as_str),
            Some("partyInfoResponse")
        );
        assert_eq!(parsed.get("id").map(String::as_str), Some("pi-1"));
        assert_eq!(parsed.get("code").map(String::as_str), Some("0"));
        assert_eq!(parsed.get("partyId").map(String::as_str), Some("party-1"));
        assert_eq!(
            parsed.get("leaderId").map(String::as_str),
            Some(super::super::auth::peer_user_id(lobby.owner).as_str())
        );
        assert_eq!(
            parsed.get("members").map(String::as_str),
            Some(expected.as_str())
        );
        assert_eq!(parsed.get("invitees").map(String::as_str), Some("[]"));
        assert_eq!(
            parsed.get("invitationToken").map(String::as_str),
            Some("party-1")
        );
    }

    // Verify nibble hex formatting matches legacy output for varied byte patterns.
    let varied = [Member {
        id: peerparty_core::PeerId([
            0x00, 0x01, 0x09, 0x0a, 0x0f, 0x10, 0x9f, 0xa0, 0xab, 0xcd, 0xef, 0xf0, 0xfe, 0xff,
            0x00, 0x0f,
        ]),
        attrs: Vec::new(),
    }];
    let got_varied = handlers::join_bracketed_members(&varied);
    assert_eq!(got_varied, legacy(&varied));
    assert_eq!(got_varied.len(), 34);
    assert_eq!(got_varied.capacity(), 34);
}

#[test]
fn pending_mm_leaves_gate_handles_empty_unexpired_boundary_partial_and_out_of_order() {
    let base = Instant::now();
    let mut st = LobbyState::default();

    // Empty queue stays None and returns empty without scanning.
    assert_eq!(st.next_leave, None);
    assert!(st.take_due_mm_leaves(base).is_empty());
    assert_eq!(st.next_leave, None);

    // Out-of-order pushes always keep next_leave at the earliest Instant.
    let t1 = base + Duration::from_millis(100);
    let t2 = base + Duration::from_millis(200);
    let t3 = base + Duration::from_millis(300);
    st.schedule_mm_leave(t3, "late".into());
    assert_eq!(st.next_leave, Some(t3));
    st.schedule_mm_leave(t1, "early".into());
    assert_eq!(st.next_leave, Some(t1));
    st.schedule_mm_leave(t2, "mid".into());
    assert_eq!(st.next_leave, Some(t1));

    // Unexpired fast-path (now < next_leave) leaves everything intact.
    assert!(
        st.take_due_mm_leaves(t1 - Duration::from_millis(1))
            .is_empty()
    );
    assert_eq!(st.next_leave, Some(t1));
    assert_eq!(st.pending_mm_leaves.len(), 3);

    // Exact boundary (now == due_at) drains the due item and advances next_leave to t2.
    assert_eq!(st.take_due_mm_leaves(t1), vec!["early".to_string()]);
    assert_eq!(st.next_leave, Some(t2));
    assert_eq!(st.pending_mm_leaves.len(), 2);

    // Unexpired before t2 does not drain remaining entries.
    assert!(
        st.take_due_mm_leaves(t2 - Duration::from_millis(1))
            .is_empty()
    );
    assert_eq!(st.next_leave, Some(t2));

    // Pushing a new item due before t2 pulls next_leave backward.
    let t1b = t1 + Duration::from_millis(50);
    st.schedule_mm_leave(t1b, "urgent".into());
    assert_eq!(st.next_leave, Some(t1b));

    // Partial drain covering both t1b and t2 advances next_leave to t3.
    let drained = st.take_due_mm_leaves(t2);
    assert_eq!(drained, vec!["mid".to_string(), "urgent".to_string()]);
    assert_eq!(st.next_leave, Some(t3));
    assert_eq!(st.pending_mm_leaves.len(), 1);

    // Final drain clears next_leave back to None.
    assert_eq!(
        st.take_due_mm_leaves(t3 + Duration::from_millis(10)),
        vec!["late".to_string()]
    );
    assert_eq!(st.next_leave, None);
    assert!(st.pending_mm_leaves.is_empty());
}

#[test]
fn register_join_waiter_same_lobby_evicts_oldest_waiter() {
    let _lock = TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws");
        st.join_waiters.clear();
        st.join_waiter_order.clear();
    }
    let mut guards = Vec::with_capacity(MAX_WAITERS_PER_LOBBY + 1);
    for _ in 0..=MAX_WAITERS_PER_LOBBY {
        guards.push(register_join_waiter("ab-same-lobby"));
    }
    let first_token = guards[0].token;
    let second_token = guards[1].token;
    let last_token = guards[MAX_WAITERS_PER_LOBBY].token;
    {
        let st = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws");
        let list = st.join_waiters.get("ab-same-lobby");
        assert_eq!(list.map(|q| q.len()), Some(MAX_WAITERS_PER_LOBBY));
        if let Some(q) = list {
            assert!(!q.iter().any(|(tok, _)| *tok == first_token));
            assert_eq!(q.front().map(|(tok, _)| *tok), Some(second_token));
            assert_eq!(q.back().map(|(tok, _)| *tok), Some(last_token));
        }
    }
    drop(guards);
    let st = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws");
    assert!(st.join_waiters.is_empty());
    assert!(st.join_waiter_order.is_empty());
}

#[test]
fn register_join_waiter_evicts_oldest_lobby_fifo() {
    let _lock = TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws");
        st.join_waiters.clear();
        st.join_waiter_order.clear();
    }
    let mut guards = Vec::with_capacity(MAX_PENDING_JOINS + 1);
    for i in 0..=MAX_PENDING_JOINS {
        guards.push(register_join_waiter(&format!("fifo-lobby-{i}")));
    }
    {
        let st = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws");
        assert_eq!(st.join_waiters.len(), MAX_PENDING_JOINS);
        assert_eq!(st.join_waiter_order.len(), MAX_PENDING_JOINS);
        assert!(!st.join_waiters.contains_key("fifo-lobby-0"));
        assert!(st.join_waiters.contains_key("fifo-lobby-1"));
        assert!(
            st.join_waiters
                .contains_key(&format!("fifo-lobby-{MAX_PENDING_JOINS}"))
        );
    }
    drop(guards);
    let st = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws");
    assert!(st.join_waiters.is_empty());
    assert!(st.join_waiter_order.is_empty());
}

#[test]
fn bind_notif_sender_requires_object_and_strips_spoofed_keys() {
    assert!(bind_notif_sender(&Json::Null, "peer-a").is_none());
    assert!(bind_notif_sender(&Json::str("bad"), "peer-a").is_none());
    assert!(bind_notif_sender(&Json::Arr(vec![]), "peer-a").is_none());

    let spoofed = Json::obj(vec![
        ("SessionID", Json::str("s-1")),
        ("SenderID", Json::str("spoof-upper")),
        ("senderId", Json::str("spoof-camel")),
    ]);
    let bound = bind_notif_sender(&spoofed, "verified-peer").expect("object payload");
    assert_eq!(bound.get_str("SessionID"), Some("s-1"));
    assert_eq!(bound.get_str("SenderID"), Some("verified-peer"));
    assert_eq!(bound.get_str("senderId"), None);
}

#[test]
fn party_member_notif_kind_does_not_emit_leave_on_promoted() {
    assert_eq!(
        party_member_notif_kind(MemberStatus::Joined),
        Some("partyJoinNotif")
    );
    assert_eq!(
        party_member_notif_kind(MemberStatus::Left),
        Some("partyLeaveNotif")
    );
    assert_eq!(
        party_member_notif_kind(MemberStatus::Disconnected),
        Some("partyLeaveNotif")
    );
    assert_eq!(
        party_member_notif_kind(MemberStatus::Kicked),
        Some("partyLeaveNotif")
    );
    assert_eq!(party_member_notif_kind(MemberStatus::Promoted), None);
    assert_eq!(party_member_notif_kind(MemberStatus::Closed), None);
}

#[test]
fn party_chat_checks_ws_party_id_and_joined_parties() {
    use super::pump::{party_ids_for_chat, peer_in_any_party};

    let empty = HashSet::new();
    let ids_empty = party_ids_for_chat(None, &empty);
    assert!(ids_empty.is_empty());
    assert!(!peer_in_any_party(&ids_empty, |_| true));

    let mut joined = HashSet::new();
    joined.insert("rest-party-1".to_string());
    let ids_rest = party_ids_for_chat(None, &joined);
    assert_eq!(ids_rest, vec!["rest-party-1".to_string()]);
    assert!(peer_in_any_party(&ids_rest, |pid| pid == "rest-party-1"));
    assert!(!peer_in_any_party(&ids_rest, |pid| pid == "other-party"));

    joined.insert("ws-party-1".to_string());
    let ids_both = party_ids_for_chat(Some("ws-party-1"), &joined);
    assert_eq!(ids_both.len(), 2);
    assert_eq!(ids_both[0], "ws-party-1");
    assert!(ids_both.iter().any(|p| p == "rest-party-1"));
    assert!(peer_in_any_party(&ids_both, |pid| pid == "rest-party-1"));
    assert!(peer_in_any_party(&ids_both, |pid| pid == "ws-party-1"));
    assert!(!peer_in_any_party(&ids_both, |_| false));
}

#[test]
fn select_matchmaking_peers_skips_when_local_peer_is_truncated_out() {
    use super::super::MM_NS;
    use super::pump::select_matchmaking_peers;
    use peerparty_core::{Attr, PeerId, Value};

    let make_mm_lobby = |owner: u8, tid: &str| {
        let mut lobby = Lobby::new(MM_NS);
        lobby.id = format!("mm-{tid}");
        lobby.owner = PeerId([owner; 16]);
        lobby.attrs = vec![
            Attr {
                key: "match_pool".into(),
                value: Value::Str("ranked".into()),
                public: true,
            },
            Attr {
                key: "ticket_id".into(),
                value: Value::Str(tid.into()),
                public: true,
            },
        ];
        lobby
    };

    let ticket = MatchTicket {
        ticket_id: "self-t".into(),
        match_pool: "ranked".into(),
        namespace: "ns".into(),
        lobby_id: "mm-self".into(),
        created_at: String::new(),
        min_players: 2,
        max_players: 2,
        attributes_json: "{}".into(),
        matched_session_id: None,
    };
    let found = vec![
        make_mm_lobby(1, "t1"),
        make_mm_lobby(2, "t2"),
        make_mm_lobby(3, "t3"),
    ];

    // Local peer with higher PeerId is truncated out of cap=2; must return None.
    assert!(select_matchmaking_peers(PeerId([4; 16]), &ticket, &found).is_none());

    // Local peer within lowest cap=2 peers still matches with sorted PeerIds.
    let selected = select_matchmaking_peers(PeerId([2; 16]), &ticket, &found)
        .expect("local peer within cap should match");
    assert_eq!(selected.len(), 2);
    assert_eq!(selected[0], (PeerId([1; 16]), "t1".to_string()));
    assert_eq!(selected[1], (PeerId([2; 16]), "t2".to_string()));
}
