use super::*;

#[test]
fn presence_round_trips_through_lan_keys() {
    let mut m = Mine {
        status: Some(2),
        rich: Some("In the lobby".into()),
        join: Some("lobby=abc".into()),
        ..Default::default()
    };
    m.data.insert("level".into(), "3".into());
    let kv = to_keys(&m);
    assert!(
        kv.iter().all(|(k, _)| k.starts_with(PREFIX)),
        "Steam never sees these"
    );
    let back = from_keys(&kv);
    assert_eq!(back.status, Some(2));
    assert_eq!(back.rich.as_deref(), Some("In the lobby"));
    assert_eq!(back.join.as_deref(), Some("lobby=abc"));
    assert_eq!(back.data.get("level").map(String::as_str), Some("3"));
}

/// What another player sent is held to the SDK's limits before the game sees it.
#[test]
fn received_presence_keeps_to_the_sdks_limits() {
    let mut kv: Vec<(String, String)> = (0..100)
        .map(|n| (format!("{DATA}k{n:03}"), "v".to_string()))
        .collect();
    kv.push((format!("{DATA}{}", "x".repeat(65)), "long key".into()));
    kv.push((KEY_RICH.into(), "é".repeat(200)));
    kv.push((KEY_JOIN.into(), "j".repeat(5000)));
    let m = from_keys(&kv);
    assert_eq!(m.data.len(), MAX_DATA_KEYS);
    assert!(m.data.keys().all(|k| k.len() <= MAX_KEY_LEN));
    let rich = m.rich.unwrap();
    assert!(
        rich.len() <= MAX_VALUE_LEN && rich.chars().all(|c| c == 'é'),
        "cut at a character"
    );
    assert_eq!(m.join.unwrap().len(), MAX_VALUE_LEN);
}

#[test]
fn info_matches_the_sdk() {
    let p = size_of::<usize>();
    assert_eq!(std::mem::offset_of!(Info, UserId), 8);
    assert_eq!(std::mem::offset_of!(Info, ProductId), 8 + p);
    assert_eq!(
        std::mem::offset_of!(JoinGameAcceptedInfo, UiEventId),
        (4 * p).max(16)
    );
}

#[test]
fn presence_modification_validation_and_record_bounds() {
    assert_eq!(
        // SAFETY: Null `out` pointer returns `INVALID_PARAMETERS` without writing.
        unsafe { create_modification(0, 0, std::ptr::null_mut()) },
        INVALID_PARAMETERS
    );
    let mut mh = 0usize;
    // SAFETY: `mh` is a valid mutable stack local.
    assert_eq!(unsafe { create_modification(0, 0, &mut mh) }, SUCCESS);
    assert_ne!(mh, 0);

    // Status range 0..=4 valid, outside returns 3008 (StatusInvalid).
    assert_eq!(
        // SAFETY: Null options pointer returns `INVALID_PARAMETERS`.
        unsafe { mod_set_status(mh, std::ptr::null()) },
        INVALID_PARAMETERS
    );
    assert_eq!(
        // SAFETY: Passes a valid stack `I32Options`.
        unsafe {
            mod_set_status(
                mh,
                &super::super::abi::I32Options {
                    ApiVersion: 1,
                    Value: -1,
                },
            )
        },
        3008
    );
    assert_eq!(
        // SAFETY: Passes a valid stack `I32Options`.
        unsafe {
            mod_set_status(
                mh,
                &super::super::abi::I32Options {
                    ApiVersion: 1,
                    Value: 5,
                },
            )
        },
        3008
    );
    assert_eq!(
        // SAFETY: Passes a valid stack `I32Options`.
        unsafe {
            mod_set_status(
                mh,
                &super::super::abi::I32Options {
                    ApiVersion: 1,
                    Value: 1,
                },
            )
        },
        SUCCESS
    );

    assert_eq!(
        // SAFETY: Passes a valid stack `PtrOptions` pointing to a NUL-terminated literal.
        unsafe {
            mod_set_rich_text(
                mh,
                &super::super::abi::PtrOptions {
                    ApiVersion: 1,
                    Value: c"Playing".as_ptr() as usize,
                },
            )
        },
        SUCCESS
    );
    assert_eq!(
        // SAFETY: Passes a valid stack `PtrOptions` pointing to a NUL-terminated literal.
        unsafe {
            mod_set_join_info(
                mh,
                &super::super::abi::PtrOptions {
                    ApiVersion: 1,
                    Value: c"room=1".as_ptr() as usize,
                },
            )
        },
        SUCCESS
    );
    assert_eq!(
        crate::eos::lock_sdk(&STATE.edits, "eos.presence.edits").map[&mh]
            .join
            .as_deref(),
        Some("room=1")
    );
    // Empty join info clears it.
    assert_eq!(
        // SAFETY: Passes a valid stack `PtrOptions` pointing to a NUL-terminated literal.
        unsafe {
            mod_set_join_info(
                mh,
                &super::super::abi::PtrOptions {
                    ApiVersion: 1,
                    Value: c"".as_ptr() as usize,
                },
            )
        },
        SUCCESS
    );
    assert!(
        crate::eos::lock_sdk(&STATE.edits, "eos.presence.edits").map[&mh]
            .join
            .is_none()
    );

    // Set and delete data, including zero-count with null ptr, negative count, and overflow count.
    let rec = DataRecord {
        ApiVersion: 1,
        Key: c"map".as_ptr(),
        Value: c"desert".as_ptr(),
    };
    assert_eq!(
        // SAFETY: Passes a valid stack `RecordsOptions` with one valid `DataRecord`.
        unsafe {
            mod_set_data(
                mh,
                &RecordsOptions {
                    ApiVersion: 1,
                    RecordsCount: 1,
                    Records: &rec,
                },
            )
        },
        SUCCESS
    );
    assert_eq!(
        crate::eos::lock_sdk(&STATE.edits, "eos.presence.edits").map[&mh]
            .data
            .get("map")
            .map(String::as_str),
        Some("desert")
    );
    assert_eq!(
        // SAFETY: Zero count with null pointer is handled safely by `bounded_slice`.
        unsafe {
            mod_set_data(
                mh,
                &RecordsOptions {
                    ApiVersion: 1,
                    RecordsCount: 0,
                    Records: std::ptr::null(),
                },
            )
        },
        SUCCESS
    );
    assert_eq!(
        // SAFETY: Negative count is rejected before slicing.
        unsafe {
            mod_set_data(
                mh,
                &RecordsOptions {
                    ApiVersion: 1,
                    RecordsCount: -1,
                    Records: &rec,
                },
            )
        },
        INVALID_PARAMETERS
    );
    assert_eq!(
        // SAFETY: Non-zero count with null pointer is rejected by `bounded_slice`.
        unsafe {
            mod_set_data(
                mh,
                &RecordsOptions {
                    ApiVersion: 1,
                    RecordsCount: 1,
                    Records: std::ptr::null(),
                },
            )
        },
        INVALID_PARAMETERS
    );
    assert_eq!(
        // SAFETY: Oversized count is rejected by `bounded_slice`.
        unsafe {
            mod_set_data(
                mh,
                &RecordsOptions {
                    ApiVersion: 1,
                    RecordsCount: i32::MAX,
                    Records: &rec,
                },
            )
        },
        INVALID_PARAMETERS
    );

    assert_eq!(
        // SAFETY: Negative count is rejected before slicing.
        unsafe {
            mod_delete_data(
                mh,
                &RecordsOptions {
                    ApiVersion: 1,
                    RecordsCount: -1,
                    Records: &rec,
                },
            )
        },
        INVALID_PARAMETERS
    );
    assert_eq!(
        // SAFETY: Oversized count is rejected by `bounded_slice`.
        unsafe {
            mod_delete_data(
                mh,
                &RecordsOptions {
                    ApiVersion: 1,
                    RecordsCount: i32::MAX,
                    Records: &rec,
                },
            )
        },
        INVALID_PARAMETERS
    );
    assert_eq!(
        // SAFETY: Passes a valid stack `RecordsOptions` with one valid `DataRecord`.
        unsafe {
            mod_delete_data(
                mh,
                &RecordsOptions {
                    ApiVersion: 1,
                    RecordsCount: 1,
                    Records: &rec,
                },
            )
        },
        SUCCESS
    );
    assert!(
        !crate::eos::lock_sdk(&STATE.edits, "eos.presence.edits").map[&mh]
            .data
            .contains_key("map")
    );

    // SAFETY: `mod_ignore` validates the handle in `STATE.edits`.
    assert_eq!(unsafe { mod_ignore(mh, 0) }, SUCCESS);
    // SAFETY: `mod_release` removes the handle from `STATE.edits`.
    unsafe { mod_release(mh) };
    // SAFETY: Released handle returns `INVALID_PARAMETERS`.
    assert_eq!(unsafe { mod_ignore(mh, 0) }, INVALID_PARAMETERS);
}

#[test]
fn presence_ffi_null_guards_and_from_keys_edge_cases() {
    let mut out = 0usize;
    // SAFETY: Null options pointer is checked before dereferencing.
    assert_eq!(unsafe { has_presence(0, std::ptr::null()) }, 0);
    assert_eq!(
        // SAFETY: Null options pointer is checked before dereferencing.
        unsafe { copy_presence(0, std::ptr::null(), &mut out) },
        INVALID_PARAMETERS
    );
    assert_eq!(
        // SAFETY: Null `out` pointer returns `INVALID_PARAMETERS` without writing.
        unsafe { copy_presence(0, std::ptr::null(), std::ptr::null_mut()) },
        INVALID_PARAMETERS
    );
    let mut len = 10;
    assert_eq!(
        // SAFETY: Null options pointer returns `INVALID_PARAMETERS`.
        unsafe { get_join_info(0, std::ptr::null(), std::ptr::null_mut(), &mut len) },
        INVALID_PARAMETERS
    );
    assert_eq!(
        // SAFETY: Null `len` pointer returns `INVALID_PARAMETERS`.
        unsafe {
            get_join_info(
                0,
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        },
        INVALID_PARAMETERS
    );

    // Foreign keys and invalid status are ignored; updating an existing key at MAX_DATA_KEYS works.
    let mut kv: Vec<(String, String)> = (0..MAX_DATA_KEYS)
        .map(|n| (format!("{DATA}k{n:02}"), "v1".into()))
        .collect();
    kv.push(("steam:status".into(), "ignored".into()));
    kv.push((KEY_STATUS.into(), "not-a-number".into()));
    kv.push((format!("{DATA}k00"), "v2".into()));
    let m = from_keys(&kv);
    assert_eq!(m.status, None);
    assert_eq!(m.data.len(), MAX_DATA_KEYS);
    assert_eq!(m.data.get("k00").map(String::as_str), Some("v2"));

    // Invite join info is clamped to MAX_VALUE_LEN at a UTF-8 boundary and NUL-free.
    let long_utf8 = "é".repeat(200);
    let c_join = join_info_cstr(&long_utf8);
    assert!(c_join.as_bytes().len() <= MAX_VALUE_LEN);
    assert!(c_join.to_str().unwrap().chars().all(|c| c == 'é'));
    assert_eq!(join_info_cstr("a\0b").to_str().unwrap(), "ab");
}

#[test]
fn join_info_cstr_handles_clean_empty_and_multiple_nuls() {
    assert_eq!(join_info_cstr("").to_bytes(), b"");
    assert_eq!(join_info_cstr("clean:info").to_bytes(), b"clean:info");
    assert_eq!(join_info_cstr("a\0b\0c").to_bytes(), b"abc");
}
