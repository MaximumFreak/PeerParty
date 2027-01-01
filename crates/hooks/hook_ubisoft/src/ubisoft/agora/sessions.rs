//! Matches. The game describes one as its host's address, an id and a key (both ours to
//! give), then the slots and its own settings; what another game searching gets is the same,
//! so the rest is kept as it came and never looked into.
//!
//! This copy's public ones are shared through PeerParty's presence, without the host's
//! addresses: each reader puts the address it reaches that player at. Presence goes to every
//! player, strangers of a public session too, so a private match, whose key lets one in, is
//! kept out of it: only the players its host invites get it, with the invite (`invited.rs`).

use std::collections::BTreeMap;

use peerparty_core::sync::traced::Mutex;

use super::super::shared_matches;
use super::bits::Value;
use super::{hex, random};

const SOURCE: &str = "ubisoft-agora";
const KEY: &str = "ubisoft-agora:session:";
/// A host's address: three on its network and its public one, each an IPv4 address and a
/// port, then the kind of its NAT.
pub(super) const ADDRESS_LEN: usize = 25;
/// The most the game asks for is a few dozen.
const MAX_FOUND: usize = 50;
/// Maximum number of locally owned sessions kept in `MINE`.
const MAX_MINE: usize = 64;

/// Where these are in what follows a session's key: the first of its four numbers of places,
/// and the second of its settings.
const FREE_PLACES: usize = 0;
const PUBLIC: usize = 5;

type Id = [u8; 8];

#[derive(Clone, Debug, PartialEq, Eq)]
struct Session {
    address: [u8; ADDRESS_LEN],
    id: Id,
    key: [u8; 16],
    rest: Vec<Value>,
}

static MINE: Mutex<BTreeMap<Id, Session>> = Mutex::new("ubisoft.agora.sessions", BTreeMap::new());

impl Session {
    /// The session the game describes; its id and key are its own only once it has them.
    fn read(args: &[Value]) -> Option<Self> {
        let [address, id, key, rest @ ..] = args else {
            return None;
        };
        Some(Self {
            address: address.blob()?.try_into().ok()?,
            id: id.blob()?.try_into().ok()?,
            key: key.blob()?.try_into().ok()?,
            rest: rest.to_vec(),
        })
    }

    fn result(&self) -> Vec<Value> {
        let mut out = vec![
            Value::Blob(self.address.to_vec()),
            Value::Blob(self.id.to_vec()),
            Value::Blob(self.key.to_vec()),
        ];
        out.extend(self.rest.iter().cloned());
        out
    }

    fn setting(&self, at: usize) -> Option<u64> {
        self.rest.get(at).and_then(Value::number)
    }

    /// Not a private one, which is for those invited.
    fn is_public(&self) -> bool {
        self.setting(PUBLIC) != Some(0)
    }

    /// Whether a search may find it: public, with a place left.
    fn is_found(&self) -> bool {
        self.is_public() && self.setting(FREE_PLACES) != Some(0)
    }

    /// Puts `ip` in place of each of the host's addresses, whose ports stay.
    fn at(mut self, ip: [u8; 4]) -> Self {
        for one in self.address.as_chunks_mut::<6>().0 {
            // One left out stays so.
            if *one != [0; 6] {
                one[..4].copy_from_slice(&ip);
            }
        }
        self
    }

    /// As shared: the addresses hidden, their ports kept.
    fn encode(&self) -> String {
        let mut address = self.address;
        for one in address.as_chunks_mut::<6>().0 {
            if *one != [0; 6]
                && let Some(ip) = one.get_mut(..4)
            {
                ip.copy_from_slice(&[0; 4]);
            }
        }
        let mut shown = Vec::with_capacity(3 + self.rest.len());
        shown.push(Value::Blob(address.to_vec()).encode());
        shown.push(Value::Blob(self.id.to_vec()).encode());
        shown.push(Value::Blob(self.key.to_vec()).encode());
        for v in &self.rest {
            shown.push(v.encode());
        }
        shown.join(" ")
    }

    fn decode(text: &str) -> Option<Self> {
        let values: Option<Vec<Value>> = text.split(' ').map(Value::decode).collect();
        Self::read(&values?)
    }
}

fn publish() {
    shared_matches::publish(SOURCE, || {
        MINE.lock()
            .values()
            .filter(|s| s.is_public())
            .map(|s| (format!("{KEY}{}", hex(&s.id)), s.encode()))
            .collect()
    });
}

/// The id and key of a new session.
pub(super) fn create(args: &[Value]) -> Option<Vec<Value>> {
    let mut s = Session::read(args)?;
    (s.id, s.key) = (random(), random());
    let given = vec![Value::Blob(s.id.to_vec()), Value::Blob(s.key.to_vec())];
    {
        let mut mine = MINE.lock();
        if mine.len() >= MAX_MINE && !mine.contains_key(&s.id) {
            crate::log!("ubisoft agora: match cap ({MAX_MINE}) reached, rejecting create");
            return None;
        }
        crate::log!("ubisoft agora: match {} opened", hex(&s.id));
        mine.insert(s.id, s);
    }
    publish();
    Some(given)
}

pub(super) fn update(args: &[Value]) -> bool {
    let Some(new) = Session::read(args) else {
        return false;
    };
    let known = match MINE.lock().get_mut(&new.id) {
        // The key is the one given, whatever the game says.
        Some(s) => {
            *s = Session { key: s.key, ..new };
            true
        }
        None => false,
    };
    if known {
        publish();
    }
    known
}

pub(super) fn delete(args: &[Value]) {
    let id: Option<Id> = first_id(args);
    if id.is_some_and(|id| MINE.lock().remove(&id).is_some()) {
        publish();
    }
}

/// This copy left the lobby: its matches are over.
pub(super) fn forget_mine() {
    MINE.lock().clear();
    publish();
}

fn first_id(args: &[Value]) -> Option<Id> {
    args.first()?.blob()?.try_into().ok()
}

pub(super) fn by_id(args: &[Value]) -> Vec<Vec<Value>> {
    let Some(id) = first_id(args) else {
        return Vec::new();
    };
    let mine = MINE.lock().get(&id).cloned();
    let found = mine
        .or_else(|| others().into_iter().find(|s| s.id == id))
        .or_else(|| invited::by_id(id));
    found.iter().map(Session::result).collect()
}

/// The other players' matches that are open to a search. Its settings (map, mode, difficulty)
/// are not compared: with so few players any match is wanted. Never this copy's own.
pub(super) fn find(args: &[Value]) -> Vec<Vec<Value>> {
    let asked = args.get(1).and_then(Value::number);
    let most = asked.map_or(MAX_FOUND, |n| (n as usize).clamp(1, MAX_FOUND));
    let all = others();
    let found: Vec<&Session> = all.iter().filter(|s| s.is_found()).take(most).collect();
    crate::log!(
        "ubisoft agora: a search, {} of {} matches of other players",
        found.len(),
        all.len()
    );
    found.into_iter().map(Session::result).collect()
}

fn others() -> Vec<Session> {
    shared_matches::others(KEY, |_, ip, _, text| {
        Some(Session::decode(text)?.at(ip.octets()))
    })
}

pub(in crate::ubisoft) mod invited;

/// Reads another player's match as it comes from its presence (for fuzz testing).
pub(crate) fn fuzz_decode(text: &str) {
    if let Some(s) = Session::decode(text) {
        let _ = s.at([127, 0, 0, 1]).encode();
    }
}

#[cfg(test)]
mod tests;
