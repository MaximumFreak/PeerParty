use super::*;

#[test]
fn peer_xuid_is_deterministic_and_preserves_high_prefix() {
    let a = PeerId([0x11; 16]);
    let b = PeerId([0x22; 16]);
    let xa = peer_xuid(a);
    let xb = peer_xuid(b);
    assert_eq!(xa, peer_xuid(a));
    assert_ne!(xa, xb);
    assert_eq!(xa >> 32, 0x0009_0000);
    assert_eq!(xb >> 32, 0x0009_0000);
    assert_eq!(local_xuid() >> 32, 0x0009_0000);
}

#[test]
fn user_context_and_property_round_trip_and_reject_oversized() {
    let _guard = USER_STATE_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let ctx_id = 0x7100_0001;
    set_user_context(ctx_id, 42);
    assert_eq!(get_user_context(ctx_id), Some(42));
    set_user_context(ctx_id, 99);
    assert_eq!(get_user_context(ctx_id), Some(99));

    let prop_id = 0x7100_0002;
    set_user_property(prop_id, b"hello");
    assert_eq!(get_user_property(prop_id).as_deref(), Some(&b"hello"[..]));
    // Oversized (>4096) properties are ignored.
    let oversized_id = 0x7100_0003;
    set_user_property(oversized_id, &vec![0xAB; 4097]);
    assert_eq!(get_user_property(oversized_id), None);
}

#[test]
fn overlapped_complete_result_and_extended_error() {
    assert_eq!(
        // SAFETY: Null `overlapped` returns `status` synchronously without dereferencing.
        unsafe { complete_overlapped(std::ptr::null_mut(), ERROR_SUCCESS, 5) },
        ERROR_SUCCESS
    );
    assert_eq!(
        // SAFETY: Null pointers are rejected immediately.
        unsafe { overlapped_result(std::ptr::null_mut(), std::ptr::null_mut()) },
        ERROR_INVALID_PARAMETER
    );
    assert_eq!(
        // SAFETY: Null pointer is rejected immediately.
        unsafe { overlapped_extended_error(std::ptr::null_mut()) },
        ERROR_INVALID_PARAMETER
    );

    let mut ov = [0u32; 7];
    let ptr = ov.as_mut_ptr().cast::<c_void>();
    assert_eq!(
        // SAFETY: `ov` is a valid writable 28-byte `XOVERLAPPED` buffer.
        unsafe { complete_overlapped(ptr, ERROR_SUCCESS, 12) },
        ERROR_IO_PENDING
    );
    let mut count = 0u32;
    assert_eq!(
        // SAFETY: `ptr` is a valid readable 28-byte `XOVERLAPPED` and `count` is a valid `u32`.
        unsafe { overlapped_result(ptr, &mut count) },
        ERROR_SUCCESS
    );
    assert_eq!(count, 12);
    // SAFETY: `ptr` is a valid readable 28-byte `XOVERLAPPED`.
    assert_eq!(unsafe { overlapped_extended_error(ptr) }, ERROR_SUCCESS);
}

#[test]
fn empty_enum_and_unknown_handle_return_no_more_files() {
    assert_eq!(close_handle(0), 0);
    assert_eq!(close_handle(INVALID_HANDLE_VALUE), 0);

    let mut cb = 0u32;
    let mut h = 0usize;
    assert_eq!(create_empty_enum(&mut cb, &mut h), ERROR_SUCCESS);
    assert_eq!(cb, 64);
    assert_ne!(h, 0);

    let mut buf = [0u8; 64];
    let mut got = 99u32;
    assert_eq!(
        // SAFETY: `buf` (64 bytes) and `got` (`u32`) are valid writable stack locals.
        unsafe {
            enumerate(
                h,
                buf.as_mut_ptr(),
                buf.len() as u32,
                &mut got,
                std::ptr::null_mut(),
            )
        },
        ERROR_NO_MORE_FILES
    );
    assert_eq!(got, 0);
    assert_eq!(close_handle(h), 1);

    // Closed/unknown handle also returns ERROR_NO_MORE_FILES.
    got = 77;
    assert_eq!(
        // SAFETY: `buf` (64 bytes) and `got` (`u32`) are valid writable stack locals.
        unsafe {
            enumerate(
                h,
                buf.as_mut_ptr(),
                buf.len() as u32,
                &mut got,
                std::ptr::null_mut(),
            )
        },
        ERROR_NO_MORE_FILES
    );
    assert_eq!(got, 0);
}

#[test]
fn presence_enum_paginates_and_exhausts_cleanly() {
    let xuids = [
        0x0009_0000_0000_0101u64,
        0x0009_0000_0000_0102u64,
        0x0009_0000_0000_0103u64,
    ];
    let mut cb = 0u32;
    let mut h = 0usize;
    assert_eq!(create_presence_enum(&xuids, &mut cb, &mut h), ERROR_SUCCESS);
    assert_eq!(cb, 3 * 160);

    let mut page = vec![0u8; 2 * 160];
    let mut got = 0u32;
    assert_eq!(
        // SAFETY: `page` has `2 * 160` writable bytes and `got` is a valid writable `u32`.
        unsafe {
            enumerate(
                h,
                page.as_mut_ptr(),
                page.len() as u32,
                &mut got,
                std::ptr::null_mut(),
            )
        },
        ERROR_SUCCESS
    );
    assert_eq!(got, 2);
    assert_eq!(u64::from_le_bytes(page[0..8].try_into().unwrap()), xuids[0]);
    assert_eq!(
        u64::from_le_bytes(page[160..168].try_into().unwrap()),
        xuids[1]
    );

    assert_eq!(
        // SAFETY: `page` has `2 * 160` writable bytes and `got` is a valid writable `u32`.
        unsafe {
            enumerate(
                h,
                page.as_mut_ptr(),
                page.len() as u32,
                &mut got,
                std::ptr::null_mut(),
            )
        },
        ERROR_SUCCESS
    );
    assert_eq!(got, 1);
    assert_eq!(u64::from_le_bytes(page[0..8].try_into().unwrap()), xuids[2]);

    assert_eq!(
        // SAFETY: `page` has `2 * 160` writable bytes and `got` is a valid writable `u32`.
        unsafe {
            enumerate(
                h,
                page.as_mut_ptr(),
                page.len() as u32,
                &mut got,
                std::ptr::null_mut(),
            )
        },
        ERROR_NO_MORE_FILES
    );
    assert_eq!(got, 0);
    assert_eq!(close_handle(h), 1);
}

#[test]
fn pbuffer_alloc_read_write_bounds_and_free() {
    assert_eq!(
        // SAFETY: Null `out_ptr` is rejected before writing.
        unsafe { pbuffer_alloc(16, std::ptr::null_mut()) },
        E_INVALIDARG
    );
    assert_eq!(pbuffer_free(std::ptr::null_mut()), ERROR_SUCCESS);

    let mut ptr: *mut u8 = std::ptr::null_mut();
    // SAFETY: `ptr` is a valid writable out-pointer.
    assert_eq!(unsafe { pbuffer_alloc(16, &mut ptr) }, ERROR_SUCCESS);
    assert!(!ptr.is_null());

    let payload = b"PeerParty!";
    assert_eq!(
        // SAFETY: `ptr` holds a 16-byte buffer and `payload` has `payload.len()` readable bytes.
        unsafe { pbuffer_set_bytes(ptr, 2, payload.as_ptr(), payload.len() as u32) },
        ERROR_SUCCESS
    );
    let mut out = [0u8; 10];
    assert_eq!(
        // SAFETY: `ptr` holds a 16-byte buffer and `out` has 10 writable bytes.
        unsafe { pbuffer_get_bytes(ptr, 2, out.as_mut_ptr(), out.len() as u32) },
        ERROR_SUCCESS
    );
    assert_eq!(&out, payload);

    // Bounds, integer overflow, and null pointer checks.
    assert_eq!(
        // SAFETY: Out-of-bounds read is rejected before copying.
        unsafe { pbuffer_get_bytes(ptr, 10, out.as_mut_ptr(), 10) },
        E_INVALIDARG
    );
    assert_eq!(
        // SAFETY: Overflowing offset is rejected before copying.
        unsafe { pbuffer_set_bytes(ptr, u32::MAX, payload.as_ptr(), 4) },
        E_INVALIDARG
    );
    assert_eq!(
        // SAFETY: Null `dst` is rejected before copying.
        unsafe { pbuffer_get_bytes(ptr, 0, std::ptr::null_mut(), 4) },
        E_INVALIDARG
    );
    assert_eq!(
        // SAFETY: Null `src` is rejected before copying.
        unsafe { pbuffer_set_bytes(ptr, 0, std::ptr::null(), 4) },
        E_INVALIDARG
    );

    assert_eq!(pbuffer_free(ptr), ERROR_SUCCESS);
    assert_eq!(
        // SAFETY: Freed handle is removed from `PBUFFERS` and rejected before copying.
        unsafe { pbuffer_get_bytes(ptr, 0, out.as_mut_ptr(), 4) },
        E_INVALIDARG
    );
}

#[test]
fn fill_xnaddr_and_create_key_populate_wire_layout() {
    assert_eq!(fill_xnaddr(std::ptr::null_mut(), Ipv4Addr::LOCALHOST, 1), 0);

    let mut xn = [0u8; 36];
    let ip = Ipv4Addr::new(10, 20, 30, 40);
    let id = 0x0102_0304_0506_0708u64;
    assert_eq!(
        fill_xnaddr(xn.as_mut_ptr(), ip, id),
        XNET_GET_XNADDR_STATIC | XNET_GET_XNADDR_ETHERNET | XNET_GET_XNADDR_ONLINE
    );
    assert_eq!(&xn[0..4], &[10, 20, 30, 40]);
    assert_eq!(&xn[4..8], &[10, 20, 30, 40]);
    assert_eq!(u16::from_be_bytes([xn[8], xn[9]]), get_system_link_port());
    assert_eq!(&xn[10..16], &id.to_le_bytes()[..6]);
    assert_eq!(&xn[16..24], &id.to_le_bytes());

    let mut kid = [0u8; 8];
    let mut key = [0u8; 16];
    // SAFETY: `kid` (8 bytes) and `key` (16 bytes) are valid writable stack arrays.
    assert_eq!(unsafe { create_key(kid.as_mut_ptr(), key.as_mut_ptr()) }, 0);
    assert_eq!(kid[0] & XNET_XNKID_MASK, XNET_XNKID_SYSTEM_LINK_XPLAT);
    assert_eq!(
        // SAFETY: Null pointers are skipped cleanly.
        unsafe { create_key(std::ptr::null_mut(), std::ptr::null_mut()) },
        0
    );
}

#[test]
fn xnet_register_lookup_fallback_and_unregister() {
    assert_eq!(
        // SAFETY: Null pointers are rejected immediately.
        unsafe { register_xnaddr(std::ptr::null(), std::ptr::null(), std::ptr::null_mut()) },
        WSAEINVAL
    );

    let mut xn = [0u8; 36];
    xn[0..4].copy_from_slice(&[10, 99, 1, 2]);
    xn[4..8].copy_from_slice(&[10, 99, 1, 3]);
    let kid = [1u8, 2, 3, 4, 5, 6, 7, 8];
    let mut ina = 0u32;
    assert_eq!(
        // SAFETY: All pointers reference valid, properly sized stack arrays/locals.
        unsafe { register_xnaddr(xn.as_ptr(), kid.as_ptr(), &mut ina) },
        0
    );
    assert_eq!(ina, u32::from_ne_bytes([10, 99, 1, 2]));

    let mut out_xn = [0u8; 36];
    let mut out_kid = [0u8; 8];
    assert_eq!(
        // SAFETY: `out_xn` (36 bytes) and `out_kid` (8 bytes) are valid writable stack arrays.
        unsafe { lookup_xnaddr(ina, out_xn.as_mut_ptr(), out_kid.as_mut_ptr()) },
        0
    );
    assert_eq!(out_xn, xn);
    assert_eq!(out_kid, kid);
    assert_eq!(unregister_inaddr(ina), 0);
    assert_eq!(
        // SAFETY: `out_xn` (36 bytes) and `out_kid` (8 bytes) are valid writable stack arrays.
        unsafe { lookup_xnaddr(ina, out_xn.as_mut_ptr(), out_kid.as_mut_ptr()) },
        WSAEINVAL
    );

    // Zero ina_local falls back to ina_online.
    let mut xn_online = [0u8; 36];
    xn_online[4..8].copy_from_slice(&[10, 99, 2, 3]);
    let mut ina2 = 0u32;
    assert_eq!(
        // SAFETY: `xn_online` is 36 bytes, `pxnkid` is null (allowed), and `ina2` is a valid `u32`.
        unsafe { register_xnaddr(xn_online.as_ptr(), std::ptr::null(), &mut ina2) },
        0
    );
    assert_eq!(ina2, u32::from_ne_bytes([10, 99, 2, 3]));
    assert_eq!(unregister_inaddr(ina2), 0);
}

#[test]
fn qos_lookup_populates_entries_clamps_count_and_releases() {
    assert_eq!(
        // SAFETY: Null `out_qos` is rejected immediately.
        unsafe { qos_lookup(1, std::ptr::null_mut(), std::ptr::null_mut()) },
        WSAEINVAL
    );
    assert_eq!(qos_release(std::ptr::null_mut()), 0);

    let mut qos: *mut c_void = std::ptr::null_mut();
    // SAFETY: `event` is null and `qos` is a valid writable out-pointer.
    assert_eq!(unsafe { qos_lookup(3, std::ptr::null_mut(), &mut qos) }, 0);
    assert!(!qos.is_null());
    // SAFETY: `qos_lookup` allocated `8 + 3 * 24` bytes kept alive until `qos_release`.
    unsafe {
        let hdr = std::slice::from_raw_parts(qos.cast::<u8>(), 8 + 3 * 24);
        assert_eq!(u32::from_le_bytes(hdr[0..4].try_into().unwrap()), 3);
        assert_eq!(u32::from_le_bytes(hdr[4..8].try_into().unwrap()), 0);
        for i in 0..3 {
            let o = 8 + i * 24;
            assert_eq!(hdr[o], 0x03);
            assert_eq!(u16::from_le_bytes([hdr[o + 12], hdr[o + 13]]), 1);
        }
    }
    assert_eq!(qos_release(qos), 0);

    // Requests > 64 targets clamp cleanly to 64.
    let mut qos_big: *mut c_void = std::ptr::null_mut();
    assert_eq!(
        // SAFETY: `event` is null and `qos_big` is a valid writable out-pointer.
        unsafe { qos_lookup(100, std::ptr::null_mut(), &mut qos_big) },
        0
    );
    // SAFETY: `qos_lookup` allocated an `XNQOS` header starting with a readable `u32` count.
    unsafe {
        let count = std::ptr::read_unaligned(qos_big.cast::<u32>());
        assert_eq!(count, 64);
    }
    assert_eq!(qos_release(qos_big), 0);
}

#[test]
fn notification_filter_matches_specific_id_and_preserves_others() {
    let _guard = NOTIFY_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let h = create_listener(0x02);
    while pop_notification(h, 0).is_some() {}

    push_notification(XNOTIFY_LIVE_CONNECTIONCHANGED, 10);
    push_notification(XNOTIFY_LIVE_INVITE_ACCEPTED, 20);

    // Filtering for invite accepted skips connection changed and leaves it queued.
    assert_eq!(
        pop_notification(h, XNOTIFY_LIVE_INVITE_ACCEPTED),
        Some((XNOTIFY_LIVE_INVITE_ACCEPTED, 20))
    );
    assert_eq!(
        pop_notification(h, 0),
        Some((XNOTIFY_LIVE_CONNECTIONCHANGED, 10))
    );
    assert_eq!(pop_notification(h, 0), None);
    assert_eq!(close_handle(h), 1);
}

#[test]
fn notification_fanout_delivers_to_each_listener_independently() {
    let _guard = NOTIFY_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let h1 = create_listener(0x02);
    let h2 = create_listener(0x02);
    while pop_notification(h1, 0).is_some() {}
    while pop_notification(h2, 0).is_some() {}

    push_notification(XNOTIFY_LIVE_CONNECTIONCHANGED, 1);
    assert_eq!(
        pop_notification(h1, 0),
        Some((XNOTIFY_LIVE_CONNECTIONCHANGED, 1))
    );
    assert_eq!(
        pop_notification(h2, 0),
        Some((XNOTIFY_LIVE_CONNECTIONCHANGED, 1))
    );
    assert_eq!(pop_notification(h1, 0), None);
    assert_eq!(pop_notification(h2, 0), None);
    assert_eq!(close_handle(h1), 1);
    assert_eq!(close_handle(h2), 1);
}

#[test]
fn invite_get_accepted_info_rejects_null_and_writes_84_bytes() {
    assert_eq!(
        // SAFETY: Null pointer is rejected immediately.
        unsafe { invite_get_accepted_info(std::ptr::null_mut()) },
        ERROR_INVALID_PARAMETER
    );
    let mut buf = [0xAAu8; 88];
    *crate::gfwl::lock_sdk(&ACCEPTED_INVITE, "gfwl.state.accepted_invite") = None;
    assert_eq!(
        // SAFETY: `buf` holds 88 writable bytes (exceeding 84-byte `XINVITE_INFO`).
        unsafe { invite_get_accepted_info(buf.as_mut_ptr()) },
        ERROR_FILE_NOT_FOUND
    );
    *crate::gfwl::lock_sdk(&ACCEPTED_INVITE, "gfwl.state.accepted_invite") = Some(AcceptedInvite {
        inviter_xuid: 0x0009_0000_0000_0042,
        host_ip: Ipv4Addr::new(10, 245, 1, 9),
        session_id: 0x8011_2233_4455_6677,
    });
    assert_eq!(
        // SAFETY: `buf` holds 88 writable bytes (exceeding 84-byte `XINVITE_INFO`).
        unsafe { invite_get_accepted_info(buf.as_mut_ptr()) },
        ERROR_SUCCESS
    );
    // Packed XINVITE_INFO is 84 bytes; guard bytes 84..88 must remain untouched.
    assert_eq!(&buf[84..88], &[0xAA; 4]);
    *crate::gfwl::lock_sdk(&ACCEPTED_INVITE, "gfwl.state.accepted_invite") = None;
}
