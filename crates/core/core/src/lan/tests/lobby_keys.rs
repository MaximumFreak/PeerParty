//! Lobby key, join-by-id, invite, auth ticket, and session lifecycle tests split out from `lan::tests`.

use super::*;

/// A lobby's word comes only under its key (M-09): a snapshot signed with another
/// key, unsigned, or older than what we have changes nothing; the owner's own does,
/// and hands its members the secret for whoever owns it next.
#[test]
fn only_the_lobbys_key_speaks_for_it() {
    let (owner, me) = (PeerId([5; 16]), PeerId([6; 16]));
    let member = |id| Member {
        id,
        attrs: Vec::new(),
    };
    let mut l = Lobby::new("eos.lobby");
    l.id = "x".into();
    l.owner = owner;
    l.members = vec![member(owner), member(me)];
    let l = signed(l, 2);
    let mut s = State::default();
    s.lobbies
        .insert(l.id.clone(), Held::new(l.clone(), Role::Joined));
    let attr = |v: &str| Attr {
        key: "map".into(),
        value: crate::lobby::Value::Str(v.into()),
        public: true,
    };

    let mut forged = l.clone();
    forged.attrs.push(attr("forged"));
    forged.claim = crate::lobby::Claim::make(&[7; 32], "x", owner, 9);
    s.handle(
        me,
        owner,
        Msg::State {
            lobby: forged,
            secret: [7; 32],
        },
        true,
    );
    let mut unsigned = l.clone();
    unsigned.attrs.push(attr("unsigned"));
    unsigned.claim = crate::lobby::Claim::default();
    s.handle(me, owner, state(&unsigned), true);
    let mut old = l.clone();
    old.attrs.push(attr("old"));
    s.handle(me, owner, state(&signed(old, 1)), true);
    assert_eq!(s.lobbies["x"].lobby, l, "nothing changed");
    assert_eq!(s.lobbies["x"].secret, None);

    let mut real = l.clone();
    real.attrs.push(attr("real"));
    s.handle(me, owner, state(&real), true);
    assert_eq!(s.lobbies["x"].lobby, real);
    assert_eq!(
        s.lobbies["x"].secret,
        Some(SECRET),
        "a member holds the secret"
    );
    // A secret that isn't the lobby's is never taken.
    let mut s2 = State::default();
    s2.lobbies
        .insert(l.id.clone(), Held::new(l.clone(), Role::Joined));
    s2.handle(
        me,
        owner,
        Msg::State {
            lobby: real.clone(),
            secret: [7; 32],
        },
        true,
    );
    assert_eq!(s2.lobbies["x"].secret, None);

    // Owning it next, we sign it a term on, so the others take our word.
    s.peer_lost(me, owner);
    let held = &s.lobbies["x"];
    assert_eq!(held.role, Role::Hosting);
    assert!(
        held.lobby.claim.holds("x", me)
            && held.lobby.claim.term == 3
            && held.lobby.claim.key == l.claim.key
    );
}

#[test]
fn lobby_secret_is_withheld_from_strangers_and_non_migrating_lobbies() {
    let (owner, friend, stranger) = (PeerId([1; 16]), PeerId([2; 16]), PeerId([3; 16]));
    let mut l = Lobby::new("eos.lobby");
    l.id = "pub".into();
    l.owner = owner;
    l.host_migration = true;
    // Trusted (LAN/room) members get the secret when migration is on; strangers do not.
    assert_eq!(secret_for_member(&l, friend, false, Some(SECRET)), SECRET);
    assert_eq!(secret_for_member(&l, stranger, true, Some(SECRET)), [0; 32]);
    // Explicitly handing ownership to a stranger (close_hosted / promote) transfers the secret to the new owner only.
    let mut handed = l.clone();
    handed.owner = stranger;
    assert_eq!(
        secret_for_member(&handed, stranger, true, Some(SECRET)),
        SECRET
    );
    assert_eq!(
        secret_for_member(&handed, PeerId([4; 16]), true, Some(SECRET)),
        [0; 32]
    );
    // With host migration off, non-owner members never receive the secret, while an
    // explicitly named owner still receives it so chained `promote()` can sign new terms.
    l.host_migration = false;
    assert_eq!(secret_for_member(&l, friend, false, Some(SECRET)), [0; 32]);
    assert_eq!(secret_for_member(&l, owner, false, Some(SECRET)), SECRET);
    assert_eq!(secret_for_member(&l, stranger, true, Some(SECRET)), [0; 32]);
    let mut handed_no_mig = l.clone();
    handed_no_mig.owner = stranger;
    assert_eq!(
        secret_for_member(&handed_no_mig, stranger, true, Some(SECRET)),
        SECRET
    );
    assert_eq!(
        secret_for_member(&handed_no_mig, friend, false, Some(SECRET)),
        [0; 32]
    );
}

/// Joining a lobby whose key we have (a search result): an answer under another key
/// is ignored, even a LAN player's, and the key's own is taken at once, even a public
/// player's. With no key in hand (a bare id) an answer must still be signed.
#[test]
fn a_join_is_answered_under_the_lobbys_key() {
    let (owner, me, faker) = (PeerId([5; 16]), PeerId([6; 16]), PeerId([8; 16]));
    let mut l = Lobby::new("eos.lobby");
    l.id = "x".into();
    l.owner = owner;
    let l = signed(l, 1);
    let mut s = State::default();
    s.lobbies
        .insert(l.id.clone(), Held::new(l.clone(), Role::Joining));
    s.joins.insert("x".into(), Instant::now() + JOIN_TIMEOUT);
    let fake = crate::lobby::Claim::make(&[7; 32], "x", owner, 5);
    s.handle(
        me,
        owner,
        Msg::JoinReply {
            lobby: "x".into(),
            result: JoinResult::Ok,
            claim: fake,
        },
        true,
    );
    assert_eq!(s.lobbies["x"].role, Role::Joining, "another key's answer");
    s.handle(
        me,
        owner,
        Msg::JoinReply {
            lobby: "x".into(),
            result: JoinResult::Ok,
            claim: l.claim,
        },
        true,
    );
    assert_eq!(
        s.lobbies["x"].role,
        Role::Joined,
        "taken at once, though no peer vouches for it"
    );
    assert!(s.by_id.is_empty());

    // By id: an unsigned answer is nobody's; a signed one waits for the others asked
    // (or JOIN_CLAIM_WAIT); everyone saying it isn't theirs ends it.
    let mut s = State::default();
    let mut placeholder = Lobby::new("eos.lobby");
    placeholder.id = "y".into();
    s.lobbies
        .insert("y".into(), Held::new(placeholder, Role::Joining));
    s.joins.insert("y".into(), Instant::now() + JOIN_TIMEOUT);
    s.by_id.insert(
        "y".into(),
        ById {
            asked: [faker, owner].into_iter().collect(),
            ..ById::default()
        },
    );
    s.handle(
        me,
        faker,
        Msg::JoinReply {
            lobby: "y".into(),
            result: JoinResult::Ok,
            claim: crate::lobby::Claim::default(),
        },
        true,
    );
    assert!(
        s.by_id["y"].answers.is_empty()
            && s.by_id["y"].until.is_none()
            && s.lobbies["y"].role == Role::Joining
    );
    let theirs = crate::lobby::Claim::make(&[7; 32], "y", faker, 1);
    s.handle(
        me,
        faker,
        Msg::JoinReply {
            lobby: "y".into(),
            result: JoinResult::Ok,
            claim: theirs,
        },
        true,
    );
    assert!(
        s.by_id["y"].answers.len() == 1
            && s.by_id["y"].until.is_some()
            && s.lobbies["y"].role == Role::Joining
    );
    s.handle(
        me,
        owner,
        Msg::JoinReply {
            lobby: "y".into(),
            result: JoinResult::NotFound,
            claim: crate::lobby::Claim::default(),
        },
        true,
    );
    // All have answered: settled. The faker isn't among our peers (this test has
    // none), so its answer doesn't count, and nobody's lobby it is.
    assert!(s.by_id.is_empty() && !s.lobbies.contains_key("y"));
    assert_eq!(
        s.events.back(),
        Some(&Event::JoinDone {
            lobby: "y".into(),
            result: JoinResult::NotFound
        })
    );
}

/// A join by id: friends' answers count over strangers', and all that count must be
/// under one key, the latest term's owner taken.
#[test]
fn a_join_by_id_takes_one_key_or_none() {
    let (o, f, x) = (PeerId([1; 16]), PeerId([2; 16]), PeerId([3; 16]));
    let real = |owner: PeerId, term: u64| crate::lobby::Claim::make(&[7; 32], "y", owner, term);
    let fake = crate::lobby::Claim::make(&[9; 32], "y", f, 1);
    let ok = JoinResult::Ok;
    assert_eq!(settle(&[]), Settled::Nobody);
    assert_eq!(settle(&[(o, ok, real(o, 1), false)]), Settled::Take(0));
    assert_eq!(
        settle(&[(f, ok, fake, false), (o, ok, real(o, 1), false)]),
        Settled::Disputed,
        "a LAN player answering for it"
    );
    assert_eq!(
        settle(&[
            (x, ok, fake, true),
            (o, JoinResult::Full, real(o, 1), false)
        ]),
        Settled::Take(1),
        "a friend's over a stranger's"
    );
    assert_eq!(
        settle(&[(x, ok, fake, true), (f, ok, real(f, 1), true)]),
        Settled::Disputed,
        "two strangers"
    );
    assert_eq!(
        settle(&[(x, ok, fake, true)]),
        Settled::Take(0),
        "a stranger's own lobby"
    );
    assert_eq!(
        settle(&[(o, ok, real(o, 2), false), (f, ok, real(f, 3), false)]),
        Settled::Take(1),
        "handed on as we asked"
    );
}

/// Search results only count with their owner's signed claim.
#[test]
fn unsigned_search_results_are_dropped() {
    let (owner, me) = (PeerId([5; 16]), PeerId([6; 16]));
    let mut s = State::default();
    s.searches.insert(
        1,
        Search {
            query: Query::new("eos.lobby"),
            results: Vec::new(),
            awaiting: [owner].into_iter().collect(),
            deadline: Instant::now() + Duration::from_secs(5),
        },
    );
    let mut good = Lobby::new("eos.lobby");
    good.id = "a".into();
    good.owner = owner;
    let mut bad = good.clone();
    bad.id = "b".into();
    let good = signed(good, 1);
    bad.claim = good.claim;
    s.handle(
        me,
        owner,
        Msg::SearchReply {
            search: 1,
            lobbies: vec![good.clone(), bad],
        },
        true,
    );
    let Some(Event::SearchDone { results, .. }) = s.events.pop_front() else {
        panic!("{:?}", s.events)
    };
    assert_eq!(results, vec![good]);
}

#[test]
fn application_signatures_name_their_player() {
    let (k, other) = (IdentityKey::generate(), IdentityKey::generate());
    let (me, sig) = (PeerId::of_key(&k.public()), k.sign_bytes("app", b"hello"));
    assert!(Lan::verify_bytes(me, &k.public(), "app", b"hello", &sig));
    assert!(
        !Lan::verify_bytes(
            PeerId::of_key(&other.public()),
            &k.public(),
            "app",
            b"hello",
            &sig
        ),
        "another player's id"
    );
    assert!(!Lan::verify_bytes(me, &k.public(), "app", b"hello!", &sig));
    assert!(!Lan::verify_bytes(me, &k.public(), "other", b"hello", &sig));
}

#[test]
fn voice_channels_are_told_apart_by_name() {
    assert_eq!(ChannelKind::of("rtc:party:1"), ChannelKind::Voice);
    assert_eq!(
        ChannelKind::of(&ChannelKind::voice_socket("room")),
        ChannelKind::Voice
    );
    assert_eq!(ChannelKind::of("steam:1"), ChannelKind::Data);
    assert!(voice_socket("rtc:x") && !voice_socket("party:x"));
}

#[test]
fn companion_server_lobby_invite_accepted_only_when_companion_presence_attests_host_and_lobby() {
    let mut s = State::default();
    let me = PeerId::random();
    let host = PeerId::random();
    let companion = PeerId::random();
    let stranger = PeerId::random();

    s.presence.insert(
        companion,
        vec![
            ("peerparty:server".into(), "1".into()),
            ("peerparty:host".into(), host.hex()),
            ("peerparty:steamlobby".into(), "109775242984789731".into()),
        ],
    );

    let mut lobby = Lobby::new("steam.lobby");
    lobby.id = "steam:109775242984789731".into();
    lobby.owner = companion;
    lobby.join_by_id = true;

    // Invite from the attested host is accepted.
    s.handle(
        me,
        host,
        Msg::Invite {
            connect: String::new(),
            lobby: Some(lobby.clone()),
        },
        true,
    );
    let Some(Event::Invite { lobby: got, .. }) = s.events.pop_front() else {
        panic!("expected invite event")
    };
    assert_eq!(
        got.as_ref().map(|l| l.id.as_str()),
        Some("steam:109775242984789731")
    );

    // Invite from a different peer is stripped.
    s.handle(
        me,
        stranger,
        Msg::Invite {
            connect: String::new(),
            lobby: Some(lobby.clone()),
        },
        true,
    );
    let Some(Event::Invite { lobby: got, .. }) = s.events.pop_front() else {
        panic!("expected invite event")
    };
    assert!(got.is_none());

    // Invite for a lobby id the companion didn't advertise is stripped.
    let mut other = lobby.clone();
    other.id = "steam:109775240000000001".into();
    s.handle(
        me,
        host,
        Msg::Invite {
            connect: String::new(),
            lobby: Some(other),
        },
        true,
    );
    let Some(Event::Invite { lobby: got, .. }) = s.events.pop_front() else {
        panic!("expected invite event")
    };
    assert!(got.is_none());

    // Invite with a non-steam namespace or an unverified non-empty claim is stripped.
    let mut wrong_ns = lobby.clone();
    wrong_ns.namespace = "eos.lobby".into();
    s.handle(
        me,
        host,
        Msg::Invite {
            connect: String::new(),
            lobby: Some(wrong_ns),
        },
        true,
    );
    let Some(Event::Invite { lobby: got, .. }) = s.events.pop_front() else {
        panic!("expected invite event")
    };
    assert!(got.is_none());

    let mut bogus_claim = lobby.clone();
    bogus_claim.claim.key = [7; 32];
    s.handle(
        me,
        host,
        Msg::Invite {
            connect: String::new(),
            lobby: Some(bogus_claim),
        },
        true,
    );
    let Some(Event::Invite { lobby: got, .. }) = s.events.pop_front() else {
        panic!("expected invite event")
    };
    assert!(got.is_none());
}

#[test]
fn auth_ticket_proof_found_in_suffix_and_padded_buffers() {
    let key = IdentityKey::generate();
    let me = PeerId::of_key(&key.public());
    let other = PeerId::random();
    let nonce: [u8; 16] = [0x42; 16];
    let sig = key.sign_ticket("", &nonce);
    let mut proof = Vec::with_capacity(TICKET_LEN);
    proof.extend_from_slice(TICKET_MAGIC);
    proof.extend_from_slice(&key.public());
    proof.extend_from_slice(&nonce);
    proof.extend_from_slice(&sig);

    // Exact suffix fast path.
    let mut exact = vec![0xAA; 256];
    exact.extend_from_slice(&proof);
    assert_eq!(check_auth_ticket_bytes(&exact, me), Some(true));
    assert_eq!(check_auth_ticket_bytes(&exact, other), Some(false));

    // Zero-padded fixed-size buffer (e.g. 1024-byte auth ticket buffer).
    let mut padded = exact.clone();
    padded.resize(1024, 0);
    assert_eq!(check_auth_ticket_bytes(&padded, me), Some(true));
    assert_eq!(check_auth_ticket_bytes(&padded, other), Some(false));

    // Trailing padding on a ticket larger than the 4096-byte scan window.
    let mut large_padded = vec![0xAA; 4500];
    large_padded.extend_from_slice(&proof);
    large_padded.resize(5000, 0);
    assert_eq!(check_auth_ticket_bytes(&large_padded, me), Some(true));
    assert_eq!(check_auth_ticket_bytes(&large_padded, other), Some(false));

    // Random or repeated magic bytes without a valid signature are ignored.
    let mut fake = vec![0u8; 256];
    for chunk in fake[..128].as_chunks_mut::<4>().0 {
        chunk.copy_from_slice(TICKET_MAGIC);
    }
    assert_eq!(check_auth_ticket_bytes(&fake, me), None);
}

#[test]
fn greet_joins_only_send_targeted_secrets_to_the_lobby_owner() {
    let owner = PeerId([1; 16]);
    let other = PeerId([2; 16]);
    let mut s = State::default();
    let deadline = Instant::now() + JOIN_TIMEOUT;

    let mut targeted = Lobby::new("eos.lobby");
    targeted.id = "private-lobby".into();
    targeted.owner = owner;
    s.lobbies
        .insert(targeted.id.clone(), Held::new(targeted, Role::Joining));
    s.joins.insert("private-lobby".into(), deadline);
    s.remember_secret("private-lobby", "top-secret");

    let mut by_id = Lobby::new("eos.lobby");
    by_id.id = "lookup-lobby".into();
    s.lobbies
        .insert(by_id.id.clone(), Held::new(by_id, Role::Joining));
    s.joins.insert("lookup-lobby".into(), deadline);
    s.remember_secret("lookup-lobby", "id-secret");

    let for_other = s.pending_joins_for(other);
    assert_eq!(
        for_other,
        vec![Msg::Join {
            lobby: "lookup-lobby".into(),
            secret: "id-secret".into()
        }],
        "targeted join secret must not be sent to unrelated peers"
    );

    let for_owner = s.pending_joins_for(owner);
    assert_eq!(for_owner.len(), 2);
    assert!(for_owner.contains(&Msg::Join {
        lobby: "private-lobby".into(),
        secret: "top-secret".into()
    }));
    assert!(for_owner.contains(&Msg::Join {
        lobby: "lookup-lobby".into(),
        secret: "id-secret".into()
    }));
}

#[test]
fn duplicate_stranger_join_cleans_up_waiting_secret() {
    let me = PeerId([1; 16]);
    let stranger = PeerId([2; 16]);
    let mut s = State::default();
    let mut lobby = Lobby::new("eos.lobby");
    lobby.id = "priv".into();
    lobby.owner = me;
    lobby.permission = crate::lobby::Permission::InviteOnly;
    s.lobbies
        .insert(lobby.id.clone(), Held::new(lobby, Role::Hosting));

    s.handle(
        me,
        stranger,
        Msg::Join {
            lobby: "priv".into(),
            secret: "s1".into(),
        },
        true,
    );
    assert_eq!(s.waiting.len(), 1);
    assert_eq!(
        s.waiting_secrets
            .get(&(stranger, "priv".into()))
            .map(String::as_str),
        Some("s1")
    );

    // Second join before JOIN_WAIT expires removes both the waiting entry and its secret.
    s.handle(
        me,
        stranger,
        Msg::Join {
            lobby: "priv".into(),
            secret: "s2".into(),
        },
        true,
    );
    assert!(s.waiting.is_empty());
    assert!(!s.waiting_secrets.contains_key(&(stranger, "priv".into())));
}

#[test]
fn live_session_ignores_duplicate_initial_greeting_but_reconnects_on_restart_or_resume() {
    // First Session recorded when unknown.
    assert!(should_keep_live_session(0, 42, 0));
    // Duplicate initial greeting from the same session (concurrent dial / path upgrade).
    assert!(should_keep_live_session(42, 42, 0));
    // Peer restarted with a new session id: must reconnect.
    assert!(!should_keep_live_session(42, 99, 0));
    // Peer lost our connection without us noticing and sent a resume Session (`yours != 0`): must reconnect.
    assert!(!should_keep_live_session(42, 42, 7));
    assert!(!should_keep_live_session(42, 99, 7));
}

#[test]
fn timed_out_join_clears_join_secret() {
    let port = crate::test_ports::claim(1);
    let lan = Lan::start(Options {
        game: "test-join-timeout".into(),
        identity: Identity::ephemeral("joiner"),
        discovery_port: port,
        extra_targets: Vec::new(),
        log: |_| {},
        internet: None,
        public: None,
        lan_discovery: false,
        public_voice: None,
    })
    .expect("start");
    {
        let mut s = lan.inner.state.lock();
        s.joins.insert(
            "expired-lobby".into(),
            Instant::now() - Duration::from_secs(1),
        );
        s.remember_secret("expired-lobby", "top-secret-pass");
        assert!(s.join_secrets.contains_key("expired-lobby"));
    }
    lan.tick_locked();
    let s = lan.inner.state.lock();
    assert!(!s.joins.contains_key("expired-lobby"));
    assert!(!s.join_secrets.contains_key("expired-lobby"));
    assert!(s.events.iter().any(|e| matches!(
        e,
        Event::JoinDone {
            lobby,
            result: JoinResult::TimedOut
        } if lobby == "expired-lobby"
    )));
}

#[test]
fn removed_while_joining_emits_join_done_instead_of_member_status() {
    let me = PeerId([1; 16]);
    let owner = PeerId([2; 16]);
    for (status, expected) in [
        (MemberStatus::Closed, JoinResult::NotFound),
        (MemberStatus::Kicked, JoinResult::NotAllowed),
    ] {
        let mut l = Lobby::new("pf.lobby");
        l.id = "j".into();
        l.owner = owner;
        let mut s = State::default();
        s.lobbies
            .insert(l.id.clone(), Held::new(l.clone(), Role::Joining));
        s.joins
            .insert(l.id.clone(), Instant::now() + Duration::from_secs(5));
        s.removed(me, owner, l.id.clone(), status);
        assert!(!s.lobbies.contains_key(&l.id));
        assert!(!s.joins.contains_key(&l.id));
        assert_eq!(s.events.len(), 1);
        assert!(matches!(
            s.events.pop_front(),
            Some(Event::JoinDone { lobby, result }) if lobby == "j" && result == expected
        ));
    }
}
