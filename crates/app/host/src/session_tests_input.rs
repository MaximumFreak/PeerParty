use super::session_tests::{InputTestGuard, multi_monitor_session};
use super::*;
use peerparty_shell_ui as shell_ui;

/// Compact Overlay `gather()` must not poll global `Esc` / hotkey state when
/// monitor-scoped input is active (Unix X11 capture or Windows local fallback), while
/// still honoring monitor-scoped `Esc` and `Shift+Tab` delivered through the queue.
#[test]
fn compact_overlay_gather_isolates_esc_and_hotkeys_when_global_poll_disabled() {
    let _guard = InputTestGuard::lock();
    let mut host = multi_monitor_session();

    #[cfg(unix)]
    {
        host.focus.set(1);
        host.overlay.panes[1].visible = true;
        host.update_capture();
        let _ = input::take();
        input::clear_keys();
        host.overlay.nav.shift = false;
        host.overlay.nav.esc_down.set(false);
        host.overlay.nav.close_keys_down.set_all(false);

        // Pressing Esc and Shift+Tab on Monitor 0 updates global KEYS_DOWN, but must
        // never dismiss Pane 1's Compact Overlay on Monitor 1.
        assert!(!input::push_key_on(0, 0x1B, true));
        assert!(!input::push_key_on(0, 0xA0, true));
        assert!(!input::push_key_on(0, VK_TAB, true));
        let pane_rect = Rect {
            left: 1920,
            top: 0,
            right: 2880,
            bottom: 1080,
        };
        let (nav, _, _) = host.gather(1, pane_rect);
        assert!(
            !nav.act.back,
            "Esc on Monitor 0 must not dismiss Monitor 1's Compact Overlay"
        );
        assert!(
            !nav.close,
            "Shift+Tab on Monitor 0 must not dismiss Monitor 1's Compact Overlay"
        );
        assert!(
            host.overlay.nav.esc_down.is_down()
                && host.overlay.nav.close_keys_down.as_array() == &[true; 4]
        );

        // Release Monitor 0 keys, then verify Monitor 1's own Esc and Shift+Tab still work.
        assert!(!input::push_key_on(0, 0x1B, false));
        assert!(!input::push_key_on(0, 0xA0, false));
        assert!(!input::push_key_on(0, VK_TAB, false));
        assert!(input::push_key_on(1, 0x1B, true));
        let (nav, _, _) = host.gather(1, pane_rect);
        assert!(
            nav.act.back,
            "monitor-scoped Esc on Monitor 1 still navigates back"
        );
        assert!(!nav.close);

        // Holding Alt on Monitor 0 must not block Monitor 1's Shift+Tab from closing Compact Overlay.
        assert!(!input::push_key_on(0, 0xA4, true));
        assert!(input::alt_down());
        assert!(input::push_key_on(1, 0xA0, true));
        assert!(input::push_key_on(1, VK_TAB, true));
        let (nav, _, _) = host.gather(1, pane_rect);
        assert!(
            nav.close,
            "monitor-scoped Shift+Tab on Monitor 1 still closes Compact Overlay even while Monitor 0 holds Alt"
        );
        assert!(!input::push_key_on(0, 0xA4, false));

        // Holding Alt on Monitor 1 itself still suppresses Shift+Tab close.
        assert!(input::push_key_on(1, 0xA4, true));
        assert!(input::push_key_on(1, VK_TAB, true));
        let (nav, _, _) = host.gather(1, pane_rect);
        assert!(
            !nav.close,
            "Monitor 1's own Alt still suppresses Shift+Tab close"
        );
        assert!(input::push_key_on(1, 0xA4, false));
    }

    #[cfg(windows)]
    {
        host.focus.set(0);
        host.overlay.panes[0].visible = true;
        host.input.routing.profiles.get_mut()[1].keyboard =
            peerparty_rt::launch_types::KbmDeviceBinding::Pinned(42);
        host.update_capture();
        let _ = input::take();
        assert_eq!(input::local_fallback_monitor(), Some(0));
        assert!(!input::allow_global_key_poll());
        host.overlay.nav.shift = false;
        host.overlay.nav.esc_down.set(false);
        host.overlay.nav.close_keys_down.set_all(false);

        let pane_rect = Rect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let (nav, _, _) = host.gather(0, pane_rect);
        assert!(!nav.act.back && !nav.close);
        assert!(
            host.overlay.nav.esc_down.is_down()
                && host.overlay.nav.close_keys_down.as_array() == &[true; 4]
        );

        // Monitor-scoped local fallback keys still dismiss the Compact Overlay.
        input::push_local_key(0x1B, true);
        let (nav, _, _) = host.gather(0, pane_rect);
        assert!(nav.act.back, "local-fallback Esc still navigates back");

        input::push_local_key(0x10, true);
        input::push_local_key(VK_TAB, true);
        let (nav, _, _) = host.gather(0, pane_rect);
        assert!(
            nav.close,
            "local-fallback Shift+Tab still closes Compact Overlay"
        );

        // Local-fallback Alt transitions flow through QUEUE and suppress Shift+F3 close until released.
        input::push_local_key(0x12, true);
        input::push_local_key(VK_F3, true);
        let (nav, _, _) = host.gather(0, pane_rect);
        assert!(!nav.close, "local-fallback Alt suppresses Shift+F3 close");
        input::release_local_state();
        input::push_local_key(VK_F3, true);
        let (nav, _, _) = host.gather(0, pane_rect);
        assert!(
            nav.close,
            "release_local_state clears tracked local-fallback Alt"
        );
    }
}

/// While `ShellUi` is active on Monitor 0, `collect_open_triggers()` must skip global
/// shared-keyboard hotkey polling (draining any pending hit and latching `keys_down`
/// high) so pressing `Shift+Tab` to close `ShellUi` never opens a spurious Compact
/// Overlay for `self.focus` on Monitor 1.
#[test]
fn collect_open_triggers_skips_global_kbm_while_shell_active() {
    let _guard = InputTestGuard::lock();
    let mut host = multi_monitor_session();
    host.focus.set(1);
    host.shell.ui.active = true;
    host.shell.monitor = Some(0);
    host.overlay.nav.keys_down.set_all(false);

    #[cfg(unix)]
    {
        input::capture(false);
        input::set_capture_monitor(None);
        input::clear_keys();
        input::watch_hotkeys(&[VK_TAB]);
        assert!(!input::push_key_on(0, 0xA0, true));
        assert!(!input::push_key_on(0, VK_TAB, true));
    }

    let opens = host.collect_open_triggers();
    assert!(
        opens.is_empty(),
        "global Shift+Tab while ShellUi is open must not open Pane 1's overlay"
    );
    assert_eq!(
        host.overlay.nav.keys_down.as_array(),
        &[true; 4],
        "global hotkey latches stay high while ShellUi is active"
    );
    assert_eq!(
        input::take_hotkey(),
        None,
        "pending global hotkey hit is drained while ShellUi is active"
    );
}

/// Live KB/M pinning, unpinning, profile edits, preset application, and cross-monitor
/// layout commits inside `ShellUi` immediately refresh input capture (arming/disarming
/// Windows `local_fallback_monitor` while preserving monitor-scoped capture on Unix).
#[test]
fn live_shell_kbm_and_layout_actions_refresh_capture() {
    use peerparty_input::stage::StageDevice;
    use peerparty_protocol::session::NormRect;
    use shell_ui::ShellAction;

    let _guard = InputTestGuard::lock();
    let mut host = multi_monitor_session();
    host.shell.ui.active = true;
    host.shell.monitor = Some(0);
    host.update_capture();

    #[cfg(windows)]
    assert_eq!(
        input::local_fallback_monitor(),
        None,
        "no pinned KB/M on Monitor 1 yet"
    );
    #[cfg(unix)]
    assert!(input::is_captured_on(0) && !input::is_captured_on(1));

    // 1. Live pin keyboard to Player 2 (Monitor 1) -> switches Windows to local fallback.
    let kb = StageDevice::Keyboard {
        key: 42,
        label: "KB 2".into(),
    };
    session_actions::apply_shell_actions(
        &mut host,
        vec![ShellAction::AssignInputDevice {
            target: 1,
            device: kb.clone(),
        }],
    );
    assert!(host.input.routing.profiles[1].has_pinned_kbm());
    #[cfg(windows)]
    assert_eq!(
        input::local_fallback_monitor(),
        Some(0),
        "pinning KB/M on Monitor 1 arms local fallback on Monitor 0"
    );
    #[cfg(unix)]
    assert!(input::is_captured_on(0) && !input::is_captured_on(1));

    // 2. Live unpin keyboard from Player 2 -> restores global hook capture on Windows.
    session_actions::apply_shell_actions(
        &mut host,
        vec![ShellAction::UnassignInputDevice {
            target: 1,
            device: kb,
        }],
    );
    assert!(!host.input.routing.profiles[1].has_pinned_kbm());
    #[cfg(windows)]
    assert_eq!(
        input::local_fallback_monitor(),
        None,
        "unpinning KB/M on Monitor 1 disarms local fallback"
    );

    // 3. Live profile edit pinning a mouse on Player 2 -> arms local fallback again.
    let mut pinned_mouse = InstanceInputs::auto();
    pinned_mouse.mouse = KbmDeviceBinding::Pinned(99);
    session_actions::apply_shell_actions(
        &mut host,
        vec![ShellAction::SetLiveProfile {
            target: 1,
            profile: pinned_mouse,
        }],
    );
    assert!(host.input.routing.profiles[1].has_pinned_kbm());
    #[cfg(windows)]
    assert_eq!(
        input::local_fallback_monitor(),
        Some(0),
        "SetLiveProfile with pinned mouse arms local fallback"
    );

    // 4. Applying an auto preset clears pinned KB/M -> disarms local fallback.
    session_actions::apply_shell_actions(
        &mut host,
        vec![ShellAction::ApplyLivePreset(vec![
            InstanceInputs::auto();
            3
        ])],
    );
    assert!(!host.input.routing.profiles[1].has_pinned_kbm());
    #[cfg(windows)]
    assert_eq!(
        input::local_fallback_monitor(),
        None,
        "ApplyLivePreset clearing pinned KB/M disarms local fallback"
    );

    // 5. Applying a preset with pinned KB/M on Monitor 1 arms local fallback, and
    // committing a layout that moves that pane onto shell_monitor (Monitor 0) disarms it.
    let mut pinned_kb = InstanceInputs::auto();
    pinned_kb.keyboard = KbmDeviceBinding::Pinned(77);
    session_actions::apply_shell_actions(
        &mut host,
        vec![ShellAction::ApplyLivePreset(vec![
            InstanceInputs::auto(),
            pinned_kb,
            InstanceInputs::auto(),
        ])],
    );
    #[cfg(windows)]
    assert_eq!(
        input::local_fallback_monitor(),
        Some(0),
        "ApplyLivePreset pinning KB/M on Monitor 1 arms local fallback"
    );

    let mut s0 = PaneSlot::new(NormRect {
        x: 0,
        y: 0,
        w: 5_000,
        h: 10_000,
    });
    s0.monitor = 0;
    let mut s1 = PaneSlot::new(NormRect {
        x: 5_000,
        y: 0,
        w: 5_000,
        h: 10_000,
    });
    s1.monitor = 0;
    let mut s2 = PaneSlot::new(NormRect::FULL);
    s2.monitor = 1;
    session_actions::apply_shell_actions(
        &mut host,
        vec![ShellAction::Studio(StudioAction::Commit(vec![s0, s1, s2]))],
    );
    #[cfg(windows)]
    assert_eq!(
        input::local_fallback_monitor(),
        None,
        "moving pinned-KB/M pane onto shell_monitor disarms local fallback"
    );
    #[cfg(unix)]
    assert!(input::is_captured_on(0) && !input::is_captured_on(1));
}

/// Pressing `Ctrl+Alt+E` (`open_layout_studio()`) while `ShellUi` is open routes
/// through `open_shell_on()` so cross-monitor focus switches to `Layout` and retargets
/// `active_monitor` + `stage_monitor`, while pressing it again for the same monitor
/// closes the shell cleanly.
#[test]
fn open_layout_studio_retargets_cross_monitor_and_toggles_same_monitor() {
    let _guard = InputTestGuard::lock();
    let mut host = multi_monitor_session();
    let slots = host.compositor.as_ref().unwrap().slots().to_vec();
    host.shell.ui.open(
        shell_ui::ShellTab::Players,
        shell_ui::ShellOpenArgs {
            slots,
            sync: StudioSync::Full,
            animations: false,
            screen_px: (1920, 1080),
            dpi_scale: 1.0,
            overlay_scale: 1.0,
            cursor_rel_px: None,
            initial_pad: 0,
            show_pointer: true,
        },
    );
    host.shell.monitor = Some(0);
    host.shell.ui.studio.active_monitor = 0;

    // 1. Shell open on Monitor 0 (Players tab), focus on Monitor 1 -> switches to Layout
    //    and retargets active_monitor + compositor stage_monitor to Monitor 1.
    host.focus.set(1);
    host.open_layout_studio();
    assert!(
        host.shell.ui.is_visible(),
        "shell stays open on tab switch + retarget"
    );
    assert_eq!(host.shell.ui.tab, shell_ui::ShellTab::Layout);
    assert_eq!(host.shell.ui.studio.active_monitor, 1);
    assert_eq!(host.compositor.as_ref().unwrap().stage_monitor(), Some(1));

    // 2. Shell already open on Layout viewing Monitor 0, focus on Monitor 1 -> retargets
    //    to Monitor 1 instead of closing.
    host.shell.ui.studio.active_monitor = 0;
    host.compositor
        .as_mut()
        .unwrap()
        .set_stage_monitor_on(0, None, &host.instances);
    host.open_layout_studio();
    assert!(
        host.shell.ui.is_visible(),
        "cross-monitor Ctrl+Alt+E on Layout must retarget, not close"
    );
    assert_eq!(host.shell.ui.studio.active_monitor, 1);
    assert_eq!(host.compositor.as_ref().unwrap().stage_monitor(), Some(1));

    // 3. Pressing again with focus on the already-targeted Monitor 1 -> toggles closed.
    host.open_layout_studio();
    assert!(
        !host.shell.ui.is_visible(),
        "same-monitor Ctrl+Alt+E on Layout closes shell"
    );
}

/// `sync_all_fps_caps()` paces each copy's fractional VSync divisor to its own hosting
/// monitor's refresh rate and updates immediately when a pane moves to a different Hz monitor.
#[test]
fn sync_all_fps_caps_paces_each_copy_to_its_hosting_monitor_hz() {
    let mut host = multi_monitor_session();
    let mons = host.compositor.as_ref().unwrap().monitors().to_vec();
    host.compositor.as_mut().unwrap().seed_monitor_names(&[
        MonitorInfo {
            bounds: mons[0],
            name: "eDP-1".into(),
            refresh_hz: 90,
            primary: true,
        },
        MonitorInfo {
            bounds: mons[1],
            name: "HDMI-A-1".into(),
            refresh_hz: 60,
            primary: false,
        },
    ]);
    let base_pid = std::process::id();
    for (i, inst) in host.instances.iter_mut().enumerate() {
        inst.pid = base_pid.wrapping_add(i as u32 + 100);
        inst.ring = peerparty_gfx::ring::RingBlock::create_file(&std::env::temp_dir(), inst.pid);
    }
    host.perf.sync_frames.set(true);
    host.perf
        .fps_cap
        .set(peerparty_rt::launch_types::FpsCap::Divisor(2));
    host.sync_all_fps_caps();

    let r0 = host.instances[0].ring.as_ref().expect("ring 0").clone();
    let r1 = host.instances[1].ring.as_ref().expect("ring 1").clone();
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        use peerparty_protocol::session::NormRect;

        assert_eq!(
            r0.header().pace_us(),
            1_000_000 * 2 / 90,
            "Pane 0 on 90 Hz Deck"
        );
        assert_eq!(
            r1.header().pace_us(),
            1_000_000 * 2 / 60,
            "Pane 1 on 60 Hz TV"
        );

        // Move Pane 0 onto Monitor 1 (60 Hz) and re-sync -> pace_us updates to 60 Hz.
        let mut s0 = PaneSlot::new(NormRect {
            x: 0,
            y: 0,
            w: 5_000,
            h: 10_000,
        });
        s0.monitor = 1;
        let mut s1 = PaneSlot::new(NormRect {
            x: 5_000,
            y: 0,
            w: 5_000,
            h: 10_000,
        });
        s1.monitor = 1;
        let mut s2 = PaneSlot::new(NormRect::FULL);
        s2.monitor = 0;
        host.compositor
            .as_mut()
            .unwrap()
            .set_layout(LayoutPreset::Slots(vec![s0, s1, s2]));
        host.sync_all_fps_caps();
        assert_eq!(
            r0.header().pace_us(),
            1_000_000 * 2 / 60,
            "Pane 0 moved to 60 Hz TV"
        );

        // Full VSync (`Display`) paces each copy to its hosting monitor's refresh rate,
        // while VSync Off clears `pace_us` to uncapped (0).
        host.perf
            .fps_cap
            .set(peerparty_rt::launch_types::FpsCap::Display);
        host.perf.sync_frames.set(true);
        host.sync_all_fps_caps();
        assert_eq!(
            r0.header().pace_us(),
            1_000_000 / 60,
            "Full VSync paces Pane 0 on 60 Hz TV"
        );
        assert_eq!(
            r1.header().pace_us(),
            1_000_000 / 60,
            "Full VSync paces Pane 1 on 60 Hz TV"
        );

        host.perf.sync_frames.set(false);
        host.sync_all_fps_caps();
        assert_eq!(r0.header().pace_us(), 0, "VSync Off leaves Pane 0 uncapped");
        assert_eq!(r1.header().pace_us(), 0, "VSync Off leaves Pane 1 uncapped");
    }
    #[cfg(any(windows, target_os = "linux"))]
    {
        assert_eq!(r0.header().sync_divisor(), 2);
        assert_eq!(r1.header().sync_divisor(), 2);
        assert_eq!(r0.header().pace_us(), 0);
        assert_eq!(r1.header().pace_us(), 0);
    }
}

#[test]
fn overlay_hint_toast_fires_once_per_monitor_and_respects_prefs() {
    let mut host = multi_monitor_session();
    // Toast pref off: does not fire or consume the one-shot flag.
    host.prefs.get_mut().ui.toasts = false;
    host.maybe_show_overlay_hint_toast();
    assert!(!host.overlay.hint_shown);
    assert!(host.overlay.panes[0].overlay.toast_list().is_empty());

    // Multi-monitor (Pane 0 on M0, Panes 1 & 2 on M1): fires once on Pane 0 and once on
    // Pane 1, without duplicating onto sibling Pane 2 on the same monitor.
    host.prefs.get_mut().ui.toasts = true;
    host.maybe_show_overlay_hint_toast();
    assert!(host.overlay.hint_shown);
    assert_eq!(host.overlay.panes[0].overlay.toast_list().len(), 1);
    assert_eq!(host.overlay.panes[1].overlay.toast_list().len(), 1);
    assert!(host.overlay.panes[2].overlay.toast_list().is_empty());

    // Calling again is a no-op (one-shot per session).
    host.maybe_show_overlay_hint_toast();
    assert_eq!(host.overlay.panes[0].overlay.toast_list().len(), 1);
    assert_eq!(host.overlay.panes[1].overlay.toast_list().len(), 1);
}
