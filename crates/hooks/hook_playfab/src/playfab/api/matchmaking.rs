//! PlayFab Matchmaking web API handlers delegating ticket state to `playfab::tickets`.

use crate::net;
use crate::util::json::Json;
use crate::util::time::iso;

use super::state::{ENTITY_TYPE, entity_id, error, ok};
use crate::playfab::common::lock_sdk;
pub(super) use crate::playfab::tickets::{TICKET_STATE, Ticket, advance, cancel, open_ticket};

pub(super) fn create_ticket(body: &Json) -> (u16, String) {
    let attrs = body.get("Creator").get("Attributes");
    let data = match attrs.get("EscapedDataObject").as_str() {
        Some(s) => s.to_string(),
        None if !attrs.get("DataObject").is_null() => attrs.get("DataObject").to_string(),
        None => "{}".to_string(),
    };
    let queue = body.get("QueueName").as_str().unwrap_or_default();
    let give_up = body.get("GiveUpAfterSeconds").as_f64().unwrap_or(120.0);
    match open_ticket(queue, &entity_id(), &data, give_up) {
        Ok(id) => ok(Json::obj(vec![("TicketId", Json::str(id))])),
        Err(e) => error(400, "MatchmakingTicketCreationFailed", 2000, &e.to_string()),
    }
}

pub(super) fn get_ticket(body: &Json) -> (u16, String) {
    let Some(lan) = net::lan() else {
        return error(503, "ServiceUnavailable", 1123, "no LAN");
    };
    let id = body.get("TicketId").as_str().unwrap_or_default();
    if !advance(lan, id) {
        return error(400, "MatchmakingTicketNotFound", 2053, "Ticket not found.");
    }
    let s = lock_sdk(&TICKET_STATE, "playfab.tickets.state");
    let Some(t) = s.tickets.get(id) else {
        return error(400, "MatchmakingTicketNotFound", 2053, "Ticket not found.");
    };
    ok(ticket_json(id, t))
}

fn ticket_json(id: &str, t: &Ticket) -> Json {
    let status = if t.matched.is_some() {
        "Matched"
    } else if t.canceled.is_some() {
        "Canceled"
    } else {
        "WaitingForMatch"
    };
    let mut pairs = vec![
        ("TicketId", Json::str(id)),
        ("QueueName", Json::str(t.queue.clone())),
        ("Status", Json::str(status)),
        ("Created", Json::str(iso(t.created))),
        ("GiveUpAfterSeconds", Json::Num(t.give_up)),
        ("Creator", member_json(&t.entity, &t.data, true)),
        (
            "Members",
            Json::Arr(vec![member_json(&t.entity, &t.data, true)]),
        ),
    ];
    if let Some((m, _)) = &t.matched {
        pairs.push(("MatchId", Json::str(m.clone())));
    }
    if let Some(r) = t.canceled {
        pairs.push(("CancellationReasonString", Json::str(r)));
    }
    Json::obj(pairs)
}

fn member_json(entity: &str, data: &str, escaped: bool) -> Json {
    let attrs = if escaped {
        Json::obj(vec![("EscapedDataObject", Json::str(data))])
    } else {
        Json::obj(vec![(
            "DataObject",
            Json::parse(data).unwrap_or(Json::Obj(vec![])),
        )])
    };
    Json::obj(vec![
        (
            "Entity",
            Json::obj(vec![
                ("Id", Json::str(entity)),
                ("Type", Json::str(ENTITY_TYPE)),
            ]),
        ),
        ("Attributes", attrs),
    ])
}

pub(super) fn get_match(body: &Json) -> (u16, String) {
    let id = body.get("MatchId").as_str().unwrap_or_default();
    let escaped = matches!(body.get("EscapeObject"), Json::Bool(true));
    let with_attrs = !matches!(body.get("ReturnMemberAttributes"), Json::Bool(false));
    let s = lock_sdk(&TICKET_STATE, "playfab.tickets.state");
    let Some(members) = s.matches.get(id) else {
        return error(400, "MatchNotFound", 2056, "Match not found.");
    };
    let members: Vec<Json> = members
        .iter()
        .map(|(e, d)| {
            if with_attrs {
                member_json(e, d, escaped)
            } else {
                Json::obj(vec![(
                    "Entity",
                    Json::obj(vec![
                        ("Id", Json::str(e.clone())),
                        ("Type", Json::str(ENTITY_TYPE)),
                    ]),
                )])
            }
        })
        .collect();
    ok(Json::obj(vec![
        ("MatchId", Json::str(id)),
        ("Members", Json::Arr(members)),
        ("RegionPreferences", Json::Arr(vec![Json::str("LAN")])),
    ]))
}
