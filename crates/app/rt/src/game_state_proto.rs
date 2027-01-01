//! Direct `peerparty_protocol::Json` parser for [`GameState`], avoiding an intermediate
//! `serde_json::Value` tree allocation on every hook `state` IPC message.

use peerparty_protocol::Json;

use super::{
    GameState, InviteBlock, LobbyInfo, NetInfo, Peer, PendingInvite, VoiceState, local_ip_only,
    no_ip, parse_ports,
};

impl GameState {
    /// Parses a hook `state` [`peerparty_protocol::Json`] payload directly into a
    /// [`GameState`], scrubbing public IPs without allocating an intermediate
    /// `serde_json::Value` tree.
    pub fn from_protocol_json(v: &Json) -> GameState {
        let s = |o: &Json, k: &str| o.get(k).as_str().unwrap_or_default().to_string();
        fn arr<'a>(o: &'a Json, k: &str) -> &'a [Json] {
            o.get(k).as_arr()
        }
        let internet_list = arr(v, "internet");
        let me = v.get("me");
        let voice = v.get("voice");
        GameState {
            // An older hook sends neither: on, and set up when it reports any.
            internet_on: v.get("internet_on").as_bool().unwrap_or(true),
            internet_configured: v
                .get("internet_configured")
                .as_bool()
                .unwrap_or(!internet_list.is_empty()),
            lan_unreachable: v.get("lan_unreachable").as_f64().map(|n| n.max(0.0) as u64),
            other_version: v
                .get("lan_other_version")
                .as_f64()
                .map_or(0, |n| n.max(0.0) as u64),
            newer_version: v.get("lan_newer_version").as_bool().unwrap_or(false),
            me: s(me, "name"),
            me_id: s(me, "id"),
            me_slot: me.get("slot").as_u64().map_or(0, |n| n as u32),
            me_ip: local_ip_only(&s(me, "ip")),
            me_stand_in: local_ip_only(&s(me, "stand_in")),
            official_servers: v.get("official_servers").as_bool().unwrap_or(false),
            peers: arr(v, "peers")
                .iter()
                .map(|p| {
                    let via = s(p, "via");
                    let ports = if via == "public" {
                        Vec::new()
                    } else {
                        parse_ports(&s(p, "ports"))
                    };
                    Peer {
                        id: s(p, "id"),
                        name: s(p, "name"),
                        status: s(p, "status"),
                        with_me: p.get("with_me").as_bool().unwrap_or(false),
                        ip: s(p, "ip"),
                        same_build: p.get("same_build").as_bool().unwrap_or(true),
                        server: p.get("server").as_bool().unwrap_or(false),
                        this_pc: p.get("this_pc").as_bool().unwrap_or(false),
                        via,
                        fp: s(p, "fp"),
                        muted: p.get("muted").as_bool().unwrap_or(false),
                        ports,
                    }
                })
                .collect(),
            voice: VoiceState {
                in_use: voice.get("in_use").as_bool().unwrap_or(false),
                mic_on: voice.get("mic").as_bool().unwrap_or(true),
            },
            lobby: match v.get("lobby") {
                l @ Json::Obj(_) => Some(LobbyInfo {
                    id: s(l, "id"),
                    kind: s(l, "kind"),
                    max: l.get("max").as_u64().unwrap_or(0) as u32,
                    members: arr(l, "members")
                        .iter()
                        .map(|m| {
                            (
                                s(m, "id"),
                                s(m, "name"),
                                m.get("owner").as_bool().unwrap_or(false),
                            )
                        })
                        .collect(),
                }),
                _ => None,
            },
            pending: arr(v, "pending")
                .iter()
                .map(|p| PendingInvite {
                    id: p.get("id").as_u64().unwrap_or(0),
                    from: s(p, "from"),
                    name: s(p, "name"),
                    kind: s(p, "kind"),
                    code: s(p, "code"),
                })
                .collect(),
            can_invite: v.get("can_invite").as_bool().unwrap_or(false),
            codes: v.get("codes").as_bool().unwrap_or(false),
            invite_block: {
                let b = v.get("invite_block");
                (!b.is_null()).then(|| InviteBlock::from_json(b)).flatten()
            },
            invite_note: s(v, "invite_note"),
            sdks: arr(v, "sdks")
                .iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect(),
            foreign: arr(v, "foreign")
                .iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect(),
            layers_off: arr(v, "layers_off")
                .iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect(),
            internet: internet_list
                .iter()
                .map(|n| {
                    let num = |k: &str| n.get(k).as_f64().unwrap_or(0.0).max(0.0) as u64;
                    NetInfo {
                        mode: s(n, "mode"),
                        room: no_ip(&s(n, "room")),
                        online: n.get("online").as_bool().unwrap_or(false),
                        nat: no_ip(&s(n, "nat")),
                        port_map: no_ip(&s(n, "port_map")),
                        dht_nodes: num("dht_nodes"),
                        found: num("found"),
                        blocked: num("blocked"),
                        peers: arr(n, "peers")
                            .iter()
                            .map(|p| {
                                let rtt = p
                                    .get("rtt_ms")
                                    .as_f64()
                                    .filter(|r| *r >= 0.0)
                                    .map(|r| r as u64);
                                (
                                    no_ip(&s(p, "name")),
                                    rtt,
                                    p.get("resent").as_f64().unwrap_or(0.0) as u64,
                                    local_ip_only(&s(p, "address")),
                                    p.get("ipv6").as_bool().unwrap_or(false),
                                )
                            })
                            .collect(),
                    }
                })
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_protocol_json_matches_from_json() {
        let raw = r#"{
            "internet_on": false,
            "lan_unreachable": 2,
            "lan_other_version": 3,
            "lan_newer_version": true,
            "official_servers": true,
            "me": {
                "name": "Alice",
                "id": "p1",
                "slot": 1,
                "ip": "198.18.0.2",
                "stand_in": "203.0.113.9"
            },
            "peers": [
                {
                    "id": "aa",
                    "name": "RoomHost",
                    "status": "playing",
                    "with_me": true,
                    "ip": "198.18.0.3",
                    "same_build": false,
                    "server": true,
                    "this_pc": false,
                    "via": "room",
                    "fp": "fp1",
                    "muted": true,
                    "ports": "u:30814,t:27015"
                },
                {
                    "id": "bb",
                    "name": "Stranger",
                    "via": "public",
                    "ports": "t:27015"
                }
            ],
            "voice": {"in_use": true, "mic": false},
            "lobby": {
                "id": "lob1",
                "kind": "steam",
                "max": 4,
                "members": [{"id": "p1", "name": "Alice", "owner": true}]
            },
            "pending": [
                {"id": 42, "from": "bb", "name": "Stranger", "kind": "join", "code": "ABCD"}
            ],
            "can_invite": true,
            "codes": true,
            "invite_note": "Ready",
            "sdks": ["Steam", "Eos"],
            "foreign": ["OverlayX"],
            "layers_off": ["Discord"],
            "internet": [
                {
                    "mode": "room",
                    "room": "r1 203.0.113.7",
                    "online": true,
                    "nat": "open",
                    "port_map": "ok",
                    "dht_nodes": 12,
                    "found": 5,
                    "blocked": 1,
                    "peers": [
                        {
                            "name": "Bob 203.0.113.8",
                            "rtt_ms": 23,
                            "resent": 2,
                            "address": "198.18.0.4",
                            "ipv6": true
                        }
                    ]
                }
            ]
        }"#;
        let Some(proto) = Json::parse(raw) else {
            panic!("valid protocol json");
        };
        let Ok(val) = serde_json::from_str::<serde_json::Value>(raw) else {
            panic!("valid serde json");
        };
        let from_proto = GameState::from_protocol_json(&proto);
        let from_serde = GameState::from_json(&val);
        assert_eq!(from_proto, from_serde);
    }
}
