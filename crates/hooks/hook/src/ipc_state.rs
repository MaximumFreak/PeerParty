//! Overlay state serialization and local/foreign overlay probes for `ipc.rs`.

use std::time::{Duration, Instant};

use peerparty_core::PeerId;
use peerparty_protocol::ipc::HookMsg;

use crate::util::json::Json;

/// Other stores' overlays loaded in the game: their hotkeys stay theirs.
///
/// Steam's `steamclient` loads `GameOverlayRenderer` during `SteamAPI_Init` even when
/// the game wasn't started from Steam (so `GameOverlayUI` isn't attached and Shift+Tab
/// opens nothing). `SteamOverlayGameId` is only set when Steam started the game with
/// its overlay. Split-screen copies sit behind PeerParty's compositor window, where no
/// store overlay opens on its hotkey either.
pub(super) fn foreign_overlays() -> Vec<&'static str> {
    // Split-screen copies never yield hotkeys to store overlays; return before any
    // `GetModuleHandleW` probe so the IPC writer thread never blocks on the PEB loader
    // lock while the game is inside a slow `LoadLibrary` during startup.
    if crate::window::focus_spoofed() {
        return Vec::new();
    }
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    let steam_env = steam_overlay_env_active(std::env::var_os("SteamOverlayGameId").as_deref());
    probe_foreign_overlays(false, steam_env, |n| {
        let w = crate::sys::win::wide(n);
        // SAFETY: `w` is NUL-terminated UTF-16 valid for the duration of the call.
        !unsafe { GetModuleHandleW(w.as_ptr()) }.is_null()
    })
}

pub(super) fn probe_foreign_overlays(
    split_screen: bool,
    steam_overlay_env: bool,
    mut is_loaded: impl FnMut(&str) -> bool,
) -> Vec<&'static str> {
    if split_screen {
        return Vec::new();
    }
    let steam = steam_overlay_env
        && (is_loaded("GameOverlayRenderer64.dll") || is_loaded("GameOverlayRenderer.dll"));
    let epic = is_loaded("EOSOVH-Win64-Shipping.dll") || is_loaded("EOSOVH-Win32-Shipping.dll");
    let ea = is_loaded("igo64.dll") || is_loaded("igo32.dll");
    detect_foreign_overlays(false, steam_overlay_env, steam, epic, ea)
}

pub(super) fn steam_overlay_env_active(val: Option<&std::ffi::OsStr>) -> bool {
    val.is_some_and(|v| !v.is_empty() && v != "0")
}

pub(super) fn detect_foreign_overlays(
    split_screen: bool,
    steam_overlay_env: bool,
    steam_dll: bool,
    epic_dll: bool,
    ea_dll: bool,
) -> Vec<&'static str> {
    if split_screen {
        return Vec::new();
    }
    let mut out = Vec::new();
    if steam_overlay_env && steam_dll {
        out.push("steam");
    }
    if epic_dll {
        out.push("epic");
    }
    if ea_dll {
        out.push("ea");
    }
    out
}

/// This PC's primary private LAN IPv4 address (never a public internet address), cached
/// briefly so `state()` doesn't re-enumerate adapters every second.
pub(super) fn own_lan_ip() -> Option<std::net::Ipv4Addr> {
    let now = Instant::now();
    if let Some((at, ip)) = *crate::sys::lock(&super::STATE.lan_ip_cache)
        && now.saturating_duration_since(at) < Duration::from_secs(10)
    {
        return ip;
    }
    let addrs = peerparty_core::local_ipv4();
    let picked = addrs
        .iter()
        .copied()
        .find(|ip| ip.is_private())
        .or_else(|| {
            addrs.into_iter().find(|ip| {
                !ip.is_loopback()
                    && !ip.is_unspecified()
                    && !ip.is_link_local()
                    && peerparty_core::inet::redact::is_local(std::net::IpAddr::V4(*ip))
            })
        });
    *crate::sys::lock(&super::STATE.lan_ip_cache) = Some((now, picked));
    picked
}

/// Whether a peer is another copy on this PC (its id is one of this PC's identity
/// slots'): the player's own second copy or server, not someone else. Looked up once
/// per peer: a copy's key file is written before it meets anyone.
pub(crate) fn on_this_pc(peer: peerparty_core::PeerId) -> bool {
    if crate::net::vlan::vlan_ip_for_peer(peer).is_some() {
        return true;
    }
    seen_on_pc_cached(&super::STATE.seen_on_pc, peer, || {
        let dir = peerparty_core::Identity::default_dir();
        peerparty_core::Identity::ids_on_this_pc(&dir).contains(&peer)
    })
}

pub(super) fn seen_on_pc_cached(
    cache: &peerparty_core::sync::traced::Mutex<Vec<(PeerId, bool)>>,
    peer: PeerId,
    lookup: impl FnOnce() -> bool,
) -> bool {
    {
        let seen = crate::sys::lock(cache);
        if let Some((_, here)) = seen.iter().find(|(p, _)| *p == peer) {
            return *here;
        }
    }
    let here = lookup();
    let mut seen = crate::sys::lock(cache);
    if let Some((_, cached)) = seen.iter().find(|(p, _)| *p == peer) {
        return *cached;
    }
    if seen.len() > 256 {
        seen.clear();
    }
    seen.push((peer, here));
    here
}

fn push_me_field(
    fields: &mut Vec<(&str, Json)>,
    lan: Option<&peerparty_core::Lan>,
    vlan_on: bool,
    use_rfc1918: bool,
) {
    if let Some(l) = lan {
        // Which of this PC's player slots this copy holds (0: the first player).
        let slot = if l.server() || l.slot() == u32::MAX {
            0
        } else {
            l.slot()
        };
        let me_ip = crate::net::vlan::own_virtual_ip()
            .or_else(own_lan_ip)
            .map(|ip| ip.to_string())
            .unwrap_or_default();
        // In virtual LAN mode, `me_ip` (`10.240/12`) already routes for local, LAN and
        // internet peers alike. In single-copy mode, internet friends reach us at our
        // RFC 1918 `10.240/12` stand-in (or `198.18/15` on overlap fallback).
        let me_stand_in = if !vlan_on && l.internet_configured() && l.internet_on() {
            if use_rfc1918 {
                peerparty_core::fwd::Forwarder::vlan_address_of(l.me()).to_string()
            } else {
                peerparty_core::fwd::Forwarder::address_of(l.me()).to_string()
            }
        } else {
            String::new()
        };
        fields.push((
            "me",
            Json::obj(vec![
                ("id", Json::str(l.me().hex())),
                ("name", Json::str(l.name())),
                ("slot", Json::u64(u64::from(slot))),
                ("ip", Json::str(me_ip)),
                ("stand_in", Json::str(me_stand_in)),
            ]),
        ));
    } else if let Some((slot, peer_id, vip)) = crate::net::vlan::own_slot_info() {
        fields.push((
            "me",
            Json::obj(vec![
                ("id", Json::str(peer_id.hex())),
                ("name", Json::str(format!("Player {}", slot + 1))),
                ("slot", Json::u64(u64::from(slot))),
                ("ip", Json::str(vip.to_string())),
            ]),
        ));
    } else if let Some(lip) = own_lan_ip() {
        fields.push(("me", Json::obj(vec![("ip", Json::str(lip.to_string()))])));
    }
}

fn push_lobby_field(
    fields: &mut Vec<(&str, Json)>,
    here: Option<&peerparty_core::Lobby>,
    lan: Option<&peerparty_core::Lan>,
    name_of: &impl Fn(PeerId) -> String,
) {
    let Some(lobby) = here else { return };
    let members: Vec<Json> = lobby
        .members
        .iter()
        .map(|m| {
            Json::obj(vec![
                ("id", Json::str(m.id.hex())),
                (
                    "name",
                    Json::str(if lan.is_some_and(|l| l.me() == m.id) {
                        lan.map(|l| l.name().to_string()).unwrap_or_default()
                    } else {
                        name_of(m.id)
                    }),
                ),
                ("owner", Json::Bool(m.id == lobby.owner)),
            ])
        })
        .collect();
    fields.push((
        "lobby",
        Json::obj(vec![
            ("id", Json::str(lobby.id.clone())),
            ("kind", Json::str(lobby.namespace.clone())),
            ("max", Json::u64(u64::from(lobby.max_members))),
            ("members", Json::Arr(members)),
        ]),
    ));
}

const PORTS_REFRESH_EVERY: Duration = Duration::from_secs(2);

/// Publishes this process's open listening game ports in peer presence on a throttled
/// cadence so trusted peers (LAN / Room) can copy a Direct Connect `IP:port`.
/// `Trust::Public` peers never receive this key (stripped in `lan/policy.rs`).
fn refresh_listening_ports() {
    if crate::net::lan_if_started().is_none() {
        return;
    }
    let now = Instant::now();
    let changed = {
        let mut cache = crate::sys::lock(&super::STATE.ports_cache);
        if cache
            .0
            .is_some_and(|at| now.saturating_duration_since(at) < PORTS_REFRESH_EVERY)
        {
            return;
        }
        cache.0 = Some(now);
        let formatted =
            peerparty_core::format_listening_ports(&crate::net::ipfwd::listening_ports());
        if cache.1 == formatted {
            return;
        }
        cache.1.clone_from(&formatted);
        formatted
    };
    let kv = if changed.is_empty() {
        Vec::new()
    } else {
        vec![(peerparty_core::PORTS_PRESENCE_KEY.into(), changed)]
    };
    crate::net::set_presence("ipfwd_ports", kv);
}

fn build_peers_json(
    lan: Option<&peerparty_core::Lan>,
    here: Option<&peerparty_core::Lobby>,
    vlan_on: bool,
) -> Vec<Json> {
    if let Some(l) = lan {
        l.peers()
            .into_iter()
            .filter(|(p, _)| !crate::net::has_live_host(*p))
            .map(|(p, name)| {
                // In our lobby, or with us in a session whose lobbies don't say so
                // (demonware/mm.rs `together`).
                let with_me =
                    here.is_some_and(|h| h.member(p).is_some()) || crate::invite::in_our_session(p);
                let presence = l.presence(p);
                let status = presence
                    .iter()
                    .find(|(k, _)| k == "steam_display" || k == "status")
                    .map(|(_, v)| v.clone())
                    .unwrap_or_default();
                // The overlay may show a LAN peer's virtual LAN or private address,
                // nothing else: internet peers (rooms, public players) never have their
                // real address on screen (they get a synthetic typed-IP address below).
                let trust = l.peer_trust(p);
                let ip = if trust == Some(peerparty_core::Trust::Lan) {
                    if vlan_on {
                        peerparty_core::fwd::Forwarder::vlan_address_of(p).to_string()
                    } else {
                        l.peer_direct_ip(p)
                            .filter(|ip| peerparty_core::inet::redact::is_local(*ip))
                            .map(|ip| ip.to_string())
                            .unwrap_or_default()
                    }
                } else {
                    String::new()
                };
                let via = match trust {
                    Some(peerparty_core::Trust::Public) => "public",
                    Some(peerparty_core::Trust::Room) => "room",
                    _ => "lan",
                };
                let fp = l.peer_key(p).unwrap_or_default();
                // A dedicated server goes by the name it advertises, if it has one.
                let server = crate::net::is_server_peer(p);
                let this_pc = on_this_pc(p);
                let name = if server {
                    presence
                        .iter()
                        .find(|(k, v)| k == crate::net::SERVER_NAME_KEY && !v.trim().is_empty())
                        .map_or(name, |(_, v)| v.clone())
                } else {
                    name
                };
                let mut entry = vec![
                    ("id", Json::str(p.hex())),
                    ("name", Json::str(name)),
                    ("server", Json::Bool(server)),
                    ("this_pc", Json::Bool(this_pc)),
                    ("with_me", Json::Bool(with_me)),
                    ("status", Json::str(status)),
                    ("ip", Json::str(ip)),
                    ("via", Json::str(via)),
                    ("fp", Json::str(fp)),
                    ("same_build", Json::Bool(crate::net::same_build(p))),
                    ("muted", Json::Bool(crate::voice::player_muted(p))),
                ];
                if matches!(
                    trust,
                    Some(peerparty_core::Trust::Lan | peerparty_core::Trust::Room)
                ) && let Some((_, raw)) = presence
                    .iter()
                    .find(|(k, _)| k == peerparty_core::PORTS_PRESENCE_KEY)
                {
                    let ports = peerparty_core::parse_listening_ports(raw);
                    if !ports.is_empty() {
                        entry.push((
                            "ports",
                            Json::str(peerparty_core::format_listening_ports(&ports)),
                        ));
                    }
                }
                Json::obj(entry)
            })
            .collect()
    } else if vlan_on {
        // Official Servers split-screen (or before an SDK starts `Lan`): show the other
        // local copies on the virtual LAN board with their routable `10.240/12` IPs.
        crate::net::vlan::local_peers_snapshot()
            .into_iter()
            .map(|(slot, pid, vip)| {
                Json::obj(vec![
                    ("id", Json::str(pid.hex())),
                    ("name", Json::str(format!("Player {}", slot + 1))),
                    ("server", Json::Bool(false)),
                    ("this_pc", Json::Bool(true)),
                    ("with_me", Json::Bool(false)),
                    ("status", Json::str("")),
                    ("ip", Json::str(vip.to_string())),
                    ("via", Json::str("lan")),
                    ("fp", Json::str("")),
                    ("same_build", Json::Bool(true)),
                    ("muted", Json::Bool(false)),
                ])
            })
            .collect()
    } else {
        Vec::new()
    }
}

fn build_internet_json(
    lan: Option<&peerparty_core::Lan>,
    use_rfc1918: bool,
    name_of: &impl Fn(PeerId) -> String,
) -> Vec<Json> {
    let mut internet = Vec::new();
    let Some(l) = lan else { return internet };
    for (mode, st) in [("room", l.internet_status()), ("public", l.public_status())] {
        let Some(st) = st else { continue };
        let peers: Vec<Json> = st
            .peers
            .iter()
            .filter(|p| p.connected)
            .map(|p| {
                Json::obj(vec![
                    (
                        "name",
                        Json::str(p.id.map(name_of).unwrap_or_else(|| p.name.clone())),
                    ),
                    (
                        "rtt_ms",
                        Json::int(
                            p.rtt
                                .map_or(-1, |r| i64::try_from(r.as_millis()).unwrap_or(i64::MAX)),
                        ),
                    ),
                    ("bridged", Json::Bool(p.bridged)),
                    ("resent", Json::u64(p.resent)),
                    ("ipv6", Json::Bool(p.ipv6)),
                    // What to type in a game that asks for an IP (ipfwd.rs): a
                    // synthetic RFC 1918 (`10.240/12`) or fallback (`198.18/15`)
                    // address, never the player's real address.
                    (
                        "address",
                        Json::str(
                            p.id.map(|id| {
                                if use_rfc1918 {
                                    peerparty_core::fwd::Forwarder::vlan_address_of(id).to_string()
                                } else {
                                    peerparty_core::fwd::Forwarder::address_of(id).to_string()
                                }
                            })
                            .unwrap_or_default(),
                        ),
                    ),
                ])
            })
            .collect();
        internet.push(Json::obj(vec![
            ("mode", Json::str(mode)),
            ("room", Json::str(st.room.clone())),
            ("online", Json::Bool(st.public.is_some())),
            ("nat", Json::str(st.nat.describe())),
            (
                "port_map",
                Json::str(st.port_map.clone().unwrap_or_default()),
            ),
            ("dht_nodes", Json::u64(st.dht_nodes as u64)),
            ("found", Json::u64(st.candidates as u64)),
            ("blocked", Json::u64(st.blocked as u64)),
            ("peers", Json::Arr(peers)),
        ]));
    }
    internet
}

/// What the overlay shows, as one line of JSON, tagging it with `"bridge": true` when
/// this process is sharing the host IPC pipe with a spawned game (`Follow::Share`).
pub(super) fn state_with_role(bridge: bool) -> String {
    let mut fields: Vec<(&str, Json)> = Vec::with_capacity(26);
    fields.push(("pid", Json::u64(u64::from(std::process::id()))));
    if bridge {
        fields.push(("bridge", Json::Bool(true)));
    }
    fields.push((
        "lan",
        Json::Bool(crate::net::enabled() && !crate::net::official_servers()),
    ));
    fields.push((
        "official_servers",
        Json::Bool(crate::net::official_servers()),
    ));
    let sdks: Vec<Json> = crate::net::fronts()
        .iter()
        .map(|f| Json::str(f.name()))
        .collect();
    fields.push(("sdks", Json::Arr(sdks)));
    // Whether the game joins by room code (Photon): the overlay offers to copy and paste codes.
    fields.push(("codes", Json::Bool(crate::photon::in_use())));
    fields.push(("can_invite", Json::Bool(crate::invite::can_invite())));
    // Why there's nothing to invite to: its English, and its code and arguments for the
    // host to say in the player's language.
    let why_not = crate::invite::why_not();
    fields.push((
        "invite_note",
        Json::str(why_not.as_ref().map(|b| b.english()).unwrap_or_default()),
    ));
    fields.push((
        "invite_block",
        why_not.as_ref().map_or(Json::Null, |b| b.to_json()),
    ));
    // Layers the player turned off that this game needs: the overlay says what each costs.
    let off: Vec<Json> = crate::net::off_layers()
        .into_iter()
        .map(Json::str)
        .collect();
    fields.push(("layers_off", Json::Arr(off)));
    let foreign: Vec<Json> = foreign_overlays().into_iter().map(Json::str).collect();
    fields.push(("foreign", Json::Arr(foreign)));
    fields.push(("present", Json::str(crate::video::api())));
    // Whether the overlay should draw inside the game's frames from the start (asked
    // to, or `auto` in Gamescope), and what the game runs under when it isn't Windows.
    fields.push(("prefer_ingame", Json::Bool(crate::video::prefer_ingame())));
    fields.push(("wine", crate::sys::wine::to_json()));
    fields.push((
        "settings",
        Json::obj(vec![(
            "auto_accept",
            Json::Bool(crate::config::settings::auto_accept()),
        )]),
    ));
    let lan = crate::net::lan_if_started();
    if lan.is_some() {
        refresh_listening_ports();
    }
    // The overlay's internet switch: whether it's on, and whether there's anything
    // (a room code or public sessions) for it to switch.
    fields.push((
        "internet_on",
        Json::Bool(lan.map_or_else(peerparty_core::internet_wanted, |l| l.internet_on())),
    ));
    fields.push((
        "internet_configured",
        Json::Bool(
            lan.map_or_else(crate::net::ipfwd::internet_configured, |l| {
                l.internet_configured()
            }),
        ),
    ));
    let vlan_on = crate::net::vlan::active();
    let use_rfc1918 = vlan_on || crate::net::ipfwd::routes_vlan_ip();
    let name_of = |p: PeerId| {
        lan.and_then(|l| l.peer_name(p))
            .unwrap_or_else(|| format!("Player {}", &p.hex()[..6]))
    };
    push_me_field(&mut fields, lan, vlan_on, use_rfc1918);
    let here = crate::invite::current_lobby();
    push_lobby_field(&mut fields, here.as_ref(), lan, &name_of);
    fields.push((
        "peers",
        Json::Arr(build_peers_json(lan, here.as_ref(), vlan_on)),
    ));
    fields.push((
        "voice",
        Json::obj(vec![
            ("in_use", Json::Bool(crate::voice::in_use())),
            ("mic", Json::Bool(crate::voice::mic_on())),
        ]),
    ));
    // The overlay's Internet page: how internet play is doing, with no addresses (the
    // status keeps them out already; ports and counts only).
    fields.push((
        "internet",
        Json::Arr(build_internet_json(lan, use_rfc1918, &name_of)),
    ));
    // Players on our network we hear but can't connect to (their firewall, most often):
    // the overlay says so, and points at the fix on their PC.
    // Only while the engine runs: the overlay checks the firewall then.
    if let Some(l) = lan {
        fields.push(("lan_unreachable", Json::u64(l.unreachable().len() as u64)));
        // Players of this game on another PeerParty: they can't connect, and the overlay
        // says why (and who should update).
        let other = l.other_versions();
        fields.push(("lan_other_version", Json::u64(other.len() as u64)));
        fields.push((
            "lan_newer_version",
            Json::Bool(other.iter().any(|newer| *newer)),
        ));
    }
    let pending: Vec<Json> = crate::invite::pending()
        .into_iter()
        .map(|p| {
            Json::obj(vec![
                // Exact: an id past 2^53 would come back as another through an f64.
                ("id", Json::u64(p.id)),
                ("from", Json::str(p.from.hex())),
                ("name", Json::str(name_of(p.from))),
                ("kind", Json::str(p.kind())),
                ("code", Json::str(p.code().unwrap_or_default())),
            ])
        })
        .collect();
    fields.push(("pending", Json::Arr(pending)));
    HookMsg::State(Json::obj(fields)).to_line()
}
