use super::*;

#[test]
fn issue_url_fits_in_qr_code() {
    let gist = format!("{GIST_HOST}/example/0123456789abcdef0123456789abcdef");
    let url = build_issue_url(&gist);
    assert!(url.starts_with(&format!("{GITHUB}/{REPO}/issues/new?labels=bug&body=")));
    assert!(url.contains("gist.github.com"));
    assert!(
        QrCode::encode(url.as_bytes()).is_some(),
        "issue URL ({} bytes) should fit in QR",
        url.len()
    );
}

#[test]
fn bundle_redacts_and_truncates_logs() {
    let dir =
        std::env::temp_dir().join(format!("peerparty-log-upload-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("game-1.log"),
        "ok line\npath=/home/alice/games/foo\nmail=alice@example.com\n",
    )
    .unwrap();
    fs::write(dir.join("empty.log"), "").unwrap();

    let bundle = build_bundle(&dir).unwrap();
    let _ = fs::remove_dir_all(&dir);

    assert_eq!(bundle.log_count, 1);
    assert!(bundle.files.contains_key("00-system-info.txt"));
    let content = bundle.files.get("game-1.log").unwrap();
    assert!(
        !content.contains("alice"),
        "username should be redacted: {content}"
    );
    assert!(
        !content.contains("example.com"),
        "email should be redacted: {content}"
    );
}

#[test]
fn token_round_trip_and_auth_error_detection() {
    let dir = std::env::temp_dir().join(format!("peerparty-token-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let path = dir.join("github-gist-token");
    save_token_to(&path, "gho_testToken12345").unwrap();
    assert_eq!(
        load_token_from(&path).as_deref(),
        Some("gho_testToken12345")
    );
    save_token_to(&path, "gho_rotatedToken67890").unwrap();
    assert_eq!(
        load_token_from(&path).as_deref(),
        Some("gho_rotatedToken67890")
    );
    let leftovers: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
        .collect();
    assert!(leftovers.is_empty(), "atomic token save left temp files");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
    let _ = fs::remove_dir_all(&dir);

    assert!(is_auth_error("HTTP 401"));
    assert!(is_auth_error(
        "curl: (22) The requested URL returned error: 401"
    ));
    assert!(!is_auth_error("HTTP 403"));
    assert!(is_forbidden_error("HTTP 403"));
    assert!(is_forbidden_error(
        "curl: (22) The requested URL returned error: 403"
    ));
    assert!(!is_auth_error("HTTP 500"));
    assert!(!is_auth_error("could not resolve host"));
    assert!(!is_auth_error("timeout after 4012 ms"));
    assert!(!is_auth_error("WinHttpSendRequest: 1401"));
    assert!(!is_forbidden_error("connect to 127.0.0.1:4030 failed"));
}

#[test]
fn percent_encode_preserves_unreserved_and_uses_upper_hex() {
    assert_eq!(percent_encode("AZaz09-_.~"), "AZaz09-_.~");
    assert_eq!(
        percent_encode("a b/c?d=1&e\n\0"),
        "a%20b%2Fc%3Fd%3D1%26e%0A%00"
    );
    assert_eq!(percent_encode("é"), "%C3%A9");
}
