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
