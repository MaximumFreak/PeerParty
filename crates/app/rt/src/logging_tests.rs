use super::*;

#[test]
fn log_exit_lines_writes_crash_detail_and_single_gap_summary() {
    let dir = env::temp_dir().join(format!("peerparty-log-exit-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");

    let pid = 42424;
    let existing = dir.join(format!("Example-20261214-010203-{pid}.log"));
    fs::write(&existing, "[0.100s t1] gap: example/call\r\n").expect("seed hook log");

    let exe = Path::new("Example.exe");
    let lines = [
        "game exited after 6.0 s with exit code 3221226505 (0xC0000409), crash: fail fast / stack buffer overrun (__fastfail)",
        r"crash details (Windows Event Log): module=ExampleLib.dll+0x1234 (path=C:\Users\Alice\Games\ExampleLib.dll)",
    ];
    log_exit_lines(&dir, exe, pid, None, &lines);

    let text = fs::read_to_string(&existing).expect("read log");
    assert!(text.contains("0xC0000409"));
    assert!(text.contains("module=ExampleLib.dll+0x1234"));
    assert!(!text.contains("Alice"));
    assert_eq!(text.matches("peerparty didn't answer 1 kind(s)").count(), 1);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn log_exit_lines_extracts_gaps_from_jsonl_and_unescapes_msg() -> std::io::Result<()> {
    let dir = temp_test_dir("gap-jsonl")?;
    let pid = 42425;
    let existing = dir.join(format!("Example-20261214-010204-{pid}.log"));
    let seed_gap_1 = format_log_line(
        "hook",
        "01:02:04",
        "gap: example/call \"quoted\" C:\\path",
        true,
    );
    let seed_gap_2 = format_log_line("hook", "01:02:04", "gap: other/op", true);
    let seed_plain = "[0.100s t1] not a gap line\r\n";
    let seed_malformed = "{\"ts_ms\":1,\"msg\":\"gap: broken\n";
    fs::write(
        &existing,
        format!("{seed_gap_1}{seed_gap_2}{seed_plain}{seed_malformed}"),
    )?;

    let exe = Path::new("Example.exe");
    log_exit_lines_with_mode(
        &dir,
        exe,
        pid,
        None,
        &["game exited with exit code 0"],
        true,
    );

    let text = fs::read_to_string(&existing)?;
    let parsed: Vec<serde_json::Value> = text
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    let msgs: Vec<&str> = parsed.iter().filter_map(|v| v["msg"].as_str()).collect();
    assert!(
        msgs.contains(&"peerparty didn't answer 2 kind(s) of call this run:"),
        "missing gap summary in {msgs:?}"
    );
    assert!(
        msgs.iter()
            .any(|m| m.starts_with("  gap: example/call \"quoted\"")),
        "missing unescaped gap 1 in {msgs:?}"
    );
    assert!(
        msgs.contains(&"  gap: other/op"),
        "missing gap 2 in {msgs:?}"
    );

    let _ = fs::remove_dir_all(&dir);
    Ok(())
}

#[test]
fn extract_gap_from_line_handles_plain_and_jsonl() {
    assert_eq!(
        extract_gap_from_line("[0.250 t1] gap: steam/foo"),
        Some("steam/foo".to_string())
    );
    assert_eq!(
        extract_gap_from_line(r#"{"ts_ms":250,"tid":1,"level":"warn","msg":"gap: eos/\"bar\""}"#),
        Some("eos/\"bar\"".to_string())
    );
    assert_eq!(
        extract_gap_from_line(r#"{"ts_ms":250,"tid":1,"level":"info","msg":"ordinary"}"#),
        None
    );
    assert_eq!(extract_gap_from_line("{\"ts_ms\":250,\"msg\":"), None);
}

#[test]
fn panic_hook_guard_blocks_reentrancy_and_clears_on_unwind() {
    let mut outer_ran = false;
    let mut inner_ran = false;
    assert!(log_panic_with(|| {
        outer_ran = true;
        assert!(!log_panic_with(|| {
            inner_ran = true;
        }));
    }));
    assert!(outer_ran);
    assert!(!inner_ran);

    let res = std::panic::catch_unwind(|| {
        let _ = log_panic_with(|| panic!("simulated panic inside crash logger"));
    });
    assert!(res.is_err());

    let mut after_unwind = false;
    assert!(log_panic_with(|| {
        after_unwind = true;
    }));
    assert!(after_unwind);
}

#[test]
fn panic_hook_guard_skips_while_inside_shell_note() {
    let mut ran = false;
    {
        let _ = IN_SHELL_NOTE.try_with(|w| w.set(true));
        let _guard = ClearShellNote;
        assert!(!log_panic_with(|| {
            ran = true;
        }));
    }
    assert!(!ran);

    assert!(log_panic_with(|| {
        ran = true;
    }));
    assert!(ran);
}

fn temp_test_dir(tag: &str) -> std::io::Result<PathBuf> {
    let dir = env::temp_dir().join(format!("peerparty-rt-log-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

#[test]
fn prune_logs_keeps_newest_and_preserves_other_entries() -> std::io::Result<()> {
    let dir = temp_test_dir("prune")?;
    for name in [
        "app-20260101-000001-1.log",
        "app-20260101-000002-2.log",
        "app-20260101-000003-3.log",
        "app-20260101-000004-4.log",
        "app-20260101-000005-5.LOG",
    ] {
        fs::write(dir.join(name), "log\n")?;
    }
    let non_log = dir.join("notes.txt");
    let sub_dir = dir.join("nested.log");
    fs::write(&non_log, "keep")?;
    fs::create_dir_all(&sub_dir)?;

    assert_eq!(prune_logs(&dir, 2), 3);
    assert!(non_log.is_file());
    assert!(sub_dir.is_dir());
    assert!(dir.join("app-20260101-000005-5.LOG").is_file());
    assert!(dir.join("app-20260101-000004-4.log").is_file());
    assert!(!dir.join("app-20260101-000001-1.log").exists());
    assert_eq!(prune_logs(&dir, 2), 0);

    let _ = fs::remove_dir_all(&dir);
    Ok(())
}

#[test]
fn prune_logs_returns_zero_for_missing_dir() {
    let missing = env::temp_dir().join(format!("peerparty-rt-log-missing-{}", std::process::id()));
    let _ = fs::remove_dir_all(&missing);
    assert_eq!(prune_logs(&missing, 5), 0);
}

#[test]
fn exit_meaning_and_exit_line_format_known_and_unknown_codes() {
    assert_eq!(exit_meaning(0), Some("normal exit"));
    assert_eq!(exit_meaning(0xC000_0005), Some("crash: access violation"));
    assert_eq!(
        exit_meaning(0xC000_0409),
        Some("crash: fail fast / stack buffer overrun (__fastfail)")
    );
    assert_eq!(exit_meaning(0xC000_0374), Some("crash: heap corruption"));
    assert_eq!(exit_meaning(0xC000_00FD), Some("crash: stack overflow"));
    assert_eq!(
        exit_meaning(0xE06D_7363),
        Some("crash: unhandled C++ exception")
    );
    assert_eq!(exit_meaning(42), None);

    assert_eq!(
        exit_line(None, None),
        "game exited; its exit code couldn't be read"
    );
    assert_eq!(
        exit_line(Some(0), Some(std::time::Duration::from_millis(2500))),
        "game exited after 2.5 s with exit code 0 (0x00000000), normal exit"
    );
    assert_eq!(
        exit_line(Some(0xC000_0005), None),
        "game exited with exit code 3221225477 (0xC0000005), crash: access violation"
    );
    assert_eq!(
        exit_line(Some(7), None),
        "game exited with exit code 7 (0x00000007)"
    );
}

#[test]
fn find_log_matches_exact_pid_suffix() -> std::io::Result<()> {
    let dir = temp_test_dir("find")?;
    let target = dir.join("game-20260101-120000-1234.log");
    let other = dir.join("game-20260101-120001-12345.log");
    fs::write(&target, "target")?;
    fs::write(&other, "other")?;

    assert_eq!(find_log(&dir, 1234), Some(target));
    assert_eq!(find_log(&dir, 123), None);
    assert_eq!(find_log(&dir, 12345), Some(other));

    let _ = fs::remove_dir_all(&dir);
    Ok(())
}

#[test]
fn find_log_for_slot_isolates_shared_pid_and_falls_back_to_legacy() -> std::io::Result<()> {
    let dir = temp_test_dir("find-slot")?;
    let s0 = dir.join("game-20260101-120000-s0-344.log");
    let s1 = dir.join("game-20260101-120000-s1-344.log");
    let s10 = dir.join("game-20260101-120000-s10-344.log");
    let s01 = dir.join("game-20260101-120000-s01-344.log");
    fs::write(&s0, "slot0")?;
    fs::write(&s1, "slot1")?;
    fs::write(&s10, "slot10")?;
    fs::write(&s01, "slot01")?;

    assert_eq!(find_log_for_slot(&dir, 344, Some(0)), Some(s0.clone()));
    assert_eq!(find_log_for_slot(&dir, 344, Some(1)), Some(s1.clone()));
    assert_eq!(find_log_for_slot(&dir, 344, Some(10)), Some(s10));
    // Never silently return another slot's log when the requested slot is missing.
    assert_eq!(find_log_for_slot(&dir, 344, Some(2)), None);
    // Unscoped lookup still finds a log for the PID.
    assert!(find_log(&dir, 344).is_some());

    // When a legacy unslotted log exists, a missing slot falls back to it,
    // while a present slot still prefers its own slotted log.
    let legacy = dir.join("game-s1-20260101-120001-344.log");
    fs::write(&legacy, "legacy")?;
    assert_eq!(find_log_for_slot(&dir, 344, Some(0)), Some(s0));
    assert_eq!(find_log_for_slot(&dir, 344, Some(1)), Some(s1));
    assert_eq!(find_log_for_slot(&dir, 344, Some(2)), Some(legacy));

    // A filename containing `-s1-` in the exe stem before the timestamp is not a slot tag.
    assert!(has_slot_tag("game-20260101-120000-s0"));
    assert!(has_slot_tag("game-1798649288-s12"));
    assert!(!has_slot_tag("game-s1-20260101-120001"));
    assert!(!has_slot_tag("game-20260101-120000"));
    assert!(!has_slot_tag("game-20260101-s"));

    let _ = fs::remove_dir_all(&dir);
    Ok(())
}

#[test]
fn log_exit_for_slot_targets_matching_log_and_creates_slotted_file() -> std::io::Result<()> {
    let dir = temp_test_dir("exit-slot")?;
    let pid = 344;
    let s0 = dir.join(format!("game-20260101-120000-s0-{pid}.log"));
    let s1 = dir.join(format!("game-20260101-120000-s1-{pid}.log"));
    fs::write(&s0, "s0\r\n")?;
    fs::write(&s1, "s1\r\n")?;

    log_exit_for_slot(&dir, Path::new("game.exe"), pid, Some(0), "slot0 exit");
    assert!(fs::read_to_string(&s0)?.contains("slot0 exit"));
    assert!(!fs::read_to_string(&s1)?.contains("slot0 exit"));

    let new_pid = 777;
    log_exit_for_slot(&dir, Path::new("game.exe"), new_pid, Some(2), "slot2 start");
    let created = find_log_for_slot(&dir, new_pid, Some(2));
    assert!(
        created
            .as_ref()
            .and_then(|p| p.file_name())
            .is_some_and(|n| n.to_string_lossy().ends_with(&format!("-s2-{new_pid}.log"))),
        "unexpected created path: {created:?}"
    );
    assert_eq!(find_log_for_slot(&dir, new_pid, Some(3)), None);

    let _ = fs::remove_dir_all(&dir);
    Ok(())
}

#[test]
fn note_recent_appends_and_trims_at_double_keep() -> std::io::Result<()> {
    let dir = temp_test_dir("recent")?;
    let file = dir.join("recent.tsv");
    let keep = 3usize;
    for i in 0..(keep * 2 - 1) {
        note_recent(&file, &format!("100{i}\tgame-{i}.exe"), keep);
    }
    let before = fs::read_to_string(&file)?;
    assert_eq!(before.lines().count(), keep * 2 - 1);

    note_recent(&file, "1005\tgame-5.exe", keep);
    let after = fs::read_to_string(&file)?;
    let lines: Vec<&str> = after.lines().collect();
    assert_eq!(
        lines,
        vec!["1003\tgame-3.exe", "1004\tgame-4.exe", "1005\tgame-5.exe"]
    );
    let leftovers: Vec<_> = fs::read_dir(&dir)?
        .filter_map(Result::ok)
        .filter(|e| e.path().extension().is_some_and(|x| x == "tmp"))
        .collect();
    assert!(leftovers.is_empty(), "unexpected temp files: {leftovers:?}");
    assert!(dir.join("recent.tsv.lock").is_file());

    let _ = fs::remove_dir_all(&dir);
    Ok(())
}

#[test]
fn note_recent_concurrent_trims_leave_no_temp_files() -> std::io::Result<()> {
    let dir = temp_test_dir("recent-concurrent")?;
    let file = dir.join("recent.tsv");
    let threads: Vec<_> = (0..4)
        .map(|t| {
            let f = file.clone();
            std::thread::spawn(move || {
                for i in 0..20 {
                    note_recent(&f, &format!("{t}{i:02}\tgame-{t}-{i}.exe"), 3);
                }
            })
        })
        .collect();
    for handle in threads {
        assert!(handle.join().is_ok());
    }
    let leftovers: Vec<_> = fs::read_dir(&dir)?
        .filter_map(Result::ok)
        .filter(|e| e.path().extension().is_some_and(|x| x == "tmp"))
        .collect();
    assert!(leftovers.is_empty(), "unexpected temp files: {leftovers:?}");
    let text = fs::read_to_string(&file)?;
    assert!(!text.is_empty());

    let _ = fs::remove_dir_all(&dir);
    Ok(())
}

#[test]
fn log_exit_creates_new_log_and_redacts_user_path() -> std::io::Result<()> {
    let dir = temp_test_dir("create")?;
    let pid = 51515;
    log_exit(
        &dir,
        Path::new("SampleGame.exe"),
        pid,
        r"launched from C:\Users\Bob\Games\SampleGame.exe",
    );
    let Some(path) = find_log(&dir, pid) else {
        panic!("expected log_exit to create a log file for pid {pid}");
    };
    let text = fs::read_to_string(&path)?;
    assert!(text.contains("SampleGame.exe"));
    assert!(!text.contains("Bob"));

    let _ = fs::remove_dir_all(&dir);
    Ok(())
}

#[test]
fn format_log_line_jsonl_escapes_and_redacts() {
    let peer = peerparty_base::redact::RedactedIp::from(std::net::Ipv4Addr::new(203, 0, 113, 9));
    let body = format!("peer \"{peer}\" C:\\Users\\Alice\\game.exe\npath\\to\t\u{07}");
    let line = format_log_line("shell", "12:34:56", &body, true);
    assert!(line.ends_with("\"}\n"), "{line}");
    let parsed: serde_json::Value = serde_json::from_str(&line).expect("valid jsonl");
    assert_eq!(parsed["source"], "shell");
    assert_eq!(parsed["level"], "info");
    let tid = parsed["tid"].as_u64().expect("numeric tid");
    assert!(tid > 0, "expected non-zero tid, got {tid}");
    let msg = parsed["msg"].as_str().expect("msg string");
    assert!(!msg.contains("203.0.113.9"), "{msg}");
    assert!(!msg.contains("Alice"), "{msg}");
    assert!(msg.contains("peer-"), "{msg}");
    assert!(msg.contains("path\\to\t\u{07}"), "{msg}");

    for (sample, expected_level) in [
        ("panic on thread ui: boom", "error"),
        (
            "crash details (Windows Event Log): module=ExampleLib.dll+0x1234",
            "error",
        ),
        (
            "game exited after 6.0 s with exit code 3221226505 (0xC0000409), crash: fail fast / stack buffer overrun (__fastfail)",
            "error",
        ),
        ("game exited with exit code 7 (0x00000007)", "error"),
        ("[shell] fatal signal SIGSEGV (11) pid=123", "error"),
        ("gap: example/call", "warn"),
        ("  gap: example/call", "warn"),
        (
            "peerparty didn't answer 1 kind(s) of call this run:",
            "warn",
        ),
        ("game exited; its exit code couldn't be read", "warn"),
        (
            "game exited after 2.5 s with exit code 0 (0x00000000), normal exit",
            "info",
        ),
        ("game exited with exit code 0", "info"),
        ("game exited with exit code 0.", "info"),
        ("game exited with exit code 0, clean shutdown", "info"),
        ("game exited with exit code 01", "error"),
        ("game exited with exit code 0x1", "error"),
    ] {
        let formatted = format_log_line("peerparty", "12:34:57", sample, true);
        let value: serde_json::Value = serde_json::from_str(&formatted).expect("valid jsonl");
        assert_eq!(
            value["level"], expected_level,
            "unexpected level for {sample:?}: {formatted}"
        );
        assert_eq!(value["source"], "peerparty");
        assert_eq!(value["tid"].as_u64(), Some(tid));
    }
}
