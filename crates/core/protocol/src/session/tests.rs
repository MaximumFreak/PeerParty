use super::*;

fn r(x: i32, y: i32, width: u32, height: u32) -> PaneRect {
    PaneRect {
        x,
        y,
        width,
        height,
    }
}

#[test]
fn panes_tile_the_screen() {
    assert_eq!(
        LayoutPreset::Single.compute_panes(1920, 1080, 1),
        [r(0, 0, 1920, 1080)]
    );
    assert_eq!(
        LayoutPreset::Horizontal.compute_panes(1920, 1080, 2),
        [r(0, 0, 960, 1080), r(960, 0, 960, 1080)]
    );
    assert_eq!(
        LayoutPreset::Vertical.compute_panes(1920, 1080, 2),
        [r(0, 0, 1920, 540), r(0, 540, 1920, 540)]
    );
    // Odd sizes: the parts still add up to the whole.
    let three = LayoutPreset::Horizontal.compute_panes(1000, 600, 3);
    assert_eq!(
        three,
        [r(0, 0, 333, 600), r(333, 0, 334, 600), r(667, 0, 333, 600)]
    );
    assert_eq!(
        LayoutPreset::Grid2x2.compute_panes(1920, 1080, 4),
        [
            r(0, 0, 960, 540),
            r(960, 0, 960, 540),
            r(0, 540, 960, 540),
            r(960, 540, 960, 540)
        ]
    );
    assert_eq!(
        LayoutPreset::Grid2x2.compute_panes(1920, 1080, 3).len(),
        3,
        "a quarter stays empty"
    );
    assert_eq!(
        LayoutPreset::TopTwo.compute_panes(1920, 1080, 3),
        [r(0, 0, 960, 540), r(960, 0, 960, 540), r(0, 540, 1920, 540)]
    );
    assert_eq!(
        LayoutPreset::BottomTwo.compute_panes(1920, 1080, 3),
        [
            r(0, 0, 1920, 540),
            r(0, 540, 960, 540),
            r(960, 540, 960, 540)
        ]
    );
    assert_eq!(
        LayoutPreset::TopTwo.compute_panes(1920, 1080, 2),
        [r(0, 0, 960, 1080), r(960, 0, 960, 1080)]
    );
    assert_eq!(
        LayoutPreset::BottomTwo.compute_panes(1920, 1080, 2),
        [r(0, 0, 1920, 540), r(0, 540, 1920, 540)]
    );
    let five = LayoutPreset::Grid2x2.compute_panes(900, 900, 5);
    assert_eq!(five.len(), 5);
    assert_eq!(five[4], r(300, 450, 300, 450), "3x2 cells");
    let custom = LayoutPreset::Custom(vec![r(10, 10, 100, 100)]);
    assert_eq!(
        custom.compute_panes(1920, 1080, 2),
        [r(10, 10, 100, 100), r(0, 0, 1920, 1080)]
    );
    assert!(
        LayoutPreset::Horizontal
            .compute_panes(1920, 1080, 0)
            .is_empty()
    );
    assert_eq!(
        LayoutPreset::Horizontal
            .compute_panes(1920, 1080, 1000)
            .len(),
        MAX_PANES
    );
    assert_eq!(
        LayoutPreset::Vertical.compute_panes(0, 0, 2),
        [r(0, 0, 0, 0), r(0, 0, 0, 0)]
    );
    for l in [
        LayoutPreset::Single,
        LayoutPreset::Horizontal,
        LayoutPreset::Vertical,
        LayoutPreset::Grid2x2,
        LayoutPreset::TopTwo,
        LayoutPreset::BottomTwo,
        custom,
    ] {
        assert_eq!(LayoutPreset::from_json(&l.to_json()), Some(l));
    }
    assert_eq!(
        LayoutPreset::from_json(&Json::parse(r#"{"kind":"spiral"}"#).unwrap()),
        None
    );

    // Normalized slots: resolution-independent, zero-seam edge rounding, fit/aspect/z.
    let slots = vec![
        PaneSlot {
            rect: NormRect::clamped(0, 0, 6000, 10_000),
            fit: PaneFit::Fill,
            aspect: VirtualAspect::Ratio { num: 16, den: 9 },
            z: 0,
            keep_picture: false,
            monitor: 0,
            rotation: 0,
        },
        PaneSlot {
            rect: NormRect::clamped(6000, 0, 4000, 10_000),
            fit: PaneFit::Fit,
            aspect: VirtualAspect::MatchPane,
            z: 1,
            keep_picture: true,
            monitor: 0,
            rotation: 0,
        },
    ];
    let preset = LayoutPreset::Slots(slots.clone());
    let p = preset.compute_panes(1920, 1080, 2);
    assert_eq!(
        p[0].x + p[0].width as i32,
        p[1].x,
        "adjacent panes share exact boundary"
    );
    assert_eq!(p[0].width + p[1].width, 1920);
    assert_eq!(LayoutPreset::from_json(&preset.to_json()), Some(preset));
    let wire = LayoutPreset::format_slots(&slots);
    assert_eq!(LayoutPreset::parse_slots(&wire), Some(slots));
    assert_eq!(LayoutPreset::parse_slots("slots:"), None);
    assert_eq!(LayoutPreset::parse_slots("bad"), None);
    let pip = LayoutPreset::pip_slots(3);
    assert_eq!(pip.len(), 3);
    assert_eq!(pip[0].rect, NormRect::FULL);
    assert!(pip[1].z > pip[0].z && pip[2].z > pip[1].z);
    // VirtualAspect sizing: 16:9 inside a tall 960x1080 pane fits to 960x540, and
    // in Fill mode covers up to monitor width (1920x1080).
    let tall = r(0, 0, 960, 1080);
    let aspect169 = VirtualAspect::Ratio { num: 16, den: 9 };
    assert_eq!(
        aspect169.size_for(tall, PaneFit::Fit, 1920, 1080),
        (960, 540)
    );
    assert_eq!(
        aspect169.size_for(tall, PaneFit::Fill, 1920, 1080),
        (1920, 1080)
    );
    assert_eq!(scale_dimensions_for(1920, 1080, 100, 2), (1920, 1080));
    assert_eq!(scale_dimensions_for(1920, 1080, 0, 2), (1920, 1080));
    assert_eq!(scale_dimensions_for(1920, 1080, 75, 2), (1440, 810));
    assert_eq!(scale_dimensions_for(960, 1080, 50, 2), (480, 540));
    assert_eq!(scale_dimensions_for(960, 540, 67, 2), (642, 362));
    assert_eq!(
        scale_dimensions_for(300, 180, 50, 2),
        (300, 180),
        "never shrinks below safe floor when already small"
    );
    assert_eq!(auto_low_power_render_scale_for(1280, 800, 1), 100);
    assert_eq!(
        scale_dimensions_for(1280, 800, RENDER_SCALE_AUTO, 1),
        (1280, 800)
    );
    assert_eq!(auto_low_power_render_scale_for(1920, 1080, 1), 67);
    assert_eq!(auto_low_power_render_scale_for(3840, 2160, 2), 33);
    assert_eq!(auto_low_power_render_scale_for(2560, 1440, 2), 40);
    assert_eq!(auto_low_power_render_scale_for(1920, 1080, 2), 50);
    assert_eq!(auto_low_power_render_scale_for(1280, 800, 2), 75);
    assert_eq!(auto_low_power_render_scale_for(960, 540, 2), 100);
    assert_eq!(
        scale_dimensions_for(3840, 2160, RENDER_SCALE_AUTO, 2),
        (1280, 720)
    );
    assert_eq!(
        scale_dimensions_for(2560, 1440, RENDER_SCALE_AUTO, 2),
        (1024, 576)
    );
    assert_eq!(
        scale_dimensions_for(1920, 1080, RENDER_SCALE_AUTO, 2),
        (960, 540)
    );
    assert_eq!(
        scale_dimensions_for(1280, 800, RENDER_SCALE_AUTO, 2),
        (960, 600)
    );
    assert_eq!(scale_dimensions_for(3840, 2160, 33, 2), (1280, 720));
    assert_eq!(auto_low_power_render_scale_for(1280, 800, 4), 67);
    assert_eq!(
        scale_dimensions_for(1280, 800, RENDER_SCALE_AUTO, 4),
        (858, 536)
    );
    assert_eq!(auto_low_power_render_scale_for(1920, 1080, 4), 40);
    assert_eq!(
        scale_dimensions_for(1920, 1080, RENDER_SCALE_AUTO, 4),
        (768, 432)
    );
    assert_eq!(auto_low_power_render_scale_for(2560, 1440, 4), 33);
    assert_eq!(auto_low_power_render_scale_for(640, 400, 4), 100);
}

#[test]
fn specs_round_trip_and_read_forgivingly() {
    let mut spec = InstanceSpec::solo(InstanceId(1), 1);
    assert_eq!(InstanceSpec::from_json(&spec.to_json()), Some(spec.clone()));
    spec.identity_override = Some("Player Two".into());
    spec.pane = Some(r(-1920, 0, 960, 1080));
    spec.virtual_width = Some(960);
    spec.virtual_height = Some(1080);
    spec.dpi = Some(144);
    spec.focus_spoof = true;
    spec.compositor_capture = true;
    for input in [
        InputAssignment::None,
        InputAssignment::Controller { index: 3 },
        InputAssignment::KeyboardMouse {
            device_id: u64::MAX,
        },
        InputAssignment::Wheel {
            device_id: 76561198012345679,
        },
    ] {
        spec.input_assignment = input;
        let text = spec.to_json().to_string();
        assert_eq!(
            InstanceSpec::from_json(&Json::parse(&text).unwrap()),
            Some(spec.clone()),
            "{text}"
        );
    }
    assert_eq!(
        InputAssignment::Wheel { device_id: 1 }.kind(),
        Some(InputDeviceKind::Wheel)
    );
    assert_eq!(InputAssignment::All.kind(), None);
    // The least a launcher writes.
    assert_eq!(
        InstanceSpec::from_json(&Json::parse(r#"{"id":2,"slot":0}"#).unwrap()),
        Some(InstanceSpec::solo(InstanceId(2), 0))
    );
    for bad in [
        r#"{"slot":0}"#,
        r#"{"id":1,"slot":-1}"#,
        r#"{"id":1,"slot":0,"dpi":"x"}"#,
        r#"{"id":1,"slot":0,"pane":{"x":0}}"#,
        r#"{"id":1,"slot":0,"input_assignment":{"kind":"wheel"}}"#,
        r#"{"id":4294967296,"slot":0}"#,
    ] {
        assert_eq!(
            InstanceSpec::from_json(&Json::parse(bad).unwrap()),
            None,
            "{bad}"
        );
    }
    let long = format!(
        r#"{{"id":1,"slot":0,"identity_override":"{}"}}"#,
        "x".repeat(10_000)
    );
    assert_eq!(
        InstanceSpec::from_json(&Json::parse(&long).unwrap())
            .unwrap()
            .identity_override
            .unwrap()
            .len(),
        MAX_IDENTITY
    );
}

#[test]
fn scale_dimensions_does_not_panic_on_unit_dimensions() {
    assert_eq!(scale_dimensions_for(1, 1080, 75, 2), (1, 810));
    assert_eq!(scale_dimensions_for(1920, 1, 75, 2), (1440, 1));
    assert_eq!(scale_dimensions_for(1, 1, 50, 2), (1, 1));
    assert_eq!(
        scale_dimensions_for(1280, 801, 100, 2),
        (1280, 800),
        "odd native height snaps to even"
    );
    assert_eq!(scale_dimensions_for(1, 801, 100, 2), (1, 800));
    assert_eq!(scale_dimensions_for(0, 0, 100, 2), (0, 0));
}

#[test]
fn multi_monitor_slots_and_wire_format_round_trip() {
    // Legacy slot strings (no ,mN) default to monitor 0.
    let legacy = LayoutPreset::parse_slots(
        "slots:0,0,5000,10000,fit,match,0;5000,0,5000,10000,fill,16:9,1,p",
    )
    .unwrap();
    assert_eq!(legacy[0].monitor, 0);
    assert_eq!(legacy[1].monitor, 0);
    assert!(legacy[1].keep_picture);
    assert!(
        !legacy[0].encode().ends_with(",m0"),
        "monitor 0 omits ,m0 suffix for backward compatibility"
    );

    // Secondary monitor round-trips through both compact wire format and JSON.
    let s1 = PaneSlot {
        rect: NormRect::FULL,
        fit: PaneFit::Fill,
        aspect: VirtualAspect::Ratio { num: 16, den: 9 },
        z: 2,
        keep_picture: true,
        monitor: 1,
        rotation: 0,
    };
    let s2 = PaneSlot::on_monitor(NormRect::clamped(0, 0, 5000, 10_000), 2);
    let wire = LayoutPreset::format_slots(&[s1, s2]);
    assert!(wire.contains(",p,m1") && wire.contains(",m2"), "{wire}");
    assert_eq!(LayoutPreset::parse_slots(&wire), Some(vec![s1, s2]));
    let preset = LayoutPreset::Slots(vec![s1, s2]);
    assert_eq!(LayoutPreset::from_json(&preset.to_json()), Some(preset));
    assert_eq!(
        LayoutPreset::from_json(&LayoutPreset::MultiMonitor.to_json()),
        Some(LayoutPreset::MultiMonitor)
    );

    // Per-monitor distribution: 2p/2m -> 1 full each; 3p/2m -> 2 on m0 + 1 full on m1; 4p/2m -> 2+2.
    let two_two = LayoutPreset::per_monitor_slots(2, 2);
    assert_eq!((two_two[0].monitor, two_two[0].rect), (0, NormRect::FULL));
    assert_eq!((two_two[1].monitor, two_two[1].rect), (1, NormRect::FULL));

    let three_two = LayoutPreset::per_monitor_slots(3, 2);
    assert_eq!(
        three_two.iter().map(|s| s.monitor).collect::<Vec<_>>(),
        vec![0, 0, 1]
    );
    assert_eq!(three_two[2].rect, NormRect::FULL);

    let four_two = LayoutPreset::per_monitor_slots(4, 2);
    assert_eq!(
        four_two.iter().map(|s| s.monitor).collect::<Vec<_>>(),
        vec![0, 0, 1, 1]
    );

    // Clamping when fewer monitors are connected than saved slots reference.
    let clamped = LayoutPreset::Slots(vec![s1, s2]).to_slots_for(2, 2);
    assert_eq!((clamped[0].monitor, clamped[1].monitor), (1, 0));

    // Clamping saved multi-monitor / Companion full-screen slots onto a single monitor
    // must re-tile Monitor 0 instead of stacking full-screen panes on top of each other.
    let p0 = PaneSlot::new(NormRect::FULL);
    let p1 = PaneSlot::on_monitor(NormRect::FULL, 1);
    let rescued2 = LayoutPreset::Slots(vec![p0, p1]).to_slots_for(2, 1);
    assert_eq!((rescued2[0].monitor, rescued2[1].monitor), (0, 0));
    assert_ne!(
        rescued2[0].rect, rescued2[1].rect,
        "clamped 2P slots must re-tile side-by-side instead of stacking full-screen"
    );
    assert_eq!(rescued2[0].rect.w, 5_000);
    assert_eq!(rescued2[1].rect.x, 5_000);

    let p2 = PaneSlot::on_monitor(NormRect::FULL, 1);
    let rescued3 = LayoutPreset::Slots(vec![p0, p0, p2]).to_slots_for(3, 1);
    assert!(rescued3.iter().all(|s| s.monitor == 0));
    assert_eq!(rescued3[0].rect.w, 5_000);
    assert_eq!(rescued3[2].rect.y, 5_000);

    // 16-player PiP produces distinct non-colliding inset positions.
    let pip16 = LayoutPreset::pip_slots(16);
    assert_eq!(pip16.len(), 16);
    assert_eq!(pip16[0].rect, NormRect::FULL);
    let uniq: std::collections::HashSet<(u16, u16)> =
        pip16[1..].iter().map(|s| (s.rect.x, s.rect.y)).collect();
    assert_eq!(
        uniq.len(),
        15,
        "all 15 PiP insets should have distinct coordinates"
    );
}

#[test]
fn pane_rotation_wire_json_virtual_size_and_input_mapping() {
    let mut s = PaneSlot::on_monitor(NormRect::clamped(0, 0, 5000, 10_000), 1);
    assert_eq!(s.rotation, 0);
    assert!(!s.is_quarter_turn());
    assert_eq!(s.virtual_size_for(960, 1080, 1920, 1080), (960, 1080));
    s.rotate_cw();
    assert_eq!(
        (s.rotation, s.rotation_degrees(), s.is_quarter_turn()),
        (1, 90, true)
    );
    assert_eq!(s.virtual_size_for(960, 1080, 1920, 1080), (1080, 960));
    let mut fill_16_9 = s;
    fill_16_9.fit = PaneFit::Fill;
    fill_16_9.aspect = VirtualAspect::Ratio { num: 16, den: 9 };
    assert_eq!(
        fill_16_9.virtual_size_for(960, 1080, 1920, 1080),
        (1080, 608)
    );
    let wire = s.encode();
    assert!(wire.ends_with(",m1,r90"), "{wire}");
    assert_eq!(PaneSlot::decode(&wire), Some(s));
    assert_eq!(PaneSlot::from_json(&s.to_json()), Some(s));

    s.rotate_cw();
    assert_eq!(s.rotation_degrees(), 180);
    assert!(!s.is_quarter_turn());
    assert!(s.encode().ends_with(",m1,r180"));
    assert_eq!(PaneSlot::decode(&s.encode()), Some(s));

    s.rotate_cw();
    assert_eq!(s.rotation_degrees(), 270);
    assert!(s.is_quarter_turn());
    assert!(s.encode().ends_with(",m1,r270"));
    assert_eq!(PaneSlot::decode(&s.encode()), Some(s));

    s.rotate_cw();
    assert_eq!(s.rotation, 0);
    assert!(!s.encode().contains(",r"));

    // Screen top-right (1, 0) maps to source top-left (0, 0) under 90° CW rotation.
    assert_eq!(PaneSlot::rotate_uv(1.0, 0.0, 1), (0.0, 0.0));
    assert_eq!(PaneSlot::rotate_uv(0.0, 1.0, 3), (0.0, 0.0));
    assert_eq!(PaneSlot::rotate_uv(1.0, 1.0, 2), (0.0, 0.0));
    // Relative mouse deltas rotate consistently with UV Jacobian.
    assert_eq!(PaneSlot::rotate_delta(10, 4, 1), (4, -10));
    assert_eq!(PaneSlot::rotate_delta(10, 4, 2), (-10, -4));
    assert_eq!(PaneSlot::rotate_delta(10, 4, 3), (-4, 10));
    assert_eq!(
        PaneSlot::rotate_delta(i32::MIN, i32::MIN, 2),
        (i32::MAX, i32::MAX)
    );
}

#[test]
fn pane_fit_parse_handles_case_whitespace_and_utf8() {
    assert_eq!(PaneFit::parse("fit"), Some(PaneFit::Fit));
    assert_eq!(PaneFit::parse("  FiT\t"), Some(PaneFit::Fit));
    assert_eq!(PaneFit::parse("FILL"), Some(PaneFit::Fill));
    assert_eq!(PaneFit::parse("CrOp"), Some(PaneFit::Fill));
    assert_eq!(PaneFit::parse("StReTcH"), Some(PaneFit::Stretch));
    assert_eq!(PaneFit::parse("fït"), None);
    assert_eq!(PaneFit::parse(""), None);
    assert_eq!(PaneFit::parse("zoom"), None);
}

#[test]
fn pane_slot_decode_enforces_field_count_and_optional_flags() {
    assert_eq!(PaneSlot::decode("0,0,100"), None);
    assert_eq!(
        PaneSlot::decode("0,0,1000,1000,fit,auto,0,p,m1,r90,extra"),
        None
    );
    let min = PaneSlot::decode("10,20,300,400");
    assert!(min.is_some());
    if let Some(s) = min {
        assert_eq!(
            (s.rect.x, s.rect.y, s.rect.w, s.rect.h),
            (10, 20, 1000, 1000)
        );
        assert_eq!(s.z, 0);
        assert!(!s.keep_picture);
        assert_eq!((s.monitor, s.rotation), (0, 0));
    }
    let full = PaneSlot::decode("0,0,500,500,fill,16:9,2,p,m1,r270");
    assert!(full.is_some());
    if let Some(s) = full {
        assert_eq!(s.z, 2);
        assert!(s.keep_picture);
        assert_eq!((s.monitor, s.rotation), (1, 3));
    }
}
