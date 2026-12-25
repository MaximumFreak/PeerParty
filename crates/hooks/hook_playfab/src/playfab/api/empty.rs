//! Empty fallback responses and CloudScript results for PlayFab web API calls.

use crate::log;
use crate::util::json::Json;

use super::state::{entity_id, entity_key, playfab_id};

/// What a call PeerParty has no stand-in for answers: its result as a title with nothing
/// set up has it, with the lists and maps a game reads from it empty rather than missing
/// (a game that loops over a missing list reads null and can crash). Calls PlayFab has are
/// named here; for any other read (`Get`, `List`, `Find`, `Search`) a plural noun in its
/// name is taken as an empty list (`ListFooBars` gets `FooBars` and `Bars`). Fields a
/// result model doesn't have are ignored by PlayFab's SDKs. Anything else gets `{}`.
pub(super) fn empty_result(path: &str, body: &Json, now: &str) -> Json {
    let lower = path.to_ascii_lowercase();
    let Some((service, name)) = lower.trim_start_matches('/').split_once('/') else {
        return Json::Obj(vec![]);
    };
    let arr = || Json::Arr(vec![]);
    let map = || Json::Obj(vec![]);
    let echo = |k: &str| body.get(k).clone();
    let rankings = || {
        Json::obj(vec![
            ("Rankings", arr()),
            ("EntryCount", Json::Num(0.0)),
            ("Version", Json::Num(0.0)),
        ])
    };
    let known = match (service, name) {
        ("client" | "server", n) => match n {
            "getadplacements" => Some(Json::obj(vec![("AdPlacements", arr())])),
            "getcharacterdata" | "getcharacterreadonlydata" | "getcharacterinternaldata" => {
                Some(Json::obj(vec![
                    ("CharacterId", echo("CharacterId")),
                    ("Data", map()),
                    ("DataVersion", Json::Num(0.0)),
                ]))
            }
            "getcharacterleaderboard"
            | "getleaderboardaroundcharacter"
            | "getleaderboardforusercharacters" => Some(Json::obj(vec![("Leaderboard", arr())])),
            "getcharacterstatistics" => Some(Json::obj(vec![("CharacterStatistics", map())])),
            "getcurrentgames" => Some(Json::obj(vec![
                ("Games", arr()),
                ("GameCount", Json::Num(0.0)),
                ("PlayerCount", Json::Num(0.0)),
            ])),
            "getgameserverregions" => Some(Json::obj(vec![("Regions", arr())])),
            "getplayersegments" | "getplayersinsegment" => Some(Json::obj(vec![
                ("Segments", arr()),
                ("PlayerProfiles", arr()),
                ("ProfilesInSegment", Json::Num(0.0)),
            ])),
            "getplayerstatisticversions" => Some(Json::obj(vec![("StatisticVersions", arr())])),
            "getplayertags" => Some(Json::obj(vec![
                (
                    "PlayFabId",
                    if body.get("PlayFabId").is_null() {
                        Json::str(playfab_id())
                    } else {
                        echo("PlayFabId")
                    },
                ),
                ("Tags", arr()),
            ])),
            "getplayertrades" => Some(Json::obj(vec![
                ("AcceptedTrades", arr()),
                ("OpenedTrades", arr()),
            ])),
            n if n.starts_with("getplayfabidsfrom") => Some(Json::obj(vec![("Data", arr())])),
            "getpublisherdata"
            | "gettitleinternaldata"
            | "getuserinternaldata"
            | "getuserpublisherinternaldata" => Some(Json::obj(vec![
                ("Data", map()),
                ("DataVersion", Json::Num(0.0)),
            ])),
            "getsharedgroupdata" => Some(Json::obj(vec![("Data", map()), ("Members", arr())])),
            "gettime" => Some(Json::obj(vec![("Time", Json::str(now))])),
            "getphotonauthenticationtoken" => Some(Json::obj(vec![(
                "PhotonCustomAuthenticationToken",
                Json::str(""),
            )])),
            "getuserbans" => Some(Json::obj(vec![("BanData", arr())])),
            _ => None,
        },
        ("object", "getobjects") => Some(Json::obj(vec![
            ("Objects", map()),
            ("ProfileVersion", Json::Num(0.0)),
            ("Entity", entity_key(&entity_id())),
        ])),
        ("file", "getfiles") => Some(Json::obj(vec![
            ("Metadata", map()),
            ("ProfileVersion", Json::Num(0.0)),
            ("Entity", entity_key(&entity_id())),
        ])),
        ("profile", "gettitleplayersfrommasterplayeraccountids") => {
            Some(Json::obj(vec![("TitlePlayerAccounts", map())]))
        }
        ("group", "listgroupmembers") => Some(Json::obj(vec![("Members", arr())])),
        ("group", "listgroupinvitations") => Some(Json::obj(vec![("Invitations", arr())])),
        ("group", "listgroupapplications") => Some(Json::obj(vec![("Applications", arr())])),
        ("group", "listgroupblocks") => Some(Json::obj(vec![("BlockedEntities", arr())])),
        ("experimentation", "gettreatmentassignment") => Some(Json::obj(vec![(
            "TreatmentAssignment",
            Json::obj(vec![("Variants", arr()), ("Variables", arr())]),
        )])),
        (
            "leaderboard",
            "getleaderboard"
            | "getleaderboardaroundentity"
            | "getleaderboardforentities"
            | "getfriendleaderboardforentity",
        ) => Some(rankings()),
        ("statistic", "getstatistics") => Some(Json::obj(vec![
            ("Statistics", map()),
            ("Entity", entity_key(&entity_id())),
        ])),
        ("statistic", "getstatisticsforentities") => {
            Some(Json::obj(vec![("EntitiesStatistics", arr())]))
        }
        ("catalog", "getitemreviews") => Some(Json::obj(vec![("Reviews", arr())])),
        ("inventory", "gettransactionhistory") => Some(Json::obj(vec![("Transactions", arr())])),
        ("localization", "getlanguagelist") => Some(Json::obj(vec![("LanguageList", arr())])),
        ("cloudscript", n) if n.starts_with("list") && n.ends_with("functions") => {
            Some(Json::obj(vec![("Functions", arr())]))
        }
        ("match", "listserverbackfillticketsforplayer") => {
            Some(Json::obj(vec![("TicketIds", arr())]))
        }
        ("match", "getqueuestatistics") => {
            Some(Json::obj(vec![("NumberOfPlayersMatching", Json::Num(0.0))]))
        }
        _ => None,
    };
    if let Some(j) = known {
        return j;
    }
    // Any other read: the plural noun at the end of its name, whole and as its last word.
    let original = path
        .trim_start_matches('/')
        .split_once('/')
        .map_or("", |(_, n)| n);
    let Some(noun) = ["Get", "List", "Find", "Search"]
        .iter()
        .find_map(|v| original.strip_prefix(v))
        .filter(|n| !n.is_empty())
    else {
        return Json::Obj(vec![]);
    };
    let plural = |w: &str| {
        w.ends_with('s') && !(w.ends_with("ss") || w.ends_with("us") || w.ends_with("is"))
    };
    let last = noun
        .rfind(|c: char| c.is_ascii_uppercase())
        .map_or(noun, |i| &noun[i..]);
    let mut fields: Vec<(&str, Json)> = Vec::new();
    for w in [noun, last] {
        if plural(w) && !fields.iter().any(|(k, _)| *k == w) {
            fields.push((w, arr()));
        }
    }
    Json::obj(fields)
}

/// What a game is told when it asks a CloudScript function to delete the player's
/// account: in English, as games show a script's text as it comes.
pub const NOT_NEEDED: &str = "Not needed while using PeerParty";

/// A CloudScript function's result: none (a title with no scripts), except for one
/// that deletes the player's account, which deletes nothing and says it isn't needed.
pub(super) fn script_result(name: &str) -> Json {
    if deletes_account(name) {
        log!("playfab CloudScript {name}: nothing deleted, answered \"{NOT_NEEDED}\"");
        Json::str(NOT_NEEDED)
    } else {
        Json::Null
    }
}

pub(super) fn deletes_account(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.contains("delete") && n.contains("account")
}
