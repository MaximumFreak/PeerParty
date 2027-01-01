use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

use eframe::egui::{self, Pos2, Rect, pos2};
use peerparty_gfx::raster::{Canvas, Textures};
use peerparty_rt::i18n;
use peerparty_rt::store::{self, GameOptions, Settings};
use peerparty_sys::firewall;

use super::super::{
    App, Category, PendingStart, Session, SteamOsInstall, settings, theme, welcome,
};
use super::{PreviewUpdateBackend, SteamOsTestBackend, noop_backend, sample};
use crate::IdleShellUi;
use crate::backend::{AppBackend, SessionBackend};
use crate::types::ShellTab;

#[test]
fn window_renders() {
    i18n::set(&std::env::var("PEERPARTY_LANG").unwrap_or_else(|_| "en".into()));
    let ctx = egui::Context::default();
    theme::install_fonts(&ctx);
    theme::apply(&ctx);
    let backend = Arc::new(PreviewUpdateBackend {
        show_update: AtomicBool::new(false),
    });
    let mut settings = Settings {
        onboarded: true,
        ..Settings::default()
    };
    settings.prefs.room = backend.generate_room_code();
    let mut shell = IdleShellUi::new_desktop_with_scan(
        ctx.clone(),
        settings,
        false,
        Arc::clone(&backend) as Arc<dyn AppBackend>,
    );
    {
        let app = shell.desktop_mut();
        app.checks.firewall = firewall::Checker::letting_everything_in();
        app.lib.scanned = sample();
        app.rebuild();
        app.lib.category = Category::All;
    }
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
    type SceneEntry = (&'static str, Box<dyn Fn(&mut App)>);
    let scenes: [SceneEntry; 17] = [
        ("library", Box::new(|a: &mut App| a.lib.selected = None)),
        (
            "game",
            Box::new(|a: &mut App| a.lib.selected = Some(store::key_of(&a.lib.entries[3].exe))),
        ),
        (
            "together",
            Box::new(|a: &mut App| a.open_view(ShellTab::Players, false)),
        ),
        (
            "settings",
            Box::new(|a: &mut App| a.open_view(ShellTab::Settings, false)),
        ),
        (
            "settings-overlay",
            Box::new(|a: &mut App| a.views.settings_tab = settings::Tab::Overlay),
        ),
        (
            "welcome",
            Box::new(|a: &mut App| {
                a.views.current = ShellTab::Library;
                a.modals.welcome = Some(welcome::Welcome::new(&a.settings.prefs, &*a.backend));
            }),
        ),
        (
            "welcome-who",
            Box::new(|a: &mut App| {
                let w = a.modals.welcome.as_mut().unwrap();
                w.step = welcome::WelcomeStep::Who;
                w.split = true;
                w.friends = true;
                w.public = false;
            }),
        ),
        (
            "welcome-done",
            Box::new(|a: &mut App| {
                a.modals.welcome.as_mut().unwrap().step = welcome::WelcomeStep::Done;
            }),
        ),
        (
            "list",
            Box::new(|a: &mut App| {
                a.modals.welcome = None;
                a.settings.list_view = true;
                a.nav.pad_mode = true;
            }),
        ),
        (
            "game-two",
            Box::new(|a: &mut App| {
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
        ),
        (
            "game-saves",
            Box::new(|a: &mut App| {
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
        ),
        (
            "game-split",
            Box::new(|a: &mut App| {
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
        ),
        (
            "game-official",
            Box::new(|a: &mut App| {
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
        ),
        (
            "game-waiting",
            Box::new(|a: &mut App| {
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
        ),
        (
            "game-another",
            Box::new(|a: &mut App| {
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
        ),
        (
            "settings-update",
            Box::new({
                let backend = Arc::clone(&backend);
                move |a: &mut App| {
                    a.sessions.sessions.clear();
                    a.lib.selected = None;
                    a.open_view(ShellTab::Settings, false);
                    a.views.settings_tab = settings::Tab::About;
                    backend.show_update.store(true, Ordering::Relaxed);
                }
            }),
        ),
        (
            "settings-help",
            Box::new(|a: &mut App| {
                a.open_view(ShellTab::Settings, false);
                a.views.settings_tab = settings::Tab::Help;
            }),
        ),
    ];
    for (name, set) in scenes {
        set(shell.desktop_mut());
        let mut canvas = Canvas::new(w, h);
        for i in 0..4 {
            t += 0.4;
            let mut events = Vec::new();
            if name == "library" || name == "game" {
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
                eframe::App::logic(&mut shell, &ui.ctx().clone(), &mut frame);
                eframe::App::ui(&mut shell, ui, &mut frame);
            });
            tex.apply(out.textures_delta);
            if i < 3 {
                continue;
            }
            let prims = ctx.tessellate(out.shapes, out.pixels_per_point);
            canvas.clear(theme::BG);
            tex.draw(&mut canvas, &prims, out.pixels_per_point, (0.0, 0.0));
        }
        let lit = canvas.px.iter().filter(|p| (**p & 0xff_ffff) != 0).count();
        assert!(lit > 100_000, "{name} drew {lit} pixels");
    }
}

/// Multi-frame full-window smoke render pass verifying the populated desktop layout renders.
#[test]
#[ignore = "heavy multi-frame full-window layout smoke test; run by hand"]
fn readme_app_screenshot() {
    i18n::set("en");
    let ctx = egui::Context::default();
    theme::install_fonts(&ctx);
    theme::apply(&ctx);
    let backend = noop_backend();
    let mut settings = Settings {
        onboarded: true,
        ..Settings::default()
    };
    settings.prefs.name = "Robin".into();
    settings.prefs.room = backend.generate_room_code();
    settings.prefs.public = true;
    let mut shell = IdleShellUi::new_desktop_with_scan(ctx.clone(), settings, false, backend);
    {
        let app = shell.desktop_mut();
        app.checks.firewall = firewall::Checker::letting_everything_in();
        app.lib.scanned = sample();
        app.rebuild();
        app.lib.category = Category::All;
        app.lib.selected = app
            .lib
            .entries
            .iter()
            .find(|g| g.name == "Cinder Valley")
            .map(|g| store::key_of(&g.exe));
    }
    let (w, h) = (1440usize, 900usize);
    let (mut tex, mut frame) = (Textures::default(), eframe::Frame::_new_kittest());
    let mut canvas = Canvas::new(w, h);
    for i in 0..10 {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(
                Pos2::ZERO,
                egui::vec2(w as f32, h as f32),
            )),
            time: Some(f64::from(i) * 0.4),
            ..Default::default()
        };
        let out = ctx.run_ui(input, |ui| {
            eframe::App::logic(&mut shell, &ui.ctx().clone(), &mut frame);
            eframe::App::ui(&mut shell, ui, &mut frame);
        });
        tex.apply(out.textures_delta);
        if i == 9 {
            let prims = ctx.tessellate(out.shapes, out.pixels_per_point);
            canvas.clear(theme::BG);
            tex.draw(&mut canvas, &prims, out.pixels_per_point, (0.0, 0.0));
        }
    }
    let lit = canvas.px.iter().filter(|p| (**p & 0xff_ffff) != 0).count();
    assert!(lit > 100_000, "readme screenshot drew {lit} pixels");
}

#[test]
fn steamos_prompt_state_and_ui_renders() {
    i18n::set("en");
    let ctx = egui::Context::default();
    theme::install_fonts(&ctx);
    theme::apply(&ctx);

    let build_id = "v1.9.0-test".to_string();
    let backend: Arc<dyn AppBackend> = Arc::new(SteamOsTestBackend {
        build_id: build_id.clone(),
    });
    let settings = Settings {
        onboarded: true,
        ..Settings::default()
    };
    assert!(!settings.steamos_prompt_dismissed);
    let mut shell = IdleShellUi::new_desktop_with_scan(ctx.clone(), settings, false, backend);
    {
        let app = shell.desktop_mut();
        app.checks.firewall = firewall::Checker::letting_everything_in();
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
        app.settings.steamos_prompt_dismissed_version = Some(build_id.clone());
        assert!(!app.show_steamos_prompt());
        let json = serde_json::to_string(&app.settings).unwrap();
        let roundtrip: Settings = serde_json::from_str(&json).unwrap();
        assert!(roundtrip.steamos_prompt_dismissed);
        assert_eq!(
            roundtrip.steamos_prompt_dismissed_version.as_deref(),
            Some(build_id.as_str())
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
    }

    let (w, h) = (1440usize, 900usize);
    let mut tex = Textures::default();
    let mut frame = eframe::Frame::_new_kittest();
    let mut t = 0.0;
    for (name, view) in [
        ("steamos-prompt", ShellTab::Library),
        ("steamos-settings", ShellTab::Settings),
    ] {
        {
            let app = shell.desktop_mut();
            app.open_view(view, false);
            app.views.settings_tab = settings::Tab::General;
        }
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
                eframe::App::logic(&mut shell, &ui.ctx().clone(), &mut frame);
                eframe::App::ui(&mut shell, ui, &mut frame);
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
    }
}
