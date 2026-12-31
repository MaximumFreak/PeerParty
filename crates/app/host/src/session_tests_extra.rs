use super::session_tests::{multi_monitor_session, session};
use super::*;
use peerparty_protocol::{Json, SurfaceMsg};

#[test]
fn handle_message_updates_cursor_flags_and_ignores_log() {
    let mut host = session(2);
    host.message(0, HookMsg::CursorLock { on: true });
    host.message(0, HookMsg::CursorHide { hidden: true });
    host.message(0, HookMsg::CursorShape { handle: 0xABCD });
    host.message(0, HookMsg::Log("diagnostic line".into()));

    assert!(host.instances[0].cursor_locked);
    assert!(host.instances[0].cursor_hidden);
    assert_eq!(host.instances[0].cursor_shape, Some(0xABCD));
    assert!(!host.instances[1].cursor_locked);
    assert!(!host.instances[1].cursor_hidden);
    assert_eq!(host.instances[1].cursor_shape, None);
}

#[test]
fn handle_message_open_and_close_return_targeted_ipc_effects() {
    let mut host = session(2);
    let open_fx = session_ipc::handle_message(
        1,
        HookMsg::Open {
            page: "friends".into(),
            peer: Some("peer-42".into()),
        },
        session_ipc::IpcMessageCtx {
            focus: *host.focus,
            instances: &mut host.instances,
            overlay: &mut host.overlay,
            compositor: &mut host.compositor,
            audio: &mut host.audio,
            firewall: &mut host.firewall,
            prefs: &host.prefs,
        },
    );
    let req = open_fx.open_request.expect("open_request");
    assert_eq!(req.pane, 1);
    assert_eq!(req.page, "friends");
    assert_eq!(req.peer.as_deref(), Some("peer-42"));
    assert_eq!(open_fx.hide_pane, None);

    let close_fx = session_ipc::handle_message(
        0,
        HookMsg::Close,
        session_ipc::IpcMessageCtx {
            focus: *host.focus,
            instances: &mut host.instances,
            overlay: &mut host.overlay,
            compositor: &mut host.compositor,
            audio: &mut host.audio,
            firewall: &mut host.firewall,
            prefs: &host.prefs,
        },
    );
    assert_eq!(close_fx.hide_pane, Some(0));
    assert!(close_fx.open_request.is_none());
}

#[test]
fn handle_message_local_saves_marks_only_target_pane_dirty() {
    let mut host = session(2);
    host.overlay.panes[0].render.dirty = false;
    host.overlay.panes[1].render.dirty = false;

    host.message(
        1,
        HookMsg::LocalSaves {
            service: "Cloud".into(),
            path: "saves/cloud".into(),
        },
    );
    assert!(!host.overlay.panes[0].render.dirty);
    assert!(host.overlay.panes[1].render.dirty);
    assert!(!host.overlay.panes[0].overlay.has_toasts());
    assert!(host.overlay.panes[1].overlay.has_toasts());
}

#[test]
fn handle_message_viewport_deduplicates_identical_reports() {
    let mut host = session(1);
    let vp = HookMsg::Viewport {
        width: 1280,
        height: 720,
        hwnd: 0x55,
        api: "vulkan".into(),
    };
    let fx1 = session_ipc::handle_message(
        0,
        vp.clone(),
        session_ipc::IpcMessageCtx {
            focus: *host.focus,
            instances: &mut host.instances,
            overlay: &mut host.overlay,
            compositor: &mut host.compositor,
            audio: &mut host.audio,
            firewall: &mut host.firewall,
            prefs: &host.prefs,
        },
    );
    assert!(fx1.panes_stale);

    host.overlay.panes[0].render.dirty = false;
    let fx2 = session_ipc::handle_message(
        0,
        vp,
        session_ipc::IpcMessageCtx {
            focus: *host.focus,
            instances: &mut host.instances,
            overlay: &mut host.overlay,
            compositor: &mut host.compositor,
            audio: &mut host.audio,
            firewall: &mut host.firewall,
            prefs: &host.prefs,
        },
    );
    assert!(!fx2.panes_stale);
    assert!(!host.overlay.panes[0].render.dirty);

    let fx3 = session_ipc::handle_message(
        0,
        HookMsg::Viewport {
            width: 1920,
            height: 1080,
            hwnd: 0x55,
            api: "vulkan".into(),
        },
        session_ipc::IpcMessageCtx {
            focus: *host.focus,
            instances: &mut host.instances,
            overlay: &mut host.overlay,
            compositor: &mut host.compositor,
            audio: &mut host.audio,
            firewall: &mut host.firewall,
            prefs: &host.prefs,
        },
    );
    assert!(fx3.panes_stale);
    assert!(host.overlay.panes[0].render.dirty);
}

#[test]
fn handle_message_surface_and_cleared_work_without_compositor() {
    let mut host = session(1);
    host.message(
        0,
        HookMsg::Surface(SurfaceMsg {
            pid: 0,
            generation: 3,
            textures: vec![1, 2],
            content: 3,
            release: 4,
            width: 800,
            height: 600,
            format: 28,
            api: "vulkan".into(),
            color_space: 0,
            pixels: None,
            stride: 0,
        }),
    );
    assert_eq!(
        *host.instances[0].surface,
        Some(Surface {
            generation: 3,
            width: 800,
            height: 600,
            format: 28,
            api: "vulkan".into(),
        })
    );
    host.message(0, HookMsg::SurfaceCleared);
    assert_eq!(*host.instances[0].surface, None);
}

#[test]
fn handle_state_marks_other_local_copy_this_pc_both_directions() {
    let mut host = multi_monitor_session();
    host.message(
        0,
        HookMsg::State(
            Json::parse(r#"{"t":"state","me":{"name":"A","id":"id-a"},"peers":[]}"#).unwrap(),
        ),
    );
    host.message(
        1,
        HookMsg::State(
            Json::parse(
                r#"{"t":"state","me":{"name":"B","id":"id-b"},"peers":[{"id":"id-a","name":"A","this_pc":false}]}"#,
            )
            .unwrap(),
        ),
    );
    assert!(host.instances[1].state.peers[0].this_pc);
    assert!(host.overlay.panes[1].overlay.state.peers[0].this_pc);

    // Reverse direction: copy 0 later sees copy 1's id as a peer.
    host.message(
        0,
        HookMsg::State(
            Json::parse(
                r#"{"t":"state","me":{"name":"A","id":"id-a"},"peers":[{"id":"id-b","name":"B","this_pc":false}]}"#,
            )
            .unwrap(),
        ),
    );
    assert!(host.instances[0].state.peers[0].this_pc);
}

#[test]
fn handle_state_toasts_other_version_once_while_hidden() {
    let mut host = session(1);
    host.message(
        0,
        HookMsg::State(Json::parse(r#"{"t":"state","me":"A","lan_other_version":2}"#).unwrap()),
    );
    assert_eq!(host.instances[0].other_version, 2);
    assert_eq!(host.overlay.panes[0].overlay.toasts.len(), 1);

    // Repeating same other_version does not duplicate toast.
    host.message(
        0,
        HookMsg::State(Json::parse(r#"{"t":"state","me":"A","lan_other_version":2}"#).unwrap()),
    );
    assert_eq!(host.overlay.panes[0].overlay.toasts.len(), 1);

    host.message(
        0,
        HookMsg::State(Json::parse(r#"{"t":"state","me":"A","lan_other_version":0}"#).unwrap()),
    );
    assert_eq!(host.instances[0].other_version, 0);
}

#[test]
fn handle_state_toasts_new_invite_only_after_first_state() {
    let mut host = session(1);
    host.prefs.get_mut().ui.toasts = true;
    host.message(
        0,
        HookMsg::State(
            Json::parse(
                r#"{"t":"state","me":"A","pending":[{"id":1,"name":"Existing","kind":"lobby"}]}"#,
            )
            .unwrap(),
        ),
    );
    assert_eq!(host.overlay.panes[0].overlay.toasts.len(), 0);

    host.message(
        0,
        HookMsg::State(
            Json::parse(
                r#"{"t":"state","me":"A","pending":[{"id":1,"name":"Existing","kind":"lobby"},{"id":2,"name":"Newcomer","kind":"lobby"}]}"#,
            )
            .unwrap(),
        ),
    );
    assert_eq!(host.overlay.panes[0].overlay.toasts.len(), 1);
}

#[test]
fn compositor_standard_layouts_stay_in_bounds_and_non_overlapping() {
    let bounds = MonitorBounds {
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
        dpi: 96,
    };
    let check = |preset: LayoutPreset, count: usize| {
        let c = CompositorWindow::new(preset, bounds, count);
        let panes = c.panes();
        assert_eq!(panes.len(), count);
        for (i, a) in panes.iter().enumerate() {
            assert!(a.width > 0 && a.height > 0);
            assert!(a.x >= 0 && a.y >= 0);
            assert!(a.x + a.width as i32 <= bounds.width as i32);
            assert!(a.y + a.height as i32 <= bounds.height as i32);
            for b in panes.iter().skip(i + 1) {
                let overlap_x = a.x < b.x + b.width as i32 && b.x < a.x + a.width as i32;
                let overlap_y = a.y < b.y + b.height as i32 && b.y < a.y + a.height as i32;
                assert!(
                    !(overlap_x && overlap_y),
                    "overlapping panes: {a:?} vs {b:?}"
                );
            }
        }
    };
    check(LayoutPreset::Horizontal, 2);
    check(LayoutPreset::Vertical, 2);
    check(LayoutPreset::Grid2x2, 4);
    check(LayoutPreset::TopTwo, 3);
    check(LayoutPreset::BottomTwo, 3);
}

#[test]
fn close_phase_is_closing_matches_every_variant() {
    let now = Instant::now();
    assert!(!ClosePhase::Idle.is_closing());
    assert!(ClosePhase::Waiting { since: now }.is_closing());
    assert!(ClosePhase::Escalated { at: now }.is_closing());
}

#[test]
fn detached_instance_capture_and_sync_helpers_are_safe_without_ring() {
    let mut inst = InstanceConn::detached(InstanceSpec::solo(InstanceId(0), 0));
    inst.make_ring(false);
    assert!(inst.ring.is_none());
    inst.set_sync(true);
    inst.set_sync(false);
    inst.sync_capture_event(Some("evt-1"));
    inst.send_capture(Some("evt-1"));
    assert!(inst.ring.is_none());
}

#[test]
fn input_controller_initializes_consistent_slot_vectors() {
    let ic = InputController::new(3);
    assert_eq!(ic.routing.inputs.len(), 3);
    assert_eq!(ic.routing.profiles.len(), 3);
    assert_eq!(ic.routing.seat_map.len(), 3);
    assert_eq!(ic.routing.kbm_player.len(), 3);
    assert_eq!(
        *ic.routing.seat_map,
        vec![vec![0usize], vec![1usize], vec![2usize]]
    );
    assert!(ic.routing.kbm_player.iter().all(|&b| !b));
}

#[test]
fn bridge_state_keeps_peers_and_virtual_ips_without_clobbering_child_pid() {
    let mut host = session(1);
    host.instances[0].pid = 0;

    // 1. Child connects and reports its PID + rendering API with no LAN state.
    let child_state = Json::parse(
        r#"{"t":"state","pid":300,"present":"d3d11","prefer_ingame":true,"peers":[],"internet":[]}"#,
    )
    .expect("child state json");
    host.message(0, HookMsg::State(child_state));
    assert_eq!(host.instances[0].pid, 300);
    assert!(host.instances[0].ingame);
    assert!(host.instances[0].prefer_ingame);

    // 2. Parent bridge reports live peers + synthetic 198.18.x.y address.
    let bridge_state = Json::parse(
        r#"{"t":"state","pid":100,"bridge":true,"present":"","me":{"id":"aa11","name":"Host","slot":0},"peers":[{"id":"bb22","name":"Friend","via":"room"}],"internet":[{"mode":"room","room":"r1","online":true,"nat":"open","peers":[{"name":"Friend","rtt_ms":24,"address":"198.18.0.2"}]}]}"#,
    )
    .expect("bridge state json");
    host.message(0, HookMsg::State(bridge_state));
    assert!(host.instances[0].bridge_active);
    assert_eq!(host.instances[0].pid, 300, "bridge must not pull pid back");
    assert!(host.instances[0].ingame, "bridge must not clear ingame");
    assert!(host.instances[0].prefer_ingame);
    assert_eq!(host.instances[0].state.me_id, "aa11");
    assert_eq!(host.instances[0].state.peers.len(), 1);
    assert_eq!(host.instances[0].state.internet.len(), 1);
    assert_eq!(host.instances[0].state.internet[0].peers[0].3, "198.18.0.2");

    // 3. Subsequent empty child state preserves the bridge's live peers and virtual IPs.
    let child_refresh = Json::parse(
        r#"{"t":"state","pid":300,"present":"d3d11","prefer_ingame":true,"peers":[],"internet":[]}"#,
    )
    .expect("child refresh json");
    host.message(0, HookMsg::State(child_refresh));
    assert_eq!(host.instances[0].pid, 300);
    assert_eq!(host.instances[0].state.me_id, "aa11");
    assert_eq!(host.instances[0].state.peers.len(), 1);
    assert_eq!(host.instances[0].state.internet[0].peers[0].3, "198.18.0.2");

    // 4. Child refresh carrying a local me.id but no peers/internet/lobby/pending still preserves bridge state.
    let child_with_id = Json::parse(
        r#"{"t":"state","pid":300,"present":"d3d11","prefer_ingame":true,"me":{"id":"cc33","name":"Child","slot":0},"peers":[],"internet":[]}"#,
    )
    .expect("child with id json");
    host.message(0, HookMsg::State(child_with_id));
    assert_eq!(host.instances[0].pid, 300);
    assert_eq!(host.instances[0].state.me_id, "aa11");
    assert_eq!(host.instances[0].state.peers.len(), 1);
    assert_eq!(host.instances[0].state.internet[0].peers[0].3, "198.18.0.2");
}
