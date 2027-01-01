use super::crud::is_canonical_u64;
use super::peer_device_token;
use super::types::permission_from_visibility;
use peerparty_core::{PeerId, Permission};

#[test]
fn peer_device_token_matches_lowercase_format_and_edges() {
    let id = PeerId([
        0x00, 0x0f, 0x10, 0xab, 0xcd, 0xef, 0x79, 0xff, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77,
        0x88,
    ]);
    let expected = format!("{}0000000000000000", peerparty_core::hex(&id.0[..8]));
    assert_eq!(peer_device_token(id), expected);
    assert_eq!(peer_device_token(id), "000f10abcdef79ff0000000000000000");

    let zeros = PeerId([0x00; 16]);
    assert_eq!(peer_device_token(zeros), "00000000000000000000000000000000");

    let max = PeerId([0xff; 16]);
    assert_eq!(peer_device_token(max), "ffffffffffffffff0000000000000000");
}

#[test]
fn peer_device_token_all_bytes_exact_len_and_capacity() {
    let zeros = peer_device_token(PeerId([0x00; 16]));
    assert_eq!(zeros.len(), 32);
    assert_eq!(zeros.capacity(), 32);
    assert_eq!(zeros, "00000000000000000000000000000000");

    for chunk in 0u8..32 {
        let base = chunk * 8;
        let mut raw = [0u8; 16];
        for (i, slot) in raw[..8].iter_mut().enumerate() {
            *slot = base + i as u8;
        }
        let id = PeerId(raw);
        let actual = peer_device_token(id);
        let expected = format!("{}0000000000000000", peerparty_core::hex(&id.0[..8]));
        assert_eq!(actual.len(), 32);
        assert_eq!(actual.capacity(), 32);
        assert_eq!(actual, expected);
    }
}

#[test]
fn peek_view_does_not_mutate_tracked_state() {
    let st = super::MpsdState::new();
    assert_eq!(st.peek_view("s1", "b1"), (1, "b1:1".into()));
    assert!(st.tracked_ids().is_empty());
    let v1 = crate::util::json::Json::Num(1.0);
    let (cn, etag, _) = st.record_view(
        "s1",
        "scid",
        "tmpl",
        "name",
        "b1",
        std::borrow::Cow::Owned(v1),
    );
    assert_eq!((cn, etag), (1, "b1:1".into()));
    assert_eq!(st.peek_view("s1", "other"), (1, "b1:1".into()));
    let v2 = crate::util::json::Json::Num(2.0);
    let (cn2, etag2, changed) = st.record_view(
        "s1",
        "scid",
        "tmpl",
        "name",
        "b1",
        std::borrow::Cow::Owned(v2),
    );
    assert!(changed);
    assert_eq!((cn2, etag2), (2, "b1:2".into()));
    assert_eq!(st.peek_view("s1", "other"), (2, "b1:2".into()));
}

#[test]
fn put_handle_evicts_oldest_fifo_not_clear_all() {
    let st = super::MpsdState::new();
    for i in 0..super::MAX_HANDLES {
        st.put_handle(super::StoredHandle {
            id: format!("h-{i}"),
            scid: "scid".into(),
            template: "t".into(),
            name: "n".into(),
        });
    }
    // Refresh h-0 so h-1 becomes the oldest.
    st.put_handle(super::StoredHandle {
        id: "h-0".into(),
        scid: "scid".into(),
        template: "t".into(),
        name: "n".into(),
    });
    st.put_handle(super::StoredHandle {
        id: format!("h-{}", super::MAX_HANDLES),
        scid: "scid".into(),
        template: "t".into(),
        name: "n".into(),
    });
    assert!(st.get_handle("h-0").is_some());
    assert!(st.get_handle("h-1").is_none());
    assert!(st.get_handle("h-2").is_some());
    assert!(
        st.get_handle(&format!("h-{}", super::MAX_HANDLES))
            .is_some()
    );
}

#[test]
fn session_id_and_permission_ascii_case_folding_parity() {
    for (a, b, c) in [
        ("AB-12", "MainTemplate", "Room_XYZ"),
        ("", "", ""),
        ("Café", "ÜBER", "Ωmega"),
    ] {
        let expected = format!(
            "{}~{}~{}",
            a.to_ascii_lowercase(),
            b.to_ascii_lowercase(),
            c.to_ascii_lowercase()
        );
        assert_eq!(super::session_id(a, b, c), expected);
    }

    for (raw, expected) in [
        ("private", Permission::Unlisted),
        ("Private", Permission::Unlisted),
        ("LOCAL", Permission::Unlisted),
        ("open", Permission::Public),
        ("", Permission::Public),
        ("p", Permission::Public),
        ("privaté", Permission::Public),
    ] {
        let j = super::Json::parse(&format!(r#"{{"system":{{"visibility":"{raw}"}}}}"#))
            .unwrap_or(super::Json::Null);
        assert_eq!(permission_from_visibility(&j), expected, "{raw}");
    }
    assert_eq!(
        permission_from_visibility(&super::Json::Null),
        Permission::Public
    );
}

#[test]
fn canonical_u64_rejects_leading_zeros_and_non_digits() {
    for (s, v) in [("0", 0), ("2533274790395904", 2533274790395904)] {
        assert_eq!(is_canonical_u64(s), Some(v));
    }
    for bad in ["", "00", "0123", "+42", " 42", "42a"] {
        assert_eq!(is_canonical_u64(bad), None, "{bad:?}");
    }
}
