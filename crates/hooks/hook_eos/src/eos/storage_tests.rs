use super::*;

/// A handle is looked up, never read as an address: one the game released (the SDK
/// lets it, mid-transfer) or never had is no request, and the transfer's own share
/// of a released request is still good.
#[test]
fn released_and_made_up_transfer_handles_are_refused() {
    let req = new_request("save.dat").expect("request slot available");
    let h = handle_of(&req);
    // SAFETY: `request_*` look up handles in `REQUESTS` and never dereference invalid handles.
    unsafe {
        assert_eq!(request_state(h), REQUEST_IN_PROGRESS);
        assert_eq!(request_state(0), INVALID_PARAMETERS);
        assert_eq!(request_state(0xdead_beef), INVALID_PARAMETERS);
        assert_eq!(request_cancel(0x1000), INVALID_PARAMETERS);
        request_release(h);
        assert_eq!(request_state(h), INVALID_PARAMETERS);
        assert_eq!(request_cancel(h), INVALID_PARAMETERS);
        let mut len = 0i32;
        assert_eq!(
            request_filename(h, 0, std::ptr::null_mut(), &mut len),
            INVALID_PARAMETERS
        );
    }
    // What the running transfer holds outlives the handle.
    req.done.store(true, Ordering::Relaxed);
    assert_eq!(req.filename, "save.dat");
}

#[test]
fn title_and_player_query_file_resolve_to_distinct_handlers() {
    let title = resolve("EOS_TitleStorage_QueryFile");
    let player = resolve("EOS_PlayerDataStorage_QueryFile");
    assert!(title.is_some() && player.is_some() && title != player);
}

#[test]
fn request_lifecycle_filename_bounds_and_cancel() {
    let req = new_request("slot_01.sav").expect("request slot available");
    let h = handle_of(&req);
    let mut buf = [0 as c_char; 32];
    let mut out_len = 0i32;

    // SAFETY: `buf` is a 32-byte writable stack buffer, `out_len` is a valid stack local,
    // and `h` is a live request handle created above.
    unsafe {
        assert_eq!(request_state(h), REQUEST_IN_PROGRESS);
        // Too small buffer -> LIMIT_EXCEEDED and reports required size (12).
        assert_eq!(
            request_filename(h, 4, buf.as_mut_ptr(), &mut out_len),
            LIMIT_EXCEEDED
        );
        assert_eq!(out_len, 12);
        // Null buffer -> LIMIT_EXCEEDED.
        assert_eq!(
            request_filename(h, 32, std::ptr::null_mut(), &mut out_len),
            LIMIT_EXCEEDED
        );
        // Exact fit -> SUCCESS + NUL-terminated string.
        assert_eq!(
            request_filename(h, 12, buf.as_mut_ptr(), &mut out_len),
            SUCCESS
        );
        assert_eq!(
            std::ffi::CStr::from_ptr(buf.as_ptr()).to_str().unwrap(),
            "slot_01.sav"
        );
        // Null out_len is still tolerated safely.
        assert_eq!(
            request_filename(h, 12, buf.as_mut_ptr(), std::ptr::null_mut()),
            SUCCESS
        );

        assert_eq!(request_cancel(h), SUCCESS);
        assert_eq!(request_state(h), CANCELED);
        request_release(h);
    }

    let req2 = new_request("done.sav").expect("request slot available");
    let h2 = handle_of(&req2);
    req2.done.store(true, Ordering::Relaxed);
    // SAFETY: `h2` is a live request handle created above.
    assert_eq!(unsafe { request_state(h2) }, SUCCESS);
    // SAFETY: `h2` is a live request handle created above.
    unsafe { request_release(h2) };
}

#[test]
fn safe_name_and_null_option_guards_and_delete_cache() {
    let _guard = super::super::test_lock();
    use crate::util::local_store::file_name;
    use std::sync::atomic::AtomicI32;

    assert!(file_name("save_01.dat").is_some());
    assert!(file_name("").is_none());
    assert!(file_name(".").is_none());
    assert!(file_name("..").is_none());
    assert_eq!(file_name("../escape").as_deref(), Some(".._escape"));
    assert_eq!(file_name("sub/file").as_deref(), Some("sub_file"));
    assert_eq!(file_name("sub\\file").as_deref(), Some("sub_file"));

    let mut out = 0usize;
    assert_eq!(
        // SAFETY: Null `out` pointer returns `INVALID_PARAMETERS` without writing.
        unsafe { player_count(0, 0, std::ptr::null_mut()) },
        INVALID_PARAMETERS
    );
    assert_eq!(
        // SAFETY: Null options pointer returns `INVALID_PARAMETERS`.
        unsafe { title_copy_at(0, std::ptr::null(), &mut out) },
        INVALID_PARAMETERS
    );
    assert_eq!(
        // SAFETY: Null options pointer returns `INVALID_PARAMETERS`.
        unsafe { player_copy_at(0, std::ptr::null(), &mut out) },
        INVALID_PARAMETERS
    );
    assert_eq!(
        // SAFETY: Null options pointer returns `INVALID_PARAMETERS`.
        unsafe { title_copy_by_name(0, std::ptr::null(), &mut out) },
        INVALID_PARAMETERS
    );
    assert_eq!(
        // SAFETY: Null options pointer returns `INVALID_PARAMETERS`.
        unsafe { player_copy_by_name(0, std::ptr::null(), &mut out) },
        INVALID_PARAMETERS
    );
    // SAFETY: Null options pointer returns 0 immediately.
    assert_eq!(unsafe { title_read(0, std::ptr::null(), 0, 0) }, 0);
    // SAFETY: Null options pointer returns 0 immediately.
    assert_eq!(unsafe { player_read(0, std::ptr::null(), 0, 0) }, 0);
    // SAFETY: Null options pointer returns 0 immediately.
    assert_eq!(unsafe { player_write(0, std::ptr::null(), 0, 0) }, 0);

    static DEL_RES: AtomicI32 = AtomicI32::new(-1);
    unsafe extern "system" fn on_del(info: *const Done) {
        // SAFETY: `delete_cache` passes a valid `&Done`.
        DEL_RES.store(unsafe { (*info).result }, Ordering::SeqCst);
    }
    assert_eq!(
        // SAFETY: `on_del` matches the `Done` callback ABI.
        unsafe { delete_cache(0, 0, 0x33, on_del as *const () as usize) },
        SUCCESS
    );
    super::super::run_later();
    assert_eq!(DEL_RES.load(Ordering::SeqCst), SUCCESS);
}

#[test]
fn write_chunk_size_clamps_default_and_oversized_requests() {
    assert_eq!(write_chunk_size(0), 4096);
    assert_eq!(write_chunk_size(8192), 8192);
    assert_eq!(write_chunk_size(u32::MAX), MAX_WRITE_CHUNK);
}

#[test]
fn exceeded_zero_byte_writes_bounds_and_resets() {
    let mut zeros = 0usize;
    for _ in 0..(MAX_ZERO_BYTE_CONTINUES - 1) {
        assert!(!exceeded_zero_byte_writes(&mut zeros, 0));
    }
    assert!(exceeded_zero_byte_writes(&mut zeros, 0));

    // Any non-zero write resets the consecutive zero counter.
    assert!(!exceeded_zero_byte_writes(&mut zeros, 1));
    assert_eq!(zeros, 0);
    assert!(!exceeded_zero_byte_writes(&mut zeros, 0));
    assert_eq!(zeros, 1);
}

#[test]
fn duplicate_file_preserves_self_copy_and_copies_to_new_destination() {
    let dir =
        std::env::temp_dir().join(format!("peerparty-eos-storage-dup-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let src = dir.join("slot1.sav");
    let dst = dir.join("slot2.sav");
    let missing = dir.join("missing.sav");
    std::fs::write(&src, b"save-payload-123").unwrap();

    // Duplicating a file onto itself must not truncate it.
    assert!(duplicate_file(&src, &src));
    assert_eq!(std::fs::read(&src).unwrap(), b"save-payload-123");

    // Self-duplicating a nonexistent file fails.
    assert!(!duplicate_file(&missing, &missing));

    // Duplicating to a distinct destination copies full contents.
    assert!(duplicate_file(&src, &dst));
    assert_eq!(std::fs::read(&dst).unwrap(), b"save-payload-123");

    let _ = std::fs::remove_dir_all(&dir);
}
