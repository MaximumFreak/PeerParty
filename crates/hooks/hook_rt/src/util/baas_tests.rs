use super::*;

#[test]
fn host_rules_match_apex_suffix_exclusion_and_custom_override() {
    let rules = HostRules {
        apexes: &["example.io"],
        suffixes: &[".example.io"],
        excluded: &["telemetry.example.io", "*.telemetry.example.io"],
    };
    let custom = parse_config_hosts(
        r#"{"hosts":["telemetry.example.io","*.private.test:443","bad host","*.tld"]}"#,
    );
    assert_eq!(custom, ["telemetry.example.io", "*.private.test"]);
    assert!(rules.matches("EXAMPLE.IO:443", &[]));
    assert!(rules.matches("api.example.io.", &[]));
    assert!(!rules.matches("telemetry.example.io", &[]));
    assert!(!rules.matches("sub.telemetry.example.io", &[]));
    assert!(rules.matches("telemetry.example.io", &custom));
    assert!(!rules.matches("sub.telemetry.example.io", &custom));
    assert!(rules.matches("eu.private.test", &custom));
    assert!(!rules.matches("private.test", &custom));
}

#[test]
fn parse_config_hosts_rejects_oversized_and_malformed_input() {
    let huge = format!(r#"{{"hosts":["{}"]}}"#, "a".repeat(MAX_CONFIG_BYTES + 16));
    assert!(parse_config_hosts(&huge).is_empty());
    assert!(parse_config_hosts("not json").is_empty());
    assert_eq!(sanitize_pattern(""), None);
    assert_eq!(sanitize_pattern("*.bad.*.host"), None);
    assert_eq!(sanitize_pattern("bad/path.test"), None);
}

#[test]
fn dir_tree_has_sdk_checks_root_unity_and_godot_layouts() {
    let base = std::env::temp_dir().join(format!("peerparty-baas-detect-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    assert!(!dir_tree_has_sdk(&base, DetectedSdk::Nakama));

    let managed = base.join("Game_Data").join("Managed");
    std::fs::create_dir_all(&managed).unwrap();
    std::fs::write(managed.join("Nakama.dll"), b"").unwrap();
    assert!(dir_tree_has_sdk(&base, DetectedSdk::Nakama));

    let _ = std::fs::remove_dir_all(&base);
    let plugins = base.join("Game_Data").join("Plugins");
    std::fs::create_dir_all(&plugins).unwrap();
    std::fs::write(plugins.join("normcore.dll"), b"").unwrap();
    assert!(dir_tree_has_sdk(&base, DetectedSdk::Normcore));

    let _ = std::fs::remove_dir_all(&base);
    let godot = base.join("data_Sample_windows_x86_64");
    std::fs::create_dir_all(&godot).unwrap();
    std::fs::write(godot.join("Nakama.dll"), b"").unwrap();
    assert!(dir_tree_has_sdk(&base, DetectedSdk::Nakama));

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn search_hub_delivers_early_results_and_cleans_up_on_drop() {
    static HUB: std::sync::OnceLock<SearchHub> = std::sync::OnceLock::new();
    let hub = HUB.get_or_init(|| SearchHub::new("test.search_hub.early"));

    let waiter = hub.register(10);
    assert!(hub.has_waiter(10));
    drop(waiter);
    assert!(!hub.has_waiter(10));

    let mut lobby = Lobby::new("test-ns");
    lobby.id = "early-1".into();
    hub.complete(20, vec![lobby]);
    let got = hub
        .register(20)
        .recv_timeout(Duration::from_millis(50))
        .unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].id, "early-1");
}

#[test]
fn search_hub_prunes_expired_early_entries_and_evicts_oldest() {
    static HUB: std::sync::OnceLock<SearchHub> = std::sync::OnceLock::new();
    let hub = HUB.get_or_init(|| {
        SearchHub::with_limits("test.search_hub.evict", 4, 2, Duration::from_secs(60))
    });

    let mut l1 = Lobby::new("ns");
    l1.id = "first".into();
    let mut l2 = Lobby::new("ns");
    l2.id = "second".into();
    let mut l3 = Lobby::new("ns");
    l3.id = "third".into();
    hub.complete(1, vec![l1]);
    std::thread::sleep(Duration::from_millis(5));
    hub.complete(2, vec![l2]);
    std::thread::sleep(Duration::from_millis(5));
    hub.complete(3, vec![l3]);

    // Entry 1 should have been evicted as oldest; 2 and 3 remain.
    let r1 = hub.register(1).recv_timeout(Duration::from_millis(10));
    assert!(r1.is_err());
    assert_eq!(
        hub.register(2)
            .recv_timeout(Duration::from_millis(10))
            .unwrap()[0]
            .id,
        "second"
    );
    assert_eq!(
        hub.register(3)
            .recv_timeout(Duration::from_millis(10))
            .unwrap()[0]
            .id,
        "third"
    );

    // Verify TTL pruning on register using a short-lived hub.
    static TTL_HUB: std::sync::OnceLock<SearchHub> = std::sync::OnceLock::new();
    let ttl_hub = TTL_HUB.get_or_init(|| {
        SearchHub::with_limits("test.search_hub.ttl", 4, 2, Duration::from_millis(15))
    });
    let mut old = Lobby::new("ns");
    old.id = "stale".into();
    ttl_hub.complete(99, vec![old]);
    std::thread::sleep(Duration::from_millis(30));
    assert!(
        ttl_hub
            .register(99)
            .recv_timeout(Duration::from_millis(10))
            .is_err()
    );
}

#[test]
fn search_hub_lazy_ttl_prunes_at_cap_and_checks_ttl_on_lookup() {
    let ttl = Duration::from_secs(10);
    let age = Duration::from_secs(11);
    let backdate = |hub: &SearchHub, id: u64| {
        let mut st = lock_ordered(&hub.inner, LockLevel::SdkState, hub.name);
        let Some((ts, _)) = st.early.get_mut(&id) else {
            panic!("expected early entry {id}");
        };
        let Some(past) = ts.checked_sub(age) else {
            panic!("monotonic clock too close to epoch to backdate by {age:?}");
        };
        *ts = past;
        if let Some(exp) = past.checked_add(hub.early_ttl) {
            st.note_early_expire(exp);
        }
    };

    let hub = SearchHub::with_limits("test.search_hub.lazy_ttl", 4, 2, ttl);
    let mut expired = Lobby::new("ns");
    expired.id = "expired".into();
    hub.complete(10, vec![expired]);
    backdate(&hub, 10);

    let mut fresh1 = Lobby::new("ns");
    fresh1.id = "fresh1".into();
    let mut fresh2 = Lobby::new("ns");
    fresh2.id = "fresh2".into();
    hub.complete(11, vec![fresh1]);
    hub.complete(12, vec![fresh2]);

    let got_expired = hub.wait_timeout(10, Duration::from_millis(10));
    assert!(got_expired.is_none());
    let got1 = hub.wait_timeout(11, Duration::from_millis(10));
    assert_eq!(
        got1.as_ref().and_then(|v| v.first()).map(|l| l.id.as_str()),
        Some("fresh1")
    );
    let got2 = hub.wait_timeout(12, Duration::from_millis(10));
    assert_eq!(
        got2.as_ref().and_then(|v| v.first()).map(|l| l.id.as_str()),
        Some("fresh2")
    );

    // Direct lookup rejects an expired entry even before the cache reaches capacity.
    let mut stale = Lobby::new("ns");
    stale.id = "stale".into();
    hub.complete(20, vec![stale]);
    backdate(&hub, 20);
    assert!(hub.wait_timeout(20, Duration::from_millis(10)).is_none());
}

#[test]
fn search_hub_prunes_stale_waiter_order_entries() {
    let hub = SearchHub::with_limits("test.search_hub.order_bound", 4, 4, Duration::from_secs(5));
    for id in 1..=32u64 {
        let (tx, _rx) = mpsc::channel();
        let _ = hub.take_early_or_register(id, tx);
        hub.complete(id, Vec::new());
    }
    let st = lock_ordered(&hub.inner, LockLevel::SdkState, hub.name);
    assert!(
        st.waiter_order.len() <= 8,
        "waiter_order leaked: {}",
        st.waiter_order.len()
    );
}

#[test]
fn search_hub_early_retain_gate_skips_unexpired_and_advances_on_partial_expiry() {
    let ttl = Duration::from_secs(10);
    let hub = SearchHub::with_limits("test.search_hub.early_gate", 4, 4, ttl);
    let now = Instant::now();
    let Some(t0) = now.checked_sub(Duration::from_secs(20)) else {
        panic!("monotonic clock too close to epoch");
    };
    let t1 = t0 + Duration::from_secs(3);

    let mut st = lock_ordered(&hub.inner, LockLevel::SdkState, hub.name);
    // Empty early stays None across prune_early.
    assert!(st.early.is_empty());
    assert_eq!(st.next_early_expire, None);
    st.prune_early(t0, ttl);
    assert!(st.early.is_empty());
    assert_eq!(st.next_early_expire, None);

    // Unexpired fast-path preserves entry and cached deadline.
    st.early.insert(1, (t0, Vec::new()));
    st.note_early_expire(t0 + ttl);
    st.prune_early(t0 + Duration::from_secs(4), ttl);
    assert_eq!(st.early.len(), 1);
    assert_eq!(st.next_early_expire, Some(t0 + ttl));

    // Exact boundary expiry evicts entry and clears next_early_expire.
    st.prune_early(t0 + ttl, ttl);
    assert!(st.early.is_empty());
    assert_eq!(st.next_early_expire, None);

    // Partial expiry advances next_early_expire to the next remaining entry.
    st.early.insert(1, (t0, Vec::new()));
    st.note_early_expire(t0 + ttl);
    st.early.insert(2, (t1, Vec::new()));
    st.note_early_expire(t1 + ttl);
    assert_eq!(st.early.len(), 2);
    assert_eq!(st.next_early_expire, Some(t0 + ttl));

    st.prune_early(t0 + ttl, ttl);
    assert_eq!(st.early.len(), 1);
    assert!(st.early.contains_key(&2));
    assert_eq!(st.next_early_expire, Some(t1 + ttl));

    st.prune_early(t1 + ttl, ttl);
    assert!(st.early.is_empty());
    assert_eq!(st.next_early_expire, None);
}

#[test]
fn bounded_fifo_insert_updates_in_place_and_evicts_at_cap() {
    let mut map = HashMap::new();
    let mut order = VecDeque::new();
    bounded_fifo_insert(&mut map, &mut order, "a", 1, 0, true);
    assert!(map.is_empty() && order.is_empty());

    bounded_fifo_insert(&mut map, &mut order, "a", 1, 2, false);
    bounded_fifo_insert(&mut map, &mut order, "b", 2, 2, false);
    // Update without refresh keeps FIFO order.
    bounded_fifo_insert(&mut map, &mut order, "a", 10, 2, false);
    assert_eq!(map.get("a"), Some(&10));
    assert_eq!(order.iter().copied().collect::<Vec<_>>(), vec!["a", "b"]);
    // Update with refresh moves key to back.
    bounded_fifo_insert(&mut map, &mut order, "a", 20, 2, true);
    assert_eq!(map.get("a"), Some(&20));
    assert_eq!(order.iter().copied().collect::<Vec<_>>(), vec!["b", "a"]);
    // Insert at cap evicts oldest ("b").
    bounded_fifo_insert(&mut map, &mut order, "c", 3, 2, false);
    assert!(!map.contains_key("b"));
    assert_eq!(map.get("a"), Some(&20));
    assert_eq!(map.get("c"), Some(&3));
    assert_eq!(order.iter().copied().collect::<Vec<_>>(), vec!["a", "c"]);
}

#[test]
fn contains_ascii_ci_handles_empty_mixed_case_and_utf8() {
    assert!(contains_ascii_ci("", ""));
    assert!(contains_ascii_ci("hello", ""));
    assert!(!contains_ascii_ci("ab", "abc"));
    assert!(contains_ascii_ci("MyGame_Data", "game_data"));
    assert!(contains_ascii_ci("caf\u{00e9}_SDK", "sdk"));
    assert!(!contains_ascii_ci("caf\u{00e9}", "CAF\u{00c9}"));
}

#[test]
fn dir_tree_has_sdk_finds_sdk_past_64_sibling_files() {
    let base = std::env::temp_dir().join(format!("peerparty-baas-many-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let managed = base.join("Game_Data").join("Managed");
    std::fs::create_dir_all(&managed).unwrap();
    for i in 0..100 {
        std::fs::write(base.join(format!("sibling_{i:03}.txt")), b"").unwrap();
    }
    std::fs::write(managed.join("Nakama.dll"), b"").unwrap();
    assert!(dir_tree_has_sdk(&base, DetectedSdk::Nakama));
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn join_hub_cleans_up_on_drop_and_wakes_all_waiters() {
    static HUB: std::sync::OnceLock<JoinHub> = std::sync::OnceLock::new();
    let hub = HUB.get_or_init(|| JoinHub::new("test.join_hub.basic"));

    {
        let _w = hub.register("drop-lobby");
        assert!(hub.has_waiter("drop-lobby"));
        assert_eq!(hub.len(), 1);
    }
    assert!(!hub.has_waiter("drop-lobby"));
    assert!(hub.is_empty());

    let w1 = hub.register("wake-lobby");
    let w2 = hub.register("wake-lobby");
    assert_eq!(hub.waiter_count("wake-lobby"), 2);
    hub.complete("wake-lobby", JoinResult::Ok);
    assert_eq!(
        w1.recv_timeout(Duration::from_millis(50)),
        Ok(JoinResult::Ok)
    );
    assert_eq!(
        w2.recv_timeout(Duration::from_millis(50)),
        Ok(JoinResult::Ok)
    );
    assert!(hub.is_empty());
}

#[test]
fn join_hub_evicts_oldest_lobby_and_oldest_waiter_fifo() {
    static HUB: std::sync::OnceLock<JoinHub> = std::sync::OnceLock::new();
    let hub = HUB.get_or_init(|| JoinHub::with_limits("test.join_hub.evict", 3, 2));

    let lobby_guards: Vec<_> = (0..=3)
        .map(|i| hub.register(&format!("lobby-{i}")))
        .collect();
    assert_eq!(hub.len(), 3);
    assert!(!hub.has_waiter("lobby-0"));
    assert!(hub.has_waiter("lobby-1"));
    assert!(hub.has_waiter("lobby-3"));
    drop(lobby_guards);
    assert!(hub.is_empty());

    let g1 = hub.register("same");
    let g2 = hub.register("same");
    let g3 = hub.register("same");
    let tokens = hub.waiter_tokens("same");
    assert_eq!(tokens, vec![g2.token(), g3.token()]);
    assert!(!tokens.contains(&g1.token()));
    drop((g1, g2, g3));
    assert!(hub.is_empty());
}
