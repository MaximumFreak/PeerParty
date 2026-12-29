use super::*;

#[test]
fn parses_stream_open_stanzas_and_close() {
    let mut buf = b"<?xml version='1.0'?>\
        <stream:stream to='chat.services.gearboxsoftware.com' version='1.0'>\
        <starttls xmlns='urn:ietf:params:xml:ns:xmpp-tls'/>\
        <iq type='get' id='p1'><ping xmlns='urn:xmpp:ping'/></iq>\
        </stream:stream>"
        .to_vec();
    assert_eq!(next_xml_event(&mut buf), Some(XmlEvent::StreamOpen));
    assert_eq!(
        next_xml_event(&mut buf),
        Some(XmlEvent::Stanza(
            "<starttls xmlns='urn:ietf:params:xml:ns:xmpp-tls'/>".into()
        ))
    );
    assert_eq!(
        next_xml_event(&mut buf),
        Some(XmlEvent::Stanza(
            "<iq type='get' id='p1'><ping xmlns='urn:xmpp:ping'/></iq>".into()
        ))
    );
    assert_eq!(next_xml_event(&mut buf), Some(XmlEvent::StreamClose));
    assert_eq!(next_xml_event(&mut buf), None);
}

#[test]
fn rejects_excessive_xml_nesting_depth() {
    let mut deep = String::new();
    for _ in 0..40 {
        deep.push_str("<a>");
    }
    for _ in 0..40 {
        deep.push_str("</a>");
    }
    let mut buf = deep.into_bytes();
    assert_eq!(next_xml_event(&mut buf), Some(XmlEvent::Invalid));
}

#[test]
fn sasl_bind_ping_and_muc_flow() {
    let mut state = SessionState::new();
    // base64("\0shift_42\0secret") = "AHNoaWZ0XzQyAHNlY3JldA=="
    let auth = "<auth xmlns='urn:ietf:params:xml:ns:xmpp-sasl' mechanism='PLAIN'>AHNoaWZ0XzQyAHNlY3JldA==</auth>";
    let Action::Reply(ok) = handle_stanza(&mut state, auth) else {
        panic!("expected reply");
    };
    assert!(ok.contains("<success"));
    assert_eq!(state.authed_user, "shift_42");

    let bind = "<iq type='set' id='b1'><bind xmlns='urn:ietf:params:xml:ns:xmpp-bind'><resource>res1</resource></bind></iq>";
    let Action::Reply(bound) = handle_stanza(&mut state, bind) else {
        panic!("expected reply");
    };
    assert!(bound.contains("shift_42@chat.services.gearboxsoftware.com/res1"));
    assert_eq!(state.stage, Stage::Bound);

    let ping = "<iq type='get' id='p9'><ping xmlns='urn:xmpp:ping'/></iq>";
    let Action::Reply(pong) = handle_stanza(&mut state, ping) else {
        panic!("expected reply");
    };
    assert!(pong.contains("type='result'") && pong.contains("id='p9'"));

    let join = "<presence to='lobby1@hangouts.chat.services.gearboxsoftware.com/shift_42'><x xmlns='http://jabber.org/protocol/muc'/></presence>";
    let Action::Reply(joined) = handle_stanza(&mut state, join) else {
        panic!("expected reply");
    };
    assert!(joined.contains("status code='110'"));
    assert!(
        state
            .rooms
            .contains_key("lobby1@hangouts.chat.services.gearboxsoftware.com")
    );
}

#[test]
fn rewrites_from_and_to_without_duplicating_attributes() {
    let raw = "<message from='old@x' to='target@y' type='chat'><body>hi</body></message>";
    let out = rewrite_from_and_to(
        raw,
        "a@chat.services.gearboxsoftware.com/r",
        "b@chat.services.gearboxsoftware.com/r",
    );
    assert!(out.contains("from='a@chat.services.gearboxsoftware.com/r'"));
    assert!(out.contains("to='b@chat.services.gearboxsoftware.com/r'"));
    assert!(!out.contains("old@x"));
    assert!(!out.contains("target@y"));
    assert!(out.contains("<body>hi</body>"));
}

#[test]
fn handles_self_closing_presence_and_malformed_attrs() {
    assert_eq!(extract_attr("<presence/>", "to"), None);
    assert_eq!(extract_attr("<presence/>", "type"), None);
    assert_eq!(extract_attr("<a ==/>", "x"), None);
    assert_eq!(
        extract_attr("<a b=unquoted id='ok'/>", "id"),
        Some("ok".into())
    );
    let mut state = SessionState::new();
    let Action::Reply(_) = handle_stanza(&mut state, "<presence/>") else {
        panic!("expected reply");
    };
    assert!(state.initial_presence_sent);
    assert!(
        state
            .last_presence
            .as_deref()
            .is_some_and(|p| p.contains("from='"))
    );
}

#[test]
fn self_presence_echo_uses_bare_jid_from_and_preserves_id() {
    let mut state = SessionState::new();
    let req = "<presence id=\"ack-42\"><show>chat</show><status>ok</status></presence>";
    let Action::Reply(reply) = handle_stanza(&mut state, req) else {
        panic!("expected reply");
    };
    assert!(reply.contains("id=\"ack-42\""), "reply={reply}");
    assert!(
        reply.contains(&format!("from='{}'", state.bare_jid)),
        "expected bare JID in from, got: {reply}"
    );
    assert!(
        reply.contains(&format!("to='{}'", state.full_jid)),
        "expected full JID in to, got: {reply}"
    );
}

#[test]
fn stun_binding_response_encodes_xor_mapped_and_rejects_invalid() {
    let mut req = vec![0x00, 0x01, 0x00, 0x00, 0x21, 0x12, 0xA4, 0x42];
    req.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
    let from: SocketAddr = "127.80.1.2:43210".parse().unwrap();
    let resp = stun_binding_response(&req, from).expect("valid stun response");
    assert_eq!(resp.len(), 44);
    assert_eq!(&resp[0..4], &[0x01, 0x01, 0x00, 0x18]);
    assert_eq!(&resp[4..20], &req[4..20]);
    // XOR-MAPPED-ADDRESS port & IP decode back to `from`.
    let xport = u16::from_be_bytes([resp[26], resp[27]]) ^ 0x2112;
    assert_eq!(xport, 43210);
    assert_eq!(
        [
            resp[28] ^ 0x21,
            resp[29] ^ 0x12,
            resp[30] ^ 0xA4,
            resp[31] ^ 0x42
        ],
        [127, 80, 1, 2]
    );
    // Rejects short packet, wrong magic, wrong type, and IPv6.
    assert!(stun_binding_response(&req[..19], from).is_none());
    let mut bad_magic = req.clone();
    bad_magic[4] = 0x00;
    assert!(stun_binding_response(&bad_magic, from).is_none());
    let mut bad_type = req.clone();
    bad_type[1] = 0x02;
    assert!(stun_binding_response(&bad_type, from).is_none());
    let v6: SocketAddr = "[::1]:1234".parse().unwrap();
    assert!(stun_binding_response(&req, v6).is_none());
}

#[test]
fn sasl_empty_sanitized_user_preserves_default_jid_and_unavailable_clears_presence() {
    let mut state = SessionState::new();
    let default_user = state.authed_user.clone();
    // base64("\0!!!\0pw") = "ACEhIQBwdw=="
    let auth =
        "<auth xmlns='urn:ietf:params:xml:ns:xmpp-sasl' mechanism='PLAIN'>ACEhIQBwdw==</auth>";
    let _ = handle_stanza(&mut state, auth);
    assert_eq!(state.authed_user, default_user);
    assert!(!state.bare_jid.starts_with('@'));

    let _ = handle_stanza(&mut state, "<presence><show>chat</show></presence>");
    assert!(state.last_presence.is_some());
    let _ = handle_stanza(&mut state, "<presence type='unavailable'/>");
    assert!(state.last_presence.is_none());
}

#[test]
fn muc_room_lookup_is_case_insensitive_and_xml_helpers_handle_edge_cases() {
    let mut state = SessionState::new();
    let join = "<presence to='RoomOne@hangouts.chat.services.gearboxsoftware.com/me'><x xmlns='http://jabber.org/protocol/muc'/></presence>";
    let _ = handle_stanza(&mut state, join);
    let peer = PeerId([9; 16]);
    let msg = "<message type='groupchat' to='roomone@hangouts.chat.services.gearboxsoftware.com'><body>hi</body></message>";
    let delivered = format_incoming_lan_stanza(&state, peer, msg.as_bytes());
    assert!(delivered.is_some(), "case-insensitive room match expected");

    assert_eq!(
        extract_element_text(
            "<iq><resources>wrong</resources><resource>ok</resource></iq>",
            "resource"
        )
        .as_deref(),
        Some("ok")
    );
    let stripped = strip_attr("<message from=unquoted to='b' id='1'", "from");
    assert_eq!(stripped, "<message to='b' id='1'");
}

#[test]
fn is_hangouts_jid_and_push_roster_item_preserve_parity() {
    assert!(is_hangouts_jid(&format!(
        "room@{XMPP_HANGOUTS_DOMAIN}/nick"
    )));
    assert!(is_hangouts_jid(&format!(
        "ROOM@{}/nick",
        XMPP_HANGOUTS_DOMAIN.to_ascii_uppercase()
    )));
    assert!(!is_hangouts_jid(XMPP_HANGOUTS_DOMAIN));
    assert!(!is_hangouts_jid("peer@example.com/res"));
    assert!(!is_hangouts_jid(""));

    let mut items = String::new();
    push_roster_item(&mut items, "shift_1@chat.local", "A&B's <Nick>");
    assert_eq!(
        items,
        "<item jid='shift_1@chat.local' name='A&amp;B&apos;s &lt;Nick&gt;' subscription='both'/>"
    );
}

#[test]
fn xmpp_chan_request_accepts_known_peer_on_xmpp_socket_only() {
    let peer = PeerId([7; 16]);
    let xmpp_req = peerparty_core::Event::ChanRequest {
        peer,
        socket: XMPP_SOCKET.into(),
    };
    assert!(is_xmpp_chan_request(&xmpp_req));
    assert_eq!(
        chan_request_to_accept(&xmpp_req, |_| true),
        Some((peer, XMPP_SOCKET))
    );
    assert_eq!(chan_request_to_accept(&xmpp_req, |_| false), None);

    let other_req = peerparty_core::Event::ChanRequest {
        peer,
        socket: "other:socket".into(),
    };
    assert!(!is_xmpp_chan_request(&other_req));
    assert_eq!(chan_request_to_accept(&other_req, |_| true), None);

    let left = peerparty_core::Event::PeerLeft(peer);
    assert!(!is_xmpp_chan_request(&left));
    assert_eq!(chan_request_to_accept(&left, |_| true), None);
}
