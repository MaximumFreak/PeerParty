use super::*;

struct TempEnv {
    dir: PathBuf,
    storage: StorageDirs,
}

impl TempEnv {
    fn new(tag: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("peerparty-dw-storage-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let storage = StorageDirs {
            dw: Some(dir.join("dw")),
            game: Some(dir.join("game")),
        };
        Self { dir, storage }
    }
}

impl Drop for TempEnv {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn glob_matches_publisher_patterns_case_insensitively() {
    assert!(glob_match("*", "playlists_tu23.gz"));
    assert!(glob_match("*.gz", "PLAYLISTS_TU23.GZ"));
    assert!(glob_match("motd-*.gz", "motd-english_tu23.gz"));
    assert!(glob_match("file_?.bin", "file_a.bin"));
    assert!(!glob_match("file_?.bin", "file_ab.bin"));
    assert!(!glob_match("*.ff", "playlists_tu23.gz"));
}

#[test]
fn glob_match_edge_cases_and_backtracking() {
    // Empty pattern / text.
    assert!(glob_match("", ""));
    assert!(glob_match("", "abc"));
    assert!(glob_match("*", ""));
    assert!(glob_match("***", ""));
    assert!(!glob_match("?", ""));
    assert!(!glob_match("a", ""));

    // Leading, trailing, consecutive, and multiple `*` wildcards.
    assert!(glob_match("*.bin", "data.bin"));
    assert!(glob_match("pub*", "publisher_file.bin"));
    assert!(glob_match("a***b", "ab"));
    assert!(glob_match("a***b", "a_middle_b"));
    assert!(!glob_match("a***b", "a_middle_c"));
    assert!(glob_match("a*b*c*d", "axxxbyyyczzzd"));
    assert!(!glob_match("a*b*c*d", "axxxbyyyczzz"));

    // Single-byte `?` wildcards combined with `*`.
    assert!(glob_match("pub*_file_???.bin", "publisher_file_042.bin"));
    assert!(!glob_match("pub*_file_???.bin", "publisher_file_42.bin"));
    assert!(!glob_match("pub*_file_???.bin", "publisher_file_0421.bin"));
    assert!(glob_match("???", "abc"));
    assert!(!glob_match("???", "ab"));
    assert!(!glob_match("???", "abcd"));

    // Mixed-case ASCII equivalence.
    assert!(glob_match("PuB*_FiLe_???.BiN", "publisher_file_042.bin"));
    assert!(glob_match("pub*_file_???.bin", "PUBLISHER_FILE_042.BIN"));
    assert!(glob_match("aBcDeF", "AbCdEf"));

    // Non-matching first byte (immediate short-circuit).
    assert!(!glob_match(
        "pub*_file_???.bin",
        "config_manifest_alpha_v2.json"
    ));
    assert!(!glob_match("a*", "b"));
    assert!(!glob_match("a*z", "bzzz"));

    // Pathological backtracking inputs with many `*` and non-matching suffix.
    let many_a = "a".repeat(64);
    assert!(!glob_match("a*a*a*a*a*a*a*a*b", &many_a));
    assert!(!glob_match("*a*a*a*a*a*a*a*z", &many_a));
    let many_a_b = format!("{many_a}b");
    assert!(glob_match("a*a*a*a*a*a*a*a*b", &many_a_b));
}

#[test]
fn publisher_files_serve_verbatim_and_fall_back_to_lpc() {
    let env = TempEnv::new("pub");
    let lpc = env.dir.join("game").join("LPC");
    fs::create_dir_all(&lpc).unwrap();
    let lpc_bytes = b"SIGNED-LPC-BYTES\x00\x01\x02";
    fs::write(lpc.join("playlists.gz"), lpc_bytes).unwrap();

    // Served directly from LPC when not yet in peerparty's vault.
    let mut ask = Vec::new();
    typed::string(&mut ask, b"");
    typed::string(&mut ask, b"playlists.gz");
    match handle_in(&env.storage, 21, &ask) {
        StorageReply::Results {
            results, detail, ..
        } => {
            assert_eq!(detail, "playlists.gz");
            assert_eq!(results.len(), 1);
            let mut r = Reader::new(&results[0]);
            assert_eq!(r.blob().unwrap(), lpc_bytes);
        }
        _ => panic!("expected publisher file from LPC"),
    }

    // Vault file takes priority over LPC.
    let game = local_store::game_name().unwrap();
    let vault = env.dir.join("dw").join("publisher").join(&game);
    fs::create_dir_all(&vault).unwrap();
    let vault_bytes = b"VAULT-OVERRIDE-SIGNED";
    fs::write(vault.join("playlists.gz"), vault_bytes).unwrap();
    match handle_in(&env.storage, 21, &ask) {
        StorageReply::Results { results, .. } => {
            let mut r = Reader::new(&results[0]);
            assert_eq!(r.blob().unwrap(), vault_bytes);
        }
        _ => panic!("expected publisher file from vault"),
    }

    // Missing file returns BD_NO_FILE.
    let mut missing = Vec::new();
    typed::string(&mut missing, b"");
    typed::string(&mut missing, b"missing.ff");
    match handle_in(&env.storage, 21, &missing) {
        StorageReply::Error { code, detail, .. } => {
            assert_eq!(code, NO_FILE);
            assert_eq!(detail, "missing.ff");
        }
        _ => panic!("expected BD_NO_FILE"),
    }

    // listPublisherFiles (task 20) deduplicates across vault and LPC and skips dotfiles.
    fs::write(lpc.join(".manifest"), b"\x03\x00\x00\x00\x00\x00\x00\x00").unwrap();
    fs::write(lpc.join("core_ffotd.ff"), b"FFOTD").unwrap();
    let mut list_args = Vec::new();
    typed::string(&mut list_args, b"");
    typed::u32(&mut list_args, 0);
    typed::u16(&mut list_args, 10);
    typed::u16(&mut list_args, 0);
    typed::string(&mut list_args, b"*");
    match handle_in(&env.storage, 20, &list_args) {
        StorageReply::Results { results, .. } => {
            assert_eq!(results.len(), 2);
            let names: Vec<String> = results
                .iter()
                .map(|res| {
                    let mut r = Reader::new(res);
                    let _sz = r.u32().unwrap();
                    let _id = r.u64().unwrap();
                    let _ct = r.u32().unwrap();
                    let _mt = r.u32().unwrap();
                    let _pr = r.bool().unwrap();
                    let _ow = r.u64().unwrap();
                    String::from_utf8_lossy(r.string().unwrap()).into_owned()
                })
                .collect();
            assert_eq!(names, ["core_ffotd.ff", "playlists.gz"]);
        }
        _ => panic!("expected list results"),
    }
}

#[test]
fn user_files_persist_and_stay_isolated_per_owner() {
    let env = TempEnv::new("user");

    // Task 10: upload user file for owner 111.
    let mut up = Vec::new();
    typed::string(&mut up, b"");
    typed::string(&mut up, b"statsarchive00");
    typed::bool(&mut up, false);
    mm::blob(&mut up, b"player-one-stats");
    typed::u64(&mut up, 111);
    match handle_in(&env.storage, 10, &up) {
        StorageReply::Results {
            results, detail, ..
        } => {
            assert_eq!(detail, "statsarchive00");
            assert_eq!(results.len(), 1);
            let mut r = Reader::new(&results[0]);
            assert_eq!(r.u32(), Some(16));
            let _id = r.u64().unwrap();
            let _ct = r.u32().unwrap();
            let _mt = r.u32().unwrap();
            assert_eq!(r.bool(), Some(false));
            assert_eq!(r.u64(), Some(111));
            assert_eq!(r.string(), Some(&b"statsarchive00"[..]));
        }
        _ => panic!("expected upload info"),
    }

    // Task 12: owner 111 reads it back; owner 222 gets BD_NO_FILE.
    let read_for = |owner: u64| {
        let mut args = Vec::new();
        typed::string(&mut args, b"");
        typed::string(&mut args, b"statsarchive00");
        typed::u64(&mut args, owner);
        typed::string(&mut args, b"steam");
        handle_in(&env.storage, 12, &args)
    };
    match read_for(111) {
        StorageReply::Results { results, .. } => {
            let mut r = Reader::new(&results[0]);
            assert_eq!(r.blob().unwrap(), b"player-one-stats");
        }
        _ => panic!("expected owner 111 file"),
    }
    match read_for(222) {
        StorageReply::Error { code, .. } => assert_eq!(code, NO_FILE),
        _ => panic!("owner 222 must not read owner 111's file"),
    }

    // Task 16: batch get returns data for existing file and NO_FILE for missing one.
    let mut batch = Vec::new();
    typed::string(&mut batch, b"");
    typed::u32(&mut batch, 2);
    typed::u64(&mut batch, 111);
    typed::string(&mut batch, b"steam");
    typed::u64(&mut batch, 111);
    typed::string(&mut batch, b"steam");
    typed::u32(&mut batch, 2);
    typed::string(&mut batch, b"statsarchive00");
    typed::string(&mut batch, b"metplayers");
    match handle_in(&env.storage, 16, &batch) {
        StorageReply::Results { results, .. } => {
            assert_eq!(results.len(), 2);
            let mut r0 = Reader::new(&results[0]);
            assert_eq!(r0.u64(), Some(111));
            assert_eq!(r0.string(), Some(&b"steam"[..]));
            assert_eq!(r0.string(), Some(&b"statsarchive00"[..]));
            assert_eq!(r0.u32(), Some(0));
            assert_eq!(r0.blob().unwrap(), b"player-one-stats");
            let mut r1 = Reader::new(&results[1]);
            assert_eq!(r1.u64(), Some(111));
            let _ = r1.string();
            assert_eq!(r1.string(), Some(&b"metplayers"[..]));
            assert_eq!(r1.u32(), Some(NO_FILE));
            assert_eq!(r1.blob().unwrap(), b"");
        }
        _ => panic!("expected batch results"),
    }
}

#[test]
fn lpc_harvester_copies_finalized_files_and_skips_temps() {
    let env = TempEnv::new("harvest");
    let storage = StorageState::new();
    let lpc = env.dir.join("game").join("LPC");
    fs::create_dir_all(&lpc).unwrap();
    fs::write(lpc.join(".manifest"), b"\x03\x00\x00\x00\x00\x00\x00\x00").unwrap();
    fs::write(lpc.join(".tmp-playlists.gz-123"), b"partial").unwrap();
    fs::write(lpc.join("playlists_tu23.gz"), b"SIGNED-PLAYLIST").unwrap();

    assert_eq!(
        storage.harvest_lpc_dir_to(&lpc, env.storage.dw.as_deref()),
        1
    );
    // Second pass skips unchanged files.
    assert_eq!(
        storage.harvest_lpc_dir_to(&lpc, env.storage.dw.as_deref()),
        0
    );
    let game = local_store::game_name().unwrap();
    let cached = env
        .dir
        .join("dw")
        .join("publisher")
        .join(&game)
        .join("playlists_tu23.gz");
    assert_eq!(fs::read(&cached).unwrap(), b"SIGNED-PLAYLIST");
    assert!(
        !env.dir
            .join("dw")
            .join("publisher")
            .join(&game)
            .join(".manifest")
            .exists()
    );
}

#[test]
fn exact_publisher_list_skips_ignored_files_and_user_list_skips_temps() {
    let env = TempEnv::new("list-filters");
    let lpc = env.dir.join("game").join("LPC");
    fs::create_dir_all(&lpc).unwrap();
    fs::write(lpc.join(".manifest"), b"ignored").unwrap();
    fs::write(lpc.join("valid.bin"), b"12345").unwrap();

    assert!(list_publisher_files_in(&env.storage, ".manifest", 10, 0).is_empty());
    let valid = list_publisher_files_in(&env.storage, "valid.bin", 10, 0);
    assert_eq!(valid.len(), 1);
    let mut r = Reader::new(&valid[0]);
    assert_eq!(r.u32(), Some(5));

    let user_dir = user_dir_in(env.storage.dw.as_deref(), 333).unwrap();
    fs::create_dir_all(&user_dir).unwrap();
    fs::write(user_dir.join(".tmp-stats-1-0"), b"partial").unwrap();
    assert!(write_user_file_in(env.storage.dw.as_deref(), 333, "profile", b"ok").is_some());

    let mut list_args = Vec::new();
    typed::string(&mut list_args, b"");
    typed::u64(&mut list_args, 333);
    match handle_in(&env.storage, 13, &list_args) {
        StorageReply::Results { results, .. } => {
            assert_eq!(results.len(), 1);
            let mut r = Reader::new(&results[0]);
            assert_eq!(r.u32(), Some(2));
            let _id = r.u64().unwrap();
            let _ct = r.u32().unwrap();
            let _mt = r.u32().unwrap();
            let _pr = r.bool().unwrap();
            let _ow = r.u64().unwrap();
            assert_eq!(r.string(), Some(&b"profile"[..]));
        }
        _ => panic!("expected filtered user file list"),
    }
}

#[test]
fn publisher_list_sorts_case_insensitively_with_priority_tie_break() {
    let env = TempEnv::new("sort-cached");
    let lpc = env.dir.join("game").join("LPC");
    let Some(game) = local_store::game_name() else {
        panic!("expected game name");
    };
    let vault = env.dir.join("dw").join("publisher").join(&game);
    assert!(fs::create_dir_all(&lpc).is_ok());
    assert!(fs::create_dir_all(&vault).is_ok());

    assert!(fs::write(lpc.join("Zeta.bin"), b"lpc-z").is_ok());
    assert!(fs::write(lpc.join("alpha.bin"), b"lpc-a").is_ok());
    assert!(fs::write(lpc.join("Beta.bin"), b"lpc-beta-old").is_ok());
    assert!(fs::write(lpc.join("GAMMA.bin"), b"lpc-g").is_ok());
    // Higher-priority vault entry with different casing wins on case-insensitive tie.
    assert!(fs::write(vault.join("beta.bin"), b"vault-b").is_ok());

    let listed = list_publisher_files_in(&env.storage, "*", 10, 0);
    let parsed: Vec<(u32, String)> = listed
        .iter()
        .map(|res| {
            let mut r = Reader::new(res);
            let Some(sz) = r.u32() else {
                panic!("expected size");
            };
            assert!(r.u64().is_some());
            assert!(r.u32().is_some());
            assert!(r.u32().is_some());
            assert!(r.bool().is_some());
            assert!(r.u64().is_some());
            let Some(name_bytes) = r.string() else {
                panic!("expected filename");
            };
            (sz, String::from_utf8_lossy(name_bytes).into_owned())
        })
        .collect();

    assert_eq!(
        parsed,
        vec![
            (5, "alpha.bin".to_string()),
            (7, "beta.bin".to_string()),
            (5, "GAMMA.bin".to_string()),
            (5, "Zeta.bin".to_string()),
        ]
    );
}
