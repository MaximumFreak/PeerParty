use super::*;

const SHARED: u64 = 76561197960270388; // a shared account id 0x1234

fn p(b: u8) -> PeerId {
    PeerId([b; 16])
}

#[test]
fn clash_with_us_and_between_others_shows_other_ids() {
    let none = HashSet::new();
    let me = p(5);
    // An older copy telling our SteamID: shown under an ordered one, and we clash.
    let (s, clash, newly) = work_out(
        SHARED,
        me,
        &[Told {
            peer: p(1),
            net: Some(SHARED),
            game: None,
        }],
        &none,
    );
    assert!(clash);
    assert_eq!(newly, vec![p(1)]);
    assert_eq!(s[&p(1)].shown, ordered_steam_id(SHARED, me, p(1)));
    // An aware copy that already moved to its LAN SteamID: its game is on ours, so
    // it's shown under an ordered one too, and we clash.
    let (s, clash, newly) = work_out(
        SHARED,
        me,
        &[Told {
            peer: p(1),
            net: Some(lan_steam_id(p(1))),
            game: Some(SHARED),
        }],
        &none,
    );
    assert!(clash);
    assert_eq!(newly, vec![p(1)]);
    assert_eq!(s[&p(1)].shown, ordered_steam_id(SHARED, me, p(1)));
    // Two others on one SteamID (we're someone else): both shown under LAN ones.
    let told = [
        Told {
            peer: p(1),
            net: Some(SHARED),
            game: None,
        },
        Told {
            peer: p(2),
            net: Some(SHARED),
            game: None,
        },
    ];
    let (s, clash, _) = work_out(76561197960265729, me, &told, &none);
    assert!(!clash);
    assert_ne!(s[&p(1)].shown, s[&p(2)].shown);
    assert_ne!(s[&p(1)].shown, SHARED);
    // No clash: SteamIDs pass through.
    let (s, clash, newly) = work_out(
        SHARED,
        me,
        &[Told {
            peer: p(1),
            net: Some(SHARED + 1),
            game: Some(SHARED + 1),
        }],
        &none,
    );
    assert!(!clash && newly.is_empty());
    assert_eq!(s[&p(1)].shown, SHARED + 1);
    // Sticky: once shown under a LAN SteamID, it stays.
    let sticky: HashSet<PeerId> = [p(1)].into();
    let (s, _, _) = work_out(
        SHARED,
        me,
        &[Told {
            peer: p(1),
            net: Some(SHARED + 1),
            game: None,
        }],
        &sticky,
    );
    assert_eq!(s[&p(1)].shown, lan_steam_id(p(1)));
}

#[test]
fn ordered_ids_keep_one_order_on_every_copy() {
    // Each copy's game is on SHARED (account 0x1234) and sees itself as SHARED. Whoever's
    // LAN id sorts first is below SHARED on the others' screens and they're above it on
    // its own: every screen has the same player first (a game's player 1 slot).
    for (x, y) in [
        (p(1), p(2)),
        (p(0x80), p(0x7f)),
        (PeerId([0; 16]), PeerId([255; 16])),
    ] {
        let (first, second) = if x.0 < y.0 { (x, y) } else { (y, x) };
        let second_on_first = ordered_steam_id(SHARED, first, second);
        let first_on_second = ordered_steam_id(SHARED, second, first);
        assert!(SHARED < second_on_first, "{second_on_first}");
        assert!(first_on_second < SHARED, "{first_on_second}");
        for id in [second_on_first, first_on_second] {
            assert_eq!(
                id >> 32,
                SHARED >> 32,
                "same universe, type and instance as ours"
            );
            assert!(id as u32 >= MIN_ACCOUNT && id != SHARED);
            assert_eq!(id.to_string().len(), SHARED.to_string().len());
        }
    }
    // Three copies: A < B < C on every screen.
    let (a, b, c) = (p(1), p(2), p(3));
    assert!(ordered_steam_id(SHARED, a, b) < ordered_steam_id(SHARED, a, c));
    assert!(ordered_steam_id(SHARED, b, a) < SHARED && SHARED < ordered_steam_id(SHARED, b, c));
    assert!(ordered_steam_id(SHARED, c, a) < ordered_steam_id(SHARED, c, b));
    assert!(ordered_steam_id(SHARED, c, b) < SHARED);
    // No room below account 1: a LAN SteamID instead.
    assert_eq!(
        ordered_steam_id(1 << 56 | 1 << 52 | 1 << 32 | 1, b, a),
        lan_steam_id(a)
    );
    // No room above i32::MAX: a LAN SteamID instead, and never sets bit 31.
    let at_i32_max = (1u64 << 56) | (1u64 << 52) | (1u64 << 32) | (i32::MAX as u64);
    assert_eq!(ordered_steam_id(at_i32_max, a, b), lan_steam_id(b));
    let above_i32_max = (1u64 << 56) | (1u64 << 52) | (1u64 << 32) | 0x9000_0000;
    assert!((ordered_steam_id(above_i32_max, b, a) as u32) <= i32::MAX as u32);
    assert_eq!(ordered_steam_id(above_i32_max, a, b), lan_steam_id(b));
    for peer in [PeerId([0; 16]), PeerId([0x7f; 16]), PeerId([0xff; 16])] {
        let id = lan_steam_id(peer);
        let acc = id as u32;
        assert!((LAN_ACCOUNT_BASE..=i32::MAX as u32).contains(&acc));
        assert!((acc as i32) > 0);
        let legacy = legacy_lan_steam_id(peer);
        assert!((legacy as u32) >= 0x8000_0000);
        let ordered = ordered_steam_id(SHARED, PeerId([0; 16]), peer);
        assert!((ordered as u32) <= i32::MAX as u32);
    }
}

#[test]
fn three_copies_agree_on_who_is_who() {
    // A and B share SHARED and have both moved; C (real account) sees them by their
    // network SteamIDs. A copy naming B to C names B's network SteamID, which C shows.
    let (a, b, c) = (p(1), p(2), p(3));
    let real = 76561198000000001;
    let told_by = |x: PeerId| match x {
        x if x == c => Told {
            peer: c,
            net: Some(real),
            game: Some(real),
        },
        x => Told {
            peer: x,
            net: Some(lan_steam_id(x)),
            game: Some(SHARED),
        },
    };
    let none = HashSet::new();
    let (from_a, ..) = work_out(SHARED, a, &[told_by(b), told_by(c)], &none);
    let (from_b, ..) = work_out(SHARED, b, &[told_by(a), told_by(c)], &none);
    let (from_c, ..) = work_out(real, c, &[told_by(a), told_by(b)], &none);
    assert_eq!(from_c[&b].shown, lan_steam_id(b));
    assert_eq!(from_a[&c].shown, real);
    assert_eq!(from_b[&c].shown, real);
    assert!(from_b[&a].shown < SHARED && SHARED < from_a[&b].shown);
    // A's game names B (as A shows it) and itself to C.
    let out = swaps_out(Some(from_a[&c]), &[from_a[&b]], SHARED, lan_steam_id(a));
    let mut d = [from_a[&b].shown.to_le_bytes(), SHARED.to_le_bytes()].concat();
    rewrite(&mut d, &out, true);
    let into_c = swaps_in(Some(from_c[&a]), &[from_c[&b]], real, real);
    rewrite(&mut d, &into_c, true);
    assert_eq!(&d[0..8], &from_c[&b].shown.to_le_bytes());
    assert_eq!(&d[8..16], &from_c[&a].shown.to_le_bytes());
    // ... and to B: B reads itself as its own SHARED and A as B shows A.
    let out = swaps_out(Some(from_a[&b]), &[from_a[&c]], SHARED, lan_steam_id(a));
    let mut d = [from_a[&b].shown.to_le_bytes(), SHARED.to_le_bytes()].concat();
    rewrite(&mut d, &out, true);
    let into_b = swaps_in(Some(from_b[&a]), &[from_b[&c]], SHARED, lan_steam_id(b));
    rewrite(&mut d, &into_b, true);
    assert_eq!(&d[0..8], &SHARED.to_le_bytes());
    assert_eq!(&d[8..16], &from_b[&a].shown.to_le_bytes());
}

#[test]
fn rewrite_swaps_binary_and_decimal_at_once() {
    let (x, y) = (SHARED, lan_steam_id(p(9)));
    let mut d = Vec::new();
    d.extend_from_slice(b"hi");
    d.extend_from_slice(&x.to_le_bytes());
    d.extend_from_slice(&y.to_le_bytes());
    d.extend_from_slice(format!("|{x}|1{x}|").as_bytes());
    let n = rewrite(&mut d, &[(x, y), (y, x)], true);
    assert_eq!(
        n,
        Swapped {
            ids: 3,
            accounts: 0
        },
        "a whole SteamID isn't also swapped as an account"
    );
    assert_eq!(&d[2..10], &y.to_le_bytes());
    assert_eq!(&d[10..18], &x.to_le_bytes());
    assert_eq!(
        &d[18..],
        format!("|{y}|1{x}|").as_bytes(),
        "a longer number is left alone"
    );
    assert_eq!(x.to_string().len(), y.to_string().len());
}

#[test]
fn rewrite_swaps_account_ids_in_binary_only() {
    let (x, y) = (SHARED, lan_steam_id(p(9)));
    let (ax, ay) = (x as u32, y as u32);
    assert_eq!(ax, 0x1234);
    let mut d = Vec::new();
    d.push(7);
    d.extend_from_slice(&ax.to_le_bytes());
    d.extend_from_slice(&ay.to_le_bytes());
    d.extend_from_slice(&4660u16.to_le_bytes());
    let mut text = d.clone();
    let n = rewrite(&mut d, &[(x, y), (y, x)], true);
    assert_eq!(
        n,
        Swapped {
            ids: 0,
            accounts: 2
        }
    );
    assert_eq!(&d[1..5], &ay.to_le_bytes());
    assert_eq!(&d[5..9], &ax.to_le_bytes());
    assert_eq!(
        &d[9..],
        &4660u16.to_le_bytes(),
        "a 16-bit 4660 is left alone"
    );
    // Text (lobby data, rich presence) and accounts off: untouched.
    assert!(!rewrite(&mut text, &[(x, y), (y, x)], false).any());
    // Tiny account IDs aren't swapped as 4 bytes.
    let mut small = 5u32.to_le_bytes().to_vec();
    assert!(!rewrite(&mut small, &[((1 << 56) | 5, y)], true).any());
}

#[test]
fn rewrite_swaps_big_endian_and_utf16() {
    let (x, y) = (SHARED, lan_steam_id(p(9)));
    let mut d = Vec::new();
    d.extend_from_slice(&x.to_be_bytes());
    d.extend_from_slice(&(x as u32).to_be_bytes());
    d.extend_from_slice(&utf16(&format!("<{x}>")));
    d.extend_from_slice(&utf16(&format!("1{x}")));
    let n = rewrite(&mut d, &[(x, y), (y, x)], true);
    assert_eq!(
        n,
        Swapped {
            ids: 2,
            accounts: 1
        }
    );
    assert_eq!(&d[0..8], &y.to_be_bytes());
    assert_eq!(&d[8..12], &(y as u32).to_be_bytes());
    assert_eq!(&d[12..12 + 2 * 19], &utf16(&format!("<{y}>"))[..]);
    assert_eq!(
        &d[12 + 2 * 19..],
        &utf16(&format!("1{x}"))[..],
        "a longer number is left alone"
    );
}

#[test]
fn rewrite_reads_a_small_account_id_one_way_round_across_its_neighbour() {
    // 0x0505 after 0x1234: LE `34 12 00 00 05 05 00 00` holds 0x0505 big-endian at 2;
    // BE `00 00 12 34 00 00 05 05 00 00` holds it little-endian at 6.
    let (x, y) = ((SHARED & !0xffff_ffff) | 0x0505, lan_steam_id(p(9)));
    let swaps = [(x, y)];
    for order in [Some(true), Some(false), None] {
        for le in [true, false] {
            let enc4 = |v: u32| if le { v.to_le_bytes() } else { v.to_be_bytes() };
            let mut d = Vec::new();
            match order {
                Some(true) => d.extend_from_slice(&x.to_le_bytes()),
                Some(false) => d.extend_from_slice(&x.to_be_bytes()),
                None => {}
            }
            if order.is_some() && order != Some(le) {
                continue;
            }
            let at = d.len();
            d.extend_from_slice(&enc4(SHARED as u32));
            d.extend_from_slice(&enc4(x as u32));
            d.extend_from_slice(&[0, 0, 0, 0]);
            let n = rewrite(&mut d, &swaps, true);
            let what = format!("order {order:?}, le {le}");
            assert_eq!(n.accounts, 1, "{what}");
            assert_eq!(
                &d[at..at + 4],
                &enc4(SHARED as u32),
                "{what}: the neighbour is untouched"
            );
            assert_eq!(&d[at + 4..at + 8], &enc4(y as u32), "{what}");
        }
    }
}

#[test]
fn rewrite_ignores_opposite_endian_min_account_inside_whole_steam_id() {
    // MIN_ACCOUNT (0x100) big-endian is [0x00, 0x00, 0x01, 0x00], which also sits at
    // bytes 2..6 of any little-endian SteamID with account < 0x10000 (such as SHARED).
    let shown = (SHARED & !0xffff_ffff) | u64::from(MIN_ACCOUNT);
    let alias = lan_steam_id(p(9));
    let mut d = Vec::new();
    d.extend_from_slice(&SHARED.to_le_bytes());
    d.extend_from_slice(&shown.to_le_bytes());
    let n = rewrite(&mut d, &[(shown, alias)], true);
    assert_eq!(
        n,
        Swapped {
            ids: 1,
            accounts: 0
        }
    );
    assert_eq!(d.get(0..8), Some(SHARED.to_le_bytes().as_slice()));
    assert_eq!(d.get(8..16), Some(alias.to_le_bytes().as_slice()));
}

#[test]
fn find_ids_names_encodings_and_offsets() {
    let mut d = vec![0xaa];
    d.extend_from_slice(&SHARED.to_be_bytes());
    d.extend_from_slice(b"x4660");
    let f = find_ids(&d, &[SHARED]);
    assert!(f.contains(&format!("{SHARED} u64be@1")), "{f:?}");
    assert!(f.contains(&format!("{SHARED} acc u32be@5")), "{f:?}");
    assert!(f.contains(&format!("{SHARED} acc u16be@7")), "{f:?}");
    assert!(f.contains(&format!("{SHARED} acc dec@10")), "{f:?}");
    assert_eq!(hex_head(&[1, 2, 255], 2), "01 02 ..");
}

#[test]
fn swaps_for_old_and_new_copies() {
    let alias = lan_steam_id(p(7));
    let aware = Seen {
        shown: lan_steam_id(p(1)),
        game: SHARED,
        net: lan_steam_id(p(1)),
        aware: true,
    };
    // From an aware clashing copy: its SHARED is it, our alias is us.
    assert_eq!(
        swaps_in(Some(aware), &[], SHARED, alias),
        vec![(SHARED, lan_steam_id(p(1))), (alias, SHARED)]
    );
    // To an aware copy shown as its network SteamID: nothing, it swaps on its side.
    assert!(swaps_out(Some(aware), &[], SHARED, alias).is_empty());
    // Shown under an ordered SteamID: that goes as its network one, which it swaps
    // back to its own SHARED.
    let ordered = Seen {
        shown: ordered_steam_id(SHARED, p(7), p(1)),
        ..aware
    };
    assert_eq!(
        swaps_out(Some(ordered), &[], SHARED, alias),
        vec![(ordered.shown, ordered.net)]
    );
    assert_eq!(
        swaps_in(Some(ordered), &[], SHARED, alias),
        vec![
            (SHARED, ordered.shown),
            (ordered.net, ordered.shown),
            (alias, SHARED)
        ]
    );
    // To an older copy shown here under its LAN id: our SHARED goes as our alias, its LAN id as its SHARED.
    let old = Seen {
        shown: lan_steam_id(p(1)),
        game: SHARED,
        net: SHARED,
        aware: false,
    };
    assert_eq!(
        swaps_out(Some(old), &[], SHARED, alias),
        vec![(SHARED, alias), (lan_steam_id(p(1)), SHARED)]
    );
    // ... and naming that older copy to someone else doesn't send our SteamID.
    assert_eq!(
        swaps_out(Some(ordered), &[old], SHARED, alias),
        vec![(ordered.shown, ordered.net)]
    );
    // Two older copies on one network SteamID: it isn't swapped in.
    let old2 = Seen {
        shown: lan_steam_id(p(2)),
        game: 5 << 32,
        net: 5 << 32,
        aware: false,
    };
    let old3 = Seen {
        shown: lan_steam_id(p(3)),
        ..old2
    };
    assert!(swaps_in(None, &[old2, old3], SHARED, SHARED).is_empty());
    // No clash anywhere: nothing.
    let fine = Seen {
        shown: SHARED + 1,
        game: SHARED + 1,
        net: SHARED + 1,
        aware: true,
    };
    assert!(swaps_in(Some(fine), &[], SHARED, SHARED).is_empty());
    assert!(swaps_out(Some(fine), &[], SHARED, SHARED).is_empty());
}

// ---- two copies over loopback, one shared account ----

fn start(game: &str, port: u16, name: &str) -> Lan {
    Lan::start(peerparty_core::Options {
        game: game.into(),
        identity: peerparty_core::Identity::ephemeral(name),
        discovery_port: port,
        extra_targets: Vec::new(),
        log: |_| {},
        internet: None,
        public: None,
        lan_discovery: true,
        public_voice: None,
    })
    .expect("start")
}

fn pump(
    lans: &[&Lan],
    events: &mut [Vec<peerparty_core::Event>],
    what: &str,
    mut done: impl FnMut(&mut [Vec<peerparty_core::Event>]) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !done(events) {
        for (l, e) in lans.iter().zip(events.iter_mut()) {
            l.tick();
            e.extend(l.poll());
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn two_copies_on_one_shared_account_see_each_other_and_route() {
    use peerparty_core::{Event, JoinResult, Lobby, MemberStatus, Query};
    // Loopback only: 127.0.0.1, no beacons on the network.
    peerparty_core::force_loopback_for_test();
    let port = peerparty_core::test_ports::claim(1);
    let game = format!("test:steamids:{}", std::process::id());
    let (a, b) = (start(&game, port, "a"), start(&game, port, "b"));
    let mut ev = vec![Vec::new(), Vec::new()];
    pump(&[&a, &b], &mut ev, "the copies to meet", |e| {
        e[0].contains(&Event::PeerJoined(b.me())) && e[1].contains(&Event::PeerJoined(a.me()))
    });

    // Both games are on account 0x1234.
    let mut book_a = Book {
        mine: SHARED,
        ..Default::default()
    };
    let mut book_b = Book {
        mine: SHARED,
        ..Default::default()
    };
    book_a.alias = lan_steam_id(a.me());
    book_b.alias = lan_steam_id(b.me());
    a.set_presence(book_a.presence());
    b.set_presence(book_b.presence());
    pump(&[&a, &b], &mut ev, "presence", |_| {
        a.presence(b.me()).iter().any(|(k, _)| k == KEY_STEAM_GAME)
            && b.presence(a.me()).iter().any(|(k, _)| k == KEY_STEAM_GAME)
    });

    // Each finds the clash, moves to its LAN SteamID on the network and republishes.
    assert!(book_a.refresh(&a).clashed_now);
    assert!(book_b.refresh(&b).clashed_now);
    a.set_presence(book_a.presence());
    b.set_presence(book_b.presence());
    let (alias_a, alias_b) = (lan_steam_id(a.me()), lan_steam_id(b.me()));
    pump(&[&a, &b], &mut ev, "republished SteamIDs", |_| {
        a.presence(b.me())
            .contains(&(KEY_STEAM_ID.into(), alias_b.to_string()))
            && b.presence(a.me())
                .contains(&(KEY_STEAM_ID.into(), alias_a.to_string()))
    });
    assert!(!book_a.refresh(&a).clashed_now, "a clash is reported once");
    book_b.refresh(&b);
    // Each game keeps its own SteamID and sees the other under a different one, on
    // the same side of its own on both: one order of players everywhere.
    assert_eq!((book_a.mine, book_b.mine), (SHARED, SHARED));
    let (shown_b, shown_a) = (
        ordered_steam_id(SHARED, a.me(), b.me()),
        ordered_steam_id(SHARED, b.me(), a.me()),
    );
    assert_eq!(book_a.shown(b.me()), Some(shown_b));
    assert_eq!(book_b.shown(a.me()), Some(shown_a));
    assert_ne!(book_b.shown(a.me()), Some(SHARED));
    assert_eq!(shown_a < SHARED, a.me().0 < b.me().0);
    assert_eq!(shown_b > SHARED, a.me().0 < b.me().0);

    // A hosts; B's GetLobbyOwner is A (not B itself), and joining goes to A.
    let hosted = a.create_lobby(Lobby::new("steam")).unwrap();
    let search = b.search(Query::new("steam"));
    let mut found = None;
    pump(&[&a, &b], &mut ev, "B's lobby search", |e| {
        if let Some(Event::SearchDone { results, .. }) = e[1]
            .iter()
            .find(|x| matches!(x, Event::SearchDone { search: s, .. } if *s == search))
        {
            found = results.first().cloned();
            return true;
        }
        false
    });
    let found = found.expect("B finds A's lobby");
    let owner_for_b = book_b.shown(found.owner).unwrap();
    assert_eq!(owner_for_b, shown_a);
    assert_ne!(owner_for_b, book_b.mine, "the owner isn't B itself");
    assert_eq!(book_b.peer(owner_for_b), Some(a.me()));
    b.join(&found).unwrap();
    pump(&[&a, &b], &mut ev, "the join", |e| {
        e[1].contains(&Event::JoinDone {
            lobby: hosted.id.clone(),
            result: JoinResult::Ok,
        }) && e[0].contains(&Event::MemberStatus {
            lobby: hosted.id.clone(),
            member: b.me(),
            status: MemberStatus::Joined,
        })
    });
    // A's members: itself under its own SteamID, B under B's LAN one.
    assert_eq!(book_a.shown(b.me()), Some(shown_b));

    // P2P: B's game sends to A's SteamID a packet naming itself (SHARED) and A (shown_a).
    let to = book_b.peer(shown_a).expect("routes to A");
    assert_eq!(to, a.me());
    let mut body = Vec::new();
    body.extend_from_slice(&SHARED.to_le_bytes());
    body.extend_from_slice(&shown_a.to_le_bytes());
    // Account IDs too, as a game's own netcode may send them (a player list).
    body.extend_from_slice(&(SHARED as u32).to_le_bytes());
    body.extend_from_slice(&(shown_a as u32).to_le_bytes());
    body.extend_from_slice(format!("host={shown_a};me={SHARED}").as_bytes());
    let out = swapped_out(&book_b, to, &body, true);
    assert_eq!(
        &out[8..16],
        &alias_a.to_le_bytes(),
        "A goes as its network SteamID; B's SHARED is left for A"
    );
    assert_eq!(&out[0..8], &SHARED.to_le_bytes());
    b.send(to, "steam.p2p", 0, &out, peerparty_core::SendOpts::RELIABLE);
    let mut got = None;
    pump(&[&a, &b], &mut ev, "the packet", |e| {
        if e[0].iter().any(|x| matches!(x, Event::ChanRequest { peer, socket } if *peer == b.me() && socket == "steam.p2p")) {
            a.accept(b.me(), "steam.p2p");
        }
        got = got
            .take()
            .or_else(|| a.receive_where(Some(0), |s| s == "steam.p2p"));
        got.is_some()
    });
    let mut p = got.unwrap();
    assert_eq!(p.peer, b.me());
    assert_eq!(
        book_a.shown(p.peer),
        Some(shown_b),
        "the sender is B, not A"
    );
    assert_eq!(
        swapped_in(&book_a, p.peer, &mut p.data, true),
        Swapped {
            ids: 4,
            accounts: 2
        }
    );
    // A's game reads B as A shows B and itself as its own, account IDs too: B no
    // longer looks like A in a list of players' account IDs.
    assert_eq!(&p.data[0..8], &shown_b.to_le_bytes());
    assert_eq!(&p.data[8..16], &SHARED.to_le_bytes());
    assert_eq!(&p.data[16..20], &(shown_b as u32).to_le_bytes());
    assert_eq!(&p.data[20..24], &(SHARED as u32).to_le_bytes());
    assert_ne!(shown_b as u32, SHARED as u32);
    assert_eq!(
        &p.data[24..],
        format!("host={SHARED};me={shown_b}").as_bytes()
    );
}

#[test]
fn hex_head_matches_edge_cases_and_truncation() {
    let reference = |data: &[u8], max: usize| {
        let mut out = data
            .iter()
            .take(max)
            .map(|b| format!("{b:02x}"))
            .collect::<Vec<_>>()
            .join(" ");
        if data.len() > max {
            out.push_str(" ..");
        }
        out
    };
    assert_eq!(hex_head(&[], 0), "");
    assert_eq!(hex_head(&[], 8), "");
    assert_eq!(hex_head(&[0x0a, 0xff], 0), " ..");
    assert_eq!(hex_head(&[0x0a], 1), "0a");
    let sample = [0x00, 0x0f, 0x10, 0x9a, 0xa0, 0xff];
    assert_eq!(hex_head(&sample, sample.len()), "00 0f 10 9a a0 ff");
    assert_eq!(hex_head(&sample, 4), "00 0f 10 9a ..");
    let all_bytes: Vec<u8> = (0u8..=u8::MAX).collect();
    for max in [0, 1, 2, 32, 255, 256] {
        assert_eq!(hex_head(&all_bytes, max), reference(&all_bytes, max));
    }
}
