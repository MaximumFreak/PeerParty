//! Two engines in one process, sharing a discovery port the way two copies of a game on
//! one PC do.

use std::time::{Duration, Instant};

use crate::common::quiet;
use peerparty_core::*;

define_base_port!(base_port);

fn start(game: &str, port: u16, name: &str) -> Lan {
    crate::common::start_lan(game, port, name, quiet)
}

/// Ticks and polls `lan` until `want` matches an event, keeping the rest in `seen`.
fn wait(lan: &Lan, seen: &mut Vec<Event>, want: impl Fn(&Event) -> bool) -> Event {
    crate::common::wait_event(lan, seen, 10, want, false)
}

#[test]
fn two_copies_meet_lobby_and_talk() {
    // Production waits 5s for a Hello. An idle connection must outlive that, because the
    // timeout is cleared once the Hello is done. A shorter one proves the same thing.
    let handshake = Duration::from_millis(250);
    let _timing = TestTiming::install(TestIntervals {
        handshake: Some(handshake),
        ..TestIntervals::NONE
    });
    let port = base_port(0);
    let game = format!("test:{}", std::process::id());
    let a = start(&game, port, "a");
    let b = start(&game, port, "b");
    let (mut ea, mut eb) = (Vec::new(), Vec::new());

    wait(&a, &mut ea, |e| *e == Event::PeerJoined(b.me()));
    wait(&b, &mut eb, |e| *e == Event::PeerJoined(a.me()));

    // Real-time window: confirm an idle connection outlives 2x the handshake timeout.
    std::thread::sleep(handshake * 2);
    a.tick();
    b.tick();
    assert!(
        !a.poll()
            .into_iter()
            .chain(b.poll())
            .any(|e| matches!(e, Event::PeerLeft(_))),
        "an idle connection dropped"
    );

    // A hosts.
    let mut spec = Lobby::new("eos.lobby");
    spec.bucket = "b1".into();
    spec.attrs.push(Attr {
        key: "MODE".into(),
        value: Value::Int(3),
        public: true,
    });
    let hosted = a.create_lobby(spec).unwrap();
    assert_eq!(hosted.owner, a.me());

    // B finds it by bucket and attribute.
    let mut q = Query::new("eos.lobby");
    q.filters.push(Filter::Bucket {
        op: Op::Eq,
        value: "b1".into(),
    });
    q.filters.push(Filter::Attr {
        key: "mode".into(),
        op: Op::Eq,
        value: Value::Int(3),
    });
    let search = b.search(q);
    let Event::SearchDone { results, .. } = wait(
        &b,
        &mut eb,
        |e| matches!(e, Event::SearchDone { search: s, .. } if *s == search),
    ) else {
        unreachable!()
    };
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].id, hosted.id);

    // B joins; A sees it.
    b.join(&results[0]).unwrap();
    assert_eq!(
        wait(&b, &mut eb, |e| matches!(e, Event::JoinDone { .. })),
        Event::JoinDone {
            lobby: hosted.id.clone(),
            result: JoinResult::Ok
        }
    );
    wait(&a, &mut ea, |e| {
        *e == Event::MemberStatus {
            lobby: hosted.id.clone(),
            member: b.me(),
            status: MemberStatus::Joined,
        }
    });
    wait(&b, &mut eb, |e| matches!(e, Event::LobbyUpdated { .. }));
    assert_eq!(b.lobby(&hosted.id).unwrap().members.len(), 2);

    // B sets its own member attribute; the owner applies it and everyone hears.
    let ready = Attr {
        key: "READY".into(),
        value: Value::Bool(true),
        public: true,
    };
    b.update(&hosted.id, None, std::slice::from_ref(&ready), &[])
        .unwrap();
    wait(&a, &mut ea, |e| {
        *e == Event::MemberUpdated {
            lobby: hosted.id.clone(),
            member: b.me(),
        }
    });
    let a_view = a.lobby(&hosted.id).unwrap();
    assert_eq!(a_view.member(b.me()).unwrap().attrs, vec![ready]);

    // A changes the lobby; B gets an update.
    let mut edited = a.lobby(&hosted.id).unwrap();
    edited.max_members = 8;
    a.update(&hosted.id, Some(&edited), &[], &[]).unwrap();
    eb.clear();
    wait(&b, &mut eb, |e| matches!(e, Event::LobbyUpdated { .. }));
    assert_eq!(b.lobby(&hosted.id).unwrap().max_members, 8);

    // Presence reaches the other side, and so does an invite.
    let kv = vec![("connect".to_string(), hosted.id.clone())];
    a.set_presence(kv.clone());
    wait(&b, &mut eb, |e| *e == Event::PresenceChanged(a.me()));
    assert_eq!(b.presence(a.me()), kv);
    let mine = a.my_lobbies("eos.lobby");
    assert_eq!(mine.len(), 1);
    assert_eq!(a.invite(Some(b.me()), &hosted.id, mine.first()), 1);
    let Event::Invite {
        from,
        connect,
        lobby,
    } = wait(&b, &mut eb, |e| matches!(e, Event::Invite { .. }))
    else {
        unreachable!()
    };
    assert_eq!((from, connect.as_str()), (a.me(), hosted.id.as_str()));
    assert_eq!(lobby.map(|l| l.id), Some(hosted.id.clone()));

    // B opens a channel by sending; the packet waits until A accepts.
    assert_eq!(
        b.send(
            a.me(),
            "game",
            1,
            b"hello",
            peerparty_core::SendOpts::RELIABLE,
        ),
        SendResult::Held
    );
    wait(&a, &mut ea, |e| {
        *e == Event::ChanRequest {
            peer: b.me(),
            socket: "game".into(),
        }
    });
    a.accept(b.me(), "game");
    wait(&a, &mut ea, |e| matches!(e, Event::ChanOpen { .. }));
    wait(&b, &mut eb, |e| matches!(e, Event::ChanOpen { .. }));
    let packet = super::wait_for(Duration::from_secs(5), || a.receive(Some(1))).expect("no packet");
    assert_eq!(packet.data, b"hello");
    assert_eq!(packet.peer, b.me());
    assert!(packet.ordered, "reliable data comes off the TCP stream");
    // By now the UDP probe has answered (it ran during the idle wait above), so
    // unreliable data goes as datagrams; it still arrives, in order on a quiet LAN.
    assert!(a.udp_ready(b.me()) && b.udp_ready(a.me()), "udp probe");
    // Both run this version, so their datagrams are sequenced.
    assert!(
        a.udp_sequenced(b.me()) && b.udp_sequenced(a.me()),
        "sequenced datagrams negotiated"
    );
    for i in 0..5u8 {
        assert_eq!(
            a.send(
                b.me(),
                "game",
                0,
                &[b'u', i],
                peerparty_core::SendOpts::UNRELIABLE_NO_DELAY,
            ),
            SendResult::Sent
        );
    }
    // Wait generously under coverage/CI load, and re-send any missing unreliable
    // datagrams after a grace window so a transient OS loopback drop cannot flake.
    let mut got = Vec::new();
    let mut next_retry = Instant::now() + Duration::from_secs(2);
    let mut retries = 0u32;
    assert!(
        super::wait_until(Duration::from_secs(15), || {
            while let Some(p) = b.receive(Some(0)) {
                assert_eq!(p.peer, a.me());
                assert!(!p.ordered, "unreliable data came as a datagram");
                if let (Some(&b'u'), Some(&id)) = (p.data.first(), p.data.get(1))
                    && !got.contains(&id)
                {
                    got.push(id);
                }
            }
            if got.len() >= 5 {
                return true;
            }
            if retries < 3 && Instant::now() >= next_retry {
                retries += 1;
                next_retry = Instant::now() + Duration::from_secs(2);
                for i in 0..5u8 {
                    if !got.contains(&i) {
                        assert_eq!(
                            a.send(
                                b.me(),
                                "game",
                                0,
                                &[b'u', i],
                                peerparty_core::SendOpts::UNRELIABLE_NO_DELAY,
                            ),
                            SendResult::Sent
                        );
                    }
                }
            }
            false
        }),
        "unreliable packets lost: {got:?} (retries={retries})"
    );
    assert_eq!(got.len(), 5);

    // On a channel of its own, B sends a last message and closes at once: A still
    // reads it after the close.
    assert_eq!(
        b.send(
            a.me(),
            "last",
            2,
            b"first",
            peerparty_core::SendOpts::RELIABLE,
        ),
        SendResult::Held
    );
    wait(&a, &mut ea, |e| {
        *e == Event::ChanRequest {
            peer: b.me(),
            socket: "last".into(),
        }
    });
    a.accept(b.me(), "last");
    wait(
        &b,
        &mut eb,
        |e| matches!(e, Event::ChanOpen { socket, .. } if socket == "last"),
    );
    assert_eq!(
        b.send(
            a.me(),
            "last",
            2,
            b"bye",
            peerparty_core::SendOpts::RELIABLE,
        ),
        SendResult::Sent
    );
    b.close_socket("last");
    wait(
        &a,
        &mut ea,
        |e| matches!(e, Event::ChanClosed { reason: CloseReason::ByPeer, socket, .. } if socket == "last"),
    );
    let mut read = Vec::new();
    while let Some(p) = a.receive(Some(2)) {
        read.push(p.data);
    }
    assert_eq!(
        read,
        [b"first".to_vec(), b"bye".to_vec()],
        "what B sent before closing"
    );

    // A vanishes: B's channel closes and B inherits the lobby.
    let a_port = a.tcp_port();
    a.shutdown();
    // Shutting down closes the listener too (accept no longer blocks it open).
    assert!(
        super::wait_until(Duration::from_secs(3), || {
            std::net::TcpStream::connect_timeout(
                &std::net::SocketAddr::from(([127, 0, 0, 1], a_port)),
                Duration::from_millis(500),
            )
            .is_err()
        }),
        "listener still open after shutdown"
    );
    wait(&b, &mut eb, |e| {
        matches!(
            e,
            Event::ChanClosed {
                reason: CloseReason::Lost,
                ..
            }
        )
    });
    wait(&b, &mut eb, |e| {
        *e == Event::MemberStatus {
            lobby: hosted.id.clone(),
            member: b.me(),
            status: MemberStatus::Promoted,
        }
    });
    assert!(b.is_owner(&hosted.id));
    b.shutdown();
}

/// Whatever connects to the engine's port and waits is told nothing: the engine's
/// hello (this player's name and id) is the answer to a copy of the game that said
/// hello first, not a greeting.
#[test]
fn a_silent_caller_learns_nothing() {
    use std::io::Read;
    let port = base_port(2);
    let a = start(&format!("test:silent:{}", std::process::id()), port, "a");
    let mut s = std::net::TcpStream::connect(("127.0.0.1", a.tcp_port())).unwrap();
    s.set_read_timeout(Some(Duration::from_millis(600)))
        .unwrap();
    let mut buf = [0u8; 256];
    // Nothing comes: the read times out, or the engine hangs up; no bytes either way.
    assert!(
        matches!(s.read(&mut buf), Ok(0) | Err(_)),
        "the engine spoke first"
    );
    a.shutdown();
}

/// A sign-in ticket's proof says whose it is: another PC takes it as its maker's, not
/// as anyone else's, and an altered or missing one is told apart.
#[test]
fn an_auth_ticket_proves_its_maker() {
    let port = base_port(4);
    let game = format!("test:ticket:{}", std::process::id());
    let a = start(&game, port, "a");
    let b = start(&game, port + 1, "b");
    let mut ticket = b"steam_api's own ticket bytes".to_vec();
    ticket.extend(a.auth_ticket().expect("a proof"));
    assert_eq!(b.check_auth_ticket(&ticket, a.me()), Some(true));
    assert_eq!(
        b.check_auth_ticket(&ticket, b.me()),
        Some(false),
        "a's ticket claimed as b's"
    );
    let mut altered = ticket.clone();
    let last = altered.len() - 1;
    altered[last] ^= 1;
    assert_eq!(b.check_auth_ticket(&altered, a.me()), Some(false));
    assert_eq!(b.check_auth_ticket(b"no proof at all", a.me()), None);
    a.shutdown();
    b.shutdown();
}

/// An id is its key's hash, and a connection is a player's only once that key has signed
/// for it. Before, whoever could reach the engine's port could say it was any player
/// whose id it knew: a friend, and (the LAN counting for more than the internet) in
/// place of that friend's own connection.
#[test]
fn an_id_cant_be_claimed_without_its_key() {
    use peerparty_core::inet::public::IdentityKey;
    use peerparty_core::inet::testing::{mesh_hello_as, mesh_hello_read, mesh_proof};
    use std::io::{Read, Write};
    use std::net::TcpStream;

    let port = base_port(6);
    let game = format!("test:claim:{}", std::process::id());
    let a = start(&game, port, "a");
    let ben = Identity::ephemeral("ben");
    let (ben_id, ben_key) = (ben.id, ben.key.public());
    let b = Lan::start(Options {
        game: game.clone(),
        identity: ben,
        discovery_port: port,
        extra_targets: Vec::new(),
        log: quiet,
        internet: None,
        public: None,
        lan_discovery: true,
        public_voice: None,
    })
    .expect("start");
    let (mut ea, mut eb) = (Vec::new(), Vec::new());
    wait(&a, &mut ea, |e| *e == Event::PeerJoined(ben_id));
    wait(&b, &mut eb, |e| *e == Event::PeerJoined(a.me()));

    // One handshake with A's engine as `id`, showing `key` and signing with `signer`:
    // whether A let the connection in (it says nothing more and hangs up if not). A
    // connection let in may stay quiet, so one still open after `quiet` counts as let
    // in: a refusal is waited for longer than a busy PC takes to check a proof.
    let claim = |id: PeerId, key: [u8; 32], signer: &IdentityKey, quiet: Duration| -> bool {
        let mut s = TcpStream::connect(("127.0.0.1", a.tcp_port())).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mine = [0x5A; 16];
        s.write_all(&mesh_hello_as(id, &key, &game, &mine)).unwrap();
        let mut len = [0u8; 4];
        s.read_exact(&mut len).expect("the engine's hello");
        let mut body = vec![0u8; u32::from_le_bytes(len) as usize];
        s.read_exact(&mut body).unwrap();
        let (a_id, a_nonce) = mesh_hello_read(&body).expect("a hello");
        assert_eq!(a_id, a.me());
        s.write_all(&mesh_proof(signer.sign_hello(
            &game,
            (id, &mine),
            (a_id, &a_nonce),
        )))
        .unwrap();
        // The engine's own proof comes either way; after it, a connection that was let
        // in stays open and quiet, and one that wasn't is closed.
        s.read_exact(&mut len).expect("the engine's proof");
        let mut proof = vec![0u8; u32::from_le_bytes(len) as usize];
        s.read_exact(&mut proof).unwrap();
        s.set_read_timeout(Some(quiet)).unwrap();
        let mut rest = [0u8; 64];
        match s.read(&mut rest) {
            Ok(0) => false,
            Ok(_) => true,
            // Hung up on, with a reset rather than an end.
            Err(e)
                if !matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                false
            }
            Err(_) => true,
        }
    };

    let eve = IdentityKey::generate();
    // Ben's id with Eve's own key: the id isn't that key's.
    assert!(
        !claim(ben_id, eve.public(), &eve, Duration::from_secs(10)),
        "an id was taken with another key"
    );
    // Ben's id and Ben's (public) key, signed by Eve.
    assert!(
        !claim(ben_id, ben_key, &eve, Duration::from_secs(10)),
        "an id was taken without its key"
    );
    // Ben is still Ben: nothing left, nothing joined, and they still talk.
    a.tick();
    ea.extend(a.poll());
    assert!(
        !ea.iter()
            .any(|e| matches!(e, Event::PeerLeft(_) | Event::PeerJoined(_))),
        "{ea:?}"
    );
    assert_eq!(a.peers().len(), 1);
    assert_ne!(
        b.send(
            a.me(),
            "game:x",
            0,
            b"still ben",
            peerparty_core::SendOpts::RELIABLE,
        ),
        SendResult::Dropped
    );
    let got = super::wait_for(Duration::from_secs(10), || {
        for l in [&a, &b] {
            l.tick();
            for e in l.poll() {
                if let Event::ChanRequest { peer, socket } = e {
                    l.accept(peer, &socket);
                }
            }
        }
        a.receive_where(None, |s| s == "game:x")
    })
    .expect("Ben's message never came");
    assert_eq!((got.peer, &got.data[..]), (ben_id, &b"still ben"[..]));

    // The same steps with a key of one's own get in: the refusals above were for the
    // claim, not for how the test shakes hands.
    assert!(
        claim(
            PeerId::of_key(&eve.public()),
            eve.public(),
            &eve,
            Duration::from_millis(1500)
        ),
        "an honest hello was refused"
    );
    wait(&a, &mut Vec::new(), |e| {
        *e == Event::PeerJoined(PeerId::of_key(&eve.public()))
    });
    a.shutdown();
    b.shutdown();
}

/// Three small things that went wrong between two copies: a search for the lobby a
/// player is in found it only if that player owned it; a join given up on left its
/// asker in the owner's lobby for good; and a channel first used while the other copy
/// was briefly gone never opened once it was back.
#[test]
fn member_searches_abandoned_joins_and_channels_asked_for_early() {
    // A break counts as leaving here (no grace: see core/tests/integration/link_drop.rs for one).
    let _timing = TestTiming::install(TestIntervals {
        link_grace: Some(Duration::ZERO),
        ..TestIntervals::NONE
    });
    let port = base_port(8);
    let game = format!("test:small:{}", std::process::id());
    let a = start(&game, port, "a");
    let b = start(&game, port, "b");
    let c = start(&game, port, "c");
    let (mut ea, mut eb, mut ec) = (Vec::new(), Vec::new(), Vec::new());
    for (l, e) in [(&a, &mut ea), (&b, &mut eb), (&c, &mut ec)] {
        for other in [&a, &b, &c] {
            if other.me() != l.me() {
                wait(l, e, |ev| *ev == Event::PeerJoined(other.me()));
            }
        }
    }
    let pump_all = || {
        for l in [&a, &b, &c] {
            l.tick();
        }
    };

    // A hosts, B joins. C looks for "the lobby B is in": it is A's, and it is found.
    let mut spec = Lobby::new("test.lobby");
    spec.max_members = 2;
    let lobby = a.create_lobby(spec).unwrap();
    b.join(&lobby).unwrap();
    wait(&b, &mut eb, |e| {
        matches!(
            e,
            Event::JoinDone {
                result: JoinResult::Ok,
                ..
            }
        )
    });
    let mut q = Query::new("test.lobby");
    q.member = Some(b.me());
    let search = c.search(q);
    let found = loop {
        pump_all();
        if let Event::SearchDone { results, .. } = wait(
            &c,
            &mut ec,
            |e| matches!(e, Event::SearchDone { search: s, .. } if *s == search),
        ) {
            break results;
        }
    };
    assert_eq!(
        found.iter().map(|l| l.id.as_str()).collect::<Vec<_>>(),
        [lobby.id.as_str()]
    );

    // B leaves; C asks to join by id and changes its mind at once. A must not keep C.
    b.leave(&lobby.id).unwrap();
    assert!(
        super::wait_until(Duration::from_secs(5), || {
            if a.lobby(&lobby.id).unwrap().members.len() == 1 {
                return true;
            }
            pump_all();
            a.poll();
            false
        }),
        "B never left"
    );
    c.join_by_id("test.lobby", &lobby.id).unwrap();
    c.leave(&lobby.id).unwrap();
    let until = Instant::now() + Duration::from_secs(2);
    while Instant::now() < until {
        pump_all();
        a.poll();
        c.poll();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        a.lobby(&lobby.id).unwrap().members.len(),
        1,
        "a join given up on left a ghost member"
    );

    // The connection between A and B breaks for a moment, and A's game sends through it.
    a.cut_connection(b.me());
    wait(&a, &mut ea, |e| *e == Event::PeerLeft(b.me()));
    assert_eq!(
        a.send(
            b.me(),
            "game:early",
            0,
            b"sent while away",
            peerparty_core::SendOpts::RELIABLE,
        ),
        SendResult::Held
    );
    let got = super::wait_for(Duration::from_secs(20), || {
        for (l, e) in [(&a, &mut ea), (&b, &mut eb)] {
            l.tick();
            for ev in l.poll() {
                if let Event::ChanRequest { peer, socket } = &ev {
                    l.accept(*peer, socket);
                }
                e.push(ev);
            }
        }
        b.receive_where(None, |s| s == "game:early").map(|p| p.data)
    })
    .unwrap_or_else(|| {
        panic!("what was sent during the break never arrived\n  a: {ea:?}\n  b: {eb:?}")
    });
    assert_eq!(got, b"sent while away");
    for l in [&a, &b, &c] {
        l.shutdown();
    }
}

/// A Join that reaches a lobby's old owner, after it left and handed the lobby on, is
/// pointed to the new owner and goes through, well inside the join's 5 seconds.
#[test]
fn a_join_sent_to_an_owner_that_handed_the_lobby_on_reaches_the_new_one() {
    let port = base_port(10);
    let game = format!("test-handed:{}", std::process::id());
    let a = start(&game, port, "a");
    let b = start(&game, port, "b");
    let c = start(&game, port, "c");
    let (mut ea, mut eb, mut ec) = (Vec::new(), Vec::new(), Vec::new());
    for (me, seen, others) in [
        (&a, &mut ea, [b.me(), c.me()]),
        (&b, &mut eb, [a.me(), c.me()]),
        (&c, &mut ec, [a.me(), b.me()]),
    ] {
        for o in others {
            wait(me, seen, |e| *e == Event::PeerJoined(o));
        }
    }
    let mut spec = Lobby::new("eos.lobby");
    spec.bucket = "handed".into();
    let hosted = a.create_lobby(spec).unwrap();
    b.join(&hosted).unwrap();
    wait(&b, &mut eb, |e| {
        matches!(
            e,
            Event::JoinDone {
                result: JoinResult::Ok,
                ..
            }
        )
    });
    wait(&a, &mut ea, |e| {
        matches!(
            e,
            Event::MemberStatus {
                status: MemberStatus::Joined,
                ..
            }
        )
    });

    // A leaves: B owns it now. C still has the listing that names A.
    a.leave(&hosted.id).unwrap();
    wait(
        &b,
        &mut eb,
        |e| matches!(e, Event::MemberStatus { member, status: MemberStatus::Promoted, .. } if *member == b.me()),
    );
    let asked = Instant::now();
    c.join(&hosted).unwrap();
    let pump = |l: &Lan| {
        l.tick();
        l.poll()
    };
    let done = super::wait_for(Duration::from_secs(10), || {
        ea.extend(pump(&a));
        eb.extend(pump(&b));
        ec.extend(pump(&c));
        ec.iter()
            .position(|e| matches!(e, Event::JoinDone { .. }))
            .map(|i| ec.remove(i))
    })
    .unwrap_or_else(|| panic!("no answer: {ec:#?}"));
    assert_eq!(
        done,
        Event::JoinDone {
            lobby: hosted.id.clone(),
            result: JoinResult::Ok
        }
    );
    assert!(
        asked.elapsed() < Duration::from_secs(3),
        "answered by the new owner, not timed out ({:?})",
        asked.elapsed()
    );
    let l = c.lobby(&hosted.id).unwrap();
    assert_eq!(l.owner, b.me());
    assert!(l.member(c.me()).is_some() && l.member(a.me()).is_none());
    a.shutdown();
    b.shutdown();
    c.shutdown();
}
