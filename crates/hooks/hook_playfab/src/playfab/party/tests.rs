mod lifecycle;

use super::exports::*;
use super::state::*;
use super::*;

/// Our endpoint's identifier is the one from our id unless another member has it,
/// then the next free odd one.
#[test]
fn endpoint_identifiers_are_unique_in_a_network() {
    let me = PeerId([0x10, 0x20, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]);
    let mine = uid_of(me);
    assert_eq!(choose_uid(me, &[]), mine);
    assert_eq!(choose_uid(me, &[mine]), mine.wrapping_add(2) | 1);
    assert_eq!(
        choose_uid(me, &[mine, mine.wrapping_add(2) | 1]),
        mine.wrapping_add(4) | 1
    );
    assert_eq!(choose_uid(me, &[7]) & 1, 1);
}

/// Every change has room for the whole union a binding reads (440 bytes in
/// PlayFab's Unity plugin) after its start, however small its own struct.
#[test]
fn a_change_has_room_for_the_whole_union() {
    let mut s = State::default();
    s.push(7u32);
    let c = &s.queue[0];
    assert_eq!(c.ptr, c._data.as_ptr() as usize);
    // SAFETY: `c.ptr` was initialized with `7u32`.
    assert_eq!(unsafe { *(c.ptr as *const u32) }, 7);
    assert!(c._data.len() * 8 >= 4 + 440);
}

#[test]
fn layouts_match_party_h() {
    let p = std::mem::size_of::<usize>();
    assert_eq!(std::mem::size_of::<Descriptor>(), 358);
    assert_eq!(std::mem::size_of::<NetConfig>(), 24);
    assert_eq!(std::mem::size_of::<Region>(), 24);
    assert_eq!(
        std::mem::offset_of!(CreateNewNetworkCompleted, user),
        12_usize.next_multiple_of(p)
    );
    assert_eq!(
        std::mem::offset_of!(MessageReceived, buffer),
        if p == 8 { 48 } else { 28 }
    );
    assert_eq!(
        std::mem::offset_of!(ConnectCompleted, async_id),
        (12 + 358_usize).next_multiple_of(p)
    );
}

#[test]
fn descriptors_round_trip() {
    let guid = new_guid();
    let d = descriptor_for(&guid);
    let mut out = [0 as c_char; 449];
    assert_eq!(
        // SAFETY: `&d` is a valid `Descriptor` and `out` has 449 bytes.
        unsafe { party_serialize_descriptor(&d, out.as_mut_ptr()) },
        OK
    );
    // SAFETY: `party_serialize_descriptor` wrote a NUL-terminated string into `out`.
    let text = unsafe { text(out.as_ptr()) };
    assert_eq!(text, format!("PP1-{guid}"));
    let mut back = descriptor_for("x");
    let c = cstring(&text);
    assert_eq!(
        // SAFETY: `c` is a NUL-terminated C string and `&mut back` is writable.
        unsafe { party_deserialize_descriptor(c.as_ptr(), &mut back) },
        OK
    );
    assert_eq!(fixed_str(&back.id), guid);
    assert_eq!(fixed_str(&back.region), REGION);
    assert!(!text.contains('|'));
}

const NET: usize = 0x100;
const LOCAL: usize = 0x110;

/// A state with one connected network, our endpoint shown and no remote ones.
fn with_network() -> State {
    let mut s = State::default();
    s.networks.insert(
        NET,
        Network {
            guid: "g".into(),
            socket: format!("{SOCKET_PREFIX}g").into_boxed_str(),
            descriptor: descriptor_for("g"),
            config: Box::default(),
            connected: true,
            user: 1,
            local_endpoint: Some(LOCAL),
            remote: Vec::new(),
            invitations: Vec::new(),
            devices: Vec::new(),
            chats: Vec::new(),
            local_chats: Vec::new(),
            pending_chats: Vec::new(),
            auth: None,
            held_endpoint: None,
            connect_async: 0,
        },
    );
    s
}

/// Shows `peer`'s endpoint in the network.
fn show(s: &mut State, peer: PeerId) -> usize {
    let h = 0x200 + 0x10 * s.endpoints.len();
    s.endpoints.insert(
        h,
        Endpoint {
            network: NET,
            peer: Some(peer),
            entity: cstring("e"),
            uid: uid_of(peer),
            device: 0,
            user: 0,
        },
    );
    s.networks.get_mut(&NET).unwrap().remote.push(h);
    h
}

fn packet(peer: PeerId, n: u8, ordered: bool) -> Packet {
    Packet {
        peer,
        socket: format!("{SOCKET_PREFIX}g").into(),
        channel: 0,
        data: vec![if ordered { 1 } else { 0 }, n],
        ordered,
    }
}

/// The endpoint messages queued for the game: (sender, first payload byte, options).
fn delivered(s: &State) -> Vec<(usize, u8, u32)> {
    s.queue
        .iter()
        // SAFETY: Every queued change starts with a `u32` type tag.
        .filter(|c| unsafe { *(c.ptr as *const u32) } == ENDPOINT_MESSAGE_RECEIVED)
        .map(|c| {
            // SAFETY: Filtered to `ENDPOINT_MESSAGE_RECEIVED`, which is `MessageReceived`.
            let m = unsafe { &*(c.ptr as *const MessageReceived) };
            assert_eq!(m.network, NET);
            assert_eq!(m.receiver_count, 1);
            // SAFETY: `m.receivers` holds `m.receiver_count` `usize` entries.
            assert_eq!(unsafe { *(m.receivers as *const usize) }, LOCAL);
            assert_eq!(m.size, 1);
            // SAFETY: `m.buffer` holds `m.size` (1) byte.
            (m.sender, unsafe { *(m.buffer as *const u8) }, m.options)
        })
        .collect()
}

/// What pump does with the messages that waited: each gets another try.
fn retry(s: &mut State, reconcile: &mut dyn FnMut(&mut State, usize)) {
    let mut reconciled = Vec::new();
    for (p, came) in s.take_early() {
        receive(s, reconcile, p, came, true, &mut reconciled);
    }
}

const A: PeerId = PeerId([0xA; 16]);
const B: PeerId = PeerId([0xB; 16]);

#[test]
fn early_messages_wait_for_their_senders_endpoint() {
    let mut s = with_network();
    let mut calls = 0;
    let mut reconcile = |_: &mut State, net: usize| {
        assert_eq!(net, NET);
        calls += 1;
    };
    let mut reconciled = Vec::new();
    let now = Instant::now();
    receive(
        &mut s,
        &mut reconcile,
        packet(A, 1, true),
        now,
        false,
        &mut reconciled,
    );
    receive(
        &mut s,
        &mut reconcile,
        packet(A, 2, true),
        now,
        false,
        &mut reconciled,
    );
    // Waiting, in order; the network was reconciled once for both.
    assert!(delivered(&s).is_empty());
    assert_eq!(s.early.len(), 2);
    assert_eq!(reconciled, vec![NET]);
    let a = show(&mut s, A);
    retry(&mut s, &mut reconcile);
    assert_eq!(calls, 1);
    assert!(s.early.is_empty());
    let both = SEND_GUARANTEED | SEND_SEQUENTIAL;
    assert_eq!(delivered(&s), vec![(a, 1, both), (a, 2, both)]);
    assert_eq!(s.traffic.received, 2);
    assert_eq!(s.traffic.waited, 2);
    assert_eq!(s.traffic.dropped, 0);
}

/// An endpoint made before our user is in is told once the authentication is over:
/// made then, or gone with it.
#[test]
fn an_endpoint_made_before_the_authentication_waits_for_it() {
    let types = |s: &State| -> Vec<u32> {
        s.queue
            .iter()
            // SAFETY: Every queued change starts with a `u32` type tag.
            .map(|c| unsafe { *(c.ptr as *const u32) })
            .collect()
    };
    let mut s = with_network();
    s.endpoints.insert(
        LOCAL,
        Endpoint {
            network: NET,
            peer: None,
            entity: cstring("e"),
            uid: 1,
            device: 0,
            user: 1,
        },
    );
    s.networks.get_mut(&NET).unwrap().held_endpoint = Some((1, 7));
    s.release_endpoint(None, NET, SUCCEEDED);
    assert_eq!(types(&s), vec![CREATE_ENDPOINT_COMPLETED, ENDPOINT_CREATED]);
    assert_eq!(s.networks[&NET].local_endpoint, Some(LOCAL));
    // Nothing held: nothing more to tell.
    s.release_endpoint(None, NET, SUCCEEDED);
    assert_eq!(types(&s).len(), 2);

    let mut s = with_network();
    s.endpoints.insert(
        LOCAL,
        Endpoint {
            network: NET,
            peer: None,
            entity: cstring("e"),
            uid: 1,
            device: 0,
            user: 1,
        },
    );
    s.networks.get_mut(&NET).unwrap().held_endpoint = Some((1, 7));
    s.release_endpoint(None, NET, auth::USER_NOT_AUTHORIZED);
    assert_eq!(types(&s), vec![CREATE_ENDPOINT_COMPLETED]);
    // SAFETY: `s.queue[0]` is `CreateEndpointCompleted`.
    let c = unsafe { &*(s.queue[0].ptr as *const CreateEndpointCompleted) };
    assert_eq!(
        (c.result, c.async_id, c.endpoint),
        (auth::USER_NOT_AUTHORIZED, 7, LOCAL)
    );
    // Handle stays readable for this batch and is forgotten when the batch returns.
    assert!(
        s.networks[&NET].local_endpoint.is_none()
            && s.endpoints.contains_key(&LOCAL)
            && s.forgotten(LOCAL)
    );
}

/// A held endpoint fails its creation and is forgotten if connecting fails or the
/// network ends before authentication finishes (no EndpointDestroyed for an uncreated one).
#[test]
fn a_held_endpoint_fails_when_connect_fails_or_network_ends() {
    let lan = Lan::start(peerparty_core::Options {
        game: format!("test:partyheld:{}", std::process::id()),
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

    let mut s = with_network();
    s.endpoints.insert(
        LOCAL,
        Endpoint {
            network: NET,
            peer: None,
            entity: cstring("e"),
            uid: 1,
            device: 0,
            user: 1,
        },
    );
    s.networks.get_mut(&NET).unwrap().held_endpoint = Some((1, 7));
    connect_failed(&mut s, &lan, NET, NETWORK_NO_LONGER_EXISTS);
    assert_eq!(
        types(&s),
        vec![
            CONNECT_TO_NETWORK_COMPLETED,
            CREATE_ENDPOINT_COMPLETED,
            NETWORK_DESTROYED
        ]
    );
    // SAFETY: `s.queue[1]` is `CreateEndpointCompleted`.
    let c = unsafe { &*(s.queue[1].ptr as *const CreateEndpointCompleted) };
    assert_eq!(
        (c.result, c.async_id, c.endpoint),
        (NETWORK_NO_LONGER_EXISTS, 7, LOCAL)
    );
    assert!(s.forgotten(LOCAL) && s.networks[&NET].local_endpoint.is_none());

    let mut s = with_network();
    s.endpoints.insert(
        LOCAL,
        Endpoint {
            network: NET,
            peer: None,
            entity: cstring("e"),
            uid: 1,
            device: 0,
            user: 1,
        },
    );
    s.networks.get_mut(&NET).unwrap().held_endpoint = Some((1, 9));
    s.end_network(&lan, NET, REASON_REQUESTED, Some(11));
    assert_eq!(
        types(&s),
        vec![
            CREATE_ENDPOINT_COMPLETED,
            LEAVE_NETWORK_COMPLETED,
            NETWORK_DESTROYED
        ]
    );
    // SAFETY: `s.queue[0]` is `CreateEndpointCompleted`.
    let c = unsafe { &*(s.queue[0].ptr as *const CreateEndpointCompleted) };
    assert_eq!(
        (c.result, c.async_id, c.endpoint),
        (LEAVE_NETWORK_CALLED, 9, LOCAL)
    );
    assert!(s.forgotten(LOCAL) && s.networks[&NET].local_endpoint.is_none());
}

/// Connecting to a gone network fails once GONE_WAIT is over, not at once, and not
/// for a network the game left meanwhile.
#[test]
fn a_gone_network_fails_after_the_wait() {
    let lan = Lan::start(peerparty_core::Options {
        game: format!("test:partygone:{}", std::process::id()),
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
    let failed = |s: &State| -> Vec<(usize, u32)> {
        s.queue
            .iter()
            // SAFETY: Every queued change starts with a `u32` type tag.
            .filter(|c| unsafe { *(c.ptr as *const u32) } == CONNECT_TO_NETWORK_COMPLETED)
            .map(|c| {
                // SAFETY: Filtered to `CONNECT_TO_NETWORK_COMPLETED`, which is `ConnectCompleted`.
                let x = unsafe { &*(c.ptr as *const ConnectCompleted) };
                (x.network, x.result)
            })
            .collect()
    };
    let mut s = with_network();
    s.networks.get_mut(&NET).unwrap().connected = false;
    let now = Instant::now();
    s.gone.push((NET, now + GONE_WAIT));
    s.gone_tick(&lan, now);
    assert!(failed(&s).is_empty(), "not before the wait is over");
    s.gone_tick(&lan, now + GONE_WAIT);
    assert_eq!(failed(&s), vec![(NET, NETWORK_NO_LONGER_EXISTS)]);
    assert!(s.gone.is_empty());

    let mut s = with_network();
    s.networks.get_mut(&NET).unwrap().connected = false;
    s.gone.push((NET, now));
    s.forget.push(NET);
    s.gone_tick(&lan, now);
    assert!(
        failed(&s).is_empty(),
        "a network the game left isn't failed"
    );
}

#[test]
fn gone_tick_guard_preserves_unexpired_and_processes_due_entries() {
    let Ok(lan) = Lan::start(peerparty_core::Options {
        game: format!("test:partygoneguard:{}", std::process::id()),
        identity: peerparty_core::Identity::ephemeral("a"),
        discovery_port: peerparty_core::test_ports::claim(1),
        extra_targets: Vec::new(),
        log: |_| {},
        internet: None,
        public: None,
        lan_discovery: true,
        public_voice: None,
    }) else {
        panic!("start lan");
    };
    let now = Instant::now();
    let future = now + GONE_WAIT;
    let other_net = NET + 1;

    // Empty `gone` is a no-op.
    let mut s = with_network();
    if let Some(n) = s.networks.get_mut(&NET) {
        n.connected = false;
    }
    s.gone_tick(&lan, now);
    assert!(s.gone.is_empty());
    assert!(s.queue.is_empty());

    // Unexpired entries are preserved untouched.
    s.gone.push((NET, future));
    s.gone_tick(&lan, now);
    assert_eq!(s.gone, vec![(NET, future)]);
    assert!(s.queue.is_empty());

    // Mixed expired + unexpired: due entries are processed, future entries retained.
    s.gone.clear();
    s.gone.push((other_net, future));
    s.gone.push((NET, now));
    s.gone_tick(&lan, now);
    assert_eq!(s.gone, vec![(other_net, future)]);
    assert!(s.forgotten(NET));
    assert!(!s.queue.is_empty());
}

/// A gone network's descriptor comes off the lobbies we own; other properties stay.
#[test]
fn a_gone_networks_descriptor_comes_off_our_lobbies() {
    let lan = Lan::start(peerparty_core::Options {
        game: format!("test:partyforget:{}", std::process::id()),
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
    let prop = |k: &str, v: &str| Attr {
        key: format!("l:{k}"),
        value: Value::Str(v.into()),
        public: false,
    };
    let mut lobby = Lobby::new(crate::playfab::mp::NS);
    lobby.id = new_guid();
    lobby.members = vec![Member {
        id: lan.me(),
        attrs: Vec::new(),
    }];
    lobby.attrs = vec![prop("PartyNetwork", "PP1-gone"), prop("Other", "kept")];
    lan.create_lobby(lobby.clone()).unwrap();
    assert_eq!(crate::playfab::mp::forget_value(&lan, "PP1-gone"), 1);
    let left: Vec<String> = lan
        .lobby(&lobby.id)
        .unwrap()
        .attrs
        .iter()
        .map(|a| a.key.clone())
        .collect();
    assert_eq!(left, vec!["l:Other".to_string()]);
    assert_eq!(crate::playfab::mp::forget_value(&lan, "PP1-gone"), 0);
}

/// Before our user is in, the others aren't shown, whatever the lobby says.
#[test]
fn nothing_of_the_others_shows_before_our_user_is_in() {
    let mut n = with_network().networks.remove(&NET).unwrap();
    assert!(signed_in(&n));
    n.user = 0;
    assert!(!signed_in(&n));
    n.user = 1;
    n.auth = Some(auth::Pending {
        user: 1,
        entity: "E".into(),
        invitation: "i".into(),
        async_id: 0,
        until: Instant::now(),
        published: true,
    });
    assert!(!signed_in(&n));
}

#[test]
fn messages_wait_until_our_user_is_authenticated() {
    let mut s = with_network();
    let a = show(&mut s, A);
    s.networks.get_mut(&NET).unwrap().auth = Some(auth::Pending {
        user: 1,
        entity: "E".into(),
        invitation: "i".into(),
        async_id: 0,
        until: Instant::now() + Duration::from_secs(10),
        published: true,
    });
    let mut reconcile = |_: &mut State, _: usize| {};
    let mut reconciled = Vec::new();
    receive(
        &mut s,
        &mut reconcile,
        packet(A, 1, true),
        Instant::now(),
        false,
        &mut reconciled,
    );
    assert!(delivered(&s).is_empty());
    assert_eq!(s.early.len(), 1);
    s.networks.get_mut(&NET).unwrap().auth = None;
    retry(&mut s, &mut reconcile);
    assert_eq!(
        delivered(&s),
        vec![(a, 1, SEND_GUARANTEED | SEND_SEQUENTIAL)]
    );
}

#[test]
fn a_reconcile_that_shows_the_sender_delivers_at_once() {
    let mut s = with_network();
    let mut shown = None;
    let mut reconcile = |s: &mut State, _: usize| shown = Some(show(s, A));
    let mut reconciled = Vec::new();
    receive(
        &mut s,
        &mut reconcile,
        packet(A, 7, false),
        Instant::now(),
        false,
        &mut reconciled,
    );
    assert!(s.early.is_empty());
    // A datagram was neither guaranteed nor sequential.
    assert_eq!(delivered(&s), vec![(shown.unwrap(), 7, 0)]);
    assert_eq!(s.traffic.waited, 0);
}

/// The owner's verdict shows the member it lets in from that same tick: the owner's
/// own lobby edit raises no event that would reconcile later.
#[test]
fn a_member_the_owner_lets_in_shows_at_once() {
    let start = |game: &str, port: u16, name: &str| {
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
    };
    let until = |lans: &[&Lan], what: &str, done: &dyn Fn() -> bool| {
        let deadline = Instant::now() + Duration::from_secs(15);
        while !done() {
            for l in lans {
                l.tick();
                let _ = l.poll();
            }
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    let port = peerparty_core::test_ports::claim(1);
    let name = format!("test:partyadmit:{}", std::process::id());
    let (game, other) = (start(&name, port, "a"), start(&name, port, "b"));
    let o = other.me();
    until(&[&game, &other], "the copies to meet", &|| {
        game.peers().iter().any(|(p, _)| *p == o)
    });
    let guid = new_guid();
    let mut lobby = Lobby::new(NS);
    lobby.id = guid.clone();
    lobby.max_members = 4;
    lobby.join_by_id = true;
    lobby.members = vec![Member {
        id: game.me(),
        attrs: vec![auth::invitation_attr("inv", &[], 0)],
    }];
    game.create_lobby(lobby).unwrap();
    until(&[&game, &other], "the lobby to show", &|| {
        other.join_by_id(NS, &guid).is_ok()
    });
    until(&[&game, &other], "the member to join", &|| {
        game.lobby(&guid).is_some_and(|l| l.member(o).is_some())
            && other.lobby(&guid).is_some_and(|l| l.member(o).is_some())
    });
    let attr = |key: &str, v: &str| Attr {
        key: key.into(),
        value: Value::Str(v.into()),
        public: false,
    };
    other
        .update(
            &guid,
            None,
            &[attr(ENTITY_KEY, "E2"), attr(auth::AUTH_KEY, "E2\ninv")],
            &[],
        )
        .unwrap();
    until(&[&game, &other], "its attributes", &|| {
        game.lobby(&guid).is_some_and(|l| {
            l.member(o)
                .is_some_and(|m| find_attr(&m.attrs, auth::AUTH_KEY).is_some())
        })
    });
    let mut s = with_network();
    s.networks.get_mut(&NET).unwrap().guid = guid.clone();
    s.reconcile(&game, NET);
    assert!(
        s.networks[&NET].remote.is_empty(),
        "not shown before the owner lets it in"
    );
    s.auth_tick(&game);
    let remote = &s.networks[&NET].remote;
    assert_eq!(remote.len(), 1, "shown by the verdict's tick");
    assert_eq!(s.endpoints[&remote[0]].peer, Some(o));
}

#[test]
fn later_messages_queue_behind_a_waiting_one_from_the_same_peer() {
    let mut s = with_network();
    let mut reconcile = |_: &mut State, _: usize| {};
    let mut reconciled = Vec::new();
    let now = Instant::now();
    receive(
        &mut s,
        &mut reconcile,
        packet(A, 1, true),
        now,
        false,
        &mut reconciled,
    );
    let a = show(&mut s, A);
    let b = show(&mut s, B);
    // A's endpoint is shown now, but its first message hasn't gone yet: the second
    // waits behind it. B's isn't held up by A's.
    receive(
        &mut s,
        &mut reconcile,
        packet(A, 2, true),
        now,
        false,
        &mut reconciled,
    );
    receive(
        &mut s,
        &mut reconcile,
        packet(B, 3, true),
        now,
        false,
        &mut reconciled,
    );
    let both = SEND_GUARANTEED | SEND_SEQUENTIAL;
    assert_eq!(delivered(&s), vec![(b, 3, both)]);
    assert_eq!(s.early.len(), 2);
    retry(&mut s, &mut reconcile);
    assert_eq!(
        delivered(&s),
        vec![(b, 3, both), (a, 1, both), (a, 2, both)]
    );
}

#[test]
fn early_messages_are_dropped_after_early_wait() {
    let mut s = with_network();
    let mut reconcile = |_: &mut State, _: usize| {};
    let mut reconciled = Vec::new();
    let Some(long_ago) = Instant::now().checked_sub(EARLY_WAIT + Duration::from_secs(1)) else {
        return;
    };
    receive(
        &mut s,
        &mut reconcile,
        packet(A, 1, true),
        long_ago,
        false,
        &mut reconciled,
    );
    assert!(s.early.is_empty());
    assert_eq!(s.traffic.dropped, 1);
    // One that's waited a while but not that long still waits.
    let a_bit_ago = Instant::now()
        .checked_sub(EARLY_WAIT / 2)
        .unwrap_or_else(Instant::now);
    receive(
        &mut s,
        &mut reconcile,
        packet(A, 2, true),
        a_bit_ago,
        false,
        &mut reconciled,
    );
    assert_eq!(s.early.len(), 1);
    assert_eq!(s.traffic.dropped, 1);
}

#[test]
fn at_most_early_max_messages_wait() {
    let mut s = with_network();
    let mut reconcile = |_: &mut State, _: usize| {};
    let mut reconciled = Vec::new();
    let now = Instant::now();
    for i in 0..EARLY_MAX {
        receive(
            &mut s,
            &mut reconcile,
            packet(A, i as u8, true),
            now,
            false,
            &mut reconciled,
        );
    }
    assert_eq!(s.early.len(), EARLY_MAX);
    assert_eq!(s.traffic.dropped, 0);
    receive(
        &mut s,
        &mut reconcile,
        packet(B, 0, true),
        now,
        false,
        &mut reconciled,
    );
    assert_eq!(s.early.len(), EARLY_MAX);
    assert_eq!(s.traffic.dropped, 1);
}

#[test]
fn receive_reuses_packet_buffer_and_inline_receiver_across_batch_move() {
    let mut s = with_network();
    let sender = show(&mut s, A);
    let mut reconcile = |_: &mut State, _: usize| {};
    let mut reconciled = Vec::new();
    let raw = vec![0x01u8, 0xAB, 0xCD];
    let expected_payload_ptr = raw.as_ptr().wrapping_add(1) as usize;
    let pkt = Packet {
        peer: A,
        socket: format!("{SOCKET_PREFIX}g").into(),
        channel: 0,
        data: raw,
        ordered: true,
    };
    receive(
        &mut s,
        &mut reconcile,
        pkt,
        Instant::now(),
        false,
        &mut reconciled,
    );
    let (n, p) = s.start_batch();
    assert_eq!(n, 1);
    let Some(batch) = s.in_flight.back() else {
        panic!("batch in flight");
    };
    assert!(!batch.has_non_message);
    let change_ptr = {
        // SAFETY: `p` points to `n` (1) readable `usize` change pointers in `batch._ptrs`.
        unsafe { *(p as *const usize) }
    };
    // SAFETY: The single queued change is `MessageReceived`.
    let msg = unsafe { &*(change_ptr as *const MessageReceived) };
    assert_eq!(msg.sender, sender);
    assert_eq!(msg.receiver_count, 1);
    assert_eq!(msg.size, 2);
    assert_eq!(msg.buffer, expected_payload_ptr);
    // SAFETY: `msg.buffer` points to 2 bytes inside the owned `Change._bytes` buffer.
    let got_payload = unsafe { std::slice::from_raw_parts(msg.buffer as *const u8, 2) };
    assert_eq!(got_payload, [0xAB, 0xCD]);
    // SAFETY: `msg.receivers` points to the inline `usize` stored in `Change._data`.
    assert_eq!(unsafe { *(msg.receivers as *const usize) }, LOCAL);
    assert_eq!(batch.changes.first().map(|c| c._ptrs.len()), Some(0));
    s.finish_batch(&[change_ptr]);
    assert!(s.in_flight.is_empty());
}

#[test]
fn receive_empty_payload_sets_null_buffer_and_tracks_non_message_batches() {
    let mut s = with_network();
    show(&mut s, A);
    let mut reconcile = |_: &mut State, _: usize| {};
    let mut reconciled = Vec::new();
    let pkt = Packet {
        peer: A,
        socket: format!("{SOCKET_PREFIX}g").into(),
        channel: 0,
        data: vec![0x00u8],
        ordered: false,
    };
    receive(
        &mut s,
        &mut reconcile,
        pkt,
        Instant::now(),
        false,
        &mut reconciled,
    );
    s.buffers_returned(NET, LOCAL, &[], 9);
    let (n, _) = s.start_batch();
    assert_eq!(n, 2);
    let Some(batch) = s.in_flight.back() else {
        panic!("batch in flight");
    };
    assert!(!batch.has_non_message);
    let first_ptr = batch.changes.first().map(|c| c.ptr).unwrap_or(0);
    // SAFETY: First change is `MessageReceived`.
    let msg = unsafe { &*(first_ptr as *const MessageReceived) };
    assert_eq!(msg.size, 0);
    assert_eq!(msg.buffer, 0);
    // SAFETY: `msg.receivers` points to the inline `usize` stored in `Change._data`.
    assert_eq!(unsafe { *(msg.receivers as *const usize) }, LOCAL);

    s.push(ResultOnly {
        ty: REGIONS_CHANGED,
        result: SUCCEEDED,
        detail: 0,
    });
    let (n2, _) = s.start_batch();
    assert_eq!(n2, 1);
    assert!(s.in_flight.back().is_some_and(|b| b.has_non_message));
}

#[test]
fn finish_processing_handles_stack_and_heap_batch_sizes() {
    let _guard = crate::playfab::common::ENTITY_KEY_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut guard = crate::playfab::common::lock_sdk(&STATE, "playfab.party.state");
    let before = guard.held();
    for _ in 0..40 {
        guard.push(ResultOnly {
            ty: REGIONS_CHANGED,
            result: SUCCEEDED,
            detail: 0,
        });
    }
    let (n, p) = guard.start_batch();
    assert_eq!(n, 40);
    let ptrs: Vec<usize> = (0..n as usize)
        // SAFETY: `p` holds `n` readable `usize` change pointers.
        .map(|i| unsafe { (p as *const usize).add(i).read_unaligned() })
        .collect();
    drop(guard);

    // First 32 take the stack-buffer path; remaining 8 also take the stack-buffer path.
    let (first, rest) = ptrs.split_at(32);
    // SAFETY: `first` holds 32 readable `usize` entries.
    let rc_first = unsafe { party_finish_processing(0, 32, first.as_ptr()) };
    assert_eq!(rc_first, OK);
    assert_eq!(
        crate::playfab::common::lock_sdk(&STATE, "playfab.party.state").held(),
        before + 8
    );
    // SAFETY: `rest` holds 8 readable `usize` entries.
    assert_eq!(unsafe { party_finish_processing(0, 8, rest.as_ptr()) }, OK);
    assert_eq!(
        crate::playfab::common::lock_sdk(&STATE, "playfab.party.state").held(),
        before
    );

    // Also cover the >32 fallback path.
    let mut guard = crate::playfab::common::lock_sdk(&STATE, "playfab.party.state");
    for _ in 0..33 {
        guard.push(ResultOnly {
            ty: REGIONS_CHANGED,
            result: SUCCEEDED,
            detail: 0,
        });
    }
    let (n2, p2) = guard.start_batch();
    assert_eq!(n2, 33);
    let ptrs2: Vec<usize> = (0..n2 as usize)
        // SAFETY: `p2` holds `n2` readable `usize` change pointers.
        .map(|i| unsafe { (p2 as *const usize).add(i).read_unaligned() })
        .collect();
    drop(guard);
    // SAFETY: `ptrs2` holds 33 readable `usize` entries.
    let rc_heap = unsafe { party_finish_processing(0, 33, ptrs2.as_ptr()) };
    assert_eq!(rc_heap, OK);
    assert_eq!(
        crate::playfab::common::lock_sdk(&STATE, "playfab.party.state").held(),
        before
    );
}
