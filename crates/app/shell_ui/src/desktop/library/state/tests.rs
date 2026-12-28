use super::cache::entries_sig;
use super::owner::{build_owner_index, owner_from_index, resolve_recent_launches};
use super::*;
use std::path::Path;

fn test_game(name: &str, dir: &str, exe: &str, source: Source) -> Game {
    Game {
        name: name.into(),
        exe: PathBuf::from(exe),
        dir: PathBuf::from(dir),
        source,
        cover: None,
        art: None,
    }
}

#[test]
fn owner_picks_innermost_non_added_folder_and_ignores_self() {
    let games = vec![
        test_game("Outer", "/games", "/games/outer.exe", Source::Folder),
        test_game("Inner", "/games/sub", "/games/sub/inner.exe", Source::Steam),
        test_game(
            "Added",
            "/games/sub/extra",
            "/games/sub/extra/added.exe",
            Source::Added,
        ),
    ];
    // Self-key is not owned by itself.
    assert_eq!(
        owner(&games, &store::key_of(Path::new("/games/sub/inner.exe"))),
        Some(store::key_of(Path::new("/games/outer.exe")))
    );
    // Deep file inside /games/sub/extra belongs to Inner (Added owns no folder).
    assert_eq!(
        owner(
            &games,
            &store::key_of(Path::new("/games/sub/extra/tool.exe"))
        ),
        Some(store::key_of(Path::new("/games/sub/inner.exe")))
    );
    // Unrelated path has no owner.
    assert_eq!(
        owner(&games, &store::key_of(Path::new("/other/app.exe"))),
        None
    );
}

#[test]
fn rekey_moved_migrates_options_and_hidden_to_new_owner() {
    let games = vec![test_game(
        "Alpha",
        "/games/alpha",
        "/games/alpha/game.exe",
        Source::Folder,
    )];
    let old_key = store::key_of(Path::new("/games/alpha/old_launcher.exe"));
    let new_key = store::key_of(Path::new("/games/alpha/game.exe"));

    let mut settings = Settings::default();
    let opts = store::GameOptions {
        players: 3,
        exe: Some(PathBuf::from("/games/alpha/game.exe")),
        ..Default::default()
    };
    settings.games.insert(old_key.clone(), opts);
    settings.hidden.push(old_key.clone());

    assert!(rekey_moved(&mut settings, &games));
    assert!(!settings.games.contains_key(&old_key));
    let migrated = settings.games.get(&new_key).expect("migrated options");
    assert_eq!(migrated.players, 3);
    // Redundant exe override matching the newly found exe is cleared.
    assert!(migrated.exe.is_none());
    assert_eq!(settings.hidden, vec![new_key]);
    // Second pass is a no-op.
    assert!(!rekey_moved(&mut settings, &games));
}

#[test]
fn library_cache_filters_counts_sorts_recent_and_invalidates() {
    let ctx = egui::Context::default();
    let backend: std::sync::Arc<dyn crate::backend::AppBackend> =
        std::sync::Arc::new(crate::backend::NoopAppBackend);
    let mut lib = LibraryState::new(&ctx, Vec::new(), false, &backend);
    lib.entries = vec![
        test_game("Alpha Quest", "/g/a", "/g/a/alpha.exe", Source::Steam),
        test_game("Beta Drift", "/g/b", "/g/b/beta.exe", Source::Gog),
        test_game("Gamma Ops", "/g/c", "/g/c/gamma.exe", Source::Steam),
    ];
    lib.entries_gen = 1;
    let alpha_key = store::key_of(Path::new("/g/a/alpha.exe"));
    let beta_key = store::key_of(Path::new("/g/b/beta.exe"));
    let gamma_key = store::key_of(Path::new("/g/c/gamma.exe"));

    lib.recent.insert(alpha_key.clone(), 100);
    lib.recent.insert(gamma_key.clone(), 500);
    lib.category = Category::Recent;

    let mut settings = Settings::default();
    {
        let mut cache = lib.cache.lock();
        cache.sync_visible(&lib, &settings);
        // Recent sorts descending by timestamp: Gamma (500) before Alpha (100).
        assert_eq!(cache.visible, vec![2, 0]);
        assert!(cache.categories.contains(&(Category::All, 3)));
        assert!(cache.categories.contains(&(Category::Recent, 2)));
        assert!(
            cache
                .categories
                .contains(&(Category::Source(Source::Steam), 2))
        );
        assert!(
            cache
                .categories
                .contains(&(Category::Source(Source::Gog), 1))
        );
    }

    // Search overrides Recent to search across All.
    lib.search = "beta".into();
    assert_eq!(lib.shown(), Category::All);
    {
        let mut cache = lib.cache.lock();
        cache.sync_visible(&lib, &settings);
        assert_eq!(cache.visible, vec![1]);
    }

    // Hiding Beta removes it from All/search and puts it in Hidden.
    settings.hidden.push(beta_key.clone());
    {
        let mut cache = lib.cache.lock();
        cache.sync_visible(&lib, &settings);
        assert!(cache.visible.is_empty());
        assert!(cache.categories.contains(&(Category::Hidden, 1)));
        assert!(cache.categories.contains(&(Category::All, 2)));
    }

    // Picking Hidden preserves search; picking Steam clears search.
    lib.pick_category(Category::Hidden);
    assert_eq!(lib.search, "beta");
    assert_eq!(lib.shown(), Category::Hidden);
    {
        let mut cache = lib.cache.lock();
        cache.sync_visible(&lib, &settings);
        assert_eq!(cache.visible, vec![1]);
    }

    lib.pick_category(Category::Source(Source::Steam));
    assert!(lib.search.is_empty());
    assert_eq!(lib.shown(), Category::Source(Source::Steam));
}

#[test]
fn poll_game_scans_transitions_loading_to_ready() {
    let ctx = egui::Context::default();
    let backend: std::sync::Arc<dyn crate::backend::AppBackend> =
        std::sync::Arc::new(crate::backend::NoopAppBackend);
    let mut lib = LibraryState::new(&ctx, Vec::new(), false, &backend);

    let (rtx, rrx) = channel();
    let (ptx, prx) = channel();
    lib.root_exes = RootExesState::Loading("k".into(), rrx);
    lib.programs = ProgramsState::Loading("k".into(), vec![PathBuf::from("seed.exe")], prx);
    assert!(!lib.poll_game_scans());

    rtx.send(vec![PathBuf::from("root.exe")]).unwrap();
    drop(ptx); // Disconnected sender falls back to seed.
    assert!(lib.poll_game_scans());
    assert!(matches!(
        &lib.root_exes,
        RootExesState::Ready(k, v) if k == "k" && v == &[PathBuf::from("root.exe")]
    ));
    assert!(matches!(
        &lib.programs,
        ProgramsState::Ready(k, v) if k == "k" && v == &[PathBuf::from("seed.exe")]
    ));
}

#[test]
fn poll_scan_clears_scanning_and_preserves_library_on_worker_disconnect() {
    let ctx = egui::Context::default();
    let backend: std::sync::Arc<dyn crate::backend::AppBackend> =
        std::sync::Arc::new(crate::backend::NoopAppBackend);
    let existing = Game {
        name: "Existing".into(),
        dir: PathBuf::from("/games/existing"),
        exe: PathBuf::from("/games/existing/game.exe"),
        source: Source::Steam,
        cover: None,
        art: None,
    };
    let mut lib = LibraryState::new(&ctx, Vec::new(), false, &backend);
    lib.scanned = vec![existing.clone()];
    let settings = Settings::default();

    // Simulate a rescan whose worker disconnects before sending `Found::Done`.
    let (tx, rx) = channel();
    lib.found_rx = rx;
    lib.rescanned = Some(Vec::new());
    lib.scanning = true;
    drop(tx);

    assert!(lib.poll_scan(&settings));
    assert!(!lib.scanning);
    assert!(lib.rescanned.is_none());
    assert_eq!(lib.scanned.len(), 1);
    assert_eq!(lib.scanned[0].exe, existing.exe);

    // Subsequent polls after disconnect are idempotent.
    assert!(!lib.poll_scan(&settings));
}

#[test]
fn entries_sig_detects_middle_entry_mutation() {
    let make = |n: &str| Game {
        name: n.into(),
        dir: PathBuf::from(format!("/games/{n}")),
        exe: PathBuf::from(format!("/games/{n}/game.exe")),
        source: Source::Steam,
        cover: None,
        art: None,
    };
    let mut entries = vec![make("a"), make("b"), make("c")];
    let sig_before = entries_sig(7, &entries);
    entries[1].name = "b-renamed".into();
    let sig_after = entries_sig(7, &entries);
    assert_ne!(sig_before, sig_after);
}

#[test]
fn resolve_recent_launches_matches_exact_picked_owner_and_ties() {
    let games = vec![
        test_game("Outer", "/Games", "/Games/Outer.exe", Source::Folder),
        test_game("SubA", "/Games/Sub", "/Games/Sub/A.exe", Source::Steam),
        test_game("SubB", "/Games/Sub", "/Games/Sub/B.exe", Source::Gog),
        test_game("Added", "/Games/Sub/X", "/Games/Sub/X/U.exe", Source::Added),
    ];
    let (_, by_dir) = build_owner_index(&games);
    for probe in [
        "/games/sub/b.exe",
        "/games/sub/x/tool.exe",
        "/games/sub/other.exe",
        "/other/app.exe",
    ] {
        assert_eq!(owner_from_index(&by_dir, probe), owner(&games, probe));
    }

    let mut picked = HashMap::new();
    let picked_exe = store::key_of(Path::new("/Games/Sub/Picked.exe"));
    let outer_key = store::key_of(Path::new("/Games/Outer.exe"));
    let sub_b_key = store::key_of(Path::new("/Games/Sub/B.exe"));
    picked.insert(picked_exe, outer_key.clone());

    let launches = vec![
        store::Recent {
            when: 10,
            exe: PathBuf::from("/GAMES/OUTER.EXE"),
        },
        store::Recent {
            when: 25,
            exe: PathBuf::from("/games/sub/picked.exe"),
        },
        store::Recent {
            when: 40,
            exe: PathBuf::from("/games/sub/x/tool.exe"),
        },
        store::Recent {
            when: 15,
            exe: PathBuf::from("/standalone/app.exe"),
        },
    ];
    let got = resolve_recent_launches(&games, &picked, launches);
    assert_eq!(got.get(&outer_key), Some(&25));
    assert_eq!(got.get(&sub_b_key), Some(&40));
    assert_eq!(got.get("/standalone/app.exe"), Some(&15));
}
