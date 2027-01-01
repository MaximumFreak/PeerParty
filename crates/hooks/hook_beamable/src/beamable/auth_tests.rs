use super::*;

#[test]
fn guest_and_basic_token_login_succeed() {
    let (c1, b1) = handle_auth(
        "POST",
        "/api/auth/tokens/guest",
        "{}",
        Some("12345.DE_TEST"),
    );
    assert_eq!(c1, 200);
    let j1 = Json::parse(&b1).expect("json");
    assert!(
        j1.get_str("accessToken")
            .is_some_and(|t| t.starts_with("pp-beam-at-"))
    );

    let (c2, b2) = handle_auth(
        "POST",
        "/basic/auth/token",
        r#"{"grant_type":"guest","device_id":"dev-1"}"#,
        None,
    );
    assert_eq!(c2, 200);
    let j2 = Json::parse(&b2).expect("json");
    assert_eq!(j2.get_str("token_type"), Some("Bearer"));
}

#[test]
fn commerce_and_payment_paths_are_refused() {
    assert!(is_commerce_or_payment_path(
        "/basic/payments/steam/purchase/begin"
    ));
    assert!(is_commerce_or_payment_path("/basic/payments"));
    assert!(is_commerce_or_payment_path("/basic/commerce"));
    assert!(is_commerce_or_payment_path("/basic/commerce/catalog"));
    assert!(is_commerce_or_payment_path("/object/commerce/123/purchase"));
    assert!(is_commerce_or_payment_path("/api/store/items"));
    assert!(is_commerce_or_payment_path("/api/store"));
    assert!(is_commerce_or_payment_path("/api/stores"));
    assert!(!is_commerce_or_payment_path("/api/lobbies"));
    assert!(!is_commerce_or_payment_path("/basic/cloudsaving/"));
    assert!(!is_commerce_or_payment_path("/ordered"));
    assert!(!is_commerce_or_payment_path("/storefront"));
    assert!(!is_commerce_or_payment_path("/administrator"));
    assert!(!is_commerce_or_payment_path("/api/billing_info"));
}

#[test]
fn commerce_path_refusal_blocks_encoding_and_traversal_bypasses() {
    for bypass in [
        "/basic/%70ayments/steam",
        "/basic/%2570ayments/steam",
        "/api/auth/../payments/foo",
        "/api/auth/%2e%2e/payments/foo",
        "/api/auth/%252e%252e/payments/foo",
        r"/basic\payments/foo",
        r"/api\store\items",
        "/basic//payments///steam",
        "/basic/./payments/steam",
        "/basic/payments;v=1/steam",
        "/api/payments/../lobbies",
        "/basic/payments%00/steam",
    ] {
        assert!(
            is_commerce_or_payment_path(bypass),
            "expected commerce bypass to be refused: {bypass}"
        );
    }
    assert!(!is_commerce_or_payment_path("/api/auth/../lobbies"));
    assert!(!is_commerce_or_payment_path("/basic//cloudsaving/./data"));
}

#[test]
fn realm_defaults_advertise_beamable_websocket() {
    let (code, body) = handle_realm_defaults("api.beamable.com:443");
    assert_eq!(code, 200);
    let j = Json::parse(&body).expect("json");
    assert_eq!(
        j.get("websocketConfig").get_str("provider"),
        Some("beamable")
    );
    assert_eq!(
        j.get("websocketConfig").get_str("uri"),
        Some("wss://api.beamable.com/connect")
    );
}

#[test]
fn iso_utc_formats_epoch_and_known_date() {
    assert_eq!(iso_utc(0), "1970-01-01T00:00:00Z");
    assert_eq!(iso_utc(1_700_000_000), "2023-11-14T22:13:20Z");
}

#[test]
fn object_accounts_endpoints_return_account_and_availability() {
    let (c1, b1) = handle_accounts("GET", "/object/accounts/12345/", "");
    assert_eq!(c1, 200);
    assert!(Json::parse(&b1).expect("json").get("id").as_i64().is_some());

    let (c2, b2) = handle_accounts(
        "PUT",
        "/object/accounts/12345/me",
        r#"{"userName":"AuditPlayer","language":"en"}"#,
    );
    assert_eq!(c2, 200);
    assert_eq!(
        Json::parse(&b2).expect("json").get_str("alias"),
        Some("AuditPlayer")
    );

    let (c3, b3) = handle_accounts("GET", "/object/accounts/12345/available/device-id", "");
    assert_eq!(c3, 200);
    assert_eq!(
        Json::parse(&b3).expect("json").get_bool("available"),
        Some(true)
    );
}

#[test]
fn external_identity_attach_and_detach_round_trips() {
    let (c1, b1) = handle_accounts(
        "POST",
        "/basic/accounts/external_identity",
        r#"{"provider_service":"test_service","provider_namespace":"ns1","external_token":"tok"}"#,
    );
    assert_eq!(c1, 200);
    assert_eq!(
        Json::parse(&b1).expect("json").get_str("result"),
        Some("ok")
    );

    let (c2, b2) = handle_accounts("GET", "/basic/accounts/me", "");
    assert_eq!(c2, 200);
    let j2 = Json::parse(&b2).expect("json");
    assert!(
        j2.get("external")
            .as_arr()
            .iter()
            .any(|e| e.get_str("providerService") == Some("test_service")
                && e.get_str("providerNamespace") == Some("ns1"))
    );

    let (c3, b3) = handle_accounts(
        "DELETE",
        "/basic/accounts/external_identity",
        r#"{"provider_service":"test_service","provider_namespace":"ns1"}"#,
    );
    assert_eq!(c3, 200);
    let j3 = Json::parse(&b3).expect("json");
    assert!(
        !j3.get("external")
            .as_arr()
            .iter()
            .any(|e| e.get_str("providerService") == Some("test_service"))
    );
}

#[test]
fn external_identity_delete_ignores_empty_filters_and_clamps_long_fields() {
    let long_svc = "s".repeat(MAX_FIELD_LEN + 32);
    let clamped_svc = clamp_str(&long_svc);
    let post_body =
        format!(r#"{{"provider_service":"{long_svc}","provider_namespace":"ns_guard"}}"#);
    let (c1, _) = handle_accounts("POST", "/basic/accounts/external_identity", &post_body);
    assert_eq!(c1, 200);

    for empty_body in ["{}", r#"{"provider_namespace":""}"#] {
        let (cd, bd) = handle_accounts("DELETE", "/basic/accounts/external_identity", empty_body);
        assert_eq!(cd, 200);
        let jd = Json::parse(&bd).expect("json");
        assert!(
            jd.get("external")
                .as_arr()
                .iter()
                .any(
                    |e| e.get_str("providerService") == Some(clamped_svc.as_str())
                        && e.get_str("providerNamespace") == Some("ns_guard")
                )
        );
    }

    let del_body =
        format!(r#"{{"provider_service":"{long_svc}","provider_namespace":"ns_guard"}}"#);
    let (c2, b2) = handle_accounts("DELETE", "/basic/accounts/external_identity", &del_body);
    assert_eq!(c2, 200);
    let j2 = Json::parse(&b2).expect("json");
    assert!(
        !j2.get("external")
            .as_arr()
            .iter()
            .any(|e| e.get_str("providerService") == Some(clamped_svc.as_str()))
    );
}
