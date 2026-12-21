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
    write_file_blob(&dir, ulid, 1, payload);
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
    persist_to_dir(&saved, &dir, ulid);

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
