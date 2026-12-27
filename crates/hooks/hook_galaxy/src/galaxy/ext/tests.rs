use super::chat::{
    MAX_CHAT_HISTORY, call_chat_message_at_for_test, longest, push_history, room_of, showing,
};
use super::social::{id_token_for, token};
use super::utils::web_url;
use super::*;
use peerparty_hook_rt::util::encoding::base64url as b64url;

#[test]
fn only_plain_web_addresses_open_a_browser() {
    assert!(web_url("https://www.gog.com/game/x?a=1&b=2"));
    assert!(web_url("HTTP://example.com"));
    assert!(!web_url("file:///C:/Windows/System32/calc.exe"));
    assert!(!web_url("https://a.com\" /select,C:/x"));
    assert!(!web_url("https://a.com x"));
    assert!(!web_url("http://"));
}

#[test]
fn chat_rooms_are_the_same_on_both_sides() {
    assert_eq!(room_of(5, 9), room_of(9, 5));
    assert_ne!(room_of(5, 9), room_of(5, 10));
    assert_eq!(room_of(1, 2) & 1, 1);
}

#[test]
fn id_tokens_are_jwts() {
    assert_eq!(b64url(b"Man"), "TWFu");
    assert_eq!(b64url(b"Ma"), "TWE");
    assert_eq!(b64url(b"M"), "TQ");
    let t = token("id");
    assert_eq!(t.matches('.').count(), 2);

    let clean = id_token_for(42, "P1\n\r\t\"\\x\x07", 1_000);
    let expected_body =
        b64url(br#"{"iss":"peerparty","sub":"42","name":"P1x","iat":1000,"exp":87400}"#);
    let parts: Vec<&str> = clean.split('.').collect();
    assert_eq!(parts.len(), 3);
    assert_eq!(parts[1], expected_body);
    assert_eq!(parts[2], "");
}

#[test]
fn b64url_matches_rfc_4648_and_full_byte_range() {
    for (plain, enc) in [
        ("", ""),
        ("f", "Zg"),
        ("fo", "Zm8"),
        ("foo", "Zm9v"),
        ("foob", "Zm9vYg"),
        ("fooba", "Zm9vYmE"),
        ("foobar", "Zm9vYmFy"),
    ] {
        assert_eq!(b64url(plain.as_bytes()), enc);
    }
    let full: Vec<u8> = (0u8..=255).collect();
    let got = b64url(&full);
    assert!(!got.contains('='));
    assert!(!got.contains('+'));
    assert!(!got.contains('/'));
    assert_eq!(
        peerparty_hook_rt::util::encoding::base64_decode(&got),
        Some(full)
    );
    assert_eq!(b64url(&[0xfb]), "-w");
    assert_eq!(b64url(&[0xfb, 0xff]), "-_8");
    assert_eq!(b64url(&[0xfb, 0xef, 0xff]), "--__");
}

#[test]
fn stats_round_trip_through_their_file() {
    let dir = std::env::temp_dir().join(format!("peerparty-galaxy-stats-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut st = Stats {
        loaded: true,
        ..Default::default()
    };
    st.ints.insert("kills".into(), 7);
    st.floats.insert("distance".into(), 1.5);
    st.rates.insert("rate".into(), (3.0, 2.0));
    st.achievements.insert("first blood".into(), 1234);
    st.achievements.insert("locked".into(), 0);
    assert!(save_to(Some(&dir), &st));
    let mut back = Stats::default();
    load_from(Some(&dir), &mut back);
    assert_eq!(back.ints, st.ints);
    assert_eq!(back.floats, st.floats);
    assert_eq!(back.rates, st.rates);
    assert_eq!(back.achievements, st.achievements);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn names_stay_one_path_component() {
    assert_eq!(safe("../save.dat").as_deref(), Some(".._save.dat"));
    assert_eq!(safe("a\\b:c").as_deref(), Some("a_b_c"));
    assert_eq!(safe(".."), None);
    assert_eq!(safe(""), None);
}

#[test]
fn push_history_caps_at_max_and_longest_computes_nul_length() {
    let mut x = Ext::default();
    assert_eq!(longest(&[]), 0);

    for i in 0..(MAX_CHAT_HISTORY as u64 + 10) {
        push_history(&mut x, 7, (i, 1, 0, format!("msg-{i}")));
    }
    let hist = x.history.get(&7).expect("history present");
    assert_eq!(hist.len(), MAX_CHAT_HISTORY);
    assert_eq!(hist.front().unwrap().0, 10);
    assert_eq!(hist.back().unwrap().0, MAX_CHAT_HISTORY as u64 + 9);

    let sample = vec![(1, 1, 0, "hi".into()), (2, 1, 0, "hello world".into())];
    assert_eq!(longest(&sample), 12);
}

#[test]
fn bytes_helper_handles_null_and_zero_len() {
    let data = [1u8, 2, 3, 4];
    assert!(bytes(std::ptr::null(), 10).is_empty());
    assert!(bytes(data.as_ptr(), 0).is_empty());
    assert_eq!(bytes(data.as_ptr(), 4), &[1, 2, 3, 4]);
}

#[test]
fn web_url_rejects_control_chars_quotes_and_other_schemes() {
    assert!(!web_url("javascript:alert(1)"));
    assert!(!web_url("ftp://example.com"));
    assert!(!web_url("https://example.com/'test'"));
    assert!(!web_url("https://example.com/`cmd`"));
    assert!(!web_url("https://example.com/\nfoo"));
    assert!(!web_url("https://example.com/\tfoo"));
    assert!(!web_url("https://example.com/\x07"));
}

#[test]
fn chat_message_at_returns_zero_for_null_or_empty_buffer() {
    showing(99, &[(10, 42, 123, "hello".into())]);
    let (mut id, mut kind, mut sender, mut time) = (0u64, 0u32, 0u64, 0u32);
    // SAFETY: local stack out-pointers are valid and writable; null `buf` is explicitly handled.
    let n = unsafe {
        call_chat_message_at_for_test(
            0,
            &mut id,
            &mut kind,
            &mut sender,
            &mut time,
            std::ptr::null_mut(),
            16,
        )
    };
    assert_eq!(n, 0);
    assert_eq!((id, kind, sender, time), (10, 1, 42, 123));

    let mut buf = [0 as c_char; 16];
    // SAFETY: `buf` is a valid stack array and zero `len` is explicitly handled.
    let n = unsafe {
        call_chat_message_at_for_test(
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            buf.as_mut_ptr(),
            0,
        )
    };
    assert_eq!(n, 0);

    // SAFETY: `buf` is a valid writable stack array of `buf.len()` bytes.
    let n = unsafe {
        call_chat_message_at_for_test(
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            buf.as_mut_ptr(),
            buf.len() as u32,
        )
    };
    assert_eq!(n, 5);

    showing(100, &[(11, 42, 456, "日本語".into())]);
    let mut utf8 = [0x7F as c_char; 6];
    // SAFETY: `utf8` is a valid writable stack array of `utf8.len()` bytes.
    let n = unsafe {
        call_chat_message_at_for_test(
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            utf8.as_mut_ptr(),
            utf8.len() as u32,
        )
    };
    assert_eq!(n, 3);
    let raw: Vec<u8> = utf8.iter().map(|&b| b as u8).collect();
    assert_eq!(std::str::from_utf8(&raw[..n as usize]), Ok("日"));
    assert_eq!(raw[n as usize], 0);
}

#[test]
fn chat_history_evicts_oldest_fifo_at_cap() {
    let mut x = Ext::default();
    for i in 0..(chat::MAX_CHAT_HISTORY as u64 + 5) {
        chat::push_history(&mut x, 7, (i, 1, i as u32, format!("m{i}")));
    }
    let Some(hist) = x.history.get(&7) else {
        panic!("missing room history");
    };
    assert_eq!(hist.len(), chat::MAX_CHAT_HISTORY);
    assert_eq!(hist.front().map(|m| m.0), Some(5));
    assert_eq!(
        hist.back().map(|m| m.0),
        Some(chat::MAX_CHAT_HISTORY as u64 + 4)
    );
}
