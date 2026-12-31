use super::advert::*;
use super::*;

// ---- ISteamGameServer ----

pub fn server() -> Vec<(&'static str, usize)> {
    vec![
        ("InitGameServer", init_game_server as *const () as usize),
        ("SetProduct", set_product as *const () as usize),
        (
            "SetGameDescription",
            set_game_description as *const () as usize,
        ),
        ("SetModDir", set_mod_dir as *const () as usize),
        ("SetDedicatedServer", set_dedicated as *const () as usize),
        ("LogOn", log_on_token as *const () as usize),
        ("LogOn~0", log_on_old as *const () as usize),
        ("LogOn~2", log_on_account as *const () as usize),
        ("LogOnAnonymous", log_on_anonymous as *const () as usize),
        ("LogOff", log_off_method as *const () as usize),
        ("BLoggedOn", logged_on as *const () as usize),
        ("BSecure", secure as *const () as usize),
        ("GetSteamID", get_steam_id as *const () as usize),
        ("GetPublicIP", get_public_ip as *const () as usize),
        ("GetPublicIP_old~0", get_public_ip_old as *const () as usize),
        ("SetMaxPlayerCount", set_max_players as *const () as usize),
        ("SetBotPlayerCount", set_bots as *const () as usize),
        ("SetServerName", set_server_name as *const () as usize),
        ("SetMapName", set_map_name as *const () as usize),
        ("SetPasswordProtected", set_password as *const () as usize),
        ("SetSpectatorPort", set_spectator_port as *const () as usize),
        (
            "UpdateSpectatorPort~1",
            set_spectator_port as *const () as usize,
        ),
        (
            "SetSpectatorServerName",
            set_spectator_name as *const () as usize,
        ),
        ("ClearAllKeyValues", clear_key_values as *const () as usize),
        ("SetKeyValue", set_key_value as *const () as usize),
        ("SetGameTags", set_game_tags as *const () as usize),
        ("SetGameType~1", set_game_tags as *const () as usize),
        ("SetGameData", set_game_data as *const () as usize),
        ("SetRegion", set_region as *const () as usize),
        (
            "SetAdvertiseServerActive",
            set_advertise as *const () as usize,
        ),
        ("EnableHeartbeats~1", set_advertise as *const () as usize),
        ("BeginAuthSession", begin_auth_session as *const () as usize),
        ("EndAuthSession", end_auth_session as *const () as usize),
        (
            "UserHasLicenseForApp",
            user_has_license as *const () as usize,
        ),
        (
            "SendUserConnectAndAuthenticate",
            send_user_connect as *const () as usize,
        ),
        (
            "CreateUnauthenticatedUserConnection",
            create_unauthenticated as *const () as usize,
        ),
        (
            "SendUserDisconnect",
            send_user_disconnect as *const () as usize,
        ),
        ("BUpdateUserData", update_user_data as *const () as usize),
        (
            "BSetServerType~8",
            set_server_type_old as *const () as usize,
        ),
        (
            "UpdateServerStatus~6",
            update_server_status_old as *const () as usize,
        ),
    ]
}

vmethod! {
    fn init_game_server(this: usize, ip: u32, game_port: u16, query_port: u16, flags: u32, app_id: u32, version: *const c_char) -> bool {
        STATE.atomics.server_started.store(true, Ordering::Relaxed);
        let ok = call_real!(this, "InitGameServer", fn(u32, u16, u16, u32, u32, *const c_char) -> bool, true, ip, game_port, query_port, flags, app_id, version);
        STATE.atomics.server_started.store(ok, Ordering::Relaxed);
        if ok {
            started(ip, game_port, query_port, &s(version));
        } else {
            log!("steam-lan InitGameServer failed: ip={ip:#x} port={game_port} query={query_port}");
        }
        ok
    }
}

/// A setter: records the value, then lets the real server have it too.
macro_rules! setter_str {
    ($fn:ident, $name:literal, $field:ident) => {
        vmethod! {
            fn $fn(this: usize, v: *const c_char) {
                let text = s(v);
                with_server(|s| s.$field = text);
                call_real!(this, $name, fn(*const c_char) -> (), (), v);
            }
        }
    };
}

setter_str!(set_product, "SetProduct", product);
setter_str!(set_game_description, "SetGameDescription", description);
setter_str!(set_mod_dir, "SetModDir", mod_dir);
setter_str!(set_server_name, "SetServerName", name);
setter_str!(set_map_name, "SetMapName", map);
setter_str!(set_spectator_name, "SetSpectatorServerName", spectator_name);
setter_str!(set_game_data, "SetGameData", game_data);
setter_str!(set_region, "SetRegion", region);

vmethod! {
    fn set_game_tags(this: usize, v: *const c_char) {
        let text = s(v);
        with_server(|s| s.tags = text);
        // SetGameType~1 on old interfaces has no "SetGameTags" slot, so this skips it.
        call_real!(this, "SetGameTags", fn(*const c_char) -> (), (), v);
    }
}

vmethod! {
    fn set_dedicated(this: usize, v: bool) {
        with_server(|s| s.dedicated = v);
        call_real!(this, "SetDedicatedServer", fn(bool) -> (), (), v);
    }
}

vmethod! {
    fn set_max_players(this: usize, v: i32) {
        with_server(|s| s.max_players = v);
        call_real!(this, "SetMaxPlayerCount", fn(i32) -> (), (), v);
    }
}

vmethod! {
    fn set_bots(this: usize, v: i32) {
        with_server(|s| s.bots = v);
        call_real!(this, "SetBotPlayerCount", fn(i32) -> (), (), v);
    }
}

vmethod! {
    fn set_password(this: usize, v: bool) {
        with_server(|s| s.password = v);
        call_real!(this, "SetPasswordProtected", fn(bool) -> (), (), v);
    }
}

vmethod! {
    fn set_spectator_port(_this: usize, v: u16) {
        with_server(|s| s.spectator_port = v);
    }
}

vmethod! {
    fn clear_key_values(this: usize) {
        with_server(|s| s.rules.clear());
        call_real!(this, "ClearAllKeyValues", fn() -> (), ());
    }
}

vmethod! {
    fn set_key_value(this: usize, k: *const c_char, v: *const c_char) {
        let (key, value) = (s(k), s(v));
        if !key.is_empty() {
            const MAX_SERVER_RULES: usize = 256;
            with_server(|s| {
                let len = s.rules.len();
                match s.rules.entry(key) {
                    std::collections::btree_map::Entry::Occupied(mut e) => {
                        e.insert(value);
                    }
                    std::collections::btree_map::Entry::Vacant(e) if len < MAX_SERVER_RULES => {
                        e.insert(value);
                    }
                    std::collections::btree_map::Entry::Vacant(_) => {}
                }
            });
        }
        call_real!(this, "SetKeyValue", fn(*const c_char, *const c_char) -> (), (), k, v);
    }
}

vmethod! {
    fn set_advertise(_this: usize, v: bool) {
        with_server(|s| s.advertise = Some(v));
        log!("steam-lan game server advertising {}", if v { "on" } else { "off" });
    }
}

vmethod! { fn log_on_token(_this: usize, _token: *const c_char) { log_on(false) } }
vmethod! { fn log_on_old(_this: usize) { log_on(false) } }
// SteamGameServer011: an account name and a password.
vmethod! { fn log_on_account(_this: usize, _account: *const c_char, _password: *const c_char) { log_on(false) } }
vmethod! { fn log_on_anonymous(_this: usize) { log_on(true) } }
vmethod! { fn log_off_method(_this: usize) { log_off() } }

vmethod! {
    fn logged_on(_this: usize) -> bool {
        my_server_id() != 0
    }
}

vmethod! { fn secure(_this: usize) -> bool { false } }

vmethod! {
    /// Returns a CSteamID through MSVC's hidden pointer.
    fn get_steam_id(this: usize, ret: *mut u64) -> *mut u64 {
        let mut id = my_server_id();
        if id == 0 {
            let _ = call_real!(this, "GetSteamID", fn(*mut u64) -> *mut u64, std::ptr::null_mut(), &mut id);
        }
        if !ret.is_null() {
            // SAFETY: Non-null `ret` is the caller's hidden `CSteamID` return slot.
            unsafe { ret.write_unaligned(id) };
        }
        ret
    }
}

vmethod! {
    /// SteamGameServer013+: returns a 20-byte SteamIPAddress_t through MSVC's hidden
    /// pointer after `this` on both x64 and x86 (thiscall).
    fn get_public_ip(_this: usize, ret: *mut SteamIpAddress) -> *mut SteamIpAddress {
        let ip = SteamIpAddress::ipv4(public_ip_v4());
        if !ret.is_null() {
            // SAFETY: Non-null `ret` is the caller's hidden `SteamIpAddress` return slot.
            unsafe { ret.write_unaligned(ip) };
        }
        ret
    }
}

vmethod! {
    /// SteamGameServer008-012: returns host-order IPv4 u32 in a register.
    fn get_public_ip_old(_this: usize) -> u32 {
        public_ip_v4()
    }
}

vmethod! {
    fn begin_auth_session(this: usize, ticket: *const u8, len: i32, user: u64) -> i32 {
        let Some(peer) = peer_of(user) else {
            let r = call_real!(this, "BeginAuthSession", fn(*const u8, i32, u64) -> i32, 1, ticket, len, user);
            crate::steam::obj::passed_on(this, "BeginAuthSession", || format!("{user} isn't a LAN player; steam_api says {r}, and any ValidateAuthTicketResponse_t is its to send"));
            return r;
        };
        let verdict = crate::steam::lan::auth_verdict(ticket, len, user, peer);
        if verdict != 0 {
            return verdict;
        }
        add_player(user);
        log!("steam-lan game server: LAN player {user} authenticated");
        // k_EBeginAuthSessionResultOK, then k_EAuthSessionResponseOK.
        // Sign-in between PeerParty players (LEGAL.md, "Sign-in is answered locally"): OK
        // for the player at that address, named as their own owner. Steam isn't asked.
        crate::steam::inject_server(
            VALIDATE_AUTH_TICKET_RESPONSE,
            bytes(&AuthResponse { steam_id: user, response: 0, owner: user }),
        );
        0
    }
}

vmethod! {
    fn end_auth_session(this: usize, user: u64) {
        with_server(|s| {
            s.players.remove(&user);
        });
        if peer_of(user).is_none() {
            call_real!(this, "EndAuthSession", fn(u64) -> (), (), user);
        }
    }
}

vmethod! {
    /// steam_api answers; PeerParty never says "has a licence" itself.
    /// With nothing to ask, or an answer that isn't one of EUserHasLicenseForAppResult's
    /// three, it's k_EUserHasLicenseResultNoAuth (2): can't verify.
    fn user_has_license(this: usize, user: u64, app: u32) -> i32 {
        let r = call_real!(this, "UserHasLicenseForApp", fn(u64, u32) -> i32, 2, user, app);
        if (0..=2).contains(&r) { r } else { 2 }
    }
}

/// Resolves the connecting PeerParty SteamID from a `SendUserConnectAndAuthenticate` auth
/// blob (preferring a signed PeerParty `InitiateGameConnection` ticket from a known peer)
/// or by IP. Returns `Err(())` when a PeerParty-marked blob fails verification or names an
/// unknown/untrusted peer.
pub(super) fn resolve_connect_user(
    blob: &[u8],
    is_known_peer: impl FnOnce(PeerId) -> bool,
    by_ip: impl FnOnce() -> Option<u64>,
) -> Result<Option<u64>, ()> {
    match crate::steam::p2p::verify_game_conn_blob(blob) {
        crate::steam::p2p::GameConnBlob::Valid(peer) => {
            if is_known_peer(peer) {
                Ok(Some(steam_id(peer)))
            } else {
                Err(())
            }
        }
        crate::steam::p2p::GameConnBlob::Invalid => Err(()),
        crate::steam::p2p::GameConnBlob::NotOurs => Ok(by_ip()),
    }
}

vmethod! {
    /// The old auth: prefers a signed PeerParty InitiateGameConnection ticket when
    /// present, else falls back to the LAN player at that address.
    fn send_user_connect(this: usize, ip: u32, data: *const u8, len: u32, out: *mut u64) -> bool {
        // SAFETY: `bounded_bytes` rejects null pointers and caps length at 4096 bytes.
        let blob = unsafe {
            crate::sys::ffi::bounded_bytes(data, (len as usize).min(4096), 4096)
        }
        .unwrap_or(&[]);
        let is_known = |peer: PeerId| {
            lan().is_some_and(|l| peer == l.me() || l.find_peer_with_name(|p| p == peer).is_some())
                || crate::net::vlan::vlan_ip_for_peer(peer).is_some()
        };
        let Ok(user) = resolve_connect_user(blob, is_known, || player_at(ip)) else {
            crate::log_throttled!(2, |n| {
                log!("steam-lan game server: rejected invalid or unknown PeerParty game-connection auth blob (len={len}, n={n})");
            });
            return false;
        };
        let Some(user) = user else {
            let r = call_real!(this, "SendUserConnectAndAuthenticate", fn(u32, *const u8, u32, *mut u64) -> bool, false, ip, data, len, out);
            crate::steam::obj::passed_on(this, "SendUserConnectAndAuthenticate", || format!("no LAN player at the client's address ({}); steam_api says {r}", peerparty_core::inet::redact::RedactedLanAddr::new(std::net::SocketAddr::from((std::net::Ipv4Addr::from(ip), 0)))));
            return r;
        };
        if !out.is_null() {
            // SAFETY: Non-null `out` is the caller's writable `CSteamID` out-parameter.
            unsafe { out.write_unaligned(user) };
        }
        add_player(user);
        log!("steam-lan game server: LAN player {user} connected");
        // Sign-in between PeerParty players again (see the auth reply above).
        crate::steam::inject_server(GS_CLIENT_APPROVE, bytes(&ClientApprove { steam_id: user, owner: user }));
        true
    }
}

pub(super) fn unauthenticated_bot_id() -> u64 {
    // An anonymous game-server bot: account type 4 (k_EAccountTypeAnonGameServer),
    // positive signed i32 account id.
    let r = PeerId::random().0;
    let account = (u32::from_le_bytes([r[0], r[1], r[2], r[3]]) & 0x7FFF_FFFF) | 1;
    (1u64 << 56) | (4u64 << 52) | account as u64
}

const MAX_SERVER_PLAYERS: usize = 256;

vmethod! {
    fn create_unauthenticated(_this: usize, ret: *mut u64) -> *mut u64 {
        let id = unauthenticated_bot_id();
        with_server(|s| {
            if s.players.len() < MAX_SERVER_PLAYERS || s.players.contains_key(&id) {
                s.players.insert(id, (String::new(), 0));
            }
        });
        if !ret.is_null() {
            // SAFETY: Non-null `ret` is the caller's hidden `CSteamID` return slot.
            unsafe { ret.write_unaligned(id) };
        }
        ret
    }
}

vmethod! {
    fn send_user_disconnect(this: usize, user: u64) {
        with_server(|s| {
            s.players.remove(&user);
        });
        if peer_of(user).is_none() {
            call_real!(this, "SendUserDisconnect", fn(u64) -> (), (), user);
        }
    }
}

vmethod! {
    fn update_user_data(_this: usize, user: u64, name: *const c_char, score: u32) -> bool {
        let name = s(name);
        with_server(|s| {
            if s.players.len() < MAX_SERVER_PLAYERS || s.players.contains_key(&user) {
                s.players.insert(user, (name, score));
            }
        });
        true
    }
}

vmethod! {
    /// Old interfaces (004 to 010): flags, address, ports, game dir, version, LAN mode.
    fn set_server_type_old(
        _this: usize,
        _flags: u32,
        ip: u32,
        game_port: u16,
        spectator_port: u16,
        query_port: u16,
        game_dir: *const c_char,
        version: *const c_char,
        _lan: bool,
    ) -> bool {
        let (dir, ver) = (s(game_dir), s(version));
        with_server(|s| {
            s.ip = ip;
            s.game_port = game_port;
            s.spectator_port = spectator_port;
            s.query_port = query_port;
            s.mod_dir = dir;
            s.version = ver;
        });
        true
    }
}

vmethod! {
    fn update_server_status_old(
        _this: usize,
        _players: i32,
        max: i32,
        bots: i32,
        name: *const c_char,
        spectator_name: *const c_char,
        map: *const c_char,
    ) {
        let (n, sn, m) = (s(name), s(spectator_name), s(map));
        with_server(|s| {
            s.max_players = max;
            s.bots = bots;
            s.name = n;
            s.spectator_name = sn;
            s.map = m;
        });
    }
}

/// Core IP-to-SteamID resolution for `player_at`, factored for unit testing.
pub(super) fn player_at_with(
    ip: u32,
    vlan_peer: impl FnOnce(std::net::Ipv4Addr) -> Option<PeerId>,
    fwd_peer: impl Fn(std::net::Ipv4Addr) -> Option<PeerId>,
    lan_match: impl FnOnce(std::net::Ipv4Addr) -> Option<u64>,
    self_steam_id: impl FnOnce() -> u64,
) -> Option<u64> {
    let v4 = std::net::Ipv4Addr::from(ip);
    // Virtual LAN address (`10.240.0.0/12`): check local split-screen board first, then
    // remote VLAN peers in the forwarder.
    if peerparty_core::fwd::is_vlan_ip(v4)
        && let Some(p) = vlan_peer(v4).or_else(|| fwd_peer(v4))
    {
        return Some(steam_id(p));
    }
    // A stand-in address (one per player: what the server sees of a player that comes
    // through the forwarder) names its player alone.
    if peerparty_core::fwd::is_stand_in(v4)
        && let Some(p) = fwd_peer(v4)
    {
        return Some(steam_id(p));
    }
    if let Some(id) = lan_match(v4) {
        return Some(id);
    }
    // Listen server's own local client connecting over loopback.
    if v4.is_loopback() {
        let me = self_steam_id();
        if me != 0 {
            return Some(me);
        }
    }
    None
}

/// Picks the first matching peer not yet in `is_known`, falling back to the first matching peer.
pub(super) fn pick_unseen_first(
    peers: impl IntoIterator<Item = u64>,
    mut is_known: impl FnMut(u64) -> bool,
) -> Option<u64> {
    let mut first = None;
    for id in peers {
        if !is_known(id) {
            return Some(id);
        }
        if first.is_none() {
            first = Some(id);
        }
    }
    first
}

/// The LAN player at a client address the game gives (host byte order).
pub(super) fn player_at(ip: u32) -> Option<u64> {
    player_at_with(
        ip,
        crate::net::vlan::peer_for_vlan_ip,
        |v4| {
            crate::net::ipfwd::forwarded_peer(std::net::SocketAddr::new(
                std::net::IpAddr::V4(v4),
                0,
            ))
        },
        |v4| {
            let lan = lan()?;
            let addr = std::net::IpAddr::V4(v4);
            let st = crate::steam::lock_sdk(&STATE.inner, "steam.gs.inner");
            let players = st.server.as_ref().map(|s| &s.players);
            // Two players behind one real address (one PC, or one NAT): the one not on the
            // server yet. The old auth gives nothing else to tell them apart.
            pick_unseen_first(
                lan.peers()
                    .into_iter()
                    .filter(|(p, _)| {
                        lan.peer_has_ip(*p, addr)
                            || (addr.is_loopback()
                                && lan.peer_ip(*p).is_some_and(|a| a.is_loopback()))
                    })
                    .map(|(p, _)| steam_id(p)),
                |id| players.is_some_and(|p| p.contains_key(&id)),
            )
        },
        crate::steam::lan::my_steam_id,
    )
}

// ---- server init and dispatch exports ----

pub(super) type InitV2Fn =
    unsafe extern "C" fn(u32, u16, u16, u32, *const c_char, *const c_char, *mut c_char) -> i32;
pub(super) type InitFn = unsafe extern "C" fn(u32, u16, u16, u16, u32, *const c_char) -> bool;
pub(super) type VoidFn = unsafe extern "C" fn();
pub(super) type IdFn = unsafe extern "C" fn() -> u64;
pub(super) type BoolFn = unsafe extern "C" fn() -> bool;

pub(super) fn started(ip: u32, game_port: u16, query_port: u16, version: &str) {
    // Discard any undelivered callbacks left over from a previous server instance so a
    // restarted server doesn't receive stale disconnect/connect events.
    crate::steam::clear_server_callbacks();
    let mut changed = false;
    with_server(|s| {
        if s.ip != ip
            || s.game_port != game_port
            || s.query_port != query_port
            || s.version != version
        {
            s.ip = ip;
            s.game_port = game_port;
            s.query_port = query_port;
            s.version = version.to_string();
            changed = true;
        }
    });
    if changed {
        log!(
            "steam-lan game server started: ip={ip:#x} port={game_port} query={query_port} version={version}"
        );
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn detour_init_v2(
        ip: u32,
        game_port: u16,
        query_port: u16,
        mode: u32,
        version: *const c_char,
        interfaces: *const c_char,
        err: *mut c_char,
    ) -> i32 {
        let Some(h) = DETOURS.init_v2.get() else { return 1 };
        // Set first: steam_api fetches the server's interfaces on its new pipe during Init.
        STATE.atomics.server_started.store(true, Ordering::Relaxed);
        // SAFETY: Forwards the caller's `SteamInternal_GameServer_Init_V2` arguments to the original export.
        let rc = unsafe { h.call(ip, game_port, query_port, mode, version, interfaces, err) };
        STATE.atomics.server_started.store(rc == 0, Ordering::Relaxed);
        if rc == 0 {
            started(ip, game_port, query_port, &s(version));
        } else {
            log!("steam-lan game server init failed ({rc}): {}", crate::sys::read::cstr(err as usize).unwrap_or_default());
        }
        rc
    }
}

/// Calls a 6-argument `GameServer_Init` detour slot and updates server state on success.
///
/// # Safety
/// `version` must be null or a valid NUL-terminated C string matching the original export's contract.
pub(super) unsafe fn run_init(
    slot: &DetourSlot<InitFn>,
    ip: u32,
    steam_port: u16,
    game_port: u16,
    query_port: u16,
    mode: u32,
    version: *const c_char,
) -> bool {
    let Some(h) = slot.get() else { return false };
    STATE.atomics.server_started.store(true, Ordering::Relaxed);
    // SAFETY: Caller guarantees `version` satisfies the original `GameServer_Init` contract.
    let ok = unsafe { h.call(ip, steam_port, game_port, query_port, mode, version) };
    STATE.atomics.server_started.store(ok, Ordering::Relaxed);
    if ok {
        started(ip, game_port, query_port, &s(version));
    } else {
        log!("steam-lan game server init failed");
    }
    ok
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn detour_init(ip: u32, steam_port: u16, game_port: u16, query_port: u16, mode: u32, version: *const c_char) -> bool {
        // SAFETY: Forwards the caller's `SteamInternal_GameServer_Init` arguments to `run_init`.
        unsafe { run_init(&DETOURS.init, ip, steam_port, game_port, query_port, mode, version) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn detour_init_legacy(ip: u32, steam_port: u16, game_port: u16, query_port: u16, mode: u32, version: *const c_char) -> bool {
        // SAFETY: Forwards the caller's `SteamGameServer_Init` arguments to `run_init`.
        unsafe { run_init(&DETOURS.init_legacy, ip, steam_port, game_port, query_port, mode, version) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn detour_init_safe(ip: u32, steam_port: u16, game_port: u16, query_port: u16, mode: u32, version: *const c_char) -> bool {
        // SAFETY: Forwards the caller's `SteamGameServer_InitSafe` arguments to `run_init`.
        unsafe { run_init(&DETOURS.init_safe, ip, steam_port, game_port, query_port, mode, version) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn detour_shutdown() {
        log_off();
        crate::steam::gns::on_server_shutdown();
        {
            let mut st = crate::steam::lock_sdk(&STATE.inner, "steam.gs.inner");
            st.server = None;
            STATE.atomics.logged_on_server_id.store(0, Ordering::Release);
        }
        crate::steam::deliver_server();
        crate::steam::clear_server_callbacks();
        if let Some(h) = DETOURS.shutdown.get() {
            // SAFETY: Forwards to the original `SteamGameServer_Shutdown`.
            unsafe { h.call() };
        }
        STATE.atomics.server_started.store(false, Ordering::Relaxed);
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn detour_run_callbacks() {
        if let Some(h) = DETOURS.run_callbacks.get() {
            // SAFETY: Forwards to the original `SteamGameServer_RunCallbacks`.
            unsafe { h.call() };
        }
        let _ = std::panic::catch_unwind(crate::steam::abi::pump);
        crate::steam::deliver_server();
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn detour_get_id() -> u64 {
        let id = my_server_id();
        if id != 0 {
            return id;
        }
        // SAFETY: Forwards to the original `SteamGameServer_GetSteamID`.
        DETOURS.get_id.call_or(0, |h| unsafe { h.call() })
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn detour_bsecure() -> bool {
        if my_server_id() != 0 {
            return false;
        }
        // SAFETY: Forwards to the original `SteamGameServer_BSecure`.
        DETOURS.bsecure.call_or(false, |h| unsafe { h.call() })
    }
}

pub(super) fn arm<T>(slot: &DetourSlot<T>, addr: usize, detour: T) -> bool
where
    T: retour::Function + Copy + Send + Sync + 'static,
{
    // SAFETY: Callers pass a resolved Steam GameServer export address matching `T`.
    unsafe { slot.arm_at(addr, detour, "steam-gs", "detour") }
}

/// The game server exports `attach` hooks.
pub(super) const HOOKED: [&str; 11] = [
    "SteamGameServer_GetHSteamPipe",
    "SteamAPI_GetHSteamPipe",
    "GetHSteamPipe",
    "SteamInternal_GameServer_Init_V2",
    "SteamInternal_GameServer_Init",
    "SteamGameServer_Init",
    "SteamGameServer_InitSafe",
    "SteamGameServer_Shutdown",
    "SteamGameServer_RunCallbacks",
    "SteamGameServer_GetSteamID",
    "SteamGameServer_BSecure",
];

/// Exports that are identical aliases of each other (same signature and semantics):
/// a DLL folding them into one body is normal and safe to hook once.
pub(super) const GS_INIT_ALIASES: [&str; 3] = [
    "SteamInternal_GameServer_Init",
    "SteamGameServer_Init",
    "SteamGameServer_InitSafe",
];
pub(super) use crate::steam::RUN_CALLBACKS_ALIASES;

pub(super) fn same_alias_group(a: &str, b: &str) -> bool {
    fn base(n: &str) -> &str {
        n.strip_prefix("SteamAPI_").unwrap_or(n)
    }
    base(a) == base(b)
        || (GS_INIT_ALIASES.contains(&a) && GS_INIT_ALIASES.contains(&b))
        || (RUN_CALLBACKS_ALIASES.contains(&a) && RUN_CALLBACKS_ALIASES.contains(&b))
}

/// The other exports whose code is at `addr` too, leaving out `name`'s known aliases
/// (`GetHSteamPipe` / `SteamAPI_GetHSteamPipe`, the 6-arg `GameServer_Init` aliases,
/// and the `RunCallbacks` family). A DLL whose unrelated small functions were folded
/// into one body runs it for all of them, so a hook on it would take their calls for
/// this one's.
pub(super) fn sharing<'a>(exports: &'a [Export], name: &str, addr: usize) -> Vec<&'a str> {
    exports
        .iter()
        .filter(|e| e.addr as usize == addr && e.name != name && !same_alias_group(&e.name, name))
        .map(|e| e.name.as_str())
        .collect()
}

/// Hooks steam_api's game server exports. Returns the addresses it patched.
pub fn attach(exports: &[Export]) -> Vec<usize> {
    let mut warned = Vec::new();
    for name in HOOKED {
        let Some(e) = exports.iter().find(|e| e.name == name) else {
            continue;
        };
        let addr = e.addr as usize;
        let others = sharing(exports, name, addr);
        if !others.is_empty() && !warned.contains(&addr) {
            warned.push(addr);
            let more = if others.len() > 4 {
                format!(", and {} more", others.len() - 4)
            } else {
                String::new()
            };
            log!(
                "steam-gs: {name}'s code is other exports' too ({}{more}): not hooked, since its hook would take their calls for its own; a game server it starts goes unseen by PeerParty",
                others
                    .get(..others.len().min(4))
                    .unwrap_or(&others)
                    .join(", ")
            );
        }
    }
    let find = |n: &str| {
        exports
            .iter()
            .find(|e| e.name == n)
            .map(|e| e.addr as usize)
            .filter(|&a| sharing(exports, n, a).is_empty())
    };
    let mut patched = Vec::new();
    // The getters are hooked to see which pipe a dispatch asked for (`server_dispatch`).
    if let Some(a) = find("SteamGameServer_GetHSteamPipe") {
        let hooked = arm(&DETOURS.server_pipe, a, detour_server_pipe as PipeFn);
        STATE.atomics.get_pipe.store(a, Ordering::Relaxed);
        if hooked {
            patched.push(a);
        }
    }
    let client = find("SteamAPI_GetHSteamPipe");
    let old = find("GetHSteamPipe").filter(|a| Some(*a) != client);
    if let Some(a) = client {
        let hooked = arm(&DETOURS.client_pipe, a, detour_client_pipe as PipeFn);
        STATE.atomics.get_client_pipe.store(a, Ordering::Relaxed);
        if hooked {
            patched.push(a);
        }
    }
    if let Some(a) = old {
        let hooked = arm(
            &DETOURS.client_pipe_old,
            a,
            detour_client_pipe_old as PipeFn,
        );
        if client.is_none() {
            STATE.atomics.get_client_pipe.store(a, Ordering::Relaxed);
        }
        if hooked {
            patched.push(a);
        }
    }
    let mut try_arm = |name: &str, ok: &dyn Fn(usize) -> bool| {
        if let Some(a) = find(name)
            && !patched.contains(&a)
            && ok(a)
        {
            patched.push(a);
        }
    };
    try_arm("SteamInternal_GameServer_Init_V2", &|a| {
        arm(&DETOURS.init_v2, a, detour_init_v2 as InitV2Fn)
    });
    try_arm("SteamInternal_GameServer_Init", &|a| {
        arm(&DETOURS.init, a, detour_init as InitFn)
    });
    try_arm("SteamGameServer_Init", &|a| {
        arm(&DETOURS.init_legacy, a, detour_init_legacy as InitFn)
    });
    try_arm("SteamGameServer_InitSafe", &|a| {
        arm(&DETOURS.init_safe, a, detour_init_safe as InitFn)
    });
    try_arm("SteamGameServer_Shutdown", &|a| {
        arm(&DETOURS.shutdown, a, detour_shutdown as VoidFn)
    });
    let client_run_cb = exports
        .iter()
        .find(|e| e.name == "SteamAPI_RunCallbacks")
        .map(|e| e.addr as usize);
    if find("SteamGameServer_RunCallbacks").is_some_and(|a| Some(a) == client_run_cb) {
        // steam/mod.rs hooks SteamAPI_RunCallbacks at this address (the RunCallbacks
        // family is one dispatch there), and delivers game server callbacks there too
        // (`piggyback_run_callbacks`); without that hook both are taken by name.
        if crate::steam::run_callbacks_hooked() {
            log!(
                "steam-gs: SteamGameServer_RunCallbacks shares SteamAPI_RunCallbacks: server callbacks go out there too"
            );
        } else {
            log!(
                "steam-gs: SteamGameServer_RunCallbacks shares SteamAPI_RunCallbacks, whose code has no hook: both are taken by name, server callbacks go out after either"
            );
        }
    } else {
        try_arm("SteamGameServer_RunCallbacks", &|a| {
            arm(&DETOURS.run_callbacks, a, detour_run_callbacks as VoidFn)
        });
    }
    try_arm("SteamGameServer_GetSteamID", &|a| {
        arm(&DETOURS.get_id, a, detour_get_id as IdFn)
    });
    try_arm("SteamGameServer_BSecure", &|a| {
        arm(&DETOURS.bsecure, a, detour_bsecure as BoolFn)
    });
    if !patched.is_empty() {
        log!("steam-lan game server exports hooked: {}", patched.len());
    }
    patched
}
