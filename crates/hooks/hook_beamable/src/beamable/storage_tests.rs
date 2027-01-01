use super::*;

#[test]
fn stats_set_add_and_read_roundtrip() {
    let obj = "client.public.player.12345";
    let (c1, _) = handle_stats(
        "POST",
        &format!("/object/stats/{obj}/client"),
        r#"{"set":{"alias":"Alice","wins":"3"}}"#,
    );
    assert_eq!(c1, 200);

    let (c2, _) = handle_stats(
        "POST",
        &format!("/object/stats/{obj}/client"),
        r#"{"add":{"wins":"2"}}"#,
    );
    assert_eq!(c2, 200);

    let (c3, body) = handle_stats(
        "GET",
        &format!("/object/stats/{obj}/client?stats=alias,wins"),
        "",
    );
    assert_eq!(c3, 200);
    let j = Json::parse(&body).expect("json");
    assert_eq!(j.get("stats").get_str("alias"), Some("Alice"));
    assert_eq!(j.get("stats").get_str("wins"), Some("5"));
}

#[test]
fn cloudsave_presigned_url_and_manifest_roundtrip() {
    let (c1, b1) = handle_cloudsaving(
        "POST",
        "/basic/cloudsaving/data/uploadURL",
        r#"{"request":[{"objectKey":"slot1/save.dat","sizeInBytes":5}]}"#,
        "api.beamable.com",
    );
    assert_eq!(c1, 200);
    let j1 = Json::parse(&b1).expect("json");
    assert_eq!(
        j1.get("response")
            .as_arr()
            .first()
            .and_then(|v| v.get_str("url")),
        Some("https://api.beamable.com/pp-cloudsave/slot1/save.dat")
    );
}

#[test]
fn stats_batch_post_reads_json_body_object_ids() {
    let obj = "client.public.player.54321";
    let (c1, _) = handle_stats(
        "POST",
        &format!("/object/stats/{obj}/client"),
        r#"{"set":{"rank":"gold"}}"#,
    );
    assert_eq!(c1, 200);

    let (c2, b2) = handle_stats(
        "POST",
        "/basic/stats/batch",
        &format!(r#"{{"objectIds":["{obj}"]}}"#),
    );
    assert_eq!(c2, 200);
    let j2 = Json::parse(&b2).expect("json");
    let first = j2.get("results").as_arr().first().expect("result");
    assert_eq!(first.get("stats").get_str("rank"), Some("gold"));
}

#[test]
fn cloudsave_binary_blob_roundtrips_without_utf8_corruption() {
    let raw = vec![0x1f, 0x8b, 0x08, 0x00, 0xff, 0xfe, 0x00, 0x42];
    let (c1, _) = handle_cloudsave_blob("PUT", "slot_bin/save.bin", &raw);
    assert_eq!(c1, 200);
    let (c2, got) = handle_cloudsave_blob("GET", "slot_bin/save.bin", &[]);
    assert_eq!(c2, 200);
    assert_eq!(got, raw);
}

#[test]
fn blob_path_for_does_not_collide_slash_and_double_underscore() {
    let p_slash = blob_path_for("a/b").expect("slash path");
    let p_under = blob_path_for("a__b").expect("underscore path");
    let p_pct = blob_path_for("a%2Fb").expect("percent path");
    assert_ne!(p_slash, p_under);
    assert_ne!(p_slash, p_pct);
    assert_ne!(p_under, p_pct);
}

#[test]
fn blob_path_for_handles_flat_nested_percent_special_and_empty_keys() {
    let name = |key: &str| {
        blob_path_for(key).and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
    };

    // Flat keys and leading slashes / whitespace.
    assert_eq!(name("save1.dat").as_deref(), Some("save1.dat.bin"));
    assert_eq!(
        name("  /save-1_a.dat ").as_deref(),
        Some("save-1_a.dat.bin")
    );

    // Nested slashes encoded as %2F.
    assert_eq!(
        name("slot1/sub/save.dat").as_deref(),
        Some("slot1%2Fsub%2Fsave.dat.bin"),
    );

    // '%' and other non-allowed chars map to '_'.
    assert_eq!(name("a%2Fb").as_deref(), Some("a_2Fb.bin"));
    assert_eq!(name("a b:c?d!").as_deref(), Some("a_b_c_d_.bin"));
    assert_eq!(name("aé/b").as_deref(), Some("a_%2Fb.bin"));

    // Empty, traversal, backslash, and overlong keys are rejected.
    assert_eq!(name(""), None);
    assert_eq!(name("   "), None);
    assert_eq!(name("///"), None);
    assert_eq!(name(" /  "), None);
    assert_eq!(name("../secret"), None);
    assert_eq!(name("a/..b"), None);
    assert_eq!(name(r"a\b"), None);
    let too_long = "x".repeat(241);
    assert_eq!(name(&too_long), None);
}

#[test]
fn stats_reject_overlong_object_id_keys_and_snapshot() {
    let long_obj = "o".repeat(MAX_STAT_KEY_LEN + 1);
    let (code, _) = handle_stats(
        "POST",
        &format!("/object/stats/{long_obj}/client"),
        r#"{"set":{"k":"v"}}"#,
    );
    assert_eq!(code, 400);

    let obj = "client.public.player.99999";
    let long_key = "k".repeat(MAX_STAT_KEY_LEN + 1);
    let (code, _) = handle_stats(
        "POST",
        &format!("/object/stats/{obj}/client"),
        &format!(r#"{{"set":{{"{long_key}":"v","ok":"1"}}}}"#),
    );
    assert_eq!(code, 200);
    let (_, body) = handle_stats("GET", &format!("/object/stats/{obj}/client"), "");
    let stats = Json::parse(&body).expect("json");
    assert_eq!(stats.get("stats").get_str("ok"), Some("1"));
    assert_eq!(stats.get("stats").get_str(&long_key), None);

    let huge = "x".repeat(MAX_SAVE_BLOB_BYTES + 1);
    let err = write_stats_snapshot(u64::MAX, &huge).expect_err("oversized snapshot rejected");
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
}
