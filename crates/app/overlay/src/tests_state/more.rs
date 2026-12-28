use super::sample_state;
use crate::tests_render::{draw, two_seats};
use crate::*;
use egui::{self, Color32, Pos2, Rect, Vec2};
use peerparty_gfx::raster::{Canvas, Textures};
use peerparty_protocol::ipc::{HostMsg, Notice, NoticeCode};
use peerparty_rt::store::Prefs;
use peerparty_rt::t;
use peerparty_ui_kit::theme;
use serde_json::Value;
use std::time::{Duration, Instant};

/// Renders each page to a PNG (in PEERPARTY_PREVIEW_DIR, when set) and checks the
/// pages draw something.
#[test]
fn pages_render() {
    let ctx = egui::Context::default();
    theme::install_fonts(&ctx);
    let mut tex = Textures::default();
    let mut prefs = Prefs::default();
    let mut o = Overlay::new("Sample Game".into());
    o.state = sample_state();
    let (w, h) = (1600usize, 900usize);
    let dir = super::preview_dir();
    let pages = [
        Page::Players,
        Page::SplitScreen,
        Page::Network,
        Page::Details,
        Page::Profile("cc".into()),
    ];
    for (i, page) in pages.into_iter().enumerate() {
        // The second, a split-screen session's own tab (and three tabs).
        o.seats = (i == 1).then(two_seats);
        o.open(page, false);
        o.style = [
            Style::Xbox,
            Style::PlayStation,
            Style::Nintendo,
            Style::Xbox,
            Style::PlayStation,
        ][i];
        // A page with a message and a tip under the panel.
        if i == 3 {
            o.notice = Some((
                "Invite sent: to Sam".into(),
                std::time::Instant::now() + std::time::Duration::from_secs(5),
            ));
            o.tip =
                Some("Tip: if Game Bar opens too, turn off Settings > Gaming > Game Bar".into());
        }
        let mut canvas = Canvas::new(w, h);
        // Two passes: the first lays out, the second draws with fonts ready.
        for _ in 0..2 {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(
                    Pos2::ZERO,
                    Vec2::new(w as f32, h as f32),
                )),
                ..Default::default()
            };
            let mut out_cmds = Vec::new();
            let out = ctx.run_ui(input, |ui| {
                o.frame(ui, Nav::default(), &mut prefs, &mut out_cmds);
            });
            tex.apply(out.textures_delta);
            let prims = ctx.tessellate(out.shapes, out.pixels_per_point);
            canvas.clear(Color32::from_black_alpha(150));
            tex.draw(&mut canvas, &prims, out.pixels_per_point, (0.0, 0.0));
        }
        let opaque = canvas.px.iter().filter(|p| *p >> 24 == 255).count();
        assert!(opaque > 10_000, "page {i} drew {opaque} opaque pixels");
        if let Some(d) = &dir {
            let rgba: Vec<u8> = canvas
                .px
                .iter()
                .flat_map(|p| {
                    // Over a mid-grey "game" so the dim shows.
                    let a = (p >> 24) as f32 / 255.0;
                    let bg = 90.0 * (1.0 - a);
                    [
                        ((p >> 16) & 0xff) as f32 + bg,
                        ((p >> 8) & 0xff) as f32 + bg,
                        (p & 0xff) as f32 + bg,
                        255.0,
                    ]
                })
                .map(|v| v.min(255.0) as u8)
                .collect();
            let img = image::RgbaImage::from_raw(w as u32, h as u32, rgba).unwrap();
            img.save(std::path::Path::new(d).join(format!("overlay-{i}.png")))
                .unwrap();
        }
    }
}

/// A game hosting a session that takes no invites (a Photon room): Players says how the
/// others join it, in the overlay's language, and offers no Invite button.
#[test]
fn a_game_without_invites_says_how_to_join() {
    peerparty_rt::i18n::set("en");
    let mut o = Overlay::new("Game".into());
    o.state = sample_state();
    o.state.can_invite = false;
    o.state.invite_block = Some(InviteBlock::PhotonRoom("EUCSH".into()));
    o.open(Page::Players, false);
    let rows = o.rows();
    let row = rows
        .iter()
        .find(|r| r.title == t!("overlay.invite_all"))
        .unwrap();
    assert!(!row.selectable, "nothing to press");
    assert!(
        row.detail.contains("game's own menu") && row.detail.ends_with("(room EUCSH)"),
        "{}",
        row.detail
    );
    assert_eq!(row.detail, t!("hook.photon_room", room = "EUCSH"));
    // The state carries it as the hook sends it.
    let st = GameState::from_json(
        &serde_json::json!({"t": "state", "invite_block": InviteBlock::PhotonRoom("EUCSH".into()).to_json().to_string().parse::<Value>().unwrap()}),
    );
    assert_eq!(
        st.invite_block,
        Some(InviteBlock::PhotonRoom("EUCSH".into()))
    );
    assert_eq!(st.why_no_invite(), row.detail);
    if let Some(d) = super::preview_dir() {
        let ctx = egui::Context::default();
        theme::install_fonts(&ctx);
        let mut tex = Textures::default();
        let mut prefs = Prefs::default();
        draw(&ctx, &mut tex, &mut o, &mut prefs, Nav::default());
        let c = draw(&ctx, &mut tex, &mut o, &mut prefs, Nav::default());
        let rgba: Vec<u8> =
            c.px.iter()
                .flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8, 255])
                .collect();
        image::RgbaImage::from_raw(c.w as u32, c.h as u32, rgba)
            .unwrap()
            .save(std::path::Path::new(&d).join("overlay-no-invites.png"))
            .unwrap();
    }
}

/// A game whose Steam layer the player turned off: Network says so, with what that
/// costs and where it's turned back on, and Players' invite row names the layer
/// instead of asking to host first. The hook's other invite notes are translated too.
#[test]
fn a_turned_off_layer_is_named_with_what_it_costs() {
    peerparty_rt::i18n::set("en");
    let st = GameState::from_json(
        &serde_json::json!({"t": "state", "layers_off": ["padblock", "steam", "calls"]}),
    );
    assert_eq!(st.layers_off, ["padblock", "steam", "calls"]);
    let mut o = Overlay::new("Game".into());
    o.state = sample_state();
    o.state.can_invite = false;
    o.state.layers_off = st.layers_off;
    // The hook's invite.rs LAYERS_OFF note.
    o.state.invite_block = Some(InviteBlock::LayersOff(vec!["steam".into()]));
    o.open(Page::Network, false);
    let rows = o.rows();
    let steam = rows
        .iter()
        .find(|r| r.title == t!("overlay.layer_off", name = t!("layer.steam")))
        .expect("a row for the Steam layer");
    assert!(
        steam.detail.starts_with(t!("off.steam"))
            && steam.detail.ends_with(t!("overlay.layer_off_where")),
        "{}",
        steam.detail
    );
    assert!(
        rows.iter()
            .any(|r| r.title == t!("overlay.layer_off", name = t!("layer.padblock")))
    );
    // A layer the game page doesn't list: named as written, turned back on where it was turned off.
    let calls = rows
        .iter()
        .find(|r| r.title == t!("overlay.layer_off", name = "calls"))
        .unwrap();
    assert_eq!(calls.detail, t!("overlay.layer_off_env"));
    o.open(Page::Players, false);
    let rows = o.rows();
    let invite = rows
        .iter()
        .find(|r| r.title == t!("overlay.invite_all"))
        .unwrap();
    assert_eq!(
        invite.detail,
        t!("hook.layers_off", names = t!("layer.steam"))
    );
    assert!(
        invite.detail.contains("Steam lobbies") && !invite.detail.contains("Host or join"),
        "{}",
        invite.detail
    );
    assert_eq!(
        block_text(&InviteBlock::LayersOff(vec!["eos".into(), "galaxy".into()])),
        t!(
            "hook.layers_off",
            names = format!("{}, {}", t!("layer.eos"), t!("layer.galaxy"))
        )
    );
    // The game's services left on their own servers, and ones without invites.
    let official = InviteBlock::Official(vec!["Steam".into(), "Photon".into()]);
    assert_eq!(
        block_text(&official),
        t!(
            "hook.official",
            names = "Steam and Photon",
            mode = t!("mode.lan")
        )
    );
    assert_eq!(
        block_text(&InviteBlock::Unsupported(vec!["PlayFab Party".into()])),
        t!("hook.unsupported", names = "PlayFab Party")
    );
    assert_eq!(
        block_text(&InviteBlock::LearnFirst),
        t!("hook.learn_invite")
    );
    assert_eq!(
        block_text(&InviteBlock::OfficialServers),
        t!("hook.official_servers")
    );
    assert_eq!(
        block_text(&InviteBlock::HostFirst),
        t!("overlay.host_first")
    );
    // A note this build can't read as a block shows as the hook wrote it; none at all
    // asks to host first.
    o.state.invite_block = None;
    o.state.invite_note = "Something the hook said".into();
    assert_eq!(o.state.why_no_invite(), "Something the hook said");
    o.state.invite_note.clear();
    assert_eq!(o.state.why_no_invite(), t!("overlay.host_first"));
}

/// The hook's answers to Join and its invite notes name the player (invite.rs
/// together_detail, nowhere_detail, sent_detail).
#[test]
fn notes_with_a_players_name_are_translated() {
    // The language stays English: it's global, and other tests run alongside.
    let text = |n: Notice| notice_text(&n);
    assert_eq!(
        text(Notice::already_together("Lola")),
        (
            t!("hook.already_together").into(),
            t!("hook.together_detail", name = "Lola")
        )
    );
    assert_eq!(
        text(Notice::cant_join("Lola")),
        (
            t!("hook.cant_join").into(),
            t!("hook.nowhere_detail", name = "Lola")
        )
    );
    assert_eq!(
        text(Notice::invite_sent(&["Lola".into()])),
        (
            t!("hook.invite_sent").into(),
            t!("hook.to_name", name = "Lola")
        )
    );
    let three = ["Lola".to_string(), "Timber".into(), "Sam".into()];
    assert_eq!(
        text(Notice::invite_sent(&three)).1,
        t!("hook.to_players", n = 3)
    );
    assert_eq!(
        text(Notice {
            name: None,
            ..Notice::invite_sent(&["Lola".into()])
        })
        .1,
        t!("hook.to_players", n = 1)
    );
    assert_eq!(
        text(Notice::achievement("First steps")),
        (t!("hook.achievement").into(), "First steps".into())
    );
    assert_eq!(
        text(Notice::nobody_to_invite()),
        (t!("hook.nobody").into(), t!("hook.nobody_detail").into())
    );
    assert_eq!(
        text(Notice::cant_invite(InviteBlock::HostFirst)),
        (
            t!("hook.cant_invite").into(),
            t!("overlay.host_first").into()
        )
    );
    assert_eq!(
        text(Notice::join_asked(InviteBlock::LearnFirst)),
        (
            t!("hook.asked_to_join").into(),
            t!("hook.learn_invite").into()
        )
    );
}

/// "Type a copied room code" with nothing code-like copied (invite.rs type_clipboard).
#[test]
fn nothing_to_paste_is_translated() {
    assert_eq!(
        notice_text(&Notice::no_code_to_paste()),
        (t!("hook.no_code").into(), t!("hook.no_code_detail").into())
    );
}

/// A note without a code this build knows (an older hook's, a newer one's) shows its
/// own words, as they came.
#[test]
fn notes_without_a_known_code_show_their_text() {
    assert_eq!(
        notice_text(&Notice::text("Something new", "from a newer hook")),
        ("Something new".into(), "from a newer hook".into())
    );
    let future = peerparty_protocol::ipc::HookMsg::from_line(
        r#"{"t":"note","code":"from_the_future","title":"Saved","detail":"Your game was saved"}"#,
    );
    let Some(peerparty_protocol::ipc::HookMsg::Note(n)) = future else {
        panic!("{future:?}")
    };
    assert_eq!(n.code, NoticeCode::Text);
    assert_eq!(
        notice_text(&n),
        ("Saved".into(), "Your game was saved".into())
    );
    let mut o = Overlay::new("Game".into());
    o.notice(&n, true);
    assert_eq!(
        o.notice.as_ref().map(|(s, _)| s.as_str()),
        Some("Saved: Your game was saved")
    );
}

/// A Photon room: Players says which room we're in and who is there,
/// Invite sends the code, a received code is typed in from a row, and pasting closes
/// the overlay.
#[test]
fn a_photon_room_shows_its_code_and_types_received_ones() {
    peerparty_rt::i18n::set("en");
    let mut o = Overlay::new("Game".into());
    o.state = sample_state();
    o.state.codes = true;
    o.state.can_invite = true;
    o.state.lobby = Some(LobbyInfo {
        id: "EOXBY".into(),
        kind: "photon.room".into(),
        max: 0,
        members: vec![
            ("a".into(), "Timber".into(), true),
            ("b".into(), "Lola".into(), false),
        ],
    });
    o.state.pending = vec![PendingInvite {
        id: 7,
        from: String::new(),
        name: "Lola".into(),
        kind: "sent you a room code".into(),
        code: "QWERT".into(),
    }];
    o.open(Page::Players, false);
    let rows = o.rows();
    assert_eq!(
        o.caption(),
        None,
        "the room has its row, not the lobby line"
    );
    let room = rows
        .iter()
        .find(|r| r.title.contains("EOXBY"))
        .expect("room row");
    assert!(
        room.title.contains('2') && room.detail.contains("Lola"),
        "{} / {}",
        room.title,
        room.detail
    );
    assert_eq!(room.main, Action::CopyCode);
    let code = rows
        .iter()
        .find(|r| r.title.contains("QWERT"))
        .expect("received code row");
    assert_eq!(code.main, Action::Accept(0));
    assert_eq!(code.second, Action::Decline(0));
    let invite = rows
        .iter()
        .find(|r| r.title == t!("overlay.invite_all"))
        .unwrap();
    assert_eq!(invite.detail, t!("overlay.invite_code_detail"));
    let paste = rows
        .iter()
        .find(|r| r.main == Action::PasteCode)
        .expect("paste row");
    let mut out = Vec::new();
    let mut prefs = Prefs::default();
    o.act(paste.main, &mut prefs, &mut out);
    assert!(
        out.iter().any(|c| matches!(c, Cmd::Hook(HostMsg::Paste)))
            && out.iter().any(|c| matches!(c, Cmd::Close))
    );
    out.clear();
    o.act(Action::Accept(0), &mut prefs, &mut out);
    assert!(
        out.iter()
            .any(|c| matches!(c, Cmd::Hook(HostMsg::Accept { id: 7 })))
            && out.iter().any(|c| matches!(c, Cmd::Close))
    );
}

/// A game that uses Photon alongside a real SDK lobby doesn't show "Type a copied
/// room code" while in that lobby or in the game's invite dialog, and a received
/// room code doesn't hide its sender from the player list.
#[test]
fn hybrid_lobby_hides_paste_and_code_keeps_sender_listed() {
    peerparty_rt::i18n::set("en");
    let mut o = Overlay::new("Game".into());
    o.state = sample_state();
    o.state.codes = true;
    o.state.can_invite = true;
    o.state.lobby = Some(LobbyInfo {
        id: "steam:123".into(),
        kind: "steam.lobby".into(),
        max: 4,
        members: vec![("a".into(), "Timber".into(), true)],
    });
    // Game's invite dialog: no PasteCode row, InviteAll is first.
    o.open(Page::Players, true);
    let rows = o.rows();
    assert!(!rows.iter().any(|r| r.main == Action::PasteCode));
    let first = rows
        .iter()
        .find(|r| r.selectable)
        .expect("first selectable");
    assert_eq!(first.main, Action::InviteAll);
    // Normal open while in the Steam lobby: still no PasteCode row, real invite wording.
    o.open(Page::Players, false);
    let rows = o.rows();
    assert!(!rows.iter().any(|r| r.main == Action::PasteCode));
    let invite = rows.iter().find(|r| r.main == Action::InviteAll).unwrap();
    assert_eq!(invite.detail, t!("overlay.invite_all_detail"));
    // Received room code from a known peer: peer stays listed below, and code sits above PasteCode.
    o.state.lobby = None;
    let peer_id = o.state.peers[0].id.clone();
    o.state.pending = vec![PendingInvite {
        id: 9,
        from: peer_id.clone(),
        name: o.state.peers[0].name.clone(),
        kind: "sent you a room code".into(),
        code: "QWERT".into(),
    }];
    o.open(Page::Players, false);
    let rows = o.rows();
    let code_pos = rows
        .iter()
        .position(|r| r.title.contains("QWERT"))
        .expect("code row");
    let paste_pos = rows
        .iter()
        .position(|r| r.main == Action::PasteCode)
        .expect("paste row");
    assert!(
        code_pos < paste_pos,
        "received code comes before clipboard paste"
    );
    assert!(
        rows.iter().any(|r| r.id == format!("peer {peer_id}")),
        "sender stays in peer list"
    );
}

#[test]
fn one_copy_full_menu_does_not_offer_layout() {
    peerparty_rt::i18n::set("en");
    let mut o = Overlay::new("Game".into());
    o.state = sample_state();
    o.can_open_full_menu = true;
    o.single_copy = true;
    o.open(Page::Players, false);
    let rows = o.rows();
    let full = rows
        .iter()
        .find(|r| r.main == Action::OpenFullMenu)
        .expect("Full Menu row");
    assert_eq!(full.detail, "Perf · Library · Settings");
}

/// Game Audio mute toggle and Full Menu escalation rows appear in SplitScreen (and at the
/// top of Players when solo on a secondary/composited monitor) and emit the right commands.
#[test]
fn audio_mute_and_full_menu_rows_emit_commands() {
    peerparty_rt::i18n::set("en");
    let mut o = Overlay::new("Game".into());
    o.state = sample_state();
    // Default solo non-composited mode: neither row is added to Players.
    o.open(Page::Players, false);
    assert!(
        !o.rows()
            .iter()
            .any(|r| matches!(r.main, Action::ToggleGameAudioMute | Action::OpenFullMenu))
    );

    // Solo on a secondary composited monitor: Full Menu and Sound appear at the top of Players.
    o.can_open_full_menu = true;
    o.monitor_label = Some("M2".into());
    let rows = o.rows();
    let full = rows
        .iter()
        .find(|r| r.main == Action::OpenFullMenu)
        .expect("Full Menu row");
    assert_eq!(full.title, "Full Menu");
    assert_eq!(full.detail, "Layout · Perf · Library · Settings");
    let audio = rows
        .iter()
        .find(|r| r.main == Action::ToggleGameAudioMute)
        .expect("Game Audio row");
    assert_eq!(audio.title, "Sound: On");
    assert_eq!(audio.value, "On");

    // Acting toggles audio_muted and emits Cmd::ToggleGameAudioMute; Full Menu emits Cmd::OpenFullMenu.
    let mut prefs = Prefs::default();
    let mut out = Vec::new();
    o.act(Action::ToggleGameAudioMute, &mut prefs, &mut out);
    assert!(o.audio_muted);
    assert!(matches!(&out[..], [Cmd::ToggleGameAudioMute]));
    let audio_muted = o
        .rows()
        .into_iter()
        .find(|r| r.main == Action::ToggleGameAudioMute)
        .expect("muted row");
    assert_eq!(audio_muted.title, "Sound: Muted");
    assert_eq!(audio_muted.value, "Muted");

    out.clear();
    o.act(Action::OpenFullMenu, &mut prefs, &mut out);
    assert!(matches!(&out[..], [Cmd::OpenFullMenu]));

    // In split-screen mode, both rows live at the top of SplitScreen (not duplicated on Players).
    o.seats = Some(two_seats());
    o.open(Page::SplitScreen, false);
    let split = o.rows();
    assert!(split.iter().any(|r| r.main == Action::OpenFullMenu));
    assert!(split.iter().any(|r| r.main == Action::ToggleGameAudioMute));
    o.open(Page::Players, false);
    assert!(
        !o.rows()
            .iter()
            .any(|r| matches!(r.main, Action::ToggleGameAudioMute | Action::OpenFullMenu))
    );
}

#[test]
fn peer_ping_ip_and_official_servers_respect_via_and_mode() {
    peerparty_rt::i18n::set("en");
    let mut o = Overlay::new("Game".into());
    o.state = GameState::from_json(&serde_json::json!({
        "t": "state",
        "peers": [
            {"id": "lan1", "name": "Alex", "via": "lan", "ip": ""},
            {"id": "room1", "name": "Alex", "via": "room"},
            {"id": "pub1", "name": "Alex", "via": "public", "fp": "1111-2222"}
        ],
        "internet": [
            {
                "mode": "room",
                "online": true,
                "peers": [{"name": "Alex", "rtt_ms": 15, "address": "10.244.0.2"}]
            },
            {
                "mode": "public",
                "online": true,
                "peers": [{"name": "Alex", "rtt_ms": 48, "address": "198.18.2.3"}]
            }
        ]
    }));
    // LAN peer must not inherit an internet peer's stand-in IP or ping.
    assert_eq!(o.ping_of(&o.state.peers[0]), None);
    assert_eq!(o.ip_to_type(&o.state.peers[0]), None);
    // Room and public peers with the same name each resolve against their own mode.
    assert_eq!(
        o.ip_to_type(&o.state.peers[1]).as_deref(),
        Some("10.244.0.2")
    );
    assert_eq!(
        o.ip_to_type(&o.state.peers[2]).as_deref(),
        Some("198.18.2.3")
    );
    assert!(
        o.ping_of(&o.state.peers[1])
            .is_some_and(|p| p.contains("15 ms"))
    );
    assert!(
        o.ping_of(&o.state.peers[2])
            .is_some_and(|p| p.contains("48 ms"))
    );

    // Official Servers mode without a routable IP opens Details rather than SDK Join.
    o.state.official_servers = true;
    o.open(Page::Players, false);
    let lan_row = o
        .rows()
        .into_iter()
        .find(|r| r.id == "peer lan1")
        .expect("LAN peer listed");
    assert_eq!(lan_row.main, Action::Profile(0));
}

#[test]
fn toast_expire_gate_skips_empty_unexpired_and_handles_out_of_order_expiry() {
    let mut o = Overlay::new("Game".into());
    let now = Instant::now();
    let Some(t0) = now.checked_sub(Duration::from_secs(20)) else {
        panic!("monotonic clock too close to epoch");
    };
    let mk_toast = |title: &str, until: Instant| Toast {
        title: title.into(),
        detail: "detail".into(),
        until,
    };

    // Empty fast-path keeps next_toast_expire None.
    assert!(o.toasts.is_empty());
    assert_eq!(o.next_toast_expire, None);
    o.prune_toasts_at(t0);
    assert!(o.toasts.is_empty());
    assert_eq!(o.next_toast_expire, None);
    assert!(o.toast_list().is_empty());
    assert!(!o.has_toasts());

    // Out-of-order expiry durations: later push has an earlier expiry.
    let exp_late = t0 + Duration::from_secs(10);
    let exp_early = t0 + Duration::from_secs(4);
    o.toasts.push_back(mk_toast("late", exp_late));
    o.note_toast_expire(exp_late);
    o.toasts.push_back(mk_toast("early", exp_early));
    o.note_toast_expire(exp_early);
    assert_eq!(o.next_toast_expire, Some(exp_early));

    // Unexpired fast-path leaves both entries and cached min untouched.
    o.prune_toasts_at(t0 + Duration::from_secs(3));
    assert_eq!(o.toasts.len(), 2);
    assert_eq!(o.next_toast_expire, Some(exp_early));

    // Exact boundary expiry evicts `early` and advances next_toast_expire to `late`.
    o.prune_toasts_at(exp_early);
    assert_eq!(o.toasts.len(), 1);
    assert_eq!(o.toasts[0].title, "late");
    assert_eq!(o.next_toast_expire, Some(exp_late));

    // delay_toasts shifts both toast deadlines and next_toast_expire forward.
    let shift = Duration::from_secs(5);
    o.delay_toasts(shift);
    assert_eq!(o.next_toast_expire, Some(exp_late + shift));

    // Exact boundary expiry of delayed toast clears toasts and resets next_toast_expire.
    o.prune_toasts_at(exp_late + shift);
    assert!(o.toasts.is_empty());
    assert_eq!(o.next_toast_expire, None);
}
