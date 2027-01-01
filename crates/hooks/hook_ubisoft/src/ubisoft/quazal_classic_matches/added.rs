//! What the servers tell a player whom a host added to its match. A game given a place in one
//! does not ask to join it: it waits for this, and gives up after 15 seconds without.

use super::*;

/// Notification, and its one method.
const PROTO_NOTIFICATION_CLASSIC: u16 = 0x0E;
const PROCESS_EVENT: u32 = 1;
/// The event: of a match (7), a player added (3).
const PLAYER_ADDED: u32 = 7003;

/// How often the other players' matches are looked at.
const LOOK_EVERY: Duration = Duration::from_millis(100);
/// When each is told, from when it is first seen: a game that hears it before it knows the
/// match drops it, so it is said again.
const TELL_AT: [Duration; 3] = [
    Duration::ZERO,
    Duration::from_millis(400),
    Duration::from_millis(1500),
];

/// A match this player was added to: its host, since when, and how often the game was told.
struct Added {
    host: u32,
    since: Instant,
    told: usize,
}

#[derive(Default)]
struct Telling {
    looked: Option<Instant>,
    added: BTreeMap<u32, Added>,
}

static TELLING: Mutex<Option<Telling>> = Mutex::new("ubisoft.matches.added", None);

impl Telling {
    /// The matches this player is in now, by number, each with its host. One it left is told
    /// again if it is added anew.
    fn see(&mut self, now: Instant, there: &BTreeMap<u32, u32>) {
        self.added.retain(|id, _| there.contains_key(id));
        for (&id, &host) in there {
            self.added.entry(id).or_insert(Added {
                host,
                since: now,
                told: 0,
            });
        }
    }

    /// The next match to tell the game of, and its host.
    fn due(&mut self, now: Instant) -> Option<(u32, u32)> {
        let (id, a) = self.added.iter_mut().find(|(_, a)| {
            let at = TELL_AT.get(a.told);
            at.is_some_and(|at| now.saturating_duration_since(a.since) >= *at)
        })?;
        a.told += 1;
        Some((*id, a.host))
    }
}

/// The player signs in anew.
pub(super) fn forget() {
    *TELLING.lock() = None;
}

/// The next notification for the game, as a request of the server's.
pub(in super::super) fn next_request(call_id: u32) -> Option<Vec<u8>> {
    let now = Instant::now();
    let me = local_pid();
    let (id, host) = {
        let mut guard = TELLING.lock();
        let t = guard.get_or_insert_default();
        let look = t
            .looked
            .is_none_or(|at| now.saturating_duration_since(at) >= LOOK_EVERY);
        if !look {
            t.due(now)?
        } else {
            t.looked = Some(now);
            drop(guard);
            // Looked up without the lock: it asks the LAN.
            let there: BTreeMap<u32, u32> = others()
                .into_iter()
                .filter(|m| m.players.contains(&me))
                .map(|m| (m.id, m.host))
                .collect();
            let mut guard = TELLING.lock();
            let t = guard.get_or_insert_default();
            t.see(now, &there);
            t.due(now)?
        }
    };
    crate::log!("ubisoft: the game is told this player is in match {id}");
    Some(event(call_id, host, me, id))
}

fn event(call_id: u32, host: u32, player: u32, id: u32) -> Vec<u8> {
    let mut w = DdlWriter::new();
    w.write_u32(host); // who caused it
    w.write_u32(PLAYER_ADDED);
    w.write_u32(player);
    w.write_u32(id);
    w.write_string("");
    w.write_u32(0);
    let params = w.into_bytes();
    rmc::encode_rmc_request(PROTO_NOTIFICATION_CLASSIC, call_id, PROCESS_EVENT, &params)
}

#[cfg(test)]
#[path = "added_tests.rs"]
mod tests;
