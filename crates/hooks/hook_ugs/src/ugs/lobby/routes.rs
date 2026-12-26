use super::*;

/// Lobby's QueryFilter: field, op (CONTAINS, EQ, NE, LT, LE, GT, GE), value.
pub fn passes(view: &Json, filter: &Json) -> bool {
    let field = filter.get("field").as_str().unwrap_or_default();
    let op = filter
        .get("op")
        .as_str()
        .unwrap_or("EQ")
        .to_ascii_uppercase();
    let want = text(filter, "value");
    let Some(have) = field_value(view, field).filter(|h| !h.is_null()) else {
        return op == "NE";
    };
    let have_text = match &have {
        Json::Str(s) => s.clone(),
        other => other.to_string(),
    };
    use std::cmp::Ordering;
    let ord = if numeric(field) {
        match (have_text.trim().parse::<f64>(), want.trim().parse::<f64>()) {
            (Ok(a), Ok(b)) if a.is_finite() && b.is_finite() => a.partial_cmp(&b),
            _ => None,
        }
    } else if matches!(have, Json::Bool(_)) {
        Some(have_text.cmp(&want.to_ascii_lowercase()))
    } else {
        Some(have_text.as_str().cmp(want.as_str()))
    };
    match op.as_str() {
        "CONTAINS" => have_text.to_lowercase().contains(&want.to_lowercase()),
        "EQ" => ord == Some(Ordering::Equal),
        "NE" => ord != Some(Ordering::Equal),
        "LT" => ord == Some(Ordering::Less),
        "LE" => matches!(ord, Some(Ordering::Less | Ordering::Equal)),
        "GT" => ord == Some(Ordering::Greater),
        "GE" => matches!(ord, Some(Ordering::Greater | Ordering::Equal)),
        _ => false,
    }
}

fn sort(views: &mut [Json], order: &[Json]) {
    if order.is_empty() {
        // Oldest first, so every copy lists the LAN's lobbies the same way.
        views.sort_by_key(|a| text(a, "created"));
        return;
    }
    views.sort_by(|a, b| {
        for o in order {
            let field = o.get("field").as_str().unwrap_or("Created");
            let asc = !matches!(o.get("asc"), Json::Bool(false));
            let (x, y) = (
                field_value(a, field).unwrap_or(Json::Null),
                field_value(b, field).unwrap_or(Json::Null),
            );
            let c = if numeric(field) {
                // Indexed numbers are stored as text (`data_entry`), so read them as `passes` does.
                let num = |j: &Json| {
                    j.as_f64()
                        .or_else(|| j.as_str().and_then(|s| s.trim().parse().ok()))
                        .unwrap_or(0.0)
                };
                num(&x).total_cmp(&num(&y))
            } else {
                x.to_string().cmp(&y.to_string())
            };
            let c = if asc { c } else { c.reverse() };
            if c != std::cmp::Ordering::Equal {
                return c;
            }
        }
        std::cmp::Ordering::Equal
    });
}

/// A private lobby is left out of every LAN search but one for its id or code (so a
/// modified copy can't list it either); anyone with those may join it, as in UGS.
fn permission(meta: &Json) -> peerparty_core::Permission {
    if flag(meta, "isPrivate") {
        peerparty_core::Permission::Unlisted
    } else {
        peerparty_core::Permission::Public
    }
}

/// Lobbies a query or quick join may return: public and unlocked.
fn listed(l: &Lobby) -> bool {
    let m = meta(l);
    !flag(&m, "isPrivate") && !flag(&m, "isLocked")
}

fn query(body: &Json) -> Reply {
    let Some(lan) = net::lan() else {
        return not_found();
    };
    let count = body.get("count").as_f64().unwrap_or(10.0).clamp(1.0, 100.0) as usize;
    let skip = body.get("skip").as_f64().unwrap_or(0.0).max(0.0) as usize;
    let filters = body.get("filter").as_arr();
    let mut views: Vec<Json> = all_lobbies()
        .iter()
        .filter(|l| listed(l))
        .map(|l| {
            let (v, u) = version_of(&l.id);
            with_version(render(l, lan.me()), v, &u)
        })
        .filter(|v| filters.iter().all(|f| passes(v, f)))
        .collect();
    sort(&mut views, body.get("order").as_arr());
    let results: Vec<Json> = views.into_iter().skip(skip).take(count).collect();
    log!("ugs lobby query: {} found", results.len());
    (
        200,
        Json::obj(vec![
            ("results", Json::Arr(results)),
            ("continuationToken", Json::Null),
        ])
        .to_string(),
    )
}

fn parse_max_players(v: &Json) -> Option<u32> {
    let n = v.as_f64()?;
    if n.is_finite() && n.fract() == 0.0 && (1.0..=100.0).contains(&n) {
        Some(n as u32)
    } else {
        None
    }
}

// ---- create and join ----

fn create(body: &Json, id: Option<&str>) -> Reply {
    let Some(lan) = net::lan() else {
        return not_found();
    };
    let name = body
        .get("name")
        .as_str()
        .unwrap_or_default()
        .trim()
        .to_string();
    if name.is_empty() {
        return err(400, VALIDATION, "Validation Error", "a lobby needs a name");
    }
    let Some(max) = parse_max_players(body.get("maxPlayers")) else {
        return err(
            400,
            VALIDATION,
            "Validation Error",
            "maxPlayers must be an integer from 1 to 100",
        );
    };
    let password = body.get("password").as_str().filter(|p| !p.is_empty());
    if password.is_some_and(|p| p.len() < 8 || p.len() > 64) {
        return err(
            400,
            VALIDATION,
            "Validation Error",
            "a password is 8 to 64 characters",
        );
    }
    if let Some(why) =
        bad_data(body.get("data"), true).or_else(|| bad_data(body.get("player").get("data"), false))
    {
        return bad_request(why);
    }
    let now = now_iso();
    let mut l = Lobby::new(NS);
    l.id = id
        .map(str::to_string)
        .unwrap_or_else(|| random_text(22, ID_ALPHABET));
    l.bucket = random_text(6, CODE_ALPHABET);
    l.max_members = max;
    l.join_by_id = true;
    l.host_migration = true;
    let meta = Json::obj(vec![
        ("name", Json::str(name.clone())),
        ("isPrivate", Json::Bool(flag(body, "isPrivate"))),
        ("isLocked", Json::Bool(flag(body, "isLocked"))),
        ("hasPassword", Json::Bool(password.is_some())),
        ("created", Json::str(now.clone())),
    ]);
    l.permission = permission(&meta);
    l.attrs.push(attr_json("ugs", &meta, true));
    if let Some(p) = password {
        l.attrs.push(password_attr(&l.id, p));
    }
    // A null value is kept (the SDK leaves it out); only a null entry is nothing.
    for (k, v) in pairs(body.get("data")) {
        if !v.is_null() {
            let e = data_entry(v, true);
            let public = e.get("visibility").as_str() == Some("public");
            l.attrs.push(attr_json(&format!("d:{k}"), &e, public));
        }
    }
    l.members = vec![Member {
        id: lan.me(),
        attrs: player_attrs(body.get("player"), &now),
    }];
    check_joins(lan);
    match lan.create_lobby(l) {
        Ok(l) => {
            log!(
                "ugs created lobby {} '{name}' code {} for {}",
                l.id,
                l.bucket,
                l.max_members
            );
            match refresh(&l.id) {
                Some(view) => (201, view.to_string()),
                None => not_found(),
            }
        }
        Err(_) => err(
            409,
            ALREADY_EXISTS,
            "Lobby Already Exists",
            "a lobby with this id exists",
        ),
    }
}

fn join_found(target: Lobby, body: &Json) -> Reply {
    let Some(lan) = net::lan() else {
        return not_found();
    };
    let id = target.id.clone();
    if lan.lobby(&id).is_some() {
        return match refresh(&id) {
            Some(v) => (200, v.to_string()),
            None => not_found(),
        };
    }
    // What the public meta says, to answer at once; the host checks again (`join_check`).
    let m = meta(&target);
    if flag(&m, "isLocked") {
        return err(409, LOCKED, "Lobby Locked", "the lobby is locked");
    }
    if target.open_slots() == 0 {
        return err(409, FULL, "Lobby Full", "the lobby is full");
    }
    let password = body.get("password").as_str().unwrap_or_default();
    if flag(&m, "hasPassword") && password.is_empty() {
        return err(
            403,
            BAD_PASSWORD,
            "Incorrect Password",
            "the lobby needs a password",
        );
    }
    if let Some(why) = bad_data(body.get("player").get("data"), false) {
        return bad_request(why);
    }
    check_joins(lan);
    super::super::clear_join(&id);
    match lan.join_with(&target, password) {
        Ok(()) => {}
        Err(LobbyError::AlreadyIn) => {
            return match refresh(&id) {
                Some(v) => (200, v.to_string()),
                None => not_found(),
            };
        }
        Err(_) => return not_found(),
    }
    match super::super::wait_join(&id, JOIN_WAIT) {
        JoinResult::Ok => {}
        JoinResult::Full => return err(409, FULL, "Lobby Full", "the lobby is full"),
        JoinResult::NotAllowed => return err(409, LOCKED, "Lobby Locked", "the host refused"),
        JoinResult::WrongSecret => {
            return err(
                403,
                BAD_PASSWORD,
                "Incorrect Password",
                "the password is wrong",
            );
        }
        JoinResult::NotFound => return not_found(),
        JoinResult::TimedOut => {
            let _ = lan.leave(&id);
            return err(404, NOT_FOUND, "Lobby Not Found", "the host didn't answer");
        }
    }
    let attrs = player_attrs(body.get("player"), &now_iso());
    let _ = lan.update(&id, None, &attrs, &[]);
    log!("ugs joined lobby {id} '{}'", text(&m, "name"));
    match refresh(&id) {
        Some(v) => (200, v.to_string()),
        None => not_found(),
    }
}

fn quick_join(body: &Json) -> Reply {
    let Some(lan) = net::lan() else {
        return not_found();
    };
    let filters = body.get("filter").as_arr();
    let mut candidates: Vec<(Json, Lobby)> = all_lobbies()
        .into_iter()
        .filter(|l| {
            listed(l)
                && l.open_slots() > 0
                && !flag(&meta(l), "hasPassword")
                && l.member(lan.me()).is_none()
        })
        .map(|l| (with_version(render(&l, lan.me()), 1, &now_iso()), l))
        .filter(|(v, _)| filters.iter().all(|f| passes(v, f)))
        .collect();
    candidates.sort_by_key(|a| text(&a.0, "created"));
    for (_, l) in candidates {
        let r = join_found(l, body);
        if r.0 == 200 {
            return r;
        }
    }
    err(
        404,
        NO_OPEN,
        "No Open Lobbies",
        "no lobby on the LAN matches",
    )
}

fn create_or_join(id: &str, body: &Json) -> Reply {
    match find_by_id(id) {
        Some(l) => join_found(l, body),
        None => create(body, Some(id)),
    }
}

// ---- changes ----

fn update(id: &str, body: &Json) -> Reply {
    let Some(lan) = net::lan() else {
        return not_found();
    };
    let Some(mut l) = lan.lobby(id).filter(|l| l.namespace == NS) else {
        return not_found();
    };
    if !lan.is_owner(id) {
        return err(
            403,
            FORBIDDEN,
            "Forbidden",
            "only the host changes the lobby",
        );
    }
    let mut m = meta(&l);
    if let Some(n) = body.get("name").as_str().filter(|n| !n.trim().is_empty()) {
        set(&mut m, "name", Json::str(n.trim()));
    }
    for k in ["isPrivate", "isLocked"] {
        if let Json::Bool(b) = body.get(k) {
            set(&mut m, k, Json::Bool(*b));
        }
    }
    l.permission = permission(&m);
    if let Some(p) = body.get("password").as_str() {
        if !p.is_empty() && (p.len() < 8 || p.len() > 64) {
            return err(
                400,
                VALIDATION,
                "Validation Error",
                "a password is 8 to 64 characters",
            );
        }
        set(&mut m, "hasPassword", Json::Bool(!p.is_empty()));
        if p.is_empty() {
            remove_attr(&mut l.attrs, PASSWORD_KEY);
        } else {
            set_attr(&mut l.attrs, password_attr(id, p));
        }
    }
    if !body.get("maxPlayers").is_null() {
        let Some(n) = parse_max_players(body.get("maxPlayers")) else {
            return err(
                400,
                VALIDATION,
                "Validation Error",
                "maxPlayers must be an integer from 1 to 100",
            );
        };
        // UpdateRequest: "Must be greater than or equal to the current number of players".
        if (n as usize) < l.members.len() {
            return bad_request(format!(
                "maxPlayers can't be below the {} players in the lobby",
                l.members.len()
            ));
        }
        l.max_members = n;
    }
    if let Some(why) = bad_data(body.get("data"), true) {
        return bad_request(why);
    }
    set_attr(&mut l.attrs, attr_json("ugs", &m, true));
    // A null entry removes its key; a null value (left out by the SDK) is kept as null.
    for (k, v) in pairs(body.get("data")) {
        let key = format!("d:{k}");
        if v.is_null() {
            remove_attr(&mut l.attrs, &key);
        } else {
            let e = data_entry(v, true);
            let public = e.get("visibility").as_str() == Some("public");
            set_attr(&mut l.attrs, attr_json(&key, &e, public));
        }
    }
    let new_host = match body
        .get("hostId")
        .as_str()
        .filter(|h| !h.eq_ignore_ascii_case(&player_id(lan.me())))
    {
        Some(host) => match peer_of(host).filter(|p| l.member(*p).is_some()) {
            Some(peer) => Some((host, peer)),
            None => {
                return err(
                    404,
                    PLAYER_NOT_FOUND,
                    "Player Not Found",
                    "no such player in the lobby",
                );
            }
        },
        None => None,
    };
    if lan.update(id, Some(&l), &[], &[]).is_err() {
        return not_found();
    }
    if let Some((host, peer)) = new_host {
        if lan.promote(id, peer).is_err() {
            return err(
                404,
                PLAYER_NOT_FOUND,
                "Player Not Found",
                "no such player in the lobby",
            );
        }
        log!("ugs lobby {id}: host is now {host}");
    }
    match refresh(id) {
        Some(v) => (200, v.to_string()),
        None => not_found(),
    }
}

fn update_player(id: &str, player: &str, body: &Json) -> Reply {
    let Some(lan) = net::lan() else {
        return not_found();
    };
    let Some(l) = lan.lobby(id).filter(|l| l.namespace == NS) else {
        return not_found();
    };
    if !player.eq_ignore_ascii_case(&player_id(lan.me())) {
        return err(
            403,
            FORBIDDEN,
            "Forbidden",
            "players change only their own data",
        );
    }
    let Some(me) = l.member(lan.me()) else {
        return not_found();
    };
    if let Some(why) = bad_data(body.get("data"), false) {
        return bad_request(why);
    }
    let mut setv = Vec::new();
    let mut remove = Vec::new();
    for (k, v) in pairs(body.get("data")) {
        let key = format!("pd:{k}");
        if v.is_null() {
            remove.push(key);
        } else {
            let e = data_entry(v, false);
            let public = e.get("visibility").as_str() == Some("public");
            setv.push(attr_json(&key, &e, public));
        }
    }
    let mut c = jattr(&me.attrs, "c");
    if c.is_null() {
        c = Json::Obj(vec![]);
    }
    let mut c_changed = false;
    for k in ["connectionInfo", "allocationId"] {
        if let Some(s) = body.get(k).as_str() {
            set(&mut c, k, Json::str(s));
            c_changed = true;
        }
    }
    if c_changed {
        setv.push(attr_json("c", &c, false));
    }
    let mut p = jattr(&me.attrs, "p");
    if p.is_null() {
        p = Json::obj(vec![("joined", Json::str(now_iso()))]);
    }
    set(&mut p, "lastUpdated", Json::str(now_iso()));
    setv.push(attr_json("p", &p, true));
    if lan.update(id, None, &setv, &remove).is_err() {
        return not_found();
    }
    match refresh(id) {
        Some(v) => (200, v.to_string()),
        None => not_found(),
    }
}

fn remove_player(id: &str, player: &str) -> Reply {
    let Some(lan) = net::lan() else {
        return not_found();
    };
    if lan.lobby(id).filter(|l| l.namespace == NS).is_none() {
        return not_found();
    }
    if player.eq_ignore_ascii_case(&player_id(lan.me())) {
        forget(id);
        let _ = lan.leave(id);
        log!("ugs left lobby {id}");
        return (204, String::new());
    }
    if !lan.is_owner(id) {
        return err(
            403,
            FORBIDDEN,
            "Forbidden",
            "only the host removes other players",
        );
    }
    match peer_of(player).map(|p| lan.kick(id, p)) {
        Some(Ok(())) => {
            log!("ugs lobby {id}: removed player {player}");
            refresh(id);
            (204, String::new())
        }
        _ => err(
            404,
            PLAYER_NOT_FOUND,
            "Player Not Found",
            "no such player in the lobby",
        ),
    }
}

fn delete(id: &str) -> Reply {
    let Some(lan) = net::lan() else {
        return not_found();
    };
    if lan.lobby(id).filter(|l| l.namespace == NS).is_none() {
        return not_found();
    }
    if !lan.is_owner(id) {
        return err(
            403,
            FORBIDDEN,
            "Forbidden",
            "only the host deletes the lobby",
        );
    }
    forget(id);
    let _ = lan.destroy(id);
    log!("ugs deleted lobby {id}");
    (204, String::new())
}

fn get(id: &str) -> Reply {
    if let Some(v) = refresh(id) {
        return (200, v.to_string());
    }
    let Some(lan) = net::lan() else {
        return not_found();
    };
    match find_by_id(id) {
        Some(l) => (
            200,
            with_version(render(&l, lan.me()), 1, &now_iso()).to_string(),
        ),
        None => not_found(),
    }
}

fn joined(hosted: bool) -> Reply {
    let Some(lan) = net::lan() else {
        return not_found();
    };
    let ids: Vec<Json> = lan
        .my_lobbies(NS)
        .into_iter()
        .filter(|l| !hosted || l.owner == lan.me())
        .map(|l| Json::str(l.id))
        .collect();
    (200, Json::Arr(ids).to_string())
}

fn tokens(id: &str, body: &Json) -> Reply {
    let Some(lan) = net::lan() else {
        return not_found();
    };
    if lan.lobby(id).filter(|l| l.namespace == NS).is_none() {
        return not_found();
    }
    let wanted: Vec<String> = match body {
        Json::Arr(a) => a
            .iter()
            .filter_map(|t| t.get("tokenType").as_str().map(str::to_string))
            .collect(),
        other => other
            .get("tokenType")
            .as_str()
            .map(|s| vec![s.to_string()])
            .unwrap_or_default(),
    };
    let mut out = Vec::new();
    for t in if wanted.is_empty() {
        vec!["wireJoin".to_string()]
    } else {
        wanted
    } {
        let uri = if t == "vivoxJoin" {
            format!("sip:confctl-g-peerparty.{id}@peerparty.invalid")
        } else {
            channel(id)
        };
        out.push((
            t,
            Json::obj(vec![
                ("tokenValue", Json::str("peerparty")),
                ("uri", Json::str(uri)),
            ]),
        ));
    }
    (200, Json::Obj(out).to_string())
}

fn bulk(id: &str, body: &Json) -> Reply {
    let mut last = get(id);
    if let Json::Obj(_) = body.get("lobbyUpdate") {
        last = update(id, body.get("lobbyUpdate"));
        if last.0 != 200 {
            return last;
        }
    }
    // A refused player update is the answer, as a refused lobby update is: not a 200
    // with the change missing.
    for (player, upd) in pairs(body.get("playerUpdates")) {
        last = update_player(id, player, upd);
        if last.0 / 100 != 2 {
            return last;
        }
    }
    for p in body.get("playersToRemove").as_arr() {
        if let Some(p) = p
            .as_str()
            .map(str::to_string)
            .or_else(|| p.get("id").as_str().map(str::to_string))
        {
            last = remove_player(id, &p);
            if last.0 / 100 != 2 {
                return last;
            }
        }
    }
    if !body.get("playersToAdd").as_arr().is_empty() {
        log!(
            "ugs lobby {id}: bulk update's playersToAdd isn't supported (players join themselves on the LAN)"
        );
    }
    match refresh(id) {
        Some(v) => (200, v.to_string()),
        None => last,
    }
}

fn heartbeat(id: &str) -> Reply {
    match net::lan()
        .and_then(|l| l.lobby(id))
        .filter(|l| l.namespace == NS)
    {
        Some(_) => (204, String::new()),
        None => not_found(),
    }
}

/// Lobby's routes (the SDK's base path ends in /v1).
pub fn handle(method: &str, path: &str, body: &Json) -> Reply {
    let p = path.strip_prefix("/v1").unwrap_or(path);
    let segs: Vec<&str> = p
        .trim_matches('/')
        .split('/')
        .filter(|s| !s.is_empty())
        .collect();
    match (method, segs.as_slice()) {
        ("POST", ["create"]) => create(body, None),
        ("POST", ["query"]) => query(body),
        ("POST", ["quickjoin"]) => quick_join(body),
        ("POST", ["joinbycode"]) => {
            let code = body
                .get("lobbyCode")
                .as_str()
                .unwrap_or_default()
                .trim()
                .to_ascii_uppercase();
            if code.is_empty() {
                return err(400, VALIDATION, "Validation Error", "a join code is needed");
            }
            match find_by_code(&code) {
                Some(l) => join_found(l, body),
                None => not_found(),
            }
        }
        ("GET", ["joined"]) => joined(false),
        ("GET", ["hosted"]) => joined(true),
        ("POST", [id, "join"]) => match find_by_id(id) {
            Some(l) => join_found(l, body),
            None => not_found(),
        },
        ("POST", [id, "createorjoin"]) => create_or_join(id, body),
        ("POST", [id, "heartbeat"]) => heartbeat(id),
        ("POST", [id, "reconnect"]) => get(id),
        ("POST", [id, "tokens"]) => tokens(id, body),
        ("POST", [id, "bulkupdate"]) => bulk(id, body),
        ("POST", [id, "players", player]) => update_player(id, player, body),
        ("DELETE", [id, "players", player]) => remove_player(id, player),
        ("GET", [id]) => get(id),
        ("POST", [id]) => update(id, body),
        ("DELETE", [id]) => delete(id),
        _ => err(
            404,
            16404,
            "Not Found",
            "PeerParty doesn't answer this Lobby call",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_max_players_rejects_non_integers_and_non_finite() {
        assert_eq!(parse_max_players(&Json::Num(4.0)), Some(4));
        assert_eq!(parse_max_players(&Json::Num(1.0)), Some(1));
        assert_eq!(parse_max_players(&Json::Num(100.0)), Some(100));
        assert_eq!(parse_max_players(&Json::Num(0.0)), None);
        assert_eq!(parse_max_players(&Json::Num(101.0)), None);
        assert_eq!(parse_max_players(&Json::Num(4.5)), None);
        assert_eq!(parse_max_players(&Json::Num(f64::NAN)), None);
        assert_eq!(parse_max_players(&Json::Num(f64::INFINITY)), None);
        assert_eq!(parse_max_players(&Json::Num(f64::NEG_INFINITY)), None);
    }
}
