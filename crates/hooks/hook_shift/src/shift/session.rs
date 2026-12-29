//! Sessions, lobbies, matchmaking, presence, and telemetry endpoints for Gearbox SHiFT
//! (`odyssey.services.gearboxsoftware.com`, `lobby.services.gearboxsoftware.com`,
//! `matchmaking.services.gearboxsoftware.com`, `presence.services.gearboxsoftware.com`,
//! `maw.services.gearboxsoftware.com`).
//!
//! Sessions and matchmaking tickets are backed by PeerParty's LAN lobbies under namespace
//! `NS` (`"shift"`), with strict size/count bounds on untrusted attributes.

use std::time::{Duration, Instant};

use peerparty_core::{Attr, Event, JoinResult, Lobby, Permission, Query, Value};

use crate::host::Request;
use crate::host::net::Front;
use crate::log;
use crate::util::json::Json;

use super::Subdomain;
use super::account;

/// PeerParty LAN lobby namespace for SHiFT sessions (listed in `hub::OTHER_LOBBIES`).
pub const NS: &str = "shift";

const MAX_ATTRS: usize = 32;
const MAX_KEY_LEN: usize = 64;
const MAX_VAL_LEN: usize = 512;
const MAX_MEMBERS: u32 = 16;
const MAX_SESSIONS: usize = 32;
const SEARCH_WAIT: Duration = Duration::from_millis(1200);
const JOIN_WAIT: Duration = Duration::from_millis(2000);

/// Handles telemetry, presence, and session/lobby/matchmaking routes.
pub fn handle(sub: Subdomain, req: &Request, path: &str) -> Option<(&'static str, u16, String)> {
    let lower = path.to_ascii_lowercase();

    // Telemetry and analytics succeed fast with no content so clients never block.
    if matches!(sub, Subdomain::Maw | Subdomain::Caliber)
        || lower.contains("/telemetry")
        || lower.contains("/metrics")
        || lower.contains("/analytics")
        || lower.contains("/crash")
        || lower.contains("/diagnostics")
        || lower.ends_with("/bundles")
    {
        return Some(("session.telemetry", 204, String::new()));
    }

    if lower.contains("/hermesid") {
        return Some(handle_hermes_id(path));
    }

    if lower.contains("/crossplay") {
        return Some((
            "hermes.crossplay",
            200,
            Json::obj(vec![
                ("status", Json::str("ok")),
                ("enabled", Json::Bool(true)),
                (
                    "services",
                    Json::Arr(vec![Json::str("steam"), Json::str("epic"), Json::str("pc")]),
                ),
            ])
            .to_string(),
        ));
    }

    if matches!(sub, Subdomain::Zeppelin) || lower.contains("/qos_servers") {
        return Some((
            "zeppelin.qos",
            200,
            Json::obj(vec![
                ("status", Json::str("ok")),
                ("qos_servers", Json::Arr(Vec::new())),
                ("servers", Json::Arr(Vec::new())),
            ])
            .to_string(),
        ));
    }

    if matches!(sub, Subdomain::Odyssey) && lower.contains("/experiences") {
        return Some((
            "odyssey.experiences",
            200,
            Json::obj(vec![
                ("status", Json::str("ok")),
                ("experiences", Json::Arr(Vec::new())),
            ])
            .to_string(),
        ));
    }

    if matches!(sub, Subdomain::Presence)
        || lower.contains("/presence")
        || lower.contains("/heartbeat")
        || lower.contains("/keepalive")
        || lower.ends_with("/ping")
    {
        return Some(handle_presence(req));
    }

    let is_session_host = matches!(
        sub,
        Subdomain::Odyssey
            | Subdomain::Hermes
            | Subdomain::Lobby
            | Subdomain::Matchmaking
            | Subdomain::Zeppelin
    );
    if is_session_host
        || lower.contains("/session")
        || lower.contains("/game_sessions")
        || lower.contains("/hangout")
        || lower.contains("/lobby")
        || lower.contains("/lobbies")
        || lower.contains("/matchmaking")
        || lower.contains("/match")
        || lower.contains("/ticket")
        || lower.contains("/party")
        || lower.contains("/parties")
    {
        return Some(handle_session(req, path));
    }

    None
}

fn handle_hermes_id(path: &str) -> (&'static str, u16, String) {
    let (me, _) = account::current_identity();
    let id = account::shift_id_str(me);
    // Look up a target user id in `/v1/client/{title}/users/{uid}/hermesid/service/{svc}`
    let segs: Vec<&str> = path
        .split('?')
        .next()
        .unwrap_or(path)
        .split('/')
        .filter(|s| !s.is_empty())
        .take(12)
        .collect();
    let target = segs
        .iter()
        .position(|s| s.eq_ignore_ascii_case("users"))
        .and_then(|i| segs.get(i + 1))
        .copied()
        .filter(|s| !s.eq_ignore_ascii_case("me") && s.len() <= 64)
        .unwrap_or(&id);
    let hermes_node = format!("shift_{target}");
    let jid = format!("{hermes_node}@{}", super::xmpp::XMPP_DOMAIN);
    (
        "hermes.id",
        200,
        Json::obj(vec![
            ("status", Json::str("ok")),
            ("hermes_id", Json::str(&jid)),
            ("jid", Json::str(&jid)),
        ])
        .to_string(),
    )
}

fn handle_presence(req: &Request) -> (&'static str, u16, String) {
    let method = req.method.as_str();
    if matches!(method, "POST" | "PUT" | "PATCH") {
        if let Some(kv) = parse_presence_kv(&req.body) {
            crate::host::net::set_presence("shift", kv);
        }
        return (
            "session.presence.update",
            200,
            Json::obj(vec![
                ("status", Json::str("ok")),
                ("online", Json::Bool(true)),
            ])
            .to_string(),
        );
    }

    let (me, my_name) = account::current_identity();
    let mut entries = vec![presence_entry(me, &my_name, &[])];
    if let Some(lan) = crate::host::net::lan() {
        for (peer, name) in lan.peers().into_iter().take(MAX_SESSIONS) {
            if !lan.knows(peer) {
                continue;
            }
            let pres = lan.presence(peer);
            entries.push(presence_entry(peer, &name, &pres));
        }
    }
    let body = Json::obj(vec![
        ("status", Json::str("ok")),
        ("presences", Json::Arr(entries.clone())),
        ("players", Json::Arr(entries)),
    ])
    .to_string();
    ("session.presence.list", 200, body)
}

fn presence_entry(peer: peerparty_core::PeerId, name: &str, kv: &[(String, String)]) -> Json {
    let id = account::shift_id_str(peer);
    let data: Vec<(String, Json)> = kv
        .iter()
        .take(MAX_ATTRS)
        .map(|(k, v)| {
            (
                k.chars().take(MAX_KEY_LEN).collect(),
                Json::str(v.chars().take(MAX_VAL_LEN).collect::<String>()),
            )
        })
        .collect();
    Json::obj(vec![
        ("id", Json::str(&id)),
        ("shift_id", Json::str(&id)),
        ("account_id", Json::str(&id)),
        ("display_name", Json::str(name)),
        ("online", Json::Bool(true)),
        ("status", Json::str("online")),
        ("data", Json::Obj(data)),
    ])
}

fn parse_presence_kv(body: &[u8]) -> Option<Vec<(String, String)>> {
    let text = std::str::from_utf8(body).ok()?;
    let val = Json::parse(text)?;
    let Json::Obj(pairs) = val else {
        return None;
    };
    let mut out = Vec::new();
    for (k, v) in pairs.into_iter().take(MAX_ATTRS) {
        let key: String = k.chars().take(MAX_KEY_LEN).collect();
        if key.is_empty() {
            continue;
        }
        let val_str = match v {
            Json::Str(s) => s,
            Json::Bool(b) => b.to_string(),
            Json::Int(n) => n.to_string(),
            Json::U64(n) => n.to_string(),
            Json::Num(n) => n.to_string(),
            _ => continue,
        };
        let clamped: String = val_str.chars().take(MAX_VAL_LEN).collect();
        out.push((format!("shift:{key}"), clamped));
    }
    (!out.is_empty()).then_some(out)
}

fn handle_session(req: &Request, path: &str) -> (&'static str, u16, String) {
    let Some(lan) = crate::host::net::lan() else {
        return (
            "session.unavailable",
            503,
            Json::obj(vec![
                ("error", Json::str("lan_unavailable")),
                ("message", Json::str("PeerParty's LAN isn't running")),
            ])
            .to_string(),
        );
    };
    let lower = path.to_ascii_lowercase();
    let id_in_path = extract_session_id(path);
    let method = req.method.as_str();

    // Leave / delete a session.
    if method == "DELETE" || lower.ends_with("/leave") {
        if let Some(id) = id_in_path {
            let _ = lan.leave(&id);
        }
        return ("session.leave", 204, String::new());
    }

    // Join an existing session by ID.
    if method == "POST"
        && (lower.ends_with("/join") || lower.ends_with("/members"))
        && let Some(id) = id_in_path
    {
        return match lan_join_lobby(lan, &id) {
            Some(lobby) => ("session.join", 200, render_lobby(&lobby, lan).to_string()),
            None => (
                "session.join.missing",
                404,
                Json::obj(vec![
                    ("error", Json::str("session_not_found")),
                    ("id", Json::str(&id)),
                ])
                .to_string(),
            ),
        };
    }

    // Update an existing session's metadata.
    if matches!(method, "PUT" | "PATCH")
        && let Some(id) = id_in_path
    {
        if let Some(mut lobby) = lan.lobby(&id) {
            if lobby.owner != lan.me() {
                return (
                    "session.update.forbidden",
                    403,
                    Json::obj(vec![("error", Json::str("not_session_owner"))]).to_string(),
                );
            }
            apply_body_attrs(&mut lobby, &req.body);
            if let Err(err) = lan.update(&id, Some(&lobby), &[], &[]) {
                log!("shift: session update for {id} failed: {err:?}");
                return (
                    "session.update.error",
                    500,
                    Json::obj(vec![("error", Json::str("update_failed"))]).to_string(),
                );
            }
            if !lan.is_owner(&id) {
                return (
                    "session.update.forbidden",
                    403,
                    Json::obj(vec![("error", Json::str("not_session_owner"))]).to_string(),
                );
            }
            let current = lan.lobby(&id).unwrap_or(lobby);
            return (
                "session.update",
                200,
                render_lobby(&current, lan).to_string(),
            );
        }
        return (
            "session.update.missing",
            404,
            Json::obj(vec![("error", Json::str("session_not_found"))]).to_string(),
        );
    }

    // Search or list sessions across all connected LAN peers.
    if method == "GET" || lower.contains("/search") || lower.contains("/browse") {
        if let Some(id) = id_in_path
            && !lower.contains("/search")
            && !lower.contains("/browse")
        {
            if let Some(lobby) = lan
                .lobby(&id)
                .or_else(|| lan_search_lobbies(lan).into_iter().find(|l| l.id == id))
            {
                return ("session.get", 200, render_lobby(&lobby, lan).to_string());
            }
            return (
                "session.get.missing",
                404,
                Json::obj(vec![("error", Json::str("session_not_found"))]).to_string(),
            );
        }
        let sessions: Vec<Json> = lan_search_lobbies(lan)
            .into_iter()
            .take(MAX_SESSIONS)
            .map(|l| render_lobby(&l, lan))
            .collect();
        let body = Json::obj(vec![
            ("status", Json::str("ok")),
            ("sessions", Json::Arr(sessions.clone())),
            ("lobbies", Json::Arr(sessions.clone())),
            ("matches", Json::Arr(sessions)),
        ])
        .to_string();
        return ("session.list", 200, body);
    }

    // Create a new LAN-backed session / lobby / matchmaking ticket.
    let mut lobby = Lobby::new(NS);
    lobby.permission = Permission::Friends;
    apply_body_attrs(&mut lobby, &req.body);
    match lan.create_lobby(lobby) {
        Ok(created) => (
            "session.create",
            200,
            render_lobby(&created, lan).to_string(),
        ),
        Err(_) => (
            "session.create.err",
            503,
            Json::obj(vec![("error", Json::str("create_failed"))]).to_string(),
        ),
    }
}

pub(super) fn is_lobby_event(e: &Event) -> bool {
    matches!(e, Event::SearchDone { .. } | Event::JoinDone { .. })
}

fn waited_for(e: &Event) -> bool {
    is_lobby_event(e) || super::xmpp::is_xmpp_chan_request(e)
}

/// Queries all visible SHiFT lobbies across the LAN (ours and connected peers').
fn lan_search_lobbies(lan: &peerparty_core::Lan) -> Vec<Lobby> {
    crate::host::net::subscribe(Front::Shift);
    let mut q = Query::new(NS);
    q.max_results = MAX_SESSIONS as u32;
    let id = lan.search(q);
    let deadline = Instant::now() + SEARCH_WAIT;
    while Instant::now() < deadline {
        let mine = |e: &Event| matches!(e, Event::SearchDone { search, .. } if *search == id);
        if let Some(Event::SearchDone { results, .. }) =
            crate::host::net::take_one(Front::Shift, mine, waited_for)
        {
            return results;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        let before = Instant::now();
        crate::host::net::wait_events(Front::Shift, left);
        if before.elapsed() < Duration::from_millis(1) {
            let backoff =
                Duration::from_millis(5).min(deadline.saturating_duration_since(Instant::now()));
            if !backoff.is_zero() {
                std::thread::sleep(backoff);
            }
        }
    }
    lan.my_lobbies(NS)
}

/// Joins a LAN SHiFT lobby by ID, waiting briefly for the owner's confirmation.
fn lan_join_lobby(lan: &peerparty_core::Lan, id: &str) -> Option<Lobby> {
    if let Some(existing) = lan.lobby(id) {
        return Some(existing);
    }
    crate::host::net::subscribe(Front::Shift);
    match lan.join_by_id(NS, id) {
        Ok(()) => {}
        Err(peerparty_core::LobbyError::AlreadyIn) => return lan.lobby(id),
        Err(_) => return None,
    }
    let deadline = Instant::now() + JOIN_WAIT;
    while Instant::now() < deadline {
        let mine = |e: &Event| matches!(e, Event::JoinDone { lobby, .. } if lobby == id);
        if let Some(Event::JoinDone { result, .. }) =
            crate::host::net::take_one(Front::Shift, mine, waited_for)
        {
            return matches!(result, JoinResult::Ok)
                .then(|| lan.lobby(id))
                .flatten();
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        let before = Instant::now();
        crate::host::net::wait_events(Front::Shift, left);
        if before.elapsed() < Duration::from_millis(1) {
            let backoff =
                Duration::from_millis(5).min(deadline.saturating_duration_since(Instant::now()));
            if !backoff.is_zero() {
                std::thread::sleep(backoff);
            }
        }
    }
    lan.lobby(id)
}

/// Applies bounded attributes and player-cap fields from a JSON request body to `lobby`.
pub fn apply_body_attrs(lobby: &mut Lobby, body: &[u8]) {
    let Ok(text) = std::str::from_utf8(body) else {
        return;
    };
    let Some(Json::Obj(pairs)) = Json::parse(text) else {
        return;
    };
    for (k, v) in pairs.into_iter().take(MAX_ATTRS) {
        let key: String = k.chars().take(MAX_KEY_LEN).collect();
        if key.is_empty() {
            continue;
        }
        if key.eq_ignore_ascii_case("max_players")
            || key.eq_ignore_ascii_case("max_members")
            || key.eq_ignore_ascii_case("max_occupants")
        {
            if let Some(n) = v.as_u64() {
                lobby.max_members = n.clamp(1, u64::from(MAX_MEMBERS)) as u32;
            }
            continue;
        }
        if key.eq_ignore_ascii_case("public")
            && let Some(is_public) = v.as_bool()
        {
            lobby.permission = if is_public {
                Permission::Public
            } else {
                Permission::Friends
            };
            continue;
        }
        if key.eq_ignore_ascii_case("privacy")
            && let Some(p) = v.as_str()
        {
            if p.eq_ignore_ascii_case("public") {
                lobby.permission = Permission::Public;
            } else if p.eq_ignore_ascii_case("private") {
                lobby.permission = Permission::InviteOnly;
            } else {
                lobby.permission = Permission::Friends;
            }
            continue;
        }
        let attr_val = match v {
            Json::Str(s) => Value::Str(s.chars().take(MAX_VAL_LEN).collect()),
            Json::Bool(b) => Value::Bool(b),
            Json::Int(n) => Value::Int(n),
            Json::U64(n) => Value::Int(i64::try_from(n).unwrap_or(i64::MAX)),
            Json::Num(n) => Value::Double(n),
            _ => continue,
        };
        if let Some(existing) = lobby.attrs.iter_mut().find(|a| a.key == key) {
            existing.value = attr_val;
        } else if lobby.attrs.len() < MAX_ATTRS {
            lobby.attrs.push(Attr {
                key,
                value: attr_val,
                public: true,
            });
        }
    }
}

/// Extracts a session/lobby/ticket ID segment following a collection segment in `path`.
pub(crate) fn extract_session_id(path: &str) -> Option<String> {
    let base = path.split('?').next().unwrap_or(path);
    let segs: Vec<&str> = base.split('/').filter(|s| !s.is_empty()).take(12).collect();
    let collections = [
        "sessions", "session", "lobbies", "lobby", "tickets", "ticket", "parties", "party",
        "matches", "match",
    ];
    for i in 0..segs.len() {
        let lower = segs[i].to_ascii_lowercase();
        if collections.contains(&lower.as_str())
            && let Some(&next) = segs.get(i + 1)
        {
            let next_lower = next.to_ascii_lowercase();
            if !matches!(
                next_lower.as_str(),
                "search" | "browse" | "create" | "join" | "leave" | "me"
            ) && next.len() <= 128
            {
                return Some(next.to_string());
            }
        }
    }
    None
}

/// Renders a PeerParty `Lobby` into a bounded JSON response object for SHiFT clients.
pub(crate) fn render_lobby(lobby: &Lobby, lan: &peerparty_core::Lan) -> Json {
    let owner_id = account::shift_id_str(lobby.owner);
    let members: Vec<Json> = lobby
        .members
        .iter()
        .take(MAX_MEMBERS as usize)
        .map(|m| {
            let name = lan
                .peer_name(m.id)
                .or_else(|| (m.id == lan.me()).then(|| lan.name().to_string()))
                .unwrap_or_else(|| "Player".to_string());
            account::player_json(m.id, &name, true)
        })
        .collect();
    let attrs: Vec<(String, Json)> = lobby
        .attrs
        .iter()
        .take(MAX_ATTRS)
        .map(|a| {
            let val = match &a.value {
                Value::Bool(b) => Json::Bool(*b),
                Value::Int(n) => Json::int(*n),
                Value::Double(d) => Json::Num(*d),
                Value::Str(s) => Json::str(s.chars().take(MAX_VAL_LEN).collect::<String>()),
            };
            (a.key.chars().take(MAX_KEY_LEN).collect(), val)
        })
        .collect();
    let jid = format!("{}@{}", lobby.id, super::xmpp::XMPP_HANGOUTS_DOMAIN);
    let occupant_count = members.len() as i64;
    let privacy = match lobby.permission {
        Permission::Public => "public",
        Permission::Friends | Permission::Presence => "friends_only",
        Permission::InviteOnly | Permission::Unlisted => "private",
    };
    Json::obj(vec![
        ("status", Json::str("active")),
        ("id", Json::str(&lobby.id)),
        ("session_id", Json::str(&lobby.id)),
        ("lobby_id", Json::str(&lobby.id)),
        ("ticket_id", Json::str(&lobby.id)),
        ("jid", Json::str(&jid)),
        ("owner_id", Json::str(&owner_id)),
        ("host_id", Json::str(&owner_id)),
        ("max_players", Json::int(i64::from(lobby.max_members))),
        ("max_occupants", Json::int(i64::from(lobby.max_members))),
        ("occupant_count", Json::int(occupant_count)),
        ("open_slots", Json::int(i64::from(lobby.open_slots()))),
        ("crossplay", Json::Bool(true)),
        ("privacy", Json::str(privacy)),
        ("members", Json::Arr(members.clone())),
        ("occupants", Json::Arr(members)),
        ("attributes", Json::Obj(attrs.clone())),
        ("metadata", Json::Obj(attrs)),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_session_ids_and_skips_verbs() {
        assert_eq!(
            extract_session_id("/v2/sessions/sess-123/join").as_deref(),
            Some("sess-123")
        );
        assert_eq!(
            extract_session_id("/v1/lobbies/abc-def?x=1").as_deref(),
            Some("abc-def")
        );
        assert_eq!(extract_session_id("/v2/sessions/search"), None);
        assert_eq!(extract_session_id("/v2/sessions"), None);
    }

    #[test]
    fn telemetry_returns_204_fast() {
        let req = Request {
            method: "POST".into(),
            path: "/v1/events".into(),
            headers: Vec::new(),
            body: br#"{"event":"boot"}"#.to_vec(),
        };
        let (label, status, body) = handle(Subdomain::Maw, &req, &req.path).expect("handled");
        assert_eq!(label, "session.telemetry");
        assert_eq!(status, 204);
        assert!(body.is_empty());
    }

    #[test]
    fn apply_body_attrs_bounds_counts_and_sizes() {
        let mut lobby = Lobby::new(NS);
        let huge = "x".repeat(MAX_VAL_LEN * 2);
        let body = format!(r#"{{"max_players":999,"public":true,"map":"{huge}"}}"#);
        apply_body_attrs(&mut lobby, body.as_bytes());
        assert_eq!(lobby.max_members, MAX_MEMBERS);
        assert_eq!(lobby.permission, Permission::Public);
        assert_eq!(lobby.attrs.len(), 1);
        assert_eq!(lobby.attrs[0].value.text().len(), MAX_VAL_LEN);
    }

    #[test]
    fn crossplay_and_qos_servers_return_expected_json() {
        let cp_req = Request {
            method: "GET".into(),
            path: "/v1/client/testtitle/crossplay".into(),
            headers: Vec::new(),
            body: Vec::new(),
        };
        let (label, status, body) =
            handle(Subdomain::Hermes, &cp_req, &cp_req.path).expect("crossplay handled");
        assert_eq!(label, "hermes.crossplay");
        assert_eq!(status, 200);
        let cv = Json::parse(&body).expect("json");
        assert_eq!(cv.get("enabled").as_bool(), Some(true));
        assert!(!cv.get("services").as_arr().is_empty());

        let qos_req = Request {
            method: "GET".into(),
            path: "/v2_0/qos_servers".into(),
            headers: Vec::new(),
            body: Vec::new(),
        };
        let (qlabel, qstatus, qbody) =
            handle(Subdomain::Zeppelin, &qos_req, &qos_req.path).expect("qos handled");
        assert_eq!(qlabel, "zeppelin.qos");
        assert_eq!(qstatus, 200);
        let qv = Json::parse(&qbody).expect("json");
        assert!(qv.get("qos_servers").as_arr().is_empty());
    }

    #[test]
    fn apply_body_attrs_updates_existing_keys_handles_public_false_and_large_max_players() {
        let mut lobby = Lobby::new(NS);
        // 2^32 would wrap to 0 if cast to u32 before clamping.
        apply_body_attrs(
            &mut lobby,
            br#"{"max_players":4294967296,"public":true,"map":"level1"}"#,
        );
        assert_eq!(lobby.max_members, MAX_MEMBERS);
        assert_eq!(lobby.permission, Permission::Public);
        assert_eq!(lobby.attrs.len(), 1);
        assert_eq!(lobby.attrs[0].value.text(), "level1");

        // Subsequent update replaces "map" in-place and switches public back to Friends.
        apply_body_attrs(&mut lobby, br#"{"public":false,"map":"level2"}"#);
        assert_eq!(lobby.permission, Permission::Friends);
        assert_eq!(lobby.attrs.len(), 1);
        assert_eq!(lobby.attrs[0].value.text(), "level2");
    }
}
