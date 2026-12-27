use super::*;

#[test]
fn callback_structs_have_steams_layout() {
    assert_eq!(size_of::<LobbyEnterT>(), 24);
    assert_eq!(size_of::<LobbyCreatedT>(), 16);
    assert_eq!(size_of::<LobbyDataUpdateT>(), 24);
    assert_eq!(size_of::<LobbyChatUpdateT>(), 32);
    assert_eq!(size_of::<LobbyChatMsgT>(), 24);
    assert_eq!(size_of::<LobbyGameCreatedT>(), 24);
    assert_eq!(size_of::<LobbyKickedT>(), 24);
}

#[test]
fn lobby_ids_are_lobby_chat_ids_and_round_trip() {
    let id = new_lobby_id();
    assert_eq!(id >> 56, 1);
    assert_eq!((id >> 52) & 0xf, 8, "chat account");
    assert_eq!((id >> 32) & 0xfffff, 0x60000, "lobby instance flags");
    assert_eq!(steam_lobby(&core_id(id)), Some(id));
    assert_eq!(
        steam_lobby("0123abcd"),
        None,
        "EOS lobby ids aren't Steam's"
    );
}

#[test]
fn filters_compare_the_lobby_value_with_the_filters() {
    let mut l = Lobby::new(NS);
    l.attrs.push(Attr {
        key: "level".into(),
        value: Value::Str("5".into()),
        public: true,
    });
    l.attrs.push(Attr {
        key: "mode".into(),
        value: Value::Str("coop".into()),
        public: true,
    });
    let num = |v, c| passes(&l, &Filter::Num("level".into(), v, c));
    assert!(num(5, 0) && num(6, -1) && num(5, -2) && num(4, 1) && num(5, 2) && num(4, 3));
    assert!(!num(5, -1) && !num(5, 1) && !num(5, 3));
    assert!(passes(&l, &Filter::Str("mode".into(), "coop".into(), 0)));
    assert!(!passes(&l, &Filter::Str("mode".into(), "pvp".into(), 0)));
    assert!(!passes(&l, &Filter::Str("missing".into(), "x".into(), 0)));
    assert!(passes(&l, &Filter::Str("missing".into(), "x".into(), 3)));
}

#[test]
fn the_first_near_filter_sorts_first_and_huge_values_dont_overflow() {
    let lobby = |id: &str, level: &str, region: &str| {
        let mut l = Lobby::new(NS);
        l.id = id.into();
        l.attrs.push(Attr {
            key: "level".into(),
            value: Value::Str(level.into()),
            public: true,
        });
        l.attrs.push(Attr {
            key: "region".into(),
            value: Value::Str(region.into()),
            public: true,
        });
        l
    };
    let all = [
        lobby("a", "10", "1"),
        lobby("b", "5", "9"),
        lobby("c", "5", "2"),
        lobby("d", "-9223372036854775808", "2"),
    ];
    let w = Wanted {
        near: vec![("level".into(), 5), ("region".into(), 1)],
        ..Default::default()
    };
    let ids: Vec<String> = filtered(&all, &w).into_iter().map(|l| l.id).collect();
    assert_eq!(ids, ["c", "b", "a", "d"]);
    let w = Wanted {
        max_results: Some(1),
        filters: vec![Filter::Num("region".into(), 2, 0)],
        ..Default::default()
    };
    let ids: Vec<String> = filtered(&all, &w).into_iter().map(|l| l.id).collect();
    assert_eq!(ids, ["c"]);
}

#[test]
fn entering_a_regular_lobby_leaves_the_other_regular_ones() {
    // Private (0), friends-only (1), public (2) are regular; invisible (3) isn't.
    let mine = [(10, 0), (11, 2), (12, TYPE_INVISIBLE), (13, 1)];
    assert_eq!(regular_to_leave(&mine, 13), vec![10, 11]);
    // Entering an invisible lobby leaves nothing.
    assert!(regular_to_leave(&mine, 12).is_empty());
    assert!(regular_to_leave(&[(13, 0)], 13).is_empty());
}

#[test]
fn private_unique_lobbies_are_invite_only() {
    assert_eq!(permission(4, true), Permission::InviteOnly);
    assert_eq!(permission(3, true), Permission::Public);
}

#[test]
fn game_server_round_trips() {
    assert_eq!(
        parse_server(&server_text(0x0a000001, 27015, 42)),
        Some((0x0a000001, 27015, 42))
    );
}

#[test]
fn join_lobby_waits_for_roster_and_suppresses_initial_chat_updates() {
    let host = PeerId::random();
    let me = PeerId::random();
    let third = PeerId::random();
    let lobby = 42u64;

    // Case 1: initial Msg::State already landed before JoinDone is processed.
    let mut st = State::default();
    assert!(st.begin_join_enter(lobby, 10, me, [host, me]));
    assert!(
        !st.on_member_joined(lobby, me, host),
        "existing host must not fire ENTERED"
    );
    assert!(
        !st.on_member_joined(lobby, me, me),
        "self must not fire ENTERED"
    );
    assert!(
        st.on_member_joined(lobby, me, third),
        "new peer after join fires ENTERED"
    );
    // Leaving and rejoining fires ENTERED again.
    st.on_member_left(lobby, third);
    assert!(
        st.on_member_joined(lobby, me, third),
        "rejoining peer fires ENTERED"
    );

    // Case 2: JoinDone arrived before Msg::State (only host or empty roster so far).
    let mut st = State::default();
    assert!(
        !st.begin_join_enter(lobby, 11, me, [host]),
        "LobbyEnter must wait for self in roster"
    );
    assert!(st.is_pending_enter(lobby));
    assert_eq!(
        st.finish_pending_enter(lobby, me, [host]),
        None,
        "still missing self"
    );
    assert!(
        !st.on_member_joined(lobby, me, host),
        "suppressed while pending enter"
    );
    assert!(
        !st.on_member_left(lobby, third),
        "leave suppressed while pending enter"
    );
    // Initial Msg::State arrives with [host, me]: releases LobbyEnter with call 11 and seeds roster.
    assert_eq!(st.finish_pending_enter(lobby, me, [host, me]), Some(11));
    assert!(!st.is_pending_enter(lobby));
    assert!(
        !st.on_member_joined(lobby, me, host),
        "host from initial snapshot suppressed"
    );
    assert!(
        !st.on_member_joined(lobby, me, me),
        "self from initial snapshot suppressed"
    );
    assert!(
        st.on_member_joined(lobby, me, third),
        "subsequent join fires ENTERED"
    );
    assert!(
        st.on_member_left(lobby, third),
        "leave after enter fires LEFT"
    );

    // Case 3: Host creates lobby, then a joiner arrives.
    let mut st = State::default();
    st.note_lobby_entered(lobby, [host]);
    assert!(!st.on_member_joined(lobby, host, host));
    assert!(st.on_member_joined(lobby, host, me));
}

#[test]
fn negative_indices_and_forget_lobby_cleanup() {
    let lobby = 777_001u64;
    let mut l = Lobby::new(NS);
    l.id = core_id(lobby);
    l.attrs.push(Attr {
        key: "mode".into(),
        value: Value::Str("coop".into()),
        public: true,
    });
    l.members.push(peerparty_core::Member {
        id: PeerId::random(),
        attrs: Vec::new(),
    });
    {
        let mut st = crate::steam::lock_sdk(&STATE.inner, "steam.mm.s");
        st.results.push(lobby);
        st.known.insert(lobby, l);
        st.joins.insert(core_id(lobby), 99);
    }

    let mut out = 123u64;
    // SAFETY: `out` is a valid stack-allocated `u64` out-pointer.
    unsafe { get_lobby_by_index(0, &mut out, -1) };
    assert_eq!(out, 0);

    out = 123;
    // SAFETY: `out` is a valid stack-allocated `u64` out-pointer.
    unsafe { get_lobby_member_by_index(0, &mut out, lobby, -1) };
    assert_eq!(out, 0);

    let mut kbuf = [0 as c_char; 16];
    let mut vbuf = [0 as c_char; 16];
    assert_eq!(
        // SAFETY: `kbuf` and `vbuf` are writable 16-byte stack buffers matching the sizes passed.
        unsafe {
            get_lobby_data_by_index(0, lobby, -1, kbuf.as_mut_ptr(), 16, vbuf.as_mut_ptr(), 16)
        },
        0
    );
    assert_eq!(
        // SAFETY: `kbuf` and `vbuf` are writable 16-byte stack buffers matching the sizes passed.
        unsafe {
            get_lobby_data_by_index(0, lobby, 0, kbuf.as_mut_ptr(), 16, vbuf.as_mut_ptr(), 16)
        },
        1
    );

    forget_lobby(lobby);
    {
        let mut st = crate::steam::lock_sdk(&STATE.inner, "steam.mm.s");
        assert!(!st.joins.contains_key(&core_id(lobby)));
        st.results.retain(|id| *id != lobby);
        st.known.remove(&lobby);
    }
}

#[test]
fn resolve_lobby_game_server_ip_prefers_virtual_lan_ip() {
    let vip = std::net::Ipv4Addr::new(10, 240, 0, 1);
    let loopback = u32::from(std::net::Ipv4Addr::LOCALHOST);
    let lan_ip = std::net::Ipv4Addr::new(192, 168, 1, 50);
    let stand_in = std::net::Ipv4Addr::new(198, 18, 0, 2);

    // Another local split-screen slot: always prefer its virtual LAN IP over 0, loopback,
    // physical LAN IP, or already-matching virtual IP.
    for advertised in [0, loopback, u32::from(lan_ip), u32::from(vip)] {
        assert_eq!(
            resolve_lobby_game_server_ip(
                advertised,
                27015,
                false,
                Some(vip),
                Some(std::net::IpAddr::V4(lan_ip)),
                Some(std::net::IpAddr::V4(lan_ip)),
            ),
            u32::from(vip)
        );
    }

    // Own lobby or zero port: leave advertised IP untouched.
    assert_eq!(
        resolve_lobby_game_server_ip(
            loopback,
            27015,
            true,
            Some(vip),
            Some(std::net::IpAddr::V4(lan_ip)),
            Some(std::net::IpAddr::V4(lan_ip)),
        ),
        loopback
    );
    assert_eq!(
        resolve_lobby_game_server_ip(
            loopback,
            0,
            false,
            Some(vip),
            Some(std::net::IpAddr::V4(lan_ip)),
            Some(std::net::IpAddr::V4(lan_ip)),
        ),
        loopback
    );

    // Without virtual LAN IP: rewrite 0, loopback, and stand-in peers to game_address;
    // preserve explicit non-loopback LAN IP for direct LAN peers.
    assert_eq!(
        resolve_lobby_game_server_ip(
            0,
            27015,
            false,
            None,
            Some(std::net::IpAddr::V4(lan_ip)),
            Some(std::net::IpAddr::V4(lan_ip)),
        ),
        u32::from(lan_ip)
    );
    assert_eq!(
        resolve_lobby_game_server_ip(
            loopback,
            27015,
            false,
            None,
            Some(std::net::IpAddr::V4(lan_ip)),
            Some(std::net::IpAddr::V4(lan_ip)),
        ),
        u32::from(lan_ip)
    );
    assert_eq!(
        resolve_lobby_game_server_ip(
            u32::from(lan_ip),
            27015,
            false,
            None,
            Some(std::net::IpAddr::V4(stand_in)),
            Some(std::net::IpAddr::V4(stand_in)),
        ),
        u32::from(stand_in)
    );
    // Remote LAN peer advertising its own split-screen virtual IP: rewrite to its LAN IP.
    assert_eq!(
        resolve_lobby_game_server_ip(
            u32::from(vip),
            27015,
            false,
            None,
            Some(std::net::IpAddr::V4(lan_ip)),
            Some(std::net::IpAddr::V4(lan_ip)),
        ),
        u32::from(lan_ip)
    );
    let other_ip = u32::from(std::net::Ipv4Addr::new(192, 168, 1, 99));
    assert_eq!(
        resolve_lobby_game_server_ip(
            other_ip,
            27015,
            false,
            None,
            Some(std::net::IpAddr::V4(lan_ip)),
            Some(std::net::IpAddr::V4(lan_ip)),
        ),
        other_ip
    );
}

#[test]
fn copy_out_does_not_split_multibyte_utf8() {
    let mut buf = [0x7Fi8; 6];
    copy_out(buf.as_mut_ptr(), buf.len() as i32, "日本語");
    let bytes: Vec<u8> = buf.iter().map(|&b| b as u8).collect();
    let end = bytes.iter().position(|&b| b == 0).unwrap();
    assert_eq!(std::str::from_utf8(&bytes[..end]), Ok("日"));
}

#[test]
fn get_lobby_chat_entry_handles_unaligned_csteamid_out_pointer() {
    let lobby = 0x0186_0000_0000_0854u64;
    let sender = 0x0110_0001_1234_5678u64;
    let chat_id = crate::steam::lock_sdk(&STATE.inner, "steam.mm.s")
        .chat
        .push(lobby, (sender, 1, b"hi".to_vec()));
    let mut user_buf = [0xAAu8; 16];
    // SAFETY: `user_buf` is 16 bytes, so `add(1)` stays within bounds with 15 bytes remaining.
    let unaligned = unsafe { user_buf.as_mut_ptr().add(1) }.cast::<u64>();
    let mut data = [0u8; 8];
    let mut kind = 0i32;
    // SAFETY: `unaligned`, `data`, and `kind` point to valid writable stack buffers.
    let n = unsafe {
        get_lobby_chat_entry(
            0,
            lobby,
            chat_id as i32,
            unaligned,
            data.as_mut_ptr(),
            data.len() as i32,
            &mut kind,
        )
    };
    crate::steam::lock_sdk(&STATE.inner, "steam.mm.s")
        .chat
        .forget(lobby);
    assert_eq!(n, 2);
    assert_eq!(&data[..2], b"hi");
    assert_eq!(kind, 1);
    assert_eq!(user_buf[0], 0xAA);
    assert_eq!(&user_buf[1..9], &sender.to_le_bytes());
    assert_eq!(user_buf[9], 0xAA);
}

#[test]
fn visible_skips_hidden_attrs_with_count_and_nth() {
    let attrs = vec![
        Attr {
            key: format!("{HIDDEN}owner"),
            value: Value::Str("hidden".into()),
            public: true,
        },
        Attr {
            key: "map".into(),
            value: Value::Str("arena".into()),
            public: true,
        },
        Attr {
            key: "mode".into(),
            value: Value::Str("coop".into()),
            public: true,
        },
    ];
    assert_eq!(visible(&attrs).count(), 2);
    assert_eq!(visible(&attrs).next().map(|a| a.key.as_str()), Some("map"));
    assert_eq!(visible(&attrs).nth(1).map(|a| a.key.as_str()), Some("mode"));
    assert!(visible(&attrs).nth(2).is_none());
}
