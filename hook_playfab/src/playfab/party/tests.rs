use super::endpoints::*;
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
        unsafe { party_serialize_descriptor(&d, out.as_mut_ptr()) },
        OK
    );
    let text = unsafe { text(out.as_ptr()) };
    assert_eq!(text, format!("PP1-{guid}"));
    let mut back = descriptor_for("x");
    let c = cstring(&text);
    assert_eq!(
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
        .filter(|c| unsafe { *(c.ptr as *const u32) } == ENDPOINT_MESSAGE_RECEIVED)
        .map(|c| {
            let m = unsafe { &*(c.ptr as *const MessageReceived) };
            assert_eq!(m.network, NET);
            assert_eq!(m.receiver_count, 1);
            assert_eq!(unsafe { *(m.receivers as *const usize) }, LOCAL);
            assert_eq!(m.size, 1);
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
            .filter(|c| unsafe { *(c.ptr as *const u32) } == CONNECT_TO_NETWORK_COMPLETED)
            .map(|c| {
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
    assert_eq!(s.list("a", Vec::new()), (0, 0));
    let (n1, p1) = s.list("a", vec![1, 2]);
    let (n2, p2) = s.list("a", vec![3]);
    let (_, p3) = s.list("b", vec![1, 2]);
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
    let c = unsafe { &*(s.queue[0].ptr as *const DataBuffersReturned) };
    assert_eq!(c.ty, DATA_BUFFERS_RETURNED);
    assert_eq!((c.network, c.sender, c.message_id), (NET, LOCAL, 0xBEEF));
    assert_eq!(c.buffer_count, 2);
    for (i, b) in bufs.iter().enumerate() {
        let back = unsafe { (c.buffers as *const DataBuffer).add(i).read_unaligned() };
        assert_eq!((back.buffer, back.len), (b.buffer, b.len));
    }
    s.buffers_returned(NET, LOCAL, &[], 0);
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
    let a = unsafe { &*(s.queue[0].ptr as *const AuthenticateCompleted) };
    assert_eq!((a.result, a.async_id), (LEAVE_NETWORK_CALLED, 99));
    assert!(s.networks[&NET].auth.is_none());
}

#[test]
fn empty_descriptor_and_implausible_stat_counts_are_rejected() {
    let mut out = descriptor_for("x");
    let dangling = std::ptr::NonNull::<u64>::dangling().as_ptr();
    assert_eq!(
        unsafe { party_deserialize_descriptor(c"PP1-".as_ptr(), &mut out) },
        E_BAD_ARG
    );
    assert_eq!(
        unsafe { party_network_statistics(0, u32::MAX, 0, dangling) },
        E_BAD_ARG
    );
    assert_eq!(
        unsafe { party_endpoint_statistics(0, 0, 0, u32::MAX, 0, dangling) },
        E_BAD_ARG
    );
}

#[test]
fn remove_local_user_cancels_pending_auth_and_rejects_forgotten_network() {
    let types = |s: &State| -> Vec<u32> {
        s.queue
            .iter()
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
        unsafe {
            *slot = MockKey {
                id: c"UNIFIED-USER-1".as_ptr(),
                ty: c"title_player_account".as_ptr(),
            };
            *key = slot.cast();
        }
        0
    }

    let _guard = crate::playfab::ENTITY_KEY_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    crate::playfab::set_entity_key_fns_for_test(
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
        unsafe { party_initialize(&cfg as *const PartyInitConfig as usize, &mut handle) },
        OK
    );
    assert_eq!(handle, PARTY_HANDLE);

    let mut user_v2: usize = 0;
    assert_eq!(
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
        unsafe { party_local_user_get_entity_id(user_v2, &mut id_ptr) },
        OK
    );
    assert_eq!(
        unsafe { party_local_user_get_entity_type(user_v2, &mut ty_ptr) },
        OK
    );
    assert_eq!(unsafe { text(id_ptr) }, "UNIFIED-USER-1");
    assert_eq!(unsafe { text(ty_ptr) }, "title_player_account");
    // Invalid handle fails cleanly.
    let mut bad_user: usize = 0;
    assert_eq!(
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
        unsafe { party_create_local_user(handle, 0xCAFE, 0, std::ptr::null_mut()) },
        E_BAD_ARG
    );

    // Standalone SDK v1: PartyInitialize takes *const c_char, PartyCreateLocalUser takes 4 args.
    assert_eq!(party_cleanup(handle), OK);
    UNIFIED.store(false, Ordering::Relaxed);
    let mut handle_v1: usize = 0;
    assert_eq!(
        unsafe { party_initialize(c"EF01".as_ptr() as usize, &mut handle_v1) },
        OK
    );
    assert_eq!(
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
        unsafe { party_local_user_get_entity_id(user_v1, &mut id_ptr) },
        OK
    );
    assert_eq!(unsafe { text(id_ptr) }, "LEGACY-USER-1");

    // PartyCreateLocalUserWithEntityType rejects null out and sets custom entity type.
    assert_eq!(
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
        unsafe { party_local_user_get_entity_type(user_typed, &mut ty_ptr) },
        OK
    );
    assert_eq!(unsafe { text(ty_ptr) }, "master_player_account");

    // Endpoint entity type returns the local user's entity_type when present, else title_player_account.
    {
        let mut s = crate::playfab::lock_sdk(&STATE, "playfab.party.state");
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
        unsafe { party_endpoint_get_entity_type(0x9990, &mut ep_ty) },
        OK
    );
    assert_eq!(unsafe { text(ep_ty) }, "master_player_account");
    assert_eq!(
        unsafe { party_endpoint_get_entity_type(0x9991, &mut ep_ty) },
        OK
    );
    assert_eq!(unsafe { text(ep_ty) }, "title_player_account");

    // Clean up global state.
    let _ = party_cleanup(handle_v1);
    crate::playfab::set_entity_key_fns_for_test(0, 0);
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
