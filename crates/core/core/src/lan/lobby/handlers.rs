//! Inbound lobby message handlers on `State`, split out from `lan::lobby`.

use super::*;

impl State {
    /// A lobby message from `from` (`State::handle` passes them on).
    pub(in crate::lan) fn handle_lobby(&mut self, me: PeerId, from: PeerId, msg: Msg) {
        match msg {
            Msg::Search { search, query } => self.handle_search(from, search, query),
            Msg::SearchReply { search, lobbies } => self.handle_search_reply(from, search, lobbies),
            Msg::Join { lobby: id, secret } => self.handle_join(me, from, id, secret),
            Msg::JoinElsewhere { lobby: id, owner } => {
                self.handle_join_elsewhere(me, from, id, owner);
            }
            Msg::OwnerCheck { lobby: id, owner } => self.handle_owner_check(me, from, id, owner),
            Msg::OwnerHere { lobby: id } => self.handle_owner_here(me, from, id),
            Msg::JoinReply {
                lobby: id,
                result,
                claim,
            } => self.handle_join_reply(me, from, id, result, claim),
            Msg::State { lobby: new, secret } => self.handle_state(me, from, new, secret),
            Msg::Leave { lobby: id } => self.handle_leave(from, id),
            Msg::MemberAttrs { lobby: id, attrs } => self.handle_member_attrs(from, id, attrs),
            Msg::Closed { lobby: id } => self.removed(me, from, id, MemberStatus::Closed),
            Msg::Kicked { lobby: id } => self.removed(me, from, id, MemberStatus::Kicked),
            _ => {}
        }
    }

    fn handle_search(&mut self, from: PeerId, search: u64, query: Query) {
        let max = query.max_results.max(1) as usize;
        // A search by id or by member finds lobbies that aren't public, for a
        // friend following an invite or a friend's game. Not for a stranger:
        // every public player has every other's id.
        let known = self.known(from);
        let lobbies: Vec<Lobby> = self
            .lobbies
            .values()
            .filter(|h| {
                h.role == Role::Hosting
                    && (known || h.lobby.permission.open_to_strangers())
                    && crate::lobby::matches(&h.lobby, &query)
            })
            .map(|h| h.lobby.public_view())
            .take(max)
            .collect();
        self.send_to(from, &Msg::SearchReply { search, lobbies });
    }

    fn handle_search_reply(&mut self, from: PeerId, search: u64, lobbies: Vec<Lobby>) {
        let Some(s) = self.searches.get_mut(&search) else {
            return;
        };
        if !s.awaiting.remove(&from) {
            return;
        }
        let max = s.query.max_results.max(1) as usize;
        for l in lobbies {
            // A peer only speaks for lobbies it owns, signed (see `crate::lobby::Claim`).
            if l.owner == from
                && l.claim.holds(&l.id, from)
                && crate::lobby::matches(&l, &s.query)
                && s.results.len() < max
            {
                s.results.push(l);
            }
        }
        if s.awaiting.is_empty() {
            self.finish_search(search);
        }
    }

    fn handle_join(&mut self, me: PeerId, from: PeerId, id: String, secret: String) {
        // What the game made the lobby (friends only, invite only) holds for
        // strangers: one gets in when invited, or from a lobby we share.
        let known = self.known(from);
        let held = match self.lobbies.get_mut(&id) {
            Some(held) if held.role == Role::Joined => {
                // Not ours (any more): the asker had an old owner. Pointed to the one we
                // know, so it needn't wait out its join (M-12).
                let owner = held.lobby.owner;
                if owner != from && owner != me && owner != PeerId::default() {
                    self.send_to(from, &Msg::JoinElsewhere { lobby: id, owner });
                }
                return;
            }
            Some(held) if held.role == Role::Hosting => held,
            Some(_) => {
                // Not ours: said so (unsigned), so a join by id needn't wait for us.
                self.send_to(
                    from,
                    &Msg::JoinReply {
                        lobby: id,
                        result: JoinResult::NotFound,
                        claim: crate::lobby::Claim::default(),
                    },
                );
                return;
            }
            None => {
                if let Some(owner) = self.handed.get(&id).map(|h| h.0) {
                    if owner != from && owner != me && owner != PeerId::default() {
                        self.send_to(from, &Msg::JoinElsewhere { lobby: id, owner });
                    }
                    return;
                }
                self.send_to(
                    from,
                    &Msg::JoinReply {
                        lobby: id,
                        result: JoinResult::NotFound,
                        claim: crate::lobby::Claim::default(),
                    },
                );
                return;
            }
        };
        // Asked again by a member (its JoinReply or State was lost): re-send both
        // to the requester so its roster/attrs catch up, without telling others it
        // joined twice.
        if held.lobby.member(from).is_some() {
            let lobby = held.lobby.clone();
            let secret = held.secret;
            self.send_to(
                from,
                &Msg::JoinReply {
                    lobby: id,
                    result: JoinResult::Ok,
                    claim: lobby.claim,
                },
            );
            let stranger = self.peers.get(&from).is_none_or(|p| p.stranger);
            let secret = secret_for_member(&lobby, from, stranger, secret);
            self.send_to(from, &Msg::State { lobby, secret });
            return;
        }
        let allowed = known || held.lobby.permission.open_to_strangers();
        if !allowed
            && !self.waiting.iter().any(|(p, l, _)| *p == from && *l == id)
            && self.waiting.len() < JOINS_WAITING
            && self.waiting.iter().filter(|(p, _, _)| *p == from).count() < JOINS_WAITING_PER_PEER
        {
            self.waiting_secrets.insert((from, id.clone()), secret);
            self.waiting.push((from, id, Instant::now() + JOIN_WAIT));
            return;
        }
        // The front end's say (a password, an invitation), on this PC alone.
        let checked = self
            .join_checks
            .get(&held.lobby.namespace)
            .and_then(|check| check(&held.lobby, from, &secret));
        self.waiting.retain(|(p, l, _)| !(*p == from && *l == id));
        self.waiting_secrets.remove(&(from, id.clone()));
        let Some(held) = self.lobbies.get_mut(&id) else {
            return;
        };
        let result = if !allowed {
            JoinResult::NotAllowed
        } else if let Some(r) = checked {
            r
        } else if held.lobby.open_slots() == 0 {
            JoinResult::Full
        } else {
            held.lobby.members.push(Member {
                id: from,
                attrs: Vec::new(),
            });
            JoinResult::Ok
        };
        let claim = held.lobby.claim;
        let lobby = (result == JoinResult::Ok).then(|| held.lobby.clone());
        self.send_to(
            from,
            &Msg::JoinReply {
                lobby: id.clone(),
                result,
                claim,
            },
        );
        if let Some(lobby) = lobby {
            self.broadcast(&lobby);
            self.events.push_back(Event::MemberStatus {
                lobby: id,
                member: from,
                status: MemberStatus::Joined,
            });
        }
    }

    fn handle_join_elsewhere(&mut self, me: PeerId, from: PeerId, id: String, owner: PeerId) {
        // Only from the player we asked, about a join still waiting: asked again
        // there, within the same deadline (a chain of these can't keep it going).
        // To a join by id: a member pointing at the owner, which was asked too.
        if let Some(b) = self.by_id.get_mut(&id) {
            b.asked.remove(&from);
            if b.asked.is_empty()
                && let Some((f, state)) = self.settle_by_id(&id)
            {
                self.handle(me, f, state, true);
            }
            return;
        }
        let Some(held) = self.lobbies.get_mut(&id) else {
            return;
        };
        if held.role != Role::Joining
            || !self.joins.contains_key(&id)
            || held.lobby.owner != from
            || owner == me
        {
            return;
        }
        let Some(p) = self.peers.get_mut(&owner) else {
            return;
        };
        held.lobby.owner = owner;
        let secret = self.join_secrets.get(&id).cloned().unwrap_or_default();
        p.post(&Msg::Join { lobby: id, secret });
    }

    fn handle_owner_check(&mut self, me: PeerId, from: PeerId, id: String, owner: PeerId) {
        let Some(held) = self.lobbies.get(&id) else {
            return;
        };
        if held.role == Role::Hosting {
            // Asked about us by a member that reaches us, for one that doesn't:
            // we're here.
            if owner == me && held.lobby.member(from).is_some() {
                self.send_to(from, &Msg::OwnerHere { lobby: id });
            }
            return;
        }
        // A member lost the owner we still reach (as far as we know): the owner
        // answers it through us. An owner that is gone doesn't, and the asker's
        // election goes ahead. The asker may be off our roster already (the
        // owner dropped it as it lost it), so it needn't be on it.
        if held.role != Role::Joined || held.lobby.owner != owner || owner == from {
            return;
        }
        if !self.peers.get(&owner).is_some_and(Peer::connected)
            || self.relayed_checks.len() >= OWNER_CHECKS_RELAYED
        {
            return;
        }
        if !self
            .relayed_checks
            .iter()
            .any(|(l, p, _)| *l == id && *p == from)
        {
            self.relayed_checks
                .push((id.clone(), from, Instant::now() + OWNER_CHECK_WAIT));
        }
        self.send_to(owner, &Msg::OwnerCheck { lobby: id, owner });
    }

    fn handle_owner_here(&mut self, me: PeerId, from: PeerId, id: String) {
        let Some(held) = self.lobbies.get(&id) else {
            return;
        };
        // The owner's answer to questions we passed on: back to whoever asked.
        if held.role == Role::Joined && held.lobby.owner == from {
            // Or to ours, asked of it once it was back: we're still in.
            self.owners_asked.remove(&id);
            self.owner_checks.remove(&id);
            let now = Instant::now();
            let askers: Vec<PeerId> = self
                .relayed_checks
                .iter()
                .filter(|(l, _, until)| *l == id && *until > now)
                .map(|(_, p, _)| *p)
                .collect();
            self.relayed_checks.retain(|(l, _, _)| *l != id);
            for a in askers {
                self.send_to(a, &Msg::OwnerHere { lobby: id.clone() });
            }
            return;
        }
        // Our own question, answered by a member: the owner is still there for
        // the others and only our link to it broke. The owner has dropped us
        // already (its own LINK_GRACE), so we're out rather than in a lobby of
        // our own.
        let Some((owner, _)) = self.owner_checks.get(&id) else {
            return;
        };
        if held.role != Role::Joined
            || held.lobby.owner != *owner
            || from == *owner
            || held.lobby.member(from).is_none()
        {
            return;
        }
        self.owner_checks.remove(&id);
        self.owners_asked.remove(&id);
        self.lobbies.remove(&id);
        self.events.push_back(Event::MemberStatus {
            lobby: id,
            member: me,
            status: MemberStatus::Closed,
        });
    }

    fn handle_join_reply(
        &mut self,
        me: PeerId,
        from: PeerId,
        id: String,
        result: JoinResult,
        claim: crate::lobby::Claim,
    ) {
        if !self.joins.contains_key(&id) {
            // Let into a lobby we stopped asking for (we left, gave up waiting,
            // or joined by id under another answer): the owner is told, or we'd
            // stay in it as a ghost.
            if result == JoinResult::Ok
                && self.lobbies.get(&id).is_none_or(|h| h.lobby.owner != from)
            {
                self.send_to(from, &Msg::Leave { lobby: id });
            }
            return;
        }
        let Some(held) = self.lobbies.get(&id) else {
            return;
        };
        let unknown_owner = held.lobby.owner == PeerId::default();
        if held.role != Role::Joining || !(unknown_owner || held.lobby.owner == from) {
            return;
        }
        let signed = claim.holds(&id, from);
        // Asked by id: every peer answers, the owner under the lobby's key, the
        // others that it isn't theirs; settled once all have (`settle`).
        if unknown_owner {
            let Some(b) = self.by_id.get_mut(&id) else {
                return;
            };
            b.asked.remove(&from);
            if signed && !b.answers.iter().any(|a| a.0 == from) {
                let stranger = self.peers.get(&from).is_none_or(|p| p.stranger);
                b.answers.push((from, result, claim, stranger));
                b.until.get_or_insert(Instant::now() + JOIN_CLAIM_WAIT);
            }
            if b.asked.is_empty()
                && let Some((f, state)) = self.settle_by_id(&id)
            {
                self.handle(me, f, state, true);
            }
            return;
        }
        // Only the lobby's owner answers, under the lobby's key (see
        // `crate::lobby::Claim`). A lobby we know the key of (from a search, an invite)
        // is answered for by its key's holder alone, at once.
        if !signed {
            return;
        }
        let pinned = held.lobby.claim;
        if pinned.is_none() || (claim.key == pinned.key && claim.term >= pinned.term) {
            self.join_answered(id, from, result, claim);
        }
    }

    fn handle_state(&mut self, me: PeerId, from: PeerId, new: Lobby, secret: [u8; 32]) {
        if self
            .lobbies
            .get(&new.id)
            .is_some_and(|h| h.role == Role::Joining && h.lobby.owner == PeerId::default())
            && let Some(b) = self.by_id.get_mut(&new.id)
        {
            if b.answers.iter().any(|a| a.0 == from) {
                b.states.retain(|(p, _)| *p != from);
                b.states.push((from, Msg::State { lobby: new, secret }));
            }
            return;
        }
        let Some(held) = self.lobbies.get_mut(&new.id) else {
            // Its owner still counts us in a lobby we left: our Leave went to an
            // owner that handed the lobby on before reading it (M-12).
            if new.owner == from && new.member(me).is_some() {
                self.send_to(from, &Msg::Leave { lobby: new.id });
            }
            return;
        };
        // The member that inherits the lobby when its owner goes may say so
        // before we notice the owner has gone: kept for when we do (`peer_lost`),
        // never applied while the owner is still here.
        if held.role == Role::Joined
            && held.lobby.owner != from
            && held.lobby.host_migration
            && new.owner == from
            && new.member(held.lobby.owner).is_none()
            && crate::lobby::elect(&held.lobby.members, held.lobby.owner) == Some(from)
            && held.speaks_for(&new)
        {
            held.heir_state = Some((new, secret, Instant::now()));
            return;
        }
        // Only the owner we know speaks for the lobby, which also lets it name
        // its successor, and only in the lobby's own name (see `crate::lobby::Claim`).
        if held.role == Role::Hosting || held.lobby.owner != from || !held.speaks_for(&new) {
            return;
        }
        held.heir_state = None;
        self.owner_checks.remove(&new.id);
        self.owners_asked.remove(&new.id);
        let old_claim = held.lobby.claim;
        let new_id = new.id.clone();
        let new_claim_key = new.claim.key;
        let new_owner = new.owner;
        let dropped_me = new.member(me).is_none();
        let old = std::mem::replace(&mut held.lobby, new);
        if old_claim.is_none() || old_claim.key == new_claim_key {
            held.take_secret(&secret);
        }
        if held.role == Role::Joined && new_owner == me {
            held.role = Role::Hosting;
        }
        if dropped_me && held.role == Role::Joined {
            // We were dropped from the roster without a kick or close.
            self.lobbies.remove(&new_id);
            self.events.push_back(Event::MemberStatus {
                lobby: new_id,
                member: me,
                status: MemberStatus::Left,
            });
            return;
        }
        Self::diff_into(&mut self.events, &old, &held.lobby);
        if old.owner != new_owner {
            self.resend_wanted(me, &new_id);
        }
    }

    fn handle_leave(&mut self, from: PeerId, id: String) {
        let Some(held) = self.lobbies.get_mut(&id) else {
            return;
        };
        if held.role != Role::Hosting || held.lobby.member(from).is_none() {
            return;
        }
        held.lobby.members.retain(|m| m.id != from);
        Self::broadcast_peers(&mut self.peers, &held.lobby, held.secret);
        self.events.push_back(Event::MemberStatus {
            lobby: id,
            member: from,
            status: MemberStatus::Left,
        });
    }

    fn handle_member_attrs(&mut self, from: PeerId, id: String, attrs: Vec<Attr>) {
        let Some(held) = self.lobbies.get_mut(&id) else {
            return;
        };
        if held.role != Role::Hosting {
            return;
        }
        let Some(m) = held.lobby.member_mut(from) else {
            return;
        };
        m.attrs = attrs;
        let stranger = self.peers.get(&from).is_some_and(|p| p.stranger);
        let now = Instant::now();
        match self.stranger_casts.get_mut(&id) {
            // Sent for a stranger a moment ago: this one waits for `tick`.
            Some((at, owed)) if stranger && now.duration_since(*at) < STRANGER_CAST_EVERY => {
                *owed = true;
            }
            _ => {
                if stranger {
                    self.stranger_casts.insert(id.clone(), (now, false));
                }
                Self::broadcast_peers(&mut self.peers, &held.lobby, held.secret);
            }
        }
        if !self.events.iter().any(|e| {
            matches!(e, Event::MemberUpdated { lobby, member } if *lobby == id && *member == from)
        }) {
            self.events.push_back(Event::MemberUpdated {
                lobby: id,
                member: from,
            });
        }
    }
}
