use std::collections::HashMap;
#[cfg(windows)]
use std::path::Path;
use std::path::PathBuf;
#[cfg(windows)]
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use eframe::egui::{Pos2, Rect, pos2, vec2};

use super::app_actions::*;
use super::scan::{Game, Source};
use super::store::{GameOptions, Settings};
use super::*;
use crate::host::raster::{Canvas, Textures};
use crate::t;

fn game(name: &str, source: Source) -> Game {
    let exe = PathBuf::from(format!(r"C:\Games\{name}\{}.exe", name.replace(' ', "")));
    Game {
        name: name.into(),
        dir: exe.parent().unwrap().to_path_buf(),
        exe,
        source,
        cover: None,
        art: None,
    }
}

#[test]
fn the_window_remembers_its_place_and_keeps_it_through_maximize_and_minimize() {
    let mut info = egui::ViewportInfo::default();
    assert_eq!(window_place(None, &info), None, "not known yet");
    info.outer_rect = Some(Rect::from_min_size(pos2(100.4, 50.0), vec2(1408.0, 900.0)));
    info.inner_rect = Some(Rect::from_min_size(pos2(108.0, 81.0), vec2(1392.0, 861.0)));
    info.maximized = Some(false);
    let placed = window_place(None, &info).unwrap();
    assert_eq!(
        placed,
        store::WindowPlace {
            x: 100.0,
            y: 50.0,
            w: 1392.0,
            h: 861.0,
            maximized: false,
            dpi: None
        }
    );

    info.maximized = Some(true);
    info.outer_rect = Some(Rect::from_min_size(pos2(-8.0, -8.0), vec2(2768.0, 1120.0)));
    assert_eq!(
        window_place(Some(placed), &info),
        Some(store::WindowPlace {
            maximized: true,
            ..placed
        }),
        "the size to go back to stays"
    );

    info.minimized = Some(true);
    assert_eq!(
        window_place(Some(placed), &info),
        None,
        "a minimized window's place says nothing"
    );

    // Fullscreen (e.g. SteamOS Gaming Mode / couch fullscreen) never overwrites a saved desktop place.
    info.minimized = Some(false);
    info.maximized = Some(false);
    info.fullscreen = Some(true);
    info.outer_rect = Some(Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0)));
    info.inner_rect = Some(Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0)));
    assert_eq!(
        window_place(Some(placed), &info),
        None,
        "a fullscreen window's place says nothing"
    );
    assert_eq!(
        window_place(None, &info),
        None,
        "first-run fullscreen does not record a desktop place"
    );
    info.fullscreen = Some(false);

    // First run maximized (no prior saved place): remembers the default restore size.
    info.minimized = Some(false);
    info.maximized = Some(true);
    info.outer_rect = Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0)));
    assert_eq!(
        window_place(None, &info),
        Some(store::WindowPlace {
            x: 0.0,
            y: 0.0,
            w: DEFAULT_WINDOW_SIZE[0],
            h: DEFAULT_WINDOW_SIZE[1],
            maximized: true,
            dpi: None
        }),
        "first-run maximize keeps a sensible restore size"
    );

    // Non-maximized with native_pixels_per_point records logical DPI for mixed-DPI restoration.
    info.maximized = Some(false);
    info.native_pixels_per_point = Some(2.0);
    info.outer_rect = Some(Rect::from_min_size(pos2(1920.0, 0.0), vec2(640.0, 400.0)));
    info.inner_rect = Some(Rect::from_min_size(pos2(1920.0, 24.0), vec2(640.0, 376.0)));
    assert_eq!(
        window_place(None, &info),
        Some(store::WindowPlace {
            x: 1920.0,
            y: 0.0,
            w: 640.0,
            h: 376.0,
            maximized: false,
            dpi: Some(192)
        }),
        "native_pixels_per_point is persisted as DPI"
    );
}

#[test]
fn remember_window_clears_settling_on_fullscreen_and_skips_couch_mode() {
    let saved = store::WindowPlace {
        x: 120.0,
        y: 60.0,
        w: 1120.0,
        h: 680.0,
        maximized: false,
        dpi: Some(96),
    };
    let couch_rect = store::WindowPlace {
        x: 0.0,
        y: 0.0,
        w: 1280.0,
        h: 800.0,
        maximized: false,
        dpi: None,
    };
    let settled_at = Instant::now()
        .checked_sub(Duration::from_secs(2))
        .unwrap_or_else(Instant::now);
    let ctx = egui::Context::default();
    let mut app = App::with(
        ctx.clone(),
        Settings {
            onboarded: true,
            window: Some(saved),
            ..Settings::default()
        },
        false,
    );

    // Entering fullscreen clears any pending debounce and leaves the saved Desktop Mode place intact.
    app.window.settling = Some((couch_rect, settled_at));
    let mut raw = egui::RawInput::default();
    let vp = raw.viewports.entry(egui::ViewportId::ROOT).or_default();
    vp.outer_rect = Some(Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0)));
    vp.inner_rect = Some(Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0)));
    vp.fullscreen = Some(true);
    run_test_frame(&ctx, raw, |ui| app.remember_window(ui.ctx()));
    assert_eq!(app.settings.window, Some(saved));
    assert!(app.window.settling.is_none());

    // In non-Windows couch_mode, remember_window skips even if the compositor reports fullscreen=false.
    #[cfg(not(windows))]
    {
        app.window.couch_mode = true;
        app.window.settling = Some((couch_rect, settled_at));
        let mut raw = egui::RawInput::default();
        let vp = raw.viewports.entry(egui::ViewportId::ROOT).or_default();
        vp.outer_rect = Some(Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0)));
        vp.inner_rect = Some(Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0)));
        vp.fullscreen = Some(false);
        run_test_frame(&ctx, raw, |ui| app.remember_window(ui.ctx()));
        assert_eq!(app.settings.window, Some(saved));
        assert!(app.window.settling.is_none());
    }
}

#[test]
fn first_run_viewport_starts_maximized_and_preserves_saved_place() {
    // First run (no saved WindowPlace): maximized with a sensible 1080x700 restore size.
    let (vp, centered) =
        configure_viewport(egui::ViewportBuilder::default(), false, None, |_, _, _| {
            true
        });
    assert_eq!(vp.maximized, Some(true));
    assert_eq!(vp.inner_size, Some(vec2(1080.0, 700.0)));
    assert_eq!(vp.min_inner_size, Some(vec2(900.0, 560.0)));
    assert!(centered);

    // Couch mode: fullscreen borderless, not maximized, and small safe minimum size so
    // Gamescope never receives an oversized X11 PMinSize when native DPI > 1.0.
    let (vp, _) = configure_viewport(egui::ViewportBuilder::default(), true, None, |_, _, _| true);
    assert_eq!(vp.fullscreen, Some(true));
    assert_eq!(vp.decorations, Some(false));
    assert_eq!(vp.min_inner_size, Some(vec2(320.0, 240.0)));
    assert_ne!(vp.maximized, Some(true));

    // Saved non-maximized window on screen: restores exact place, forwards saved DPI, and stays unmaximized.
    let saved = store::WindowPlace {
        x: 120.0,
        y: 60.0,
        w: 1120.0,
        h: 680.0,
        maximized: false,
        dpi: Some(192),
    };
    let mut seen_dpi = None;
    let (vp, centered) = configure_viewport(
        egui::ViewportBuilder::default(),
        false,
        Some(saved),
        |_, _, dpi| {
            seen_dpi = dpi;
            true
        },
    );
    assert_eq!(seen_dpi, Some(192));
    assert_eq!(vp.maximized, Some(false));
    assert_eq!(vp.inner_size, Some(vec2(1120.0, 680.0)));
    assert_eq!(vp.position, Some(pos2(120.0, 60.0)));
    assert!(!centered);

    // Saved off-screen window: re-centred while preserving saved maximized state and clamped size.
    let saved_tiny = store::WindowPlace {
        x: 9999.0,
        y: 9999.0,
        w: 500.0,
        h: 400.0,
        maximized: true,
        dpi: None,
    };
    let (vp, centered) = configure_viewport(
        egui::ViewportBuilder::default(),
        false,
        Some(saved_tiny),
        |_, _, _| false,
    );
    assert_eq!(vp.maximized, Some(true));
    assert_eq!(vp.inner_size, Some(vec2(900.0, 560.0)));
    assert_eq!(vp.position, None);
    assert!(centered);
}

#[test]
fn a_reason_line_is_said_in_words_and_anything_else_is_shown_as_it_is() {
    let said = why_text(
        "peerparty: C:\\x.exe: The system cannot find the file specified. (os error 2)\npeerparty-why: missing\tC:\\x.exe\n",
    );
    assert_eq!(
        said.as_deref(),
        Some(t!("why.missing", path = "C:\\x.exe").as_str())
    );
    let said = why_text(
        "peerparty: game exited after 0.2 s with exit code 1 (0x00000001)\npeerparty-why: exit\t0x00000001\n",
    );
    assert_eq!(
        said.as_deref(),
        Some(t!("why.exit", code = "0x00000001").as_str())
    );
    // A reason this window doesn't know: the English line.
    assert_eq!(
        why_text("peerparty: something new\npeerparty-why: later\t\n").as_deref(),
        Some("something new")
    );
    assert_eq!(why_text("\n"), None);
}

/// A game whose found program changed (a tool beside it was taken for it before)
/// keeps its options and Hide; a game added by hand owns no folder.
#[cfg(windows)]
#[test]
fn options_follow_a_better_pick() {
    let found = PathBuf::from(r"C:\Games\Mallet Keep II\MK2.exe");
    let games = vec![
        Game {
            name: "Mallet Keep II".into(),
            dir: found.parent().unwrap().to_path_buf(),
            exe: found.clone(),
            source: Source::Folder,
            cover: None,
            art: None,
        },
        scan::loose(Path::new(r"C:\Loose\Thing.exe"), Source::Added),
    ];
    let old = store::key_of(Path::new(r"C:\Games\Mallet Keep II\EDITOR.exe"));
    let loose_tool = store::key_of(Path::new(r"C:\Loose\sub\Tool.exe"));
    let mut s = Settings::default();
    s.games.insert(
        old.clone(),
        GameOptions {
            players: 2,
            exe: Some(found.clone()),
            ..GameOptions::default()
        },
    );
    s.games.insert(
        loose_tool.clone(),
        GameOptions {
            players: 3,
            ..GameOptions::default()
        },
    );
    s.hidden.push(old.clone());
    assert_eq!(owner(&games, &old), Some(store::key_of(&found)));
    assert_eq!(
        owner(&games, &store::key_of(&found)),
        None,
        "a game's own program is its own"
    );
    assert_eq!(owner(&games, &loose_tool), None);
    assert!(rekey_moved(&mut s, &games));
    let o = &s.games[&store::key_of(&found)];
    assert_eq!(
        (o.players, o.exe.clone()),
        (2, None),
        "the pick by hand is now the one found"
    );
    assert!(!s.games.contains_key(&old));
    assert_eq!(s.games[&loose_tool].players, 3);
    assert_eq!(s.hidden, [store::key_of(&found)]);
    assert!(!rekey_moved(&mut s, &games), "once");
}

fn sample() -> Vec<Game> {
    [
        ("Lantern Keep", Source::Steam),
        ("Orbit Couriers", Source::Epic),
        ("Moss and Mortar", Source::Gog),
        ("Tidewatch", Source::Folder),
        ("Paper Comets", Source::Steam),
        ("Glasshouse Derby", Source::Xbox),
        ("Night Market Heist", Source::Folder),
        ("Cinder Valley", Source::Steam),
        ("Quiet Harbor", Source::Folder),
        ("Starfall Arcade", Source::Epic),
        ("Foxglove Rally", Source::Steam),
        ("Brick Signal", Source::Folder),
    ]
    .into_iter()
    .map(|(n, s)| game(n, s))
    .collect()
}

/// A search looks through All whatever filter is picked (Hidden searches the hidden
/// games), and picking another filter clears it.
#[test]
fn a_search_looks_through_all() {
    let ctx = egui::Context::default();
    let mut app = App::with(
        ctx,
        Settings {
            onboarded: true,
            ..Settings::default()
        },
        false,
    );
    app.lib.scanned = sample();
    app.rebuild();
    let names = |a: &App| {
        a.visible()
            .into_iter()
            .map(|i| a.lib.entries[i].name.clone())
            .collect::<Vec<_>>()
    };
    let tide = store::key_of(
        &app.lib
            .entries
            .iter()
            .find(|g| g.name == "Tidewatch")
            .unwrap()
            .exe,
    );
    app.lib.recent = HashMap::from([(tide.clone(), 1)]);
    app.lib.category = Category::Recent;
    assert_eq!(names(&app), ["Tidewatch"]);
    app.lib.search = "lantern".into();
    assert_eq!(app.lib.shown(), Category::All);
    assert_eq!(names(&app), ["Lantern Keep"], "found outside Recent");
    app.lib.category = Category::Source(Source::Epic);
    assert_eq!(names(&app), ["Lantern Keep"], "found outside Epic");
    app.lib.pick_category(Category::All);
    assert_eq!(app.lib.search, "lantern", "All keeps the search");
    app.lib.pick_category(Category::Recent);
    assert!(app.lib.search.is_empty(), "another filter clears it");
    assert_eq!(names(&app), ["Tidewatch"]);
    // Hidden: the search stays among the hidden games.
    app.settings.hidden.push(tide);
    app.lib.pick_category(Category::Hidden);
    app.lib.search = "tide".into();
    assert_eq!(names(&app), ["Tidewatch"]);
    app.lib.search = "lantern".into();
    assert!(names(&app).is_empty());
}

#[test]
fn bat_args_are_quoted_for_cmd_and_the_c_runtime() {
    assert_eq!(bat_arg("-windowed"), "-windowed");
    assert_eq!(bat_arg(""), r#""""#);
    assert_eq!(
        bat_arg(r"C:\Games\Rock & Stone\x.exe"),
        r#""C:\Games\Rock & Stone\x.exe""#
    );
    // A backslash before the closing quote is doubled; one not before a quote isn't.
    assert_eq!(bat_arg(r"-dir=C:\My Saves\"), r#""-dir=C:\My Saves\\""#);
    assert_eq!(bat_arg(r"C:\Saves\"), r"C:\Saves\");
    assert_eq!(bat_arg("100%"), "100%%");
    // A quote inside: escaped for the C runtime, and everything cmd would act on
    // (the quotes too) carries a caret.
    assert_eq!(bat_arg(r#"a"&x&"b"#), r#"^"a\^"^&x^&\^"b^""#);
    assert_eq!(bat_arg(r#"say \"hi\""#), r#"^"say \\\^"hi\\\^"^""#);
    // A line break would end the command; it is left out.
    assert_eq!(bat_arg("one\r\ntwo"), "onetwo");
    assert_eq!(bat_arg("a\tb"), "\"a\tb\"");
}

/// The test binary stands in for peerparty.exe in `a_bat_passes_its_arguments_intact`:
/// started with PEERPARTY_TEST_ARGV naming a folder, it writes the arguments it was
/// given there and exits, before the test harness would read them as test names.
#[cfg(windows)]
#[used]
#[unsafe(link_section = ".CRT$XCU")]
static ARGV_ECHO: extern "C" fn() = argv_echo;

#[cfg(windows)]
extern "C" fn argv_echo() {
    let Some(dir) = std::env::var_os("PEERPARTY_TEST_ARGV") else {
        return;
    };
    let args: Vec<String> = std::env::args().skip(1).collect();
    let path = Path::new(&dir).join(format!("{}.json", std::process::id()));
    let tmp = path.with_extension("tmp");
    let _ = std::fs::write(&tmp, serde_json::to_string(&args).unwrap_or_default())
        .and_then(|_| std::fs::rename(&tmp, &path));
    std::process::exit(0);
}

/// The .bat files the launcher writes, run by cmd: every argument arrives as it was
/// meant, in one start and in two (`start`), and nothing in a name or an argument
/// runs as a command of its own.
#[cfg(windows)]
#[test]
fn a_bat_passes_its_arguments_intact() {
    use std::os::windows::process::CommandExt;
    let dir = std::env::temp_dir().join(format!("peerparty-bat-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let marker = dir.join("ran.txt");
    let inject = format!("echo x>{}", marker.display());
    assert!(
        !marker.display().to_string().contains(' '),
        "the test folder has a space in it: {}",
        marker.display()
    );
    let exe = std::env::current_exe().unwrap();
    let cases: Vec<Vec<String>> = vec![
        vec![r"C:\Games\Lantern Keep\LanternKeep.exe".into()],
        vec![r"C:\Games\Rock & Stone\x.exe".into(), "-windowed".into()],
        vec![
            r"C:\Games\x.exe".into(),
            r"-savedir=C:\My Saves\".into(),
            "-next".into(),
        ],
        vec![
            r"C:\Games\x.exe".into(),
            r"C:\Saves\".into(),
            r"\\server\share\".into(),
        ],
        vec![r"C:\Games\x.exe".into(), format!(r#"a"&{inject}&"b"#)],
        vec![
            r"C:\Games\x.exe".into(),
            format!(r#"-name="a" & {inject} & rem ""#),
        ],
        vec![
            r"C:\Games\x.exe".into(),
            r#"say \"hi\" \\"#.into(),
            r#"end\""#.into(),
            "\"".into(),
        ],
        vec![
            r"C:\Games\x.exe".into(),
            "%USERNAME%".into(),
            "100%".into(),
            "%".into(),
            "".into(),
        ],
        vec![
            r"C:\Games\x.exe".into(),
            "^caret^".into(),
            "(paren)".into(),
            "<in>|out".into(),
            "!bang!".into(),
            "a,b;c=d".into(),
        ],
        vec![
            r"C:\Games\Nachtmarkt Größe\名前.exe".into(),
            "tab\there".into(),
        ],
    ];
    let bat = dir.join("start.bat");
    for (i, args) in cases.iter().enumerate() {
        for second in [None, Some(0)] {
            std::fs::write(
                &bat,
                bat_file(
                    &format!("Rock & {inject} ^ 100%"),
                    &bat_text(&exe.display().to_string()),
                    args,
                    second,
                ),
            )
            .unwrap();
            // Copies made with `start` run on their own: wait for both.
            let want = if second.is_some() { 2 } else { 1 };
            // Windows now and then fails to start a process while the other tests
            // start theirs (0xC0000142, a DLL's start-up failed): that copy is
            // missing, not wrong, and the case is run again. A wrong argument or a
            // command that ran fails at once.
            for attempt in 1..=3 {
                let out = dir.join(format!("out-{i}-{}-{attempt}", second.is_some()));
                std::fs::create_dir_all(&out).unwrap();
                // With no console of its own: a console made for each run costs
                // seconds on some PCs.
                let status = Command::new("cmd")
                    .creation_flags(0x0800_0000)
                    .args(["/d", "/c"])
                    .arg(&bat)
                    .env("PEERPARTY_TEST_ARGV", &out)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .unwrap();
                let until = Instant::now() + Duration::from_secs(10);
                let got = loop {
                    let got: Vec<PathBuf> = std::fs::read_dir(&out)
                        .unwrap()
                        .flatten()
                        .map(|e| e.path())
                        .filter(|p| p.extension().is_some_and(|x| x == "json"))
                        .collect();
                    if got.len() >= want || Instant::now() > until {
                        break got;
                    }
                    std::thread::sleep(Duration::from_millis(50));
                };
                for p in &got {
                    let seen: Vec<String> =
                        serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap();
                    assert_eq!(&seen, args, "case {i} ({second:?})");
                }
                assert!(
                    !marker.exists(),
                    "case {i} ({second:?}): an argument ran as a command"
                );
                if status.success() && got.len() == want {
                    break;
                }
                assert!(
                    attempt < 3,
                    "case {i} ({second:?}): cmd exited with {status}, {} of {want} copies started",
                    got.len()
                );
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Draws the window in a few states to PNGs (in PEERPARTY_PREVIEW_DIR, when set),
/// through the overlay's software renderer, and checks each draws something.
/// A problem's snack stays until it's clicked; a good one goes by itself.
#[test]
fn a_problem_stays_until_dismissed() {
    crate::i18n::set("en");
    let ctx = egui::Context::default();
    theme::install_fonts(&ctx);
    let mut app = App::with(
        ctx.clone(),
        Settings {
            onboarded: true,
            ..Settings::default()
        },
        false,
    );
    let mut frame = eframe::Frame::_new_kittest();
    let mut t = 0.0;
    let mut run = |app: &mut App, events: Vec<egui::Event>| {
        t += 0.5;
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0))),
            time: Some(t),
            events,
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| {
            eframe::App::logic(app, &ui.ctx().clone(), &mut frame);
            eframe::App::ui(app, ui, &mut frame);
        });
        out.textures_delta.clear();
    };
    let long_ago = Instant::now()
        .checked_sub(Duration::from_secs(120))
        .unwrap();
    app.say("saved", true);
    app.modals.snack.as_mut().unwrap().at = long_ago;
    run(&mut app, vec![]);
    assert!(
        app.modals.snack.is_none(),
        "a good snack goes after a while"
    );
    app.say("couldn't fix the firewall", false);
    app.modals.snack.as_mut().unwrap().at = long_ago;
    run(&mut app, vec![]);
    run(&mut app, vec![]);
    assert!(app.modals.snack.is_some(), "a problem stays");
    let rect: Rect = ctx
        .data(|d| d.get_temp(egui::Id::unique("snack-rect")))
        .unwrap();
    let at = rect.right_center() - vec2(20.0, 0.0);
    let click = |pressed| egui::Event::PointerButton {
        pos: at,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    run(&mut app, vec![egui::Event::PointerMoved(at), click(true)]);
    run(&mut app, vec![click(false)]);
    assert!(app.modals.snack.is_none(), "a click dismisses it");
}

/// Every card in the grid answers the pointer: hovered and clicked at its middle, it's
/// the one selected, with no game selected yet and with one (its page open) beside.
#[test]
fn every_card_in_the_grid_takes_a_click() {
    crate::i18n::set("en");
    let ctx = egui::Context::default();
    theme::install_fonts(&ctx);
    let mut app = App::with(
        ctx.clone(),
        Settings {
            onboarded: true,
            ..Settings::default()
        },
        false,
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
    app.lib.scanned = names.iter().map(|n| game(n, Source::Steam)).collect();
    app.lib.scanning = false;
    app.rebuild();
    let mut frame = eframe::Frame::_new_kittest();
    let mut t = 0.0;
    for size in [vec2(1280.0, 800.0), vec2(2048.0, 1100.0)] {
        for start_selected in [false, true] {
            app.lib.selected = start_selected.then(|| store::key_of(&app.lib.scanned[0].exe));
            let mut run = |app: &mut App, events: Vec<egui::Event>| {
                t += 0.2;
                let input = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
                    time: Some(t),
                    events,
                    ..Default::default()
                };
                let mut out = ctx.run_ui(input, |ui| {
                    eframe::App::logic(app, &ui.ctx().clone(), &mut frame);
                    eframe::App::ui(app, ui, &mut frame);
                });
                out.textures_delta.clear();
            };
            for _ in 0..3 {
                run(&mut app, vec![]);
            }
            let mut missed = Vec::new();
            for g in app.lib.scanned.clone() {
                let key = store::key_of(&g.exe);
                if !start_selected {
                    app.lib.selected = None;
                }
                // Where it is now: a card not drawn this frame keeps an old place.
                let id = egui::Id::unique(("card-rect", key.as_str()));
                ctx.data_mut(|d| d.remove::<Rect>(id));
                run(&mut app, vec![]);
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
                run(&mut app, vec![egui::Event::PointerMoved(at)]);
                let over = format!("{:?}", ctx.layer_id_at(at));
                run(&mut app, vec![click(true)]);
                run(&mut app, vec![click(false)]);
                run(
                    &mut app,
                    vec![egui::Event::PointerMoved(pos2(1.0, size.y - 1.0))],
                );
                if app.lib.selected.as_deref() != Some(key.as_str()) {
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
    let s = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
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
        split_no_kbm: true,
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
#[cfg(windows)]
#[test]
fn a_waiting_copy_can_go_now_or_not() {
    crate::i18n::set("en");
    let ctx = egui::Context::default();
    let mut settings = Settings {
        onboarded: true,
        after_launch: "keep".into(),
        ..Settings::default()
    };
    let mut app = App::with(ctx.clone(), settings.clone(), false);
    app.lib.scanned = sample();
    app.rebuild();
    // Something harmless in peerparty.exe's place: it exits at once.
    app.sessions.peerparty = PathBuf::from(r"C:\Windows\System32\where.exe");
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
fn window_renders() {
    let dir = std::env::var_os("PEERPARTY_PREVIEW_DIR");
    crate::i18n::set(&std::env::var("PEERPARTY_LANG").unwrap_or_else(|_| "en".into()));
    let ctx = egui::Context::default();
    theme::install_fonts(&ctx);
    theme::apply(&ctx);
    let mut settings = Settings {
        onboarded: true,
        ..Settings::default()
    };
    settings.prefs.room = peerparty_core::inet::RoomCode::generate().to_string();
    let mut app = App::with(ctx.clone(), settings, false);
    app.checks.firewall = crate::firewall::Checker::letting_everything_in();
    app.lib.scanned = sample();
    app.rebuild();
    app.lib.category = Category::All;
    let (w, h) = std::env::var("PEERPARTY_PREVIEW_SIZE")
        .ok()
        .and_then(|s| {
            s.split_once('x')
                .and_then(|(a, b)| Some((a.parse().ok()?, b.parse().ok()?)))
        })
        .unwrap_or((1440usize, 900usize));
    let mut tex = Textures::default();
    let mut frame = eframe::Frame::_new_kittest();
    let mut t = 0.0;
    let scenes: [(&str, &dyn Fn(&mut App)); 17] = [
        ("library", &|a: &mut App| a.lib.selected = None),
        ("game", &|a: &mut App| {
            a.lib.selected = Some(store::key_of(&a.lib.entries[3].exe))
        }),
        ("together", &|a: &mut App| {
            a.open_view(View::Together, false)
        }),
        ("settings", &|a: &mut App| {
            a.open_view(View::Settings, false)
        }),
        ("settings-overlay", &|a: &mut App| {
            a.views.settings_tab = settings::Tab::Overlay
        }),
        ("welcome", &|a: &mut App| {
            a.views.current = View::Library;
            a.modals.welcome = Some(welcome::Welcome::new(&a.settings.prefs));
        }),
        ("welcome-who", &|a: &mut App| {
            let w = a.modals.welcome.as_mut().unwrap();
            w.step = welcome::WelcomeStep::Who;
            w.preview_choices(true, true, false);
        }),
        ("welcome-done", &|a: &mut App| {
            a.modals.welcome.as_mut().unwrap().step = welcome::WelcomeStep::Done
        }),
        ("list", &|a: &mut App| {
            a.modals.welcome = None;
            a.settings.list_view = true;
            a.nav.pad_mode = true;
        }),
        ("game-two", &|a: &mut App| {
            a.settings.list_view = false;
            a.nav.pad_mode = false;
            let key = store::key_of(&a.lib.entries[3].exe);
            a.settings.games.insert(
                key.clone(),
                GameOptions {
                    players: 2,
                    ..GameOptions::default()
                },
            );
            a.lib.selected = Some(key);
        }),
        ("game-saves", &|a: &mut App| {
            // A game that isn't an Xbox app's, two players: its Saves card.
            let key = store::key_of(&a.lib.entries[0].exe);
            a.settings.games.insert(
                key.clone(),
                GameOptions {
                    players: 2,
                    split_screen: true,
                    seed_saves: true,
                    ..GameOptions::default()
                },
            );
            a.lib.selected = Some(key);
        }),
        ("game-split", &|a: &mut App| {
            // Three players (their layouts don't fit a row) in a game that isn't an
            // Xbox app's.
            let key = store::key_of(&a.lib.entries[1].exe);
            a.settings.games.insert(
                key.clone(),
                GameOptions {
                    players: 3,
                    split_screen: true,
                    split_layout: "top2".into(),
                    ..GameOptions::default()
                },
            );
            a.lib.selected = Some(key);
        }),
        ("game-official", &|a: &mut App| {
            // Official Servers picked: the network switch on its second option, and
            // where online play goes in place of who can join.
            let key = store::key_of(&a.lib.entries[3].exe);
            a.settings.games.insert(
                key.clone(),
                GameOptions {
                    official_servers: true,
                    ..GameOptions::default()
                },
            );
            a.lib.selected = Some(key);
        }),
        ("game-waiting", &|a: &mut App| {
            let key = store::key_of(&a.lib.entries[3].exe);
            a.settings.games.remove(&key);
            let name = a.lib.entries[3].name.clone();
            a.sessions.sessions.push(Session {
                id: 9_999,
                key: key.clone(),
                name: name.clone(),
                player: 1,
                split_players: 0,
                started: Instant::now(),
                started_wall: SystemTime::now(),
                user_closed: false,
                stderr: Arc::default(),
                pid: 0,
            });
            a.sessions.pending.push(PendingStart {
                at: Instant::now() + Duration::from_secs(9),
                key,
                name,
                args: vec![],
                player: 2,
            });
        }),
        ("game-another", &|a: &mut App| {
            a.sessions.pending.clear();
            let key = store::key_of(&a.lib.entries[3].exe);
            a.settings.games.insert(
                key,
                GameOptions {
                    players: 1,
                    ..GameOptions::default()
                },
            );
        }),
        ("settings-update", &|a: &mut App| {
            a.sessions.sessions.clear();
            a.lib.selected = None;
            a.open_view(View::Settings, false);
            a.views.settings_tab = settings::Tab::About;
            crate::update::preview();
        }),
        ("settings-help", &|a: &mut App| {
            a.open_view(View::Settings, false);
            a.views.settings_tab = settings::Tab::Help;
        }),
    ];
    for (name, set) in scenes {
        set(&mut app);
        let mut canvas = Canvas::new(w, h);
        for i in 0..4 {
            t += 0.4;
            let mut events = Vec::new();
            if name == "library" || name == "game" {
                // The pointer over the second card, for its light.
                events.push(egui::Event::PointerMoved(pos2(520.0, 230.0)));
            }
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(
                    Pos2::ZERO,
                    egui::vec2(w as f32, h as f32),
                )),
                time: Some(t),
                focused: i == 0,
                events,
                ..Default::default()
            };
            let out = ctx.run_ui(input, |ui| {
                eframe::App::logic(&mut app, &ui.ctx().clone(), &mut frame);
                eframe::App::ui(&mut app, ui, &mut frame);
            });
            tex.apply(out.textures_delta);
            // The frames before the last settle layout and animations; only the last
            // is looked at, so only it is drawn (drawing all four took most of the
            // test's time, unoptimized).
            if i < 3 {
                continue;
            }
            let prims = ctx.tessellate(out.shapes, out.pixels_per_point);
            canvas.clear(theme::BG);
            tex.draw(&mut canvas, &prims, out.pixels_per_point, (0.0, 0.0));
        }
        let lit = canvas.px.iter().filter(|p| (**p & 0xff_ffff) != 0).count();
        assert!(lit > 100_000, "{name} drew {lit} pixels");
        if let Some(d) = &dir {
            let rgba: Vec<u8> = canvas
                .px
                .iter()
                .flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8, 255])
                .collect();
            image::RgbaImage::from_raw(w as u32, h as u32, rgba)
                .unwrap()
                .save(std::path::Path::new(d).join(format!("window-{name}.png")))
                .unwrap();
        }
    }
}

/// An abstract cover for a made-up game, drawn in code: a sky, a sun, stars at night
/// and layered hills, `seed` picking the colours and shapes.
fn cover_art(seed: u32) -> image::RgbaImage {
    let (w, h) = (600u32, 900u32);
    let palettes: [([u8; 3], [u8; 3], [u8; 3], bool); 6] = [
        ([20, 24, 60], [240, 140, 80], [60, 30, 70], false),
        ([8, 10, 30], [40, 50, 110], [20, 24, 50], true),
        ([120, 190, 230], [250, 230, 200], [70, 130, 80], false),
        ([60, 20, 80], [240, 90, 130], [40, 15, 50], true),
        ([30, 70, 90], [200, 240, 230], [20, 60, 70], false),
        ([90, 40, 20], [250, 200, 120], [70, 35, 25], false),
    ];
    let (top, horizon, ground, stars) = palettes[(seed % 6) as usize];
    let mix = |a: [u8; 3], b: [u8; 3], t: f32| -> [u8; 3] {
        [0, 1, 2].map(|i| {
            (f32::from(a[i]) + (f32::from(b[i]) - f32::from(a[i])) * t.clamp(0.0, 1.0)) as u8
        })
    };
    let sun = (
        150.0 + (seed * 97 % 300) as f32,
        230.0 + (seed * 53 % 200) as f32,
        50.0 + (seed * 31 % 50) as f32,
    );
    let mut img = image::RgbaImage::new(w, h);
    for y in 0..h {
        for x in 0..w {
            let (fx, fy) = (x as f32, y as f32 / h as f32);
            let mut c = mix(top, horizon, fy / 0.65);
            let d = ((fx - sun.0).powi(2) + (y as f32 - sun.1).powi(2)).sqrt();
            c = if d < sun.2 {
                mix(c, [255, 245, 220], 0.9)
            } else {
                mix(c, horizon, (1.0 - (d - sun.2) / 220.0).max(0.0) * 0.5)
            };
            if stars
                && fy < 0.5
                && (x.wrapping_mul(73_856_093)
                    ^ y.wrapping_mul(19_349_663)
                    ^ seed.wrapping_mul(83_492_791))
                    % 1000
                    < 2
            {
                c = [230, 230, 255];
            }
            for layer in 0..3 {
                let l = layer as f32;
                let (base, amp, freq, phase) = (
                    0.55 + l * 0.12,
                    0.06 - l * 0.012,
                    0.008 + l * 0.005 + (seed % 5) as f32 * 0.001,
                    seed as f32 * 1.7 + l,
                );
                let hill = (base
                    + amp * (fx * freq + phase).sin()
                    + amp * 0.5 * (fx * freq * 2.3 + phase * 0.7).sin())
                    * h as f32;
                if y as f32 > hill {
                    c = mix(ground, [5, 5, 10], l * 0.3 + (fy - 0.55).max(0.0));
                }
            }
            img.put_pixel(x, y, image::Rgba([c[0], c[1], c[2], 255]));
        }
    }
    img
}

/// A screenshot of the launcher for docs and reviews (launcher.png): made-up games with
/// covers drawn in code, a made-up player, one game selected. Run by hand:
/// `PEERPARTY_PREVIEW_DIR=<dir> cargo test -p peerparty readme_ -- --ignored`.
#[test]
#[ignore = "makes the README's screenshots; run by hand with PEERPARTY_PREVIEW_DIR"]
fn readme_launcher_screenshot() {
    let Some(dir) = std::env::var_os("PEERPARTY_PREVIEW_DIR") else {
        return;
    };
    crate::i18n::set("en");
    let ctx = egui::Context::default();
    covers::install(&ctx);
    theme::install_fonts(&ctx);
    theme::apply(&ctx);
    let covers = std::env::temp_dir().join("peerparty-readme-covers");
    std::fs::create_dir_all(&covers).unwrap();
    let mut games = sample();
    for (i, g) in games.iter_mut().enumerate() {
        let p = covers.join(format!("{i}.png"));
        cover_art(i as u32).save(&p).unwrap();
        g.cover = Some(p);
    }
    let mut settings = Settings {
        onboarded: true,
        ..Settings::default()
    };
    settings.prefs.name = "Robin".into();
    settings.prefs.room = peerparty_core::inet::RoomCode::generate().to_string();
    settings.prefs.public = true;
    let mut app = App::with(ctx.clone(), settings, false);
    app.checks.firewall = crate::firewall::Checker::letting_everything_in();
    app.lib.scanned = games;
    app.rebuild();
    app.lib.category = Category::All;
    app.lib.selected = app
        .lib
        .entries
        .iter()
        .find(|g| g.name == "Cinder Valley")
        .map(|g| store::key_of(&g.exe));
    let (w, h) = (1440usize, 900usize);
    let (mut tex, mut frame) = (Textures::default(), eframe::Frame::_new_kittest());
    let mut canvas = Canvas::new(w, h);
    // The covers load on a thread of their own: frames until they're in.
    for i in 0..60 {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(
                Pos2::ZERO,
                egui::vec2(w as f32, h as f32),
            )),
            time: Some(f64::from(i) * 0.4),
            ..Default::default()
        };
        let out = ctx.run_ui(input, |ui| {
            eframe::App::logic(&mut app, &ui.ctx().clone(), &mut frame);
            eframe::App::ui(&mut app, ui, &mut frame);
        });
        tex.apply(out.textures_delta);
        if i == 59 {
            let prims = ctx.tessellate(out.shapes, out.pixels_per_point);
            canvas.clear(theme::BG);
            tex.draw(&mut canvas, &prims, out.pixels_per_point, (0.0, 0.0));
        } else {
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
    }
    let rgb: Vec<u8> = canvas
        .px
        .iter()
        .flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8])
        .collect();
    image::RgbImage::from_raw(w as u32, h as u32, rgb)
        .unwrap()
        .save(std::path::Path::new(&dir).join("launcher.png"))
        .unwrap();
}

#[test]
fn steamos_prompt_state_and_ui_renders() {
    let dir = std::env::var_os("PEERPARTY_PREVIEW_DIR");
    crate::i18n::set("en");
    let ctx = egui::Context::default();
    theme::install_fonts(&ctx);
    theme::apply(&ctx);

    let mut settings = Settings {
        onboarded: true,
        ..Settings::default()
    };
    assert!(!settings.steamos_prompt_dismissed);
    let mut app = App::with(ctx.clone(), settings.clone(), false);
    app.checks.firewall = crate::firewall::Checker::letting_everything_in();
    app.lib.scanned = sample();
    app.rebuild();
    app.lib.category = Category::All;

    // Not on SteamOS -> hidden.
    assert!(!app.show_steamos_prompt());

    // On SteamOS, not registered, not dismissed -> shown.
    app.steamos.on_steamos = true;
    app.steamos.show_settings_card = true;
    assert!(app.show_steamos_prompt());

    // Deferred ("Not now") -> hidden for this session.
    app.steamos.install = SteamOsInstall::Deferred;
    assert!(!app.show_steamos_prompt());
    app.steamos.install = SteamOsInstall::Unregistered;

    // Dismissed ("Don't ask again") for the current build -> hidden and persists via serde.
    app.settings.steamos_prompt_dismissed = true;
    app.settings.steamos_prompt_dismissed_version = Some(crate::steamos::current_build_id());
    assert!(!app.show_steamos_prompt());
    let json = serde_json::to_string(&app.settings).unwrap();
    let roundtrip: Settings = serde_json::from_str(&json).unwrap();
    assert!(roundtrip.steamos_prompt_dismissed);
    assert_eq!(
        roundtrip.steamos_prompt_dismissed_version.as_deref(),
        Some(crate::steamos::current_build_id().as_str())
    );
    let legacy: Settings = serde_json::from_str("{}").unwrap();
    assert!(!legacy.steamos_prompt_dismissed);
    assert_eq!(legacy.steamos_prompt_dismissed_version, None);

    // Dismissed on an older/different build (or legacy unstamped dismissal) -> re-shown.
    app.settings.steamos_prompt_dismissed_version = Some("v0.0.1-old".into());
    assert!(app.show_steamos_prompt());
    app.settings.steamos_prompt_dismissed_version = None;
    assert!(app.show_steamos_prompt());

    // Already registered -> hidden even if not dismissed.
    app.settings.steamos_prompt_dismissed = false;
    app.settings.steamos_prompt_dismissed_version = None;
    app.steamos.install = SteamOsInstall::Registered;
    assert!(!app.show_steamos_prompt());

    // Render Library with SteamOS prompt banner and Settings > General with SteamOS card.
    app.steamos.install = SteamOsInstall::Unregistered;
    assert!(app.show_steamos_prompt());

    let (w, h) = (1440usize, 900usize);
    let mut tex = Textures::default();
    let mut frame = eframe::Frame::_new_kittest();
    let mut t = 0.0;
    for (name, view) in [
        ("steamos-prompt", View::Library),
        ("steamos-settings", View::Settings),
    ] {
        app.open_view(view, false);
        app.views.settings_tab = settings::Tab::General;
        let mut canvas = Canvas::new(w, h);
        for i in 0..4 {
            t += 0.4;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(
                    Pos2::ZERO,
                    egui::vec2(w as f32, h as f32),
                )),
                time: Some(t),
                focused: i == 0,
                ..Default::default()
            };
            let out = ctx.run_ui(input, |ui| {
                eframe::App::logic(&mut app, &ui.ctx().clone(), &mut frame);
                eframe::App::ui(&mut app, ui, &mut frame);
            });
            tex.apply(out.textures_delta);
            if i == 3 {
                let prims = ctx.tessellate(out.shapes, out.pixels_per_point);
                canvas.clear(theme::BG);
                tex.draw(&mut canvas, &prims, out.pixels_per_point, (0.0, 0.0));
            }
        }
        let lit = canvas.px.iter().filter(|p| (**p & 0xff_ffff) != 0).count();
        assert!(lit > 100_000, "{name} drew {lit} pixels");
        if let Some(d) = &dir {
            let rgba: Vec<u8> = canvas
                .px
                .iter()
                .flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8, 255])
                .collect();
            image::RgbaImage::from_raw(w as u32, h as u32, rgba)
                .unwrap()
                .save(std::path::Path::new(d).join(format!("window-{name}.png")))
                .unwrap();
        }
    }
    let _ = &mut settings;
}

#[test]
fn glyph_style_respects_user_override_and_falls_back_to_detected_pad() {
    let ctx = egui::Context::default();
    let mut app = App::with(
        ctx,
        Settings {
            onboarded: true,
            ..Settings::default()
        },
        false,
    );
    app.nav.pads.style = crate::host::pad::Style::PlayStation;
    app.settings.prefs.glyphs = "auto".into();
    assert_eq!(app.glyph_style(), crate::host::pad::Style::PlayStation);
    app.settings.prefs.glyphs = "nintendo".into();
    assert_eq!(app.glyph_style(), crate::host::pad::Style::Nintendo);
    app.settings.prefs.glyphs = "xbox".into();
    assert_eq!(app.glyph_style(), crate::host::pad::Style::Xbox);
    app.settings.prefs.glyphs = "playstation".into();
    assert_eq!(app.glyph_style(), crate::host::pad::Style::PlayStation);
}

#[test]
fn handheld_zoom_and_steam_osk_rules() {
    assert_eq!(handheld_zoom_for(false, 1920.0, None), 1.0);
    assert_eq!(couch_target_ppp(true, 1280.0, 800.0, None), 1.0);
    assert_eq!(couch_target_ppp(true, 1280.0, 720.0, None), 1.0);
    assert_eq!(couch_target_ppp(true, 1920.0, 1080.0, None), 1.2);
    assert_eq!(couch_target_ppp(true, 2560.0, 1440.0, None), 1.4);
    assert_eq!(couch_target_ppp(true, 3840.0, 2160.0, None), 2.0);
    // Tiny display clamps below 1.0 so the UI never overflows.
    assert_eq!(couch_target_ppp(true, 800.0, 600.0, None), 0.75);
    assert_eq!(couch_target_ppp(false, 1280.0, 800.0, Some("1.25")), 1.25);
    assert_eq!(couch_target_ppp(true, 1280.0, 800.0, Some("0.2")), 0.5);
    assert_eq!(couch_target_ppp(true, 1280.0, 800.0, Some("5.0")), 3.0);
    assert_eq!(couch_target_ppp(true, 1280.0, 800.0, Some("bad")), 1.0);

    // Cancelling native XWayland/EDID scale prevents double-scaling on Deck and 4K TVs.
    for (w, h, native_ppp) in [
        (1280.0, 800.0, 2.0),
        (1920.0, 1080.0, 3.0),
        (3840.0, 2160.0, 2.0),
        (1280.0, 720.0, 4.0),
    ] {
        let target = couch_target_ppp(true, w, h, None);
        let zoom = couch_zoom_for_native(target, native_ppp);
        let effective = native_ppp * zoom;
        assert!(
            (effective - target).abs() < 1e-4,
            "{w}x{h} native={native_ppp}: effective={effective} != target={target}"
        );
        assert!(
            w / effective >= 1099.0 && h / effective >= 639.0,
            "logical viewport too small on {w}x{h}"
        );
    }

    assert!(crate::steamos::should_open_steam_keyboard(
        true, true, false, true
    ));
    assert!(crate::steamos::should_open_steam_keyboard(
        true, false, true, true
    ));
    assert!(!crate::steamos::should_open_steam_keyboard(
        false, true, true, true
    ));
    assert!(!crate::steamos::should_open_steam_keyboard(
        true, false, false, true
    ));
    assert!(!crate::steamos::should_open_steam_keyboard(
        true, true, true, false
    ));

    assert_eq!(icons::glyph_width(icons::Glyph::Back), 28.0);
    assert_eq!(icons::glyph_width(icons::Glyph::Start), 28.0);
    let phys_deck = couch_physical_width(1280.0 / 1.0, 1.0).unwrap();
    assert!((phys_deck - 1280.0).abs() < 0.01);
    let phys_4k = couch_physical_width(3840.0 / 2.0, 2.0).unwrap();
    assert!((phys_4k - 3840.0).abs() < 0.01);
    let (sw, sh) =
        couch_physical_size(Rect::from_min_size(Pos2::ZERO, vec2(640.0, 400.0)), 2.0).unwrap();
    assert!((sw - 1280.0).abs() < 0.01 && (sh - 800.0).abs() < 0.01);
    assert!(couch_physical_width(200.0, 1.0).is_none());
    assert!(couch_physical_width(f32::NAN, 1.0).is_none());
}

#[test]
fn library_controller_page_jump_and_search_selection_flow() {
    let ctx = egui::Context::default();
    let mut app = App::with(
        ctx.clone(),
        Settings {
            onboarded: true,
            ..Settings::default()
        },
        false,
    );
    app.lib.scanned = (0..20)
        .map(|i| game(&format!("Game {i:02}"), Source::Folder))
        .collect();
    app.rebuild();
    app.lib.category = Category::All;
    app.lib.grid_cols = 4;

    // Grid RT jumps forward by 2 rows (8 games), LT jumps back.
    let k0 = store::key_of(&app.lib.entries[0].exe);
    let k8 = store::key_of(&app.lib.entries[8].exe);
    let k16 = store::key_of(&app.lib.entries[16].exe);
    app.select_game(Some(k0.clone()));
    app.nav.pad_page_jump = 1;
    app.grid_pad(&ctx);
    assert_eq!(app.lib.selected.as_deref(), Some(k8.as_str()));
    assert!(app.lib.scroll_to_selected);

    app.lib.scroll_to_selected = false;
    app.nav.pad_page_jump = 1;
    app.grid_pad(&ctx);
    assert_eq!(app.lib.selected.as_deref(), Some(k16.as_str()));

    app.nav.pad_page_jump = -1;
    app.grid_pad(&ctx);
    assert_eq!(app.lib.selected.as_deref(), Some(k8.as_str()));

    // List view RT jumps by 8 rows and clamps at the end.
    app.settings.list_view = true;
    app.nav.pad_page_jump = 2;
    app.grid_pad(&ctx);
    let k19 = store::key_of(&app.lib.entries[19].exe);
    assert_eq!(app.lib.selected.as_deref(), Some(k19.as_str()));

    // Search-to-results: if current selection is filtered out, ensure_visible_selection
    // picks the first matching game; B-exit restores pre-search selection when visible.
    app.lib.search = "Game 05".into();
    app.ensure_visible_selection(None);
    let k5 = store::key_of(&app.lib.entries[5].exe);
    assert_eq!(app.lib.selected.as_deref(), Some(k5.as_str()));

    app.lib.search.clear();
    app.ensure_visible_selection(Some(k8.clone()));
    assert_eq!(app.lib.selected.as_deref(), Some(k8.as_str()));

    // Zero-result search clears selection so footer hints never target an invisible card.
    app.lib.search = "NoSuchGameTitle".into();
    app.ensure_visible_selection(None);
    assert!(app.lib.selected.is_none());

    // Category switch clears stale pre_search_selected and syncs visible selection.
    app.lib.search.clear();
    app.lib.pre_search_selected = Some(k8.clone());
    app.lib.pick_category(Category::Recent);
    assert!(app.lib.pre_search_selected.is_none());
    app.ensure_visible_selection(None);
    assert!(
        app.lib.selected.is_none(),
        "empty Recent category clears selection"
    );
    app.lib.pick_category(Category::All);
    app.ensure_visible_selection(None);
    assert_eq!(app.lib.selected.as_deref(), Some(k0.as_str()));

    // SnackTone lifetimes & error classification for controller connect/disconnect toasts.
    app.say_tone("Connected", SnackTone::PadConnected);
    assert_eq!(
        app.modals.snack.as_ref().unwrap().lasts(),
        Some(Duration::from_secs(4))
    );
    assert!(!app.modals.snack.as_ref().unwrap().tone.is_error());
    app.say_tone("Disconnected", SnackTone::PadDisconnected);
    assert_eq!(
        app.modals.snack.as_ref().unwrap().lasts(),
        Some(Duration::from_secs(4))
    );
    assert!(!app.modals.snack.as_ref().unwrap().tone.is_error());
    app.say("Error", false);
    assert_eq!(app.modals.snack.as_ref().unwrap().lasts(), None);
    assert!(app.modals.snack.as_ref().unwrap().tone.is_error());
    app.say("Saved", true);
    assert_eq!(
        app.modals.snack.as_ref().unwrap().lasts(),
        Some(Duration::from_secs(5))
    );
    assert!(!app.modals.snack.as_ref().unwrap().tone.is_error());
}

/// Runs one headless `egui` frame and clears `textures_delta` so `epaint` never panics on drop.
fn run_test_frame(ctx: &egui::Context, raw: egui::RawInput, ui_fn: impl FnMut(&mut egui::Ui)) {
    let mut out = ctx.run_ui(raw, ui_fn);
    out.textures_delta.clear();
}

#[test]
fn focused_is_text_edit_distinguishes_buttons_from_text_inputs() {
    let ctx = egui::Context::default();
    let mut text = String::from("hello");
    let raw = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(640.0, 320.0),
        )),
        ..Default::default()
    };
    // Frame 1: render a button and a TextEdit, then focus the button.
    run_test_frame(&ctx, raw.clone(), |ui| {
        let b = ui.button("Play");
        let _ = ui.text_edit_singleline(&mut text);
        b.request_focus();
    });
    // Frame 2: button holds focus -> focused_is_text_edit MUST be false.
    let mut on_button = true;
    run_test_frame(&ctx, raw.clone(), |ui| {
        let _ = ui.button("Play");
        let e = ui.text_edit_singleline(&mut text);
        on_button = widgets::focused_is_text_edit(ui.ctx());
        e.request_focus();
    });
    assert!(
        !on_button,
        "focused button must not be treated as a TextEdit"
    );
    // Frame 3: TextEdit holds focus -> focused_is_text_edit MUST be true.
    let mut on_edit = false;
    run_test_frame(&ctx, raw, |ui| {
        let _ = ui.button("Play");
        let _ = ui.text_edit_singleline(&mut text);
        on_edit = widgets::focused_is_text_edit(ui.ctx());
    });
    assert!(on_edit, "focused TextEdit must be detected as a text input");
}

#[test]
fn top_bar_fits_within_viewport_at_1280x800_couch_zoom_and_1080p() {
    for (w, h, zoom) in [
        (1280.0f32, 800.0f32, 1.08f32),
        (1280.0, 800.0, 1.15),
        (1280.0, 800.0, 1.25),
        (1920.0, 1080.0, 1.0),
        (3840.0, 2160.0, 1.5),
    ] {
        let ctx = egui::Context::default();
        ctx.set_zoom_factor(zoom);
        let mut settings = Settings {
            onboarded: true,
            ..Settings::default()
        };
        settings.prefs.room = "ABCD1234".into();
        let mut app = App::with(ctx.clone(), settings, false);
        app.nav.pad_mode = true;
        let logical = egui::vec2(w / zoom, h / zoom);
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, logical)),
            ..Default::default()
        };
        // Warm-up frame consumes `new_zoom_factor` so egui 0.37 applies `raw.screen_rect`
        // cleanly instead of scaling the initial 10000×10000 default rect.
        run_test_frame(&ctx, raw.clone(), |_| {});
        let mut bar_rect = egui::Rect::NOTHING;
        run_test_frame(&ctx, raw, |ui| {
            egui::Panel::top("unified-nav-test")
                .resizable(false)
                .exact_size(shell_chrome::TOP_BAR_H)
                .frame(
                    egui::Frame::new()
                        .fill(theme::SIDEBAR)
                        .inner_margin(egui::Margin::ZERO),
                )
                .show(ui, |ui| {
                    app.unified_top_bar(ui);
                    bar_rect = ui.min_rect();
                });
        });
        assert!(
            (ctx.pixels_per_point() - zoom).abs() < 0.001,
            "expected zoom {zoom}, got {}",
            ctx.pixels_per_point()
        );
        assert!(
            bar_rect.width() <= logical.x + 1.0,
            "top bar overflowed at {w}x{h} @ {zoom}x: bar={} > logical={}",
            bar_rect.width(),
            logical.x
        );
    }
}

#[test]
fn stepper_keyboard_traversal_and_value_change_signal() {
    let ctx = egui::Context::default();
    widgets::set_nav_mode(true);
    let labels: Vec<String> = ["Auto", "Xbox", "PlayStation", "Nintendo"]
        .into_iter()
        .map(String::from)
        .collect();
    let mut idx = 0usize;
    let base_raw = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(480.0, 240.0),
        )),
        ..Default::default()
    };
    // Frame 1: focus the stepper.
    run_test_frame(&ctx, base_raw.clone(), |ui| {
        let r = widgets::stepper(ui, "glyph-test", &labels, &mut idx, 220.0);
        r.request_focus();
    });
    assert!(!widgets::take_value_changed(&ctx));

    // Frame 2: ArrowRight advances index and marks value_changed for focus-delta haptics.
    let mut right_raw = base_raw.clone();
    right_raw.events.push(egui::Event::Key {
        key: egui::Key::ArrowRight,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    });
    run_test_frame(&ctx, right_raw, |ui| {
        let _ = widgets::stepper(ui, "glyph-test", &labels, &mut idx, 220.0);
    });
    assert_eq!(idx, 1);
    assert!(
        widgets::take_value_changed(&ctx),
        "stepper change must signal focus-delta haptics"
    );
    assert!(
        !widgets::take_value_changed(&ctx),
        "signal must clear after consumption"
    );

    // Frame 3: idle frame keeps signal false.
    run_test_frame(&ctx, base_raw, |ui| {
        let _ = widgets::stepper(ui, "glyph-test", &labels, &mut idx, 220.0);
    });
    assert!(!widgets::take_value_changed(&ctx));
}

#[test]
fn confirm_close_tracks_button_and_renders_hold_overlay() {
    let ctx = egui::Context::default();
    widgets::set_nav_mode(true);
    let mut app = App::with(
        ctx.clone(),
        Settings {
            onboarded: true,
            ..Settings::default()
        },
        false,
    );
    app.nav.pad_mode = true;
    app.sessions.sessions.push(Session {
        id: 1,
        key: "k".into(),
        name: "Test Game".into(),
        player: 1,
        split_players: 2,
        started: Instant::now(),
        started_wall: SystemTime::now(),
        user_closed: false,
        stderr: Arc::default(),
        pid: 0,
    });
    app.sessions.confirm_close = Some(CloseConfirm { focus: false });
    let raw = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1280.0, 800.0),
        )),
        ..Default::default()
    };
    // Frame 1: records CloseAll danger button, then focus it.
    run_test_frame(&ctx, raw.clone(), |ui| {
        egui::Panel::top("unified-nav-confirm")
            .resizable(false)
            .exact_size(shell_chrome::TOP_BAR_H)
            .show(ui, |ui| app.unified_top_bar(ui));
    });
    let btn_id = app.nav.danger_confirm_btns[DangerConfirm::CloseAll as usize]
        .expect("CloseAll danger button should be recorded");
    ctx.memory_mut(|m| m.request_focus(btn_id));
    // Advance hold state mid-way and render Frame 2 to exercise radial progress overlay painting.
    let t0 = Instant::now();
    let _ = app.nav.close_hold.step_target(Some(btn_id), false, t0);
    let _ = app.nav.close_hold.step_target(Some(btn_id), true, t0);
    let _ = app
        .nav
        .close_hold
        .step_target(Some(btn_id), true, t0 + Duration::from_millis(280));
    run_test_frame(&ctx, raw, |ui| {
        egui::Panel::top("unified-nav-confirm")
            .resizable(false)
            .exact_size(shell_chrome::TOP_BAR_H)
            .show(ui, |ui| app.unified_top_bar(ui));
    });
    assert_eq!(ctx.memory(|m| m.focused()), Some(btn_id));
    assert!(
        ctx.has_requested_repaint(),
        "active hold-confirm must keep repainting"
    );
}

#[test]
fn post_end_pass_focus_delta_detects_move_and_stays_silent_at_boundary() {
    let ctx = egui::Context::default();
    widgets::set_nav_mode(true);
    let mut app = App::with(
        ctx.clone(),
        Settings {
            onboarded: true,
            ..Settings::default()
        },
        false,
    );
    app.nav.pad_mode = true;
    let base_raw = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(640.0, 320.0),
        )),
        ..Default::default()
    };
    let mut id_top = egui::Id::NULL;
    let mut id_bot = egui::Id::NULL;
    // Frame 1: render two stacked buttons and focus the top one.
    run_test_frame(&ctx, base_raw.clone(), |ui| {
        ui.vertical(|ui| {
            let a = widgets::button(ui, None, "First", widgets::Kind::Primary);
            let b = widgets::button(ui, None, "Second", widgets::Kind::Secondary);
            id_top = a.id;
            id_bot = b.id;
            a.request_focus();
        });
    });
    assert_eq!(ctx.memory(|m| m.focused()), Some(id_top));

    // Frame 2: ArrowDown via keys_for arms nav_haptic_armed and moves focus to Second after end_pass.
    let mut raw_down = base_raw.clone();
    app.keys_for(&mut raw_down, crate::host::pad::DOWN, &|raw, k| {
        for pressed in [true, false] {
            raw.events.push(egui::Event::Key {
                key: k,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            });
        }
    });
    assert!(app.nav.nav_haptic_armed);
    assert_eq!(app.nav.nav_prev_focus, Some(id_top));
    run_test_frame(&ctx, raw_down, |ui| {
        ui.vertical(|ui| {
            let _ = widgets::button(ui, None, "First", widgets::Kind::Primary);
            let _ = widgets::button(ui, None, "Second", widgets::Kind::Secondary);
        });
    });
    assert_eq!(ctx.memory(|m| m.focused()), Some(id_bot));
    assert_ne!(
        ctx.memory(|m| m.focused()),
        app.nav.nav_prev_focus,
        "focus moved -> post-end_pass delta must be true"
    );

    // Frame 3: prepare_raw_input consumes nav_haptic_armed cleanly.
    let mut idle_raw = base_raw.clone();
    app.prepare_raw_input(&ctx, &mut idle_raw);
    assert!(!app.nav.nav_haptic_armed);

    // Frame 4: pressing Down again at the bottom boundary keeps focus on Second (no delta).
    let mut raw_bound = base_raw;
    app.keys_for(&mut raw_bound, crate::host::pad::DOWN, &|raw, k| {
        for pressed in [true, false] {
            raw.events.push(egui::Event::Key {
                key: k,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            });
        }
    });
    assert_eq!(app.nav.nav_prev_focus, Some(id_bot));
    run_test_frame(&ctx, raw_bound, |ui| {
        ui.vertical(|ui| {
            let _ = widgets::button(ui, None, "First", widgets::Kind::Primary);
            let _ = widgets::button(ui, None, "Second", widgets::Kind::Secondary);
        });
    });
    assert_eq!(
        ctx.memory(|m| m.focused()),
        app.nav.nav_prev_focus,
        "at list boundary focus did not change"
    );
}

#[test]
fn bottom_hint_bar_fits_hold_confirm_across_verbose_locales_at_handheld_zoom() {
    use super::icons::Glyph;

    for (idx, &(lang_code, _, _)) in crate::i18n::LANGS.iter().enumerate() {
        let tbl = crate::i18n::parse(crate::i18n::text(idx));
        let k = |key: &str| -> &str { tbl.get(key).copied().expect(key) };

        let shell_confirm_hints = [
            (Some(Glyph::South), "", k("hint.hold_confirm")),
            (Some(Glyph::East), "", k("common.cancel")),
            (Some(Glyph::Lb), "", k("shell.hint_switch_tab")),
        ];
        let app_confirm_hints = [
            (Some(Glyph::South), "", k("hint.hold_confirm")),
            (Some(Glyph::East), "", k("hint.back")),
            (Some(Glyph::North), "", k("nav.together")),
            (Some(Glyph::RStick), "", k("hint.scroll")),
        ];
        let lib_grid_hints = [
            (Some(Glyph::South), "", k("hint.play")),
            (Some(Glyph::West), "", k("hint.options")),
            (Some(Glyph::North), "", k("nav.together")),
            (Some(Glyph::Lb), "", k("hint.filter")),
            (Some(Glyph::Back), "", k("shell.hint_search")),
            (Some(Glyph::Rt), "", k("hint.page")),
            (Some(Glyph::RStick), "", k("hint.scroll")),
        ];

        for zoom in [1.08f32, 1.25f32] {
            let ctx = egui::Context::default();
            ctx.set_zoom_factor(zoom);
            let logical = egui::vec2(1280.0 / zoom, 800.0 / zoom);
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, logical)),
                ..Default::default()
            };
            run_test_frame(&ctx, raw.clone(), |_| {});

            let mut shell_shown = 0usize;
            let mut app_shown = 0usize;
            let mut grid_shown = 0usize;
            let right_ver = format!("PeerParty {}", crate::update::current_version_tag());
            run_test_frame(&ctx, raw, |ui| {
                egui::Panel::bottom("shell-hold-test")
                    .resizable(false)
                    .exact_size(shell_chrome::BOTTOM_BAR_H)
                    .frame(egui::Frame::NONE)
                    .show(ui, |ui| {
                        shell_shown = shell_chrome::bottom_hint_bar(
                            ui,
                            &shell_confirm_hints,
                            crate::host::pad::Style::Xbox,
                            &right_ver,
                        );
                    });
                egui::Panel::bottom("app-hold-test")
                    .resizable(false)
                    .exact_size(shell_chrome::BOTTOM_BAR_H)
                    .frame(egui::Frame::NONE)
                    .show(ui, |ui| {
                        app_shown = shell_chrome::bottom_hint_bar(
                            ui,
                            &app_confirm_hints,
                            crate::host::pad::Style::Xbox,
                            &right_ver,
                        );
                    });
                egui::Panel::bottom("grid-hints-test")
                    .resizable(false)
                    .exact_size(shell_chrome::BOTTOM_BAR_H)
                    .frame(egui::Frame::NONE)
                    .show(ui, |ui| {
                        grid_shown = shell_chrome::bottom_hint_bar(
                            ui,
                            &lib_grid_hints,
                            crate::host::pad::Style::Xbox,
                            "42 games",
                        );
                    });
            });

            assert_eq!(
                shell_shown, 3,
                "ShellUi hold-confirm bar truncated hints in {lang_code} at 1280x800@{zoom}x (shown {shell_shown}/3)"
            );
            assert!(
                app_shown >= 3,
                "App hold-confirm bar truncated primary hints in {lang_code} at 1280x800@{zoom}x (shown {app_shown}/4)"
            );
            assert!(
                grid_shown >= 4,
                "Library grid bar truncated primary hints in {lang_code} at 1280x800@{zoom}x (shown {grid_shown}/7)"
            );
        }
    }

    // Exercise App::bottom_bar directly in controller mode at 1280x800@1.25x (grid & hold-confirm).
    let ctx = egui::Context::default();
    ctx.set_zoom_factor(1.25);
    let logical = egui::vec2(1280.0 / 1.25, 800.0 / 1.25);
    let raw = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, logical)),
        ..Default::default()
    };
    run_test_frame(&ctx, raw.clone(), |_| {});
    let mut app = App::with(
        ctx.clone(),
        Settings {
            onboarded: true,
            ..Settings::default()
        },
        false,
    );
    app.nav.pad_mode = true;
    app.sessions.confirm_close = Some(CloseConfirm { focus: false });
    let fake_btn = egui::Id::unique("close-all-bottom-bar-test");
    app.nav.danger_confirm_btns[DangerConfirm::CloseAll as usize] = Some(fake_btn);
    ctx.memory_mut(|m| m.request_focus(fake_btn));
    let mut live_shown = 0usize;
    run_test_frame(&ctx, raw, |ui| {
        egui::Panel::bottom("live-app-bottom-bar")
            .resizable(false)
            .exact_size(shell_chrome::BOTTOM_BAR_H)
            .frame(egui::Frame::NONE)
            .show(ui, |ui| {
                live_shown = app.bottom_bar(ui);
            });
    });
    assert!(
        live_shown >= 3,
        "live App::bottom_bar should fit hold-confirm hints at 1280x800@1.25x (got {live_shown})"
    );
}

#[test]
fn embedded_library_input_stage_accepts_live_hub_devices() {
    let ctx = egui::Context::default();
    let raw = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1280.0, 800.0),
        )),
        ..Default::default()
    };
    let mut app = App::new_embedded(ctx.clone());
    app.shell.library_scan_started = true;
    app.modals.input_stage = Some(super::input_stage::InputStage::open(
        "demo-game".into(),
        "Demo Game".into(),
        2,
    ));
    assert!(
        app.has_input_stage_open(),
        "embedded App should report open InputStage to ShellUi"
    );
    assert!(
        app.input_stage_allows_scroll(),
        "idle InputStage should allow right-stick smooth scrolling"
    );
    app.set_embedded_pad_scroll(420.0);

    let live_pads = vec![crate::host::pad::DeviceInfo {
        id: "hid:deck-live".into(),
        label: "Steam Deck".into(),
        badge: "Steam".into(),
        kind: crate::host::pad::DeviceKind::Gamepad,
        style: crate::host::pad::Style::Xbox,
        active: true,
    }];
    let mut confirm_close = false;
    run_test_frame(&ctx, raw, |ui| {
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show(ui, |ui| {
                let _ = app.draw_library_embedded(
                    ui,
                    "Demo Game",
                    2,
                    60.0,
                    &mut confirm_close,
                    &live_pads,
                    &[],
                );
            });
    });
    assert!(
        app.has_input_stage_open(),
        "InputStage should remain open while rendering live pads"
    );
    assert_eq!(
        app.modals.input_stage.as_ref().map(|s| s.pad_scroll_vel),
        Some(420.0),
        "embedded InputStage should receive forwarded right-stick scroll velocity"
    );
}

#[test]
fn embedded_library_right_stick_scroll_targets_focused_pane() {
    let ctx = egui::Context::default();
    let raw = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1280.0, 800.0),
        )),
        ..Default::default()
    };
    let mut app = App::new_embedded(ctx.clone());
    app.shell.library_scan_started = true;
    app.set_embedded_pad_mode(true);
    assert!(
        app.nav.pad_mode,
        "set_embedded_pad_mode should sync pad_mode"
    );

    let mut card_id = egui::Id::NULL;
    let mut details_btn_id = egui::Id::NULL;
    run_test_frame(&ctx, raw.clone(), |ui| {
        egui::Panel::right("test-details")
            .exact_size(400.0)
            .show(ui, |ui| {
                app.lib.details_rect = Some(ui.max_rect());
                details_btn_id = ui.button("Play").id;
            });
        egui::CentralPanel::default().show(ui, |ui| {
            card_id = ui.button("Game Card").id;
        });
    });

    ctx.memory_mut(|m| m.request_focus(card_id));
    assert!(
        app.should_scroll_library(&ctx),
        "embedded Library card focus must allow right-stick scrolling of Library"
    );
    assert!(
        !app.focus_in_details(&ctx),
        "embedded Library card focus must not scroll Game Details"
    );

    ctx.memory_mut(|m| m.request_focus(details_btn_id));
    assert!(
        app.focus_in_details(&ctx),
        "Game Details focus must allow right-stick scrolling of Game Details"
    );
    assert!(
        !app.should_scroll_library(&ctx),
        "Game Details focus must not scroll Library"
    );
}

#[test]
fn empty_library_exposes_focusable_action_and_header_ids() {
    let ctx = egui::Context::default();
    let raw = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1280.0, 800.0),
        )),
        ..Default::default()
    };
    let mut app = App::with(
        ctx.clone(),
        Settings {
            onboarded: true,
            ..Settings::default()
        },
        false,
    );
    app.lib.entries.clear();
    app.lib.search = "no-such-game".into();
    run_test_frame(&ctx, raw, |ui| {
        egui::CentralPanel::default().show(ui, |ui| {
            app.library(ui);
        });
    });
    assert!(
        app.lib.empty_state_first.is_some(),
        "0-match search must register Clear button for controller focus recovery"
    );
    assert!(
        !app.lib.chip_ids.is_empty(),
        "Library chips must register in chip_ids"
    );
    let first_chip = *app.lib.chip_ids.iter().next().unwrap();
    assert!(
        app.lib.is_header_id(first_chip),
        "chip_ids must be recognized as Library header IDs"
    );
}

#[test]
fn pad_mode_ignores_startup_pointer_and_jitter_but_exits_on_deliberate_move() {
    let ctx = egui::Context::default();
    let mut app = App::with(
        ctx.clone(),
        Settings {
            onboarded: true,
            ..Settings::default()
        },
        false,
    );
    app.nav.pad_mode = true;
    widgets::set_nav_mode(true);

    let feed = |app: &mut App, focused: bool, events: Vec<egui::Event>| {
        let mut raw = egui::RawInput {
            focused,
            events,
            ..Default::default()
        };
        app.prepare_raw_input(&ctx, &mut raw);
    };

    // Synthetic initial PointerMoved on window map/focus establishes anchor without clearing pad_mode.
    feed(
        &mut app,
        true,
        vec![egui::Event::PointerMoved(pos2(640.0, 400.0))],
    );
    assert!(
        app.nav.pad_mode,
        "initial PointerMoved must not clear pad_mode"
    );

    // Sub-threshold jitter (< POINTER_EXIT_PAD_DIST) stays in pad_mode.
    feed(
        &mut app,
        true,
        vec![egui::Event::PointerMoved(pos2(643.0, 402.0))],
    );
    assert!(
        app.nav.pad_mode,
        "sub-threshold pointer jitter must not clear pad_mode"
    );

    // Losing focus clears the anchor so refocus synthetic PointerMoved stays in pad_mode.
    feed(
        &mut app,
        false,
        vec![
            egui::Event::PointerMoved(pos2(20.0, 20.0)),
            egui::Event::PointerMoved(pos2(300.0, 300.0)),
        ],
    );
    feed(
        &mut app,
        true,
        vec![egui::Event::PointerMoved(pos2(100.0, 100.0))],
    );
    assert!(
        app.nav.pad_mode,
        "synthetic PointerMoved after refocus must not clear pad_mode"
    );

    // Deliberate pointer travel (>= POINTER_EXIT_PAD_DIST) exits pad_mode.
    feed(
        &mut app,
        true,
        vec![egui::Event::PointerMoved(pos2(
            100.0 + POINTER_EXIT_PAD_DIST + 2.0,
            100.0,
        ))],
    );
    assert!(
        !app.nav.pad_mode,
        "deliberate pointer movement must exit pad_mode"
    );

    // Re-entering pad_mode and clicking immediately exits pad_mode.
    app.nav.pad_mode = true;
    widgets::set_nav_mode(true);
    feed(
        &mut app,
        true,
        vec![egui::Event::PointerButton {
            pos: pos2(110.0, 100.0),
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::NONE,
        }],
    );
    assert!(
        !app.nav.pad_mode,
        "explicit pointer click must exit pad_mode"
    );

    // Touch events also exit pad_mode cleanly.
    app.nav.pad_mode = true;
    widgets::set_nav_mode(true);
    feed(
        &mut app,
        true,
        vec![egui::Event::Touch {
            device_id: egui::TouchDeviceId(0),
            id: egui::TouchId(1),
            phase: egui::TouchPhase::Start,
            pos: pos2(200.0, 200.0),
            force: None,
        }],
    );
    assert!(!app.nav.pad_mode, "touch event must exit pad_mode");
}

#[test]
fn pointer_drag_scrolls_library_grid_without_touch_event() {
    let ctx = egui::Context::default();
    let mut app = App::with(
        ctx.clone(),
        Settings {
            onboarded: true,
            ..Settings::default()
        },
        false,
    );
    // Populate enough games to overflow a 1280x800 viewport vertically.
    app.lib.entries = (0..36)
        .map(|i| Game {
            name: format!("Test Game {i:02}"),
            exe: PathBuf::from(format!("/games/game-{i:02}/game.exe")),
            dir: PathBuf::from(format!("/games/game-{i:02}")),
            source: Source::Folder,
            cover: None,
            art: None,
        })
        .collect();
    app.lib.category = Category::All;
    let first_key = store::key_of(&app.lib.entries[0].exe);
    let first_card_id = egui::Id::unique(("card-rect", first_key.as_str()));

    let mut time = 0.0;
    let mut step = |events: Vec<egui::Event>| {
        time += 0.016;
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280.0, 800.0),
            )),
            time: Some(time),
            events,
            ..Default::default()
        };
        run_test_frame(&ctx, raw, |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                app.library(ui);
            });
        });
    };

    // Render twice so egui ScrollArea records content_size and registers its drag rect.
    step(vec![]);
    step(vec![]);
    let first_rect = ctx
        .data(|d| d.get_temp::<egui::Rect>(first_card_id))
        .expect("first card should be visible before scrolling");
    let first_top_before = first_rect.top();

    // Start the swipe directly on top of the first card to ensure card clicks don't block drag-scroll.
    let start_pos = first_rect.center();
    // Simulate a Steam Deck Gamescope touchscreen swipe (primary pointer drag, no Event::Touch).
    step(vec![
        egui::Event::PointerMoved(start_pos),
        egui::Event::PointerButton {
            pos: start_pos,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::NONE,
        },
    ]);
    for step_i in 1..=6 {
        step(vec![egui::Event::PointerMoved(pos2(
            start_pos.x,
            start_pos.y - step_i as f32 * 30.0,
        ))]);
    }
    ctx.data_mut(|d| d.insert_temp(first_card_id, egui::Rect::NOTHING));
    step(vec![egui::Event::PointerButton {
        pos: pos2(start_pos.x, start_pos.y - 180.0),
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: egui::Modifiers::NONE,
    }]);

    assert!(
        app.lib.selected.is_none(),
        "touch-dragging the library grid must not accidentally click/select a card"
    );
    let first_after = ctx
        .data(|d| d.get_temp::<egui::Rect>(first_card_id))
        .unwrap_or(egui::Rect::NOTHING);
    assert!(
        first_after == egui::Rect::NOTHING || first_after.top() < first_top_before - 30.0,
        "pointer drag without Event::Touch must scroll the library grid upward (before={first_top_before}, after={first_after:?})"
    );
}

#[test]
fn pad_mode_text_fields_do_not_trap_dpad_or_auto_open_osk() {
    let ctx = egui::Context::default();
    let mut app = App::with(
        ctx.clone(),
        Settings {
            onboarded: true,
            ..Settings::default()
        },
        false,
    );
    app.steamos.on_steamos = true;
    app.nav.pad_mode = true;
    widgets::set_nav_mode(true);
    widgets::set_pad_mode(&ctx, true);

    let mut p2 = "deck (2)".to_string();
    let mut p3 = "player3".to_string();
    let base_raw = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(640.0, 240.0),
        )),
        ..Default::default()
    };
    let mut id_p2 = egui::Id::NULL;
    let mut id_p3 = egui::Id::NULL;

    // Frame 1: render two side-by-side text fields and focus the left one.
    run_test_frame(&ctx, base_raw.clone(), |ui| {
        ui.horizontal(|ui| {
            let a = widgets::text_field(ui, &mut p2, "Player 2", 180.0, 32);
            let b = widgets::text_field(ui, &mut p3, "Player 3", 180.0, 32);
            id_p2 = a.id;
            id_p3 = b.id;
            a.request_focus();
        });
    });
    assert_eq!(ctx.memory(|m| m.focused()), Some(id_p2));
    assert!(
        !app.idle_shell.osk_triggered(),
        "focusing a text field must not auto-invoke the Steam OSK"
    );

    // Frame 2: D-pad Right in pad_mode must move focus to Player 3 instead of trapping in the caret.
    let mut raw_right = base_raw.clone();
    app.keys_for(&mut raw_right, crate::host::pad::RIGHT, &|raw, k| {
        for pressed in [true, false] {
            raw.events.push(egui::Event::Key {
                key: k,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            });
        }
    });
    run_test_frame(&ctx, raw_right, |ui| {
        ui.horizontal(|ui| {
            let _ = widgets::text_field(ui, &mut p2, "Player 2", 180.0, 32);
            let _ = widgets::text_field(ui, &mut p3, "Player 3", 180.0, 32);
        });
    });
    assert_eq!(
        ctx.memory(|m| m.focused()),
        Some(id_p3),
        "D-pad Right must step from Player 2 to Player 3"
    );

    // Frame 3: in desktop keyboard mode (pad_mode = false), ArrowLeft stays inside Player 3's caret.
    widgets::set_pad_mode(&ctx, false);
    run_test_frame(&ctx, base_raw.clone(), |ui| {
        ui.horizontal(|ui| {
            let _ = widgets::text_field(ui, &mut p2, "Player 2", 180.0, 32);
            let _ = widgets::text_field(ui, &mut p3, "Player 3", 180.0, 32);
        });
    });
    let mut raw_left = base_raw;
    for pressed in [true, false] {
        raw_left.events.push(egui::Event::Key {
            key: egui::Key::ArrowLeft,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        });
    }
    run_test_frame(&ctx, raw_left, |ui| {
        ui.horizontal(|ui| {
            let _ = widgets::text_field(ui, &mut p2, "Player 2", 180.0, 32);
            let _ = widgets::text_field(ui, &mut p3, "Player 3", 180.0, 32);
        });
    });
    assert_eq!(
        ctx.memory(|m| m.focused()),
        Some(id_p3),
        "physical keyboard ArrowLeft must keep focus inside TextEdit"
    );
}

#[test]
fn dpad_navigation_scrolls_offscreen_buttons_into_view() {
    let ctx = egui::Context::default();
    widgets::set_nav_mode(true);
    widgets::set_pad_mode(&ctx, true);
    widgets::reset_focus_scroll(&ctx);

    let base_raw = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(420.0, 180.0),
        )),
        ..Default::default()
    };
    let mut time = 0.0;

    let mut step = |events: Vec<egui::Event>, focus_first: bool| -> (Vec<egui::Id>, f32) {
        widgets::set_nav_mode(true);
        time += 0.05;
        let mut raw = base_raw.clone();
        raw.time = Some(time);
        raw.events = events;
        let mut ids = Vec::new();
        let mut scroll_y = 0.0f32;
        run_test_frame(&ctx, raw, |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                let out = widgets::vscroll()
                    .id_salt("focus-scroll-test")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        for i in 0..12 {
                            let r = widgets::button(
                                ui,
                                None,
                                &format!("Action {i}"),
                                widgets::Kind::Secondary,
                            );
                            if focus_first && i == 0 {
                                r.request_focus();
                            }
                            ids.push(r.id);
                        }
                    });
                scroll_y = out.state.clamped_offset().y;
            });
        });
        (ids, scroll_y)
    };

    step(vec![], true);
    let (ids, scroll_y) = step(vec![], false);
    assert_eq!(ctx.memory(|m| m.focused()), Some(ids[0]));
    assert!(
        scroll_y < 1.0,
        "initial scroll offset should start near top, got {scroll_y}"
    );

    // Navigate down 8 steps past the 180px viewport so focus lands on off-screen buttons.
    for _ in 0..8 {
        step(
            vec![
                egui::Event::Key {
                    key: egui::Key::ArrowDown,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::Key {
                    key: egui::Key::ArrowDown,
                    physical_key: None,
                    pressed: false,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            false,
        );
        // Settle frame lets scroll_focused_into_view run for the newly focused off-screen button.
        step(vec![], false);
    }

    // Extra settle frames for egui ScrollArea animation to complete.
    let mut final_scroll_y = 0.0;
    for _ in 0..10 {
        let (_, y) = step(vec![], false);
        final_scroll_y = y;
    }
    assert_eq!(
        ctx.memory(|m| m.focused()),
        Some(ids[8]),
        "ArrowDown x8 must advance focus to Action 8"
    );
    assert!(
        final_scroll_y > 120.0,
        "ScrollArea must follow D-pad focus downward (scroll_y={final_scroll_y})"
    );
}

#[test]
fn library_cache_tracks_mutations_and_lookups() {
    let ctx = egui::Context::default();
    let mut app = App::with(
        ctx,
        Settings {
            onboarded: true,
            ..Settings::default()
        },
        false,
    );
    app.lib.scanned = sample();
    app.rebuild();
    app.lib.category = Category::All;

    let initial_len = app.visible_len();
    assert_eq!(initial_len, app.lib.entries.len());
    assert!(!app.visible_is_empty());

    let first_key = app.lib.entry_key(0).to_string();
    assert_eq!(
        app.lib.game(&first_key).map(|g| g.name.as_str()),
        Some(app.lib.entries[0].name.as_str())
    );

    // Hiding a game invalidates counts, visible, and hidden() immediately.
    app.settings.hidden.push(first_key.clone());
    assert!(app.hidden(&first_key));
    assert_eq!(app.visible_len(), initial_len - 1);
    assert!(
        app.categories()
            .iter()
            .any(|&(c, n)| c == Category::Hidden && n == 1)
    );

    // Recent order updates invalidate cached Recent sort order.
    let k1 = app.lib.entry_key(1).to_string();
    let k2 = app.lib.entry_key(2).to_string();
    app.lib.recent = HashMap::from([(k1.clone(), 10), (k2.clone(), 20)]);
    app.lib.category = Category::Recent;
    assert_eq!(app.visible(), vec![2, 1]);
    app.lib.recent.insert(k1, 30);
    assert_eq!(app.visible(), vec![1, 2]);

    // Direct entries mutations invalidate entry_key and game() lookups.
    app.lib.entries.clear();
    assert!(app.visible_is_empty());
    assert!(app.lib.game(&first_key).is_none());
}
