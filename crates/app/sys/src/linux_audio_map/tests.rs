use super::*;

fn drm_display(
    connector: &str,
    name: &str,
    is_internal: bool,
    edid_ids: Option<(u16, u16)>,
) -> DrmDisplayInfo {
    DrmDisplayInfo {
        connector: connector.into(),
        friendly_name: name.into(),
        edid_ids,
        width: 1920,
        height: 1080,
        refresh_hz: 60,
        enabled: true,
        is_internal,
    }
}

#[test]
fn parse_eld_extracts_hdmi_fields() {
    let sample = "\
monitor_present\t\t1
eld_valid\t\t1
monitor_name\t\tLG TV SSCR2
connection_type\t\tHDMI
eld_version\t\t[0x2] CEA-861D or below
edid_version\t\t[0x3] CEA-861-B, C or D
manufacture_id\t\t0x1e6d
product_id\t\t0x7705
";
    let eld = parse_eld(0, "eld#0.0", sample).expect("parsed eld");
    assert!(eld.monitor_present);
    assert!(eld.eld_valid);
    assert_eq!(eld.monitor_name, "LG TV SSCR2");
    assert_eq!(eld.connection_type, "HDMI");
    assert_eq!(eld.manufacture_id, Some(0x1e6d));
    assert_eq!(eld.product_id, Some(0x7705));
}

#[test]
fn deck_prefers_filter_chain_and_maps_tv_via_eld() {
    let sinks_json = r#"[
            {
                "index": 41,
                "name": "alsa_output.pci-0000_04_00.5-platform-acp5x_mach.0.HiFi__hw_acp5x_1__sink",
                "description": "ACP/ACP3X/ACP6x Audio Coprocessor Speaker",
                "state": "IDLE",
                "active_port": "[Out] Speaker",
                "ports": [{"name": "[Out] Speaker", "availability": "available"}],
                "properties": {"alsa.card": "1", "alsa.device": "1", "alsa.card_name": "acp5x"}
            },
            {
                "index": 42,
                "name": "filter_chain_steam_deck_speakers",
                "description": "Steam Deck Speakers",
                "state": "RUNNING",
                "active_port": "",
                "ports": [],
                "properties": {"media.class": "Audio/Sink", "node.name": "filter_chain_steam_deck_speakers", "factory.name": "support.null-audio-sink"}
            },
            {
                "index": 43,
                "name": "alsa_output.pci-0000_04_00.1.hdmi-stereo",
                "description": "Rembrandt Radeon High Definition Audio Controller Digital Stereo (HDMI)",
                "state": "IDLE",
                "active_port": "hdmi-output-0",
                "ports": [{"name": "hdmi-output-0", "availability": "available"}],
                "properties": {"alsa.card": "0", "alsa.device": "3", "alsa.card_name": "HDA ATI HDMI"}
            }
        ]"#;
    let mut sinks = parse_pactl_sinks_json(sinks_json).unwrap();
    let pw_dump = r#"[
            {
                "type": "PipeWire:Interface:Node",
                "info": {
                    "props": {
                        "media.class": "Audio/Sink",
                        "node.name": "filter_chain_steam_deck_speakers",
                        "node.description": "Steam Deck Speakers",
                        "node.virtual": true
                    }
                }
            }
        ]"#;
    annotate_filter_sinks(&mut sinks, &parse_pw_dump_filter_sinks(pw_dump));
    assert!(sinks[1].is_filter_chain);

    let displays = vec![
        drm_display("eDP-1", "ANX7530 U", true, None),
        drm_display("DP-1", "LG TV SSCR2", false, Some((0x1e6d, 0x7705))),
    ];
    let elds = vec![AlsaEld {
        card: 0,
        eld_name: "eld#0.0".into(),
        pcm_device: Some(3),
        monitor_present: true,
        eld_valid: true,
        monitor_name: "LG TV SSCR2".into(),
        manufacture_id: Some(0x1e6d),
        product_id: Some(0x7705),
        connection_type: "HDMI".into(),
    }];

    let routes = resolve_all_display_sinks(&displays, &sinks, &elds);
    assert_eq!(routes.len(), 2);
    assert_eq!(
        routes[0].sink_name.as_deref(),
        Some("filter_chain_steam_deck_speakers")
    );
    assert_eq!(
        routes[1].sink_name.as_deref(),
        Some("alsa_output.pci-0000_04_00.1.hdmi-stereo")
    );
}

#[test]
fn internal_headphones_override_deck_speaker_filter_chain() {
    let sinks = vec![
        AudioSink {
            index: 10,
            name: "filter_chain_steam_deck_speakers".into(),
            description: "Steam Deck Speakers".into(),
            active_port_available: true,
            is_filter_chain: true,
            ..AudioSink::default()
        },
        AudioSink {
            index: 11,
            name: "alsa_output.pci-0000_04_00.5.HiFi__Headphones__sink".into(),
            description: "Steam Deck Headphones".into(),
            active_port: "[Out] Headphones".into(),
            active_port_available: true,
            alsa_card: Some(1),
            alsa_card_name: "sof-nau8821-max".into(),
            ..AudioSink::default()
        },
    ];
    let displays = vec![drm_display("eDP-1", "Internal Display", true, None)];
    let routes = resolve_all_display_sinks(&displays, &sinks, &[]);
    assert_eq!(
        routes[0].sink_name.as_deref(),
        Some("alsa_output.pci-0000_04_00.5.HiFi__Headphones__sink")
    );
}

#[test]
fn speakerless_monitor_falls_back_to_none() {
    let sinks = vec![AudioSink {
        index: 10,
        name: "alsa_output.pci-0000_04_00.5.analog-stereo".into(),
        description: "Built-in Audio".into(),
        active_port_available: true,
        ..AudioSink::default()
    }];
    let displays = vec![
        drm_display("eDP-1", "Internal Display", true, None),
        drm_display("DP-1", "DELL U2415", false, None),
    ];
    let routes = resolve_all_display_sinks(&displays, &sinks, &[]);
    assert_eq!(
        routes[0].sink_name.as_deref(),
        Some("alsa_output.pci-0000_04_00.5.analog-stereo")
    );
    assert_eq!(routes[1].sink_name, None);
}

#[test]
fn identical_monitor_names_disambiguated_by_edid_ids() {
    let sinks = vec![
        AudioSink {
            index: 20,
            name: "alsa_output.pci-0000_04_00.1.hdmi-0".into(),
            description: "HDMI 0".into(),
            active_port: "hdmi-output-0".into(),
            active_port_available: true,
            alsa_card: Some(0),
            alsa_device: Some(3),
            ..AudioSink::default()
        },
        AudioSink {
            index: 21,
            name: "alsa_output.pci-0000_04_00.1.hdmi-1".into(),
            description: "HDMI 1".into(),
            active_port: "hdmi-output-1".into(),
            active_port_available: true,
            alsa_card: Some(0),
            alsa_device: Some(7),
            ..AudioSink::default()
        },
    ];
    let displays = vec![
        drm_display("HDMI-A-1", "SAMSUNG", false, Some((0x4c2d, 0x0001))),
        drm_display("DP-1", "SAMSUNG", false, Some((0x4c2d, 0x0002))),
    ];
    let elds = vec![
        AlsaEld {
            card: 0,
            eld_name: "eld#0.0".into(),
            pcm_device: Some(3),
            monitor_present: true,
            eld_valid: true,
            monitor_name: "SAMSUNG".into(),
            manufacture_id: Some(0x4c2d),
            product_id: Some(0x0002),
            connection_type: "DisplayPort".into(),
        },
        AlsaEld {
            card: 0,
            eld_name: "eld#0.1".into(),
            pcm_device: Some(7),
            monitor_present: true,
            eld_valid: true,
            monitor_name: "SAMSUNG".into(),
            manufacture_id: Some(0x4c2d),
            product_id: Some(0x0001),
            connection_type: "HDMI".into(),
        },
    ];
    let routes = resolve_all_display_sinks(&displays, &sinks, &elds);
    assert_eq!(
        routes[0].sink_name.as_deref(),
        Some("alsa_output.pci-0000_04_00.1.hdmi-1")
    );
    assert_eq!(
        routes[1].sink_name.as_deref(),
        Some("alsa_output.pci-0000_04_00.1.hdmi-0")
    );
}

#[test]
fn parse_pactl_sink_inputs_extracts_peerparty_tags_and_pid() {
    let json = r#"[
            {
                "index": 88,
                "sink": 43,
                "mute": false,
                "properties": {
                    "application.name": "wine64-preloader",
                    "application.process.id": "12345",
                    "peerparty.session": "9999",
                    "peerparty.slot": "1"
                }
            }
        ]"#;
    let parsed = parse_pactl_sink_inputs_json(json).unwrap();
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].index, 88);
    assert_eq!(parsed[0].sink_index, 43);
    assert_eq!(parsed[0].process_id, Some(12345));
    assert_eq!(parsed[0].peerparty_session, Some(9999));
    assert_eq!(parsed[0].peerparty_slot, Some(1));
}

#[test]
fn short_sink_label_extracts_bracketed_hdmi_monitor_name() {
    let tv = AudioSink {
        name: "alsa_output.pci-0000_04_00.1.hdmi-stereo-extra2".into(),
        description:
            "Radeon High Definition Audio Controller Digital Stereo (HDMI 3) [LG TV SSCR2]".into(),
        active_port: "hdmi-output-2".into(),
        active_port_available: true,
        ..AudioSink::default()
    };
    assert_eq!(short_sink_label(&tv), "LG TV SSCR2");

    let deck = AudioSink {
        name: "alsa_output.pci-0000_04_00.5-platform-nau8821-max.HiFi__Speaker__sink".into(),
        description: "Audio Coprocessor Speaker".into(),
        active_port: "[Out] Speaker".into(),
        active_port_available: true,
        ..AudioSink::default()
    };
    assert_eq!(short_sink_label(&deck), "Deck Speakers");
}

#[test]
fn parse_pactl_sinks_text_marks_unavailable_when_no_active_port_line() {
    let text = "\
Sink #7
\tName: alsa_output.pci-hdmi
\tDescription: HDMI Output
\tPorts:
\t\thdmi-output-0: HDMI / DisplayPort (type: HDMI, priority: 5900, not available)
\t\thdmi-output-1: HDMI / DisplayPort 2 (type: HDMI, priority: 5800, not available)
";
    let sinks = parse_pactl_sinks_text(text);
    assert_eq!(sinks.len(), 1);
    assert!(sinks[0].active_port.is_empty());
    assert!(!sinks[0].active_port_available);
}
