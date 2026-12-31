//! AccelByte Match2 v1 matchmaking ticket and Friends/Presence REST handlers.

use peerparty_core::{Attr, Lobby, Member, Permission, Value};

use crate::https::Request;
use crate::util::encoding::uuid;
use crate::util::json::Json;
use crate::util::time::now_iso;

use super::super::MM_NS;
use super::super::auth::{form_get, local_identity, note_namespace};
use super::super::lobby_ws::{
    MatchTicket, all_friend_ids, ensure_pump, get_match_ticket, insert_match_ticket,
    list_match_tickets, local_presence, mutate_friend, push_message_notif, remove_match_ticket,
};
use super::json_error;

// --- Match2 v1 Handlers ---------------------------------------------------------------------

/// `POST /match2/v1/namespaces/{ns}/match-tickets`.
pub fn create_match_ticket(ns: &str, req: &Request) -> (u16, String) {
    note_namespace(ns);
    ensure_pump();
    let body = std::str::from_utf8(&req.body).ok().and_then(Json::parse);
    let match_pool = crate::util::baas::clamp_trimmed_chars(
        body.as_ref()
            .and_then(|j| j.get_str("matchPool"))
            .unwrap_or("default"),
        super::MAX_META_LEN,
    );
    let attrs_json = body
        .as_ref()
        .map(|j| j.get("attributes"))
        .filter(|a| !a.is_null())
        .map(ToString::to_string)
        .unwrap_or_else(|| "{}".to_string());

    let ticket_id = uuid();
    let lobby_id = uuid();
    let now = now_iso();

    let ticket = MatchTicket {
        ticket_id: ticket_id.clone(),
        match_pool: match_pool.clone(),
        namespace: ns.to_string(),
        lobby_id: lobby_id.clone(),
        created_at: now,
        min_players: 2,
        max_players: 8,
        attributes_json: attrs_json,
        matched_session_id: None,
    };

    if !insert_match_ticket(ticket) {
        return json_error(429, 20002, "too many active match tickets");
    }

    if let Some(lan) = crate::net::lan() {
        let mut lobby = Lobby::new(MM_NS);
        lobby.id = lobby_id;
        lobby.owner = lan.me();
        lobby.max_members = 1;
        lobby.permission = Permission::Public;
        lobby.join_by_id = false;
        lobby.attrs = vec![
            Attr {
                key: "match_pool".into(),
                value: Value::Str(match_pool.clone()),
                public: true,
            },
            Attr {
                key: "ticket_id".into(),
                value: Value::Str(ticket_id.clone()),
                public: true,
            },
        ];
        lobby.members = vec![Member {
            id: lan.me(),
            attrs: Vec::new(),
        }];
        if let Err(e) = lan.create_lobby(lobby) {
            crate::log!("accelbyte session: lan.create_lobby match ticket failed: {e:?}");
            remove_match_ticket(&ticket_id);
            return json_error(500, 20000, "match ticket creation failed");
        }
    }

    push_message_notif(
        "OnMatchmakingStarted",
        &Json::obj(vec![
            ("TicketID", Json::str(&ticket_id)),
            ("MatchPool", Json::str(&match_pool)),
        ]),
    );

    (
        201,
        Json::obj(vec![
            ("matchTicketID", Json::str(&ticket_id)),
            ("queueTime", Json::int(1)),
        ])
        .to_string(),
    )
}

fn ticket_to_json(t: &MatchTicket) -> Json {
    let attrs = Json::parse(&t.attributes_json).unwrap_or_else(|| Json::obj(vec![]));
    let mut fields = vec![
        ("ticketID", Json::str(&t.ticket_id)),
        ("matchPool", Json::str(&t.match_pool)),
        ("namespace", Json::str(&t.namespace)),
        ("createdAt", Json::str(&t.created_at)),
        ("isActive", Json::Bool(t.matched_session_id.is_none())),
        ("attributes", attrs),
    ];
    if let Some(ref sid) = t.matched_session_id {
        fields.push(("sessionID", Json::str(sid)));
    }
    Json::obj(fields)
}

/// `GET /match2/v1/namespaces/{ns}/match-tickets/me`.
pub fn my_match_tickets(ns: &str) -> (u16, String) {
    note_namespace(ns);
    let data: Vec<Json> = list_match_tickets()
        .into_iter()
        .filter(|t| t.namespace == ns)
        .map(|t| ticket_to_json(&t))
        .collect();
    (200, Json::obj(vec![("data", Json::Arr(data))]).to_string())
}

/// `GET /match2/v1/namespaces/{ns}/match-tickets/{ticketId}`.
pub fn get_match_ticket_http(ns: &str, ticket_id: &str) -> (u16, String) {
    note_namespace(ns);
    match get_match_ticket(ticket_id) {
        Some(t) => (200, ticket_to_json(&t).to_string()),
        None => json_error(404, 20041, "match ticket not found"),
    }
}

/// `DELETE /match2/v1/namespaces/{ns}/match-tickets/{ticketId}`.
pub fn delete_match_ticket_http(ns: &str, ticket_id: &str) -> (u16, String) {
    note_namespace(ns);
    if let Some(t) = remove_match_ticket(ticket_id)
        && let Some(lan) = crate::net::lan()
        && let Err(e) = lan.leave(&t.lobby_id)
    {
        crate::log!(
            "accelbyte session: lan.leave match ticket({}) failed: {e:?}",
            t.lobby_id
        );
    }
    (204, String::new())
}

// --- Friends, Presence, Blocked & Notification REST Handlers --------------------------------

/// `GET/POST/DELETE /friends/namespaces/{ns}/me` and friend request endpoints.
pub fn handle_friends(ns: &str, req: &Request) -> (u16, String) {
    note_namespace(ns);
    if req.method == "POST" {
        if let Ok(body) = std::str::from_utf8(&req.body)
            && let Some(json) = Json::parse(body)
            && let Some(fid) = json
                .get_str("friendId")
                .or_else(|| json.get_str("friendID"))
                .or_else(|| json.get_str("userId"))
        {
            mutate_friend(fid, true);
        }
        return (201, "{}".to_string());
    }
    if req.method == "DELETE" {
        if let Ok(body) = std::str::from_utf8(&req.body)
            && let Some(json) = Json::parse(body)
            && let Some(fid) = json
                .get_str("friendId")
                .or_else(|| json.get_str("friendID"))
        {
            mutate_friend(fid, false);
        }
        return (204, String::new());
    }
    let ids: Vec<Json> = all_friend_ids().into_iter().map(Json::Str).collect();
    (
        200,
        Json::obj(vec![
            ("friendIDs", Json::Arr(ids)),
            ("paging", Json::obj(vec![])),
        ])
        .to_string(),
    )
}

/// `GET /lobby/v1/public/presence/namespaces/{ns}/users/presence?userIds=...`.
pub fn get_users_presence(ns: &str, query: &[(String, String)]) -> (u16, String) {
    note_namespace(ns);
    let (me_uid, _) = local_identity();
    let (my_avail, my_act) = local_presence();
    let now = now_iso();
    let requested: Vec<String> = form_get(query, "userIds")
        .map(|raw| {
            raw.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .take(100)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_else(all_friend_ids);

    let data: Vec<Json> = requested
        .into_iter()
        .map(|uid| {
            let (avail, act) = if uid.eq_ignore_ascii_case(&me_uid) {
                (my_avail.as_str(), my_act.as_str())
            } else {
                ("online", "")
            };
            Json::obj(vec![
                ("userID", Json::str(&uid)),
                ("availability", Json::str(avail)),
                ("activity", Json::str(act)),
                ("namespace", Json::str(ns)),
                ("lastSeenAt", Json::str(&now)),
            ])
        })
        .collect();
    let total = data.len() as i64;
    (
        200,
        Json::obj(vec![
            ("data", Json::Arr(data)),
            ("online", Json::int(total)),
            ("busy", Json::int(0)),
            ("invisible", Json::int(0)),
            ("offline", Json::int(0)),
        ])
        .to_string(),
    )
}
