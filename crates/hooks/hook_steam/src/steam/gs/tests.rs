use super::advert::*;
use super::server::*;
use super::*;

/// An export whose code other exports share isn't hooked; one name's other name
/// (`SteamAPI_` in front) doesn't count as sharing.
#[test]
fn folded_exports_are_told_apart_from_other_names() {
    let ex = |name: &str, addr: usize| Export {
        name: name.into(),
        addr: addr as *const (),
    };
    let exports = [
        ex("SteamInternal_GameServer_Init_V2", 0x100),
        ex("SteamAPI_InitFlat", 0x100),
        ex("Steam_GetHSteamUserCurrent", 0x100),
        ex("SteamAPI_GetHSteamPipe", 0x200),
        ex("GetHSteamPipe", 0x200),
        ex("SteamGameServer_Shutdown", 0x300),
        ex("SteamInternal_GameServer_Init", 0x400),
        ex("SteamGameServer_Init", 0x400),
        ex("SteamGameServer_InitSafe", 0x400),
        ex("SteamAPI_RunCallbacks", 0x500),
        ex("SteamGameServer_RunCallbacks", 0x500),
        ex("SteamContentServer_RunCallbacks", 0x500),
        ex("Steam_RunCallbacks", 0x500),
    ];
    assert_eq!(
        sharing(&exports, "SteamInternal_GameServer_Init_V2", 0x100),
        vec!["SteamAPI_InitFlat", "Steam_GetHSteamUserCurrent"]
    );
    assert!(sharing(&exports, "GetHSteamPipe", 0x200).is_empty());
    assert!(sharing(&exports, "SteamGameServer_Shutdown", 0x300).is_empty());
    assert!(sharing(&exports, "SteamInternal_GameServer_Init", 0x400).is_empty());
    assert!(sharing(&exports, "SteamGameServer_Init", 0x400).is_empty());
    assert!(sharing(&exports, "SteamGameServer_RunCallbacks", 0x500).is_empty());
}

fn advert(kv: &[(&str, &str)]) -> Lobby {
    let mut l = Lobby::new(NS);
    l.id = "steamgs:1".into();
    l.attrs = kv.iter().map(|(k, v)| attr(k, v)).collect();
    l
}

#[test]
fn a_server_is_listed_when_asked_or_once_named() {
    let mut s = Server {
        logged_on: true,
        ..Server::default()
    };
    assert!(
        !listed(&s),
        "a nameless server the game never listed (a crossplay server's Steam side)"
    );
    s.name = "My World".into();
    assert!(
        listed(&s),
        "a game that never says, once its server has a name"
    );
    s.advertise = Some(false);
    assert!(!listed(&s));
    s.name.clear();
    s.advertise = Some(true);
    assert!(listed(&s), "asked for, name or not");
    s.logged_on = false;
    assert!(!listed(&s));
}

/// Join hands a server's address over the way the game listens for it, and tells
/// the player to use the game's own server list when it listens for neither.
#[test]
fn a_server_join_takes_what_the_game_listens_for() {
    assert_eq!(server_join(true, true), ServerJoin::ChangeServer);
    assert_eq!(server_join(true, false), ServerJoin::ChangeServer);
    assert_eq!(server_join(false, true), ServerJoin::Connect);
    assert_eq!(server_join(false, false), ServerJoin::OwnList);
}

#[test]
fn pending_connect_join_matches_server_port_and_expires_after_wait() {
    let mut p = PendingJoin::new("Host".into(), "192.168.1.69:33540");
    assert_eq!(p.ip, Some(std::net::Ipv4Addr::new(192, 168, 1, 69)));
    assert_eq!(p.port, 33540);
    // Mesh or unrelated traffic to the same host IP on another port doesn't match.
    assert!(!p.matches_socket(std::net::Ipv4Addr::new(192, 168, 1, 69), 64987));
    assert!(!p.matches_socket(std::net::Ipv4Addr::new(10, 0, 0, 1), 443));
    // Outbound traffic to the server port matches.
    assert!(p.matches_socket(std::net::Ipv4Addr::new(192, 168, 1, 69), 33540));

    let t0 = std::time::Instant::now();
    assert!(!p.expired_at(t0));
    assert!(!p.expired_at(t0 + std::time::Duration::from_secs(2)));
    assert!(p.expired_at(t0 + CONNECT_JOIN_WAIT));
}

#[test]
fn server_invites_name_a_server() {
    assert!(is_server_invite("peerparty:server:90071992547409920"));
    assert!(!is_server_invite("peerparty:server:"));
    assert!(!is_server_invite("peerparty:server:12x"));
    assert!(!is_server_invite("+connect 192.168.1.20:2456"));
    assert!(!is_server_invite(""));
}

#[test]
fn a_join_request_carries_the_servers_address() {
    let b = change_server("192.168.1.20:2456");
    assert_eq!(b.len(), 128);
    assert_eq!(&b[..17], b"192.168.1.20:2456");
    assert_eq!(b[17], 0);
    assert!(
        b[64..].iter().all(|c| *c == 0),
        "no password: the game asks for one"
    );
}

#[test]
fn no_server_pipe_without_a_game_server() {
    // A game with no SteamGameServer_Init, whose steam_api's
    // SteamGameServer_GetHSteamPipe gives the game's own pipe. Its callbacks (the
    // auth ticket's, 163) must go to the game's dispatch.
    assert_eq!(pick_server_pipe(false, 1, 1), None);
    assert_eq!(pick_server_pipe(false, 2, 1), None);
    assert_eq!(pick_server_pipe(false, 0, 1), None);
    // A server pipe equal to the game's is never the server's own.
    assert_eq!(pick_server_pipe(true, 1, 1), None);
    assert_eq!(pick_server_pipe(true, 0, 1), None);
    // A started game server with a pipe of its own gets its dispatch.
    assert_eq!(pick_server_pipe(true, 2, 1), Some(2));
    // The game's pipe unknown (no getter export): the server pipe still counts.
    assert_eq!(pick_server_pipe(true, 2, 0), Some(2));
}

#[test]
fn a_shared_pipe_is_the_servers_after_its_getter() {
    // A game server on the game's own pipe (Steamworks.NET's RunFrame(true) asks
    // SteamGameServer_GetHSteamPipe, then fetches): that dispatch is the server's.
    assert!(shared_server_dispatch(true, Asked::Server));
    // The game's own dispatch, or one that asked for no pipe since the last ran dry.
    assert!(!shared_server_dispatch(true, Asked::Client));
    assert!(!shared_server_dispatch(true, Asked::None));
    // No server started, or a pipe that isn't the shared one: never.
    assert!(!shared_server_dispatch(false, Asked::Server));
}

#[test]
fn a_dispatch_loop_running_dry_forgets_whose_it_was() {
    PIPE_THREAD.with(|t| t.asked.set(Asked::Server));
    dispatch_done();
    assert_eq!(PIPE_THREAD.with(|t| t.asked.get()), Asked::None);
}

#[test]
fn server_pipe_is_none_before_a_game_server_starts() {
    // No steam_api hooked and no game server: nothing is the server's.
    assert!(!STATE.atomics.server_started.load(Ordering::Relaxed));
    assert_eq!(server_pipe(), None);
    assert_eq!(server_pipe(), None);
}

#[test]
fn items_carry_steams_layout_and_values() {
    let owner = PeerId([7; 16]);
    let sid = new_server_id(owner, false).to_string();
    let mut l = advert(&[
        ("sid", &sid),
        ("ip", "3232235777"),
        ("port", "27015"),
        ("qport", "27016"),
        ("name", "LAN game"),
        ("map", "de_lan"),
        ("gamedir", "mygame"),
        ("max", "8"),
        ("bots", "1"),
        (
            "players",
            "76561197960287930\t5\tAlice\n76561197960287931\t2\tBob",
        ),
        ("version", "1.0.2.3"),
        ("tags", "coop,hard"),
    ]);
    l.owner = owner;
    let item = item_of(&l);
    assert_eq!(item.connection_port, 27015);
    assert_eq!(item.query_port, 27016);
    assert_eq!(item.players, 3, "players include bots");
    assert_eq!(item.max_players, 8);
    assert_eq!(item.version, 1023);
    assert_eq!(&item.map[..7], b"de_lan\0");
    assert_eq!(
        u64::from_le_bytes(item.steam_id),
        new_server_id(owner, false)
    );
    // A listing naming someone else's server gets its owner's id instead.
    let mut other = l.clone();
    other.attrs.retain(|a| a.key != "sid");
    other
        .attrs
        .push(attr("sid", new_server_id(PeerId([8; 16]), false)));
    assert_eq!(
        u64::from_le_bytes(item_of(&other).steam_id),
        new_server_id(owner, false)
    );
    // SAFETY: `ServerItem` is `#[repr(C)]` with size 380 asserted at compile time.
    let bytes = unsafe { std::slice::from_raw_parts(&item as *const ServerItem as *const u8, 380) };
    assert_eq!(&bytes[172..181], b"LAN game\0", "name at Steam's offset");
    assert_eq!(
        &bytes[0..2],
        &27015u16.to_le_bytes(),
        "connection port first"
    );
}

#[test]
fn filters_work_like_the_master_server() {
    let l = advert(&[
        ("gamedir", "mygame"),
        ("map", "Forest"),
        ("tags", "coop, hard"),
        ("max", "4"),
        ("players", "1\t0\tA"),
        ("name", "Kim's server"),
        ("dedicated", "0"),
    ]);
    let f = |v: &[(&str, &str)]| {
        v.iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect::<Vec<_>>()
    };
    assert!(passes(&l, &f(&[("gamedir", "MyGame"), ("map", "forest")])));
    assert!(!passes(&l, &f(&[("gamedir", "other")])));
    assert!(passes(
        &l,
        &f(&[("gametagsand", "coop,hard"), ("notfull", "")])
    ));
    assert!(!passes(&l, &f(&[("gametagsand", "coop,pvp")])));
    assert!(!passes(&l, &f(&[("gametagsnor", "hard")])));
    assert!(passes(
        &l,
        &f(&[("hasplayers", ""), ("name_match", "*server")])
    ));
    assert!(!passes(&l, &f(&[("noplayers", "")])));
    assert!(!passes(&l, &f(&[("dedicated", "1")])));
    // Groups take the next N filters, as the master server reads them.
    assert!(!passes(
        &l,
        &f(&[
            ("or", "2"),
            ("map", "Desert"),
            ("map", "Snow"),
            ("gamedir", "mygame")
        ])
    ));
    assert!(passes(
        &l,
        &f(&[
            ("or", "2"),
            ("map", "Desert"),
            ("map", "forest"),
            ("gamedir", "mygame")
        ])
    ));
    assert!(passes(&l, &f(&[("nor", "1"), ("map", "Desert")])));
    assert!(!passes(
        &l,
        &f(&[("nand", "2"), ("map", "forest"), ("gamedir", "mygame")])
    ));
    assert!(
        passes(
            &l,
            &f(&[
                ("and", "2"),
                ("or", "2"),
                ("map", "x"),
                ("map", "forest"),
                ("gamedir", "mygame")
            ])
        ),
        "a group in a group"
    );
    assert!(
        passes(&l, &f(&[("full", "1"), ("empty", "1")])),
        "Steam's own keys"
    );
    assert_eq!(
        rejecting_filter(
            &l,
            &f(&[("gamedir", "mygame"), ("gametagsand", "coop,pvp")])
        )
        .as_deref(),
        Some("gametagsand=\"coop,pvp\"")
    );
    assert_eq!(
        rejecting_filter(
            &l,
            &f(&[
                ("gamedir", "mygame"),
                ("gametagsand", "coop"),
                ("gametagsand", "hard")
            ])
        ),
        None
    );
}

#[test]
fn server_ids_are_game_servers() {
    let host = PeerId([7; 16]);
    let anon = new_server_id(host, true);
    assert_eq!(anon >> 56, 1, "public universe");
    assert_eq!((anon >> 52) & 0xf, 4, "anonymous game server");
    assert_ne!(anon as u32, 0, "account id");
    assert_eq!((new_server_id(host, false) >> 52) & 0xf, 3, "game server");
    assert_eq!(
        new_server_id(host, false),
        new_server_id(PeerId([7; 16]), false),
        "the same every run"
    );
    assert!(hosted_by(anon, host) && hosted_by(new_server_id(host, false), host));
    assert!(!hosted_by(anon, PeerId([8; 16])), "another player's");
    assert_ne!(
        new_server_id(host, false),
        crate::steam::ids::lan_steam_id(host)
    );
    assert_eq!(size_of::<ClientApprove>(), 16);
    assert_eq!(size_of::<KeyValue>(), 512);
}

#[test]
fn wildcards_match_like_steam() {
    assert!(wildcard("*lan*", "My LAN party"));
    assert!(wildcard("my*", "My server"));
    assert!(!wildcard("my*", "Your server"));
    assert!(wildcard("exact", "EXACT"));
}

#[test]
fn public_ip_reports_zero_before_logon_and_ipv4_after() {
    let ip = SteamIpAddress::ipv4(0x7f00_0001);
    let kind = ip.kind;
    assert_eq!(kind, 0);
    assert_eq!(&ip.addr[..4], &0x7f00_0001u32.to_ne_bytes());
    assert_eq!(&ip.addr[4..], &[0u8; 12]);

    let saved = crate::sys::lock(&STATE.inner).server.clone();
    {
        let mut st = crate::sys::lock(&STATE.inner);
        st.server = Some(Server {
            logged_on: false,
            ip: 0x0a00_0002,
            ..Server::default()
        });
    }
    assert_eq!(public_ip_v4(), 0);
    {
        let mut st = crate::sys::lock(&STATE.inner);
        st.server = Some(Server {
            logged_on: true,
            ip: 0x0a00_0002,
            ..Server::default()
        });
    }
    assert_eq!(public_ip_v4(), 0x0a00_0002);
    {
        let mut st = crate::sys::lock(&STATE.inner);
        st.server = Some(Server {
            logged_on: true,
            ip: 0,
            ..Server::default()
        });
    }
    assert_ne!(public_ip_v4(), 0);
    crate::sys::lock(&STATE.inner).server = saved;
}

#[test]
fn public_ip_slots_resolve_across_game_server_versions() {
    assert_eq!(
        crate::steam::obj::slot("SteamGameServer014", "GetPublicIP"),
        Some(33)
    );
    assert_eq!(
        crate::steam::obj::slot("SteamGameServer012", "GetPublicIP_old~0"),
        Some(36)
    );
}

#[test]
fn player_at_resolves_vlan_and_loopback_self_connect() {
    let local_peer = PeerId([0x41; 16]);
    let remote_vlan_peer = PeerId([0x42; 16]);
    let local_vip = peerparty_core::redact::vlan_ip(&local_peer.0);
    let remote_vip = peerparty_core::redact::vlan_ip(&remote_vlan_peer.0);
    let self_id = 76561197960287999u64;
    let remote_lo_id = 76561197960287988u64;

    // Local VLAN IP resolves via vlan::peer_for_vlan_ip.
    assert_eq!(
        player_at_with(
            u32::from(local_vip),
            |ip| (ip == local_vip).then_some(local_peer),
            |_| None,
            |_| None,
            || self_id,
        ),
        Some(steam_id(local_peer))
    );
    // Remote VLAN IP falls back to ipfwd::forwarded_peer.
    assert_eq!(
        player_at_with(
            u32::from(remote_vip),
            |_| None,
            |ip| (ip == remote_vip).then_some(remote_vlan_peer),
            |_| None,
            || self_id,
        ),
        Some(steam_id(remote_vlan_peer))
    );
    // Loopback with no remote loopback peer resolves to local listen-server client.
    let lo = u32::from(std::net::Ipv4Addr::LOCALHOST);
    assert_eq!(
        player_at_with(lo, |_| None, |_| None, |_| None, || self_id),
        Some(self_id)
    );
    // Loopback with my_steam_id == 0 returns None.
    assert_eq!(player_at_with(lo, |_| None, |_| None, |_| None, || 0), None);
    // Loopback with a matching remote loopback peer prefers that peer over self.
    assert_eq!(
        player_at_with(lo, |_| None, |_| None, |_| Some(remote_lo_id), || self_id),
        Some(remote_lo_id)
    );
}

#[test]
fn send_user_connect_auth_blob_round_trip() {
    let key = peerparty_core::identity_key::IdentityKey::generate();
    let peer = PeerId::of_key(&key.public());
    let expected_id = steam_id(peer);
    let nonce = [0x3Cu8; 16];
    let sig = key.sign_ticket("", &nonce);
    let mut proof = Vec::with_capacity(4 + 32 + 16 + 64);
    proof.extend_from_slice(b"PPAT");
    proof.extend_from_slice(&key.public());
    proof.extend_from_slice(&nonce);
    proof.extend_from_slice(&sig);

    let mut blob = [0u8; 256];
    let n = crate::steam::p2p::write_game_conn_blob(
        blob.as_mut_ptr(),
        blob.len() as i32,
        expected_id,
        &proof,
    );
    assert_eq!(n as usize, crate::steam::p2p::GAME_CONN_LEN);

    // Valid PeerParty ticket from a known peer resolves exact SteamID without needing IP lookup.
    assert_eq!(
        resolve_connect_user(&blob[..n as usize], |p| p == peer, || None),
        Ok(Some(expected_id))
    );

    // Self-signed PeerParty ticket from an unknown/blocked peer is rejected.
    assert_eq!(
        resolve_connect_user(&blob[..n as usize], |_| false, || Some(12345)),
        Err(())
    );

    // Tampered PeerParty ticket is rejected (never falls back to IP).
    let mut bad = blob;
    bad[n as usize - 1] ^= 0x01;
    assert_eq!(
        resolve_connect_user(&bad[..n as usize], |_| true, || Some(12345)),
        Err(())
    );

    // Non-PeerParty ticket falls back cleanly to IP lookup.
    assert_eq!(
        resolve_connect_user(b"other-ticket", |_| true, || Some(98765)),
        Ok(Some(98765))
    );
    assert_eq!(resolve_connect_user(&[], |_| true, || None), Ok(None));
}

#[test]
fn gs_state_reset_clears_server_browser_and_advert_state() {
    let state = GsState::new();
    {
        let mut st = crate::sys::lock(&state.inner);
        st.server = Some(Server {
            id: 42,
            logged_on: true,
            ..Server::default()
        });
        st.advert = Some("adv-1".into());
        st.dirty = true;
        st.hosts.insert(42, PeerId([1; 16]));
    }
    crate::sys::lock(&state.pending_empty).push((1, 0));
    crate::sys::lock(&state.delivering).push(7);
    *crate::sys::lock(&state.published) = Some((42, 27015, "srv".into(), true));
    *crate::sys::lock(&state.pending_join) =
        Some(PendingJoin::new("host".into(), "127.0.0.1:27015"));
    state
        .atomics
        .has_pending_join
        .store(true, Ordering::Release);
    state.atomics.server_started.store(true, Ordering::Relaxed);
    state.atomics.pipes_logged.store(3, Ordering::Relaxed);
    state
        .atomics
        .shared_server_dispatch
        .store(true, Ordering::Relaxed);
    state.atomics.get_pipe.store(0x1111, Ordering::Relaxed);
    state
        .atomics
        .get_client_pipe
        .store(0x2222, Ordering::Relaxed);

    state.reset();

    {
        let st = crate::sys::lock(&state.inner);
        assert!(st.server.is_none());
        assert!(st.advert.is_none());
        assert!(!st.dirty);
        assert!(st.lists.is_empty());
        assert!(st.queries.is_empty());
        assert!(st.hosts.is_empty());
    }
    assert!(crate::sys::lock(&state.pending_empty).is_empty());
    assert!(crate::sys::lock(&state.delivering).is_empty());
    assert!(crate::sys::lock(&state.published).is_none());
    assert!(crate::sys::lock(&state.pending_join).is_none());
    assert!(!state.atomics.has_pending_join.load(Ordering::Acquire));
    assert!(!state.atomics.server_started.load(Ordering::Relaxed));
    assert_eq!(state.atomics.pipes_logged.load(Ordering::Relaxed), 0);
    assert!(!state.atomics.shared_server_dispatch.load(Ordering::Relaxed));
    assert_eq!(state.atomics.get_pipe.load(Ordering::Relaxed), 0);
    assert_eq!(state.atomics.get_client_pipe.load(Ordering::Relaxed), 0);
}

#[test]
fn unauthenticated_bot_id_is_anon_game_server_and_positive_i32() {
    for _ in 0..32 {
        let id = server::unauthenticated_bot_id();
        assert_eq!((id >> 56) & 0xff, 1, "public universe");
        assert_eq!((id >> 52) & 0xf, 4, "k_EAccountTypeAnonGameServer");
        let acc = id as u32;
        assert!(acc >= 1 && (acc as i32) > 0, "positive signed i32 account");
    }
}

#[test]
fn local_ipv4_prefers_virtual_lan_ip_over_route_probe() {
    let vip = std::net::Ipv4Addr::new(10, 240, 0, 2);
    let physical = std::net::Ipv4Addr::new(192, 168, 1, 50);

    assert_eq!(
        local_ipv4_with(Some(vip), || panic!(
            "route probe must not run when vlan is active"
        )),
        vip
    );
    assert_eq!(local_ipv4_with(None, || physical), physical);
}

#[test]
fn listed_server_address_prefers_virtual_lan_ip() {
    let vip = std::net::Ipv4Addr::new(10, 240, 0, 2);
    let lan_ip = std::net::IpAddr::V4(std::net::Ipv4Addr::new(192, 168, 1, 50));

    assert_eq!(
        advert::listed_server_address(Some(vip), Some(lan_ip), 27015).as_deref(),
        Some("10.240.0.2:27015")
    );
    assert_eq!(
        advert::listed_server_address(Some(vip), None, 27015).as_deref(),
        Some("10.240.0.2:27015")
    );
    assert_eq!(
        advert::listed_server_address(None, Some(lan_ip), 27015).as_deref(),
        Some("192.168.1.50:27015")
    );
    assert_eq!(advert::listed_server_address(None, None, 27015), None);
}

#[test]
fn wildcard_matches_edge_cases_case_insensitively_and_utf8() {
    assert!(advert::wildcard("", ""));
    assert!(!advert::wildcard("", "a"));
    assert!(advert::wildcard("*", ""));
    assert!(advert::wildcard("**", ""));
    assert!(advert::wildcard("***", "anything"));
    assert!(advert::wildcard("abc", "AbC"));
    assert!(!advert::wildcard("abc", "abcd"));
    assert!(!advert::wildcard("abcd", "abc"));
    assert!(advert::wildcard("a*", "ab"));
    assert!(advert::wildcard("a*", "A"));
    assert!(!advert::wildcard("a*", "ba"));
    assert!(advert::wildcard("*b", "ab"));
    assert!(advert::wildcard("*B", "b"));
    assert!(!advert::wildcard("*b", "ba"));
    assert!(advert::wildcard("foo*bar*baz", "FOOxBARbarBAZ"));
    assert!(!advert::wildcard("foo*bar*baz", "fooxbarxba"));
    assert!(advert::wildcard("*a*a", "aa"));
    assert!(!advert::wildcard("*a*a", "a"));
    assert!(advert::wildcard("*a*b*", "xxAyyBzz"));
    assert!(advert::wildcard("café*LAN", "CAFé server lan"));
    assert!(!advert::wildcard("café*LAN", "cafe server lan"));
    assert!(advert::wildcard("日本語*テスト", "日本語-123-テスト"));
    assert!(!advert::wildcard("日本語*テスト", "日本語-123-テス"));
}

#[test]
fn filters_preserve_empty_groups_cursor_advance_tags_and_gameaddr() {
    let ip_u32 = u32::from(std::net::Ipv4Addr::new(192, 168, 1, 77));
    let l = advert(&[
        ("gamedir", "mygame"),
        ("map", "Forest"),
        ("tags", "CoOp, Hard"),
        ("gamedata", "Season1, PvE"),
        ("ip", &ip_u32.to_string()),
        ("port", "27015"),
        ("qport", "0"),
        ("max", "4"),
        ("players", "1\t0\tA\n2\t10\tB"),
    ]);
    let f = |v: &[(&str, &str)]| {
        v.iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect::<Vec<_>>()
    };

    // Empty group semantics: and -> true, or -> true, nand -> false, nor -> true.
    assert!(passes(&l, &f(&[("AND", "0")])));
    assert!(passes(&l, &f(&[("OR", "0")])));
    assert!(!passes(&l, &f(&[("NAND", "0")])));
    assert!(passes(&l, &f(&[("NOR", "0")])));

    // Cursor must advance past all N group members even if an earlier member decides the result.
    let mut at = 0;
    let group_filters = f(&[
        ("and", "2"),
        ("map", "Desert"),
        ("map", "Forest"),
        ("gamedir", "mygame"),
    ]);
    let item = item_of(&l);
    assert!(!advert::one_filter(&l, &item, &group_filters, &mut at, 0));
    assert_eq!(at, 3, "and must consume all group members");

    // Case-insensitive tag_list matching without allocations.
    assert!(passes(&l, &f(&[("GAMETAGSAND", " coop , HARD ")])));
    assert!(!passes(&l, &f(&[("GAMETAGSNOR", "coop,missing")])));
    assert!(passes(&l, &f(&[("GAMEDATAAND", "season1, pve")])));
    assert!(passes(&l, &f(&[("GAMEDATAOR", "missing,PVE")])));

    // gameaddr with and without port.
    let addr = std::net::Ipv4Addr::from(item.ip);
    let addr_str = addr.to_string();
    let addr_port = format!("{addr}:27015");
    let bad_port = format!("{addr}:27016");
    let bad_ip = format!("{addr}1");
    assert!(passes(&l, &f(&[("GAMEADDR", &addr_str)])));
    assert!(passes(&l, &f(&[("gameaddr", &addr_port)])));
    assert!(!passes(&l, &f(&[("gameaddr", &bad_port)])));
    assert!(!passes(&l, &f(&[("gameaddr", &bad_ip)])));

    // filter_item returns the built ServerItem on accept and matching error on reject.
    assert_eq!(
        advert::filter_item(&l, &f(&[("gamedir", "mygame")]))
            .ok()
            .map(|i| i.connection_port),
        Some(27015)
    );
    assert_eq!(
        rejecting_filter(&l, &f(&[("gamedir", "other")])).as_deref(),
        Some("gamedir=\"other\"")
    );
}

#[test]
fn player_count_of_matches_players_of_len() {
    for raw in [
        "",
        "not-a-player",
        "1\t0\tAlice",
        "1\t0\tAlice\nbadline\n2\tnotanint\tBob\n3\t42\t",
        "10\t1\tA\n20\t2\tB\n30\t3\tC",
    ] {
        let l = advert(&[("players", raw)]);
        assert_eq!(advert::player_count_of(&l), players_of(&l).len(), "{raw:?}");
    }
}

#[test]
fn matches_address_checks_ports_and_ip_without_item_of() {
    let ip = u32::from(std::net::Ipv4Addr::new(10, 0, 0, 5));
    let l = advert(&[("ip", &ip.to_string()), ("port", "27015"), ("qport", "0")]);
    assert!(browser::matches_address(&l, ip, 27015));
    assert!(!browser::matches_address(&l, ip, 27016));
    assert!(browser::matches_address(
        &l,
        u32::from(std::net::Ipv4Addr::LOCALHOST),
        27015
    ));

    let l2 = advert(&[
        ("ip", &ip.to_string()),
        ("port", "27015"),
        ("qport", "27016"),
    ]);
    assert!(browser::matches_address(&l2, ip, 27016));
    assert!(!browser::matches_address(&l2, ip, 27017));
}

#[test]
fn pick_unseen_first_prefers_unknown_peer_then_falls_back_to_first() {
    assert_eq!(
        server::pick_unseen_first([10, 20, 30], |id| id == 10),
        Some(20)
    );
    assert_eq!(server::pick_unseen_first([10, 20, 30], |_| true), Some(10));
    assert_eq!(server::pick_unseen_first([10, 20, 30], |_| false), Some(10));
    assert_eq!(server::pick_unseen_first([], |_| false), None);
}
