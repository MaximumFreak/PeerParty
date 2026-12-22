//! PlayFab's web API, answered locally.
//!
//! Every call gets PlayFab's envelope (`{"code":200,"status":"OK","data":{...}}`), except
//! store calls (purchases, receipts, coupons, currency, consuming items, opening containers,
//! grants, trades, Economy v2 inventory changes, and the whole Admin API), which fail as
//! unavailable (`store_call`).
//! Sign-in always succeeds: the player's PlayFab and entity ids come from their LAN
//! identity, so each copy keeps the same ids across runs and other copies can work out
//! anyone's entity id (Party endpoints carry it). Calls PeerParty has no data for (title
//! data, CloudScript, catalogs, groups) succeed with nothing in them, the way a title
//! with nothing configured answers; one it has no stand-in for at all gets its result's
//! lists and maps, empty (`empty_result`). A CloudScript function that deletes the player's
//! account (its name says delete and account) deletes nothing and answers
//! `NOT_NEEDED` as its result: there is no PlayFab account to delete.
//!
//! The player's own statistics and user data are kept on disk
//! (`%LOCALAPPDATA%\peerparty\playfab\<game>\<entity id>.json`); leaderboards list the
//! player's own score. LAN players are the friends list.
//!
//! Lobbies made, joined, changed, left and deleted through the web API are the PlayFab
//! Multiplayer library's LAN lobbies (pfmp.rs), so the library and the web API mix.
//!
//! Matchmaking tickets are LAN lobbies (namespace `playfab.ticket`) holding the queue
//! and the ticket's attributes. A ticket is matched with the oldest compatible ticket
//! in its queue when that ticket's oldest compatible ticket is it too, so both copies
//! pick the same pair on their own; the first to notice marks its ticket with the match
//! id and the other adopts it. PlayFab's real rules live on its servers, per title;
//! `compatible` approximates the common ones (see there).

use peerparty_core::sync::traced::Mutex;
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::LazyLock;
use std::time::SystemTime;

use peerparty_core::PeerId;

use crate::https::server::Request;
use crate::log;
use crate::net;
use crate::util::json::Json;
use crate::util::time::iso;

mod account;
mod empty;
mod lobby;
mod matchmaking;
#[cfg(test)]
mod tests;

use account::{account_info, info_result_payload, login_result, player_profile, title_id_of};
use empty::{empty_result, script_result};
pub use lobby::lobby_address;
pub(crate) use lobby::waited_for;
use lobby::{
    create_lobby, create_settings, find_lobbies, get_lobby, lobby_result, member_of, update_lobby,
};
pub(crate) use matchmaking::{Poll, cancel_ticket, open_ticket, poll_ticket};
use matchmaking::{Ticket, cancel, create_ticket, get_match, get_ticket};

const NS: &str = "playfab.ticket";
const ENTITY_TYPE: &str = "title_player_account";

/// A peer's PlayFab entity id: 16 hex digits, like PlayFab's own.
pub fn entity_of(peer: PeerId) -> String {
    peer.0[..8].iter().map(|b| format!("{b:02X}")).collect()
}

/// Our entity id, or empty before the LAN is up.
pub fn entity_id() -> String {
    net::lan().map(|l| entity_of(l.me())).unwrap_or_default()
}

fn playfab_id() -> String {
    net::lan().map(|l| playfab_of(l.me())).unwrap_or_default()
}

/// A peer's PlayFab (master player) id.
fn playfab_of(peer: PeerId) -> String {
    peer.0[8..].iter().map(|b| format!("{b:02X}")).collect()
}

fn display_name() -> String {
    net::lan().map(|l| l.name().to_string()).unwrap_or_default()
}

#[derive(Default)]
struct State {
    tickets: HashMap<String, Ticket>,
    matches: HashMap<String, Vec<(String, String)>>,
    avatar_url: String,
    saved: Saved,
}

/// The player's statistics and user data, kept on disk.
#[derive(Default)]
struct Saved {
    loaded: bool,
    stats: BTreeMap<String, f64>,
    user: BTreeMap<String, String>,
    publisher: BTreeMap<String, String>,
    version: f64,
}

/// `PEERPARTY_PLAYFAB_DIR` replaces the folder, for tests.
fn saved_path() -> Option<PathBuf> {
    use crate::util::local_store;
    let id = entity_id();
    if id.is_empty() {
        return None;
    }
    let dir = crate::config::HookConfig::global()
        .playfab_dir()
        .or_else(|| local_store::game_dir("playfab"))?;
    Some(dir.join(format!("{id}.json")))
}

fn strings_of(j: &Json) -> BTreeMap<String, String> {
    match j {
        Json::Obj(pairs) => pairs
            .iter()
            .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
            .collect(),
        _ => BTreeMap::new(),
    }
}

fn with_saved<T>(f: impl FnOnce(&mut Saved) -> T) -> T {
    let mut st = super::lock_sdk(&STATE, "playfab.api.state");
    let s = &mut st.saved;
    if !s.loaded
        && let Some(path) = saved_path()
    {
        s.loaded = true;
        let text = std::fs::read(&path).ok();
        let parsed = text
            .as_ref()
            .and_then(|t| Json::parse(std::str::from_utf8(t).ok()?));
        if text.is_some() && parsed.is_none() {
            crate::saves::set_aside_unreadable(&path, "playfab");
        }
        if let Some(j) = parsed {
            if let Json::Obj(pairs) = j.get("Statistics") {
                s.stats = pairs
                    .iter()
                    .filter_map(|(k, v)| {
                        v.as_f64().filter(|n| n.is_finite()).map(|n| (k.clone(), n))
                    })
                    .collect();
            }
            s.user = strings_of(j.get("UserData"));
            s.publisher = strings_of(j.get("UserPublisherData"));
            s.version = j
                .get("DataVersion")
                .as_f64()
                .filter(|n| n.is_finite())
                .unwrap_or(0.0);
        }
    }
    f(s)
}

fn save(s: &Saved) {
    let Some(p) = saved_path() else { return };
    let map = |m: &BTreeMap<String, String>| {
        Json::Obj(
            m.iter()
                .map(|(k, v)| (k.clone(), Json::str(v.clone())))
                .collect(),
        )
    };
    let j = Json::obj(vec![
        (
            "Statistics",
            Json::Obj(
                s.stats
                    .iter()
                    .map(|(k, v)| (k.clone(), Json::Num(*v)))
                    .collect(),
            ),
        ),
        ("UserData", map(&s.user)),
        ("UserPublisherData", map(&s.publisher)),
        ("DataVersion", Json::Num(s.version)),
    ]);
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    crate::ipc::local_store("PlayFab", &p);
    if crate::saves::write_whole(&p, j.to_string().as_bytes()).is_err() {
        log!(
            "playfab: couldn't save the player's data to {}",
            p.display()
        );
    }
}

static STATE: LazyLock<Mutex<State>> =
    LazyLock::new(|| Mutex::new("playfab.api.state", Default::default()));
/// Matchmaking decides one ticket at a time (the LAN search before it runs without it:
/// each search takes only its own answer from the shared event queue).
static MATCHING: Mutex<()> = Mutex::new("playfab.api.matching", ());

fn ok(data: Json) -> (u16, String) {
    let body = Json::obj(vec![
        ("code", Json::Num(200.0)),
        ("status", Json::str("OK")),
        ("data", data),
    ]);
    (200, body.to_string())
}

fn error(code: u16, name: &str, number: u32, message: &str) -> (u16, String) {
    let body = Json::obj(vec![
        ("code", Json::Num(code as f64)),
        ("status", Json::str("BadRequest")),
        ("error", Json::str(name)),
        ("errorCode", Json::Num(number as f64)),
        ("errorMessage", Json::str(message)),
    ]);
    (code, body.to_string())
}

fn entity_key(id: &str) -> Json {
    Json::obj(vec![
        ("Id", Json::str(id)),
        ("Type", Json::str(ENTITY_TYPE)),
        ("TypeString", Json::str(ENTITY_TYPE)),
    ])
}

fn entity_token() -> Json {
    Json::obj(vec![
        (
            "EntityToken",
            Json::str(format!("peerparty-{}", entity_id())),
        ),
        ("TokenExpiration", Json::str("2099-12-31T00:00:00.000Z")),
        ("Entity", entity_key(&entity_id())),
    ])
}

/// Calls that buy, grant, redeem, trade or spend: purchases, receipts and refunds, coupons,
/// virtual currency, grants, trades, consuming, moving, revoking or changing items, opening
/// containers, and Economy v2's inventory changes, in the Client and Server APIs; and the
/// whole Admin API (title management, which PeerParty doesn't run). They are the store's
/// business, so they fail as unavailable, as they would offline, rather than getting the
/// empty success other unimplemented calls get. Names are matched without regard to case.
fn store_call(path: &str) -> bool {
    const VERBS: &[&str] = &[
        "purchaseitem",
        "startpurchase",
        "payforpurchase",
        "confirmpurchase",
        "getpurchase",
        "getpaymenttoken",
        "restoreiospurchases",
        "refundpurchase",
        "resolvepurchasedispute",
        "redeem",
        "unlockcontainer",
        "consume",
        "validate",
        "grant",
        "opentrade",
        "accepttrade",
        "canceltrade",
        "modifyitemuses",
        "moveitemto",
        "revokeinventoryitem",
        "updateuserinventoryitem",
    ];
    let path = path.to_ascii_lowercase();
    let Some((service, name)) = path.trim_start_matches('/').split_once('/') else {
        return false;
    };
    match service {
        "client" | "server" => {
            // The legacy matchmaker's ticket, not a store item.
            name != "redeemmatchmakerticket"
                && (VERBS.iter().any(|p| name.starts_with(p))
                    || (name.ends_with("virtualcurrency") && !name.starts_with("get")))
        }
        "admin" => true,
        "inventory" => !name.starts_with("get"),
        _ => false,
    }
}

/// Answers one request: (HTTP status, JSON body).
pub fn handle(req: &Request) -> (u16, String) {
    let path = req.path.split('?').next().unwrap_or_default().to_string();
    if store_call(&path) {
        crate::log::throttled_key(("playfab store", &path), 3, |n| {
            log!("playfab {path} n={n}: a store call, answered as unavailable")
        });
        return error(503, "ServiceUnavailable", 1123, "The store isn't reachable");
    }
    let body = Json::parse(&String::from_utf8_lossy(&req.body)).unwrap_or(Json::Null);
    if net::lan().is_none() {
        return error(
            503,
            "ServiceUnavailable",
            1123,
            "PeerParty's LAN isn't running",
        );
    }
    crate::log::throttled_key(("playfab", &path), 3, |n| log!("playfab {path} n={n}"));
    let now = iso(SystemTime::now());
    let title_id = title_id_of(req, &body);
    if let Some(resp) = handle_client(&path, &body, &title_id, &now) {
        return resp;
    }
    if let Some(resp) = handle_economy_and_profile(&path, &body) {
        return resp;
    }
    if let Some(resp) = handle_lobby(&path, &body) {
        return resp;
    }
    if let Some(resp) = handle_match(&path, &body) {
        return resp;
    }
    let data = empty_result(&path, &body, &now);
    let shaped = if matches!(&data, Json::Obj(p) if !p.is_empty()) {
        "its result's empty fields"
    } else {
        "an empty success"
    };
    crate::log::gap(
        "playfab",
        &format!("{path} (no stand-in, answered with {shaped})"),
    );
    ok(data)
}

fn handle_client(path: &str, body: &Json, title_id: &str, now: &str) -> Option<(u16, String)> {
    Some(match path {
        p if p.starts_with("/Client/LoginWith") => ok(login_result(body, title_id, now)),
        "/Authentication/GetEntityToken" => ok(entity_token()),
        "/Authentication/ValidateEntityToken" => {
            ok(Json::obj(vec![("Entity", entity_key(&entity_id()))]))
        }
        "/Client/GetUserData" => user_data(body, false, now),
        "/Client/GetUserPublisherData" => user_data(body, true, now),
        "/Client/UpdateUserData" => update_user_data(body, false),
        "/Client/UpdateUserPublisherData" => update_user_data(body, true),
        "/Client/GetTitleData"
        | "/Client/GetUserReadOnlyData"
        | "/Client/GetTitleNews"
        | "/Client/GetUserPublisherReadOnlyData"
        | "/Client/GetTitleInternalData" => ok(Json::obj(vec![
            ("Data", Json::Obj(vec![])),
            ("DataVersion", Json::Num(0.0)),
            ("News", Json::Arr(vec![])),
        ])),
        "/Client/GetPlayerProfile" => {
            ok(Json::obj(vec![("PlayerProfile", player_profile(title_id))]))
        }
        "/Client/GetAccountInfo" => ok(Json::obj(vec![("AccountInfo", account_info())])),
        "/Client/UpdateAvatarUrl" => {
            if let Some(url) = body.get("ImageUrl").as_str() {
                super::lock_sdk(&STATE, "playfab.api.state").avatar_url = url.to_string();
            }
            ok(Json::Obj(vec![]))
        }
        "/Client/UpdateUserTitleDisplayName" => ok(Json::obj(vec![(
            "DisplayName",
            Json::str(body.get("DisplayName").as_str().unwrap_or_default()),
        )])),
        "/Client/ExecuteCloudScript" | "/CloudScript/ExecuteEntityCloudScript" => {
            ok(Json::obj(vec![
                ("FunctionName", body.get("FunctionName").clone()),
                ("Revision", Json::Num(0.0)),
                (
                    "FunctionResult",
                    script_result(body.get("FunctionName").as_str().unwrap_or_default()),
                ),
                ("Logs", Json::Arr(vec![])),
                ("ExecutionTimeSeconds", Json::Num(0.0)),
                ("ProcessorTimeSeconds", Json::Num(0.0)),
                ("MemoryConsumedBytes", Json::Num(0.0)),
                ("APIRequestsIssued", Json::Num(0.0)),
                ("HttpRequestsIssued", Json::Num(0.0)),
            ]))
        }
        "/CloudScript/ExecuteFunction" => ok(Json::obj(vec![
            ("FunctionName", body.get("FunctionName").clone()),
            (
                "FunctionResult",
                script_result(body.get("FunctionName").as_str().unwrap_or_default()),
            ),
            ("ExecutionTimeMilliseconds", Json::Num(0.0)),
        ])),
        "/Client/GetLeaderboard" | "/Client/GetFriendLeaderboard" => {
            leaderboard(body, title_id, true)
        }
        "/Client/GetLeaderboardAroundPlayer" | "/Client/GetFriendLeaderboardAroundPlayer" => {
            leaderboard(body, title_id, false)
        }
        "/Client/UpdatePlayerStatistics" => {
            with_saved(|s| {
                for st in body.get("Statistics").as_arr() {
                    if let (Some(name), Some(value)) =
                        (st.get("StatisticName").as_str(), st.get("Value").as_f64())
                        && value.is_finite()
                    {
                        s.stats.insert(name.to_string(), value);
                    }
                }
                save(s);
            });
            ok(Json::Obj(vec![]))
        }
        "/Client/GetPlayerStatistics" => {
            let want: Vec<&str> = body
                .get("StatisticNames")
                .as_arr()
                .iter()
                .filter_map(|n| n.as_str())
                .collect();
            let stats: Vec<Json> = with_saved(|s| {
                s.stats
                    .iter()
                    .filter(|(k, _)| want.is_empty() || want.contains(&k.as_str()))
                    .map(|(k, v)| {
                        Json::obj(vec![
                            ("StatisticName", Json::str(k.clone())),
                            ("Value", Json::Num(*v)),
                            ("Version", Json::Num(0.0)),
                        ])
                    })
                    .collect()
            });
            ok(Json::obj(vec![("Statistics", Json::Arr(stats))]))
        }
        "/Client/GetFriendsList" => ok(Json::obj(vec![("Friends", friends())])),
        "/Client/GetPlayerCombinedInfo" => ok(Json::obj(vec![
            ("PlayFabId", Json::str(playfab_id())),
            ("InfoResultPayload", info_result_payload(title_id, now)),
        ])),
        _ => return None,
    })
}

fn handle_economy_and_profile(path: &str, body: &Json) -> Option<(u16, String)> {
    Some(match path {
        // No catalog, store, inventory or groups on the LAN: a title with none set up.
        "/Client/GetUserInventory" => ok(Json::obj(vec![
            ("Inventory", Json::Arr(vec![])),
            ("VirtualCurrency", Json::Obj(vec![])),
            ("VirtualCurrencyRechargeTimes", Json::Obj(vec![])),
        ])),
        "/Client/GetCatalogItems" => ok(Json::obj(vec![("Catalog", Json::Arr(vec![]))])),
        "/Client/GetStoreItems" => ok(Json::obj(vec![
            ("Store", Json::Arr(vec![])),
            ("StoreId", body.get("StoreId").clone()),
            ("CatalogVersion", body.get("CatalogVersion").clone()),
        ])),
        "/Client/GetCharacterInventory" => ok(Json::obj(vec![
            ("Inventory", Json::Arr(vec![])),
            ("VirtualCurrency", Json::Obj(vec![])),
            ("CharacterId", body.get("CharacterId").clone()),
        ])),
        "/Client/GetAllUsersCharacters" => ok(Json::obj(vec![("Characters", Json::Arr(vec![]))])),
        "/Inventory/GetInventoryItems" | "/Inventory/GetInventoryCollectionIds" => {
            ok(Json::obj(vec![
                ("Items", Json::Arr(vec![])),
                ("CollectionIds", Json::Arr(vec![])),
                ("ETag", Json::str("1")),
            ]))
        }
        "/Catalog/SearchItems" | "/Catalog/GetItems" => {
            ok(Json::obj(vec![("Items", Json::Arr(vec![]))]))
        }
        "/Group/ListMembership" | "/Group/ListMembershipOpportunities" => ok(Json::obj(vec![
            ("Groups", Json::Arr(vec![])),
            ("Invitations", Json::Arr(vec![])),
            ("Applications", Json::Arr(vec![])),
        ])),
        "/Client/WritePlayerEvent" | "/Client/WriteTitleEvent" => ok(Json::Obj(vec![])),
        "/Profile/GetProfile" => ok(Json::obj(vec![(
            "Profile",
            entity_profile(&entity_id(), &display_name(), &playfab_id()),
        )])),
        "/Profile/GetProfiles" => ok(Json::obj(vec![("Profiles", profiles(body))])),
        "/Event/WriteTelemetryEvents" | "/Event/WriteEvents" => {
            ok(Json::obj(vec![("AssignedEventIds", Json::Arr(vec![]))]))
        }
        "/MultiplayerServer/ListQosServersForTitle" | "/MultiplayerServer/ListQosServers" => {
            ok(Json::obj(vec![
                ("QosServers", Json::Arr(vec![])),
                ("PageSize", Json::Num(0.0)),
            ]))
        }
        // A reachability check (some games ask for the bare host).
        "/" => ok(Json::Obj(vec![])),
        _ => return None,
    })
}

fn handle_lobby(path: &str, body: &Json) -> Option<(u16, String)> {
    Some(match path {
        // Every LAN player is a friend: friends' lobbies are all of them.
        "/Lobby/FindLobbies" | "/Lobby/FindFriendLobbies" => find_lobbies(body),
        "/Lobby/GetLobby" => get_lobby(body),
        // Lobby changes reach the library through the LAN, not PlayFab's PubSub.
        "/Lobby/SubscribeToLobbyResource" => ok(Json::obj(vec![(
            "Topic",
            Json::str(format!(
                "peerparty/{}",
                body.get("ResourceId").as_str().unwrap_or_default()
            )),
        )])),
        "/Lobby/UnsubscribeFromLobbyResource" => ok(Json::Obj(vec![])),
        "/Lobby/UpdateLobby" => update_lobby(body),
        "/Lobby/CreateLobby" => create_lobby(body),
        "/Lobby/JoinLobby" => {
            let (member, data) = member_of(body);
            let connection = body.get("ConnectionString").as_str().unwrap_or_default();
            lobby_result(
                crate::playfab::mp::rest_join(connection, member, data)
                    .map(|id| Json::obj(vec![("LobbyId", Json::str(id))])),
            )
        }
        "/Lobby/JoinArrangedLobby" => {
            let arrangement = body
                .get("ArrangementString")
                .as_str()
                .unwrap_or_default()
                .to_string();
            let c = create_settings(body);
            lobby_result(
                crate::playfab::mp::rest_join_arranged(&arrangement, c)
                    .map(|id| Json::obj(vec![("LobbyId", Json::str(id))])),
            )
        }
        "/Lobby/DeleteLobby" => lobby_result(
            crate::playfab::mp::rest_delete(body.get("LobbyId").as_str().unwrap_or_default())
                .map(|()| Json::Obj(vec![])),
        ),
        "/Lobby/RemoveMember" => lobby_result(
            crate::playfab::mp::rest_remove(
                body.get("LobbyId").as_str().unwrap_or_default(),
                body.get("MemberEntity")
                    .get("Id")
                    .as_str()
                    .unwrap_or_default(),
            )
            .map(|()| Json::Obj(vec![])),
        ),
        "/Lobby/InviteToLobby" => lobby_result(
            crate::playfab::mp::rest_invite(
                body.get("LobbyId").as_str().unwrap_or_default(),
                body.get("InviteeEntity")
                    .get("Id")
                    .as_str()
                    .unwrap_or_default(),
            )
            .map(|()| Json::Obj(vec![])),
        ),
        "/Lobby/LeaveLobby" => {
            crate::playfab::mp::rest_leave(body.get("LobbyId").as_str().unwrap_or_default());
            ok(Json::Obj(vec![]))
        }
        _ => return None,
    })
}

fn handle_match(path: &str, body: &Json) -> Option<(u16, String)> {
    Some(match path {
        "/Match/CreateMatchmakingTicket" => create_ticket(body),
        "/Match/GetMatchmakingTicket" => get_ticket(body),
        "/Match/GetMatch" => get_match(body),
        "/Match/CancelMatchmakingTicket" => {
            let id = body
                .get("TicketId")
                .as_str()
                .unwrap_or_default()
                .to_string();
            cancel(|tid, _| tid == id, "Requested");
            ok(Json::Obj(vec![]))
        }
        "/Match/CancelAllMatchmakingTicketsForPlayer" => {
            let queue = body
                .get("QueueName")
                .as_str()
                .unwrap_or_default()
                .to_string();
            cancel(|_, t| queue.is_empty() || t.queue == queue, "Requested");
            ok(Json::Obj(vec![]))
        }
        "/Match/ListMatchmakingTicketsForPlayer" => {
            let queue = body.get("QueueName").as_str().unwrap_or_default();
            let ids: Vec<Json> = super::lock_sdk(&STATE, "playfab.api.state")
                .tickets
                .iter()
                .filter(|(_, t)| t.queue == queue && t.canceled.is_none() && t.matched.is_none())
                .map(|(id, _)| Json::str(id.clone()))
                .collect();
            ok(Json::obj(vec![("TicketIds", Json::Arr(ids))]))
        }
        _ => return None,
    })
}

// ---- player data, statistics, friends ----

fn data_json(m: &BTreeMap<String, String>, now: &str) -> Json {
    Json::Obj(
        m.iter()
            .map(|(k, v)| {
                (
                    k.clone(),
                    Json::obj(vec![
                        ("Value", Json::str(v.clone())),
                        ("LastUpdated", Json::str(now)),
                        ("Permission", Json::str("Private")),
                    ]),
                )
            })
            .collect(),
    )
}

/// `GetUserData` / `GetUserPublisherData`: this player's, from disk; anyone else's is
/// empty.
fn user_data(body: &Json, publisher: bool, now: &str) -> (u16, String) {
    let other = body
        .get("PlayFabId")
        .as_str()
        .is_some_and(|id| !id.is_empty() && id != playfab_id());
    let keys: Vec<&str> = body
        .get("Keys")
        .as_arr()
        .iter()
        .filter_map(|k| k.as_str())
        .collect();
    let (data, version) = with_saved(|s| {
        let m = if publisher { &s.publisher } else { &s.user };
        let picked: BTreeMap<String, String> = if other {
            BTreeMap::new()
        } else {
            m.iter()
                .filter(|(k, _)| keys.is_empty() || keys.contains(&k.as_str()))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect()
        };
        (data_json(&picked, now), s.version)
    });
    ok(Json::obj(vec![
        ("Data", data),
        ("DataVersion", Json::Num(version)),
    ]))
}

fn update_user_data(body: &Json, publisher: bool) -> (u16, String) {
    let version = with_saved(|s| {
        let m = if publisher {
            &mut s.publisher
        } else {
            &mut s.user
        };
        for (k, v) in strings_of(body.get("Data")) {
            m.insert(k, v);
        }
        // A key set to null is removed too.
        if let Json::Obj(pairs) = body.get("Data") {
            for (k, v) in pairs {
                if matches!(v, Json::Null) {
                    m.remove(k);
                }
            }
        }
        for k in body
            .get("KeysToRemove")
            .as_arr()
            .iter()
            .filter_map(|k| k.as_str())
        {
            m.remove(k);
        }
        s.version += 1.0;
        save(s);
        s.version
    });
    ok(Json::obj(vec![("DataVersion", Json::Num(version))]))
}

/// A leaderboard of this player's own score (other players' scores live on PlayFab).
fn leaderboard(body: &Json, title_id: &str, from_top: bool) -> (u16, String) {
    let name = body
        .get("StatisticName")
        .as_str()
        .unwrap_or_default()
        .to_string();
    let start = body.get("StartPosition").as_f64().unwrap_or(0.0);
    let value = with_saved(|s| s.stats.get(&name).copied());
    let entries = match value {
        Some(v) if !from_top || start <= 0.0 => vec![Json::obj(vec![
            ("PlayFabId", Json::str(playfab_id())),
            ("DisplayName", Json::str(display_name())),
            ("StatValue", Json::Num(v)),
            ("Position", Json::Num(0.0)),
            ("Profile", player_profile(title_id)),
        ])],
        _ => Vec::new(),
    };
    ok(Json::obj(vec![
        ("Leaderboard", Json::Arr(entries)),
        ("Version", Json::Num(0.0)),
    ]))
}

/// An entity's profile, as the Profile API gives it.
fn entity_profile(entity: &str, name: &str, master: &str) -> Json {
    Json::obj(vec![
        ("Entity", entity_key(entity)),
        ("DisplayName", Json::str(name)),
        ("Created", Json::str("2020-01-01T00:00:00.000Z")),
        (
            "Lineage",
            Json::obj(vec![
                ("TitlePlayerAccountId", Json::str(entity)),
                ("MasterPlayerAccountId", Json::str(master)),
            ]),
        ),
        ("VersionNumber", Json::Num(1.0)),
    ])
}

/// The profiles of the asked `Entities` that are us or a LAN player; others aren't
/// known, and PlayFab leaves unknown entities out of its answer.
fn profiles(body: &Json) -> Json {
    let lan = net::lan();
    let peers = lan.map(|l| l.peers()).unwrap_or_default();
    let mine = entity_id();
    let found = body.get("Entities").as_arr().iter().filter_map(|e| {
        let id = e.get("Id").as_str()?;
        if !mine.is_empty() && id.eq_ignore_ascii_case(&mine) {
            return Some(entity_profile(&mine, &display_name(), &playfab_id()));
        }
        let (p, name) = peers
            .iter()
            .find(|(p, _)| entity_of(*p).eq_ignore_ascii_case(id))?;
        Some(entity_profile(&entity_of(*p), name, &playfab_of(*p)))
    });
    Json::Arr(found.collect())
}

/// LAN players, as PlayFab friends.
fn friends() -> Json {
    let Some(lan) = net::lan() else {
        return Json::Arr(vec![]);
    };
    Json::Arr(
        lan.peers()
            .into_iter()
            .map(|(p, name)| {
                Json::obj(vec![
                    ("FriendPlayFabId", Json::str(playfab_of(p))),
                    ("Username", Json::str(name.clone())),
                    ("TitleDisplayName", Json::str(name.clone())),
                    (
                        "Profile",
                        Json::obj(vec![
                            ("PlayerId", Json::str(playfab_of(p))),
                            ("DisplayName", Json::str(name)),
                            ("TitleId", Json::Null),
                        ]),
                    ),
                    ("Tags", Json::Arr(vec![])),
                ])
            })
            .collect(),
    )
}
