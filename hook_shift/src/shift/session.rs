//! Sessions, lobbies, matchmaking, presence, and telemetry endpoints for Gearbox SHiFT
//! (`odyssey.services.gearboxsoftware.com`, `lobby.services.gearboxsoftware.com`,
//! `matchmaking.services.gearboxsoftware.com`, `presence.services.gearboxsoftware.com`,
//! `maw.services.gearboxsoftware.com`).
//!
//! Sessions and matchmaking tickets are backed by PeerParty's LAN lobbies under namespace
//! `NS` (`"shift"`), with strict size/count bounds on untrusted attributes.

use peerparty_core::{Attr, Lobby, Permission, Value};

use crate::host::Request;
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

/// Handles telemetry, presence, and session/lobby/matchmaking routes.
pub fn handle(sub: Subdomain, req: &Request, path: &str) -> Option<(&'static str, u16, String)> {
    let lower = path.to_ascii_lowercase();

    // Telemetry and analytics succeed fast with no content so clients never block.
    if matches!(sub, Subdomain::Maw)
        || lower.contains("/telemetry")
        || lower.contains("/metrics")
        || lower.contains("/analytics")
        || lower.contains("/crash")
        || lower.contains("/diagnostics")
    {
        return Some(("session.telemetry", 204, String::new()));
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
        Subdomain::Odyssey | Subdomain::Lobby | Subdomain::Matchmaking
    );
    if is_session_host
        || lower.contains("/session")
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
    let pairs = match val {
        Json::Obj(p) => p,
        _ => return None,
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
        return match lan.join_by_id(NS, &id) {
            Ok(()) => {
                let body = lan
                    .lobby(&id)
                    .map(|l| render_lobby(&l, lan))
                    .unwrap_or_else(|| {
                        Json::obj(vec![
                            ("id", Json::str(&id)),
                            ("status", Json::str("joined")),
                        ])
                    })
                    .to_string();
                ("session.join", 200, body)
            }
            Err(_) => (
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
            apply_body_attrs(&mut lobby, &req.body);
            let _ = lan.update(&id, Some(&lobby), &[], &[]);
            return ("session.update", 200, render_lobby(&lobby, lan).to_string());
        }
        return (
            "session.update.missing",
            404,
            Json::obj(vec![("error", Json::str("session_not_found"))]).to_string(),
        );
    }

    // Search or list sessions.
    if method == "GET" || lower.contains("/search") || lower.contains("/browse") {
        if let Some(id) = id_in_path
            && !lower.contains("/search")
            && !lower.contains("/browse")
        {
            if let Some(lobby) = lan.lobby(&id) {
                return ("session.get", 200, render_lobby(&lobby, lan).to_string());
            }
            return (
                "session.get.missing",
                404,
                Json::obj(vec![("error", Json::str("session_not_found"))]).to_string(),
            );
        }
        let sessions: Vec<Json> = lan
            .my_lobbies(NS)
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
        if key.eq_ignore_ascii_case("max_players") || key.eq_ignore_ascii_case("max_members") {
            if let Some(n) = v.as_u64() {
                lobby.max_members = (n as u32).clamp(1, MAX_MEMBERS);
            }
            continue;
        }
        if key.eq_ignore_ascii_case("public") && v.as_bool() == Some(true) {
            lobby.permission = Permission::Public;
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
        if lobby.attrs.len() < MAX_ATTRS {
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
    Json::obj(vec![
        ("status", Json::str("active")),
        ("id", Json::str(&lobby.id)),
        ("session_id", Json::str(&lobby.id)),
        ("lobby_id", Json::str(&lobby.id)),
        ("ticket_id", Json::str(&lobby.id)),
        ("owner_id", Json::str(&owner_id)),
        ("host_id", Json::str(&owner_id)),
        ("max_players", Json::int(i64::from(lobby.max_members))),
        ("open_slots", Json::int(i64::from(lobby.open_slots()))),
        ("members", Json::Arr(members)),
        ("attributes", Json::Obj(attrs)),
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
}
