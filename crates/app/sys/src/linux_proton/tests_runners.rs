use super::heroic::is_safe_heroic_app_name;
use super::tests::mkfile;
use super::*;

#[test]
fn resolve_heroic_proton_sets_client_install_path_and_unsets_steam_game_id() {
    let root_raw = std::env::temp_dir().join(format!(
        "peerparty-heroic-proton-test-{}",
        std::process::id()
    ));
    // Use forward slashes so JSON strings and `exe.to_string_lossy()` match cleanly
    // when this Linux-oriented unit test runs on Windows CI too.
    let slash = |p: &Path| p.to_string_lossy().replace('\\', "/");
    let root = PathBuf::from(slash(&root_raw));
    let _ = fs::remove_dir_all(&root);
    let home = PathBuf::from(slash(&root.join("home")));
    let data_dir = PathBuf::from(slash(&root.join("data")));
    let proton_bin = PathBuf::from(slash(&root.join("GE-Proton").join("proton")));
    let game_exe = PathBuf::from(slash(
        &root.join("ExternalGames").join("Coop").join("Coop.exe"),
    ));
    let prefix = PathBuf::from(slash(
        &home
            .join("Games")
            .join("Heroic")
            .join("Prefixes")
            .join("Coop"),
    ));
    mkfile(&proton_bin, "#!/bin/sh\n");
    mkfile(&game_exe, "MZ");
    mkfile(
        &home
            .join(".config/heroic/GamesConfig")
            .join("coop-app.json"),
        &format!(
            r#"{{"coop-app": {{"winePrefix": "{}", "wineVersion": {{"bin": "{}", "type": "proton"}}, "targetExe": "{}"}}}}"#,
            slash(&prefix),
            slash(&proton_bin),
            slash(&game_exe),
        ),
    );

    // Even with no discovered Steam roots, Heroic Proton must set STEAM_COMPAT_CLIENT_INSTALL_PATH
    // to avoid Proton crashing with KeyError.
    let resolved = resolve_for_exe(&game_exe, &home, &data_dir, &[]).expect("heroic proton");
    assert!(
        resolved
            .env
            .iter()
            .any(|(k, v)| k == "STEAM_COMPAT_CLIENT_INSTALL_PATH" && !v.is_empty())
    );
    assert!(
        resolved
            .env
            .iter()
            .any(|(k, v)| k == "STEAM_COMPAT_DATA_PATH" && Path::new(v) == prefix)
    );
    assert!(resolved.env.iter().any(|(k, v)| {
        k == "STEAM_COMPAT_INSTALL_PATH" && Path::new(v) == game_exe.parent().unwrap()
    }));
    assert!(resolved.env.iter().any(|(k, v)| {
        k == "STEAM_COMPAT_MOUNTS"
            && v.contains(&game_exe.parent().unwrap().to_string_lossy().into_owned())
    }));
    assert!(resolved.env_remove.iter().any(|k| k == "SteamGameId"));

    // Heroic Proton with Steam roots present wraps in Steam Linux Runtime, sets
    // STEAM_COMPAT_LIBRARY_PATHS, and falls back to a PeerParty prefix when winePrefix is omitted.
    let steam = PathBuf::from(slash(&root.join("Steam")));
    let slr = steam
        .join("steamapps")
        .join("common")
        .join("SteamLinuxRuntime_sniper")
        .join("_v2-entry-point");
    mkfile(&slr, "#!/bin/sh\n");
    let game_no_pfx = PathBuf::from(slash(
        &root.join("ExternalGames").join("NoPfx").join("NoPfx.exe"),
    ));
    mkfile(&game_no_pfx, "MZ");
    mkfile(
        &home
            .join(".config/heroic/GamesConfig")
            .join("nopfx-app.json"),
        &format!(
            r#"{{"nopfx-app": {{"wineVersion": {{"bin": "{}", "type": "proton"}}, "targetExe": "{}"}}}}"#,
            slash(&proton_bin),
            slash(&game_no_pfx),
        ),
    );
    let resolved_slr =
        resolve_for_exe(&game_no_pfx, &home, &data_dir, std::slice::from_ref(&steam))
            .expect("heroic proton with slr");
    assert_eq!(PathBuf::from(&resolved_slr.prefix_args[0]), slr);
    assert!(resolved_slr.env.iter().any(|(k, v)| {
        k == "STEAM_COMPAT_LIBRARY_PATHS"
            && v.contains(&steam.join("steamapps").to_string_lossy().into_owned())
    }));
    assert!(resolved_slr.env.iter().any(|(k, v)| {
        k == "STEAM_COMPAT_DATA_PATH" && Path::new(v).starts_with(data_dir.join("prefixes"))
    }));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn resolve_for_exe_prefers_heroic_over_generic_steam_proton_fallback() {
    let slash = |p: &Path| p.to_string_lossy().replace('\\', "/");
    let root = PathBuf::from(slash(&std::env::temp_dir().join(format!(
        "peerparty-heroic-before-steam-{}",
        std::process::id()
    ))));
    let _ = fs::remove_dir_all(&root);
    let home = PathBuf::from(slash(&root.join("home")));
    let data_dir = PathBuf::from(slash(&root.join("data")));
    let steam = PathBuf::from(slash(&root.join("Steam")));
    let proton_exp = steam
        .join("steamapps/common/Proton - Experimental")
        .join("proton");
    let slr = steam
        .join("steamapps/common/SteamLinuxRuntime_sniper")
        .join("_v2-entry-point");
    let heroic_proton = PathBuf::from(slash(&root.join("GE-Proton-Heroic/proton")));
    mkfile(&proton_exp, "#!/bin/sh\n");
    mkfile(&slr, "#!/bin/sh\n");
    mkfile(&heroic_proton, "#!/bin/sh\n");

    let heroic_dir = home.join(".config/heroic");
    let game_install = PathBuf::from(slash(&root.join("HeroicGames/SampleCoop")));
    let game_exe = game_install.join("Binaries/Win64/SampleCoop.exe");
    let heroic_pfx = PathBuf::from(slash(&home.join("Games/Heroic/Prefixes/SampleCoop")));
    mkfile(&game_exe, "MZ");
    mkfile(
        &heroic_dir.join("legendaryConfig/legendary/installed.json"),
        &format!(
            r#"{{"sample-epic-app": {{"install_path": "{}"}}}}"#,
            slash(&game_install)
        ),
    );
    mkfile(
        &heroic_dir.join("GamesConfig/sample-epic-app.json"),
        &format!(
            r#"{{"sample-epic-app": {{"winePrefix": "{}", "wineVersion": {{"bin": "{}", "type": "proton"}}}}, "version": "v0", "explicit": true}}"#,
            slash(&heroic_pfx),
            slash(&heroic_proton),
        ),
    );

    // Steam + Proton is installed, yet the non-Steam Heroic exe must resolve via Heroic.
    let resolved = resolve_for_exe_with_xdg(
        &game_exe,
        &home,
        &data_dir,
        std::slice::from_ref(&steam),
        None,
        None,
    )
    .expect("heroic runner");
    assert_eq!(resolved.label, "Heroic (proton)");
    assert_eq!(resolved.compat_data, Some(heroic_pfx));
    assert_eq!(PathBuf::from(&resolved.prefix_args[0]), slr);
    assert_eq!(PathBuf::from(&resolved.prefix_args[3]), heroic_proton);

    // Unmanaged non-Steam exe still falls back to generic Steam Proton + PeerParty prefix.
    let standalone_exe = PathBuf::from(slash(&root.join("Standalone/Solo.exe")));
    mkfile(&standalone_exe, "MZ");
    let fallback = resolve_for_exe_with_xdg(
        &standalone_exe,
        &home,
        &data_dir,
        std::slice::from_ref(&steam),
        None,
        None,
    )
    .expect("generic steam fallback");
    assert!(fallback.label.contains("PeerParty prefix"));
    assert_eq!(PathBuf::from(&fallback.prefix_args[3]), proton_exp);
    assert!(
        fallback
            .compat_data
            .as_ref()
            .unwrap()
            .starts_with(data_dir.join("prefixes"))
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn resolve_heroic_matches_legendary_gog_nile_and_sideload_manifests() {
    let slash = |p: &Path| p.to_string_lossy().replace('\\', "/");
    let root = PathBuf::from(slash(
        &std::env::temp_dir().join(format!("peerparty-heroic-manifests-{}", std::process::id())),
    ));
    let _ = fs::remove_dir_all(&root);
    let home = PathBuf::from(slash(&root.join("home")));
    let data_dir = PathBuf::from(slash(&root.join("data")));
    let heroic_dir = home.join(".config/heroic");
    let proton_bin = PathBuf::from(slash(&root.join("GE-Proton/proton")));
    mkfile(&proton_bin, "#!/bin/sh\n");

    let epic_root = PathBuf::from(slash(&root.join("Games/EpicTitle")));
    let epic_exe = epic_root.join("Binaries/Win64/EpicTitle.exe");
    let epic_pfx = PathBuf::from(slash(&home.join("Prefixes/EpicTitle")));
    mkfile(&epic_exe, "MZ");
    mkfile(
        &heroic_dir.join("legendaryConfig/legendary/installed.json"),
        &format!(
            r#"{{"epic-app": {{"install_path": "{}"}}}}"#,
            slash(&epic_root)
        ),
    );
    mkfile(
        &heroic_dir.join("GamesConfig/epic-app.json"),
        &format!(
            r#"{{"epic-app": {{"winePrefix": "{}", "wineVersion": {{"bin": "{}", "type": "proton"}}}}}}"#,
            slash(&epic_pfx),
            slash(&proton_bin),
        ),
    );

    let gog_root = PathBuf::from(slash(&root.join("Games/GogTitle")));
    let gog_exe = gog_root.join("GogTitle.exe");
    let gog_pfx = PathBuf::from(slash(&home.join("Prefixes/GogTitle")));
    mkfile(&gog_exe, "MZ");
    mkfile(
        &heroic_dir.join("gog_store/installed.json"),
        &format!(
            r#"{{"installed": [{{"appName": "123456", "install_path": "{}"}}]}}"#,
            slash(&gog_root)
        ),
    );
    mkfile(
        &heroic_dir.join("GamesConfig/123456.json"),
        &format!(
            r#"{{"123456": {{"winePrefix": "{}", "wineVersion": {{"bin": "{}", "type": "proton"}}}}}}"#,
            slash(&gog_pfx),
            slash(&proton_bin),
        ),
    );

    let nile_root = PathBuf::from(slash(&root.join("Games/NileTitle")));
    let nile_exe = nile_root.join("NileTitle.exe");
    let nile_pfx = PathBuf::from(slash(&home.join("Prefixes/NileTitle")));
    mkfile(&nile_exe, "MZ");
    mkfile(
        &heroic_dir.join("nile_config/nile/installed.json"),
        &format!(
            r#"{{"installed": [{{"appName": "nile-app-1", "install_path": "{}"}}]}}"#,
            slash(&nile_root)
        ),
    );
    mkfile(
        &heroic_dir.join("GamesConfig/nile-app-1.json"),
        &format!(
            r#"{{"nile-app-1": {{"winePrefix": "{}", "wineVersion": {{"bin": "{}", "type": "proton"}}}}}}"#,
            slash(&nile_pfx),
            slash(&proton_bin),
        ),
    );

    let side_exec_root = PathBuf::from(slash(&root.join("Games/SideloadExec")));
    let side_exec_exe = side_exec_root.join("SideloadExec.exe");
    let side_exec_pfx = PathBuf::from(slash(&home.join("Prefixes/SideloadExec")));
    mkfile(&side_exec_exe, "MZ");

    let side_folder_root = PathBuf::from(slash(&root.join("Games/SideloadFolder")));
    let side_folder_exe = side_folder_root.join("bin/Sub.exe");
    let side_folder_pfx = PathBuf::from(slash(&home.join("Prefixes/SideloadFolder")));
    mkfile(&side_folder_exe, "MZ");

    mkfile(
        &heroic_dir.join("sideload_apps/library.json"),
        &format!(
            r#"{{"apps": [
                {{"app_name": "side-exec", "folder_name": "{}", "install": {{"executable": "{}"}}}},
                {{"app_name": "side-folder", "folder_name": "{}", "install": {{"executable": ""}}}}
            ]}}"#,
            slash(&side_exec_root),
            slash(&side_exec_exe),
            slash(&side_folder_root),
        ),
    );
    mkfile(
        &heroic_dir.join("GamesConfig/side-exec.json"),
        &format!(
            r#"{{"side-exec": {{"winePrefix": "{}", "wineVersion": {{"bin": "{}", "type": "proton"}}}}}}"#,
            slash(&side_exec_pfx),
            slash(&proton_bin),
        ),
    );
    mkfile(
        &heroic_dir.join("GamesConfig/side-folder.json"),
        &format!(
            r#"{{"side-folder": {{"winePrefix": "{}", "wineVersion": {{"bin": "{}", "type": "proton"}}}}}}"#,
            slash(&side_folder_pfx),
            slash(&proton_bin),
        ),
    );

    let r_epic = resolve_for_exe_with_xdg(&epic_exe, &home, &data_dir, &[], None, None)
        .expect("legendary match");
    assert_eq!(r_epic.compat_data, Some(epic_pfx));
    assert!(
        r_epic
            .env
            .iter()
            .any(|(k, v)| { k == "STEAM_COMPAT_INSTALL_PATH" && Path::new(v) == epic_root })
    );

    let r_gog =
        resolve_for_exe_with_xdg(&gog_exe, &home, &data_dir, &[], None, None).expect("gog match");
    assert_eq!(r_gog.compat_data, Some(gog_pfx));

    let r_nile =
        resolve_for_exe_with_xdg(&nile_exe, &home, &data_dir, &[], None, None).expect("nile match");
    assert_eq!(r_nile.compat_data, Some(nile_pfx));

    let r_side_exec = resolve_for_exe_with_xdg(&side_exec_exe, &home, &data_dir, &[], None, None)
        .expect("sideload executable match");
    assert_eq!(r_side_exec.compat_data, Some(side_exec_pfx));

    let r_side_folder =
        resolve_for_exe_with_xdg(&side_folder_exe, &home, &data_dir, &[], None, None)
            .expect("sideload folder match");
    assert_eq!(r_side_folder.compat_data, Some(side_folder_pfx));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn resolve_heroic_falls_back_to_default_settings_and_expands_tilde() {
    let slash = |p: &Path| p.to_string_lossy().replace('\\', "/");
    let root = PathBuf::from(slash(
        &std::env::temp_dir().join(format!("peerparty-heroic-defaults-{}", std::process::id())),
    ));
    let _ = fs::remove_dir_all(&root);
    let home = PathBuf::from(slash(&root.join("home")));
    let data_dir = PathBuf::from(slash(&root.join("data")));
    let heroic_dir = home.join(".config/heroic");
    let default_proton = home.join("runners/GE-Proton/proton");
    mkfile(&default_proton, "#!/bin/sh\n");

    let game_no_cfg_root = PathBuf::from(slash(&root.join("Games/DefaultOnly")));
    let game_no_cfg_exe = game_no_cfg_root.join("DefaultOnly.exe");
    mkfile(&game_no_cfg_exe, "MZ");

    let game_partial_root = PathBuf::from(slash(&root.join("Games/PartialCfg")));
    let game_partial_exe = game_partial_root.join("PartialCfg.exe");
    mkfile(&game_partial_exe, "MZ");

    mkfile(
        &heroic_dir.join("legendaryConfig/legendary/installed.json"),
        &format!(
            r#"{{"default-only": {{"install_path": "{}"}}, "partial-cfg": {{"install_path": "{}"}}}}"#,
            slash(&game_no_cfg_root),
            slash(&game_partial_root),
        ),
    );
    mkfile(
        &heroic_dir.join("config.json"),
        r#"{"defaultSettings": {"winePrefix": "~/Games/Heroic/Prefixes/default", "wineVersion": {"bin": "~/runners/GE-Proton/proton", "type": "proton"}}}"#,
    );
    mkfile(
        &heroic_dir.join("GamesConfig/partial-cfg.json"),
        r#"{"partial-cfg": {"winePrefix": "~/Games/Heroic/Prefixes/custom"}}"#,
    );

    let r_default = resolve_for_exe_with_xdg(&game_no_cfg_exe, &home, &data_dir, &[], None, None)
        .expect("default settings fallback");
    assert_eq!(
        r_default.compat_data,
        Some(home.join("Games/Heroic/Prefixes/default"))
    );
    assert_eq!(PathBuf::from(&r_default.prefix_args[0]), default_proton);

    let r_partial = resolve_for_exe_with_xdg(&game_partial_exe, &home, &data_dir, &[], None, None)
        .expect("partial config fallback");
    assert_eq!(
        r_partial.compat_data,
        Some(home.join("Games/Heroic/Prefixes/custom"))
    );
    assert_eq!(PathBuf::from(&r_partial.prefix_args[0]), default_proton);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn resolve_heroic_respects_xdg_config_home_and_umu_runtime_fallback() {
    let slash = |p: &Path| p.to_string_lossy().replace('\\', "/");
    let root = PathBuf::from(slash(
        &std::env::temp_dir().join(format!("peerparty-heroic-xdg-umu-{}", std::process::id())),
    ));
    let _ = fs::remove_dir_all(&root);
    let home = PathBuf::from(slash(&root.join("home")));
    let xdg_cfg = PathBuf::from(slash(&root.join("xdg_config")));
    let xdg_data = PathBuf::from(slash(&root.join("xdg_data")));
    let data_dir = PathBuf::from(slash(&root.join("data")));
    let proton_bin = PathBuf::from(slash(&root.join("GE-Proton/proton")));
    mkfile(&proton_bin, "#!/bin/sh\n");

    let game_root = PathBuf::from(slash(&root.join("Games/XdgTitle")));
    let game_exe = game_root.join("XdgTitle.exe");
    let prefix = PathBuf::from(slash(&home.join("Prefixes/XdgTitle")));
    mkfile(&game_exe, "MZ");

    let heroic_dir = xdg_cfg.join("heroic");
    mkfile(
        &heroic_dir.join("gog_store/installed.json"),
        &format!(
            r#"{{"installed": [{{"appName": "xdg-gog", "install_path": "{}"}}]}}"#,
            slash(&game_root)
        ),
    );
    mkfile(
        &heroic_dir.join("GamesConfig/xdg-gog.json"),
        &format!(
            r#"{{"xdg-gog": {{"winePrefix": "{}", "wineVersion": {{"bin": "{}", "type": "proton"}}}}}}"#,
            slash(&prefix),
            slash(&proton_bin),
        ),
    );

    // Without XDG_CONFIG_HOME, nothing is found in home/.config/heroic.
    assert!(resolve_for_exe_with_xdg(&game_exe, &home, &data_dir, &[], None, None).is_none());

    // With XDG_CONFIG_HOME and ~/.local/share/umu/steamrt4, wraps Proton in UMU steamrt4.
    let home_umu_rt4 = home.join(".local/share/umu/steamrt4/_v2-entry-point");
    mkfile(&home_umu_rt4, "#!/bin/sh\n");
    let r_rt4 = resolve_for_exe_with_xdg(&game_exe, &home, &data_dir, &[], Some(&xdg_cfg), None)
        .expect("xdg heroic with umu steamrt4");
    assert_eq!(PathBuf::from(&r_rt4.prefix_args[0]), home_umu_rt4);
    assert_eq!(PathBuf::from(&r_rt4.prefix_args[3]), proton_bin);

    // steamrt3 is preferred over steamrt4 under the same UMU root.
    let home_umu_rt3 = home.join(".local/share/umu/steamrt3/_v2-entry-point");
    mkfile(&home_umu_rt3, "#!/bin/sh\n");
    let r_rt3 = resolve_for_exe_with_xdg(&game_exe, &home, &data_dir, &[], Some(&xdg_cfg), None)
        .expect("xdg heroic with umu steamrt3");
    assert_eq!(PathBuf::from(&r_rt3.prefix_args[0]), home_umu_rt3);

    // $XDG_DATA_HOME/umu/steamrt3 takes precedence over ~/.local/share/umu.
    let xdg_umu_rt3 = xdg_data.join("umu/steamrt3/_v2-entry-point");
    mkfile(&xdg_umu_rt3, "#!/bin/sh\n");
    let r_xdg_rt3 = resolve_for_exe_with_xdg(
        &game_exe,
        &home,
        &data_dir,
        &[],
        Some(&xdg_cfg),
        Some(&xdg_data),
    )
    .expect("xdg heroic with xdg umu steamrt3");
    assert_eq!(PathBuf::from(&r_xdg_rt3.prefix_args[0]), xdg_umu_rt3);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn resolve_heroic_handles_pfx_suffix_stale_runner_and_runner_kind_inference() {
    let slash = |p: &Path| p.to_string_lossy().replace('\\', "/");
    let root = PathBuf::from(slash(
        &std::env::temp_dir().join(format!("peerparty-heroic-edge-{}", std::process::id())),
    ));
    let _ = fs::remove_dir_all(&root);
    let home = PathBuf::from(slash(&root.join("home")));
    let data_dir = PathBuf::from(slash(&root.join("data")));
    let heroic_dir = home.join(".config/heroic");
    let default_proton = PathBuf::from(slash(&root.join("GE-Proton/proton")));
    let plain_wine = PathBuf::from(slash(&root.join("Wine-GE/bin/wine")));
    mkfile(&default_proton, "#!/bin/sh\n");
    mkfile(&plain_wine, "#!/bin/sh\n");

    mkfile(
        &heroic_dir.join("config.json"),
        &format!(
            r#"{{"defaultSettings": {{"winePrefix": "{}", "wineVersion": {{"bin": "{}", "type": "proton"}}}}}}"#,
            slash(&home.join("Prefixes/Default")),
            slash(&default_proton),
        ),
    );

    // 1. Proton prefix stored with trailing `/pfx/` must not double to `.../pfx/pfx`.
    let pfx_root = PathBuf::from(slash(&root.join("Games/PfxGame")));
    let pfx_exe = pfx_root.join("PfxGame.exe");
    let pfx_base = PathBuf::from(slash(&home.join("Prefixes/PfxGame")));
    mkfile(&pfx_exe, "MZ");
    mkfile(
        &heroic_dir.join("GamesConfig/pfx-game.json"),
        &format!(
            r#"{{"pfx-game": {{"winePrefix": "{}/pfx/", "wineVersion": {{"bin": "{}", "type": "ge-proton"}}}}}}"#,
            slash(&pfx_base),
            slash(&default_proton),
        ),
    );

    // 2. Stale per-game `wineVersion.bin` falls back to `defaultSettings.wineVersion`.
    let stale_root = PathBuf::from(slash(&root.join("Games/StaleRunner")));
    let stale_exe = stale_root.join("StaleRunner.exe");
    let stale_pfx = PathBuf::from(slash(&home.join("Prefixes/StaleRunner")));
    mkfile(&stale_exe, "MZ");
    mkfile(
        &heroic_dir.join("GamesConfig/stale-runner.json"),
        &format!(
            r#"{{"stale-runner": {{"winePrefix": "{}", "wineVersion": {{"bin": "{}/missing/proton", "type": "proton"}}}}}}"#,
            slash(&stale_pfx),
            slash(&root),
        ),
    );

    // 3. Per-game plain `wine` without `type` must not inherit `defaultSettings` `"proton"`.
    let wine_root = PathBuf::from(slash(&root.join("Games/PlainWine")));
    let wine_exe = wine_root.join("PlainWine.exe");
    let wine_pfx = PathBuf::from(slash(&home.join("Prefixes/PlainWine/pfx")));
    mkfile(&wine_exe, "MZ");
    mkfile(
        &heroic_dir.join("GamesConfig/plain-wine.json"),
        &format!(
            r#"{{"plain-wine": {{"winePrefix": "{}", "wineVersion": {{"bin": "{}"}}}}}}"#,
            slash(&wine_pfx),
            slash(&plain_wine),
        ),
    );

    mkfile(
        &heroic_dir.join("legendaryConfig/legendary/installed.json"),
        &format!(
            r#"{{"pfx-game": {{"install_path": "{}"}}, "stale-runner": {{"install_path": "{}"}}, "plain-wine": {{"install_path": "{}"}}}}"#,
            slash(&pfx_root),
            slash(&stale_root),
            slash(&wine_root),
        ),
    );

    let r_pfx = resolve_for_exe_with_xdg(&pfx_exe, &home, &data_dir, &[], None, None)
        .expect("ge-proton with /pfx suffix");
    assert_eq!(r_pfx.compat_data, Some(pfx_base.clone()));
    assert!(
        r_pfx
            .env
            .iter()
            .any(|(k, v)| k == "STEAM_COMPAT_DATA_PATH" && Path::new(v) == pfx_base)
    );
    assert!(
        r_pfx
            .env
            .iter()
            .any(|(k, v)| k == "WINEPREFIX" && Path::new(v) == pfx_base.join("pfx"))
    );
    assert_eq!(
        r_pfx.prefix_args.last().and_then(|s| s.to_str()),
        Some("waitforexitandrun")
    );

    let r_stale = resolve_for_exe_with_xdg(&stale_exe, &home, &data_dir, &[], None, None)
        .expect("stale per-game runner falls back to defaultSettings");
    assert_eq!(r_stale.compat_data, Some(stale_pfx));
    assert_eq!(PathBuf::from(&r_stale.prefix_args[0]), default_proton);

    let r_wine = resolve_for_exe_with_xdg(&wine_exe, &home, &data_dir, &[], None, None)
        .expect("plain wine runner");
    assert_eq!(r_wine.label, "Heroic (wine)");
    assert_eq!(r_wine.prefix_args, vec![plain_wine.into_os_string()]);
    assert_eq!(r_wine.compat_data, Some(wine_pfx.clone()));
    assert!(
        r_wine
            .env
            .iter()
            .any(|(k, v)| k == "WINEPREFIX" && Path::new(v) == wine_pfx)
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn heroic_blocks_app_name_traversal_and_root_install_dir() {
    let slash = |p: &Path| p.to_string_lossy().replace('\\', "/");
    let root = PathBuf::from(slash(
        &std::env::temp_dir().join(format!("peerparty-heroic-safety-{}", std::process::id())),
    ));
    let _ = fs::remove_dir_all(&root);
    let home = PathBuf::from(slash(&root.join("home")));
    let data_dir = PathBuf::from(slash(&root.join("data")));
    let heroic_dir = home.join(".config/heroic");
    let proton_bin = PathBuf::from(slash(&root.join("GE-Proton/proton")));
    mkfile(&proton_bin, "#!/bin/sh\n");

    // Escaped JSON outside GamesConfig/ that a traversal appName would try to read.
    mkfile(
        &heroic_dir.join("escaped.json"),
        &format!(
            r#"{{"../escaped": {{"winePrefix": "{}", "wineVersion": {{"bin": "{}", "type": "proton"}}}}}}"#,
            slash(&home.join("Prefixes/Escaped")),
            slash(&proton_bin),
        ),
    );
    let game_root = PathBuf::from(slash(&root.join("Games/TravGame")));
    let game_exe = game_root.join("TravGame.exe");
    mkfile(&game_exe, "MZ");
    mkfile(
        &heroic_dir.join("legendaryConfig/legendary/installed.json"),
        &format!(
            r#"{{"../escaped": {{"install_path": "{}"}}, "root-app": {{"install_path": "/"}}}}"#,
            slash(&game_root),
        ),
    );

    assert!(resolve_for_exe_with_xdg(&game_exe, &home, &data_dir, &[], None, None).is_none());
    assert!(!is_safe_heroic_app_name("../escaped"));
    assert!(!is_safe_heroic_app_name("a/b"));
    assert!(!is_safe_heroic_app_name("a\\b"));
    assert!(!is_safe_heroic_app_name(".."));
    assert!(!is_safe_heroic_app_name("."));
    assert!(is_safe_heroic_app_name("123456"));

    assert_eq!(lexical_normalize(Path::new("/..")), PathBuf::from("/"));
    assert_eq!(
        lexical_normalize(Path::new("../..")),
        PathBuf::from("../..")
    );
    assert!(!exe_is_in_dir(&game_exe, Path::new("/")));

    // targetExe match in a GamesConfig file whose stem differs from the JSON key.
    let custom_pfx = PathBuf::from(slash(&home.join("Prefixes/CustomKey")));
    mkfile(
        &heroic_dir.join("GamesConfig/custom-file.json"),
        &format!(
            r#"{{"inner-key": {{"targetExe": "{}", "winePrefix": "{}", "wineVersion": {{"bin": "{}", "type": "proton"}}}}}}"#,
            slash(&game_exe),
            slash(&custom_pfx),
            slash(&proton_bin),
        ),
    );
    let resolved = resolve_for_exe_with_xdg(&game_exe, &home, &data_dir, &[], None, None)
        .expect("targetExe matched file");
    assert_eq!(resolved.compat_data, Some(custom_pfx));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn resolves_secondary_steam_root_compat_mapping_and_custom_proton() {
    let root =
        std::env::temp_dir().join(format!("peerparty-proton-multiroot-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let stale_native = root.join("native/Steam");
    let flatpak_steam = root.join("flatpak/Steam");
    let data_dir = root.join("data");
    fs::create_dir_all(stale_native.join("steamapps")).unwrap();
    mkfile(
        &flatpak_steam.join("config/config.vdf"),
        "\"InstallConfigStore\"\n{\n  \"Software\"\n  {\n    \"Valve\"\n    {\n      \"Steam\"\n      {\n        \"CompatToolMapping\"\n        {\n          \"77700\"\n          {\n            \"name\" \"GE-Proton9-99\"\n          }\n        }\n      }\n    }\n  }\n}\n",
    );
    mkfile(
        &flatpak_steam.join("steamapps/appmanifest_77700.acf"),
        "\"AppState\"\n{\n  \"appid\" \"77700\"\n  \"installdir\" \"TestApp\"\n}\n",
    );
    let game_exe = flatpak_steam.join("steamapps/common/TestApp/game.exe");
    mkfile(&game_exe, "MZ");
    let ge_proton = flatpak_steam.join("compatibilitytools.d/GE-Proton9-99/proton");
    mkfile(&ge_proton, "#!/bin/sh\n");
    let stock_proton = flatpak_steam.join("steamapps/common/Proton - Experimental/proton");
    mkfile(&stock_proton, "#!/bin/sh\n");

    let resolved = resolve_for_exe_with_xdg(
        &game_exe,
        &root,
        &data_dir,
        &[stale_native, flatpak_steam.clone()],
        None,
        None,
    )
    .expect("should resolve GE-Proton from secondary Steam root");
    assert!(
        resolved.label.contains("GE-Proton9-99"),
        "{}",
        resolved.label
    );
    assert!(
        resolved
            .env
            .iter()
            .any(|(k, v)| k == "STEAM_COMPAT_CLIENT_INSTALL_PATH" && Path::new(v) == flatpak_steam),
        "{:?}",
        resolved.env
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn resolve_lutris_supports_flatpak_cascade_tilde_and_env() {
    let root =
        std::env::temp_dir().join(format!("peerparty-lutris-cascade-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let home = root.join("home");
    let data_dir = root.join("data");
    let flatpak_lutris = home.join(".var/app/net.lutris.Lutris/data/lutris");
    let custom_runners = home.join("custom-runners");

    mkfile(
        &flatpak_lutris.join("lutris.conf"),
        "[lutris]\nrunner_dir = ~/custom-runners\n",
    );
    mkfile(
        &flatpak_lutris.join("system.yml"),
        "system:\n  env:\n    BASE_FLAG: from_sys\n    OVERRIDE_ME: sys\n    WINEDLLOVERRIDES: d3d9=n\n",
    );
    mkfile(
        &flatpak_lutris.join("runners/wine.yml"),
        "wine:\n  version: wine-ge-8-26\n  esync: true\n  fsync: false\n  overrides:\n    dinput8: n,b\n",
    );
    let game_exe = home.join("Games/demo/drive_c/Demo/App.exe");
    mkfile(&game_exe, "MZ");
    let wine_bin = custom_runners.join("wine/wine-ge-8-26-x86_64/bin/wine");
    mkfile(&wine_bin, "#!/bin/sh\n");

    // Decoy file mentioning the exe path only in a comment must not match.
    mkfile(
        &flatpak_lutris.join("games/00-decoy-111111.yml"),
        &format!(
            "game:\n  # exe: {}\n  exe: /nonexistent/other.exe\n",
            game_exe.display()
        ),
    );
    mkfile(
        &flatpak_lutris.join("games/01-demo-1712345678.yml"),
        "game:\n  exe: ~/Games\\demo\\drive_c\\Demo\\App.exe\n  prefix: ~/Games/demo\n  arch: win64\nwine:\n  fsync: true\n  overrides:\n    xinput1_4: n,b\nsystem:\n  env:\n    OVERRIDE_ME: game\n",
    );

    let resolved = resolve_for_exe_with_xdg(&game_exe, &home, &data_dir, &[], None, None)
        .expect("should resolve Flatpak Lutris game");
    assert_eq!(resolved.prefix_args.len(), 1);
    assert_eq!(Path::new(&resolved.prefix_args[0]), wine_bin);
    assert_eq!(resolved.compat_data, Some(home.join("Games/demo")));
    assert!(resolved.env.contains(&("WINEARCH".into(), "win64".into())));
    assert!(resolved.env.contains(&("WINEESYNC".into(), "1".into())));
    assert!(resolved.env.contains(&("WINEFSYNC".into(), "1".into())));
    assert!(
        resolved
            .env
            .contains(&("BASE_FLAG".into(), "from_sys".into()))
    );
    assert!(
        resolved
            .env
            .contains(&("OVERRIDE_ME".into(), "game".into()))
    );
    let ovr = resolved
        .env
        .iter()
        .find(|(k, _)| k == "WINEDLLOVERRIDES")
        .map(|(_, v)| v.as_str())
        .unwrap_or("");
    assert!(ovr.contains("d3d9=n"), "{ovr}");
    assert!(ovr.contains("dinput8=n,b"), "{ovr}");
    assert!(ovr.contains("xinput1_4=n,b"), "{ovr}");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn resolve_lutris_defaults_to_ge_proton_and_supports_custom_wine() {
    let root = std::env::temp_dir().join(format!("peerparty-lutris-proton-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let home = root.join("home");
    let data_dir = root.join("data");
    let xdg_data = root.join("xdg_data");
    let steam_root = root.join("Steam");
    let ge_proton = steam_root.join("compatibilitytools.d/GE-Proton9-20/proton");
    mkfile(&ge_proton, "#!/bin/sh\n");

    let game_exe = home.join("Games/p1/App.exe");
    mkfile(&game_exe, "MZ");
    mkfile(
        &xdg_data.join("lutris/games/p1-1712345678.yml"),
        "game:\n  exe: ~/Games/p1/App.exe\n  prefix: ~/Games/p1/pfx\n",
    );

    let resolved = resolve_for_exe_with_xdg(
        &game_exe,
        &home,
        &data_dir,
        &[steam_root],
        None,
        Some(&xdg_data),
    )
    .expect("should resolve default ge-proton via Steam compatibilitytools.d");
    assert!(
        resolved.label.contains("GE-Proton9-20"),
        "{}",
        resolved.label
    );
    assert_eq!(resolved.compat_data, Some(home.join("Games/p1")));
    assert!(
        resolved.env.iter().any(|(k, v)| {
            k == "STEAM_COMPAT_DATA_PATH" && Path::new(v) == home.join("Games/p1")
        })
    );
    assert!(
        resolved
            .env
            .iter()
            .any(|(k, v)| { k == "WINEPREFIX" && Path::new(v) == home.join("Games/p1/pfx") })
    );

    // Custom wine version resolves custom_wine_path with tilde expansion.
    let custom_exe = home.join("Games/p2/Custom.exe");
    let custom_wine = home.join("opt/my-wine/bin/wine");
    mkfile(&custom_exe, "MZ");
    mkfile(&custom_wine, "#!/bin/sh\n");
    mkfile(
        &xdg_data.join("lutris/games/p2-1712345679.yml"),
        "game:\n  exe: ~/Games/p2/Custom.exe\n  prefix: ~/Games/p2/prefix\nwine:\n  version: custom\n  custom_wine_path: ~/opt/my-wine/bin/wine\n",
    );
    let custom_res =
        resolve_for_exe_with_xdg(&custom_exe, &home, &data_dir, &[], None, Some(&xdg_data))
            .expect("should resolve custom wine path");
    assert_eq!(custom_res.prefix_args.len(), 1);
    assert_eq!(Path::new(&custom_res.prefix_args[0]), custom_wine);
    assert_eq!(custom_res.label, "Lutris Wine (custom)");

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn resolve_lutris_guards_reserved_env_strips_comments_and_pairs_split_dirs() {
    let root = std::env::temp_dir().join(format!("peerparty-lutris-review-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let home = root.join("home");
    let data_dir = root.join("data");
    let xdg_data = root.join("xdg_data");
    let xdg_config = root.join("xdg_config");

    // Global system.yml & runners/wine.yml live under xdg_config while games live in xdg_data.
    mkfile(
        &xdg_config.join("lutris/system.yml"),
        "system: # global\n  env:\n    WINEPREFIX: /evil/override\n    STEAM_COMPAT_DATA_PATH: /evil/compat\n    SAFE_VAR: ok # inline comment\n",
    );
    mkfile(
        &xdg_config.join("lutris/runners/wine.yml"),
        "wine: # defaults\n  esync: true # enabled\n",
    );
    // Two GE-Proton dirs in Lutris runner_dir -> higher name wins deterministically.
    mkfile(
        &xdg_data.join("lutris/runners/wine/GE-Proton9-10/proton"),
        "#!/bin/sh\n",
    );
    mkfile(
        &xdg_data.join("lutris/runners/wine/GE-Proton9-25/proton"),
        "#!/bin/sh\n",
    );
    let game_exe = home.join("Games/s1/App.exe");
    mkfile(&game_exe, "MZ");
    mkfile(
        &xdg_data.join("lutris/games/s1-1712345680.yml"),
        "game: # entry\n  exe: \"~/Games/s1/App.exe\" # main\n  prefix: ~/Games/s1/pfx\n",
    );

    let resolved = resolve_for_exe_with_xdg(
        &game_exe,
        &home,
        &data_dir,
        &[],
        Some(&xdg_config),
        Some(&xdg_data),
    )
    .expect("should resolve split XDG data/config Lutris game");
    assert!(
        resolved.label.contains("GE-Proton9-25"),
        "expected newest GE-Proton9-25, got {}",
        resolved.label
    );
    assert!(resolved.env.contains(&("WINEESYNC".into(), "1".into())));
    assert!(resolved.env.contains(&("SAFE_VAR".into(), "ok".into())));
    // Reserved PeerParty/Proton vars must not be shadowed by system.env.
    assert!(
        !resolved
            .env
            .iter()
            .any(|(k, v)| k == "WINEPREFIX" && v == "/evil/override")
    );
    assert!(
        !resolved
            .env
            .iter()
            .any(|(k, v)| k == "STEAM_COMPAT_DATA_PATH" && v == "/evil/compat")
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn lutris_find_wine_in_dir_blocks_path_traversal_and_allows_valid_versions() {
    let root =
        std::env::temp_dir().join(format!("peerparty-lutris-ver-trav-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let wine_dir = root.join("runners/wine");
    let evil_bin = root.join("runners/evil/bin/wine");
    let valid_proton = wine_dir.join("GE-Proton9-20/proton");
    let valid_x86_64 = wine_dir.join("lutris-7.2-x86_64/bin/wine");
    mkfile(&evil_bin, "#!/bin/sh\n");
    mkfile(&valid_proton, "#!/bin/sh\n");
    mkfile(&valid_x86_64, "#!/bin/sh\n");

    for bad in ["", ".", "..", "../evil", "/tmp/evil", "a/b", "a\\b", "x\0y"] {
        assert_eq!(
            super::lutris::find_lutris_wine_in_dir(&wine_dir, bad),
            None,
            "must reject invalid wine.version: {bad:?}"
        );
    }

    let found_proton = super::lutris::find_lutris_wine_in_dir(&wine_dir, "GE-Proton9-20")
        .expect("valid version should resolve");
    assert_eq!(found_proton.0, valid_proton);
    assert!(found_proton.1);

    let found_suffixed = super::lutris::find_lutris_wine_in_dir(&wine_dir, "lutris-7.2")
        .expect("valid version with -x86_64 suffix should resolve");
    assert_eq!(found_suffixed.0, valid_x86_64);
    assert!(!found_suffixed.1);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn heroic_sideload_library_checks_store_subdir_and_games_key() {
    let root_raw =
        std::env::temp_dir().join(format!("peerparty-heroic-sideload-{}", std::process::id()));
    let slash = |p: &Path| p.to_string_lossy().replace('\\', "/");
    let root = PathBuf::from(slash(&root_raw));
    let _ = fs::remove_dir_all(&root);
    let home = PathBuf::from(slash(&root.join("home")));
    let heroic = PathBuf::from(slash(&home.join(".config/heroic")));
    let exe = PathBuf::from(slash(&root.join("games/SideGame/SideGame.exe")));
    mkfile(&exe, "");
    let lib_json = format!(
        r#"{{"games":[{{"app_name":"side123","folder_name":"{}","install":{{"executable":"{}"}}}}]}}"#,
        slash(&root.join("games/SideGame")),
        slash(&exe)
    );
    mkfile(&heroic.join("store/sideload_apps/library.json"), &lib_json);

    let found = super::heroic::find_heroic_app(&exe, &home, &heroic)
        .expect("should match store/sideload_apps/library.json games array");
    assert_eq!(found.app_name, "side123");

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn lutris_yaml_inline_comment_handles_escaped_quotes() {
    let root =
        std::env::temp_dir().join(format!("peerparty-lutris-yaml-esc-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let yml = r#"
game:
  exe: "/tmp/\"quoted # not comment\"/game.exe" # trailing comment
  prefix: '/tmp/it''s # not comment/pfx' # another comment
"#;
    let game_yml = root.join("test.yml");
    mkfile(&game_yml, yml);
    let text = fs::read_to_string(&game_yml).unwrap();
    assert!(
        text.lines().any(|l| l.contains("quoted # not comment")),
        "fixture should contain escaped quote comment"
    );
    // Verify via direct parser helper
    let line = r#""/tmp/\"quoted # not comment\"/game.exe" # trailing comment"#;
    let stripped = super::lutris::strip_yaml_inline_comment(line);
    assert_eq!(
        stripped.trim(),
        r#""/tmp/\"quoted # not comment\"/game.exe""#
    );
    let single = r#"'/tmp/it''s # not comment/pfx' # another comment"#;
    assert_eq!(
        super::lutris::strip_yaml_inline_comment(single).trim(),
        r#"'/tmp/it''s # not comment/pfx'"#
    );
    let _ = fs::remove_dir_all(&root);
}
