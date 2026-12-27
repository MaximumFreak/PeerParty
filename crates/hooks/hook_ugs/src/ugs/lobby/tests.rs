use super::routes::passes;
use super::*;

#[test]
fn data_the_service_would_refuse_is_refused() {
    let d = |s: &str| Json::parse(s).unwrap();
    assert_eq!(
        bad_data(
            &d(
                r#"{"map":{"value":"forest","visibility":"public","index":"S1"},"gone":null,"blank":{"visibility":"member"}}"#
            ),
            true
        ),
        None
    );
    assert_eq!(
        bad_data(
            &d(r#"{"level":{"value":"12.5","visibility":"public","index":"n2"}}"#),
            true
        ),
        None
    );
    for bad in [
        r#"{"x":{"value":"a","visibility":"everyone"}}"#,
        r#"{"x":{"value":"a","visibility":"public","index":"S6"}}"#,
        r#"{"x":{"value":"a","visibility":"public","index":"X1"}}"#,
        r#"{"x":{"value":"twelve","visibility":"public","index":"N1"}}"#,
        r#"{"x":5}"#,
        r#"{"":{"value":"a","visibility":"public"}}"#,
    ] {
        assert!(bad_data(&d(bad), true).is_some(), "{bad}");
    }
    let long = format!(
        r#"{{"x":{{"value":"{}","visibility":"public","index":"S1"}}}}"#,
        "a".repeat(128)
    );
    assert!(
        bad_data(&d(&long), true).is_some(),
        "an indexed value of 128 bytes"
    );
    let long = format!(
        r#"{{"x":{{"value":"{}","visibility":"public"}}}}"#,
        "a".repeat(128)
    );
    assert_eq!(bad_data(&d(&long), true), None, "not indexed: any length");
    // Player data has no index: one sent is ignored.
    assert_eq!(
        bad_data(
            &d(r#"{"x":{"value":"a","visibility":"private","index":"Q9"}}"#),
            false
        ),
        None
    );
}

fn peer(b: u8) -> PeerId {
    PeerId([b; 16])
}

fn member(b: u8, data: &[(&str, &str, &str)]) -> Member {
    let mut p = Json::obj(vec![]);
    let mut d = Vec::new();
    for (k, v, vis) in data {
        d.push((
            k.to_string(),
            Json::obj(vec![
                ("value", Json::str(*v)),
                ("visibility", Json::str(*vis)),
            ]),
        ));
    }
    if let Json::Obj(o) = &mut p {
        o.push(("data".into(), Json::Obj(d)));
    }
    Member {
        id: peer(b),
        attrs: player_attrs(&p, "2026-10-31T00:00:00.000Z"),
    }
}

fn lobby() -> Lobby {
    let mut l = Lobby::new(NS);
    l.id = "L1".into();
    l.bucket = "ABC123".into();
    l.owner = peer(1);
    l.max_members = 4;
    let meta = Json::obj(vec![
        ("name", Json::str("Room")),
        ("isPrivate", Json::Bool(false)),
        ("isLocked", Json::Bool(false)),
        ("created", Json::str("2026-10-31T00:00:00.000Z")),
        ("hasPassword", Json::Bool(false)),
    ]);
    l.attrs.push(attr_json("ugs", &meta, true));
    for (k, v, vis, idx) in [
        ("map", "forest", "public", Some("S1")),
        ("secret", "x", "private", None),
        ("team", "red", "member", None),
        ("level", "7", "public", Some("N1")),
    ] {
        let mut e = vec![("value", Json::str(v)), ("visibility", Json::str(vis))];
        if let Some(i) = idx {
            e.push(("index", Json::str(i)));
        }
        l.attrs.push(attr_json(
            &format!("d:{k}"),
            &data_entry(&Json::obj(e), true),
            vis == "public",
        ));
    }
    l.members = vec![
        member(1, &[("ready", "1", "public")]),
        member(2, &[("ready", "0", "public"), ("hidden", "h", "private")]),
    ];
    l
}

#[test]
fn rendering_applies_visibility_per_viewer() {
    let l = lobby();
    let host = render(&l, peer(1));
    assert_eq!(
        pairs(host.get("data")).len(),
        4,
        "the host sees private lobby data"
    );
    assert_eq!(host.get("lobbyCode").as_str(), Some("ABC123"));
    let guest = render(&l, peer(2));
    assert!(pairs(guest.get("data")).iter().all(|(k, _)| k != "secret"));
    assert!(pairs(guest.get("data")).iter().any(|(k, _)| k == "team"));
    // Private player data: only its owner sees it.
    let p2_for_2 = &guest.get("players").as_arr()[1];
    assert!(
        pairs(p2_for_2.get("data"))
            .iter()
            .any(|(k, _)| k == "hidden")
    );
    let p2_for_1 = &host.get("players").as_arr()[1];
    assert!(
        pairs(p2_for_1.get("data"))
            .iter()
            .all(|(k, _)| k != "hidden")
    );
    // Outsiders: public data only, no code.
    let out = render(&l.public_view(), peer(9));
    assert_eq!(pairs(out.get("data")).len(), 2);
    assert!(out.get("lobbyCode").is_null());
    assert_eq!(
        out.get("hostId").as_str(),
        Some(player_id(peer(1)).as_str())
    );
    assert_eq!(out.get("availableSlots").as_f64(), Some(2.0));
}

#[test]
fn query_filters_follow_lobbys_fields_and_ops() {
    let v = with_version(render(&lobby(), peer(9)), 1, "2026-10-31T00:00:00.000Z");
    let f = |field: &str, op: &str, value: &str| {
        Json::obj(vec![
            ("field", Json::str(field)),
            ("op", Json::str(op)),
            ("value", Json::str(value)),
        ])
    };
    assert!(passes(&v, &f("AvailableSlots", "GT", "0")));
    assert!(!passes(&v, &f("AvailableSlots", "GT", "2")));
    assert!(passes(&v, &f("MaxPlayers", "EQ", "4")));
    assert!(passes(&v, &f("S1", "EQ", "forest")));
    assert!(!passes(&v, &f("S1", "EQ", "desert")));
    assert!(passes(&v, &f("N1", "GE", "7")) && passes(&v, &f("N1", "LT", "10")));
    // Numbers compare as numbers: 7 < 10 although "7" > "10".
    assert!(passes(&v, &f("N1", "LT", "10")));
    assert!(passes(&v, &f("Name", "CONTAINS", "roo")));
    assert!(passes(&v, &f("IsLocked", "EQ", "false")));
    assert!(passes(&v, &f("HasPassword", "EQ", "false")));
    // A field the lobby doesn't have only passes NE.
    assert!(!passes(&v, &f("S2", "EQ", "x")) && passes(&v, &f("S2", "NE", "x")));
}

/// The SDK's LobbyPatcher + ApplyPatchesToLobby, restated: what a patch list does to
/// a cached lobby. The test checks diff's patches turn the old view into the new.
fn apply(view: &Json, patches: &[Json]) -> Json {
    let mut v = view.clone();
    let mut left: Vec<usize> = Vec::new();
    let mut joined: Vec<(usize, Json)> = Vec::new();
    let mut player_ops: Vec<(usize, String, String, Json)> = Vec::new();
    for p in patches {
        let op = p.get("op").as_str().unwrap().to_string();
        let path = p.get("path").as_str().unwrap().to_string();
        let value = p.get("value").clone();
        if let Some(rest) = path.strip_prefix("/players/") {
            let mut parts = rest.splitn(2, '/');
            let i: usize = parts.next().unwrap().parse().unwrap();
            match parts.next() {
                None if op == "remove" => left.push(i),
                None => joined.push((i, value)),
                Some(sub) => player_ops.push((i, op, format!("/{sub}"), value)),
            }
        } else if let Some(k) = path.strip_prefix("/data/") {
            let mut data = pairs(v.get("data")).to_vec();
            data.retain(|(dk, _)| dk != k);
            if op != "remove" {
                data.push((k.to_string(), value));
            }
            set(&mut v, "data", Json::Obj(data));
        } else if path == "/" {
            return Json::Null;
        } else {
            set(&mut v, path.trim_start_matches('/'), value);
        }
    }
    let mut players = v.get("players").as_arr().to_vec();
    left.sort_by(|a, b| b.cmp(a));
    for i in left {
        players.remove(i);
    }
    for (i, p) in joined {
        players.insert(i, p);
    }
    for (i, op, sub, value) in player_ops {
        let pl = &mut players[i];
        if let Some(k) = sub.strip_prefix("/data/") {
            let mut data = pairs(pl.get("data")).to_vec();
            data.retain(|(dk, _)| dk != k);
            if op != "remove" {
                data.push((k.to_string(), value));
            }
            set(pl, "data", Json::Obj(data));
        } else if op == "remove" {
            if let Json::Obj(o) = pl {
                o.retain(|(k, _)| format!("/{k}") != sub);
            }
        } else {
            set(pl, sub.trim_start_matches('/'), value);
        }
    }
    set(&mut v, "players", Json::Arr(players));
    v
}

/// Order-insensitive comparison of two renderings (data maps may reorder).
fn same(a: &Json, b: &Json) -> bool {
    fn norm(j: &Json) -> Json {
        match j {
            Json::Obj(p) => {
                let mut p: Vec<(String, Json)> =
                    p.iter().map(|(k, v)| (k.clone(), norm(v))).collect();
                p.sort_by(|x, y| x.0.cmp(&y.0));
                Json::Obj(p)
            }
            Json::Arr(a) => Json::Arr(a.iter().map(norm).collect()),
            o => o.clone(),
        }
    }
    norm(a) == norm(b)
}

#[test]
fn patches_replay_to_the_new_view() {
    let viewer = peer(1);
    let before = lobby();
    let mut after = lobby();
    // Lobby changes: name, a data entry changed, one removed, one added; a player
    // left, two joined, the remaining one changed data and connection info.
    let mut m = meta(&after);
    set(&mut m, "name", Json::str("Renamed"));
    set_attr(&mut after.attrs, attr_json("ugs", &m, true));
    set_attr(
        &mut after.attrs,
        attr_json(
            "d:map",
            &data_entry(
                &Json::obj(vec![
                    ("value", Json::str("cave")),
                    ("visibility", Json::str("public")),
                    ("index", Json::str("S1")),
                ]),
                true,
            ),
            true,
        ),
    );
    remove_attr(&mut after.attrs, "d:team");
    after.attrs.push(attr_json(
        "d:mode",
        &data_entry(
            &Json::obj(vec![
                ("value", Json::str("ctf")),
                ("visibility", Json::str("public")),
            ]),
            true,
        ),
        true,
    ));
    after.members.remove(1);
    after.members.push(member(3, &[("ready", "1", "public")]));
    after.members.push(member(4, &[]));
    let me = after.member_mut(viewer).unwrap();
    set_attr(
        &mut me.attrs,
        attr_json(
            "pd:ready",
            &data_entry(
                &Json::obj(vec![
                    ("value", Json::str("0")),
                    ("visibility", Json::str("public")),
                ]),
                false,
            ),
            true,
        ),
    );
    set_attr(
        &mut me.attrs,
        attr_json(
            "c",
            &Json::obj(vec![
                ("connectionInfo", Json::str("udp://x")),
                ("allocationId", Json::str("alloc-1")),
            ]),
            false,
        ),
    );
    set_attr(
        &mut me.attrs,
        attr_json(
            "pd:new",
            &data_entry(
                &Json::obj(vec![
                    ("value", Json::str("n")),
                    ("visibility", Json::str("member")),
                ]),
                false,
            ),
            false,
        ),
    );
    let (old, new) = (render(&before, viewer), render(&after, viewer));
    let patches = diff(&old, &new, "2026-10-31T01:00:00.000Z");
    let replayed = apply(&old, &patches);
    let mut want = new.clone();
    set(
        &mut want,
        "lastUpdated",
        Json::str("2026-10-31T01:00:00.000Z"),
    );
    assert!(
        same(&replayed, &want),
        "replayed {replayed}\nwant {want}\npatches {}",
        Json::Arr(patches.clone())
    );
    // Every path is one the SDK's LobbyPatcher parses.
    for p in &patches {
        let path = p.get("path").as_str().unwrap();
        let ok = ["/name", "/lastUpdated", "/availableSlots", "/hostId"].contains(&path)
            || path.starts_with("/data/")
            || (path.starts_with("/players/") && {
                let rest: Vec<&str> = path.split('/').collect();
                rest.len() == 3
                    || rest[3] == "data"
                    || rest[3] == "connectionInfo"
                    || rest[3] == "allocationId"
                    || rest[3] == "lastUpdated"
            });
        assert!(ok, "LobbyPatcher doesn't know {path}");
    }
    // A reordered roster is replaced whole and still replays.
    let mut swapped = before.clone();
    swapped.members.swap(0, 1);
    let p2 = diff(&old, &render(&swapped, viewer), "t");
    let mut want2 = render(&swapped, viewer);
    set(&mut want2, "lastUpdated", Json::str("t"));
    assert!(same(&apply(&old, &p2), &want2));
}

#[test]
fn unchanged_views_need_only_the_timestamp() {
    let v = render(&lobby(), peer(1));
    assert_eq!(diff(&v, &v, "t").len(), 1);
}

#[test]
fn routes_without_a_lan_are_not_found() {
    // Tests run outside a game started through PeerParty: every route answers in Lobby's error shape.
    let (status, body) = handle("GET", "/v1/abc", &Json::Null);
    assert_eq!(status, 404);
    assert_eq!(
        Json::parse(&body).unwrap().get("code").as_f64(),
        Some(NOT_FOUND as f64)
    );
    assert_eq!(
        handle("POST", "/v1/nope/nope/nope/nope", &Json::Null).0,
        404
    );
}

#[test]
fn password_hashes_depend_on_the_lobby() {
    assert_ne!(
        password_hash("a", "password1"),
        password_hash("b", "password1")
    );
    assert_eq!(password_hash("a", "password1").len(), 64);
}

#[test]
fn password_hash_matches_legacy_lowercase_hex() {
    for (lobby, password) in [
        ("a", "password1"),
        ("room-123", ""),
        ("", "hunter2"),
        ("lobby-utf8-\u{00e9}", "p\u{00e0}ss"),
    ] {
        let legacy: String =
            crate::util::crypto::sha256(format!("peerparty-ugs:{lobby}:{password}").as_bytes())
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
        let got = password_hash(lobby, password);
        assert_eq!(got, legacy);
        assert_eq!(got.len(), 64);
        assert_eq!(got.capacity(), 64);
    }
}

#[test]
fn the_host_checks_lock_and_password_and_searchers_see_neither() {
    let mut l = lobby();
    assert_eq!(join_check(&l, peer(9), ""), None);
    l.attrs.push(password_attr(&l.id, "password1"));
    assert_eq!(join_check(&l, peer(9), "password1"), None);
    assert_eq!(
        join_check(&l, peer(9), "password2"),
        Some(JoinResult::WrongSecret)
    );
    assert_eq!(join_check(&l, peer(9), ""), Some(JoinResult::WrongSecret));
    // The hash is for members only: a search result doesn't carry it.
    assert!(find_attr(&l.public_view().attrs, PASSWORD_KEY).is_none());
    let mut m = meta(&l);
    set(&mut m, "isLocked", Json::Bool(true));
    set_attr(&mut l.attrs, attr_json("ugs", &m, true));
    assert_eq!(
        join_check(&l, peer(9), "password1"),
        Some(JoinResult::NotAllowed)
    );
}

#[test]
fn record_view_publishes_changes_without_nested_sdk_locks() {
    let id = "lock-order-test-lobby";
    forget(id);
    let mut l = lobby();
    l.id = id.into();
    let v1 = render(&l, peer(1));
    let r1 = record_view(id, v1, "2026-01-01T00:00:00Z".into());
    assert_eq!(r1.get("version").as_f64(), Some(1.0));

    // Mutating the view triggers a Wire publish; holding `ugs.lobby.track` across
    // `wire::publish` would panic under the strict SdkState lock-order check.
    l.max_members += 1;
    let v2 = render(&l, peer(1));
    let r2 = record_view(id, v2, "2026-01-01T00:00:01Z".into());
    assert_eq!(r2.get("version").as_f64(), Some(2.0));
    forget(id);
}

#[test]
fn bad_data_validates_visibility_and_index_case_insensitively() {
    let ok = Json::obj(vec![
        (
            "a",
            Json::obj(vec![
                ("visibility", Json::str("Public")),
                ("index", Json::str("s1")),
                ("value", Json::str("hello")),
            ]),
        ),
        (
            "b",
            Json::obj(vec![
                ("visibility", Json::str("MEMBER")),
                ("index", Json::str("n5")),
                ("value", Json::str("42.5")),
            ]),
        ),
        ("c", Json::obj(vec![("visibility", Json::str("PrIvAtE"))])),
    ]);
    assert_eq!(bad_data(&ok, true), None);

    let bad_vis = Json::obj(vec![(
        "k",
        Json::obj(vec![("visibility", Json::str("BoGuS"))]),
    )]);
    assert_eq!(
        bad_data(&bad_vis, true).as_deref(),
        Some("data 'k' has visibility 'bogus'")
    );

    let bad_idx = Json::obj(vec![("k", Json::obj(vec![("index", Json::str("x1"))]))]);
    assert_eq!(
        bad_data(&bad_idx, true).as_deref(),
        Some("data 'k' has index 'X1'")
    );

    let bad_num = Json::obj(vec![(
        "k",
        Json::obj(vec![
            ("index", Json::str("n2")),
            ("value", Json::str("not-a-number")),
        ]),
    )]);
    assert_eq!(
        bad_data(&bad_num, true).as_deref(),
        Some("data 'k' is under a numeric index but isn't a number")
    );
}
