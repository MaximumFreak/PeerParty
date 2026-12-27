use peerparty_core::PeerId;

use super::*;
use crate::pros::pb::{decode_nullable_string, encode_nullable_string};
use crate::sys::lock_order::{LockLevel, lock_ordered};

#[test]
fn encodes_session_and_party_updates_with_join_code() {
    let mut lobby = Lobby::new(SESSION_NS);
    lobby.id = "sess-1".to_string();
    lobby.owner = PeerId([1; 16]);
    lobby.max_members = 4;
    lobby.attrs.push(Attr {
        key: "code".into(),
        value: Value::Str("ABC123".into()),
        public: true,
    });
    lobby.members.push(Member {
        id: PeerId([1; 16]),
        attrs: Vec::new(),
    });

    let sess_upd = encode_session_update(&lobby, Some("corr-1"));
    assert!(!sess_upd.is_empty());

    let party_upd = encode_party_update(&lobby, Some("corr-2"));
    assert!(!party_upd.is_empty());

    let gs = encode_game_session_data(&lobby);
    let mut r = PbReader::new(&gs);
    let mut id = String::new();
    let mut code = String::new();
    while let Some((f, w)) = r.next_tag() {
        match (f, w) {
            (1, WIRE_LEN) => id = r.read_string().unwrap(),
            (6, WIRE_LEN) => code = r.read_string().unwrap(),
            _ => {
                r.skip(w);
            }
        }
    }
    assert_eq!(id, "sess-1");
    assert_eq!(code, "ABC123");
}

#[test]
fn nullable_string_round_trip_matches_hydra_wire() {
    let enc = encode_nullable_string("payload-json");
    assert_eq!(
        decode_nullable_string(&enc).as_deref(),
        Some("payload-json")
    );
}

#[test]
fn messaging_join_and_receive_round_trip() {
    ingest_lan_chat(PeerId([9; 16]), b"lobby-1\0hello lan");
    let mut join_req = PbWriter::new();
    join_req.write_string(2, "lobby-1");
    let resp = handle_messaging("JoinChannel", &join_req.into_bytes());
    assert!(!resp.is_empty());

    // Oversized channel names are ignored rather than stored.
    let huge_ch = "x".repeat(social_mod::MAX_CHANNEL_NAME_LEN + 1);
    let mut raw = huge_ch.as_bytes().to_vec();
    raw.push(0);
    raw.extend_from_slice(b"hi");
    ingest_lan_chat(PeerId([9; 16]), &raw);
    let st = lock_ordered(social_mod::social(), LockLevel::SdkState, "pros.social");
    assert!(!st.channels.contains_key(&huge_ch));
}

#[test]
fn parses_settings_update_and_preserves_static_member_data() {
    let mut settings = PbWriter::new();
    settings.write_bool(1, true);
    settings.write_i32(2, 8);
    let mut req = PbWriter::new();
    req.write_message_always(2, &settings.into_bytes());
    assert_eq!(
        parse_settings_update(&req.into_bytes()),
        (Some(true), Some(8))
    );

    let mut attrs = vec![Attr {
        key: "static_data".into(),
        value: Value::Str("keep-me".into()),
        public: true,
    }];
    set_member_attr(&mut attrs, "data", "dynamic-1".into());
    assert_eq!(attrs.len(), 2);
    assert!(attrs.iter().any(|a| a.key == "static_data"));
    set_member_attr(&mut attrs, "data", "dynamic-2".into());
    assert_eq!(attrs.len(), 2);
}

#[test]
fn chat_channel_history_evicts_oldest_in_fifo_order() {
    let ch = "evict-fifo-ch";
    let cap = 64usize;
    for i in 0..(cap + 2) {
        let mut raw = ch.as_bytes().to_vec();
        raw.push(0);
        raw.extend_from_slice(format!("m-{i:03}").as_bytes());
        ingest_lan_chat(PeerId([7; 16]), &raw);
    }
    let st = lock_ordered(social_mod::social(), LockLevel::SdkState, "pros.social");
    assert_eq!(st.channels.get(ch).map(|q| q.len()), Some(cap));
    drop(st);

    let mut join_req = PbWriter::new();
    join_req.write_string(2, ch);
    let resp = handle_messaging("JoinChannel", &join_req.into_bytes());
    let has = |needle: &[u8]| resp.windows(needle.len()).any(|w| w == needle);
    assert!(!has(b"m-000"));
    assert!(!has(b"m-001"));
    assert!(has(b"m-002"));
    assert!(has(format!("m-{:03}", cap + 1).as_bytes()));
}
