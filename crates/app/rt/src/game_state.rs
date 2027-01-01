//! UI-agnostic session game state, IP-redaction sanitizers, and localized formatting
//! helpers shared by `shell_ui` and the compact `overlay` renderer.

use peerparty_protocol::ipc::{InviteBlock, Notice, NoticeCode};
use serde_json::Value;

use crate::t;

fn tr_prefixed_key(prefix: &str, id: &str) -> Option<&'static str> {
    let mut buf = [0u8; 64];
    let total = prefix.len().checked_add(id.len())?;
    if total > buf.len() {
        return crate::i18n::tr_key(&format!("{prefix}{id}"));
    }
    buf.get_mut(..prefix.len())?
        .copy_from_slice(prefix.as_bytes());
    buf.get_mut(prefix.len()..total)?
        .copy_from_slice(id.as_bytes());
    let key = std::str::from_utf8(buf.get(..total)?).ok()?;
    crate::i18n::tr_key(key)
}

/// PeerParty layers a game can turn off (`PEERPARTY_SKIP`), with what each does: the
/// game page's (`catalog::game_page_layers`), each with its `layer.<id>` text.
pub fn layers() -> Vec<(&'static str, &'static str)> {
    peerparty_protocol::catalog::game_page_layers()
        .map(|l| (l.id, tr_prefixed_key("layer.", l.id).unwrap_or(l.id)))
        .collect()
}

/// A layer's name as the game page lists it; a name it doesn't list (one only
/// `PEERPARTY_SKIP` can turn off) as written.
pub fn layer_name(layer: &str) -> String {
    peerparty_protocol::catalog::game_page_layers()
        .find(|l| l.id == layer)
        .and_then(|l| tr_prefixed_key("layer.", l.id))
        .unwrap_or(layer)
        .to_string()
}

/// What a turned-off layer costs while it's off, for the overlay (None for a layer the
/// game page doesn't list).
pub fn layer_off_effect(layer: &str) -> Option<&'static str> {
    peerparty_protocol::catalog::game_page_layers()
        .find(|l| l.id == layer)
        .and_then(|l| tr_prefixed_key("off.", l.id))
}

/// In-game voice chat state reported by the hook.
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub struct VoiceState {
    /// A voice chat is on in the game.
    pub in_use: bool,
    /// Whether the local player's microphone is enabled.
    pub mic_on: bool,
}

/// The game's side, from the hook's `state` messages.
#[derive(Default, Clone, Debug, PartialEq)]
pub struct GameState {
    /// Local player's display name.
    pub me: String,
    /// This copy's own PeerId hex string (used to match local copies across isolated prefixes).
    pub me_id: String,
    /// Which of this PC's player slots this copy holds: 0 is the first player, 1 and up
    /// another copy of the game on this PC (another player, saves of its own).
    pub me_slot: u32,
    /// This copy's own routable private / virtual LAN IP (never a public internet address).
    pub me_ip: String,
    /// Single-copy internet stand-in (`10.240/12` by default, or `198.18/15` on overlap
    /// fallback) friends over the internet type to reach us (empty in virtual LAN mode,
    /// where `me_ip` in `10.240/12` works for everyone).
    pub me_stand_in: String,
    /// True when started in Official Servers mode (PeerParty's SDK networking is off).
    pub official_servers: bool,
    /// In-game voice chat status and local microphone toggle.
    pub voice: VoiceState,
    /// Other players and dedicated servers visible to this copy.
    pub peers: Vec<Peer>,
    /// Current lobby or room metadata, if joined.
    pub lobby: Option<LobbyInfo>,
    /// Incoming invites awaiting a response.
    pub pending: Vec<PendingInvite>,
    /// Whether the hook currently allows sending invites.
    pub can_invite: bool,
    /// The game joins rooms by code (Photon): copy and paste codes are offered.
    pub codes: bool,
    /// Why there's nothing to invite to (None when inviting works, or the hook didn't say
    /// in a form this build knows).
    pub invite_block: Option<InviteBlock>,
    /// Fallback English explanation for why inviting is unavailable.
    pub invite_note: String,
    /// Active SDK layer identifiers reported by the hook.
    pub sdks: Vec<String>,
    /// Other stores' overlays loaded in the game ("steam", "epic", "ea"): their hotkeys
    /// open theirs too.
    pub foreign: Vec<String>,
    /// Internet play: a room and / or public sessions (the Internet page).
    pub internet: Vec<NetInfo>,
    /// The internet switch: whether internet play is on.
    pub internet_on: bool,
    /// Whether a room code or public sessions are configured for internet play.
    pub internet_configured: bool,
    /// Players on our network we hear but can't connect to (their firewall, most likely).
    /// None: the game's PeerParty engine isn't running (an older hook doesn't say either).
    pub lan_unreachable: Option<u64>,
    /// Copies of this game heard running another PeerParty, which can't connect to this
    /// one.
    pub other_version: u64,
    /// Whether any incompatible PeerParty copy detected on the network is newer.
    pub newer_version: bool,
    /// PeerParty layers turned off for this game that it needs (`PEERPARTY_SKIP` names):
    /// each gets a row saying what that costs.
    pub layers_off: Vec<String>,
}

/// Windows Firewall keeps other players out of the game (or hasn't been told to let
/// them in): the Internet page's top row, which fixes it.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct Firewall {
    /// Short heading shown for the firewall notice.
    pub title: String,
    /// Detailed explanation shown under the heading.
    pub detail: String,
}

/// How one kind of internet play is doing. No addresses: the hook sends none, and
/// `no_ip` scrubs any that slipped into a text field.
#[derive(Clone, Default, Debug, PartialEq)]
pub struct NetInfo {
    /// "room" or "public".
    pub mode: String,
    /// The room's fingerprint ("public" for public sessions, empty from older hooks).
    pub room: String,
    /// We know our internet address (STUN or the DHT answered).
    pub online: bool,
    /// Detected NAT type description (scrubbed of public IPs).
    pub nat: String,
    /// Port-mapping status description (scrubbed of public IPs).
    pub port_map: String,
    /// Number of known DHT nodes.
    pub dht_nodes: u64,
    /// Number of peers discovered in this mode.
    pub found: u64,
    /// Number of peers blocked from connecting.
    pub blocked: u64,
    /// Connected players: name, round trip in ms (None: not measured yet), resent packets,
    /// the stand-in address games that ask for an IP reach them at, and whether the
    /// tunnel runs over direct IPv6.
    pub peers: Vec<(String, Option<u64>, u64, String, bool)>,
}

/// Keeps only a private / synthetic (`10.240/12`, `198.18/15`, RFC1918) IP string;
/// anything else — including any public internet address — becomes empty.
fn local_ip_only(s: &str) -> String {
    s.trim()
        .parse::<std::net::IpAddr>()
        .ok()
        .filter(|ip| peerparty_base::redact::is_local(*ip))
        .map(|ip| ip.to_string())
        .unwrap_or_default()
}

/// Replaces anything in `s` that reads as an IP address on the internet with "hidden".
fn no_ip(s: &str) -> String {
    if !s.bytes().any(|c| c.is_ascii_digit() || c == b':') {
        return s.to_string();
    }
    let b = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut last = 0;
    let mut i = 0;
    let port_end = |from: usize| -> usize {
        if b.get(from) == Some(&b':') {
            let mut j = from + 1;
            while b.get(j).is_some_and(u8::is_ascii_digit) {
                j += 1;
            }
            if j > from + 1 {
                return j;
            }
        }
        from
    };
    while let Some(&cur) = b.get(i) {
        // Bracketed IPv6, with optional %zone and :port (e.g. "[2001:db8::1]:5000").
        if cur == b'['
            && let Some(after) = s.get(i + 1..)
            && let Some(rel) = after.find(']')
        {
            let close = i + 1 + rel;
            let inside = s.get(i + 1..close).unwrap_or_default();
            let host = inside.split('%').next().unwrap_or(inside);
            if let Ok(v6) = host.parse::<std::net::Ipv6Addr>() {
                let end = port_end(close + 1);
                if !peerparty_base::redact::is_local(std::net::IpAddr::V6(v6)) {
                    if let Some(prefix) = s.get(last..i) {
                        out.push_str(prefix);
                    }
                    out.push_str("hidden");
                    last = end;
                }
                i = end;
                continue;
            }
        }
        let prev = i.checked_sub(1).and_then(|idx| b.get(idx)).copied();
        // IPv4 dotted quad, with optional :port.
        if cur.is_ascii_digit()
            && prev.is_none_or(|p| !(p.is_ascii_digit() || p == b'.'))
            && let Some((v4, quad_end)) = parse_ipv4_quad(b, i)
        {
            let end = port_end(quad_end);
            if !peerparty_base::redact::is_local(std::net::IpAddr::V4(v4)) {
                if let Some(prefix) = s.get(last..i) {
                    out.push_str(prefix);
                }
                out.push_str("hidden");
                last = end;
            }
            i = end;
            continue;
        }
        // Bare IPv6 run (at least two colons, optional trailing punctuation or %zone).
        if (cur.is_ascii_hexdigit() || cur == b':')
            && prev.is_none_or(|p| !(p.is_ascii_hexdigit() || p == b'.'))
        {
            let mut run_start = i;
            if b.get(run_start) == Some(&b':') && b.get(run_start + 1) != Some(&b':') {
                run_start += 1;
            }
            let mut end = run_start;
            while b
                .get(end)
                .is_some_and(|ch| ch.is_ascii_hexdigit() || matches!(ch, b':' | b'.'))
            {
                end += 1;
            }
            let trimmed = s
                .get(run_start..end)
                .unwrap_or_default()
                .trim_end_matches('.');
            let word = if trimmed.ends_with(':') && !trimmed.ends_with("::") {
                trimmed.strip_suffix(':').unwrap_or(trimmed)
            } else {
                trimmed
            };
            let v6_end = run_start + word.len();
            let mut stop = v6_end;
            if v6_end == end && b.get(end) == Some(&b'%') {
                stop = end + 1;
                while b
                    .get(stop)
                    .is_some_and(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'-' | b'_'))
                {
                    stop += 1;
                }
            }
            if word.matches(':').count() >= 2
                && let Ok(v6) = word.parse::<std::net::Ipv6Addr>()
            {
                if !peerparty_base::redact::is_local(std::net::IpAddr::V6(v6)) {
                    if let Some(prefix) = s.get(last..run_start) {
                        out.push_str(prefix);
                    }
                    out.push_str("hidden");
                    last = stop;
                }
                i = stop;
                continue;
            }
        }
        i += 1;
    }
    if last == 0 {
        return s.to_string();
    }
    if let Some(tail) = s.get(last..) {
        out.push_str(tail);
    }
    out
}

fn parse_ipv4_quad(b: &[u8], i: usize) -> Option<(std::net::Ipv4Addr, usize)> {
    let mut j = i;
    let mut o = [0u8; 4];
    for (g, slot) in o.iter_mut().enumerate() {
        if g > 0 {
            if b.get(j) != Some(&b'.') {
                return None;
            }
            j += 1;
        }
        let start = j;
        while j - start < 3 && b.get(j).is_some_and(u8::is_ascii_digit) {
            j += 1;
        }
        if j == start {
            return None;
        }
        *slot = std::str::from_utf8(b.get(start..j)?).ok()?.parse().ok()?;
    }
    if b.get(j).is_some_and(u8::is_ascii_digit)
        || (b.get(j) == Some(&b'.') && b.get(j + 1).is_some_and(u8::is_ascii_digit))
    {
        return None;
    }
    Some((std::net::Ipv4Addr::from(o), j))
}

/// Another player or dedicated server discovered for the current game.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Peer {
    /// Peer identifier hex string.
    pub id: String,
    /// Display name reported by the peer.
    pub name: String,
    /// Current activity or presence text.
    pub status: String,
    /// Whether this peer is in the same session or lobby as the local player.
    pub with_me: bool,
    /// A LAN address, only for a peer on the LAN (empty otherwise; never an internet
    /// address, see `shown_ip`).
    pub ip: String,
    /// Runs the same version of the game.
    pub same_build: bool,
    /// A dedicated server, not a player: listed by its server name, with Join only.
    pub server: bool,
    /// Another copy on this PC (the player's own second copy or server).
    pub this_pc: bool,
    /// How they reach us: "lan", "room" (a room code) or "public" (public sessions).
    pub via: String,
    /// A public player's key fingerprint.
    pub fp: String,
    /// The player muted their voice here (the overlay's "Mute their voice").
    pub muted: bool,
    /// Open listening game ports reported by trusted peers (LAN / Room only; empty for
    /// public strangers and older hooks). Each entry is `(tcp, port)`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ports: Vec<(bool, u16)>,
}

const MAX_PEER_PORTS: usize = 8;

/// Strictly parses a compact listening-ports string (`"t:30814,u:30814"`).
fn parse_ports(raw: &str) -> Vec<(bool, u16)> {
    let mut out = Vec::new();
    for item in raw.split(',') {
        let item = item.trim();
        let (tcp, rest) = if let Some(rest) = item.strip_prefix("t:") {
            (true, rest)
        } else if let Some(rest) = item.strip_prefix("u:") {
            (false, rest)
        } else {
            continue;
        };
        if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        if let Ok(port) = rest.parse::<u16>()
            && port != 0
        {
            out.push((tcp, port));
        }
    }
    out.sort_unstable_by_key(|&(tcp, port)| (!tcp, port));
    out.dedup();
    out.truncate(MAX_PEER_PORTS);
    out
}

impl Peer {
    /// Returns `true` if this peer was discovered via public internet sessions.
    pub fn public(&self) -> bool {
        self.via == "public"
    }

    /// Primary listening port to append to a Direct Connect address (prefers TCP first).
    pub fn primary_port(&self) -> Option<u16> {
        if self.public() {
            return None;
        }
        self.ports
            .iter()
            .find(|(tcp, p)| *tcp && *p != 0)
            .or_else(|| self.ports.iter().find(|(_, p)| *p != 0))
            .map(|(_, p)| *p)
    }

    /// Formats a Direct Connect address as `ip:port` (or `[ip]:port` for IPv6) when a
    /// trusted listening port is known, otherwise `ip`.
    pub fn connect_addr(&self, ip: &str) -> String {
        match self.primary_port() {
            Some(port) if ip.contains(':') && !ip.starts_with('[') => format!("[{ip}]:{port}"),
            Some(port) => format!("{ip}:{port}"),
            None => ip.to_string(),
        }
    }

    /// Human-readable summary of all open listening ports (e.g. `"TCP 30814, UDP 30814"`).
    pub fn ports_summary(&self) -> Option<String> {
        if self.public() || self.ports.is_empty() {
            return None;
        }
        let parts: Vec<String> = self
            .ports
            .iter()
            .filter(|(_, p)| *p != 0)
            .map(|(tcp, p)| format!("{} {p}", if *tcp { "TCP" } else { "UDP" }))
            .collect();
        (!parts.is_empty()).then(|| parts.join(", "))
    }

    /// The address to show: a LAN peer's private address only. Anything else, or
    /// anything that isn't a private address, shows nothing (belt and braces: the hook
    /// already leaves it empty).
    pub fn shown_ip(&self) -> Option<String> {
        if !(self.via.is_empty() || self.via == "lan") {
            return None;
        }
        let ip: std::net::IpAddr = self.ip.parse().ok()?;
        peerparty_base::redact::is_local(ip).then(|| ip.to_string())
    }

    /// Where they play from, in a few words (the profile's first row, the "playing too" toast).
    pub fn reach(&self) -> &'static str {
        match self.via.as_str() {
            "public" => t!("overlay.reach_public"),
            "room" => t!("overlay.reach_room"),
            _ => t!("overlay.reach_lan"),
        }
    }

    /// Localized description of how this peer connects (LAN address, room, or public key).
    pub fn connection(&self) -> String {
        match self.via.as_str() {
            "public" => t!(
                "overlay.conn_public",
                key = if self.fp.is_empty() {
                    t!("overlay.unknown")
                } else {
                    &self.fp
                }
            ),
            "room" => t!("overlay.conn_room").into(),
            _ => match self.shown_ip() {
                Some(ip) => t!("overlay.conn_lan_at", ip = ip),
                None => t!("overlay.conn_lan").into(),
            },
        }
    }
}

/// Active lobby or room metadata reported by the hook.
#[derive(Clone, Debug, PartialEq)]
pub struct LobbyInfo {
    /// The lobby's id (a Photon room's code).
    pub id: String,
    /// Service/namespace kind of the lobby.
    pub kind: String,
    /// Maximum member capacity reported for the lobby.
    pub max: u32,
    /// Current members as `(peer_id, display_name, is_owner)`.
    pub members: Vec<(String, String, bool)>,
}

/// Pending incoming invite or join request.
#[derive(Clone, Debug, PartialEq)]
pub struct PendingInvite {
    /// Unique invite identifier assigned by the hook.
    pub id: u64,
    /// The sender's peer id: their row on Players is this invite's.
    pub from: String,
    /// Sender's display name.
    pub name: String,
    /// Invite wording from the hook (e.g. `"invited you"`).
    pub kind: String,
    /// A room code to type into the game (an invite to a game that joins by code).
    pub code: String,
}

impl GameState {
    /// The invite rows' subtitle when there's nothing to invite to.
    pub fn why_no_invite(&self) -> String {
        match &self.invite_block {
            Some(b) => block_text(b),
            None if self.invite_note.is_empty() => t!("overlay.host_first").into(),
            None => self.invite_note.clone(),
        }
    }

    /// Parses a hook `state` JSON payload into a [`GameState`], scrubbing public IPs.
    pub fn from_json(v: &Value) -> GameState {
        let s = |v: &Value, k: &str| {
            v.get(k)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        fn arr<'a>(v: &'a Value, k: &str) -> &'a [Value] {
            v.get(k)
                .and_then(Value::as_array)
                .map_or(&[], Vec::as_slice)
        }
        let internet_list = arr(v, "internet");
        GameState {
            // An older hook sends neither: on, and set up when it reports any.
            internet_on: v
                .get("internet_on")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            internet_configured: v
                .get("internet_configured")
                .and_then(Value::as_bool)
                .unwrap_or(!internet_list.is_empty()),
            lan_unreachable: v
                .get("lan_unreachable")
                .and_then(Value::as_f64)
                .map(|n| n.max(0.0) as u64),
            other_version: v
                .get("lan_other_version")
                .and_then(Value::as_f64)
                .map_or(0, |n| n.max(0.0) as u64),
            newer_version: v
                .get("lan_newer_version")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            me: v.get("me").map(|m| s(m, "name")).unwrap_or_default(),
            me_id: v.get("me").map(|m| s(m, "id")).unwrap_or_default(),
            me_slot: v
                .get("me")
                .and_then(|m| m.get("slot"))
                .and_then(Value::as_u64)
                .map_or(0, |n| n as u32),
            me_ip: v
                .get("me")
                .map(|m| local_ip_only(&s(m, "ip")))
                .unwrap_or_default(),
            me_stand_in: v
                .get("me")
                .map(|m| local_ip_only(&s(m, "stand_in")))
                .unwrap_or_default(),
            official_servers: v
                .get("official_servers")
                .and_then(Value::as_bool)
                .unwrap_or(false),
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
                        with_me: p.get("with_me").and_then(Value::as_bool).unwrap_or(false),
                        ip: s(p, "ip"),
                        same_build: p.get("same_build").and_then(Value::as_bool).unwrap_or(true),
                        server: p.get("server").and_then(Value::as_bool).unwrap_or(false),
                        this_pc: p.get("this_pc").and_then(Value::as_bool).unwrap_or(false),
                        via,
                        fp: s(p, "fp"),
                        muted: p.get("muted").and_then(Value::as_bool).unwrap_or(false),
                        ports,
                    }
                })
                .collect(),
            voice: VoiceState {
                in_use: v
                    .get("voice")
                    .and_then(|x| x.get("in_use"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                mic_on: v
                    .get("voice")
                    .and_then(|x| x.get("mic"))
                    .and_then(Value::as_bool)
                    .unwrap_or(true),
            },
            lobby: v.get("lobby").filter(|l| l.is_object()).map(|l| LobbyInfo {
                id: s(l, "id"),
                kind: s(l, "kind"),
                max: l.get("max").and_then(Value::as_u64).unwrap_or(0) as u32,
                members: arr(l, "members")
                    .iter()
                    .map(|m| {
                        (
                            s(m, "id"),
                            s(m, "name"),
                            m.get("owner").and_then(Value::as_bool).unwrap_or(false),
                        )
                    })
                    .collect(),
            }),
            pending: arr(v, "pending")
                .iter()
                .map(|p| PendingInvite {
                    id: p.get("id").and_then(Value::as_u64).unwrap_or(0),
                    from: s(p, "from"),
                    name: s(p, "name"),
                    kind: s(p, "kind"),
                    code: s(p, "code"),
                })
                .collect(),
            can_invite: v
                .get("can_invite")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            codes: v.get("codes").and_then(Value::as_bool).unwrap_or(false),
            invite_block: v
                .get("invite_block")
                .and_then(|b| peerparty_protocol::json::Json::parse(&b.to_string()))
                .and_then(|b| InviteBlock::from_json(&b)),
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
                    let num =
                        |k: &str| n.get(k).and_then(Value::as_f64).unwrap_or(0.0).max(0.0) as u64;
                    NetInfo {
                        mode: s(n, "mode"),
                        room: no_ip(&s(n, "room")),
                        online: n.get("online").and_then(Value::as_bool).unwrap_or(false),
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
                                    .and_then(Value::as_f64)
                                    .filter(|r| *r >= 0.0)
                                    .map(|r| r as u64);
                                (
                                    no_ip(&s(p, "name")),
                                    rtt,
                                    p.get("resent").and_then(Value::as_f64).unwrap_or(0.0) as u64,
                                    local_ip_only(&s(p, "address")),
                                    p.get("ipv6").and_then(Value::as_bool).unwrap_or(false),
                                )
                            })
                            .collect(),
                    }
                })
                .collect(),
        }
    }
}

#[path = "game_state_proto.rs"]
mod game_state_proto;

/// The notice for someone new in the game: a player "is playing too", a dedicated
/// server "is running", and nothing for another copy on this PC (the player's own).
pub fn arrival_text(p: &Peer) -> Option<String> {
    if p.this_pc && !p.server {
        return None;
    }
    Some(if p.server {
        t!("toast.server_running", name = p.name)
    } else {
        t!("toast.playing_too", name = p.name)
    })
}

/// Players of this game who run another PeerParty: they never show up as players, and
/// this says why.
pub fn other_version_title(st: &GameState) -> String {
    t!("overlay.other_version", n = st.other_version)
}

/// Detail line explaining whether incompatible PeerParty copies are newer or older.
pub fn other_version_detail(st: &GameState) -> String {
    if st.newer_version {
        t!("overlay.other_version_newer")
    } else {
        t!("overlay.other_version_older")
    }
    .into()
}

/// An invite's wording from the hook ("invited you", "asks to join you"), translated.
pub fn invite_text(name: &str, kind: &str) -> String {
    match kind {
        "invited you" => t!("overlay.invited_you", name = name),
        "asks to join you" => t!("overlay.asks_to_join", name = name),
        other => format!("{name} {other}"),
    }
}

/// A turned-off layer's overlay row: its name, then what that costs and where it's
/// turned back on (the game's page, or `PEERPARTY_SKIP` for a layer the page doesn't list).
pub fn layer_off_text(layer: &str) -> (String, String) {
    let title = t!("overlay.layer_off", name = layer_name(layer));
    let detail = match layer_off_effect(layer) {
        Some(effect) => format!("{effect} {}", t!("overlay.layer_off_where")),
        None => t!("overlay.layer_off_env").to_string(),
    };
    (title, detail)
}

/// Why there's nothing to invite to, in the overlay's language. Service names are the
/// hook's labels; layers are named as the game page names them.
pub fn block_text(b: &InviteBlock) -> String {
    match b {
        InviteBlock::Official(names) => t!(
            "hook.official",
            names = names.join(" and "),
            mode = t!("mode.lan")
        ),
        InviteBlock::OfficialServers => t!("hook.official_servers").into(),
        InviteBlock::PhotonRoom(room) => t!("hook.photon_room", room = room),
        InviteBlock::LayersOff(layers) => t!(
            "hook.layers_off",
            names = layers
                .iter()
                .map(|l| layer_name(l))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        InviteBlock::Unsupported(names) => t!("hook.unsupported", names = names.join(" or ")),
        InviteBlock::LearnFirst => t!("hook.learn_invite").into(),
        InviteBlock::HostFirst => t!("overlay.host_first").into(),
    }
}

/// A notice from the hook as its title and detail, in the overlay's language; free text
/// (an older or newer hook's note) as the hook wrote it.
pub fn notice_text(note: &Notice) -> (String, String) {
    let name = note.name.clone().unwrap_or_default();
    let reason = || note.reason.as_ref().map(block_text).unwrap_or_default();
    match note.code {
        NoticeCode::InviteSent => {
            let to = match &note.name {
                Some(one) => t!("hook.to_name", name = one),
                None => t!("hook.to_players", n = note.count.unwrap_or(0)),
            };
            (t!("hook.invite_sent").into(), to)
        }
        NoticeCode::CantInvite => (t!("hook.cant_invite").into(), reason()),
        NoticeCode::NobodyToInvite => (t!("hook.nobody").into(), t!("hook.nobody_detail").into()),
        NoticeCode::JoinAsked => (t!("hook.asked_to_join").into(), reason()),
        NoticeCode::AlreadyTogether => (
            t!("hook.already_together").into(),
            t!("hook.together_detail", name = name),
        ),
        NoticeCode::CantJoin => (
            t!("hook.cant_join").into(),
            t!("hook.nowhere_detail", name = name),
        ),
        NoticeCode::JoinInBrowser => (
            t!("hook.join_in_browser").into(),
            t!("hook.browser_detail", name = name),
        ),
        NoticeCode::NoCodeToPaste => (t!("hook.no_code").into(), t!("hook.no_code_detail").into()),
        NoticeCode::Achievement => (t!("hook.achievement").into(), name),
        NoticeCode::Text => (note.title(), note.detail()),
    }
}

/// Human-readable display label for an SDK identifier reported by the hook.
pub fn sdk_label(s: &str) -> &str {
    match s {
        "Eos" => "Epic Online Services",
        "Steam" => "Steam",
        "Party" => "PlayFab Party",
        "PlayFab" => "PlayFab",
        "PfLobby" => "PlayFab Lobby",
        "Galaxy" => "GOG Galaxy",
        "Discord" => "Discord",
        "Ugs" => "Unity Gaming Services",
        "RallyHere" => "RallyHere",
        other => other,
    }
}

/// The service a lobby belongs to, from its namespace ("steam.lobby").
pub fn lobby_kind(ns: &str) -> Option<&'static str> {
    Some(match ns.split('.').next().unwrap_or_default() {
        "steam" => "Steam",
        "eos" => "Epic Online Services",
        "playfab" | "party" => "PlayFab",
        "galaxy" => "GOG Galaxy",
        "discord" => "Discord",
        "ugs" => "Unity",
        "rallyhere" => "RallyHere",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn peer_ports_serde_backwards_compat_and_helpers() {
        let mut peer = Peer {
            id: "0102".into(),
            name: "Host".into(),
            status: String::new(),
            with_me: false,
            ip: "198.18.0.2".into(),
            same_build: true,
            server: false,
            this_pc: false,
            via: "room".into(),
            fp: String::new(),
            muted: false,
            ports: Vec::new(),
        };

        // Empty ports are omitted from serialized JSON.
        let json_empty = serde_json::to_string(&peer).expect("serialize empty ports");
        assert!(!json_empty.contains("\"ports\""));
        assert_eq!(peer.connect_addr("198.18.0.2"), "198.18.0.2");
        assert_eq!(peer.ports_summary(), None);

        // Older JSON without `ports` deserializes cleanly.
        let back_empty: Peer = serde_json::from_str(&json_empty).expect("deserialize empty ports");
        assert!(back_empty.ports.is_empty());

        // Populated ports round-trip and prefer TCP first.
        peer.ports = vec![(true, 30814), (false, 27015)];
        let json_full = serde_json::to_string(&peer).expect("serialize populated ports");
        assert!(json_full.contains("\"ports\""));
        let back_full: Peer = serde_json::from_str(&json_full).expect("deserialize full ports");
        assert_eq!(back_full.ports, vec![(true, 30814), (false, 27015)]);
        assert_eq!(back_full.connect_addr("198.18.0.2"), "198.18.0.2:30814");
        assert_eq!(back_full.connect_addr("fd00::1"), "[fd00::1]:30814");
        assert_eq!(back_full.connect_addr("[fd00::1]"), "[fd00::1]:30814");
        assert_eq!(
            back_full.ports_summary().as_deref(),
            Some("TCP 30814, UDP 27015")
        );

        // `GameState::from_json` parses trusted ports and drops ports on public peers.
        let st = GameState::from_json(&serde_json::json!({
            "peers": [
                {"id": "aa", "name": "RoomHost", "via": "room", "ports": "u:30814,t:27015"},
                {"id": "bb", "name": "Stranger", "via": "public", "ports": "t:27015"}
            ]
        }));
        assert_eq!(st.peers[0].ports, vec![(true, 27015), (false, 30814)]);
        assert_eq!(st.peers[1].ports, Vec::<(bool, u16)>::new());
        assert_eq!(st.peers[1].connect_addr("198.18.0.9"), "198.18.0.9");
    }
}
