use super::*;

// ---- searching ----

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Operand {
    Num(f64),
    Text(String),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum CmpOp {
    Eq,
    Ne,
    Gt,
    Ge,
    Lt,
    Le,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Clause {
    pub(super) key: String,
    pub(super) op: CmpOp,
    pub(super) value: Operand,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct SortKey {
    pub(super) key: String,
    /// `distance{key=value}`: closest to `value` first.
    pub(super) near: Option<f64>,
    pub(super) descending: bool,
}

pub(super) fn tokens(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut chars = s.chars().peekable();
    while let Some(&c) = chars.peek() {
        if c.is_whitespace() || c == '(' || c == ')' {
            chars.next();
        } else if c == '\'' {
            chars.next();
            let mut t = String::from("'");
            while let Some(c) = chars.next() {
                if c == '\'' {
                    if chars.peek() == Some(&'\'') {
                        chars.next();
                        t.push('\'');
                    } else {
                        break;
                    }
                } else {
                    t.push(c);
                }
            }
            out.push(t);
        } else {
            let mut t = String::new();
            while let Some(&c) = chars.peek() {
                if c.is_whitespace() || c == '(' || c == ')' {
                    break;
                }
                t.push(c);
                chars.next();
            }
            out.push(t);
        }
    }
    out
}

/// PlayFab's lobby filter: `key op value` clauses joined by `and`.
pub(super) fn parse_filter(s: &str) -> Vec<Clause> {
    let mut t = tokens(s);
    let mut out = Vec::new();
    let mut i = 0;
    while let (Some(op_tok), Some(raw)) = (t.get(i + 1), t.get(i + 2)) {
        let op = if op_tok.eq_ignore_ascii_case("eq") {
            CmpOp::Eq
        } else if op_tok.eq_ignore_ascii_case("ne") {
            CmpOp::Ne
        } else if op_tok.eq_ignore_ascii_case("gt") {
            CmpOp::Gt
        } else if op_tok.eq_ignore_ascii_case("ge") {
            CmpOp::Ge
        } else if op_tok.eq_ignore_ascii_case("lt") {
            CmpOp::Lt
        } else if op_tok.eq_ignore_ascii_case("le") {
            CmpOp::Le
        } else {
            i += 1;
            continue;
        };
        let value = match raw.strip_prefix('\'') {
            Some(text) => Operand::Text(text.to_string()),
            None => match raw.parse::<f64>() {
                Ok(n) => Operand::Num(n),
                Err(_) => Operand::Text(raw.to_ascii_lowercase()),
            },
        };
        let key = t.get_mut(i).map(std::mem::take).unwrap_or_default();
        out.push(Clause { key, op, value });
        i += 3;
        if t.get(i).is_some_and(|w| w.eq_ignore_ascii_case("and")) {
            i += 1;
        }
    }
    out
}

pub(super) fn parse_sort(s: &str) -> Vec<SortKey> {
    s.split(',')
        .filter_map(|part| {
            let part = part.trim();
            if let Some(after) = part.strip_prefix("distance{")
                && let Some((inner, rest)) = after.split_once('}')
            {
                let (k, v) = inner.split_once('=')?;
                let descending = rest
                    .split_whitespace()
                    .next()
                    .is_some_and(|w| w.eq_ignore_ascii_case("desc"));
                return Some(SortKey {
                    key: k.trim().to_string(),
                    near: v.trim().parse().ok(),
                    descending,
                });
            }
            let mut words = part.split_whitespace();
            let first = words.next()?;
            let descending = words.next().is_some_and(|w| w.eq_ignore_ascii_case("desc"));
            Some(SortKey {
                key: first.to_string(),
                near: None,
                descending,
            })
        })
        .collect()
}

/// A search key's value in a lobby, as `me` sees it.
pub(super) fn search_value<'a>(
    l: &'a Lobby,
    me: PeerId,
    key: &str,
) -> Option<std::borrow::Cow<'a, str>> {
    use std::borrow::Cow;
    if key.eq_ignore_ascii_case("lobby/membercount") {
        Some(Cow::Owned(l.members.len().to_string()))
    } else if key.eq_ignore_ascii_case("lobby/membercountremaining") {
        Some(Cow::Owned(l.open_slots().to_string()))
    } else if key.eq_ignore_ascii_case("lobby/ammember") {
        Some(Cow::Borrowed(if l.member(me).is_some() {
            "true"
        } else {
            "false"
        }))
    } else if key.eq_ignore_ascii_case("lobby/amowner") {
        Some(Cow::Borrowed(if l.owner == me { "true" } else { "false" }))
    } else if key.eq_ignore_ascii_case("lobby/membershiplock") {
        Some(Cow::Borrowed(if num_attr(l, "lock") == 1 {
            "Locked"
        } else {
            "Unlocked"
        }))
    } else {
        let attr = l
            .attrs
            .iter()
            .find(|a| a.key.strip_prefix("s:") == Some(key))?;
        Some(Cow::Owned(attr.value.text()))
    }
}

pub(super) fn clause_holds(l: &Lobby, me: PeerId, c: &Clause) -> bool {
    use std::cmp::Ordering;
    let Some(have) = search_value(l, me, &c.key) else {
        return c.op == CmpOp::Ne;
    };
    let ord = match &c.value {
        Operand::Num(n) => match have.parse::<f64>() {
            Ok(h) => h.partial_cmp(n),
            Err(_) => return c.op == CmpOp::Ne,
        },
        Operand::Text(t) if have == "true" || have == "false" => {
            Some(have.bytes().cmp(t.bytes().map(|b| b.to_ascii_lowercase())))
        }
        Operand::Text(t) => Some(have.as_ref().cmp(t.as_str())),
    };
    let Some(ord) = ord else {
        return c.op == CmpOp::Ne;
    };
    match c.op {
        CmpOp::Eq => ord == Ordering::Equal,
        CmpOp::Ne => ord != Ordering::Equal,
        CmpOp::Gt => ord == Ordering::Greater,
        CmpOp::Ge => ord != Ordering::Less,
        CmpOp::Lt => ord == Ordering::Less,
        CmpOp::Le => ord != Ordering::Greater,
    }
}

#[derive(Clone)]
struct RankKey {
    tier: u8,
    num: f64,
    text: String,
    descending: bool,
}

impl PartialEq for RankKey {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == std::cmp::Ordering::Equal
    }
}

impl Eq for RankKey {}

impl PartialOrd for RankKey {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for RankKey {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        let ord = self
            .tier
            .cmp(&other.tier)
            .then(self.num.total_cmp(&other.num))
            .then_with(|| self.text.cmp(&other.text));
        if self.descending { ord.reverse() } else { ord }
    }
}

fn lobby_rank_key(l: &Lobby, me: PeerId, k: &SortKey) -> RankKey {
    // A total order, or sorting may panic on a peer's values: missing first, then
    // numbers (by value, or by distance from `near`), then text.
    let (tier, num, text) = match search_value(l, me, &k.key) {
        None => (0u8, 0.0f64, String::new()),
        Some(t) => match t.parse::<f64>() {
            Ok(x) => (1, k.near.map_or(x, |n| (x - n).abs()), String::new()),
            Err(_) => (2, 0.0, t.into_owned()),
        },
    };
    RankKey {
        tier,
        num,
        text,
        descending: k.descending,
    }
}

pub(super) fn sort_lobbies(lobbies: &mut [Lobby], me: PeerId, keys: &[SortKey]) {
    if keys.is_empty() || lobbies.len() < 2 {
        return;
    }
    if let Some((k, rest)) = keys.split_first()
        && rest.is_empty()
    {
        lobbies.sort_by_cached_key(|l| lobby_rank_key(l, me, k));
        return;
    }
    lobbies.sort_by_cached_key(|l| {
        keys.iter()
            .map(|k| lobby_rank_key(l, me, k))
            .collect::<Vec<_>>()
    });
}

/// A lobby as PlayFab's REST `FindLobbies` lists it (playfab/api.rs).
pub(crate) type MemberEntry = (String, String, Vec<(String, String)>);

pub(crate) struct Summary {
    pub id: String,
    pub connection: String,
    pub owner: Option<(String, String)>,
    pub max_members: u32,
    pub members: u32,
    pub access: u32,
    pub migration: u32,
    pub locked: bool,
    pub search: Vec<(String, String)>,
    /// Lobby data and members (entity, type, member data), for `GetLobby`.
    pub props: Vec<(String, String)>,
    pub member_list: Vec<MemberEntry>,
}

pub(super) fn texts(v: &[(CString, CString)]) -> Vec<(String, String)> {
    v.iter()
        .map(|(k, v)| {
            (
                k.to_string_lossy().into_owned(),
                v.to_string_lossy().into_owned(),
            )
        })
        .collect()
}

pub(super) fn summary(l: &Lobby) -> Summary {
    let view = View::of(l);
    Summary {
        id: l.id.clone(),
        connection: format!("{CONNECT_PREFIX}{}", l.id),
        owner: view.owner.clone(),
        max_members: l.max_members,
        members: l.members.len() as u32,
        access: view.access,
        migration: view.migration,
        locked: view.lock == 1,
        search: texts(&view.search),
        props: texts(&view.props),
        member_list: view
            .members
            .iter()
            .map(|m| (m.entity.clone(), m.ty.clone(), texts(&m.props)))
            .collect(),
    }
}

/// The REST API's `GetLobby`: a lobby this copy is in, or None.
pub(crate) fn rest_lobby(id: &str) -> Option<Summary> {
    net::lan()?
        .lobby(id)
        .filter(|l| l.namespace == NS)
        .map(|l| summary(&l))
}

/// Lobbies found on the LAN, filtered, sorted and cut to `count` the way
/// `PFMultiplayerFindLobbies` does, for the REST API's `FindLobbies`.
pub(crate) fn summaries(
    results: Vec<Lobby>,
    me: PeerId,
    filter: &str,
    sort: &str,
    count: usize,
) -> Vec<Summary> {
    let filter = parse_filter(filter);
    let mut lobbies: Vec<Lobby> = results
        .into_iter()
        .filter(|l| filter.iter().all(|c| clause_holds(l, me, c)))
        .collect();
    sort_lobbies(&mut lobbies, me, &parse_sort(sort));
    lobbies.truncate(count);
    lobbies.iter().map(summary).collect()
}

/// Search results and everything they point into.
pub(super) struct Found {
    pub(super) _text: Strings,
    pub(super) _arrays: Vec<Vec<usize>>,
    pub(super) _friends: Vec<Vec<EntityKey>>,
    pub(super) _results: Vec<SearchResult>,
}

pub(super) fn on_search_done(s: &mut State, lan: &Lan, id: u64, results: Vec<Lobby>) {
    let Some(search) = s.searches.remove(&id) else {
        return;
    };
    let me = lan.me();
    let mut lobbies: Vec<Lobby> = results
        .into_iter()
        .filter(|l| search.filter.iter().all(|c| clause_holds(l, me, c)))
        .collect();
    sort_lobbies(&mut lobbies, me, &search.sort);
    lobbies.truncate(search.count);
    let mut text = Strings::default();
    let mut arrays = Vec::new();
    let mut friends_all = Vec::new();
    let mut out = Vec::new();
    for l in &lobbies {
        let view = View::of(l);
        let mut keys = Vec::with_capacity(view.search.len());
        let mut vals = Vec::with_capacity(view.search.len());
        for (k, v) in view.search {
            keys.push(text.add_cstring(k));
            vals.push(text.add_cstring(v));
        }
        let friends: Vec<EntityKey> = if search.friends {
            view.members
                .iter()
                .filter(|m| m.peer != me)
                .map(|m| key(&m.entity, &m.ty))
                .collect()
        } else {
            Vec::new()
        };
        out.push(SearchResult {
            lobby_id: text.add(&l.id),
            connection: text.add(&format!("{CONNECT_PREFIX}{}", l.id)),
            owner: view
                .owner
                .as_ref()
                .map_or(0, |(e, t)| key_ref(e, t) as *const EntityKey as usize),
            max_members: l.max_members,
            members: l.members.len() as u32,
            search_count: keys.len() as u32,
            search_keys: ptr_of(&keys),
            search_values: ptr_of(&vals),
            friend_count: friends.len() as u32,
            friends: ptr_of(&friends),
            lock: view.lock,
        });
        arrays.push(keys);
        arrays.push(vals);
        friends_all.push(friends);
    }
    log!("pfmp-lan search found {} lobbies", out.len());
    let c = FindCompleted {
        ty: FIND_LOBBIES_COMPLETED,
        result: S_OK,
        searcher: key(&search.entity.0, &search.entity.1),
        ctx: search.ctx,
        count: out.len() as u32,
        results: ptr_of(&out),
    };
    s.lobby_changes.push(
        c,
        vec![Box::new(Found {
            _text: text,
            _arrays: arrays,
            _friends: friends_all,
            _results: out,
        })],
    );
}

// ---- matchmaking ----

const MAX_WATCHERS: usize = 64;
static ACTIVE_WATCHERS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

struct WatcherGuard;

impl Drop for WatcherGuard {
    fn drop(&mut self) {
        ACTIVE_WATCHERS.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

/// Spawns a matchmaking ticket watcher thread if under `MAX_WATCHERS`.
pub(super) fn spawn_watcher(f: impl FnOnce() + Send + 'static) -> bool {
    let acquired = ACTIVE_WATCHERS
        .try_update(
            std::sync::atomic::Ordering::AcqRel,
            std::sync::atomic::Ordering::Acquire,
            |n| (n < MAX_WATCHERS).then_some(n + 1),
        )
        .is_ok();
    if !acquired {
        log!("playfab: too many active ticket watcher threads ({MAX_WATCHERS})");
        return false;
    }
    let guard = WatcherGuard;
    std::thread::spawn(move || {
        let _guard = guard;
        f();
    });
    true
}

/// Polls a ticket on its own thread (a poll waits on a LAN search).
pub(super) fn watch_ticket(h: usize, id: String) {
    spawn_watcher(move || {
        loop {
            std::thread::sleep(Duration::from_millis(750));
            let active = crate::playfab::common::lock_sdk(&STATE, "playfab.mp.state")
                .tickets
                .get(&h)
                .is_some_and(|t| !t.done && t.outcome.is_none());
            if !active {
                return;
            }
            let poll = api::poll_ticket(&id).unwrap_or(Poll::Ended("Lost"));
            if matches!(poll, Poll::Waiting) {
                continue;
            }
            if let Some(t) = crate::playfab::common::lock_sdk(&STATE, "playfab.mp.state")
                .tickets
                .get_mut(&h)
                && t.outcome.is_none()
            {
                t.outcome = Some(poll);
            }
            return;
        }
    });
}

pub(super) fn match_mem(match_id: &str, members: &[(String, String)]) -> Box<MatchMem> {
    let mut text = Strings::default();
    let creator = members.first().map_or("", |(e, _)| e.as_str());
    let mm: Vec<MatchMember> = members
        .iter()
        .map(|(e, data)| MatchMember {
            entity: key(e, ENTITY_TYPE),
            team: text.add(""),
            attributes: text.add(data),
        })
        .collect();
    let regions = vec![text.add("LAN")];
    let details = MatchDetails {
        match_id: text.add(match_id),
        members: ptr_of(&mm),
        member_count: mm.len() as u32,
        regions: ptr_of(&regions),
        region_count: regions.len() as u32,
        arrangement: text.add(&format!("{ARRANGED_PREFIX}{creator}-{match_id}")),
        server: 0,
    };
    Box::new(MatchMem {
        _strings: text,
        _members: mm,
        _regions: regions,
        details,
    })
}

pub(super) fn pump_tickets(s: &mut State) {
    let ticket_changes = &mut s.ticket_changes;
    for (&h, t) in s.tickets.iter_mut() {
        if t.done {
            continue;
        }
        if t.status == TICKET_CREATING {
            t.status = TICKET_WAITING;
            ticket_changes.push(
                TicketChanged {
                    ty: TICKET_STATUS_CHANGED,
                    ticket: h,
                },
                Vec::new(),
            );
            continue;
        }
        let Some(outcome) = t.outcome.take() else {
            continue;
        };
        let result = match &outcome {
            Poll::Matched(match_id, members) => {
                log!(
                    "pfmp-lan ticket {} matched: {match_id} ({} members)",
                    t.id,
                    members.len()
                );
                t.details = Some(match_mem(match_id, members));
                t.status = TICKET_MATCHED;
                S_OK
            }
            Poll::Ended(reason) => {
                log!("pfmp-lan ticket {} ended: {reason}", t.id);
                if *reason == "Requested" {
                    t.status = TICKET_CANCELED;
                    E_ABORT
                } else {
                    t.status = TICKET_FAILED;
                    E_TIMEOUT
                }
            }
            // `watch_ticket` should never store `Poll::Waiting` as an outcome; ignore it
            // rather than unwinding an injected game thread if it ever appears.
            Poll::Waiting => {
                log!(
                    "pfmp-lan ticket {} saw unexpected Poll::Waiting outcome",
                    t.id
                );
                continue;
            }
        };
        t.done = true;
        let ctx = t.ctx;
        ticket_changes.push(
            TicketChanged {
                ty: TICKET_STATUS_CHANGED,
                ticket: h,
            },
            Vec::new(),
        );
        ticket_changes.push(
            TicketCompleted {
                ty: TICKET_COMPLETED,
                result,
                ticket: h,
                ctx,
            },
            Vec::new(),
        );
    }
}

#[cfg(test)]
mod nan_tests {
    use super::*;

    #[test]
    fn clause_holds_treats_nan_as_not_equal() {
        let mut lobby = Lobby::new(NS);
        lobby.attrs.push(peerparty_core::Attr {
            key: "s:score".into(),
            value: peerparty_core::Value::Str("NaN".into()),
            public: true,
        });
        let me = PeerId([0; 16]);
        for (op, expect) in [
            (CmpOp::Eq, false),
            (CmpOp::Ne, true),
            (CmpOp::Gt, false),
            (CmpOp::Ge, false),
            (CmpOp::Lt, false),
            (CmpOp::Le, false),
        ] {
            let c = Clause {
                key: "score".into(),
                op,
                value: Operand::Num(1.0),
            };
            assert_eq!(clause_holds(&lobby, me, &c), expect, "op={op:?}");
        }
    }

    fn lobby_with(id: &str, attrs: &[(&str, &str)]) -> Lobby {
        let mut l = Lobby::new(NS);
        l.id = id.to_string();
        for (k, v) in attrs {
            l.attrs.push(peerparty_core::Attr {
                key: format!("s:{k}"),
                value: peerparty_core::Value::Str((*v).to_string()),
                public: true,
            });
        }
        l
    }

    fn sort_lobbies_ref(lobbies: &mut [Lobby], me: PeerId, keys: &[SortKey]) {
        lobbies.sort_by(|a, b| {
            for k in keys {
                let rank = |v: Option<String>| match v {
                    None => (0u8, 0.0f64, String::new()),
                    Some(t) => match t.parse::<f64>() {
                        Ok(x) => (1, k.near.map_or(x, |n| (x - n).abs()), String::new()),
                        Err(_) => (2, 0.0, t),
                    },
                };
                let (ra, rb) = (
                    rank(search_value(a, me, &k.key).map(std::borrow::Cow::into_owned)),
                    rank(search_value(b, me, &k.key).map(std::borrow::Cow::into_owned)),
                );
                let ord =
                    ra.0.cmp(&rb.0)
                        .then(ra.1.total_cmp(&rb.1))
                        .then_with(|| ra.2.cmp(&rb.2));
                let ord = if k.descending { ord.reverse() } else { ord };
                if ord != std::cmp::Ordering::Equal {
                    return ord;
                }
            }
            std::cmp::Ordering::Equal
        });
    }

    fn lobby_ids(lobbies: &[Lobby]) -> Vec<&str> {
        lobbies.iter().map(|l| l.id.as_str()).collect()
    }

    #[test]
    fn sort_lobbies_matches_reference_for_mixed_types_ties_and_direction() {
        let me = PeerId([0; 16]);
        let base = vec![
            lobby_with("text-b", &[("score", "bravo")]),
            lobby_with("num-10", &[("score", "10")]),
            lobby_with("missing-1", &[]),
            lobby_with("num-2a", &[("score", "2")]),
            lobby_with("text-a", &[("score", "alpha")]),
            lobby_with("num-2b", &[("score", "2")]),
            lobby_with("missing-2", &[]),
            lobby_with("num-neg", &[("score", "-5")]),
        ];

        for desc in [false, true] {
            let keys = [SortKey {
                key: "score".to_string(),
                near: None,
                descending: desc,
            }];
            let mut got = base.clone();
            let mut want = base.clone();
            sort_lobbies(&mut got, me, &keys);
            sort_lobbies_ref(&mut want, me, &keys);
            assert_eq!(lobby_ids(&got), lobby_ids(&want), "desc={desc}");
        }

        // Ascending: missing (stable) -> numbers (-5, 2a, 2b, 10) -> text (alpha, bravo).
        let mut asc = base;
        sort_lobbies(
            &mut asc,
            me,
            &[SortKey {
                key: "score".to_string(),
                near: None,
                descending: false,
            }],
        );
        assert_eq!(
            lobby_ids(&asc),
            vec![
                "missing-1",
                "missing-2",
                "num-neg",
                "num-2a",
                "num-2b",
                "num-10",
                "text-a",
                "text-b",
            ]
        );
    }

    #[test]
    fn sort_lobbies_matches_reference_for_multi_key_and_distance() {
        let me = PeerId([0; 16]);
        let base = vec![
            lobby_with("a", &[("tier", "1"), ("skill", "1500")]),
            lobby_with("b", &[("tier", "2"), ("skill", "1000")]),
            lobby_with("c", &[("tier", "1"), ("skill", "1050")]),
            lobby_with("d", &[("tier", "1"), ("skill", "900")]),
            lobby_with("e", &[("tier", "2")]),
            lobby_with("f", &[("skill", "1000")]),
        ];
        let keys = [
            SortKey {
                key: "tier".to_string(),
                near: None,
                descending: true,
            },
            SortKey {
                key: "skill".to_string(),
                near: Some(1000.0),
                descending: false,
            },
        ];
        let mut got = base.clone();
        let mut want = base;
        sort_lobbies(&mut got, me, &keys);
        sort_lobbies_ref(&mut want, me, &keys);
        assert_eq!(lobby_ids(&got), lobby_ids(&want));
    }

    #[test]
    fn parse_filter_handles_case_insensitive_ops() {
        let clauses = parse_filter("string_key1 EQ 'AbC' AND number_key1 GE 5 and flag ne True");
        assert_eq!(clauses.len(), 3);
        assert_eq!(clauses[0].op, CmpOp::Eq);
        assert_eq!(clauses[1].op, CmpOp::Ge);
        assert_eq!(clauses[2].op, CmpOp::Ne);
        assert!(matches!(&clauses[0].value, Operand::Text(s) if s == "AbC"));
        assert!(matches!(&clauses[2].value, Operand::Text(s) if s == "true"));
    }

    #[test]
    fn search_value_and_clause_holds_zero_alloc_paths() {
        use std::borrow::Cow;
        let me = PeerId([1; 16]);
        let other = PeerId([2; 16]);
        let mut l = lobby_with("l1", &[("string_key1", "alpha")]);
        l.owner = other;
        assert!(matches!(
            search_value(&l, me, "Lobby/AmOwner"),
            Some(Cow::Borrowed("false"))
        ));
        assert!(matches!(
            search_value(&l, other, "LOBBY/AMOWNER"),
            Some(Cow::Borrowed("true"))
        ));
        assert!(matches!(
            search_value(&l, me, "lobby/membershiplock"),
            Some(Cow::Borrowed("Unlocked"))
        ));
        assert_eq!(
            search_value(&l, me, "string_key1").as_deref(),
            Some("alpha")
        );
        assert_eq!(search_value(&l, me, "missing"), None);

        let eq_true = Clause {
            key: "lobby/amowner".to_string(),
            op: CmpOp::Eq,
            value: Operand::Text("TRUE".to_string()),
        };
        assert!(clause_holds(&l, other, &eq_true));
        assert!(!clause_holds(&l, me, &eq_true));
    }
}
