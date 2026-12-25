//! PlayFab login, account info, player profile, and `InfoResultPayload` builders.

use crate::https::server::Request;
use crate::util::json::Json;

use super::state::{
    STATE, data_json, display_name, entity_id, entity_key, entity_token, playfab_id, with_saved,
};

/// Extracts the PlayFab Title ID from the request body (`TitleId` / `titleId`) or the
/// `Host` subdomain (`<title>.playfabapi.com`), returning an empty string if neither
/// carries one.
pub(super) fn title_id_of(req: &Request, body: &Json) -> String {
    if let Some(id) = body
        .get("TitleId")
        .as_str()
        .or_else(|| body.get("titleId").as_str())
        .map(str::trim)
        && !id.is_empty()
    {
        return id.to_string();
    }
    let host = req
        .header("Host")
        .unwrap_or_default()
        .trim()
        .split(':')
        .next()
        .unwrap_or_default()
        .trim_end_matches('.')
        .to_ascii_lowercase();
    host.strip_suffix(super::super::HOST_SUFFIX)
        .filter(|sub| !sub.is_empty() && !sub.contains('.'))
        .map(str::to_ascii_uppercase)
        .unwrap_or_default()
}

pub(super) fn account_info() -> Json {
    Json::obj(vec![
        ("PlayFabId", Json::str(playfab_id())),
        ("Created", Json::str("2020-01-01T00:00:00.000Z")),
        (
            "TitleInfo",
            Json::obj(vec![
                ("DisplayName", Json::str(display_name())),
                ("Origination", Json::str("Steam")),
                ("Created", Json::str("2020-01-01T00:00:00.000Z")),
                ("TitlePlayerAccount", entity_key(&entity_id())),
            ]),
        ),
        ("PrivateInfo", Json::Obj(vec![])),
    ])
}

pub(super) fn info_result_payload(title_id: &str, now: &str) -> Json {
    let (stats, data, version) = with_saved(|s| {
        let stats: Vec<Json> = s
            .stats
            .iter()
            .map(|(k, v)| {
                Json::obj(vec![
                    ("StatisticName", Json::str(k.clone())),
                    ("Value", Json::Num(*v)),
                    ("Version", Json::Num(0.0)),
                ])
            })
            .collect();
        (stats, data_json(&s.user, now), s.version)
    });
    Json::obj(vec![
        ("AccountInfo", account_info()),
        ("PlayerProfile", player_profile(title_id)),
        ("PlayerStatistics", Json::Arr(stats)),
        ("UserData", data),
        ("UserDataVersion", Json::Num(version)),
        ("UserReadOnlyData", Json::Obj(vec![])),
        ("UserReadOnlyDataVersion", Json::Num(0.0)),
        ("TitleData", Json::Obj(vec![])),
        ("UserInventory", Json::Arr(vec![])),
        ("UserVirtualCurrency", Json::Obj(vec![])),
        ("UserVirtualCurrencyRechargeTimes", Json::Obj(vec![])),
        ("CharacterList", Json::Arr(vec![])),
    ])
}

pub(super) fn login_result(body: &Json, title_id: &str, now: &str) -> Json {
    let mut fields = vec![
        ("PlayFabId", Json::str(playfab_id())),
        (
            "SessionTicket",
            Json::str(format!("{}-peerparty", playfab_id())),
        ),
        ("NewlyCreated", Json::Bool(false)),
        ("LastLoginTime", Json::str(now)),
        ("EntityToken", entity_token()),
        (
            "SettingsForUser",
            Json::obj(vec![
                ("NeedsAttribution", Json::Bool(false)),
                ("GatherDeviceInfo", Json::Bool(false)),
                ("GatherFocusInfo", Json::Bool(false)),
            ]),
        ),
        (
            "TreatmentAssignment",
            Json::obj(vec![
                ("Variants", Json::Arr(vec![])),
                ("Variables", Json::Arr(vec![])),
            ]),
        ),
    ];
    if !body.get("InfoRequestParameters").is_null() || !body.get("infoRequestParameters").is_null()
    {
        fields.push(("InfoResultPayload", info_result_payload(title_id, now)));
    }
    Json::obj(fields)
}

pub(super) fn player_profile(title_id: &str) -> Json {
    let avatar = super::super::lock_sdk(&STATE, "playfab.api.state")
        .avatar_url
        .clone();
    Json::obj(vec![
        ("PlayerId", Json::str(playfab_id())),
        ("TitleId", Json::str(title_id)),
        ("DisplayName", Json::str(display_name())),
        (
            "AvatarUrl",
            if avatar.is_empty() {
                Json::Null
            } else {
                Json::str(avatar)
            },
        ),
        ("Origination", Json::str("Steam")),
        ("Created", Json::str("2020-01-01T00:00:00.000Z")),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn title_id_comes_from_body_or_host_subdomain() {
        let req_with_host = Request {
            method: "POST".into(),
            path: "/Client/LoginWithSteam".into(),
            headers: vec![("Host".into(), "ab12c.playfabapi.com:443".into())],
            body: Vec::new(),
        };
        let empty = Json::Obj(vec![]);
        assert_eq!(title_id_of(&req_with_host, &empty), "AB12C");
        let with_body = Json::obj(vec![("TitleId", Json::str("AB123"))]);
        assert_eq!(title_id_of(&req_with_host, &with_body), "AB123");
        let with_camel = Json::obj(vec![("titleId", Json::str("CD456"))]);
        assert_eq!(title_id_of(&req_with_host, &with_camel), "CD456");

        let bare = Request {
            method: "POST".into(),
            path: "/Client/LoginWithSteam".into(),
            headers: vec![("Host".into(), "playfabapi.com".into())],
            body: Vec::new(),
        };
        assert_eq!(title_id_of(&bare, &empty), "");
        let padded_host = Request {
            method: "POST".into(),
            path: "/Client/LoginWithSteam".into(),
            headers: vec![("Host".into(), " ab12c.playfabapi.com:443 ".into())],
            body: Vec::new(),
        };
        assert_eq!(title_id_of(&padded_host, &empty), "AB12C");
    }

    #[test]
    fn login_result_populates_info_result_payload_when_requested() {
        let now = "2026-01-01T00:00:00.000Z";
        let plain = login_result(&Json::Obj(vec![]), "AB123", now);
        assert!(plain.get("InfoResultPayload").is_null());
        assert_eq!(plain.get("NewlyCreated"), &Json::Bool(false));

        for key in ["InfoRequestParameters", "infoRequestParameters"] {
            let body = Json::obj(vec![(
                key,
                Json::obj(vec![("GetUserAccountInfo", Json::Bool(true))]),
            )]);
            let res = login_result(&body, "AB123", now);
            let payload = res.get("InfoResultPayload");
            assert!(!payload.is_null(), "missing InfoResultPayload for {key}");
            assert!(
                !payload.get("AccountInfo").get("TitleInfo").is_null(),
                "missing AccountInfo.TitleInfo"
            );
            assert_eq!(
                payload.get("PlayerProfile").get("TitleId").as_str(),
                Some("AB123")
            );
            assert!(!payload.get("UserReadOnlyDataVersion").is_null());
            assert!(!payload.get("CharacterList").is_null());
        }
    }
}
