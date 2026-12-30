use super::*;

#[test]
fn panic_payload_extracts_str_string_and_other() {
    let s: &str = "static boom";
    assert_eq!(panic_payload(&s), "static boom");
    let owned = String::from("owned boom");
    assert_eq!(panic_payload(&owned), "owned boom");
    let other = 42u32;
    assert_eq!(panic_payload(&other), "<non-string panic>");
}

#[test]
fn format_panic_line_includes_thread_location_and_message() {
    assert_eq!(
        format_panic_line(
            "peerparty-ipc",
            1234,
            Some(("hook/src/ipc.rs", 42, 9)),
            "boom"
        ),
        "panic on thread peerparty-ipc (tid 1234) at hook/src/ipc.rs:42:9: boom"
    );
    assert_eq!(
        format_panic_line("<unnamed>", 7, None, "<non-string panic>"),
        "panic on thread <unnamed> (tid 7) at <unknown>: <non-string panic>"
    );
}

#[test]
fn panic_log_guards_reentrancy_and_file_write() {
    let mut calls = 0;
    assert!(log_panic_with(|| {
        calls += 1;
        // Re-entering while already logging a panic must be skipped.
        assert!(!log_panic_with(|| {
            calls += 100;
        }));
    }));
    assert_eq!(calls, 1);

    // A panic inside the logger must still clear IN_PANIC on unwind.
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = log_panic_with(|| panic!("logger failed"));
    }));
    assert!(log_panic_with(|| {
        calls += 1;
    }));
    assert_eq!(calls, 2);

    // Holding `Log::file` on the current thread must skip logging to avoid self-deadlock.
    {
        let _ = WRITING.try_with(|w| w.set(true));
        let _writing = ClearWriting;
        assert!(!log_panic_with(|| {
            calls += 100;
        }));
    }
    assert_eq!(calls, 2);
    assert!(log_panic_with(|| {
        calls += 1;
    }));
    assert_eq!(calls, 3);
}

struct VecSink {
    bytes: Vec<u8>,
    rotations: usize,
}

impl LogSink for VecSink {
    fn write_bytes(&mut self, bytes: &[u8]) {
        self.bytes.extend_from_slice(bytes);
    }

    fn flush_sink(&mut self) {}

    fn rotate(&mut self) -> bool {
        self.rotations += 1;
        self.bytes.clear();
        true
    }

    fn prev_label(&self) -> String {
        "test.prev.log".into()
    }
}

#[test]
fn async_writer_formats_drains_and_reports_dropped_lines() {
    let (tx, rx) = mpsc::sync_channel(8);
    let written = AtomicU64::new(0);
    let dropped = AtomicU64::new(5);
    tx.send(RawEntry {
        ms: 1234,
        tid: 42,
        body: "first line".into(),
    })
    .unwrap();
    tx.send(RawEntry {
        ms: 2005,
        tid: 42,
        body: "second line".into(),
    })
    .unwrap();
    drop(tx);

    let out = Mutex::new(VecSink {
        bytes: Vec::new(),
        rotations: 0,
    });
    run_writer(&out, rx, &written, &dropped, MAX_SEGMENT_BYTES, false);
    let sink = out.into_inner();
    let text = String::from_utf8(sink.bytes).unwrap();
    assert_eq!(sink.rotations, 0);
    assert!(text.contains("[   1.234 t42   ] first line\r\n"), "{text}");
    assert!(text.contains("[   2.005 t42   ] second line\r\n"), "{text}");
    assert!(
        text.contains("[log] dropped 5 lines while the log writer was busy\r\n"),
        "{text}"
    );
    assert_eq!(dropped.load(Ordering::Relaxed), 0);
    assert_eq!(written.load(Ordering::Relaxed), text.len() as u64);
}

#[test]
fn file_sink_rotates_and_preserves_tail_lines() {
    let dir = std::env::temp_dir().join(format!("peerparty-hook-rot-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("game-123.log");
    let prev = path.with_extension("prev.log");
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .unwrap();
    let sink = Mutex::new(FileSink::new(file, path.clone()));
    let written = AtomicU64::new(0);
    let cap = 120;

    for (ms, msg) in [
        (100, "segment-1 first line padding text"),
        (200, "segment-1 second line padding text"),
        (300, "segment-2 third line padding text"),
        (400, "final-crash-tail-line"),
    ] {
        let entry = format_entry_with_mode(
            &RawEntry {
                ms,
                tid: 7,
                body: msg.into(),
            },
            false,
        );
        write_batch_rotating(&sink, entry.as_bytes(), &written, cap, ms, false);
    }

    assert!(prev.is_file());
    let active_text = std::fs::read_to_string(&path).unwrap();
    assert!(
        active_text.contains("[log] rotated log segment"),
        "{active_text}"
    );
    assert!(
        active_text.contains("final-crash-tail-line"),
        "{active_text}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn jsonl_format_escapes_and_redacts_ips() {
    let peer = peerparty_core::redact::RedactedIp::from(std::net::Ipv4Addr::new(203, 0, 113, 42));
    let entry = RawEntry {
        ms: 1500,
        tid: 99,
        body: format!("gap: peer \"{peer}\" C:\\Users\\Alice\\game.exe\nnext\\tab\t\u{01}"),
    };
    let line = format_entry_with_mode(&entry, true);
    assert!(
        line.starts_with(r#"{"ts_ms":1500,"tid":99,"level":"warn","msg":""#),
        "{line}"
    );
    assert!(line.ends_with("\"}\n"), "{line}");
    assert!(!line.contains("203.0.113.42"), "{line}");
    assert!(!line.contains("Alice"), "{line}");
    assert!(line.contains("\\\"peer-"), "{line}");
    assert!(line.contains("\\nnext\\\\tab\\t\\u0001"), "{line}");

    let err = format_entry_with_mode(
        &RawEntry {
            ms: 2000,
            tid: 1,
            body: "panic on thread main: boom".into(),
        },
        true,
    );
    assert!(err.contains(r#""level":"error""#), "{err}");
}

#[test]
fn current_tid_is_nonzero_and_deterministic() {
    let tid = current_tid();
    assert_ne!(tid, 0);
    assert_eq!(current_tid(), tid);
}

#[test]
fn infer_level_classifies_error_warn_and_info_without_false_positives() {
    for sample in [
        "panic on thread main (tid 1) at foo.rs:1:1: boom",
        "  Panic on thread worker: boom",
        "crash details (Windows Event Log): module=mod.dll+0x1",
        "crash: access violation",
        "fatal error initializing hook",
        "fatal: aborting",
        "error: failed to bind socket",
        "Error failed to open handle",
        "err: invalid state",
        "game exited with exit code 1, crash: access violation",
        "[shell] fatal signal SIGSEGV (11) pid=123",
        "playfab: error: token expired",
        "xboxlive: Error: invalid response",
    ] {
        assert_eq!(
            infer_level(sample),
            "error",
            "expected error for {sample:?}"
        );
    }

    for sample in [
        "gap: steam/FileShare",
        "  gap: xboxlive/query",
        "warn: buffer nearly full",
        "warn fallback active",
        "warning: slow path",
        "warning unexpected field",
        "net: warn: packet dropped",
        "peerparty didn't answer 2 kind(s) of call this run:",
        "xboxlive: request timed out",
        "ipc: request timeout",
        "ipc: timeout (5s)",
        "rallyhere: retry 2/3 after disconnect",
        "ipc: retrying connection",
    ] {
        assert_eq!(infer_level(sample), "warn", "expected warn for {sample:?}");
    }

    for sample in [
        "hook initialized",
        "steam: no error",
        "config: error_mode=off",
        "net: timeout_ms=5000",
        "config: retry_count=3",
        "game exited after 2.5 s with exit code 0 (0x00000000), normal exit",
    ] {
        assert_eq!(infer_level(sample), "info", "expected info for {sample:?}");
    }
}

#[test]
fn throttle_evicts_one_shots_without_resetting_hot_keys() {
    let map: Mutex<HashMap<u64, u64>> = Mutex::new(HashMap::new());
    // Make one hot key with count = 3 (next power of two is 4).
    assert_eq!(throttle(&map, "hot-key", 2), Some(1));
    assert_eq!(throttle(&map, "hot-key", 2), Some(2));
    assert_eq!(throttle(&map, "hot-key", 2), None);
    // Fill remaining slots with one-shot keys.
    for i in 1..MAX_KEYS {
        let k = format!("oneshot-{i}");
        assert_eq!(throttle(&map, &k, 1), Some(1));
    }
    assert_eq!(map.lock().len(), MAX_KEYS);
    // A new key evicts one-shots, leaving hot-key intact at count 3 -> next hit is 4.
    assert_eq!(throttle(&map, "after-cap", 1), Some(1));
    assert_eq!(throttle(&map, "hot-key", 2), Some(4));
}

#[test]
fn throttle_clears_when_all_slots_are_hot_without_starving_new_keys() {
    let map: Mutex<HashMap<u64, u64>> = Mutex::new(HashMap::new());
    for i in 0..MAX_KEYS {
        let k = format!("hot-{i}");
        assert_eq!(throttle(&map, &k, 1), Some(1));
        assert_eq!(throttle(&map, &k, 1), Some(2));
    }
    assert_eq!(map.lock().len(), MAX_KEYS);
    // All slots are hot: table clears so new keys are still logged instead of starving.
    assert_eq!(throttle(&map, "overflow-key", 1), Some(1));
    assert_eq!(map.lock().len(), 1);
}

#[test]
fn throttled_static_logs_first_n_and_powers_of_two_and_respects_busy() {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let mut seen = Vec::new();
    for _ in 0..9 {
        throttled_static(&COUNTER, 3, |n| seen.push(n));
    }
    assert_eq!(seen, vec![1, 2, 3, 4, 8]);

    // Re-entrant call while BUSY is set must be skipped.
    static REENTRANT: AtomicU64 = AtomicU64::new(0);
    let mut inner = 0;
    throttled_static(&REENTRANT, 4, |_| {
        throttled_static(&REENTRANT, 4, |_| inner += 1);
    });
    assert_eq!(inner, 0);
}

#[test]
fn throttled_key_hashes_tuples_without_formatting() {
    let mut seen = Vec::new();
    for _ in 0..5 {
        throttled_key(("test-throttled-key", 42u32, "alpha"), 2, |n| seen.push(n));
    }
    assert_eq!(seen, vec![1, 2, 4]);
}

#[test]
fn gap_hash_deduplicates_and_caps_at_limit() {
    let seen: Mutex<HashSet<u64>> = Mutex::new(HashSet::new());
    assert!(record_gap_hash(&seen, 1, 2));
    assert!(!record_gap_hash(&seen, 1, 2));
    assert!(record_gap_hash(&seen, 2, 2));
    assert!(!record_gap_hash(&seen, 3, 2));
    assert_eq!(seen.lock().len(), 2);
}

#[test]
fn reset_throttle_for_test_clears_sharded_tables() {
    let local = LogState::new();
    let hash = hash_key(&("reset-isolation-key", 99u32));
    let call_shard = &local.calls[(hash as usize) & (SHARDS - 1)];
    let gap_shard = &local.seen_gaps[(hash as usize) & (SHARDS - 1)];
    assert_eq!(throttle_hash(call_shard, hash, 1, MAX_SHARD_KEYS), Some(1));
    assert_eq!(throttle_hash(call_shard, hash, 1, MAX_SHARD_KEYS), Some(2));
    assert!(record_gap_hash(gap_shard, hash, MAX_SHARD_KEYS));
    assert!(!record_gap_hash(gap_shard, hash, MAX_SHARD_KEYS));

    local.reset_throttle_for_test();

    assert_eq!(throttle_hash(call_shard, hash, 1, MAX_SHARD_KEYS), Some(1));
    assert!(record_gap_hash(gap_shard, hash, MAX_SHARD_KEYS));
}

#[test]
fn format_log_name_separates_split_screen_slots_and_preserves_pid_suffix() {
    assert_eq!(
        format_log_name("game", "20261231-030829", None, 344),
        "game-20261231-030829-344.log"
    );
    let s0 = format_log_name("game", "20261231-030829", Some(0), 344);
    let s1 = format_log_name("game", "20261231-030829", Some(1), 344);
    assert_eq!(s0, "game-20261231-030829-s0-344.log");
    assert_eq!(s1, "game-20261231-030829-s1-344.log");
    assert_ne!(s0, s1);
    assert!(s0.ends_with("-344.log") && s1.ends_with("-344.log"));
}
