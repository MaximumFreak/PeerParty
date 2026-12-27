//! PlayFab Lobby web API handlers backed by the PlayFab Multiplayer library's LAN lobbies.

use std::collections::{HashMap, VecDeque};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use peerparty_core::sync::traced::Mutex;
use peerparty_core::{Event, Lobby, PeerId, Query};

use crate::log;
use crate::net::{self, Front};
use crate::util::baas::bounded_fifo_insert;
use crate::util::json::Json;

use super::state::{ENTITY_TYPE, entity_id, error, ok};

const SEARCH_WAIT: Duration = Duration::from_secs(2);
const MAX_CHANGE_NUMS: usize = 512;

type ChangeNumMap = (HashMap<String, u64>, VecDeque<String>);

static CHANGE_NUMS: LazyLock<Mutex<ChangeNumMap>> = LazyLock::new(|| {
    Mutex::new(
        "playfab.api.lobby.change_nums",
        (HashMap::new(), VecDeque::new()),
    )
});

fn lobby_change_number(id: &str) -> u64 {
    crate::playfab::lock_sdk(&CHANGE_NUMS, "playfab.api.lobby.change_nums")
        .0
        .get(id)
        .copied()
        .unwrap_or(1)
}

fn bump_lobby_change_number(id: &str) -> u64 {
    let mut nums = crate::playfab::lock_sdk(&CHANGE_NUMS, "playfab.api.lobby.change_nums");
    let (map, order) = &mut *nums;
    let next = map.get(id).copied().unwrap_or(1).saturating_add(1);
    bounded_fifo_insert(map, order, id.to_string(), next, MAX_CHANGE_NUMS, false);
    next
}

type EntityKey = (String, String);
type MemberData = Vec<(String, Option<String>)>;

/// The member a lobby call is for (`MemberEntity`, or the first of `Members`) and its
/// member data. This player when the call doesn't say.
pub(super) fn member_of(body: &Json) -> (EntityKey, MemberData) {
    let m = if matches!(body.get("MemberEntity"), Json::Null) {
        body.get("Members")
            .as_arr()
            .first()
            .cloned()
            .unwrap_or(Json::Null)
    } else {
        body.clone()
    };
    let e = m.get("MemberEntity");
    let id = e
        .get("Id")
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(entity_id);
    let ty = e
        .get("Type")
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or(ENTITY_TYPE)
        .to_string();
    let data = changes(m.get("MemberData"), &Json::Null);
    ((id, ty), data)
}

fn opt_non_neg_int_u32(v: &Json) -> Option<u32> {
    let n = v.as_f64()?;
    if n.is_finite() && n >= 0.0 && n.fract() == 0.0 && n <= u32::MAX as f64 {
        Some(n as u32)
    } else {
        None
    }
}

fn page_size_requested(v: &Json) -> usize {
    match v.as_f64() {
        Some(n) if n.is_finite() && n >= 0.0 && n.fract() == 0.0 => {
            (n.min(200.0) as usize).clamp(1, 200)
        }
        _ => 50,
    }
}

pub(super) fn create_settings(body: &Json) -> crate::playfab::mp::RestCreate {
    let (member, member_data) = member_of(body);
    crate::playfab::mp::RestCreate {
        member,
        max: opt_non_neg_int_u32(body.get("MaxPlayers")).unwrap_or(8),
        access: body
            .get("AccessPolicy")
            .as_str()
            .unwrap_or("Public")
            .to_string(),
        migration: body
            .get("OwnerMigrationPolicy")
            .as_str()
            .unwrap_or("Automatic")
            .to_string(),
        search: changes(body.get("SearchData"), &Json::Null),
        props: changes(body.get("LobbyData"), &Json::Null),
        member_data,
    }
}

pub(super) fn create_lobby(body: &Json) -> (u16, String) {
    lobby_result(
        crate::playfab::mp::rest_create(create_settings(body)).map(|id| {
            Json::obj(vec![
                ("LobbyId", Json::str(id.clone())),
                (
                    "ConnectionString",
                    Json::str(format!("{}{id}", crate::playfab::mp::CONNECT_PREFIX)),
                ),
            ])
        }),
    )
}

/// A web API lobby call's answer: its data, or PlayFab's error by name.
pub(super) fn lobby_result(r: Result<Json, &'static str>) -> (u16, String) {
    match r {
        Ok(data) => ok(data),
        Err(name) => {
            let code = if name == "ServiceUnavailable" {
                503
            } else if name.ends_with("NotFound") {
                404
            } else {
                400
            };
            error(code, name, 0, name)
        }
    }
}

const MAX_WAIT_SLICE: Duration = Duration::from_millis(20);
const SPURIOUS_BACKOFF: Duration = Duration::from_millis(5);

/// Waits up to `min(remaining, 20ms)` for an event on PlayFab so callers do not starve
/// `lan.tick()`/`lan.poll()` when no other thread pumps net. Returns `None` if `deadline`
/// has already been reached, or `Some(elapsed)` so the caller can back off only after
/// checking its queue and finding no matching event.
pub(crate) fn wait_next(deadline: Instant) -> Option<Duration> {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return None;
    }
    let before = Instant::now();
    net::wait_events(Front::PlayFab, left.min(MAX_WAIT_SLICE));
    Some(before.elapsed())
}

/// Applies a short backoff only after a sub-1ms wakeup where the caller found no matching
/// event, then waits for the next event slice up to `deadline`.
pub(crate) fn wait_after_miss(deadline: Instant, prev_wait: Option<Duration>) -> Option<Duration> {
    if prev_wait.is_some_and(|d| d < Duration::from_millis(1)) {
        let backoff = SPURIOUS_BACKOFF.min(deadline.saturating_duration_since(Instant::now()));
        if !backoff.is_zero() {
            std::thread::sleep(backoff);
        }
    }
    wait_next(deadline)
}

/// Every lobby on the LAN in namespace `ns`, ours included (waits for the answers).
pub(super) fn lan_lobbies(lan: &peerparty_core::Lan, ns: &str) -> Vec<Lobby> {
    net::subscribe(Front::PlayFab);
    let mut q = Query::new(ns);
    q.max_results = 200;
    let id = lan.search(q);
    let deadline = Instant::now() + SEARCH_WAIT;
    let mut last_wait = None;
    loop {
        // Other requests' searches and joins wait in the same queue (net::take_one).
        let mine = |e: &Event| matches!(e, Event::SearchDone { search, .. } if *search == id);
        if let Some(Event::SearchDone { results, .. }) =
            net::take_one(Front::PlayFab, mine, waited_for)
        {
            return results;
        }
        let Some(elapsed) = wait_after_miss(deadline, last_wait) else {
            break;
        };
        last_wait = Some(elapsed);
    }
    log!("playfab search of {ns} timed out");
    Vec::new()
}

/// The address a player's PlayFab lobby advertises for game port `port`: a search
/// value of theirs that reads as an `ip:port` with that port (a dedicated server's
/// public address, which a game looks the server up by). Blocks for a LAN search.
pub fn lobby_address(owner: PeerId, port: u16) -> Option<String> {
    let lan = net::lan()?;
    let lobbies = lan_lobbies(lan, crate::playfab::mp::NS);
    let found = address_in(lobbies.iter().filter(|l| l.owner == owner), port);
    log!(
        "playfab lobby address of {owner} for port {port}: {}",
        found.as_deref().unwrap_or("none")
    );
    found
}

pub(super) fn address_in<'a>(
    lobbies: impl Iterator<Item = &'a Lobby>,
    port: u16,
) -> Option<String> {
    lobbies
        .flat_map(|l| l.attrs.iter())
        .filter(|a| a.key.starts_with("s:"))
        .map(|a| a.value.text())
        .find(|v| {
            v.trim()
                .parse::<std::net::SocketAddrV4>()
                .is_ok_and(|a| a.port() == port)
        })
        .map(|v| v.trim().to_string())
}

/// The events requests wait for in the PlayFab queue (here and pfmp.rs's REST joins).
pub(crate) fn waited_for(e: &Event) -> bool {
    matches!(e, Event::SearchDone { .. } | Event::JoinDone { .. })
}

/// A JSON object of strings and a list of keys to delete, as (key, Some(value) / None).
pub(super) fn changes(set: &Json, delete: &Json) -> Vec<(String, Option<String>)> {
    let mut v: Vec<(String, Option<String>)> = match set {
        Json::Obj(pairs) => pairs
            .iter()
            .map(|(k, v)| (k.clone(), v.as_str().map(str::to_string)))
            .collect(),
        _ => Vec::new(),
    };
    v.extend(
        delete
            .as_arr()
            .iter()
            .filter_map(|k| k.as_str())
            .map(|k| (k.to_string(), None)),
    );
    v
}

fn owner_json(owner: &Option<(String, String)>) -> Json {
    match owner {
        Some((id, ty)) => Json::obj(vec![
            ("Id", Json::str(id.clone())),
            ("Type", Json::str(ty.clone())),
        ]),
        None => Json::Null,
    }
}

fn string_map(pairs: Vec<(String, String)>) -> Json {
    Json::Obj(pairs.into_iter().map(|(k, v)| (k, Json::Str(v))).collect())
}

pub(super) fn access_name(code: u32) -> &'static str {
    match code {
        1 => "Friends",
        2 => "Private",
        _ => "Public",
    }
}

pub(super) fn migration_name(code: u32) -> &'static str {
    match code {
        1 => "Manual",
        2 => "None",
        3 => "Server",
        _ => "Automatic",
    }
}

/// `/Lobby/GetLobby`: a LAN lobby this copy is in, as PlayFab's `Lobby` model.
pub(super) fn get_lobby(body: &Json) -> (u16, String) {
    let id = body.get("LobbyId").as_str().unwrap_or_default();
    let Some(l) = crate::playfab::mp::rest_lobby(id) else {
        log!("playfab GetLobby {id}: not a lobby this copy is in");
        return error(404, "LobbyNotFound", 0, "Lobby not found.");
    };
    let members: Vec<Json> = l
        .member_list
        .into_iter()
        .map(|(id, ty, data)| {
            Json::obj(vec![
                (
                    "MemberEntity",
                    Json::obj(vec![("Id", Json::str(id)), ("Type", Json::str(ty))]),
                ),
                ("MemberData", string_map(data)),
            ])
        })
        .collect();
    let change_number = lobby_change_number(&l.id);
    ok(Json::obj(vec![(
        "Lobby",
        Json::obj(vec![
            ("LobbyId", Json::str(l.id)),
            ("ConnectionString", Json::str(l.connection)),
            ("MaxPlayers", Json::Num(l.max_members as f64)),
            (
                "MembershipLock",
                Json::str(if l.locked { "Locked" } else { "Unlocked" }),
            ),
            ("AccessPolicy", Json::str(access_name(l.access))),
            (
                "OwnerMigrationPolicy",
                Json::str(migration_name(l.migration)),
            ),
            ("UseConnections", Json::Bool(true)),
            ("ChangeNumber", Json::Num(change_number as f64)),
            ("Owner", owner_json(&l.owner)),
            ("LobbyData", string_map(l.props)),
            ("SearchData", string_map(l.search)),
            ("Members", Json::Arr(members)),
        ]),
    )]))
}

/// `/Lobby/UpdateLobby`: changes a LAN lobby of the PlayFab Multiplayer library's.
pub(super) fn update_lobby(body: &Json) -> (u16, String) {
    let id = body.get("LobbyId").as_str().unwrap_or_default();
    let u = crate::playfab::mp::RestUpdate {
        max: opt_non_neg_int_u32(body.get("MaxPlayers")),
        access: body.get("AccessPolicy").as_str().map(str::to_string),
        locked: body.get("MembershipLock").as_str().map(|l| l == "Locked"),
        search: changes(body.get("SearchData"), body.get("SearchDataToDelete")),
        props: changes(body.get("LobbyData"), body.get("LobbyDataToDelete")),
        member: changes(body.get("MemberData"), body.get("MemberDataToDelete")),
        owner: body.get("Owner").get("Id").as_str().map(str::to_string),
    };
    let res = crate::playfab::mp::rest_update(id, u);
    match &res {
        Ok(()) => {
            bump_lobby_change_number(id);
        }
        Err(name) => {
            log!("playfab UpdateLobby {id}: {name}");
        }
    }
    lobby_result(res.map(|()| Json::Obj(vec![])))
}

/// `/Lobby/FindLobbies`: the PlayFab Multiplayer library's LAN lobbies (pfmp.rs), for
/// games that search through the REST API and join through the library.
pub(super) fn find_lobbies(body: &Json) -> (u16, String) {
    let Some(lan) = net::lan() else {
        return error(503, "ServiceUnavailable", 1123, "no LAN");
    };
    let filter = body.get("Filter").as_str().unwrap_or_default();
    let sort = body.get("OrderBy").as_str().unwrap_or_default();
    let count = page_size_requested(body.get("Pagination").get("PageSizeRequested"));
    let found = crate::playfab::mp::summaries(
        lan_lobbies(lan, crate::playfab::mp::NS),
        lan.me(),
        filter,
        sort,
        count,
    );
    log!(
        "playfab FindLobbies filter={filter:?} sort={sort:?}: {} on the LAN",
        found.len()
    );
    let lobbies: Vec<Json> = found
        .into_iter()
        .map(|l| {
            Json::obj(vec![
                ("ConnectionString", Json::str(l.connection)),
                ("CurrentPlayers", Json::Num(l.members as f64)),
                ("LobbyId", Json::str(l.id)),
                ("MaxPlayers", Json::Num(l.max_members as f64)),
                (
                    "MembershipLock",
                    Json::str(if l.locked { "Locked" } else { "Unlocked" }),
                ),
                ("Owner", owner_json(&l.owner)),
                ("SearchData", string_map(l.search)),
            ])
        })
        .collect();
    let total = lobbies.len();
    ok(Json::obj(vec![
        ("Lobbies", Json::Arr(lobbies)),
        (
            "Pagination",
            Json::obj(vec![("TotalMatchedLobbyCount", Json::Num(total as f64))]),
        ),
    ]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_max_players_and_page_size() {
        assert_eq!(opt_non_neg_int_u32(&Json::Num(8.0)), Some(8));
        assert_eq!(opt_non_neg_int_u32(&Json::Num(0.0)), Some(0));
        assert_eq!(opt_non_neg_int_u32(&Json::Num(-1.0)), None);
        assert_eq!(opt_non_neg_int_u32(&Json::Num(3.5)), None);
        assert_eq!(opt_non_neg_int_u32(&Json::Num(f64::NAN)), None);
        assert_eq!(opt_non_neg_int_u32(&Json::Num(f64::INFINITY)), None);

        assert_eq!(page_size_requested(&Json::Num(25.0)), 25);
        assert_eq!(page_size_requested(&Json::Num(0.0)), 1);
        assert_eq!(page_size_requested(&Json::Num(999.0)), 200);
        assert_eq!(page_size_requested(&Json::Num(-5.0)), 50);
        assert_eq!(page_size_requested(&Json::Num(10.5)), 50);
        assert_eq!(page_size_requested(&Json::Num(f64::NAN)), 50);
        assert_eq!(page_size_requested(&Json::Num(f64::INFINITY)), 50);
    }

    #[test]
    fn lobby_change_number_increments_from_one() {
        let id = "test-change-num-lobby";
        assert_eq!(lobby_change_number(id), 1);
        assert_eq!(bump_lobby_change_number(id), 2);
        assert_eq!(lobby_change_number(id), 2);
        assert_eq!(bump_lobby_change_number(id), 3);
        assert_eq!(lobby_change_number(id), 3);
    }
}
