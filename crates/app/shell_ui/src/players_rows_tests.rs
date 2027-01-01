use super::*;
use peerparty_rt::game_state::{GameState, NetInfo, Peer};

fn test_peer(name: &str, via: &str) -> Peer {
    Peer {
        id: String::new(),
        name: name.to_string(),
        status: String::new(),
        with_me: false,
        ip: String::new(),
        same_build: true,
        server: false,
        this_pc: false,
        via: via.to_string(),
        fp: String::new(),
        muted: false,
        ports: Vec::new(),
    }
}

#[test]
fn ping_and_ip_filter_by_transport_and_hide_non_room_ips() {
    let mut game = GameState::default();
    game.internet.push(NetInfo {
        mode: "public".to_string(),
        peers: vec![(
            "Alice".to_string(),
            Some(42),
            0,
            "10.0.0.2".to_string(),
            false,
        )],
        ..NetInfo::default()
    });
    game.internet.push(NetInfo {
        mode: "room".to_string(),
        peers: vec![(
            "Alice".to_string(),
            Some(17),
            0,
            "10.0.0.9".to_string(),
            true,
        )],
        ..NetInfo::default()
    });

    // Wrong transport: peer is on "lan", must not pull ping or stand-in IP from internet entries.
    let lan_peer = test_peer("Alice", "lan");
    assert_eq!(ping_of(&game, &lan_peer), None);
    assert_eq!(ip_to_type(&game, &lan_peer), None);

    // Room peer: matches only the "room" transport entry (17ms IPv6, 10.0.0.9), not "public".
    let room_peer = test_peer("Alice", "room");
    let ping = ping_of(&game, &room_peer);
    assert!(
        ping.as_deref().is_some_and(|s| s.contains("17")),
        "expected room RTT 17, got {ping:?}"
    );
    assert_eq!(ip_to_type(&game, &room_peer).as_deref(), Some("10.0.0.9"));

    // Public peer: matches only the "public" transport entry (42ms, 10.0.0.2), not "room".
    let public_peer = test_peer("Alice", "public");
    let pub_ping = ping_of(&game, &public_peer);
    assert!(
        pub_ping.as_deref().is_some_and(|s| s.contains("42")),
        "expected public RTT 42, got {pub_ping:?}"
    );
    assert_eq!(ip_to_type(&game, &public_peer).as_deref(), Some("10.0.0.2"));
}

#[test]
fn ip_copy_pill_caches_cap_and_ip_galleys() {
    let ctx = egui::Context::default();
    let cap_id = egui::Id::unique("ip-copy-cap-w");
    ctx.run_ui(egui::RawInput::default(), |ui| {
        let _ = ip_copy_pill(ui, Icon::Link, "127.0.0.1:7777", "tip", None);
    })
    .textures_delta
    .clear();
    type CapCache = (
        f32,
        std::sync::Arc<egui::Galley>,
        std::sync::Arc<egui::Galley>,
    );
    type EnvCapCache = peerparty_ui_kit::galley_cache::EnvCache<CapCache>;
    let first_cap = ctx.data(|d| d.get_temp::<EnvCapCache>(cap_id));
    ctx.run_ui(egui::RawInput::default(), |ui| {
        let _ = ip_copy_pill(ui, Icon::Link, "127.0.0.1:7777", "tip", None);
    })
    .textures_delta
    .clear();
    let second_cap = ctx.data(|d| d.get_temp::<EnvCapCache>(cap_id));
    if let (Some(a), Some(b)) = (first_cap.as_ref(), second_cap.as_ref()) {
        assert!(std::sync::Arc::ptr_eq(&a.value.1, &b.value.1));
        assert!(std::sync::Arc::ptr_eq(&a.value.2, &b.value.2));
    } else {
        panic!("expected cached copy/copied cap galleys");
    }

    theme::install_fonts(&ctx);
    ctx.run_ui(egui::RawInput::default(), |ui| {
        let _ = ip_copy_pill(ui, Icon::Link, "127.0.0.1:7777", "tip", None);
    })
    .textures_delta
    .clear();
    let refonted_cap = ctx.data(|d| d.get_temp::<EnvCapCache>(cap_id));
    if let (Some(b), Some(rf)) = (second_cap.as_ref(), refonted_cap.as_ref()) {
        assert!(!std::sync::Arc::ptr_eq(&b.value.1, &rf.value.1));
    } else {
        panic!("expected refonted copy cap galley");
    }
}
