use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use eframe::egui::{self, Pos2, Rect, pos2, vec2};
use peerparty_rt::i18n;
use peerparty_rt::store::{self, GameOptions, Settings};

use super::super::actions::{Plan, plan};
use super::super::{App, Category, PendingStart, Session, saves, theme};
use super::{SpawnOkBackend, game, noop_backend, sample};
use crate::IdleShellUi;
use crate::backend::{AppBackend, GameSource as Source};

/// Every card in the grid answers the pointer: hovered and clicked at its middle, it's
/// the one selected, with no game selected yet and with one (its page open) beside.
#[test]
fn every_card_in_the_grid_takes_a_click() {
    i18n::set("en");
    let ctx = egui::Context::default();
    theme::install_fonts(&ctx);
    let mut shell = IdleShellUi::new_desktop_with_scan(
        ctx.clone(),
        Settings {
            onboarded: true,
            ..Settings::default()
        },
        false,
        noop_backend(),
    );
    let names = [
        "Lantern Keep",
        "Orbit Couriers",
        "Moss and Mortar",
        "Tidewatch",
        "Paper Comets",
        "Glasshouse Derby",
        "Night Market Heist",
        "Cinder Valley",
        "Quiet Harbor",
        "Starfall Arcade",
        "Foxglove Rally",
        "Copper Lagoon",
        "Hollow Pines",
        "Sundial Run",
        "Velvet Circuit",
    ];
    {
        let app = shell.desktop_mut();
        app.lib.scanned = names.iter().map(|n| game(n, Source::Steam)).collect();
        app.lib.scanning = false;
        app.rebuild();
    }
    let mut frame = eframe::Frame::_new_kittest();
    let mut t = 0.0;
    for size in [vec2(1280.0, 800.0), vec2(2048.0, 1100.0)] {
        for start_selected in [false, true] {
            let first_exe = shell.desktop().lib.scanned[0].exe.clone();
            shell.desktop_mut().lib.selected = start_selected.then(|| store::key_of(&first_exe));
            let mut run = |shell: &mut IdleShellUi, events: Vec<egui::Event>| {
                t += 0.2;
                let input = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
                    time: Some(t),
                    events,
                    ..Default::default()
                };
                let mut out = ctx.run_ui(input, |ui| {
                    eframe::App::logic(shell, &ui.ctx().clone(), &mut frame);
                    eframe::App::ui(shell, ui, &mut frame);
                });
                out.textures_delta.clear();
            };
            for _ in 0..3 {
                run(&mut shell, vec![]);
            }
            let mut missed = Vec::new();
            let scanned = shell.desktop().lib.scanned.clone();
            for g in scanned {
                let key = store::key_of(&g.exe);
                if !start_selected {
                    shell.desktop_mut().lib.selected = None;
                }
                // Where it is now: a card not drawn this frame keeps an old place.
                let id = egui::Id::unique(("card-rect", key.as_str()));
                ctx.data_mut(|d| d.remove::<Rect>(id));
                run(&mut shell, vec![]);
                let Some(rect) = ctx.data(|d| d.get_temp::<Rect>(id)) else {
                    continue;
                };
                if rect.bottom() > size.y - 60.0 {
                    continue;
                }
                let at = rect.center();
                let click = |pressed| egui::Event::PointerButton {
                    pos: at,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                };
                run(&mut shell, vec![egui::Event::PointerMoved(at)]);
                let over = format!("{:?}", ctx.layer_id_at(at));
                run(&mut shell, vec![click(true)]);
                run(&mut shell, vec![click(false)]);
                run(
                    &mut shell,
                    vec![egui::Event::PointerMoved(pos2(1.0, size.y - 1.0))],
                );
                if shell.desktop().lib.selected.as_deref() != Some(key.as_str()) {
                    missed.push(format!("{} at {:?}: {over}", g.name, rect));
                }
            }
            assert!(
                missed.is_empty(),
                "{size:?}, selected first {start_selected}: no answer from {missed:#?}"
            );
        }
    }
}

/// Play's plan: with a copy running, exactly one copy more, with --multi-instance;
/// with nothing running and two players, the second copy later. The command a .bat
/// or the game's page shows has no --copy-saves.
#[test]
fn play_starts_one_copy_more() {
    let s = |v: &[&str]| v.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();
    let one = s(&[r"C:\g\a.exe"]);
    let two = s(&["--multi-instance", r"C:\g\a.exe"]);
    assert_eq!(
        plan(one.clone(), 1, false, false, false),
        Plan {
            now: one.clone(),
            later: None
        }
    );
    assert_eq!(
        plan(two.clone(), 2, false, false, false),
        Plan {
            now: two.clone(),
            later: Some(two.clone())
        }
    );
    for (cmd, players) in [(one.clone(), 1), (two.clone(), 2)] {
        assert_eq!(
            plan(cmd, players, false, true, false),
            Plan {
                now: two.clone(),
                later: None
            },
            "{players}"
        );
    }
    assert_eq!(
        plan(one.clone(), 1, false, true, true),
        Plan {
            now: one,
            later: None
        },
        "an Xbox app game: one copy"
    );
    // Split screen: one peerparty.exe runs all copies. Adding another copy while
    // running strips the split flags and launches one --multi-instance copy.
    let split = s(&[
        "--split-screen",
        "--instances",
        "3",
        "--layout",
        "top2",
        "--no-kbm",
        "--no-sync",
        "--render-scale",
        "75",
        "--no-upscale",
        "--fps",
        "60",
        "--no-vram-budget",
        "--no-cpu-balance",
        "--monitor",
        "2",
        r"C:\g\a.exe",
    ]);
    assert_eq!(
        plan(split.clone(), 3, true, false, false),
        Plan {
            now: split.clone(),
            later: None
        }
    );
    assert_eq!(
        plan(split, 3, true, true, false),
        Plan {
            now: two,
            later: None
        }
    );
    let ctx = egui::Context::default();
    let mut app = App::with(
        ctx,
        Settings {
            onboarded: true,
            ..Settings::default()
        },
        false,
        noop_backend(),
    );
    app.lib.scanned = sample();
    app.rebuild();
    let g = app.lib.entries[0].clone();
    let o = GameOptions {
        players: 2,
        ..GameOptions::default()
    };
    assert!(!app.command(&g, &o).iter().any(|a| a == "--copy-saves"));
    let o_split = GameOptions {
        players: 4,
        split_screen: true,
        split_layout: "vertical".into(),
        ..GameOptions::default()
    };
    let mut o_inputs = o_split.clone();
    o_inputs.set_split_input(1, "kbm");
    assert_eq!(
        o_inputs.split_inputs_arg().as_deref(),
        Some("auto,kbm,auto,auto")
    );
    assert_eq!(o_split.split_inputs_arg(), None, "all auto: no --inputs");
    o_inputs.players = 2;
    o_inputs.set_split_input(3, "pad");
    assert_eq!(
        o_inputs.split_inputs_arg().as_deref(),
        Some("auto,kbm"),
        "only the players there are"
    );
    let cmd = app.command(&g, &o_split);
    assert_eq!(
        &cmd[..5],
        ["--split-screen", "--instances", "4", "--layout", "vertical"]
    );
    assert!(!cmd.iter().any(|a| a == "--copy-saves"));
    // 3 players default to the 2+1 layout; --no-kbm is emitted only when no player
    // explicitly chose Keyboard and mouse.
    let o3 = GameOptions {
        players: 3,
        split_screen: true,
        split: peerparty_rt::store::SplitToggles {
            split_no_kbm: true,
            ..Default::default()
        },
        ..GameOptions::default()
    };
    let cmd3 = app.command(&g, &o3);
    assert_eq!(
        &cmd3[..6],
        [
            "--split-screen",
            "--instances",
            "3",
            "--layout",
            "top2",
            "--no-kbm"
        ]
    );
    let mut o3_kbm = o3.clone();
    o3_kbm.set_split_input(0, "kbm");
    assert!(!app.command(&g, &o3_kbm).iter().any(|a| a == "--no-kbm"));
}

/// Play with copy 2 waiting starts it now; Cancel drops it; and when the game's last
/// copy closes first, it isn't started on its own.
#[test]
fn a_waiting_copy_can_go_now_or_not() {
    i18n::set("en");
    let ctx = egui::Context::default();
    let mut settings = Settings {
        onboarded: true,
        after_launch: "keep".into(),
        ..Settings::default()
    };
    let mut app = App::with(ctx, settings.clone(), false, Arc::new(SpawnOkBackend));
    app.lib.scanned = sample();
    app.rebuild();
    let key = store::key_of(&app.lib.entries[0].exe);
    settings.games.insert(
        key.clone(),
        GameOptions {
            players: 2,
            ..GameOptions::default()
        },
    );
    app.settings.games = settings.games.clone();
    app.play(&key);
    assert_eq!(app.sessions.sessions.len(), 1);
    assert_eq!(app.sessions.pending.len(), 1);
    assert!(
        !app.sessions.pending[0]
            .args
            .iter()
            .any(|a| a == "--copy-saves")
    );
    // Too soon after the first: turned away. Then Play starts the waiting copy now.
    app.play(&key);
    assert_eq!(
        (app.sessions.sessions.len(), app.sessions.pending.len()),
        (1, 1)
    );
    let long_ago = Instant::now().checked_sub(Duration::from_secs(60)).unwrap();
    app.sessions.sessions[0].started = long_ago;
    app.play(&key);
    assert_eq!(
        (app.sessions.sessions.len(), app.sessions.pending.len()),
        (2, 0)
    );
    assert_eq!(app.sessions.sessions[1].player, 2);
    // Copies running with nothing pending: Play does not start another instance.
    app.sessions.sessions[1].started = long_ago;
    app.play(&key);
    assert_eq!(
        (app.sessions.sessions.len(), app.sessions.pending.len()),
        (2, 0)
    );
    // Cancel drops a waiting copy.
    app.sessions.pending.push(PendingStart {
        at: Instant::now() + Duration::from_secs(30),
        key: key.clone(),
        name: "x".into(),
        args: vec![],
        player: 4,
    });
    app.cancel_pending(&key);
    assert!(app.sessions.pending.is_empty());
    // The game's copies all close before copy 2's turn: it isn't started after.
    app.sessions.pending.push(PendingStart {
        at: Instant::now() + Duration::from_secs(30),
        key: key.clone(),
        name: "x".into(),
        args: vec![],
        player: 4,
    });
    for s in &app.sessions.sessions {
        app.sessions.ended_tx.send((s.id, Some(0))).unwrap();
    }
    app.tick();
    assert!(app.sessions.sessions.is_empty());
    assert!(
        app.sessions.pending.is_empty(),
        "nothing starts on its own after everything closed"
    );
}

/// A split-screen session counts all its players as running.
#[test]
fn a_sessions_players_are_all_running() {
    let ctx = egui::Context::default();
    let mut app = App::with(
        ctx,
        Settings {
            onboarded: true,
            ..Settings::default()
        },
        false,
        noop_backend(),
    );
    let at = Instant::now();
    app.sessions.sessions.push(Session {
        id: 3,
        key: "k".into(),
        name: "x".into(),
        player: 1,
        split_players: 3,
        started: at,
        started_wall: SystemTime::now(),
        user_closed: false,
        stderr: Arc::default(),
        pid: 0,
    });
    assert_eq!(app.sessions.running("k"), vec![1, 2, 3]);
}

#[test]
fn plan_strips_audio_split_flags_when_adding_copy_to_running_game() {
    let command: Vec<String> = [
        "--split-screen",
        "--instances",
        "2",
        "--layout",
        "horizontal",
        "--audio-per-display",
        "--audio-outputs",
        "dev-a,dev-b",
        "--set",
        "network=official",
        r"C:\Games\Sample\Sample.exe",
    ]
    .into_iter()
    .map(String::from)
    .collect();

    let planned = plan(command, 2, true, true, false);
    assert_eq!(
        planned,
        Plan {
            now: vec![
                "--multi-instance".into(),
                "--set".into(),
                "network=official".into(),
                r"C:\Games\Sample\Sample.exe".into(),
            ],
            later: None,
        }
    );
}

#[test]
fn play_solo_queues_switch_game_during_embedded_live_session() {
    let ctx = egui::Context::default();
    let mut app = App::with(
        ctx.clone(),
        Settings::default(),
        false,
        Arc::new(SpawnOkBackend),
    );
    app.lib.scanned = vec![game("Sample", Source::Steam)];
    app.rebuild();
    let key = app.lib.entry_key(0).to_string();
    app.shell.embedded_live_session = true;

    app.saves_op(&ctx, &key, saves::Op::PlaySolo(1));

    assert!(
        app.sessions.sessions.is_empty(),
        "play solo must not spawn a second process on top of an active embedded session"
    );
    let req = app
        .modals
        .pending_switch_game
        .as_ref()
        .expect("embedded play solo should queue a switch-game confirmation");
    assert_eq!(req.key, key);
    assert_eq!(req.split_players, 0);
    assert_eq!(req.solo_slot, Some(1));
    assert!(req.args.windows(2).any(|w| w == ["--player", "2"]));
}

#[test]
fn play_split_in_embedded_live_session_queues_switch_before_linux_handoff() {
    use std::sync::atomic::{AtomicBool, Ordering};

    struct HandoffSpyBackend(Arc<AtomicBool>);
    impl AppBackend for HandoffSpyBackend {
        fn linux_check_and_run_handoff(
            &self,
            _game_name: &str,
            _source: crate::backend::GameSource,
            _official_servers: bool,
            _exe: &std::path::Path,
            _args: &[String],
            _split_layout: &str,
            _split_custom_layout: &str,
            _split_monitor: u8,
            _split_companion: bool,
            _players: u8,
        ) -> Result<bool, crate::backend::BackendError> {
            self.0.store(true, Ordering::SeqCst);
            Ok(true)
        }
    }

    let handoff_called = Arc::new(AtomicBool::new(false));
    let ctx = egui::Context::default();
    let mut app = App::with(
        ctx,
        Settings::default(),
        false,
        Arc::new(HandoffSpyBackend(Arc::clone(&handoff_called))),
    );
    app.lib.scanned = vec![game("Sample", Source::Steam)];
    app.rebuild();
    let key = app.lib.entry_key(0).to_string();
    {
        let opts = app.settings.games.entry(key.clone()).or_default();
        opts.players = 2;
        opts.split_screen = true;
    }
    app.shell.embedded_live_session = true;

    app.play(&key);

    assert!(
        !handoff_called.load(Ordering::SeqCst),
        "embedded live session must confirm switch game before triggering SteamOS handoff"
    );
    let req = app
        .modals
        .pending_switch_game
        .as_ref()
        .expect("embedded split play should queue a switch-game confirmation");
    assert_eq!(req.key, key);
    assert_eq!(req.split_players, 2);
}

// Keep unused import check clean when Category is referenced elsewhere.
const _CAT: Option<Category> = None;
