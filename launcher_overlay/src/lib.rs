//! The overlay's pages, drawn with egui into a software canvas (raster.rs).
//!
//! Built for controllers first: every page is a list of rows, one selected at a time.
//! Up / down (d-pad, stick, arrow keys) moves, south (A / Cross, Enter, Space) does the
//! row's main action, west (X / Square, the Delete or X key) its second one, north (Y /
//! Triangle, the Y key) its details, left / right changes a setting, the shoulders (Q /
//! E, Page Up / Down) switch pages, east (B / Circle, Escape) goes back and closes. The
//! mouse works too: hovering selects a row, clicking acts.
//!
//! It's for what can be done in the game now; how it looks and opens is set in the
//! launcher window. Two pages: Players (what keeps them out, invites, everyone once, in
//! groups) and Network (this PC's firewall, the home network, the internet); a
//! split-screen session has a third, Split screen, first. A player's page and the
//! connection details open from them, and B goes back.

mod render;
mod rows;
#[cfg(test)]
mod tests_render;
#[cfg(test)]
mod tests_state;

pub use render::{background, panel_rect};
pub use render::{lobby_kind, sdk_label};

use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, Pos2, Rect, Stroke};
use peerparty_protocol::ipc::{HostMsg, InviteBlock, Notice, NoticeCode};
use serde_json::Value;

use peerparty_launcher_input::pad::Style;
use peerparty_launcher_rt::t;
use peerparty_launcher_ui_kit::icons::Icon;
use peerparty_launcher_ui_kit::theme::{self, TEXT};

/// PeerParty layers a game can turn off (`PEERPARTY_SKIP`), with what each does: the
/// game page's (`catalog::game_page_layers`), each with its `layer.<id>` text.
pub fn layers() -> Vec<(&'static str, &'static str)> {
    peerparty_protocol::catalog::game_page_layers()
        .map(|l| {
            (
                l.id,
                peerparty_launcher_rt::i18n::tr_key(&format!("layer.{}", l.id)).unwrap_or(l.id),
            )
        })
        .collect()
}

/// A layer's name as the game page lists it; a name it doesn't list (one only
/// `PEERPARTY_SKIP` can turn off) as written.
pub fn layer_name(layer: &str) -> String {
    layers()
        .iter()
        .find(|(l, _)| *l == layer)
        .map_or_else(|| layer.to_string(), |(_, name)| name.to_string())
}

/// What a turned-off layer costs while it's off, for the overlay (None for a layer the
/// game page doesn't list).
pub fn layer_off_effect(layer: &str) -> Option<&'static str> {
    peerparty_protocol::catalog::game_page_layers()
        .find(|l| l.id == layer)
        .and_then(|l| peerparty_launcher_rt::i18n::tr_key(&format!("off.{}", l.id)))
}

const PANEL: Color32 = theme::SURFACE;
const PANEL_TOP: Color32 = theme::CARD_HI;
const ROW: Color32 = theme::CARD;
const ROW_SEL: Color32 = Color32::from_rgb(56, 94, 184);
const DIM: Color32 = theme::TEXT2;

/// The game's side, from the hook's `state` messages.
#[derive(Default, Clone, Debug, PartialEq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "orthogonal hook-reported game/network capability flags"
)]
pub struct GameState {
    pub me: String,
    /// This copy's own PeerId hex string (used to match local copies across isolated prefixes).
    pub me_id: String,
    /// Which of this PC's player slots this copy holds: 0 is the first player, 1 and up
    /// another copy of the game on this PC (another player, saves of its own).
    pub me_slot: u32,
    /// This copy's own routable private / virtual LAN IP (never a public internet address).
    pub me_ip: String,
    /// Single-copy internet stand-in (`198.18/15`) friends over the internet type to reach us
    /// (empty in virtual LAN mode, where `me_ip` in `10.240/12` works for everyone).
    pub me_stand_in: String,
    /// True when started in Official Servers mode (PeerParty's SDK networking is off).
    pub official_servers: bool,
    /// A voice chat is on in the game, and whether the player's microphone is.
    pub voice_in_use: bool,
    pub mic_on: bool,
    pub peers: Vec<Peer>,
    pub lobby: Option<LobbyInfo>,
    pub pending: Vec<PendingInvite>,
    pub can_invite: bool,
    /// The game joins rooms by code (Photon): copy and paste codes are offered.
    pub codes: bool,
    /// Why there's nothing to invite to (None when inviting works, or the hook didn't say
    /// in a form this build knows), and the hook's English for it.
    pub invite_block: Option<InviteBlock>,
    pub invite_note: String,
    pub sdks: Vec<String>,
    /// Other stores' overlays loaded in the game ("steam", "epic", "ea"): their hotkeys
    /// open theirs too.
    pub foreign: Vec<String>,
    /// Internet play: a room and / or public sessions (the Internet page).
    pub internet: Vec<NetInfo>,
    /// The internet switch: whether internet play is on, and whether there's a room code
    /// or public sessions for it to switch.
    pub internet_on: bool,
    pub internet_configured: bool,
    /// Players on our network we hear but can't connect to (their firewall, most likely).
    /// None: the game's PeerParty engine isn't running (an older hook doesn't say either).
    pub lan_unreachable: Option<u64>,
    /// Copies of this game heard running another PeerParty, which can't connect to this
    /// one, and whether any of them is newer.
    pub other_version: u64,
    pub newer_version: bool,
    /// PeerParty layers turned off for this game that it needs (`PEERPARTY_SKIP` names):
    /// each gets a row saying what that costs.
    pub layers_off: Vec<String>,
}

/// Windows Firewall keeps other players out of the game (or hasn't been told to let
/// them in): the Internet page's top row, which fixes it.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct Firewall {
    pub title: String,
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
    pub nat: String,
    pub port_map: String,
    pub dht_nodes: u64,
    pub found: u64,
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
            while j < b.len() && b[j].is_ascii_digit() {
                j += 1;
            }
            if j > from + 1 {
                return j;
            }
        }
        from
    };
    while i < b.len() {
        // Bracketed IPv6, with optional %zone and :port (e.g. "[2001:db8::1]:5000").
        if b[i] == b'['
            && let Some(rel) = s[i + 1..].find(']')
        {
            let close = i + 1 + rel;
            let inside = &s[i + 1..close];
            let host = inside.split('%').next().unwrap_or(inside);
            if let Ok(v6) = host.parse::<std::net::Ipv6Addr>() {
                let end = port_end(close + 1);
                if !peerparty_base::redact::is_local(std::net::IpAddr::V6(v6)) {
                    out.push_str(&s[last..i]);
                    out.push_str("hidden");
                    last = end;
                }
                i = end;
                continue;
            }
        }
        // IPv4 dotted quad, with optional :port.
        if b[i].is_ascii_digit()
            && (i == 0 || !(b[i - 1].is_ascii_digit() || b[i - 1] == b'.'))
            && let Some((v4, quad_end)) = parse_ipv4_quad(b, i)
        {
            let end = port_end(quad_end);
            if !peerparty_base::redact::is_local(std::net::IpAddr::V4(v4)) {
                out.push_str(&s[last..i]);
                out.push_str("hidden");
                last = end;
            }
            i = end;
            continue;
        }
        // Bare IPv6 run (at least two colons, optional trailing punctuation or %zone).
        if (b[i].is_ascii_hexdigit() || b[i] == b':')
            && (i == 0 || !(b[i - 1].is_ascii_hexdigit() || b[i - 1] == b'.'))
        {
            let mut run_start = i;
            if b[run_start] == b':' && b.get(run_start + 1) != Some(&b':') {
                run_start += 1;
            }
            let mut end = run_start;
            while end < b.len() && (b[end].is_ascii_hexdigit() || matches!(b[end], b':' | b'.')) {
                end += 1;
            }
            let trimmed = s[run_start..end].trim_end_matches('.');
            let word = if trimmed.ends_with(':') && !trimmed.ends_with("::") {
                &trimmed[..trimmed.len() - 1]
            } else {
                trimmed
            };
            let v6_end = run_start + word.len();
            let mut stop = v6_end;
            if v6_end == end && b.get(end) == Some(&b'%') {
                stop = end + 1;
                while stop < b.len()
                    && (b[stop].is_ascii_alphanumeric() || matches!(b[stop], b'-' | b'_'))
                {
                    stop += 1;
                }
            }
            if word.matches(':').count() >= 2
                && let Ok(v6) = word.parse::<std::net::Ipv6Addr>()
            {
                if !peerparty_base::redact::is_local(std::net::IpAddr::V6(v6)) {
                    out.push_str(&s[last..run_start]);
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
    out.push_str(&s[last..]);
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
        while j < b.len() && b[j].is_ascii_digit() && j - start < 3 {
            j += 1;
        }
        if j == start {
            return None;
        }
        *slot = std::str::from_utf8(&b[start..j]).ok()?.parse().ok()?;
    }
    if b.get(j).is_some_and(u8::is_ascii_digit)
        || (b.get(j) == Some(&b'.') && b.get(j + 1).is_some_and(u8::is_ascii_digit))
    {
        return None;
    }
    Some((std::net::Ipv4Addr::from(o), j))
}

#[derive(Clone, Debug, PartialEq)]
pub struct Peer {
    pub id: String,
    pub name: String,
    pub status: String,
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
}

impl Peer {
    pub fn public(&self) -> bool {
        self.via == "public"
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

#[derive(Clone, Debug, PartialEq)]
pub struct LobbyInfo {
    /// The lobby's id (a Photon room's code).
    pub id: String,
    pub kind: String,
    pub max: u32,
    pub members: Vec<(String, String, bool)>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PendingInvite {
    pub id: u64,
    /// The sender's peer id: their row on Players is this invite's.
    pub from: String,
    pub name: String,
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

    pub fn from_json(v: &Value) -> GameState {
        let s = |v: &Value, k: &str| {
            v.get(k)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        let arr = |v: &Value, k: &str| {
            v.get(k)
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
        };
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
                .map(|p| Peer {
                    id: s(p, "id"),
                    name: s(p, "name"),
                    status: s(p, "status"),
                    with_me: p.get("with_me").and_then(Value::as_bool).unwrap_or(false),
                    ip: s(p, "ip"),
                    same_build: p.get("same_build").and_then(Value::as_bool).unwrap_or(true),
                    server: p.get("server").and_then(Value::as_bool).unwrap_or(false),
                    this_pc: p.get("this_pc").and_then(Value::as_bool).unwrap_or(false),
                    via: s(p, "via"),
                    fp: s(p, "fp"),
                    muted: p.get("muted").and_then(Value::as_bool).unwrap_or(false),
                })
                .collect(),
            voice_in_use: v
                .get("voice")
                .and_then(|x| x.get("in_use"))
                .and_then(Value::as_bool)
                .unwrap_or(false),
            mic_on: v
                .get("voice")
                .and_then(|x| x.get("mic"))
                .and_then(Value::as_bool)
                .unwrap_or(true),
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

#[derive(Clone, PartialEq, Debug)]
pub enum Page {
    /// A split-screen session's players on this PC (only in a session of two or more).
    SplitScreen,
    Players,
    Network,
    Profile(String),
    /// Network's connection details: the router, port forwarding, finding players.
    Details,
}

impl Page {
    /// The tab a page sits under.
    fn tab(&self) -> Page {
        match self {
            Page::Profile(_) => Page::Players,
            Page::Details => Page::Network,
            p => p.clone(),
        }
    }
}

fn tab_name(p: &Page) -> &'static str {
    match p {
        Page::SplitScreen => t!("game.split_screen"),
        Page::Players => t!("overlay.tab_players"),
        _ => t!("overlay.tab_network"),
    }
}

fn tab_icon(p: &Page) -> Icon {
    match p {
        Page::SplitScreen => Icon::Gamepad,
        Page::Players => Icon::People,
        _ => Icon::Wifi,
    }
}

/// One frame's navigation, as edges (pressed this frame).
#[derive(Default, Clone, Copy, Debug)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "per-frame edge-triggered directional and action inputs"
)]
pub struct Nav {
    pub up: bool,
    pub down: bool,
    pub left: bool,
    pub right: bool,
    pub select: bool,
    pub second: bool,
    /// North (Y / Triangle): the row's details.
    pub third: bool,
    pub back: bool,
    pub prev_tab: bool,
    pub next_tab: bool,
    pub close: bool,
}

impl Nav {
    pub fn any(&self) -> bool {
        self.up
            || self.down
            || self.left
            || self.right
            || self.select
            || self.second
            || self.third
            || self.back
            || self.prev_tab
            || self.next_tab
            || self.close
    }
}

/// What the overlay asks of the host.
pub enum Cmd {
    /// A command for the hook (ipc.rs).
    Hook(HostMsg),
    Close,
    /// The global settings changed: save them and tell the hook what it needs.
    Prefs,
    /// A split-screen session: player `k`'s controller trades places with the next
    /// player's who plays with one.
    SwapSeat(usize),
    /// Player `k`'s controller is let go: the next controller used takes their seat.
    FreeSeat(usize),
    /// Adds another controller port to player `k` live mid-session (up to 8 per instance).
    AddPadSlot(usize),
    /// The keyboard and mouse go to the next (1) or previous (-1) player.
    KeyboardStep(i32),
    /// Open the live Layout Studio canvas over the split-screen panes.
    OpenLayoutStudio,
    /// Toggle WASAPI mute for this pane's game audio.
    ToggleGameAudioMute,
    /// Escalate from the compact pane overlay to the full Unified Shell (`ShellUi`).
    OpenFullMenu,
    /// Let the game through Windows Firewall (on public networks too, when true).
    FixFirewall(bool),
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Action {
    InviteAll,
    /// A split-screen session's seats (`Cmd::SwapSeat` and the others).
    SwapSeat(usize),
    FreeSeat(usize),
    AddPadSlot(usize),
    KeyboardStep(i32),
    ArrangePanes,
    /// Mute or unmute this pane's game audio (`Cmd::ToggleGameAudioMute`).
    ToggleGameAudioMute,
    /// Escalate to the full Unified Shell (`Cmd::OpenFullMenu`).
    OpenFullMenu,
    /// Copy the room code we're in; type the copied one into the game.
    CopyCode,
    PasteCode,
    /// Copy a local / virtual LAN / stand-in IP to the clipboard for typed-IP games.
    CopyMyIp,
    CopyMyStandIn,
    CopyPeerIp(usize),
    Invite(usize),
    Join(usize),
    Profile(usize),
    Block(usize),
    /// The player's microphone, in every voice chat of the game.
    ToggleMic,
    /// Mute or hear again this player's voice.
    ToggleMute(usize),
    /// Takes back the block just made (`Overlay::blocked`).
    Unblock,
    Accept(usize),
    Decline(usize),
    ToggleInternet,
    FixFirewall(bool),
    Open(PageRef),
    None,
}

/// A page a row opens (`Page` holds a String, so isn't Copy).
#[derive(Clone, Copy, PartialEq, Debug)]
enum PageRef {
    Network,
    Details,
}

/// How a row reads: plainly, as a problem, or as good news.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Tone {
    Plain,
    Warn,
    Good,
}

struct Row {
    title: String,
    detail: String,
    /// A value shown on the right ("On", "Off", ...).
    value: String,
    main: Action,
    second: Action,
    /// North's: the row's details.
    third: Action,
    /// left / right
    change: Option<(Action, Action)>,
    main_label: &'static str,
    second_label: &'static str,
    third_label: &'static str,
    selectable: bool,
    /// A small heading over the rows after it.
    header: bool,
    /// A quiet line of text, at the foot of a page.
    note: bool,
    icon: Option<Icon>,
    tone: Tone,
    /// What the row is about, when its title doesn't say it alone (two invites or two
    /// players can read the same): see `key`.
    id: String,
}

impl Row {
    fn info(title: impl Into<String>, detail: impl Into<String>) -> Row {
        Row {
            title: title.into(),
            detail: detail.into(),
            value: String::new(),
            main: Action::None,
            second: Action::None,
            third: Action::None,
            change: None,
            main_label: "",
            second_label: "",
            third_label: "",
            selectable: false,
            header: false,
            note: false,
            icon: None,
            tone: Tone::Plain,
            id: String::new(),
        }
    }

    /// The row across state updates: the selection stays on it while rows come and go
    /// round it. Its action can't be the key (`Accept(1)` is another invite once the
    /// first one is gone); its id, or else its title and button, can.
    fn key(&self) -> String {
        if self.id.is_empty() {
            format!("{}\u{1f}{}", self.title, self.main_label)
        } else {
            self.id.clone()
        }
    }

    fn header(title: impl Into<String>) -> Row {
        Row {
            header: true,
            ..Row::info(title, "")
        }
    }

    fn note(text: impl Into<String>) -> Row {
        Row {
            note: true,
            ..Row::info(text, "")
        }
    }

    fn action(
        title: impl Into<String>,
        detail: impl Into<String>,
        main: Action,
        main_label: &'static str,
    ) -> Row {
        Row {
            main,
            main_label,
            selectable: true,
            ..Row::info(title, detail)
        }
    }

    fn setting(
        title: impl Into<String>,
        detail: impl Into<String>,
        value: impl Into<String>,
        main: Action,
        change: (Action, Action),
    ) -> Row {
        Row {
            value: value.into(),
            main,
            main_label: t!("overlay.change"),
            change: Some(change),
            selectable: true,
            ..Row::info(title, detail)
        }
    }

    /// An On / Off setting: Select flips it, and left / right stay free for switching pages.
    fn toggle(title: impl Into<String>, detail: impl Into<String>, on: bool, main: Action) -> Row {
        Row {
            value: if on {
                t!("common.on")
            } else {
                t!("common.off")
            }
            .into(),
            main,
            main_label: t!("overlay.change"),
            selectable: true,
            ..Row::info(title, detail)
        }
    }

    fn icon(mut self, icon: Icon, tone: Tone) -> Row {
        self.icon = Some(icon);
        self.tone = tone;
        self
    }

    fn second(mut self, a: Action, label: &'static str) -> Row {
        self.second = a;
        self.second_label = label;
        self
    }

    fn third(mut self, a: Action, label: &'static str) -> Row {
        self.third = a;
        self.third_label = label;
        self
    }

    fn is_on(&self) -> bool {
        self.value == t!("common.on")
    }
}

/// How long Select waits after the selected row went away (`Overlay::sel_moved`).
const MOVED_HOLD: Duration = Duration::from_millis(300);
/// Room each side of the rows, inside their scroll area, for the selected row's glow.
const LIST_ROOM: f32 = 12.0;

/// A small left (`dir` -1) or right (1) pointing triangle centred on `c`.
fn arrow(p: &egui::Painter, c: Pos2, dir: f32) {
    let (w, h) = (4.0, 5.0);
    let pts = vec![
        Pos2::new(c.x + dir * w, c.y),
        Pos2::new(c.x - dir * w, c.y - h),
        Pos2::new(c.x - dir * w, c.y + h),
    ];
    p.add(egui::Shape::convex_polygon(pts, TEXT, Stroke::NONE));
}

pub struct Toast {
    pub title: String,
    pub detail: String,
    pub until: Instant,
}

/// Why the Players page was opened by the game (mutually exclusive intents).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PlayersMode {
    #[default]
    Normal,
    /// Opened from the game's invite dialog: the Players page invites.
    Invite,
    /// Opened from the game's "Add friend" button: the Players page says first that
    /// everyone on it is a friend already (PeerParty has no friend requests).
    FriendAdd,
}

/// Two-step player block confirmation and post-block undo window.
enum BlockState {
    Idle,
    /// Block pressed once for this player (by id): a second press within `BLOCK_ARMED`
    /// blocks them.
    Armed {
        id: String,
        at: Instant,
    },
    /// The player just blocked: the Players page offers Undo for `BLOCK_UNDO`.
    Blocked {
        id: String,
        name: String,
        at: Instant,
    },
}

pub struct Overlay {
    pub page: Page,
    pub players_mode: PlayersMode,
    sel: usize,
    scroll_to_sel: bool,
    /// The selected row's `Row::key`, to find it again after a state update.
    sel_key: Option<String>,
    /// When the selected row went away and the selection moved to its neighbour: Select
    /// waits a moment (`MOVED_HOLD`), a press meant for the row that went doesn't act on
    /// the one that took its place.
    sel_moved: Option<Instant>,
    pub state: GameState,
    pub game_name: String,
    pub toasts: Vec<Toast>,
    /// What closes the overlay besides B (the footer).
    pub hotkey_hint: String,
    pub style: Style,
    pub tip: Option<String>,
    /// What just happened (an invite that went or couldn't), shown under the panel.
    pub notice: Option<(String, Instant)>,
    /// The firewall warning (mod.rs checks it), if any.
    pub firewall: Option<Firewall>,
    /// Where the panel was drawn last, in points.
    panel: Option<Rect>,
    /// Whether `frame` paints the panel's background itself (the host draws it once
    /// and keeps it instead: see `background`).
    pub paints_background: bool,
    block_state: BlockState,
    /// A split-screen session's players on this PC, for the Players page (the host
    /// fills it in while the overlay is open).
    pub seats: Option<Seats>,
    /// Whether this pane's game audio is muted via `AudioMixer`.
    pub audio_muted: bool,
    /// Optional active audio output label shown in the compact overlay's Game Audio row (Linux).
    pub audio_output: Option<String>,
    /// Live per-copy FPS from `PerfMonitor`.
    pub fps: Option<f32>,
    /// Live per-copy frame time in milliseconds from `PerfMonitor`.
    pub frame_ms: Option<f32>,
    /// True in composited sessions so players on non-main or shared monitors have a
    /// 1-press escape hatch to the full Unified Shell (`ShellUi`).
    pub can_open_full_menu: bool,
    /// Optional monitor badge (e.g. `"M2"`) when running across multiple monitors.
    pub monitor_label: Option<String>,
}

/// The players of a split-screen session on this PC (`Overlay::seats`).
#[derive(Clone, Debug, PartialEq)]
pub struct Seats {
    pub players: Vec<PlayerSeat>,
    /// This overlay's player.
    pub me: usize,
    /// The player the keyboard and mouse go to (the pane with the focus), or None when
    /// keyboard and mouse are off for the games (controllers only).
    pub keyboard: Option<usize>,
}

/// One player of a split-screen session (`Seats`).
#[derive(Clone, Debug, PartialEq)]
pub struct PlayerSeat {
    /// What they play with now, in words.
    pub detail: String,
    /// Their controller can trade places with another player's.
    pub can_swap: bool,
    /// They hold a controller that can be let go.
    pub can_free: bool,
    /// Another controller port can be stacked onto this instance live mid-session.
    pub can_add_pad: bool,
}

/// How long Block waits for its second press, and how long Undo is offered after.
const BLOCK_ARMED: Duration = Duration::from_secs(5);
const BLOCK_UNDO: Duration = Duration::from_secs(30);

/// How long a toast stays on screen: enough to notice it in the corner of a game and read
/// longer notices without rushing (8–15 s by UTF-8 length, which tracks CJK reading time too).
fn toast_duration(title: &str, detail: &str) -> Duration {
    let bytes = title.len() + detail.len();
    Duration::from_secs((7 + bytes / 15).clamp(8, 15) as u64)
}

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

impl Overlay {
    pub fn new(game_name: String) -> Overlay {
        Overlay {
            page: Page::Players,
            players_mode: PlayersMode::Normal,
            sel: 0,
            scroll_to_sel: false,
            sel_key: None,
            sel_moved: None,
            state: GameState::default(),
            game_name,
            toasts: Vec::new(),
            hotkey_hint: "Esc".into(),
            style: Style::Xbox,
            tip: None,
            notice: None,
            firewall: None,
            panel: None,
            paints_background: true,
            block_state: BlockState::Idle,
            seats: None,
            audio_muted: false,
            audio_output: None,
            fps: None,
            frame_ms: None,
            can_open_full_menu: false,
            monitor_label: None,
        }
    }

    pub fn invite_mode(&self) -> bool {
        self.players_mode == PlayersMode::Invite
    }

    /// Zero-based player slot for this overlay (used for accent color and `P{n}` badge).
    pub fn player_slot(&self) -> usize {
        self.seats
            .as_ref()
            .map_or(self.state.me_slot as usize, |s| s.me)
    }

    /// Distinct player accent color matching Layout Studio and Shell UI.
    pub fn player_accent(&self) -> Color32 {
        let colors = peerparty_launcher_layout::PLAYER_COLORS;
        colors[self.player_slot() % colors.len()]
    }

    pub fn open(&mut self, page: Page, invite_mode: bool) {
        self.page = page;
        self.players_mode = if invite_mode {
            PlayersMode::Invite
        } else {
            PlayersMode::Normal
        };
        self.sel = 0;
        self.scroll_to_sel = true;
        self.sel_key = None;
        self.sel_moved = None;
    }

    /// Puts the selection back on its row after the rows changed under it (the hook's
    /// state adds and removes invites and problem rows above it). A row that is gone
    /// leaves the selection on the nearest one, for which Select waits a moment.
    fn follow(&mut self, rows: &[Row]) {
        let Some(key) = self.sel_key.as_deref() else {
            return;
        };
        if rows
            .get(self.sel)
            .is_some_and(|r| r.selectable && r.key() == key)
        {
            return;
        }
        if let Some(i) = rows.iter().position(|r| r.selectable && r.key() == key) {
            self.sel = i;
        } else {
            let at = self.sel;
            if let Some(i) = (0..rows.len())
                .filter(|&i| rows[i].selectable)
                .min_by_key(|&i| i.abs_diff(at))
            {
                self.sel = i;
            }
            self.sel_moved = Some(Instant::now());
        }
        self.sel_key = rows.get(self.sel).filter(|r| r.selectable).map(Row::key);
        self.scroll_to_sel = true;
    }

    /// The hook's result to show (`note`).
    pub fn notice(&mut self, note: &Notice, visible: bool) {
        let (title, detail) = notice_text(note);
        self.note(title, detail, visible);
    }

    /// A result to show: under the panel while it's open, else as a notification.
    pub fn note(&mut self, title: String, detail: String, visible: bool) {
        if visible {
            let d = toast_duration(&title, &detail);
            self.notice = Some((format!("{title}: {detail}"), Instant::now() + d));
        } else {
            self.toast(title, detail);
        }
    }

    pub fn toast(&mut self, title: impl Into<String>, detail: impl Into<String>) {
        let (title, detail) = (title.into(), detail.into());
        let d = toast_duration(&title, &detail);
        let now = Instant::now();
        self.toasts.retain(|t| t.until > now);
        self.toasts.push(Toast {
            title,
            detail,
            until: now + d,
        });
        if self.toasts.len() > 3 {
            self.toasts.remove(0);
        }
    }

    /// Toasts that couldn't be seen for `d` stay that much longer.
    pub fn delay_toasts(&mut self, d: Duration) {
        for t in &mut self.toasts {
            t.until += d;
        }
    }

    pub fn has_toasts(&self) -> bool {
        self.toasts.iter().any(|t| t.until > Instant::now())
    }
}
