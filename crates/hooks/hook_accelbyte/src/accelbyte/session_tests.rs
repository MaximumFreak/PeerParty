use super::*;
use peerparty_core::PeerId;

#[test]
fn serializes_game_session_and_party_json() {
    let mut lobby = Lobby::new(GAME_SESSION_NS);
    lobby.id = "sess-123".into();
    lobby.owner = PeerId([0x11; 16]);
    lobby.max_members = 4;
    lobby.permission = Permission::Public;
    lobby.attrs = vec![
        Attr {
            key: "code".into(),
            value: Value::Str("ABC123".into()),
            public: true,
        },
        Attr {
            key: "attributes_json".into(),
            value: Value::Str(r#"{"map":"valley"}"#.into()),
            public: true,
        },
    ];
    lobby.members = vec![Member {
        id: PeerId([0x11; 16]),
        attrs: Vec::new(),
    }];

    let gs = lobby_to_game_session_json("my-game", &lobby);
    assert_eq!(gs.get_str("id"), Some("sess-123"));
    assert_eq!(gs.get_str("code"), Some("ABC123"));
    assert_eq!(gs.get("attributes").get_str("map"), Some("valley"));
    assert_eq!(gs.get("DSInformation").get_str("Status"), Some("AVAILABLE"));
    assert_eq!(gs.get("members").as_arr().len(), 1);

    let party = lobby_to_party_json("my-game", &lobby);
    assert_eq!(party.get_str("id"), Some("sess-123"));
    assert_eq!(party.get("configuration").get_str("type"), Some("P2P"));
}

#[test]
fn merges_patch_attributes_preserving_existing_keys() {
    let patch = Json::parse(r#"{"mode":"coop","slots":4}"#).unwrap();
    let merged = merge_json_objects(r#"{"map":"valley","slots":2}"#, &patch);
    let j = Json::parse(&merged).unwrap();
    assert_eq!(j.get_str("map"), Some("valley"));
    assert_eq!(j.get_str("mode"), Some("coop"));
    assert_eq!(j.get("slots").as_i64(), Some(4));
}
