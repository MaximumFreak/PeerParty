use peerparty_core::{Attr, Lobby, Value};

use crate::https::server::Request;
use crate::util::json::Json;

use super::empty::{NOT_NEEDED, deletes_account, empty_result, script_result};
use super::lobby::{access_name, address_in, changes, lobby_result, migration_name};
use super::{handle, store_call};
use crate::playfab::common::{wait_after_miss, wait_next};
use crate::playfab::tickets::{View, compatible, find_match};

#[test]
fn a_lobby_advertises_the_address_for_its_game_port() {
    let mut l = Lobby::new(crate::playfab::mp::NS);
    let s = |k: &str, v: &str| Attr {
        key: format!("s:{k}"),
        value: Value::Str(v.into()),
        public: true,
    };
    l.attrs = vec![
        s("string_key5", "My World"),
        s("string_key9", "1.2.3.4:99"),
        s("string_key10", "203.0.113.5:2456"),
    ];
    assert_eq!(
        address_in([&l].into_iter(), 2456).as_deref(),
        Some("203.0.113.5:2456")
    );
    assert_eq!(address_in([&l].into_iter(), 2457), None);
}

#[test]
fn an_account_deleting_script_deletes_nothing_and_says_so() {
    // The result is a plain string, which a game shows as the reason.
    assert!(matches!(script_result("deleteMyAccount"), Json::Str(s) if s == NOT_NEEDED));
    assert!(deletes_account("DeleteAccount") && deletes_account("delete_user_account"));
    assert!(!deletes_account("deletePlayerSave") && !deletes_account("reportUser"));
    assert!(matches!(script_result("reportUser"), Json::Null));
}

/// A call with no stand-in answers with its result's collections, empty, not missing.
#[test]
fn unknown_reads_get_their_results_empty_fields() {
    let body = Json::parse(r#"{"CharacterId":"C1"}"#).unwrap();
    let get = |path: &str| empty_result(path, &body, "2026-01-01T00:00:00.000Z").to_string();
    assert_eq!(
        get("/Client/GetPlayerTrades"),
        r#"{"AcceptedTrades":[],"OpenedTrades":[]}"#
    );
    assert_eq!(
        get("/Server/GetSharedGroupData"),
        r#"{"Data":{},"Members":[]}"#
    );
    assert_eq!(get("/Client/GetPlayFabIDsFromSteamIDs"), r#"{"Data":[]}"#);
    assert_eq!(
        get("/client/getcharacterdata"),
        r#"{"CharacterId":"C1","Data":{},"DataVersion":0}"#
    );
    assert_eq!(
        get("/Client/GetTime"),
        r#"{"Time":"2026-01-01T00:00:00.000Z"}"#
    );
    assert!(get("/Leaderboard/GetLeaderboardAroundEntity").starts_with(r#"{"Rankings":[]"#));
    assert_eq!(get("/CloudScript/ListHttpFunctions"), r#"{"Functions":[]}"#);
    // Not named: a plural noun is a list; anything else is a bare success.
    assert_eq!(get("/Client/GetFooBars"), r#"{"FooBars":[],"Bars":[]}"#);
    assert_eq!(get("/Thing/ListWidgets"), r#"{"Widgets":[]}"#);
    assert_eq!(get("/Thing/GetBuildStatus"), "{}");
    assert_eq!(get("/Client/ReportPlayer"), "{}");
    assert_eq!(get("/Client/Get"), "{}");
}

#[test]
fn store_calls_fail_as_unavailable() {
    for path in [
        "/Client/PurchaseItem",
        "/Client/StartPurchase",
        "/Client/PayForPurchase",
        "/Client/ConfirmPurchase",
        "/Client/AddUserVirtualCurrency",
        "/Client/SubtractUserVirtualCurrency",
        "/Client/RedeemCoupon",
        "/Client/UnlockContainerInstance",
        "/Client/ConsumeItem",
        "/Client/ConsumeXboxEntitlements",
        "/Client/ValidateWindowsStoreReceipt",
        "/Client/RestoreIOSPurchases",
        "/Client/AcceptTrade",
        "/Client/OpenTrade",
        "/Server/GrantItemsToUser",
        "/Server/GrantItemsToCharacter",
        "/Server/AddUserVirtualCurrency",
        "/Server/ConsumeItem",
        "/Server/UnlockContainerItem",
        "/Server/RevokeInventoryItems",
        "/Server/ModifyItemUses",
        "/Server/MoveItemToCharacterFromUser",
        "/Admin/GrantItemsToUsers",
        "/Admin/AddUserVirtualCurrency",
        "/Admin/RefundPurchase",
        "/Admin/UpdateCatalogItems",
        "/Admin/AddVirtualCurrencyTypes",
        "/Client/RedeemAppleAppStoreReceipt",
        "/client/startpurchase",
        "/Inventory/PurchaseInventoryItems",
        "/Inventory/AddInventoryItems",
        "/Inventory/RedeemSteamInventoryItems",
        "/Inventory/ExecuteInventoryOperations",
    ] {
        assert!(store_call(path), "{path}");
        let req = Request {
            method: "POST".into(),
            path: format!("{path}?sdk=x"),
            headers: vec![],
            body: b"{}".to_vec(),
        };
        let (status, body) = handle(&req);
        assert_eq!(status, 503, "{path}");
        assert!(
            body.contains("ServiceUnavailable") && !body.contains("\"data\""),
            "{path}: {body}"
        );
    }
    for path in [
        "/Client/GetUserInventory",
        "/Client/GetCatalogItems",
        "/Client/GetStoreItems",
        "/Inventory/GetInventoryItems",
        "/Authentication/ValidateEntityToken",
        "/Client/LoginWithCustomID",
        "/Client/GetPlayerProfile",
        "/Server/GetUserInventory",
        "/Server/RevokeBans",
        "/Server/RedeemMatchmakerTicket",
        "/Client/UpdateUserData",
    ] {
        assert!(!store_call(path), "{path}");
    }
}

#[test]
fn store_calls_reject_encoded_traversal_fragment_and_nul() {
    for path in [
        "/Client/x/../PurchaseItem",
        "/%61dmin/DeleteTitle",
        "/Inventory/AddInventoryItems#x",
        "/Admin%00/GetTitleData",
    ] {
        let req = Request {
            method: "POST".into(),
            path: path.into(),
            headers: vec![],
            body: b"{}".to_vec(),
        };
        let (status, body) = handle(&req);
        assert_eq!(status, 503, "{path}");
        assert!(
            body.contains("ServiceUnavailable") && !body.contains("\"data\""),
            "{path}: {body}"
        );
    }
}

#[test]
fn update_lobby_reads_sets_and_deletes() {
    let body = Json::parse(
        r#"{"SearchData":{"string_key2":"False"},"SearchDataToDelete":["string_key5"]}"#,
    )
    .unwrap();
    assert_eq!(
        changes(body.get("SearchData"), body.get("SearchDataToDelete")),
        vec![
            ("string_key2".to_string(), Some("False".to_string())),
            ("string_key5".to_string(), None)
        ]
    );
    assert!(changes(body.get("LobbyData"), body.get("LobbyDataToDelete")).is_empty());
}

fn v(id: &str, created: i64, data: &str) -> View {
    View {
        id: id.into(),
        entity: format!("E{id}"),
        data: data.into(),
        created,
        matched: String::new(),
    }
}

const HOST: &str = r#"{"ISHOST":1,"LOBBYID":"inv|PP1-x","ROLES":["ALLY"],"PASS":"AAAAA","HOPPER":"coop","PLAT":["pc"]}"#;
const JOINER: &str = r#"{"FACTION":1,"ROLE":"ALLY","ISJOINER":1,"ROLES":["ALLY"],"PASS":"AAAAA","HOPPER":"coopj","PLAT":["pc","xbox"]}"#;
const WRONG_PASS: &str = r#"{"FACTION":1,"ROLE":"ALLY","ISJOINER":1,"ROLES":["ALLY"],"PASS":"BBBBB","HOPPER":"coopj","PLAT":["pc"]}"#;
const INVADER: &str = r#"{"FACTION":2,"ROLE":"INVADER","ISJOINER":1,"ROLES":["INVADER"],"PASS":"AAAAA","PLAT":["pc"]}"#;

#[test]
fn compatible_follows_roles_passwords_and_platforms() {
    assert!(compatible(HOST, JOINER));
    assert!(compatible(JOINER, HOST));
    assert!(!compatible(HOST, WRONG_PASS));
    assert!(!compatible(HOST, INVADER));
    assert!(!compatible(HOST, HOST));
    let console = JOINER.replace(r#"["pc","xbox"]"#, r#"["xbox"]"#);
    assert!(!compatible(HOST, &console));
}

#[test]
fn both_sides_pick_the_same_pair() {
    let host = v("a", 1, HOST);
    let joiner = v("b", 2, JOINER);
    let late = v("c", 3, JOINER);
    let all = vec![host.clone(), joiner.clone(), late.clone()];
    let (m1, members) = find_match(&host, &all).expect("host matched");
    let (m2, _) = find_match(&joiner, &all).expect("joiner matched");
    assert_eq!(m1, "a+b");
    assert_eq!(m1, m2);
    assert_eq!(members.len(), 2);
    assert!(find_match(&late, &all).is_none(), "the host is taken");
    // The joiner adopts a match the host already marked.
    let mut marked = host.clone();
    marked.matched = "a+b".into();
    let (m3, members) = find_match(&joiner, &[marked, joiner.clone()]).unwrap();
    assert_eq!(m3, "a+b");
    assert_eq!(members.iter().filter(|m| m.id == "a").count(), 1);
}

/// A ticket that names ours is adopted only when the claim is one this side would
/// make: a stranger can't pull a ticket into a match its rules keep it out of.
#[test]
fn a_named_match_must_be_one_we_would_make() {
    let joiner = v("b", 2, JOINER);
    let claim = |id: &str, data: &str, matched: &str| {
        let mut c = v(id, 1, data);
        c.matched = matched.into();
        c
    };
    let honest = claim("a", HOST, "a+b");
    assert_eq!(
        find_match(&joiner, &[honest.clone(), joiner.clone()]).map(|m| m.0),
        Some("a+b".into())
    );
    // A different password, a different role, or a second host.
    for data in [WRONG_PASS, INVADER] {
        let bad = claim(
            "a",
            &data.replace("\"ISJOINER\":1", "\"ISHOST\":1,\"LOBBYID\":\"x\""),
            "a+b",
        );
        assert!(
            find_match(&joiner, &[bad, joiner.clone()]).is_none(),
            "{data}"
        );
    }
    let host = v("h", 1, HOST);
    assert!(
        find_match(&host, &[claim("a", HOST, "a+h"), host.clone()]).is_none(),
        "two hosts"
    );
    // Not exactly the two ids, sorted: other tickets named too, the order swapped,
    // ours named twice, or only ours.
    for matched in ["a+b+c", "b+a", "a+b+b", "b", "a+b+", "+a+b", "a++b"] {
        let bad = claim("a", HOST, matched);
        assert!(
            find_match(&joiner, &[bad, joiner.clone()]).is_none(),
            "{matched}"
        );
    }
    // A refused claim doesn't stop the usual matching: an honest open host still
    // pairs with us.
    let squatter = claim("0", WRONG_PASS, "0+b");
    let open = v("c", 3, HOST);
    let (m, members) = find_match(&joiner, &[squatter, open, joiner.clone()]).expect("matched");
    assert_eq!(m, "b+c");
    assert_eq!(
        members.iter().map(|x| x.id.as_str()).collect::<Vec<_>>(),
        ["b", "c"]
    );
}

#[test]
fn lobby_result_maps_http_status_codes() {
    assert_eq!(lobby_result(Ok(Json::Obj(vec![]))).0, 200);
    assert_eq!(lobby_result(Err("ServiceUnavailable")).0, 503);
    assert_eq!(lobby_result(Err("LobbyNotFound")).0, 404);
    assert_eq!(lobby_result(Err("LobbyMemberNotFound")).0, 404);
    assert_eq!(lobby_result(Err("LobbyPlayerNotOwner")).0, 400);
}

#[test]
fn access_and_migration_names_cover_all_policies() {
    assert_eq!(access_name(0), "Public");
    assert_eq!(access_name(1), "Friends");
    assert_eq!(access_name(2), "Private");
    assert_eq!(migration_name(0), "Automatic");
    assert_eq!(migration_name(1), "Manual");
    assert_eq!(migration_name(2), "None");
    assert_eq!(migration_name(3), "Server");
}

#[test]
fn wait_next_returns_none_when_deadline_reached() {
    use std::time::{Duration, Instant};

    let _g = peerparty_hook_rt::host::without_test_host();
    let now = Instant::now();
    assert!(wait_next(now).is_none());
    assert!(wait_next(now - Duration::from_millis(10)).is_none());
    assert!(wait_after_miss(now, Some(Duration::ZERO)).is_none());
    assert!(now.elapsed() < Duration::from_millis(50));
}

#[test]
fn wait_next_caps_wait_to_remaining_deadline_and_max_slice() {
    use std::time::{Duration, Instant};

    let _g = peerparty_hook_rt::host::without_test_host();

    let start = Instant::now();
    let short_deadline = start + Duration::from_millis(5);
    assert!(wait_next(short_deadline).is_some());
    assert!(
        start.elapsed() < Duration::from_millis(200),
        "wait_next exceeded short deadline (slept {:?})",
        start.elapsed()
    );
    assert!(wait_next(short_deadline).is_none());

    // Long deadline must still cap each wait_events slice to 20ms so lan.tick/poll aren't starved.
    let slice_start = Instant::now();
    let long_deadline = slice_start + Duration::from_secs(2);
    assert!(wait_next(long_deadline).is_some());
    let slice_elapsed = slice_start.elapsed();
    assert!(
        slice_elapsed < Duration::from_millis(250),
        "wait_next failed to cap long deadline to 20ms slice (slept {slice_elapsed:?})"
    );
}

#[test]
fn wait_after_miss_handles_final_deadline_check_and_sub_ms_backoff() {
    use std::time::{Duration, Instant};

    let _g = peerparty_hook_rt::host::without_test_host();
    let start = Instant::now();
    let deadline = start + Duration::from_millis(5);
    // Simulates a spurious sub-1ms wakeup where the caller found no matching event.
    let res = wait_after_miss(deadline, Some(Duration::from_micros(100)));
    assert!(start.elapsed() >= Duration::from_millis(4));
    assert!(start.elapsed() < Duration::from_millis(200));
    if res.is_some() {
        assert!(wait_next(deadline).is_none());
    }
}

#[test]
fn entity_and_playfab_ids_encode_uppercase_hex() {
    let peer = peerparty_core::PeerId([
        0x00, 0x12, 0x34, 0x56, 0x78, 0x9a, 0xbc, 0xde, 0xf0, 0x0f, 0xaa, 0x55, 0x01, 0x23, 0x45,
        0xfe,
    ]);
    assert_eq!(crate::playfab::common::entity_of(peer), "00123456789ABCDE");
    assert_eq!(super::playfab_of(peer), "F00FAA55012345FE");
}

#[test]
fn decode_entity_id_validates_case_length_and_hex() {
    let expected = [0x00, 0x12, 0x34, 0x56, 0x78, 0x9a, 0xbc, 0xde];
    assert_eq!(
        crate::playfab::common::decode_entity_id("00123456789aBcDe"),
        Some(expected)
    );
    assert_eq!(
        crate::playfab::common::decode_entity_id("00123456789abcde"),
        Some(expected)
    );
    assert_eq!(
        crate::playfab::common::decode_entity_id("00123456789ABCDE"),
        Some(expected)
    );
    assert_eq!(crate::playfab::common::decode_entity_id(""), None);
    assert_eq!(
        crate::playfab::common::decode_entity_id("00123456789abcd"),
        None
    );
    assert_eq!(
        crate::playfab::common::decode_entity_id("00123456789abcde0"),
        None
    );
    assert_eq!(
        crate::playfab::common::decode_entity_id("00123456789abcde00"),
        None
    );
    assert_eq!(
        crate::playfab::common::decode_entity_id("00123456789abcdg"),
        None
    );
    assert_eq!(
        crate::playfab::common::decode_entity_id("00123456789abcd "),
        None
    );
    assert_eq!(
        crate::playfab::common::decode_entity_id("00123456789abcé"),
        None
    );
}

#[test]
fn profiles_from_matches_linear_and_indexed_paths_preserving_first_peer() {
    let make_peer = |tag: u8, tail: u8| {
        let mut b = [tag; 16];
        b[15] = tail;
        peerparty_core::PeerId(b)
    };
    let dup_first = make_peer(0x22, 0x01);
    let dup_second = make_peer(0x22, 0x02);
    let query = vec![
        Json::obj(vec![("Id", Json::str("0101010101010101"))]),
        Json::obj(vec![("Id", Json::str("2222222222222222"))]),
        Json::obj(vec![("Id", Json::str("aaaaaaaaaaaaaaaa"))]),
        Json::obj(vec![("Id", Json::str("bad-id"))]),
        Json::obj(vec![("Id", Json::str("9999999999999999"))]),
    ];

    // Linear path (peers.len() <= 8)
    let small_peers = vec![
        (dup_first, "first".to_string()),
        (dup_second, "second".to_string()),
        (make_peer(0xaa, 0x0a), "alpha".to_string()),
    ];
    let small = super::profiles_from(
        &query,
        "0101010101010101",
        || super::entity_profile("0101010101010101", "me", "0000000000000000"),
        &small_peers,
    );
    let small_names: Vec<&str> = small
        .as_arr()
        .iter()
        .filter_map(|p| p.get("DisplayName").as_str())
        .collect();
    assert_eq!(small_names, vec!["me", "first", "alpha"]);

    // Indexed path (peers.len() > 8)
    let mut large_peers = small_peers;
    for tag in 0x30..0x38u8 {
        large_peers.push((make_peer(tag, tag), format!("p-{tag:02x}")));
    }
    assert!(large_peers.len() > 8);
    let large = super::profiles_from(
        &query,
        "0101010101010101",
        || super::entity_profile("0101010101010101", "me", "0000000000000000"),
        &large_peers,
    );
    let large_names: Vec<&str> = large
        .as_arr()
        .iter()
        .filter_map(|p| p.get("DisplayName").as_str())
        .collect();
    assert_eq!(large_names, vec!["me", "first", "alpha"]);
    assert_eq!(small.to_string(), large.to_string());
}

#[test]
fn find_match_orders_pair_handles_names_me_and_breaks_ties() {
    let ticket = |id: &str, created: i64, matched: &str| View {
        id: id.to_string(),
        entity: format!("ent-{id}"),
        data: r#"{"ROLES":["a"]}"#.to_string(),
        created,
        matched: matched.to_string(),
    };

    // me.id < pick.id
    let me_a = ticket("aaa", 10, "");
    let peer_b = ticket("bbb", 10, "");
    let Some((match_id, members)) = find_match(&me_a, &[peer_b.clone(), me_a.clone()]) else {
        panic!("expected match when me.id < pick.id");
    };
    assert_eq!(match_id, "aaa+bbb");
    assert_eq!(
        members.iter().map(|v| v.id.as_str()).collect::<Vec<_>>(),
        vec!["aaa", "bbb"]
    );

    // me.id > pick.id
    let Some((match_id, members)) = find_match(&peer_b, &[peer_b.clone(), me_a.clone()]) else {
        panic!("expected match when me.id > pick.id");
    };
    assert_eq!(match_id, "aaa+bbb");
    assert_eq!(
        members.iter().map(|v| v.id.as_str()).collect::<Vec<_>>(),
        vec!["aaa", "bbb"]
    );

    // names_me early-return branch in both id orderings
    let named_b = ticket("bbb", 20, "aaa+bbb");
    let Some((match_id, members)) = find_match(&me_a, &[named_b]) else {
        panic!("expected names_me match when me.id < named.id");
    };
    assert_eq!(match_id, "aaa+bbb");
    assert_eq!(
        members.iter().map(|v| v.id.as_str()).collect::<Vec<_>>(),
        vec!["aaa", "bbb"]
    );

    let named_a = ticket("aaa", 20, "aaa+bbb");
    let Some((match_id, members)) = find_match(&peer_b, &[named_a]) else {
        panic!("expected names_me match when me.id > named.id");
    };
    assert_eq!(match_id, "aaa+bbb");
    assert_eq!(
        members.iter().map(|v| v.id.as_str()).collect::<Vec<_>>(),
        vec!["aaa", "bbb"]
    );

    // Tie-breaking: same created timestamp picks lexicographically smallest id ("bbb" < "ccc").
    let peer_c = ticket("ccc", 10, "");
    let Some((match_id, members)) =
        find_match(&me_a, &[peer_c.clone(), peer_b.clone(), me_a.clone()])
    else {
        panic!("expected tie-broken match with bbb");
    };
    assert_eq!(match_id, "aaa+bbb");
    assert_eq!(
        members.iter().map(|v| v.id.as_str()).collect::<Vec<_>>(),
        vec!["aaa", "bbb"]
    );
    // "ccc" does not mutually match while "aaa" and "bbb" are both open and older/tie-broken ahead of it.
    assert!(find_match(&peer_c, &[peer_c.clone(), peer_b, me_a]).is_none());
}
