use super::*;

pub(super) fn new_server_id(host: PeerId, anonymous: bool) -> u64 {
    let account = u32::from_le_bytes([host.0[4], host.0[5], host.0[6], host.0[7]]) | 1;
    let kind = if anonymous { 4u64 } else { 3 };
    (1u64 << 56) | (kind << 52) | (1u64 << 32) | account as u64
}

/// Whether `id` is the game server SteamID `host` would have, anonymous or not.
pub(super) fn hosted_by(id: u64, host: PeerId) -> bool {
    id == new_server_id(host, false) || id == new_server_id(host, true)
}

pub(super) fn log_on(anonymous: bool) {
    STATE.atomics.server_started.store(true, Ordering::Relaxed);
    let (id, server) = {
        let mut st = crate::steam::lock_sdk(&STATE.inner, "steam.gs.inner");
        let st = &mut *st;
        let server = st.server.get_or_insert_with(Server::default);
        let me = lan().map_or_else(PeerId::random, |l| l.me());
        server.id = new_server_id(me, anonymous);
        server.logged_on = true;
        STATE
            .atomics
            .logged_on_server_id
            .store(server.id, Ordering::Release);
        st.dirty = true;
        (server.id, server.clone())
    };
    publish(&server, listed(&server));
    log!("steam-lan game server logged on as {id} (LAN)");
    crate::steam::inject_server(STEAM_SERVERS_CONNECTED, vec![0]);
    crate::steam::inject_server(GS_POLICY_RESPONSE, bytes(&PolicyResponse { secure: 0 }));
}

pub(super) fn log_off() {
    let advert = {
        let mut st = crate::steam::lock_sdk(&STATE.inner, "steam.gs.inner");
        let was = st.server.as_ref().is_some_and(|s| s.logged_on);
        if let Some(server) = st.server.as_mut() {
            server.logged_on = false;
        }
        STATE
            .atomics
            .logged_on_server_id
            .store(0, Ordering::Release);
        if !was {
            return;
        }
        st.advert.take()
    };
    if let (Some(id), Some(lan)) = (advert, lan()) {
        let _ = lan.destroy(&id);
    }
    *crate::steam::lock_sdk(&STATE.published, "steam.gs.published") = None;
    net::set_presence("steamgs", Vec::new());
    log!("steam-lan game server logged off");
    // k_EResultOK: the game asked for it.
    crate::steam::inject_server(
        STEAM_SERVERS_DISCONNECTED,
        bytes(&Disconnected { result: 1 }),
    );
}

/// Whether our server is listed: logged on, and the game asked for it, or never said
/// either way and has named it (module docs).
pub(super) fn listed(s: &Server) -> bool {
    s.logged_on && s.advertise.unwrap_or(!s.name.trim().is_empty())
}

/// Our server in our presence: its SteamID, game port, name and whether it's listed,
/// when they change.
pub(super) fn publish(s: &Server, listed: bool) {
    if !s.logged_on || s.id == 0 {
        return;
    }
    {
        let mut last = crate::steam::lock_sdk(&STATE.published, "steam.gs.published");
        if let Some((id, port, name, was_listed)) = last.as_ref()
            && *id == s.id
            && *port == s.game_port
            && name == &s.name
            && *was_listed == listed
        {
            return;
        }
        *last = Some((s.id, s.game_port, s.name.clone(), listed));
    }
    let mut kv = vec![(KEY_GS.into(), s.id.to_string())];
    if s.game_port != 0 {
        kv.push((KEY_GS_PORT.into(), s.game_port.to_string()));
    }
    if !s.name.is_empty() {
        kv.push((net::SERVER_NAME_KEY.into(), s.name.clone()));
    }
    if listed {
        kv.push((KEY_GS_LISTED.into(), "1".into()));
    }
    net::set_presence("steamgs", kv);
}

/// The overlay's Join on a player who hosts a game server (and accepting their invite
/// to it): the game is asked to join the server's address the way it listens for that
/// (`hand_server`). False when the game doesn't use Steam, the peer hosts no server, or
/// it is joined through its lobby or rich presence (the invite path takes it then).
pub fn join_server(peer: PeerId) -> bool {
    let Some(address) = server_address(peer) else {
        return false;
    };
    hand_server(peer, &address);
    true
}

/// Where `peer`'s game server is, for a game that joins it through Steam. Also checks
/// any companion server child spawned by `peer`.
pub(super) fn server_address(peer: PeerId) -> Option<String> {
    if !net::fronts().contains(&net::Front::Steam) {
        return None;
    }
    let lan = lan()?;
    server_address_of(lan, peer).or_else(|| {
        net::companions_of(peer)
            .into_iter()
            .find_map(|c| server_address_of(lan, c))
    })
}

pub(super) fn listed_server_address(
    vlan_ip: Option<std::net::Ipv4Addr>,
    game_address: Option<std::net::IpAddr>,
    port: u16,
) -> Option<String> {
    if let Some(vip) = vlan_ip {
        return Some(format!("{vip}:{port}"));
    }
    match game_address {
        Some(std::net::IpAddr::V4(v4)) => Some(format!("{v4}:{port}")),
        _ => None,
    }
}

pub(super) fn server_address_of(lan: &Lan, peer: PeerId) -> Option<String> {
    let presence = lan.presence(peer);
    let get = |key: &str| {
        presence
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    };
    let (Some(_), Some(port)) = (
        get(KEY_GS),
        get(KEY_GS_PORT).and_then(|p| p.parse::<u16>().ok()),
    ) else {
        return None;
    };
    // A listen server's game lets friends in through its lobby (or rich presence): a
    // "join this server" request to it may take the dedicated-server path instead.
    if crate::steam::lan::joined_by_lobby_or_connect(&presence) {
        log!(
            "steam-lan join: {peer} hosts a game server but is in a Steam lobby or gives a connect: asking them to invite us there instead"
        );
        return None;
    }
    if get(KEY_GS_LISTED) == Some("1") {
        let vlan_ip = crate::net::vlan::active()
            .then(|| crate::net::vlan::vlan_ip_for_peer(peer))
            .flatten();
        listed_server_address(vlan_ip, lan.game_address(peer), port)
    } else {
        // Not listed on Steam: reached through another service, at the address its
        // lobby there advertises.
        let a = crate::playfab::api::lobby_address(peer, port);
        if a.is_none() {
            log!(
                "steam-lan join: {peer}'s game server isn't listed on Steam and advertises no address elsewhere"
            );
        }
        a
    }
}

/// How a game is asked to join a server, by the callbacks it listens for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ServerJoin {
    /// Steam's "join this server" (`GameServerChangeRequested_t`), as its friends list
    /// sends for a friend on a server.
    ChangeServer,
    /// A rich presence join (`GameRichPresenceJoinRequested_t`) with `+connect address`,
    /// what Steam passes a game it starts to join a server.
    Connect,
    /// Neither: the game joins a server only from its own server list (or at launch,
    /// from its command line). The player is told to find it there.
    OwnList,
}

pub(super) fn server_join(change_server: bool, connect: bool) -> ServerJoin {
    if change_server {
        ServerJoin::ChangeServer
    } else if connect {
        ServerJoin::Connect
    } else {
        ServerJoin::OwnList
    }
}

/// How long we wait after delivering a synthesized `+connect` rich presence join before
/// concluding the game's callback ignored it and telling the player to use the server list.
pub(super) const CONNECT_JOIN_WAIT: std::time::Duration = std::time::Duration::from_secs(3);

/// A synthesized `+connect` server join awaiting confirmation that the game acted on it.
pub(super) struct PendingJoin {
    pub(super) name: String,
    pub(super) ip: Option<std::net::Ipv4Addr>,
    pub(super) port: u16,
    /// Set on the first game-thread tick after arming so a paused/loading game that hasn't
    /// pumped callbacks yet doesn't time out before receiving the callback.
    pub(super) started: Option<std::time::Instant>,
}

impl PendingJoin {
    pub(super) fn new(name: String, address: &str) -> Self {
        let (ip, port) = parse_ipv4_port(address);
        Self {
            name,
            ip,
            port,
            started: None,
        }
    }

    /// Whether an outbound Winsock destination matches this pending server join.
    /// When the server port is known, requires a port match so PeerParty's own mesh traffic
    /// to the same host IP (on its mesh/discovery ports) never falsely clears the watch.
    pub(super) fn matches_socket(&self, ip: std::net::Ipv4Addr, port: u16) -> bool {
        if self.port != 0 {
            port == self.port
        } else {
            self.ip == Some(ip)
        }
    }

    pub(super) fn expired_at(&mut self, now: std::time::Instant) -> bool {
        let started = *self.started.get_or_insert(now);
        now.saturating_duration_since(started) >= CONNECT_JOIN_WAIT
    }
}

pub(super) fn parse_ipv4_port(address: &str) -> (Option<std::net::Ipv4Addr>, u16) {
    if let Ok(a) = address.parse::<std::net::SocketAddrV4>() {
        return (Some(*a.ip()), a.port());
    }
    let port = address
        .rsplit_once(':')
        .and_then(|(_, p)| p.parse::<u16>().ok())
        .unwrap_or(0);
    (None, port)
}

pub(super) fn arm_pending_join(peer: PeerId, address: &str) {
    // Only arm when Winsock hooks are active; otherwise raw-socket games that act on
    // `+connect` can't be observed and would falsely trigger the browser notice.
    if !crate::net::ipfwd::hooks_connect() {
        return;
    }
    let name = lan()
        .and_then(|l| l.peer_name(peer))
        .unwrap_or_else(|| peer.to_string());
    let mut g = crate::steam::lock_sdk(&STATE.pending_join, "steam.gs.pending_join");
    *g = Some(PendingJoin::new(name, address));
    STATE
        .atomics
        .has_pending_join
        .store(true, Ordering::Release);
}

/// Notes Steam-layer join or server-query activity (GNS, P2P, lobby join, or server browser)
/// so a pending synthesized `+connect` watch is cleared as handled.
pub(crate) fn note_join_activity() {
    if !STATE.atomics.has_pending_join.load(Ordering::Acquire) {
        return;
    }
    let mut g = crate::steam::lock_sdk(&STATE.pending_join, "steam.gs.pending_join");
    if g.take().is_some() {
        STATE
            .atomics
            .has_pending_join
            .store(false, Ordering::Release);
    }
}

/// Notes an outbound Winsock connect/send; clears a pending synthesized `+connect` watch
/// when the destination matches the target server.
pub fn note_join_socket(ip: std::net::Ipv4Addr, port: u16) {
    if !STATE.atomics.has_pending_join.load(Ordering::Acquire) {
        return;
    }
    let mut g = crate::steam::lock_sdk(&STATE.pending_join, "steam.gs.pending_join");
    if g.as_ref().is_some_and(|p| p.matches_socket(ip, port)) {
        g.take();
        STATE
            .atomics
            .has_pending_join
            .store(false, Ordering::Release);
    }
}

/// Checks whether a pending synthesized `+connect` join has timed out with no activity,
/// and if so tells the player to join from the game's server list.
pub(super) fn check_pending_join() {
    if !STATE.atomics.has_pending_join.load(Ordering::Acquire) {
        return;
    }
    let expired = {
        let mut g = crate::steam::lock_sdk(&STATE.pending_join, "steam.gs.pending_join");
        let Some(p) = g.as_mut() else {
            STATE
                .atomics
                .has_pending_join
                .store(false, Ordering::Release);
            return;
        };
        if p.expired_at(std::time::Instant::now()) {
            STATE
                .atomics
                .has_pending_join
                .store(false, Ordering::Release);
            g.take()
        } else {
            None
        }
    };
    if let Some(p) = expired {
        let target =
            p.ip.map(|ip| {
                peerparty_core::inet::redact::RedactedLanAddr::new(std::net::SocketAddr::from((
                    ip, p.port,
                )))
                .to_string()
            })
            .unwrap_or_else(|| format!("port {}", p.port));
        log!(
            "steam-lan join: the game ignored the rich presence join (+connect to {target}) for {}s: telling the player to join from the game's server list",
            CONNECT_JOIN_WAIT.as_secs()
        );
        crate::ipc::note_notice(peerparty_protocol::ipc::Notice::join_in_browser(&p.name));
    }
}

/// Asks the game to join `peer`'s server at `address`.
pub(super) fn hand_server(peer: PeerId, address: &str) {
    let display_addr = address
        .parse::<std::net::SocketAddr>()
        .map(|a| peerparty_core::inet::redact::RedactedLanAddr::new(a).to_string())
        .or_else(|_| {
            address.parse::<std::net::IpAddr>().map(|ip| {
                peerparty_core::inet::redact::RedactedLanAddr::new(std::net::SocketAddr::new(ip, 0))
                    .to_string()
            })
        })
        .unwrap_or_else(|_| {
            peerparty_core::inet::redact::scrub("address", address, std::net::Ipv4Addr::UNSPECIFIED)
                .unwrap_or_else(|| {
                    if peerparty_core::inet::redact::has_address(address) {
                        "<redacted>".to_owned()
                    } else {
                        address.to_owned()
                    }
                })
        });
    match server_join(
        crate::steam::delivers(GAME_SERVER_CHANGE_REQUESTED),
        crate::steam::lan::takes_joins(),
    ) {
        ServerJoin::ChangeServer => {
            log!(
                "steam-lan join: the game is asked to join {peer}'s game server at {display_addr}"
            );
            crate::steam::inject(GAME_SERVER_CHANGE_REQUESTED, change_server(address));
        }
        ServerJoin::Connect => {
            let connect = format!("+connect {address}");
            log!(
                "steam-lan join: the game doesn't listen for \"join this server\": it is handed {peer}'s game server as a rich presence join (+connect {display_addr})"
            );
            arm_pending_join(peer, address);
            crate::steam::lan::rich_presence_join(peer, &connect);
        }
        ServerJoin::OwnList => {
            log!(
                "steam-lan join: the game listens for neither \"join this server\" nor a rich presence join: it joins {peer}'s game server at {display_addr} only from its own server list (or when started with +connect)"
            );
            let name = lan()
                .and_then(|l| l.peer_name(peer))
                .unwrap_or_else(|| peer.to_string());
            crate::ipc::note_notice(peerparty_protocol::ipc::Notice::join_in_browser(&name));
        }
    }
}

/// What an invite to our game server carries, before its SteamID: the player it reaches
/// joins the server as the overlay's Join would (`join_server`). A game whose friends
/// join a server, with no lobby or `connect` of its own, has this to invite to.
pub const SERVER_INVITE: &str = "peerparty:server:";

/// The invite to the game server we host (or that our companion server child hosts),
/// for the Steam carrier's `my_connect` when the game gives no `connect`; None when none.
pub fn server_invite() -> Option<String> {
    if let Some((id, port, _, _)) =
        crate::steam::lock_sdk(&STATE.published, "steam.gs.published").as_ref()
        && *port != 0
    {
        return Some(format!("{SERVER_INVITE}{id}"));
    }
    let lan = net::lan_if_started()?;
    for c in net::my_companions() {
        let presence = lan.presence(c);
        if crate::steam::lan::joined_by_lobby_or_connect(&presence) {
            continue;
        }
        let gs = presence
            .iter()
            .find(|(k, _)| k == KEY_GS)
            .map(|(_, v)| v.as_str());
        let port = presence
            .iter()
            .find(|(k, _)| k == KEY_GS_PORT)
            .and_then(|(_, v)| v.parse::<u16>().ok())
            .unwrap_or(0);
        if let Some(gs) = gs
            && !gs.is_empty()
            && port != 0
        {
            return Some(format!("{SERVER_INVITE}{gs}"));
        }
    }
    None
}

/// Whether `connect` is an invite to the sender's game server (`server_invite`).
pub fn is_server_invite(connect: &str) -> bool {
    connect
        .strip_prefix(SERVER_INVITE)
        .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
}

pub(super) fn change_server(address: &str) -> Vec<u8> {
    let mut c = ChangeServer {
        server: [0; 64],
        password: [0; 64],
    };
    copy(&mut c.server, address);
    bytes(&c)
}

pub(super) fn add_player(user: u64) {
    let name = peer_of(user)
        .and_then(|p| lan().and_then(|l| l.peer_name(p)))
        .unwrap_or_default();
    with_server(|s| {
        s.players.entry(user).or_insert((name, 0));
    });
}

// ---- the advert ----

pub(super) fn attr(key: &str, value: impl ToString) -> Attr {
    Attr {
        key: key.into(),
        value: Value::Str(value.to_string()),
        public: true,
    }
}

pub(super) fn advert_attrs(s: &Server) -> Vec<Attr> {
    let mut a = vec![
        attr("sid", s.id),
        attr("ip", s.ip),
        attr("port", s.game_port),
        attr("qport", s.query_port),
        attr("sport", s.spectator_port),
        attr("version", &s.version),
        attr("product", &s.product),
        attr("desc", &s.description),
        attr("gamedir", &s.mod_dir),
        attr("dedicated", s.dedicated as u8),
        attr("max", s.max_players),
        attr("bots", s.bots),
        attr("name", &s.name),
        attr("map", &s.map),
        attr("password", s.password as u8),
        attr("sname", &s.spectator_name),
        attr("region", &s.region),
        attr("tags", &s.tags),
        attr("gamedata", &s.game_data),
        attr("appid", crate::steam::lan::app_id()),
    ];
    a.reserve(1 + s.rules.len());
    use std::fmt::Write;
    let mut players = String::new();
    for (i, (id, (name, score))) in s.players.iter().enumerate() {
        if i > 0 {
            players.push('\n');
        }
        let clean = if name.contains(['\t', '\n']) {
            std::borrow::Cow::Owned(name.replace(['\t', '\n'], " "))
        } else {
            std::borrow::Cow::Borrowed(name.as_str())
        };
        let _ = write!(players, "{id}\t{score}\t{clean}");
    }
    a.push(Attr {
        key: "players".into(),
        value: Value::Str(players),
        public: true,
    });
    for (k, v) in &s.rules {
        a.push(attr(&format!("r:{k}"), v));
    }
    a
}

/// Puts up, updates or takes down the advert. Runs from the game's dispatch.
pub fn tick() {
    check_pending_join();
    let Some(lan) = lan() else { return };
    let (want, server, advert) = {
        let mut st = crate::steam::lock_sdk(&STATE.inner, "steam.gs.inner");
        let Some(server) = st.server.as_ref() else {
            return;
        };
        let want = listed(server);
        let due = st.last_advert.is_none_or(|t| t.elapsed() >= ADVERT_EVERY);
        if want && st.advert.is_some() && !(st.dirty && due) {
            return;
        }
        if want && st.advert.is_none() && !due {
            return;
        }
        if !want && st.advert.is_none() && !st.dirty {
            return;
        }
        // Copied only when the advert changes (this runs on every dispatch).
        let server = server.clone();
        st.dirty = false;
        if want || st.advert.is_some() {
            st.last_advert = Some(std::time::Instant::now());
        }
        (want, server, st.advert.clone())
    };
    publish(&server, want);
    match (want, advert) {
        (true, None) => {
            let mut l = Lobby::new(NS);
            l.id = format!("steamgs:{}", server.id);
            l.max_members = 1;
            l.permission = Permission::Public;
            l.attrs = advert_attrs(&server);
            match lan.create_lobby(l) {
                Ok(l) => {
                    log!(
                        "steam-lan game server advertised: \"{}\" gamedir={} map={} port={} players={}/{} password={} tags=\"{}\"",
                        server.name,
                        server.mod_dir,
                        server.map,
                        server.game_port,
                        server.players.len(),
                        server.max_players,
                        server.password,
                        server.tags
                    );
                    crate::steam::lock_sdk(&STATE.inner, "steam.gs.inner").advert = Some(l.id);
                }
                Err(e) => log!("steam-lan game server advert failed: {e:?}"),
            }
        }
        (true, Some(id)) => {
            if let Some(mut l) = lan.lobby(&id) {
                l.attrs = advert_attrs(&server);
                let _ = lan.update(&id, Some(&l), &[], &[]);
                crate::log_throttled!(6, |n| {
                    log!(
                        "steam-lan game server advert updated: \"{}\" gamedir={} map={} port={} players={}/{} password={} tags=\"{}\" (n={n})",
                        server.name,
                        server.mod_dir,
                        server.map,
                        server.game_port,
                        server.players.len(),
                        server.max_players,
                        server.password,
                        server.tags
                    );
                });
            }
        }
        (false, Some(id)) => {
            let _ = lan.destroy(&id);
            crate::steam::lock_sdk(&STATE.inner, "steam.gs.inner").advert = None;
            log!("steam-lan game server no longer advertised");
        }
        (false, None) => {}
    }
}

pub(super) fn attr_cow<'a>(l: &'a Lobby, key: &str) -> std::borrow::Cow<'a, str> {
    match l.attrs.iter().find(|a| a.key == key) {
        Some(a) => match &a.value {
            Value::Str(s) => std::borrow::Cow::Borrowed(s.as_str()),
            other => std::borrow::Cow::Owned(other.text()),
        },
        None => std::borrow::Cow::Borrowed(""),
    }
}

pub(super) fn num<T: std::str::FromStr + Default>(l: &Lobby, key: &str) -> T {
    attr_cow(l, key).trim().parse().unwrap_or_default()
}

pub(super) fn copy(dst: &mut [u8], src: &str) {
    crate::sys::ffi::copy_cstr_slice(dst, src);
}

pub(super) fn player_count_of(l: &Lobby) -> usize {
    attr_cow(l, "players")
        .lines()
        .filter(|line| {
            let mut it = line.splitn(3, '\t');
            it.next().is_some_and(|s| s.parse::<u64>().is_ok())
                && it.next().is_some_and(|s| s.parse::<u32>().is_ok())
        })
        .count()
}

pub(super) fn players_of(l: &Lobby) -> Vec<(u64, u32, String)> {
    attr_cow(l, "players")
        .lines()
        .filter_map(|line| {
            let mut it = line.splitn(3, '\t');
            Some((
                it.next()?.parse().ok()?,
                it.next()?.parse().ok()?,
                it.next().unwrap_or("").to_string(),
            ))
        })
        .collect()
}

/// The address a client reaches an advertised server at: its host's LAN address.
pub(super) fn address_of(l: &Lobby) -> u32 {
    if crate::net::vlan::active()
        && let Some(vip) = crate::net::vlan::vlan_ip_for_peer(l.owner)
    {
        return u32::from(vip);
    }
    let advertised: u32 = num(l, "ip");
    let host = lan().and_then(|lan| {
        if l.owner == lan.me() {
            return None;
        }
        lan.game_address(l.owner)
    });
    match host {
        Some(std::net::IpAddr::V4(v4)) => u32::from(v4),
        _ if advertised != 0 => advertised,
        _ => u32::from(std::net::Ipv4Addr::LOCALHOST),
    }
}

pub(super) fn item_of(l: &Lobby) -> ServerItem {
    let bots: i32 = num(l, "bots");
    // A listing can only name its owner's server (`hosted_by`).
    let sid = Some(num::<u64>(l, "sid"))
        .filter(|sid| hosted_by(*sid, l.owner))
        .unwrap_or_else(|| new_server_id(l.owner, false));
    let mut item = ServerItem {
        connection_port: num(l, "port"),
        query_port: num(l, "qport"),
        ip: address_of(l),
        ping: 1,
        had_response: true,
        do_not_refresh: false,
        game_dir: [0; 32],
        map: [0; 32],
        description: [0; 64],
        app_id: num(l, "appid"),
        players: player_count_of(l) as i32 + bots,
        max_players: num(l, "max"),
        bots,
        password: attr_cow(l, "password") == "1",
        secure: false,
        last_played: 0,
        version: version_number(&attr_cow(l, "version")),
        name: [0; 64],
        tags: [0; 128],
        steam_id: sid.to_le_bytes(),
        friends_now: 0,
        friends_total: 0,
    };
    copy(&mut item.game_dir, &attr_cow(l, "gamedir"));
    copy(&mut item.map, &attr_cow(l, "map"));
    copy(&mut item.description, &attr_cow(l, "desc"));
    let name = attr_cow(l, "name");
    copy(&mut item.name, if name.is_empty() { &l.id } else { &name });
    copy(&mut item.tags, &attr_cow(l, "tags"));
    if item.query_port == 0 {
        item.query_port = item.connection_port;
    }
    item
}

/// Steam reports a version string "1.2.3.4" as the number 1234.
pub(super) fn version_number(v: &str) -> i32 {
    v.bytes()
        .filter(u8::is_ascii_digit)
        .try_fold(0i32, |acc, b| {
            acc.checked_mul(10)?.checked_add(i32::from(b - b'0'))
        })
        .unwrap_or(0)
}

/// Steam's `*` wildcards, case-insensitive.
pub(super) fn wildcard(pattern: &str, text: &str) -> bool {
    let pat = pattern.as_bytes();
    let txt = text.as_bytes();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star: Option<usize> = None;
    let mut match_ti = 0usize;
    while ti < txt.len() {
        if let Some(&pb) = pat.get(pi)
            && let Some(&tb) = txt.get(ti)
            && pb != b'*'
            && pb.eq_ignore_ascii_case(&tb)
        {
            pi += 1;
            ti += 1;
        } else if pat.get(pi) == Some(&b'*') {
            star = Some(pi);
            pi += 1;
            match_ti = ti;
        } else if let Some(si) = star {
            pi = si + 1;
            match_ti += 1;
            ti = match_ti;
        } else {
            return false;
        }
    }
    while pat.get(pi) == Some(&b'*') {
        pi += 1;
    }
    pi == pat.len()
}

fn tag_iter(v: &str) -> impl Iterator<Item = &str> {
    v.split(',').map(str::trim).filter(|t| !t.is_empty())
}

fn has_tag_ignore_ascii_case(have: &str, want: &str) -> bool {
    tag_iter(have).any(|h| h.eq_ignore_ascii_case(want))
}

/// Whether a server passes a request's filters: each in turn, all of them; "and",
/// "or", "nand" and "nor" take the next N filters (groups within groups too), as Steam's
/// master server reads them.
#[cfg(test)]
pub(super) fn passes(l: &Lobby, filters: &[(String, String)]) -> bool {
    filter_item(l, filters).is_ok()
}

/// The first filter that rejected a server item.
#[derive(Debug, Clone, PartialEq, Eq, Hash, thiserror::Error)]
#[error("{key}={value:?}")]
pub(super) struct FilterMismatch {
    key: String,
    value: String,
}

/// The first filter (as `"key=value"`) that rejects `l`, or `None` if all pass.
#[cfg(test)]
pub(super) fn rejecting_filter(l: &Lobby, filters: &[(String, String)]) -> Option<String> {
    filter_item(l, filters).err().map(|e| e.to_string())
}

/// Builds `ServerItem` for `l` once and checks all filters, returning the first
/// rejecting [`FilterMismatch`].
pub(super) fn filter_item(
    l: &Lobby,
    filters: &[(String, String)],
) -> Result<ServerItem, FilterMismatch> {
    let item = item_of(l);
    let mut at = 0;
    while at < filters.len() {
        let start = at;
        if !one_filter(l, &item, filters, &mut at, 0) {
            let Some((k, v)) = filters.get(start) else {
                return Err(FilterMismatch {
                    key: String::new(),
                    value: String::new(),
                });
            };
            return Err(FilterMismatch {
                key: k.clone(),
                value: v.clone(),
            });
        }
    }
    Ok(item)
}

/// The filter at `*at` (with a group's members), moving `*at` past what it took.
pub(super) fn one_filter(
    l: &Lobby,
    item: &ServerItem,
    filters: &[(String, String)],
    at: &mut usize,
    depth: u32,
) -> bool {
    let Some((k, v)) = filters.get(*at) else {
        return true;
    };
    *at += 1;
    let is_and = k.eq_ignore_ascii_case("and");
    let is_or = !is_and && k.eq_ignore_ascii_case("or");
    let is_nand = !is_and && !is_or && k.eq_ignore_ascii_case("nand");
    let is_nor = !is_and && !is_or && !is_nand && k.eq_ignore_ascii_case("nor");
    if is_and || is_or || is_nand || is_nor {
        let n: usize = v.trim().parse().unwrap_or(0);
        // A group past its depth or the list's end can't be evaluated: it hides nothing.
        if depth > 16 {
            *at = filters.len();
            return true;
        }
        let mut all = true;
        let mut any = false;
        let mut seen = false;
        for _ in 0..n {
            if *at >= filters.len() {
                break;
            }
            let ok = one_filter(l, item, filters, at, depth + 1);
            all &= ok;
            any |= ok;
            seen = true;
        }
        return if is_and {
            all
        } else if is_or {
            !seen || any
        } else if is_nand {
            !all
        } else {
            !any
        };
    }
    if k.eq_ignore_ascii_case("gamedir") {
        attr_cow(l, "gamedir").eq_ignore_ascii_case(v)
    } else if k.eq_ignore_ascii_case("map") {
        attr_cow(l, "map").eq_ignore_ascii_case(v)
    } else if k.eq_ignore_ascii_case("dedicated") {
        attr_cow(l, "dedicated") == "1"
    } else if k.eq_ignore_ascii_case("notfull") || k.eq_ignore_ascii_case("full") {
        // Steam's "full" and "empty": servers that aren't.
        item.max_players == 0 || item.players < item.max_players
    } else if k.eq_ignore_ascii_case("hasplayers") || k.eq_ignore_ascii_case("empty") {
        item.players > 0
    } else if k.eq_ignore_ascii_case("noplayers") {
        item.players == 0
    } else if k.eq_ignore_ascii_case("gameaddr") {
        let target = std::net::Ipv4Addr::from(item.ip);
        v.split_once(':').map_or_else(
            || v.trim().parse::<std::net::Ipv4Addr>() == Ok(target),
            |(a, p)| {
                a.parse::<std::net::Ipv4Addr>() == Ok(target)
                    && p.parse() == Ok(item.connection_port)
            },
        )
    } else if k.eq_ignore_ascii_case("password") {
        (attr_cow(l, "password") == "1") == (v.trim() == "1")
    } else if k.eq_ignore_ascii_case("name_match") {
        wildcard(v, &attr_cow(l, "name"))
    } else if k.eq_ignore_ascii_case("version_match") {
        wildcard(v, &attr_cow(l, "version"))
    } else if k.eq_ignore_ascii_case("gametagsand") {
        let have = attr_cow(l, "tags");
        tag_iter(v).all(|t| has_tag_ignore_ascii_case(&have, t))
    } else if k.eq_ignore_ascii_case("gametagsnor") {
        let have = attr_cow(l, "tags");
        !tag_iter(v).any(|t| has_tag_ignore_ascii_case(&have, t))
    } else if k.eq_ignore_ascii_case("gamedataand") {
        let have = attr_cow(l, "gamedata");
        tag_iter(v).all(|t| has_tag_ignore_ascii_case(&have, t))
    } else if k.eq_ignore_ascii_case("gamedataor") {
        let have = attr_cow(l, "gamedata");
        tag_iter(v).any(|t| has_tag_ignore_ascii_case(&have, t))
    } else {
        // Secure (VAC), region, app id, white/black lists and the rest don't apply
        // to LAN servers.
        true
    }
}
