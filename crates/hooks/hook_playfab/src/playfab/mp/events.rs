use super::search::on_search_done;
use super::*;

// ---- lobby events ----

impl State {
    pub(super) fn lobby_of(&self, id: &str) -> Option<usize> {
        self.lobbies
            .iter()
            .find(|(_, l)| l.id == id && !matches!(l.phase, Phase::Gone))
            .map(|(h, _)| *h)
    }

    pub(super) fn set_view(&mut self, h: usize, view: View) {
        if let Some(l) = self.lobbies.get_mut(&h) {
            let old = std::mem::replace(&mut l.view, Box::new(view));
            self.retired.push(old);
        }
    }

    /// We're in: our attributes go up, the game hears MemberAdded for the members already
    /// there and for us, the completion, then an update naming everything the lobby
    /// holds. As the service does: a game may learn the lobby's properties (the host's
    /// network to connect to) only from that update, and who owns it from MemberAdded.
    pub(super) fn joined(&mut self, lan: &Lan, h: usize, kind: JoinKind, ctx: usize) {
        let Some(l) = self.lobbies.get_mut(&h) else {
            return;
        };
        l.phase = Phase::Joined;
        let _ = lan.update(&l.id, None, &l.member_attrs, &[]);
        let (id, entity, ty) = (l.id.clone(), l.entity.clone(), l.ty.clone());
        let snapshot = lan.lobby(&id).map(|lobby| {
            let view = View::of(&lobby);
            let d = diff(&View::default(), &view);
            (view, d)
        });
        if let Some((_, d)) = &snapshot {
            for (e, t) in d.added.iter().filter(|(e, _)| *e != entity) {
                self.lobby_changes.push(
                    MemberAdded {
                        ty: MEMBER_ADDED,
                        lobby: h,
                        member: key(e, t),
                    },
                    Vec::new(),
                );
            }
        }
        let me = key(&entity, &ty);
        self.lobby_changes.push(
            MemberAdded {
                ty: MEMBER_ADDED,
                lobby: h,
                member: me,
            },
            Vec::new(),
        );
        if kind == JoinKind::Connect {
            let id_c = Box::new(cstring(&id));
            let id_ptr = id_c.as_ptr() as usize;
            self.lobby_changes.push(
                ConnectCompleted {
                    ty: CONNECT_TO_LOBBY_COMPLETED,
                    result: S_OK,
                    new_member: me,
                    lobby_id: id_ptr,
                    ctx,
                    lobby: h,
                },
                vec![id_c],
            );
        } else {
            self.lobby_changes.push(
                JoinCompleted {
                    ty: if kind == JoinKind::Arranged {
                        JOIN_ARRANGED_COMPLETED
                    } else {
                        JOIN_COMPLETED
                    },
                    result: S_OK,
                    member: me,
                    ctx,
                    lobby: h,
                },
                Vec::new(),
            );
        }
        if let Some((view, d)) = snapshot {
            if d.updated() {
                self.push_updated(h, &id, &d);
            }
            self.set_view(h, view);
        }
        log!("pfmp-lan joined lobby {id} as {entity}");
    }

    pub(super) fn join_failed(&mut self, h: usize, kind: JoinKind, ctx: usize, result: i32) {
        let Some(l) = self.lobbies.get_mut(&h) else {
            return;
        };
        l.phase = Phase::Gone;
        let me = key(&l.entity, &l.ty);
        let id = l.id.clone();
        log!("pfmp-lan could not join lobby {id}: {result:#x}");
        if kind == JoinKind::Connect {
            let id_c = Box::new(cstring(&id));
            let id_ptr = id_c.as_ptr() as usize;
            self.lobby_changes.push(
                ConnectCompleted {
                    ty: CONNECT_TO_LOBBY_COMPLETED,
                    result,
                    new_member: me,
                    lobby_id: id_ptr,
                    ctx,
                    lobby: h,
                },
                vec![id_c],
            );
        } else {
            self.lobby_changes.push(
                JoinCompleted {
                    ty: if kind == JoinKind::Arranged {
                        JOIN_ARRANGED_COMPLETED
                    } else {
                        JOIN_COMPLETED
                    },
                    result,
                    member: me,
                    ctx,
                    lobby: h,
                },
                Vec::new(),
            );
        }
        self.lobby_changes.forget.push(h);
    }

    /// We're out of a lobby we were in. `removed` is why, when it's about us (we left,
    /// or were removed); None when the lobby itself went away.
    pub(super) fn gone(
        &mut self,
        h: usize,
        removed: Option<u32>,
        leave_ctx: Option<(usize, usize)>,
    ) {
        let Some(l) = self.lobbies.get_mut(&h) else {
            return;
        };
        let was_in = matches!(l.phase, Phase::Joined);
        l.phase = Phase::Gone;
        let me = key(&l.entity, &l.ty);
        log!("pfmp-lan out of lobby {} ({removed:?})", l.id);
        if let (true, Some(reason)) = (was_in, removed) {
            self.lobby_changes.push(
                MemberRemoved {
                    ty: MEMBER_REMOVED,
                    lobby: h,
                    member: me,
                    reason,
                },
                Vec::new(),
            );
        }
        if let Some((user, ctx)) = leave_ctx {
            self.lobby_changes.push(
                LeaveCompleted {
                    ty: LEAVE_COMPLETED,
                    lobby: h,
                    local_user: user,
                    ctx,
                },
                Vec::new(),
            );
        }
        let why = if removed == Some(LOCAL_LEFT) {
            NO_LOCAL_MEMBERS
        } else {
            LOBBY_DELETED
        };
        self.lobby_changes.push(
            Disconnecting {
                ty: DISCONNECTING,
                lobby: h,
                reason: why,
            },
            Vec::new(),
        );
        self.lobby_changes.push(
            Disconnected {
                ty: DISCONNECTED,
                lobby: h,
            },
            Vec::new(),
        );
        self.lobby_changes.forget.push(h);
    }

    /// Brings the game's snapshot of a lobby in line with the LAN's.
    pub(super) fn reconcile(&mut self, lan: &Lan, h: usize) {
        let Some(l) = self.lobbies.get_mut(&h) else {
            return;
        };
        l.dirty = false;
        if !matches!(l.phase, Phase::Joined) {
            return;
        }
        let Some(lobby) = lan.lobby(&l.id) else {
            return;
        };
        let me = l.entity.clone();
        let new = View::of(&lobby);
        let d = diff(&l.view, &new);
        for (entity, ty) in d.added.iter().filter(|(e, _)| *e != me) {
            log!("pfmp-lan {entity} joined lobby {}", l.id);
            self.lobby_changes.push(
                MemberAdded {
                    ty: MEMBER_ADDED,
                    lobby: h,
                    member: key(entity, ty),
                },
                Vec::new(),
            );
        }
        let id = self.lobbies[&h].id.clone();
        for (entity, ty) in d.removed.iter().filter(|(e, _)| *e != me) {
            log!("pfmp-lan {entity} left lobby {id}");
            self.lobby_changes.push(
                MemberRemoved {
                    ty: MEMBER_REMOVED,
                    lobby: h,
                    member: key(entity, ty),
                    reason: REMOTE_LEFT,
                },
                Vec::new(),
            );
        }
        if d.updated() {
            self.push_updated(h, &id, &d);
        }
        self.set_view(h, new);
    }

    /// Tells the game which parts of a lobby changed; it reads them through PFLobbyGet*.
    pub(super) fn push_updated(&mut self, h: usize, id: &str, d: &Diff) {
        let mut text = Strings::default();
        let search = text.array(&d.search);
        let props = text.array(&d.props);
        let member_keys: Vec<Vec<usize>> =
            d.members.iter().map(|(_, _, k)| text.array(k)).collect();
        let summaries: Vec<MemberUpdateSummary> = d
            .members
            .iter()
            .zip(&member_keys)
            .map(|((e, t, _), k)| MemberUpdateSummary {
                member: key(e, t),
                connection_updated: false,
                count: k.len() as u32,
                keys: ptr_of(k),
            })
            .collect();
        let c = Updated {
            ty: UPDATED,
            lobby: h,
            owner: d.owner,
            max_members: d.max_members,
            access: d.access,
            lock: d.lock,
            search_count: search.len() as u32,
            search_keys: ptr_of(&search),
            lobby_count: props.len() as u32,
            lobby_keys: ptr_of(&props),
            member_count: summaries.len() as u32,
            members: ptr_of(&summaries),
            server: false,
            server_count: 0,
            server_keys: 0,
            server_connection: false,
        };
        trace("lobby updated", || format!("{id} {d:?}"));
        self.lobby_changes.push(
            c,
            vec![
                Box::new(text.owned),
                Box::new(search),
                Box::new(props),
                Box::new(member_keys),
                Box::new(summaries),
            ],
        );
    }
}

pub(super) fn is_local_departure(me: PeerId, member: PeerId, status: MemberStatus) -> bool {
    member == me
        && matches!(
            status,
            MemberStatus::Closed
                | MemberStatus::Kicked
                | MemberStatus::Left
                | MemberStatus::Disconnected
        )
}

pub(super) fn pump(s: &mut State) {
    let Some(lan) = net::lan() else { return };
    joined_connect(s);
    for ev in net::take(Front::PfLobby) {
        match ev {
            Event::JoinDone { lobby, result } => on_join_done(s, lan, &lobby, result),
            Event::SearchDone { search, results } => on_search_done(s, lan, search, results),
            Event::MemberStatus {
                lobby,
                member,
                status,
            } => {
                let Some(h) = s.lobby_of(&lobby) else {
                    continue;
                };
                if is_local_departure(lan.me(), member, status) {
                    let removed = (status == MemberStatus::Kicked).then_some(LOCAL_REMOVED);
                    if matches!(s.lobbies[&h].phase, Phase::Joined) {
                        s.gone(h, removed, None);
                    }
                } else if let Some(l) = s.lobbies.get_mut(&h) {
                    l.dirty = true;
                }
            }
            Event::LobbyUpdated { lobby } | Event::MemberUpdated { lobby, .. } => {
                if let Some(h) = s.lobby_of(&lobby)
                    && let Some(l) = s.lobbies.get_mut(&h)
                {
                    l.dirty = true;
                }
            }
            Event::PeerLeft(_) => {
                for l in s.lobbies.values_mut() {
                    l.dirty = true;
                }
            }
            Event::Invite { from, connect, .. } if connect.starts_with(CONNECT_PREFIX) => {
                on_invite(s, from, &connect);
            }
            _ => {}
        }
    }
    let now = Instant::now();
    let ready: Vec<(usize, String, JoinKind, usize)> = s
        .lobbies
        .iter_mut()
        .filter_map(|(&h, l)| match &mut l.phase {
            Phase::Joining {
                kind,
                ctx,
                first_try,
                ..
            } if first_try.is_some_and(|at| at <= now) => {
                *first_try = None;
                Some((h, l.id.clone(), *kind, *ctx))
            }
            _ => None,
        })
        .collect();
    for (h, id, kind, ctx) in ready {
        match lan.join_by_id(NS, &id) {
            Ok(()) => {}
            Err(peerparty_core::LobbyError::AlreadyIn) => s.joined(lan, h, kind, ctx),
            Err(e) => {
                log!("pfmp-lan join {id}: {e:?}");
                s.join_failed(h, kind, ctx, E_LOBBY_NOT_FOUND);
            }
        }
    }
    let dirty: Vec<usize> = s
        .lobbies
        .iter()
        .filter(|(_, l)| l.dirty)
        .map(|(h, _)| *h)
        .collect();
    for h in dirty {
        s.reconcile(lan, h);
    }
}

pub(super) fn on_join_done(s: &mut State, lan: &Lan, lobby: &str, result: JoinResult) {
    let missing = matches!(result, JoinResult::TimedOut | JoinResult::NotFound);
    let Some((h, kind, ctx, until, create)) = s.lobbies.iter_mut().find_map(|(h, l)| {
        if l.id != lobby {
            return None;
        }
        let Phase::Joining {
            kind,
            ctx,
            until,
            create,
            ..
        } = &mut l.phase
        else {
            return None;
        };
        let taken = if *kind == JoinKind::Arranged && missing {
            create.take()
        } else {
            None
        };
        Some((*h, *kind, *ctx, *until, taken))
    }) else {
        return;
    };
    if result == JoinResult::Ok {
        s.joined(lan, h, kind, ctx);
        return;
    }
    if kind == JoinKind::Arranged && missing {
        if let Some(lobby) = create {
            // Nobody made the arranged lobby: we do.
            match lan.create_lobby(lobby) {
                Ok(_) | Err(peerparty_core::LobbyError::AlreadyIn) => s.joined(lan, h, kind, ctx),
                Err(e) => {
                    log!("pfmp-lan could not create arranged lobby: {e:?}");
                    s.join_failed(h, kind, ctx, E_FAIL);
                }
            }
            return;
        }
        if Instant::now() < until {
            match lan.join_by_id(NS, lobby) {
                Ok(()) => {}
                Err(peerparty_core::LobbyError::AlreadyIn) => s.joined(lan, h, kind, ctx),
                Err(e) => {
                    log!("pfmp-lan join {lobby}: {e:?}");
                    s.join_failed(h, kind, ctx, E_LOBBY_NOT_FOUND);
                }
            }
            return;
        }
    }
    let code = match result {
        JoinResult::Full => E_LOBBY_FULL,
        JoinResult::NotAllowed => E_ACCESSDENIED,
        _ => E_LOBBY_NOT_FOUND,
    };
    s.join_failed(h, kind, ctx, code);
}

pub(super) fn on_invite(s: &mut State, from: PeerId, connect: &str) {
    let listener = s.listening.iter().next().cloned();
    let Some((lid, lty)) = listener else {
        log!(
            "pfmp-lan invite to {connect} arrived, but the game isn't listening for lobby invites"
        );
        return;
    };
    let mut text = Strings::default();
    let connection = text.add(connect);
    let lobby_id = text.add(connect.strip_prefix(CONNECT_PREFIX).unwrap_or(connect));
    log!("pfmp-lan invite from {} to {connect}", api::entity_of(from));
    s.lobby_changes.push(
        InviteReceived {
            ty: INVITE_RECEIVED,
            listener: key(&lid, &lty),
            inviter: key(&api::entity_of(from), ENTITY_TYPE),
            connection,
            lobby_id,
        },
        vec![Box::new(text.owned)],
    );
}
