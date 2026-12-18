//! Normcore Matcher API handlers (WebSocket JSON messages + HTTP REST endpoints)
//! and strict commerce/billing/entitlement refusal.
//!
//! Action names match Normcore's public documentation:
//! - `GetRegionsList`
//! - `ConnectToRoom`
//! - `ConnectToNextAvailableQuickmatchRoom`
//! - `ConnectDirectlyToQuickmatchRoom`
//!
//! Note: Normcore's WebRTC room-server datastore/media binary protocol is proprietary
//! and undocumented publicly. This layer handles Matcher discovery, regions, Quickmatch
//! groups/codes, LAN room coordination, and signaling metadata.

use crate::util::encoding::uuid;
use crate::util::json::Json;

use super::room;

/// Formats a standard error JSON body.
pub fn error_json(status: u16, code: &str, message: &str) -> String {
    Json::obj(vec![
        ("status", Json::str("error")),
        ("code", Json::int(i64::from(status))),
        ("error", Json::str(code)),
        ("errorMessage", Json::str(message)),
        ("message", Json::str(message)),
    ])
    .to_string()
}

/// Returns `true` when `path` targets commerce, billing, store, payment, purchase,
/// or entitlement endpoints that PeerParty strictly refuses with `403`.
pub fn is_commerce_or_billing_path(path: &str) -> bool {
    let lower = path.split('?').next().unwrap_or(path).to_ascii_lowercase();
    lower.split('/').filter(|s| !s.is_empty()).any(|seg| {
        matches!(
            seg,
            "billing"
                | "commerce"
                | "entitlement"
                | "entitlements"
                | "iap"
                | "invoice"
                | "invoices"
                | "payment"
                | "payments"
                | "purchase"
                | "purchases"
                | "receipt"
                | "receipts"
                | "store"
                | "stores"
                | "subscription"
                | "subscriptions"
        )
    })
}

fn preferred_regions_from(parsed: &Json) -> Vec<String> {
    parsed
        .get("preferredRegions")
        .as_arr()
        .iter()
        .filter_map(|item| {
            item.as_str()
                .or_else(|| item.get_str("name"))
                .map(String::from)
        })
        .collect()
}

fn excluded_rooms_from(parsed: &Json) -> Vec<String> {
    parsed
        .get("excludedRooms")
        .as_arr()
        .iter()
        .filter_map(|item| item.as_str().map(String::from))
        .collect()
}

fn found_room_response(request_id: &str, rec: &room::RoomRec, client_id: i32, host: &str) -> Json {
    Json::obj(vec![
        ("requestGUID", Json::str(request_id)),
        ("responseType", Json::str("FoundRoom")),
        ("status", Json::str("success")),
        ("clientID", Json::int(i64::from(client_id))),
        ("room", rec.to_json(host)),
        ("roomName", Json::str(&rec.room_name)),
        ("region", Json::str(&rec.region)),
        ("address", Json::str("127.0.0.1")),
        ("port", Json::int(443)),
        ("serverAnswer", Json::str("")),
    ])
}

/// Dispatches a JSON request received over the Matcher WebSocket.
pub fn handle_matcher_message(text: &str, host: &str) -> Option<String> {
    let parsed = Json::parse(text)?;
    let req_id = parsed
        .get_str("requestGUID")
        .or_else(|| parsed.get_str("requestId"))
        .or_else(|| parsed.get_str("id"))
        .map(String::from)
        .unwrap_or_else(uuid);

    let action = parsed
        .get_str("action")
        .or_else(|| parsed.get_str("requestType"))
        .or_else(|| parsed.get_str("type"))
        .unwrap_or("");

    let app_key = parsed.get_str("appKey").unwrap_or("");
    let preferred = preferred_regions_from(&parsed);

    match action {
        "GetRegionsList" => {
            let mut resp = room::regions_response_json();
            if let Json::Obj(fields) = &mut resp {
                fields.push(("requestGUID".to_string(), Json::str(&req_id)));
                fields.push(("responseType".to_string(), Json::str("RegionsList")));
                fields.push(("status".to_string(), Json::str("success")));
            }
            Some(resp.to_string())
        }
        "ConnectToRoom" => {
            let room_name = parsed.get_str("roomName").unwrap_or("");
            match room::connect_to_room(room_name, app_key, &preferred, "", "", 64) {
                Ok((rec, cid)) => Some(found_room_response(&req_id, &rec, cid, host).to_string()),
                Err((code, msg)) => Some(
                    Json::obj(vec![
                        ("requestGUID", Json::str(&req_id)),
                        ("responseType", Json::str("Error")),
                        ("status", Json::str("error")),
                        ("error", Json::str(code)),
                        ("errorMessage", Json::str(msg)),
                    ])
                    .to_string(),
                ),
            }
        }
        "ConnectToNextAvailableQuickmatchRoom" => {
            let group = parsed.get_str("roomGroupName").unwrap_or("");
            let cap = parsed.get("capacity").as_u64().unwrap_or(8).clamp(1, 500) as usize;
            let excluded = excluded_rooms_from(&parsed);
            match room::connect_quickmatch_next(group, cap, app_key, &preferred, &excluded) {
                Ok((rec, cid)) => Some(found_room_response(&req_id, &rec, cid, host).to_string()),
                Err((code, msg)) => Some(
                    Json::obj(vec![
                        ("requestGUID", Json::str(&req_id)),
                        ("responseType", Json::str("Error")),
                        ("status", Json::str("error")),
                        ("error", Json::str(code)),
                        ("errorMessage", Json::str(msg)),
                    ])
                    .to_string(),
                ),
            }
        }
        "ConnectDirectlyToQuickmatchRoom" => {
            let group = parsed.get_str("roomGroupName").unwrap_or("");
            let code = parsed.get_str("roomCode").unwrap_or("");
            match room::connect_quickmatch_direct(group, code, app_key, &preferred) {
                Ok((rec, cid)) => Some(found_room_response(&req_id, &rec, cid, host).to_string()),
                Err((err_code, msg)) => Some(
                    Json::obj(vec![
                        ("requestGUID", Json::str(&req_id)),
                        ("responseType", Json::str("Error")),
                        ("status", Json::str("error")),
                        ("error", Json::str(err_code)),
                        ("errorMessage", Json::str(msg)),
                    ])
                    .to_string(),
                ),
            }
        }
        "DisconnectFromRoom" | "LeaveRoom" => {
            let room_name = parsed.get_str("roomName").unwrap_or("");
            let ok = room::leave_room(room_name);
            Some(
                Json::obj(vec![
                    ("requestGUID", Json::str(&req_id)),
                    ("status", Json::str(if ok { "success" } else { "error" })),
                ])
                .to_string(),
            )
        }
        _ => Some(
            Json::obj(vec![
                ("requestGUID", Json::str(&req_id)),
                ("responseType", Json::str("Error")),
                ("status", Json::str("error")),
                ("error", Json::str("UnsupportedAction")),
                ("errorMessage", Json::str("Unsupported matcher action.")),
            ])
            .to_string(),
        ),
    }
}

/// Handles Normcore Private webhook validation requests locally (approving room/region
/// actions without contacting external services).
pub fn handle_webhook(body: &str) -> (u16, String) {
    let Some(parsed) = Json::parse(body) else {
        return (400, error_json(400, "ERR_BAD_JSON", "invalid webhook JSON"));
    };
    let mut results = Vec::new();
    for (req_guid, _) in parsed.as_obj() {
        results.push((
            req_guid.clone(),
            Json::obj(vec![("status", Json::str("success"))]),
        ));
    }
    (200, Json::Obj(results).to_string())
}

/// Handles HTTP REST endpoints exposed by the Normcore Matcher stand-in.
pub fn handle_http(method: &str, path: &str, body: &str, host: &str) -> (u16, String) {
    let clean = path.split('?').next().unwrap_or(path);
    let segs: Vec<&str> = clean.split('/').filter(|s| !s.is_empty()).collect();

    match (method, segs.as_slice()) {
        ("GET", ["health"] | ["healthz"] | ["ping"]) => (
            200,
            Json::obj(vec![("status", Json::str("ok"))]).to_string(),
        ),
        ("GET", ["regions"] | ["v1", "regions"]) => {
            (200, room::regions_response_json().to_string())
        }
        ("GET", ["rooms"] | ["v1", "rooms"]) => {
            let list: Vec<Json> = room::discover_rooms()
                .into_iter()
                .map(|r| r.to_json(host))
                .collect();
            (200, Json::obj(vec![("rooms", Json::Arr(list))]).to_string())
        }
        ("POST", ["rooms"] | ["v1", "rooms"] | ["rooms", "connect"]) => {
            let parsed = Json::parse(body).unwrap_or(Json::Null);
            let room_name = parsed.get_str("roomName").unwrap_or("");
            let app_key = parsed.get_str("appKey").unwrap_or("");
            let preferred = preferred_regions_from(&parsed);
            match room::connect_to_room(room_name, app_key, &preferred, "", "", 64) {
                Ok((rec, cid)) => (
                    200,
                    found_room_response(&uuid(), &rec, cid, host).to_string(),
                ),
                Err((code, msg)) => (400, error_json(400, code, msg)),
            }
        }
        ("DELETE", ["rooms", room_name] | ["v1", "rooms", room_name]) => {
            let ok = room::leave_room(room_name);
            (
                if ok { 200 } else { 404 },
                Json::obj(vec![(
                    "status",
                    Json::str(if ok { "ok" } else { "not_found" }),
                )])
                .to_string(),
            )
        }
        ("POST", ["quickmatch"] | ["v1", "quickmatch"]) => {
            let parsed = Json::parse(body).unwrap_or(Json::Null);
            let group = parsed.get_str("roomGroupName").unwrap_or("");
            let app_key = parsed.get_str("appKey").unwrap_or("");
            let preferred = preferred_regions_from(&parsed);
            if let Some(code) = parsed.get_str("roomCode").filter(|s| !s.is_empty()) {
                match room::connect_quickmatch_direct(group, code, app_key, &preferred) {
                    Ok((rec, cid)) => (
                        200,
                        found_room_response(&uuid(), &rec, cid, host).to_string(),
                    ),
                    Err((c, msg)) => (404, error_json(404, c, msg)),
                }
            } else {
                let cap = parsed.get("capacity").as_u64().unwrap_or(8).clamp(1, 500) as usize;
                let excluded = excluded_rooms_from(&parsed);
                match room::connect_quickmatch_next(group, cap, app_key, &preferred, &excluded) {
                    Ok((rec, cid)) => (
                        200,
                        found_room_response(&uuid(), &rec, cid, host).to_string(),
                    ),
                    Err((c, msg)) => (400, error_json(400, c, msg)),
                }
            }
        }
        ("POST", ["webhook"] | ["webhooks"] | ["v1", "webhook"]) => handle_webhook(body),
        _ => (
            404,
            error_json(404, "ERR_NOT_FOUND", "normcore endpoint not found"),
        ),
    }
}
