//! SteamIDs on the network when players clash.
//!
//! Two copies of a game whose steam_api gives every player the same SteamID (one
//! account set up the same way on both PCs) both call themselves that SteamID. Left
//! alone, each game thinks the other player is itself: `GetLobbyOwner` names the local
//! player, an invite comes "from" it, and packets to the other player loop back.
//!
//! Normally that never happens: each PC's game is shown a SteamID of its own
//! (steamlan's `own_id_on`). This module is for when a game keeps steam_api's SteamID
//! (the "Steam player ID" mode set to the game's own, or a player on an older
//! PeerParty). Then the game's SteamID never changes, and what changes is what the
//! *other* players are shown:
//!
//! - Each copy publishes the SteamID its game uses (`peerparty:steamid_game`) and the one
//!   it goes by on the network (`peerparty:steamid`). They're the same until a clash.
//! - A copy that finds another player whose game uses its SteamID goes by its LAN
//!   SteamID (`lan_steam_id`, from its LAN id) on the network from then on,
//!   logs it, and republishes. Both sides do this, so a third copy shows each of them
//!   under its own LAN SteamID.
//! - A player whose game uses our SteamID is shown here under `ordered_steam_id`: our
//!   SteamID with an account id below ours if their LAN id sorts before ours, above it
//!   otherwise. Every copy then has the players in the same order of SteamID (a game
//!   that seats players by it agrees on who's player 1);
//!   with LAN SteamIDs (accounts >= 0x78000000) each copy came first on its own screen.
//! - A player still told under our SteamID, or two players told under one SteamID
//!   (copies from before this, which don't publish the game key), are shown under their
//!   LAN SteamIDs here.
//! - Payloads: while a clash is on, the 8-byte little-endian SteamID and its 17-digit
//!   decimal form are swapped in place (same size) in P2P, networking-sockets and lobby
//!   chat messages, and in lobby data and rich presence read from a player: what a
//!   clashing sender's game calls itself becomes what we show it as, and our network
//!   SteamID becomes our game's own. Copies from before this get our game's SteamID
//!   swapped back to our network one on the way out.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use peerparty_core::{Lan, PeerId};

use crate::log;

pub const KEY_STEAM_ID: &str = "peerparty:steamid";
pub const KEY_STEAM_GAME: &str = "peerparty:steamid_game";

/// How often the view is worked out again without a presence event.
const REFRESH: Duration = Duration::from_secs(2);

/// Base of PeerParty's LAN Steam account-id range (`0x7800_0000..=0x7FFF_FFFF`).
pub const LAN_ACCOUNT_BASE: u32 = 0x7800_0000;
const LAN_ACCOUNT_MASK: u32 = 0x07FF_FFFF;

/// A LAN SteamID: public universe, individual, instance 1 (the desktop instance every
/// real account has; some games treat any other instance as no SteamID at all and keep
/// their saves under 0) with an account id from the peer id in `0x7800_0000..=0x7FFF_FFFF`.
/// Stays above real accounts while keeping bit 31 clear (positive signed `i32`), because
/// some games treat `AccountID_t` as a signed 32-bit integer and crash on negative IDs.
pub fn lan_steam_id(peer: PeerId) -> u64 {
    let raw = u32::from_le_bytes([peer.0[0], peer.0[1], peer.0[2], peer.0[3]]);
    let account = (raw & LAN_ACCOUNT_MASK) | LAN_ACCOUNT_BASE;
    (1u64 << 56) | (1u64 << 52) | (1u64 << 32) | account as u64
}

/// Previous `lan_steam_id` range (`0x8000_0000..=0xFFFF_FFFF`), kept only so existing
/// saves under earlier PeerParty builds migrate cleanly to the positive-`i32` ID.
pub fn legacy_lan_steam_id(peer: PeerId) -> u64 {
    peerparty_protocol::saves::legacy_lan_steam_id(&peer.0)
}

/// What a LAN player told us in presence.
#[derive(Clone, Copy, Debug)]
pub struct Told {
    pub peer: PeerId,
    /// `peerparty:steamid`: what they go by on the network.
    pub net: Option<u64>,
    /// `peerparty:steamid_game`: what their game calls itself (copies from before clash
    /// handling don't send it).
    pub game: Option<u64>,
}

/// How a LAN player looks from here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Seen {
    /// The SteamID our game is given for them.
    pub shown: u64,
    /// The SteamID their game uses for itself.
    pub game: u64,
    /// The SteamID they go by on the network.
    pub net: u64,
    /// Whether they handle clashes themselves (they publish the game key).
    pub aware: bool,
}

/// The SteamID our game is given for `peer`, a player whose game uses our SteamID
/// (`mine`; we're `me` on the LAN). It keeps our SteamID's universe, type and instance,
/// and its account id sits below ours if `peer`'s LAN id sorts before ours and above
/// otherwise. Every copy uses the same order, so a game that puts players in order of
/// SteamID (or account id) agrees with the others on who's first: with a plain LAN
/// SteamID (account >= 0x78000000) every copy would come first on its own screen, both
/// in player 1's slot.
pub fn ordered_steam_id(mine: u64, me: PeerId, peer: PeerId) -> u64 {
    let acc = mine as u32;
    let max_acc = i32::MAX as u32;
    let key = u32::from_be_bytes([peer.0[0], peer.0[1], peer.0[2], peer.0[3]]) as u64;
    let account = if peer.0 < me.0 {
        // Not below MIN_ACCOUNT where there's room, so account swaps still apply.
        let high = acc.min(max_acc);
        let low = if high >= 2 * MIN_ACCOUNT {
            MIN_ACCOUNT
        } else {
            1
        };
        if high <= low {
            return lan_steam_id(peer);
        }
        low as u64 + ((key * (high - low) as u64) >> 32)
    } else {
        if acc >= max_acc {
            return lan_steam_id(peer);
        }
        acc as u64 + 1 + ((key * (max_acc - acc) as u64) >> 32)
    };
    (mine & !0xffff_ffff) | account
}

/// The pure part: each player's `Seen`, whether one of them clashes with us (`mine`,
/// our game's SteamID, 0 while unknown; we're `me` on the LAN), and the players newly
/// shown under a SteamID other than their network one. `aliased` holds the players
/// already shown that way (sticky: the game may have kept the SteamID). A player whose
/// game uses our SteamID is shown under `ordered_steam_id`; other shared ones under
/// their LAN SteamID.
pub fn work_out(
    mine: u64,
    me: PeerId,
    told: &[Told],
    aliased: &HashSet<PeerId>,
) -> (HashMap<PeerId, Seen>, bool, Vec<PeerId>) {
    let net_of = |t: &Told| t.net.unwrap_or_else(|| lan_steam_id(t.peer));
    let mut seen = HashMap::new();
    let mut clash = false;
    let mut newly = Vec::new();
    for t in told {
        let net = net_of(t);
        let game = t.game.unwrap_or(net);
        let with_us = mine != 0 && (game == mine || net == mine);
        clash |= with_us;
        let shared =
            (mine != 0 && net == mine) || told.iter().any(|o| o.peer != t.peer && net_of(o) == net);
        if (with_us || shared) && !aliased.contains(&t.peer) {
            newly.push(t.peer);
        }
        let shown = if with_us {
            ordered_steam_id(mine, me, t.peer)
        } else if shared || aliased.contains(&t.peer) {
            lan_steam_id(t.peer)
        } else {
            net
        };
        seen.insert(
            t.peer,
            Seen {
                shown,
                game,
                net,
                aware: t.game.is_some(),
            },
        );
    }
    (seen, clash, newly)
}

fn push_swap(v: &mut Vec<(u64, u64)>, from: u64, to: u64) {
    if from != 0 && from != to && !v.iter().any(|(f, _)| *f == from) {
        v.push((from, to));
    }
}

/// SteamIDs swapped in what `from` sent: pairs of (in the bytes, for our game). What
/// the sender's game calls itself is what we show it as; a player's network SteamID
/// (`others` are the players besides `from`) is what we show them as; our network
/// SteamID is our game's own.
pub fn swaps_in(from: Option<Seen>, others: &[Seen], mine: u64, my_net: u64) -> Vec<(u64, u64)> {
    let mut v = Vec::new();
    if let Some(s) = from {
        push_swap(&mut v, s.game, s.shown);
    }
    let all: Vec<&Seen> = from.iter().chain(others).collect();
    for s in &all {
        // A network SteamID two players go by (older copies) names neither for sure.
        let shared = all.iter().filter(|o| o.net == s.net).count() > 1;
        if s.net != mine && s.net != my_net && !shared {
            push_swap(&mut v, s.net, s.shown);
        }
    }
    if mine != 0 {
        push_swap(&mut v, my_net, mine);
    }
    v
}

/// SteamIDs swapped in what we send `to`: whoever our game shows under a SteamID of its
/// own goes by their network one, so the receiver can show them its way. Copies that
/// don't handle clashes also get our game's SteamID as our network one (aware ones swap
/// that on their side).
pub fn swaps_out(to: Option<Seen>, others: &[Seen], mine: u64, my_net: u64) -> Vec<(u64, u64)> {
    let Some(t) = to else { return Vec::new() };
    let mut v = Vec::new();
    if !t.aware && mine != 0 {
        push_swap(&mut v, mine, my_net);
    }
    push_swap(&mut v, t.shown, t.net);
    for s in others {
        // An older copy told under our SteamID: naming it as that would name us.
        if s.net != mine {
            push_swap(&mut v, s.shown, s.net);
        }
    }
    v
}

/// What `rewrite` swapped: whole SteamIDs, and account IDs (a SteamID's low 32 bits).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Swapped {
    /// Number of full 64-bit SteamIDs rewritten.
    pub ids: usize,
    /// Number of 32-bit account IDs rewritten.
    pub accounts: usize,
}

impl Swapped {
    /// Returns whether at least one SteamID or account ID was rewritten.
    pub fn any(self) -> bool {
        self.ids + self.accounts > 0
    }
}

/// Account IDs below this are too common as plain numbers to swap as 4 bytes.
const MIN_ACCOUNT: u32 = 0x100;

/// The account IDs (low 32 bits, 4 little-endian bytes) to swap with `swaps`: games
/// with their own netcode may name players by account ID (a `hostAccountID`, a
/// player list), and every copy has the same one. Only with `PEERPARTY_STEAM_ACCOUNTS=1`
/// (steamlan's `accounts_on`).
fn account_swaps(swaps: &[(u64, u64)]) -> Vec<([u8; 4], [u8; 4])> {
    let mut v: Vec<([u8; 4], [u8; 4])> = Vec::new();
    for &(a, b) in swaps {
        let (a, b) = (a as u32, b as u32);
        if a == b || a < MIN_ACCOUNT || v.iter().any(|(x, _)| *x == a.to_le_bytes()) {
            continue;
        }
        v.push((a.to_le_bytes(), b.to_le_bytes()));
        v.push((a.to_be_bytes(), b.to_be_bytes()));
    }
    v
}

/// `s` as UTF-16LE (C# strings, `Encoding.Unicode`).
fn utf16(s: &str) -> Vec<u8> {
    s.encode_utf16().flat_map(|c| c.to_le_bytes()).collect()
}

/// Whether `data[i..]` holds a UTF-16LE digit.
fn utf16_digit(data: &[u8], i: usize) -> bool {
    data.get(i).is_some_and(|c| c.is_ascii_digit()) && data.get(i + 1) == Some(&0)
}

/// The byte order of the first whole SteamID in `data` (`bin` alternates little- and
/// big-endian patterns): true for little-endian. A game writes one packet one way round.
fn byte_order(data: &[u8], bin: &[([u8; 8], [u8; 8])]) -> Option<bool> {
    (0..data.len()).find_map(|i| {
        let rest = data.get(i..)?;
        bin.iter()
            .position(|(a, _)| rest.starts_with(a))
            .map(|k| k % 2 == 0)
    })
}

/// Whether the account ID matched at `i` (`le`: its little-endian pattern) is really a
/// misreading across two neighbours: a small account ID is mostly zero bytes, so its
/// pattern one way round can start in the zeros of the value before it, overlapping
/// the same account ID written the other way round 1..3 bytes on (`00 00 05 05 00 00`
/// is both). The other reading wins when it is in the packet's byte order (`order`), or,
/// with no whole SteamID to tell, when it starts 4-aligned and this one doesn't.
fn read_across(
    data: &[u8],
    acc: &[([u8; 4], [u8; 4])],
    i: usize,
    le: bool,
    order: Option<bool>,
) -> bool {
    let other = (i + 1..i + 4).find(|&j| {
        acc.iter().enumerate().any(|(k, (a, _))| {
            (k % 2 == 0) != le && data.get(j..).is_some_and(|d| d.starts_with(a))
        })
    });
    match (other, order) {
        (None, _) => false,
        (Some(_), Some(o)) => o != le,
        (Some(j), None) => !i.is_multiple_of(4) && j.is_multiple_of(4),
    }
}

/// Swaps SteamIDs in place, all at once (a swapped value isn't swapped again): as
/// 8 bytes either way round, and as decimal text (UTF-8 or UTF-16LE) not inside a
/// longer number; with `accounts` (binary payloads, not text) their account IDs too, as
/// 4 bytes either way round. Games with their own stream code often write big-endian.
pub fn rewrite(data: &mut [u8], swaps: &[(u64, u64)], accounts: bool) -> Swapped {
    let mut n = Swapped::default();
    if swaps.is_empty() {
        return n;
    }
    let bin: Vec<([u8; 8], [u8; 8])> = swaps
        .iter()
        .flat_map(|(a, b)| {
            [
                (a.to_le_bytes(), b.to_le_bytes()),
                (a.to_be_bytes(), b.to_be_bytes()),
            ]
        })
        .collect();
    let acc = if accounts {
        account_swaps(swaps)
    } else {
        Vec::new()
    };
    let txt: Vec<(Vec<u8>, Vec<u8>)> = swaps
        .iter()
        .map(|(a, b)| (a.to_string().into_bytes(), b.to_string().into_bytes()))
        .filter(|(a, b)| a.len() == b.len())
        .collect();
    let wide: Vec<(Vec<u8>, Vec<u8>)> = txt
        .iter()
        .map(|(a, b)| {
            (
                a.iter().flat_map(|&c| [c, 0]).collect(),
                b.iter().flat_map(|&c| [c, 0]).collect(),
            )
        })
        .collect();
    let order = byte_order(data, &bin);
    let mut i = 0;
    'at: while i < data.len() {
        let Some(rest) = data.get_mut(i..) else {
            break;
        };
        for (a, b) in &bin {
            if rest.starts_with(a)
                && let Some(dst) = rest.get_mut(..8)
            {
                dst.copy_from_slice(b);
                i += 8;
                n.ids += 1;
                continue 'at;
            }
        }
        if !(i >= 2 && utf16_digit(data, i - 2)) {
            for (a, b) in &wide {
                let end = i + a.len();
                if data.get(i..).is_some_and(|rest| rest.starts_with(a))
                    && !utf16_digit(data, end)
                    && let Some(dst) = data.get_mut(i..end)
                {
                    dst.copy_from_slice(b);
                    i = end;
                    n.ids += 1;
                    continue 'at;
                }
            }
        }
        for (k, (a, b)) in acc.iter().enumerate() {
            let le = k % 2 == 0;
            if order.is_some_and(|o| o != le) {
                continue;
            }
            if data.get(i..).is_some_and(|rest| rest.starts_with(a)) {
                if read_across(data, &acc, i, le, order) {
                    continue;
                }
                if let Some(dst) = data.get_mut(i..i + 4) {
                    dst.copy_from_slice(b);
                }
                i += 4;
                n.accounts += 1;
                continue 'at;
            }
        }
        if i == 0 || !data.get(i - 1).is_some_and(u8::is_ascii_digit) {
            for (a, b) in &txt {
                let end = i + a.len();
                if data.get(i..).is_some_and(|rest| rest.starts_with(a))
                    && data.get(end).is_none_or(|c| !c.is_ascii_digit())
                    && let Some(dst) = data.get_mut(i..end)
                {
                    dst.copy_from_slice(b);
                    i = end;
                    n.ids += 1;
                    continue 'at;
                }
            }
        }
        i += 1;
    }
    n
}

/// Where any of `ids` turns up in `data`, in every encoding we know of, for the
/// `PEERPARTY_STEAM_DUMP` diagnostic: `"<id> <encoding>@<offset>"`.
pub fn find_ids(data: &[u8], ids: &[u64]) -> Vec<String> {
    let mut out = Vec::new();
    let mut look = |what: &str, pat: &[u8]| {
        if pat.is_empty() || pat.len() > data.len() {
            return;
        }
        for i in 0..=data.len() - pat.len() {
            if data.get(i..).is_some_and(|rest| rest.starts_with(pat)) {
                out.push(format!("{what}@{i}"));
            }
        }
    };
    for &id in ids.iter().filter(|&&id| id != 0) {
        let acc = id as u32;
        look(&format!("{id} u64le"), &id.to_le_bytes());
        look(&format!("{id} u64be"), &id.to_be_bytes());
        look(&format!("{id} dec"), id.to_string().as_bytes());
        look(&format!("{id} dec16"), &utf16(&id.to_string()));
        look(&format!("{id} hex"), format!("{id:016x}").as_bytes());
        look(&format!("{id} HEX"), format!("{id:016X}").as_bytes());
        look(&format!("{id} acc u32le"), &acc.to_le_bytes());
        look(&format!("{id} acc u32be"), &acc.to_be_bytes());
        if acc >= 1000 {
            look(&format!("{id} acc dec"), acc.to_string().as_bytes());
            look(&format!("{id} acc dec16"), &utf16(&acc.to_string()));
        }
        if (0x100..=0xffff).contains(&acc) {
            look(&format!("{id} acc u16le"), &(acc as u16).to_le_bytes());
            look(&format!("{id} acc u16be"), &(acc as u16).to_be_bytes());
        }
        let mut v = Vec::new();
        let mut x = id;
        loop {
            let b = (x & 0x7f) as u8;
            x >>= 7;
            if x == 0 {
                v.push(b);
                break;
            }
            v.push(b | 0x80);
        }
        look(&format!("{id} varint"), &v);
    }
    out
}

/// The first `max` bytes of `data` as hex.
pub fn hex_head(data: &[u8], max: usize) -> String {
    const HEX_LOWER: &[u8; 16] = b"0123456789abcdef";
    let take = data.len().min(max);
    let truncated = data.len() > max;
    let cap = take
        .saturating_mul(3)
        .saturating_add(if truncated { 3 } else { 0 });
    let mut s = String::with_capacity(cap);
    for (i, &b) in data.get(..take).unwrap_or(data).iter().enumerate() {
        if i > 0 {
            s.push(' ');
        }
        if let Some(&hi) = HEX_LOWER.get((b >> 4) as usize) {
            s.push(hi as char);
        }
        if let Some(&lo) = HEX_LOWER.get((b & 0x0f) as usize) {
            s.push(lo as char);
        }
    }
    if truncated {
        s.push_str(" ..");
    }
    s
}

fn parse(kv: &[(String, String)], key: &str) -> Option<u64> {
    kv.iter()
        .find(|(k, _)| k == key)
        .and_then(|(_, v)| v.parse().ok())
}

/// One copy's SteamID book: what each LAN player is shown as, and whether we go by our
/// LAN SteamID on the network.
#[derive(Default)]
pub struct Book {
    /// Our game's SteamID (0 until known).
    pub mine: u64,
    /// Our LAN SteamID.
    pub alias: u64,
    /// Another player uses our SteamID: we go by `alias` on the network (sticky).
    pub clashed: bool,
    seen: HashMap<PeerId, Seen>,
    aliased: HashSet<PeerId>,
    by_id: HashMap<u64, PeerId>,
    last: Option<Instant>,
    pub dirty: bool,
}

/// What a `refresh` changed that the caller acts on.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Changes {
    /// We clashed just now: republish presence.
    pub clashed_now: bool,
}

impl Book {
    /// Every SteamID in play here (ours, our network one, and each player's shown,
    /// game and network ones), for the dump diagnostic.
    pub fn all_ids(&self) -> Vec<u64> {
        let mut v = vec![self.mine, self.alias];
        for s in self.seen.values() {
            v.extend([s.shown, s.game, s.net]);
        }
        v.retain(|&x| x != 0);
        v.sort_unstable();
        v.dedup();
        v
    }

    /// The SteamID we go by on the network.
    pub fn net_id(&self) -> u64 {
        if self.clashed && self.alias != 0 {
            self.alias
        } else {
            self.mine
        }
    }

    /// Presence keys to publish (none until our SteamID is known).
    pub fn presence(&self) -> Vec<(String, String)> {
        if self.mine == 0 {
            return Vec::new();
        }
        vec![
            (KEY_STEAM_ID.into(), self.net_id().to_string()),
            (KEY_STEAM_GAME.into(), self.mine.to_string()),
        ]
    }

    pub fn stale(&self) -> bool {
        self.dirty || self.last.is_none_or(|t| t.elapsed() >= REFRESH)
    }

    /// Returns `true` if any peer or local clash requires payload SteamID rewriting.
    /// When `false`, both `swaps_in` and `swaps_out` are guaranteed empty for every peer.
    pub fn needs_payload_swap(&self) -> bool {
        self.clashed
            || !self.aliased.is_empty()
            || self
                .seen
                .values()
                .any(|s| s.shown != s.net || s.game != s.shown || !s.aware)
    }

    /// Works the view out again from what the LAN players told us.
    pub fn refresh(&mut self, lan: &Lan) -> Changes {
        self.alias = lan_steam_id(lan.me());
        let told: Vec<Told> = lan
            .peer_ids()
            .into_iter()
            .map(|peer| {
                let kv = lan.presence(peer);
                Told {
                    peer,
                    net: parse(&kv, KEY_STEAM_ID),
                    game: parse(&kv, KEY_STEAM_GAME),
                }
            })
            .collect();
        let (seen, clash, newly) = work_out(self.mine, lan.me(), &told, &self.aliased);
        for p in newly {
            let Some(s) = seen.get(&p) else {
                continue;
            };
            let name = lan.peer_name(p).unwrap_or_default();
            let who = if self.mine != 0 && s.net == self.mine {
                "we".to_string()
            } else {
                "another player".to_string()
            };
            log!(
                "steam-lan SteamID clash: {name} goes by SteamID {}, which {who} also use (one account on both PCs?); this game sees them as {} from now on",
                s.net,
                s.shown
            );
            self.aliased.insert(p);
        }
        for (p, s) in &seen {
            if self.by_id.get(&s.shown) != Some(p) {
                self.by_id.retain(|k, v| v != p || *k == s.shown);
                self.by_id.insert(s.shown, *p);
            }
        }
        self.seen = seen;
        self.last = Some(Instant::now());
        self.dirty = false;
        let mut out = Changes::default();
        if clash && self.mine != 0 && !self.clashed && self.mine != self.alias {
            self.clashed = true;
            out.clashed_now = true;
            log!(
                "steam-lan SteamID clash: another player's game also uses our SteamID {} (one account on both PCs?). On the network we go by {} from now on; this game still sees {}, so its saves stay where they are",
                self.mine,
                self.alias,
                self.mine
            );
        }
        out
    }

    pub fn seen(&self, peer: PeerId) -> Option<Seen> {
        self.seen.get(&peer).copied()
    }

    /// The SteamID our game is given for `peer`, if we know them.
    pub fn shown(&self, peer: PeerId) -> Option<u64> {
        self.seen(peer).map(|s| s.shown)
    }

    /// Remembers a SteamID handed out for a player we have no presence for.
    pub fn note(&mut self, id: u64, peer: PeerId) {
        self.by_id.insert(id, peer);
    }

    /// The LAN player (not us) our game knows as `id`.
    pub fn peer(&self, id: u64) -> Option<PeerId> {
        self.by_id.get(&id).copied()
    }

    /// Every SteamID our game has known `peer` as (from `by_id` and current `seen`).
    pub fn known_ids(&self, peer: PeerId) -> Vec<u64> {
        let mut out: Vec<u64> = self
            .by_id
            .iter()
            .filter_map(|(id, p)| (*p == peer).then_some(*id))
            .collect();
        if let Some(id) = self.shown(peer)
            && !out.contains(&id)
        {
            out.push(id);
        }
        out
    }

    fn others(&self, but: PeerId) -> Vec<Seen> {
        self.seen
            .iter()
            .filter(|(p, _)| **p != but)
            .map(|(_, s)| *s)
            .collect()
    }

    pub fn swaps_in(&self, from: PeerId) -> Vec<(u64, u64)> {
        swaps_in(
            self.seen(from),
            &self.others(from),
            self.mine,
            self.net_id(),
        )
    }

    pub fn swaps_out(&self, to: PeerId) -> Vec<(u64, u64)> {
        swaps_out(self.seen(to), &self.others(to), self.mine, self.net_id())
    }
}

/// `data` from `from`, with SteamIDs (and with `accounts`, account IDs) as our game
/// knows them.
pub fn swapped_in(book: &Book, from: PeerId, data: &mut [u8], accounts: bool) -> Swapped {
    rewrite(data, &book.swaps_in(from), accounts)
}

/// `data` for `to`, with SteamIDs (and with `accounts`, account IDs) as they know them.
pub fn swapped_out<'a>(book: &Book, to: PeerId, data: &'a [u8], accounts: bool) -> Cow<'a, [u8]> {
    let swaps = book.swaps_out(to);
    if swaps.is_empty() {
        return Cow::Borrowed(data);
    }
    let mut v = data.to_vec();
    rewrite(&mut v, &swaps, accounts);
    Cow::Owned(v)
}

#[cfg(test)]
mod tests;
