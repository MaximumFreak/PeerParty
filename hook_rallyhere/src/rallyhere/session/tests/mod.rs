mod joins;
mod notify;
mod platform;

#[allow(unused_imports)]
use super::routes::*;
#[allow(unused_imports)]
use super::*;
use crate::rallyhere::tests_support::{call_with, test_world};
use crate::rallyhere::{Reply, State, World};
use std::time::Instant;

const A: PeerId = PeerId([1; 16]);
const B: PeerId = PeerId([2; 16]);
const C: PeerId = PeerId([3; 16]);
const D: PeerId = PeerId([4; 16]);

fn json(s: &str) -> Json {
    Json::parse(s).unwrap()
}

fn settings(platform: &str) -> Option<Json> {
    Some(Json::obj(vec![
        ("platform", Json::str(platform)),
        ("input", Json::str("gamepad")),
    ]))
}

fn session() -> Session {
    Session {
        kind: "example_match".into(),
        region: "1".into(),
        created: "2025-01-02T03:04:05.123456Z".into(),
        joinability: Joinability {
            open: false,
            friends: true,
            platform: false,
        },
        teams: vec![Team { id: 0, max_size: 4 }, Team { id: 1, max_size: 2 }],
        browser: None,
        instance: None,
        platform_session: None,
        short_code: None,
        overrides: Vec::new(),
    }
}

fn member(id: PeerId, f: PlayerFields) -> Member {
    Member {
        id,
        attrs: f.to_attrs(),
    }
}

fn lobby(s: &Session, members: Vec<Member>) -> Lobby {
    let mut l = Lobby::new(NS);
    l.id = "0b2c5e9a-1111-4222-8333-444455556666".into();
    l.owner = A;
    l.attrs = s.to_attrs();
    l.members = members;
    l
}

fn players(j: &Json, team: usize) -> Vec<Json> {
    j.get("teams").as_arr()[team]
        .get("players")
        .as_arr()
        .to_vec()
}

#[test]
fn a_lobby_renders_as_the_session_json() {
    let mut s = session();
    s.overrides = vec![(
        player_uuid(C),
        PlayerFields {
            status: Some("invited".into()),
            ..Default::default()
        },
    )];
    let l = lobby(
        &s,
        vec![
            member(
                A,
                PlayerFields {
                    team: Some(0),
                    version: Some("1.0.0".into()),
                    client_settings: settings("Steam"),
                    joined: Some("t1".into()),
                    ..Default::default()
                },
            ),
            member(
                B,
                PlayerFields {
                    team: Some(1),
                    ..Default::default()
                },
            ),
            member(
                C,
                PlayerFields {
                    team: Some(0),
                    client_settings: settings("Steam"),
                    ..Default::default()
                },
            ),
            // A team the session doesn't have: shown on the first.
            member(
                D,
                PlayerFields {
                    team: Some(9),
                    client_settings: settings("Epic"),
                    status: Some("leader".into()),
                    ..Default::default()
                },
            ),
        ],
    );
    let j = render(&l);
    let keys: Vec<&str> = j.as_obj().iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(
        keys,
        [
            "type",
            "session_id",
            "joinable",
            "joinability",
            "teams",
            "platform_scouts",
            "created",
            "region_id"
        ],
        "optional fields absent when unset"
    );
    assert_eq!(j.get("type").as_str(), Some("example_match"));
    assert_eq!(j.get("session_id").as_str(), Some(l.id.as_str()));
    assert_eq!(j.get("joinable"), &Json::Bool(true));
    assert_eq!(
        j.get("joinability").to_string(),
        r#"{"open":false,"friends":true}"#,
        "platform isn't echoed"
    );
    assert_eq!(
        (j.get("created").as_str(), j.get("region_id").as_str()),
        (Some("2025-01-02T03:04:05.123456Z"), Some("1"))
    );
    let t0 = players(&j, 0);
    assert_eq!(j.get("teams").as_arr().len(), 2);
    assert_eq!(
        (
            j.get("teams").as_arr()[1].get("team_id").as_i64(),
            j.get("teams").as_arr()[1].get("max_size").as_i64()
        ),
        (Some(1), Some(2))
    );
    let uuids: Vec<&str> = t0
        .iter()
        .map(|p| p.get("player_uuid").as_str().unwrap())
        .collect();
    assert_eq!(uuids, [player_uuid(A), player_uuid(C), player_uuid(D)]);
    assert_eq!(
        t0[0].to_string(),
        format!(
            r#"{{"player_id":{},"player_uuid":"{}","status":"leader","version":"1.0.0","client_settings":{{"platform":"Steam","input":"gamepad"}},"joined":"t1"}}"#,
            player_id(A),
            player_uuid(A)
        )
    );
    assert_eq!(
        t0[1].get("status").as_str(),
        Some("invited"),
        "the leader's setting wins"
    );
    assert_eq!(
        t0[2].get("status").as_str(),
        Some("member"),
        "only the owner leads"
    );
    let b = &players(&j, 1)[0];
    assert_eq!(b.get("status").as_str(), Some("member"));
    assert!(
        b.get("version").is_null()
            && b.get("client_settings").is_null()
            && b.get("joined").is_null()
    );
    // One scout per platform, its first player.
    let scouts = j.get("platform_scouts");
    assert_eq!(scouts.as_obj().len(), 2);
    assert_eq!(
        scouts.get("Steam").get("player_uuid").as_str(),
        Some(player_uuid(A).as_str())
    );
    assert_eq!(
        scouts.get("Epic").get("player_uuid").as_str(),
        Some(player_uuid(D).as_str())
    );
    assert_eq!(scouts.get("Epic").get("platform").as_str(), Some("Epic"));

    // Optional fields, once set, in their place.
    s.instance = Some(json(r#"{"instance_id":"i1"}"#));
    s.platform_session = Some(json(r#"[{"platform":"Steam"}]"#));
    s.short_code = Some("AB12C".into());
    let j = render(&lobby(&s, l.members.clone()));
    let keys: Vec<&str> = j.as_obj().iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(
        keys,
        [
            "type",
            "session_id",
            "instance",
            "joinable",
            "joinability",
            "teams",
            "platform_session",
            "platform_scouts",
            "created",
            "region_id",
            "short_code"
        ]
    );
    assert_eq!(j.get("instance").get("instance_id").as_str(), Some("i1"));
    assert_eq!(j.get("short_code").as_str(), Some("AB12C"));
}

#[test]
fn joinable_is_any_of_open_friends_and_platform() {
    for (open, friends, platform) in [
        (false, false, false),
        (true, false, false),
        (false, true, false),
        (false, false, true),
        (true, true, true),
    ] {
        let mut s = session();
        s.joinability = Joinability {
            open,
            friends,
            platform,
        };
        let j = render(&lobby(&s, vec![]));
        assert_eq!(j.get("joinable"), &Json::Bool(open || friends || platform));
        assert_eq!(
            (
                j.get("joinability").get("open").as_bool(),
                j.get("joinability").get("friends").as_bool()
            ),
            (Some(open), Some(friends))
        );
    }
    let perm = |open, friends| {
        Joinability {
            open,
            friends,
            platform: true,
        }
        .permission()
    };
    assert_eq!(
        (perm(true, true), perm(false, true), perm(false, false)),
        (
            Permission::Public,
            Permission::Friends,
            Permission::InviteOnly
        )
    );
}

#[test]
fn session_and_player_fields_round_trip_through_attributes() {
    let s = Session {
        kind: "example_party".into(),
        region: "eu".into(),
        created: "2025-01-02T03:04:05.000000Z".into(),
        joinability: Joinability {
            open: true,
            friends: false,
            platform: true,
        },
        teams: vec![Team { id: 0, max_size: 3 }, Team { id: 2, max_size: 5 }],
        browser: Some(json(r#"{"custom_data":{"k":"v"},"created_timestamp":"t"}"#)),
        instance: Some(json(
            r#"{"instance_id":"i","join_params":{"public_conn_str":"x"}}"#,
        )),
        platform_session: Some(json(
            r#"[{"platform":"Steam","platform_session_id_base64":"AA=="}]"#,
        )),
        short_code: Some("ZZ9Q1".into()),
        overrides: vec![(
            player_uuid(B),
            PlayerFields {
                team: Some(2),
                status: Some("reserved".into()),
                version: Some("2".into()),
                client_settings: settings("PSN"),
                joined: Some("t".into()),
            },
        )],
    };
    let l = lobby(&s, vec![]);
    assert_eq!(Session::from_lobby(&l), s);
    assert!(
        !l.attr(K_INSTANCE).unwrap().public,
        "connection strings are for members"
    );
    assert!(l.attr(K_TYPE).unwrap().public && l.attr(K_SHORT_CODE).unwrap().public);
    let f = PlayerFields {
        team: Some(1),
        status: Some("member".into()),
        version: Some("1.2".into()),
        client_settings: settings("Steam"),
        joined: Some("t2".into()),
    };
    assert_eq!(PlayerFields::from_attrs(&f.to_attrs()), f);
    assert_eq!(PlayerFields::from_attrs(&[]), PlayerFields::default());
    assert_eq!(PlayerFields::from_json(&f.to_json()), f);
}

#[test]
fn malformed_attributes_render_as_unset() {
    let mut l = Lobby::new(NS);
    l.id = "x".into();
    l.attrs = vec![
        attr(K_TYPE, Value::Int(7)),
        attr(K_JOINABILITY, Value::Str("{not json".into())),
        attr(
            K_TEAMS,
            Value::Str(r#"[{"team_id":"a"},5,{"team_id":3}]"#.into()),
        ),
        attr(K_INSTANCE, Value::Str("[1,2]".into())),
        attr(K_PLATFORM_SESSION, Value::Bool(true)),
        attr(K_PLAYERS, Value::Str(r#"{"x":5}"#.into())),
        attr(K_SHORT_CODE, Value::Str(String::new())),
    ];
    l.members = vec![Member {
        id: A,
        attrs: vec![
            attr(M_TEAM, Value::Str("zz".into())),
            attr(M_CLIENT_SETTINGS, Value::Str("\"text\"".into())),
            attr(M_VERSION, Value::Double(1.5)),
        ],
    }];
    let j = render(&l);
    assert_eq!(j.get("type").as_str(), Some("7"));
    assert_eq!(j.get("joinable"), &Json::Bool(false));
    assert_eq!(
        j.get("teams").as_arr().len(),
        1,
        "no usable team: one team 0"
    );
    assert_eq!(j.get("teams").as_arr()[0].get("max_size").as_i64(), Some(4));
    assert!(
        j.get("instance").is_null()
            && j.get("platform_session").is_null()
            && j.get("short_code").is_null()
    );
    assert_eq!(j.get("region_id").as_str(), Some("1"));
    let p = &players(&j, 0)[0];
    assert_eq!(p.get("version").as_str(), Some("1.5"));
    assert!(p.get("client_settings").is_null());
    // No attributes at all, and no members.
    let mut bare = Lobby::new(NS);
    bare.id = "y".into();
    assert_eq!(render(&bare).get("teams").as_arr().len(), 1);
}

#[test]
fn the_etag_follows_the_session_state() {
    let s = session();
    let l = lobby(
        &s,
        vec![member(
            A,
            PlayerFields {
                team: Some(0),
                ..Default::default()
            },
        )],
    );
    let tag = etag(&l);
    assert!(tag.starts_with("W/\"") && tag.ends_with('"'));
    assert_eq!(etag(&l.clone()), tag, "another copy of the same state");
    let mut hidden = l.clone();
    hidden.bucket = "other".into();
    assert_eq!(etag(&hidden), tag, "nothing the JSON shows changed");
    let mut changes: Vec<Lobby> = Vec::new();
    let edits: [fn(&mut Session); 5] = [
        |s: &mut Session| s.region = "2".into(),
        |s: &mut Session| s.joinability.open = true,
        |s: &mut Session| s.teams[1].max_size = 3,
        |s: &mut Session| s.short_code = Some("AAAAA".into()),
        |s: &mut Session| s.instance = Some(Json::obj(vec![])),
    ];
    for edit in edits {
        let mut s2 = s.clone();
        edit(&mut s2);
        changes.push(lobby(&s2, l.members.clone()));
    }
    let mut joined = l.clone();
    joined.members.push(member(B, PlayerFields::default()));
    changes.push(joined);
    let mut moved = l.clone();
    moved.members[0] = member(
        A,
        PlayerFields {
            team: Some(1),
            ..Default::default()
        },
    );
    changes.push(moved);
    let mut led = l.clone();
    led.members.push(member(B, PlayerFields::default()));
    let before = etag(&led);
    led.owner = B;
    assert_ne!(etag(&led), before, "the leader moved");
    for c in &changes {
        assert_ne!(etag(c), tag);
    }
}

#[test]
fn a_patch_merges_teams_by_id_and_players_by_uuid() {
    let mut s = session();
    s.overrides = vec![(
        player_uuid(B),
        PlayerFields {
            version: Some("old".into()),
            ..Default::default()
        },
    )];
    let l = lobby(
        &s,
        vec![
            member(
                A,
                PlayerFields {
                    team: Some(0),
                    version: Some("1".into()),
                    ..Default::default()
                },
            ),
            member(
                B,
                PlayerFields {
                    team: Some(0),
                    ..Default::default()
                },
            ),
        ],
    );
    let body = json(&format!(
        r#"{{"region_id":"7","joinability":{{"open":true}},"password":"x",
           "teams":[{{"team_id":1,"max_size":6,"players":[{{"player_uuid":"{}","status":"reserved","client_settings":{{"platform":"Epic","input":"touch","extra":1}}}}]}},
                    {{"team_id":5,"max_size":3}},
                    {{"team_id":0,"players":[{{"player_uuid":"{}","version":"2","status":"leader"}},{{"player_uuid":"{}"}}]}}]}}"#,
        player_uuid(B).to_uppercase(),
        player_uuid(A),
        player_uuid(C)
    ));
    let out = patched(&l, &body);
    let j = render(&out);
    assert_eq!(j.get("region_id").as_str(), Some("7"));
    assert_eq!(
        j.get("joinability").to_string(),
        r#"{"open":true,"friends":true}"#
    );
    assert_eq!(out.permission, Permission::Public);
    let teams: Vec<(i64, i64)> = j
        .get("teams")
        .as_arr()
        .iter()
        .map(|t| {
            (
                t.get("team_id").as_i64().unwrap(),
                t.get("max_size").as_i64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        teams,
        [(0, 4), (1, 6), (5, 3)],
        "merged by team_id, a new one added"
    );
    assert_eq!(out.max_members, 13);
    let a = &players(&j, 0)[0];
    assert_eq!(
        (a.get("version").as_str(), a.get("status").as_str()),
        (Some("2"), Some("leader"))
    );
    let b = &players(&j, 1)[0];
    assert_eq!(b.get("player_uuid").as_str(), Some(player_uuid(B).as_str()));
    assert_eq!(
        (b.get("status").as_str(), b.get("version").as_str()),
        (Some("reserved"), Some("old"))
    );
    assert_eq!(
        b.get("client_settings").to_string(),
        r#"{"platform":"Epic","input":"touch"}"#
    );
    assert_eq!(players(&j, 0).len(), 1);
    // A player who isn't a member is nobody's business.
    assert!(
        Session::from_lobby(&out)
            .overrides
            .iter()
            .all(|(u, _)| *u != player_uuid(C))
    );
    // joinable false closes it, true opens it to friends.
    let closed = patched(&out, &json(r#"{"joinable":false}"#));
    assert_eq!(
        (render(&closed).get("joinable"), closed.permission),
        (&Json::Bool(false), Permission::InviteOnly)
    );
    let reopened = patched(&closed, &json(r#"{"joinable":true}"#));
    assert_eq!(
        (render(&reopened).get("joinable"), reopened.permission),
        (&Json::Bool(true), Permission::Friends)
    );
    // An empty patch changes nothing the JSON shows.
    assert_eq!(
        render(&patched(&out, &json("{}"))).to_string(),
        j.to_string()
    );
}

#[test]
fn templates_are_the_configs_and_a_missing_one_fails_fast() {
    let world = test_world(A, "Me", &[]);
    let mut st = State::new(None);
    st.templates = vec![
        (
            "example_party".into(),
            json(r#"{"can_be_created_by_players_directly":true}"#),
        ),
        (
            "example_match".into(),
            json(r#"{"session_type":"example_match","players_per_team":4}"#),
        ),
    ];
    let r = call_with(&world, &mut st, "GET", "/session/v1/template", &[], "");
    assert_eq!(r.status, 200);
    let j = json(&r.body);
    assert_eq!(
        j.get("templates").get("example_party").to_string(),
        r#"{"session_type":"example_party","can_be_created_by_players_directly":true}"#
    );
    assert_eq!(
        j.get("templates")
            .get("example_match")
            .get("players_per_team")
            .as_i64(),
        Some(4)
    );
    let etag = r.etag.unwrap();
    let again = call_with(
        &world,
        &mut st,
        "GET",
        "/session/v1/template",
        &[("If-None-Match", etag.as_str())],
        "",
    );
    assert_eq!((again.status, again.body.as_str()), (304, ""));
    // A type the config lacks: RallyHere's error, before the LAN is asked.
    let r = call_with(
        &world,
        &mut st,
        "POST",
        "/session/v1/session",
        &[],
        r#"{"session_type":"example_ranked"}"#,
    );
    assert_eq!(r.status, 404);
    assert_eq!(
        json(&r.body).get("error_code").as_str(),
        Some("session_template_not_found")
    );
    // Known, but no LAN here.
    let r = call_with(
        &world,
        &mut st,
        "POST",
        "/session/v1/session",
        &[],
        r#"{"session_type":"example_party"}"#,
    );
    assert_eq!(r.status, 503);
}

// ---- on the LAN ----

fn start(game: &str, port: u16, name: &str) -> Lan {
    Lan::start(peerparty_core::Options {
        game: game.into(),
        identity: peerparty_core::Identity::ephemeral(name),
        discovery_port: port,
        extra_targets: Vec::new(),
        log: |_| {},
        internet: None,
        public: None,
        lan_discovery: true,
        public_voice: None,
    })
    .expect("start")
}

fn pump(lans: &[&Lan], what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !done() {
        for l in lans {
            l.tick();
            let _ = l.poll();
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The world of `lan`'s copy, with `others` as its peers.
fn world_of(lan: &Lan, others: &[&Lan]) -> World {
    let peers: Vec<(PeerId, &str)> = others.iter().map(|o| (o.me(), "other")).collect();
    World {
        lan: Some(lan.clone()),
        ..test_world(lan.me(), "me", &peers)
    }
}

fn state() -> State {
    let mut st = State::new(None);
    st.templates = vec![
        (
            "example_match".into(),
            json(r#"{"players_per_team":3,"num_teams":2,"default_public":true}"#),
        ),
        ("example_party".into(), json(r#"{}"#)),
    ];
    st
}

fn req(world: &World, st: &mut State, method: &str, path: &str, body: &str) -> Reply {
    call_with(world, st, method, path, &[], body)
}

#[test]
fn one_copy_creates_gets_patches_and_leaves() {
    let port = peerparty_core::test_ports::claim(1);
    let lan = start(
        &format!("test:rallyhere:one:{}", std::process::id()),
        port,
        "a",
    );
    let world = world_of(&lan, &[]);
    let mut st = state();
    let r = req(
        &world,
        &mut st,
        "POST",
        "/session/v1/session",
        r#"{"session_type":"example_match","client_version":"1.0.0","client_settings":{"platform":"Steam","input":"gamepad"}}"#,
    );
    assert_eq!(r.status, 200, "{}", r.body);
    let id = json(&r.body)
        .get("session_id")
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(json(&r.body).as_obj().len(), 1);
    let l = lan.lobby(&id).unwrap();
    assert_eq!(
        (l.namespace.as_str(), l.owner, l.max_members, l.permission),
        (NS, lan.me(), 6, Permission::Public)
    );
    // The same type again: the session we are in.
    let again = req(
        &world,
        &mut st,
        "POST",
        "/session/v1/session",
        r#"{"session_type":"example_match"}"#,
    );
    assert_eq!(
        json(&again.body).get("session_id").as_str(),
        Some(id.as_str())
    );
    // A party: no region given is "1", not public is friends.
    let party = req(
        &world,
        &mut st,
        "POST",
        "/session/v1/session",
        r#"{"session_type":"example_party","region_id":"unknown-region"}"#,
    );
    let party_id = json(&party.body)
        .get("session_id")
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        lan.lobby(&party_id).unwrap().permission,
        Permission::Friends
    );

    let r = req(
        &world,
        &mut st,
        "GET",
        &format!("/session/v1/session/{}?refresh_ttl=true", id.to_uppercase()),
        "",
    );
    assert_eq!(r.status, 200);
    let j = json(&r.body);
    assert_eq!(
        (
            j.get("type").as_str(),
            j.get("region_id").as_str(),
            j.get("joinable")
        ),
        (Some("example_match"), Some("1"), &Json::Bool(true))
    );
    assert_eq!(j.get("teams").as_arr().len(), 2);
    let me = &players(&j, 0)[0];
    assert_eq!(
        (me.get("status").as_str(), me.get("version").as_str()),
        (Some("leader"), Some("1.0.0"))
    );
    assert_eq!(
        me.get("client_settings").to_string(),
        r#"{"platform":"Steam","input":"gamepad"}"#
    );
    assert!(me.get("joined").as_str().is_some());
    assert_eq!(
        render(&lan.lobby(&party_id).unwrap())
            .get("region_id")
            .as_str(),
        Some("unknown-region")
    );
    let etag = r.etag.clone().unwrap();
    let cached = call_with(
        &world,
        &mut st,
        "GET",
        &format!("/session/v1/session/{id}"),
        &[("If-None-Match", etag.as_str())],
        "",
    );
    assert_eq!((cached.status, cached.body.as_str()), (304, ""));
    assert_eq!(
        req(
            &world,
            &mut st,
            "GET",
            "/session/v1/session/00000000-0000-4000-8000-000000000000",
            ""
        )
        .status,
        404
    );

    let r = req(
        &world,
        &mut st,
        "PATCH",
        &format!("/session/v1/session/{id}"),
        r#"{"joinability":{"open":false,"friends":true},"region_id":"2"}"#,
    );
    assert_eq!(r.status, 200);
    assert_eq!(json(&r.body).get("region_id").as_str(), Some("2"));
    assert_ne!(r.etag.as_deref(), Some(etag.as_str()));
    assert_eq!(lan.lobby(&id).unwrap().permission, Permission::Friends);
    let fresh = call_with(
        &world,
        &mut st,
        "GET",
        &format!("/session/v1/session/{id}"),
        &[("If-None-Match", etag.as_str())],
        "",
    );
    assert_eq!((fresh.status, fresh.etag), (200, r.etag));

    // me/session, then leave and kick ourselves out of the other.
    let mine = req(&world, &mut st, "GET", "/session/v1/player/me/session", "");
    let j = json(&mine.body);
    assert_eq!(
        j.get("sessions")
            .get("example_match")
            .get("session_ids")
            .as_arr(),
        [Json::str(&id)]
    );
    assert_eq!(
        j.get("sessions").get("example_party").get("type").as_str(),
        Some("example_party")
    );
    assert!(j.get("last_updated_timestamp").as_str().is_some());
    let same = call_with(
        &world,
        &mut st,
        "GET",
        "/session/v1/player/me/session",
        &[("If-None-Match", mine.etag.as_deref().unwrap())],
        "",
    );
    assert_eq!(same.status, 304, "an unchanged list keeps its ETag");
    assert_eq!(
        req(
            &world,
            &mut st,
            "DELETE",
            &format!("/session/v1/session/{id}/player/me"),
            ""
        )
        .status,
        204
    );
    assert_eq!(
        req(
            &world,
            &mut st,
            "DELETE",
            &format!("/session/v1/session/{id}/player/me"),
            ""
        )
        .status,
        404
    );
    let r = req(
        &world,
        &mut st,
        "DELETE",
        &format!(
            "/session/v1/session/{party_id}/player/uuid/{}",
            player_uuid(PeerId([9; 16]))
        ),
        "",
    );
    assert_eq!(
        (r.status, json(&r.body).get("error_code").as_str()),
        (404, Some("session_player_not_found"))
    );
    let r = req(
        &world,
        &mut st,
        "DELETE",
        &format!(
            "/session/v1/session/{party_id}/player/uuid/{}",
            player_uuid(lan.me()).to_uppercase()
        ),
        "",
    );
    assert_eq!((r.status, r.body.as_str()), (204, ""));
    let none = req(&world, &mut st, "GET", "/session/v1/player/me/session", "");
    assert_eq!((none.status, none.body.as_str()), (200, "{}"));
    assert_eq!(
        req(
            &world,
            &mut st,
            "GET",
            &format!("/session/v1/session/{id}"),
            ""
        )
        .status,
        404
    );
}

#[test]
fn two_copies_share_a_session_and_its_leader_moves_on() {
    let port = peerparty_core::test_ports::claim(1);
    let game = format!("test:rallyhere:two:{}", std::process::id());
    let (a, b) = (start(&game, port, "a"), start(&game, port, "b"));
    pump(&[&a, &b], "the copies to meet", || {
        a.peers().iter().any(|(p, _)| *p == b.me()) && b.peers().iter().any(|(p, _)| *p == a.me())
    });
    let (wa, wb) = (world_of(&a, &[&b]), world_of(&b, &[&a]));
    let (mut sa, mut sb) = (state(), state());

    let r = req(
        &wa,
        &mut sa,
        "POST",
        "/session/v1/session",
        r#"{"session_type":"example_match","client_settings":{"platform":"Steam","input":"gamepad"}}"#,
    );
    let id = json(&r.body)
        .get("session_id")
        .as_str()
        .unwrap()
        .to_string();
    // The LAN's own join stands in for the join route here.
    b.join_by_id(NS, &id).unwrap();
    pump(&[&a, &b], "the join", || {
        b.lobby(&id).is_some_and(|l| l.members.len() == 2)
            && a.lobby(&id).is_some_and(|l| l.members.len() == 2)
    });
    // A short code set by the leader.
    let mut l = a.lobby(&id).unwrap();
    peerparty_core::set_attr(&mut l.attrs, attr(K_SHORT_CODE, Value::Str("QX7K2".into())));
    a.update(&id, Some(&l), &[], &[]).unwrap();
    pump(&[&a, &b], "the code", || {
        b.lobby(&id).is_some_and(|l| l.attr(K_SHORT_CODE).is_some())
    });

    // Every copy answers the same JSON and ETag, by id and by short code.
    let ga = req(
        &wa,
        &mut sa,
        "GET",
        &format!("/session/v1/session/{id}"),
        "",
    );
    for (w, s) in [(&wa, &mut sa), (&wb, &mut sb)] {
        for key in [id.as_str(), "qx7k2"] {
            let g = req(w, s, "GET", &format!("/session/v1/session/{key}"), "");
            assert_eq!((g.status, &g.body, &g.etag), (200, &ga.body, &ga.etag));
        }
    }
    let j = json(&ga.body);
    let team = players(&j, 0);
    let statuses: Vec<&str> = team
        .iter()
        .map(|p| p.get("status").as_str().unwrap())
        .collect();
    assert_eq!(statuses, ["leader", "member"]);

    // Only the leader patches or removes others.
    let bpatch = req(
        &wb,
        &mut sb,
        "PATCH",
        &format!("/session/v1/session/{id}"),
        r#"{"region_id":"9"}"#,
    );
    assert_eq!(
        (bpatch.status, json(&bpatch.body).get("error_code").as_str()),
        (404, Some("not_owner"))
    );
    let bkick = req(
        &wb,
        &mut sb,
        "DELETE",
        &format!(
            "/session/v1/session/{id}/player/uuid/{}",
            player_uuid(a.me())
        ),
        "",
    );
    assert_eq!(
        (bkick.status, json(&bkick.body).get("error_code").as_str()),
        (404, Some("not_owner"))
    );
    let body = format!(
        r#"{{"region_id":"9","teams":[{{"team_id":1,"players":[{{"player_uuid":"{}","version":"3"}}]}}]}}"#,
        player_uuid(b.me())
    );
    let apatch = req(
        &wa,
        &mut sa,
        "PATCH",
        &format!("/session/v1/session/{id}"),
        &body,
    );
    assert_eq!(apatch.status, 200);
    assert_eq!(
        players(&json(&apatch.body), 1)[0].get("version").as_str(),
        Some("3")
    );
    pump(&[&a, &b], "the patch", || {
        b.lobby(&id)
            .is_some_and(|l| etag(&l) == apatch.etag.clone().unwrap())
    });
    assert_eq!(
        req(
            &wb,
            &mut sb,
            "GET",
            &format!("/session/v1/session/{id}"),
            ""
        )
        .body,
        apatch.body
    );

    // The leader removes B: gone from B's sessions.
    assert_eq!(
        req(
            &wa,
            &mut sa,
            "DELETE",
            &format!(
                "/session/v1/session/{id}/player/uuid/{}",
                player_uuid(b.me())
            ),
            ""
        )
        .status,
        204
    );
    pump(&[&a, &b], "the kick", || b.lobby(&id).is_none());
    assert_eq!(
        req(&wb, &mut sb, "GET", "/session/v1/player/me/session", "").body,
        "{}"
    );
    assert!(
        Session::from_lobby(&a.lobby(&id).unwrap())
            .overrides
            .is_empty(),
        "what the leader set for B goes with B"
    );

    // A second session: its leader leaves and the other copy leads it.
    let r = req(
        &wa,
        &mut sa,
        "POST",
        "/session/v1/session",
        r#"{"session_type":"example_party"}"#,
    );
    let party = json(&r.body)
        .get("session_id")
        .as_str()
        .unwrap()
        .to_string();
    b.join_by_id(NS, &party).unwrap();
    pump(&[&a, &b], "the second join", || {
        b.lobby(&party).is_some_and(|l| l.members.len() == 2)
    });
    assert_eq!(
        req(
            &wa,
            &mut sa,
            "DELETE",
            &format!("/session/v1/session/{party}/player/me"),
            ""
        )
        .status,
        204
    );
    pump(&[&a, &b], "the new leader", || {
        b.lobby(&party)
            .is_some_and(|l| l.owner == b.me() && l.members.len() == 1)
    });
    let g = req(
        &wb,
        &mut sb,
        "GET",
        &format!("/session/v1/session/{party}"),
        "",
    );
    let ps = players(&json(&g.body), 0);
    assert_eq!(
        (
            ps.len(),
            ps[0].get("player_uuid").as_str(),
            ps[0].get("status").as_str()
        ),
        (1, Some(player_uuid(b.me()).as_str()), Some("leader"))
    );
    let mine = json(&req(&wa, &mut sa, "GET", "/session/v1/player/me/session", "").body);
    assert!(mine.get("sessions").get("example_party").is_null());
    assert_eq!(
        on_events(
            &b,
            &[
                Event::LobbyUpdated {
                    lobby: party.clone()
                },
                Event::LobbyUpdated {
                    lobby: party.clone()
                },
                Event::LobbyUpdated {
                    lobby: "other".into()
                }
            ]
        ),
        [party]
    );
}

// ---- Joins, short codes, browser, the small routes, bounds ----

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Keeps a copy's LAN going and its events going to `on_events`, as the layer's pump
/// does, until dropped.
struct Pumped(Arc<AtomicBool>);

impl Pumped {
    fn of(lan: &Lan) -> Pumped {
        let stop = Arc::new(AtomicBool::new(false));
        let (flag, lan) = (stop.clone(), lan.clone());
        std::thread::spawn(move || {
            while !flag.load(Ordering::Relaxed) {
                lan.tick();
                let events = lan.poll();
                on_events(&lan, &events);
                std::thread::sleep(Duration::from_millis(10));
            }
        });
        Pumped(stop)
    }
}

impl Drop for Pumped {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

fn wait_until(what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn code(r: &Reply) -> Option<String> {
    json(&r.body).get("error_code").as_str().map(str::to_string)
}
