//! Local lobby representation, metadata transaction objects, and search query/filter
//! helpers for the Discord Game SDK layer.

use std::collections::{BTreeMap, HashMap};

use peerparty_core::{Attr, Lan, Lobby, Permission, Value};

use super::super::abi::{
    DISCORD_LOBBY_TYPE_PRIVATE, DISCORD_LOBBY_TYPE_PUBLIC, DISCORD_SEARCH_CAST_NUMBER,
    DISCORD_SEARCH_CMP_EQ, DISCORD_SEARCH_CMP_GE, DISCORD_SEARCH_CMP_GT, DISCORD_SEARCH_CMP_LE,
    DISCORD_SEARCH_CMP_LT, DISCORD_SEARCH_CMP_NE, DiscordLobby, DiscordLobbyId, DiscordUserId,
    IDiscordLobbyMemberTransaction, IDiscordLobbySearchQuery, IDiscordLobbyTransaction,
    LobbyCallback, ResultCallback,
};
use super::{
    HIDDEN_PREFIX, KEY_LOBBY_ID, KEY_LOBBY_LOCKED, KEY_LOBBY_SECRET, discord_lobby_id,
    discord_user_id, write_fixed_cstr,
};

// ---- Lobby representation & transactions ----

#[derive(Clone, Debug)]
pub struct LocalLobby {
    pub id: DiscordLobbyId,
    pub lan_id: String,
    pub r#type: i32,
    pub owner_id: DiscordUserId,
    pub secret: String,
    pub capacity: u32,
    pub locked: bool,
    pub metadata: BTreeMap<String, String>,
    pub members: Vec<DiscordUserId>,
    pub member_names: HashMap<DiscordUserId, String>,
    pub member_metadata: HashMap<DiscordUserId, BTreeMap<String, String>>,
    /// Whether this instance is currently connected to the lobby (vs discovered via search).
    pub connected: bool,
}

impl LocalLobby {
    pub fn to_c(&self) -> DiscordLobby {
        let mut out = DiscordLobby {
            id: self.id,
            r#type: self.r#type,
            owner_id: self.owner_id,
            capacity: self.capacity,
            locked: self.locked,
            ..Default::default()
        };
        write_fixed_cstr(&mut out.secret, &self.secret);
        out
    }

    pub fn activity_secret(&self) -> String {
        format!("{}:{}", self.id, self.secret)
    }

    pub fn from_lan_lobby(lobby: &Lobby, connected: bool, lan: Option<&Lan>) -> Self {
        let mut metadata = BTreeMap::new();
        let mut secret = String::new();
        let mut locked = false;
        let mut lid = discord_lobby_id(&lobby.id);
        for a in &lobby.attrs {
            if a.key == KEY_LOBBY_SECRET {
                if let Value::Str(s) = &a.value {
                    secret = s.clone();
                }
            } else if a.key == KEY_LOBBY_LOCKED {
                if let Value::Str(s) = &a.value {
                    locked = s == "1" || s.eq_ignore_ascii_case("true");
                }
            } else if a.key == KEY_LOBBY_ID {
                if let Value::Str(s) = &a.value
                    && let Ok(parsed) = s.parse::<i64>()
                    && parsed > 0
                {
                    lid = parsed;
                }
            } else if !a.key.starts_with(HIDDEN_PREFIX) {
                metadata.insert(a.key.clone(), a.value.text());
            }
        }
        let mut members = Vec::with_capacity(lobby.members.len());
        let mut member_names = HashMap::with_capacity(lobby.members.len());
        let mut member_metadata = HashMap::with_capacity(lobby.members.len());
        for m in &lobby.members {
            let uid = discord_user_id(m.id);
            members.push(uid);
            let name = lan
                .and_then(|l| {
                    if l.me() == m.id {
                        Some(l.name().to_string())
                    } else {
                        l.peer_name(m.id)
                    }
                })
                .unwrap_or_else(|| "Player".into());
            member_names.insert(uid, name);
            let mut mm = BTreeMap::new();
            for a in &m.attrs {
                if !a.key.starts_with(HIDDEN_PREFIX) {
                    mm.insert(a.key.clone(), a.value.text());
                }
            }
            member_metadata.insert(uid, mm);
        }
        let lobby_type = match lobby.permission {
            Permission::Public => DISCORD_LOBBY_TYPE_PUBLIC,
            _ => DISCORD_LOBBY_TYPE_PRIVATE,
        };
        Self {
            id: lid,
            lan_id: lobby.id.clone(),
            r#type: lobby_type,
            owner_id: discord_user_id(lobby.owner),
            secret,
            capacity: lobby.max_members,
            locked,
            metadata,
            members,
            member_names,
            member_metadata,
            connected,
        }
    }

    pub fn build_lan_attrs(&self) -> Vec<Attr> {
        let mut attrs = Vec::with_capacity(self.metadata.len() + 3);
        attrs.push(Attr {
            key: KEY_LOBBY_ID.into(),
            value: Value::Str(self.id.to_string()),
            public: true,
        });
        attrs.push(Attr {
            key: KEY_LOBBY_SECRET.into(),
            value: Value::Str(self.secret.clone()),
            public: true,
        });
        attrs.push(Attr {
            key: KEY_LOBBY_LOCKED.into(),
            value: Value::Str(if self.locked { "1" } else { "0" }.into()),
            public: true,
        });
        for (k, v) in &self.metadata {
            attrs.push(Attr {
                key: k.clone(),
                value: Value::Str(v.clone()),
                public: true,
            });
        }
        attrs
    }
}

pub fn parse_activity_secret(s: &str) -> Option<(DiscordLobbyId, &str)> {
    let (id_str, secret) = s.split_once(':')?;
    let id = id_str.parse::<i64>().ok()?;
    if id <= 0 || secret.is_empty() {
        return None;
    }
    Some((id, secret))
}

// ---- Heap-allocated Transaction & Search Query Objects ----

#[derive(Clone, Debug)]
pub enum MetaOp {
    Set(String, String),
    Delete(String),
}

#[repr(C)]
pub struct LobbyTransactionObj {
    pub vtable: IDiscordLobbyTransaction,
    pub lobby_type: Option<i32>,
    pub owner_id: Option<DiscordUserId>,
    pub capacity: Option<u32>,
    pub locked: Option<bool>,
    pub meta_ops: Vec<MetaOp>,
}

#[repr(C)]
pub struct LobbyMemberTransactionObj {
    pub vtable: IDiscordLobbyMemberTransaction,
    pub meta_ops: Vec<MetaOp>,
}

#[derive(Clone, Debug)]
pub struct SearchFilter {
    pub key: String,
    pub comparison: i32,
    pub cast: i32,
    pub value: String,
}

#[derive(Clone, Debug)]
pub struct SearchSort {
    pub key: String,
    pub cast: i32,
    pub target: String,
}

#[repr(C)]
pub struct LobbySearchQueryObj {
    pub vtable: IDiscordLobbySearchQuery,
    pub filters: Vec<SearchFilter>,
    pub sort: Option<SearchSort>,
    pub limit: Option<u32>,
    pub distance: i32,
}

fn numeric_eq(a: f64, b: f64) -> bool {
    if !a.is_finite() || !b.is_finite() {
        return a == b;
    }
    let tol = f64::EPSILON * a.abs().max(b.abs()).max(1.0);
    (a - b).abs() <= tol
}

fn compare_with<T: PartialOrd>(cmp: i32, a: T, b: T, eq: impl FnOnce(&T, &T) -> bool) -> bool {
    match cmp {
        DISCORD_SEARCH_CMP_LE => a <= b,
        DISCORD_SEARCH_CMP_LT => a < b,
        DISCORD_SEARCH_CMP_EQ => eq(&a, &b),
        DISCORD_SEARCH_CMP_GT => a > b,
        DISCORD_SEARCH_CMP_GE => a >= b,
        DISCORD_SEARCH_CMP_NE => !eq(&a, &b),
        _ => false,
    }
}

pub fn lobby_matches_filters(lobby: &LocalLobby, filters: &[SearchFilter]) -> bool {
    if lobby.r#type != DISCORD_LOBBY_TYPE_PUBLIC || lobby.locked {
        return false;
    }
    for f in filters {
        let Some(actual) = lobby.metadata.get(&f.key) else {
            return false;
        };
        let ok = if f.cast == DISCORD_SEARCH_CAST_NUMBER {
            if let (Ok(ai), Ok(bi)) = (actual.parse::<i64>(), f.value.parse::<i64>()) {
                compare_with(f.comparison, ai, bi, |x, y| x == y)
            } else {
                let (Ok(a), Ok(b)) = (actual.parse::<f64>(), f.value.parse::<f64>()) else {
                    return false;
                };
                compare_with(f.comparison, a, b, |x, y| numeric_eq(*x, *y))
            }
        } else {
            compare_with(f.comparison, actual.as_str(), f.value.as_str(), |x, y| {
                x == y
            })
        };
        if !ok {
            return false;
        }
    }
    true
}

pub fn sort_search_results(results: &mut [LocalLobby], sort: Option<&SearchSort>) {
    let Some(sort) = sort else { return };
    if sort.cast == DISCORD_SEARCH_CAST_NUMBER {
        struct TotalF64(f64);
        impl PartialEq for TotalF64 {
            fn eq(&self, other: &Self) -> bool {
                self.0.total_cmp(&other.0).is_eq()
            }
        }
        impl Eq for TotalF64 {}
        impl PartialOrd for TotalF64 {
            fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
                Some(self.cmp(other))
            }
        }
        impl Ord for TotalF64 {
            fn cmp(&self, other: &Self) -> std::cmp::Ordering {
                self.0.total_cmp(&other.0)
            }
        }
        let target = sort.target.parse::<f64>().unwrap_or(0.0);
        results.sort_by_cached_key(|lobby| {
            TotalF64(
                lobby
                    .metadata
                    .get(&sort.key)
                    .and_then(|v| v.parse::<f64>().ok())
                    .map_or(f64::INFINITY, |v| (v - target).abs()),
            )
        });
    } else {
        results.sort_by(|a, b| {
            let va = a.metadata.get(&sort.key).map_or("", String::as_str);
            let vb = b.metadata.get(&sort.key).map_or("", String::as_str);
            va.cmp(vb)
        });
    }
}

// ---- Pending async operations ----

pub struct PendingJoin {
    pub discord_id: DiscordLobbyId,
    pub callback_data: usize,
    pub callback: LobbyCallback,
}

pub struct PendingSearch {
    pub filters: Vec<SearchFilter>,
    pub sort: Option<SearchSort>,
    pub limit: Option<u32>,
    pub callback_data: usize,
    pub callback: ResultCallback,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lobby_with(key: &str, value: &str) -> LocalLobby {
        let mut metadata = BTreeMap::new();
        metadata.insert(key.into(), value.into());
        LocalLobby {
            id: 1,
            lan_id: "l1".into(),
            r#type: DISCORD_LOBBY_TYPE_PUBLIC,
            owner_id: 1,
            secret: "s".into(),
            capacity: 4,
            locked: false,
            metadata,
            members: Vec::new(),
            member_names: HashMap::new(),
            member_metadata: HashMap::new(),
            connected: true,
        }
    }

    fn num_filter(key: &str, comparison: i32, value: &str) -> [SearchFilter; 1] {
        [SearchFilter {
            key: key.into(),
            comparison,
            cast: DISCORD_SEARCH_CAST_NUMBER,
            value: value.into(),
        }]
    }

    #[test]
    fn numeric_filters_compare_i64_exactly_and_scale_float_tolerance() {
        // Large i64 > 2^53 where f64 loses unit precision.
        let big = 9_007_199_254_740_993i64.to_string(); // 2^53 + 1
        let big_prev = 9_007_199_254_740_992i64.to_string(); // 2^53
        let lobby_big = lobby_with("score", &big);
        assert!(lobby_matches_filters(
            &lobby_big,
            &num_filter("score", DISCORD_SEARCH_CMP_EQ, &big)
        ));
        assert!(!lobby_matches_filters(
            &lobby_big,
            &num_filter("score", DISCORD_SEARCH_CMP_EQ, &big_prev)
        ));
        assert!(lobby_matches_filters(
            &lobby_big,
            &num_filter("score", DISCORD_SEARCH_CMP_NE, &big_prev)
        ));
        assert!(lobby_matches_filters(
            &lobby_big,
            &num_filter("score", DISCORD_SEARCH_CMP_GT, &big_prev)
        ));

        // Non-integer floats >= 2.0 use scaled tolerance.
        let lobby_flt = lobby_with("rating", "10.0");
        assert!(lobby_matches_filters(
            &lobby_flt,
            &num_filter("rating", DISCORD_SEARCH_CMP_EQ, "10.000000000000001")
        ));
        assert!(!lobby_matches_filters(
            &lobby_flt,
            &num_filter("rating", DISCORD_SEARCH_CMP_EQ, "10.001")
        ));
        assert!(lobby_matches_filters(
            &lobby_flt,
            &num_filter("rating", DISCORD_SEARCH_CMP_NE, "10.001")
        ));
    }

    #[test]
    fn sort_search_results_numeric_handles_ties_non_numeric_and_missing() {
        let make = |id: i64, val: Option<&str>| {
            let mut l = lobby_with("other", "x");
            l.id = id;
            if let Some(v) = val {
                l.metadata.insert("score".into(), v.into());
            }
            l
        };
        let mut results = vec![
            make(1, None),
            make(2, Some("not-a-number")),
            make(3, Some("15")),
            make(4, Some("12")),
            make(5, Some("8")),
            make(6, Some("10")),
        ];
        let sort = SearchSort {
            key: "score".into(),
            cast: DISCORD_SEARCH_CAST_NUMBER,
            target: "10".into(),
        };
        sort_search_results(&mut results, Some(&sort));
        let ids: Vec<i64> = results.iter().map(|l| l.id).collect();
        // Distances from 10: 6->0, 4->2, 5->2 (stable tie), 3->5, 1->inf, 2->inf (stable tie).
        assert_eq!(ids, vec![6, 4, 5, 3, 1, 2]);
    }
}
