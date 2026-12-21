use super::*;

#[test]
fn party_create_metadata_promote_and_leave() {
    let (c1, b1) = handle_parties(
        "POST",
        "/api/parties",
        r#"{"restriction":"Open","maxSize":4}"#,
    );
    assert_eq!(c1, 200);
    let j1 = Json::parse(&b1).expect("json");
    let id = j1.get_str("id").expect("id").to_string();

    let (c2, b2) = handle_parties(
        "PUT",
        &format!("/api/parties/{id}/metadata"),
        r#"{"restriction":"Closed","maxSize":2}"#,
    );
    assert_eq!(c2, 200);
    assert_eq!(
        Json::parse(&b2).expect("json").get_str("restriction"),
        Some("Closed")
    );

    let (c3, _) = handle_parties("DELETE", &format!("/api/parties/{id}/members"), "{}");
    assert_eq!(c3, 200);
}

#[test]
fn presence_and_chat_roundtrip() {
    let (c1, b1) = handle_presence(
        "PUT",
        "/api/players/1001/presence/status",
        r#"{"status":"Away","description":"In Menu"}"#,
    );
    assert_eq!(c1, 200);
    assert_eq!(
        Json::parse(&b1).expect("json").get_str("status"),
        Some("Away")
    );

    let (c2, b2) = handle_chat(
        "POST",
        "/object/chatV2/1001/messages",
        r#"{"roomId":"r1","content":"hello lan"}"#,
    );
    assert_eq!(c2, 200);
    assert_eq!(
        Json::parse(&b2)
            .expect("json")
            .get("message")
            .get_str("content"),
        Some("hello lan")
    );

    let (c3, _) = handle_chat("GET", "/object/chatv2/1001/rooms", "");
    assert_eq!(c3, 200);
}

#[test]
fn from_lan_lobby_preserves_remote_party_and_members() {
    let mut lob = Lobby::new(PARTY_NS);
    lob.id = "remote-party-1".to_string();
    lob.max_members = 4;
    lob.attrs = vec![
        pub_attr("beam_party_id", "remote-party-1"),
        pub_attr("beam_party_leader", "1000000001"),
    ];
    let peer = peerparty_core::PeerId([0x22; 16]);
    lob.members.push(peerparty_core::Member {
        id: peer,
        attrs: Vec::new(),
    });

    let rec = PartyRec::from_lan_lobby(&lob).expect("parsed party");
    assert_eq!(rec.lan_id.as_deref(), Some("remote-party-1"));
    assert!(rec.lan_lobby.is_some());
    let peer_tag = gamer_tag_of(peer).to_string();
    assert!(rec.members.iter().any(|m| m == &peer_tag));
}
