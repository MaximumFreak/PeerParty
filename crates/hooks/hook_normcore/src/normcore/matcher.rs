//! Normcore Matcher API handlers (WebSocket JSON messages + HTTP REST endpoints)
//! and strict commerce/billing/entitlement refusal.
//!
//! Action names match Normcore's public documentation:
//! - `GetRegionsList`
//! - `ConnectToRoom`
//! - `ConnectToNextAvailableQuickmatchRoom`
//! - `ConnectDirectlyToQuickmatchRoom`
//!
//! Emits PeerParty room tokens in `FoundRoom.serverAnswer` consumed by the native
//! `ClientConnect` hook (`normcore::native` / `normcore::client`).

use crate::util::encoding::uuid;
use crate::util::json::Json;

use super::{client, room};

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
    let (lower, has_nul) = crate::util::http::normalize_refusal_path(path);
    if has_nul {
        return true;
    }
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

fn ws_error_response(request_id: &str, code: &str, msg: &str) -> String {
    Json::obj(vec![
        ("messageType", Json::str("RequestResponse")),
        ("requestGUID", Json::str(request_id)),
        ("responseType", Json::str("Error")),
        ("status", Json::str("error")),
        ("error", Json::str(code)),
        ("errorMessage", Json::str(msg)),
        (
            "responseData",
            Json::obj(vec![("code", Json::str(code)), ("message", Json::str(msg))]),
        ),
    ])
    .to_string()
}

fn found_room_response(request_id: &str, rec: &room::RoomRec, client_id: i32, host: &str) -> Json {
    let server_answer = client::encode_server_answer(rec, client_id);
    let region_meta = Json::obj(vec![
        ("name", Json::str(&rec.region)),
        ("displayName", Json::str("Local LAN")),
        ("address", Json::str("127.0.0.1")),
        (
            "location",
            Json::obj(vec![
                ("latitude", Json::int(0)),
                ("longitude", Json::int(0)),
            ]),
        ),
        ("ping", Json::int(1)),
    ]);
    let response_data = Json::obj(vec![
        ("response", Json::str("FoundRoom")),
        ("serverAnswer", Json::str(&server_answer)),
        ("regionMetadata", region_meta),
        ("roomName", Json::str(&rec.room_name)),
        (
            "quickmatchRoom",
            Json::Bool(!rec.quickmatch_group.is_empty()),
        ),
        ("totalCapacity", Json::int(rec.capacity as i64)),
        ("roomGroupName", Json::str(&rec.quickmatch_group)),
        ("roomCode", Json::str(&rec.quickmatch_code)),
    ]);
    Json::obj(vec![
        ("messageType", Json::str("RequestResponse")),
        ("requestGUID", Json::str(request_id)),
        ("responseType", Json::str("FoundRoom")),
        ("status", Json::str("success")),
        ("responseData", response_data),
        ("clientID", Json::int(i64::from(client_id))),
        ("room", rec.to_json(host)),
        ("roomName", Json::str(&rec.room_name)),
        ("region", Json::str(&rec.region)),
        ("address", Json::str("127.0.0.1")),
        ("port", Json::int(443)),
        ("serverAnswer", Json::str(&server_answer)),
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

    // Normcore's native BidirectionalClient nests request fields inside `requestData`.
    let data = if matches!(parsed.get("requestData"), Json::Obj(_)) {
        parsed.get("requestData")
    } else {
        &parsed
    };

    let app_key = data.get_str("appKey").unwrap_or("");
    let preferred = preferred_regions_from(data);

    match action {
        "GetRegionsList" => {
            let mut resp = room::regions_response_json();
            let mut response_data = resp.clone();
            if let Json::Obj(fields) = &mut response_data {
                fields.insert(0, ("response".to_string(), Json::str("GetRegionsList")));
            }
            if let Json::Obj(fields) = &mut resp {
                fields.push(("messageType".to_string(), Json::str("RequestResponse")));
                fields.push(("requestGUID".to_string(), Json::str(&req_id)));
                fields.push(("responseType".to_string(), Json::str("RegionsList")));
                fields.push(("status".to_string(), Json::str("success")));
                fields.push(("responseData".to_string(), response_data));
            }
            Some(resp.to_string())
        }
        "ConnectToRoom" => {
            let room_name = data.get_str("roomName").unwrap_or("");
            match room::connect_to_room(room_name, app_key, &preferred, "", "", 64) {
                Ok((rec, cid)) => Some(found_room_response(&req_id, &rec, cid, host).to_string()),
                Err((code, msg)) => Some(ws_error_response(&req_id, code, msg)),
            }
        }
        "ConnectToNextAvailableQuickmatchRoom" => {
            let group = data.get_str("roomGroupName").unwrap_or("");
            let cap = data.get("capacity").as_u64().unwrap_or(8).clamp(1, 500) as usize;
            let excluded = excluded_rooms_from(data);
            match room::connect_quickmatch_next(group, cap, app_key, &preferred, &excluded) {
                Ok((rec, cid)) => Some(found_room_response(&req_id, &rec, cid, host).to_string()),
                Err((code, msg)) => Some(ws_error_response(&req_id, code, msg)),
            }
        }
        "ConnectDirectlyToQuickmatchRoom" => {
            let group = data.get_str("roomGroupName").unwrap_or("");
            let code = data.get_str("roomCode").unwrap_or("");
            match room::connect_quickmatch_direct(group, code, app_key, &preferred) {
                Ok((rec, cid)) => Some(found_room_response(&req_id, &rec, cid, host).to_string()),
                Err((err_code, msg)) => Some(ws_error_response(&req_id, err_code, msg)),
            }
        }
        "DisconnectFromRoom" | "LeaveRoom" => {
            let room_name = data.get_str("roomName").unwrap_or("");
            let ok = room::leave_room(room_name);
            Some(
                Json::obj(vec![
                    ("messageType", Json::str("RequestResponse")),
                    ("requestGUID", Json::str(&req_id)),
                    ("status", Json::str(if ok { "success" } else { "error" })),
                ])
                .to_string(),
            )
        }
        _ => Some(ws_error_response(
            &req_id,
            "UnsupportedAction",
            "Unsupported matcher action.",
        )),
    }
}

/// Handles Normcore Private webhook validation requests locally (approving room/region
/// actions without contacting external services).
pub fn handle_webhook(body: &str) -> (u16, String) {
    let Some(parsed) = Json::parse(body) else {
        return (400, error_json(400, "ERR_BAD_JSON", "invalid webhook JSON"));
    };
    let entries = parsed.as_obj();
    let mut results = Vec::with_capacity(entries.len());
    for (req_guid, _) in entries {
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
    let mut it = clean.split('/').filter(|s| !s.is_empty());
    let segs = (it.next(), it.next(), it.next(), it.next().is_some());

    match (method, segs) {
        ("GET", (Some("health" | "healthz" | "ping"), None, None, false)) => (
            200,
            Json::obj(vec![("status", Json::str("ok"))]).to_string(),
        ),
        (
            "GET",
            (Some("regions"), None, None, false) | (Some("v1"), Some("regions"), None, false),
        ) => (200, room::regions_response_json().to_string()),
        ("GET", (Some("rooms"), None, None, false) | (Some("v1"), Some("rooms"), None, false)) => {
            let list: Vec<Json> = room::discover_rooms()
                .into_iter()
                .map(|r| r.to_json(host))
                .collect();
            (200, Json::obj(vec![("rooms", Json::Arr(list))]).to_string())
        }
        (
            "POST",
            (Some("rooms"), None, None, false)
            | (Some("v1"), Some("rooms"), None, false)
            | (Some("rooms"), Some("connect"), None, false),
        ) => {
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
        (
            "DELETE",
            (Some("rooms"), Some(room_name), None, false)
            | (Some("v1"), Some("rooms"), Some(room_name), false),
        ) => {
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
        (
            "POST",
            (Some("quickmatch"), None, None, false) | (Some("v1"), Some("quickmatch"), None, false),
        ) => {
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
        (
            "POST",
            (Some("webhook" | "webhooks"), None, None, false)
            | (Some("v1"), Some("webhook"), None, false),
        ) => handle_webhook(body),
        _ => (
            404,
            error_json(404, "ERR_NOT_FOUND", "normcore endpoint not found"),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handles_nested_bidirectional_client_request_envelope() {
        let req = r#"{"messageType":"Request","requestGUID":"guid-123","requestType":"ConnectToNextAvailableQuickmatchRoom","requestData":{"appKey":"app-1","roomGroupName":"classic","capacity":2}}"#;
        let raw = handle_matcher_message(req, "normcore-matcher.normcore.io:3000").expect("reply");
        let parsed = Json::parse(&raw).expect("valid json");
        assert_eq!(parsed.get_str("messageType"), Some("RequestResponse"));
        assert_eq!(parsed.get_str("requestGUID"), Some("guid-123"));
        assert_eq!(parsed.get_str("status"), Some("success"));
        let rd = parsed.get("responseData");
        assert_eq!(rd.get_str("response"), Some("FoundRoom"));
        assert_eq!(rd.get_str("roomGroupName"), Some("classic"));
        assert_eq!(rd.get("totalCapacity").as_u64(), Some(2));
        assert_eq!(rd.get("quickmatchRoom").as_bool(), Some(true));
    }

    #[test]
    fn commerce_refusal_normalizes_obfuscated_paths() {
        for p in [
            "/v1/billing/ws",
            "/v1/%62illing/ws",
            "/v1/%2562illing/ws",
            "/\\billing",
            "/v1/rooms/../billing",
            "/v1//store",
            "/v1/%00health",
        ] {
            assert!(is_commerce_or_billing_path(p), "expected refused: {p}");
        }
        assert!(!is_commerce_or_billing_path("/v1/rooms"));
        assert!(!is_commerce_or_billing_path("/health"));
    }

    #[test]
    fn handle_http_routes_and_rejects_extra_segments() {
        assert_eq!(handle_http("GET", "/health", "", "localhost").0, 200);
        assert_eq!(handle_http("GET", "/v1/regions/", "", "localhost").0, 200);
        assert_eq!(
            handle_http("GET", "/v1/rooms/extra", "", "localhost").0,
            404
        );
        assert_eq!(
            handle_http("DELETE", "/v1/rooms/nope/extra", "", "localhost").0,
            404
        );
    }
}
