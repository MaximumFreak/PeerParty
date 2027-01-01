//! Matches of the first Quazal games whose Secure server keeps them (GameSession, and the
//! search one of them adds to it). A match is a kind and a number, its host's addresses, and
//! properties the game numbers for itself, which are kept as they came.
//!
//! This copy's are shared through PeerParty's presence, without the host's addresses: each
//! reader puts the address it reaches that player at. A search gets every match of its kind that
//! has what it asks about, whatever the value: with so few players any is wanted, and PeerParty
//! already chooses whom the game is shown to.

use std::collections::BTreeMap;
use std::net::Ipv4Addr;

use peerparty_core::sync::traced::Mutex;

use super::super::super::shared_matches;
use super::*;

#[path = "quazal_classic_matches/added.rs"]
pub(super) mod added;

/// GameSession.
const PROTO_MATCHES: u16 = 0x2A;
/// The search a game adds to it: the same, with the players in each match.
const PROTO_MATCHES_EX: u16 = 0x7B;

const SOURCE: &str = "ubisoft-matches";
const KEY: &str = "ubisoft-match:";
/// Bounds on one match, its own or another player's.
const MAX_URLS: usize = 8;
const MAX_URL: usize = 256;
const MAX_PROPERTIES: usize = 64;
const MAX_PLAYERS: usize = 64;
/// The most matches a copy opens at once, a party's and a game's among them.
const MAX_MINE: usize = 8;
/// The most a search gives.
const MAX_FOUND: usize = 50;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Match {
    kind: u32,
    id: u32,
    host: u32,
    urls: Vec<String>,
    properties: BTreeMap<u32, u32>,
    players: Vec<u32>,
}

#[derive(Default)]
struct Mine {
    /// The addresses the game registered, which the matches it opens are reached at.
    urls: Vec<String>,
    /// Oldest first.
    matches: Vec<Match>,
    /// The one the game gave up last. It is no longer found, but the game may still split its
    /// next one from it: it does with its party on the way to a match it was invited to.
    abandoned: Option<Match>,
}

impl Mine {
    fn find(&mut self, id: u32) -> Option<&mut Match> {
        self.matches.iter_mut().find(|m| m.id == id)
    }
}

static MINE: Mutex<Mine> = Mutex::new(
    "ubisoft.matches",
    Mine {
        urls: Vec::new(),
        matches: Vec::new(),
        abandoned: None,
    },
);

impl Match {
    /// As shared: a kind, the addresses hidden, the properties and the players.
    fn encode(&self) -> String {
        use std::fmt::Write as _;

        let mut out = String::new();
        let _ = write!(out, "{} ", self.kind);
        let mut first = true;
        for u in &self.urls {
            if let Some(url) = at(u, Ipv4Addr::UNSPECIFIED) {
                if !first {
                    out.push('|');
                }
                first = false;
                out.push_str(&url);
            }
        }
        out.push(' ');
        for (i, (k, v)) in self.properties.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            let _ = write!(out, "{k}={v}");
        }
        out.push(' ');
        for (i, p) in self.players.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            let _ = write!(out, "{p}");
        }
        out
    }

    /// Another player's match, hosted by them and reached at `ip`.
    fn decode(id: u32, host: u32, ip: Ipv4Addr, text: &str) -> Option<Self> {
        let mut fields = text.split(' ');
        let kind = fields.next()?.parse().ok()?;
        let mut urls: Vec<String> = Vec::new();
        for url in parts(fields.next()?, '|').take(MAX_URLS) {
            let Some(url) = at(url, ip) else {
                continue;
            };
            // Two addresses of the host's become one here.
            if url.len() <= MAX_URL && !urls.contains(&url) {
                urls.push(url);
            }
        }
        let properties = parts(fields.next()?, ',')
            .take(MAX_PROPERTIES)
            .map(|p| {
                let (k, v) = p.split_once('=')?;
                Some((k.parse().ok()?, v.parse().ok()?))
            })
            .collect::<Option<_>>()?;
        let players = parts(fields.next()?, ',')
            .take(MAX_PLAYERS)
            .map(|p| p.parse().ok())
            .collect::<Option<_>>()?;
        Some(Self {
            kind,
            id,
            host,
            urls,
            properties,
            players,
        })
    }

    fn write(&self, w: &mut DdlWriter) {
        w.write_u32(self.kind);
        w.write_u32(self.id);
        w.write_u32(self.host);
        write_urls(w, &self.urls);
        w.write_u32(self.properties.len() as u32);
        for (k, v) in &self.properties {
            w.write_u32(*k);
            w.write_u32(*v);
        }
    }

    fn write_players(&self, w: &mut DdlWriter) {
        w.write_u32(self.players.len() as u32);
        for &pid in &self.players {
            w.write_u32(pid);
            w.write_string(&name_of(pid));
            write_urls(w, if pid == self.host { &self.urls } else { &[] });
        }
    }
}

fn parts(text: &str, by: char) -> impl Iterator<Item = &str> {
    text.split(by).filter(|p| !p.is_empty())
}

/// `url` with `ip` as its address, however often it names one; its port and the rest stay.
/// `None` for one that names none, which nothing could be put in place of.
fn at(url: &str, ip: Ipv4Addr) -> Option<String> {
    use std::fmt::Write as _;

    let (scheme, fields) = url.split_once(":/")?;
    let mut named = false;
    let mut out = String::with_capacity(url.len() + 16);
    out.push_str(scheme);
    out.push_str(":/");
    for (i, field) in fields.split(';').enumerate() {
        if i > 0 {
            out.push(';');
        }
        match field.split_once('=') {
            Some((key, _)) if key.trim().eq_ignore_ascii_case("address") => {
                named = true;
                let _ = write!(out, "{key}={ip}");
            }
            _ => out.push_str(field),
        }
    }
    named.then_some(out)
}

fn write_urls(w: &mut DdlWriter, urls: &[String]) {
    w.write_u32(urls.len() as u32);
    for url in urls {
        w.write_string(url);
    }
}

fn name_of(pid: u32) -> String {
    if pid == local_pid() {
        return local_player_name();
    }
    crate::net::lan_if_started()
        .and_then(|lan| {
            let mut peers = lan.peers().into_iter();
            peers.find(|(p, _)| pid_from_peer(*p) == pid)
        })
        .map_or_else(String::new, |(_, name)| name)
}

fn publish() {
    shared_matches::publish(SOURCE, || {
        MINE.lock()
            .matches
            .iter()
            .map(|m| (format!("{KEY}{}", m.id), m.encode()))
            .collect()
    });
}

/// The matches of the other players.
fn others() -> Vec<Match> {
    shared_matches::others(KEY, |peer, ip, id, text| {
        Match::decode(id.parse().ok()?, pid_from_peer(peer), ip, text)
    })
}

fn by_id(id: u32) -> Option<Match> {
    let mine = MINE.lock().find(id).cloned();
    mine.or_else(|| others().into_iter().find(|m| m.id == id))
}

/// Opens a match of this copy's: its number.
fn open(kind: u32, properties: BTreeMap<u32, u32>) -> u32 {
    let mut mine = MINE.lock();
    while mine.matches.len() >= MAX_MINE {
        mine.matches.remove(0);
    }
    // Small enough to go through a menu's floats, and never 0.
    let id = loop {
        let bytes = peerparty_hook_rt::util::crypto::random_bytes(4);
        let arr: [u8; 4] = bytes.as_slice().try_into().unwrap_or([0; 4]);
        let id = u32::from_le_bytes(arr) & 0x00FF_FFFF;
        if id != 0 && mine.find(id).is_none() {
            break id;
        }
    };
    let new = Match {
        kind,
        id,
        host: local_pid(),
        urls: mine.urls.clone(),
        properties,
        players: Vec::new(),
    };
    mine.matches.push(new);
    crate::log!("ubisoft: match {id} opened, of kind {kind}");
    id
}

/// Changes a match, when it is this copy's; another player's is that player's to change.
fn change(id: u32, f: impl FnOnce(&mut Match)) {
    let known = MINE.lock().find(id).map(f).is_some();
    if known {
        publish();
    }
}

fn close(id: u32) -> Option<Match> {
    let closed = {
        let mut mine = MINE.lock();
        let at = mine.matches.iter().position(|m| m.id == id)?;
        mine.matches.remove(at)
    };
    crate::log!("ubisoft: match {id} closed");
    publish();
    Some(closed)
}

fn abandon(id: u32) {
    if let Some(m) = close(id) {
        MINE.lock().abandoned = Some(m);
    }
}

/// The abandoned match, once, if it is this one.
fn take_abandoned(id: u32) -> Option<Match> {
    MINE.lock().abandoned.take_if(|m| m.id == id)
}

/// The player signs in anew: the matches of the last time are over.
pub(super) fn forget_mine() {
    *MINE.lock() = Mine::default();
    publish();
    added::forget();
}

fn read_properties(r: &mut DdlReader<'_>) -> Option<BTreeMap<u32, u32>> {
    let n = r.read_list_len().filter(|&n| n <= MAX_PROPERTIES)?;
    (0..n)
        .map(|_| Some((r.read_u32()?, r.read_u32()?)))
        .collect()
}

fn read_players(r: &mut DdlReader<'_>) -> Option<Vec<u32>> {
    let n = r.read_list_len().filter(|&n| n <= MAX_PLAYERS)?;
    (0..n).map(|_| r.read_u32()).collect()
}

/// The addresses the game registers, those that can be shared.
fn read_urls(r: &mut DdlReader<'_>) -> Option<Vec<String>> {
    let n = r.read_list_len()?;
    let mut urls = Vec::new();
    for _ in 0..n {
        let url = r.read_string()?;
        if url.len() <= MAX_URL && urls.len() < MAX_URLS && !url.contains([' ', '|']) {
            urls.push(url);
        }
    }
    Some(urls)
}

impl Match {
    /// Whether a search about these properties can mean this match. One that has none of them is
    /// something else of the same kind, such as a party: a game that takes it for a match finds
    /// no map in it, and crashes.
    fn has_any(&self, asked: &BTreeMap<u32, u32>) -> bool {
        asked.is_empty() || asked.keys().any(|k| self.properties.contains_key(k))
    }
}

/// Other players' matches of a kind, never this copy's own.
fn search(r: &mut DdlReader<'_>) -> Option<Vec<Match>> {
    let (kind, _query, asked) = (r.read_u32()?, r.read_u32()?, read_properties(r)?);
    let all = others();
    let total = all.len();
    let found: Vec<Match> = all
        .into_iter()
        .filter(|m| m.kind == kind && m.has_any(&asked))
        .take(MAX_FOUND)
        .collect();
    crate::log!(
        "ubisoft: a search for matches of kind {kind} ({} conditions), {} of {total} of other players",
        asked.len(),
        found.len()
    );
    Some(found)
}

/// The matches some of the players asked for are in, each followed by those of them it has. A
/// host in a match has its party beside it, and both are given: the game tells them apart, and
/// a party is locked while its match is on.
fn write_with_players(w: &mut DdlWriter, all: &[Match], wanted: &[u32]) {
    let found: Vec<(&Match, Vec<u32>)> = all
        .iter()
        .map(|m| {
            let there = m.players.iter().copied().filter(|p| wanted.contains(p));
            (m, there.collect())
        })
        .filter(|(_, there): &(_, Vec<u32>)| !there.is_empty())
        .take(MAX_FOUND)
        .collect();
    w.write_u32(found.len() as u32);
    for (m, there) in found {
        m.write(w);
        w.write_u32(there.len() as u32);
        for pid in there {
            w.write_u32(pid);
        }
    }
}

/// The result of a request about matches; `None` for any other, and for one that makes no
/// sense.
pub(super) fn answer(req: &RmcRequest) -> Option<Vec<u8>> {
    let mut r = DdlReader::new(&req.params);
    let mut w = DdlWriter::new();
    if req.protocol_id == PROTO_MATCHES_EX {
        if req.method_id != 1 {
            return None;
        }
        let found = search(&mut r)?;
        w.write_u32(found.len() as u32);
        for m in &found {
            m.write(&mut w);
            m.write_players(&mut w);
        }
        return Some(w.into_bytes());
    }
    if req.protocol_id != PROTO_MATCHES {
        return None;
    }
    match req.method_id {
        // CreateSession.
        1 => {
            let kind = r.read_u32()?;
            let id = open(kind, read_properties(&mut r)?);
            publish();
            w.write_u32(kind);
            w.write_u32(id);
        }
        // SearchSessions.
        7 => {
            let found = search(&mut r)?;
            w.write_u32(found.len() as u32);
            for m in &found {
                m.write(&mut w);
            }
        }
        // RegisterURLs.
        21 => {
            let urls = read_urls(&mut r)?;
            let mut mine = MINE.lock();
            for m in &mut mine.matches {
                m.urls.clone_from(&urls);
            }
            mine.urls = urls;
            drop(mine);
            publish();
        }
        // SearchSessionsWithParticipants.
        24 => {
            let (kind, wanted) = (r.read_u32()?, read_players(&mut r)?);
            let mut found = others();
            found.retain(|m| m.kind == kind);
            write_with_players(&mut w, &found, &wanted);
        }
        // GetSessions.
        25 => {
            let n = r.read_list_len()?;
            let mut found = Vec::new();
            let mut remote: Option<Vec<Match>> = None;
            let mut seen = Vec::new();
            for _ in 0..n {
                let (_kind, id) = (r.read_u32()?, r.read_u32()?);
                if found.len() >= MAX_FOUND || seen.contains(&id) {
                    continue;
                }
                seen.push(id);
                let mine = MINE.lock().find(id).cloned();
                let found_one = mine.or_else(|| {
                    remote
                        .get_or_insert_with(others)
                        .iter()
                        .find(|m| m.id == id)
                        .cloned()
                });
                found.extend(found_one);
            }
            w.write_u32(found.len() as u32);
            for m in &found {
                m.write(&mut w);
            }
        }
        // The invitations the servers would keep: none.
        13..=16 => w.write_u32(0),
        _ => return about_one(req.method_id, &mut r),
    }
    Some(w.into_bytes())
}

/// The requests that start with one match's kind and number.
fn about_one(method: u32, r: &mut DdlReader<'_>) -> Option<Vec<u8>> {
    let mut w = DdlWriter::new();
    let (kind, id) = (r.read_u32()?, r.read_u32()?);
    match method {
        // UpdateSession.
        2 => {
            let new = read_properties(r)?;
            change(id, |m| {
                for (k, v) in new {
                    if m.properties.len() < MAX_PROPERTIES || m.properties.contains_key(&k) {
                        m.properties.insert(k, v);
                    }
                }
            });
        }
        // DeleteSession, LeaveSession: without its host a match is over.
        3 | 5 => {
            close(id);
        }
        // AbandonSession.
        23 => abandon(id),
        // MigrateSession: this player hosts it from now on, under a new number.
        4 => {
            let old = by_id(id)?;
            close(id);
            let new = open(kind, old.properties);
            publish();
            w.write_u32(kind);
            w.write_u32(new);
        }
        // SplitSession: this player goes on alone, in a match like that one, which stays the
        // others'. A game asks for it right after it abandoned its own.
        28 => {
            let old = by_id(id).or_else(|| take_abandoned(id))?;
            let new = open(kind, old.properties);
            publish();
            w.write_u32(kind);
            w.write_u32(new);
        }
        // GetSession.
        6 => by_id(id)?.write(&mut w),
        // AddParticipants: the public places, then the private ones.
        8 => {
            let mut new = read_players(r)?;
            new.extend(read_players(r)?);
            change(id, |m| {
                for pid in new {
                    if m.players.len() < MAX_PLAYERS && !m.players.contains(&pid) {
                        m.players.push(pid);
                    }
                }
            });
        }
        // RemoveParticipants.
        9 => {
            let gone = read_players(r)?;
            change(id, |m| m.players.retain(|p| !gone.contains(p)));
        }
        // GetParticipantCount.
        10 => w.write_u32(by_id(id)?.players.len() as u32),
        // GetParticipants, GetParticipantsURLs.
        11 | 26 => by_id(id)?.write_players(&mut w),
        // JoinSession: the host adds its players itself.
        22 => {
            by_id(id)?;
        }
        _ => return None,
    }
    Some(w.into_bytes())
}

/// Reads another player's match as it comes from its presence (for fuzz testing).
pub(crate) fn fuzz_decode(text: &str) {
    if let Some(m) = Match::decode(1, 1, Ipv4Addr::LOCALHOST, text) {
        m.write(&mut DdlWriter::new());
        let _ = m.encode();
    }
}

#[cfg(test)]
#[path = "quazal_classic_matches/tests.rs"]
pub(super) mod tests;
