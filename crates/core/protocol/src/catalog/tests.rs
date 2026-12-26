use super::*;

#[test]
fn every_service_is_consistent() {
    for s in SDKS {
        assert_eq!(s.env_key, crate::env::mode_env_key(s.id), "{}", s.id);
        assert_eq!(s.id, s.id.to_ascii_lowercase());
        if let Some(l) = s.layer {
            assert!(layer(l).is_some(), "{}'s layer {l} is in LAYERS", s.id);
        }
        assert_eq!(s.auto_probe_host().is_some(), s.auto_probe_port().is_some());
        assert_eq!(sdk_entry(&s.id.to_ascii_uppercase()), Some(s));
    }
    let ids =
        |it: &mut dyn Iterator<Item = &'static SdkEntry>| it.map(|s| s.id).collect::<Vec<_>>();
    // The hook's auto checks (modes.rs SERVICES) and the launcher's list (store.rs
    // SDK_MODES), with demonware, which the launcher didn't offer.
    assert_eq!(
        ids(&mut mode_sdks()),
        [
            "photon",
            "eos",
            "ugs",
            "playfab",
            "rallyhere",
            "nakama",
            "accelbyte",
            "pros",
            "coherence",
            "lootlocker",
            "beamable",
            "normcore",
            "colyseus",
            "pragma",
            "braincloud",
            "hydra",
            "bethesda",
            "demonware",
            "shift",
            "blaze",
            "ubisoft",
            "gamespy",
            "steam",
            "galaxy",
            "discord",
            "steamid"
        ]
    );
    assert_eq!(
        ids(&mut SDKS.iter().filter(|s| s.uses_https)),
        [
            "photon",
            "ugs",
            "playfab",
            "rallyhere",
            "nakama",
            "accelbyte",
            "pros",
            "coherence",
            "lootlocker",
            "beamable",
            "normcore",
            "colyseus",
            "pragma",
            "braincloud",
            "hydra",
            "bethesda",
            "demonware",
            "shift",
            "blaze",
            "ubisoft",
            "gamespy",
            "steam",
            "xboxlive"
        ]
    );
    assert_eq!(
        https_layers().collect::<Vec<_>>(),
        [
            "photon",
            "ugs",
            "playfab",
            "rallyhere",
            "nakama",
            "accelbyte",
            "pros",
            "coherence",
            "lootlocker",
            "beamable",
            "normcore",
            "colyseus",
            "pragma",
            "braincloud",
            "hydra",
            "bethesda",
            "demonware",
            "shift",
            "blaze",
            "ubisoft",
            "gamespy",
            "steam",
            "xboxlive"
        ]
    );
    assert_eq!(sdk_entry("photon").unwrap().auto_probe_port(), Some(4533));
    assert_eq!(
        sdk_entry("steam").unwrap().auto_probe,
        AutoProbe::SteamClient
    );
    assert_eq!(sdk_entry("steamid").unwrap().default_mode, SdkMode::Auto);
    assert!(sdk_entry("steam").unwrap().has_skip_toggle());
    assert!(!sdk_entry("demonware").unwrap().has_skip_toggle());
    assert!(!sdk_entry("shift").unwrap().has_skip_toggle());
    assert!(!sdk_entry("steamid").unwrap().has_skip_toggle());
    // The hook's names for services left on their servers (modes.rs official_in_use).
    assert_eq!(sdk_label("ugs"), "Unity Gaming Services");
    assert_eq!(sdk_label("rallyhere"), "RallyHere");
    assert_eq!(sdk_label("shift"), "Gearbox SHiFT");
    assert_eq!(sdk_entry("rallyhere").unwrap().auto_probe, AutoProbe::None);
    assert_eq!(sdk_label("nothing"), "an online service");
}

#[test]
fn official_servers_keep_only_the_local_layers() {
    let kept: Vec<&str> = LAYERS
        .iter()
        .filter(|l| !is_network_layer(l.id))
        .map(|l| l.id)
        .collect();
    assert_eq!(kept, ["padblock", "present", "vlan"]);
    for id in [
        "steam",
        "eos",
        "photon",
        "ugs",
        "playfab",
        "galaxy",
        "discord",
        "demonware",
        "shift",
        "xboxlive",
        "xgameui",
        "vivox",
        "invite",
        "ipfwd",
        "dns",
        "swap",
        "curl",
        "steamown",
        "calls",
        "PHOTON",
    ] {
        assert!(is_network_layer(id), "{id}");
    }
    // Not layers: only PEERPARTY_SKIP names them, and they're local.
    assert!(
        !is_network_layer("input") && !is_network_layer("video") && !is_network_layer("nothing")
    );
    // Every service's own layer is a networking one.
    for s in SDKS {
        if let Some(l) = s.layer {
            assert!(is_network_layer(l), "{}", s.id);
        }
    }
    assert_eq!(network_layers().count(), LAYERS.len() - LOCAL_LAYERS.len());
}

#[test]
fn layers_match_the_lists_they_replace() {
    let page: Vec<&str> = game_page_layers().map(|l| l.id).collect();
    // crates/app/shell_ui/src/settings.rs layers()
    assert_eq!(
        page,
        [
            "steam",
            "eos",
            "party",
            "pfmp",
            "playfab",
            "galaxy",
            "photon",
            "ugs",
            "rallyhere",
            "vivox",
            "xboxlive",
            "xgameui",
            "invite",
            "padblock",
            "present",
            "ipfwd",
            "vlan",
            "swap",
            "dns"
        ]
    );
    // hook/src/net.rs GENERAL_LAYERS, in any order
    let mut general: Vec<&str> = always_reported_layers().map(|l| l.id).collect();
    general.sort_unstable();
    assert_eq!(
        general,
        [
            "dns", "invite", "ipfwd", "padblock", "present", "swap", "vlan"
        ]
    );
    // hook/src/invite.rs LOBBY_LAYERS
    let mut lobbies: Vec<&str> = LAYERS
        .iter()
        .filter(|l| l.carries_lobbies)
        .map(|l| l.id)
        .collect();
    lobbies.sort_unstable();
    assert_eq!(
        lobbies,
        [
            "accelbyte",
            "beamable",
            "blaze",
            "braincloud",
            "coherence",
            "colyseus",
            "discord",
            "eos",
            "galaxy",
            "gamespy",
            "hydra",
            "nakama",
            "normcore",
            "party",
            "pfmp",
            "photon",
            "playfab",
            "pragma",
            "pros",
            "rallyhere",
            "steam",
            "ubisoft",
            "ugs"
        ]
    );
    // Every layer the hook checks with skip().
    for id in [
        "steam",
        "eos",
        "party",
        "pfmp",
        "playfab",
        "galaxy",
        "discord",
        "photon",
        "ugs",
        "rallyhere",
        "vivox",
        "xboxlive",
        "xgameui",
        "demonware",
        "shift",
        "invite",
        "padblock",
        "present",
        "ipfwd",
        "vlan",
        "swap",
        "dns",
        "steamown",
        "calls",
        "curl",
    ] {
        assert!(layer(id).is_some(), "{id}");
    }
    let mut seen = std::collections::HashSet::new();
    assert!(LAYERS.iter().all(|l| seen.insert(l.id)), "no layer twice");
    assert!(carries_lobbies("STEAM") && !carries_lobbies("vivox") && !carries_lobbies("nothing"));
}

#[test]
fn fronts_match_the_hook() {
    // hook/src/invite.rs CARRIERS
    let carriers: Vec<&str> = FRONTS
        .iter()
        .filter(|f| f.invite_carrier)
        .map(|f| f.name)
        .collect();
    assert_eq!(
        carriers,
        ["Eos", "Steam", "PfLobby", "Galaxy", "Discord", "Ubisoft"]
    );
    for f in FRONTS {
        assert!(
            layer(f.layer).is_some_and(|l| l.carries_lobbies || !f.invite_carrier),
            "{}",
            f.name
        );
    }
    assert_eq!(front("PfLobby").unwrap().label, "PlayFab Lobby");
    assert_eq!(front("nothing"), None);
}

#[test]
fn anticheat_is_the_file_name() {
    // Positive matches across supported anti-cheat families
    for hit in [
        r"C:\Games\Foo\EasyAntiCheat_x64.dll",
        "start_protected_game.exe",
        r"C:\Games\Foo\EAC_Launcher.exe",
        "eac_usermode_x64.dll",
        "BEClient_x64.dll",
        "BEService.exe",
        "BEDaisy.sys",
        "BELauncher.exe",
        "MyGame_BE.exe",
        "MyGame_BattlEye.exe",
        "EAAntiCheat.GameServiceLauncher.exe",
        "EAAntiCheat.GameServiceLauncher.dll",
        "GameGuard.des",
        "GameMon.des",
        "GameMon64.exe",
        "npggNT64.des",
        "xigncode_x64.dll",
        "xxd-0.xem",
        "xcorona_x64.xem",
        "xhunter1.sys",
        "vgk.sys",
        "vgc.exe",
        "vgtray.exe",
        "AntiCheatExpert.dll",
        "ACE-Tray.exe",
        "ACE-Base64.sys",
        "SGuard64.exe",
        "denuvo-anti-cheat-runtime.dll",
        "denuvo-anti-cheat.sys",
        "PnkBstrA.exe",
        "PnkBstrK.sys",
        "pbcl.dll",
        "pbsv.dll",
        "pbag.dll",
        "anticheat.x64.equ8.dll",
        "equ8_helper.exe",
        "randgrid.sys",
        "BlackCipher64.aes",
        "mhyprot3.sys",
        "HoYoKProtect.sys",
        "byfron_loader.dll",
    ] {
        assert!(is_anticheat_name(hit), "expected match for {hit}");
    }

    // False-positive guards: ordinary games, engine stubs, subfolder names, and prefixes
    for benign in [
        "/games/foo/BattlEye/launcher.dll",
        r"C:\Games\Foo\EasyAntiCheat\launcher.dll",
        r"C:\Games\Foo\EOSSDK-Win64-Shipping.dll",
        r"C:\Games\Foo\steam_api64.dll",
        "my_beclient.dll",
        "StarVanguard.exe",
        "VanguardClient.dll",
        "RicochetPhysics.exe",
        "RicochetPhysics.dll",
        "AcePilot.exe",
        "ace.dll",
        "GameMonitor.exe",
        "OnlineSubsystemAntiCheat.dll",
        "AntiCheatInterface.dll",
        "denuvo_drm.dll",
        "pbclient_custom.dll",
        "MyGame_BE.dll",
    ] {
        assert!(
            !is_anticheat_name(benign),
            "unexpected false positive for {benign}"
        );
    }
}

#[test]
fn anticheat_sync_object_matches_known_runtimes() {
    for hit in [
        "EasyAntiCheatLauncherSemaphore",
        "Global\\EasyAntiCheatLauncherSemaphore",
        "Local\\EasyAntiCheatLauncherSemaphore",
        "GLOBAL\\EASYANTICHEATLAUNCHERSemaphore",
        "Global\\EasyAntiCheat_EOSEventModule",
        "Global\\EasyAntiCheat_EOSBin",
        "Local\\easyanticheat_eos_custom",
        "Global\\EAAntiCheatServiceEvent",
        "Global\\BattlEye_Status",
        "Global\\PnkBstrB_Mutex",
        "Global\\denuvo-anti-cheat-ipc",
        "Global\\AntiCheatExpert_Event",
    ] {
        assert!(is_anticheat_sync_name(hit), "expected sync match for {hit}");
    }

    for benign in [
        "Local\\EOSOverlayInstance",
        "Global\\SingleInstanceMutex",
        "EasyAntiCheatLauncher",
        "EasyAntiCheatLauncherSemaphore2",
        "Global\\SomeGame_EasyAntiCheat_EOS",
        "Session\\1\\EasyAntiCheat_EOSEventModule",
        "Local\\VanguardGameMutex",
        "Local\\RicochetMatchLock",
        "Local\\RenderLock",
        "",
    ] {
        assert!(
            !is_anticheat_sync_name(benign),
            "unexpected sync false positive for {benign}"
        );
    }
}
