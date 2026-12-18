/// Ctrl+Alt from either Ctrl with left Alt, or both right keys; AltGr (right Alt with
/// Windows' own left Ctrl) isn't it.
#[test]
fn altgr_is_not_ctrl_alt() {
    let held = |keys: &'static [i32]| move |vk: i32| keys.contains(&vk);
    assert!(super::ctrl_alt(held(&[0xA2, 0xA4])), "left Ctrl + left Alt");
    assert!(
        super::ctrl_alt(held(&[0xA3, 0xA4])),
        "right Ctrl + left Alt"
    );
    assert!(
        super::ctrl_alt(held(&[0xA3, 0xA5])),
        "right Ctrl + right Alt"
    );
    assert!(!super::ctrl_alt(held(&[0xA2, 0xA5])), "AltGr");
    assert!(!super::ctrl_alt(held(&[0xA4])), "Alt alone");
    assert!(!super::ctrl_alt(held(&[0xA2])), "Ctrl alone");
}

use super::*;
use peerparty_launcher_sys::firewall::{Rule, Verdict};
use peerparty_protocol::Json;

/// The Start or B that closed the overlay holds the game's controllers back until
/// it's up; a stick or d-pad push doesn't, and nothing holds them for long.
#[test]
fn a_button_that_closed_the_overlay_is_held_until_up() {
    let t0 = Instant::now();
    let at = |ms: u64| t0 + Duration::from_millis(ms);
    assert!(!pads_let_go(pad::START, t0, at(100)));
    assert!(!pads_let_go(pad::EAST | pad::LEFT, t0, at(900)));
    assert!(pads_let_go(0, t0, at(16)), "up");
    assert!(
        pads_let_go(pad::UP | pad::RIGHT, t0, at(16)),
        "the d-pad and stick don't count"
    );
    assert!(
        pads_let_go(pad::START, t0, at(1000)),
        "held at most PADS_HELD_MAX"
    );
    for b in [
        pad::SOUTH,
        pad::EAST,
        pad::WEST,
        pad::NORTH,
        pad::LB,
        pad::RB,
        pad::BACK,
        pad::START,
        pad::HOME,
    ] {
        assert!(b & PAD_BUTTONS != 0);
    }
}

/// One press of a player's PS button, seen on the pad and on the Xbox pad a remapper
/// makes of it: only the player's own overlay opens, also when the twin comes a tick
/// late. A spare controller's Home on its own still opens one.
#[test]
fn a_controller_seen_twice_opens_one_overlay() {
    let t0 = Instant::now();
    let at = |ms: u64| t0 + Duration::from_millis(ms);
    let mut given = None;
    let ps = (Some(0), "HID 054c:0ce6".to_string(), true);
    let twin = (Some(2), "XInput slot 0".to_string(), false);
    let (keep, twins) = real_homes(vec![ps.clone(), twin.clone()], &mut given, t0);
    assert_eq!(keep, [(Some(0), "HID 054c:0ce6".to_string())]);
    assert_eq!(twins, ["XInput slot 0"]);
    let (keep, _) = real_homes(vec![ps], &mut given, at(2000));
    assert_eq!(keep.len(), 1);
    let (keep, twins) = real_homes(vec![twin.clone()], &mut given, at(2016));
    assert!(keep.is_empty() && twins.len() == 1, "a tick late");
    let (keep, twins) = real_homes(vec![twin], &mut given, at(5000));
    assert!(
        keep.len() == 1 && twins.is_empty(),
        "a spare controller's own press"
    );
}

fn block(policy: bool) -> Rule {
    Rule {
        id: "x".into(),
        name: "game".into(),
        inbound: true,
        active: true,
        policy,
        ..Default::default()
    }
}

/// Shift+Tab is Steam's overlay key too: with Steam's overlay in the game it's left
/// to Steam, unless nothing else would open PeerParty's. A store not loaded keeps
/// its key ours.
#[test]
fn a_store_overlays_key_is_left_to_it() {
    let steam = vec!["steam".to_string()];
    let on = [true, true, false, false];
    assert_eq!(usable_hotkeys(on, &[], false), on);
    assert_eq!(
        usable_hotkeys(on, &steam, false),
        [false, true, false, false]
    );
    assert_eq!(
        usable_hotkeys(on, &["epic".to_string(), "ea".to_string()], false),
        [true, false, false, false]
    );
    // Only Shift+Tab on: with a controller button it goes; with nothing else it stays.
    let only = [true, false, false, false];
    assert_eq!(usable_hotkeys(only, &steam, true), [false; 4]);
    assert_eq!(usable_hotkeys(only, &steam, false), only);
    let state =
        ui::GameState::from_json(&serde_json::json!({"t": "state", "foreign": ["steam", "epic"]}));
    assert_eq!(state.foreign, ["steam", "epic"]);
}

/// Esc and active Shift+<hotkey> dismiss the overlay on a rising edge even without
/// the low-level keyboard hook, without firing while the opening key is still held
/// or on Alt+Shift+Tab.
#[test]
fn dismiss_keys_fire_on_rising_edge_without_hook() {
    let hk = [
        (true, VK_TAB),
        (true, VK_F3),
        (false, VK_F1),
        (false, VK_F2),
    ];
    // Opened by Shift+Tab (still held): doesn't close immediately.
    let mut esc_prev = EdgeLatch::new(false);
    let mut keys_prev = KeyEdges::from_array([true, false, false, false]);
    assert_eq!(
        poll_dismiss_keys(
            hk,
            true,
            false,
            false,
            [true, false, false, false],
            &mut esc_prev,
            &mut keys_prev
        ),
        (false, false)
    );
    // Tab released while Shift stays held, then Tab pressed again -> closes.
    assert_eq!(
        poll_dismiss_keys(
            hk,
            true,
            false,
            false,
            [false; 4],
            &mut esc_prev,
            &mut keys_prev
        ),
        (false, false)
    );
    assert_eq!(
        poll_dismiss_keys(
            hk,
            true,
            false,
            false,
            [true, false, false, false],
            &mut esc_prev,
            &mut keys_prev
        ),
        (false, true)
    );
    // Alt+Shift+Tab does not close.
    assert_eq!(
        poll_dismiss_keys(
            hk,
            true,
            true,
            false,
            [false; 4],
            &mut esc_prev,
            &mut keys_prev
        ),
        (false, false)
    );
    assert_eq!(
        poll_dismiss_keys(
            hk,
            true,
            true,
            false,
            [true, false, false, false],
            &mut esc_prev,
            &mut keys_prev
        ),
        (false, false)
    );
    // Esc rising edge triggers back once, not while held.
    assert_eq!(
        poll_dismiss_keys(
            hk,
            false,
            false,
            true,
            [false; 4],
            &mut esc_prev,
            &mut keys_prev
        ),
        (true, false)
    );
    assert_eq!(
        poll_dismiss_keys(
            hk,
            false,
            false,
            true,
            [false; 4],
            &mut esc_prev,
            &mut keys_prev
        ),
        (false, false)
    );
}

/// What the Internet page's firewall row says for each kind of check result.
#[test]
fn firewall_rows_name_the_problem() {
    let exe = "game.exe".to_string();
    assert_eq!(
        firewall_row(&Verdict {
            exe: exe.clone(),
            allowed: true,
            ..Default::default()
        }),
        None
    );
    let r = firewall_row(&Verdict {
        exe: exe.clone(),
        blocks: vec![block(false)],
        ..Default::default()
    })
    .unwrap();
    assert_eq!(r.title, "Windows Firewall blocks game.exe");
    assert!(!r.detail.contains("public network"));
    let r = firewall_row(&Verdict {
        exe: exe.clone(),
        blocks: vec![block(true)],
        public: true,
        ..Default::default()
    })
    .unwrap();
    assert_eq!(
        r.title,
        "Windows Firewall blocks game.exe (your organisation's policy)"
    );
    assert!(r.detail.contains("public networks too"), "{}", r.detail);
    let r = firewall_row(&Verdict {
        exe: exe.clone(),
        block_all: true,
        ..Default::default()
    })
    .unwrap();
    assert_eq!(r.title, "Windows Firewall blocks all incoming connections");
    let r = firewall_row(&Verdict {
        exe,
        ..Default::default()
    })
    .unwrap();
    assert_eq!(
        r.title,
        "game.exe isn't allowed through Windows Firewall yet"
    );
}

/// A hook that would rather draw inside the frames (Gamescope, `PEERPARTY_DRAW`)
/// always gets it, even over the player's "window"; otherwise the setting decides,
/// automatically by whether the hook draws there or the game is exclusive.
#[test]
fn where_the_overlay_is_drawn() {
    let never = || panic!("not asked");
    assert!(
        draws_inside(false, false, "window", false, never),
        "nothing shows over a game"
    );
    assert!(
        draws_inside(true, true, "window", false, never),
        "the hook would rather"
    );
    assert!(draws_inside(true, true, "auto", false, never));
    assert!(!draws_inside(true, false, "window", true, never));
    assert!(draws_inside(true, false, "ingame", false, never));
    assert!(
        draws_inside(true, false, "auto", true, never),
        "the hook draws there already"
    );
    assert!(
        draws_inside(true, false, "auto", false, || true),
        "exclusive fullscreen"
    );
    assert!(!draws_inside(true, false, "auto", false, || false));
}

fn session(n: u32) -> SessionHost {
    let copies = (0..n)
        .map(|i| InstanceConn::detached(InstanceSpec::solo(InstanceId(i), i)))
        .collect();
    SessionHost::new(
        copies,
        None,
        Path::new(r"C:\Games\Some Game\bin\game.exe"),
        Prefs::default(),
        false,
        std::sync::Arc::new(shell_ui::backend::NoopLauncherBackend),
    )
}

/// The hook's new reports land on the copy that sent them: its frames' size, window
/// and API, its shared surface, and whether it would rather draw inside its frames.
#[cfg(windows)]
#[test]
fn viewport_surface_and_prefer_ingame_reach_their_copy() {
    let mut host = session(2);
    assert_eq!(host.overlay.panes[1].overlay.game_name, "Some Game");
    host.message(
        1,
        HookMsg::Viewport {
            width: 3840,
            height: 2160,
            hwnd: 0x10a2e,
            api: "d3d12".into(),
        },
    );
    assert_eq!(
        *host.instances[1].viewport,
        Some(Viewport {
            width: 3840,
            height: 2160,
            hwnd: 0x10a2e,
            api: "d3d12".into()
        })
    );
    assert_eq!(host.instances[1].screen_size(), Some((3840, 2160)));
    assert!(host.instances[0].viewport.is_none(), "the other copy's own");
    let m = peerparty_protocol::SurfaceMsg {
        pid: 0,
        generation: 2,
        textures: vec![4, 8, 12],
        content: 16,
        release: 20,
        width: 1920,
        height: 1080,
        format: 90,
        api: "d3d11".into(),
        color_space: 0,
        pixels: None,
        stride: 0,
    };
    host.message(1, HookMsg::Surface(m));
    assert_eq!(
        *host.instances[1].surface,
        Some(Surface {
            generation: 2,
            width: 1920,
            height: 1080,
            format: 90,
            api: "d3d11".into()
        })
    );
    host.message(1, HookMsg::SurfaceCleared);
    assert_eq!(*host.instances[1].surface, None);
    let state = |s: &str| Json::parse(s).unwrap();
    host.message(
        0,
        HookMsg::State(state(
            r#"{"t":"state","prefer_ingame":true,"me":{"name":"Sam"},"present":""}"#,
        )),
    );
    assert!(host.instances[0].prefer_ingame && !host.instances[0].ingame);
    assert!(host.use_ingame(), "the focused copy's hook would rather");
    host.message(
        0,
        HookMsg::State(state(
            r#"{"t":"state","prefer_ingame":false,"present":"d3d11"}"#,
        )),
    );
    assert!(!host.instances[0].prefer_ingame && host.instances[0].ingame);
    assert!(host.use_ingame(), "it draws there already");
}

/// Each copy's overlay shows that copy's state, whichever has the focus, and a copy
/// closing its page closes its own overlay alone.
#[test]
fn each_copy_has_its_own_overlay() {
    let _guard = InputTestGuard::lock();
    let mut host = session(2);
    let state = |me: &str, slot: u32| {
        HookMsg::State(
            Json::parse(&format!(
                r#"{{"t":"state","me":{{"name":"{me}","slot":{slot}}}}}"#
            ))
            .unwrap(),
        )
    };
    host.message(0, state("First", 0));
    host.message(1, state("Second", 1));
    assert_eq!(host.overlay.panes[0].overlay.state.me, "First");
    assert_eq!(host.overlay.panes[1].overlay.state.me, "Second");
    host.set_focus(1);
    assert_eq!(*host.focus, 1);
    assert_eq!(
        host.overlay.panes[0].overlay.state.me, "First",
        "the focus doesn't move what an overlay shows"
    );
    host.set_focus(5);
    assert_eq!(*host.focus, 1, "no sixth copy");
    // Both open at once; one closing its page leaves the other open.
    host.overlay.panes[0].visible = true;
    host.overlay.panes[1].visible = true;
    host.message(0, HookMsg::Close);
    assert!(!host.overlay.panes[0].visible && host.overlay.panes[1].visible);
    host.message(1, HookMsg::Close);
    assert!(!host.overlay.panes[1].visible);
    // Copies that end: the session waits for the rest, and ends with the last.
    host.instances[0].end();
    assert!(!host.wait(0), "one still runs");
    host.instances[1].end();
    assert!(host.wait(0));
}

/// A copy's notifications go to its own overlay: the second player's "you play as"
/// shows on the second player's screen, not the first's.
#[test]
fn notifications_go_to_their_own_copy() {
    let mut host = session(2);
    let state = |me: &str, slot: u32| {
        HookMsg::State(
            Json::parse(&format!(
                r#"{{"t":"state","me":{{"name":"{me}","slot":{slot}}}}}"#
            ))
            .unwrap(),
        )
    };
    host.message(0, state("Kim", 0));
    host.message(1, state("Sam", 1));
    assert!(
        !host.overlay.panes[0].overlay.has_toasts(),
        "the first player is told nothing"
    );
    assert_eq!(host.overlay.panes[1].overlay.toasts.len(), 1);
    assert!(
        host.overlay.panes[1].overlay.toasts[0]
            .title
            .contains("Sam"),
        "{}",
        host.overlay.panes[1].overlay.toasts[0].title
    );
    host.message(
        0,
        HookMsg::Note(peerparty_protocol::ipc::Notice::text("Saved", "ok")),
    );
    assert_eq!(
        (
            host.overlay.panes[0].overlay.toasts.len(),
            host.overlay.panes[1].overlay.toasts.len()
        ),
        (1, 1)
    );
}

/// In a session each copy's overlay reads the controller the copy was given (the
/// focused copy also the ones no copy was), and a Home press opens the overlay of
/// the copy that controller plays.
#[test]
fn each_player_works_their_own_overlay() {
    let _guard = InputTestGuard::lock();
    let copies = (0..3)
        .map(|i| {
            let mut spec = InstanceSpec::solo(InstanceId(i), i);
            spec.input_assignment = InputAssignment::Controller { index: i };
            InstanceConn::detached(spec)
        })
        .collect();
    let bounds = MonitorBounds {
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
        dpi: 96,
    };
    let compositor = CompositorWindow::new(LayoutPreset::Grid2x2, bounds, 3);
    let mut host = SessionHost::new(
        copies,
        Some(compositor),
        Path::new(r"C:\Games\Some Game\game.exe"),
        Prefs::default(),
        false,
        std::sync::Arc::new(shell_ui::backend::NoopLauncherBackend),
    );
    host.input.pads = PadFrame {
        all: pad::SOUTH | pad::EAST | pad::NORTH | pad::WEST,
        per: vec![pad::SOUTH, 0, pad::EAST, pad::NORTH],
        spare: pad::WEST,
        homes: vec![],
    };
    assert_eq!(
        host.pane_pad(0),
        pad::SOUTH | pad::NORTH | pad::WEST,
        "its own, and the spare ones as the focused copy"
    );
    assert_eq!(host.pane_pad(1), 0);
    assert_eq!(host.pane_pad(2), pad::EAST);
    host.set_focus(1);
    assert_eq!(
        (host.pane_pad(0), host.pane_pad(1)),
        (pad::SOUTH, pad::NORTH | pad::WEST)
    );
    assert_eq!(host.pane_for_pad(Some(2)), 2);
    assert_eq!(
        host.pane_for_pad(Some(3)),
        1,
        "a spare controller's press is the focused copy's"
    );
    assert_eq!(host.pane_for_pad(None), 1);
    // A copy alone reads them all.
    let mut solo = session(1);
    solo.input.pads = PadFrame {
        all: pad::SOUTH | pad::EAST,
        per: vec![pad::SOUTH, pad::EAST],
        spare: 0,
        homes: vec![],
    };
    assert_eq!(solo.pane_pad(0), pad::SOUTH | pad::EAST);
    assert_eq!(solo.pane_for_pad(Some(1)), 0);
}

/// Which seats take a controller: none for a keyboard player or a copy that ended;
/// a player who has been on the keyboard, only after the others.
#[test]
fn seats_open_by_what_players_play_with() {
    let _guard = InputTestGuard::lock();
    let copies = (0..4)
        .map(|i| {
            let mut spec = InstanceSpec::solo(InstanceId(i), i);
            spec.input_assignment = InputAssignment::Controller { index: i };
            InstanceConn::detached(spec)
        })
        .collect();
    let bounds = MonitorBounds {
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
        dpi: 96,
    };
    let compositor = CompositorWindow::new(LayoutPreset::Grid2x2, bounds, 4);
    let mut host = SessionHost::new(
        copies,
        Some(compositor),
        Path::new(r"C:\Games\Some Game\game.exe"),
        Prefs::default(),
        false,
        std::sync::Arc::new(shell_ui::backend::NoopLauncherBackend),
    );
    host.set_inputs(vec![
        SlotInput::Auto,
        SlotInput::KeyboardMouse,
        SlotInput::Controller,
    ]);
    assert_eq!(*host.focus, 1, "the keyboard player's pane has the focus");
    host.input.routing.kbm_player[0] = true;
    host.instances[3].mark_gone();
    assert_eq!(
        host.seat_open(),
        Some(vec![
            pad::Open::Later,
            pad::Open::No,
            pad::Open::Yes,
            pad::Open::No
        ])
    );
    assert_eq!(
        session(1).seat_open(),
        None,
        "a copy alone hands seats out as controllers come"
    );
    let seats = host.seats(0).unwrap();
    assert_eq!((seats.me, seats.keyboard), (0, Some(1)));
    assert!(seats.players[0].can_swap && !seats.players[1].can_swap && !seats.players[3].can_swap);
    host.keyboard_step(1);
    assert_eq!((*host.focus, *host.input.routing.kbm_off), (2, false));
    host.keyboard_step(1);
    assert!(*host.input.routing.kbm_off, "Off step in the cycle");
    assert_eq!(host.seats(0).unwrap().keyboard, None);
    host.keyboard_step(1);
    assert_eq!(
        (*host.focus, *host.input.routing.kbm_off),
        (0, false),
        "wraps past the one that ended"
    );
    // With an explicit KBM player, clicking an explicit Controller pane doesn't pull
    // KBM focus onto it; Auto panes and KBM panes still allow click-focus.
    assert!(host.click_can_focus(0), "Auto pane accepts click focus");
    assert!(host.click_can_focus(1), "KBM pane accepts click focus");
    assert!(
        !host.click_can_focus(2),
        "Controller pane resists click focus when a KBM player exists"
    );
    // Without an explicit KBM player, any pane can be click-focused.
    host.set_inputs(vec![
        SlotInput::Auto,
        SlotInput::Controller,
        SlotInput::Controller,
    ]);
    assert!(host.click_can_focus(0) && host.click_can_focus(1) && host.click_can_focus(2));
    // Pinned devices behave like explicit controller players: open seat, resist click focus with KBM.
    let pin = pad::DevicePin::XInput(0);
    host.set_inputs(vec![SlotInput::KeyboardMouse, SlotInput::Device(pin)]);
    assert_eq!(
        host.seat_open(),
        Some(vec![
            pad::Open::No,
            pad::Open::Yes,
            pad::Open::Yes,
            pad::Open::No
        ])
    );
    assert!(host.click_can_focus(0) && !host.click_can_focus(1));
}

/// One non-modifier keyboard press marks an Auto player as playing with KB&M (a
/// player who pressed a key before any controller expects to be the keyboard player);
/// mouse clicks take 4, and a session hotkey's keys don't count.
#[test]
fn one_keyboard_key_marks_kbm_player() {
    use input_hub::RawEvent::{Buttons, Key};
    let mut k = input_hub::Kbm::default();
    k.apply(Buttons {
        device: 1,
        down: 1,
        up: 0,
    });
    assert_eq!(
        (k.presses, k.key_presses),
        (1, 0),
        "mouse clicks don't count as key presses"
    );
    assert!(
        k.key_presses < KBM_PLAYER_KEY_PRESSES && k.presses < KBM_PLAYER_PRESSES,
        "a click focusing a pane isn't playing"
    );
    // Ctrl+Alt+2 (focus player 2's pane) and Win+D aren't playing.
    for (vk, down) in [
        (0x11, true),
        (0x12, true),
        (0x32, true),
        (0x32, false),
        (0x12, false),
        (0x11, false),
        (0x5B, true),
        (0x44, true),
        (0x44, false),
        (0x5B, false),
    ] {
        k.apply(Key {
            device: 2,
            vk,
            down,
        });
    }
    assert_eq!(
        (k.presses, k.key_presses),
        (1, 0),
        "hotkeys and modifiers don't count"
    );
    k.apply(Key {
        device: 2,
        vk: 0x0D,
        down: true,
    }); // Enter
    k.apply(Key {
        device: 2,
        vk: 0x0D,
        down: true,
    }); // repeat ignored
    assert_eq!((k.presses, k.key_presses), (2, 1));
    assert!(k.key_presses >= KBM_PLAYER_KEY_PRESSES);
    // Ctrl alone is a game key (crouch): Ctrl+C counts.
    k.apply(Key {
        device: 2,
        vk: 0x11,
        down: true,
    });
    k.apply(Key {
        device: 2,
        vk: 0x43,
        down: true,
    });
    assert_eq!(k.key_presses, 2);
}

fn multi_monitor_session() -> SessionHost {
    use peerparty_protocol::session::NormRect;
    let copies = (0..3)
        .map(|i| {
            let mut spec = InstanceSpec::solo(InstanceId(i), i);
            spec.input_assignment = InputAssignment::Controller { index: i };
            InstanceConn::detached(spec)
        })
        .collect();
    let mon0 = MonitorBounds {
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
        dpi: 96,
    };
    let mon1 = MonitorBounds {
        x: 1920,
        y: 0,
        width: 1920,
        height: 1080,
        dpi: 96,
    };
    let mut s0 = PaneSlot::new(NormRect::FULL);
    s0.monitor = 0;
    let mut s1 = PaneSlot::new(NormRect {
        x: 0,
        y: 0,
        w: 5_000,
        h: 10_000,
    });
    s1.monitor = 1;
    let mut s2 = PaneSlot::new(NormRect {
        x: 5_000,
        y: 0,
        w: 5_000,
        h: 10_000,
    });
    s2.monitor = 1;
    let compositor =
        CompositorWindow::new_multi(LayoutPreset::Slots(vec![s0, s1, s2]), vec![mon0, mon1], 3);
    SessionHost::new(
        copies,
        Some(compositor),
        Path::new(r"C:\Games\Some Game\game.exe"),
        Prefs::default(),
        false,
        std::sync::Arc::new(shell_ui::backend::NoopLauncherBackend),
    )
}

/// `ShellUi` blocks only panes on its hosting monitor; panes on other monitors keep playing.
#[test]
fn pane_blocked_by_ui_isolates_shell_per_monitor() {
    let mut host = multi_monitor_session();
    assert!(
        !host.pane_blocked_by_ui(0) && !host.pane_blocked_by_ui(1) && !host.pane_blocked_by_ui(2)
    );

    // ShellUi open on Monitor 0: only Pane 0 is blocked; Monitor 1's panes stay live.
    host.shell.ui.active = true;
    host.shell.monitor = Some(0);
    assert!(
        host.pane_blocked_by_ui(0),
        "pane 0 is on Monitor 0 with ShellUi"
    );
    assert!(
        !host.pane_blocked_by_ui(1),
        "pane 1 on Monitor 1 stays unblocked"
    );
    assert!(
        !host.pane_blocked_by_ui(2),
        "pane 2 on Monitor 1 stays unblocked"
    );

    // ShellUi retargeted to Monitor 1: Monitor 0's pane stays live; Monitor 1's panes are blocked.
    host.shell.monitor = Some(1);
    assert!(
        !host.pane_blocked_by_ui(0),
        "pane 0 on Monitor 0 stays unblocked"
    );
    assert!(
        host.pane_blocked_by_ui(1),
        "pane 1 is on Monitor 1 with ShellUi"
    );
    assert!(
        host.pane_blocked_by_ui(2),
        "pane 2 is on Monitor 1 with ShellUi"
    );

    // Standalone Layout Studio scopes blocking to `layout_studio.active_monitor` (clamped).
    host.shell.ui.active = false;
    host.shell.monitor = None;
    host.shell.studio.active = true;
    host.shell.studio.active_monitor = 0;
    assert!(
        host.pane_blocked_by_ui(0),
        "pane 0 is on Monitor 0 with LayoutStudio"
    );
    assert!(
        !host.pane_blocked_by_ui(1),
        "pane 1 on Monitor 1 stays unblocked"
    );
    assert!(
        !host.pane_blocked_by_ui(2),
        "pane 2 on Monitor 1 stays unblocked"
    );

    host.shell.studio.active_monitor = 1;
    assert!(
        !host.pane_blocked_by_ui(0),
        "pane 0 on Monitor 0 stays unblocked"
    );
    assert!(
        host.pane_blocked_by_ui(1),
        "pane 1 is on Monitor 1 with LayoutStudio"
    );
    assert!(
        host.pane_blocked_by_ui(2),
        "pane 2 is on Monitor 1 with LayoutStudio"
    );

    // Stale out-of-range `active_monitor` clamps to the last valid monitor (Monitor 1).
    host.shell.studio.active_monitor = 5;
    assert!(!host.pane_blocked_by_ui(0));
    assert!(host.pane_blocked_by_ui(1) && host.pane_blocked_by_ui(2));
}

/// A per-pane Compact Overlay blocks only its own pane, leaving other monitors and
/// sibling split-screen panes on the same monitor unblocked.
#[test]
fn pane_blocked_by_ui_isolates_compact_overlay_per_pane() {
    let mut host = multi_monitor_session();
    host.overlay.panes[1].visible = true;
    assert!(
        !host.pane_blocked_by_ui(0),
        "pane 0 on Monitor 0 stays unblocked"
    );
    assert!(
        host.pane_blocked_by_ui(1),
        "pane 1's own compact overlay blocks pane 1"
    );
    assert!(
        !host.pane_blocked_by_ui(2),
        "pane 2 sharing Monitor 1 stays unblocked"
    );

    // Combining ShellUi on Monitor 0 with Pane 1's compact overlay on Monitor 1 still
    // leaves Pane 2 on Monitor 1 completely unblocked.
    host.shell.ui.active = true;
    host.shell.monitor = Some(0);
    assert!(host.pane_blocked_by_ui(0));
    assert!(host.pane_blocked_by_ui(1));
    assert!(
        !host.pane_blocked_by_ui(2),
        "pane 2 stays unblocked alongside ShellUi on Monitor 0 and compact overlay on Pane 1"
    );
}

/// `shell_pad(target_mon)` reads only controllers belonging to running panes on `target_mon`,
/// isolating gamepads on other monitors from navigating `ShellUi`.
#[test]
fn shell_pad_isolates_gamepad_input_to_target_monitor() {
    let mut host = multi_monitor_session();
    host.input.pads = PadFrame {
        all: pad::SOUTH | pad::EAST | pad::NORTH | pad::WEST,
        per: vec![pad::SOUTH, pad::EAST, pad::NORTH],
        spare: pad::WEST,
        homes: vec![],
    };
    let p0 = host.shell_pad(0);
    assert!(p0.buttons & pad::SOUTH != 0, "Monitor 0 reads Pane 0's pad");
    assert!(
        p0.buttons & (pad::EAST | pad::NORTH) == 0,
        "Monitor 0 ignores Monitor 1's pads"
    );

    let p1 = host.shell_pad(1);
    assert!(
        p1.buttons & (pad::EAST | pad::NORTH) == (pad::EAST | pad::NORTH),
        "Monitor 1 reads Panes 1 & 2"
    );
    assert!(
        p1.buttons & pad::SOUTH == 0,
        "Monitor 1 ignores Monitor 0's pad"
    );

    // A copy that ended no longer feeds `shell_pad` on its monitor.
    host.instances[2].mark_gone();
    let p1_after = host.shell_pad(1);
    assert!(p1_after.buttons & pad::EAST != 0);
    assert!(
        p1_after.buttons & pad::NORTH == 0,
        "ended pane 2's pad is excluded"
    );
}

/// Moving the last pane off `shell_monitor` while `ShellUi` is open must not soft-lock
/// controller navigation or leak the invoker's controller into the destination monitor.
#[test]
fn moving_last_pane_off_shell_monitor_preserves_navigation_and_blocks_invoker() {
    let mut host = multi_monitor_session();
    host.input.pads = PadFrame {
        all: pad::SOUTH | pad::EAST | pad::NORTH,
        per: vec![pad::SOUTH, pad::EAST, pad::NORTH],
        spare: 0,
        homes: vec![],
    };
    host.shell.ui.active = true;
    host.shell.monitor = Some(0);
    host.shell.invoker = Some(0);

    // Move Pane 0 (the only pane on Monitor 0 and the ShellUi invoker) onto Monitor 1.
    let mut slots = host.compositor.as_ref().unwrap().slots().to_vec();
    slots[0].monitor = 1;
    host.compositor
        .as_mut()
        .unwrap()
        .set_layout(LayoutPreset::Slots(slots));

    let p0 = host.shell_pad(0);
    assert!(
        p0.buttons & pad::SOUTH != 0,
        "invoker controller still navigates ShellUi on Monitor 0"
    );
    assert!(
        p0.buttons & (pad::EAST | pad::NORTH) == 0,
        "unrelated Monitor 1 controllers stay isolated"
    );
    assert!(
        host.pane_blocked_by_ui(0),
        "moved invoker pane stays blocked while ShellUi is open"
    );
    assert!(
        !host.pane_blocked_by_ui(1),
        "unrelated pane 1 on Monitor 1 stays unblocked"
    );
    assert!(
        !host.pane_blocked_by_ui(2),
        "unrelated pane 2 on Monitor 1 stays unblocked"
    );

    // Even with no recorded invoker, emptying shell_monitor falls back to all pads so
    // ShellUi never soft-locks, and blocks panes so inputs do not leak while open.
    host.shell.invoker = None;
    let p_fallback = host.shell_pad(0);
    assert_eq!(p_fallback.buttons, pad::SOUTH | pad::EAST | pad::NORTH);
    assert!(host.pane_blocked_by_ui(0) && host.pane_blocked_by_ui(1) && host.pane_blocked_by_ui(2));
}

/// `other_monitor_has_unblocked_pinned_kbm()` only suppresses global low-level capture
/// on Windows (`WH_KEYBOARD_LL`); Unix X11 capture is already scoped per-monitor.
#[test]
fn other_monitor_has_unblocked_pinned_kbm_is_windows_only() {
    let mut host = multi_monitor_session();
    host.shell.ui.active = true;
    host.shell.monitor = Some(0);
    host.input.routing.profiles.get_mut()[1].keyboard =
        peerparty_launcher_rt::launch_types::KbmDeviceBinding::Pinned(42);
    #[cfg(windows)]
    {
        let _guard = InputTestGuard::lock();
        assert!(
            host.other_monitor_has_unblocked_pinned_kbm(),
            "Windows skips global hook swallow for pinned KBM on Monitor 1"
        );
        // Enabling capture while pinned KBM is active on Monitor 1 arms the local
        // compositor WM_* fallback on Monitor 0 instead of leaving ShellUi deaf.
        host.update_capture();
        let _ = input::take();
        assert_eq!(input::local_fallback_monitor(), Some(0));
        assert!(
            !input::global_esc_down(),
            "local fallback suppresses global Esc polling"
        );
        input::push_local(input::Input::Pos { x: 120, y: 80 });
        input::push_local_button(true, true);
        input::push_local_key(0x1B, true); // Esc passes through
        input::push_local_key(0x5B, true); // VK_LWIN is filtered out
        input::release_local_state();
        let got = input::take();
        assert_eq!(
            got,
            vec![
                input::Input::Pos { x: 120, y: 80 },
                input::Input::Button {
                    left: true,
                    down: true
                },
                input::Input::Key {
                    vk: 0x1B,
                    down: true
                },
                input::Input::Button {
                    left: true,
                    down: false
                },
            ]
        );

        // Closing ShellUi disarms local fallback cleanly.
        host.shell.ui.active = false;
        host.update_capture();
        assert_eq!(input::local_fallback_monitor(), None);
    }
    #[cfg(not(windows))]
    assert!(
        !host.other_monitor_has_unblocked_pinned_kbm(),
        "Unix X11 capture is monitor-scoped and must not suppress Monitor 0 capture"
    );
}

/// `overlay_owns_mask()` sets independent per-monitor bits so simultaneous `ShellUi`
/// on Monitor 0 and a Compact Overlay on Monitor 1 (or standalone `LayoutStudio` on
/// Monitor 1) each hide the native OS cursor on their own monitor without double cursors.
#[test]
fn overlay_owns_mask_tracks_independent_monitors_and_hw_cursor() {
    let mut host = multi_monitor_session();
    host.shell.ui.active = true;
    host.shell.monitor = Some(0);
    host.overlay.panes[1].visible = true;

    // Software cursor mode (Linux / fallback): both Monitor 0 (ShellUi) and Monitor 1 (Pane 1) hide native cursor.
    assert_eq!(host.overlay_owns_mask(true, false), 0b11);
    // Hardware shell cursor active with visible pointer: Monitor 0 uses OS cursor, Monitor 1 still hides it.
    host.shell.ui.set_hardware_cursor(true, (0, 0));
    assert!(host.shell.ui.pointer_visible());
    assert_eq!(host.overlay_owns_mask(true, true), 0b10);
    // Unfocused or under Game Bar: native cursor is never hidden.
    assert_eq!(host.overlay_owns_mask(false, false), 0);
    host.overlay.under_gamebar = true;
    assert_eq!(host.overlay_owns_mask(true, false), 0);
    host.overlay.under_gamebar = false;

    // Standalone Layout Studio on Monitor 1 hides native cursor on Monitor 1 only.
    host.shell.ui.active = false;
    host.shell.monitor = None;
    host.overlay.panes[1].visible = false;
    host.shell.studio.active = true;
    host.shell.studio.active_monitor = 1;
    assert_eq!(host.overlay_owns_mask(true, false), 0b10);
}

/// Moving a pane with an open Compact Overlay across monitors clears the old monitor's
/// overlay owner and dirties the moved pane so it redraws on its new monitor.
#[test]
fn reconcile_pane_overlay_monitors_clears_stale_owner_on_cross_monitor_move() {
    let _guard = InputTestGuard::lock();
    use peerparty_protocol::session::NormRect;
    let mut host = multi_monitor_session();
    host.overlay.panes[1].visible = true;
    host.overlay.panes[1].render.dirty = false;
    host.set_monitor_overlay_owner(1, Some(OverlayOwner::Pane(1)));

    // Still on Monitor 1: ownership stays intact.
    host.reconcile_pane_overlay_monitors();
    assert_eq!(
        host.shell.monitor_overlay_owner.get(1).copied().flatten(),
        Some(OverlayOwner::Pane(1))
    );
    assert!(!host.overlay.panes[1].render.dirty);

    // Move Pane 1 to Monitor 0 via layout update: Monitor 1 owner is cleared and Pane 1 marked dirty.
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
    host.compositor
        .as_mut()
        .unwrap()
        .set_layout(LayoutPreset::Slots(vec![s0, s1, s2]));

    host.reconcile_pane_overlay_monitors();
    assert_eq!(
        host.shell.monitor_overlay_owner.get(1).copied().flatten(),
        None
    );
    assert!(
        host.overlay.panes[1].render.dirty,
        "moved pane should redraw its Compact Overlay on Monitor 0"
    );
}

/// `reconcile_pane_overlay_monitors()` hides any Compact Overlay that lands on the
/// active `shell_monitor` without clobbering `ShellUi`'s overlay ownership.
#[test]
fn reconcile_pane_overlay_monitors_hides_overlay_landing_on_shell_monitor() {
    let _guard = InputTestGuard::lock();
    use peerparty_protocol::session::NormRect;
    let mut host = multi_monitor_session();
    host.shell.ui.active = true;
    host.shell.monitor = Some(0);
    host.set_monitor_overlay_owner(0, Some(OverlayOwner::Shell));
    host.overlay.panes[1].visible = true;
    host.set_monitor_overlay_owner(1, Some(OverlayOwner::Pane(1)));

    // Move Pane 1 onto Monitor 0 (where `ShellUi` is open).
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
    host.compositor
        .as_mut()
        .unwrap()
        .set_layout(LayoutPreset::Slots(vec![s0, s1, s2]));

    host.reconcile_pane_overlay_monitors();
    assert!(
        !host.overlay.panes[1].visible,
        "Compact Overlay landing on shell_monitor must be hidden"
    );
    assert_eq!(
        host.shell.monitor_overlay_owner.first().copied().flatten(),
        Some(OverlayOwner::Shell),
        "ShellUi owner on Monitor 0 must stay intact"
    );
    assert_eq!(
        host.shell.monitor_overlay_owner.get(1).copied().flatten(),
        None,
        "stale Monitor 1 owner must be cleared"
    );
}

/// When two visible Compact Overlays merge onto Monitor 0 (e.g. after a layout change
/// or monitor disconnect), `reconcile_pane_overlay_monitors()` keeps at most one per
/// monitor—preferring `self.focus`, or falling back to the lowest pane index.
#[test]
fn reconcile_pane_overlay_monitors_deduplicates_merged_overlays_preferring_focus() {
    let _guard = InputTestGuard::lock();
    use peerparty_protocol::session::NormRect;
    let mut host = multi_monitor_session();
    host.overlay.panes[0].visible = true;
    host.overlay.panes[0].render.dirty = false;
    host.set_monitor_overlay_owner(0, Some(OverlayOwner::Pane(0)));
    host.overlay.panes[1].visible = true;
    host.overlay.panes[1].render.dirty = false;
    host.set_monitor_overlay_owner(1, Some(OverlayOwner::Pane(1)));
    host.focus.set(1);

    // Merge Panes 0 and 1 onto Monitor 0: focused Pane 1 wins, Pane 0 is hidden.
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
    host.compositor
        .as_mut()
        .unwrap()
        .set_layout(LayoutPreset::Slots(vec![s0, s1, s2]));

    host.reconcile_pane_overlay_monitors();
    assert!(
        !host.overlay.panes[0].visible,
        "non-focused colliding Compact Overlay must be hidden"
    );
    assert!(
        host.overlay.panes[1].visible,
        "focused Compact Overlay must remain visible"
    );
    assert!(
        host.overlay.panes[1].render.dirty,
        "kept Compact Overlay must redraw on Monitor 0"
    );
    assert_eq!(
        host.shell.monitor_overlay_owner.get(1).copied().flatten(),
        None,
        "stale Monitor 1 owner must be cleared"
    );

    // When `self.focus` is not one of the colliding overlays, keep the lowest pane index.
    let mut host2 = multi_monitor_session();
    host2.overlay.panes[0].visible = true;
    host2.set_monitor_overlay_owner(0, Some(OverlayOwner::Pane(0)));
    host2.overlay.panes[2].visible = true;
    host2.set_monitor_overlay_owner(1, Some(OverlayOwner::Pane(2)));
    host2.focus.set(1);

    let mut a0 = PaneSlot::new(NormRect {
        x: 0,
        y: 0,
        w: 5_000,
        h: 10_000,
    });
    a0.monitor = 0;
    let mut a1 = PaneSlot::new(NormRect::FULL);
    a1.monitor = 1;
    let mut a2 = PaneSlot::new(NormRect {
        x: 5_000,
        y: 0,
        w: 5_000,
        h: 10_000,
    });
    a2.monitor = 0;
    host2
        .compositor
        .as_mut()
        .unwrap()
        .set_layout(LayoutPreset::Slots(vec![a0, a1, a2]));

    host2.reconcile_pane_overlay_monitors();
    assert!(
        host2.overlay.panes[0].visible,
        "lowest pane index wins when focus is not among colliding overlays"
    );
    assert!(
        !host2.overlay.panes[2].visible,
        "higher pane index colliding overlay must be hidden"
    );
}

/// Global Linux `Xft.dpi` from a docked 4K TV (200%) must clamp on a 1280×800 Steam Deck
/// screen so `ShellUi` retains >= 640 logical pixels of vertical room, while preserving
/// full 2.0x on the 4K TV, handheld couch zoom, and explicit `PEERPARTY_UI_SCALE`.
#[test]
fn unix_shell_dpi_scale_clamps_global_dpi_on_small_docked_display() {
    let tv_4k = MonitorBounds {
        x: 1280,
        y: 0,
        width: 3840,
        height: 2160,
        dpi: 192,
    };
    let deck_docked = MonitorBounds {
        x: 0,
        y: 0,
        width: 1280,
        height: 800,
        dpi: 192,
    };
    let deck_handheld = MonitorBounds {
        x: 0,
        y: 0,
        width: 1280,
        height: 800,
        dpi: 96,
    };
    let tv_1080_bogus_dpi = MonitorBounds {
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
        dpi: 288,
    };

    assert!((SessionHost::unix_shell_dpi_scale(tv_4k, false, None) - 2.0).abs() < 1e-4);
    assert!((SessionHost::unix_shell_dpi_scale(deck_docked, false, None) - 1.25).abs() < 1e-4);
    // Couch / SteamOS Game Mode matches `couch_target_ppp` 1:1 and ignores inflated EDID DPI.
    assert!((SessionHost::unix_shell_dpi_scale(deck_handheld, true, None) - 1.0).abs() < 1e-4);
    assert!((SessionHost::unix_shell_dpi_scale(deck_docked, true, None) - 1.0).abs() < 1e-4);
    assert!((SessionHost::unix_shell_dpi_scale(tv_1080_bogus_dpi, true, None) - 1.2).abs() < 1e-4);
    assert!((SessionHost::unix_shell_dpi_scale(tv_4k, true, None) - 2.0).abs() < 1e-4);
    assert!(
        (SessionHost::unix_shell_dpi_scale(deck_docked, false, Some("1.5")) - 1.5).abs() < 1e-4
    );

    // Verified per-output fractional DPI (Wayland wp_fractional_scale_v1 / zxdg_output_v1 /
    // KDE QT_SCREEN_SCALE_FACTORS) bypasses the global height clamp so mixed-DPI pairs
    // (e.g. a 1080p laptop at 175% beside a 4K TV at 200% or Deck at 100%) match 1:1.
    let laptop_1080_175 = MonitorBounds {
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
        dpi: 168,
    };
    let qhd_125 = MonitorBounds {
        x: 1920,
        y: 0,
        width: 2560,
        height: 1440,
        dpi: 120,
    };
    assert!(
        (SessionHost::unix_shell_dpi_scale_ex(laptop_1080_175, true, false, None) - 1.75).abs()
            < 1e-4
    );
    assert!((SessionHost::unix_shell_dpi_scale_ex(qhd_125, true, false, None) - 1.25).abs() < 1e-4);
    assert!(
        (SessionHost::unix_shell_dpi_scale_ex(deck_handheld, true, false, None) - 1.0).abs() < 1e-4
    );
}

#[test]
fn steamos_couch_shell_launch_and_controller_chord_parity() {
    let mut prefs = Prefs::default();
    assert_eq!(
        effective_chord(&prefs, false),
        0,
        "desktop default keeps chord off"
    );
    assert_eq!(
        effective_chord(&prefs, true),
        COUCH_DEFAULT_CHORD,
        "couch mode enables View+Menu chord"
    );
    assert_eq!(COUCH_DEFAULT_CHORD, pad::BACK | pad::START);

    prefs.hotkeys.chord = pad::LB | pad::RB;
    assert_eq!(
        effective_chord(&prefs, true),
        pad::LB | pad::RB,
        "explicit user chord overrides couch default"
    );
    assert_eq!(effective_chord(&prefs, false), pad::LB | pad::RB);

    // Unix/SteamOS split-screen sessions open the launching ShellUi automatically.
    assert!(should_open_launching_shell(false, true, true, true));
    assert!(!should_open_launching_shell(false, true, false, true));
    assert!(!should_open_launching_shell(false, true, true, false));
    assert!(!should_open_launching_shell(false, false, true, true));
    assert!(should_open_launching_shell(true, false, false, false));

    // Controller triggers in 2+ player single-monitor split screen open full ShellUi in couch mode,
    // while desktop multi-pane controller triggers continue opening per-pane Compact Overlay.
    assert!(should_open_full_shell_on_trigger(false, 0, 2, false, true));
    assert!(should_open_full_shell_on_trigger(false, 0, 4, false, true));
    assert!(!should_open_full_shell_on_trigger(
        false, 0, 2, false, false
    ));
    assert!(should_open_full_shell_on_trigger(false, 0, 2, true, false));
    assert!(should_open_full_shell_on_trigger(false, 0, 1, false, false));
    assert!(should_open_full_shell_on_trigger(false, 1, 1, false, true));
    assert!(!should_open_full_shell_on_trigger(
        false, 1, 1, false, false
    ));
    assert!(!should_open_full_shell_on_trigger(true, 0, 2, false, true));

    // Couch triggers on a secondary monitor must open ShellUi on that monitor (not Monitor 0).
    assert_eq!(
        full_shell_monitor_on_trigger(false, 1, 1, false, true),
        Some(1)
    );
    assert_eq!(
        full_shell_monitor_on_trigger(false, 0, 1, false, true),
        Some(0)
    );
    assert_eq!(
        full_shell_monitor_on_trigger(false, 1, 1, false, false),
        None
    );
    assert_eq!(full_shell_monitor_on_trigger(true, 1, 1, false, true), None);
}

/// When monitor reconciliation drops/recreates a secondary output after a bounds shift,
/// `reset_recreated_monitor_overlays()` clears that monitor's overlay owner and
/// `shell_last_gpu_mon` and dirties active panes so the new GPU gets a fresh font atlas.
#[test]
fn reset_recreated_monitor_overlays_clears_stale_owner_and_dirties_overlays() {
    let mut host = multi_monitor_session();
    host.set_monitor_overlay_owner(0, Some(OverlayOwner::Shell));
    host.set_monitor_overlay_owner(1, Some(OverlayOwner::Pane(1)));
    host.shell.last_gpu_mon = Some(1);
    host.overlay.panes[1].visible = true;
    host.overlay.panes[1].render.dirty = false;

    // Shift Monitor 1's origin (e.g., Monitor 0 resolution changed from 1920 to 2560).
    let shifted = vec![
        MonitorBounds {
            x: 0,
            y: 0,
            width: 2560,
            height: 1440,
            dpi: 96,
        },
        MonitorBounds {
            x: 2560,
            y: 0,
            width: 1920,
            height: 1080,
            dpi: 96,
        },
    ];
    assert!(
        host.compositor
            .as_mut()
            .unwrap()
            .reconcile_monitors(shifted)
    );
    let recreated = host.compositor.as_mut().unwrap().take_recreated_outputs();
    assert!(
        recreated.contains(&1),
        "shifted secondary monitor should be marked recreated: {recreated:?}"
    );
    assert!(
        !recreated.contains(&0),
        "Monitor 0 repositions in place without recreating: {recreated:?}"
    );

    host.shell.monitor = Some(1);
    host.shell.studio.active = true;
    host.shell.studio.active_monitor = 1;
    host.shell.studio.dirty = false;

    host.reset_recreated_monitor_overlays(&recreated, 2);
    assert_eq!(host.shell.monitor_overlay_owner[1], None);
    assert_eq!(host.shell.last_gpu_mon, None);
    assert!(
        host.shell.studio.dirty,
        "standalone LayoutStudio on recreated monitor must redraw"
    );
    assert!(
        host.overlay.panes[1].render.dirty,
        "open Compact Overlay on recreated monitor must re-upload snapshot"
    );
    assert_eq!(
        host.shell.monitor_overlay_owner[0],
        Some(OverlayOwner::Shell),
        "unrecreated Monitor 0 owner stays intact"
    );
}

/// Calling `open_shell_on()` for `ShellTab::Layout` while `ShellUi` is already open
/// retargets `shell_ui.studio.active_monitor` (and syncs the selected pane) when the
/// target monitor differs, while preserving toggle-close on the same monitor.
#[test]
fn open_shell_on_retargets_layout_monitor_when_already_open() {
    let _guard = InputTestGuard::lock();
    let mut host = multi_monitor_session();
    let slots = host.compositor.as_ref().unwrap().slots().to_vec();
    host.shell.monitor = Some(0);
    host.shell.ui.open(
        shell_ui::ShellTab::Players,
        slots,
        StudioSync::Full,
        false,
        (1920, 1080),
        1.0,
        1.0,
        None,
        0,
        true,
    );
    host.shell.ui.studio.active_monitor = 0;
    host.shell.ui.studio.selected = 0;

    // Switching from Players -> Layout targeting Monitor 1 retargets studio to Monitor 1.
    host.open_shell_on(
        1,
        Some(1),
        shell_ui::ShellTab::Layout,
        "Ctrl+Alt+E",
        true,
        false,
    );
    assert!(host.shell.ui.active);
    assert_eq!(host.shell.ui.tab, shell_ui::ShellTab::Layout);
    assert_eq!(host.shell.ui.studio.active_monitor, 1);
    assert_eq!(
        host.shell.ui.studio.selected, 1,
        "selected pane synced to Monitor 1"
    );

    // Re-invoking Layout with allow_toggle=true targeting Monitor 0 retargets instead of closing.
    host.open_shell_on(
        0,
        Some(0),
        shell_ui::ShellTab::Layout,
        "Ctrl+Alt+E",
        true,
        false,
    );
    assert!(
        host.shell.ui.active,
        "different target monitor retargets instead of closing"
    );
    assert_eq!(host.shell.ui.studio.active_monitor, 0);
    assert_eq!(
        host.shell.ui.studio.selected, 0,
        "selected pane synced to Monitor 0"
    );

    // Out-of-range monitor index clamps to mon_count - 1 (Monitor 1) and retargets when !allow_toggle.
    host.open_shell_on(9, None, shell_ui::ShellTab::Layout, "Guide", false, true);
    assert!(host.shell.ui.active);
    assert_eq!(host.shell.ui.studio.active_monitor, 1);
    assert_eq!(host.shell.ui.studio.selected, 1);

    // Same monitor with allow_toggle=false keeps the shell open.
    host.open_shell_on(1, None, shell_ui::ShellTab::Layout, "Guide", false, true);
    assert!(
        host.shell.ui.active,
        "Guide never closes shell on same monitor"
    );

    // Same monitor with allow_toggle=true preserves toggle-close behavior.
    host.open_shell_on(
        1,
        Some(1),
        shell_ui::ShellTab::Layout,
        "Ctrl+Alt+E",
        true,
        false,
    );
    assert!(
        !host.shell.ui.active,
        "same monitor with allow_toggle=true closes shell"
    );
}

/// Unplugging a middle monitor (M1) in a 3-monitor setup (`[M0, M1, M2]`) must remap
/// `shell_monitor`, `active_monitor`, `shell_last_gpu_mon`, and `monitor_overlay_owner`
/// for surviving M2 (`2 -> 1`), while closing `ShellUi` when it was hosted on vanished M1.
#[test]
fn apply_monitor_remap_tracks_surviving_monitor_and_closes_vanished_shell() {
    let mut host = multi_monitor_session();
    let slots = host.compositor.as_ref().unwrap().slots().to_vec();
    let remap = [Some(0), None, Some(1)]; // M0 -> 0, M1 vanished, M2 -> 1

    // Case 1: ShellUi open on surviving M2 (index 2) with Layout targeting M2.
    host.shell.monitor = Some(2);
    host.shell.last_gpu_mon = Some(2);
    host.set_monitor_overlay_owner(2, Some(OverlayOwner::Shell));
    host.shell.ui.open(
        shell_ui::ShellTab::Layout,
        slots.clone(),
        StudioSync::Full,
        false,
        (1920, 1080),
        1.0,
        1.0,
        None,
        2,
        true,
    );
    host.shell.ui.studio.active_monitor = 2;

    let (shell_gone, _) = host.apply_monitor_remap(Some(&remap), 2);
    assert!(!shell_gone, "surviving M2 must NOT falsely close ShellUi");
    assert_eq!(host.shell.monitor, Some(1), "shell_monitor remaps 2 -> 1");
    assert_eq!(
        host.shell.last_gpu_mon,
        Some(1),
        "shell_last_gpu_mon remaps 2 -> 1"
    );
    assert_eq!(
        host.shell.ui.studio.active_monitor, 1,
        "Layout active_monitor remaps 2 -> 1"
    );
    assert_eq!(
        host.shell.monitor_overlay_owner.get(1).copied().flatten(),
        Some(OverlayOwner::Shell)
    );

    // Case 2: ShellUi open on vanished M1 (index 1) must report gone instead of hijacking M2.
    host.shell.monitor = Some(1);
    host.shell.last_gpu_mon = Some(1);
    host.set_monitor_overlay_owner(1, Some(OverlayOwner::Shell));
    let (shell_gone, _) = host.apply_monitor_remap(Some(&remap), 2);
    assert!(
        shell_gone,
        "vanished M1 must close ShellUi instead of hijacking shifted M2"
    );
    assert_eq!(host.shell.last_gpu_mon, None);
}

struct InputTestGuard {
    _lock: std::sync::MutexGuard<'static, ()>,
}

impl InputTestGuard {
    fn lock() -> Self {
        Self {
            _lock: input::TEST_LOCK.lock(),
        }
    }
}

impl Drop for InputTestGuard {
    fn drop(&mut self) {
        input::capture(false);
        #[cfg(unix)]
        {
            input::set_capture_monitor(None);
            input::watch_hotkeys(&[]);
            input::clear_keys();
        }
        #[cfg(windows)]
        {
            input::set_local_fallback_monitor(None);
            input::release_local_state();
        }
        let _ = input::take();
        let _ = input::take_hotkey();
    }
}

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
            !nav.back,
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
            nav.back,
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
            peerparty_launcher_rt::launch_types::KbmDeviceBinding::Pinned(42);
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
        assert!(!nav.back && !nav.close);
        assert!(
            host.overlay.nav.esc_down.is_down()
                && host.overlay.nav.close_keys_down.as_array() == &[true; 4]
        );

        // Monitor-scoped local fallback keys still dismiss the Compact Overlay.
        input::push_local_key(0x1B, true);
        let (nav, _, _) = host.gather(0, pane_rect);
        assert!(nav.back, "local-fallback Esc still navigates back");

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
    use peerparty_launcher_input::stage::StageDevice;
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
    host.apply_shell_actions(vec![ShellAction::AssignInputDevice {
        target: 1,
        device: kb.clone(),
    }]);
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
    host.apply_shell_actions(vec![ShellAction::UnassignInputDevice {
        target: 1,
        device: kb,
    }]);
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
    host.apply_shell_actions(vec![ShellAction::SetLiveProfile {
        target: 1,
        profile: pinned_mouse,
    }]);
    assert!(host.input.routing.profiles[1].has_pinned_kbm());
    #[cfg(windows)]
    assert_eq!(
        input::local_fallback_monitor(),
        Some(0),
        "SetLiveProfile with pinned mouse arms local fallback"
    );

    // 4. Applying an auto preset clears pinned KB/M -> disarms local fallback.
    host.apply_shell_actions(vec![ShellAction::ApplyLivePreset(vec![
        InstanceInputs::auto(
        );
        3
    ])]);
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
    host.apply_shell_actions(vec![ShellAction::ApplyLivePreset(vec![
        InstanceInputs::auto(),
        pinned_kb,
        InstanceInputs::auto(),
    ])]);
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
    host.apply_shell_actions(vec![ShellAction::Studio(StudioAction::Commit(vec![
        s0, s1, s2,
    ]))]);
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
        slots,
        StudioSync::Full,
        false,
        (1920, 1080),
        1.0,
        1.0,
        None,
        0,
        true,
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
        inst.ring = super::ring::RingBlock::create_file(&std::env::temp_dir(), inst.pid);
    }
    host.perf.sync_frames.set(true);
    host.perf
        .fps_cap
        .set(peerparty_launcher_rt::launch_types::FpsCap::Divisor(2));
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
            .set(peerparty_launcher_rt::launch_types::FpsCap::Display);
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
    host.prefs.get_mut().toasts = false;
    host.maybe_show_overlay_hint_toast();
    assert!(!host.overlay.hint_shown);
    assert!(host.overlay.panes[0].overlay.toast_list().is_empty());

    // Multi-monitor (Pane 0 on M0, Panes 1 & 2 on M1): fires once on Pane 0 and once on
    // Pane 1, without duplicating onto sibling Pane 2 on the same monitor.
    host.prefs.get_mut().toasts = true;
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

#[test]
fn tick_wait_relaxes_idle_event_driven_compositor_and_clamps_active_timers() {
    let mut host = multi_monitor_session();
    host.prefs.get_mut().perf_hud = "off".into();
    let now = Instant::now();

    // Baseline idle compositor wait: 16 ms when XInput polling is active (Windows),
    // relaxed to 66 ms on event-driven Unix/Linux.
    if host.input.hub.uses_xinput_polling() {
        assert_eq!(host.tick_wait_at(false, now, true), 16);
    } else {
        assert_eq!(host.tick_wait_at(false, now, true), 66);
    }

    // Open overlay always keeps 60 Hz (16 ms).
    assert_eq!(host.tick_wait_at(true, now, true), 16);

    // Active chord hold clamps the idle deadline accurately.
    let chord_hold = if is_couch_session() {
        COUCH_CHORD_HOLD
    } else {
        CHORD_HOLD
    };
    host.overlay.panes[0].nav.chord = ChordState::Holding {
        since: now - (chord_hold - Duration::from_millis(20)),
    };
    let d = host
        .idle_compositor_deadline(now)
        .expect("chord hold deadline");
    assert_eq!(d.saturating_duration_since(now), Duration::from_millis(20));
    if !host.input.hub.uses_xinput_polling() {
        assert_eq!(host.tick_wait_at(false, now, true), 20);
    }
    host.overlay.panes[0].nav.chord = ChordState::Idle;

    // Close escalation timers (`CLOSE_WAIT` / `FORCE_CLOSE_WAIT`) clamp the idle wait.
    host.lifecycle.close.set(ClosePhase::Waiting {
        since: now - (CLOSE_WAIT - Duration::from_millis(15)),
    });
    assert_eq!(
        host.idle_compositor_deadline(now)
            .expect("close wait deadline")
            .saturating_duration_since(now),
        Duration::from_millis(15)
    );
    if !host.input.hub.uses_xinput_polling() {
        assert_eq!(host.tick_wait_at(false, now, true), 15);
    }
    host.lifecycle.close.set(ClosePhase::Escalated {
        at: now - (FORCE_CLOSE_WAIT - Duration::from_millis(10)),
    });
    assert_eq!(
        host.idle_compositor_deadline(now)
            .expect("force close deadline")
            .saturating_duration_since(now),
        Duration::from_millis(10)
    );
    if !host.input.hub.uses_xinput_polling() {
        assert_eq!(host.tick_wait_at(false, now, true), 10);
    }
    host.lifecycle.close.set(ClosePhase::Idle);

    // Active stagger spawn settle deadline clamps the idle wait.
    host.lifecycle.stagger.pending_spawns.push_back(3);
    host.lifecycle.stagger.spawner = Some(Box::new(|_, _, _, _| Err("stub".into())));
    host.lifecycle.stagger.mode = StaggerMode::Smart;
    host.lifecycle.stagger.ready_at =
        Some(now - (SMART_STAGGER_WINDOW_SETTLE - Duration::from_millis(25)));
    assert_eq!(
        host.idle_compositor_deadline(now)
            .expect("stagger settle deadline")
            .saturating_duration_since(now),
        Duration::from_millis(25)
    );
    if !host.input.hub.uses_xinput_polling() {
        assert_eq!(host.tick_wait_at(false, now, true), 25);
    }
    host.lifecycle.stagger.pending_spawns.clear();
    host.lifecycle.stagger.spawner = None;
    host.lifecycle.stagger.ready_at = None;

    // Active perf HUD (never sampled yet) clamps to `now` (1 ms floor).
    host.prefs.get_mut().perf_hud = "minimal".into();
    assert_eq!(host.idle_compositor_deadline(now), Some(now));
    if !host.input.hub.uses_xinput_polling() {
        assert_eq!(host.tick_wait_at(false, now, true), 1);
    }
    host.prefs.get_mut().perf_hud = "off".into();

    // Active toasts always keep 60 Hz (16 ms).
    host.overlay.panes[0].overlay.toast("Toast", "Detail");
    assert_eq!(host.tick_wait_at(false, now, true), 16);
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
    assert!(g1 > g0, "HookMsg::State must bump view_gen");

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
    assert!(g2 > g1, "HookMsg::Viewport must bump view_gen");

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
    assert!(g3 > g2, "HookMsg::Surface must bump view_gen");

    host.message(0, HookMsg::SurfaceCleared);
    let g4 = host.view_gen();
    assert!(g4 > g3, "HookMsg::SurfaceCleared must bump view_gen");

    host.set_focus_inner(1, false);
    let g5 = host.view_gen();
    assert!(g5 > g4, "focus change must bump view_gen");

    host.set_inputs(vec![
        SlotInput::KeyboardMouse,
        SlotInput::Controller,
        SlotInput::Controller,
    ]);
    let g6 = host.view_gen();
    assert!(g6 > g5, "input/seat change must bump view_gen");

    host.perf.auto_fps_cap.set(Some(40));
    let g7 = host.view_gen();
    assert!(g7 > g6, "setting auto_fps_cap must bump view_gen");
    host.clear_auto_fps_cap("test");
    let g8 = host.view_gen();
    assert!(g8 > g7, "clearing auto_fps_cap must bump view_gen");

    host.prefs.get_mut().perf_hud = "minimal".into();
    let g9 = host.view_gen();
    assert!(g9 > g8, "prefs mutation must bump view_gen");

    host.perf.priority_boost.set(true);
    let g10 = host.view_gen();
    assert!(g10 > g9, "priority_boost change must bump view_gen");

    host.lifecycle.close.set(ClosePhase::Waiting {
        since: Instant::now(),
    });
    let g11 = host.view_gen();
    assert!(g11 > g10, "close phase change must bump view_gen");

    host.instances[2].mark_gone();
    let g12 = host.view_gen();
    assert!(g12 > g11, "instance exit must bump view_gen");

    let _ = host.audio.get_mut().toggle_slot(0, 0);
    let g13 = host.view_gen();
    assert!(g13 > g12, "audio mutation must bump view_gen");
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
    let _ = host.build_studio_info();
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
    host.rebuild_seat_map();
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
    let initial_toasts = host.prefs.toasts;
    assert_eq!(host.prefs.view_rev(), rev0);

    // No-op edit does not bump rev.
    assert!(!host.prefs.edit_if(|_| false));
    assert_eq!(host.prefs.view_rev(), rev0);

    // Mutating edit bumps both PrefsState::view_rev and SessionHost::view_gen.
    assert!(host.prefs.edit_if(|p| {
        p.toasts = !initial_toasts;
        true
    }));
    assert_eq!(host.prefs.toasts, !initial_toasts);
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
        slots,
        StudioSync::Full,
        false,
        (1920, 1080),
        1.0,
        1.0,
        None,
        0,
        false,
    );
    assert!(host.shell.ui.is_visible());

    host.finish_shell_close("unit-test");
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
    host.apply_shell_actions(vec![shell_ui::ShellAction::CloseSession]);
    assert!(matches!(*host.lifecycle.close, ClosePhase::Waiting { .. }));
    assert!(host.lifecycle.close.is_closing());

    // Second CloseSession escalates Waiting -> Escalated.
    host.apply_shell_actions(vec![shell_ui::ShellAction::CloseSession]);
    assert!(matches!(
        *host.lifecycle.close,
        ClosePhase::Escalated { .. }
    ));
    assert!(host.lifecycle.close.is_closing());

    // Platform-neutral HUD shell actions dispatch cleanly on every OS.
    host.apply_shell_actions(vec![
        shell_ui::ShellAction::SetPerfHudMode(perf::PerfHudMode::Minimal),
        shell_ui::ShellAction::SetPerfHudGraph(true),
    ]);
    assert_eq!(host.prefs.perf_hud, "minimal");
    assert!(host.prefs.perf_hud_graph);
}

#[test]
fn handle_state_resets_sent_hotkeys_on_first_state_and_pid_handoff() {
    let mut host = multi_monitor_session();
    host.overlay.panes[0].sent_hotkeys = Some(vec![0x09]);

    // First state from a newly-connected hook must clear cached hotkeys so the
    // live pipe receives HostMsg::Hotkeys on the next tick.
    host.message(
        0,
        HookMsg::State(Json::parse(r#"{"t":"state","me":"Alice","pid":1001}"#).expect("json")),
    );
    assert!(
        host.overlay.panes[0].sent_hotkeys.is_none(),
        "first_state must clear pre-connect sent_hotkeys cache"
    );

    // Steady-state updates from the same PID keep the cached hotkeys intact.
    host.overlay.panes[0].sent_hotkeys = Some(vec![0x09]);
    host.message(
        0,
        HookMsg::State(Json::parse(r#"{"t":"state","me":"Alice","pid":1001}"#).expect("json")),
    );
    assert_eq!(
        host.overlay.panes[0].sent_hotkeys.as_deref(),
        Some(&[0x09][..])
    );

    // A bootstrapper -> game PID handoff must also clear cached hotkeys for the new process.
    host.message(
        0,
        HookMsg::State(Json::parse(r#"{"t":"state","me":"Alice","pid":2002}"#).expect("json")),
    );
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
    peerparty_launcher_rt::shell_state::set_unified_shell_mode(false);
    let args = vec!["--split-screen".into(), "next.exe".into()];
    host.apply_shell_actions(vec![shell_ui::ShellAction::SwitchGame(
        shell_ui::SwitchGameRequest {
            key: "next".into(),
            name: "Next".into(),
            args: args.clone(),
            split_players: 2,
            solo_slot: None,
        },
    )]);
    assert_eq!(host.lifecycle.pending_switch_args.as_ref(), Some(&args));
    assert!(matches!(*host.lifecycle.close, ClosePhase::Waiting { .. }));
}

#[test]
fn close_session_cancels_pending_switch_game_args() {
    let mut host = multi_monitor_session();
    peerparty_launcher_rt::shell_state::set_unified_shell_mode(false);
    host.apply_shell_actions(vec![shell_ui::ShellAction::SwitchGame(
        shell_ui::SwitchGameRequest {
            key: "next".into(),
            name: "Next".into(),
            args: vec!["--split-screen".into(), "next.exe".into()],
            split_players: 2,
            solo_slot: None,
        },
    )]);
    assert!(host.lifecycle.pending_switch_args.is_some());

    host.apply_shell_actions(vec![shell_ui::ShellAction::CloseSession]);
    assert!(host.lifecycle.pending_switch_args.is_none());
}
