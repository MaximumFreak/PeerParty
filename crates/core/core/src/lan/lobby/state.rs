//! Lobby state transitions on `State`, split out from `lan::lobby`.

use super::*;

impl State {
    /// Strangers' joins that waited (JOIN_WAIT): let in if something vouches for them by
    /// now, refused once their wait is up. One for a lobby we no longer host, or from a
    /// player who has gone, has nobody to answer: it goes, or it would hold one of the
    /// JOINS_WAITING places for good.
    pub(in crate::lan) fn answer_waiting_joins(&mut self, me: PeerId, now: Instant) {
        for (peer, lobby, until) in std::mem::take(&mut self.waiting) {
            if !self.peers.contains_key(&peer)
                || !self
                    .lobbies
                    .get(&lobby)
                    .is_some_and(|h| h.role == Role::Hosting)
            {
                self.waiting_secrets.remove(&(peer, lobby));
                continue;
            }
            if self.known(peer) || until <= now {
                // Kept in `waiting` so the handler answers this time, one way or the other.
                self.waiting.push((peer, lobby.clone(), until));
                let secret = self
                    .waiting_secrets
                    .remove(&(peer, lobby.clone()))
                    .unwrap_or_default();
                self.handle(me, peer, Msg::Join { lobby, secret }, true);
            } else {
                self.waiting.push((peer, lobby, until));
            }
        }
    }

    /// We are out of `lobby` (one we joined, or were still asking to join): its owner
    /// hears it, or everyone does when we asked by id and don't know yet whose it is.
    /// Anyone but the owner of a lobby we're in ignores it.
    pub(in crate::lan) fn tell_left(&mut self, lobby: &Lobby) {
        let msg = Msg::Leave {
            lobby: lobby.id.clone(),
        };
        if lobby.owner != PeerId::default() {
            self.send_to(lobby.owner, &msg);
        } else {
            self.post_all(&msg);
        }
    }

    /// Snapshots a public player's attribute changes held back (`STRANGER_CAST_EVERY`),
    /// once their time comes; lobbies no longer ours, and quiet ones, are forgotten.
    pub(in crate::lan) fn send_owed_casts(&mut self, now: Instant) {
        let due: Vec<String> = self
            .stranger_casts
            .iter()
            .filter(|(_, (at, owed))| *owed && now.duration_since(*at) >= STRANGER_CAST_EVERY)
            .map(|(id, _)| id.clone())
            .collect();
        for id in due {
            if let Some((lobby, secret)) = self
                .lobbies
                .get(&id)
                .filter(|h| h.role == Role::Hosting)
                .map(|h| (h.lobby.clone(), h.secret))
            {
                Self::broadcast_peers(&mut self.peers, &lobby, secret);
                if let Some(entry) = self.stranger_casts.get_mut(&id) {
                    *entry = (now, false);
                }
            }
        }
        let lobbies = &self.lobbies;
        self.stranger_casts.retain(|id, (at, owed)| {
            lobbies.get(id).is_some_and(|h| h.role == Role::Hosting)
                && (*owed || now.duration_since(*at) < Duration::from_secs(10))
        });
    }

    /// The secret a join of ours goes with, kept while it's under way (bounded: a game
    /// that keeps joining keeps a few).
    pub(in crate::lan) fn remember_secret(&mut self, id: &str, secret: &str) {
        if secret.is_empty() {
            self.join_secrets.remove(id);
            return;
        }
        if self.join_secrets.len() >= 64 {
            let joins = &self.joins;
            self.join_secrets.retain(|k, _| joins.contains_key(k));
        }
        self.join_secrets.insert(id.into(), secret.into());
    }

    /// The lobby's snapshot to its members, with its secret only when host migration is
    /// on and only to trusted members or the new owner (see `crate::lobby::Claim`).
    pub(in crate::lan) fn broadcast(&mut self, lobby: &Lobby) {
        let secret = self.lobbies.get(&lobby.id).and_then(|h| h.secret);
        self.broadcast_with(lobby, secret);
    }

    pub(in crate::lan) fn broadcast_with(&mut self, lobby: &Lobby, secret: Option<[u8; 32]>) {
        Self::broadcast_peers(&mut self.peers, lobby, secret);
    }

    /// Broadcasts `lobby` directly to `peers` without borrowing `self.lobbies`.
    pub(in crate::lan) fn broadcast_peers(
        peers: &mut HashMap<PeerId, Peer>,
        lobby: &Lobby,
        secret: Option<[u8; 32]>,
    ) {
        let nonzero_secret = secret.filter(|s| *s != [0; 32]);
        let mut plain_raw: Option<Vec<u8>> = None;
        let mut secret_raw: Option<Vec<u8>> = None;
        // Cached scrubbed frames keyed by `(with_addr, scrub_fn_addr)` for public peers.
        type ScrubCache = Option<(
            std::net::Ipv4Addr,
            fn(&Msg, std::net::Ipv4Addr) -> Option<Msg>,
            Vec<u8>,
        )>;
        let mut plain_scrub: ScrubCache = None;
        let mut secret_scrub: ScrubCache = None;
        for m in &lobby.members {
            let Some(p) = peers.get_mut(&m.id) else {
                continue;
            };
            let want_secret = nonzero_secret
                .filter(|_| secret_for_member(lobby, m.id, p.stranger, secret) != [0; 32]);
            let mut post_raw = |peer: &mut Peer| {
                let raw = if let Some(s) = want_secret {
                    secret_raw.get_or_insert_with(|| {
                        crate::wire::encode_numbered_state_unnumbered(lobby, s)
                    })
                } else {
                    plain_raw.get_or_insert_with(|| {
                        crate::wire::encode_numbered_state_unnumbered(lobby, [0; 32])
                    })
                };
                peer.post_state_frame(raw);
            };
            if let Some(scrub) = p.conn.scrub() {
                let cache = if want_secret.is_some() {
                    &mut secret_scrub
                } else {
                    &mut plain_scrub
                };
                if let Some((with, f, raw)) = cache
                    && *with == scrub.with
                    && std::ptr::fn_addr_eq(*f, scrub.f)
                {
                    p.post_state_frame(raw);
                    continue;
                }
                let s = want_secret.unwrap_or([0; 32]);
                let msg = Msg::State {
                    lobby: lobby.clone(),
                    secret: s,
                };
                if let Some(Msg::State { lobby: sl, .. }) = (scrub.f)(&msg, scrub.with) {
                    let raw = crate::wire::encode_numbered_state_unnumbered(&sl, s);
                    p.post_state_frame(&raw);
                    *cache = Some((scrub.with, scrub.f, raw));
                } else {
                    post_raw(p);
                }
                continue;
            }
            post_raw(p);
        }
    }

    pub(in crate::lan) fn finish_search(&mut self, id: u64) {
        if let Some(search) = self.searches.remove(&id) {
            self.events.push_back(Event::SearchDone {
                search: id,
                results: search.results,
            });
        }
    }

    /// A lobby we're in changed hands: member attributes we sent that its State doesn't
    /// show yet went to the old owner, which may never have read them. They go to the
    /// new owner, or apply here if that's us. Shown ones need nothing.
    pub(in crate::lan) fn resend_wanted(&mut self, me: PeerId, id: &str) {
        let Some(held) = self.lobbies.get_mut(id) else {
            return;
        };
        let Some(want) = held.wanted.take() else {
            return;
        };
        let Some(mine) = held.lobby.member_mut(me) else {
            return;
        };
        if mine.attrs == want {
            return;
        }
        if held.role == Role::Hosting {
            mine.attrs = want;
            let lobby = held.lobby.clone();
            self.broadcast(&lobby);
            self.events.push_back(Event::MemberUpdated {
                lobby: id.into(),
                member: me,
            });
        } else {
            let owner = held.lobby.owner;
            held.wanted = Some(want.clone());
            self.send_to(
                owner,
                &Msg::MemberAttrs {
                    lobby: id.into(),
                    attrs: want,
                },
            );
        }
    }

    pub(in crate::lan) fn close_hosted(&mut self, me: PeerId, mut held: Held, migrate: bool) {
        let heir = if migrate && held.lobby.host_migration {
            crate::lobby::elect(&held.lobby.members, me)
        } else {
            None
        };
        held.lobby.members.retain(|m| m.id != me);
        match heir {
            Some(h) => {
                held.lobby.owner = h;
                held.sign_for(h);
                let lobby = held.lobby;
                self.handed
                    .insert(lobby.id.clone(), (h, Instant::now() + HANDED_KEEP));
                self.broadcast_with(&lobby, held.secret);
            }
            None => {
                let msg = Msg::Closed {
                    lobby: held.lobby.id.clone(),
                };
                for m in &held.lobby.members {
                    self.send_to(m.id, &msg);
                }
            }
        }
    }

    /// Settles a join by id with the answers that came (`settle`). Every other player
    /// that let us in hears we aren't coming (or it keeps a member who never arrives).
    /// What it returns is the taken owner's lobby state, for the caller to handle now.
    #[must_use]
    pub(in crate::lan) fn settle_by_id(&mut self, id: &str) -> Option<(PeerId, Msg)> {
        let mut b = self.by_id.remove(id)?;
        let asking = self.joins.contains_key(id)
            && self
                .lobbies
                .get(id)
                .is_some_and(|h| h.role == Role::Joining && h.lobby.owner == PeerId::default());
        let answers: Vec<_> = b
            .answers
            .into_iter()
            .filter(|a| self.peers.contains_key(&a.0))
            .collect();
        let settled = if asking {
            settle(&answers)
        } else {
            Settled::Nobody
        };
        let taken = match settled {
            Settled::Take(i) => answers.get(i).map(|a| a.0),
            _ => None,
        };
        for (from, result, _, _) in &answers {
            if *result == JoinResult::Ok && Some(*from) != taken {
                self.send_to(*from, &Msg::Leave { lobby: id.into() });
            }
        }
        if !asking {
            return None;
        }
        match settled {
            Settled::Take(i) => {
                let (from, result, claim, _) = answers.get(i).copied()?;
                self.join_answered(id.into(), from, result, claim);
                if result == JoinResult::Ok {
                    return b
                        .states
                        .iter()
                        .position(|(p, _)| *p == from)
                        .map(|i| b.states.swap_remove(i));
                }
            }
            Settled::Disputed => {
                self.join_answered(
                    id.into(),
                    PeerId::default(),
                    JoinResult::NotFound,
                    crate::lobby::Claim::default(),
                );
            }
            // Everyone said it isn't theirs.
            Settled::Nobody if b.asked.is_empty() => {
                self.join_answered(
                    id.into(),
                    PeerId::default(),
                    JoinResult::NotFound,
                    crate::lobby::Claim::default(),
                );
            }
            // Nobody yet: the rest may still answer.
            Settled::Nobody => {
                self.by_id.insert(
                    id.into(),
                    ById {
                        asked: b.asked,
                        states: b.states,
                        ..ById::default()
                    },
                );
            }
        }
        None
    }

    pub(in crate::lan) fn join_answered(
        &mut self,
        id: String,
        from: PeerId,
        result: JoinResult,
        claim: crate::lobby::Claim,
    ) {
        self.joins.remove(&id);
        self.join_secrets.remove(&id);
        let Some(held) = self.lobbies.get_mut(&id) else {
            return;
        };
        if result == JoinResult::Ok {
            held.role = Role::Joined;
            held.lobby.owner = from;
            held.lobby.claim = claim;
        } else {
            self.lobbies.remove(&id);
        }
        self.events.push_back(Event::JoinDone { lobby: id, result });
    }

    /// The owner closed the lobby or kicked us out of it.
    pub(in crate::lan) fn removed(
        &mut self,
        me: PeerId,
        from: PeerId,
        id: String,
        status: MemberStatus,
    ) {
        let role = self
            .lobbies
            .get(&id)
            .filter(|h| h.role != Role::Hosting && h.lobby.owner == from)
            .map(|h| h.role);
        let Some(role) = role else {
            return;
        };
        self.lobbies.remove(&id);
        self.joins.remove(&id);
        self.by_id.remove(&id);
        self.join_secrets.remove(&id);
        self.owner_checks.remove(&id);
        self.owners_asked.remove(&id);
        if role == Role::Joining {
            let result = if status == MemberStatus::Kicked {
                JoinResult::NotAllowed
            } else {
                JoinResult::NotFound
            };
            self.events.push_back(Event::JoinDone { lobby: id, result });
        } else {
            self.events.push_back(Event::MemberStatus {
                lobby: id,
                member: me,
                status,
            });
        }
    }

    /// Events for the difference between two snapshots of a lobby.
    pub(in crate::lan) fn diff(&mut self, old: &Lobby, new: &Lobby) {
        Self::diff_into(&mut self.events, old, new);
    }

    /// Appends diff events between two snapshots into `events` without borrowing `self.lobbies`.
    pub(in crate::lan) fn diff_into(events: &mut VecDeque<Event>, old: &Lobby, new: &Lobby) {
        for m in &new.members {
            match old.member(m.id) {
                None => events.push_back(Event::MemberStatus {
                    lobby: new.id.clone(),
                    member: m.id,
                    status: MemberStatus::Joined,
                }),
                Some(was) if was.attrs != m.attrs => events.push_back(Event::MemberUpdated {
                    lobby: new.id.clone(),
                    member: m.id,
                }),
                _ => {}
            }
        }
        for m in &old.members {
            if new.member(m.id).is_none() && m.id != old.owner {
                events.push_back(Event::MemberStatus {
                    lobby: new.id.clone(),
                    member: m.id,
                    status: MemberStatus::Left,
                });
            }
        }
        if new.owner != old.owner && old.owner != PeerId::default() {
            if new.member(old.owner).is_none() {
                events.push_back(Event::MemberStatus {
                    lobby: new.id.clone(),
                    member: old.owner,
                    status: MemberStatus::Left,
                });
            }
            events.push_back(Event::MemberStatus {
                lobby: new.id.clone(),
                member: new.owner,
                status: MemberStatus::Promoted,
            });
        }
        events.push_back(Event::LobbyUpdated {
            lobby: new.id.clone(),
        });
    }

    pub(in crate::lan) fn peer_lost(&mut self, me: PeerId, peer: PeerId) {
        let ready: Vec<String> = self
            .by_id
            .iter_mut()
            .filter_map(|(id, b)| (b.asked.remove(&peer) && b.asked.is_empty()).then(|| id.clone()))
            .collect();
        for id in ready {
            if let Some((f, state)) = self.settle_by_id(&id) {
                self.handle(me, f, state, true);
            }
        }
        let ids: Vec<String> = self
            .lobbies
            .iter()
            .filter(|(_, held)| {
                (held.role != Role::Hosting && held.lobby.owner == peer)
                    || (held.role == Role::Hosting && held.lobby.member(peer).is_some())
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            let Some(held) = self.lobbies.get_mut(&id) else {
                continue;
            };
            if held.role != Role::Hosting && held.lobby.owner == peer {
                if held.role == Role::Joining {
                    self.lobbies.remove(&id);
                    self.joins.remove(&id);
                    self.join_secrets.remove(&id);
                    self.events.push_back(Event::JoinDone {
                        lobby: id,
                        result: JoinResult::NotFound,
                    });
                    continue;
                }
                // Others we still reach may still reach the owner: they have their say
                // first (OWNER_CHECK_WAIT).
                let others: Vec<PeerId> = held
                    .lobby
                    .members
                    .iter()
                    .map(|m| m.id)
                    .filter(|m| {
                        *m != me && *m != peer && self.peers.get(m).is_some_and(Peer::connected)
                    })
                    .collect();
                if held.lobby.host_migration && !others.is_empty() {
                    for m in others {
                        self.send_to(
                            m,
                            &Msg::OwnerCheck {
                                lobby: id.clone(),
                                owner: peer,
                            },
                        );
                    }
                    self.owner_checks
                        .insert(id, (peer, Instant::now() + OWNER_CHECK_WAIT));
                    continue;
                }
                self.owner_gone(me, id, peer);
            } else if held.role == Role::Hosting && held.lobby.member(peer).is_some() {
                held.lobby.members.retain(|m| m.id != peer);
                let lobby = held.lobby.clone();
                self.broadcast(&lobby);
                self.events.push_back(Event::MemberStatus {
                    lobby: id,
                    member: peer,
                    status: MemberStatus::Disconnected,
                });
            }
        }
        self.peer_gone(me, peer);
    }

    /// A lobby we joined lost its owner `peer` for good: a new owner is elected (or the
    /// lobby closes for us).
    pub(in crate::lan) fn owner_gone(&mut self, me: PeerId, id: String, peer: PeerId) {
        let Some(held) = self.lobbies.get_mut(&id) else {
            return;
        };
        if held.role != Role::Joined || held.lobby.owner != peer {
            return;
        }
        self.owner_checks.remove(&id);
        self.owners_asked.remove(&id);
        held.lobby.members.retain(|m| m.id != peer);
        let heir = if held.lobby.host_migration {
            crate::lobby::elect(&held.lobby.members, peer)
        } else {
            None
        };
        match heir {
            None => {
                self.lobbies.remove(&id);
                self.events.push_back(Event::MemberStatus {
                    lobby: id,
                    member: me,
                    status: MemberStatus::Closed,
                });
            }
            Some(h) => {
                held.lobby.owner = h;
                // The heir's snapshot, if it got here first.
                if let Some((new, secret, at)) = held.heir_state.take()
                    && new.owner == h
                    && at.elapsed() < HEIR_STATE_KEEP
                    && h != me
                {
                    if new.member(me).is_none() {
                        self.lobbies.remove(&id);
                        self.events.push_back(Event::MemberStatus {
                            lobby: id,
                            member: me,
                            status: MemberStatus::Left,
                        });
                        return;
                    }
                    let old_claim = held.lobby.claim;
                    let old = std::mem::replace(&mut held.lobby, new.clone());
                    if old_claim.is_none() || old_claim.key == new.claim.key {
                        held.take_secret(&secret);
                    }
                    self.events.push_back(Event::MemberStatus {
                        lobby: id.clone(),
                        member: peer,
                        status: MemberStatus::Disconnected,
                    });
                    self.events.push_back(Event::MemberStatus {
                        lobby: id.clone(),
                        member: h,
                        status: MemberStatus::Promoted,
                    });
                    // Both name `h` as the owner: what else changed.
                    self.diff(&old, &new);
                    self.resend_wanted(me, &id);
                    return;
                }
                if h == me {
                    held.role = Role::Hosting;
                    held.sign_for(me);
                    let lobby = held.lobby.clone();
                    self.broadcast(&lobby);
                }
                self.events.push_back(Event::MemberStatus {
                    lobby: id.clone(),
                    member: peer,
                    status: MemberStatus::Disconnected,
                });
                self.events.push_back(Event::MemberStatus {
                    lobby: id.clone(),
                    member: h,
                    status: MemberStatus::Promoted,
                });
                self.resend_wanted(me, &id);
                self.events.push_back(Event::LobbyUpdated { lobby: id });
            }
        }
    }

    /// Searches stop waiting for a peer's answer (it's gone, or its connection dropped
    /// and the question with it).
    pub(in crate::lan) fn unawait(&mut self, peer: PeerId) {
        let searches: Vec<u64> = self
            .searches
            .iter_mut()
            .filter_map(|(id, s)| {
                (s.awaiting.remove(&peer) && s.awaiting.is_empty()).then_some(*id)
            })
            .collect();
        for id in searches {
            self.finish_search(id);
        }
    }
}
