//! Leaderboard and player/global statistics operations for the brainCloud LAN stand-in.

use std::collections::HashSet;

use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::json::Json;

use super::super::auth::{
    REASON_BAD_REQUEST, REASON_NOT_FOUND, err_response, local_player_name, local_profile_id,
    now_ms, ok_response, truncate_utf8,
};
use super::{
    MAX_LEADERBOARDS, MAX_SCORES_PER_LB, MAX_STATS, ScoreEntry, StorageState, lock_loaded,
    persist_snapshot, serialize_state, state,
};

pub(super) fn handle_leaderboard(op: &str, data: &Json) -> Json {
    let pname = local_player_name();
    let mut pending: Option<(u64, String, StorageState)> = None;
    let resp = {
        let mut st = lock_loaded();

        match op {
            "POST_SCORE_TO_LEADERBOARD"
            | "POST_SCORE_TO_DYNAMIC_LEADERBOARD"
            | "POST_SCORE_TO_DYNAMIC_LEADERBOARD_UTC"
            | "POST_SCORE_TO_GROUP_LEADERBOARD" => {
                let lb_id = truncate_utf8(data.get_str("leaderboardId").unwrap_or("default"), 128)
                    .to_string();
                let score = data.get("score").as_i64().unwrap_or(0);
                let extra = data.get("data").clone();
                let pid = local_profile_id();
                let now = now_ms();

                if st.leaderboards.len() >= MAX_LEADERBOARDS
                    && !st.leaderboards.contains_key(&lb_id)
                {
                    err_response(400, REASON_BAD_REQUEST, "leaderboard limit reached")
                } else {
                    let prev = st.clone();
                    let board = st.leaderboards.entry(lb_id).or_default();
                    if let Some(existing) = board.iter_mut().find(|e| e.player_id == pid) {
                        existing.score = score;
                        existing.name = pname;
                        existing.data = extra;
                        existing.updated_at = now;
                    } else if board.len() < MAX_SCORES_PER_LB {
                        board.push(ScoreEntry {
                            player_id: pid,
                            name: pname,
                            score,
                            data: extra,
                            created_at: now,
                            updated_at: now,
                        });
                    }
                    board.sort_by_key(|a| std::cmp::Reverse(a.score));
                    st.rev = st.rev.saturating_add(1);
                    pending = Some((st.rev, serialize_state(&st), prev));
                    ok_response(Json::obj(vec![]))
                }
            }
            "GET_GLOBAL_LEADERBOARD_PAGE"
            | "GET_GLOBAL_LEADERBOARD_VIEW"
            | "GET_SOCIAL_LEADERBOARD"
            | "GET_SOCIAL_LEADERBOARD_BY_VERSION"
            | "GET_GROUP_SOCIAL_LEADERBOARD"
            | "GET_PLAYERS_SOCIAL_LEADERBOARD" => {
                let lb_id = data.get_str("leaderboardId").unwrap_or("default");
                let entries: &[ScoreEntry] = st.leaderboards.get(lb_id).map_or(&[], Vec::as_slice);
                let list: Vec<Json> = entries
                    .iter()
                    .enumerate()
                    .map(|(i, e)| {
                        Json::obj(vec![
                            ("playerId", Json::str(&e.player_id)),
                            ("name", Json::str(&e.name)),
                            ("score", Json::int(e.score)),
                            ("rank", Json::int((i + 1) as i64)),
                            ("data", e.data.clone()),
                            ("createdAt", Json::int(e.created_at)),
                            ("updatedAt", Json::int(e.updated_at)),
                        ])
                    })
                    .collect();
                ok_response(Json::obj(vec![
                    ("leaderboard", Json::Arr(list.clone())),
                    ("social_leaderboard", Json::Arr(list)),
                    ("server_time", Json::int(now_ms())),
                    ("timeBeforeReset", Json::int(86_400_000)),
                    ("moreBefore", Json::Bool(false)),
                    ("moreAfter", Json::Bool(false)),
                ]))
            }
            "GET_PLAYER_SCORE" => {
                let lb_id = data.get_str("leaderboardId").unwrap_or("default");
                let pid = local_profile_id();
                let score_json = st
                    .leaderboards
                    .get(lb_id)
                    .and_then(|b| b.iter().find(|e| e.player_id == pid))
                    .map(|e| {
                        Json::obj(vec![
                            ("leaderboardId", Json::str(lb_id)),
                            ("score", Json::int(e.score)),
                            ("data", e.data.clone()),
                            ("createdAt", Json::int(e.created_at)),
                            ("updatedAt", Json::int(e.updated_at)),
                        ])
                    })
                    .unwrap_or(Json::Null);
                ok_response(Json::obj(vec![("score", score_json)]))
            }
            "GET_PLAYER_SCORES_FROM_LEADERBOARDS" => {
                let pid = local_profile_id();
                let mut scores = Vec::new();
                for item in data
                    .get("leaderboardIds")
                    .as_arr()
                    .iter()
                    .take(MAX_LEADERBOARDS)
                {
                    if let Some(lb_id) = item.as_str()
                        && let Some(board) = st.leaderboards.get(lb_id)
                        && let Some(e) = board.iter().find(|e| e.player_id == pid)
                    {
                        scores.push(Json::obj(vec![
                            ("leaderboardId", Json::str(lb_id)),
                            ("score", Json::int(e.score)),
                            ("data", e.data.clone()),
                        ]));
                    }
                }
                ok_response(Json::obj(vec![("scores", Json::Arr(scores))]))
            }
            "LIST_ALL_LEADERBOARDS" => {
                let list: Vec<Json> = st
                    .leaderboards
                    .keys()
                    .map(|k| Json::obj(vec![("leaderboardId", Json::str(k))]))
                    .collect();
                ok_response(Json::obj(vec![("leaderboardList", Json::Arr(list))]))
            }
            "REMOVE_PLAYER_SCORE" => {
                let lb_id = data.get_str("leaderboardId").unwrap_or("default");
                let pid = local_profile_id();
                if st
                    .leaderboards
                    .get(lb_id)
                    .is_some_and(|b| b.iter().any(|e| e.player_id == pid))
                {
                    let prev = st.clone();
                    if let Some(board) = st.leaderboards.get_mut(lb_id) {
                        board.retain(|e| e.player_id != pid);
                    }
                    st.rev = st.rev.saturating_add(1);
                    pending = Some((st.rev, serialize_state(&st), prev));
                }
                ok_response(Json::obj(vec![]))
            }
            _ => err_response(404, REASON_NOT_FOUND, "unsupported leaderboard operation"),
        }
    };
    if let Some((my_rev, s, prev)) = pending
        && let Err(e) = persist_snapshot(my_rev, s)
    {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "braincloud.storage");
        if st.rev == my_rev {
            *st = prev;
        }
        return err_response(500, REASON_BAD_REQUEST, &e.to_string());
    }
    resp
}

pub(super) fn handle_stats(op: &str, data: &Json, global: bool) -> Json {
    let mut pending: Option<(u64, String, StorageState)> = None;
    let resp = {
        let mut st = lock_loaded();

        match op {
            "READ" | "READ_SUBSET" | "READ_FOR_CATEGORY" => {
                let subset: HashSet<&str> = data
                    .get("statistics")
                    .as_arr()
                    .iter()
                    .take(MAX_STATS)
                    .filter_map(|v| v.as_str())
                    .collect();
                let map = if global {
                    &st.global_stats
                } else {
                    &st.player_stats
                };
                let pairs: Vec<(String, Json)> = map
                    .iter()
                    .filter(|(k, _)| subset.is_empty() || subset.contains(k.as_str()))
                    .map(|(k, v)| (k.clone(), Json::int(*v)))
                    .collect();
                ok_response(Json::obj(vec![("statistics", Json::Obj(pairs))]))
            }
            "UPDATE_INCREMENT" | "INCREMENT_USER_STATS" | "PROCESS_STATISTICS" => {
                let prev = st.clone();
                let map = if global {
                    &mut st.global_stats
                } else {
                    &mut st.player_stats
                };
                if let Json::Obj(entries) = data.get("statistics") {
                    for (k, v) in entries.iter().take(MAX_STATS) {
                        let key = truncate_utf8(k, 128);
                        if let Some(entry) = map.get_mut(key) {
                            if let Some(delta) = v.as_i64() {
                                *entry = entry.saturating_add(delta);
                            }
                            continue;
                        }
                        if map.len() >= MAX_STATS {
                            break;
                        }
                        if let Some(delta) = v.as_i64() {
                            map.insert(key.to_string(), delta);
                        }
                    }
                }
                let pairs: Vec<(String, Json)> = map
                    .iter()
                    .map(|(k, v)| (k.clone(), Json::int(*v)))
                    .collect();
                st.rev = st.rev.saturating_add(1);
                pending = Some((st.rev, serialize_state(&st), prev));
                ok_response(Json::obj(vec![
                    ("statistics", Json::Obj(pairs)),
                    ("rewards", Json::obj(vec![])),
                ]))
            }
            "RESET" => {
                let prev = st.clone();
                if global {
                    st.global_stats.clear();
                } else {
                    st.player_stats.clear();
                }
                st.rev = st.rev.saturating_add(1);
                pending = Some((st.rev, serialize_state(&st), prev));
                ok_response(Json::obj(vec![("statistics", Json::obj(vec![]))]))
            }
            "GET_NEXT_EXPERIENCE_LEVEL" | "READ_NEXT_XP_LEVEL" => ok_response(Json::obj(vec![
                ("xp_level", Json::int(1)),
                ("experiencePoints", Json::int(0)),
            ])),
            _ => err_response(404, REASON_NOT_FOUND, "unsupported statistics operation"),
        }
    };
    if let Some((my_rev, s, prev)) = pending
        && let Err(e) = persist_snapshot(my_rev, s)
    {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "braincloud.storage");
        if st.rev == my_rev {
            *st = prev;
        }
        return err_response(500, REASON_BAD_REQUEST, &e.to_string());
    }
    resp
}
