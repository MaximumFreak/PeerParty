//! Lobbies: hosting, search, joins (by a lobby in hand, or by id with the answers
//! settled under one key), the owner's snapshots and what members make of them, host
//! election when an owner goes, and the owner check that keeps one broken link from
//! splitting a lobby (`OWNER_CHECK_WAIT`).

use super::*;

mod handlers;
mod state;

#[cfg(test)]
mod tests;

pub(super) const SEARCH_TIMEOUT: Duration = Duration::from_secs(5);
pub(super) const JOIN_TIMEOUT: Duration = Duration::from_secs(5);
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Role {
    Hosting,
    Joining,
    Joined,
}

pub(super) struct Held {
    pub(super) lobby: Lobby,
    pub(super) role: Role,
    /// A snapshot from the member that would inherit the lobby, saying the owner has
    /// gone, received before we noticed it ourselves, and when: applied if we notice it
    /// soon after (`peer_lost`), so the heir's first State isn't lost.
    pub(super) heir_state: Option<(Lobby, [u8; 32], Instant)>,
    /// Our member attributes as we last sent them to the owner, until a State shows
    /// them: if the lobby changes hands first, the old owner may never have had them,
    /// and they go to the new one (M-12).
    pub(super) wanted: Option<Vec<Attr>>,
    /// The lobby's secret key (see `crate::lobby::Claim`): made with the lobby, held by its
    /// members, so whoever owns it next signs its claim.
    pub(super) secret: Option<[u8; 32]>,
}

impl Held {
    pub(super) fn new(lobby: Lobby, role: Role) -> Held {
        Held {
            lobby,
            role,
            heir_state: None,
            wanted: None,
            secret: None,
        }
    }

    /// The lobby's claim for a new owner, signed (one term on); unchanged without the
    /// secret.
    pub(super) fn sign_for(&mut self, owner: PeerId) {
        if let Some(secret) = &self.secret {
            self.lobby.claim = crate::lobby::Claim::make(
                secret,
                &self.lobby.id,
                owner,
                self.lobby.claim.term.saturating_add(1),
            );
        }
    }

    /// Whether a snapshot from the lobby's owner (or heir) is the lobby's word: a claim
    /// the lobby's key signed for the owner it names, the key we know (if we know one),
    /// and no older than the claim we have.
    pub(super) fn speaks_for(&self, new: &Lobby) -> bool {
        let have = &self.lobby.claim;
        new.claim.holds(&new.id, new.owner)
            && (have.is_none() || (new.claim.key == have.key && new.claim.term >= have.term))
    }

    /// Takes the secret a State came with, when it's this lobby's.
    pub(super) fn take_secret(&mut self, secret: &[u8; 32]) {
        if *secret != [0; 32] && crate::lobby::lobby_key(secret) == self.lobby.claim.key {
            self.secret = Some(*secret);
        }
    }
}

/// How long an heir's early snapshot is kept for the owner's loss to be noticed here.
pub(super) const HEIR_STATE_KEEP: Duration = Duration::from_secs(15);

/// How long a member that lost a lobby's owner waits for the other members' word
/// (`Msg::OwnerCheck`) before electing a new owner. A break of just its own link to the
/// owner (the owner and the others still reach each other) would otherwise split the
/// lobby once LINK_GRACE is up: the owner drops the member, and the member makes itself
/// or another the owner of a lobby the others still follow the old owner in. Asked,
/// a member that still reaches the owner passes the question on, and the owner's answer
/// (`Msg::OwnerHere`) comes back: the asker is out of the lobby instead. An owner that is
/// really gone doesn't answer, and the election goes ahead as before, this much later.
pub(super) const OWNER_CHECK_WAIT: Duration = Duration::from_secs(3);
/// Owner checks passed on for others at once, at most.
pub(super) const OWNER_CHECKS_RELAYED: usize = 64;

pub(super) struct Search {
    pub(super) query: Query,
    pub(super) awaiting: HashSet<PeerId>,
    pub(super) results: Vec<Lobby>,
    pub(super) deadline: Instant,
}

/// A front end's answer to a join of one of its lobbies that came with `secret` from
/// `joiner`: None lets it in (as far as the front end goes), else the answer it gets.
/// It runs under the engine's lock: it must not call the engine.
pub type JoinCheck = fn(lobby: &Lobby, joiner: PeerId, secret: &str) -> Option<JoinResult>;

/// A public player's member attributes, however often it sends them, go out to the
/// lobby at most this often: each change is a snapshot to every member, so a stranger
/// sending them fast would have us send many times as much.
pub(super) const STRANGER_CAST_EVERY: Duration = Duration::from_millis(250);

/// How long a lobby we handed on as we left it is still pointed to its new owner.
pub(super) const HANDED_KEEP: Duration = Duration::from_secs(30);

/// A join by id under way: see `settle`.
#[derive(Default)]
pub(super) struct ById {
    /// Peers asked that haven't answered yet.
    pub(super) asked: HashSet<PeerId>,
    /// Signed answers: (from, result, claim, whether a public player sent it).
    pub(super) answers: Vec<(PeerId, JoinResult, crate::lobby::Claim, bool)>,
    /// When it is settled with what came, if not everyone answered first.
    pub(super) until: Option<Instant>,
    /// The lobby as each answering player sent it, right behind its answer: applied
    /// once the join is settled on that player (it doesn't come again until something
    /// changes, and without it the lobby we joined is an empty one).
    pub(super) states: Vec<(PeerId, Msg)>,
}

/// How a join by id comes out.
#[derive(Debug, PartialEq)]
pub(super) enum Settled {
    /// Joined (or told "full", "not allowed") by this answer.
    Take(usize),
    /// Answered for under more than one key, by players trusted alike: one of them isn't
    /// its owner and nothing says which, so no answer is taken.
    Disputed,
    /// No signed answer.
    Nobody,
}

/// A join by id, with no key in hand (a typed code, a presence string): the answers of
/// LAN and room players count over public players' (a key is free to make, a stranger
/// can't answer for a friend's lobby; its own lobbies it can), and among the answers that
/// count, all must be under one key: someone answering for a lobby that isn't theirs
/// keeps the join from going through, but can't take it over. Under that key, the latest
/// term's owner (the lobby changing hands as we asked).
pub(super) fn settle(answers: &[(PeerId, JoinResult, crate::lobby::Claim, bool)]) -> Settled {
    let friends = answers.iter().any(|a| !a.3);
    let counted: Vec<usize> = (0..answers.len())
        .filter(|i| !(friends && answers[*i].3))
        .collect();
    let Some(&first) = counted.first() else {
        return Settled::Nobody;
    };
    if counted
        .iter()
        .any(|i| answers[*i].2.key != answers[first].2.key)
    {
        return Settled::Disputed;
    }
    let best = counted.iter().copied().fold(first, |b, i| {
        if answers[i].2.term > answers[b].2.term {
            i
        } else {
            b
        }
    });
    Settled::Take(best)
}

/// The lobby secret a member may receive in `Msg::State`: always for the member
/// explicitly named as the owner, and for trusted (LAN/room) members when host migration
/// is on.
pub(super) fn secret_for_member(
    lobby: &Lobby,
    member: PeerId,
    stranger: bool,
    secret: Option<[u8; 32]>,
) -> [u8; 32] {
    match secret {
        Some(s) if member == lobby.owner || (lobby.host_migration && !stranger) => s,
        _ => [0; 32],
    }
}

impl Lan {
    // ---- lobbies ----

    /// Creates a lobby we own. An empty id gets a fresh one.
    pub fn create_lobby(&self, mut lobby: Lobby) -> Result<Lobby, LobbyError> {
        let me = self.inner.me;
        let mut s = self.inner.state.lock();
        if lobby.id.is_empty() {
            lobby.id = crate::lobby::new_lobby_id();
        }
        if s.lobbies.contains_key(&lobby.id) {
            return Err(LobbyError::AlreadyIn);
        }
        lobby.owner = me;
        let mine = lobby
            .member(me)
            .map(|m| m.attrs.clone())
            .unwrap_or_default();
        lobby.members = vec![Member {
            id: me,
            attrs: mine,
        }];
        let secret = crate::lobby::new_lobby_secret();
        lobby.claim = crate::lobby::Claim::make(&secret, &lobby.id, me, 1);
        s.lobbies.insert(
            lobby.id.clone(),
            Held {
                secret: Some(secret),
                ..Held::new(lobby.clone(), Role::Hosting)
            },
        );
        Ok(lobby)
    }

    /// Our current copy of a lobby we're in.
    pub fn lobby(&self, id: &str) -> Option<Lobby> {
        let s = self.inner.state.lock();
        s.lobbies
            .get(id)
            .filter(|h| h.role != Role::Joining)
            .map(|h| h.lobby.clone())
    }

    /// Returns whether this copy currently owns the lobby `id`.
    pub fn is_owner(&self, id: &str) -> bool {
        let s = self.inner.state.lock();
        s.lobbies.get(id).is_some_and(|h| h.role == Role::Hosting)
    }

    /// Starts a search; `Event::SearchDone` carries the results. Lobbies we host count.
    pub fn search(&self, query: Query) -> u64 {
        let mut s = self.inner.state.lock();
        s.next_search += 1;
        let id = s.next_search;
        let max = query.max_results.max(1) as usize;
        let mut results: Vec<Lobby> = s
            .lobbies
            .values()
            .filter(|h| h.role == Role::Hosting && crate::lobby::matches(&h.lobby, &query))
            .map(|h| h.lobby.public_view())
            .take(max)
            .collect();
        results.truncate(max);
        // Everyone is asked, also for one player's lobbies: a lobby is answered for by
        // its owner, and the lobby a player is in is as often someone else's as theirs
        // ("join my friend's game" found nothing when the friend had joined a host).
        // Not a peer whose connection dropped: its answer would come after the timeout.
        let awaiting: HashSet<PeerId> = s
            .peers
            .iter()
            .filter(|(_, p)| p.connected())
            .map(|(id, _)| *id)
            .collect();
        let msg = Msg::Search {
            search: id,
            query: query.clone(),
        };
        for p in &awaiting {
            if let Some(p) = s.peers.get_mut(p) {
                p.post(&msg);
            }
        }
        s.searches.insert(
            id,
            Search {
                query,
                awaiting,
                results,
                deadline: Instant::now() + SEARCH_TIMEOUT,
            },
        );
        if s.searches[&id].awaiting.is_empty() {
            s.finish_search(id);
        }
        id
    }

    /// Joins a lobby a search returned. `Event::JoinDone` says how it went.
    pub fn join(&self, target: &Lobby) -> Result<(), LobbyError> {
        self.join_with(target, "")
    }

    /// Joins with a secret the lobby's owner checks (its password, an invitation).
    pub fn join_with(&self, target: &Lobby, secret: &str) -> Result<(), LobbyError> {
        let mut s = self.inner.state.lock();
        if s.lobbies.contains_key(&target.id) {
            return Err(LobbyError::AlreadyIn);
        }
        let Some(owner) = s.peers.get_mut(&target.owner) else {
            return Err(LobbyError::OwnerUnknown);
        };
        owner.post(&Msg::Join {
            lobby: target.id.clone(),
            secret: secret.into(),
        });
        s.remember_secret(&target.id, secret);
        s.lobbies
            .insert(target.id.clone(), Held::new(target.clone(), Role::Joining));
        s.joins
            .insert(target.id.clone(), Instant::now() + JOIN_TIMEOUT);
        Ok(())
    }

    /// Joins by id alone: every peer is asked and the owner answers.
    pub fn join_by_id(&self, namespace: &str, id: &str) -> Result<(), LobbyError> {
        self.join_by_id_with(namespace, id, "")
    }

    /// `join_by_id` with a secret the owner checks.
    pub fn join_by_id_with(
        &self,
        namespace: &str,
        id: &str,
        secret: &str,
    ) -> Result<(), LobbyError> {
        let mut s = self.inner.state.lock();
        if s.lobbies.contains_key(id) {
            return Err(LobbyError::AlreadyIn);
        }
        let msg = Msg::Join {
            lobby: id.into(),
            secret: secret.into(),
        };
        s.remember_secret(id, secret);
        let mut asked = HashSet::new();
        for (pid, p) in &mut s.peers {
            p.post(&msg);
            if p.connected() {
                asked.insert(*pid);
            }
        }
        s.by_id.insert(
            id.into(),
            ById {
                asked,
                ..ById::default()
            },
        );
        let mut placeholder = Lobby::new(namespace);
        placeholder.id = id.into();
        s.lobbies
            .insert(id.into(), Held::new(placeholder, Role::Joining));
        s.joins.insert(id.into(), Instant::now() + JOIN_TIMEOUT);
        Ok(())
    }

    /// A front end checks the secret joins of its lobbies (namespace `namespace`) come
    /// with, on the owner's PC: what only the owner may decide (a password, an
    /// invitation) isn't left to the joiner's own copy.
    pub fn set_join_check(&self, namespace: &str, check: JoinCheck) {
        self.inner
            .state
            .lock()
            .join_checks
            .insert(namespace.into(), check);
    }

    /// Leaves a lobby. The owner leaving hands it on, or closes it.
    pub fn leave(&self, id: &str) -> Result<(), LobbyError> {
        let me = self.inner.me;
        let mut s = self.inner.state.lock();
        let Some(held) = s.lobbies.remove(id) else {
            return Err(LobbyError::NotFound);
        };
        self.log_links_as_left(&s, "leaves", id, &held.lobby);
        s.joins.remove(id);
        s.by_id.remove(id);
        s.join_secrets.remove(id);
        s.owner_checks.remove(id);
        s.owners_asked.remove(id);
        match held.role {
            Role::Hosting => s.close_hosted(me, held, true),
            _ => s.tell_left(&held.lobby),
        }
        Ok(())
    }

    /// The game leaves (or ends) a lobby with other members in it: how each one's link
    /// stood at that moment goes into the log. A game that gives up on a session itself
    /// (a timeout of its own, an online check that failed) leaves a link that was still
    /// carrying its packets; one that lost its peer leaves one that had gone quiet.
    fn log_links_as_left(&self, s: &State, verb: &str, id: &str, lobby: &Lobby) {
        let now = Instant::now();
        let others: Vec<String> = lobby
            .members
            .iter()
            .filter(|m| m.id != self.inner.me)
            .map(|m| s.link_text(m.id, now, false))
            .collect();
        if others.is_empty() {
            return;
        }
        (self.inner.log)(&format!(
            "lan: the game {verb} lobby {id} with {} other member(s) in it; their links as it did:",
            others.len()
        ));
        for o in others {
            (self.inner.log)(&format!("lan:   {o}"));
        }
    }

    /// Ends a lobby we own for everyone. For a lobby we only joined it's a leave.
    pub fn destroy(&self, id: &str) -> Result<(), LobbyError> {
        let me = self.inner.me;
        let mut s = self.inner.state.lock();
        let Some(held) = s.lobbies.remove(id) else {
            return Err(LobbyError::NotFound);
        };
        self.log_links_as_left(&s, "ends", id, &held.lobby);
        s.joins.remove(id);
        s.by_id.remove(id);
        s.join_secrets.remove(id);
        s.owner_checks.remove(id);
        s.owners_asked.remove(id);
        match held.role {
            Role::Hosting => s.close_hosted(me, held, false),
            _ => s.tell_left(&held.lobby),
        }
        Ok(())
    }

    /// Applies an edit. The owner may change the lobby's settings and attributes (taken
    /// from `edited`); anyone may change their own member attributes.
    pub fn update(
        &self,
        id: &str,
        edited: Option<&Lobby>,
        member_set: &[Attr],
        member_remove: &[String],
    ) -> Result<(), LobbyError> {
        let me = self.inner.me;
        let mut s = self.inner.state.lock();
        let Some(held) = s.lobbies.get_mut(id) else {
            return Err(LobbyError::NotFound);
        };
        let owner = held.role == Role::Hosting;
        if owner && let Some(e) = edited {
            let l = &mut held.lobby;
            l.bucket = e.bucket.clone();
            l.max_members = e.max_members;
            l.permission = e.permission;
            l.allow_invites = e.allow_invites;
            l.attrs = e.attrs.clone();
        }
        let Some(mine) = held.lobby.member_mut(me) else {
            return Err(LobbyError::NotMember);
        };
        for k in member_remove {
            crate::lobby::remove_attr(&mut mine.attrs, k);
        }
        for a in member_set {
            crate::lobby::set_attr(&mut mine.attrs, a.clone());
        }
        let attrs = mine.attrs.clone();
        held.wanted = (!owner).then(|| attrs.clone());
        let lobby = held.lobby.clone();
        if owner {
            s.broadcast(&lobby);
        } else {
            s.send_to(
                lobby.owner,
                &Msg::MemberAttrs {
                    lobby: id.into(),
                    attrs,
                },
            );
        }
        Ok(())
    }

    /// Removes `target` from lobby `id` (owner only).
    pub fn kick(&self, id: &str, target: PeerId) -> Result<(), LobbyError> {
        let mut s = self.inner.state.lock();
        let held = s.lobbies.get_mut(id).ok_or(LobbyError::NotFound)?;
        if held.role != Role::Hosting {
            return Err(LobbyError::NotOwner);
        }
        if held.lobby.member(target).is_none() || target == self.inner.me {
            return Err(LobbyError::NotMember);
        }
        held.lobby.members.retain(|m| m.id != target);
        let lobby = held.lobby.clone();
        // Our invite doesn't outlast being shown the door.
        if let Some(p) = s.peers.get_mut(&target) {
            p.invited = None;
        }
        s.send_to(target, &Msg::Kicked { lobby: id.into() });
        s.broadcast(&lobby);
        s.events.push_back(Event::MemberStatus {
            lobby: id.into(),
            member: target,
            status: MemberStatus::Kicked,
        });
        Ok(())
    }

    /// Transfers ownership of lobby `id` to `target` (owner only).
    pub fn promote(&self, id: &str, target: PeerId) -> Result<(), LobbyError> {
        let mut s = self.inner.state.lock();
        let held = s.lobbies.get_mut(id).ok_or(LobbyError::NotFound)?;
        if held.role != Role::Hosting {
            return Err(LobbyError::NotOwner);
        }
        if held.lobby.member(target).is_none() {
            return Err(LobbyError::NotMember);
        }
        if target != self.inner.me {
            held.lobby.owner = target;
            held.sign_for(target);
            held.role = Role::Joined;
        }
        let lobby = held.lobby.clone();
        s.broadcast(&lobby);
        s.events.push_back(Event::MemberStatus {
            lobby: id.into(),
            member: target,
            status: MemberStatus::Promoted,
        });
        Ok(())
    }

    /// Lobbies in `namespace` we're in (hosting or joined), most useful for "invite
    /// everyone to where I am".
    pub fn my_lobbies(&self, namespace: &str) -> Vec<Lobby> {
        let s = self.inner.state.lock();
        s.lobbies
            .values()
            .filter(|h| h.role != Role::Joining && h.lobby.namespace == namespace)
            .map(|h| h.lobby.clone())
            .collect()
    }
}
