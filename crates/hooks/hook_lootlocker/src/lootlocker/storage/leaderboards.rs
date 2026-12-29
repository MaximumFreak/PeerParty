use super::*;

pub(super) fn ranked_board(board: &HashMap<String, LeaderboardScore>) -> Vec<&LeaderboardScore> {
    let mut rows: Vec<&LeaderboardScore> = board.values().collect();
    rows.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| a.member_id.cmp(&b.member_id))
    });
    rows
}

pub(super) fn member_rank(
    board: &HashMap<String, LeaderboardScore>,
    score: i64,
    member_id: &str,
) -> usize {
    1 + board
        .values()
        .filter(|r| r.score > score || (r.score == score && r.member_id.as_str() < member_id))
        .count()
}

fn score_item_json(rank: usize, row: &LeaderboardScore) -> Json {
    Json::obj(vec![
        ("member_id", Json::str(&row.member_id)),
        ("rank", Json::u64(rank as u64)),
        ("score", Json::int(row.score)),
        ("metadata", Json::str(&row.metadata)),
        (
            "player",
            Json::obj(vec![
                ("id", Json::u64(row.player_id)),
                ("public_uid", Json::str(&row.public_uid)),
                ("name", Json::str(&row.player_name)),
                ("ulid", Json::str(&row.player_ulid)),
            ]),
        ),
    ])
}

/// Handles `/game/leaderboards/{key}/*` (and `/game/v1/leaderboards/{key}/*`).
pub fn handle_leaderboards(
    method: &str,
    raw_path: &str,
    clean_path: &str,
    body: &str,
) -> (u16, String) {
    let rest = clean_path
        .strip_prefix("/game/v1/leaderboards/")
        .or_else(|| clean_path.strip_prefix("/game/leaderboards/"))
        .unwrap_or("");
    let parts: Vec<&str> = rest.split('/').filter(|s| !s.is_empty()).collect();
    let Some(raw_board) = parts.first().copied() else {
        return (404, error_json("missing leaderboard key"));
    };
    let board_key = clamp_key(raw_board);
    if board_key.is_empty() {
        return (400, error_json("invalid leaderboard key"));
    }

    let me = local_identity();

    match (method, parts.get(1).copied(), parts.get(2).copied()) {
        ("POST", Some("submit"), None) => {
            let Some(req) = Json::parse(body) else {
                return (400, error_json("invalid json payload"));
            };
            let Some(score) = req.get("score").as_i64() else {
                return (400, error_json("missing numeric score"));
            };
            let member_id = req
                .get_str("member_id")
                .map(clamp_key)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| me.player_id.to_string());
            let metadata = req
                .get_str("metadata")
                .unwrap_or("")
                .chars()
                .take(MAX_KEY_LEN)
                .collect::<String>();

            let make_entry = || LeaderboardScore {
                member_id: member_id.clone(),
                score,
                metadata: metadata.clone(),
                player_id: me.player_id,
                player_ulid: me.player_ulid.clone(),
                public_uid: me.public_uid.clone(),
                player_name: me.player_name.clone(),
            };
            // Hold `persist_lock` across mutation, disk write, and rollback (strict order:
            // `lootlocker.storage.persist` -> `lootlocker.storage`) while dropping `state()`
            // across disk I/O so readers never block on persistence. Note: `persist_lock()`
            // uses `.lock()` directly rather than `lock_ordered(SdkState)` because
            // `lock_order` rejects two nested `SdkState` guards on the same thread.
            let mut revs = persist_lock().lock();
            let (board_existed, prev, rev, doc, resp) = {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "lootlocker.storage");
                ensure_loaded(&mut st, &me.player_ulid);
                let (board_existed, prev, rank) =
                    if let Some(board) = st.leaderboards.get_mut(&board_key) {
                        let prev = if let Some(slot) = board.get_mut(&member_id) {
                            Some(std::mem::replace(slot, make_entry()))
                        } else {
                            if board.len() >= MAX_SCORES_PER_BOARD {
                                return (400, error_json("leaderboard entry limit reached"));
                            }
                            board.insert(member_id.clone(), make_entry());
                            None
                        };
                        let rank = member_rank(board, score, &member_id);
                        (true, prev, rank)
                    } else {
                        if st.leaderboards.len() >= MAX_LEADERBOARDS {
                            return (400, error_json("leaderboard limit reached"));
                        }
                        let mut board = HashMap::new();
                        board.insert(member_id.clone(), make_entry());
                        st.leaderboards.insert(board_key.clone(), board);
                        (false, None, 1)
                    };
                let resp = Json::obj(vec![
                    ("member_id", Json::str(&member_id)),
                    ("rank", Json::u64(rank as u64)),
                    ("score", Json::int(score)),
                    ("metadata", Json::str(&metadata)),
                ])
                .to_string();
                st.rev = st.rev.saturating_add(1);
                let rev = st.rev;
                let doc = serialize_store(&st);
                (board_existed, prev, rev, doc, resp)
            };
            if let Err(code) = persist_doc_rev_locked(&mut revs, &me.player_ulid, rev, &doc) {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "lootlocker.storage");
                if st.rev == rev
                    && st.loaded_for.as_deref() == Some(&me.player_ulid)
                    && let Some(b) = st.leaderboards.get_mut(&board_key)
                {
                    match prev {
                        Some(old) => {
                            b.insert(member_id, old);
                        }
                        None => {
                            b.remove(&member_id);
                        }
                    }
                    if !board_existed && b.is_empty() {
                        st.leaderboards.remove(&board_key);
                    }
                }
                return (code, error_json("failed to persist leaderboard score"));
            }
            (200, resp)
        }
        ("GET", Some("list"), None) => {
            let mut st = lock_ordered(state(), LockLevel::SdkState, "lootlocker.storage");
            ensure_loaded(&mut st, &me.player_ulid);
            let count = query_param(raw_path, "count")
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(10)
                .clamp(1, MAX_SCORES_PER_BOARD);
            let after = query_param(raw_path, "after")
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(0);
            let Some(board) = st.leaderboards.get(&board_key) else {
                return (
                    200,
                    Json::obj(vec![
                        ("pagination", super::super::social::pagination_json(0)),
                        ("items", Json::Arr(Vec::new())),
                    ])
                    .to_string(),
                );
            };
            let ranked = ranked_board(board);
            let total = ranked.len();
            let slice_start = after.min(total);
            let slice_end = slice_start.saturating_add(count).min(total);
            let items: Vec<Json> = ranked[slice_start..slice_end]
                .iter()
                .enumerate()
                .map(|(idx, row)| score_item_json(slice_start + idx + 1, row))
                .collect();
            let next_cursor = if slice_end < total {
                Json::u64(slice_end as u64)
            } else {
                Json::Null
            };
            let prev_cursor = if slice_start > 0 {
                Json::u64(slice_start.saturating_sub(count) as u64)
            } else {
                Json::Null
            };
            (
                200,
                Json::obj(vec![
                    (
                        "pagination",
                        super::super::social::pagination_cursors(
                            total as i64,
                            next_cursor,
                            prev_cursor,
                        ),
                    ),
                    ("items", Json::Arr(items)),
                ])
                .to_string(),
            )
        }
        ("GET", Some("member"), Some(member_id)) => {
            let member_key = clamp_key(&crate::util::http::url_decode(member_id));
            if member_key.is_empty() {
                return (400, error_json("invalid member id"));
            }
            let mut st = lock_ordered(state(), LockLevel::SdkState, "lootlocker.storage");
            ensure_loaded(&mut st, &me.player_ulid);
            let Some(board) = st.leaderboards.get(&board_key) else {
                return (404, error_json("member not found"));
            };
            let Some(row) = board.get(&member_key) else {
                return (404, error_json("member not found"));
            };
            let rank = member_rank(board, row.score, &row.member_id);
            (200, score_item_json(rank, row).to_string())
        }
        ("GET", Some("members"), None) => {
            let mut st = lock_ordered(state(), LockLevel::SdkState, "lootlocker.storage");
            ensure_loaded(&mut st, &me.player_ulid);
            let wanted = query_params_all(raw_path, "members");
            let members = st
                .leaderboards
                .get(&board_key)
                .map_or_else(Vec::new, |board| select_members(board, &wanted));
            (
                200,
                Json::obj(vec![("members", Json::Arr(members))]).to_string(),
            )
        }
        _ => (404, error_json("leaderboard endpoint not found")),
    }
}

pub(super) fn select_members(
    board: &HashMap<String, LeaderboardScore>,
    wanted: &[String],
) -> Vec<Json> {
    let ranked = ranked_board(board);
    if wanted.is_empty() {
        return ranked
            .iter()
            .enumerate()
            .map(|(idx, row)| score_item_json(idx + 1, row))
            .collect();
    }
    let want_set: std::collections::HashSet<&str> = wanted.iter().map(String::as_str).collect();
    let mut members = Vec::with_capacity(want_set.len());
    for (idx, row) in ranked.iter().enumerate() {
        if want_set.contains(row.member_id.as_str()) {
            members.push(score_item_json(idx + 1, row));
            if members.len() == want_set.len() {
                break;
            }
        }
    }
    members
}

fn progression_json(p: &ProgressionEntry) -> Json {
    Json::obj(vec![
        ("id", Json::str(format!("prog-{}", p.key))),
        ("progression_key", Json::str(&p.key)),
        ("progression_name", Json::str(&p.key)),
        ("points", Json::u64(p.points)),
        ("step", Json::u64(p.step)),
        ("previous_threshold", Json::u64(p.previous_threshold)),
        ("next_threshold", Json::u64(p.next_threshold)),
        ("awarded_tiers", Json::Arr(Vec::new())),
        ("updated_at", Json::str(now_iso())),
    ])
}

pub(super) fn progressions_list_json(st: &StoreState) -> (u16, String) {
    let mut entries: Vec<(&str, &ProgressionEntry)> = st
        .progressions
        .iter()
        .map(|(k, p)| (k.as_str(), p))
        .collect();
    entries.sort_unstable_by_key(|(k, _)| *k);
    let items: Vec<Json> = entries
        .into_iter()
        .map(|(_, p)| progression_json(p))
        .collect();
    let total = items.len() as i64;
    (
        200,
        Json::obj(vec![
            ("pagination", super::super::social::pagination_json(total)),
            ("items", Json::Arr(items)),
        ])
        .to_string(),
    )
}

/// Handles `/game/player/progressions*`, `/game/v1/player/progressions*`, and `/game/progressions`.
pub fn handle_progressions(method: &str, clean_path: &str, body: &str) -> (u16, String) {
    let me = local_identity();

    if clean_path == "/game/progressions" || clean_path == "/game/v1/progressions" {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "lootlocker.storage");
        ensure_loaded(&mut st, &me.player_ulid);
        return progressions_list_json(&st);
    }

    let tail = clean_path
        .strip_prefix("/game/v1/player/progressions")
        .or_else(|| clean_path.strip_prefix("/game/player/progressions"))
        .unwrap_or("");
    let parts: Vec<&str> = tail.split('/').filter(|s| !s.is_empty()).collect();

    match (
        method,
        parts.first().copied(),
        parts.get(1).copied(),
        parts.get(2).copied(),
    ) {
        ("GET", None, None, None) => {
            let mut st = lock_ordered(state(), LockLevel::SdkState, "lootlocker.storage");
            ensure_loaded(&mut st, &me.player_ulid);
            progressions_list_json(&st)
        }
        ("GET", Some(raw_key), None, None) => {
            let key = clamp_key(raw_key);
            let mut st = lock_ordered(state(), LockLevel::SdkState, "lootlocker.storage");
            ensure_loaded(&mut st, &me.player_ulid);
            match st.progressions.get(&key) {
                Some(p) => (200, progression_json(p).to_string()),
                None => (404, error_json("progression not found")),
            }
        }
        ("POST", Some(raw_key), Some("points"), None) => {
            let key = clamp_key(raw_key);
            let req = Json::parse(body).unwrap_or(Json::Null);
            let amount = req.get_u64("amount").unwrap_or(0);
            let mut revs = persist_lock().lock();
            let (prev, rev, doc, out) = {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "lootlocker.storage");
                ensure_loaded(&mut st, &me.player_ulid);
                let prev = st.progressions.get(&key).cloned();
                let out = if let Some(entry) = st.progressions.get_mut(&key) {
                    apply_progression_points(entry, amount)
                } else {
                    if st.progressions.len() >= MAX_PROGRESSIONS {
                        return (400, error_json("progression limit reached"));
                    }
                    let mut entry = ProgressionEntry {
                        key: key.clone(),
                        points: 0,
                        step: 1,
                        previous_threshold: 0,
                        next_threshold: PROGRESSION_STEP_SIZE,
                    };
                    let out = apply_progression_points(&mut entry, amount);
                    st.progressions.insert(key.clone(), entry);
                    out
                };
                st.rev = st.rev.saturating_add(1);
                let rev = st.rev;
                let doc = serialize_store(&st);
                (prev, rev, doc, out)
            };
            if let Err(code) = persist_doc_rev_locked(&mut revs, &me.player_ulid, rev, &doc) {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "lootlocker.storage");
                if st.rev == rev && st.loaded_for.as_deref() == Some(&me.player_ulid) {
                    match prev {
                        Some(old) => {
                            st.progressions.insert(key, old);
                        }
                        None => {
                            st.progressions.remove(&key);
                        }
                    }
                }
                return (code, error_json("failed to persist progression"));
            }
            (200, out)
        }
        ("POST", Some(raw_key), Some("points"), Some("subtract")) => {
            let key = clamp_key(raw_key);
            let req = Json::parse(body).unwrap_or(Json::Null);
            let amount = req.get_u64("amount").unwrap_or(0);
            let mut revs = persist_lock().lock();
            let (prev, rev, doc, out) = {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "lootlocker.storage");
                ensure_loaded(&mut st, &me.player_ulid);
                let prev = st.progressions.get(&key).cloned();
                let Some(entry) = st.progressions.get_mut(&key) else {
                    return (404, error_json("progression not found"));
                };
                // LootLocker rule: players cannot drop below their current step's previous_threshold.
                entry.points = entry
                    .points
                    .saturating_sub(amount)
                    .max(entry.previous_threshold);
                let out = progression_json(entry).to_string();
                st.rev = st.rev.saturating_add(1);
                let rev = st.rev;
                let doc = serialize_store(&st);
                (prev, rev, doc, out)
            };
            if let Err(code) = persist_doc_rev_locked(&mut revs, &me.player_ulid, rev, &doc) {
                if let Some(old) = prev {
                    let mut st = lock_ordered(state(), LockLevel::SdkState, "lootlocker.storage");
                    if st.rev == rev && st.loaded_for.as_deref() == Some(&me.player_ulid) {
                        st.progressions.insert(key, old);
                    }
                }
                return (code, error_json("failed to persist progression"));
            }
            (200, out)
        }
        ("DELETE", Some(raw_key), None, None) => {
            let key = clamp_key(raw_key);
            let mut revs = persist_lock().lock();
            let (prev, rev, doc) = {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "lootlocker.storage");
                ensure_loaded(&mut st, &me.player_ulid);
                let Some(prev) = st.progressions.remove(&key) else {
                    return (204, String::new());
                };
                st.rev = st.rev.saturating_add(1);
                let rev = st.rev;
                let doc = serialize_store(&st);
                (prev, rev, doc)
            };
            if let Err(code) = persist_doc_rev_locked(&mut revs, &me.player_ulid, rev, &doc) {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "lootlocker.storage");
                if st.rev == rev && st.loaded_for.as_deref() == Some(&me.player_ulid) {
                    st.progressions.insert(key, prev);
                }
                return (code, error_json("failed to persist progression"));
            }
            (204, String::new())
        }
        _ => (404, error_json("progression endpoint not found")),
    }
}

pub(super) fn apply_progression_points(entry: &mut ProgressionEntry, amount: u64) -> String {
    entry.points = entry.points.saturating_add(amount);
    let new_step = entry.points / PROGRESSION_STEP_SIZE + 1;
    if new_step > entry.step {
        entry.step = new_step;
        entry.previous_threshold = (new_step - 1).saturating_mul(PROGRESSION_STEP_SIZE);
        entry.next_threshold = new_step.saturating_mul(PROGRESSION_STEP_SIZE);
    }
    progression_json(entry).to_string()
}

/// Handles read-only `GET /game/v1/metadata/*`.
pub fn handle_metadata(method: &str) -> (u16, String) {
    if method != "GET" {
        return (405, error_json("method not allowed"));
    }
    (
        200,
        Json::obj(vec![
            ("entries", Json::Arr(Vec::new())),
            ("pagination", super::super::social::pagination_json(0)),
        ])
        .to_string(),
    )
}

/// Handles `POST /game/v1/triggers` (benign acknowledgement; never grants store assets).
pub fn handle_triggers(method: &str) -> (u16, String) {
    if method != "POST" {
        return (405, error_json("method not allowed"));
    }
    (
        200,
        Json::obj(vec![
            ("success", Json::Bool(true)),
            ("xp", Json::int(0)),
            ("level", Json::int(1)),
            ("granted_assets", Json::Arr(Vec::new())),
        ])
        .to_string(),
    )
}
