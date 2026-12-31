use super::*;

use crate::art as steamos_art;
use peerparty_sys::linux_vk_layer;

use crate::install::desktop_entry_content;

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("peerparty-steamos-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn detects_steamos_from_os_release_env_and_dmi() {
    assert!(is_steamos_os_release(
        "NAME=\"SteamOS\"\nID=steamos\nVERSION_ID=3.6\n"
    ));
    assert!(is_steamos_os_release("ID=\"steamos\"\n"));
    assert!(is_steamos_os_release("ID=arch\nVARIANT_ID=steamdeck\n"));
    assert!(is_steamos_os_release(
        "ID=bazzite\nVARIANT_ID=bazzite-deck\n"
    ));
    assert!(is_steamos_os_release("ID=chimeraos\n"));
    assert!(is_steamos_os_release("ID=holo\nID_LIKE=\"arch steamos\"\n"));
    assert!(!is_steamos_os_release("NAME=\"Ubuntu\"\nID=ubuntu\n"));
    assert!(!is_steamos_os_release("# ID=steamos\nID=fedora\n"));

    assert!(is_steamos_env(None, Some("1"), None));
    assert!(is_steamos_env(None, None, Some("Jupiter\n")));
    assert!(is_steamos_env(None, None, Some("Galileo")));
    assert!(is_steamos_env(None, None, Some("Valve Steam Deck")));
    assert!(!is_steamos_env(
        Some("ID=arch\n"),
        Some("0"),
        Some("Desktop PC")
    ));
    assert!(!is_steamos_env(None, None, None));
}

#[test]
fn prompt_decision_respects_steamos_registered_and_dismissed_state() {
    assert_eq!(
        prompt_decision(false, false, false),
        PromptDecision::HiddenNotSteamOs
    );
    assert_eq!(
        prompt_decision(true, true, false),
        PromptDecision::HiddenAlreadyRegistered
    );
    assert_eq!(
        prompt_decision(true, false, true),
        PromptDecision::HiddenDismissed
    );
    assert_eq!(prompt_decision(true, false, false), PromptDecision::Show);
}

#[test]
fn shortcut_appid_matches_steam_crc32_formula() {
    // Verified against Python: (zlib.crc32(b'"/home/deck/.local/share/peerparty/peerparty"PeerParty') | 0x80000000) & 0xFFFFFFFF
    let exe_q = "\"/home/deck/.local/share/peerparty/peerparty\"";
    let appid = steam_shortcut_appid(exe_q, "PeerParty");
    assert_eq!(
        appid, 0xFC8F_9894,
        "shortcut appid must match exact IEEE CRC-32 with high bit set"
    );
    assert_eq!(
        crc32_ieee(b"123456789"),
        0xCBF4_3926,
        "standard IEEE 802.3 CRC-32 check value"
    );
}

#[test]
fn shortcuts_vdf_round_trip_preserves_existing_shortcuts_and_replaces_peerparty() {
    let s = |k: &str, v: &str| VdfEntry {
        key: k.into(),
        value: VdfValue::Str(v.into()),
    };
    let u = |k: &str, v: u32| VdfEntry {
        key: k.into(),
        value: VdfValue::U32(v),
    };
    let existing_other = vec![
        u("appid", 0x9123_4567),
        s("AppName", "LanternTool"),
        s("Exe", "\"/usr/bin/lanterntool\""),
        s("StartDir", "\"/usr/bin\""),
        s("LaunchOptions", "--fullscreen"),
        VdfEntry {
            key: "CustomFloat".into(),
            value: VdfValue::Raw4(0x03, [0x00, 0x00, 0x80, 0x3f]),
        },
        VdfEntry {
            key: "CustomU64".into(),
            value: VdfValue::Raw8(0x07, 42u64.to_le_bytes()),
        },
        VdfEntry {
            key: "tags".into(),
            value: VdfValue::Map(vec![s("0", "Utilities")]),
        },
    ];
    let old_peerparty = vec![
        u("appid", 0x8000_0001),
        s("AppName", "PeerParty"),
        s("Exe", "\"/tmp/old/peerparty\""),
        s("StartDir", "\"/tmp/old\""),
    ];
    let initial_root = vec![VdfEntry {
        key: "shortcuts".into(),
        value: VdfValue::Map(vec![
            VdfEntry {
                key: "0".into(),
                value: VdfValue::Map(existing_other.clone()),
            },
            VdfEntry {
                key: "1".into(),
                value: VdfValue::Map(old_peerparty),
            },
        ]),
    }];
    let mut initial_bytes = Vec::new();
    write_vdf_map(&initial_root, &mut initial_bytes);
    assert!(is_registered_in_vdf(&initial_bytes));

    let exe = "/home/deck/.local/share/peerparty/peerparty";
    let dir = "/home/deck/.local/share/peerparty";
    let icon = "/home/deck/.local/share/peerparty/peerparty.png";
    let (appid, updated_bytes) =
        upsert_shortcuts_vdf(Some(&initial_bytes), exe, dir, icon).unwrap();
    assert!(is_registered_in_vdf(&updated_bytes));

    let mut pos = 0;
    let parsed = parse_vdf_map(&updated_bytes, &mut pos, 0).unwrap();
    assert_eq!(pos, updated_bytes.len());
    assert_eq!(parsed.len(), 1);
    let VdfValue::Map(shortcuts) = &parsed[0].value else {
        panic!("expected shortcuts map")
    };
    assert_eq!(
        shortcuts.len(),
        2,
        "old PeerParty replaced instead of duplicated"
    );
    assert_eq!(shortcuts[0].key, "0");
    assert_eq!(
        shortcuts[0].value,
        VdfValue::Map(existing_other),
        "existing shortcut preserved verbatim"
    );
    assert_eq!(shortcuts[1].key, "1");
    let VdfValue::Map(pp) = &shortcuts[1].value else {
        panic!("expected PeerParty map")
    };
    assert!(pp.contains(&u("appid", appid)));
    assert!(pp.contains(&s("AppName", "PeerParty")));
    assert!(pp.contains(&s("Exe", &format!("\"{exe}\""))));
    assert!(pp.contains(&s("StartDir", &format!("\"{dir}\""))));
    assert!(pp.contains(&s("icon", icon)));
    assert!(
        !pp.iter()
            .any(|e| e.key.to_ascii_lowercase().contains("compat")),
        "must not force Proton"
    );
}

#[test]
fn vdf_parser_enforces_depth_limit_on_small_stack() {
    let mut deep = Vec::new();
    for _ in 0..=MAX_VDF_DEPTH + 4 {
        deep.push(0x00);
        deep.extend_from_slice(b"a\0");
    }
    deep.extend(std::iter::repeat_n(0x08, MAX_VDF_DEPTH + 6));
    let handle = std::thread::Builder::new()
        .stack_size(256 * 1024)
        .spawn(move || {
            let mut pos = 0;
            parse_vdf_map(&deep, &mut pos, 0)
        })
        .unwrap();
    let res = handle.join().unwrap();
    assert!(
        res.is_err(),
        "deeply nested binary VDF must error instead of overflowing stack"
    );
}

#[test]
fn install_to_copies_binaries_writes_desktop_art_and_registers_shortcuts() {
    let root = temp_dir("install");
    let src_dir = root.join("download");
    fs::create_dir_all(&src_dir).unwrap();
    let cur_exe = src_dir.join("peerparty");
    let cur_win = src_dir.join("peerparty.exe");
    fs::write(&cur_exe, b"fake-linux-elf").unwrap();
    fs::write(&cur_win, b"fake-windows-pe").unwrap();

    let steam_root = root.join("home/.local/share/Steam");
    let profile_cfg = steam_root.join("userdata/12345678/config");
    let zero_cfg = steam_root.join("userdata/0/config");
    fs::create_dir_all(&profile_cfg).unwrap();
    fs::create_dir_all(&zero_cfg).unwrap();

    // Seed an existing shortcut in profile 12345678 so backup & preservation are tested.
    let s = |k: &str, v: &str| VdfEntry {
        key: k.into(),
        value: VdfValue::Str(v.into()),
    };
    let existing_root = vec![VdfEntry {
        key: "shortcuts".into(),
        value: VdfValue::Map(vec![VdfEntry {
            key: "0".into(),
            value: VdfValue::Map(vec![
                s("AppName", "HarborDeck"),
                s("Exe", "\"/usr/bin/harbordeck\""),
            ]),
        }]),
    }];
    let mut existing_bytes = Vec::new();
    write_vdf_map(&existing_root, &mut existing_bytes);
    fs::write(profile_cfg.join("shortcuts.vdf"), &existing_bytes).unwrap();

    assert!(!is_registered_in_steam_root(&steam_root));
    assert_eq!(steam_roots_from(&root.join("home"), None).len(), 1);

    let paths = InstallPaths {
        current_exe: cur_exe,
        install_dir: root.join("home/.local/share/peerparty"),
        bin_dir: root.join("home/.local/bin"),
        apps_dir: root.join("home/.local/share/applications"),
        icon_dir: root.join("home/.local/share/icons/hicolor/256x256/apps"),
        steam_root: Some(steam_root.clone()),
    };

    let report = install_to(&paths).unwrap();
    assert_eq!(report.profiles_updated, 1, "skips userdata/0");
    assert!(report.copied_windows_exe);
    let appid = report.appid.expect("appid returned");

    assert_eq!(
        fs::read(paths.install_dir.join("peerparty")).unwrap(),
        b"fake-linux-elf"
    );
    assert_eq!(
        fs::read(paths.install_dir.join("peerparty.exe")).unwrap(),
        b"fake-windows-pe"
    );
    assert!(paths.install_dir.join("peerparty.png").is_file());
    assert!(paths.icon_dir.join("peerparty.png").is_file());
    assert!(paths.install_dir.join("grid-capsule.png").is_file());
    assert!(paths.install_dir.join("grid-wide.png").is_file());
    assert!(paths.install_dir.join("grid-hero.png").is_file());
    assert!(paths.install_dir.join("grid-logo.png").is_file());

    let desktop = fs::read_to_string(paths.apps_dir.join("peerparty.desktop")).unwrap();
    assert!(desktop.contains("Name=PeerParty"));
    assert!(desktop.contains("StartupWMClass=peerparty"));

    assert!(
        profile_cfg.join("shortcuts.vdf.peerparty.bak").is_file(),
        "original shortcuts.vdf backed up"
    );
    assert!(is_registered_in_steam_root(&steam_root));
    assert!(
        !zero_cfg.join("shortcuts.vdf").exists(),
        "userdata/0 untouched"
    );

    let grid = profile_cfg.join("grid");
    assert_eq!(
        image::image_dimensions(grid.join(format!("{appid}p.png"))).unwrap(),
        steamos_art::CAPSULE_SIZE
    );
    assert_eq!(
        image::image_dimensions(grid.join(format!("{appid}.png"))).unwrap(),
        steamos_art::WIDE_SIZE
    );
    assert_eq!(
        image::image_dimensions(grid.join(format!("{appid}_hero.png"))).unwrap(),
        steamos_art::HERO_SIZE
    );
    assert_eq!(
        image::image_dimensions(grid.join(format!("{appid}_logo.png"))).unwrap(),
        steamos_art::LOGO_SIZE
    );
    assert_eq!(
        image::image_dimensions(grid.join(format!("{appid}_icon.png"))).unwrap(),
        (256, 256)
    );

    // Re-running when already executing from install_dir must succeed without self-truncation.
    let reinstall_paths = InstallPaths {
        current_exe: paths.install_dir.join("peerparty"),
        ..paths
    };
    let report2 = install_to(&reinstall_paths).unwrap();
    assert_eq!(report2.appid, Some(appid));
    assert_eq!(
        fs::read(reinstall_paths.install_dir.join("peerparty")).unwrap(),
        b"fake-linux-elf"
    );
    assert_eq!(
        fs::read_to_string(reinstall_paths.install_dir.join(VERSION_FILE))
            .unwrap()
            .trim(),
        current_build_id()
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn is_registered_requires_all_profiles_with_config_dir() {
    let root = temp_dir("multi-profile");
    let steam_root = root.join("Steam");
    let cfg_a = steam_root.join("userdata/11111111/config");
    let cfg_b = steam_root.join("userdata/22222222/config");
    let empty_c = steam_root.join("userdata/33333333");
    fs::create_dir_all(&cfg_a).unwrap();
    fs::create_dir_all(&cfg_b).unwrap();
    fs::create_dir_all(&empty_c).unwrap();

    let (_, pp_vdf) =
        upsert_shortcuts_vdf(None, "/opt/peerparty", "/opt", "/opt/peerparty.png").unwrap();
    fs::write(cfg_a.join("shortcuts.vdf"), &pp_vdf).unwrap();
    // Profile B has no PeerParty shortcut yet -> not registered overall.
    assert!(!is_registered_in_steam_root(&steam_root));

    // Once profile B also has PeerParty, registered is true (empty profile C without config/ ignored).
    fs::write(cfg_b.join("shortcuts.vdf"), &pp_vdf).unwrap();
    assert!(is_registered_in_steam_root(&steam_root));

    // Removing PeerParty from profile B makes registered false again.
    fs::write(cfg_b.join("shortcuts.vdf"), b"").unwrap();
    assert!(!is_registered_in_steam_root(&steam_root));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn should_sync_installed_copy_respects_version_and_prevents_downgrade() {
    let root = temp_dir("auto-sync");
    let install_dir = root.join("installed");
    let download_dir = root.join("downloads");
    fs::create_dir_all(&install_dir).unwrap();
    fs::create_dir_all(&download_dir).unwrap();

    let installed_bin = install_dir.join("peerparty");
    let downloaded_bin = download_dir.join("peerparty");
    let downloaded_win = download_dir.join("peerparty.exe");
    fs::write(&installed_bin, b"old-elf").unwrap();
    fs::write(&downloaded_bin, b"new-elf").unwrap();
    fs::write(&downloaded_win, b"new-pe").unwrap();

    // Missing .version stamp (legacy install) -> should sync.
    assert!(should_sync_installed_copy(
        &downloaded_bin,
        None,
        &install_dir,
        "nightly (abc1234)"
    ));
    // Running from install_dir itself (directly or via APPIMAGE) -> never sync.
    assert!(!should_sync_installed_copy(
        &installed_bin,
        None,
        &install_dir,
        "nightly (abc1234)"
    ));
    assert!(!should_sync_installed_copy(
        &downloaded_bin,
        Some(&installed_bin),
        &install_dir,
        "nightly (abc1234)"
    ));

    // Perform sync and verify binaries + version stamp updated.
    assert!(sync_installed_binaries(&downloaded_bin, &install_dir, "v1.6.0").unwrap());
    assert_eq!(fs::read(&installed_bin).unwrap(), b"new-elf");
    assert_eq!(
        fs::read(install_dir.join("peerparty.exe")).unwrap(),
        b"new-pe"
    );
    assert_eq!(
        fs::read_to_string(install_dir.join(VERSION_FILE))
            .unwrap()
            .trim(),
        "v1.6.0"
    );

    // Same version -> no sync.
    assert!(!should_sync_installed_copy(
        &downloaded_bin,
        None,
        &install_dir,
        "v1.6.0"
    ));
    // Older stable semver -> no silent downgrade.
    assert!(!should_sync_installed_copy(
        &downloaded_bin,
        None,
        &install_dir,
        "v1.5.4"
    ));
    // Newer stable semver or nightly -> sync.
    assert!(should_sync_installed_copy(
        &downloaded_bin,
        None,
        &install_dir,
        "v1.6.1"
    ));
    assert!(should_sync_installed_copy(
        &downloaded_bin,
        None,
        &install_dir,
        "nightly (def5678)"
    ));
    // Prerelease of the installed stable version must not silently downgrade it.
    assert!(!should_sync_installed_copy(
        &downloaded_bin,
        None,
        &install_dir,
        "v1.6.0-beta.1"
    ));
    assert!(!should_sync_installed_copy(
        &downloaded_bin,
        None,
        &install_dir,
        "v1.6.0-rc.1"
    ));
    // Prerelease of a newer minor version is newer than installed stable.
    assert!(should_sync_installed_copy(
        &downloaded_bin,
        None,
        &install_dir,
        "v1.6.1-beta.1"
    ));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn semver_ordering_handles_prerelease_and_build_metadata() {
    assert!(is_older_semver("v1.6.0-alpha.1", "v1.6.0-beta.1"));
    assert!(is_older_semver("v1.6.0-beta.1", "v1.6.0-beta.2"));
    assert!(is_older_semver("v1.6.0-beta.2", "v1.6.0-beta.10"));
    assert!(is_older_semver("v1.6.0-beta.10", "v1.6.0-rc.1"));
    assert!(is_older_semver("v1.6.0-rc.1", "v1.6.0"));
    assert!(is_older_semver("v1.6.0+build.42", "v1.6.1-beta.1"));
    assert!(!is_older_semver("v1.6.0+build.42", "v1.6.0"));
    assert!(!is_older_semver("v1.6.0", "v1.6.0-rc.1"));
    assert!(!is_older_semver("v1.6.0-", "v1.6.0"));
    assert!(!is_older_semver("nightly (def5678)", "v1.6.0"));
}

#[test]
fn prompt_dismissal_is_scoped_to_build_version() {
    assert!(!is_prompt_dismissed(false, Some("v1.6.0"), "v1.6.0"));
    assert!(is_prompt_dismissed(true, Some("v1.6.0"), "v1.6.0"));
    assert!(!is_prompt_dismissed(true, Some("v1.5.4"), "v1.6.0"));
    assert!(!is_prompt_dismissed(true, None, "v1.6.0"));
}

#[test]
fn shortcut_sets_allow_desktop_config_zero_and_computes_rungameid() {
    let (appid, vdf) = upsert_shortcuts_vdf(
        None,
        "/home/deck/.local/share/peerparty/peerparty",
        "/home/deck/.local/share/peerparty",
        "/home/deck/.local/share/peerparty/peerparty.png",
    )
    .unwrap();
    assert_eq!(find_peerparty_shortcut_in_vdf(&vdf), Some((appid, Some(0))));
    assert_eq!(
        steam_shortcut_rungameid(0x8000_0001),
        (0x8000_0001u64 << 32) | 0x0200_0000
    );
    // No-op when already 0.
    assert_eq!(set_peerparty_allow_desktop_config(&vdf, 0).unwrap(), None);
    // Flipping to 1 and back to 0 round-trips cleanly.
    let (id1, vdf1) = set_peerparty_allow_desktop_config(&vdf, 1)
        .unwrap()
        .expect("changed to 1");
    assert_eq!(id1, appid);
    assert_eq!(
        find_peerparty_shortcut_in_vdf(&vdf1),
        Some((appid, Some(1)))
    );
    let (id0, vdf0) = set_peerparty_allow_desktop_config(&vdf1, 0)
        .unwrap()
        .expect("changed back to 0");
    assert_eq!(id0, appid);
    assert_eq!(
        find_peerparty_shortcut_in_vdf(&vdf0),
        Some((appid, Some(0)))
    );
}

#[test]
fn parse_vdf_map_rejects_truncated_maps_without_end_sentinel() {
    let (_, valid) =
        upsert_shortcuts_vdf(None, "/opt/peerparty", "/opt", "/opt/peerparty.png").unwrap();
    // Drop the trailing root 0x08 sentinel.
    let missing_root_end = &valid[..valid.len() - 1];
    let mut pos = 0;
    assert!(parse_vdf_map(missing_root_end, &mut pos, 0).is_err());
    assert!(
        upsert_shortcuts_vdf(
            Some(missing_root_end),
            "/opt/peerparty",
            "/opt",
            "/opt/peerparty.png"
        )
        .is_err(),
        "truncated shortcuts.vdf must error rather than silently dropping shortcuts"
    );

    // Truncate inside the nested shortcuts map.
    let truncated_nested = &valid[..valid.len() - 2];
    let mut pos2 = 0;
    assert!(parse_vdf_map(truncated_nested, &mut pos2, 0).is_err());
}

#[test]
fn source_exe_prefers_appimage_and_sync_copies_vk_layer() {
    let root = temp_dir("appimage-vklayer");
    let mount_bin = root.join("mount/usr/bin");
    let mount_lib = root.join("mount/usr/lib");
    let install_dir = root.join("installed");
    fs::create_dir_all(&mount_bin).unwrap();
    fs::create_dir_all(&mount_lib).unwrap();
    fs::create_dir_all(&install_dir).unwrap();

    let inner_elf = mount_bin.join("peerparty");
    let layer_so = mount_lib.join(linux_vk_layer::LAYER_SO_NAME);
    let appimage = root.join("PeerParty-Linux-SteamOS.AppImage");
    let missing_appimage = root.join("missing.AppImage");
    fs::write(&inner_elf, b"inner-elf").unwrap();
    fs::write(&layer_so, b"fake-vk-layer").unwrap();
    fs::write(&appimage, b"full-appimage").unwrap();

    assert_eq!(
        source_exe_for_install(&inner_elf, Some(&appimage)),
        appimage,
        "existing $APPIMAGE must be preferred over FUSE-mounted inner ELF"
    );
    assert_eq!(
        source_exe_for_install(&inner_elf, Some(&missing_appimage)),
        inner_elf,
        "non-existent $APPIMAGE falls back to current_exe"
    );
    assert_eq!(source_exe_for_install(&inner_elf, None), inner_elf);

    // Unpacked install copies ../lib/libpeerparty_vk_layer.so and optional ../lib32/libpeerparty_vk_layer.so into install_dir.
    let lib32_dir = root.join("mount/usr/lib32");
    fs::create_dir_all(&lib32_dir).unwrap();
    fs::write(
        lib32_dir.join(linux_vk_layer::LAYER_SO_NAME),
        b"fake-vk-layer-32",
    )
    .unwrap();
    sync_installed_binaries(&inner_elf, &install_dir, "v1.7.0").unwrap();
    assert_eq!(
        fs::read(install_dir.join(linux_vk_layer::LAYER_SO_NAME)).unwrap(),
        b"fake-vk-layer"
    );
    assert_eq!(
        fs::read(install_dir.join(linux_vk_layer::LAYER_SO_32_NAME)).unwrap(),
        b"fake-vk-layer-32"
    );

    // Re-syncing without a 32-bit layer removes any stale 32-bit copy.
    fs::remove_file(lib32_dir.join(linux_vk_layer::LAYER_SO_NAME)).unwrap();
    sync_installed_binaries(&inner_elf, &install_dir, "v1.7.1").unwrap();
    assert!(!install_dir.join(linux_vk_layer::LAYER_SO_32_NAME).exists());

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn desktop_entry_quotes_exec_path_with_spaces_and_percent() {
    let entry = desktop_entry_content(Path::new("/home/deck/My Apps 100%/peerparty")).unwrap();
    assert!(
        entry.contains("Exec=\"/home/deck/My Apps 100%%/peerparty/peerparty\"\n"),
        "unexpected desktop entry:\n{entry}"
    );
    assert!(
        entry.contains("Path=/home/deck/My Apps 100%%/peerparty\n"),
        "unexpected desktop entry Path:\n{entry}"
    );
    assert!(
        entry.contains("Icon=/home/deck/My Apps 100%%/peerparty/peerparty.png\n"),
        "unexpected desktop entry Icon:\n{entry}"
    );
    assert!(desktop_entry_content(Path::new("/home/deck/bad\npath")).is_err());
    assert!(desktop_entry_content(Path::new("/home/deck/bad\rpath")).is_err());
}

#[test]
fn write_handoff_files_cleans_up_tmp_and_ticket_on_autostart_write_error() {
    let root = temp_dir("handoff-write-err");
    let ticket_path = root.join("multidisplay-handoff.json");
    let autostart_path = root.join("autostart/peerparty-handoff.desktop");
    let autostart_dir = root.join("autostart");
    fs::create_dir_all(&autostart_dir).unwrap();
    // Pre-create a directory at the target autostart path so atomic_write's rename fails
    // deterministically regardless of its unique temp filename.
    fs::create_dir_all(&autostart_path).unwrap();

    let ticket = crate::handoff::HandoffTicket::new(
        "Example".into(),
        vec!["/games/Example.exe".into()],
        vec![],
        100,
    );
    let err = crate::handoff::write_handoff_files(
        &ticket,
        &ticket_path,
        &autostart_path,
        Path::new("/usr/bin/peerparty"),
    );
    assert!(err.is_err());
    assert!(
        !ticket_path.exists(),
        "ticket_path must be removed on failure"
    );
    let leftover_tmp: Vec<_> = fs::read_dir(&autostart_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".tmp"))
        .collect();
    assert!(
        leftover_tmp.is_empty(),
        "atomic_write must clean up temp files on failure, found: {leftover_tmp:?}"
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn install_appliance_runtime_cleans_up_sentinel_and_dropins_on_error() {
    let dir = temp_dir("handoff-runtime-cleanup");
    let sd_user = dir.join("systemd").join("user");
    // Pre-create a directory at the service file path so writing the unit fails
    // after the sentinel and drop-ins have already been created.
    fs::create_dir_all(sd_user.join(crate::handoff::APPLIANCE_SERVICE_NAME)).unwrap();

    let extra = ["custom-test.service"];
    let err =
        crate::handoff::install_appliance_runtime(&dir, Path::new("/usr/bin/peerparty"), &extra);
    assert!(err.is_err());
    assert!(
        !dir.join(crate::handoff::APPLIANCE_SENTINEL_FILENAME)
            .exists(),
        "sentinel must be cleaned up when install_appliance_runtime fails"
    );
    for unit in crate::handoff::APPLIANCE_SUPPRESSED_UNITS
        .iter()
        .chain(extra.iter())
    {
        assert!(
            !sd_user
                .join(format!("{unit}.d"))
                .join(crate::handoff::APPLIANCE_DROPIN_NAME)
                .exists(),
            "drop-in for {unit} must be cleaned up on error"
        );
    }

    let _ = fs::remove_dir_all(&dir);
}
