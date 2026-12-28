use super::tests_state::*;
use super::*;
use egui::{self, Color32, Pos2, Rect, Vec2};
use peerparty_gfx::raster::Canvas;
use peerparty_gfx::raster::Textures;
use peerparty_protocol::ipc::HostMsg;
use peerparty_rt::store::Prefs;
use peerparty_rt::t;
use peerparty_ui_kit::theme;
use std::time::{Duration, Instant};

/// Draws one frame and returns what it asked for.
fn press(
    ctx: &egui::Context,
    tex: &mut Textures,
    o: &mut Overlay,
    prefs: &mut Prefs,
    nav: Nav,
) -> Vec<Cmd> {
    press_at(ctx, tex, o, prefs, nav, Instant::now())
}

fn press_at(
    ctx: &egui::Context,
    tex: &mut Textures,
    o: &mut Overlay,
    prefs: &mut Prefs,
    nav: Nav,
    now: Instant,
) -> Vec<Cmd> {
    let input = egui::RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1600.0, 900.0))),
        ..Default::default()
    };
    let mut cmds = Vec::new();
    let out = ctx.run_ui(input, |ui| o.frame_at(ui, nav, prefs, &mut cmds, now));
    tex.apply(out.textures_delta);
    cmds
}

fn invites_state(pending: &[(u64, &str)], unreachable: u32) -> GameState {
    let pending: Vec<serde_json::Value> = pending.iter().map(|(id, name)| serde_json::json!({"id": id, "from": name, "name": name, "kind": "invited you"})).collect();
    GameState::from_json(
        &serde_json::json!({"t": "state", "can_invite": true, "lan_unreachable": unreachable, "pending": pending}),
    )
}

fn accepted(cmds: &[Cmd]) -> Option<u64> {
    cmds.iter().find_map(|c| match c {
        Cmd::Hook(HostMsg::Accept { id }) => Some(*id),
        _ => None,
    })
}

/// The selection stays on its row while the hook's state adds a row above it or
/// takes one away: Select accepts the invite that was selected, not whatever row now
/// has its place.
#[test]
fn the_selection_follows_its_row_through_state_updates() {
    peerparty_rt::i18n::set("en");
    let ctx = egui::Context::default();
    theme::install_fonts(&ctx);
    let (mut tex, mut prefs) = (Textures::default(), Prefs::default());
    let mut o = Overlay::new("Game".into());
    o.state = invites_state(&[(3, "Alex"), (4, "Pat")], 0);
    o.open(Page::Players, false);
    press(&ctx, &mut tex, &mut o, &mut prefs, Nav::default());
    let on_pat = |o: &Overlay| o.rows()[o.sel].title.contains("Pat");
    for _ in 0..6 {
        if on_pat(&o) {
            break;
        }
        press(
            &ctx,
            &mut tex,
            &mut o,
            &mut prefs,
            Nav {
                dir: NavDir {
                    down: true,
                    ..NavDir::default()
                },
                ..Nav::default()
            },
        );
    }
    assert!(on_pat(&o), "Pat's invite is never selected");
    // A problem row appears on top.
    o.state = invites_state(&[(3, "Alex"), (4, "Pat")], 1);
    press(&ctx, &mut tex, &mut o, &mut prefs, Nav::default());
    assert!(
        on_pat(&o),
        "a row above moved the selection to {:?}",
        o.rows()[o.sel].title
    );
    // Alex's invite is answered elsewhere, just before A is pressed on Pat's.
    o.state = invites_state(&[(4, "Pat")], 1);
    let cmds = press(
        &ctx,
        &mut tex,
        &mut o,
        &mut prefs,
        Nav {
            act: NavAct {
                select: true,
                ..NavAct::default()
            },
            ..Nav::default()
        },
    );
    assert_eq!(accepted(&cmds), Some(4));
}

/// The game's "Add friend" button opens the players with a word on top that they're
/// friends already, and the players still selectable under it; the page opened any
/// other way doesn't say it.
#[test]
fn add_friend_says_everyone_is_a_friend_already() {
    peerparty_rt::i18n::set("en");
    let ctx = egui::Context::default();
    theme::install_fonts(&ctx);
    let (mut tex, mut prefs) = (Textures::default(), Prefs::default());
    let mut o = Overlay::new("Game".into());
    o.state = invites_state(&[(3, "Alex")], 0);
    o.open(Page::Players, false);
    o.players_mode = PlayersMode::FriendAdd;
    press(&ctx, &mut tex, &mut o, &mut prefs, Nav::default());
    let rows = o.rows();
    assert_eq!(rows[0].title, t!("overlay.friend_add"));
    assert!(!rows[0].selectable);
    assert!(
        rows[o.sel].selectable && rows[o.sel].title.contains("Alex"),
        "{:?}",
        rows[o.sel].title
    );
    o.open(Page::Players, false);
    assert!(!o.rows().iter().any(|r| r.title == t!("overlay.friend_add")));
}

/// The selected row itself goes away: the selection moves to its neighbour, and a
/// Select pressed right then (meant for the row that went) does nothing; a moment
/// later it acts again.
#[test]
fn select_waits_a_moment_when_the_selected_row_goes() {
    peerparty_rt::i18n::set("en");
    let ctx = egui::Context::default();
    theme::install_fonts(&ctx);
    let (mut tex, mut prefs) = (Textures::default(), Prefs::default());
    let mut o = Overlay::new("Game".into());
    o.state = invites_state(&[(3, "Alex"), (4, "Pat")], 0);
    o.open(Page::Players, false);
    press(&ctx, &mut tex, &mut o, &mut prefs, Nav::default());
    while !o.rows()[o.sel].title.contains("Pat") {
        press(
            &ctx,
            &mut tex,
            &mut o,
            &mut prefs,
            Nav {
                dir: NavDir {
                    down: true,
                    ..NavDir::default()
                },
                ..Nav::default()
            },
        );
    }
    let t0 = Instant::now();
    o.state = invites_state(&[(3, "Alex")], 0);
    let cmds = press_at(
        &ctx,
        &mut tex,
        &mut o,
        &mut prefs,
        Nav {
            act: NavAct {
                select: true,
                ..NavAct::default()
            },
            ..Nav::default()
        },
        t0,
    );
    assert!(
        cmds.is_empty(),
        "Select acted at once on {:?}",
        o.rows()[o.sel].title
    );
    // Just before MOVED_HOLD expires, Select is still suppressed.
    let before = t0 + MOVED_HOLD - Duration::from_millis(1);
    let cmds = press_at(
        &ctx,
        &mut tex,
        &mut o,
        &mut prefs,
        Nav {
            act: NavAct {
                select: true,
                ..NavAct::default()
            },
            ..Nav::default()
        },
        before,
    );
    assert!(
        cmds.is_empty(),
        "Select acted before MOVED_HOLD expired on {:?}",
        o.rows()[o.sel].title
    );
    let after = t0 + MOVED_HOLD + Duration::from_millis(1);
    while !o.rows()[o.sel].title.contains("Alex") {
        press_at(
            &ctx,
            &mut tex,
            &mut o,
            &mut prefs,
            Nav {
                dir: NavDir {
                    up: true,
                    ..NavDir::default()
                },
                ..Nav::default()
            },
            after,
        );
    }
    let cmds = press_at(
        &ctx,
        &mut tex,
        &mut o,
        &mut prefs,
        Nav {
            act: NavAct {
                select: true,
                ..NavAct::default()
            },
            ..Nav::default()
        },
        after,
    );
    assert_eq!(accepted(&cmds), Some(3));
}

/// The panel fits a split-screen player's small pane (a quarter of a small screen),
/// and is its usual size on a big one.
#[test]
fn the_panel_fits_a_small_pane() {
    let small = Rect::from_min_size(Pos2::ZERO, Vec2::new(500.0, 340.0));
    let p = panel_rect(small);
    assert!(small.contains_rect(p), "{p:?} in {small:?}");
    let big = Rect::from_min_size(Pos2::ZERO, Vec2::new(1600.0, 900.0));
    assert_eq!(panel_rect(big).size(), Vec2::new(920.0, 700.0));
}

/// A mouse click at `at` (pressed in one frame, let go in the next): what the frames
/// asked for.
fn click(
    ctx: &egui::Context,
    tex: &mut Textures,
    o: &mut Overlay,
    prefs: &mut Prefs,
    at: Pos2,
) -> Vec<Cmd> {
    let mut cmds = Vec::new();
    for pressed in [true, false] {
        let events = vec![
            egui::Event::PointerMoved(at),
            egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            },
        ];
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1600.0, 900.0))),
            events,
            ..Default::default()
        };
        let out = ctx.run_ui(input, |ui| o.frame(ui, Nav::default(), prefs, &mut cmds));
        tex.apply(out.textures_delta);
    }
    cmds
}

/// One click on a row does its action once: the pass egui runs again at once (to
/// show what the click changed) sees the same click, and mustn't act on it again
/// (a switch would flip back, an invite be answered twice).
#[test]
fn a_click_acts_once() {
    peerparty_rt::i18n::set("en");
    let ctx = egui::Context::default();
    theme::install_fonts(&ctx);
    let (mut tex, mut prefs) = (Textures::default(), Prefs::default());
    let mut clicked = false;
    for y in (150..760).step_by(12) {
        let mut o = Overlay::new("Game".into());
        o.state = invites_state(&[(3, "Alex")], 0);
        o.open(Page::Players, false);
        press(&ctx, &mut tex, &mut o, &mut prefs, Nav::default());
        let at = Pos2::new(o.panel.unwrap().center().x, y as f32);
        let cmds = click(&ctx, &mut tex, &mut o, &mut prefs, at);
        let answers = cmds
            .iter()
            .filter(|c| {
                matches!(
                    c,
                    Cmd::Hook(HostMsg::Accept { .. }) | Cmd::Hook(HostMsg::Decline { .. })
                )
            })
            .count();
        assert!(
            answers <= 1,
            "one click at y {y} answered the invite {answers} times"
        );
        clicked |= answers == 1;
    }
    assert!(clicked, "no click reached the invite's row");
}

/// Draws one frame and returns its pixels.
pub(super) fn draw(
    ctx: &egui::Context,
    tex: &mut Textures,
    o: &mut Overlay,
    prefs: &mut Prefs,
    nav: Nav,
) -> Canvas {
    let (w, h) = (1600usize, 900usize);
    let mut canvas = Canvas::new(w, h);
    let input = egui::RawInput {
        screen_rect: Some(Rect::from_min_size(
            Pos2::ZERO,
            Vec2::new(w as f32, h as f32),
        )),
        ..Default::default()
    };
    let mut cmds = Vec::new();
    let out = ctx.run_ui(input, |ui| o.frame(ui, nav, prefs, &mut cmds));
    tex.apply(out.textures_delta);
    let prims = ctx.tessellate(out.shapes, out.pixels_per_point);
    canvas.clear(Color32::from_black_alpha(150));
    tex.draw(&mut canvas, &prims, out.pixels_per_point, (0.0, 0.0));
    canvas
}

/// Left / right on Players' top row switch pages, and the switched-to tab is the one
/// highlighted in that same frame (the next frame may be a while away). A row with a
/// value (who has the keyboard, on Split screen) takes them instead.
#[test]
fn top_row_leaves_left_right_to_pages() {
    let ctx = egui::Context::default();
    theme::install_fonts(&ctx);
    let mut tex = Textures::default();
    let mut prefs = Prefs::default();
    let mut o = Overlay::new("Game".into());
    o.state = sample_state();
    o.open(Page::Players, false);
    let rows = o.rows();
    assert!(
        rows.iter()
            .find(|r| r.selectable)
            .is_some_and(|r| r.change.is_none()),
        "top row takes left / right"
    );
    draw(&ctx, &mut tex, &mut o, &mut prefs, Nav::default());
    let before = draw(&ctx, &mut tex, &mut o, &mut prefs, Nav::default());
    let switched = draw(
        &ctx,
        &mut tex,
        &mut o,
        &mut prefs,
        Nav {
            dir: NavDir {
                left: true,
                ..NavDir::default()
            },
            ..Nav::default()
        },
    );
    assert_eq!(o.page, Page::Network);
    let again = draw(&ctx, &mut tex, &mut o, &mut prefs, Nav::default());
    assert_ne!(before.px, switched.px);
    assert_eq!(
        switched.px, again.px,
        "the switch frame already shows the new tab"
    );
    o.seats = Some(two_seats());
    o.open(Page::SplitScreen, false);
    draw(&ctx, &mut tex, &mut o, &mut prefs, Nav::default());
    while o.rows()[o.sel].change.is_none() {
        draw(
            &ctx,
            &mut tex,
            &mut o,
            &mut prefs,
            Nav {
                dir: NavDir {
                    down: true,
                    ..NavDir::default()
                },
                ..Nav::default()
            },
        );
    }
    let cmds = press(
        &ctx,
        &mut tex,
        &mut o,
        &mut prefs,
        Nav {
            dir: NavDir {
                right: true,
                ..NavDir::default()
            },
            ..Nav::default()
        },
    );
    assert_eq!(o.page, Page::SplitScreen);
    assert!(cmds.iter().any(|c| matches!(c, Cmd::KeyboardStep(1))));
}

pub(super) fn two_seats() -> Seats {
    let seat = |d: &str| PlayerSeat {
        detail: d.into(),
        can_swap: true,
        can_free: true,
        can_add_pad: true,
    };
    Seats {
        players: vec![seat("Xbox controller"), seat("Xbox controller")],
        me: 0,
        keyboard: Some(0),
    }
}

/// A split-screen session opens on its own tab, first of three; an invite waiting
/// opens Players instead. Alone (or once the second player is gone) there's no such
/// tab.
#[test]
fn split_screen_has_its_own_tab() {
    let mut o = Overlay::new("Game".into());
    o.state = invites_state(&[], 0);
    assert_eq!(
        (o.landing(), o.tabs()),
        (Page::Players, vec![Page::Players, Page::Network])
    );
    o.seats = Some(two_seats());
    assert_eq!(
        (o.landing(), o.tabs()),
        (
            Page::SplitScreen,
            vec![Page::SplitScreen, Page::Players, Page::Network]
        )
    );
    o.state = invites_state(&[(3, "Alex")], 0);
    assert_eq!(o.landing(), Page::Players);
    o.open(Page::SplitScreen, false);
    let rows = o.rows();
    assert!(rows.iter().any(|r| r.main == Action::ArrangePanes));
    assert!(
        rows.iter()
            .any(|r| r.main == Action::SwapSeat(1) && r.second == Action::FreeSeat(1))
    );
    assert!(
        rows.iter()
            .any(|r| r.change == Some((Action::KeyboardStep(-1), Action::KeyboardStep(1))))
    );
    // Its players aren't listed on Players too.
    o.open(Page::Players, false);
    assert!(!o.rows().iter().any(|r| matches!(
        r.main,
        Action::SwapSeat(_) | Action::FreeSeat(_) | Action::ArrangePanes
    )));
    // The session down to one player: back to Players.
    o.seats = None;
    let ctx = egui::Context::default();
    theme::install_fonts(&ctx);
    let (mut tex, mut prefs) = (Textures::default(), Prefs::default());
    o.page = Page::SplitScreen;
    press(&ctx, &mut tex, &mut o, &mut prefs, Nav::default());
    assert_eq!(o.page, Page::Players);
}

/// Everyone is listed once: who sent an invite is on the invite's row (Accept,
/// Decline, Details), not again under their network; the rest in groups, with the
/// same buttons: Join, Invite (where the game can), Details.
#[test]
fn each_player_is_listed_once_with_the_same_buttons() {
    peerparty_rt::i18n::set("en");
    let mut o = Overlay::new("Game".into());
    o.state = sample_state();
    o.open(Page::Players, false);
    let rows = o.rows();
    let alex: Vec<&Row> = rows.iter().filter(|r| r.title.contains("Alex")).collect();
    assert_eq!(
        alex.len(),
        1,
        "{:?}",
        rows.iter().map(|r| &r.title).collect::<Vec<_>>()
    );
    assert_eq!(
        (alex[0].main, alex[0].second, alex[0].third),
        (Action::Accept(0), Action::Decline(0), Action::Profile(1))
    );
    assert!(
        alex[0].detail.contains("In the menus"),
        "{}",
        alex[0].detail
    );
    assert!(
        rows.iter()
            .any(|r| r.header && r.title == t!("overlay.sec_invites"))
    );
    // The lobby's line, under the tabs.
    assert!(
        o.caption()
            .is_some_and(|c| c.contains("2 of 4") && c.contains("Epic Online Services")),
        "{:?}",
        o.caption()
    );
    // Without the invite: Join, Invite, Details.
    o.state.pending.clear();
    let alex = o.rows().into_iter().find(|r| r.title == "Alex").unwrap();
    assert_eq!(
        (alex.main, alex.second, alex.third),
        (Action::Join(1), Action::Invite(1), Action::Profile(1))
    );
    // Somewhere the game can't invite to: no Invite.
    o.state.can_invite = false;
    let alex = o.rows().into_iter().find(|r| r.title == "Alex").unwrap();
    assert_eq!(
        (alex.main, alex.second, alex.third),
        (Action::Join(1), Action::None, Action::Profile(1))
    );
    // Nothing to say about inviting when the game just isn't hosting yet.
    o.state.invite_block = Some(InviteBlock::HostFirst);
    assert!(!o.rows().iter().any(|r| r.title == t!("overlay.invite_all")));
    // Someone in a room: their ping on their row.
    o.state.peers[1].via = "room".into();
    o.state.internet[0].peers[0].0 = "Alex".into();
    let alex = o.rows().into_iter().find(|r| r.title == "Alex").unwrap();
    assert!(alex.detail.contains("23 ms over IPv6"), "{}", alex.detail);
}

/// A player's page offers only what can be done: no Invite or Join for someone in
/// your lobby, no Invite for a server or where the game can't invite.
#[test]
fn a_players_page_offers_only_what_can_be_done() {
    let mut o = Overlay::new("Game".into());
    o.state = sample_state();
    let actions = |o: &mut Overlay, id: &str| -> Vec<Action> {
        o.open(Page::Profile(id.into()), false);
        o.rows()
            .iter()
            .filter(|r| r.selectable)
            .map(|r| r.main)
            .collect()
    };
    assert!(actions(&mut o, "bb").is_empty(), "Sam is in your lobby");
    assert_eq!(
        actions(&mut o, "cc"),
        [Action::Invite(1), Action::Join(1), Action::CopyPeerIp(1)]
    );
    o.state.can_invite = false;
    assert_eq!(
        actions(&mut o, "cc"),
        [Action::Join(1), Action::CopyPeerIp(1)]
    );
    o.state.can_invite = true;
    o.state.peers[1].server = true;
    assert_eq!(
        actions(&mut o, "cc"),
        [Action::Join(1), Action::CopyPeerIp(1)]
    );
}

#[test]
fn toast_duration_scales_with_length() {
    assert_eq!(
        toast_duration("Sam is playing too", "LAN"),
        Duration::from_secs(8)
    );
    let saves = toast_duration(
        "EOS saves stay on this PC",
        "Saved locally by PeerParty. They won't sync to the cloud",
    );
    assert!(
        saves >= Duration::from_secs(12),
        "saves toast should stay readable: {saves:?}"
    );
    assert_eq!(
        toast_duration("Title", &"x".repeat(300)),
        Duration::from_secs(15)
    );
}

/// The README's overlay screenshot (docs/images/overlay.png): made-up players over a
/// dusk drawn in code. Run by hand:
/// `PEERPARTY_PREVIEW_DIR=<dir> cargo test -p peerparty readme_ -- --ignored`.
#[test]
#[ignore = "makes the README's screenshots; run by hand with PEERPARTY_PREVIEW_DIR"]
fn readme_overlay_screenshot() {
    let Some(dir) = std::env::var_os("PEERPARTY_PREVIEW_DIR") else {
        return;
    };
    peerparty_rt::i18n::set("en");
    let ctx = egui::Context::default();
    theme::install_fonts(&ctx);
    let (mut tex, mut prefs) = (Textures::default(), Prefs::default());
    let mut o = Overlay::new("Sample Game".into());
    o.state = GameState::from_json(&serde_json::json!({
        "t": "state",
        "me": {"id": "aa", "name": "Robin"},
        "voice": {"in_use": true, "mic": true},
        "peers": [
            {"id": "bb", "name": "Jules", "with_me": true, "ip": "192.168.1.24", "via": "lan"},
            {"id": "cc", "name": "Mika", "with_me": true, "via": "room"},
            {"id": "dd", "name": "Nova", "status": "In the menus", "via": "public", "fp": "4f2a-91c0-77de-0b13"},
            {"id": "ee", "name": "Theo", "status": "Exploring", "ip": "192.168.1.31", "via": "lan"}
        ],
        "lobby": {"id": "x", "kind": "eos.lobby", "max": 4, "members": [
            {"id": "aa", "name": "Robin", "owner": true}, {"id": "bb", "name": "Jules"}, {"id": "cc", "name": "Mika"}
        ]},
        "pending": [{"id": 3, "from": "dd", "name": "Nova", "kind": "invited you"}],
        "can_invite": true,
        "internet": [
            {"mode": "room", "online": true, "nat": "hole-punch friendly", "peers": [{"name": "Mika", "rtt_ms": 28}]},
            {"mode": "public", "online": true, "nat": "hole-punch friendly", "peers": [{"name": "Nova", "rtt_ms": 41}]}
        ]
    }));
    o.open(Page::Players, false);
    draw(&ctx, &mut tex, &mut o, &mut prefs, Nav::default());
    let c = draw(&ctx, &mut tex, &mut o, &mut prefs, Nav::default());
    // A dusk: a sky going warm toward the horizon, two ranges of hills.
    let mix = |a: [f32; 3], b: [f32; 3], t: f32| -> [f32; 3] {
        [0, 1, 2].map(|i| a[i] + (b[i] - a[i]) * t.clamp(0.0, 1.0))
    };
    let rgb: Vec<u8> = c
        .px
        .iter()
        .enumerate()
        .flat_map(|(i, p)| {
            let (x, y) = ((i % c.w) as f32, (i / c.w) as f32 / c.h as f32);
            let mut bg = mix([18.0, 20.0, 48.0], [196.0, 110.0, 70.0], (y - 0.15) / 0.55);
            for (base, amp, freq, color) in [
                (0.62, 0.05, 0.004, [52.0, 36.0, 70.0]),
                (0.74, 0.04, 0.007, [24.0, 20.0, 40.0]),
            ] {
                if y > base + amp * (x * freq).sin() + amp * 0.5 * (x * freq * 2.7 + 1.3).sin() {
                    bg = color;
                }
            }
            // The overlay is drawn premultiplied over the game.
            let a = (p >> 24) as f32 / 255.0;
            [(p >> 16) & 0xff, (p >> 8) & 0xff, p & 0xff]
                .into_iter()
                .zip(bg)
                .map(move |(v, b)| (v as f32 + b * (1.0 - a)).min(255.0) as u8)
        })
        .collect();
    image::RgbImage::from_raw(c.w as u32, c.h as u32, rgb)
        .unwrap()
        .save(std::path::Path::new(&dir).join("overlay.png"))
        .unwrap();
}

/// Live telemetry header pill formats FPS / frame-time cleanly, maps health colors accurately,
/// and renders cleanly across both standard and narrow split-screen panes.
#[test]
fn telemetry_header_pill_colors_and_renders() {
    peerparty_rt::i18n::set("en");
    assert_eq!(
        render::telemetry_health_color(Some(60.0), Some(16.6)),
        theme::GOOD
    );
    assert_eq!(
        render::telemetry_health_color(Some(55.0), Some(18.1)),
        theme::GOOD
    );
    assert_eq!(
        render::telemetry_health_color(Some(42.0), Some(23.8)),
        theme::WARN
    );
    assert_eq!(
        render::telemetry_health_color(Some(24.0), Some(41.6)),
        theme::BAD
    );
    assert_eq!(
        render::telemetry_health_color(None, Some(16.0)),
        theme::GOOD
    );
    assert_eq!(
        render::telemetry_health_color(None, Some(25.0)),
        theme::WARN
    );
    assert_eq!(render::telemetry_health_color(None, Some(40.0)), theme::BAD);
    assert_eq!(
        render::telemetry_text(Some(60.0), Some(16.6)).as_deref(),
        Some("60 FPS · 16.6 ms")
    );
    assert_eq!(
        render::telemetry_text(Some(59.6), None).as_deref(),
        Some("60 FPS")
    );
    assert_eq!(
        render::telemetry_text(None, Some(16.64)).as_deref(),
        Some("16.6 ms")
    );
    assert_eq!(render::telemetry_text(None, None), None);

    let ctx = egui::Context::default();
    theme::install_fonts(&ctx);
    let (mut tex, mut prefs) = (Textures::default(), Prefs::default());
    let mut o = Overlay::new("Sample Game".into());
    o.state = sample_state();
    o.seats = Some(two_seats());
    o.audio_muted = false;
    o.fps = Some(60.0);
    o.frame_ms = Some(16.6);
    o.can_open_full_menu = true;
    o.monitor_label = Some("M2".into());
    o.open(Page::SplitScreen, false);

    // Render on a standard pane and verify Select on Full Menu emits Cmd::OpenFullMenu.
    let cmds = press(
        &ctx,
        &mut tex,
        &mut o,
        &mut prefs,
        Nav {
            act: NavAct {
                select: true,
                ..NavAct::default()
            },
            ..Nav::default()
        },
    );
    assert!(cmds.iter().any(|c| matches!(c, Cmd::OpenFullMenu)));

    // Render on a narrow pane (two players sharing a secondary monitor) without panicking.
    let narrow_input = egui::RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(420.0, 540.0))),
        ..Default::default()
    };
    let mut cmds = Vec::new();
    let out = ctx.run_ui(narrow_input, |ui| {
        o.frame(ui, Nav::default(), &mut prefs, &mut cmds);
    });
    tex.apply(out.textures_delta);
    assert!(!out.shapes.is_empty());
    assert!(
        o.panel
            .is_some_and(|p| p.width() <= 420.0 && p.height() <= 540.0)
    );
    // Non-finite telemetry values are ignored rather than formatted as "inf" / "0".
    assert_eq!(
        render::telemetry_text(Some(f32::NAN), Some(f32::INFINITY)),
        None
    );
    assert_eq!(
        render::telemetry_health_color(Some(f32::NAN), Some(f32::INFINITY)),
        theme::TEXT3
    );
}

/// Activating an alert row that opens the Network tab highlights the Network tab
/// in that same frame (not waiting for a subsequent input).
#[test]
fn row_action_opening_network_highlights_network_tab_immediately() {
    peerparty_rt::i18n::set("en");
    let ctx = egui::Context::default();
    theme::install_fonts(&ctx);
    let (mut tex, mut prefs) = (Textures::default(), Prefs::default());
    let mut o = Overlay::new("Game".into());
    o.state = GameState::from_json(&serde_json::json!({
        "t": "state",
        "lan_unreachable": 2,
        "lan_other_version": 1,
        "internet": []
    }));
    o.open(Page::Players, false);
    draw(&ctx, &mut tex, &mut o, &mut prefs, Nav::default());
    let opened = draw(
        &ctx,
        &mut tex,
        &mut o,
        &mut prefs,
        Nav {
            act: NavAct {
                select: true,
                ..NavAct::default()
            },
            ..Nav::default()
        },
    );
    assert_eq!(o.page, Page::Network);
    let again = draw(&ctx, &mut tex, &mut o, &mut prefs, Nav::default());
    assert_eq!(
        opened.px, again.px,
        "the frame that opens Network already highlights the Network tab"
    );
}

/// Clicking a tab repaints immediately (even when selection was already 0) and does
/// not arm `sel_moved` from the previous page's row key.
#[test]
fn clicking_tab_switches_without_arming_sel_moved() {
    peerparty_rt::i18n::set("en");
    let ctx = egui::Context::default();
    theme::install_fonts(&ctx);
    let (mut tex, mut prefs) = (Textures::default(), Prefs::default());
    let mut o = Overlay::new("Game".into());
    o.state = sample_state();
    o.open(Page::Players, false);
    press(&ctx, &mut tex, &mut o, &mut prefs, Nav::default());
    let panel = o.panel.expect("panel drawn");
    let tab_y = panel.top() + 20.0 + 58.0 + 16.0;
    let mut switched = false;
    for x in ((panel.left() as i32 + 120)..(panel.left() as i32 + 360)).step_by(20) {
        let mut o2 = Overlay::new("Game".into());
        o2.state = sample_state();
        o2.open(Page::Players, false);
        press(&ctx, &mut tex, &mut o2, &mut prefs, Nav::default());
        click(
            &ctx,
            &mut tex,
            &mut o2,
            &mut prefs,
            Pos2::new(x as f32, tab_y),
        );
        if o2.page == Page::Network {
            assert!(
                o2.sel_moved.is_none(),
                "tab click must not arm sel_moved lockout"
            );
            switched = true;
            break;
        }
    }
    assert!(switched, "click should hit the Network tab");
}

#[test]
fn move_sel_and_clamp_sel_match_vec_reference_across_all_cases() {
    let make_rows = |flags: &[bool]| -> Vec<Row> {
        flags
            .iter()
            .map(|&sel| {
                let mut r = Row::info("", "");
                r.selectable = sel;
                r
            })
            .collect()
    };
    let ref_clamp = |rows: &[Row], sel: usize| -> usize {
        let selectable: Vec<usize> = rows
            .iter()
            .enumerate()
            .filter(|(_, r)| r.selectable)
            .map(|(i, _)| i)
            .collect();
        if selectable.contains(&sel) {
            sel
        } else {
            selectable.first().copied().unwrap_or(0)
        }
    };
    let ref_move = |rows: &[Row], mut sel: usize, down: bool, up: bool| -> (usize, bool) {
        let selectable: Vec<usize> = rows
            .iter()
            .enumerate()
            .filter(|(_, r)| r.selectable)
            .map(|(i, _)| i)
            .collect();
        if !selectable.contains(&sel) {
            sel = selectable.first().copied().unwrap_or(0);
        }
        let pos = selectable.iter().position(|&i| i == sel).unwrap_or(0);
        let mut scrolled = false;
        if down && pos + 1 < selectable.len() {
            sel = selectable[pos + 1];
            scrolled = true;
        }
        if up && pos > 0 {
            sel = selectable[pos - 1];
            scrolled = true;
        }
        (sel, scrolled)
    };

    let patterns: &[&[bool]] = &[
        &[],
        &[false],
        &[false, false, false],
        &[true],
        &[false, true, false],
        &[true, false, false, true, false, true],
        &[false, false, true, true, false, true, false, false],
    ];
    for pat in patterns {
        let rows = make_rows(pat);
        for sel in 0..=rows.len() + 1 {
            assert_eq!(
                super::render::clamp_sel(&rows, sel),
                ref_clamp(&rows, sel),
                "clamp mismatch for pat={pat:?}, sel={sel}"
            );
            for (down, up) in [(false, false), (true, false), (false, true), (true, true)] {
                assert_eq!(
                    super::render::move_sel(&rows, sel, down, up),
                    ref_move(&rows, sel, down, up),
                    "move mismatch for pat={pat:?}, sel={sel}, down={down}, up={up}"
                );
            }
        }
    }
}
