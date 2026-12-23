//! Periodic engine tick: timeouts, link acknowledgements, retransmits, and owner checks.

use std::sync::Arc;
use std::time::Instant;

use super::{
    Event, JoinResult, Lan, MOVE_WAIT, Msg, OWNER_CHECK_WAIT, PUBLIC_PRESENCE_BURST,
    PUBLIC_PRESENCE_EVERY, Peer, PeerId, relay,
};

impl Lan {
    /// Times out searches and joins. Call it every frame, before `poll`.
    pub fn tick(&self) {
        let (starts, gave_up) = self.tick_locked();
        // What waited on a gap given up on goes now, in order.
        for peer in gave_up {
            self.inner.release_gap(peer);
        }
        self.inner.wake.notify_all();
        // Connections through other players, dialed now the state is free.
        for st in starts {
            relay::start(Arc::downgrade(&self.inner), &self.mesh, st);
        }
    }

    /// The engine's tick under the lock: the connections through other players to dial,
    /// and the peers whose gap in their messages was given up on (`Inner::release_gap`).
    pub(super) fn tick_locked(&self) -> (Vec<relay::Start>, Vec<PeerId>) {
        let now = Instant::now();
        let mut gave_up = Vec::new();
        let mut s = self.inner.state.lock();
        s.forget_closed_unread(now);
        for line in s.traffic_report(now) {
            (self.inner.log)(&line);
        }
        relay::drain(&self.inner, &mut s);
        let starts = relay::tick(&self.inner, &mut s, now);
        // Connections a peer moved off and never finished (MOVE_WAIT): retired, and what
        // they held back is delivered.
        let unfinished: Vec<PeerId> = s
            .peers
            .iter_mut()
            .filter_map(|(id, p)| {
                let mut any = false;
                for x in p.prior.iter_mut().filter(|x| !x.done && x.retire_at <= now) {
                    x.done = true;
                    x.conn.retire();
                    any = true;
                }
                any.then_some(*id)
            })
            .collect();
        for id in unfinished {
            (self.inner.log)(&format!(
                "lan peer {id} didn't finish its old connection in {}s: retired it",
                MOVE_WAIT.as_secs()
            ));
            s.release(self.inner.me, id);
        }
        // Peers whose connection dropped and that didn't come back in time (or had more
        // waiting for them than is kept), and acknowledgements of what came quietly.
        let expired: Vec<PeerId> = s
            .peers
            .iter()
            .filter(|(_, p)| {
                p.phase
                    .grace_until()
                    .is_some_and(|t| t <= now || p.link.overfull())
            })
            .map(|(id, _)| *id)
            .collect();
        for id in expired {
            if let Some(p) = s.peers.remove(&id) {
                p.conn.close();
                (self.inner.log)(&format!(
                    "lan peer {id} ({}) {}: it left",
                    p.name,
                    if p.link.overfull() {
                        "had more waiting for it than is kept while it was away".to_string()
                    } else {
                        format!("didn't come back within {}s", self.inner.grace.as_secs())
                    }
                ));
            }
            s.peer_lost(self.inner.me, id);
        }
        for (id, p) in &mut s.peers {
            if !p.phase.is_live() {
                continue;
            }
            if let Some(n) = p.link.ack_due(now) {
                p.conn.send(&Msg::Ack { recv: n });
            }
            // Messages lost on a connection that was cut while another carried later
            // ones: asked for again, and in the end given up on.
            match p.link.gap_due(now) {
                Some(crate::link::Gap::Ask(from)) => {
                    (self.inner.log)(&format!(
                        "lan peer {id} ({}): messages after {from} missing; asking for them again",
                        p.name
                    ));
                    p.conn.send(&Msg::Resend { from });
                }
                Some(crate::link::Gap::GaveUp(lost)) => {
                    (self.inner.log)(&format!(
                        "lan peer {id} ({}): {lost} message(s) lost for good",
                        p.name
                    ));
                    gave_up.push(*id);
                }
                None => {}
            }
        }
        // A public player's presence held back by its ration, once there's room.
        let late: Vec<(PeerId, Vec<(String, String)>)> = s
            .peers
            .iter_mut()
            .filter(|(_, p)| p.presence_late.is_some())
            .filter_map(|(id, p)| {
                if !p
                    .presences
                    .take(now, PUBLIC_PRESENCE_BURST, PUBLIC_PRESENCE_EVERY)
                {
                    return None;
                }
                p.presence_late.take().map(|kv| (*id, kv))
            })
            .collect();
        for (id, kv) in late {
            if s.presence.get(&id) != Some(&kv) {
                s.presence.insert(id, kv);
                s.events.push_back(Event::PresenceChanged(id));
            }
        }
        let expired: Vec<u64> = s
            .searches
            .iter()
            .filter(|(_, q)| q.deadline <= now)
            .map(|(id, _)| *id)
            .collect();
        for id in expired {
            s.finish_search(id);
        }
        s.answer_waiting_joins(self.inner.me, now);
        s.handed.retain(|_, (_, until)| *until > now);
        s.relayed_checks.retain(|(_, _, until)| *until > now);
        // Owners lost with nobody saying they are still there: elected away from now.
        let due: Vec<(String, PeerId)> = s
            .owner_checks
            .iter()
            .filter(|(_, (_, until))| *until <= now)
            .map(|(id, (owner, _))| (id.clone(), *owner))
            .collect();
        for (id, owner) in due {
            s.owner_checks.remove(&id);
            // Back meanwhile (a new session): asked whether we're still in its lobby,
            // once. One that restarted in between hasn't got it any more, and says
            // nothing: then it's gone as far as the lobby goes.
            if s.peers.get(&owner).is_some_and(Peer::connected) && s.owners_asked.insert(id.clone())
            {
                s.send_to(
                    owner,
                    &Msg::OwnerCheck {
                        lobby: id.clone(),
                        owner,
                    },
                );
                s.owner_checks.insert(id, (owner, now + OWNER_CHECK_WAIT));
                continue;
            }
            s.owners_asked.remove(&id);
            s.owner_gone(self.inner.me, id, owner);
        }
        s.send_owed_casts(now);
        // Joins by id not everyone answered: settled with what came.
        let due: Vec<String> = s
            .by_id
            .iter()
            .filter(|(id, b)| b.until.is_some_and(|u| u <= now) || !s.joins.contains_key(*id))
            .map(|(id, _)| id.clone())
            .collect();
        for id in due {
            if let Some((from, state)) = s.settle_by_id(&id) {
                s.handle(self.inner.me, from, state, true);
            }
        }
        let late: Vec<String> = s
            .joins
            .iter()
            .filter(|(_, d)| **d <= now)
            .map(|(id, _)| id.clone())
            .collect();
        for id in late {
            s.joins.remove(&id);
            s.join_secrets.remove(&id);
            // The owner may have let us in and its answer be lost or late: it hears
            // that we aren't coming, or it keeps a member who never arrived.
            if let Some(held) = s.lobbies.remove(&id) {
                s.tell_left(&held.lobby);
            }
            s.events.push_back(Event::JoinDone {
                lobby: id,
                result: JoinResult::TimedOut,
            });
        }
        self.cut_closed_tunnels(&s, now);
        (starts, gave_up)
    }
}
