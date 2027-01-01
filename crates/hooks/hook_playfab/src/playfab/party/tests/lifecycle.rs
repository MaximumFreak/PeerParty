use super::super::endpoints::*;
use super::super::exports::*;
use super::super::state::*;
use super::super::*;
use super::{A, B, LOCAL, NET, delivered, packet, retry, show, with_network};

#[test]
fn a_full_early_queue_drains_in_order() {
    let mut s = with_network();
    let mut reconcile = |_: &mut State, _: usize| {};
    let mut reconciled = Vec::new();
    let now = Instant::now();
    for i in 0..EARLY_MAX {
        let peer = if i % 2 == 0 { A } else { B };
        receive(
            &mut s,
            &mut reconcile,
            packet(peer, i as u8, true),
            now,
            false,
            &mut reconciled,
        );
    }
    assert_eq!(s.early_from.len(), 2);
    let a = show(&mut s, A);
    retry(&mut s, &mut reconcile);
    // A's all went, in order; B's all still wait, behind B's first.
    let got = delivered(&s);
    assert_eq!(got.len(), EARLY_MAX / 2);
    assert!(
        got.iter()
            .enumerate()
            .all(|(i, m)| *m == (a, (2 * i) as u8, SEND_GUARANTEED | SEND_SEQUENTIAL))
    );
    assert_eq!(s.early.len(), EARLY_MAX / 2);
    assert!(s.early_from.contains(&(B, NET)) && !s.early_from.contains(&(A, NET)));
    // A message from A now goes straight through: nothing of A's waits.
    receive(
        &mut s,
        &mut reconcile,
        packet(A, 9, true),
        now,
        false,
        &mut reconciled,
    );
    assert_eq!(delivered(&s).len(), EARLY_MAX / 2 + 1);
}

#[test]
fn messages_for_a_gone_network_or_empty_ones_are_dropped() {
    let mut s = with_network();
    let mut reconcile = |_: &mut State, _: usize| {};
    let mut reconciled = Vec::new();
    let mut p = packet(A, 1, true);
    p.socket = format!("{SOCKET_PREFIX}other").into();
    receive(
        &mut s,
        &mut reconcile,
        p,
        Instant::now(),
        false,
        &mut reconciled,
    );
    show(&mut s, A);
    let mut p = packet(A, 1, true);
    p.data.clear();
    receive(
        &mut s,
        &mut reconcile,
        p,
        Instant::now(),
        false,
        &mut reconciled,
    );
    assert!(delivered(&s).is_empty());
    assert!(s.early.is_empty());
    assert_eq!(s.traffic.dropped, 2);
}

#[test]
fn received_options_say_how_a_message_came() {
    let both = SEND_GUARANTEED | SEND_SEQUENTIAL;
    assert_eq!(received_options(true, 0), both);
    assert_eq!(received_options(true, SEND_GUARANTEED as u8), both);
    assert_eq!(received_options(false, 0), 0);
    // Never more than the sender asked for over a datagram, and never other bits.
    assert_eq!(
        received_options(false, SEND_SEQUENTIAL as u8),
        SEND_SEQUENTIAL
    );
    assert_eq!(received_options(false, 0xFF), both);
}

fn change(s: &mut State) -> usize {
    s.push(ResultOnly {
        ty: REGIONS_CHANGED,
        result: SUCCEEDED,
        detail: 0,
    });
    s.queue.last().unwrap().ptr
}

fn array(n: u32, p: usize) -> Vec<usize> {
    (0..n as usize)
        // SAFETY: Test passes pointers returned by `s.list` / `s.start_batch` with length `n`.
        .map(|i| unsafe { *(p as *const usize).add(i) })
        .collect()
}

#[test]
fn batches_can_be_held_and_returned_out_of_order() {
    let mut s = with_network();
    assert_eq!(s.start_batch(), (0, 0));
    assert!(s.in_flight.is_empty());
    let c1 = change(&mut s);
    let c2 = change(&mut s);
    let (n, p) = s.start_batch();
    assert_eq!(array(n, p), vec![c1, c2]);
    // The second batch destroys the network.
    let c3 = change(&mut s);
    s.forget.push(NET);
    let (n3, p3) = s.start_batch();
    assert_eq!(array(n3, p3), vec![c3]);
    assert_eq!(s.held(), 3);
    // Both arrays still hold what they did.
    assert_eq!(array(n, p), vec![c1, c2]);
    assert!(s.forgotten(NET));
    // Back out of order, a pointer it never got, and one returned twice: the network
    // stays until every batch up to the one that destroyed it is back.
    s.finish_batch(&[c3, 0x1234]);
    assert!(s.networks.contains_key(&NET));
    assert_eq!(s.in_flight.len(), 2);
    s.finish_batch(&[c2, c3]);
    assert!(s.networks.contains_key(&NET));
    assert_eq!(s.held(), 1);
    s.finish_batch(&[c1]);
    assert!(s.in_flight.is_empty());
    assert!(!s.networks.contains_key(&NET));
    assert!(!s.forgotten(NET));
}

#[test]
fn the_oldest_batch_goes_past_max_batches() {
    let mut s = with_network();
    change(&mut s);
    s.forget.push(NET);
    s.start_batch();
    for _ in 0..MAX_BATCHES {
        change(&mut s);
        s.start_batch();
    }
    assert_eq!(s.in_flight.len(), MAX_BATCHES);
    assert!(s.batches_dropped);
    assert!(!s.networks.contains_key(&NET));
}

#[test]
fn lists_stay_valid_until_the_next_batch() {
    let mut s = State::default();
    assert_eq!(s.list(Vec::new()), (0, 0));
    let (n1, p1) = s.list(vec![1, 2]);
    let (n2, p2) = s.list(vec![3]);
    let (_, p3) = s.list(vec![1, 2]);
    assert_ne!(p1, p2);
    // The same items again reuse the array.
    assert_eq!(p3, p1);
    assert_eq!(s.lists.len(), 2);
    // An earlier array of the same kind is still there.
    assert_eq!(array(n1, p1), vec![1, 2]);
    assert_eq!(array(n2, p2), vec![3]);
    s.start_batch();
    assert!(s.lists.is_empty());
}

#[test]
fn dont_copy_sends_get_their_buffers_back() {
    let p = std::mem::size_of::<usize>();
    assert_eq!(std::mem::size_of::<DataBuffer>(), 2 * p);
    assert_eq!(std::mem::offset_of!(DataBuffersReturned, network), p);
    assert_eq!(std::mem::offset_of!(DataBuffersReturned, sender), 2 * p);
    assert_eq!(
        std::mem::offset_of!(DataBuffersReturned, buffer_count),
        3 * p
    );
    assert_eq!(std::mem::offset_of!(DataBuffersReturned, buffers), 4 * p);
    assert_eq!(std::mem::offset_of!(DataBuffersReturned, message_id), 5 * p);
    let mut s = State::default();
    let one = [1u8; 3];
    let two = [2u8; 5];
    let bufs = [
        DataBuffer {
            buffer: one.as_ptr() as usize,
            len: 3,
        },
        DataBuffer {
            buffer: two.as_ptr() as usize,
            len: 5,
        },
    ];
    s.buffers_returned(NET, LOCAL, &bufs, 0xBEEF);
    // SAFETY: `s.queue[0]` was just pushed as `DataBuffersReturned`.
    let c = unsafe { &*(s.queue[0].ptr as *const DataBuffersReturned) };
    assert_eq!(c.ty, DATA_BUFFERS_RETURNED);
    assert_eq!((c.network, c.sender, c.message_id), (NET, LOCAL, 0xBEEF));
    assert_eq!(c.buffer_count, 2);
    for (i, b) in bufs.iter().enumerate() {
        // SAFETY: `c.buffers` points to `c.buffer_count` copied `DataBuffer` entries.
        let back = unsafe { (c.buffers as *const DataBuffer).add(i).read_unaligned() };
        assert_eq!((back.buffer, back.len), (b.buffer, b.len));
    }
    s.buffers_returned(NET, LOCAL, &[], 0);
    // SAFETY: `s.queue[1]` was just pushed as `DataBuffersReturned`.
    let c = unsafe { &*(s.queue[1].ptr as *const DataBuffersReturned) };
    assert_eq!((c.buffer_count, c.buffers), (0, 0));
}

#[test]
fn pending_auth_fails_when_connect_fails_or_network_ends() {
    let lan = Lan::start(peerparty_core::Options {
        game: format!("test:partyauth:{}", std::process::id()),
        identity: peerparty_core::Identity::ephemeral("a"),
        discovery_port: peerparty_core::test_ports::claim(1),
        extra_targets: Vec::new(),
        log: |_| {},
        internet: None,
        public: None,
        lan_discovery: true,
        public_voice: None,
    })
    .expect("start");
    let types = |s: &State| -> Vec<u32> {
        s.queue
            .iter()
            // SAFETY: Every queued change starts with a `u32` type tag.
            .map(|c| unsafe { *(c.ptr as *const u32) })
            .collect()
    };
    let pending = |async_id: usize| auth::Pending {
        user: 1,
        entity: "E1".into(),
        invitation: "inv1".into(),
        async_id,
        until: Instant::now() + auth::AUTH_WAIT,
        published: false,
    };

    let mut s = with_network();
    s.networks.get_mut(&NET).unwrap().local_endpoint = None;
    s.networks.get_mut(&NET).unwrap().auth = Some(pending(42));
    connect_failed(&mut s, &lan, NET, NETWORK_NO_LONGER_EXISTS);
    assert_eq!(
        types(&s),
        vec![
            CONNECT_TO_NETWORK_COMPLETED,
            AUTHENTICATE_LOCAL_USER_COMPLETED,
            LOCAL_USER_REMOVED,
            NETWORK_DESTROYED
        ]
    );
    // SAFETY: `s.queue[1]` is `AuthenticateCompleted`.
    let a = unsafe { &*(s.queue[1].ptr as *const AuthenticateCompleted) };
    assert_eq!((a.result, a.async_id), (NETWORK_NO_LONGER_EXISTS, 42));
    assert!(s.networks[&NET].auth.is_none());

    let mut s = with_network();
    s.networks.get_mut(&NET).unwrap().local_endpoint = None;
    s.networks.get_mut(&NET).unwrap().auth = Some(pending(99));
    s.end_network(&lan, NET, REASON_REQUESTED, Some(100));
    assert_eq!(
        types(&s),
        vec![
            AUTHENTICATE_LOCAL_USER_COMPLETED,
            LOCAL_USER_REMOVED,
            LEAVE_NETWORK_COMPLETED,
            NETWORK_DESTROYED
        ]
    );
    // SAFETY: `s.queue[0]` is `AuthenticateCompleted`.
    let a = unsafe { &*(s.queue[0].ptr as *const AuthenticateCompleted) };
    assert_eq!((a.result, a.async_id), (LEAVE_NETWORK_CALLED, 99));
    assert!(s.networks[&NET].auth.is_none());
}

#[test]
fn empty_descriptor_and_implausible_stat_counts_are_rejected() {
    let mut out = descriptor_for("x");
    let dangling = std::ptr::NonNull::<u64>::dangling().as_ptr();
    assert_eq!(
        // SAFETY: `c"PP1-"` is a valid C string and `&mut out` is writable.
        unsafe { party_deserialize_descriptor(c"PP1-".as_ptr(), &mut out) },
        E_BAD_ARG
    );
    assert_eq!(
        // SAFETY: Call returns `E_BAD_ARG` before dereferencing `dangling`.
        unsafe { party_network_statistics(0, u32::MAX, 0, dangling) },
        E_BAD_ARG
    );
    assert_eq!(
        // SAFETY: Call returns `E_BAD_ARG` before dereferencing `dangling`.
        unsafe { party_endpoint_statistics(0, 0, 0, u32::MAX, 0, dangling) },
        E_BAD_ARG
    );
}

#[test]
fn remove_local_user_cancels_pending_auth_and_rejects_forgotten_network() {
    let types = |s: &State| -> Vec<u32> {
        s.queue
            .iter()
            // SAFETY: Every queued change starts with a `u32` type tag.
            .map(|c| unsafe { *(c.ptr as *const u32) })
            .collect()
    };
    let mut s = with_network();
    s.networks.get_mut(&NET).unwrap().local_endpoint = None;
    s.networks.get_mut(&NET).unwrap().user = 1;
    s.networks.get_mut(&NET).unwrap().auth = Some(auth::Pending {
        user: 1,
        entity: "E1".into(),
        invitation: "inv1".into(),
        async_id: 77,
        until: Instant::now() + auth::AUTH_WAIT,
        published: true,
    });
    let (guid, had_pending) = s.remove_local_user(None, NET, 1, 88).expect("removed");
    assert_eq!(guid, "g");
    assert!(had_pending);
    assert!(s.networks[&NET].auth.is_none());
    assert_eq!(s.networks[&NET].user, 0);
    assert_eq!(
        types(&s),
        vec![
            AUTHENTICATE_LOCAL_USER_COMPLETED,
            LOCAL_USER_REMOVED,
            REMOVE_LOCAL_USER_COMPLETED,
        ]
    );
    // SAFETY: `s.queue[0]` is `AuthenticateCompleted`.
    let a = unsafe { &*(s.queue[0].ptr as *const AuthenticateCompleted) };
    assert_eq!((a.result, a.async_id, a.user), (CANCELED_BY_TITLE, 77, 1));

    s.forget.push(NET);
    assert_eq!(s.remove_local_user(None, NET, 1, 89), Err(E_NETWORK_GONE));
}

#[test]
fn end_network_clears_local_endpoint_and_destroy_endpoint_rejects_forgotten_network() {
    let lan = Lan::start(peerparty_core::Options {
        game: format!("test:partyendep:{}", std::process::id()),
        identity: peerparty_core::Identity::ephemeral("a"),
        discovery_port: peerparty_core::test_ports::claim(1),
        extra_targets: Vec::new(),
        log: |_| {},
        internet: None,
        public: None,
        lan_discovery: true,
        public_voice: None,
    })
    .expect("start");
    let mut s = with_network();
    let ep = s.networks[&NET]
        .local_endpoint
        .expect("local endpoint present");
    s.end_network(&lan, NET, REASON_REQUESTED, Some(55));
    assert!(s.networks[&NET].local_endpoint.is_none());
    assert!(s.forgotten(NET));
    let before = s.queue.len();
    assert_eq!(s.destroy_endpoint(None, NET, ep, 56), E_NETWORK_GONE);
    assert_eq!(s.queue.len(), before);
}

#[test]
fn local_departure_reason_handles_closed_kicked_left_and_disconnected() {
    let me = PeerId([0x11; 16]);
    let other = PeerId([0x22; 16]);
    assert_eq!(
        state::local_departure_reason(me, me, MemberStatus::Kicked),
        Some(REASON_KICKED)
    );
    assert_eq!(
        state::local_departure_reason(me, me, MemberStatus::Closed),
        Some(REASON_DISCONNECTED)
    );
    assert_eq!(
        state::local_departure_reason(me, me, MemberStatus::Left),
        Some(REASON_DISCONNECTED)
    );
    assert_eq!(
        state::local_departure_reason(me, me, MemberStatus::Disconnected),
        Some(REASON_DISCONNECTED)
    );
    assert_eq!(
        state::local_departure_reason(me, me, MemberStatus::Joined),
        None
    );
    assert_eq!(
        state::local_departure_reason(me, other, MemberStatus::Left),
        None
    );
}

#[test]
fn unified_sdk_v2_party_init_and_entity_handles() {
    #[repr(C)]
    struct MockKey {
        id: *const c_char,
        ty: *const c_char,
    }
    unsafe extern "system" fn mock_size(handle: usize, size: *mut usize) -> i32 {
        if handle != 0xCAFE {
            return -1;
        }
        // SAFETY: Test passes a valid stack pointer for `size`.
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
        if handle != 0xCAFE || buf_size < std::mem::size_of::<MockKey>() {
            return -1;
        }
        let slot = buf.cast::<MockKey>();
        // SAFETY: Caller provides a buffer of at least `size_of::<MockKey>()` bytes and a valid `key` pointer.
        unsafe {
            *slot = MockKey {
                id: c"UNIFIED-USER-1".as_ptr(),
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

    // Unified SDK v2: PartyInitialize takes *const PartyInitConfig, PartyCreateLocalUser takes PFEntityHandle.
    UNIFIED.store(true, Ordering::Relaxed);
    let cfg = PartyInitConfig {
        title_id: c"ABCD".as_ptr(),
        audio_task_queue: 0,
        networking_task_queue: 0,
    };
    let mut handle: usize = 0;
    assert_eq!(
        // SAFETY: `cfg` and `handle` are valid stack locals.
        unsafe { party_initialize(&cfg as *const PartyInitConfig as usize, &mut handle) },
        OK
    );
    assert_eq!(handle, PARTY_HANDLE);

    let mut user_v2: usize = 0;
    assert_eq!(
        // SAFETY: `user_v2` is a valid writable local.
        unsafe {
            party_create_local_user(
                handle,
                0xCAFE,
                &mut user_v2 as *mut usize as usize,
                std::ptr::null_mut(),
            )
        },
        OK
    );
    assert_ne!(user_v2, 0);
    let mut id_ptr: *const c_char = std::ptr::null();
    let mut ty_ptr: *const c_char = std::ptr::null();
    assert_eq!(
        // SAFETY: `id_ptr` is a valid writable local.
        unsafe { party_local_user_get_entity_id(user_v2, &mut id_ptr) },
        OK
    );
    assert_eq!(
        // SAFETY: `ty_ptr` is a valid writable local.
        unsafe { party_local_user_get_entity_type(user_v2, &mut ty_ptr) },
        OK
    );
    // SAFETY: Returned pointers reference NUL-terminated `CString`s kept in `State`.
    assert_eq!(unsafe { text(id_ptr) }, "UNIFIED-USER-1");
    // SAFETY: Returned pointers reference NUL-terminated `CString`s kept in `State`.
    assert_eq!(unsafe { text(ty_ptr) }, "title_player_account");
    // Invalid handle fails cleanly.
    let mut bad_user: usize = 0;
    assert_eq!(
        // SAFETY: `bad_user` is a valid writable local.
        unsafe {
            party_create_local_user(
                handle,
                0xBAD,
                &mut bad_user as *mut usize as usize,
                std::ptr::null_mut(),
            )
        },
        E_BAD_ARG
    );

    // Null out pointer rejected without leaking a user handle.
    assert_eq!(
        // SAFETY: Passing null output pointer is explicitly rejected with `E_BAD_ARG`.
        unsafe { party_create_local_user(handle, 0xCAFE, 0, std::ptr::null_mut()) },
        E_BAD_ARG
    );

    // Standalone SDK v1: PartyInitialize takes *const c_char, PartyCreateLocalUser takes 4 args.
    assert_eq!(party_cleanup(handle), OK);
    UNIFIED.store(false, Ordering::Relaxed);
    let mut handle_v1: usize = 0;
    assert_eq!(
        // SAFETY: `c"EF01"` is a valid C string and `handle_v1` is writable.
        unsafe { party_initialize(c"EF01".as_ptr() as usize, &mut handle_v1) },
        OK
    );
    assert_eq!(
        // SAFETY: Static C strings are valid; null `out` is rejected.
        unsafe {
            party_create_local_user(
                handle_v1,
                c"LEGACY-USER-1".as_ptr() as usize,
                c"tok".as_ptr() as usize,
                std::ptr::null_mut(),
            )
        },
        E_BAD_ARG
    );
    let mut user_v1: usize = 0;
    assert_eq!(
        // SAFETY: Static C strings and `&mut user_v1` are valid.
        unsafe {
            party_create_local_user(
                handle_v1,
                c"LEGACY-USER-1".as_ptr() as usize,
                c"tok".as_ptr() as usize,
                &mut user_v1,
            )
        },
        OK
    );
    assert_eq!(
        // SAFETY: `id_ptr` is a valid writable local.
        unsafe { party_local_user_get_entity_id(user_v1, &mut id_ptr) },
        OK
    );
    // SAFETY: Returned pointer references a NUL-terminated `CString` in `State`.
    assert_eq!(unsafe { text(id_ptr) }, "LEGACY-USER-1");

    // PartyCreateLocalUserWithEntityType rejects null out and sets custom entity type.
    assert_eq!(
        // SAFETY: Static C strings are valid; null `out` is rejected.
        unsafe {
            party_create_local_user_with_entity_type(
                handle_v1,
                c"TYPED-USER".as_ptr(),
                c"master_player_account".as_ptr(),
                c"tok".as_ptr(),
                std::ptr::null_mut(),
            )
        },
        E_BAD_ARG
    );
    let mut user_typed: usize = 0;
    assert_eq!(
        // SAFETY: Static C strings and `&mut user_typed` are valid.
        unsafe {
            party_create_local_user_with_entity_type(
                handle_v1,
                c"TYPED-USER".as_ptr(),
                c"master_player_account".as_ptr(),
                c"tok".as_ptr(),
                &mut user_typed,
            )
        },
        OK
    );
    assert_eq!(
        // SAFETY: `ty_ptr` is a valid writable local.
        unsafe { party_local_user_get_entity_type(user_typed, &mut ty_ptr) },
        OK
    );
    // SAFETY: Returned pointer references a NUL-terminated `CString` in `State`.
    assert_eq!(unsafe { text(ty_ptr) }, "master_player_account");

    // Endpoint entity type returns the local user's entity_type when present, else title_player_account.
    {
        let mut s = crate::playfab::common::lock_sdk(&STATE, "playfab.party.state");
        s.endpoints.insert(
            0x9990,
            Endpoint {
                network: NET,
                peer: None,
                entity: cstring("EP-1"),
                uid: 1,
                device: 0,
                user: user_typed,
            },
        );
        s.endpoints.insert(
            0x9991,
            Endpoint {
                network: NET,
                peer: None,
                entity: cstring("EP-2"),
                uid: 2,
                device: 0,
                user: 0,
            },
        );
    }
    let mut ep_ty: *const c_char = std::ptr::null();
    assert_eq!(
        // SAFETY: `ep_ty` is a valid writable local.
        unsafe { party_endpoint_get_entity_type(0x9990, &mut ep_ty) },
        OK
    );
    // SAFETY: Returned pointer references a NUL-terminated `CString` in `State`.
    assert_eq!(unsafe { text(ep_ty) }, "master_player_account");
    assert_eq!(
        // SAFETY: `ep_ty` is a valid writable local.
        unsafe { party_endpoint_get_entity_type(0x9991, &mut ep_ty) },
        OK
    );
    // SAFETY: Returned pointer references a static `'static` C string.
    assert_eq!(unsafe { text(ep_ty) }, "title_player_account");

    // Clean up global state.
    let _ = party_cleanup(handle_v1);
    crate::playfab::common::set_entity_key_fns_for_test(0, 0);
}

#[test]
fn detect_unified_does_not_misclassify_legacy_v1_party_dll() {
    let exp = |name: &str| Export {
        name: name.to_string(),
        addr: std::ptr::null(),
    };
    // Older Standalone v1 Party DLL: predates PartyCreateLocalUserWithEntityType,
    // but still exports PartyLocalUserUpdateEntityToken.
    let legacy_v1 = [
        exp("PartyInitialize"),
        exp("PartyCreateLocalUser"),
        exp("PartyLocalUserUpdateEntityToken"),
    ];
    assert!(!detect_unified(0, &legacy_v1, true));

    // Unified SDK v2 Party DLL: neither v1-only export is present.
    let unified_v2 = [exp("PartyInitialize"), exp("PartyCreateLocalUser")];
    assert!(detect_unified(0, &unified_v2, true));
    assert!(!detect_unified(0, &unified_v2, false));
}
