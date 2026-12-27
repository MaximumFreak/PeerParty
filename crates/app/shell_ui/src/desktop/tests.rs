mod launch;
mod nav;
mod nav_input;
mod render;

use std::collections::HashMap;
#[cfg(windows)]
use std::path::Path;
use std::path::PathBuf;
#[cfg(windows)]
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use eframe::egui::{self, Pos2, Rect, pos2, vec2};
use peerparty_rt::i18n;
#[cfg(windows)]
use peerparty_rt::store::GameOptions;
use peerparty_rt::store::{self, Settings};
use peerparty_rt::t;

use super::actions::{bat_arg, why_text};
#[cfg(windows)]
use super::actions::{bat_file, bat_text};
use super::*;
use crate::IdleShellUi;
use crate::backend::{
    AppBackend, DiagnosticsBackend, GameEntry as Game, GameSource as Source, LibraryBackend,
    NoopAppBackend, PlatformBackend, SavesBackend, SessionBackend, SteamosBackend, UpdateBackend,
    UpdateRelease, UpdateStatus,
};

fn noop_backend() -> Arc<dyn AppBackend> {
    Arc::new(NoopAppBackend)
}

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

/// Windows C runtime argv quoting matching `launcher::crt_quote`.
fn test_crt_quote(s: &str) -> String {
    let mut out = String::from("\"");
    let mut backslashes = 0;
    for c in s.chars() {
        match c {
            '\\' => backslashes += 1,
            '"' => {
                out.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                out.push('"');
                backslashes = 0;
            }
            _ => {
                out.extend(std::iter::repeat_n('\\', backslashes));
                out.push(c);
                backslashes = 0;
            }
        }
    }
    out.extend(std::iter::repeat_n('\\', backslashes * 2));
    out.push('"');
    out
}

/// Runs one headless `egui` frame and clears `textures_delta` so `epaint` never panics on drop.
fn run_test_frame(ctx: &egui::Context, raw: egui::RawInput, ui_fn: impl FnMut(&mut egui::Ui)) {
    let mut out = ctx.run_ui(raw, ui_fn);
    out.textures_delta.clear();
}

struct SpawnOkBackend;

impl PlatformBackend for SpawnOkBackend {}
impl LibraryBackend for SpawnOkBackend {}
impl SavesBackend for SpawnOkBackend {}
impl SessionBackend for SpawnOkBackend {
    fn spawn_session(
        &self,
        _args: Vec<String>,
        _on_exit: Box<dyn FnOnce(Option<i32>, String) + Send>,
    ) -> Result<u32, std::io::Error> {
        Ok(1234)
    }
}
impl UpdateBackend for SpawnOkBackend {}
impl DiagnosticsBackend for SpawnOkBackend {}
impl SteamosBackend for SpawnOkBackend {}

struct PreviewUpdateBackend {
    show_update: AtomicBool,
}

impl PlatformBackend for PreviewUpdateBackend {}
impl LibraryBackend for PreviewUpdateBackend {}
impl SavesBackend for PreviewUpdateBackend {}
impl SessionBackend for PreviewUpdateBackend {}
impl UpdateBackend for PreviewUpdateBackend {
    fn update_status(&self) -> Option<UpdateStatus> {
        if self.show_update.load(Ordering::Relaxed) {
            Some(UpdateStatus::Available(UpdateRelease {
                version: "9.9.9".into(),
                tag: "v9.9.9".into(),
                url: "https://example.invalid/release".into(),
                notes: "Preview release notes".into(),
                asset_url: Some("https://example.invalid/peerparty.exe".into()),
                asset_name: Some("peerparty.exe".into()),
                asset_size: Some(4_200_000),
                sha256: None,
                prerelease: false,
                installable: true,
            }))
        } else {
            None
        }
    }
}
impl DiagnosticsBackend for PreviewUpdateBackend {}
impl SteamosBackend for PreviewUpdateBackend {}

struct SteamOsTestBackend {
    build_id: String,
}

impl PlatformBackend for SteamOsTestBackend {}
impl LibraryBackend for SteamOsTestBackend {}
impl SavesBackend for SteamOsTestBackend {}
impl SessionBackend for SteamOsTestBackend {}
impl UpdateBackend for SteamOsTestBackend {}
impl DiagnosticsBackend for SteamOsTestBackend {}
impl SteamosBackend for SteamOsTestBackend {
    fn steamos_build_id(&self) -> String {
        self.build_id.clone()
    }

    fn steamos_prompt_should_show(
        &self,
        on_steamos: bool,
        registered: bool,
        dismissed: bool,
        dismissed_ver: Option<&str>,
    ) -> bool {
        let is_dismissed = dismissed && dismissed_ver == Some(self.build_id.as_str());
        on_steamos && !registered && !is_dismissed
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
        noop_backend(),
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
        NoopAppBackend.loose_game(Path::new(r"C:\Loose\Thing.exe"), Source::Added),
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
        noop_backend(),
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
    let q = |a: &str| bat_arg(a, &test_crt_quote);
    assert_eq!(q("-windowed"), "-windowed");
    assert_eq!(q(""), r#""""#);
    assert_eq!(
        q(r"C:\Games\Rock & Stone\x.exe"),
        r#""C:\Games\Rock & Stone\x.exe""#
    );
    // A backslash before the closing quote is doubled; one not before a quote isn't.
    assert_eq!(q(r"-dir=C:\My Saves\"), r#""-dir=C:\My Saves\\""#);
    assert_eq!(q(r"C:\Saves\"), r"C:\Saves\");
    assert_eq!(q("100%"), "100%%");
    // A quote inside: escaped for the C runtime, and everything cmd would act on
    // (the quotes too) carries a caret.
    assert_eq!(q(r#"a"&x&"b"#), r#"^"a\^"^&x^&\^"b^""#);
    assert_eq!(q(r#"say \"hi\""#), r#"^"say \\\^"hi\\\^"^""#);
    // A line break would end the command; it is left out.
    assert_eq!(q("one\r\ntwo"), "onetwo");
    assert_eq!(q("a\tb"), "\"a\tb\"");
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
                    test_crt_quote,
                ),
            )
            .unwrap();
            // Copies made with `start` run on their own: wait for both.
            let want = if second.is_some() { 2 } else { 1 };
            for attempt in 1..=3 {
                let out = dir.join(format!("out-{i}-{}-{attempt}", second.is_some()));
                std::fs::create_dir_all(&out).unwrap();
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

/// A problem's snack stays until it's clicked; a good one goes by itself.
#[test]
fn a_problem_stays_until_dismissed() {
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
    let mut frame = eframe::Frame::_new_kittest();
    let mut t = 0.0;
    let mut run = |shell: &mut IdleShellUi, events: Vec<egui::Event>| {
        t += 0.5;
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0))),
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
    let long_ago = Instant::now()
        .checked_sub(Duration::from_secs(120))
        .unwrap();
    shell.desktop_mut().say("saved", true);
    shell.desktop_mut().modals.snack.as_mut().unwrap().at = long_ago;
    run(&mut shell, vec![]);
    assert!(
        shell.desktop().modals.snack.is_none(),
        "a good snack goes after a while"
    );
    shell.desktop_mut().say("couldn't fix the firewall", false);
    shell.desktop_mut().modals.snack.as_mut().unwrap().at = long_ago;
    run(&mut shell, vec![]);
    run(&mut shell, vec![]);
    assert!(shell.desktop().modals.snack.is_some(), "a problem stays");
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
    run(&mut shell, vec![egui::Event::PointerMoved(at), click(true)]);
    run(&mut shell, vec![click(false)]);
    assert!(
        shell.desktop().modals.snack.is_none(),
        "a click dismisses it"
    );
}
