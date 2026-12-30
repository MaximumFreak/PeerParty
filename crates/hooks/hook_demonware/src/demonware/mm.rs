//! Demonware matchmaking sessions (bdMatchMaking, service 21), shared between the
//! copies of the game on the LAN through PeerParty's presence.
//!
//! A session's info is bdMatchMakingInfo followed by the game's own fields. The client
//! sends it (to create or update a session) as the host's address (a blob), two u32s,
//! then the game's fields; it reads it back (find results) as the address, the session
//! id (an 8-byte blob), three u32s (the two sent and the player count), then the same
//! game fields. So a session is kept as those three parts and an id.
//!
//! Tasks: 1 create (answers the new id), 2 and 12 update (the id first), 3 delete (the
//! id), 5 find (a query; every LAN session of this title is an answer), 14 find the
//! sessions of some players (u64 ids; a session whose game fields hold one of them is
//! an answer, all of them if none does, since on a LAN the one being joined is there).

use peerparty_base::sync::traced::Mutex;
use std::collections::BTreeMap;

use crate::log;

pub use super::wire::{BLOB, Reader, STRING, blob};
use super::wire::{hex, lock_sdk, typed};

/// A session: its id and info (see the module comment).
#[derive(Clone, Debug, PartialEq)]
pub struct Session {
    /// 8-byte Demonware session identifier.
    pub id: [u8; 8],
    /// The host's address, as the blob's bytes.
    pub addr: Vec<u8>,
    /// The two u32s after the address, typed as sent (10 bytes).
    pub head: Vec<u8>,
    /// The game's own fields, typed as sent.
    pub game: Vec<u8>,
}

impl Session {
    /// The info a client sent (address, two u32s, the game's fields).
    pub fn from_info(id: [u8; 8], info: &[u8]) -> Option<Session> {
        let mut r = Reader::new(info);
        let addr = r.blob()?.to_vec();
        let start = r.at;
        r.u32()?;
        r.u32()?;
        let head = info.get(start..r.at)?.to_vec();
        Some(Session {
            id,
            addr,
            head,
            game: r.rest().to_vec(),
        })
    }

    /// The find result: address, id, the two u32s, the player count, the game's fields.
    pub fn result(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(
            self.addr.len() + self.id.len() + self.head.len() + self.game.len() + 32,
        );
        blob(&mut out, &self.addr);
        blob(&mut out, &self.id);
        out.extend_from_slice(&self.head);
        typed::u32(&mut out, 1);
        out.extend_from_slice(&self.game);
        out
    }

    /// Every typed u64 in the game's fields (the players' ids, for task 14).
    pub fn ids(&self) -> Vec<u64> {
        let g = &self.game;
        (0..g.len().saturating_sub(8))
            .filter(|&i| g.get(i) == Some(&typed::UINT64))
            .filter_map(|i| g.get(i + 1..i + 9)?.try_into().ok().map(u64::from_le_bytes))
            .collect()
    }

    /// As text for LAN presence.
    pub fn encode(&self) -> String {
        format!(
            "{}.{}.{}.{}",
            hex(&self.id),
            hex(&self.addr),
            hex(&self.head),
            hex(&self.game)
        )
    }

    /// Decodes a dot-separated hex session descriptor string.
    pub fn decode(text: &str) -> Option<Session> {
        let mut parts = text.split('.');
        let mut next = || crate::util::encoding::unhex(parts.next()?);
        let id = next()?.try_into().ok()?;
        let addr = next()?;
        let head = next()?;
        let game = next()?;
        if parts.next().is_some()
            || head.len() != 10
            || addr.len() > MAX_ADDR_LEN
            || game.len() > MAX_GAME_LEN
        {
            return None;
        }
        Some(Session {
            id,
            addr,
            head,
            game,
        })
    }
}

/// Maximum sessions tracked per instance.
const MAX_SESSIONS: usize = 64;
/// Maximum byte lengths for session descriptor fields.
const MAX_ADDR_LEN: usize = 128;
const MAX_GAME_LEN: usize = 512;

/// Per-instance matchmaking session registry.
pub(crate) struct MmState {
    /// This copy's sessions, by id.
    mine: Mutex<BTreeMap<[u8; 8], Session>>,
}

impl MmState {
    pub(crate) fn new() -> Self {
        Self {
            mine: Mutex::new("demonware.mm.mine", BTreeMap::new()),
        }
    }

    fn key_prefix(title: u32) -> String {
        format!("demonware:{title}:session:")
    }

    /// Shares this copy's sessions (once PeerParty's LAN is up; it always is by the time a
    /// game signs in to Demonware, and this never starts it).
    fn publish(&self, title: u32) {
        if crate::net::lan_if_started().is_none() {
            return;
        }
        let prefix = Self::key_prefix(title);
        let kv: Vec<(String, String)> = lock_sdk(&self.mine, "demonware.mm.mine")
            .values()
            .map(|s| (format!("{prefix}{}", hex(&s.id)), s.encode()))
            .collect();
        crate::net::set_presence("demonware", kv);
    }

    /// Every session of this title on the LAN, this copy's first.
    fn all_sessions(&self, title: u32) -> Vec<Session> {
        let mut out: Vec<Session> = lock_sdk(&self.mine, "demonware.mm.mine")
            .values()
            .cloned()
            .collect();
        let Some(lan) = crate::net::lan_if_started() else {
            return out;
        };
        let prefix = Self::key_prefix(title);
        for v in lan.presence_values_with_prefix(&prefix) {
            if let Some(s) = Session::decode(&v).filter(|s| !out.iter().any(|o| o.id == s.id)) {
                out.push(s);
            }
        }
        out
    }

    pub(crate) fn together(&self, active: bool, title: u32, a: u64, b: u64) -> bool {
        if !active || a == 0 || b == 0 || a == b {
            return false;
        }
        let in_session = |s: &Session| {
            let ids = s.ids();
            ids.contains(&a) && ids.contains(&b)
        };
        if lock_sdk(&self.mine, "demonware.mm.mine")
            .values()
            .any(in_session)
        {
            return true;
        }
        let Some(lan) = crate::net::lan_if_started() else {
            return false;
        };
        let prefix = Self::key_prefix(title);
        lan.any_presence_with_prefix(&prefix, |v| {
            Session::decode(v).is_some_and(|s| in_session(&s))
        })
    }

    pub(crate) fn answer(&self, task: u8, args: &[u8], title: u32) -> Option<Vec<Vec<u8>>> {
        let mut r = Reader::new(args);
        match task {
            // createSession(info) -> the session's id.
            1 => {
                let id = new_id();
                let Some(s) = Session::from_info(id, args) else {
                    log!(
                        "demonware mm: a session this can't read: {}",
                        hex(args.get(..args.len().min(96)).unwrap_or_default())
                    );
                    return Some(Vec::new());
                };
                if s.addr.len() > MAX_ADDR_LEN || s.head.len() != 10 || s.game.len() > MAX_GAME_LEN
                {
                    log!(
                        "demonware mm: session {} rejected (field too large)",
                        hex(&id)
                    );
                    return Some(Vec::new());
                }
                log!(
                    "demonware mm: session {} created (host address {}, players {:x?})",
                    hex(&id),
                    hex(&s.addr),
                    s.ids()
                );
                {
                    let mut mine = lock_sdk(&self.mine, "demonware.mm.mine");
                    if mine.len() >= MAX_SESSIONS
                        && let Some(oldest) = mine.keys().next().copied()
                    {
                        mine.remove(&oldest);
                    }
                    mine.insert(id, s);
                }
                self.publish(title);
                let mut out = Vec::new();
                blob(&mut out, &id);
                Some(vec![out])
            }
            // updateSession(id, ...): the info after the id (and a u32 for task 12).
            2 | 12 => {
                let id: [u8; 8] = r.blob()?.try_into().ok()?;
                if task == 12 {
                    r.u32()?;
                }
                let mut mine = lock_sdk(&self.mine, "demonware.mm.mine");
                if let std::collections::btree_map::Entry::Occupied(mut e) = mine.entry(id)
                    && let Some(s) = Session::from_info(id, r.rest())
                    && s.addr.len() <= MAX_ADDR_LEN
                    && s.head.len() == 10
                    && s.game.len() <= MAX_GAME_LEN
                {
                    e.insert(s);
                    drop(mine);
                    self.publish(title);
                }
                Some(Vec::new())
            }
            // deleteSession(id).
            3 => {
                let id: [u8; 8] = r.blob()?.try_into().ok()?;
                if lock_sdk(&self.mine, "demonware.mm.mine")
                    .remove(&id)
                    .is_some()
                {
                    log!("demonware mm: session {} deleted", hex(&id));
                    self.publish(title);
                }
                Some(Vec::new())
            }
            // findSessions(query): every session of this title.
            5 => {
                let found = self.all_sessions(title);
                crate::log_throttled!(3, |n| log!(
                    "demonware mm: find sessions: {} on the LAN n={n}",
                    found.len()
                ));
                Some(found.iter().map(Session::result).collect())
            }
            // The sessions of some players (an array of u64 ids).
            14 => {
                let mut wanted = Vec::new();
                while let Some(v) = r.u64() {
                    wanted.push(v);
                }
                let all = self.all_sessions(title);
                let theirs: Vec<&Session> = all
                    .iter()
                    .filter(|s| s.ids().iter().any(|i| wanted.contains(i)))
                    .collect();
                let theirs_len = theirs.len();
                let found: Vec<&Session> = if theirs.is_empty() {
                    all.iter().collect()
                } else {
                    theirs
                };
                log!(
                    "demonware mm: sessions of players {wanted:x?}: {} of theirs, answering {} of {} on the LAN",
                    theirs_len,
                    found.len(),
                    all.len()
                );
                Some(found.iter().map(|s| s.result()).collect())
            }
            _ => None,
        }
    }
}

/// Whether players `a` and `b` (SteamIDs) are in one Demonware session on the LAN. A
/// game that keeps its players together there, its Steam lobby only for invites, has
/// them in different Steam lobbies (it makes a fresh one each time a player joins):
/// this is how the overlay knows they're together all the same.
pub fn together(a: u64, b: u64) -> bool {
    super::state()
        .mm
        .together(super::active(), super::auth::title(), a, b)
}

/// A new session id.
fn new_id() -> [u8; 8] {
    let mut id = [0u8; 8];
    let rand = crate::util::crypto::random_bytes(8);
    let n = rand.len().min(id.len());
    if let (Some(dst), Some(src)) = (id.get_mut(..n), rand.get(..n)) {
        dst.copy_from_slice(src);
    }
    id
}

/// Answers a bdMatchMaking task: Some(results) when it's handled here.
pub fn answer(task: u8, args: &[u8]) -> Option<Vec<Vec<u8>>> {
    super::state().mm.answer(task, args, super::auth::title())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The info the game sent for its session (2026-11-20), cut after two player ids.
    fn info() -> Vec<u8> {
        let mut i = Vec::new();
        blob(&mut i, &[0xc0, 0xa8, 1, 0x45, 2, 0x0c]);
        typed::u32(&mut i, 0x0f);
        typed::u32(&mut i, 8);
        typed::u32(&mut i, 0x9ed97874);
        blob(&mut i, &[5; 16]);
        blob(&mut i, &[6; 8]);
        i.extend_from_slice(b"\x10Player\0");
        typed::u64(&mut i, 0x1234_5678_9abc_def0);
        typed::u64(&mut i, 0);
        i
    }

    #[test]
    fn a_session_reads_back_with_its_id_and_player_count() {
        let s = Session::from_info([9; 8], &info()).unwrap();
        assert_eq!(s.addr, vec![0xc0, 0xa8, 1, 0x45, 2, 0x0c]);
        assert_eq!(s.ids(), vec![0x1234_5678_9abc_def0, 0]);
        let res = s.result();
        let mut r = Reader::new(&res);
        assert_eq!(r.blob().unwrap(), &s.addr[..]);
        assert_eq!(r.blob().unwrap(), &[9; 8]);
        assert_eq!(r.u32(), Some(0x0f));
        assert_eq!(r.u32(), Some(8));
        assert_eq!(r.u32(), Some(1));
        assert_eq!(r.u32(), Some(0x9ed97874));
        assert_eq!(r.blob().unwrap(), &[5; 16]);
        assert_eq!(r.blob().unwrap(), &[6; 8]);
        assert_eq!(r.string().unwrap(), b"Player");
        assert_eq!(r.u64(), Some(0x1234_5678_9abc_def0));
        assert_eq!(Session::decode(&s.encode()), Some(s.clone()));
        assert_eq!(Session::decode(&format!("{}.aa", s.encode())), None);
        assert_eq!(Session::decode("0909090909090909.0102.0102.03"), None);
    }

    #[test]
    fn players_in_one_session_are_together() {
        let mm = MmState::new();
        let mut i = Vec::new();
        blob(&mut i, &[1, 2, 3, 4, 5, 6]);
        typed::u32(&mut i, 0x0f);
        typed::u32(&mut i, 8);
        typed::u64(&mut i, 0x0110_0001_0000_0a01);
        typed::u64(&mut i, 0x0110_0001_0000_0a02);
        typed::u64(&mut i, 0);
        let s = Session::from_info([0xa0; 8], &i).unwrap();
        crate::demonware::lock_sdk(&mm.mine, "demonware.mm.mine").insert(s.id, s);
        assert!(mm.together(true, 0, 0x0110_0001_0000_0a01, 0x0110_0001_0000_0a02));
        assert!(!mm.together(true, 0, 0x0110_0001_0000_0a01, 0x0110_0001_0000_0a03));
        assert!(!mm.together(true, 0, 0x0110_0001_0000_0a01, 0x0110_0001_0000_0a01));
        assert!(!mm.together(false, 0, 0x0110_0001_0000_0a01, 0x0110_0001_0000_0a02));
    }

    #[test]
    fn sessions_are_created_found_by_player_and_deleted() {
        let mm = MmState::new();
        let created = mm.answer(1, &info(), 0).unwrap();
        let mut r = Reader::new(&created[0]);
        let id: [u8; 8] = r.blob().unwrap().try_into().unwrap();
        let mut ask = Vec::new();
        typed::u64(&mut ask, 0x1234_5678_9abc_def0);
        let found = mm.answer(14, &ask, 0).unwrap();
        assert!(found.iter().any(|f| f.windows(8).any(|w| w == id)));
        let mut del = Vec::new();
        blob(&mut del, &id);
        mm.answer(3, &del, 0).unwrap();
        assert!(!crate::demonware::lock_sdk(&mm.mine, "demonware.mm.mine").contains_key(&id));
    }

    #[test]
    fn unhex_decodes_valid_hex_and_rejects_invalid_inputs() {
        use crate::util::encoding::unhex;
        let hex64 = "000102030405060708090a0B0c0D0e0F101112131415161718191a1B1c1D1e1F";
        let expected: Vec<u8> = (0u8..32).collect();
        assert_eq!(unhex(hex64), Some(expected));
        assert_eq!(unhex(""), Some(Vec::new()));
        assert_eq!(unhex("abc"), None);
        assert_eq!(unhex("+f"), None);
        assert_eq!(unhex("zz"), None);
        assert_eq!(unhex("é"), None);
    }
}
