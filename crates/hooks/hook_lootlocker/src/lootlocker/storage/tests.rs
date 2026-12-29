use super::*;

#[test]
fn player_files_persist_and_reload_from_disk() {
    let dir = std::env::temp_dir().join(format!("peerparty_ll_files_test_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let ulid = "01PP0000000000000000000001";

    let mut saved = StoreState {
        next_file_id: 2,
        ..StoreState::default()
    };
    let payload = b"save-slot-payload";
    write_file_blob(&dir, ulid, 1, payload).expect("write test blob");
    saved.files.insert(
        1,
        PlayerFileEntry {
            id: 1,
            name: "slot1.sav".to_string(),
            purpose: "save_game".to_string(),
            public: false,
            revision: 2,
            revision_id: "rev-1-2".to_string(),
            size: payload.len(),
            content_b64: base64(payload),
        },
    );
    persist_to_dir(&saved, &dir, ulid).expect("persist_to_dir succeeded");

    let mut loaded = StoreState {
        next_file_id: 1,
        ..StoreState::default()
    };
    load_from_dir(&mut loaded, &dir, ulid);

    assert_eq!(loaded.next_file_id, 2);
    let file = loaded.files.get(&1).expect("persisted file reloaded");
    assert_eq!(file.name, "slot1.sav");
    assert_eq!(file.purpose, "save_game");
    assert_eq!(file.revision, 2);
    assert_eq!(file.revision_id, "rev-1-2");
    assert_eq!(file.size, payload.len());
    assert_eq!(file.content_b64, base64(payload));

    remove_file_blob(&dir, ulid, 1);
    assert!(!file_blob_path(&dir, ulid, 1).exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn load_handles_huge_progression_step_without_overflow() {
    let dir = std::env::temp_dir().join(format!("peerparty_ll_prog_test_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::create_dir_all(&dir);
    let ulid = "01PP0000000000000000000002";
    let path = store_path_in(&dir, ulid);
    let json = format!(
        r#"{{"progressions":[{{"key":"xp","points":{},"step":{}}}]}}"#,
        u64::MAX,
        u64::MAX
    );
    std::fs::write(&path, json).expect("write test store");

    let mut loaded = StoreState::default();
    load_from_dir(&mut loaded, &dir, ulid);
    let prog = loaded.progressions.get("xp").expect("loaded progression");
    assert_eq!(prog.points, u64::MAX);
    assert_eq!(prog.next_threshold, u64::MAX);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn apply_kv_batch_rejects_oversized_entry_without_partial_mutation() {
    let mut st = StoreState::default();
    let big = "a".repeat(MAX_VALUE_BYTES + 1);
    let e1 = Json::obj(vec![("key", Json::str("k1")), ("value", Json::str("v1"))]);
    let e2 = Json::obj(vec![("key", Json::str("k2")), ("value", Json::str(&big))]);
    let err = apply_kv_batch(&mut st, &[&e1, &e2]).expect_err("oversized entry must fail");
    assert_eq!(err.0, 413);
    assert!(
        st.kv.is_empty(),
        "st.kv must remain untouched when a later entry fails validation"
    );
}

#[test]
fn apply_kv_batch_rolls_back_when_serialized_store_exceeds_limit() {
    let mut st = StoreState::default();
    let chunk = "b".repeat(MAX_VALUE_BYTES);
    let mut owned = Vec::new();
    let count = (MAX_STORE_FILE_BYTES / MAX_VALUE_BYTES) + 2;
    for i in 0..count {
        owned.push(Json::obj(vec![
            ("key", Json::str(format!("k{i}"))),
            ("value", Json::str(&chunk)),
        ]));
    }
    let refs: Vec<&Json> = owned.iter().collect();
    let err = apply_kv_batch(&mut st, &refs).expect_err("oversized doc must fail");
    assert_eq!(err.0, 413);
    assert!(
        st.kv.is_empty(),
        "st.kv must roll back completely when serialized store exceeds MAX_STORE_FILE_BYTES"
    );
}

#[test]
fn kv_payload_json_matches_reference_for_filter_and_unfiltered() {
    let mut st = StoreState::default();
    for (k, v, pub_flag, order) in [
        ("zeta", "v3", true, 3),
        ("alpha", "v1", false, 1),
        ("mid", "v2", true, 2),
    ] {
        st.kv.insert(
            k.to_string(),
            KvEntry {
                value: v.to_string(),
                is_public: pub_flag,
                order,
            },
        );
    }

    let expected_hit = Json::obj(vec![
        ("success", Json::Bool(true)),
        (
            "payload",
            Json::Arr(vec![Json::obj(vec![
                ("key", Json::str("mid")),
                ("value", Json::str("v2")),
                ("is_public", Json::Bool(true)),
                ("order", Json::int(2)),
            ])]),
        ),
    ])
    .to_string();
    assert_eq!(kv_payload_json(&st, Some("mid")), expected_hit);

    let expected_miss = Json::obj(vec![
        ("success", Json::Bool(true)),
        ("payload", Json::Arr(Vec::new())),
    ])
    .to_string();
    assert_eq!(kv_payload_json(&st, Some("missing")), expected_miss);

    let expected_all = Json::obj(vec![
        ("success", Json::Bool(true)),
        (
            "payload",
            Json::Arr(vec![
                Json::obj(vec![
                    ("key", Json::str("alpha")),
                    ("value", Json::str("v1")),
                    ("is_public", Json::Bool(false)),
                    ("order", Json::int(1)),
                ]),
                Json::obj(vec![
                    ("key", Json::str("mid")),
                    ("value", Json::str("v2")),
                    ("is_public", Json::Bool(true)),
                    ("order", Json::int(2)),
                ]),
                Json::obj(vec![
                    ("key", Json::str("zeta")),
                    ("value", Json::str("v3")),
                    ("is_public", Json::Bool(true)),
                    ("order", Json::int(3)),
                ]),
            ]),
        ),
    ])
    .to_string();
    assert_eq!(kv_payload_json(&st, None), expected_all);
}

#[test]
fn storage_files_iterate_in_ascending_id_order() {
    let mut st = StoreState::default();
    for id in [42_u64, 3, 19, 1, 100] {
        st.files.insert(
            id,
            PlayerFileEntry {
                id,
                name: format!("file_{id}.bin"),
                purpose: "save_game".to_string(),
                public: false,
                revision: 1,
                revision_id: format!("rev-{id}-1"),
                size: 0,
                content_b64: String::new(),
            },
        );
    }

    let iter_ids: Vec<u64> = st.files.values().map(|f| f.id).collect();
    assert_eq!(iter_ids, vec![1, 3, 19, 42, 100]);

    let doc = serialize_store(&st);
    let Some(parsed) = Json::parse(&doc) else {
        panic!("serialize_store must emit valid JSON")
    };
    let serialized_ids: Vec<u64> = parsed
        .get("files")
        .as_arr()
        .iter()
        .filter_map(|item| item.get_u64("id"))
        .collect();
    assert_eq!(serialized_ids, vec![1, 3, 19, 42, 100]);
}

#[test]
fn apply_progression_points_advances_thresholds() {
    let mut entry = ProgressionEntry {
        key: "xp".to_string(),
        points: 0,
        step: 1,
        previous_threshold: 0,
        next_threshold: PROGRESSION_STEP_SIZE,
    };
    let out = leaderboards::apply_progression_points(&mut entry, PROGRESSION_STEP_SIZE + 5);
    assert_eq!(entry.points, PROGRESSION_STEP_SIZE + 5);
    assert_eq!(entry.step, 2);
    assert_eq!(entry.previous_threshold, PROGRESSION_STEP_SIZE);
    assert_eq!(entry.next_threshold, PROGRESSION_STEP_SIZE * 2);
    assert!(out.contains("\"step\":2"));
}

#[test]
fn member_rank_matches_ranked_board_including_ties() {
    let mk = |member_id: &str, score: i64| LeaderboardScore {
        member_id: member_id.to_string(),
        score,
        metadata: String::new(),
        player_id: 1,
        player_ulid: "01TEST".to_string(),
        public_uid: "pub1".to_string(),
        player_name: "p1".to_string(),
    };
    let mut board = HashMap::new();
    for (id, score) in [
        ("charlie", 100),
        ("alpha", 100),
        ("bravo", 100),
        ("top", 250),
        ("neg", -5),
        ("zero", 0),
        ("delta", 250),
    ] {
        board.insert(id.to_string(), mk(id, score));
    }
    let ranked = leaderboards::ranked_board(&board);
    assert_eq!(ranked.len(), board.len());
    for (idx, row) in ranked.iter().enumerate() {
        assert_eq!(
            leaderboards::member_rank(&board, row.score, &row.member_id),
            idx + 1,
            "rank mismatch for {}",
            row.member_id
        );
    }
}

#[test]
fn progressions_list_json_sorts_entries_by_key() {
    let mut st = StoreState::default();
    for (k, points) in [("zeta", 30_u64), ("alpha", 10), ("mid", 20)] {
        st.progressions.insert(
            k.to_string(),
            ProgressionEntry {
                key: k.to_string(),
                points,
                step: 1,
                previous_threshold: 0,
                next_threshold: PROGRESSION_STEP_SIZE,
            },
        );
    }

    let (status, body) = leaderboards::progressions_list_json(&st);
    assert_eq!(status, 200);
    let Some(parsed) = Json::parse(&body) else {
        panic!("progressions_list_json must emit valid JSON");
    };
    let keys: Vec<&str> = parsed
        .get("items")
        .as_arr()
        .iter()
        .filter_map(|item| item.get_str("progression_key"))
        .collect();
    assert_eq!(keys, vec!["alpha", "mid", "zeta"]);
}

#[test]
fn select_members_uses_set_lookup_and_preserves_ranks() {
    let mut board = HashMap::new();
    for (id, score) in [("a", 300), ("b", 200), ("c", 100)] {
        board.insert(
            id.to_string(),
            LeaderboardScore {
                member_id: id.to_string(),
                score,
                metadata: String::new(),
                player_id: 1,
                player_ulid: "ulid".to_string(),
                public_uid: "uid".to_string(),
                player_name: "p".to_string(),
            },
        );
    }

    let all = leaderboards::select_members(&board, &[]);
    assert_eq!(all.len(), 3);
    assert_eq!(all[0].get_str("member_id"), Some("a"));
    assert_eq!(all[0].get_u64("rank"), Some(1));

    let subset =
        leaderboards::select_members(&board, &["c".to_string(), "a".to_string(), "a".to_string()]);
    assert_eq!(subset.len(), 2);
    assert_eq!(subset[0].get_str("member_id"), Some("a"));
    assert_eq!(subset[0].get_u64("rank"), Some(1));
    assert_eq!(subset[1].get_str("member_id"), Some("c"));
    assert_eq!(subset[1].get_u64("rank"), Some(3));

    let partial = leaderboards::select_members(&board, &["b".to_string(), "missing".to_string()]);
    assert_eq!(partial.len(), 1);
    assert_eq!(partial[0].get_str("member_id"), Some("b"));
    assert_eq!(partial[0].get_u64("rank"), Some(2));
}

#[test]
fn delete_missing_progression_does_not_bump_rev() {
    let me = local_identity();
    let rev_before = {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "lootlocker.storage");
        ensure_loaded(&mut st, &me.player_ulid);
        st.rev
    };
    let (code, body) = leaderboards::handle_progressions(
        "DELETE",
        "/game/v1/player/progressions/missing-prog-rev-guard-test",
        "",
    );
    assert_eq!(code, 204);
    assert!(body.is_empty());
    let rev_after = {
        let st = lock_ordered(state(), LockLevel::SdkState, "lootlocker.storage");
        st.rev
    };
    assert_eq!(rev_after, rev_before);
}

#[test]
fn get_leaderboard_member_decodes_and_clamps_id() {
    let me = local_identity();
    let board_key = "decode-test-board";
    let member_id = "player one";
    {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "lootlocker.storage");
        ensure_loaded(&mut st, &me.player_ulid);
        let mut board = HashMap::new();
        board.insert(
            member_id.to_string(),
            LeaderboardScore {
                member_id: member_id.to_string(),
                score: 42,
                metadata: String::new(),
                player_id: me.player_id,
                player_ulid: me.player_ulid.clone(),
                public_uid: me.public_uid.clone(),
                player_name: me.player_name.clone(),
            },
        );
        st.leaderboards.insert(board_key.to_string(), board);
    }
    let (status, body) = leaderboards::handle_leaderboards(
        "GET",
        "/game/v1/leaderboards/decode-test-board/member/player%20one",
        "/game/v1/leaderboards/decode-test-board/member/player%20one",
        "",
    );
    assert_eq!(status, 200);
    let parsed = Json::parse(&body).expect("valid json");
    assert_eq!(parsed.get_str("member_id"), Some(member_id));

    let (empty_status, _) = leaderboards::handle_leaderboards(
        "GET",
        "/game/v1/leaderboards/decode-test-board/member/%20%20",
        "/game/v1/leaderboards/decode-test-board/member/%20%20",
        "",
    );
    assert_eq!(empty_status, 400);
}
