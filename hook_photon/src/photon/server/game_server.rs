use super::*;

impl Server {
    // ------------------------------------------------------------ game server

    pub(super) fn gs_fail(&mut self, id: u64, code: u8, ret: i16, why: &str) {
        let addr = self.conns[&id].addr;
        self.log(&format!(
            "photon: game server {addr} op {code} failed: {why}"
        ));
        self.respond(id, resp(code, ret, Some(why), vec![]), 0, false);
    }

    /// Luxon `GameServer::handle_create_game` / `handle_join_game`.
    pub(super) fn on_gs_join(&mut self, id: u64, req: &Request, now: i64) {
        let code = req.code;
        let (invited, user, ip, addr, cur_actor) = {
            let c = &self.conns[&id];
            (
                c.game.clone(),
                c.user_id.clone(),
                c.addr.ip(),
                c.addr,
                if c.left { 0 } else { c.actor },
            )
        };
        if cur_actor != 0 {
            return self.gs_fail(id, code, err::OPERATION_INVALID, "Already in a game");
        }
        let Some(mut gk) = invited else {
            return self.gs_fail(
                id,
                code,
                err::SERVER_FORBIDDEN,
                "Not invited to any game server",
            );
        };
        // A room other than the one the master sent this client to: only one that is
        // already made, which the join checks below then apply to. One only reserved
        // is its creator's to make (taken, its options and master would be another's).
        if let Some(n) = param(&req.params, key::GAME_ID).and_then(Value::as_str)
            && n != gk.1
        {
            let Some(other) = self
                .find_game_key(&gk.0, n)
                .filter(|k| self.games.get(k).is_some_and(|g| g.created))
            else {
                return self.gs_fail(id, code, err::GAME_DOES_NOT_EXIST, "Game does not exist");
            };
            gk = other;
        }
        let player = (self.cfg.player)(addr);
        let mode = param(&req.params, key::JOIN_MODE)
            .and_then(Value::as_u8)
            .unwrap_or(0);
        let Some(g) = self.games.get_mut(&gk) else {
            return self.gs_fail(id, code, err::GAME_DOES_NOT_EXIST, "Game does not exist");
        };
        let create = !g.created && (code == op::CREATE_GAME || code == op::JOIN || mode == 1);
        if g.created && code == op::CREATE_GAME {
            return self.gs_fail(
                id,
                code,
                err::GAME_ID_ALREADY_EXISTS,
                "A game with the specified id already exist.",
            );
        }
        let rejoin = g.created
            && (mode == JOIN_MODE_REJOIN
                || (mode == JOIN_MODE_JOIN_OR_REJOIN && g.validate_rejoin(&user, player).is_ok()));
        let mut joined_props = param(&req.params, key::PLAYER_PROPERTIES)
            .and_then(Value::as_table)
            .cloned()
            .unwrap_or_default();
        let mut option_logs = Vec::new();
        let nr = if rejoin {
            let nr = match g.validate_rejoin(&user, player) {
                Ok(nr) => nr,
                Err((ret, why)) => return self.gs_fail(id, code, ret, why),
            };
            // The same actor, active again, with what it had plus anything sent now.
            let Some(a) = g.actors.iter_mut().find(|a| a.nr == nr) else {
                return self.gs_fail(id, code, err::REJOINER_NOT_FOUND, "Actor not found");
            };
            a.conn = id;
            a.ip = ip;
            a.inactive_until = None;
            if update_fits(&joined_props) {
                let before = a.props.clone();
                for (k, v) in joined_props.drain(..) {
                    table_set(&mut a.props, k, v);
                }
                if !props_fit(&a.props) {
                    a.props = before;
                }
            }
            table_remove(&mut a.props, &Value::Byte(prop::ACTOR_INACTIVE));
            nr
        } else {
            if create {
                g.created = true;
                apply_room_options(g, &req.params, &mut option_logs);
            } else if let Err((ret, why)) = g.validate_join(&user, ip, now) {
                let why = why.to_owned();
                return self.gs_fail(id, code, ret, &why);
            }
            // Next free actor number, 1..=MAX_CONNS, wrapping (supports MaxPlayers > 255).
            let max_actors = MAX_CONNS as i32;
            let mut nr = g.last_actor;
            loop {
                nr = nr % max_actors + 1;
                if g.actor(nr).is_none() {
                    break;
                }
            }
            g.last_actor = nr;
            if g.flags & flag::PUBLISH_USER_ID != 0 {
                table_set(
                    &mut joined_props,
                    Value::Byte(prop::ACTOR_USER_ID),
                    Value::Str(user.clone()),
                );
            }
            g.actors.push(Actor {
                conn: id,
                nr,
                props: joined_props,
                groups: [1, 0, 0, 0],
                user_id: user.clone(),
                ip,
                player,
                inactive_until: None,
            });
            nr
        };
        let props = g.actor(nr).map(|a| a.props.clone()).unwrap_or_default();
        if create || !g.is_active(g.master) {
            g.master = nr;
        }
        g.expected.remove(&user);
        let ids = g.actor_ids();
        let suppress_info = g.flags & flag::SUPPRESS_PLAYER_INFO != 0;
        let others: Table = g
            .actors
            .iter()
            .filter(|a| a.nr != nr && !suppress_info)
            .map(|a| {
                let mut p = a.props.clone();
                if a.inactive_until.is_some() {
                    table_set(&mut p, Value::Byte(prop::ACTOR_INACTIVE), Value::Bool(true));
                }
                (Value::Int(a.nr), Value::Hashtable(p))
            })
            .collect();
        let r = resp(
            code,
            err::OK,
            None,
            vec![
                (key::ACTOR_NR, Value::Int(nr)),
                (key::ACTOR_LIST, Value::Ints(ids.clone())),
                (key::GAME_PROPERTIES, Value::Hashtable(g.props())),
                (key::PLAYER_PROPERTIES, Value::Hashtable(others)),
                (key::GAME_FLAGS, Value::Int(g.flags as i32)),
            ],
        );
        let suppress = g.flags & flag::SUPPRESS_ROOM_EVENTS != 0;
        let joined_groups = g
            .actors
            .iter()
            .find(|a| a.nr == nr)
            .map_or([1, 0, 0, 0], |a| a.groups);
        let cache = g.cache.clone();
        let (count, max) = (g.actors.len(), g.max_players);
        let Some(c) = self.conns.get_mut(&id) else {
            return;
        };
        c.game = Some(gk.clone());
        c.actor = nr;
        c.left = false;
        if super::super::from_this_pc(addr) {
            super::super::joined_locally(&gk.0.0, &gk.1, nr);
        }
        self.publish_room(&gk);
        self.log(&format!(
            "photon: {addr} ({user}) {} room '{}' as actor {nr} ({count}/{} players)",
            if create {
                "created"
            } else if rejoin {
                "rejoined"
            } else {
                "joined"
            },
            gk.1,
            if max == 0 {
                "any".to_string()
            } else {
                max.to_string()
            }
        ));
        for l in option_logs {
            self.log(&l);
        }
        self.respond(id, r, 0, false);
        if !suppress {
            let mut p = vec![
                (key::ACTOR_NR, Value::Int(nr)),
                (key::ACTOR_LIST, Value::Ints(ids)),
            ];
            if !suppress_info {
                p.push((key::PLAYER_PROPERTIES, Value::Hashtable(props)));
            }
            self.deliver(
                &gk,
                0,
                Receivers::All,
                &EventMsg {
                    code: ev::JOIN,
                    params: p,
                },
                0,
                true,
            );
        }
        for e in cache {
            // Newly joined actors start subscribed only to interest group 0;
            // rejoining actors keep their existing group subscriptions.
            if e.group != 0
                && joined_groups[(e.group / 64) as usize] & (1u64 << (e.group % 64)) == 0
            {
                continue;
            }
            let mut p = vec![];
            if e.sender != 0 {
                p.push((key::ACTOR_NR, Value::Int(e.sender)));
            }
            if let Some(d) = e.data {
                p.push((key::DATA, d));
            }
            self.send(
                id,
                &Msg::Event(EventMsg {
                    code: e.code,
                    params: p,
                }),
                e.channel,
                e.reliable,
                false,
            );
        }
        self.list_changed(&gk);
    }

    pub(super) fn on_leave(&mut self, id: u64, req: &Request, now: i64) {
        let Some(c) = self.conns.get_mut(&id) else {
            return;
        };
        let (gk, nr) = (c.game.clone(), c.actor);
        if nr == 0 || c.left {
            return self.gs_fail(id, op::LEAVE, err::OPERATION_INVALID, "Not in a game");
        }
        c.left = true;
        c.actor = 0;
        let comes_back = matches!(
            param(&req.params, key::IS_INACTIVE),
            Some(Value::Bool(true))
        );
        self.respond(id, resp(op::LEAVE, err::OK, None, vec![]), 0, false);
        if let Some(gk) = gk {
            self.actor_gone(&gk, nr, now, comes_back);
        }
    }

    /// An actor's client went: inactive when the room keeps players (PlayerTTL) and
    /// `may_return`, else out of the room.
    pub(super) fn actor_gone(&mut self, gk: &GameKey, nr: i32, now: i64, may_return: bool) {
        let Some(g) = self.games.get_mut(gk) else {
            return;
        };
        if !may_return || g.player_ttl == 0 {
            return self.remove_actor(gk, nr, now);
        }
        let ttl = g.player_ttl;
        let Some(a) = g.actors.iter_mut().find(|a| a.nr == nr) else {
            return;
        };
        a.conn = 0;
        a.inactive_until = Some(if ttl < 0 { i64::MAX } else { now + ttl as i64 });
        let mut fusion_lines = Vec::new();
        let fusion_out = g
            .fusion
            .as_mut()
            .map(|f| f.left(nr, &mut fusion_lines))
            .unwrap_or_default();
        let quantum_out = g
            .quantum
            .as_mut()
            .map(|q| q.left(nr, &mut fusion_lines))
            .unwrap_or_default();
        if !g.has_active_actors() {
            g.keep_until = now + g.empty_ttl.max(0) as i64;
        }
        super::super::left(&gk.0.0, &gk.1, nr);
        for l in fusion_lines {
            (self.cfg.log)(&l);
        }
        (self.cfg.log)(&format!(
            "photon: actor {nr} in room '{}' is inactive ({})",
            gk.1,
            if ttl < 0 {
                "kept until it rejoins".to_string()
            } else {
                format!("may rejoin for {} s", ttl / 1000)
            }
        ));
        self.publish_room(gk);
        let Some(g) = self.games.get_mut(gk) else {
            return;
        };
        let mut p = vec![
            (key::ACTOR_NR, Value::Int(nr)),
            (key::ACTOR_LIST, Value::Ints(g.actor_ids())),
            (key::IS_INACTIVE, Value::Bool(true)),
        ];
        let master_changed = g.master == nr;
        if master_changed
            && let Some(m) = g
                .actors
                .iter()
                .filter(|a| a.inactive_until.is_none())
                .map(|a| a.nr)
                .min()
        {
            g.master = m;
            p.push((key::MASTER_CLIENT_ID, Value::Int(m)));
        }
        if g.flags & flag::SUPPRESS_ROOM_EVENTS == 0 || master_changed {
            self.deliver(
                gk,
                0,
                Receivers::All,
                &EventMsg {
                    code: ev::LEAVE,
                    params: p,
                },
                0,
                true,
            );
        }
        self.send_fusion_protocol(gk, fusion_out);
        self.send_quantum(gk, quantum_out);
        self.list_changed(gk);
    }

    /// Luxon `Game::remove_actor` (+ the cache cleanup Luxon gates on the wrong flag).
    pub(super) fn remove_actor(&mut self, gk: &GameKey, nr: i32, now: i64) {
        let Some(g) = self.games.get_mut(gk) else {
            return;
        };
        let Some(pos) = g.actors.iter().position(|a| a.nr == nr) else {
            return;
        };
        let was_active = g.actors[pos].inactive_until.is_none();
        g.actors.remove(pos);
        let mut fusion_lines = Vec::new();
        let fusion_out = g
            .fusion
            .as_mut()
            .map(|f| f.left(nr, &mut fusion_lines))
            .unwrap_or_default();
        let quantum_out = g
            .quantum
            .as_mut()
            .map(|q| q.left(nr, &mut fusion_lines))
            .unwrap_or_default();
        if g.flags & flag::DELETE_CACHE_ON_LEAVE != 0 {
            g.cache.retain(|e| e.sender != nr);
        }
        let left = g.actors.len();
        super::super::left(&gk.0.0, &gk.1, nr);
        for l in fusion_lines {
            (self.cfg.log)(&l);
        }
        (self.cfg.log)(&format!(
            "photon: actor {nr} left room '{}' ({left} left)",
            gk.1
        ));
        self.publish_room(gk);
        let Some(g) = self.games.get_mut(gk) else {
            return;
        };
        if !g.has_active_actors() {
            if was_active {
                g.keep_until = now + g.empty_ttl.max(0) as i64;
            }
            self.list_changed(gk);
            return;
        }
        let mut p = vec![
            (key::ACTOR_NR, Value::Int(nr)),
            (key::ACTOR_LIST, Value::Ints(g.actor_ids())),
        ];
        let master_changed = g.master == nr;
        if master_changed {
            let active = g
                .actors
                .iter()
                .filter(|a| a.inactive_until.is_none())
                .map(|a| a.nr)
                .min();
            if let Some(next) = active.or_else(|| g.actors.iter().map(|a| a.nr).min()) {
                g.master = next;
                p.push((key::MASTER_CLIENT_ID, Value::Int(g.master)));
            }
        }
        if g.flags & flag::SUPPRESS_ROOM_EVENTS == 0 || master_changed {
            self.deliver(
                gk,
                0,
                Receivers::All,
                &EventMsg {
                    code: ev::LEAVE,
                    params: p,
                },
                0,
                true,
            );
        }
        self.send_fusion_protocol(gk, fusion_out);
        self.send_quantum(gk, quantum_out);
        self.list_changed(gk);
    }

    fn send_fusion_protocol(&mut self, gk: &GameKey, out: super::super::fusion::Out) {
        for (to, msg) in out {
            if fusion_trace() {
                self.log(&format!("photon-trace protocol 0 -> {to}: {}", head(&msg)));
            }
            let e = EventMsg {
                code: super::super::fusion::PROTOCOL_EVENT,
                params: vec![(key::DATA, Value::Bytes(msg))],
            };
            self.deliver(gk, 0, Receivers::Actors(vec![to]), &e, 1, true);
        }
    }

    /// Luxon `GameServer::handle_set_properties`.
    pub(super) fn on_set_properties(&mut self, id: u64, req: &Request) {
        let (gk, me) = {
            let c = &self.conns[&id];
            (c.game.clone(), if c.left { 0 } else { c.actor })
        };
        let code = op::SET_PROPERTIES;
        let Some(gk) = gk.filter(|_| me != 0) else {
            return self.gs_fail(id, code, err::OPERATION_INVALID, "Not in a game");
        };
        let Some(update) = param(&req.params, key::PROPERTIES)
            .and_then(Value::as_table)
            .cloned()
        else {
            return self.gs_fail(id, code, err::INVALID_PARAMETERS, "Missing properties");
        };
        let expected = param(&req.params, key::EXPECTED_VALUES)
            .and_then(Value::as_table)
            .cloned();
        let target = param(&req.params, key::ACTOR_NR)
            .and_then(Value::as_i32)
            .unwrap_or(0);
        let Some(g) = self.games.get_mut(&gk) else {
            return;
        };
        let mut list = false;
        if target != 0 {
            let delete_null = g.flags & flag::DELETE_NULL_PROPS != 0;
            let Some(a) = g.actors.iter_mut().find(|a| a.nr == target) else {
                return self.gs_fail(id, code, err::INVALID_PARAMETERS, "No such actor");
            };
            if let Some(exp) = &expected {
                let ok = exp
                    .iter()
                    .all(|(k, v)| table_get(&a.props, k).map_or(v.is_null(), |h| same(h, v)));
                if !ok {
                    return self.gs_fail(
                        id,
                        code,
                        err::INVALID_PARAMETERS,
                        "Expected properties don't match",
                    );
                }
            }
            if !update_fits(&update) {
                return self.gs_fail(id, code, err::INVALID_PARAMETERS, "Too many properties");
            }
            // An actor's user id and inactive mark are the server's; its name is its own.
            // Other actors' game properties stay open to everyone, as in Photon.
            let owned = |k: &Value| {
                matches!(k, Value::Byte(prop::ACTOR_USER_ID | prop::ACTOR_INACTIVE))
                    || (target != me && matches!(k, Value::Byte(prop::ACTOR_NAME)))
            };
            if update.iter().any(|(k, _)| owned(k)) {
                return self.gs_fail(
                    id,
                    code,
                    err::INVALID_PARAMETERS,
                    "That property can't be set",
                );
            }
            let before = a.props.clone();
            for (k, v) in &update {
                if v.is_null() && delete_null {
                    table_remove(&mut a.props, k);
                } else {
                    table_set(&mut a.props, k.clone(), v.clone());
                }
            }
            if !props_fit(&a.props) {
                a.props = before;
                return self.gs_fail(id, code, err::INVALID_PARAMETERS, "Too many properties");
            }
        } else {
            if let Some(exp) = &expected
                && !g.matches(exp)
            {
                return self.gs_fail(
                    id,
                    code,
                    err::INVALID_PARAMETERS,
                    "Expected properties don't match",
                );
            }
            if !update_fits(&update) {
                return self.gs_fail(id, code, err::INVALID_PARAMETERS, "Too many properties");
            }
            // Sized before anything is applied: a refused update must not leave the room's
            // own settings (max players, open, master...) changed behind the error.
            if !props_fit(&g.custom_after(&update)) {
                return self.gs_fail(id, code, err::INVALID_PARAMETERS, "Too many properties");
            }
            let (changed, hidden) = g.apply(&update);
            list = changed || hidden;
        }
        let to_all = g.flags & flag::BROADCAST_PROPS_TO_ALL != 0 || expected.is_some();
        self.respond(id, resp(code, err::OK, None, vec![]), 0, false);
        if list {
            self.list_changed(&gk);
        }
        let e = EventMsg {
            code: ev::PROPERTIES_CHANGED,
            params: vec![
                (key::TARGET_ACTOR, Value::Int(target)),
                (key::PROPERTIES, Value::Hashtable(update)),
                (key::ACTOR_NR, Value::Int(me)),
            ],
        };
        self.deliver(
            &gk,
            me,
            if to_all {
                Receivers::All
            } else {
                Receivers::Others
            },
            &e,
            0,
            true,
        );
    }

    /// Makes an active actor the room's master client, as a property change from the
    /// server (Fusion 2.1's plugin does this for a Shared mode peer's request).
    pub(super) fn set_master(&mut self, gk: &GameKey, nr: i32) {
        let Some(g) = self.games.get_mut(gk) else {
            return;
        };
        if g.master == nr
            || !g
                .actors
                .iter()
                .any(|a| a.nr == nr && a.inactive_until.is_none())
        {
            return;
        }
        g.master = nr;
        (self.cfg.log)(&format!(
            "photon: actor {nr} is the master client of room '{}' now",
            gk.1
        ));
        let e = EventMsg {
            code: ev::PROPERTIES_CHANGED,
            params: vec![
                (key::TARGET_ACTOR, Value::Int(0)),
                (
                    key::PROPERTIES,
                    Value::Hashtable(vec![(Value::Byte(prop::MASTER_CLIENT_ID), Value::Int(nr))]),
                ),
                (key::ACTOR_NR, Value::Int(0)),
            ],
        };
        self.deliver(gk, 0, Receivers::All, &e, 0, true);
    }

    /// Photon `GetProperties` (op 251): returns game and/or actor properties, optionally
    /// filtered by key list and actor list.
    pub(super) fn on_get_properties(&mut self, id: u64, req: &Request) {
        let (gk, me) = {
            let c = &self.conns[&id];
            (c.game.clone(), if c.left { 0 } else { c.actor })
        };
        let code = op::GET_PROPERTIES;
        let Some(gk) = gk.filter(|_| me != 0) else {
            return self.gs_fail(id, code, err::OPERATION_INVALID, "Not in a game");
        };
        let Some(g) = self.games.get(&gk) else {
            return self.gs_fail(id, code, err::GAME_DOES_NOT_EXIST, "Game does not exist");
        };
        let prop_type = param(&req.params, key::PROPERTIES)
            .and_then(Value::as_u8)
            .unwrap_or(3);
        let mut out = Vec::new();
        if prop_type & 1 != 0 {
            let gp = if let Some(keys) =
                param(&req.params, key::GAME_PROPERTIES).and_then(prop_filter_keys)
            {
                let mut t = Vec::new();
                for k in &keys {
                    if let Some(v) = g.prop(k) {
                        table_set(&mut t, k.clone(), v);
                    }
                }
                t
            } else {
                g.props()
            };
            out.push((key::GAME_PROPERTIES, Value::Hashtable(gp)));
        }
        if prop_type & 2 != 0 {
            let actor_filter = param(&req.params, key::ACTOR_LIST).and_then(Value::as_ints);
            let key_filter = param(&req.params, key::PLAYER_PROPERTIES).and_then(prop_filter_keys);
            let mut actors = Vec::new();
            for a in &g.actors {
                if actor_filter.as_ref().is_some_and(|l| !l.contains(&a.nr)) {
                    continue;
                }
                let mut full = a.props.clone();
                if a.inactive_until.is_some() {
                    table_set(
                        &mut full,
                        Value::Byte(prop::ACTOR_INACTIVE),
                        Value::Bool(true),
                    );
                }
                let ap = if let Some(keys) = &key_filter {
                    let mut t = Vec::new();
                    for k in keys {
                        if let Some(v) = table_get(&full, k) {
                            table_set(&mut t, k.clone(), v.clone());
                        }
                    }
                    t
                } else {
                    full
                };
                actors.push((Value::Int(a.nr), Value::Hashtable(ap)));
            }
            out.push((key::PLAYER_PROPERTIES, Value::Hashtable(actors)));
        }
        self.respond(id, resp(code, err::OK, None, out), 0, false);
    }

    /// Luxon `GameServer::handle_change_groups`: an empty array means every group.
    pub(super) fn on_change_groups(&mut self, id: u64, req: &Request) {
        let (gk, me) = {
            let c = &self.conns[&id];
            (c.game.clone(), if c.left { 0 } else { c.actor })
        };
        if me == 0 {
            return self.gs_fail(
                id,
                op::CHANGE_GROUPS,
                err::OPERATION_INVALID,
                "Not in a game",
            );
        }
        if let Some(a) = gk
            .and_then(|gk| self.games.get_mut(&gk))
            .and_then(|g| g.actors.iter_mut().find(|a| a.nr == me))
        {
            match param(&req.params, key::REMOVE).and_then(Value::as_bytes) {
                Some([]) => a.groups = [1, 0, 0, 0],
                Some(list) => {
                    for g in list.iter().filter(|g| **g != 0) {
                        a.groups[(*g / 64) as usize] &= !(1u64 << (*g % 64));
                    }
                }
                None => {}
            }
            match param(&req.params, key::ADD).and_then(Value::as_bytes) {
                Some([]) => a.groups = [u64::MAX; 4],
                Some(list) => {
                    for g in list {
                        a.groups[(*g / 64) as usize] |= 1u64 << (*g % 64);
                    }
                }
                None => {}
            }
        }
        self.respond(id, resp(op::CHANGE_GROUPS, err::OK, None, vec![]), 0, false);
    }

    /// Luxon `GameServer::handle_raise_event` and its event-cache rules.
    pub(super) fn on_raise_event(
        &mut self,
        id: u64,
        req: Request,
        channel: u8,
        reliable: bool,
        now: i64,
    ) {
        let (gk, me) = {
            let c = &self.conns[&id];
            (c.game.clone(), if c.left { 0 } else { c.actor })
        };
        let Some(gk) = gk.filter(|_| me != 0) else {
            return;
        };
        let code = param(&req.params, key::CODE)
            .and_then(Value::as_u8)
            .unwrap_or(0);
        let fusion = code == super::super::fusion::RELAY_EVENT
            || code == super::super::fusion::PROTOCOL_EVENT;
        if trace() || (fusion && fusion_trace()) {
            let to = param(&req.params, key::ACTOR_LIST).and_then(Value::as_ints);
            let data = match param(&req.params, key::DATA) {
                Some(Value::Bytes(b)) => head(b),
                Some(v) => format!("{v:?}").chars().take(160).collect(),
                None => "-".into(),
            };
            self.log(&format!(
                "photon-trace event {code} from {me} to {to:?}: {data}"
            ));
        }
        if code > 220 {
            if channel == 0 {
                self.gs_fail(
                    id,
                    op::RAISE_EVENT,
                    err::OPERATION_INVALID,
                    "Event codes above 220 are reserved",
                );
            }
            return;
        }
        let data = param(&req.params, key::DATA)
            .cloned()
            .filter(|d| !d.is_null());
        let cache_op = param(&req.params, key::CACHE)
            .and_then(Value::as_u8)
            .unwrap_or(0);
        let targets = param(&req.params, key::ACTOR_LIST).and_then(Value::as_ints);
        let group = param(&req.params, key::GROUP)
            .and_then(Value::as_u8)
            .unwrap_or(0);
        let receivers = param(&req.params, key::RECEIVER_GROUP)
            .and_then(Value::as_u8)
            .unwrap_or(0);
        // Photon Quantum deterministic plugin (actor 0): protocol (100), simulation (101),
        // and input (102/103) events. Clients send event 100 to actor 0 and events 101/102
        // with no explicit target list (intercepted server-side by DeterministicPlugin).
        // Rooms that omit the plugin name in CreateGame auto-attach on a valid Join.
        let mut targets = targets;
        if (super::super::quantum::PROTOCOL_EVENT..=super::super::quantum::VERIFIED_INPUT_EVENT)
            .contains(&code)
        {
            let targets_zero = targets.as_ref().is_some_and(|t| t.contains(&0));
            let mut quantum_handled = false;
            let mut quantum_out = Vec::new();
            let mut quantum_lines = Vec::new();
            if let (Some(g), Some(Value::Bytes(bytes))) = (self.games.get_mut(&gk), data.as_ref()) {
                if g.quantum.is_none()
                    && g.fusion.is_none()
                    && code == super::super::quantum::PROTOCOL_EVENT
                    && targets_zero
                {
                    match super::super::quantum::probe_event_100(bytes) {
                        super::super::quantum::Probe::SupportedJoin { version } => {
                            quantum_lines.push(format!(
                                "photon: auto-attached Quantum deterministic plugin to room '{}' (protocol {version})",
                                gk.1
                            ));
                            g.quantum = Some(super::super::quantum::Plugin::new());
                        }
                        super::super::quantum::Probe::UnsupportedVersion { version } => {
                            quantum_lines.push(format!(
                                "gap: photon room '{}' got Photon Quantum protocol event {code} (version '{version}', only 1.2.x and 3.x are currently implemented; {})",
                                gk.1,
                                head(bytes)
                            ));
                            quantum_handled = true;
                        }
                        super::super::quantum::Probe::NotQuantum => {}
                    }
                }
                if let Some(plugin) = g.quantum.as_mut() {
                    quantum_out = plugin.handle(me, code, bytes, now, &mut quantum_lines);
                    quantum_handled = true;
                }
            }
            for l in quantum_lines {
                self.log(&l);
            }
            if !quantum_out.is_empty() {
                self.send_quantum(&gk, quantum_out);
            }
            if quantum_handled {
                let rest: Vec<i32> = targets
                    .take()
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|a| *a != 0)
                    .collect();
                if rest.is_empty() {
                    return;
                }
                targets = Some(rest);
            }
        }
        // Fusion Shared mode: relayed connection packets to the plugin (actor 0) go to
        // PeerParty's Shared server.
        if code == super::super::fusion::RELAY_EVENT
            && targets.as_ref().is_some_and(|t| t.contains(&0))
        {
            let Some(g) = self.games.get_mut(&gk) else {
                return;
            };
            let (players, master) = (g.max_players.max(0) as usize, g.master);
            if let (Some(plugin), Some(Value::Bytes(bytes))) = (g.fusion.as_mut(), data.as_ref()) {
                let mut lines = Vec::new();
                let out = plugin.relay(me, bytes, now, players, master, &mut lines);
                for l in lines {
                    self.log(&l);
                }
                self.send_relay(&gk, out);
                let rest: Vec<i32> = targets
                    .take()
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|a| *a != 0)
                    .collect();
                if rest.is_empty() {
                    return;
                }
                targets = Some(rest);
            } else if g.fusion.is_none() {
                let payload = match data.as_ref() {
                    Some(Value::Bytes(b)) => head(b),
                    Some(v) => format!("{v:?}").chars().take(120).collect(),
                    None => "none".into(),
                };
                self.log(&format!(
                    "gap: photon room '{}' got Fusion relay event {code} for actor 0 from actor {me} with no Fusion plugin attached ({payload})",
                    gk.1
                ));
            }
        }
        // Fusion's protocol messages to its plugin (actor 0) are answered here.
        if code == super::super::fusion::PROTOCOL_EVENT
            && targets.as_ref().is_some_and(|t| t.contains(&0))
        {
            let Some(g) = self.games.get_mut(&gk) else {
                return;
            };
            if let (Some(plugin), Some(Value::Bytes(bytes))) = (g.fusion.as_mut(), data.as_ref()) {
                let mut lines = Vec::new();
                let unique = || {
                    let mut id = [0u8; 8];
                    id.copy_from_slice(&random_bytes(8));
                    id[7] |= 1;
                    id
                };
                let out = plugin.handle(me, bytes, unique, &mut lines);
                let master_request = plugin.take_master_request();
                for l in lines {
                    self.log(&l);
                }
                self.send_fusion_protocol(&gk, out);
                if let Some(nr) = master_request {
                    self.set_master(&gk, nr);
                }
                let rest: Vec<i32> = targets
                    .take()
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|a| *a != 0)
                    .collect();
                if rest.is_empty() {
                    return;
                }
                targets = Some(rest);
            } else if g.fusion.is_none() {
                let payload = match data.as_ref() {
                    Some(Value::Bytes(b)) => head(b),
                    Some(v) => format!("{v:?}").chars().take(120).collect(),
                    None => "none".into(),
                };
                self.log(&format!(
                    "gap: photon room '{}' got Fusion protocol event {code} for actor 0 from actor {me} with no Fusion plugin attached ({payload})",
                    gk.1
                ));
            }
        }
        let Some(g) = self.games.get_mut(&gk) else {
            return;
        };
        match cache_op {
            1 if targets.is_none() && receivers != 2 => {
                // Legacy PUN Classic MergeCache: merge into existing (code, sender == me)
                // entry if present (merging Hashtables when both are Hashtables), else add.
                let total_bytes: usize = g.cache.iter().map(|e| e.weight).sum();
                if let Some(pos) = g
                    .cache
                    .iter()
                    .position(|e| e.code == code && e.sender == me && e.group == group)
                {
                    let delete_null = g.flags & flag::DELETE_NULL_PROPS != 0;
                    let old_weight = g.cache[pos].weight;
                    let merged = match (&g.cache[pos].data, &data) {
                        (Some(Value::Hashtable(existing)), Some(Value::Hashtable(incoming))) => {
                            let mut table = existing.clone();
                            for (k, v) in incoming {
                                if v.is_null() && delete_null {
                                    table_remove(&mut table, k);
                                } else {
                                    table_set(&mut table, k.clone(), v.clone());
                                }
                            }
                            Some(Value::Hashtable(table))
                        }
                        _ => data.clone(),
                    };
                    let new_weight = merged.as_ref().map_or(0, Value::weight);
                    if total_bytes.saturating_sub(old_weight) + new_weight <= CACHE_BYTES {
                        let entry = &mut g.cache[pos];
                        entry.data = merged;
                        entry.weight = new_weight;
                        entry.channel = channel;
                        entry.reliable = true;
                    }
                } else {
                    let weight = data.as_ref().map_or(0, Value::weight);
                    if g.cache.len() < CACHE_EVENTS && total_bytes + weight <= CACHE_BYTES {
                        let slice = param(&req.params, key::CACHE_SLICE_INDEX)
                            .and_then(Value::as_i32)
                            .unwrap_or(g.cache_slice);
                        g.cache.push(Cached {
                            code,
                            sender: me,
                            data: data.clone(),
                            weight,
                            channel,
                            reliable: true,
                            slice,
                            group,
                        });
                    }
                }
            }
            2 if targets.is_none() && receivers != 2 => {
                // Legacy PUN Classic ReplaceCache: replace all (code, sender == me, group) entries.
                g.cache
                    .retain(|e| !(e.code == code && e.sender == me && e.group == group));
                let weight = data.as_ref().map_or(0, Value::weight);
                if g.cache.len() < CACHE_EVENTS
                    && g.cache.iter().map(|e| e.weight).sum::<usize>() + weight <= CACHE_BYTES
                {
                    let slice = param(&req.params, key::CACHE_SLICE_INDEX)
                        .and_then(Value::as_i32)
                        .unwrap_or(g.cache_slice);
                    g.cache.push(Cached {
                        code,
                        sender: me,
                        data: data.clone(),
                        weight,
                        channel,
                        reliable: true,
                        slice,
                        group,
                    });
                }
            }
            3 => {
                // Legacy PUN Classic RemoveCache: remove cached events by (code, sender == me, group);
                // code 0 matches any event code from this sender in that group. Does not broadcast.
                g.cache.retain(|e| {
                    !(e.sender == me && e.group == group && (code == 0 || e.code == code))
                });
                return;
            }
            6 => {
                // RemoveFromRoomCache: by code (0 = any), sender list and data subset.
                g.cache.retain(|e| {
                    let code_hit = code == 0 || e.code == code;
                    let sender_hit = targets.as_ref().is_none_or(|t| t.contains(&e.sender));
                    let data_hit = match (&data, &e.data) {
                        (None, _) => true,
                        (Some(Value::Hashtable(want)), Some(Value::Hashtable(have))) => want
                            .iter()
                            .all(|(k, v)| table_get(have, k).is_some_and(|h| same(h, v))),
                        (Some(want), Some(have)) => same(want, have),
                        (Some(_), None) => false,
                    };
                    !(code_hit && sender_hit && data_hit)
                });
                return;
            }
            7 => {
                let ids = g.actor_ids();
                g.cache.retain(|e| e.sender == 0 || ids.contains(&e.sender));
                return;
            }
            10 => {
                // SliceIncreaseIndex.
                g.cache_slice = g.cache_slice.saturating_add(1);
                return;
            }
            11 => {
                // SliceSetIndex.
                if let Some(idx) =
                    param(&req.params, key::CACHE_SLICE_INDEX).and_then(Value::as_i32)
                {
                    g.cache_slice = idx;
                }
                return;
            }
            12 => {
                // SlicePurgeIndex.
                let idx = param(&req.params, key::CACHE_SLICE_INDEX)
                    .and_then(Value::as_i32)
                    .unwrap_or(g.cache_slice);
                g.cache.retain(|e| e.slice != idx);
                return;
            }
            13 => {
                // SlicePurgeUpToIndex.
                let idx = param(&req.params, key::CACHE_SLICE_INDEX)
                    .and_then(Value::as_i32)
                    .unwrap_or(g.cache_slice);
                g.cache.retain(|e| e.slice > idx);
                return;
            }
            4 | 5 if targets.is_none() && receivers != 2 => {
                // Past the limits the event still goes to who is here, and isn't kept
                // for who comes later.
                let weight = data.as_ref().map_or(0, Value::weight);
                if g.cache.len() < CACHE_EVENTS
                    && g.cache.iter().map(|e| e.weight).sum::<usize>() + weight <= CACHE_BYTES
                {
                    let slice = param(&req.params, key::CACHE_SLICE_INDEX)
                        .and_then(Value::as_i32)
                        .unwrap_or(g.cache_slice);
                    g.cache.push(Cached {
                        code,
                        sender: if cache_op == 5 { 0 } else { me },
                        data: data.clone(),
                        weight,
                        channel,
                        reliable: true,
                        slice,
                        group,
                    });
                }
            }
            _ => {}
        }
        let mut params = vec![(key::ACTOR_NR, Value::Int(me))];
        if let Some(d) = data {
            params.push((key::DATA, d));
        }
        let rcv = match (targets, receivers) {
            (Some(t), _) => Receivers::Actors(t),
            (None, 1) => Receivers::All,
            (None, 2) => Receivers::Master,
            _ => Receivers::Others,
        };
        let e = EventMsg { code, params };
        if group != 0 {
            let in_group: Vec<i32> = g
                .actors
                .iter()
                .filter(|a| {
                    a.in_group(group)
                        && match &rcv {
                            Receivers::All => true,
                            Receivers::Others => a.nr != me,
                            Receivers::Master => a.nr == g.master,
                            Receivers::Actors(l) => l.contains(&a.nr),
                        }
                })
                .map(|a| a.nr)
                .collect();
            return self.deliver(&gk, me, Receivers::Actors(in_group), &e, channel, reliable);
        }
        self.deliver(&gk, me, rcv, &e, channel, reliable);
    }

    /// Send one event to room members, encoding it once per protocol version.
    pub(super) fn deliver(
        &mut self,
        gk: &GameKey,
        sender: i32,
        to: Receivers,
        e: &EventMsg,
        channel: u8,
        reliable: bool,
    ) {
        let Some(g) = self.games.get(gk) else { return };
        let conns: Vec<u64> = g
            .actors
            .iter()
            .filter(|a| match &to {
                Receivers::All => true,
                Receivers::Others => a.nr != sender,
                Receivers::Master => a.nr == g.master,
                Receivers::Actors(l) => l.contains(&a.nr),
            })
            .map(|a| a.conn)
            .collect();
        let msg = Msg::Event(e.clone());
        // None: the event can't be put in that protocol (an older one lacks a type it
        // holds); its clients miss it, the others still get it.
        let mut encoded: HashMap<Proto, Option<Vec<u8>>> = HashMap::new();
        for id in conns {
            let Some(c) = self.conns.get_mut(&id) else {
                continue;
            };
            let Some(p) = c.proto else { continue };
            let bytes = encoded
                .entry(p)
                .or_insert_with(|| match p.encode(&msg, None) {
                    Ok(b) => Some(b),
                    Err(err) => {
                        (self.cfg.log)(&format!(
                            "photon: couldn't encode event {} for {p:?} clients: {err}",
                            e.code
                        ));
                        None
                    }
                });
            if let Some(b) = bytes {
                c.enet.send(channel, b, reliable, false);
            }
        }
    }
}

/// Extracts a list of property keys from a `GetProperties` filter parameter.
fn prop_filter_keys(v: &Value) -> Option<Vec<Value>> {
    match v {
        Value::Strs(s) => Some(s.iter().map(|x| Value::Str(x.clone())).collect()),
        Value::Objects(o) => Some(o.clone()),
        Value::Bytes(b) => Some(b.iter().map(|x| Value::Byte(*x)).collect()),
        Value::Ints(i) => Some(i.iter().map(|x| Value::Int(*x)).collect()),
        _ => None,
    }
}

/// A game property key that lands in `Game::custom`, not one of the room's own settings
/// (`Game::apply` takes those, or ignores them when their value has the wrong type).
pub(super) fn is_custom(k: &Value) -> bool {
    !matches!(
        k,
        Value::Null
            | Value::Byte(
                prop::MAX_PLAYERS
                    | prop::MAX_PLAYERS_INT
                    | prop::IS_VISIBLE
                    | prop::IS_OPEN
                    | prop::PLAYER_TTL
                    | prop::EMPTY_ROOM_TTL
                    | prop::MASTER_CLIENT_ID
                    | prop::LOBBY_PROPERTIES
                    | prop::PLAYER_COUNT
                    | prop::REMOVED
            )
    )
}

/// Room options the creating client sends (LoadBalancingPeer `RoomOptionsToOpParameters`).
fn apply_room_options(g: &mut Game, p: &Params, log: &mut Vec<String>) {
    let mut flags = flag::CHECK_USER_ON_JOIN | flag::DELETE_CACHE_ON_LEAVE;
    if let Some(false) = param(p, key::CLEANUP_CACHE_ON_LEAVE).and_then(Value::as_bool) {
        flags &= !flag::DELETE_CACHE_ON_LEAVE;
    }
    if let Some(b) = param(p, key::CHECK_USER_ON_JOIN).and_then(Value::as_bool)
        && !b
    {
        flags &= !flag::CHECK_USER_ON_JOIN;
    }
    if param(p, key::SUPPRESS_ROOM_EVENTS).and_then(Value::as_bool) == Some(true) {
        flags |= flag::SUPPRESS_ROOM_EVENTS;
    }
    if param(p, key::PUBLISH_USER_ID).and_then(Value::as_bool) == Some(true) {
        flags |= flag::PUBLISH_USER_ID;
    }
    if let Some(f) = param(p, key::GAME_FLAGS).and_then(Value::as_i32) {
        flags = f as u32;
    }
    g.flags = flags;
    if let Some(plugins) = param(p, key::PLUGINS).and_then(Value::as_strs) {
        if let Some(name) = plugins
            .iter()
            .find(|n| super::super::fusion::is_plugin_name(n))
        {
            if name != super::super::fusion::PLUGIN_NAME && name != "FusionPlugin21" {
                log.push(format!(
                    "gap: photon room requested Fusion plugin '{name}' (PeerParty implements '{}'); attaching with diagnostic logging",
                    super::super::fusion::PLUGIN_NAME
                ));
            }
            g.fusion = Some(super::super::fusion::Plugin::with_name(name.clone()));
        } else if let Some(name) = plugins
            .iter()
            .find(|n| super::super::quantum::is_plugin_name(n))
        {
            log.push(format!(
                "photon: attaching Quantum deterministic plugin for requested plugin '{name}'"
            ));
            g.quantum = Some(super::super::quantum::Plugin::new());
        } else if !plugins.is_empty() {
            log.push(format!(
                "gap: photon room requested unsupported plugin(s): {}",
                plugins.join(", ")
            ));
        }
    }
    if let Some(n) = param(p, key::PLAYER_TTL).and_then(Value::as_i32) {
        g.player_ttl = n;
    }
    if let Some(n) = param(p, key::EMPTY_ROOM_TTL).and_then(Value::as_i32) {
        g.empty_ttl = n.min(EMPTY_ROOM_TTL_MAX);
    }
    if let Some(t) = param(p, key::GAME_PROPERTIES).and_then(Value::as_table) {
        let mut t = t.clone();
        // `249 = false` inside the room props is the old "don't clean up" marker.
        if let Some(pos) = t.iter().position(|(k, _)| *k == Value::Byte(249)) {
            if t[pos].1 == Value::Bool(false) {
                g.flags &= !flag::DELETE_CACHE_ON_LEAVE;
            }
            t.remove(pos);
        }
        g.apply(&t);
    }
}

/// A room name for rooms created without one (Photon uses a GUID string).
pub(super) fn uuid_like() -> String {
    crate::util::encoding::uuid()
}
