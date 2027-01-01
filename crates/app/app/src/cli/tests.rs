use super::*;
use crate::launch::SlotInput;

fn args(v: &[&str]) -> Vec<OsString> {
    v.iter().map(OsString::from).collect()
}

#[test]
fn parses_launch_flags_and_split_screen() {
    let cmd = parse(args(&[
        "--room",
        "PP1-ABC",
        "--public",
        "--set",
        "voice=off",
        "--split-screen",
        "--instances",
        "4",
        "--layout",
        "grid",
        "--inputs",
        "kbm,auto",
        "--names",
        ",Sam, Robin ",
        "--why",
        "game.exe",
        "-windowed",
    ]))
    .unwrap();
    let Command::Launch { launch, why_lines } = cmd else {
        panic!("expected Launch")
    };
    assert!(why_lines);
    assert_eq!(launch.first, PathBuf::from("game.exe"));
    assert_eq!(launch.args, args(&["-windowed"]));
    assert_eq!(
        launch.split,
        Some(SplitScreen {
            instances: 4,
            layout: LayoutPreset::Grid2x2,
            inputs: vec![SlotInput::KeyboardMouse, SlotInput::Auto],
            no_kbm: false,
            names: vec!["".into(), "Sam".into(), "Robin".into()],
            monitor: None,
            stagger: launch::StaggerMode::Smart,
            no_sync: false,
            render_scale: 100,
            no_upscale: false,
            fps: launch::FpsCap::Display,
            no_vram_budget: false,
            no_cpu_balance: false,
            audio_per_display: false,
            audio_outputs: Vec::new(),
            companion: false,
        })
    );
    let split = launch.split.as_ref().unwrap();
    assert_eq!(
        (split.name(0), split.name(1), split.name(3)),
        (None, Some("Sam".into()), None)
    );
    assert_eq!(
        launch.sets,
        vec![
            ("room".into(), "PP1-ABC".into()),
            ("public".into(), "on".into()),
            ("voice".into(), "off".into())
        ]
    );
}

/// Three players default to 2 + 1 and four to a grid unless a layout is given; two stay side by side.
#[test]
fn three_or_four_players_default_to_a_grid() {
    let split = |v: &[&str]| match parse(args(v)) {
        Ok(Command::Launch { launch, .. }) => launch.split.unwrap(),
        _ => panic!("expected a split-screen launch"),
    };
    assert_eq!(
        split(&["--split-screen", "game.exe"]).layout,
        LayoutPreset::Horizontal
    );
    assert_eq!(
        split(&["--split-screen", "--instances", "3", "game.exe"]).layout,
        LayoutPreset::TopTwo
    );
    assert_eq!(
        split(&["--instances", "4", "--split-screen", "game.exe"]).layout,
        LayoutPreset::Grid2x2
    );
    assert_eq!(
        split(&["--layout", "bottom2", "--instances", "3", "game.exe"]).layout,
        LayoutPreset::BottomTwo,
        "asked for"
    );
    assert_eq!(
        split(&["--layout", "vertical", "--instances", "4", "game.exe"]).layout,
        LayoutPreset::Vertical,
        "asked for"
    );
    assert!(split(&["--split-screen", "--no-kbm", "game.exe"]).no_kbm);
    assert!(split(&["--split-screen", "--no-sync", "game.exe"]).no_sync);
    assert!(!split(&["--split-screen", "game.exe"]).no_sync);
    assert_eq!(
        split(&["--split-screen", "--stagger", "0", "game.exe"]).stagger,
        launch::StaggerMode::Fixed(0)
    );
    assert_eq!(
        split(&["--split-screen", "--stagger", "10", "game.exe"]).stagger,
        launch::StaggerMode::Fixed(10)
    );
    assert_eq!(
        split(&["--split-screen", "--stagger", "smart", "game.exe"]).stagger,
        launch::StaggerMode::Smart
    );
    let slots_arg = LayoutPreset::format_slots(&LayoutPreset::pip_slots(2));
    assert_eq!(
        split(&["--split-screen", "--layout", &slots_arg, "game.exe"]).layout,
        LayoutPreset::Slots(LayoutPreset::pip_slots(2))
    );
    let s = split(&["--split-screen", "--monitor", "2", "game.exe"]);
    assert_eq!(s.monitor, Some(2));
    let perf = split(&[
        "--split-screen",
        "--render-scale",
        "75%",
        "--no-upscale",
        "--fps",
        "60",
        "--no-vram-budget",
        "--no-cpu-balance",
        "--audio-per-display",
        "--audio-outputs",
        "auto,bluez_output.AA_BB",
        "--companion",
        "game.exe",
    ]);
    assert_eq!(
        (
            perf.render_scale,
            perf.no_upscale,
            perf.fps,
            perf.no_vram_budget,
            perf.no_cpu_balance,
            perf.audio_per_display,
            perf.companion,
        ),
        (75, true, launch::FpsCap::Fixed(60), true, true, true, true)
    );
    assert_eq!(
        perf.audio_outputs,
        vec!["auto".to_string(), "bluez_output.AA_BB".to_string()]
    );
    let Command::Launch {
        launch: auto_scale, ..
    } = parse(args(&[
        "--split-screen",
        "--render-scale",
        "auto",
        "game.exe",
    ]))
    .unwrap()
    else {
        panic!()
    };
    assert_eq!(
        auto_scale.split.unwrap().render_scale,
        peerparty_protocol::session::RENDER_SCALE_AUTO
    );
    let third_scale = split(&["--split-screen", "--render-scale", "33%", "game.exe"]);
    assert_eq!(third_scale.render_scale, 33);
    assert_eq!(
        split(&["--split-screen", "--fps", "1/2", "game.exe"]).fps,
        launch::FpsCap::Divisor(2)
    );
    assert_eq!(
        split(&["--split-screen", "--fps", "1/3", "game.exe"]).fps,
        launch::FpsCap::Divisor(3)
    );
    assert_eq!(
        split(&["--split-screen", "--fps", "half", "game.exe"]).fps,
        launch::FpsCap::Divisor(2)
    );
    assert_eq!(
        split(&["--split-screen", "--fps", "third", "game.exe"]).fps,
        launch::FpsCap::Divisor(3)
    );
    let pinned = split(&[
        "--split-screen",
        "--instances",
        "4",
        "--inputs",
        "kbm,xinput:0,wgi:0000000000000005,hid:1234",
        "game.exe",
    ]);
    assert_eq!(
        pinned.inputs,
        vec![
            SlotInput::KeyboardMouse,
            SlotInput::Device(peerparty_input::pad::DevicePin::XInput(0)),
            SlotInput::Device(peerparty_input::pad::DevicePin::Wgi(5)),
            SlotInput::Device(peerparty_input::pad::DevicePin::Hid(0x1234)),
        ]
    );
}

#[test]
fn rejects_invalid_split_screen_options() {
    assert!(parse(args(&["--instances", "0", "game.exe"])).is_err());
    assert!(parse(args(&["--instances", "16", "game.exe"])).is_ok());
    assert!(parse(args(&["--instances", "17", "game.exe"])).is_err());
    assert!(parse(args(&["--layout", "spiral", "game.exe"])).is_err());
    assert!(parse(args(&["--stagger", "99", "game.exe"])).is_err());
    assert!(parse(args(&["--stagger", "later", "game.exe"])).is_err());
    assert!(parse(args(&["--render-scale", "25", "game.exe"])).is_err());
    assert!(parse(args(&["--render-scale", "150", "game.exe"])).is_err());
    assert!(parse(args(&["--fps", "5", "game.exe"])).is_err());
    assert!(parse(args(&["--fps", "999", "game.exe"])).is_err());
    assert!(parse(args(&["--fps", "1/4", "game.exe"])).is_err());
    assert!(parse(args(&["--inputs", "kbm,joystick", "game.exe"])).is_err());
    let too_many_names = (1..=17)
        .map(|i| format!("p{i}"))
        .collect::<Vec<_>>()
        .join(",");
    assert!(parse(args(&["--names", &too_many_names, "game.exe"])).is_err());
    assert!(parse(args(&["--monitor", "0", "game.exe"])).is_err());
    assert!(parse(args(&["--monitor", "left", "game.exe"])).is_err());
    assert!(parse(args(&["--set", "broken", "game.exe"])).is_err());
    assert!(parse(args(&[])).is_err());
}

#[test]
fn parses_utility_commands() {
    assert!(matches!(parse(args(&["-h"])), Ok(Command::Help)));
    assert!(matches!(parse(args(&["--help"])), Ok(Command::Help)));
    assert!(matches!(parse(args(&["/?"])), Ok(Command::Help)));
    assert!(matches!(parse(args(&["--new-room"])), Ok(Command::NewRoom)));
    assert!(
        matches!(parse(args(&["--relay-server"])), Ok(Command::RelayServer(ref b)) if b == "0.0.0.0:3479")
    );
    assert!(
        matches!(parse(args(&["--relay-server", "127.0.0.1:4000"])), Ok(Command::RelayServer(ref b)) if b == "127.0.0.1:4000")
    );
    assert!(matches!(
        parse(args(&["--upload-logs"])),
        Ok(Command::UploadLogs)
    ));
    assert!(matches!(parse(args(&["--invite"])), Ok(Command::Invite)));
    assert!(matches!(parse(args(&["--pads"])), Ok(Command::Pads)));
    assert!(
        matches!(parse(args(&["--blocked"])), Ok(Command::BlockList { ref what, arg: None }) if what == "--blocked")
    );
    assert!(matches!(
        parse(args(&["--fix-firewall", "game.exe", "--public", "--report", "pipe1"])),
        Ok(Command::FixFirewall { public: true, report: Some(ref r), .. }) if r == "pipe1"
    ));
}

#[test]
fn every_documented_flag_appears_in_usage() {
    for &(flag, documented) in KNOWN_FLAGS {
        if documented {
            assert!(USAGE.contains(flag), "flag {flag} is missing from USAGE");
        }
    }
}

#[test]
fn layout_error_lists_all_supported_layouts() {
    let err = match parse(args(&["--layout", "spiral", "game.exe"])) {
        Err(e) => e.to_string(),
        Ok(_) => panic!("expected invalid layout error"),
    };
    for layout in SUPPORTED_LAYOUTS {
        assert!(
            err.contains(layout),
            "layout {layout:?} missing from --layout error: {err}"
        );
        assert!(
            USAGE.contains(layout),
            "layout {layout:?} missing from USAGE"
        );
    }
}

#[test]
fn validates_audio_outputs_count() {
    let valid_outputs = (1..=SplitScreen::MAX_INSTANCES)
        .map(|i| format!("sink{i}"))
        .collect::<Vec<_>>()
        .join(",");
    let Command::Launch { launch, .. } =
        parse(args(&["--audio-outputs", &valid_outputs, "game.exe"])).unwrap()
    else {
        panic!("expected Launch");
    };
    let outputs = launch.split.unwrap().audio_outputs;
    assert_eq!(outputs.len(), SplitScreen::MAX_INSTANCES as usize);
    assert_eq!(outputs.first().map(String::as_str), Some("sink1"));
    assert_eq!(
        outputs.last().map(String::as_str),
        Some(format!("sink{}", SplitScreen::MAX_INSTANCES).as_str())
    );

    let too_many_outputs = (1..=SplitScreen::MAX_INSTANCES + 1)
        .map(|i| format!("sink{i}"))
        .collect::<Vec<_>>()
        .join(",");
    let err = match parse(args(&["--audio-outputs", &too_many_outputs, "game.exe"])) {
        Err(e) => e.to_string(),
        Ok(_) => panic!("expected error for too many --audio-outputs entries"),
    };
    assert!(
        err.contains("--audio-outputs"),
        "expected --audio-outputs in error: {err}"
    );
}

#[test]
fn guards_relay_server_optional_bind_arg() {
    let default_bind = format!("0.0.0.0:{}", peerparty_core::inet::relay::DEFAULT_PORT);
    assert!(
        matches!(parse(args(&["--relay-server"])), Ok(Command::RelayServer(ref b)) if b == &default_bind)
    );
    assert!(
        matches!(parse(args(&["--relay-server", "127.0.0.1:3479"])), Ok(Command::RelayServer(ref b)) if b == "127.0.0.1:3479")
    );
    assert!(matches!(
        parse(args(&["--relay-server", "--help"])),
        Ok(Command::Help)
    ));
    assert!(matches!(
        parse(args(&["--relay-server", "-h"])),
        Ok(Command::Help)
    ));
    assert!(parse(args(&["--relay-server", "127.0.0.1:3479", "extra"])).is_err());
    assert!(parse(args(&["--relay-server", "--unknown"])).is_err());
}

#[test]
fn rejects_trailing_args_and_invalid_values() {
    for flag in [
        "--new-room",
        "--net-test",
        "--remove-firewall",
        "--upload-logs",
        "--pads",
        "--invite",
        "--blocked",
        "--friends",
    ] {
        assert!(
            parse(args(&[flag])).is_ok(),
            "{flag} without extra args should parse"
        );
        assert!(
            parse(args(&[flag, "unexpected"])).is_err(),
            "{flag} with trailing arg should return Err(usage)"
        );
    }
    for flag in ["--block", "--unblock", "--friend", "--unfriend"] {
        assert!(parse(args(&[flag, "fp1"])).is_ok());
        assert!(parse(args(&[flag, "fp1", "unexpected"])).is_err());
    }
    assert!(parse(args(&["--saves", "game.exe"])).is_ok());
    assert!(parse(args(&["--saves", "game.exe", "extra"])).is_err());
    assert!(parse(args(&["--copy-save", "1", "2", "game.exe"])).is_ok());
    assert!(parse(args(&["--copy-save", "1", "2", "game.exe", "extra"])).is_err());
    assert!(parse(args(&["--swap-saves", "1", "2", "game.exe"])).is_ok());
    assert!(parse(args(&["--swap-saves", "1", "2", "game.exe", "extra"])).is_err());
    assert!(parse(args(&["--reset-save", "1", "game.exe"])).is_ok());
    assert!(parse(args(&["--reset-save", "1", "game.exe", "extra"])).is_err());
    assert!(parse(args(&["--restore-save", "1", "bak", "game.exe"])).is_ok());
    assert!(parse(args(&["--restore-save", "1", "bak", "game.exe", "extra"])).is_err());
    assert!(parse(args(&["--firewall", "game.exe"])).is_ok());
    assert!(parse(args(&["--firewall", "game.exe", "extra"])).is_err());
    assert!(parse(args(&["--fix-firewall", "game.exe", "--report"])).is_err());
    assert!(parse(args(&["--fix-firewall", "game.exe", "--unknown"])).is_err());
    assert!(parse(args(&["--set", "=value", "game.exe"])).is_err());
    assert!(parse(args(&["--set", "  =value", "game.exe"])).is_err());
    assert!(parse(args(&["--audio-outputs", "sink1,,sink2", "game.exe"])).is_err());
    assert!(parse(args(&["--audio-outputs", "  ", "game.exe"])).is_err());
}

#[test]
fn process_exit_code_maps_unix_low_zero_byte_to_one() {
    assert_eq!(process_exit_code(0), 0);
    assert_eq!(process_exit_code(1), 1);
    #[cfg(unix)]
    assert_eq!(process_exit_code(256), 1);
    #[cfg(not(unix))]
    assert_eq!(process_exit_code(256), 256);
}

#[test]
fn rejects_unknown_flags_and_supports_end_of_options() {
    let err = match parse(args(&["--bogus-flag", "game.exe"])) {
        Err(e) => e.to_string(),
        Ok(_) => panic!("expected unknown option error for --bogus-flag"),
    };
    assert!(
        err.contains("unknown option") && err.contains("--bogus-flag"),
        "unexpected error: {err}"
    );

    let err = match parse(args(&["-z", "game.exe"])) {
        Err(e) => e.to_string(),
        Ok(_) => panic!("expected unknown option error for -z"),
    };
    assert!(
        err.contains("unknown option") && err.contains("-z"),
        "unexpected error: {err}"
    );

    let Command::Launch { launch, .. } = parse(args(&["--", "--weird-game.exe", "-arg"])).unwrap()
    else {
        panic!("expected Launch after --");
    };
    assert_eq!(launch.first, PathBuf::from("--weird-game.exe"));
    assert_eq!(launch.args, args(&["-arg"]));

    let Command::Launch { launch, .. } =
        parse(args(&["--split-screen", "--", "game.exe", "--flag"])).unwrap()
    else {
        panic!("expected Launch with split-screen after --");
    };
    assert!(launch.split.is_some());
    assert_eq!(launch.first, PathBuf::from("game.exe"));
    assert_eq!(launch.args, args(&["--flag"]));

    assert!(parse(args(&["--"])).is_err());
}

#[test]
fn validates_instances_bounds_and_wording() {
    for bad in ["0", "17", "abc"] {
        let err = match parse(args(&["--instances", bad, "game.exe"])) {
            Err(e) => e.to_string(),
            Ok(_) => panic!("expected error for --instances {bad}"),
        };
        assert!(
            err.contains("1..=16") && err.contains("solo/testing"),
            "unexpected --instances error for {bad}: {err}"
        );
    }
    for ok in [1u32, 2, 16] {
        let Command::Launch { launch, .. } =
            parse(args(&["--instances", &ok.to_string(), "game.exe"])).unwrap()
        else {
            panic!("expected Launch for --instances {ok}");
        };
        assert_eq!(launch.split.unwrap().instances, ok);
    }
    assert!(USAGE.contains("1..=16") && USAGE.contains("solo/testing"));
}
