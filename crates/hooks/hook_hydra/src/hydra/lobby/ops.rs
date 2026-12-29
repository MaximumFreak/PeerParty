use std::sync::OnceLock;

use peerparty_core::sync::traced::Mutex;
use peerparty_core::{Lobby, PeerId, Permission, Query};

use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::baas::{attr_str, pub_attr};
use crate::util::encoding::random_text;
use crate::util::json::Json;

use super::super::config::{account_id_of, local_identity};
use super::super::{MATCH_NS, PARTY_NS, rollback, ws};
use super::types::{HydraLobby, LobbyState, SEARCH_TIMEOUT, mark_match_notified};

pub(super) fn state() -> &'static Mutex<LobbyState> {
    static STATE: OnceLock<Mutex<LobbyState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new("hydra.lobby", LobbyState::default()))
}

pub(super) fn resolve_host_ip(host_peer: Option<PeerId>) -> String {
    if let Some(peer) = host_peer
        && let Some(lan) = crate::net::lan()
    {
        if peer == lan.me()
            && let Some(own_ip) = crate::net::vlan::own_virtual_ip()
        {
            return own_ip.to_string();
        }
        if let Some(ip) = lan.peer_ip(peer) {
            return ip.to_string();
        }
    }
    if let Some(own_ip) = crate::net::vlan::own_virtual_ip() {
        return own_ip.to_string();
    }
    "127.0.0.1".to_string()
}

pub(super) fn publish_lan_lobby(rec: &HydraLobby, ns: &str) -> Option<String> {
    let lan = crate::net::lan_if_started()?;
    let mut attrs = vec![
        pub_attr("hydra_lobby_id", &rec.lobby_id),
        pub_attr("hydra_code", &rec.code),
        pub_attr("hydra_leader", &rec.leader_id),
        pub_attr("hydra_mode", &rec.game_mode),
        pub_attr("hydra_style", &rec.team_style),
        pub_attr("hydra_custom", if rec.is_custom { "1" } else { "0" }),
    ];
    if let Some(mid) = &rec.match_id {
        attrs.push(pub_attr("hydra_match_id", mid));
    }
    if let Some(mk) = &rec.match_key {
        attrs.push(pub_attr("hydra_match_key", mk));
    }
    if let Some(host) = &rec.server_host {
        attrs.push(pub_attr("hydra_server_host", host));
    }
    if let Some(port) = rec.server_port {
        attrs.push(pub_attr("hydra_server_port", &port.to_string()));
    }
    let mut lob = Lobby::new(ns);
    lob.id = rec.lobby_id.clone();
    lob.max_members = 4;
    lob.permission = Permission::Public;
    lob.attrs = attrs;
    if let Some(lan_id) = rec.lan_lobby_id.as_deref() {
        if lan.is_owner(lan_id)
            && let Err(e) = lan.update(lan_id, Some(&lob), &[], &[])
        {
            crate::log!("hydra lobby: lan.update failed for {lan_id}: {e:?}");
        }
        Some(lan_id.to_string())
    } else {
        lan.create_lobby(lob).ok().map(|created| created.id)
    }
}

/// Emits the Hydra Realtime WebSocket match-launch notification sequence to local clients.
pub(super) fn broadcast_match_launch(
    match_id: &str,
    match_key: &str,
    host: &str,
    port: u16,
    template_id: &str,
    owner_id: &str,
) {
    let server_ready = Json::obj(vec![
        ("cmd", Json::str("GameServerReadyNotification")),
        ("template_id", Json::str(template_id)),
        (
            "payload",
            Json::obj(vec![
                ("MatchKey", Json::str(match_key)),
                ("MatchID", Json::str(match_id)),
                ("Port", Json::U64(u64::from(port))),
                ("IPAddress", Json::str(host)),
                ("template_id", Json::str(template_id)),
            ]),
        ),
    ]);
    ws::push_notification(&server_ready);

    let mm_complete = Json::obj(vec![
        ("cmd", Json::str("matchmaking-complete")),
        (
            "payload",
            Json::obj(vec![
                ("match_id", Json::str(match_id)),
                ("result", Json::str("success")),
            ]),
        ),
    ]);
    ws::push_notification(&mm_complete);

    let gameplay_cfg = Json::obj(vec![
        ("cmd", Json::str("OnGameplayConfigNotified")),
        (
            "payload",
            Json::obj(vec![
                ("MatchId", Json::str(match_id)),
                ("TemplateId", Json::str(template_id)),
            ]),
        ),
    ]);
    ws::push_notification(&gameplay_cfg);

    let perks_locked = Json::obj(vec![
        ("cmd", Json::str("PerksLockedNotification")),
        ("payload", Json::obj(vec![("MatchId", Json::str(match_id))])),
    ]);
    ws::push_notification(&perks_locked);

    let instance_ready = Json::obj(vec![
        ("cmd", Json::str("game-server-instance-ready")),
        (
            "payload",
            Json::obj(vec![(
                "game_server_instance",
                Json::obj(vec![
                    ("host", Json::str(host)),
                    ("port", Json::U64(u64::from(port))),
                    ("owner_id", Json::str(owner_id)),
                    ("id", Json::str(match_id)),
                    ("game_server_type_slug", Json::str("multiplay")),
                ]),
            )]),
        ),
    ]);
    ws::push_notification(&instance_ready);
}

pub(super) fn find_remote_lobby(code_or_id: &str) -> Option<(Lobby, HydraLobby)> {
    let lan = crate::net::lan()?;
    for ns in [PARTY_NS, MATCH_NS] {
        let found = ws::search_lobbies(lan, Query::new(ns), SEARCH_TIMEOUT);
        for l in found {
            let lid = attr_str(&l, "hydra_lobby_id").unwrap_or_default();
            let code = attr_str(&l, "hydra_code").unwrap_or_default();
            if lid == code_or_id || (!code.is_empty() && code.eq_ignore_ascii_case(code_or_id)) {
                let leader = attr_str(&l, "hydra_leader")
                    .map(str::to_string)
                    .unwrap_or_else(|| account_id_of(l.owner));
                let mut hl =
                    HydraLobby::new_local(leader, attr_str(&l, "hydra_custom") == Some("1"));
                hl.lobby_id = lid.to_string();
                hl.code = code.to_string();
                hl.game_mode = attr_str(&l, "hydra_mode").unwrap_or("1v1").to_string();
                hl.team_style = attr_str(&l, "hydra_style").unwrap_or("1v1").to_string();
                hl.lan_lobby_id = Some(l.id.clone());
                hl.match_id = attr_str(&l, "hydra_match_id").map(str::to_string);
                hl.match_key = attr_str(&l, "hydra_match_key").map(str::to_string);
                hl.server_host = attr_str(&l, "hydra_server_host").map(str::to_string);
                hl.server_port = attr_str(&l, "hydra_server_port").and_then(|s| s.parse().ok());
                return Some((l, hl));
            }
        }
    }
    None
}

pub(super) fn launch_lobby_match(lobby: &mut HydraLobby, template_id: &str) {
    let (_, my_id, _, _) = local_identity();
    let match_id = random_text(24, b"0123456789abcdef");
    let match_key = random_text(32, b"0123456789abcdef");
    let udp_port = rollback::port();
    if udp_port == 0 {
        crate::log!("hydra: rollback UDP server unavailable; skipping match launch");
        return;
    }
    let expected = (lobby.members.iter().filter(|m| !m.is_bot).count() as u8).clamp(1, 4);
    rollback::register_match(&match_id, expected, Some(&match_key));
    let host_ip = resolve_host_ip(crate::net::lan().map(|l| l.me()));

    lobby.match_id = Some(match_id.clone());
    lobby.match_key = Some(match_key.clone());
    lobby.server_host = Some(host_ip.clone());
    lobby.server_port = Some(udp_port);

    // Record the match as notified before publishing so the LAN event pump cannot
    // race ahead and emit a duplicate launch notification sequence.
    {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "hydra.lobby");
        mark_match_notified(&mut st, &match_id);
    }

    let ns = if lobby.is_custom { MATCH_NS } else { PARTY_NS };
    if let Some(lan_id) = publish_lan_lobby(lobby, ns) {
        lobby.lan_lobby_id = Some(lan_id);
    }

    broadcast_match_launch(
        &match_id,
        &match_key,
        &host_ip,
        udp_port,
        template_id,
        &my_id,
    );
}
