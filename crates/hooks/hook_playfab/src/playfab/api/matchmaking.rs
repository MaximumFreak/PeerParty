//! PlayFab Matchmaking tickets and LAN pairing for the web API and Multiplayer library.

use std::time::{Duration, Instant, SystemTime};

use peerparty_core::{Attr, Lobby, Value};

use crate::log;
use crate::net::{self, Front};
use crate::util::json::Json;
use crate::util::time::{iso, millis};

use super::lobby::lan_lobbies;
use super::state::{ENTITY_TYPE, MATCHING, NS, STATE, Ticket, entity_id, error, ok};

/// How long a matched ticket stays visible on the LAN so the other side can adopt the match.
const MATCH_LINGER: Duration = Duration::from_secs(30);
/// How long a matched ticket stays in memory for late `GetMatchmakingTicket` / `GetMatch` calls.
const TICKET_RETENTION: Duration = Duration::from_secs(600);
/// Maximum matchmaking tickets retained in memory.
const MAX_TICKETS: usize = 64;
/// Maximum matched peer lists retained in memory.
const MAX_MATCHES: usize = 64;

#[derive(Clone)]
pub(super) struct View {
    pub(super) id: String,
    pub(super) entity: String,
    pub(super) data: String,
    pub(super) created: i64,
    pub(super) matched: String,
}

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

/// Error returned when creating a PlayFab matchmaking ticket fails.
#[derive(Debug, thiserror::Error)]
pub(crate) enum OpenTicketError {
    #[error("no LAN")]
    NoLan,
    #[error("too many matchmaking tickets")]
    TooManyTickets,
    #[error("{0}")]
    Lan(String),
}

/// A ticket's progress, for the PlayFab Multiplayer library's matchmaking (pfmp.rs).
pub(crate) enum Poll {
    Waiting,
    /// The match id and its members' (entity id, attributes), the same order everywhere.
    Matched(String, Vec<(String, String)>),
    /// Canceled: "Requested" or "Timeout".
    Ended(&'static str),
}

/// Puts a ticket on the LAN. `data` is its attributes, a JSON object.
pub(crate) fn open_ticket(
    queue: &str,
    entity: &str,
    data: &str,
    give_up: f64,
) -> Result<String, OpenTicketError> {
    let Some(lan) = net::lan() else {
        return Err(OpenTicketError::NoLan);
    };
    net::subscribe(Front::PlayFab);
    {
        let _one = crate::sys::lock(&MATCHING);
        tidy(lan);
        if crate::playfab::lock_sdk(&STATE, "playfab.api.state")
            .tickets
            .len()
            >= MAX_TICKETS
        {
            return Err(OpenTicketError::TooManyTickets);
        }
    }
    let give_up = if give_up.is_finite() && give_up > 0.0 {
        give_up
    } else {
        120.0
    };
    let data = if data.trim().is_empty() {
        "{}".to_string()
    } else {
        data.to_string()
    };
    let queue = queue.to_string();
    let id = crate::playfab::new_guid();
    let created = SystemTime::now();
    let mut lobby = Lobby::new(NS);
    lobby.id = id.clone();
    lobby.max_members = 1;
    lobby.host_migration = false;
    for (k, v) in [
        ("queue", Value::Str(queue.clone())),
        ("entity", Value::Str(entity.to_string())),
        ("data", Value::Str(data.clone())),
        ("created", Value::Int(millis(created))),
        ("match", Value::Str(String::new())),
    ] {
        lobby.attrs.push(Attr {
            key: k.into(),
            value: v,
            public: true,
        });
    }
    lan.create_lobby(lobby)
        .map_err(|e| OpenTicketError::Lan(format!("{e:?}")))?;
    log!("playfab ticket {id} queue={queue} data={data}");
    crate::playfab::lock_sdk(&STATE, "playfab.api.state")
        .tickets
        .insert(
            id.clone(),
            Ticket {
                queue,
                entity: entity.to_string(),
                data,
                created,
                started: Instant::now(),
                give_up,
                canceled: None,
                matched: None,
                cleaned: false,
            },
        );
    Ok(id)
}

pub(crate) fn cancel_ticket(id: &str) {
    cancel(|tid, _| tid == id, "Requested");
}

/// Moves a ticket on (it may match) and says where it stands. Blocks for a LAN search.
pub(crate) fn poll_ticket(id: &str) -> Option<Poll> {
    let lan = net::lan()?;
    if !advance(lan, id) {
        return None;
    }
    let s = crate::playfab::lock_sdk(&STATE, "playfab.api.state");
    let t = s.tickets.get(id)?;
    Some(match (&t.matched, t.canceled) {
        (Some((m, _)), _) => {
            Poll::Matched(m.clone(), s.matches.get(m).cloned().unwrap_or_default())
        }
        (None, Some(reason)) => Poll::Ended(reason),
        (None, None) => Poll::Waiting,
    })
}

pub(super) fn cancel(which: impl Fn(&str, &Ticket) -> bool, reason: &'static str) {
    let lan = net::lan();
    let mut s = crate::playfab::lock_sdk(&STATE, "playfab.api.state");
    for (id, t) in s.tickets.iter_mut() {
        if t.canceled.is_none() && t.matched.is_none() && which(id, t) {
            t.canceled = Some(reason);
            if let Some(lan) = lan {
                let _ = lan.destroy(id);
            }
            log!("playfab ticket {id} canceled ({reason})");
        }
    }
}

/// Matched tickets leave the LAN once the other side has had time to adopt the match.
fn tidy(lan: &peerparty_core::Lan) {
    let expired: Vec<String> = {
        let mut s = crate::playfab::lock_sdk(&STATE, "playfab.api.state");
        let mut to_destroy = Vec::new();
        s.tickets.retain(|id, t| {
            let (linger_expired, retention_expired) = match &t.matched {
                Some((_, at)) => {
                    let elapsed = at.elapsed();
                    (elapsed > MATCH_LINGER, elapsed > TICKET_RETENTION)
                }
                None => (false, false),
            };
            let canceled_expired = t.canceled.is_some()
                && t.started.elapsed()
                    > Duration::from_secs(t.give_up.clamp(0.0, 3600.0) as u64) + MATCH_LINGER;
            if linger_expired && !t.cleaned {
                t.cleaned = true;
                to_destroy.push(id.clone());
            }
            !(retention_expired || canceled_expired)
        });
        let state = &mut *s;
        let active_matches: std::collections::HashSet<&str> = state
            .tickets
            .values()
            .filter_map(|t| t.matched.as_ref().map(|(mid, _)| mid.as_str()))
            .collect();
        state
            .matches
            .retain(|mid, _| active_matches.contains(mid.as_str()));
        let matches = &state.matches;
        state.match_order.retain(|mid| matches.contains_key(mid));
        if s.tickets.len() > MAX_TICKETS {
            let excess = s.tickets.len() - MAX_TICKETS;
            let mut by_age: Vec<(String, Instant)> = s
                .tickets
                .iter()
                .map(|(id, t)| (id.clone(), t.started))
                .collect();
            by_age.sort_by_key(|(_, started)| *started);
            for (id, _) in by_age.into_iter().take(excess) {
                s.tickets.remove(&id);
                to_destroy.push(id);
            }
        }
        while s.matches.len() > MAX_MATCHES {
            let Some(oldest) = s.match_order.pop_front() else {
                break;
            };
            s.matches.remove(&oldest);
        }
        to_destroy
    };
    for id in expired {
        let _ = lan.destroy(&id);
    }
}

fn view(l: &Lobby) -> View {
    let text = |k: &str| l.attr(k).map(|a| a.value.text()).unwrap_or_default();
    View {
        id: l.id.clone(),
        entity: text("entity"),
        data: text("data"),
        created: text("created").parse().unwrap_or(0),
        matched: text("match"),
    }
}

/// Every ticket on the LAN in `queue`, ours included.
fn search(lan: &peerparty_core::Lan, queue: &str) -> Vec<View> {
    lan_lobbies(lan, NS)
        .iter()
        .filter(|l| l.attr("queue").is_some_and(|a| a.value.text() == queue))
        .map(view)
        .collect()
}

pub(super) fn get_ticket(body: &Json) -> (u16, String) {
    let Some(lan) = net::lan() else {
        return error(503, "ServiceUnavailable", 1123, "no LAN");
    };
    let id = body.get("TicketId").as_str().unwrap_or_default();
    if !advance(lan, id) {
        return error(400, "MatchmakingTicketNotFound", 2053, "Ticket not found.");
    }
    let s = crate::playfab::lock_sdk(&STATE, "playfab.api.state");
    let Some(t) = s.tickets.get(id) else {
        return error(400, "MatchmakingTicketNotFound", 2053, "Ticket not found.");
    };
    ok(ticket_json(id, t))
}

/// Matches a waiting ticket if its pair is on the LAN, or cancels it once it has waited
/// too long. False if there's no such ticket.
fn advance(lan: &peerparty_core::Lan, id: &str) -> bool {
    let read = || {
        let s = crate::playfab::lock_sdk(&STATE, "playfab.api.state");
        let t = s.tickets.get(id)?;
        let open = t.canceled.is_none() && t.matched.is_none();
        Some(open.then(|| {
            (
                t.queue.clone(),
                t.entity.clone(),
                t.data.clone(),
                t.created,
                t.started.elapsed().as_secs_f64() > t.give_up,
            )
        }))
    };
    {
        let _one = crate::sys::lock(&MATCHING);
        tidy(lan);
    }
    let queue = match read() {
        None => return false,
        Some(None) => return true,
        // Waited too long: no search needed to say so.
        Some(Some(t)) if t.4 => {
            let _one = crate::sys::lock(&MATCHING);
            cancel(|tid, _| tid == id, "Timeout");
            return true;
        }
        Some(Some(t)) => t.0,
    };
    // The search waits up to SEARCH_WAIT for the LAN's answers: not while holding the
    // guard, so polls of other tickets aren't held up behind it.
    let all = search(lan, &queue);
    let _one = crate::sys::lock(&MATCHING);
    // Read again under the guard: another poll may have matched or ended it meanwhile.
    let (entity, data, created, expired) = match read() {
        None => return false,
        Some(None) => return true,
        Some(Some((_, entity, data, created, expired))) => (entity, data, created, expired),
    };
    if expired {
        cancel(|tid, _| tid == id, "Timeout");
    } else {
        let me = View {
            id: id.to_string(),
            entity,
            data,
            created: millis(created),
            matched: String::new(),
        };
        if let Some((match_id, members)) = find_match(&me, &all) {
            let committed = {
                let mut s = crate::playfab::lock_sdk(&STATE, "playfab.api.state");
                match s.tickets.get_mut(id) {
                    Some(t) if t.canceled.is_none() && t.matched.is_none() => {
                        t.matched = Some((match_id.clone(), Instant::now()));
                        if !s.matches.contains_key(&match_id) {
                            s.match_order.push_back(match_id.clone());
                        }
                        s.matches.insert(
                            match_id.clone(),
                            members.into_iter().map(|v| (v.entity, v.data)).collect(),
                        );
                        true
                    }
                    _ => false,
                }
            };
            if committed {
                log!("playfab ticket {id} matched: {match_id}");
                if let Some(mut l) = lan.lobby(id) {
                    if let Some(a) = l.attrs.iter_mut().find(|a| a.key == "match") {
                        a.value = Value::Str(match_id.clone());
                    }
                    let _ = lan.update(id, Some(&l), &[], &[]);
                }
            }
        }
    }
    true
}

/// The match `me` belongs to, from every ticket in its queue: one another ticket
/// already named (it noticed first), else the mutual-oldest compatible pair.
pub(super) fn find_match(me: &View, all: &[View]) -> Option<(String, Vec<View>)> {
    if let Some(named) = all.iter().find(|v| v.id != me.id && names_me(v, me)) {
        let members = if me.id <= named.id {
            vec![me.clone(), named.clone()]
        } else {
            vec![named.clone(), me.clone()]
        };
        return Some((named.matched.clone(), members));
    }
    let oldest_for = |x: &View| -> Option<&View> {
        all.iter()
            .filter(|v| v.id != me.id && v.matched.is_empty())
            .chain(std::iter::once(me))
            .filter(|y| y.id != x.id && compatible(&x.data, &y.data))
            .min_by(|a, b| (a.created, &a.id).cmp(&(b.created, &b.id)))
    };
    let pick = oldest_for(me)?;
    if oldest_for(pick)?.id != me.id {
        return None;
    }
    let (match_id, members) = if me.id <= pick.id {
        (
            format!("{}+{}", me.id, pick.id),
            vec![me.clone(), pick.clone()],
        )
    } else {
        (
            format!("{}+{}", pick.id, me.id),
            vec![pick.clone(), me.clone()],
        )
    };
    Some((match_id, members))
}

/// Whether `named` claims a match with `me` that this side would have made too: its
/// "match" is exactly the two ids, sorted and joined by `+`, and the two tickets are
/// compatible. Any copy can write its own ticket's "match", so a claim naming other
/// tickets as well, or pairing tickets the rules keep apart (a different password, two
/// hosts), is ignored and `me` goes on matching as usual.
fn names_me(named: &View, me: &View) -> bool {
    if named.id == me.id {
        return false;
    }
    let (a, b) = if me.id <= named.id {
        (me.id.as_str(), named.id.as_str())
    } else {
        (named.id.as_str(), me.id.as_str())
    };
    named
        .matched
        .strip_prefix(a)
        .and_then(|rest| rest.strip_prefix('+'))
        .is_some_and(|rest| rest == b)
        && compatible(&me.data, &named.data)
}

/// Keys that describe a player rather than what they're looking for.
const NOT_CRITERIA: &[&str] = &[
    "NAME", "LOBBYID", "REGIONS", "ISHOST", "ISJOINER", "ROLE", "ROLES", "FACTION", "PLAT", "PCNT",
    "LEVEL", "UPGRADE", "SEED", "MAPS", "INVADER",
];

fn is_host(d: &Json) -> bool {
    d.get("ISHOST").as_f64().unwrap_or(0.0) > 0.0
        && !d.get("LOBBYID").is_null()
        && d.get("ISJOINER").as_f64().unwrap_or(0.0) <= 0.0
}

fn strings(v: &Json) -> Vec<&str> {
    v.as_arr().iter().filter_map(|x| x.as_str()).collect()
}

/// Whether two tickets' attributes can be matched. PlayFab's rules are per title and
/// only on its servers; this covers what games put in tickets:
/// - a host (ISHOST with a LOBBYID) pairs with a joiner whose ROLE is one of the host's
///   open ROLES; two non-hosts pair when their ROLES overlap; two hosts never pair
/// - platform lists (PLAT) must overlap when both have one
/// - every other text attribute both have (a password, a mode) must be equal; a game
///   may mark a joiner's copy of a value with a trailing `j`, so that's ignored
///
/// Numbers (levels, counts) aren't compared: on a LAN anyone may play anyone.
pub(crate) fn compatible(a: &str, b: &str) -> bool {
    let (Some(a), Some(b)) = (Json::parse(a), Json::parse(b)) else {
        return false;
    };
    let (ha, hb) = (is_host(&a), is_host(&b));
    let roles_ok = match (ha, hb) {
        (true, true) => false,
        (true, false) | (false, true) => {
            let (host, joiner) = if ha { (&a, &b) } else { (&b, &a) };
            let open = strings(host.get("ROLES"));
            match joiner.get("ROLE").as_str() {
                Some(role) => open.is_empty() || open.contains(&role),
                None => {
                    let want = strings(joiner.get("ROLES"));
                    open.is_empty() || want.is_empty() || want.iter().any(|r| open.contains(r))
                }
            }
        }
        (false, false) => {
            let (ra, rb) = (strings(a.get("ROLES")), strings(b.get("ROLES")));
            ra.is_empty() || rb.is_empty() || ra.iter().any(|r| rb.contains(r))
        }
    };
    if !roles_ok {
        return false;
    }
    let (pa, pb) = (strings(a.get("PLAT")), strings(b.get("PLAT")));
    if !pa.is_empty() && !pb.is_empty() && !pa.iter().any(|p| pb.contains(p)) {
        return false;
    }
    let Json::Obj(pairs) = &a else { return true };
    pairs.iter().all(|(k, va)| {
        if NOT_CRITERIA.contains(&k.as_str()) {
            return true;
        }
        match (va.as_str(), b.get(k).as_str()) {
            // One marker `j`, not every trailing one ("ha" and "hajj" differ).
            (Some(x), Some(y)) => {
                x.strip_suffix('j').unwrap_or(x) == y.strip_suffix('j').unwrap_or(y)
            }
            _ => true,
        }
    })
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
    let s = crate::playfab::lock_sdk(&STATE, "playfab.api.state");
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
