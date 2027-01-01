use super::*;

/// A ui.json from before the first-run setup reads as set up; a new one doesn't.
#[test]
fn older_settings_count_as_set_up() {
    let old = Settings::parse(r#"{"prefs": {"room": "x"}}"#).unwrap();
    assert_eq!(old.ui_version, 0);
    let new = Settings::parse(&serde_json::to_string(&Settings::default()).unwrap()).unwrap();
    assert_eq!(new.ui_version, UI_VERSION);
    assert!(!new.onboarded);
    assert!(Settings::default().prefs.ui.effects && Settings::default().prefs.language.is_empty());
}

/// A game's options another process saved (a session's Layout Studio) come into the
/// window's settings, and the window's own unsaved edits stay.
#[test]
fn options_saved_elsewhere_are_taken_in() {
    let base = Settings::default();
    let mut ours = base.clone();
    ours.second_delay = 30;
    let mut disk = base.clone();
    disk.games.insert(
        "game.exe".into(),
        GameOptions {
            split_screen: true,
            split_fps: crate::launch_types::FpsCap::Divisor(2),
            ..GameOptions::default()
        },
    );
    let merged = ours.merged_with(&base, &disk);
    assert_eq!(merged.second_delay, 30, "our edit");
    assert_eq!(
        merged.games.get("game.exe").map(|g| g.split_fps),
        Some(crate::launch_types::FpsCap::Divisor(2)),
        "the session's save"
    );
}

/// Settings that don't read are set aside, not lost to the next save.
#[test]
fn unreadable_settings_are_kept_beside_the_new_ones() {
    let dir = std::env::temp_dir().join(format!("peerparty-settings-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("ui.json");
    let broken = r#"{"prefs": {"room": "PP1-AAAA", "public": tru"#;
    fs::write(&path, broken).unwrap();
    let s = Settings::load_from(&path);
    assert!(s.prefs.room.is_empty() && !s.onboarded, "defaults stand in");
    assert_eq!(fs::read_to_string(dir.join("ui.json.bad")).unwrap(), broken);
    // A good file reads as before and leaves nothing behind.
    fs::remove_file(dir.join("ui.json.bad")).unwrap();
    fs::write(&path, r#"{"ui_version": 2, "prefs": {"name": "Robin"}}"#).unwrap();
    assert_eq!(Settings::load_from(&path).prefs.name, "Robin");
    assert!(!dir.join("ui.json.bad").exists());
    assert!(
        Settings::load_from(&dir.join("none.json"))
            .prefs
            .name
            .is_empty()
    );
    let _ = fs::remove_dir_all(&dir);
}

/// A file that is there and can't be read (here: it is a folder) leaves defaults in
/// memory, and they are never saved over it. No file at all is a first run, which saves.
#[test]
fn settings_that_couldnt_be_read_arent_written_over() {
    let dir = std::env::temp_dir().join(format!("peerparty-unread-{}", std::process::id()));
    let path = dir.join("ui.json");
    fs::create_dir_all(&path).unwrap();
    let s = Settings::load_from(&path);
    assert!(s.unread);
    s.save_over_at(&path, &Settings::default());
    assert!(path.is_dir(), "the unreadable thing is still there");
    let fresh = dir.join("first-run.json");
    let base = Settings::load_from(&fresh);
    assert!(!base.unread);
    let mut s = base.clone();
    s.prefs.name = "Robin".into();
    s.save_over_at(&fresh, &base);
    assert_eq!(Settings::load_from(&fresh).prefs.name, "Robin");
    let tmp = fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
        .count();
    assert_eq!(tmp, 0, "no temporary file left behind");
    let _ = fs::remove_dir_all(&dir);
}

/// Voice with strangers was on unless turned off; it is off unless turned on. A file
/// from before can't say which the player meant, so it is asked again, once.
#[test]
fn an_older_file_has_voice_with_strangers_switched_off_once() {
    let dir = std::env::temp_dir().join(format!("peerparty-voice-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("ui.json");
    fs::write(
        &path,
        r#"{"ui_version": 2, "prefs": {"public_voice": true, "voice": true}}"#,
    )
    .unwrap();
    let s = Settings::load_from(&path);
    assert!(!s.prefs.public_voice && s.prefs.voice && s.ui_version == UI_VERSION);
    // Turned on since, it stays on.
    fs::write(
        &path,
        format!(r#"{{"ui_version": {UI_VERSION}, "prefs": {{"public_voice": true}}}}"#),
    )
    .unwrap();
    assert!(Settings::load_from(&path).prefs.public_voice);
    let _ = fs::remove_dir_all(&dir);
}

/// "Copy player 1's saves" used to be a game's setting, so every later second copy
/// replaced its save. An older file's is ignored, the rest of the game's settings
/// read as before, and the next save leaves it out.
#[test]
fn an_older_files_copy_saves_is_dropped() {
    let dir = std::env::temp_dir().join(format!("peerparty-copy-saves-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("ui.json");
    fs::write(&path, r#"{"ui_version": 3, "games": {"c:/games/a/a.exe": {"players": 2, "copy_saves": true, "args": "-windowed"}}}"#).unwrap();
    let s = Settings::load_from(&path);
    let o = s.options("c:/games/a/a.exe");
    assert_eq!((o.players, o.args.as_str()), (2, "-windowed"));
    s.save_over_at(&path, &s);
    let text = fs::read_to_string(&path).unwrap();
    assert!(
        !text.contains("copy_saves") && text.contains("-windowed"),
        "{text}"
    );
    let _ = fs::remove_dir_all(&dir);
}

/// A wait the window doesn't offer (an older window's 100 s) reads as one it does,
/// so what the window shows is what the second copy waits.
#[test]
fn a_second_copys_wait_is_one_the_window_offers() {
    let dir = std::env::temp_dir().join(format!("peerparty-delay-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("ui.json");
    for (stored, read) in [(100, 12), (7, 8), (0, 3), (45, 45)] {
        fs::write(
            &path,
            format!(r#"{{"ui_version": {UI_VERSION}, "second_delay": {stored}}}"#),
        )
        .unwrap();
        assert_eq!(Settings::load_from(&path).second_delay, read, "{stored}");
    }
    let _ = fs::remove_dir_all(&dir);
}

/// A game's own answers go over the settings for every game; the rest follow them.
#[test]
fn a_games_own_answers_go_on_top() {
    let p = Prefs {
        auto_accept: false,
        voice: true,
        overlay_scale: 1.25,
        ..Prefs::default()
    };
    let game = GameOptions {
        auto_accept: Some(true),
        voice: Some(false),
        ..GameOptions::default()
    };
    let e = p.effective_for(&game);
    assert!(e.auto_accept && !e.voice && e.overlay && e.steam_saves);
    assert_eq!(e.overlay_scale, 1.25);
    assert!(p.effective_for(&GameOptions::default()) == p);
}

/// What an overlay changed goes over the file; a game's own answers stay as they
/// were on disk (and the global ones under them), and what the overlay didn't change
/// (an answer only `--set` gave this run, a change the window made since) stays too.
#[test]
fn an_overlays_edit_keeps_a_games_own_answers_and_other_changes() {
    let mut s = Settings::default();
    s.prefs.auto_accept = false;
    s.prefs.voice = true;
    s.games.insert(
        "game".into(),
        GameOptions {
            auto_accept: Some(true),
            ..Default::default()
        },
    );
    // The overlay's prefs: this game's (its own answer on top) with `--set voice=off`.
    let base = Prefs {
        voice: false,
        ..s.prefs.effective_for(&s.options("game"))
    };
    // Meanwhile the window changed the name.
    s.prefs.name = "Robin".into();
    let mut edited = base.clone();
    edited.auto_accept = false;
    edited.overlay_scale = 1.5;
    s.apply_overlay_edit("game", &base, &edited);
    assert!(
        !s.prefs.auto_accept,
        "the game has its own answer: the global one stays"
    );
    assert!(
        s.prefs.voice,
        "the overlay didn't change voice: --set's answer stays this run's"
    );
    assert_eq!(s.prefs.overlay_scale, 1.5);
    assert_eq!(s.prefs.name, "Robin", "the window's change stays");
    // Another game's overlay changes the global answer.
    let base = s.prefs.clone();
    let edited = Prefs {
        auto_accept: true,
        ..base.clone()
    };
    s.apply_overlay_edit("other", &base, &edited);
    assert!(s.prefs.auto_accept);
}

#[test]
fn a_three_way_merge_keeps_both_sides_changes() {
    let v = |t: &str| serde_json::from_str::<Value>(t).unwrap();
    let base = v(r#"{"a": 1, "b": {"x": 1, "y": 1}, "list": [1], "gone": 1}"#);
    let ours = v(r#"{"a": 2, "b": {"x": 2, "y": 1}, "list": [1], "new": 1}"#);
    let theirs = v(r#"{"a": 1, "b": {"x": 1, "y": 3}, "list": [1, 2], "gone": 1, "theirs": 1}"#);
    assert_eq!(
        merge3(&base, &ours, &theirs),
        v(r#"{"a": 2, "b": {"x": 2, "y": 3}, "list": [1, 2], "new": 1, "theirs": 1}"#)
    );
    // The same field changed on both sides: ours, the later save, wins.
    assert_eq!(merge3(&v("1"), &v("2"), &v("3")), v("2"));
}

/// The window and several overlays saving at once, each from what it read before the
/// others wrote: every one's change is in the file afterwards, and the file always
/// reads whole.
#[test]
fn saves_at_once_keep_every_change() {
    let dir = std::env::temp_dir().join(format!("peerparty-locked-save-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("ui.json");
    let first = Settings {
        onboarded: true,
        ..Settings::default()
    };
    first.save_over_at(&path, &first);
    let start = std::sync::Barrier::new(8);
    std::thread::scope(|sc| {
        for t in 0..4 {
            let (path, start) = (&path, &start);
            // The window: a game's options each time, from a base read before them all.
            sc.spawn(move || {
                let mut base = Settings::load_from(path);
                start.wait();
                for i in 0..10 {
                    let mut ours = base.clone();
                    ours.games.insert(
                        format!("game-{t}-{i}"),
                        GameOptions {
                            players: 2,
                            ..GameOptions::default()
                        },
                    );
                    base = ours.save_over_at(path, &base);
                }
            });
            // An overlay: one setting of its own.
            sc.spawn(move || {
                let base = Settings::load_from(path).prefs;
                start.wait();
                for i in 0..10 {
                    let mut edited = base.clone();
                    edited.modes.insert(format!("sdk-{t}"), format!("mode-{i}"));
                    Settings::update_at(path, |s| s.apply_overlay_edit("k", &base, &edited));
                    assert!(Settings::read(path).is_ok(), "a reader sees a whole file");
                }
            });
        }
    });
    let s = Settings::load_from(&path);
    assert!(s.onboarded);
    for t in 0..4 {
        for i in 0..10 {
            assert_eq!(
                s.options(&format!("game-{t}-{i}")).players,
                2,
                "game-{t}-{i} lost"
            );
        }
        assert_eq!(
            s.prefs.modes.get(&format!("sdk-{t}")).map(String::as_str),
            Some("mode-9"),
            "overlay {t} lost"
        );
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn splits_like_a_command_line() {
    assert_eq!(
        split_args(r#"-windowed  "-name=A B" -x"#),
        ["-windowed", "-name=A B", "-x"]
    );
    assert!(split_args("   ").is_empty());
    assert_eq!(split_args(r#""""#), [""]);
    assert_eq!(
        split_args(r#"-dir "C:\Games\My Mod\\" -msg "say \"hi there\"" -p C:\a\b"#),
        [
            "-dir",
            r"C:\Games\My Mod\",
            "-msg",
            r#"say "hi there""#,
            "-p",
            r"C:\a\b"
        ]
    );
}

#[test]
fn split_device_pinning_moves_duplicates_and_remembers_names() {
    let mut o = GameOptions {
        players: 3,
        split_screen: true,
        ..GameOptions::default()
    };
    o.set_split_device(0, "kbm", None);
    o.set_split_device(1, "xinput:0", Some("Xbox Wireless Controller"));
    o.set_split_device(2, "hid:0000000000000042", Some("Racing Wheel"));
    assert_eq!(
        o.split_inputs_arg().as_deref(),
        Some("kbm,xinput:0,hid:0000000000000042")
    );
    assert_eq!(
        o.split_input_names.get("xinput:0").map(String::as_str),
        Some("Xbox Wireless Controller")
    );
    // Reassigning xinput:0 to player 3 clears it from player 2 cleanly.
    o.set_split_device(2, "xinput:0", Some("Xbox Wireless Controller"));
    assert_eq!(o.split_input(1), "auto");
    assert_eq!(o.split_input(2), "xinput:0");
    assert_eq!(o.split_inputs_arg().as_deref(), Some("kbm,auto,xinput:0"));
}

#[test]
fn save_over_preserves_broken_file_as_bad_and_skips_held_path() {
    let dir = std::env::temp_dir().join(format!("peerparty-save-over-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    let broken_path = dir.join("ui.json");
    fs::write(&broken_path, "{broken json").unwrap();
    let base = Settings::default();
    let ours = Settings {
        onboarded: true,
        ..Settings::default()
    };
    ours.save_over_at(&broken_path, &base);
    assert_eq!(
        fs::read_to_string(dir.join("ui.json.bad")).unwrap(),
        "{broken json"
    );
    assert!(Settings::load_from(&broken_path).onboarded);

    // A directory at the target path triggers Unread::Held (cannot be read as a file).
    let held_path = dir.join("held.json");
    fs::create_dir_all(&held_path).unwrap();
    ours.save_over_at(&held_path, &base);
    assert!(held_path.is_dir());
    let held_tmp = fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with("held.json.tmp.")
        })
        .count();
    assert_eq!(held_tmp, 0, "no temporary file left behind for held path");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn non_utf8_settings_file_recovers_as_broken_and_clamps_overlay_scale() {
    let dir = std::env::temp_dir().join(format!("peerparty-corrupt-utf8-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    let path = dir.join("ui.json");
    let raw_bad: Vec<u8> = vec![0x7b, 0xff, 0xfe, 0x00, 0x80];
    fs::write(&path, &raw_bad).unwrap();

    let loaded = Settings::load_from(&path);
    assert!(
        !loaded.unread,
        "corrupt non-UTF8 ui.json must recover to defaults instead of permanently locking saves"
    );
    assert_eq!(fs::read(dir.join("ui.json.bad")).unwrap(), raw_bad);

    // Subsequent save succeeds over the corrupt file.
    let mut updated = loaded.clone();
    updated.onboarded = true;
    updated.save_over_at(&path, &loaded);
    assert!(Settings::load_from(&path).onboarded);

    // Out-of-range overlay_scale values in ui.json are clamped on load.
    fs::write(&path, r#"{"prefs":{"overlay_scale":0.0}}"#).unwrap();
    assert_eq!(Settings::load_from(&path).prefs.overlay_scale, 0.75);
    fs::write(&path, r#"{"prefs":{"overlay_scale":-3.0}}"#).unwrap();
    assert_eq!(Settings::load_from(&path).prefs.overlay_scale, 0.75);
    fs::write(&path, r#"{"prefs":{"overlay_scale":4.0}}"#).unwrap();
    assert_eq!(Settings::load_from(&path).prefs.overlay_scale, 1.5);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn split_audio_outputs_arg_ignores_stale_trailing_players() {
    let mut opts = GameOptions {
        players: 2,
        split_audio_outputs: vec!["".into(), "".into(), "alsa_output.hdmi".into()],
        ..GameOptions::default()
    };
    assert_eq!(opts.split_audio_outputs_arg(), None);

    opts.split_audio_outputs[1] = "alsa_output.usb".into();
    assert_eq!(
        opts.split_audio_outputs_arg().as_deref(),
        Some(",alsa_output.usb")
    );

    opts.players = 3;
    assert_eq!(
        opts.split_audio_outputs_arg().as_deref(),
        Some(",alsa_output.usb,alsa_output.hdmi")
    );
}

#[test]
fn solo_compositor_saves_reads_back_and_is_absent_when_off() {
    let off = serde_json::to_string(&GameOptions::default()).unwrap();
    assert!(!off.contains("solo_compositor"), "{off}");
    let on = GameOptions {
        solo_compositor: true,
        ..GameOptions::default()
    };
    let text = serde_json::to_string(&on).unwrap();
    assert!(text.contains(r#""solo_compositor":true"#), "{text}");
    let back: GameOptions = serde_json::from_str(&text).unwrap();
    assert!(back == on);
    let older: GameOptions = serde_json::from_str(r#"{"players": 1}"#).unwrap();
    assert!(!older.solo_compositor);
}

#[test]
fn recent_deduplicates_newest_first_and_skips_malformed_lines() {
    let text = "\
\n\
not-a-timestamp\t/games/skip/app\n\
100\n\
100\tC:\\Games\\Alpha\\App.exe\n\
200\tC:\\Games\\Beta\\App.exe\n\
\tC:\\Games\\MissingTime\\App.exe\n\
300\tc:\\games\\alpha\\app.exe\n\
400\tC:\\Games\\Gamma\\App.exe\n\
500\tC:\\Games\\Beta\\App.exe\textra\n\
";
    let entries = parse_recent(text);
    let summary: Vec<(u64, &str)> = entries
        .iter()
        .map(|r| (r.when, r.exe.to_str().unwrap_or("")))
        .collect();
    assert_eq!(
        summary,
        vec![
            (500, "C:\\Games\\Beta\\App.exe"),
            (400, "C:\\Games\\Gamma\\App.exe"),
            (300, "c:\\games\\alpha\\app.exe"),
        ]
    );
}

#[test]
fn recent_handles_empty_input_and_preserves_key_of_semantics() {
    assert!(parse_recent("").is_empty());
    assert!(parse_recent("\n\nmalformed\n123\n").is_empty());

    // Duplicate detection follows key_of exact semantics (case-folding only,
    // without rewriting path separators).
    let text = "\
10\t/games/one/app.exe\n\
20\t/Games/One/App.EXE\n\
30\t\\games\\one\\app.exe\n\
";
    let entries = parse_recent(text);
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].when, 30);
    assert_eq!(entries[0].exe, PathBuf::from("\\games\\one\\app.exe"));
    assert_eq!(entries[1].when, 20);
    assert_eq!(entries[1].exe, PathBuf::from("/Games/One/App.EXE"));
    assert_eq!(
        key_of(Path::new("/games/one/app.exe")),
        key_of(Path::new("/Games/One/App.EXE"))
    );
}

#[test]
fn companion_server_option_serde_omits_none_and_round_trips_some() {
    let default = GameOptions::default();
    assert_eq!(default.companion_server, None);
    assert!(default.companion_servers.is_empty());
    assert!(!default.has_companion_servers());
    let json_default = serde_json::to_string(&default).unwrap();
    assert!(
        !json_default.contains("companion_server"),
        "empty companion config should be omitted: {json_default}"
    );
    let parsed_missing: GameOptions = serde_json::from_str(r#"{"players": 1}"#).unwrap();
    assert_eq!(parsed_missing.companion_server, None);
    assert!(parsed_missing.companion_servers.is_empty());

    // Legacy single-string config remains 100% backwards-compatible on read.
    let parsed_legacy: GameOptions = serde_json::from_str(
        r#"{"players": 1, "companion_server": "C:\\Games\\Server\\AppServer.exe"}"#,
    )
    .unwrap();
    assert_eq!(
        parsed_legacy.effective_companion_servers(),
        vec!["C:\\Games\\Server\\AppServer.exe"]
    );
    assert!(parsed_legacy.has_companion_servers());
    let reserialized = serde_json::to_string(&parsed_legacy).unwrap();
    assert!(
        !reserialized.contains(r#""companion_server":"#),
        "legacy field must not be re-emitted: {reserialized}"
    );

    // Multi-entry config round-trips, deduplicates case-insensitively, skips empty, and caps.
    let mut multi = GameOptions::default();
    assert!(multi.add_companion_server("  C:\\Apps\\BridgeHelper.exe  "));
    assert!(!multi.add_companion_server("   "));
    assert!(!multi.add_companion_server("c:\\apps\\bridgehelper.exe"));
    assert!(multi.add_companion_server("C:\\Apps\\AppServer.exe"));
    assert!(multi.add_companion_server("C:\\Apps\\Tool3.exe"));
    assert!(multi.add_companion_server("C:\\Apps\\Tool4.exe"));
    assert!(!multi.add_companion_server("C:\\Apps\\Tool5.exe"));
    assert_eq!(multi.companion_servers.len(), MAX_COMPANION_SERVERS);

    let json_multi = serde_json::to_string(&multi).unwrap();
    assert!(json_multi.contains("companion_servers"), "{json_multi}");
    let round_trip: GameOptions = serde_json::from_str(&json_multi).unwrap();
    assert_eq!(round_trip.companion_servers, multi.companion_servers);

    // Remove and clear update the normalized list cleanly.
    assert_eq!(
        multi.remove_companion_server(1).as_deref(),
        Some("C:\\Apps\\AppServer.exe")
    );
    assert_eq!(multi.companion_servers.len(), 3);
    assert_eq!(multi.remove_companion_server(99), None);
    multi.clear_companion_servers();
    assert!(!multi.has_companion_servers());
    assert_eq!(multi.companion_server, None);

    // Merging legacy + list places legacy first, deduplicates, and enforces cap.
    let merged: GameOptions = serde_json::from_str(
        r#"{"companion_server": "a.exe", "companion_servers": ["", "A.EXE", "b.exe", "c.exe", "d.exe", "e.exe"]}"#,
    )
    .unwrap();
    assert_eq!(
        merged.effective_companion_servers(),
        vec!["a.exe", "b.exe", "c.exe", "d.exe"]
    );
}

#[test]
fn legacy_companion_server_migrates_and_survives_unrelated_save() {
    let legacy_json = r#"{
        "games": {
            "c:\\apps\\alpha\\app.exe": {
                "players": 1,
                "companion_server": "C:\\Apps\\Alpha\\AppServer.exe"
            }
        }
    }"#;
    let base = Settings::parse(legacy_json).unwrap();
    let opts = base.options("c:\\apps\\alpha\\app.exe");
    assert_eq!(opts.companion_server, None);
    assert_eq!(
        opts.companion_servers,
        vec!["C:\\Apps\\Alpha\\AppServer.exe"]
    );

    // Editing an unrelated setting and re-serializing must preserve the migrated companion.
    let mut edited = base.clone();
    edited.second_delay = 30;
    let saved = serde_json::to_string(&edited).unwrap();
    assert!(!saved.contains(r#""companion_server":"#), "{saved}");
    assert!(saved.contains("companion_servers"), "{saved}");
    let reloaded = Settings::parse(&saved).unwrap();
    assert_eq!(
        reloaded
            .options("c:\\apps\\alpha\\app.exe")
            .companion_servers,
        vec!["C:\\Apps\\Alpha\\AppServer.exe"]
    );

    // Three-way merge against a legacy disk snapshot also retains the companion.
    let disk = Settings::parse(legacy_json).unwrap();
    let merged = edited.merged_with(&base, &disk);
    assert_eq!(merged.second_delay, 30);
    assert_eq!(
        merged.options("c:\\apps\\alpha\\app.exe").companion_servers,
        vec!["C:\\Apps\\Alpha\\AppServer.exe"]
    );
}

#[test]
fn settings_parse_defaults_missing_ui_version_and_preserves_present() {
    let missing = Settings::parse(r#"{"second_delay": 15}"#);
    assert_eq!(missing.as_ref().map(|s| s.ui_version), Some(0));
    assert_eq!(missing.as_ref().map(|s| s.second_delay), Some(15));

    let present = Settings::parse(r#"{"ui_version": 2, "second_delay": 30}"#);
    assert_eq!(present.as_ref().map(|s| s.ui_version), Some(2));
    assert_eq!(present.as_ref().map(|s| s.second_delay), Some(30));

    assert!(Settings::parse(r#"{"ui_version": null}"#).is_none());
}
