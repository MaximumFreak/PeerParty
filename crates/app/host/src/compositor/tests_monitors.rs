use super::*;
use peerparty_protocol::session::{InstanceId, InstanceSpec};

#[test]
fn reconcile_monitors_handles_hotplug_undock_and_anchor_preservation() {
    let deck = MonitorBounds {
        x: 0,
        y: 0,
        width: 1280,
        height: 800,
        dpi: 96,
    };
    let tv = MonitorBounds {
        x: 1280,
        y: 0,
        width: 1920,
        height: 1080,
        dpi: 96,
    };
    let third = MonitorBounds {
        x: 3200,
        y: 0,
        width: 1920,
        height: 1080,
        dpi: 96,
    };

    // Start anchored on TV (index 0) with Deck on index 1, custom slots placing P1 on TV and P2 on Deck.
    let mut s0 = PaneSlot::new(peerparty_protocol::session::NormRect::FULL);
    s0.monitor = 0;
    let mut s1 = PaneSlot::new(peerparty_protocol::session::NormRect::FULL);
    s1.monitor = 1;
    let mut c = CompositorWindow::new_multi(LayoutPreset::Slots(vec![s0, s1]), vec![tv, deck], 2);
    c.set_shell_host_monitor(Some(1));

    // Hotplugging a third display preserves TV as anchor (index 0) and exposes all 3 monitors.
    assert!(c.reconcile_monitors(vec![deck, tv, third]));
    assert_eq!(c.monitors(), &[tv, deck, third]);
    assert!(
        !c.reconcile_monitors(vec![deck, tv, third]),
        "identical topology is a no-op"
    );

    // Undocking back to Deck only rescues both panes onto monitor 0 and re-tiles them side by side.
    // Deck (previously index 1) survived and shifted to index 0, so shell_host_monitor remaps to Some(0).
    assert!(c.reconcile_monitors(vec![deck]));
    assert_eq!(c.monitors(), &[deck]);
    assert_eq!(c.pane_monitor(0), 0);
    assert_eq!(c.pane_monitor(1), 0);
    assert_ne!(
        c.slots()[0].rect,
        c.slots()[1].rect,
        "rescued panes must be re-tiled cleanly"
    );
    assert_eq!(
        c.shell_host_monitor,
        Some(0),
        "surviving shell host monitor remaps to its new index"
    );
}

#[test]
fn reconcile_monitors_remaps_shell_and_stage_monitors_on_middle_unplug() {
    let m0 = MonitorBounds {
        x: 0,
        y: 0,
        width: 1280,
        height: 800,
        dpi: 96,
    };
    let m1 = MonitorBounds {
        x: 1280,
        y: 0,
        width: 1920,
        height: 1080,
        dpi: 96,
    };
    let m2 = MonitorBounds {
        x: 3200,
        y: 0,
        width: 2560,
        height: 1440,
        dpi: 144,
    };
    let instances: Vec<InstanceConn> = (0..3)
        .map(|i| InstanceConn::detached(InstanceSpec::solo(InstanceId(i), i)))
        .collect();

    // Case 1: Shell on surviving M2 (index 2) previewing M0, and M1 disconnects -> M2 shifts to index 1.
    let mut c1 = CompositorWindow::new_multi(LayoutPreset::MultiMonitor, vec![m0, m1, m2], 3);
    c1.set_shell_host_monitor(Some(2));
    c1.set_stage_monitor_on(0, Some(2), &instances);
    assert!(c1.reconcile_monitors(vec![m0, m2]));
    assert_eq!(
        c1.shell_host_monitor,
        Some(1),
        "surviving M2 shell host remaps 2 -> 1"
    );
    assert_eq!(
        (c1.stage_host_monitor, c1.stage_monitor),
        (Some(0), Some(1)),
        "stage preview of surviving M2 remaps 2 -> 1"
    );
    assert_eq!(c1.take_monitor_remap(), Some(vec![Some(0), None, Some(1)]));

    // Case 2: Shell on vanished M1 (index 1) -> M1 disconnects, shell_host_monitor clears instead of hijacking M2.
    let mut c2 = CompositorWindow::new_multi(LayoutPreset::MultiMonitor, vec![m0, m1, m2], 3);
    c2.set_shell_host_monitor(Some(1));
    assert!(c2.reconcile_monitors(vec![m0, m2]));
    assert_eq!(
        c2.shell_host_monitor, None,
        "vanished M1 shell host clears instead of hijacking shifted M2"
    );
}

#[test]
fn reconcile_monitors_preserves_secondary_outputs_on_dpi_only_change() {
    let m0 = MonitorBounds {
        x: 0,
        y: 0,
        width: 1280,
        height: 800,
        dpi: 96,
    };
    let m1 = MonitorBounds {
        x: 1280,
        y: 0,
        width: 3840,
        height: 2160,
        dpi: 144,
    };
    let mut c = CompositorWindow::new_multi(LayoutPreset::MultiMonitor, vec![m0, m1], 2);

    // DPI-only change (e.g., KDE Desktop Mode global Xft.dpi or Windows secondary scale change)
    // must NOT mark secondary output m > 0 for teardown/recreation.
    let m0_dpi = MonitorBounds { dpi: 120, ..m0 };
    let m1_dpi = MonitorBounds { dpi: 192, ..m1 };
    assert!(c.reconcile_monitors(vec![m0_dpi, m1_dpi]));
    assert!(
        c.take_recreated_outputs().is_empty(),
        "DPI-only change must not recreate secondary outputs"
    );
    assert_eq!(c.monitors()[1].dpi, 192);

    // Actual geometry change on m > 0 still queues recreation.
    let m1_moved = MonitorBounds { x: 1920, ..m1_dpi };
    assert!(c.reconcile_monitors(vec![m0_dpi, m1_moved]));
    assert_eq!(c.take_recreated_outputs(), vec![1]);
}

#[test]
fn reconcile_monitors_clears_stage_preview_and_resets_host_owners_on_disconnect() {
    let m0 = MonitorBounds {
        x: 0,
        y: 0,
        width: 1280,
        height: 800,
        dpi: 96,
    };
    let m1 = MonitorBounds {
        x: 1280,
        y: 0,
        width: 1920,
        height: 1080,
        dpi: 96,
    };
    let m2 = MonitorBounds {
        x: 3200,
        y: 0,
        width: 2560,
        height: 1440,
        dpi: 144,
    };
    let instances: Vec<InstanceConn> = (0..3)
        .map(|i| InstanceConn::detached(InstanceSpec::solo(InstanceId(i), i)))
        .collect();

    // 2-monitor case: Shell on Monitor 0 previewing Monitor 1 -> Monitor 1 disconnects.
    let mut c2 = CompositorWindow::new_multi(LayoutPreset::MultiMonitor, vec![m0, m1], 2);
    c2.pane_owner = vec![Some(0), Some(1)];
    c2.set_stage_monitor_on(0, Some(1), &instances[..2]);
    assert_eq!(
        (c2.stage_host_monitor, c2.stage_monitor),
        (Some(0), Some(1))
    );
    assert!(c2.reconcile_monitors(vec![m0]));
    assert_eq!(
        (c2.stage_host_monitor, c2.stage_monitor),
        (None, None),
        "stage preview cleared instead of (Some(0), Some(0))"
    );
    assert_eq!(
        c2.pane_owner[0], None,
        "stage host monitor pane_owner cleared so live surface reattaches"
    );

    // 3-monitor case: Shell on Monitor 1 previewing Monitor 2 -> Monitor 2 disconnects.
    let mut c3 = CompositorWindow::new_multi(LayoutPreset::MultiMonitor, vec![m0, m1, m2], 3);
    c3.pane_owner = vec![Some(0), Some(1), Some(2)];
    c3.set_stage_monitor_on(1, Some(2), &instances);
    assert_eq!(
        (c3.stage_host_monitor, c3.stage_monitor),
        (Some(1), Some(2))
    );
    assert!(c3.reconcile_monitors(vec![m0, m1]));
    assert_eq!(
        (c3.stage_host_monitor, c3.stage_monitor),
        (None, None),
        "stage preview cleared instead of desyncing to Some(0)"
    );
    assert_eq!(
        c3.pane_owner[1], None,
        "stage host monitor 1 pane_owner cleared for live surface restore"
    );
}

#[test]
fn reconcile_monitors_ignores_realized_client_bounds_drift() {
    let xrandr_m0 = MonitorBounds {
        x: 0,
        y: 0,
        width: 1280,
        height: 800,
        dpi: 96,
    };
    let xrandr_m1 = MonitorBounds {
        x: 1280,
        y: 0,
        width: 1920,
        height: 1080,
        dpi: 96,
    };
    let mut c =
        CompositorWindow::new_multi(LayoutPreset::MultiMonitor, vec![xrandr_m0, xrandr_m1], 2);

    // Simulate X11 ConfigureNotify / panel-adjusted client_bounds differing from raw XRandR.
    c.monitors[0] = MonitorBounds {
        x: 0,
        y: 0,
        width: 1280,
        height: 760,
        dpi: 96,
    };

    // Polling the unchanged XRandR topology must NOT trigger a window recreate loop.
    assert!(!c.reconcile_monitors(vec![xrandr_m0, xrandr_m1]));
    assert_eq!(
        c.monitors[0].height, 760,
        "realized client bounds preserved when topology is unchanged"
    );
}

#[test]
fn reconcile_monitors_info_preserves_anchor_by_connector_name_when_docked_tv_takes_origin() {
    let deck_undocked = MonitorBounds {
        x: 0,
        y: 0,
        width: 1280,
        height: 800,
        dpi: 96,
    };
    let deck_shifted = MonitorBounds {
        x: 3840,
        y: 0,
        width: 1280,
        height: 800,
        dpi: 120,
    };
    let tv_4k = MonitorBounds {
        x: 0,
        y: 0,
        width: 3840,
        height: 2160,
        dpi: 192,
    };

    let mut c = CompositorWindow::new_multi(LayoutPreset::Single, vec![deck_undocked], 2);
    c.seed_monitor_names(&[MonitorInfo {
        bounds: deck_undocked,
        name: "eDP-1".into(),
        refresh_hz: 90,
        primary: true,
    }]);

    // Dock Steam Deck to 4K TV that KDE promotes to primary at (0, 0), shifting eDP-1 to (3840, 0) with clamped DPI.
    let docked = vec![
        MonitorInfo {
            bounds: tv_4k,
            name: "HDMI-A-1".into(),
            refresh_hz: 60,
            primary: true,
        },
        MonitorInfo {
            bounds: deck_shifted,
            name: "eDP-1".into(),
            refresh_hz: 90,
            primary: false,
        },
    ];
    assert!(c.reconcile_monitors_info(docked));
    assert_eq!(
        c.monitors(),
        &[deck_shifted, tv_4k],
        "eDP-1 remains Monitor 0 despite TV taking (0, 0)"
    );
    assert!(
        !c.take_recreated_outputs().contains(&0),
        "Monitor 0 repositions in place instead of recreating"
    );

    // Duplicate model names (e.g. two identical monitors on Windows) disambiguate by bounds/origin.
    let left = MonitorBounds {
        x: 0,
        y: 0,
        width: 2560,
        height: 1440,
        dpi: 96,
    };
    let right = MonitorBounds {
        x: 2560,
        y: 0,
        width: 2560,
        height: 1440,
        dpi: 96,
    };
    let mut dup = CompositorWindow::new_multi(LayoutPreset::MultiMonitor, vec![right, left], 2);
    dup.seed_monitor_names(&[
        MonitorInfo {
            bounds: left,
            name: "Dell U2720Q".into(),
            refresh_hz: 60,
            primary: true,
        },
        MonitorInfo {
            bounds: right,
            name: "Dell U2720Q".into(),
            refresh_hz: 60,
            primary: false,
        },
    ]);
    let third = MonitorBounds {
        x: 5120,
        y: 0,
        width: 1920,
        height: 1080,
        dpi: 96,
    };
    assert!(dup.reconcile_monitors_info(vec![
        MonitorInfo {
            bounds: left,
            name: "Dell U2720Q".into(),
            refresh_hz: 60,
            primary: true
        },
        MonitorInfo {
            bounds: right,
            name: "Dell U2720Q".into(),
            refresh_hz: 60,
            primary: false
        },
        MonitorInfo {
            bounds: third,
            name: "HDMI-A-1".into(),
            refresh_hz: 60,
            primary: false
        },
    ]));
    assert_eq!(
        dup.monitors()[0],
        right,
        "duplicate model name disambiguates anchor by exact bounds"
    );
}

#[test]
fn reconcile_monitors_info_remaps_surviving_secondary_monitor_on_middle_disconnect() {
    let m0 = MonitorBounds {
        x: 0,
        y: 0,
        width: 1280,
        height: 800,
        dpi: 96,
    };
    let m1 = MonitorBounds {
        x: 1280,
        y: 0,
        width: 1920,
        height: 1080,
        dpi: 96,
    };
    let m2 = MonitorBounds {
        x: 3200,
        y: 0,
        width: 2560,
        height: 1440,
        dpi: 144,
    };

    let mut s0 = PaneSlot::new(peerparty_protocol::session::NormRect::FULL);
    s0.monitor = 0;
    let mut s1 = PaneSlot::new(peerparty_protocol::session::NormRect::FULL);
    s1.monitor = 1;
    let mut s2 = PaneSlot::new(peerparty_protocol::session::NormRect::FULL);
    s2.monitor = 2;

    let mut c =
        CompositorWindow::new_multi(LayoutPreset::Slots(vec![s0, s1, s2]), vec![m0, m1, m2], 3);
    c.seed_monitor_names(&[
        MonitorInfo {
            bounds: m0,
            name: "eDP-1".into(),
            refresh_hz: 90,
            primary: true,
        },
        MonitorInfo {
            bounds: m1,
            name: "HDMI-A-1".into(),
            refresh_hz: 60,
            primary: false,
        },
        MonitorInfo {
            bounds: m2,
            name: "DP-1".into(),
            refresh_hz: 120,
            primary: false,
        },
    ]);

    // Disconnect middle monitor (HDMI-A-1): DP-1 shifts from index 2 -> 1.
    // Pane 2 must follow DP-1 to index 1, while Pane 1 (from vanished HDMI-A-1)
    // is rescued onto Monitor 0 and tiled alongside Pane 0.
    let remaining = vec![
        MonitorInfo {
            bounds: m0,
            name: "eDP-1".into(),
            refresh_hz: 90,
            primary: true,
        },
        MonitorInfo {
            bounds: m2,
            name: "DP-1".into(),
            refresh_hz: 120,
            primary: false,
        },
    ];
    assert!(c.reconcile_monitors_info(remaining));
    assert_eq!(c.monitors(), &[m0, m2]);
    assert_eq!(c.pane_monitor(0), 0, "Pane 0 stays on eDP-1 (Monitor 0)");
    assert_eq!(
        c.pane_monitor(1),
        0,
        "Pane 1 from vanished HDMI-A-1 is rescued onto Monitor 0"
    );
    assert_eq!(
        c.pane_monitor(2),
        1,
        "Pane 2 follows surviving DP-1 to its new index 1"
    );
    assert_eq!(
        c.slots()[2].rect,
        peerparty_protocol::session::NormRect::FULL,
        "Pane 2 keeps its full rect on DP-1"
    );
    assert_ne!(
        c.slots()[0].rect,
        c.slots()[1].rect,
        "Monitor 0 re-tiles Pane 0 and rescued Pane 1 cleanly"
    );
}

#[test]
fn sync_instances_keeps_pane_owner_none_when_output_missing() {
    let m0 = MonitorBounds {
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
        dpi: 96,
    };
    let m1 = MonitorBounds {
        x: 1920,
        y: 0,
        width: 1280,
        height: 800,
        dpi: 96,
    };
    let mut c = CompositorWindow::new_multi(LayoutPreset::MultiMonitor, vec![m0, m1], 2);
    let mut instances: Vec<InstanceConn> = (0..2)
        .map(|i| InstanceConn::detached(InstanceSpec::solo(InstanceId(i), i)))
        .collect();

    c.sync_instances(&mut instances);
    assert_eq!(c.pane_owner, vec![None, None]);

    c.pane_owner = vec![Some(1), Some(0)];
    c.sync_instances(&mut instances);
    assert_eq!(c.pane_owner, vec![None, None]);
}

#[test]
fn companion_monitor_attaches_updates_survives_hotplug_and_rescues_panes_on_detach() {
    let primary = MonitorBounds {
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
        dpi: 96,
    };
    let tv = MonitorBounds {
        x: 1920,
        y: 0,
        width: 3840,
        height: 2160,
        dpi: 144,
    };
    let tablet_landscape = MonitorBounds {
        x: 0,
        y: 0,
        width: 1280,
        height: 800,
        dpi: 96,
    };
    let tablet_rotated = MonitorBounds {
        x: 0,
        y: 0,
        width: 1440,
        height: 900,
        dpi: 96,
    };

    let mut c = CompositorWindow::new_multi(LayoutPreset::Horizontal, vec![primary], 2);
    c.seed_monitor_names(&[MonitorInfo {
        bounds: primary,
        name: "eDP-1".into(),
        refresh_hz: 90,
        primary: true,
    }]);

    // Attaching the virtual Companion monitor adds index 1 without opening an OS window.
    let cm = c.attach_companion_monitor(tablet_landscape, 120);
    assert_eq!(cm, 1);
    assert_eq!(c.companion_monitor(), Some(1));
    assert_eq!(c.monitors().len(), 2);
    assert_eq!(c.monitor_refresh_hz(1), 120);
    assert!(c.outputs[1].is_none());

    // Place P1 on Monitor 0 and P2 on the Companion virtual display.
    let mut s0 = PaneSlot::new(peerparty_protocol::session::NormRect::FULL);
    s0.monitor = 0;
    let mut s1 = PaneSlot::new(peerparty_protocol::session::NormRect::FULL);
    s1.monitor = 1;
    c.set_layout(LayoutPreset::Slots(vec![s0, s1]));
    assert_eq!(c.companion_panes(), vec![1]);

    // Dynamic tablet resize/rotation updates virtual monitor geometry and Hz in place.
    assert!(c.update_companion_monitor(tablet_rotated, 60));
    assert!(!c.update_companion_monitor(tablet_rotated, 60));
    assert_eq!(c.monitors()[1], tablet_rotated);
    assert_eq!(c.monitor_refresh_hz(1), 60);
    assert!(c.take_refresh_hz_changed());

    // Hotplugging a physical TV preserves the virtual Companion display at the end
    // and remaps P2 cleanly along with it.
    assert!(c.reconcile_monitors_info(vec![
        MonitorInfo {
            bounds: primary,
            name: "eDP-1".into(),
            refresh_hz: 90,
            primary: true,
        },
        MonitorInfo {
            bounds: tv,
            name: "HDMI-A-1".into(),
            refresh_hz: 60,
            primary: false,
        },
    ]));
    assert_eq!(c.monitors(), &[primary, tv, tablet_rotated]);
    assert_eq!(c.companion_monitor(), Some(2));
    assert_eq!(c.pane_monitor(0), 0);
    assert_eq!(c.pane_monitor(1), 2);
    assert_eq!(c.companion_panes(), vec![1]);

    // Detaching the Companion display removes the virtual monitor and rescues P2 back
    // onto Monitor 0 tiled side by side with P1.
    assert!(c.detach_companion_monitor());
    assert_eq!(c.companion_monitor(), None);
    assert_eq!(c.monitors(), &[primary, tv]);
    assert_eq!(c.pane_monitor(0), 0);
    assert_eq!(c.pane_monitor(1), 0);
    assert_ne!(
        c.slots()[0].rect,
        c.slots()[1].rect,
        "rescued companion pane must re-tile cleanly on Monitor 0"
    );
}

#[test]
fn detach_companion_monitor_shifts_indices_when_physical_monitor_follows() {
    let primary = MonitorBounds {
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
        dpi: 96,
    };
    let companion = MonitorBounds {
        x: 0,
        y: 0,
        width: 1280,
        height: 800,
        dpi: 96,
    };
    let tv = MonitorBounds {
        x: 1920,
        y: 0,
        width: 3840,
        height: 2160,
        dpi: 144,
    };

    let mut s0 = PaneSlot::new(peerparty_protocol::session::NormRect::FULL);
    s0.monitor = 0;
    let mut s1 = PaneSlot::new(peerparty_protocol::session::NormRect::FULL);
    s1.monitor = 1;
    let mut s2 = PaneSlot::new(peerparty_protocol::session::NormRect::FULL);
    s2.monitor = 2;

    let mut c = CompositorWindow::new_multi(
        LayoutPreset::Slots(vec![s0, s1, s2]),
        vec![primary, companion, tv],
        3,
    );
    c.companion_monitor = Some(1);
    c.shell_host_monitor = Some(2);
    c.stage_host_monitor = Some(2);
    c.stage_monitor = Some(0);
    c.pane_owner = vec![Some(0), Some(1), Some(2)];
    c.recreated_outputs = vec![0, 1, 2];
    c.last_monitor_remap = Some(vec![Some(0), Some(1), Some(2), None]);

    assert!(c.detach_companion_monitor());
    assert_eq!(c.companion_monitor(), None);
    assert_eq!(c.monitors(), &[primary, tv]);
    assert_eq!(c.shell_host_monitor, Some(1));
    assert_eq!(c.stage_host_monitor, Some(1));
    assert_eq!(c.stage_monitor, Some(0));
    assert_eq!(c.pane_owner, vec![Some(0), None, Some(1)]);
    assert_eq!(c.recreated_outputs, vec![0, 1]);
    assert_eq!(
        c.last_monitor_remap,
        Some(vec![Some(0), None, Some(1), None])
    );
    assert_eq!(c.pane_monitor(2), 1);

    // Also verify clearing when shell_host_monitor / stage_host_monitor point directly at cm.
    let mut c2 =
        CompositorWindow::new_multi(LayoutPreset::MultiMonitor, vec![primary, companion, tv], 3);
    c2.companion_monitor = Some(1);
    c2.shell_host_monitor = Some(1);
    c2.stage_host_monitor = Some(1);
    c2.stage_monitor = Some(2);
    c2.pane_owner = vec![Some(2), Some(1), None];
    c2.recreated_outputs = vec![1, 2];
    c2.last_monitor_remap = Some(vec![Some(2), Some(1), Some(0)]);

    assert!(c2.detach_companion_monitor());
    assert_eq!(c2.shell_host_monitor, None);
    assert_eq!(c2.stage_host_monitor, None);
    assert_eq!(c2.stage_monitor, Some(1));
    assert_eq!(c2.pane_owner, vec![Some(1), None, None]);
    assert_eq!(c2.recreated_outputs, vec![1]);
    assert_eq!(c2.last_monitor_remap, Some(vec![Some(1), None, Some(0)]));
}
