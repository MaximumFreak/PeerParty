use std::ffi::OsString;

use super::common::join_library_paths;
use super::slot::needs_container_staging;
use super::*;

pub(super) fn mkfile(p: &Path, content: &str) {
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, content).unwrap();
}

#[test]
fn resolves_steam_app_proton_slr_and_compatdata() {
    let root = std::env::temp_dir().join(format!("peerparty-proton-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let steam = root.join("Steam");
    let extra_lib = root.join("ExtraLib");
    let data_dir = root.join("data");

    mkfile(
        &steam.join("steamapps").join("libraryfolders.vdf"),
        &format!(
            "\"libraryfolders\"\n{{\n  \"0\"\n  {{\n    \"path\"\t\t\"{}\"\n  }}\n  \"1\"\n  {{\n    \"path\"\t\t\"{}\"\n  }}\n}}\n",
            steam.display(),
            extra_lib.display(),
        ),
    );
    mkfile(
        &steam.join("config/config.vdf"),
        "\"InstallConfigStore\"\n{\n  \"Software\"\n  {\n    \"Valve\"\n    {\n      \"Steam\"\n      {\n        \"CompatToolMapping\"\n        {\n          \"0\"\n          {\n            \"name\" \"proton_experimental\"\n          }\n          \"48000\"\n          {\n            \"name\" \"GE-Proton9-20\"\n          }\n        }\n      }\n    }\n  }\n}\n",
    );
    let proton_exp = steam
        .join("steamapps")
        .join("common")
        .join("Proton - Experimental")
        .join("proton");
    let proton_ge = steam
        .join("compatibilitytools.d")
        .join("GE-Proton9-20")
        .join("proton");
    let slr = steam
        .join("steamapps")
        .join("common")
        .join("SteamLinuxRuntime_sniper")
        .join("_v2-entry-point");
    mkfile(&proton_exp, "#!/bin/sh\n");
    mkfile(&proton_ge, "#!/bin/sh\n");
    mkfile(&slr, "#!/bin/sh\n");

    // Steam app 48000 installed in extra_lib, mapped to GE-Proton9-20.
    mkfile(
        &extra_lib.join("steamapps").join("appmanifest_48000.acf"),
        "\"AppState\"\n{\n  \"appid\" \"48000\"\n  \"installdir\" \"SampleCoop\"\n}\n",
    );
    let game_exe = extra_lib
        .join("steamapps")
        .join("common")
        .join("SampleCoop")
        .join("SampleCoop.exe");
    mkfile(&game_exe, "MZ");

    let resolved = resolve_for_exe(&game_exe, &root, &data_dir, std::slice::from_ref(&steam))
        .expect("resolved");
    assert_eq!(PathBuf::from(&resolved.prefix_args[0]), slr);
    assert_eq!(PathBuf::from(&resolved.prefix_args[3]), proton_ge);
    assert_eq!(resolved.prefix_args[4], "waitforexitandrun");
    assert!(resolved.label.contains("GE-Proton9-20") && resolved.label.contains("48000"));
    assert_eq!(
        resolved.compat_data,
        Some(extra_lib.join("steamapps").join("compatdata").join("48000"))
    );
    assert!(
        resolved
            .env
            .iter()
            .any(|(k, v)| k == "STEAM_COMPAT_APP_ID" && v == "48000")
    );
    assert!(resolved.env.iter().any(|(k, v)| {
        k == "STEAM_COMPAT_INSTALL_PATH"
            && Path::new(v)
                == extra_lib
                    .join("steamapps")
                    .join("common")
                    .join("SampleCoop")
    }));
    assert!(resolved.env.iter().any(|(k, v)| {
        k == "STEAM_COMPAT_LIBRARY_PATHS"
            && v.contains(&steam.join("steamapps").to_string_lossy().into_owned())
            && v.contains(&extra_lib.join("steamapps").to_string_lossy().into_owned())
    }));
    assert!(
        resolved
            .env
            .iter()
            .any(|(k, v)| k == "SteamOverlayGameId" && v.is_empty())
    );

    // Non-Steam Windows .exe falls back to global default Proton - Experimental + PeerParty prefix,
    // zeroes SteamAppId, unsets SteamGameId (so Proton's steam_helper skips host Steam IPC),
    // clears SteamOverlayGameId, and sets STEAM_COMPAT_INSTALL_PATH.
    let non_steam = root.join("OtherGames").join("Indie").join("Indie.exe");
    mkfile(&non_steam, "MZ");
    let resolved2 = resolve_for_exe(&non_steam, &root, &data_dir, std::slice::from_ref(&steam))
        .expect("non-steam resolved");
    assert_eq!(PathBuf::from(&resolved2.prefix_args[3]), proton_exp);
    assert!(
        resolved2
            .compat_data
            .as_ref()
            .unwrap()
            .starts_with(data_dir.join("prefixes"))
    );
    assert!(
        resolved2
            .env
            .iter()
            .any(|(k, v)| k == "SteamAppId" && v == "0")
    );
    assert!(!resolved2.env.iter().any(|(k, _)| k == "SteamGameId"));
    assert!(resolved2.env_remove.iter().any(|k| k == "SteamGameId"));
    assert!(resolved2.env.iter().any(|(k, v)| {
        k == "STEAM_COMPAT_INSTALL_PATH" && Path::new(v) == non_steam.parent().unwrap()
    }));
    assert!(
        resolved2
            .env
            .iter()
            .any(|(k, v)| k == "SteamOverlayGameId" && v.is_empty())
    );

    // External library path outside `home` populates STEAM_COMPAT_MOUNTS for pressure-vessel.
    let fake_home = root.join("home_dir");
    let resolved_ext = resolve_for_exe(
        &game_exe,
        &fake_home,
        &data_dir,
        std::slice::from_ref(&steam),
    )
    .expect("external resolved");
    assert!(resolved_ext.env.iter().any(|(k, v)| {
        k == "STEAM_COMPAT_MOUNTS"
            && v.contains(
                &extra_lib
                    .join("steamapps")
                    .join("common")
                    .join("SampleCoop")
                    .to_string_lossy()
                    .into_owned(),
            )
    }));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn merge_compat_mounts_preserves_existing_and_deduplicates() {
    assert_eq!(
        merge_compat_mounts(Some("/mnt/a:/mnt/b:"), "/mnt/b:/mnt/c"),
        "/mnt/a:/mnt/b:/mnt/c"
    );
    assert_eq!(
        merge_compat_mounts(None, "/run/media/card"),
        "/run/media/card"
    );
}

#[test]
fn proton_log_dir_isolates_per_slot() {
    let data = Path::new("/data");
    let home = Path::new("/home/player");
    let custom = Path::new("/tmp/proton-logs");
    assert_eq!(
        proton_log_dir_for_slot(Some(custom), Some(home), data, 0),
        PathBuf::from("/tmp/proton-logs/peerparty-p1")
    );
    assert_eq!(
        proton_log_dir_for_slot(None, Some(home), data, 1),
        PathBuf::from("/home/player/peerparty-p2")
    );
    assert_eq!(
        proton_log_dir_for_slot(None, None, data, 2),
        PathBuf::from("/data/logs/peerparty-p3")
    );
}

#[test]
fn find_steam_linux_runtime_prefers_sniper_then_rt4_then_soldier() {
    let root = std::env::temp_dir().join(format!("peerparty-slr-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let common = root.join("steamapps").join("common");
    let libs = std::slice::from_ref(&root);

    assert_eq!(find_steam_linux_runtime(libs), None);

    let soldier = common
        .join("SteamLinuxRuntime_soldier")
        .join("_v2-entry-point");
    mkfile(&soldier, "#!/bin/sh\n");
    assert_eq!(find_steam_linux_runtime(libs), Some(soldier));

    let rt4 = common.join("SteamLinuxRuntime_4").join("_v2-entry-point");
    mkfile(&rt4, "#!/bin/sh\n");
    assert_eq!(find_steam_linux_runtime(libs), Some(rt4));

    let sniper = common
        .join("SteamLinuxRuntime_sniper")
        .join("_v2-entry-point");
    mkfile(&sniper, "#!/bin/sh\n");
    assert_eq!(find_steam_linux_runtime(libs), Some(sniper));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn split_slot_rewrites_waitforexitandrun_to_run_preventing_wineserver_deadlock() {
    let base: Vec<OsString> = vec![
        "/slr/_v2-entry-point".into(),
        "--verb=waitforexitandrun".into(),
        "--".into(),
        "/proton/proton".into(),
        "waitforexitandrun".into(),
        "peerparty.exe".into(),
        "--hosted".into(),
        "Z:\\game.exe".into(),
    ];
    // Solo launch and staggered slot 0 keep waitforexitandrun so Proton prepares the prefix cleanly.
    assert_eq!(command_for_split_slot(&base, 0, 1, false), base);
    assert_eq!(command_for_split_slot(&base, 0, 2, false), base);

    // Staggered slot 1..N rewrite waitforexitandrun -> run so Player 2+ don't block on wineserver -w.
    let slot1 = command_for_split_slot(&base, 1, 2, false);
    assert_eq!(slot1[1], "--verb=run");
    assert_eq!(slot1[4], "run");
    assert_eq!(slot1[5], "peerparty.exe");

    // Simultaneous (--stagger 0) rewrites slot 0 too so slots can't deadlock each other.
    let sim0 = command_for_split_slot(&base, 0, 2, true);
    assert_eq!(sim0[1], "--verb=run");
    assert_eq!(sim0[4], "run");

    // Split `--verb waitforexitandrun` flag form is handled as well.
    let split_flag: Vec<OsString> = vec![
        "entry".into(),
        "--verb".into(),
        "waitforexitandrun".into(),
        "proton".into(),
        "waitforexitandrun".into(),
    ];
    let rewritten = command_for_split_slot(&split_flag, 1, 2, false);
    assert_eq!(
        rewritten,
        vec![
            OsString::from("entry"),
            "--verb".into(),
            "run".into(),
            "proton".into(),
            "run".into()
        ]
    );
}

#[test]
fn split_slot_isolates_proton_compatdata_for_secondary_slots() {
    let exe = Path::new("/games/SampleCoop/SampleCoop.exe");
    let data = Path::new("/home/player/.local/share/peerparty");
    assert_eq!(compat_data_for_split_slot(exe, data, 0, 1, true), None);
    assert_eq!(compat_data_for_split_slot(exe, data, 0, 2, true), None);
    assert_eq!(compat_data_for_split_slot(exe, data, 1, 2, false), None);
    let (c1, p1) = compat_data_for_split_slot(exe, data, 1, 2, true).expect("slot 1 compatdata");
    let (c2, p2) = compat_data_for_split_slot(exe, data, 2, 3, true).expect("slot 2 compatdata");
    assert!(c1.starts_with(data.join("prefixes")));
    assert!(c1.to_string_lossy().ends_with("-p2"));
    assert_eq!(p1, c1.join("pfx"));
    assert!(c2.to_string_lossy().ends_with("-p3"));
    assert_eq!(p2, c2.join("pfx"));
    assert_ne!(c1, c2);
}

#[test]
fn shared_shader_cache_is_stable_per_game_and_separated_by_backend() {
    let exe_a = Path::new("/games/SampleCoop/SampleCoop.exe");
    let exe_b = Path::new("/games/OtherCoop/OtherCoop.exe");
    let data = Path::new("/home/player/.local/share/peerparty");

    let root_a = shared_shader_cache_dir(exe_a, data);
    let root_b = shared_shader_cache_dir(exe_b, data);
    assert!(root_a.starts_with(data.join("shader-cache")));
    assert_eq!(root_a, shared_shader_cache_dir(exe_a, data));
    assert_ne!(root_a, root_b);

    let env_vars = shared_shader_cache_env(exe_a, data, 0);
    assert_eq!(env_vars[0], ("DXVK_STATE_CACHE_PATH", root_a.join("dxvk")));
    assert_eq!(
        env_vars[1],
        ("VKD3D_SHADER_CACHE_PATH", root_a.join("vkd3d"))
    );
    assert_eq!(env_vars[2], ("MESA_SHADER_CACHE_DIR", root_a.join("mesa")));

    let slot1_vars = shared_shader_cache_env(exe_a, data, 1);
    assert_eq!(
        slot1_vars[1],
        ("VKD3D_SHADER_CACHE_PATH", root_a.join("vkd3d-slot-1"))
    );
    assert_eq!(slot1_vars[0], env_vars[0]);
    assert_eq!(slot1_vars[2], env_vars[2]);
}

#[test]
fn seed_vkd3d_slot_cache_copies_merged_cache_only() {
    let root =
        std::env::temp_dir().join(format!("peerparty-vkd3d-seed-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let exe = Path::new("/games/SampleCoop/SampleCoop.exe");
    let cache_root = shared_shader_cache_dir(exe, &root);
    let slot0 = cache_root.join("vkd3d");
    let slot1 = cache_root.join("vkd3d-slot-1");
    mkfile(&slot0.join("vkd3d-proton.cache"), "merged-cache");
    mkfile(&slot0.join("vkd3d-proton.cache.write"), "inflight-write");

    seed_vkd3d_slot_cache(exe, &root, 1);
    assert_eq!(
        fs::read_to_string(slot1.join("vkd3d-proton.cache")).unwrap(),
        "merged-cache"
    );
    assert!(!slot1.join("vkd3d-proton.cache.write").exists());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn finds_windows_exe_across_fallback_locations() {
    let root = std::env::temp_dir().join(format!("peerparty-winexe-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let data = root.join("data");
    let helper = data.join("peerparty.exe");
    mkfile(&helper, "MZ");
    assert_eq!(
        find_windows_exe(None, Some(root.join("bin/peerparty")), &data),
        Some(helper)
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn vdf_parser_handles_escapes_comments_and_empty_installdir() {
    assert_eq!(parse_vdf_kv(r#"// "appid" "123""#), None);
    assert_eq!(
        parse_vdf_kv(r#""name"	"Foo \"Bar\" \\ Baz""#),
        Some(("name".to_string(), r#"Foo "Bar" \ Baz"#.to_string()))
    );
    assert_eq!(
        parse_vdf_kv(r#""path"	"/mnt/card\\""#),
        Some(("path".to_string(), r"/mnt/card\".to_string()))
    );

    let root = std::env::temp_dir().join(format!(
        "peerparty-proton-empty-installdir-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    let lib = root.join("Steam");
    mkfile(
        &lib.join("steamapps").join("appmanifest_100.acf"),
        "\"AppState\"\n{\n  \"appid\" \"100\"\n  \"installdir\" \"\"\n}\n",
    );
    let exe = lib
        .join("steamapps")
        .join("common")
        .join("OtherGame")
        .join("Other.exe");
    mkfile(&exe, "MZ");
    assert_eq!(match_steam_app(&exe, std::slice::from_ref(&lib)), None);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn join_library_paths_appends_steamapps_once() {
    assert_eq!(join_library_paths(&[]), None);
    let libs = vec![
        PathBuf::from("/home/player/.local/share/Steam"),
        PathBuf::from("/run/media/card/SteamLibrary/steamapps"),
    ];
    let joined = join_library_paths(&libs).expect("joined library paths");
    assert_eq!(
        joined,
        format!(
            "{}:{}",
            Path::new("/home/player/.local/share/Steam")
                .join("steamapps")
                .display(),
            Path::new("/run/media/card/SteamLibrary/steamapps").display(),
        )
    );
}

#[test]
fn container_reserved_paths_and_mounts_filter_safely() {
    assert!(is_container_reserved_path(Path::new(
        "/usr/share/peerparty"
    )));
    assert!(is_container_reserved_path(Path::new("/etc/peerparty")));
    assert!(is_container_reserved_path(Path::new("/lib/peerparty")));
    assert!(is_container_reserved_path(Path::new("/lib64/peerparty")));
    assert!(is_container_reserved_path(Path::new("/bin/peerparty")));
    assert!(is_container_reserved_path(Path::new("/sbin/peerparty")));
    assert!(is_container_reserved_path(Path::new("/app/bin/peerparty")));
    assert!(is_container_reserved_path(Path::new("/var/lib/peerparty")));
    assert!(is_container_reserved_path(Path::new(
        "/run/user/1000/peerparty"
    )));
    assert!(!is_container_reserved_path(Path::new(
        "/run/media/deck/SD/Games"
    )));
    assert!(!is_container_reserved_path(Path::new(
        "/opt/peerparty/peerparty.exe"
    )));
    assert!(!is_container_reserved_path(Path::new(
        "/usrlocal/peerparty"
    )));

    assert!(needs_container_staging(Path::new(
        "/tmp/.mount_PeerParty/usr/bin/peerparty.exe"
    )));
    assert!(needs_container_staging(Path::new(
        "/usr/share/peerparty/peerparty.exe"
    )));
    assert!(needs_container_staging(Path::new("/app/bin/peerparty.exe")));
    assert!(!needs_container_staging(Path::new(
        "/opt/peerparty/peerparty.exe"
    )));
    assert!(!needs_container_staging(Path::new(
        "/home/player/.local/share/peerparty/peerparty.exe"
    )));

    let home = Path::new("/home/player");
    let mounts = compat_mounts_for_paths(
        home,
        &[
            Path::new("/home/player/Games"),
            Path::new("/usr/share/peerparty"),
            Path::new("/run/user/1000/peerparty"),
            Path::new("/var/lib/peerparty"),
            Path::new("/opt/peerparty"),
            Path::new("/run/media/deck/SD"),
            Path::new("/opt/peerparty"),
        ],
    );
    assert_eq!(mounts.as_deref(), Some("/opt/peerparty:/run/media/deck/SD"));
}

#[test]
fn find_proton_in_roots_matches_case_insensitively_and_picks_highest() {
    let base = std::env::temp_dir().join(format!("pp-proton-r110-{}", std::process::id()));
    let common = base.join("steamapps").join("common");
    let _ = fs::remove_dir_all(&base);
    let p_short = common.join("pro");
    let p_9 = common.join("PROTON 9.0");
    let p_exp = common.join("Proton - Experimental");
    let _ = fs::create_dir_all(&p_short);
    let _ = fs::create_dir_all(&p_9);
    let _ = fs::create_dir_all(&p_exp);
    let _ = fs::write(p_short.join("proton"), "");
    let _ = fs::write(p_9.join("proton"), "");
    let _ = fs::write(p_exp.join("proton"), "");

    let found = find_proton_in_roots(&[], std::slice::from_ref(&base), None);
    assert_eq!(
        found.as_ref().map(|(_, n)| n.as_str()),
        Some("Proton - Experimental")
    );
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn steam_manifest_rejects_crafted_appid_and_installdir() {
    let root = std::env::temp_dir().join(format!("peerparty-steam-trav-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let steam = root.join("Steam");
    let data_dir = root.join("data");
    let game_exe = steam
        .join("steamapps")
        .join("common")
        .join("SampleApp")
        .join("SampleApp.exe");
    mkfile(&game_exe, "MZ");
    let escaped_exe = steam.join("steamapps").join("escaped.exe");
    mkfile(&escaped_exe, "MZ");
    let libs = std::slice::from_ref(&steam);

    // Non-digit appids must be rejected cleanly.
    for bad_id in ["", "../48000", "48000/foo", "48a00", "48000\\evil"] {
        mkfile(
            &steam.join("steamapps").join("appmanifest_bad.acf"),
            &format!(
                "\"AppState\"\n{{\n  \"appid\" \"{bad_id}\"\n  \"installdir\" \"SampleApp\"\n}}\n"
            ),
        );
        assert_eq!(
            match_steam_app_with_root(&game_exe, libs),
            None,
            "must reject appid {bad_id:?}"
        );
    }

    // Traversal / non-normal installdirs must be rejected cleanly.
    for bad_dir in ["", ".", "..", "../..", "/tmp/evil", "a/b", "a\\b", "x\0y"] {
        mkfile(
            &steam.join("steamapps").join("appmanifest_bad.acf"),
            &format!(
                "\"AppState\"\n{{\n  \"appid\" \"48000\"\n  \"installdir\" \"{bad_dir}\"\n}}\n"
            ),
        );
        assert_eq!(
            match_steam_app_with_root(&game_exe, libs),
            None,
            "must reject installdir {bad_dir:?}"
        );
        assert_eq!(
            match_steam_app_with_root(&escaped_exe, libs),
            None,
            "must reject escaped match for installdir {bad_dir:?}"
        );
    }

    // Defense-in-depth: build_steam_proton_runner falls back to PeerParty prefix for bad appid.
    let proton = steam.join("proton");
    mkfile(&proton, "#!/bin/sh\n");
    let runner = build_steam_proton_runner(
        SteamProtonCtx {
            exe: &game_exe,
            home: &root,
            data_dir: &data_dir,
            steam_root: &steam,
            libraries: libs,
            xdg_data_home: None,
        },
        Some((
            "../evil".into(),
            steam.clone(),
            steam.join("steamapps/common/SampleApp"),
        )),
        proton,
        "Proton".into(),
    );
    assert!(
        runner
            .compat_data
            .as_ref()
            .is_some_and(|p| p.starts_with(data_dir.join("prefixes")))
    );
    assert!(
        runner
            .env
            .iter()
            .any(|(k, v)| k == "STEAM_COMPAT_APP_ID" && v == "0")
    );

    // Valid numeric appid + single normal installdir succeeds.
    mkfile(
        &steam.join("steamapps").join("appmanifest_bad.acf"),
        "\"AppState\"\n{\n  \"appid\" \"48000\"\n  \"installdir\" \"SampleApp\"\n}\n",
    );
    let matched = match_steam_app_with_root(&game_exe, libs).expect("valid manifest matches");
    assert_eq!(matched.0, "48000");

    let _ = fs::remove_dir_all(&root);
}
