use super::*;

#[test]
fn splits_http_and_ws_urls_safely() {
    assert_eq!(
        split_http_url("https://nk.example.test:7350/v2/account/authenticate/device?create=1"),
        Some((
            "nk.example.test:7350",
            "/v2/account/authenticate/device?create=1"
        ))
    );
    assert_eq!(
        split_http_url("http://nk.example.test:7350/v2/account"),
        Some(("nk.example.test:7350", "/v2/account"))
    );
    assert_eq!(
        split_http_url("wss://user:pass@nk.example.test/ws?token=abc"),
        Some(("nk.example.test", "/ws?token=abc"))
    );
    assert_eq!(
        split_http_url("HTTPS://API.EXAMPLE.TEST/iam/v3/oauth/token"),
        Some(("API.EXAMPLE.TEST", "/iam/v3/oauth/token"))
    );
    assert_eq!(
        split_http_url("https://api.example.test?foo=1"),
        Some(("api.example.test", "/"))
    );
    assert_eq!(
        split_http_url("https://api.example.test:7350#section"),
        Some(("api.example.test:7350", "/"))
    );
    assert_eq!(
        split_http_url("https://user:pass@api.example.test?a=1#b"),
        Some(("api.example.test", "/"))
    );
    assert_eq!(
        split_http_url("https://api.example.test"),
        Some(("api.example.test", "/"))
    );
    assert_eq!(split_http_url("https://?only-query"), None);
    assert_eq!(split_http_url("https://#only-frag"), None);
    assert_eq!(split_http_url("ftp://files.example.test/a"), None);
    assert_eq!(split_http_url("https:///no-host"), None);
}

#[test]
fn matches_all_baas_signatures_with_sdk_gating() {
    let all_on = |_| true;
    assert_eq!(
        match_signature("/v2/account/authenticate/steam?create=true", all_on),
        Some(Service::Nakama)
    );
    assert_eq!(
        match_signature("/v2/account", all_on),
        Some(Service::Nakama)
    );
    assert_eq!(
        match_signature("/v2/rpc/my_rpc", all_on),
        Some(Service::Nakama)
    );
    assert_eq!(
        match_signature("/ws?lang=en&status=true&token=abc", all_on),
        Some(Service::Nakama)
    );
    assert_eq!(match_signature("/ws?lang=en", all_on), None);
    assert_eq!(match_signature("/v2/accounts", all_on), None);

    assert_eq!(
        match_signature("/dispatcherv2", all_on),
        Some(Service::BrainCloud)
    );
    assert_eq!(
        match_signature("/matchmake/joinOrCreate/room", all_on),
        Some(Service::Colyseus)
    );
    assert_eq!(
        match_signature("/matchmake/join/room", all_on),
        Some(Service::Colyseus)
    );
    assert_eq!(
        match_signature("/iam/v3/oauth/token", all_on),
        Some(Service::AccelByte)
    );
    assert_eq!(
        match_signature("/game/v2/session/guest", all_on),
        Some(Service::LootLocker)
    );
    assert_eq!(
        match_signature("/basic/accounts/me", all_on),
        Some(Service::Beamable)
    );
    assert_eq!(
        match_signature("/v1/account/auth", all_on),
        Some(Service::Pragma)
    );

    let only_colyseus = |s| s == Service::Colyseus;
    assert_eq!(match_signature("/v2/account", only_colyseus), None);
    assert_eq!(
        match_signature("/matchmake/joinOrCreate/r", only_colyseus),
        Some(Service::Colyseus)
    );
}

#[test]
fn sanitizes_rejects_localhost_ips_wildcards_and_single_labels() {
    assert_eq!(
        sanitize_learned_host("NK.Example.Test:7350."),
        Some("nk.example.test".to_string())
    );
    assert_eq!(sanitize_learned_host("localhost"), None);
    assert_eq!(sanitize_learned_host("api.localhost"), None);
    assert_eq!(sanitize_learned_host("127.0.0.1:443"), None);
    assert_eq!(sanitize_learned_host("192.168.1.10"), None);
    assert_eq!(sanitize_learned_host("[::1]:7350"), None);
    assert_eq!(sanitize_learned_host("*.example.test"), None);
    assert_eq!(sanitize_learned_host("intranet"), None);
    assert_eq!(sanitize_learned_host("bad..host.test"), None);
    assert_eq!(sanitize_learned_host("bad/host.test"), None);
}

#[test]
fn extracts_hosts_from_unreal_ini_and_unity_json_configs() {
    let ini = "\
[/Script/AccelByteUe4Sdk.AccelByteSettings]
BaseUrl=https://studio.selfhosted.test/
IamServerUrl=https://iam.selfhosted.test/iam
[OtherSection]
BaseUrl=https://unrelated.example.test/
";
    let found = extract_hosts_from_config_text("defaultengine.ini", ini, &[Service::AccelByte]);
    assert_eq!(
        found,
        vec![
            (Service::AccelByte, "studio.selfhosted.test".to_string()),
            (Service::AccelByte, "iam.selfhosted.test".to_string()),
        ]
    );

    let json = r#"{
        "host": "nk.my-studio.test:7350",
        "unrelated": "https://cdn.example.test"
    }"#;
    let found_nk = extract_hosts_from_config_text("nakama_config.json", json, &[Service::Nakama]);
    assert_eq!(
        found_nk,
        vec![(Service::Nakama, "nk.my-studio.test".to_string())]
    );

    // Generic file name ignores generic `host` key, only matches explicit keys.
    let found_generic = extract_hosts_from_config_text("settings.json", json, &[Service::Nakama]);
    assert!(found_generic.is_empty());
}

#[test]
fn scans_game_dir_configs_including_unreal_and_unity_subdirs() {
    let dir = std::env::temp_dir().join(format!("peerparty-cfgscan-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let unreal_cfg = dir.join("MyGame").join("Config");
    let unity_sa = dir.join("MyGame_Data").join("StreamingAssets");
    std::fs::create_dir_all(&unreal_cfg).unwrap();
    std::fs::create_dir_all(&unity_sa).unwrap();
    std::fs::write(
        unreal_cfg.join("DefaultEngine.ini"),
        "[/Script/AccelByteUe4Sdk.AccelByteSettings]\nBaseUrl=https://ags.custom.test\n",
    )
    .unwrap();
    std::fs::write(
        unity_sa.join("nakama.json"),
        r#"{"serverHost":"nk.custom.test:7350"}"#,
    )
    .unwrap();
    // Binary file with .pak extension must be ignored.
    std::fs::write(dir.join("game.pak"), b"nakamaHost=bad.ignored.test").unwrap();

    let found = scan_game_dir_configs(&dir, &[Service::AccelByte, Service::Nakama]);
    assert!(found.contains(&(Service::AccelByte, "ags.custom.test".to_string())));
    assert!(found.contains(&(Service::Nakama, "nk.custom.test".to_string())));
    assert!(!found.iter().any(|(_, h)| h == "bad.ignored.test"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn persists_deduplicates_and_bounds_config_json() {
    let dir = std::env::temp_dir().join(format!("peerparty-learn-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let path = dir.join("config.json");

    assert!(persist_host(&path, "nk1.example.test").unwrap());
    assert!(!persist_host(&path, "nk1.example.test").unwrap());
    assert!(persist_host(&path, "nk2.example.test").unwrap());

    let text = std::fs::read_to_string(&path).unwrap();
    assert_eq!(
        parse_existing_hosts(&text),
        vec!["nk1.example.test", "nk2.example.test"]
    );

    for i in 0..MAX_HOSTS + 5 {
        let _ = persist_host(&path, &format!("h{i}.example.test"));
    }
    let text = std::fs::read_to_string(&path).unwrap();
    assert_eq!(parse_existing_hosts(&text).len(), MAX_HOSTS);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn generation_bumps_only_when_new_host_is_recorded() {
    let host = format!("gen-test-{}.example.test", std::process::id());
    let before = generation();
    assert!(record_learned(Service::Nakama, &host));
    let after_first = generation();
    assert!(after_first > before);
    assert!(is_learned("nakama", &host));
    assert!(is_any_learned(&host));
    assert!(needs_dynamic_cert(&host));
    assert!(!record_learned(Service::Nakama, &host));
    assert_eq!(generation(), after_first);
}

#[test]
fn pending_probe_negative_caches_non_matching_requests() {
    let host = format!("telemetry-probe-{}.example.test", std::process::id());
    {
        let mut pending = crate::sys::lock(&STATE.pending_probes);
        pending.insert(host.clone());
        HAS_PENDING_PROBES.store(true, Ordering::Release);
    }
    assert!(is_pending_probe(&host));
    assert!(needs_dynamic_cert(&host));
    // Non-matching path removes from pending and negative-caches it.
    assert_eq!(resolve_probe(&host, "/v1/telemetry/ping"), None);
    assert!(!is_pending_probe(&host));
    assert!(is_rejected_probe(&host));
    assert!(crate::sys::lock(&STATE.rejected_probes).contains(&host));
}
