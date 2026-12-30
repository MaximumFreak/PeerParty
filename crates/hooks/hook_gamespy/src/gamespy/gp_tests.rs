use super::*;

#[test]
fn contains_ascii_ci_matches_to_ascii_lowercase_contains() {
    let cases = [
        ("", "", true),
        ("Alice", "", true),
        ("", "a", false),
        ("Alice_01", "aLiCe", true),
        ("Alice_01", "01", true),
        ("Alice_01", "alice_01_extra", false),
        ("Alice_01", "bob", false),
        ("Cafe_Éclair", "écl", false),
        ("Cafe_Éclair", "ÉCL", true),
        ("über-Player", "ÜBER", false),
        ("über-Player", "über-p", true),
        ("日本語Tag", "tag", true),
        ("日本語Tag", "語t", true),
    ];
    for (haystack, needle, expected) in cases {
        assert_eq!(
            contains_ascii_ci(haystack, needle),
            expected,
            "haystack={haystack:?} needle={needle:?}"
        );
        let ref_match = haystack
            .to_ascii_lowercase()
            .contains(&needle.to_ascii_lowercase());
        assert_eq!(
            contains_ascii_ci(haystack, needle),
            ref_match,
            "parity mismatch for haystack={haystack:?} needle={needle:?}"
        );
    }
}

#[test]
fn gp_store_search_matches_ascii_ci_across_fields() {
    let mut s = GpStore::new();
    let mut alice = ProfileRecord::for_nick("Alice_One", 10_001, 10_001);
    alice.uniquenick = "UniqHero".to_string();
    alice.email = "Alice@Example.ORG".to_string();
    s.upsert_profile(alice);

    let mut bob = ProfileRecord::for_nick("CaféBob", 10_002, 10_002);
    bob.uniquenick = "Unique_Café".to_string();
    bob.email = "bob@lan.peerparty".to_string();
    s.upsert_profile(bob);

    assert_eq!(s.search("", "", "").len(), 2);
    assert_eq!(s.search("aLiCe", "", "").len(), 1);
    assert_eq!(s.search("ALICE", "hero", "example.org").len(), 1);
    assert_eq!(s.search("alice", "café", "").len(), 0);
    assert_eq!(s.search("caféb", "unique_café", "PEERPARTY").len(), 1);
    assert_eq!(s.search("CAFÉ", "", "").len(), 0);
    assert_eq!(s.search("zzz", "", "").len(), 0);
}

#[test]
fn gp_store_upsert_profile_removes_old_nick_on_rename() {
    let mut s = GpStore::new();
    let mut alice = ProfileRecord::for_nick("AliceOld", 20_001, 20_001);
    alice.uniquenick = "AliceOld".to_string();
    s.upsert_profile(alice.clone());
    assert_eq!(s.by_nick.get("aliceold"), Some(&20_001));

    alice.uniquenick = "AliceNew".to_string();
    s.upsert_profile(alice);
    assert_eq!(s.by_nick.get("aliceold"), None);
    assert_eq!(s.by_nick.get("alicenew"), Some(&20_001));
}

#[test]
fn gp_store_rename_preserves_newer_profile_sharing_old_nick() {
    let mut s = GpStore::new();
    let mut older = ProfileRecord::for_nick("SharedNick", 20_010, 20_010);
    older.uniquenick = "SharedNick".to_string();
    s.upsert_profile(older.clone());

    let mut newer = ProfileRecord::for_nick("sharednick", 20_011, 20_011);
    newer.uniquenick = "sharednick".to_string();
    s.upsert_profile(newer);
    assert_eq!(s.by_nick.get("sharednick"), Some(&20_011));

    // Renaming the older profile must not delete the newer profile's by_nick entry.
    older.uniquenick = "OlderRenamed".to_string();
    s.upsert_profile(older);
    assert_eq!(s.by_nick.get("sharednick"), Some(&20_011));
    assert_eq!(s.by_nick.get("olderrenamed"), Some(&20_010));
}

#[test]
fn gp_store_eviction_preserves_newer_profile_sharing_uniquenick() {
    let mut s = GpStore::new();
    let mut older = ProfileRecord::for_nick("SharedNick", 1, 1);
    older.uniquenick = "SharedNick".to_string();
    s.upsert_profile(older);

    let mut newer = ProfileRecord::for_nick("sharednick", 2, 2);
    newer.uniquenick = "sharednick".to_string();
    s.upsert_profile(newer);
    assert_eq!(s.by_nick.get("sharednick"), Some(&2));

    // Fill past MAX_PROFILES so profile 1 is evicted while profile 2 remains live.
    for pid in 3..=(MAX_PROFILES as u32 + 1) {
        let rec = ProfileRecord::for_nick(&format!("Filler{pid}"), pid, pid);
        s.upsert_profile(rec);
    }

    assert!(!s.profiles.contains_key(&1));
    assert!(s.profiles.contains_key(&2));
    assert_eq!(s.by_nick.get("sharednick"), Some(&2));
}

#[test]
fn gstats_getpd_length_matches_sanitized_emitted_data() {
    let pid = 30_001u32;
    let lid = 7u32;
    {
        let mut s = store().lock();
        s.stats_pd.insert((pid, lid), b"ab\\cd\0ef".to_vec());
    }
    let msg = vec![
        ("getpd".to_string(), String::new()),
        ("pid".to_string(), pid.to_string()),
        ("lid".to_string(), lid.to_string()),
    ];
    let resp = handle_gstats_message(&msg, 123);
    let trimmed = resp.strip_suffix(b"\\final\\").expect("final suffix");
    let pairs = crypto::parse_kv_pairs(trimmed);
    let data = crypto::kv_get(&pairs, "data").expect("data");
    let length = crypto::kv_get(&pairs, "length").expect("length");
    assert_eq!(data, "abcdef");
    assert_eq!(length, "6");
    store().lock().stats_pd.remove(&(pid, lid));
}

#[test]
fn qr_should_accept_only_buddy_sock() {
    assert!(super::super::qr::should_accept_chan(
        super::super::BUDDY_SOCK
    ));
    assert!(!super::super::qr::should_accept_chan("gamespy:other"));
    assert!(!super::super::qr::should_accept_chan(""));
}

#[test]
fn format_and_sanitize_buddy_message_strips_delimiters() {
    let raw = b"hello\\world\0test";
    let body = sanitize_buddy_body(raw);
    assert_eq!(body, "helloworldtest");

    let frame = format_buddy_message(12_345, &body);
    let trimmed = frame.strip_suffix(b"\\final\\").expect("final suffix");
    let pairs = crypto::parse_kv_pairs(trimmed);
    assert_eq!(crypto::kv_get(&pairs, "bm"), Some("1"));
    assert_eq!(crypto::kv_get(&pairs, "f"), Some("12345"));
    assert_eq!(crypto::kv_get(&pairs, "msg"), Some("helloworldtest"));
}

#[test]
fn deliver_buddy_message_drains_once_after_login_and_is_bounded() {
    let mut peer_bytes = [0u8; 16];
    peer_bytes[0..4].copy_from_slice(&0x0042_1337u32.to_le_bytes());
    let peer = PeerId(peer_bytes);
    let expected_pid = profile_id_from_peer(peer).to_string();

    let mut sess = GpcmSession::new();
    deliver_buddy_message(peer, b"ping\\1\0");
    // Before login, messages stay buffered and are not drained yet.
    assert!(sess.drain_buddy_messages().is_empty());

    sess.profile = Some(ProfileRecord::for_nick("Receiver", 40_001, 40_001));
    let first = sess.drain_buddy_messages();
    let matching: Vec<_> = first
        .iter()
        .filter_map(|raw| raw.strip_suffix(b"\\final\\"))
        .map(crypto::parse_kv_pairs)
        .filter(|pairs| crypto::kv_get(pairs, "f") == Some(expected_pid.as_str()))
        .collect();
    assert_eq!(matching.len(), 1);
    assert_eq!(crypto::kv_get(&matching[0], "bm"), Some("1"));
    assert_eq!(crypto::kv_get(&matching[0], "msg"), Some("ping1"));

    // Advancing the cursor prevents duplicate delivery.
    assert!(sess.drain_buddy_messages().is_empty());

    // Pushing more than MAX_BUDDY_INBOX keeps the inbox bounded.
    for i in 0..(MAX_BUDDY_INBOX + 10) {
        deliver_buddy_message(peer, format!("m{i}").as_bytes());
    }
    assert!(store().lock().buddy_inbox.len() <= MAX_BUDDY_INBOX);
}
