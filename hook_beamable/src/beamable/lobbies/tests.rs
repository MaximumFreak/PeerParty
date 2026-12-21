use super::*;

#[test]
fn lobby_create_passcode_join_metadata_and_leave() {
    let (c1, b1) = handle_lobbies(
        "POST",
        "/api/lobbies",
        r#"{"name":"Co-op Room","restriction":"Closed","passcodeLength":6,"maxPlayers":4,"data":{"map":"arena"}}"#,
    );
    assert_eq!(c1, 200);
    let j1 = Json::parse(&b1).expect("lobby json");
    let id = j1.get_str("lobbyId").expect("lobbyId").to_string();
    let code = j1.get_str("passcode").expect("passcode").to_string();
    assert_eq!(code.len(), 6);
    assert_eq!(j1.get("data").get_str("map"), Some("arena"));

    let (c2, b2) = handle_lobbies(
        "PUT",
        "/api/lobbies/passcode",
        &format!(r#"{{"passcode":"{code}"}}"#),
    );
    assert_eq!(c2, 200);
    assert_eq!(
        Json::parse(&b2).expect("json").get_str("lobbyId"),
        Some(id.as_str())
    );

    let (c3, b3) = handle_lobbies(
        "PUT",
        &format!("/api/lobbies/{id}/metadata"),
        r#"{"name":"Renamed","data":{"updates":{"mode":"hard"},"deletes":["map"]}}"#,
    );
    assert_eq!(c3, 200);
    let j3 = Json::parse(&b3).expect("json");
    assert_eq!(j3.get_str("name"), Some("Renamed"));
    assert_eq!(j3.get("data").get_str("mode"), Some("hard"));
    assert_eq!(j3.get("data").get_str("map"), None);

    let (c4, _) = handle_lobbies("DELETE", &format!("/api/lobbies/{id}"), "{}");
    assert_eq!(c4, 200);
}

#[test]
fn matchmaking_ticket_resolves_match_and_cancels() {
    let (c1, b1) = handle_matchmaking(
        "POST",
        "/api/matchmaking/tickets",
        r#"{"matchTypes":["game_types.coop"]}"#,
    );
    assert_eq!(c1, 200);
    let j1 = Json::parse(&b1).expect("json");
    let ticket = j1.get("tickets").as_arr().first().expect("ticket");
    let tid = ticket.get_str("ticketId").expect("ticketId").to_string();
    let mid = ticket.get_str("matchId").expect("matchId").to_string();

    let (c2, b2) = handle_matchmaking("GET", &format!("/api/matchmaking/matches/{mid}"), "");
    assert_eq!(c2, 200);
    assert_eq!(
        Json::parse(&b2).expect("json").get_str("matchId"),
        Some(mid.as_str())
    );

    let (c3, _) = handle_matchmaking("DELETE", &format!("/api/matchmaking/tickets/{tid}"), "");
    assert_eq!(c3, 204);
}

#[test]
fn from_lan_lobby_preserves_remote_lobby_and_members() {
    let mut lob = Lobby::new(LOBBY_NS);
    lob.id = "remote-lob-1".to_string();
    lob.max_members = 4;
    lob.attrs = vec![
        pub_attr("beam_lobby_id", "remote-lob-1"),
        pub_attr("beam_name", "Remote Room"),
        pub_attr("beam_host", "1000000001"),
    ];
    let peer = peerparty_core::PeerId([0x11; 16]);
    lob.members.push(peerparty_core::Member {
        id: peer,
        attrs: Vec::new(),
    });

    let rec = LobbyRec::from_lan_lobby(&lob).expect("parsed lobby");
    assert_eq!(rec.lan_id.as_deref(), Some("remote-lob-1"));
    assert!(rec.lan_lobby.is_some());
    let peer_tag = gamer_tag_of(peer).to_string();
    assert!(rec.players.iter().any(|p| p.player_id == peer_tag));
}
