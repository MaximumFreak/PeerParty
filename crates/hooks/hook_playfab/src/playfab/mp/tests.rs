use super::search::*;
use super::*;
#[cfg(target_pointer_width = "64")]
use std::mem::offset_of;

#[test]
#[cfg(target_pointer_width = "64")]
fn layouts_match_the_1_7_2_interop() {
    // Offsets from PlayFab's generated C# interop (FieldOffset attributes).
    assert_eq!(offset_of!(Updated, lobby), 8);
    assert_eq!(offset_of!(Updated, owner), 16);
    assert_eq!(offset_of!(Updated, search_count), 20);
    assert_eq!(offset_of!(Updated, search_keys), 24);
    assert_eq!(offset_of!(Updated, lobby_keys), 40);
    assert_eq!(offset_of!(Updated, members), 56);
    assert_eq!(offset_of!(Updated, server), 64);
    assert_eq!(offset_of!(Updated, server_count), 68);
    assert_eq!(offset_of!(Updated, server_keys), 72);
    assert_eq!(offset_of!(Updated, server_connection), 80);
    assert_eq!(size_of::<SearchResult>(), 80);
    assert_eq!(offset_of!(SearchResult, friends), 64);
    assert_eq!(offset_of!(SearchResult, lock), 72);
    assert_eq!(size_of::<MemberUpdateSummary>(), 32);
    assert_eq!(offset_of!(JoinCompleted, member), 8);
    assert_eq!(offset_of!(JoinCompleted, ctx), 24);
    assert_eq!(offset_of!(JoinCompleted, lobby), 32);
    assert_eq!(offset_of!(MemberRemoved, reason), 32);
    assert_eq!(offset_of!(FindCompleted, ctx), 24);
    assert_eq!(offset_of!(FindCompleted, results), 40);
    assert_eq!(offset_of!(InviteReceived, connection), 40);
    assert_eq!(offset_of!(SendInviteCompleted, ctx), 48);
    assert_eq!(offset_of!(CreateConfig, lobby_values), 48);
    assert_eq!(offset_of!(DataUpdate, lobby_values), 72);
    assert_eq!(offset_of!(MatchDetails, arrangement), 40);
    assert_eq!(offset_of!(MatchDetails, server), 48);
    assert_eq!(size_of::<MatchMember>(), 32);
    assert_eq!(offset_of!(TicketCompleted, ctx), 16);
}

fn lobby(id: &str, members: usize, attrs: &[(&str, &str)]) -> Lobby {
    let mut l = Lobby::new(NS);
    l.id = id.into();
    l.max_members = 4;
    for i in 0..members {
        let mut p = PeerId::default();
        p.0[0] = i as u8 + 1;
        l.members.push(Member {
            id: p,
            attrs: vec![str_attr("pf".into(), &format!("E{i}"), true)],
        });
    }
    l.owner = l.members.first().map(|m| m.id).unwrap_or_default();
    for (k, v) in attrs {
        l.attrs.push(str_attr((*k).into(), v, true));
    }
    l
}

#[test]
fn filters_and_sorts_like_playfab() {
    let f = parse_filter(
        "lobby/membershipLock eq 'Unlocked' and string_key1 eq 'Capture The Flag' and number_key10 gt 50 and lobby/memberCount lt 3",
    );
    assert_eq!(f.len(), 4);
    assert_eq!(f[1].value, Operand::Text("Capture The Flag".into()));
    let me = PeerId::random();
    let good = lobby(
        "a",
        2,
        &[
            ("s:string_key1", "Capture The Flag"),
            ("s:number_key10", "60"),
            ("lock", "0"),
        ],
    );
    let locked = lobby(
        "b",
        2,
        &[
            ("s:string_key1", "Capture The Flag"),
            ("s:number_key10", "60"),
            ("lock", "1"),
        ],
    );
    let low = lobby(
        "c",
        1,
        &[
            ("s:string_key1", "Capture The Flag"),
            ("s:number_key10", "7"),
        ],
    );
    let full = lobby(
        "d",
        3,
        &[
            ("s:string_key1", "Capture The Flag"),
            ("s:number_key10", "99"),
        ],
    );
    let holds = |l: &Lobby| f.iter().all(|c| clause_holds(l, me, c));
    assert!(holds(&good));
    assert!(!holds(&locked));
    assert!(!holds(&low));
    assert!(!holds(&full));
    assert!(
        parse_filter("lobby/amMember eq false")
            .iter()
            .all(|c| clause_holds(&good, me, c))
    );
    assert!(
        parse_filter("string_key2 ne 'x'")
            .iter()
            .all(|c| clause_holds(&good, me, c))
    );
    assert!(
        !parse_filter("string_key2 eq 'x'")
            .iter()
            .all(|c| clause_holds(&good, me, c))
    );
    assert!(parse_filter("").is_empty());

    let mut ls = vec![
        lobby("x", 1, &[("s:number_key1", "9")]),
        lobby("y", 3, &[("s:number_key1", "4")]),
        lobby("z", 2, &[("s:number_key1", "6")]),
    ];
    sort_lobbies(&mut ls, me, &parse_sort("distance{number_key1=5} asc"));
    assert_eq!(
        ls.iter().map(|l| l.id.as_str()).collect::<Vec<_>>(),
        ["y", "z", "x"]
    );
    sort_lobbies(&mut ls, me, &parse_sort("lobby/memberCount desc"));
    assert_eq!(
        ls.iter().map(|l| l.id.as_str()).collect::<Vec<_>>(),
        ["y", "z", "x"]
    );
    sort_lobbies(&mut ls, me, &parse_sort("number_key1 asc"));
    assert_eq!(
        ls.iter().map(|l| l.id.as_str()).collect::<Vec<_>>(),
        ["y", "z", "x"]
    );
    sort_lobbies(&mut ls, me, &parse_sort("number_key1 desc"));
    assert_eq!(
        ls.iter().map(|l| l.id.as_str()).collect::<Vec<_>>(),
        ["x", "z", "y"]
    );
}

#[test]
fn current_connect_answers_while_state_is_held() {
    // An invite delivered from pump (STATE held) asks current_connect: it mustn't lock again.
    let s = crate::playfab::common::lock_sdk(&STATE, "playfab.mp.state");
    joined_connect(&s);
    assert_eq!(current_connect(), None);
    drop(s);
}

#[test]
fn rest_find_lobbies_filters_like_the_library() {
    let me = PeerId::random();
    let ls = vec![
        lobby(
            "a",
            1,
            &[("s:string_key5", "CA3"), ("s:string_key4", "GoG")],
        ),
        lobby(
            "b",
            1,
            &[("s:string_key5", "N9W"), ("s:string_key4", "GoG")],
        ),
    ];
    let found = summaries(
        ls,
        me,
        "string_key5 eq 'CA3' and string_key4 eq 'GoG'",
        "",
        50,
    );
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].connection, "LBL-a");
    assert!(
        found[0]
            .search
            .contains(&("string_key5".into(), "CA3".into()))
    );
}

#[test]
fn diffs_name_what_changed() {
    let a = lobby("a", 1, &[("s:mode", "race"), ("l:seed", "1")]);
    let mut b = lobby(
        "a",
        2,
        &[("s:mode", "battle"), ("l:seed", "1"), ("l:map", "3")],
    );
    b.members[0]
        .attrs
        .push(str_attr("m:ready".into(), "1", false));
    let d = diff(&View::of(&a), &View::of(&b));
    assert_eq!(d.added, vec![("E1".to_string(), ENTITY_TYPE.to_string())]);
    assert!(d.removed.is_empty());
    assert_eq!(d.search, vec!["mode".to_string()]);
    assert_eq!(d.props, vec!["map".to_string()]);
    assert_eq!(
        d.members,
        vec![(
            "E0".to_string(),
            ENTITY_TYPE.to_string(),
            vec!["ready".to_string()]
        )]
    );
    assert!(!d.owner);
    let back = diff(&View::of(&b), &View::of(&a));
    assert_eq!(back.removed.len(), 1);
    assert_eq!(back.props, vec!["map".to_string()]);
}

#[test]
fn arrangement_names_the_creator() {
    let m = match_mem(
        "t1+t2",
        &[("AAAA".into(), "{}".into()), ("BBBB".into(), "{}".into())],
    );
    // SAFETY: `m` keeps the arrangement CString alive for the duration of this call.
    let s = unsafe { text(m.details.arrangement as *const c_char) };
    assert_eq!(s, "LBA-AAAA-t1+t2");
    let (creator, rest) = s
        .strip_prefix(ARRANGED_PREFIX)
        .unwrap()
        .split_once('-')
        .unwrap();
    assert_eq!((creator, rest), ("AAAA", "t1+t2"));
    assert_eq!(m.details.member_count, 2);
}

#[test]
fn batches_preserves_forget_in_flight_across_skipped_finish() {
    let mut b = Batches::default();
    b.forget.push(0x100);
    let (n1, _) = b.start();
    assert_eq!(n1, 0);
    b.forget.push(0x200);
    let (n2, _) = b.start();
    assert_eq!(n2, 0);
    assert_eq!(b.finish(), vec![0x100, 0x200]);
    assert!(b.finish().is_empty());
}

#[test]
fn pairs_rejects_implausible_count() {
    // Must not dereference bogus pointers when count exceeds the sanity bound.
    // SAFETY: `pairs` checks `count > MAX_PAIRS` before dereferencing `keys` or `values`.
    let res = unsafe { pairs(u32::MAX, 1, 1) };
    assert!(res.is_empty());
}

#[test]
fn parse_sort_handles_spaces_inside_distance() {
    let keys = parse_sort("distance{ number_key1 = 5 } desc, lobby/memberCount asc");
    assert_eq!(
        keys,
        vec![
            SortKey {
                key: "number_key1".into(),
                near: Some(5.0),
                descending: true,
            },
            SortKey {
                key: "lobby/memberCount".into(),
                near: None,
                descending: false,
            },
        ]
    );
    let me = PeerId::random();
    let mut ls = vec![
        lobby("x", 1, &[("s:number_key1", "9")]),
        lobby("y", 3, &[("s:number_key1", "4")]),
        lobby("z", 2, &[("s:number_key1", "7")]),
    ];
    sort_lobbies(&mut ls, me, &parse_sort("distance{number_key1 = 5} desc"));
    assert_eq!(
        ls.iter().map(|l| l.id.as_str()).collect::<Vec<_>>(),
        ["x", "z", "y"]
    );
}

#[test]
fn view_member_matches_entity_case_insensitively() {
    let l = lobby("a", 2, &[]);
    let v = View::of(&l);
    assert!(v.member("e0").is_some());
    assert!(v.member("E1").is_some());
    assert!(v.member("e2").is_none());
}

#[test]
fn local_departure_handles_closed_kicked_left_and_disconnected() {
    let me = PeerId([0x11; 16]);
    let other = PeerId([0x22; 16]);
    assert!(events::is_local_departure(me, me, MemberStatus::Closed));
    assert!(events::is_local_departure(me, me, MemberStatus::Kicked));
    assert!(events::is_local_departure(me, me, MemberStatus::Left));
    assert!(events::is_local_departure(
        me,
        me,
        MemberStatus::Disconnected
    ));
    assert!(!events::is_local_departure(me, me, MemberStatus::Joined));
    assert!(!events::is_local_departure(me, me, MemberStatus::Promoted));
    assert!(!events::is_local_departure(me, other, MemberStatus::Left));
    assert!(!events::is_local_departure(me, other, MemberStatus::Closed));
}

#[test]
#[cfg(target_pointer_width = "64")]
fn unified_sdk_v2_exports_and_layouts() {
    assert_eq!(offset_of!(ConnectCompleted, new_member), 8);
    assert_eq!(offset_of!(ConnectCompleted, lobby_id), 24);
    assert_eq!(offset_of!(ConnectCompleted, ctx), 32);
    assert_eq!(offset_of!(ConnectCompleted, lobby), 40);

    let unsup = exports::unsupported as *const () as usize;
    for name in [
        "PFMultiplayerCreateAndJoinLobbyWithEntityHandle",
        "PFMultiplayerJoinLobbyWithEntityHandle",
        "PFMultiplayerJoinArrangedLobbyWithEntityHandle",
        "PFMultiplayerConnectToLobby",
        "PFMultiplayerConnectToLobbyWithEntityHandle",
        "PFMultiplayerFindLobbiesWithEntityHandle",
        "PFMultiplayerStartListeningForLobbyInvitesWithEntityHandle",
        "PFMultiplayerStopListeningForLobbyInvitesWithEntityHandle",
        "PFMultiplayerGetLobbyInviteListenerStatusWithEntityHandle",
        "PFMultiplayerCreateMatchmakingTicketWithEntityHandles",
        "PFMultiplayerJoinMatchmakingTicketFromId",
        "PFMultiplayerJoinMatchmakingTicketFromIdWithEntityHandles",
        "PFLobbyAddMember",
        "PFLobbyAddMemberWithEntityHandle",
        "PFLobbyLeaveWithEntityHandle",
        "PFLobbyPostUpdateWithEntityHandle",
        "PFLobbySendInviteWithEntityHandle",
        "PFLobbyGetRestrictInvitesToLobbyOwner",
    ] {
        let addr = exports::resolve(name).expect(name);
        assert_ne!(addr, unsup, "{name} should not fall back to unsupported");
    }
}

#[test]
fn unified_sdk_v2_mp_init_and_listener_with_entity_handle() {
    #[repr(C)]
    struct MockKey {
        id: *const c_char,
        ty: *const c_char,
    }
    unsafe extern "system" fn mock_size(handle: usize, size: *mut usize) -> i32 {
        if handle != 0xBEEF {
            return -1;
        }
        // SAFETY: Test caller passes a valid `&mut usize` stack slot for `size`.
        unsafe { *size = std::mem::size_of::<MockKey>() };
        0
    }
    unsafe extern "system" fn mock_key(
        handle: usize,
        buf_size: usize,
        buf: *mut std::ffi::c_void,
        key: *mut *const std::ffi::c_void,
        _used: *mut usize,
    ) -> i32 {
        if handle != 0xBEEF || buf_size < std::mem::size_of::<MockKey>() {
            return -1;
        }
        let slot = buf.cast::<MockKey>();
        // SAFETY: `buf` is aligned for `usize`, holds at least `size_of::<MockKey>()` bytes,
        // and `key` points to a valid stack slot.
        unsafe {
            *slot = MockKey {
                id: c"MP-UNIFIED-1".as_ptr(),
                ty: c"title_player_account".as_ptr(),
            };
            *key = slot.cast();
        }
        0
    }

    let _guard = crate::playfab::common::ENTITY_KEY_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    crate::playfab::common::set_entity_key_fns_for_test(
        mock_size as *const () as usize,
        mock_key as *const () as usize,
    );

    UNIFIED.store(true, Ordering::Relaxed);
    let cfg = MpInitConfig {
        title_id: c"5678".as_ptr(),
        task_queue: 0,
    };
    let mut handle: usize = 0;
    assert_eq!(
        // SAFETY: `cfg` and `handle` are valid live stack variables for the duration of the call.
        unsafe { exports::mp_initialize(&cfg as *const MpInitConfig as usize, &mut handle) },
        S_OK
    );
    assert_eq!(handle, MP_HANDLE);

    let mut restricted: u8 = 1;
    // SAFETY: `restricted` is a valid writable `u8` stack variable.
    assert_eq!(unsafe { exports::zero_byte_out(0, &mut restricted) }, S_OK);
    assert_eq!(restricted, 0);

    assert_eq!(
        exports::mp_start_listening_with_entity_handle(handle, 0xBEEF),
        S_OK
    );
    let mut status: u32 = 0;
    assert_eq!(
        // SAFETY: `status` is a valid writable `u32` stack variable.
        unsafe { exports::mp_listener_status_with_entity_handle(handle, 0xBEEF, &mut status) },
        S_OK
    );
    assert_eq!(status, 1);
    assert_eq!(
        exports::mp_stop_listening_with_entity_handle(handle, 0xBEEF),
        S_OK
    );
    assert_eq!(
        // SAFETY: `status` is a valid writable `u32` stack variable.
        unsafe { exports::mp_listener_status_with_entity_handle(handle, 0xBEEF, &mut status) },
        S_OK
    );
    assert_eq!(status, 0);

    // Invalid handle rejected.
    assert_eq!(
        exports::mp_start_listening_with_entity_handle(handle, 0xDEAD),
        E_INVALIDARG
    );

    // Standalone v1 still works when UNIFIED is false.
    UNIFIED.store(false, Ordering::Relaxed);
    let mut handle_v1: usize = 0;
    assert_eq!(
        // SAFETY: The static C string and `handle_v1` are valid for the duration of the call.
        unsafe { exports::mp_initialize(c"1234".as_ptr() as usize, &mut handle_v1) },
        S_OK
    );
    assert_eq!(handle_v1, MP_HANDLE);

    // read_init_title safely handles both struct and C-string forms even if unified flag mismatches.
    assert_eq!(
        crate::playfab::common::read_init_title(&cfg as *const MpInitConfig as usize, true),
        "5678"
    );
    assert_eq!(
        crate::playfab::common::read_init_title(c"1234".as_ptr() as usize, false),
        "1234"
    );
    assert_eq!(
        crate::playfab::common::read_init_title(c"1234".as_ptr() as usize, true),
        "1234"
    );
    assert_eq!(
        crate::playfab::common::read_init_title(&cfg as *const MpInitConfig as usize, false),
        "5678"
    );

    // Undersized PFEntityGetEntityKeySize result is rejected cleanly.
    unsafe extern "system" fn mock_tiny_size(_handle: usize, size: *mut usize) -> i32 {
        // SAFETY: Test caller passes a valid `&mut usize` stack slot for `size`.
        unsafe { *size = 4 };
        0
    }
    crate::playfab::common::set_entity_key_fns_for_test(
        mock_tiny_size as *const () as usize,
        mock_key as *const () as usize,
    );
    assert_eq!(crate::playfab::common::resolve_entity_handle(0xBEEF), None);

    let _ = exports::mp_uninitialize(handle_v1);
    crate::playfab::common::set_entity_key_fns_for_test(0, 0);
}
