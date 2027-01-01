use peerparty_core::{Lobby, Member, PeerId};

use super::render::{default_constants, default_member_json, default_properties, render_summary};
use super::types::*;
use super::*;

#[test]
fn merge_json_merges_nested_objects_and_deletes_nulls() {
    let mut target = Json::parse(r#"{"a":1,"b":{"x":10,"y":20},"c":"keep"}"#).unwrap();
    let patch = Json::parse(r#"{"b":{"y":null,"z":30},"d":true}"#).unwrap();
    merge_json(&mut target, &patch);
    assert_eq!(target.get("a").as_u64(), Some(1));
    assert_eq!(target.get("b").get("x").as_u64(), Some(10));
    assert!(target.get("b").get("y").is_null());
    assert_eq!(target.get("b").get("z").as_u64(), Some(30));
    assert_eq!(target.get("c").as_str(), Some("keep"));
    assert_eq!(target.get("d").as_bool(), Some(true));
}

#[test]
fn render_session_builds_valid_xsapi_linked_member_list() {
    let p1 = PeerId([1; 16]);
    let p2 = PeerId([2; 16]);
    let mut lobby = Lobby::new(NS);
    lobby.id = session_id("scid-1", "LobbyTemplate", "sess-1");
    lobby.max_members = 4;
    let m = Json::obj(vec![
        ("scid", Json::str("scid-1")),
        ("template", Json::str("LobbyTemplate")),
        ("name", Json::str("sess-1")),
        ("branch", Json::str("branch-uuid")),
        ("correlationId", Json::str("corr-uuid")),
        ("startTime", Json::str("2026-12-18T00:00:00.000Z")),
        ("constants", default_constants(4, 1001)),
        ("properties", default_properties(1001)),
    ]);
    lobby.attrs.push(attr_json("mpsd", &m, true));
    lobby.members.push(Member {
        id: p1,
        attrs: vec![attr_json(
            "m",
            &default_member_json(p1, 1001, "Alice", 305419896, "2026-12-18T00:00:00.000Z"),
            true,
        )],
    });
    lobby.members.push(Member {
        id: p2,
        attrs: vec![attr_json(
            "m",
            &default_member_json(p2, 1002, "Bob", 305419896, "2026-12-18T00:00:01.000Z"),
            true,
        )],
    });

    let j = render_session_body(&lobby, 5);
    assert_eq!(j.get("contractVersion").as_u64(), Some(107));
    assert_eq!(j.get("changeNumber").as_u64(), Some(5));
    assert_eq!(j.get("branch").as_str(), Some("branch-uuid"));
    assert_eq!(j.get("membersInfo").get("first").as_u64(), Some(0));
    assert_eq!(j.get("membersInfo").get("next").as_u64(), Some(2));
    assert_eq!(j.get("membersInfo").get("count").as_u64(), Some(2));
    assert_eq!(j.get("membersInfo").get("accepted").as_u64(), Some(2));

    let m0 = j.get("members").get("0");
    let m1 = j.get("members").get("1");
    assert_eq!(m0.get("gamertag").as_str(), Some("Alice"));
    assert_eq!(m0.get("next").as_u64(), Some(1));
    assert_eq!(
        m0.get("constants").get("system").get("xuid").as_str(),
        Some("1001")
    );
    assert_eq!(
        m0.get("constants").get("system").get("index").as_u64(),
        Some(0)
    );
    assert_eq!(m1.get("gamertag").as_str(), Some("Bob"));
    assert!(m1.get("next").is_null(), "last member has no next pointer");
    assert_eq!(
        m1.get("constants").get("system").get("index").as_u64(),
        Some(1)
    );

    let summary = render_summary(&lobby);
    assert_eq!(
        summary.get("sessionRef").get("scid").as_str(),
        Some("scid-1")
    );
    assert_eq!(summary.get("accepted").as_u64(), Some(2));
    assert_eq!(summary.get("firstMemberXuid").as_str(), Some("1001"));
}

#[test]
fn etag_quotes_and_weak_prefix_strip_cleanly() {
    assert_eq!(strip_etag_quotes(r#""abc:3""#), "abc:3");
    assert_eq!(strip_etag_quotes(r#"W/"abc:3""#), "abc:3");
    assert_eq!(strip_etag_quotes("abc:3"), "abc:3");
}

#[test]
fn tracked_session_bumps_change_number_only_when_view_changes() {
    let state = MpsdState::new();
    let v1 = Json::parse(r#"{"a":1}"#).unwrap();
    let v2 = Json::parse(r#"{"a":2}"#).unwrap();

    let (c1, e1, ch1) = state.record_view("s~t~n", "s", "t", "n", "br", Cow::Borrowed(&v1));
    assert_eq!((c1, e1.as_str(), ch1), (1, "br:1", false));

    let (c2, e2, ch2) = state.record_view("s~t~n", "s", "t", "n", "br", Cow::Borrowed(&v1));
    assert_eq!((c2, e2.as_str(), ch2), (1, "br:1", false));

    let (c3, e3, ch3) = state.record_view("s~t~n", "s", "t", "n", "br", Cow::Owned(v2));
    assert_eq!((c3, e3.as_str(), ch3), (2, "br:2", true));
}

#[test]
fn handles_are_case_insensitive_and_activity_handles_replace_per_owner() {
    let state = MpsdState::new();
    state.put_handle(StoredHandle {
        id: "AbCd-1234".into(),
        scid: "scid-1".into(),
        template: "tpl".into(),
        name: "sess".into(),
    });
    assert!(state.get_handle("abcd-1234").is_some());
    assert!(state.get_handle("ABCD-1234").is_some());
    assert!(state.remove_handle("ABCD-1234").is_some());
    assert!(state.get_handle("abcd-1234").is_none());

    let mut list = std::collections::VecDeque::new();
    let a1 = Json::parse(r#"{"id":"h1","type":"activity","ownerXuid":"1001"}"#).unwrap();
    let a2 = Json::parse(r#"{"id":"h2","type":"activity","ownerXuid":"1001"}"#).unwrap();
    let a_other = Json::parse(r#"{"id":"h3","type":"activity","ownerXuid":"1002"}"#).unwrap();
    let inv = Json::parse(r#"{"id":"h4","type":"invite","ownerXuid":"1001"}"#).unwrap();
    upsert_handle_in_list(&mut list, &a1);
    upsert_handle_in_list(&mut list, &a_other);
    upsert_handle_in_list(&mut list, &inv);
    upsert_handle_in_list(&mut list, &a2);
    assert_eq!(list.len(), 3);
    assert!(!list.iter().any(|h| h.get("id").as_str() == Some("h1")));
    assert!(list.iter().any(|h| h.get("id").as_str() == Some("h2")));
    assert!(list.iter().any(|h| h.get("id").as_str() == Some("h3")));
    assert!(list.iter().any(|h| h.get("id").as_str() == Some("h4")));

    let mut capped = std::collections::VecDeque::new();
    for i in 0..70 {
        let h = Json::obj(vec![("id", Json::Str(format!("cap-{i}")))]);
        upsert_handle_in_list(&mut capped, &h);
    }
    assert_eq!(capped.len(), 64);
    assert_eq!(
        capped.front().and_then(|h| h.get("id").as_str()),
        Some("cap-6")
    );
    assert_eq!(
        capped.back().and_then(|h| h.get("id").as_str()),
        Some("cap-69")
    );
}
