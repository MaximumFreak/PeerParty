use super::super::sql;
use super::*;
use peerparty_core::redact::RedactedLanAddr;

impl Server {
    // ------------------------------------------------------------ master server

    pub(super) fn lobby_key(&self, id: u64, params: &Params) -> LobbyKey {
        let Some(c) = self.conns.get(&id) else {
            return (AppKey::default(), String::new(), 0);
        };
        let app = c.app.clone().unwrap_or_default();
        let req_ty = param(params, key::LOBBY_TYPE).and_then(Value::as_u8);
        match param(params, key::LOBBY_NAME).and_then(Value::as_str) {
            Some(name) => (app, name.to_owned(), req_ty.unwrap_or(0)),
            // No lobby named: the one the client is in (unless a lobby type was
            // explicitly specified), else the unnamed lobby of the requested type.
            None => c.lobby.clone().filter(|_| req_ty.is_none()).unwrap_or((
                app,
                String::new(),
                req_ty.unwrap_or(0),
            )),
        }
    }

    /// The lobby's visible rooms, joinable first, then full, then closed (Luxon
    /// `Lobby::get_game_list`), at most 500.
    pub(super) fn game_list(&self, lk: &LobbyKey) -> Table {
        self.game_list_where(lk, None)
    }

    /// The lobby's rooms, those an SQL filter passes when there is one (in its order).
    pub(super) fn game_list_where(&self, lk: &LobbyKey, filter: Option<&sql::Filter>) -> Table {
        let rank = |g: &Game| {
            let full = g.max_players > 0 && g.actors.len() >= g.max_players as usize;
            if !g.open {
                2
            } else if full {
                1
            } else {
                0
            }
        };
        let mut rows: Vec<(u8, &String, &Game)> = Vec::new();
        if let Some(l) = self.lobbies.get(lk) {
            let mut gk = (lk.0.clone(), String::new());
            for n in &l.games {
                gk.1.clone_from(n);
                if let Some(g) = self.games.get(&gk)
                    && g.created
                    && g.visible
                    && filter.is_none_or(|f| f.matches(&|c| g.sql_prop(c)))
                {
                    rows.push((rank(g), n, g));
                }
            }
        }
        if rows.is_empty() {
            for (k, l) in &self.lobbies {
                if k.0.0 != lk.0.0 || k.0.1 == lk.0.1 || k.1 != lk.1 || k.2 != lk.2 {
                    continue;
                }
                let mut gk = (k.0.clone(), String::new());
                for n in &l.games {
                    gk.1.clone_from(n);
                    if let Some(g) = self.games.get(&gk)
                        && g.created
                        && g.visible
                        && filter.is_none_or(|f| f.matches(&|c| g.sql_prop(c)))
                    {
                        rows.push((rank(g), n, g));
                    }
                }
            }
        }
        match filter.filter(|f| f.has_order()) {
            Some(f) => rows.sort_by(|a, b| f.compare(&|c| a.2.sql_prop(c), &|c| b.2.sql_prop(c))),
            None => rows.sort_by_key(|r| r.0),
        }
        rows.into_iter()
            .take(MAX_LIST)
            .map(|(_, n, g)| (Value::Str(n.clone()), Value::Hashtable(g.lobby_view())))
            .collect()
    }

    pub(super) fn on_join_lobby(&mut self, id: u64, req: &Request) {
        let Some(app) = self
            .conns
            .get(&id)
            .map(|c| c.app.clone().unwrap_or_default())
        else {
            return;
        };
        let name = param(&req.params, key::LOBBY_NAME)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let ty = param(&req.params, key::LOBBY_TYPE)
            .and_then(Value::as_u8)
            .unwrap_or(0);
        let lk = (app, name, ty);
        if let Some(old) = self.conns.get_mut(&id).and_then(|c| c.lobby.take()) {
            let empty = if let Some(l) = self.lobbies.get_mut(&old) {
                l.members.remove(&id);
                l.members.is_empty() && l.games.is_empty()
            } else {
                false
            };
            if empty {
                self.lobbies.remove(&old);
            }
        }
        const MAX_LOBBIES: usize = 256;
        if !self.lobbies.contains_key(&lk) && self.lobbies.len() >= MAX_LOBBIES {
            return self.respond(
                id,
                resp(
                    op::JOIN_LOBBY,
                    err::SERVER_FORBIDDEN,
                    Some("Too many lobbies"),
                    vec![],
                ),
                0,
                false,
            );
        }
        self.lobbies
            .entry(lk.clone())
            .or_default()
            .members
            .insert(id);
        let Some(c) = self.conns.get_mut(&id) else {
            return;
        };
        c.lobby = Some(lk.clone());
        c.pending_list.clear();
        let addr = RedactedLanAddr::new(c.addr);
        self.log(&format!(
            "photon: {addr} joined lobby '{}' (type {})",
            lk.1, lk.2
        ));
        self.respond(id, resp(op::JOIN_LOBBY, err::OK, None, vec![]), 0, false);
        // Only the default lobby type pushes room lists (SQL lobbies use GetGameList,
        // async-random lobbies have none).
        if ty == 0 {
            let list = self.game_list(&lk);
            let e = EventMsg {
                code: ev::GAME_LIST,
                params: vec![(key::GAME_LIST, Value::Hashtable(list))],
            };
            self.send(id, &Msg::Event(e), 0, true, false);
        }
    }

    pub(super) fn on_leave_lobby(&mut self, id: u64) {
        if let Some(old) = self.conns.get_mut(&id).and_then(|c| c.lobby.take()) {
            let empty = if let Some(l) = self.lobbies.get_mut(&old) {
                l.members.remove(&id);
                l.members.is_empty() && l.games.is_empty()
            } else {
                false
            };
            if empty {
                self.lobbies.remove(&old);
            }
        }
        self.respond(id, resp(op::LEAVE_LOBBY, err::OK, None, vec![]), 0, false);
    }

    pub(super) fn on_get_game_list(&mut self, id: u64, req: &Request) {
        let lk = self.lobby_key(id, &req.params);
        let filter = match param(&req.params, key::SQL_FILTER)
            .and_then(Value::as_str)
            .map(sql::Filter::parse)
        {
            Some(Err(why)) => {
                self.log(&format!("photon: GetGameList SQL filter refused: {why}"));
                return self.respond(
                    id,
                    resp(
                        op::GET_GAME_LIST,
                        err::INVALID_PARAMETERS,
                        Some("Invalid SQL filter"),
                        vec![],
                    ),
                    0,
                    false,
                );
            }
            Some(Ok(f)) => Some(f),
            None => None,
        };
        let list = self.game_list_where(&lk, filter.as_ref());
        self.respond(
            id,
            resp(
                op::GET_GAME_LIST,
                err::OK,
                None,
                vec![(key::GAME_LIST, Value::Hashtable(list))],
            ),
            0,
            false,
        );
    }

    /// Luxon `MasterServer::get_lobby_stats`: player and room counts per lobby.
    pub(super) fn lobby_stats(&self, app: &AppKey, want: impl Fn(&str, u8) -> bool) -> Params {
        let mut keys: Vec<&LobbyKey> = self
            .lobbies
            .keys()
            .filter(|k| &k.0 == app && want(&k.1, k.2))
            .collect();
        keys.sort_by(|a, b| (&a.1, a.2).cmp(&(&b.1, b.2)));
        let (mut names, mut types, mut peers, mut counts) = (
            Vec::with_capacity(keys.len()),
            Vec::with_capacity(keys.len()),
            Vec::with_capacity(keys.len()),
            Vec::with_capacity(keys.len()),
        );
        let mut gk = (app.clone(), String::new());
        for k in keys {
            let Some(l) = self.lobbies.get(k) else {
                continue;
            };
            let mut actor_sum = 0usize;
            let mut created = 0usize;
            for n in &l.games {
                gk.1.clone_from(n);
                if let Some(g) = self.games.get(&gk) {
                    actor_sum += g.actors.len();
                    if g.created {
                        created += 1;
                    }
                }
            }
            names.push(k.1.clone());
            types.push(k.2);
            peers.push((l.members.len() + actor_sum) as i32);
            counts.push(created as i32);
        }
        vec![
            (key::PEER_COUNT, Value::Ints(peers)),
            (key::GAME_COUNT, Value::Ints(counts)),
            (key::LOBBY_TYPE, Value::Bytes(types)),
            (key::LOBBY_NAME, Value::Strs(names)),
        ]
    }

    pub(super) fn on_lobby_stats(&mut self, id: u64, req: &Request) {
        let Some(app) = self
            .conns
            .get(&id)
            .map(|c| c.app.clone().unwrap_or_default())
        else {
            return;
        };
        let names: Option<Vec<&str>> = match param(&req.params, key::LOBBY_NAME) {
            Some(Value::Strs(v)) => Some(v.iter().map(String::as_str).collect()),
            Some(Value::Objects(v)) => v.iter().map(Value::as_str).collect(),
            _ => None,
        };
        let types = param(&req.params, key::LOBBY_TYPE).and_then(Value::as_bytes);
        let params = match names {
            Some(n) => {
                let want: HashSet<(&str, u8)> = n
                    .into_iter()
                    .enumerate()
                    .map(|(i, name)| (name, types.and_then(|t| t.get(i).copied()).unwrap_or(0)))
                    .collect();
                self.lobby_stats(&app, |name, ty| want.contains(&(name, ty)))
            }
            None => self.lobby_stats(&app, |_, _| true),
        };
        self.respond(id, resp(op::LOBBY_STATS, err::OK, None, params), 0, false);
    }

    pub(super) fn on_find_friends(&mut self, id: u64, req: &Request) {
        let Some(app_id) = self
            .conns
            .get(&id)
            .map(|c| c.app.as_ref().map(|a| a.0.as_str()).unwrap_or(""))
        else {
            return;
        };
        let users = param(&req.params, 1)
            .and_then(Value::as_strs)
            .unwrap_or_default();
        let options = param(&req.params, 2).and_then(Value::as_i32).unwrap_or(0);
        let (mut online, mut rooms) = (vec![], vec![]);
        for u in &users {
            let mut is_online = false;
            let mut in_game = None;
            for c in self.conns.values() {
                if &c.user_id == u
                    && c.kill_at.is_none()
                    && c.app.as_ref().is_some_and(|a| a.0 == app_id)
                {
                    is_online = true;
                    if in_game.is_none() && c.actor != 0 && !c.left {
                        in_game = Some(c);
                    }
                }
            }
            online.push(is_online);
            let room = in_game
                .and_then(|c| c.game.as_ref())
                .filter(|gk| {
                    if options & 0x7 == 0 {
                        return true;
                    }
                    let Some(g) = self.games.get(*gk) else {
                        return false;
                    };
                    (options & 0x1 == 0 || g.created)
                        && (options & 0x2 == 0 || g.visible)
                        && (options & 0x4 == 0 || g.open)
                })
                .map(|g| g.1.clone());
            rooms.push(room.unwrap_or_default());
        }
        let r = resp(
            op::FIND_FRIENDS,
            err::OK,
            None,
            vec![(1, Value::Bools(online)), (2, Value::Strs(rooms))],
        );
        self.respond(id, r, 0, false);
    }

    /// Finds a room key by exact `(app_id, app_version, name)` first, then falls back to
    /// any room under the same `app_id` with the same `name` (preferring created rooms).
    /// Some games report different Photon `app_version` strings between copies (e.g. a
    /// fallback version on a fresh save/Steam-init path vs a Steam-decorated version), and
    /// on a local PeerParty Photon server both copies are the same game binary.
    pub(super) fn find_game_key(&self, app: &AppKey, name: &str) -> Option<GameKey> {
        let exact = (app.clone(), name.to_owned());
        if self.games.contains_key(&exact) {
            return Some(exact);
        }
        let mut fallback: Option<GameKey> = None;
        for (k, g) in &self.games {
            if k.0.0 == app.0 && k.1 == name {
                if g.created {
                    return Some(k.clone());
                }
                if fallback.is_none() {
                    fallback = Some(k.clone());
                }
            }
        }
        fallback
    }

    /// Luxon `MasterServer::handle_create_game` / `handle_join_game` /
    /// `handle_join_random_game`: pick or reserve the room, then send the client to
    /// the game server with a token that carries the invitation.
    pub(super) fn on_matchmaking(&mut self, id: u64, req: &Request, now: i64) {
        let code = req.code;
        let Some((app, user, ip, player)) = self.conns.get(&id).map(|c| {
            (
                c.app.clone().unwrap_or_default(),
                c.user_id.clone(),
                c.addr.ip(),
                (self.cfg.player)(c.addr),
            )
        }) else {
            return;
        };
        let mode = param(&req.params, key::JOIN_MODE)
            .and_then(Value::as_u8)
            .unwrap_or(0);
        let lk = self.lobby_key(id, &req.params);
        let requested = param(&req.params, key::GAME_ID)
            .and_then(Value::as_str)
            .map(str::to_owned);
        let expected_users = param(&req.params, key::ADD)
            .and_then(Value::as_strs)
            .unwrap_or_default();
        let fail = |s: &mut Server, ret: i16, why: &str| {
            if let Some(c) = s.conns.get(&id) {
                let addr = RedactedLanAddr::new(c.addr);
                s.log(&format!(
                    "photon: {addr} matchmaking op {code} failed: {why}"
                ));
            }
            s.respond(id, resp(code, ret, Some(why), vec![]), 0, false);
        };
        let gk = match code {
            op::CREATE_GAME => {
                let name = requested.unwrap_or_else(uuid_like);
                if self.find_game_key(&app, &name).is_some() {
                    return fail(
                        self,
                        err::GAME_ID_ALREADY_EXISTS,
                        "A game with the specified id already exist.",
                    );
                }
                if !self.reserve(&lk, &name, now) {
                    return fail(self, err::SERVER_FORBIDDEN, "Server room limit reached");
                }
                (app.clone(), name)
            }
            op::JOIN_GAME => {
                let Some(name) = requested else {
                    return fail(self, err::INVALID_PARAMETERS, "Missing game id");
                };
                let matched = self.find_game_key(&app, &name);
                match matched
                    .as_ref()
                    .and_then(|k| self.games.get(k).map(|g| (k, g)))
                {
                    Some((k, g)) if g.created && mode == JOIN_MODE_REJOIN => {
                        if let Err((ret, why)) = g.validate_rejoin(&user, player) {
                            return fail(self, ret, why);
                        }
                        k.clone()
                    }
                    Some((k, g)) if g.created && mode == JOIN_MODE_JOIN_OR_REJOIN => {
                        if g.validate_rejoin(&user, player).is_err()
                            && let Err((ret, why)) = g.validate_join(&user, ip, now)
                        {
                            return fail(self, ret, why);
                        }
                        k.clone()
                    }
                    Some((k, g)) if g.created => {
                        if let Err((ret, why)) = g.validate_join(&user, ip, now) {
                            return fail(self, ret, why);
                        }
                        k.clone()
                    }
                    // Being created right now: let the game server sort it out.
                    Some((k, _)) if mode == 1 => k.clone(),
                    Some(_) => return fail(self, err::GAME_DOES_NOT_EXIST, "Game does not exist"),
                    None if mode == 1 => {
                        if !self.reserve(&lk, &name, now) {
                            return fail(self, err::SERVER_FORBIDDEN, "Server room limit reached");
                        }
                        (app.clone(), name)
                    }
                    None => return fail(self, err::GAME_DOES_NOT_EXIST, "Game does not exist"),
                }
            }
            _ => {
                let expected = param(&req.params, key::GAME_PROPERTIES)
                    .and_then(Value::as_table)
                    .cloned()
                    .unwrap_or_default();
                // SQL lobbies (type 2) filter with SQL instead of expected properties.
                let filter = match param(&req.params, key::SQL_FILTER)
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .map(sql::Filter::parse)
                {
                    Some(Err(why)) => {
                        return fail(
                            self,
                            err::INVALID_PARAMETERS,
                            &format!("Invalid SQL filter: {why}"),
                        );
                    }
                    Some(Ok(f)) => Some(f),
                    None => None,
                };
                let mm = param(&req.params, key::MATCHMAKING_TYPE)
                    .and_then(Value::as_u8)
                    .unwrap_or(0);
                let mut found: Vec<(GameKey, &Game)> = self
                    .lobbies
                    .get(&lk)
                    .map(|l| {
                        l.games
                            .iter()
                            .filter_map(|n| {
                                let k = (app.clone(), n.clone());
                                self.games.get(&k).map(|g| (k, g))
                            })
                            .filter(|(_, g)| {
                                g.visible
                                    && g.matches(&expected)
                                    && g.validate_join(&user, ip, now).is_ok()
                            })
                            .filter(|(_, g)| {
                                filter
                                    .as_ref()
                                    .is_none_or(|f| f.matches(&|c| g.sql_prop(c)))
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                if found.is_empty() {
                    // Fallback across app_version within the same app_id and lobby.
                    found = self
                        .lobbies
                        .iter()
                        .filter(|(k, _)| {
                            k.0.0 == app.0 && k.0.1 != app.1 && k.1 == lk.1 && k.2 == lk.2
                        })
                        .flat_map(|(k, l)| {
                            l.games.iter().filter_map(|n| {
                                let gk = (k.0.clone(), n.clone());
                                self.games.get(&gk).map(|g| (gk, g))
                            })
                        })
                        .filter(|(_, g)| {
                            g.visible
                                && g.matches(&expected)
                                && g.validate_join(&user, ip, now).is_ok()
                        })
                        .filter(|(_, g)| {
                            filter
                                .as_ref()
                                .is_none_or(|f| f.matches(&|c| g.sql_prop(c)))
                        })
                        .collect();
                }
                // 0 FillRoom: fullest first; 1 SerialMatching: oldest first (list
                // order); 2 RandomMatching.
                let picked = match mm {
                    _ if let Some(f) = filter.as_ref().filter(|f| f.has_order()) => found
                        .iter()
                        .min_by(|a, b| f.compare(&|c| a.1.sql_prop(c), &|c| b.1.sql_prop(c))),
                    0 => pick_max_first_tie(&found, |(_, g)| g.actors.len()),
                    2 if !found.is_empty() => {
                        let b = random_bytes(1).first().copied().unwrap_or(0);
                        let i = b as usize % found.len();
                        found.get(i)
                    }
                    _ => found.first(),
                };
                match picked.map(|(k, _)| k.clone()) {
                    Some(k) => k,
                    None if mode == 1 => {
                        let name = requested.unwrap_or_else(uuid_like);
                        if self.find_game_key(&app, &name).is_some() {
                            return fail(
                                self,
                                err::GAME_ID_ALREADY_EXISTS,
                                "A game with the specified id already exist.",
                            );
                        }
                        if !self.reserve(&lk, &name, now) {
                            return fail(self, err::SERVER_FORBIDDEN, "Server room limit reached");
                        }
                        (app.clone(), name)
                    }
                    None => return fail(self, err::NO_RANDOM_MATCH, "No match found"),
                }
            }
        };
        if gk.0.1 != app.1
            && let Some(c) = self.conns.get(&id)
        {
            let addr = RedactedLanAddr::new(c.addr);
            self.log(&format!(
                "photon: {addr} ({user}) matched room '{}' across app versions ('{}' -> '{}')",
                gk.1, app.1, gk.0.1
            ));
        }
        let name = gk.1.clone();
        if let Some(g) = self.games.get_mut(&gk) {
            const MAX_EXPECTED: usize = 64;
            g.expected.retain(|_, exp| *exp > now);
            for u in expected_users {
                if g.expected.len() >= MAX_EXPECTED && !g.expected.contains_key(&u) {
                    break;
                }
                g.expected.insert(u, now + PENDING_GAME_TTL);
            }
        }
        let Some(token) = self.conns.get(&id).and_then(|c| c.token.clone()) else {
            return;
        };
        if let Some(p) = self.tokens.get_mut(&token) {
            p.invite = Some(gk);
        }
        let Some(c) = self.conns.get(&id) else {
            return;
        };
        let gs = self.address(c, Role::Game);
        let addr = RedactedLanAddr::new(c.addr);
        let verb = match code {
            op::CREATE_GAME => "create",
            op::JOIN_GAME => "join",
            _ => "join random",
        };
        self.log(&format!(
            "photon: {addr} ({user}) {verb} room '{name}' -> game server {gs}"
        ));
        let r = resp(
            code,
            err::OK,
            None,
            vec![
                (key::ADDRESS, Value::Str(gs)),
                (key::TOKEN, Value::Str(token)),
                (key::GAME_ID, Value::Str(name)),
            ],
        );
        self.respond(id, r, 0, false);
    }

    /// A room the master handed out but no game server player has made yet.
    /// Returns `false` if creating the room or lobby would exceed the server cap.
    pub(super) fn reserve(&mut self, lk: &LobbyKey, name: &str, now: i64) -> bool {
        const MAX_GAMES: usize = 256;
        const MAX_LOBBIES: usize = 256;
        let gk = (lk.0.clone(), name.to_owned());
        if !self.games.contains_key(&gk) && self.games.len() >= MAX_GAMES {
            return false;
        }
        if !self.lobbies.contains_key(lk) && self.lobbies.len() >= MAX_LOBBIES {
            return false;
        }
        self.games.insert(gk, Game::new(lk.clone(), now));
        self.lobbies
            .entry(lk.clone())
            .or_default()
            .games
            .insert(name.to_owned());
        true
    }

    pub(super) fn queue_list_change(&mut self, lk: &LobbyKey, name: &str, view: Option<Table>) {
        if lk.2 != 0 {
            return;
        }
        let Some(l) = self.lobbies.get(lk) else {
            return;
        };
        for &m in &l.members {
            if let Some(c) = self.conns.get_mut(&m) {
                c.pending_list.insert(name.to_owned(), view.clone());
            }
        }
    }

    pub(super) fn list_changed(&mut self, gk: &GameKey) {
        let Some(g) = self.games.get(gk) else { return };
        if !g.created {
            return;
        }
        let (lk, view) = (g.lobby.clone(), g.visible.then(|| g.lobby_view()));
        self.queue_list_change(&lk, &gk.1, view);
    }

    /// Event 229 (GameListUpdate) to lobby members with changes; a removed room is
    /// `{251: true}` (Luxon `Lobby::send_game_list_updates`, sent as 229 because the
    /// client handles 229 and 230 the same way).
    pub(super) fn send_list_updates(&mut self) {
        let ids: Vec<u64> = self
            .conns
            .iter()
            .filter(|(_, c)| !c.pending_list.is_empty())
            .map(|(i, _)| *i)
            .collect();
        for id in ids {
            let Some(c) = self.conns.get_mut(&id) else {
                continue;
            };
            let pending = std::mem::take(&mut c.pending_list);
            let list: Table = pending
                .into_iter()
                .map(|(n, v)| {
                    let v =
                        v.unwrap_or_else(|| vec![(Value::Byte(prop::REMOVED), Value::Bool(true))]);
                    (Value::Str(n), Value::Hashtable(v))
                })
                .collect();
            let e = EventMsg {
                code: ev::GAME_LIST_UPDATE,
                params: vec![(key::GAME_LIST, Value::Hashtable(list))],
            };
            self.send(id, &Msg::Event(e), 0, true, false);
        }
    }

    /// Event 226 (AppStats) to master clients, unreliable (Luxon sends it every 5 s).
    pub(super) fn send_app_stats(&mut self) {
        let mut apps: HashMap<AppKey, (i32, i32, i32)> = HashMap::new();
        for (id, c) in &self.conns {
            if self.chat.is_chat(*id) {
                continue;
            }
            if let Some(a) = &c.app {
                let e = apps.entry(a.clone()).or_default();
                match c.role() {
                    Role::Master => e.2 += 1,
                    Role::Game if c.actor != 0 && !c.left => e.0 += 1,
                    _ => {}
                }
            }
        }
        for (k, g) in &self.games {
            if g.created {
                apps.entry(k.0.clone()).or_default().1 += 1;
            }
        }
        let ids: Vec<(u64, AppKey)> = self
            .conns
            .iter()
            .filter_map(|(i, c)| {
                (c.role() == Role::Master && !self.chat.is_chat(*i))
                    .then(|| c.app.clone().map(|app| (*i, app)))
                    .flatten()
            })
            .collect();
        for (id, app) in ids {
            let (players, games, masters) = apps.get(&app).copied().unwrap_or_default();
            let e = EventMsg {
                code: ev::APP_STATS,
                params: vec![
                    (key::PEER_COUNT, Value::Int(players)),
                    (key::GAME_COUNT, Value::Int(games)),
                    (key::MASTER_PEER_COUNT, Value::Int(masters)),
                ],
            };
            self.send(id, &Msg::Event(e), 0, false, false);
        }
    }
}

/// Single-pass max by `score`, keeping the first element on ties (matches stable
/// `sort_by_key(Reverse(score))` followed by `.first()`).
fn pick_max_first_tie<T>(items: &[T], mut score: impl FnMut(&T) -> usize) -> Option<&T> {
    let mut best = items.first()?;
    let mut best_score = score(best);
    for cand in items.iter().skip(1) {
        let s = score(cand);
        if s > best_score {
            best = cand;
            best_score = s;
        }
    }
    Some(best)
}

#[cfg(test)]
mod tests {
    use super::pick_max_first_tie;

    #[test]
    fn fill_room_max_keeps_first_tie() {
        let empty: [(&str, usize); 0] = [];
        assert_eq!(pick_max_first_tie(&empty, |x| x.1), None);

        let single = [("only", 3)];
        assert_eq!(pick_max_first_tie(&single, |x| x.1), Some(&("only", 3)));

        let rooms = [("a", 2), ("b", 5), ("c", 5), ("d", 1), ("e", 5)];
        assert_eq!(pick_max_first_tie(&rooms, |x| x.1), Some(&("b", 5)));
    }

    #[test]
    fn ordered_min_by_keeps_first_tie() {
        let rooms = [("a", 4), ("b", 2), ("c", 2), ("d", 3)];
        let picked = rooms.iter().min_by(|x, y| x.1.cmp(&y.1));
        assert_eq!(picked, Some(&("b", 2)));
    }
}
