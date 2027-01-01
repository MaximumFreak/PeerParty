use super::friends::*;
use super::matchmaking::*;
use super::networking::*;
use super::user::*;
use super::*;

#[test]
fn unread_packets_are_held_within_the_lans_limits() {
    let (mut q, mut bytes, mut count) = (HashMap::new(), 0usize, 0usize);
    let big = P2P_HELD_BYTES / 4;
    for _ in 0..4 {
        assert_eq!(
            hold_packet(&mut q, &mut bytes, &mut count, 1, 7, vec![0; big]),
            0
        );
    }
    assert_eq!(bytes, P2P_HELD_BYTES);
    assert_eq!(count, 4);
    assert_eq!(
        hold_packet(&mut q, &mut bytes, &mut count, 1, 7, vec![1; 10]),
        1,
        "the oldest goes"
    );
    assert_eq!(bytes, P2P_HELD_BYTES - big + 10);
    assert_eq!(count, 4);
    assert_eq!(q.get(&1).map(VecDeque::len), Some(4));
    // Another channel's packet still gets in while that one is full of others'.
    assert_eq!(
        hold_packet(&mut q, &mut bytes, &mut count, 2, 7, vec![2; 10]),
        0
    );
    assert_eq!(count, 5);
    // One that doesn't fit makes room from the other channels: the limit is for all.
    assert!(hold_packet(&mut q, &mut bytes, &mut count, 3, 7, vec![3; big]) >= 1);
    assert!(bytes <= P2P_HELD_BYTES);
    assert_eq!(count, q.values().map(VecDeque::len).sum::<usize>());
}

#[test]
fn oversized_packet_is_dropped_without_evicting_existing_packets() {
    let (mut q, mut bytes, mut count) = (HashMap::new(), 0usize, 0usize);
    assert_eq!(
        hold_packet(&mut q, &mut bytes, &mut count, 1, 7, vec![1; 16]),
        0
    );
    assert_eq!(
        hold_packet(&mut q, &mut bytes, &mut count, 2, 8, vec![2; 32]),
        0
    );
    assert_eq!(bytes, 48);
    assert_eq!(count, 2);
    assert_eq!(
        hold_packet(
            &mut q,
            &mut bytes,
            &mut count,
            3,
            9,
            vec![3; P2P_HELD_BYTES + 1]
        ),
        1
    );
    assert_eq!(bytes, 48);
    assert_eq!(count, 2);
    assert_eq!(q.get(&1).map(VecDeque::len), Some(1));
    assert_eq!(q.get(&2).map(VecDeque::len), Some(1));
    assert!(!q.contains_key(&3));
}

#[test]
fn queue_packet_does_not_announce_oversized_dropped_packet() {
    let mut st = State::default();
    assert_eq!(queue_packet(&mut st, 1, 7, vec![1; 16]), 0);
    assert_eq!(st.unannounced.len(), 1);
    assert_eq!(st.unannounced.back(), Some(&(1, 16)));
    assert_eq!(st.packet_count, 1);

    assert_eq!(queue_packet(&mut st, 2, 8, vec![2; P2P_HELD_BYTES + 1]), 1);
    assert_eq!(st.unannounced.len(), 1);
    assert_eq!(st.unannounced.back(), Some(&(1, 16)));
    assert_eq!(st.packet_count, 1);
    assert!(!st.packets.contains_key(&2));
}

/// A player's GalaxyID comes from its peer id, whatever it publishes.
#[test]
fn a_published_galaxy_id_is_not_taken() {
    let (a, b) = (PeerId([1; 16]), PeerId([2; 16]));
    assert_eq!(id_of(a, None), lan_id(a));
    assert_eq!(id_of(a, Some(lan_id(a))), lan_id(a));
    assert_eq!(id_of(a, Some(lan_id(b))), lan_id(a), "another player's id");
    assert_eq!(id_of(a, Some(12345)), lan_id(a));
    assert_ne!(lan_id(a), lan_id(b));
}

/// FCM and STAR lobbies close with their owner; the others move on.
#[test]
fn lobby_topology_decides_host_migration() {
    assert!(migrates(TOPOLOGY_HOST_MIGRATION));
    assert!(!migrates(1), "FCM");
    assert!(!migrates(2), "STAR");
    assert!(migrates(3), "CONNECTIONLESS");
    assert!(migrates(4), "FCM_OWNERSHIP_TRANSITION");
}

/// The layouts the SDK's headers give a version, by class.
fn layouts_of(v: (u32, u32, u32)) -> Vec<Names> {
    let r = row_for(v).unwrap();
    [
        Iface::Registrar,
        Iface::User,
        Iface::Friends,
        Iface::Matchmaking,
        Iface::Networking,
    ]
    .iter()
    .enumerate()
    .map(|(i, c)| c.layout_at(vt::VERSIONS[r].1[i] as usize))
    .collect()
}

#[test]
fn layouts_match_the_dlls() {
    // Slot counts as the DLLs' own vtables have them (RTTI, 1.148.3 to 1.152.10).
    for (v, user) in [
        ((1, 148, 3), 31),
        ((1, 150, 0), 33),
        ((1, 152, 6), 38),
        ((1, 152, 10), 38),
    ] {
        let l = layouts_of(v);
        assert_eq!(l[1].len(), user, "IUser {v:?}");
        assert_eq!(l[2].len(), 41, "IFriends {v:?}");
        assert_eq!(l[3].len(), 34, "IMatchmaking {v:?}");
        assert_eq!(l[4].len(), 10, "INetworking {v:?}");
        assert_eq!(
            l[3].iter().position(|n| *n == "JoinLobby"),
            Some(8),
            "IMatchmaking::JoinLobby is slot 8"
        );
    }
    // 1.148.3 still had SignInUWP where SignInXbox came later.
    assert!(
        layouts_of((1, 148, 3))[1]
            .iter()
            .any(|n| n.starts_with("SignInUWP"))
    );
    // A version between two known ones takes the older one's layout.
    assert_eq!(row_for((1, 152, 10)), row_for((1, 152, 9)));
    assert_eq!(row_for((1, 56, 0)), None);
}

#[test]
fn a_slot_count_between_two_sdks_takes_the_nearby_layout() {
    // Galaxy 1.152.10's IStats has 1.152.11's 38 slots, not 1.152.9's 35.
    let at = vt::CLASSES.iter().position(|c| *c == "IStats").unwrap();
    let newest =
        Iface::Stats.layout_at(vt::VERSIONS[row_for((1, 152, 11)).unwrap()].1[at] as usize);
    let r = row_for((1, 152, 10)).unwrap();
    assert_ne!(
        Iface::Stats.layout_at(vt::VERSIONS[r].1[at] as usize).len(),
        newest.len()
    );
    assert_eq!(nearby_layout(r, at, vt::ISTATS, newest.len()), Some(newest));
    // No layout in the series has 99 slots.
    assert_eq!(nearby_layout(r, at, vt::ISTATS, 99), None);
}

#[test]
fn every_method_peerparty_answers_is_in_the_newest_sdk() {
    let newest = layouts_of((9, 9, 9));
    for (i, mine) in [registrar(), user(), friends(), matchmaking(), networking()]
        .iter()
        .enumerate()
    {
        for (n, _) in mine {
            assert!(newest[i].contains(n) || n.contains('~'), "{n}");
        }
    }
    let r = vt::VERSIONS.len() - 1;
    for iface in [
        Iface::User,
        Iface::Friends,
        Iface::Stats,
        Iface::Utils,
        Iface::Apps,
        Iface::Storage,
        Iface::CloudStorage,
        Iface::Telemetry,
        Iface::Chat,
        Iface::CustomNetworking,
    ] {
        let at = vt::CLASSES
            .iter()
            .position(|c| *c == iface.class())
            .unwrap();
        let names = iface.layout_at(vt::VERSIONS[r].1[at] as usize);
        let mine = overrides(iface);
        for (n, _) in &mine {
            // An older SDK's shape (`name~args`) is in that SDK's layout.
            let known = if n.contains('~') {
                (0..iface.table().len()).any(|i| iface.layout_at(i).contains(n))
            } else {
                names.contains(n)
            };
            assert!(known, "{} {n}", iface.class());
        }
        // Every slot of the newest SDK is PeerParty's, except IApps' local ones and
        // IUser's / IFriends' calls about non-LAN players.
        if !matches!(iface, Iface::Apps | Iface::User | Iface::Friends) {
            for n in names.iter().filter(|n| **n != "~") {
                assert!(
                    mine.iter().any(|(m, _)| m == n),
                    "{} {n} isn't answered",
                    iface.class()
                );
            }
        }
    }
}

#[cfg(windows)]
#[test]
fn new_interfaces_match_galaxy_1_152_11() {
    // Slot counts in Galaxy 1.152.11's own vtables: PPTEST_GALAXY_DLL names a copy of a
    // game's 64-bit Galaxy64.dll of that version; skipped without it.
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::LibraryLoader::LoadLibraryExW;
    let path = if cfg!(target_arch = "x86") {
        String::new()
    } else {
        std::env::var("PPTEST_GALAXY_DLL").unwrap_or_default()
    };
    if path.is_empty() || !std::path::Path::new(&path).is_file() {
        return crate::skip("PPTEST_GALAXY_DLL names no Galaxy64.dll 1.152.11");
    }
    let wide: Vec<u16> = std::ffi::OsStr::new(&path)
        .encode_wide()
        .chain(Some(0))
        .collect();
    // SAFETY: `wide` is a NUL-terminated UTF-16 path to an existing file loaded with DONT_RESOLVE_DLL_REFERENCES (0x1).
    let base = unsafe { LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), 0x1) } as usize;
    assert_ne!(base, 0);
    let r = row_for((1, 152, 11)).unwrap();
    for iface in [
        Iface::Stats,
        Iface::Utils,
        Iface::Apps,
        Iface::Storage,
        Iface::CloudStorage,
        Iface::Telemetry,
        Iface::Chat,
        Iface::CustomNetworking,
    ] {
        let at = vt::CLASSES
            .iter()
            .position(|c| *c == iface.class())
            .unwrap();
        let names = iface.layout_at(vt::VERSIONS[r].1[at] as usize);
        assert_eq!(
            rtti_slots(base, iface.class()),
            Some(names.len()),
            "{}",
            iface.class()
        );
    }
}

#[test]
fn older_shapes_are_answered() {
    // 1.100's lobbies (no listeners) and overloaded SignIn.
    let l = layouts_of((1, 100, 2));
    for n in l[3].iter().filter(|n| n.contains('~') && **n != "~") {
        assert!(old_shape(Iface::Matchmaking, n).is_some(), "{n}");
    }
    for n in l[1].iter().filter(|n| n.starts_with("SignIn")) {
        assert!(
            old_shape(Iface::User, n).is_some() || user().iter().any(|(m, _)| m == n),
            "{n}"
        );
    }
    assert!(old_shape(Iface::User, "SignInGalaxy~2@1").is_some());
    assert!(
        old_shape(Iface::Registrar, "Register~2@1").is_none(),
        "named in registrar() instead"
    );
}

#[test]
fn listener_types_follow_the_sdks_enum() {
    let newest = vt::LISTENER_TYPES[vt::VERSIONS.last().unwrap().2 as usize];
    assert_eq!(newest.iter().position(|n| *n == "AUTH"), Some(7));
    assert_eq!(newest.iter().position(|n| *n == "LOBBY_LIST"), Some(0));
    assert_eq!(
        newest
            .iter()
            .position(|n| *n == "GAME_JOIN_REQUESTED_LISTENER"),
        Some(19)
    );
}

#[test]
fn ids_are_galaxy_users_and_lobbies() {
    let p = PeerId([0x5a; 16]);
    let id = lan_id(p);
    assert_eq!(id >> 56, 2, "ID_TYPE_USER");
    assert_eq!((new_lobby_id() >> 56), 1, "ID_TYPE_LOBBY");
    assert_eq!(lobby_of(&core_id(12345)), Some(12345));
}

#[test]
fn comparisons_follow_galaxys_enum() {
    use std::cmp::Ordering::*;
    assert!(compare(Equal, 0));
    assert!(compare(Less, 1));
    assert!(compare(Greater, 2));
    assert!(compare(Equal, 3));
    assert!(compare(Less, 4));
    assert!(compare(Equal, 5));
    assert!(!compare(Greater, 5));
}

#[cfg(windows)]
#[test]
fn finds_galaxys_own_vtables_through_rtti() {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::LibraryLoader::LoadLibraryExW;
    const DONT_RESOLVE: u32 = 0x1;
    // PPTEST_GALAXY_1152_6_DLL: a copy of a game's 64-bit Galaxy64.dll 1.152.6.
    let path = if cfg!(target_arch = "x86") {
        String::new()
    } else {
        std::env::var("PPTEST_GALAXY_1152_6_DLL").unwrap_or_default()
    };
    if path.is_empty() || !std::path::Path::new(&path).is_file() {
        return crate::skip("PPTEST_GALAXY_1152_6_DLL names no Galaxy64.dll 1.152.6");
    }
    let wide: Vec<u16> = std::ffi::OsStr::new(&path)
        .encode_wide()
        .chain(Some(0))
        .collect();
    // SAFETY: `wide` is a NUL-terminated UTF-16 path to an existing file loaded with DONT_RESOLVE_DLL_REFERENCES.
    let base =
        unsafe { LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), DONT_RESOLVE) } as usize;
    assert_ne!(base, 0);
    assert_eq!(rtti_slots(base, "IMatchmaking"), Some(34));
    assert_eq!(rtti_slots(base, "IFriends"), Some(41));
    assert_eq!(rtti_slots(base, "IUser"), Some(38));
    assert_eq!(rtti_slots(base, "INetworking"), Some(10));
    assert_eq!(rtti_slots(base, "IListenerRegistrar"), Some(3));
}

#[test]
fn core_id_and_lobby_of_round_trip_and_reject_invalid() {
    assert_eq!(core_id(42), "galaxy:42");
    assert_eq!(lobby_of("galaxy:42"), Some(42));
    assert_eq!(lobby_of("galaxy:0"), Some(0));
    assert_eq!(lobby_of("other:42"), None);
    assert_eq!(lobby_of("galaxy:"), None);
    assert_eq!(lobby_of("galaxy:abc"), None);
}

#[test]
fn hidden_attrs_and_visible_text_filtering() {
    assert!(is_hidden("peerparty:type"));
    assert!(is_hidden("PEERPARTY:joinable"));
    assert!(!is_hidden("map"));
    assert!(!is_hidden("peer"));

    let mut l = Lobby::new(NS);
    set_hidden(&mut l, KEY_TYPE, "2".into());
    peerparty_core::set_attr(
        &mut l.attrs,
        Attr {
            key: "MapName".into(),
            value: Value::Str("Arena".into()),
            public: true,
        },
    );
    assert_eq!(text(&l, KEY_TYPE).as_deref(), Some("2"));
    assert_eq!(visible_text(&l, KEY_TYPE), None);
    assert_eq!(visible_text(&l, "mapname").as_deref(), Some("Arena"));
    assert_eq!(visible_text(&l, "MAPNAME").as_deref(), Some("Arena"));
    assert_eq!(visible(&l.attrs).len(), 1);
    assert_eq!(visible(&l.attrs)[0].key, "MapName");
}

#[test]
fn permission_maps_lobby_type_and_joinable_flag() {
    assert_eq!(permission(0, true), Permission::InviteOnly);
    assert_eq!(permission(1, false), Permission::InviteOnly);
    assert_eq!(permission(2, false), Permission::InviteOnly);
    assert_eq!(permission(1, true), Permission::Presence);
    assert_eq!(permission(2, true), Permission::Public);
    assert_eq!(permission(99, true), Permission::Public);
}

#[test]
fn passes_evaluates_string_numerical_and_near_filters() {
    let mut l = Lobby::new(NS);
    set_hidden(&mut l, KEY_TYPE, "2".into());
    peerparty_core::set_attr(
        &mut l.attrs,
        Attr {
            key: "mode".into(),
            value: Value::Str("coop".into()),
            public: true,
        },
    );
    peerparty_core::set_attr(
        &mut l.attrs,
        Attr {
            key: "level".into(),
            value: Value::Str(" 10 ".into()),
            public: true,
        },
    );
    peerparty_core::set_attr(
        &mut l.attrs,
        Attr {
            key: "badnum".into(),
            value: Value::Str("NaN".into()),
            public: true,
        },
    );

    assert!(passes(&l, &Filter::Str("mode".into(), "coop".into(), 0)));
    assert!(!passes(&l, &Filter::Str("mode".into(), "coop".into(), 1)));
    // Missing key only passes NOT_EQUAL (cmp == 1).
    assert!(passes(&l, &Filter::Str("missing".into(), "x".into(), 1)));
    assert!(!passes(&l, &Filter::Str("missing".into(), "x".into(), 0)));
    // Hidden key is invisible to filters.
    assert!(!passes(&l, &Filter::Str(KEY_TYPE.into(), "2".into(), 0)));

    // Numeric comparison treats 10 > 2 (unlike lexicographic order).
    assert!(passes(&l, &Filter::Num("level".into(), 2, 2)));
    assert!(passes(&l, &Filter::Num("level".into(), 10, 0)));
    assert!(!passes(&l, &Filter::Num("badnum".into(), 10, 0)));
    assert!(passes(&l, &Filter::Num("badnum".into(), 10, 1)));
    assert!(passes(&l, &Filter::Near("level".into(), 12)));
}

#[test]
fn list_hits_filters_sorts_by_near_and_truncates() {
    let make = |id: &str, ns: &str, max: u32, joinable: bool, score: Option<&str>| {
        let mut l = Lobby::new(ns);
        l.id = id.into();
        l.max_members = max;
        if !joinable {
            set_hidden(&mut l, KEY_JOINABLE, "0".into());
        }
        if let Some(sc) = score {
            peerparty_core::set_attr(
                &mut l.attrs,
                Attr {
                    key: "score".into(),
                    value: Value::Str(sc.into()),
                    public: true,
                },
            );
        }
        l
    };

    let mut full = make("galaxy:1", NS, 1, true, Some("50"));
    full.members.push(peerparty_core::Member {
        id: PeerId([1; 16]),
        attrs: Vec::new(),
    });
    let closed = make("galaxy:2", NS, 4, false, Some("50"));
    let wrong_ns = make("galaxy:3", "other.ns", 4, true, Some("50"));
    let bad_id = make("not-galaxy", NS, 4, true, Some("50"));
    let far = make("galaxy:4", NS, 4, true, Some("100"));
    let near = make("galaxy:5", NS, 4, true, Some("52"));
    let no_score = make("galaxy:6", NS, 4, true, None);

    let all = vec![full, closed, wrong_ns, bad_id, far, near, no_score];
    let filters = vec![Filter::Near("score".into(), 50)];

    // allow_full = false skips galaxy:1; closed/wrong_ns/bad_id skipped; sorted by near.
    let hits = list_hits(&all, false, &filters, Some(2));
    let ids: Vec<&str> = hits.iter().map(|l| l.id.as_str()).collect();
    assert_eq!(ids, vec!["galaxy:5", "galaxy:4"]);

    // allow_full = true includes galaxy:1 (distance 0) first; missing score sorts last.
    let hits_full = list_hits(&all, true, &filters, None);
    let ids_full: Vec<&str> = hits_full.iter().map(|l| l.id.as_str()).collect();
    assert_eq!(
        ids_full,
        vec!["galaxy:1", "galaxy:5", "galaxy:4", "galaxy:6"]
    );
}

#[test]
fn hand_out_copies_truncates_and_handles_null_pointers() {
    assert!(!hand_out(
        None,
        std::ptr::null_mut(),
        10,
        std::ptr::null_mut(),
        std::ptr::null_mut()
    ));

    let mut buf = [0u8; 8];
    let mut size = 0u32;
    let mut from = 0u64;
    assert!(hand_out(
        Some((99, b"hello".as_slice())),
        buf.as_mut_ptr(),
        buf.len() as u32,
        &mut size,
        &mut from
    ));
    assert_eq!(size, 5);
    assert_eq!(from, 99);
    assert_eq!(buf.get(..5), Some(b"hello".as_slice()));

    // Truncates cleanly when destination capacity is smaller than packet.
    let mut small = [0u8; 3];
    assert!(hand_out(
        Some((123, b"abcdef".as_slice())),
        small.as_mut_ptr(),
        small.len() as u32,
        &mut size,
        &mut from
    ));
    assert_eq!(size, 3);
    assert_eq!(from, 123);
    assert_eq!(&small, b"abc");

    // Null output pointers do not panic.
    assert!(hand_out(
        Some((7, b"ok".as_slice())),
        std::ptr::null_mut(),
        0,
        std::ptr::null_mut(),
        std::ptr::null_mut()
    ));
}

#[test]
fn peek_front_into_reads_without_popping_or_mutating_counts() {
    let mut st = State::default();
    assert_eq!(queue_packet(&mut st, 4, 42, b"alpha".to_vec()), 0);
    assert_eq!(queue_packet(&mut st, 4, 43, b"beta".to_vec()), 0);
    assert_eq!(st.packet_count, 2);
    assert_eq!(st.packet_bytes, 9);

    let mut buf = [0u8; 8];
    let mut size = 0u32;
    let mut from = 0u64;
    assert!(peek_front_into(
        &st,
        4,
        buf.as_mut_ptr(),
        buf.len() as u32,
        &mut size,
        &mut from
    ));
    assert_eq!(size, 5);
    assert_eq!(from, 42);
    assert_eq!(buf.get(..5), Some(b"alpha".as_slice()));
    assert_eq!(st.packet_count, 2);
    assert_eq!(st.packet_bytes, 9);
    assert!(!peek_front_into(
        &st,
        9,
        buf.as_mut_ptr(),
        buf.len() as u32,
        &mut size,
        &mut from
    ));
}

#[test]
fn hold_packet_enforces_packet_count_limit() {
    let (mut q, mut bytes, mut count) = (HashMap::new(), 0usize, 0usize);
    for i in 0..P2P_HELD_PACKETS {
        assert_eq!(
            hold_packet(&mut q, &mut bytes, &mut count, 0, i as u64, vec![1]),
            0
        );
    }
    assert_eq!(bytes, P2P_HELD_PACKETS);
    assert_eq!(count, P2P_HELD_PACKETS);
    // One more packet on channel 0 evicts the oldest packet.
    assert_eq!(
        hold_packet(&mut q, &mut bytes, &mut count, 0, 9999, vec![2, 3]),
        1
    );
    assert_eq!(q.get(&0).map(VecDeque::len), Some(P2P_HELD_PACKETS));
    assert_eq!(count, P2P_HELD_PACKETS);
    assert_eq!(bytes, P2P_HELD_PACKETS - 1 + 2);
}

#[test]
fn push_unannounced_caps_at_held_packet_limit() {
    let mut u = VecDeque::new();
    for i in 0..(P2P_HELD_PACKETS as u32) {
        push_unannounced(&mut u, 1, i);
    }
    assert_eq!(u.len(), P2P_HELD_PACKETS);
    assert_eq!(u.front(), Some(&(1, 0)));

    push_unannounced(&mut u, 2, 99_999);
    assert_eq!(u.len(), P2P_HELD_PACKETS);
    assert_eq!(u.front(), Some(&(1, 1)));
    assert_eq!(u.back(), Some(&(2, 99_999)));
}

#[test]
fn copy_out_truncates_null_terminates_and_ignores_null_or_zero() {
    copy_out("abc", std::ptr::null_mut(), 10);
    let mut untouched = [0x7Fi8; 4];
    copy_out("abc", untouched.as_mut_ptr(), 0);
    assert_eq!(untouched, [0x7Fi8; 4]);

    let mut one = [0x7Fi8; 2];
    copy_out("abc", one.as_mut_ptr(), 1);
    assert_eq!(one[0], 0);
    assert_eq!(one[1], 0x7F);

    let mut buf = [0x7Fi8; 4];
    copy_out("abcdef", buf.as_mut_ptr(), buf.len() as u32);
    assert_eq!(buf, [b'a' as i8, b'b' as i8, b'c' as i8, 0]);

    let mut utf8 = [0x7Fi8; 6];
    copy_out("日本語", utf8.as_mut_ptr(), utf8.len() as u32);
    let raw: Vec<u8> = utf8.iter().map(|&b| b as u8).collect();
    let end = raw.iter().position(|&b| b == 0).unwrap();
    assert_eq!(std::str::from_utf8(&raw[..end]), Ok("日"));
}

#[test]
fn targets_locked_handles_unattached_sdk_and_specific_listener() {
    let st = State::default();
    assert_eq!(targets_locked(&st, AUTH, 0), Vec::<usize>::new());
    assert_eq!(targets_locked(&st, AUTH, 0x3000), vec![0x3000]);
    assert_eq!(find_first(b"abcdef", b"cd"), Some(2));
    assert_eq!(find_first(b"abcdef", b"zz"), None);
    assert_eq!(find_first(b"ab", b"abcd"), None);
}

#[test]
fn accessor_specs_cover_all_interfaces_uniquely() {
    let mut seen_prefixes = HashSet::new();
    let mut seen_slots = HashSet::new();
    assert_eq!(networking::ACCESSOR_SPECS.len(), vt::CLASSES.len());
    for &(prefix, slot, f) in networking::ACCESSOR_SPECS {
        assert!(seen_prefixes.insert(prefix), "duplicate prefix {prefix}");
        assert!(
            seen_slots.insert(std::ptr::from_ref(slot) as usize),
            "duplicate slot"
        );
        assert_ne!(f as *const () as usize, 0);
    }
}

#[test]
fn local_leave_reason_covers_all_local_departures() {
    assert_eq!(
        networking::local_leave_reason(MemberStatus::Closed, (1, 133, 0)),
        Some(2)
    );
    assert_eq!(
        networking::local_leave_reason(MemberStatus::Kicked, (1, 133, 0)),
        Some(2)
    );
    assert_eq!(
        networking::local_leave_reason(MemberStatus::Left, (1, 133, 0)),
        Some(2)
    );
    assert_eq!(
        networking::local_leave_reason(MemberStatus::Disconnected, (1, 133, 0)),
        Some(3)
    );
    assert_eq!(
        networking::local_leave_reason(MemberStatus::Kicked, (1, 132, 0)),
        Some(0)
    );
    assert_eq!(
        networking::local_leave_reason(MemberStatus::Disconnected, (1, 132, 0)),
        Some(1)
    );
    assert_eq!(
        networking::local_leave_reason(MemberStatus::Joined, (1, 133, 0)),
        None
    );
    assert_eq!(
        networking::local_leave_reason(MemberStatus::Promoted, (1, 133, 0)),
        None
    );
}

static QUEUE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn drain_queue_bounds_reentrant_callbacks() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let _guard = QUEUE_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    crate::galaxy::lock_sdk(&S, "galaxy.s").queue.clear();
    let runs = Arc::new(AtomicUsize::new(0));
    fn requeue(runs: Arc<AtomicUsize>) {
        runs.fetch_add(1, Ordering::Relaxed);
        later(move || requeue(runs));
    }
    later({
        let runs = Arc::clone(&runs);
        move || requeue(runs)
    });

    drain_queue();
    assert_eq!(runs.load(Ordering::Relaxed), MAX_PUMP_ROUNDS);
    assert_eq!(crate::galaxy::lock_sdk(&S, "galaxy.s").queue.len(), 1);
    crate::galaxy::lock_sdk(&S, "galaxy.s").queue.clear();
}

#[test]
fn join_targets_deduplicates_specific_and_global_listeners() {
    let mut st = State::default();
    if let Some(kind) = listener_type(LOBBY_ENTERED) {
        st.listeners.entry(kind).or_default().push(0x2000);
    }
    assert_eq!(
        join_targets(&st, &[0, 0x1000, 0x2000, 0x1000]),
        vec![0x1000, 0x2000]
    );
}

#[test]
fn cancel_pending_joins_enqueues_error_and_clears_entry() {
    let mut st = State::default();
    st.joins.insert("lobby-1".to_string(), vec![0x1000, 0x2000]);

    cancel_pending_joins(&mut st, "lobby-1", 42);
    assert!(!st.joins.contains_key("lobby-1"));
    assert_eq!(st.queue.len(), 1);

    // Second cancellation is a no-op once the pending join is cleared.
    cancel_pending_joins(&mut st, "lobby-1", 42);
    assert_eq!(st.queue.len(), 1);
}

#[test]
fn stale_join_done_is_ignored_after_cancellation() {
    let _guard = QUEUE_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let id = 99u64;
    let lobby = core_id(id);
    {
        let mut st = crate::galaxy::lock_sdk(&S, "galaxy.s");
        st.queue.clear();
        st.joins.remove(&lobby);
        st.owners.remove(&id);
    }

    on_event(&peerparty_core::Event::JoinDone {
        lobby,
        result: peerparty_core::JoinResult::Ok,
    });

    let st = crate::galaxy::lock_sdk(&S, "galaxy.s");
    assert!(st.queue.is_empty());
    assert!(!st.owners.contains_key(&id));
}

#[test]
fn pump_drains_queued_callbacks_without_lan() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let _guard = QUEUE_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    crate::galaxy::lock_sdk(&S, "galaxy.s").queue.clear();
    let ran = Arc::new(AtomicUsize::new(0));
    let ran_cb = Arc::clone(&ran);
    later(move || {
        ran_cb.fetch_add(1, Ordering::Relaxed);
    });

    pump();
    assert_eq!(ran.load(Ordering::Relaxed), 1);
    assert!(crate::galaxy::lock_sdk(&S, "galaxy.s").queue.is_empty());
}

#[test]
fn get_lobby_message_returns_length_for_null_or_zero_buffer() {
    let lobby = 0x1234_5678_u64;
    let sender = 0xDEAD_BEEF_u64;
    let payload = b"hello galaxy".to_vec();
    let msg = crate::galaxy::lock_sdk(&S, "galaxy.s")
        .messages
        .push(lobby, (sender, payload.clone()));
    let mut got_sender = 0u64;
    let len_null = read_lobby_message(lobby, msg, &mut got_sender, std::ptr::null_mut(), 0);
    assert_eq!(len_null, payload.len() as u32);
    assert_eq!(got_sender, sender);
    let mut small = [0i8; 4];
    let len_zero = read_lobby_message(lobby, msg, std::ptr::null_mut(), small.as_mut_ptr(), 0);
    assert_eq!(len_zero, payload.len() as u32);
    // Clean up test entry.
    crate::galaxy::lock_sdk(&S, "galaxy.s").messages = Default::default();
}

#[test]
fn presence_direct_matches_full_list_for_local_hit_miss_and_empty() {
    let _guard = QUEUE_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let saved_rich = {
        let mut st = crate::galaxy::lock_sdk(&S, "galaxy.s");
        let prev = std::mem::take(&mut st.rich);
        st.rich.insert("status".into(), "in_match".into());
        st.rich.insert("".into(), "empty_key_val".into());
        prev
    };

    for key in ["status", "missing", ""] {
        let expected = presence_of(0)
            .into_iter()
            .find(|(pk, _)| pk == key)
            .map(|(_, v)| v);
        assert_eq!(presence_value_of(0, key), expected);
    }
    assert_eq!(presence_count_of(0), presence_of(0).len());
    assert_eq!(presence_count_of(0), 2);

    crate::galaxy::lock_sdk(&S, "galaxy.s").rich = saved_rich;
}

#[test]
fn user_data_direct_matches_local_and_remote_behavior() {
    let _guard = QUEUE_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let saved_data = {
        let mut st = crate::galaxy::lock_sdk(&S, "galaxy.s");
        let prev = std::mem::take(&mut st.user_data);
        st.user_data.insert("slot".into(), "alpha".into());
        st.user_data.insert("".into(), "empty_key_val".into());
        prev
    };

    assert_eq!(
        user::user_data_value_of(0, "slot").as_deref(),
        Some("alpha")
    );
    assert_eq!(user::user_data_value_of(0, "missing"), None);
    assert_eq!(
        user::user_data_value_of(0, "").as_deref(),
        Some("empty_key_val")
    );
    assert_eq!(user::user_data_count_of(0), 2);

    // Non-local user ID returns None / 0 without touching local map.
    let remote = my_id().wrapping_add(1).max(1);
    assert_eq!(user::user_data_value_of(remote, "slot"), None);
    assert_eq!(user::user_data_count_of(remote), 0);

    crate::galaxy::lock_sdk(&S, "galaxy.s").user_data = saved_data;
}

#[test]
fn fifo_insert_evicts_oldest_when_full() {
    let mut map = HashMap::new();
    let mut order = VecDeque::new();
    fifo_insert(&mut map, &mut order, 1u64, "a", 2);
    fifo_insert(&mut map, &mut order, 2u64, "b", 2);
    // Updating existing key does not evict or duplicate order entries.
    fifo_insert(&mut map, &mut order, 1u64, "a2", 2);
    assert_eq!(map.len(), 2);
    assert_eq!(order.len(), 2);
    // Inserting a new key at capacity evicts key 1 (oldest).
    fifo_insert(&mut map, &mut order, 3u64, "c", 2);
    assert_eq!(map.len(), 2);
    assert!(!map.contains_key(&1));
    assert_eq!(map.get(&2).copied(), Some("b"));
    assert_eq!(map.get(&3).copied(), Some("c"));
}

#[test]
fn visible_attr_iter_matches_count_and_nth() {
    let attrs = vec![
        Attr {
            key: KEY_TYPE.to_owned(),
            value: Value::Str("2".to_owned()),
            public: false,
        },
        Attr {
            key: "mapname".to_owned(),
            value: Value::Str("Arena".to_owned()),
            public: true,
        },
        Attr {
            key: "mode".to_owned(),
            value: Value::Str("coop".to_owned()),
            public: true,
        },
    ];
    let vis = visible(&attrs);
    assert_eq!(
        attrs.iter().filter(|a| !is_hidden(&a.key)).count(),
        vis.len()
    );
    for (i, expected) in vis.iter().enumerate() {
        let got = attrs.iter().filter(|a| !is_hidden(&a.key)).nth(i);
        assert_eq!(got.map(|a| a.key.as_str()), Some(expected.key.as_str()));
    }
    assert!(
        attrs
            .iter()
            .filter(|a| !is_hidden(&a.key))
            .nth(vis.len())
            .is_none()
    );
}
