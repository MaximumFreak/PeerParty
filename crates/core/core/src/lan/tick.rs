//! Periodic engine tick: timeouts, link acknowledgements, retransmits, and owner checks.

use std::sync::Arc;
use std::time::Instant;

use super::{
    Event, JoinResult, Lan, MOVE_WAIT, Msg, OWNER_CHECK_WAIT, PUBLIC_PRESENCE_BURST,
    PUBLIC_PRESENCE_EVERY, Peer, PeerId, relay,
};

fn step_peer(
    id: PeerId,
    p: &mut Peer,
    now: Instant,
    log: fn(&str),
    expired: &mut Vec<PeerId>,
    gave_up: &mut Vec<PeerId>,
    late: &mut Vec<(PeerId, Vec<(String, String)>)>,
) {
    if p.phase
        .grace_until()
        .is_some_and(|t| t <= now || p.link.overfull())
    {
        expired.push(id);
        return;
    }
    if p.phase.is_live() {
        if let Some(n) = p.link.ack_due(now) {
            p.conn.send(&Msg::Ack { recv: n });
        }
        // Messages lost on a connection that was cut while another carried later
        // ones: asked for again, and in the end given up on.
        match p.link.gap_due(now) {
            Some(crate::link::Gap::Ask(from)) => {
                log(&format!(
                    "lan peer {id} ({}): messages after {from} missing; asking for them again",
                    p.name
                ));
                p.conn.send(&Msg::Resend { from });
            }
            Some(crate::link::Gap::GaveUp(lost)) => {
                log(&format!(
                    "lan peer {id} ({}): {lost} message(s) lost for good",
                    p.name
                ));
                gave_up.push(id);
            }
            None => {}
        }
    }
    if p.presence_late.is_some()
        && p.presences
            .take(now, PUBLIC_PRESENCE_BURST, PUBLIC_PRESENCE_EVERY)
        && let Some(kv) = p.presence_late.take()
    {
        late.push((id, kv));
    }
}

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
        // Single combined pass over `s.peers` (replacing 4 separate HashMap scans):
        // - `unfinished`: old connections past `MOVE_WAIT` to retire & release held msgs
        // - `expired`: peers past grace timeout or with overfull links (skip ack/gap/presence_late)
        // - `ack_due`/`gap_due`: live peer link acknowledgements and gap resend/give-up
        // - `late`: public player presence held back by ration, once there's room
        let mut unfinished: Vec<PeerId> = Vec::new();
        let mut expired: Vec<PeerId> = Vec::new();
        let mut late: Vec<(PeerId, Vec<(String, String)>)> = Vec::new();
        for (&id, p) in &mut s.peers {
            let mut any_prior = false;
            for x in p.prior.iter_mut().filter(|x| !x.done && x.retire_at <= now) {
                x.done = true;
                x.conn.retire();
                any_prior = true;
            }
            if any_prior {
                unfinished.push(id);
                continue;
            }
            step_peer(
                id,
                p,
                now,
                self.inner.log,
                &mut expired,
                &mut gave_up,
                &mut late,
            );
        }
        for id in unfinished {
            (self.inner.log)(&format!(
                "lan peer {id} didn't finish its old connection in {}s: retired it",
                MOVE_WAIT.as_secs()
            ));
            let before_next = s.inbox.next;
            s.release(self.inner.me, id);
            if s.inbox.waiting > 0 && s.inbox.next != before_next {
                self.inner.inbox_arrived.notify_all();
            }
            if let Some(p) = s.peers.get_mut(&id) {
                step_peer(
                    id,
                    p,
                    now,
                    self.inner.log,
                    &mut expired,
                    &mut gave_up,
                    &mut late,
                );
            }
        }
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
                let before_next = s.inbox.next;
                s.handle(self.inner.me, from, state, true);
                if s.inbox.waiting > 0 && s.inbox.next != before_next {
                    self.inner.inbox_arrived.notify_all();
                }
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

#[cfg(test)]
mod tests {
    use super::super::{Event, Identity, Options, PeerPhase, Trust};
    use super::*;

    #[test]
    fn tick_single_pass_skips_presence_late_for_expired_peer_and_flushes_live_peer() {
        let port = crate::test_ports::claim(1);
        let Ok(lan) = Lan::start(Options {
            game: "test-tick-single-pass".into(),
            identity: Identity::ephemeral("tick-test"),
            discovery_port: port,
            extra_targets: Vec::new(),
            log: |_| {},
            internet: None,
            public: None,
            lan_discovery: false,
            public_voice: None,
        }) else {
            panic!("start lan");
        };

        let me = lan.me();
        let expired_id = PeerId([0xA1; 16]);
        let live_id = PeerId([0xB2; 16]);
        let ip = std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST);
        let past = Instant::now() - std::time::Duration::from_secs(1);

        let (expired_conn, _rx_exp, _q_exp) = crate::mesh::Conn::test_with_channel(expired_id, me);
        let mut expired_peer = Peer::new(expired_conn, "expired".into(), ip, Trust::Lan, false);
        expired_peer.phase = PeerPhase::Grace { until: past };
        expired_peer.presence_late = Some(vec![("k".into(), "expired".into())]);

        let (live_conn, _rx_live, _q_live) = crate::mesh::Conn::test_with_channel(live_id, me);
        let mut live_peer = Peer::new(live_conn, "live".into(), ip, Trust::Lan, false);
        live_peer.presence_late = Some(vec![("k".into(), "live".into())]);

        {
            let mut s = lan.inner.state.lock();
            s.peers.insert(expired_id, expired_peer);
            s.peers.insert(live_id, live_peer);
        }

        let _ = lan.tick_locked();

        {
            let s = lan.inner.state.lock();
            assert!(!s.peers.contains_key(&expired_id));
            assert!(!s.presence.contains_key(&expired_id));
            assert!(
                !s.events
                    .iter()
                    .any(|e| matches!(e, Event::PresenceChanged(id) if *id == expired_id))
            );
            assert!(s.peers.contains_key(&live_id));
            assert_eq!(
                s.presence.get(&live_id),
                Some(&vec![("k".into(), "live".into())])
            );
            assert!(
                s.events
                    .iter()
                    .any(|e| matches!(e, Event::PresenceChanged(id) if *id == live_id))
            );
        }

        lan.shutdown();
    }

    #[test]
    fn tick_defers_checks_until_after_release_for_unfinished_peer() {
        use super::super::Prior;

        let port = crate::test_ports::claim(1);
        let Ok(lan) = Lan::start(Options {
            game: "test-tick-unfinished".into(),
            identity: Identity::ephemeral("tick-unfinished-test"),
            discovery_port: port,
            extra_targets: Vec::new(),
            log: |_| {},
            internet: None,
            public: None,
            lan_discovery: false,
            public_voice: None,
        }) else {
            panic!("start lan");
        };

        let me = lan.me();
        let ip = std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST);
        let past = Instant::now() - std::time::Duration::from_secs(1);

        let live_id = PeerId([0xC3; 16]);
        let (live_conn, _rx_l, _q_l) = crate::mesh::Conn::test_with_channel(live_id, me);
        let (prior_conn_l, _rx_pl, _q_pl) = crate::mesh::Conn::test_with_channel(live_id, me);
        let mut live_peer = Peer::new(live_conn, "live-u".into(), ip, Trust::Lan, false);
        live_peer.prior.push_back(Prior {
            conn: prior_conn_l,
            held: Vec::new(),
            done: false,
            retire_at: past,
        });
        live_peer.presence_late = Some(vec![("k".into(), "after".into())]);

        let exp_id = PeerId([0xD4; 16]);
        let (exp_conn, _rx_e, _q_e) = crate::mesh::Conn::test_with_channel(exp_id, me);
        let (prior_conn_e, _rx_pe, _q_pe) = crate::mesh::Conn::test_with_channel(exp_id, me);
        let mut exp_peer = Peer::new(exp_conn, "exp-u".into(), ip, Trust::Lan, false);
        exp_peer.phase = PeerPhase::Grace { until: past };
        exp_peer.prior.push_back(Prior {
            conn: prior_conn_e,
            held: Vec::new(),
            done: false,
            retire_at: past,
        });
        exp_peer.presence_late = Some(vec![("k".into(), "never".into())]);

        {
            let mut s = lan.inner.state.lock();
            s.peers.insert(live_id, live_peer);
            s.peers.insert(exp_id, exp_peer);
        }

        let _ = lan.tick_locked();

        {
            let s = lan.inner.state.lock();
            // Live unfinished peer retired its prior, ran release, then flushed presence_late.
            assert!(
                s.peers
                    .get(&live_id)
                    .is_some_and(|p| p.prior.is_empty() && p.presence_late.is_none())
            );
            assert_eq!(
                s.presence.get(&live_id),
                Some(&vec![("k".into(), "after".into())])
            );
            // Expired unfinished peer was removed after release and did not emit presence_late.
            assert!(!s.peers.contains_key(&exp_id));
            assert!(!s.presence.contains_key(&exp_id));
        }

        lan.shutdown();
    }
}
