use super::*;

#[test]
fn system_link_port_rejects_zero() {
    assert_eq!(set_system_link_port(0), WSAEINVAL);
    assert_ne!(get_system_link_port(), 0);
}

#[test]
fn area_matches_checks_xnid_area_bits() {
    assert!(!area_matches(0, 0));
    assert!(!area_matches(0x02, 0));
    assert!(area_matches(0, XNOTIFY_SYS_SIGNINCHANGED));
    assert!(area_matches(0, XNOTIFY_LIVE_INVITE_ACCEPTED));

    // Area 0 is XNOTIFY_SYSTEM (bit 0); area 1 is XNOTIFY_LIVE (bit 1).
    assert!(area_matches(0x01, XNOTIFY_SYS_SIGNINCHANGED));
    assert!(!area_matches(0x02, XNOTIFY_SYS_SIGNINCHANGED));
    assert!(area_matches(0x02, XNOTIFY_LIVE_CONNECTIONCHANGED));
    assert!(!area_matches(0x01, XNOTIFY_LIVE_CONNECTIONCHANGED));
    assert!(area_matches(0x03, XNOTIFY_LIVE_INVITE_ACCEPTED));
}

#[test]
fn pop_notification_mismatched_area_filter_returns_none_and_keeps_queue() {
    let _guard = NOTIFY_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let h = create_listener(0x01); // XNOTIFY_SYSTEM only
    while pop_notification(h, 0).is_some() {}

    push_notification(XNOTIFY_SYS_UI, 55);
    assert_eq!(pop_notification(h, XNOTIFY_LIVE_INVITE_ACCEPTED), None);
    assert_eq!(pop_notification(h, 0), Some((XNOTIFY_SYS_UI, 55)));
    assert_eq!(close_handle(h), 1);
}

#[test]
fn pop_notification_returns_none_for_unknown_or_closed_handles() {
    assert_eq!(pop_notification(0xDEAD_BEEF, 0), None);
    let h = create_listener(0x01);
    assert_eq!(close_handle(h), 1);
    assert_eq!(pop_notification(h, 0), None);
}

#[test]
fn friends_enum_without_lan_reports_minimum_size_and_exhausts() {
    let mut cb = 0u32;
    let mut h = 0usize;
    assert_eq!(create_friends_enum(&mut cb, &mut h), ERROR_SUCCESS);
    assert_eq!(cb, 200);
    let mut buf = [0u8; 200];
    let mut got = 5u32;
    // SAFETY: `buf` has 200 writable bytes and `got` is a valid writable `u32`.
    let rc = unsafe {
        enumerate(
            h,
            buf.as_mut_ptr(),
            buf.len() as u32,
            &mut got,
            std::ptr::null_mut(),
        )
    };
    assert_eq!(rc, ERROR_NO_MORE_FILES);
    assert_eq!(got, 0);
    assert_eq!(close_handle(h), 1);
}

#[test]
fn friends_enum_validates_buffer_and_writes_packed_entry_layout() {
    let h = alloc_handle();
    let xuid = 0x0009_0000_1234_5678u64;
    crate::gfwl::lock_sdk(&enum_session::ENUMS, "gfwl.state.enums").insert(
        h,
        enum_session::EnumKind::Friends {
            items: vec![(xuid, "VeryLongPlayerGamertag".into())],
            pos: 0,
        },
    );

    let mut got = 99u32;
    assert_eq!(
        // SAFETY: Null buffer is rejected with ERROR_INSUFFICIENT_BUFFER before writing.
        unsafe { enumerate(h, std::ptr::null_mut(), 200, &mut got, std::ptr::null_mut()) },
        ERROR_INSUFFICIENT_BUFFER
    );
    assert_eq!(got, 0);

    let mut small = [0u8; 100];
    assert_eq!(
        // SAFETY: `small` is smaller than 200 bytes; rejected before writing.
        unsafe {
            enumerate(
                h,
                small.as_mut_ptr(),
                small.len() as u32,
                &mut got,
                std::ptr::null_mut(),
            )
        },
        ERROR_INSUFFICIENT_BUFFER
    );
    assert_eq!(got, 0);

    let mut buf = [0xFFu8; 200];
    assert_eq!(
        // SAFETY: `buf` has 200 writable bytes matching `XONLINE_FRIEND_SIZE`.
        unsafe {
            enumerate(
                h,
                buf.as_mut_ptr(),
                buf.len() as u32,
                &mut got,
                std::ptr::null_mut(),
            )
        },
        ERROR_SUCCESS
    );
    assert_eq!(got, 1);
    assert_eq!(u64::from_le_bytes(buf[0..8].try_into().unwrap()), xuid);
    // Name field is 16 bytes at +8 (15 chars + NUL).
    assert_eq!(&buf[8..23], b"VeryLongPlayerG");
    assert_eq!(buf[23], 0);
    assert_eq!(u32::from_le_bytes(buf[24..28].try_into().unwrap()), 0x03);
    assert_eq!(close_handle(h), 1);
}

#[test]
fn presence_enum_caps_item_count_at_100() {
    let xuids: Vec<u64> = (1..=120).map(|i| 0x0009_0000_0000_0000 | i).collect();
    let mut cb = 0u32;
    let mut h = 0usize;
    assert_eq!(create_presence_enum(&xuids, &mut cb, &mut h), ERROR_SUCCESS);
    assert_eq!(cb, 100 * 160);
    assert_eq!(close_handle(h), 1);
}

#[test]
fn presence_enum_null_buffer_preserves_cursor() {
    let xuids = [0x0009_0000_0000_0201u64];
    let mut cb = 0u32;
    let mut h = 0usize;
    assert_eq!(create_presence_enum(&xuids, &mut cb, &mut h), ERROR_SUCCESS);
    let mut got = 0u32;
    assert_eq!(
        // SAFETY: Null buffer is rejected before writing or advancing `pos`.
        unsafe { enumerate(h, std::ptr::null_mut(), 160, &mut got, std::ptr::null_mut()) },
        ERROR_INSUFFICIENT_BUFFER
    );
    let mut buf = [0u8; 160];
    assert_eq!(
        // SAFETY: `buf` has 160 writable bytes for one presence entry.
        unsafe {
            enumerate(
                h,
                buf.as_mut_ptr(),
                buf.len() as u32,
                &mut got,
                std::ptr::null_mut(),
            )
        },
        ERROR_SUCCESS
    );
    assert_eq!(got, 1);
    assert_eq!(u64::from_le_bytes(buf[0..8].try_into().unwrap()), xuids[0]);
    assert_eq!(close_handle(h), 1);
}

#[test]
fn session_search_filtered_rejects_null_cb_and_caps_probe_size() {
    assert_eq!(
        // SAFETY: Null `cb_buf` is rejected immediately.
        unsafe {
            session_search_filtered(
                None,
                4,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        },
        ERROR_INVALID_PARAMETER
    );

    let mut cb = 999u32;
    assert_eq!(
        // SAFETY: Null `results` performs a size-only probe into `cb`.
        unsafe {
            session_search_filtered(None, 0, &mut cb, std::ptr::null_mut(), std::ptr::null_mut())
        },
        ERROR_INSUFFICIENT_BUFFER
    );
    assert_eq!(cb, 8);

    assert_eq!(
        // SAFETY: Null `results` performs a size-only probe into `cb`, capped at 100 entries.
        unsafe {
            session_search_filtered(
                Some(0x1234),
                500,
                &mut cb,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        },
        ERROR_INSUFFICIENT_BUFFER
    );
    assert_eq!(cb, 8 + 100 * 92);
}

#[test]
fn session_search_filtered_handles_empty_buffer_boundary() {
    let mut cb = 4u32;
    let mut buf = [0xAAu8; 8];
    assert_eq!(
        // SAFETY: `provided` (4) is smaller than `needed` (8), so `results` is not written.
        unsafe {
            session_search_filtered(
                None,
                0,
                &mut cb,
                buf.as_mut_ptr().cast(),
                std::ptr::null_mut(),
            )
        },
        ERROR_INSUFFICIENT_BUFFER
    );
    assert_eq!(cb, 8);

    assert_eq!(
        // SAFETY: `buf` has 8 writable bytes matching `cb`.
        unsafe {
            session_search_filtered(
                None,
                0,
                &mut cb,
                buf.as_mut_ptr().cast(),
                std::ptr::null_mut(),
            )
        },
        ERROR_SUCCESS
    );
    assert_eq!(cb, 8);
    assert_eq!(&buf, &[0u8; 8]);
}

#[test]
fn session_delete_unknown_handle_completes_overlapped() {
    let mut ov = [0u32; 7];
    let ptr = ov.as_mut_ptr().cast::<c_void>();
    assert_eq!(
        // SAFETY: `ov` is a valid writable 28-byte `XOVERLAPPED` buffer.
        unsafe { session_delete(0xDEAD_BEEF, ptr) },
        ERROR_IO_PENDING
    );
    let mut count = 99u32;
    // SAFETY: `ptr` is a valid readable 28-byte `XOVERLAPPED` and `count` is a valid `u32`.
    assert_eq!(unsafe { overlapped_result(ptr, &mut count) }, ERROR_SUCCESS);
    assert_eq!(count, 0);
}

#[test]
fn register_xnaddr_zero_falls_back_to_localhost_and_pbuffer_zero_size() {
    let zero_xn = [0u8; 36];
    let mut ina = 0u32;
    assert_eq!(
        // SAFETY: `zero_xn` is 36 readable bytes and `ina` is a valid `u32`.
        unsafe { register_xnaddr(zero_xn.as_ptr(), std::ptr::null(), &mut ina) },
        0
    );
    assert_eq!(ina, u32::from_ne_bytes(Ipv4Addr::LOCALHOST.octets()));
    assert_eq!(
        // SAFETY: Null out-pointers are allowed on lookup.
        unsafe { lookup_xnaddr(ina, std::ptr::null_mut(), std::ptr::null_mut()) },
        0
    );
    assert_eq!(unregister_inaddr(ina), 0);
    assert_eq!(unregister_inaddr(0x0102_0304), 0);

    let mut pb: *mut u8 = std::ptr::null_mut();
    // SAFETY: `pb` is a valid writable out-pointer.
    assert_eq!(unsafe { pbuffer_alloc(0, &mut pb) }, ERROR_SUCCESS);
    assert!(!pb.is_null());
    let mut dummy = [0u8; 1];
    assert_eq!(
        // SAFETY: 0-byte read at offset 0 is in bounds.
        unsafe { pbuffer_get_bytes(pb, 0, dummy.as_mut_ptr(), 0) },
        ERROR_SUCCESS
    );
    assert_eq!(
        // SAFETY: Offset 1 exceeds the 0-byte buffer.
        unsafe { pbuffer_set_bytes(pb, 1, dummy.as_ptr(), 0) },
        E_INVALIDARG
    );
    assert_eq!(pbuffer_free(pb), ERROR_SUCCESS);
}

#[test]
fn user_context_and_property_update_existing_at_cap() {
    let _guard = USER_STATE_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    {
        super::super::lock_sdk(&USER_CONTEXTS, "gfwl.state.user_contexts").clear();
        super::super::lock_sdk(&USER_PROPS, "gfwl.state.user_props").clear();
    }
    for id in 0..256u32 {
        set_user_context(id, id);
        set_user_property(id, &[id as u8]);
    }
    // Existing keys update in place when at cap.
    set_user_context(0, 999);
    set_user_property(0, b"updated");
    // New keys are ignored when at cap.
    set_user_context(999, 1);
    set_user_property(999, b"drop");

    assert_eq!(get_user_context(0), Some(999));
    assert_eq!(get_user_context(999), None);
    assert_eq!(get_user_property(0).as_deref(), Some(b"updated".as_slice()));
    assert_eq!(get_user_property(999), None);

    {
        super::super::lock_sdk(&USER_CONTEXTS, "gfwl.state.user_contexts").clear();
        super::super::lock_sdk(&USER_PROPS, "gfwl.state.user_props").clear();
    }
}
