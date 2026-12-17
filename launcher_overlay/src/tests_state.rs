use super::tests_render::{draw, two_seats};
use super::*;
use eframe::egui::Vec2;
use peerparty_launcher_gfx::raster::{Canvas, Textures};
use peerparty_launcher_rt::store::Prefs;

pub(super) fn sample_state() -> GameState {
    GameState::from_json(&serde_json::json!({
        "t": "state",
        "me": {"id": "aa", "name": "Kim"},
        "peers": [
            {"id": "bb", "name": "Sam", "status": "", "with_me": true, "ip": "192.168.1.20", "same_build": true},
            {"id": "cc", "name": "Alex", "status": "In the menus", "with_me": false, "ip": "192.168.1.31", "same_build": false}
        ],
        "lobby": {"id": "x", "kind": "eos.lobby", "max": 4, "members": [
            {"id": "aa", "name": "Kim", "owner": true}, {"id": "bb", "name": "Sam", "owner": false}
        ]},
        "pending": [{"id": 3, "from": "cc", "name": "Alex", "kind": "invited you"}],
        "can_invite": true,
        "sdks": ["Eos", "Steam"],
        "internet": [{"mode": "room", "online": true, "nat": "hole-punch friendly",
            "port_map": "UPnP: external port 49294", "dht_nodes": 38, "found": 2, "blocked": 0,
            "peers": [{"name": "Sam", "rtt_ms": 23, "bridged": true, "resent": 0, "ipv6": true}]}]
    }))
}

/// No internet address reaches the overlay's text, whatever the hook sends: public
/// and room peers show how they connect, a LAN peer only a private address.
#[test]
fn no_internet_address_on_any_page() {
    let mut o = Overlay::new("Game".into());
    o.state = GameState::from_json(&serde_json::json!({
        "t": "state",
        "me": {"id": "aa", "name": "Kim"},
        "peers": [
            {"id": "bb", "name": "Sam", "with_me": false, "ip": "192.168.1.20", "via": "lan"},
            {"id": "cc", "name": "Pat", "with_me": false, "ip": "203.0.113.7", "via": "public", "fp": "abcd-ef01-2345-6789"},
            {"id": "dd", "name": "Kim", "with_me": true, "ip": "198.51.100.4", "via": "room"},
            {"id": "ee", "name": "Old", "with_me": false, "ip": "8.8.8.8"}
        ],
        "can_invite": true,
        "internet": [{"mode": "public", "online": true, "nat": "symmetric 192.0.2.9",
            "port_map": "UPnP: external port 5000 at 203.0.113.7:5000", "peers": [{"name": "Pat", "rtt_ms": 5, "address": "198.18.7.9"}, {"name": "1.1.1.1", "rtt_ms": 6, "address": "203.0.113.8"}]}]
    }));
    let mut text = String::new();
    let pages = [
        Page::Network,
        Page::Details,
        Page::Players,
        Page::Profile("bb".into()),
        Page::Profile("cc".into()),
        Page::Profile("dd".into()),
        Page::Profile("ee".into()),
    ];
    for page in pages {
        o.open(page, false);
        for r in o.rows() {
            text.push_str(&format!("{} | {} | {}\n", r.title, r.detail, r.value));
        }
    }
    assert!(text.contains("external port 5000"), "{text}");
    assert!(text.contains("IP to type: 198.18.7.9"), "{text}");
    for bad in [
        "203.0.113.8",
        "203.0.113.7",
        "198.51.100.4",
        "8.8.8.8",
        "192.0.2.9",
        "1.1.1.1",
    ] {
        assert!(!text.contains(bad), "{bad} shown:\n{text}");
    }
    assert!(text.contains("192.168.1.20"), "{text}");
    assert!(text.contains("abcd-ef01-2345-6789"), "{text}");
    assert!(text.contains("Block this player"), "{text}");
    // Block is only offered (and only sent) for a public player.
    let mut out = Vec::new();
    let mut prefs = Prefs::default();
    o.act(Action::Block(0), &mut prefs, &mut out);
    assert!(out.is_empty());
    // The first press asks; the second blocks; Undo takes it back.
    o.act(Action::Block(1), &mut prefs, &mut out);
    assert!(out.is_empty(), "one press blocked");
    o.act(Action::Block(1), &mut prefs, &mut out);
    assert!(matches!(&out[..], [Cmd::Hook(HostMsg::Block { peer })] if peer == "cc"));
    let undo = o
        .rows()
        .into_iter()
        .find(|r| r.main == Action::Unblock)
        .expect("no Undo row");
    assert!(
        undo.title.contains(&o.state.peers[1].name),
        "{}",
        undo.title
    );
    out.clear();
    o.act(Action::Unblock, &mut prefs, &mut out);
    assert!(matches!(&out[..], [Cmd::Hook(HostMsg::Unblock { peer })] if peer == "cc"));
}

/// Your own IP and other players' routable IPs are shown (with one-click Copy IP) across
/// virtual LAN, single-copy internet, and Official Servers split-screen modes, while any
/// public internet address in `me.ip` / `me.stand_in` is refused.
#[test]
fn overlay_shows_own_and_peer_routable_ips_and_copies_them() {
    let mut o = Overlay::new("Game".into());
    o.state = GameState::from_json(&serde_json::json!({
        "t": "state",
        "me": {"id": "aa", "name": "Kim", "ip": "192.168.1.10", "stand_in": "198.18.4.5"},
        "internet_on": true,
        "internet_configured": true,
        "peers": [
            {"id": "bb", "name": "Sam", "with_me": false, "ip": "10.251.9.42", "via": "lan", "this_pc": true},
            {"id": "cc", "name": "Pat", "with_me": false, "ip": "", "via": "room"}
        ],
        "internet": [{"mode": "room", "online": true, "nat": "open", "peers": [{"name": "Pat", "rtt_ms": 18, "address": "10.244.7.8"}]}]
    }));
    // Network page shows both own LAN IP and single-copy internet stand-in IP.
    o.open(Page::Network, false);
    let net_rows = o.rows();
    assert!(
        net_rows
            .iter()
            .any(|r| r.title == "Your IP: 192.168.1.10" && r.main == Action::CopyMyIp)
    );
    assert!(
        net_rows
            .iter()
            .any(|r| r.title == "Your internet IP: 198.18.4.5" && r.main == Action::CopyMyStandIn)
    );

    // Players page shows both local virtual LAN IP and internet player's virtual LAN IP.
    o.open(Page::Players, false);
    let player_rows = o.rows();
    let sam = player_rows
        .iter()
        .find(|r| r.title == "Sam")
        .expect("Sam listed");
    assert!(sam.detail.contains("10.251.9.42"), "{}", sam.detail);
    let pat = player_rows
        .iter()
        .find(|r| r.title == "Pat")
        .expect("Pat listed");
    assert!(pat.detail.contains("10.244.7.8"), "{}", pat.detail);

    // Profile page offers Copy IP for any player with a routable IP.
    o.open(Page::Profile("cc".into()), false);
    assert!(
        o.rows()
            .iter()
            .any(|r| r.title == "IP to type: 10.244.7.8" && r.main == Action::CopyPeerIp(1))
    );

    // Acting on CopyMyIp / CopyMyStandIn / CopyPeerIp sends HostMsg::Copy and shows a notice.
    let mut prefs = Prefs::default();
    let mut out = Vec::new();
    o.act(Action::CopyMyIp, &mut prefs, &mut out);
    assert!(matches!(&out[..], [Cmd::Hook(HostMsg::Copy { text })] if text == "192.168.1.10"));
    assert!(
        o.notice
            .as_ref()
            .is_some_and(|(n, _)| n.contains("192.168.1.10"))
    );
    out.clear();
    o.act(Action::CopyMyStandIn, &mut prefs, &mut out);
    assert!(matches!(&out[..], [Cmd::Hook(HostMsg::Copy { text })] if text == "198.18.4.5"));
    out.clear();
    o.act(Action::CopyPeerIp(1), &mut prefs, &mut out);
    assert!(matches!(&out[..], [Cmd::Hook(HostMsg::Copy { text })] if text == "10.244.7.8"));

    // Official Servers split-screen mode uses Copy IP as the primary action on local peers
    // and drops public IPs if they ever appear in `me.ip` / `me.stand_in`.
    o.state = GameState::from_json(&serde_json::json!({
        "t": "state",
        "official_servers": true,
        "me": {"id": "aa", "name": "Player 1", "ip": "203.0.113.9", "stand_in": "8.8.8.8"},
        "peers": [{"id": "bb", "name": "Player 2", "ip": "10.251.9.42", "via": "lan", "this_pc": true}]
    }));
    assert!(o.state.me_ip.is_empty() && o.state.me_stand_in.is_empty());
    o.open(Page::Players, false);
    let p2 = o
        .rows()
        .into_iter()
        .find(|r| r.title == "Player 2")
        .expect("Player 2 listed");
    assert_eq!(p2.main, Action::CopyPeerIp(0));
}

/// A dedicated server is listed by its own name as a server: no version warning
/// (its program is never the client's), Join only, and nothing to invite it to.
#[test]
fn a_dedicated_server_is_listed_as_a_server() {
    let mut o = Overlay::new("Game".into());
    o.state = GameState::from_json(&serde_json::json!({
        "t": "state",
        "me": {"id": "aa", "name": "Kim"},
        "peers": [
            {"id": "bb", "name": "My World", "server": true, "ip": "192.168.1.20", "via": "lan", "same_build": false},
            {"id": "cc", "name": "Sam", "ip": "192.168.1.31", "via": "lan", "same_build": false}
        ],
        "can_invite": true
    }));
    o.open(Page::Players, false);
    let rows = o.rows();
    let server = rows
        .iter()
        .find(|r| r.title == "My World")
        .expect("the server is listed");
    assert_eq!(server.detail, "Dedicated server  \u{b7}  192.168.1.20");
    assert!(
        server.main == Action::Join(0)
            && server.second_label.is_empty()
            && server.third_label.is_empty()
    );
    let sam = rows.iter().find(|r| r.title == "Sam").unwrap();
    assert!(
        sam.detail.contains("a different version of the game"),
        "a player still gets the warning"
    );
    assert!(
        !sam.second_label.is_empty(),
        "a player can still be invited"
    );
    o.open(Page::Players, true);
    let rows = o.rows();
    assert!(
        !rows.iter().any(|r| r.title == "My World"),
        "nothing to invite a server to"
    );
    // Players and servers are listed apart, each under its heading.
    o.open(Page::Players, false);
    let headers: Vec<String> = o
        .rows()
        .iter()
        .filter(|r| r.header)
        .map(|r| r.title.clone())
        .collect();
    assert_eq!(headers, [t!("overlay.net_home"), t!("overlay.sec_servers")]);
}

/// A new player is "playing too", a new server "is running", and the player's
/// own other copy on this PC gets no notice.
#[test]
fn arrival_notices_tell_players_servers_and_your_own_copies_apart() {
    let st = GameState::from_json(&serde_json::json!({
        "t": "state",
        "peers": [
            {"id": "bb", "name": "Sam"},
            {"id": "cc", "name": "My World", "server": true, "this_pc": true},
            {"id": "dd", "name": "Kim (2)", "this_pc": true}
        ]
    }));
    assert_eq!(
        arrival_text(&st.peers[0]).as_deref(),
        Some("Sam is playing")
    );
    assert_eq!(
        arrival_text(&st.peers[1]).as_deref(),
        Some("Server My World is online")
    );
    assert_eq!(arrival_text(&st.peers[2]), None);
}

/// The Network page's internet switch: it shows the game's state,
/// Select flips it (saved, and sent to the game), left / right still switch pages,
/// and off hides the room and public status. Not set up: no switch, just how to.
/// With a voice chat on, Players has the microphone switch and a player's page
/// "Mute their voice"; each goes to the hook.
#[test]
fn voice_switches_show_while_voice_is_on() {
    let mut o = Overlay::new("Game".into());
    o.state = sample_state();
    o.open(Page::Players, false);
    assert!(
        !o.rows().iter().any(|r| r.main == Action::ToggleMic),
        "no voice, no switch"
    );
    o.state.voice_in_use = true;
    o.state.mic_on = true;
    assert!(o.rows().iter().any(|r| r.main == Action::ToggleMic));
    // Someone in your lobby: A mutes them right from their row.
    let sam = o.rows().into_iter().find(|r| r.title == "Sam").unwrap();
    assert_eq!(
        (sam.main, sam.main_label, sam.third),
        (
            Action::ToggleMute(0),
            t!("overlay.mute"),
            Action::Profile(0)
        )
    );
    let mut out = Vec::new();
    let mut p = Prefs::default();
    o.act(Action::ToggleMic, &mut p, &mut out);
    assert!(matches!(&out[..], [Cmd::Hook(HostMsg::Mic { on: false })]));
    let id = o.state.peers[0].id.clone();
    o.open(Page::Profile(id.clone()), false);
    assert!(o.rows().iter().any(|r| r.main == Action::ToggleMute(0)));
    out.clear();
    o.act(Action::ToggleMute(0), &mut p, &mut out);
    assert!(matches!(&out[..], [Cmd::Hook(HostMsg::Mute { peer, on: true })] if *peer == id));
}

#[test]
fn internet_page_switches_internet_play() {
    let mut o = Overlay::new("Game".into());
    o.state = sample_state();
    assert!(
        o.state.internet_on && o.state.internet_configured,
        "an older hook's state reads as on and set up"
    );
    o.open(Page::Network, false);
    let rows = o.rows();
    let top = rows.iter().find(|r| r.selectable).unwrap();
    assert_eq!(
        (top.title.as_str(), top.value.as_str()),
        ("Internet play", "On")
    );
    assert!(
        top.change.is_none(),
        "left / right stay free for switching pages"
    );
    assert!(top.main == Action::ToggleInternet);
    assert!(rows.iter().any(|r| r.title.starts_with("Your room")));

    let mut prefs = Prefs::default();
    let mut out = Vec::new();
    o.act(Action::ToggleInternet, &mut prefs, &mut out);
    assert!(!prefs.internet);
    assert!(
        matches!(&out[..], [Cmd::Prefs, Cmd::Hook(HostMsg::Set { key, value })] if key == "internet" && value == "off")
    );
    let rows = o.rows();
    assert_eq!(rows.iter().find(|r| r.selectable).unwrap().value, "Off");
    assert!(
        !rows.iter().any(|r| r.title.starts_with("Your room")),
        "no status while off"
    );

    // The game's own report wins over the saved setting (say an environment value
    // started it off): Select turns on what the game shows as off.
    let mut s = sample_state();
    s.internet_on = false;
    o.state = s;
    let mut prefs = Prefs::default();
    let mut out = Vec::new();
    o.act(Action::ToggleInternet, &mut prefs, &mut out);
    assert!(prefs.internet && o.state.internet_on);
    assert!(
        matches!(&out[..], [Cmd::Prefs, Cmd::Hook(HostMsg::Set { value, .. })] if value == "on")
    );

    o.state = GameState::from_json(
        &serde_json::json!({"t": "state", "internet_on": true, "internet_configured": false, "internet": []}),
    );
    let rows = o.rows();
    assert!(rows.iter().all(|r| r.main != Action::ToggleInternet));
    assert!(rows.iter().any(|r| r.title == "Internet play isn't set up"));

    // Room fingerprint shows on Network and Connection details so friends can compare rooms.
    o.state = GameState::from_json(&serde_json::json!({
        "t": "state",
        "internet_on": true,
        "internet_configured": true,
        "internet": [{
            "mode": "room",
            "room": "a1b2c3d4",
            "online": true,
            "nat": "hole-punch friendly",
            "port_map": "",
            "dht_nodes": 40,
            "found": 1,
            "blocked": 0,
            "peers": []
        }]
    }));
    o.open(Page::Network, false);
    assert!(
        o.rows().iter().any(|r| r.title.contains("Room a1b2c3d4")),
        "network row names the room"
    );
    o.open(Page::Details, false);
    assert!(
        o.rows().iter().any(|r| r.title.contains("Room a1b2c3d4")),
        "details header names the room"
    );
}

/// A firewall problem is the Network page's first row (and Players'): Fix asks the host to fix it
/// (public networks too from the second button), and players we can't reach get a
/// row saying where to fix it. Without either (an older hook), nothing extra shows.
#[test]
fn internet_page_warns_about_the_firewall_and_fixes_it() {
    let mut o = Overlay::new("Game".into());
    o.state = sample_state();
    assert_eq!(o.state.lan_unreachable, None, "an older hook doesn't say");
    o.open(Page::Network, false);
    let rows = o.rows();
    assert!(
        !rows
            .iter()
            .any(|r| matches!(r.main, Action::FixFirewall(_))
                || r.title.contains("can't be reached"))
    );

    let mut v = serde_json::json!({"t": "state", "internet": [], "lan_unreachable": 2});
    o.state = GameState::from_json(&v);
    assert_eq!(o.state.lan_unreachable, Some(2));
    o.firewall = Some(Firewall {
        title: "Windows Firewall blocks game.exe".into(),
        detail: "Other players can't connect to you".into(),
    });
    let rows = o.rows();
    let top = rows.iter().find(|r| r.selectable).unwrap();
    assert_eq!(top.title, "Windows Firewall blocks game.exe");
    assert!(top.main == Action::FixFirewall(false) && top.second == Action::FixFirewall(true));
    assert!(
        top.change.is_none(),
        "left / right stay free for switching pages"
    );
    assert!(
        rows.iter()
            .any(|r| r.title == "2 players on your network can't be reached"),
        "{:?}",
        rows.iter().map(|r| &r.title).collect::<Vec<_>>()
    );
    assert!(
        !rows.iter().any(|r| r.title.contains("PeerParty version")),
        "nobody on another version"
    );

    let mut prefs = Prefs::default();
    let mut out = Vec::new();
    o.act(Action::FixFirewall(false), &mut prefs, &mut out);
    o.act(Action::FixFirewall(true), &mut prefs, &mut out);
    assert!(matches!(
        &out[..],
        [Cmd::FixFirewall(false), Cmd::FixFirewall(true)]
    ));

    o.open(Page::Players, false);
    let players = o.rows();
    let top = players.iter().find(|r| r.selectable).unwrap();
    assert_eq!(
        top.title, "Windows Firewall blocks game.exe",
        "Players leads with it too"
    );
    // Two problems: the first, Fix and all, with a way to the other on Network.
    assert!(top.main == Action::FixFirewall(false) && top.third == Action::Open(PageRef::Network));
    assert!(
        !players.iter().any(|r| r.title.contains("can't be reached")),
        "the rest are on Network"
    );
    o.open(Page::Network, false);
    v["lan_unreachable"] = 0.into();
    o.state = GameState::from_json(&v);
    o.firewall = None;
    let rows = o.rows();
    assert!(
        !rows
            .iter()
            .any(|r| matches!(r.main, Action::FixFirewall(_))
                || r.title.contains("can't be reached"))
    );
}

/// Players of the game on another PeerParty never show up as players: the Network
/// page says how many, and who should update.
#[test]
fn players_on_another_peerparty_are_explained() {
    let mut o = Overlay::new("Game".into());
    o.state = GameState::from_json(
        &serde_json::json!({"t": "state", "internet": [], "lan_unreachable": 0, "lan_other_version": 2, "lan_newer_version": true}),
    );
    o.open(Page::Network, false);
    let rows = o.rows();
    let row = rows
        .iter()
        .find(|r| r.title == "2 players of this game run a different version of PeerParty")
        .expect("the row");
    assert!(
        row.detail
            .starts_with("Theirs is newer: update PeerParty on this PC"),
        "{}",
        row.detail
    );
    o.state = GameState::from_json(
        &serde_json::json!({"t": "state", "internet": [], "lan_other_version": 1, "lan_newer_version": false}),
    );
    let rows = o.rows();
    let row = rows
        .iter()
        .find(|r| r.title == "A player of this game runs a different version of PeerParty")
        .expect("the row");
    assert!(
        row.detail
            .starts_with("Theirs is older: they need to update"),
        "{}",
        row.detail
    );
    o.state = GameState::from_json(&serde_json::json!({"t": "state", "internet": []}));
    assert!(!o.rows().iter().any(|r| r.title.contains("PeerParty")));
}

/// Left or right on the Network page's switch row goes to Players (the other tab).
#[test]
fn internet_switch_leaves_left_right_to_pages() {
    let ctx = egui::Context::default();
    theme::install_fonts(&ctx);
    let mut tex = Textures::default();
    let mut prefs = Prefs::default();
    let mut o = Overlay::new("Game".into());
    o.state = sample_state();
    o.open(Page::Network, false);
    draw(&ctx, &mut tex, &mut o, &mut prefs, Nav::default());
    draw(
        &ctx,
        &mut tex,
        &mut o,
        &mut prefs,
        Nav {
            right: true,
            ..Nav::default()
        },
    );
    assert_eq!(o.page, Page::Players);
    assert!(prefs.internet, "switching pages doesn't flip it");
    o.open(Page::Network, false);
    draw(&ctx, &mut tex, &mut o, &mut prefs, Nav::default());
    draw(
        &ctx,
        &mut tex,
        &mut o,
        &mut prefs,
        Nav {
            select: true,
            ..Nav::default()
        },
    );
    assert_eq!(o.page, Page::Network);
    assert!(!prefs.internet && !o.state.internet_on, "Select flips it");
}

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
    let dir = std::env::var_os("PEERPARTY_PREVIEW_DIR");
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
                o.frame(ui, Nav::default(), &mut prefs, &mut out_cmds)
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
    peerparty_launcher_rt::i18n::set("en");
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
    if let Some(d) = std::env::var_os("PEERPARTY_PREVIEW_DIR") {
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
    peerparty_launcher_rt::i18n::set("en");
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
    peerparty_launcher_rt::i18n::set("en");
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
    peerparty_launcher_rt::i18n::set("en");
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

/// Game Audio mute toggle and Full Menu escalation rows appear in SplitScreen (and at the
/// top of Players when solo on a secondary/composited monitor) and emit the right commands.
#[test]
fn audio_mute_and_full_menu_rows_emit_commands() {
    peerparty_launcher_rt::i18n::set("en");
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
fn no_ip_redacts_bracketed_ipv6_punctuated_and_prefixed_public_ips() {
    let cases = [
        (
            "UPnP: external port 5000 at [2001:db8::1]:5000",
            "UPnP: external port 5000 at hidden",
        ),
        ("peer at ([2001:db8::1]:7777),", "peer at (hidden),"),
        ("addr:203.0.113.7.", "addr:hidden."),
        ("ip:2001:db8::1.", "ip:hidden."),
        ("203.0.113.7,198.51.100.4", "hidden,hidden"),
        ("mapped ::ffff:203.0.113.7 ok", "mapped hidden ok"),
        (
            "local 192.168.1.20 and 198.18.7.9",
            "local 192.168.1.20 and 198.18.7.9",
        ),
        ("link-local [fe80::1]:5000", "link-local [fe80::1]:5000"),
        ("room a1b2c3d4 at 12:30:45", "room a1b2c3d4 at 12:30:45"),
    ];
    for (input, want) in cases {
        assert_eq!(no_ip(input), want, "input: {input}");
    }
}

#[test]
fn peer_ping_ip_and_official_servers_respect_via_and_mode() {
    peerparty_launcher_rt::i18n::set("en");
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
