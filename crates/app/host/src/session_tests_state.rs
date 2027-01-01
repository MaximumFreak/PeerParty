use super::session_tests::{multi_monitor_session, session};
use super::*;
use peerparty_protocol::Json;
use peerparty_shell_ui as shell_ui;

#[test]
fn tick_wait_relaxes_idle_event_driven_compositor_and_clamps_active_timers() {
    let mut host = multi_monitor_session();
    host.prefs.get_mut().perf_hud = "off".into();
    let now = Instant::now();

    // Baseline idle compositor wait: 16 ms when XInput polling is active (Windows),
    // relaxed to 66 ms on event-driven Unix/Linux.
    if host.input.hub.uses_xinput_polling() {
        assert_eq!(
            session_loop::pacing::tick_wait_at(&host, false, now, true),
            16
        );
    } else {
        assert_eq!(
            session_loop::pacing::tick_wait_at(&host, false, now, true),
            66
        );
    }

    // Open overlay always keeps 60 Hz (16 ms).
    assert_eq!(
        session_loop::pacing::tick_wait_at(&host, true, now, true),
        16
    );

    // Active chord hold clamps the idle deadline accurately.
    let chord_hold = if is_couch_session() {
        COUCH_CHORD_HOLD
    } else {
        CHORD_HOLD
    };
    host.overlay.panes[0].nav.chord = ChordState::Holding {
        since: now - (chord_hold - Duration::from_millis(20)),
    };
    let d = session_loop::pacing::idle_compositor_deadline(
        &host.overlay,
        &host.lifecycle,
        &host.perf,
        &host.prefs,
        now,
    )
    .expect("chord hold deadline");
    assert_eq!(d.saturating_duration_since(now), Duration::from_millis(20));
    if !host.input.hub.uses_xinput_polling() {
        assert_eq!(
            session_loop::pacing::tick_wait_at(&host, false, now, true),
            20
        );
    }
    host.overlay.panes[0].nav.chord = ChordState::Idle;

    // Close escalation timers (`CLOSE_WAIT` / `FORCE_CLOSE_WAIT`) clamp the idle wait.
    host.lifecycle.close.set(ClosePhase::Waiting {
        since: now - (CLOSE_WAIT - Duration::from_millis(15)),
    });
    assert_eq!(
        session_loop::pacing::idle_compositor_deadline(
            &host.overlay,
            &host.lifecycle,
            &host.perf,
            &host.prefs,
            now
        )
        .expect("close wait deadline")
        .saturating_duration_since(now),
        Duration::from_millis(15)
    );
    if !host.input.hub.uses_xinput_polling() {
        assert_eq!(
            session_loop::pacing::tick_wait_at(&host, false, now, true),
            15
        );
    }
    host.lifecycle.close.set(ClosePhase::Escalated {
        at: now - (FORCE_CLOSE_WAIT - Duration::from_millis(10)),
    });
    assert_eq!(
        session_loop::pacing::idle_compositor_deadline(
            &host.overlay,
            &host.lifecycle,
            &host.perf,
            &host.prefs,
            now
        )
        .expect("force close deadline")
        .saturating_duration_since(now),
        Duration::from_millis(10)
    );
    if !host.input.hub.uses_xinput_polling() {
        assert_eq!(
            session_loop::pacing::tick_wait_at(&host, false, now, true),
            10
        );
    }
    host.lifecycle.close.set(ClosePhase::Idle);

    // Active stagger spawn settle deadline clamps the idle wait.
    host.lifecycle.stagger.pending_spawns.push_back(3);
    host.lifecycle.stagger.spawner = Some(Box::new(|_, _, _, _| {
        Err(crate::session_launch::SessionSpawnError("stub".into()))
    }));
    host.lifecycle.stagger.mode = StaggerMode::Smart;
    host.lifecycle.stagger.ready_at =
        Some(now - (SMART_STAGGER_WINDOW_SETTLE - Duration::from_millis(25)));
    assert_eq!(
        session_loop::pacing::idle_compositor_deadline(
            &host.overlay,
            &host.lifecycle,
            &host.perf,
            &host.prefs,
            now
        )
        .expect("stagger settle deadline")
        .saturating_duration_since(now),
        Duration::from_millis(25)
    );
    if !host.input.hub.uses_xinput_polling() {
        assert_eq!(
            session_loop::pacing::tick_wait_at(&host, false, now, true),
            25
        );
    }
    host.lifecycle.stagger.pending_spawns.clear();
    host.lifecycle.stagger.spawner = None;
    host.lifecycle.stagger.ready_at = None;

    // Active perf HUD (never sampled yet) clamps to `now` (1 ms floor).
    host.prefs.get_mut().perf_hud = "minimal".into();
    assert_eq!(
        session_loop::pacing::idle_compositor_deadline(
            &host.overlay,
            &host.lifecycle,
            &host.perf,
            &host.prefs,
            now
        ),
        Some(now)
    );
    if !host.input.hub.uses_xinput_polling() {
        assert_eq!(
            session_loop::pacing::tick_wait_at(&host, false, now, true),
            1
        );
    }
    host.prefs.get_mut().perf_hud = "off".into();

    // Active toasts always keep 60 Hz (16 ms).
    host.overlay.panes[0].overlay.toast("Toast", "Detail");
    assert_eq!(
        session_loop::pacing::tick_wait_at(&host, false, now, true),
        16
    );
}

#[test]
fn shell_view_gen_bumps_on_host_state_changes() {
    let mut host = multi_monitor_session();
    let g0 = host.view_gen();
    host.message(
        0,
        HookMsg::State(Json::parse(r#"{"t":"state","me":"Alice","pid":1234}"#).expect("json")),
    );
    let g1 = host.view_gen();
    assert_ne!(g1, g0, "HookMsg::State must change view_gen");

    host.message(
        0,
        HookMsg::Viewport {
            width: 1920,
            height: 1080,
            hwnd: 0x1234,
            api: "d3d11".into(),
        },
    );
    let g2 = host.view_gen();
    assert_ne!(g2, g1, "HookMsg::Viewport must change view_gen");

    host.message(
        0,
        HookMsg::Surface(peerparty_protocol::SurfaceMsg {
            pid: 0,
            generation: 1,
            textures: vec![1],
            content: 2,
            release: 3,
            width: 1920,
            height: 1080,
            format: 90,
            api: "d3d11".into(),
            color_space: 0,
            pixels: None,
            stride: 0,
        }),
    );
    let g3 = host.view_gen();
    assert_ne!(g3, g2, "HookMsg::Surface must change view_gen");

    host.message(0, HookMsg::SurfaceCleared);
    let g4 = host.view_gen();
    assert_ne!(g4, g3, "HookMsg::SurfaceCleared must change view_gen");

    host.set_focus_inner(1, false);
    let g5 = host.view_gen();
    assert_ne!(g5, g4, "focus change must change view_gen");

    host.set_inputs(vec![
        SlotInput::KeyboardMouse,
        SlotInput::Controller,
        SlotInput::Controller,
    ]);
    let g6 = host.view_gen();
    assert_ne!(g6, g5, "input/seat change must change view_gen");

    host.perf.auto_fps_cap.set(Some(40));
    let g7 = host.view_gen();
    assert_ne!(g7, g6, "setting auto_fps_cap must change view_gen");
    host.clear_auto_fps_cap("test");
    let g8 = host.view_gen();
    assert_ne!(g8, g7, "clearing auto_fps_cap must change view_gen");

    host.prefs.get_mut().perf_hud = "minimal".into();
    let g9 = host.view_gen();
    assert_ne!(g9, g8, "prefs mutation must change view_gen");

    host.perf.priority_boost.set(true);
    let g10 = host.view_gen();
    assert_ne!(g10, g9, "priority_boost change must change view_gen");

    host.lifecycle.close.set(ClosePhase::Waiting {
        since: Instant::now(),
    });
    let g11 = host.view_gen();
    assert_ne!(g11, g10, "close phase change must change view_gen");

    host.instances[2].mark_gone();
    let g12 = host.view_gen();
    assert_ne!(g12, g11, "instance exit must change view_gen");

    let _ = host.audio.get_mut().toggle_slot(0, 0);
    let g13 = host.view_gen();
    assert_ne!(g13, g12, "audio mutation must change view_gen");
}

#[test]
fn shell_view_gen_no_bump_on_reads_or_noop_writes() {
    let mut host = multi_monitor_session();
    let state_json = r#"{"t":"state","me":"Alice","pid":1234}"#;
    host.message(0, HookMsg::State(Json::parse(state_json).expect("json")));
    host.set_focus_inner(1, false);

    let baseline = host.view_gen();

    // Read-only queries and Deref reads must never bump view_gen.
    let _ = host.view_gen();
    let _ = session_shell_frame::build_studio_info(&host);
    let _ = host.studio_sync();
    let _ = host.effective_fps_cap_for(0);
    let _ = host.diag_context();
    let _ = (
        *host.focus,
        host.prefs.perf_hud.as_str(),
        *host.lifecycle.close,
        host.audio.is_slot_muted(0, 0),
        *host.input.routing.kbm_off,
        host.input.routing.inputs.len(),
        *host.perf.sync_frames,
        *host.lifecycle.stagger.total_count,
        host.instances[0].is_gone(),
        host.instances[0].viewport.is_some(),
        host.instances[0].surface.is_some(),
    );
    assert_eq!(
        host.view_gen(),
        baseline,
        "read-only access must not bump view_gen"
    );

    // No-op writes must not bump view_gen (preserving idle-tick zero-clone fast path).
    host.message(0, HookMsg::State(Json::parse(state_json).expect("json")));
    host.message(0, HookMsg::SurfaceCleared);
    host.message(
        0,
        HookMsg::Note(peerparty_protocol::Notice {
            code: peerparty_protocol::NoticeCode::NobodyToInvite,
            name: None,
            count: None,
            reason: None,
            fallback_title: None,
            fallback_detail: None,
        }),
    );
    host.set_focus_inner(1, false);
    host.input
        .rebuild_seat_map(*host.lifecycle.stagger.total_count, host.instances.len());
    host.clear_auto_fps_cap("already-none");
    assert!(!host.focus.set(1));
    assert!(!host.perf.priority_boost.set(*host.perf.priority_boost));
    assert!(!host.prefs.edit_if(|_| false));
    assert!(host.instances[0].surface.take().is_none());
    assert_eq!(
        host.view_gen(),
        baseline,
        "no-op writes must not bump view_gen"
    );
}

#[test]
fn overlay_controller_tracks_open_panes_system_overlays_latches_and_notices() {
    let mut ctrl = OverlayController::new(2, "TestTitle");
    assert_eq!(ctrl.panes.len(), 2);
    assert!(!ctrl.any_open());
    assert!(!ctrl.is_open(0));
    assert!(!ctrl.is_open(5));
    assert!(!ctrl.any_system_overlay());

    ctrl.panes[1].visible = true;
    assert!(ctrl.any_open());
    assert!(!ctrl.is_open(0));
    assert!(ctrl.is_open(1));

    ctrl.under_gamebar = true;
    assert!(ctrl.any_system_overlay());
    ctrl.under_gamebar = false;
    ctrl.under_steam_overlay = true;
    assert!(ctrl.any_system_overlay());
    ctrl.under_steam_overlay = false;
    assert!(!ctrl.any_system_overlay());

    ctrl.panes[0].render.dirty = false;
    ctrl.panes[1].render.dirty = false;
    ctrl.redraw_all();
    assert!(ctrl.panes[0].render.dirty && ctrl.panes[1].render.dirty);

    ctrl.nav.keys_down.set_all(false);
    ctrl.latch_open_keys();
    assert_eq!(ctrl.nav.keys_down.as_array(), &[true; 4]);

    ctrl.nav.esc_down.set(false);
    ctrl.nav.close_keys_down.set_all(false);
    ctrl.latch_dismiss_keys();
    assert!(ctrl.nav.esc_down.is_down());
    assert_eq!(ctrl.nav.close_keys_down.as_array(), &[true; 4]);

    let now = Instant::now();
    ctrl.panes[0].render.dirty = false;
    ctrl.panes[0].overlay.notice = Some(("future".into(), now + Duration::from_secs(5)));
    assert!(!ctrl.expire_notice(0, now));
    assert!(ctrl.panes[0].overlay.notice.is_some());
    assert!(!ctrl.panes[0].render.dirty);

    ctrl.panes[0].overlay.notice = Some(("expired".into(), now));
    assert!(ctrl.expire_notice(0, now));
    assert!(ctrl.panes[0].overlay.notice.is_none());
    assert!(ctrl.panes[0].render.dirty);
    assert!(!ctrl.expire_notice(99, now));
}

#[test]
fn prefs_state_deref_and_revision_tracking() {
    let mut host = session(1);
    let rev0 = host.prefs.view_rev();
    let gen0 = host.view_gen();
    let initial_toasts = host.prefs.ui.toasts;
    assert_eq!(host.prefs.view_rev(), rev0);

    // No-op edit does not bump rev.
    assert!(!host.prefs.edit_if(|_| false));
    assert_eq!(host.prefs.view_rev(), rev0);

    // Mutating edit bumps both PrefsState::view_rev and SessionHost::view_gen.
    assert!(host.prefs.edit_if(|p| {
        p.ui.toasts = !initial_toasts;
        true
    }));
    assert_eq!(host.prefs.ui.toasts, !initial_toasts);
    assert_ne!(host.prefs.view_rev(), rev0);
    assert_ne!(host.view_gen(), gen0);
}

#[test]
fn platform_boundary_monitor_remap_swaps_studio_and_recreated_overlays() {
    let mut host = multi_monitor_session();
    host.shell.studio.active = true;
    host.shell.studio.active_monitor = 0;
    host.set_monitor_overlay_owner(0, Some(OverlayOwner::Pane(0)));
    host.set_monitor_overlay_owner(1, Some(OverlayOwner::Pane(2)));

    // Swap monitor 0 <-> monitor 1: Layout Studio active_monitor and overlay owners follow.
    let remap = [Some(1), Some(0)];
    let (shell_gone, studio_changed) = host.apply_monitor_remap(Some(&remap), 2);
    assert!(!shell_gone);
    assert!(
        studio_changed,
        "swapping monitors must move active studio monitor"
    );
    assert_eq!(host.shell.studio.active_monitor, 1);
    assert_eq!(
        host.shell.monitor_overlay_owner.first().copied().flatten(),
        Some(OverlayOwner::Pane(2))
    );
    assert_eq!(
        host.shell.monitor_overlay_owner.get(1).copied().flatten(),
        Some(OverlayOwner::Pane(0))
    );

    // Recreating monitor 1 clears its overlay owner and dirties the active Layout Studio.
    host.shell.studio.dirty = false;
    host.overlay.panes[2].visible = true;
    host.overlay.panes[2].render.dirty = false;
    host.reset_recreated_monitor_overlays(&[1], 2);
    assert_eq!(
        host.shell.monitor_overlay_owner.get(1).copied().flatten(),
        None
    );
    assert!(host.shell.studio.dirty);
    assert!(host.overlay.panes[2].render.dirty);
}

#[test]
fn platform_boundary_focus_and_overlay_handoff_reconciles_without_os_windows() {
    let mut host = multi_monitor_session();
    assert_eq!(*host.focus, 0);
    host.set_focus_inner(2, false);
    assert_eq!(*host.focus, 2);

    // Pane 0 is on monitor 0; panes 1 and 2 share monitor 1.
    host.overlay.panes[0].visible = true;
    host.overlay.panes[1].visible = true;
    host.overlay.panes[2].visible = true;
    host.reconcile_pane_overlay_monitors();

    // Monitor 0 keeps pane 0; monitor 1 keeps the focused pane (2) and hides sibling pane 1.
    assert!(host.overlay.panes[0].visible);
    assert!(!host.overlay.panes[1].visible);
    assert!(host.overlay.panes[2].visible);

    // Activating Layout Studio on monitor 1 hides pane 2's overlay while leaving monitor 0 intact.
    host.shell.studio.active = true;
    host.shell.studio.active_monitor = 1;
    host.reconcile_pane_overlay_monitors();
    assert!(host.overlay.panes[0].visible);
    assert!(!host.overlay.panes[2].visible);
}

#[test]
fn platform_boundary_shell_zoom_out_clears_shell_state_and_overlay_owner() {
    let mut host = multi_monitor_session();
    let slots = host.compositor.as_ref().unwrap().slots().to_vec();
    host.shell.monitor = Some(0);
    host.shell.last_gpu_mon = Some(0);
    host.shell.unfocused = true;
    host.set_monitor_overlay_owner(0, Some(OverlayOwner::Shell));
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
            show_pointer: false,
        },
    );
    assert!(host.shell.ui.is_visible());

    session_shell::finish_shell_close(&mut host, "unit-test");
    assert!(!host.shell.ui.is_visible());
    assert_eq!(host.shell.monitor, None);
    assert_eq!(host.shell.last_gpu_mon, None);
    assert!(!host.shell.unfocused);
    assert_eq!(
        host.shell.monitor_overlay_owner.first().copied().flatten(),
        None
    );
}

#[test]
fn platform_boundary_close_phase_transitions_via_shell_action() {
    let mut host = multi_monitor_session();
    assert!(matches!(*host.lifecycle.close, ClosePhase::Idle));
    assert!(!host.lifecycle.close.is_closing());

    // First CloseSession moves Idle -> Waiting.
    session_actions::apply_shell_actions(&mut host, vec![shell_ui::ShellAction::CloseSession]);
    assert!(matches!(*host.lifecycle.close, ClosePhase::Waiting { .. }));
    assert!(host.lifecycle.close.is_closing());

    // Second CloseSession escalates Waiting -> Escalated.
    session_actions::apply_shell_actions(&mut host, vec![shell_ui::ShellAction::CloseSession]);
    assert!(matches!(
        *host.lifecycle.close,
        ClosePhase::Escalated { .. }
    ));
    assert!(host.lifecycle.close.is_closing());

    // Platform-neutral HUD shell actions dispatch cleanly on every OS.
    session_actions::apply_shell_actions(
        &mut host,
        vec![
            shell_ui::ShellAction::SetPerfHudMode(perf::PerfHudMode::Minimal),
            shell_ui::ShellAction::SetPerfHudGraph(true),
        ],
    );
    assert_eq!(host.prefs.perf_hud, "minimal");
    assert!(host.prefs.ui.perf_hud_graph);
}

#[test]
fn handle_state_resets_sent_hotkeys_on_first_state_and_pid_handoff() {
    let mut host = multi_monitor_session();
    host.overlay.panes[0].sent_hotkeys = Some(vec![0x09]);
    let initial_pid = std::process::id();

    // First state from a newly-connected hook must clear cached hotkeys so the
    // live pipe receives HostMsg::Hotkeys on the next tick.
    host.message(
        0,
        HookMsg::State(
            Json::parse(&format!(
                r#"{{"t":"state","me":"Alice","pid":{initial_pid}}}"#
            ))
            .expect("json"),
        ),
    );
    assert!(
        host.overlay.panes[0].sent_hotkeys.is_none(),
        "first_state must clear pre-connect sent_hotkeys cache"
    );

    // Steady-state updates from the same PID keep the cached hotkeys intact.
    host.overlay.panes[0].sent_hotkeys = Some(vec![0x09]);
    host.message(
        0,
        HookMsg::State(
            Json::parse(&format!(
                r#"{{"t":"state","me":"Alice","pid":{initial_pid}}}"#
            ))
            .expect("json"),
        ),
    );
    assert_eq!(
        host.overlay.panes[0].sent_hotkeys.as_deref(),
        Some(&[0x09][..])
    );

    // On Unix, a foreign PID outside the process tree/PGID must be rejected.
    #[cfg(unix)]
    {
        host.message(
            0,
            HookMsg::State(
                Json::parse(r#"{"t":"state","me":"Alice","pid":2147483643}"#).expect("json"),
            ),
        );
        assert_eq!(
            host.instances[0].pid, initial_pid,
            "foreign PID must not overwrite instance pid on Unix"
        );
        assert_eq!(
            host.overlay.panes[0].sent_hotkeys.as_deref(),
            Some(&[0x09][..]),
            "rejected foreign PID must keep cached hotkeys"
        );
    }

    // A bootstrapper -> child game PID handoff must clear cached hotkeys for the new process.
    #[cfg(unix)]
    let (handoff_pid, _child_guard) = {
        struct KillOnDrop(std::process::Child);
        impl Drop for KillOnDrop {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let child = std::process::Command::new("sleep")
            .arg("5")
            .spawn()
            .expect("spawn child process");
        (child.id(), KillOnDrop(child))
    };
    #[cfg(windows)]
    let handoff_pid = 2002u32;

    host.message(
        0,
        HookMsg::State(
            Json::parse(&format!(
                r#"{{"t":"state","me":"Alice","pid":{handoff_pid}}}"#
            ))
            .expect("json"),
        ),
    );
    assert_eq!(host.instances[0].pid, handoff_pid);
    assert!(
        host.overlay.panes[0].sent_hotkeys.is_none(),
        "PID handoff must clear sent_hotkeys cache for the new process"
    );
}

#[test]
fn apply_live_profile_resizes_short_inputs_vec_without_panicking() {
    let mut host = multi_monitor_session();
    host.input.routing.inputs.set(vec![SlotInput::Auto]);
    let profile = SlotInput::KeyboardMouse.to_profile();
    host.input.routing.apply_live_profile(
        2,
        profile.clone(),
        3,
        &host.instances,
        &mut host.input.hub,
        &mut host.input.pads,
    );
    assert_eq!(host.input.routing.inputs.len(), 3);
    assert_eq!(host.input.routing.inputs[1], SlotInput::Auto);
    assert_eq!(host.input.routing.inputs[2], profile.into_slot_input());
}

#[test]
fn switch_game_defers_spawn_until_session_finish_in_non_unified_mode() {
    let mut host = multi_monitor_session();
    peerparty_rt::shell_state::set_unified_shell_mode(false);
    let args = vec!["--split-screen".into(), "next.exe".into()];
    session_actions::apply_shell_actions(
        &mut host,
        vec![shell_ui::ShellAction::SwitchGame(
            shell_ui::SwitchGameRequest {
                key: "next".into(),
                name: "Next".into(),
                args: args.clone(),
                split_players: 2,
                solo_slot: None,
            },
        )],
    );
    assert_eq!(host.lifecycle.pending_switch_args.as_ref(), Some(&args));
    assert!(matches!(*host.lifecycle.close, ClosePhase::Waiting { .. }));
}

#[test]
fn close_session_cancels_pending_switch_game_args() {
    let mut host = multi_monitor_session();
    peerparty_rt::shell_state::set_unified_shell_mode(false);
    session_actions::apply_shell_actions(
        &mut host,
        vec![shell_ui::ShellAction::SwitchGame(
            shell_ui::SwitchGameRequest {
                key: "next".into(),
                name: "Next".into(),
                args: vec!["--split-screen".into(), "next.exe".into()],
                split_players: 2,
                solo_slot: None,
            },
        )],
    );
    assert!(host.lifecycle.pending_switch_args.is_some());

    session_actions::apply_shell_actions(&mut host, vec![shell_ui::ShellAction::CloseSession]);
    assert!(host.lifecycle.pending_switch_args.is_none());
}
