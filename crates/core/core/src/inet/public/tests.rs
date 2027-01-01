use super::*;

fn blobs() -> ([u8; 8], [u8; 48], [u8; 48]) {
    (
        super::super::crypto::random_array(),
        super::super::crypto::random_array(),
        super::super::crypto::random_array(),
    )
}

#[test]
fn adverts_verify_and_tampering_fails() {
    let k = IdentityKey::generate();
    let (room, a, b) = blobs();
    let ad = advert(&k, &room, &a, &b, b"details");
    let (info, key) = open_advert(&ad, &room, &a, &b).expect("verifies");
    assert_eq!((info, key), (&b"details"[..], k.public()));
    // Any flipped bit anywhere fails.
    for i in 0..ad.len() {
        for bit in [0x01u8, 0x80] {
            let mut t = ad.clone();
            t[i] ^= bit;
            assert!(
                open_advert(&t, &room, &a, &b).is_none(),
                "byte {i} bit {bit:#x}"
            );
        }
    }
    // Another session (either blob), another room, the sides swapped, a trailing or
    // missing byte: refused.
    let (room2, a2, b2) = blobs();
    assert!(open_advert(&ad, &room, &a2, &b).is_none());
    assert!(open_advert(&ad, &room, &a, &b2).is_none());
    assert!(open_advert(&ad, &room2, &a, &b).is_none());
    assert!(open_advert(&ad, &room, &b, &a).is_none());
    let mut long = ad.clone();
    long.push(0);
    assert!(open_advert(&long, &room, &a, &b).is_none());
    assert!(open_advert(&ad[..ad.len() - 1], &room, &a, &b).is_none());
    // Someone else's key in place of the signer's.
    let other = IdentityKey::generate().public();
    let mut swapped = ad.clone();
    let at = 2 + b"details".len();
    swapped[at..at + KEY_LEN].copy_from_slice(&other);
    assert!(open_advert(&swapped, &room, &a, &b).is_none());
}

#[test]
fn names_are_cleaned() {
    assert_eq!(sanitize_name("  Robin \t the\nGreat "), "Robin the Great");
    assert_eq!(sanitize_name("a\u{202E}b\u{200B}c\u{0007}"), "abc");
    assert_eq!(sanitize_name(&"x".repeat(100)).chars().count(), MAX_NAME);
    assert_eq!(sanitize_name("203.0.113.9"), "Player");
    assert_eq!(sanitize_name("host 10.0.0.1:27015"), "Player");
    assert_eq!(sanitize_name("\u{200B}\u{200B}"), "Player");
    assert_eq!(sanitize_name("Ünïcødé ✓"), "Ünïcødé ✓");
}

#[test]
fn our_name_is_never_the_user_name() {
    let n = our_name(None, "abcd-ef01-2345-6789");
    assert_eq!(n, "Player-abcd");
    if let Some(u) = crate::sys::user_name() {
        assert_ne!(n, u);
    }
    assert_eq!(our_name(Some("  "), "abcd"), "Player-abcd");
    assert_eq!(our_name(Some("1.2.3.4"), "abcd"), "Player");
    assert_eq!(our_name(None, "éαβγδ"), "Player-éαβγ");
}

#[test]
fn fingerprints_normalize() {
    let k = IdentityKey::generate();
    let fp = k.fingerprint();
    assert_eq!(fp.len(), 19);
    assert_eq!(
        normalize_fingerprint(&fp.to_uppercase().replace('-', "")),
        Some(fp.clone())
    );
    assert_eq!(normalize_fingerprint("xyz"), None);
    assert_eq!(normalize_fingerprint("0123456789abcdeg"), None);
}

#[test]
fn keys_persist() {
    let dir = std::env::temp_dir().join(format!("pp-pubkey-{}", std::process::id()));
    let p = dir.join("k.ed25519");
    let a = IdentityKey::load_or_create(&p);
    let b = IdentityKey::load_or_create(&p);
    assert_eq!(a.public(), b.public());
    assert_eq!(
        IdentityKey::from_text(&format!("{}\r\n", std::fs::read_to_string(&p).unwrap()))
            .map(|k| k.public()),
        Some(a.public())
    );
    // A file that reads as something else is kept aside, and a new key takes its place.
    std::fs::write(&p, "not a key").unwrap();
    let c = IdentityKey::load_or_create(&p);
    assert_ne!(c.public(), a.public());
    assert_eq!(
        std::fs::read_to_string(dir.join("k.bad")).unwrap(),
        "not a key"
    );
    assert_eq!(IdentityKey::load_or_create(&p).public(), c.public());
    // One that is there but can't be read (here a folder) isn't written over.
    let locked = dir.join("locked.ed25519");
    std::fs::create_dir_all(&locked).unwrap();
    let d = IdentityKey::load_or_create(&locked);
    assert!(locked.is_dir(), "left as it was");
    assert_ne!(
        IdentityKey::load_or_create(&locked).public(),
        d.public(),
        "a key for one run each time"
    );
    assert_eq!(
        std::fs::read_dir(&dir).unwrap().count(),
        3,
        "no temporary files left"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn block_list_file_round_trips_and_is_shared() {
    let dir = std::env::temp_dir().join(format!("pp-blocks-{}", std::process::id()));
    let p = dir.join("blocked.txt");
    let a = Blocklist::open(Some(p.clone()));
    let fp = IdentityKey::generate().fingerprint();
    assert!(a.add(&fp, "Griefer\n#x").unwrap());
    assert!(!a.add(&fp.to_uppercase(), "again").unwrap());
    assert!(a.is_blocked(&fp));
    // Another copy reads the same file.
    let b = Blocklist::open(Some(p.clone()));
    assert!(b.is_blocked(&fp));
    assert_eq!(b.list()[0].0, fp);
    assert!(a.add("not a fingerprint", "").is_err());
    assert!(a.remove(&fp).unwrap());
    assert!(!a.is_blocked(&fp));
    std::thread::sleep(Duration::from_millis(50));
    let _ = std::fs::write(&p, format!("garbage\n{fp} # hand-edited\n"));
    // As if the 2 s between looks at the file had passed.
    b.st.lock().poll.checked = None;
    assert!(b.refresh(), "the edit was seen");
    assert!(b.is_blocked(&fp), "{:?}", b.list());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn keys_met_before_are_remembered() {
    let p = Pins::in_memory();
    let (k1, k2) = (
        IdentityKey::generate().public(),
        IdentityKey::generate().public(),
    );
    p.remember(PeerId::of_key(&k1), &k1);
    p.remember(PeerId::of_key(&k1), &k1);
    p.remember(PeerId::of_key(&k2), &k2);
    assert!(p.knows_key(&k1) && p.knows_key(&k2));
    assert!(!p.knows_key(&IdentityKey::generate().public()));
}

#[test]
fn the_key_file_stops_growing_and_a_full_list_keeps_nobody_out() {
    let dir = std::env::temp_dir().join(format!("pp-pins-{}", std::process::id()));
    let path = dir.join("keys.txt");
    let p = Pins::open(Some(path.clone()));
    let k = IdentityKey::generate().public();
    for _ in 0..MAX_PINS {
        p.remember(PeerId::random(), &k);
    }
    let late = IdentityKey::generate().public();
    p.remember(PeerId::of_key(&late), &late);
    assert!(
        p.knows_key(&late),
        "past the file's limit a key is still remembered for the session"
    );
    let lines = std::fs::read_to_string(&path).unwrap().lines().count();
    assert_eq!(lines, MAX_PINS, "the file stops growing");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Pins come from memory once the file is read, and take in what another copy adds
/// to it when the file changes (`refresh`).
#[test]
fn pins_are_read_once_and_again_when_the_file_changes() {
    let dir = std::env::temp_dir().join(format!("pp-pins-reload-{}", std::process::id()));
    let path = dir.join("keys.txt");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let (k1, k2, k3) = (
        IdentityKey::generate().public(),
        IdentityKey::generate().public(),
        IdentityKey::generate().public(),
    );
    let line = |k: &[u8; KEY_LEN]| format!("{} {}\n", PeerId::of_key(k).hex(), hex(k));
    std::fs::write(&path, line(&k1)).unwrap();
    let p = Pins::open(Some(path.clone()));
    assert!(p.knows_key(&k1));
    // Another copy adds a key: not known until the file is looked at again.
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        f.write_all(line(&k2).as_bytes()).unwrap();
        f.set_modified(SystemTime::now() + Duration::from_secs(60))
            .unwrap();
    }
    assert!(!p.knows_key(&k2), "answered from memory, not the file");
    assert!(p.refresh());
    assert!(p.knows_key(&k1) && p.knows_key(&k2));
    assert!(!p.refresh(), "looked at a moment ago");
    // What we remember goes to the file, after what was there.
    p.remember(PeerId::of_key(&k3), &k3);
    let text = std::fs::read_to_string(&path).unwrap();
    assert_eq!(text, format!("{}{}{}", line(&k1), line(&k2), line(&k3)));
    // And a file gone doesn't make us forget.
    std::fs::remove_file(&path).unwrap();
    assert!(p.knows_key(&k1) && p.knows_key(&k2) && p.knows_key(&k3));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The mesh's hello: an id is proved by the key it is the hash of, for one
/// connection and one other side.
#[test]
fn a_hello_is_proved_only_by_its_own_key_for_this_connection() {
    let (ann, ben, eve) = (
        IdentityKey::generate(),
        IdentityKey::generate(),
        IdentityKey::generate(),
    );
    let id = |k: &IdentityKey| PeerId::of_key(&k.public());
    let (na, nb) = ([1u8; 16], [2u8; 16]);
    let sig = ann.sign_hello("game", (id(&ann), &na), (id(&ben), &nb));
    let ok = |key: &IdentityKey,
              sig: &[u8; SIG_LEN],
              game: &str,
              signer: (PeerId, &[u8; 16]),
              verifier: (PeerId, &[u8; 16])| {
        hello_proves(&key.public(), sig, game, signer, verifier)
    };
    assert!(ok(&ann, &sig, "game", (id(&ann), &na), (id(&ben), &nb)));
    // Another connection (either number differs), another game, another listener.
    assert!(!ok(
        &ann,
        &sig,
        "game",
        (id(&ann), &[9; 16]),
        (id(&ben), &nb)
    ));
    assert!(!ok(
        &ann,
        &sig,
        "game",
        (id(&ann), &na),
        (id(&ben), &[9; 16])
    ));
    assert!(!ok(&ann, &sig, "other", (id(&ann), &na), (id(&ben), &nb)));
    assert!(!ok(&ann, &sig, "game", (id(&ann), &na), (id(&eve), &nb)));
    // Eve with her own key, saying she is Ann: the id isn't her key's.
    let forged = eve.sign_hello("game", (id(&ann), &na), (id(&ben), &nb));
    assert!(!ok(&eve, &forged, "game", (id(&ann), &na), (id(&ben), &nb)));
    // Eve with Ann's public key and her own signature.
    assert!(!ok(&ann, &forged, "game", (id(&ann), &na), (id(&ben), &nb)));
}

#[test]
fn rate_limit_buckets() {
    let mut r = RateLimit::new(5.0, 2.0);
    let t = Instant::now();
    let ip: IpAddr = "203.0.113.1".parse().unwrap();
    assert_eq!((0..10).filter(|_| r.allow(ip, t)).count(), 5);
    assert!(r.allow("203.0.113.2".parse().unwrap(), t));
    assert!(r.allow(ip, t + Duration::from_millis(600)));
    assert!(!r.allow(ip, t + Duration::from_millis(600)));
    // Flooded with addresses, the table stays bounded.
    for i in 0..20_000u32 {
        r.allow(IpAddr::V4(i.into()), t);
    }
    assert!(r.tracked() <= MAX_TRACKED);
    // Every address of one IPv6 /64 shares a bucket; another /64 has its own.
    let mut r = RateLimit::new(5.0, 2.0);
    let n = (0..10u16)
        .filter(|i| r.allow(format!("2001:db8:1:2::{i:x}").parse().unwrap(), t))
        .count();
    assert_eq!(n, 5);
    assert!(r.allow("2001:db8:1:3::1".parse().unwrap(), t));
    assert_eq!(limit_key("::ffff:203.0.113.1".parse().unwrap()), ip);
}

#[test]
fn blocklist_clear_and_add_many_are_single_write_and_preserve_order() {
    let dir = std::env::temp_dir().join(format!("pp-blocklist-batch-{}", std::process::id()));
    let path = dir.join("blocked.txt");
    let _ = std::fs::remove_dir_all(&dir);
    let bl = Blocklist::open(Some(path.clone()));
    let entries = vec![
        ("bbbb-2222-2222-2222".to_string(), "second".to_string()),
        ("aaaa-1111-1111-1111".to_string(), "first".to_string()),
        ("AAAA111111111111".to_string(), "dup".to_string()),
        ("not-a-fp".to_string(), "invalid".to_string()),
    ];
    assert!(bl.add_many(&[]).unwrap().is_empty());
    let skipped = bl.add_many(&entries).unwrap();
    assert_eq!(skipped.len(), 1);
    assert_eq!(skipped[0].0, "not-a-fp");
    assert_eq!(bl.len(), 2);
    assert!(bl.is_blocked("aaaa-1111-1111-1111") && bl.is_blocked("bbbb-2222-2222-2222"));

    let removed = bl.clear().unwrap();
    assert_eq!(
        removed,
        vec![
            ("aaaa-1111-1111-1111".into(), "first".into()),
            ("bbbb-2222-2222-2222".into(), "second".into())
        ]
    );
    assert!(bl.is_empty());
    // Re-opening from disk confirms the single write persisted cleanly.
    assert!(Blocklist::open(Some(path)).is_empty());
    // Rollback check: an unwritable path (child of an existing regular file) restores state.
    let blocker_file = dir.join("not-a-dir");
    std::fs::write(&blocker_file, "x").unwrap();
    let bad_bl = Blocklist::open(Some(blocker_file.join("blocked.txt")));
    assert!(
        bad_bl
            .add_many(&[("cccc-3333-3333-3333".into(), "fail".into())])
            .is_err()
    );
    assert!(
        bad_bl.is_empty(),
        "failed add_many must roll back in-memory state"
    );
    assert!(bad_bl.add("cccc-3333-3333-3333", "fail").is_err());
    assert!(
        bad_bl.is_empty(),
        "failed add must roll back in-memory state"
    );
    let dir_as_file = dir.join("is-a-dir");
    std::fs::create_dir_all(&dir_as_file).unwrap();
    let dir_bl = Blocklist::open(Some(dir_as_file));
    dir_bl
        .st
        .lock()
        .set
        .insert("dddd-4444-4444-4444".into(), "keep".into());
    assert!(dir_bl.remove("dddd-4444-4444-4444").is_err());
    assert!(
        dir_bl.is_blocked("dddd-4444-4444-4444"),
        "failed remove must roll back in-memory state"
    );
    // Atomic save must not leave stale .tmp siblings behind (even after failed rename).
    let leftovers: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
        .collect();
    assert!(
        leftovers.is_empty(),
        "unexpected temp files left behind: {leftovers:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
