use super::*;
use crate::invite::types::{CODE_PREFIX, JOIN_REQUEST};

/// With auto-accept off an invite waits; accepting it makes the next delivery
/// "accepted only"; declining drops it; a join we asked for is accepted at once.
#[test]
fn invites_wait_for_the_player() {
    let from = PeerId([7; 16]);
    let ev = Event::Invite {
        from,
        connect: "+connect_lobby 1".into(),
        lobby: None,
    };
    crate::config::settings::set("auto_accept", "ask");
    assert_eq!(decision(from, "+connect_lobby 1", None), Decision::Ask);
    arrived(&ev);
    let p = pending();
    let mine: Vec<&Pending> = p.iter().filter(|x| x.from == from).collect();
    assert_eq!(mine.len(), 1);
    assert_eq!(mine[0].kind(), "invited you");
    // The same invite again replaces it rather than piling up.
    arrived(&ev);
    assert_eq!(pending().iter().filter(|x| x.from == from).count(), 1);
    let id = pending().iter().find(|x| x.from == from).unwrap().id;
    assert!(accept(id));
    assert!(pending().iter().all(|x| x.from != from));
    assert_eq!(decision(from, "+connect_lobby 1", None), Decision::Forced);
    // A second front end handed the same delivery hears the same.
    assert_eq!(decision(from, "+connect_lobby 1", None), Decision::Forced);
    // Used up a moment later: the next delivery is an ordinary one again.
    for entry in crate::sys::lock(&STATE.forced)
        .iter_mut()
        .filter(|e| e.key.0 == from)
    {
        entry.told = Instant::now().checked_sub(FORCED_FOR);
    }
    assert_eq!(decision(from, "+connect_lobby 1", None), Decision::Ask);
    // Unconsumed accepted invites also expire rather than force-accepting stale future ones.
    if let Some(old) = Instant::now().checked_sub(FORCED_PENDING_FOR) {
        crate::sys::lock(&STATE.forced).push(ForcedEntry {
            key: key(from, "+connect_lobby 1", None),
            pushed: old,
            told: None,
        });
        assert_eq!(decision(from, "+connect_lobby 1", None), Decision::Ask);
    }
    arrived(&ev);
    let id = pending().iter().find(|x| x.from == from).unwrap().id;
    assert!(decline(id));
    assert!(!decline(id));
    // Auto-accept on: nothing waits.
    crate::config::settings::set("auto_accept", "auto");
    arrived(&ev);
    assert!(pending().iter().all(|x| x.from != from));
    assert_eq!(decision(from, "+connect_lobby 1", None), Decision::Auto);
    crate::config::settings::set("auto_accept", "ask");
    // Asked to be invited: that player's invite is accepted without asking.
    let host = PeerId([9; 16]);
    crate::sys::lock(&STATE.joining).push((host, Instant::now()));
    let from_host = Event::Invite {
        from: host,
        connect: "x".into(),
        lobby: None,
    };
    arrived(&from_host);
    assert!(pending().iter().all(|x| x.from != host));
    assert_eq!(decision(host, "x", None), Decision::Forced);
}

/// With the overlay off nothing can answer a waiting invite, so a LAN or room
/// player's goes through; a stranger's never does without the player.
#[test]
fn without_the_overlay_friends_invites_go_through() {
    use peerparty_core::Trust;
    for trust in [None, Some(Trust::Lan), Some(Trust::Room)] {
        assert!(auto_rule(false, false, trust), "{trust:?}, overlay off");
        assert!(
            !auto_rule(false, true, trust),
            "{trust:?}, overlay on, asking"
        );
        assert!(auto_rule(true, true, trust), "{trust:?}, auto-accept on");
    }
    for (auto, overlay) in [(false, false), (false, true), (true, false), (true, true)] {
        assert!(
            !auto_rule(auto, overlay, Some(Trust::Public)),
            "public, {auto} {overlay}"
        );
    }
}

#[test]
fn waiting_invites_are_bounded() {
    let inv = |from: u8, n: u64| Pending {
        id: n,
        from: PeerId([from; 16]),
        connect: format!("c{n}"),
        lobby: None,
        at: Instant::now(),
    };
    let mut p = std::collections::VecDeque::new();
    for n in 0..10 {
        push_pending(&mut p, inv(1, n));
    }
    // One player's newest few are kept.
    assert_eq!(p.iter().map(|x| x.id).collect::<Vec<_>>(), [7, 8, 9]);
    // Many players: the oldest of all make room.
    for from in 2..100u8 {
        push_pending(&mut p, inv(from, 1000 + u64::from(from)));
    }
    assert_eq!(p.len(), PENDING_MAX);
    assert_eq!(p.back().map(|x| x.id), Some(1099));
    assert!(
        p.iter().all(|x| x.from != PeerId([1; 16])),
        "the oldest went first"
    );
}

/// The game's own invite names its lobby: kept with the id as a placeholder, and
/// filled with whichever lobby the game is in later.
#[test]
fn a_games_own_invite_is_learned_with_its_lobby_id_as_a_placeholder() {
    let own = "gameId:ioKDkLB2F3qPEMW3GfcPqy|isPasswordRequired:False|isPrivate:False|isCrossPlatform:False|maxPlayers:4|currentPlayers:1";
    let t = template_of(own, "ioKDkLB2F3qPEMW3GfcPqy").unwrap();
    assert_eq!(
        t,
        "gameId:{peerparty:lobby}|isPasswordRequired:False|isPrivate:False|isCrossPlatform:False|maxPlayers:4|currentPlayers:1"
    );
    assert_eq!(
        fill(&t, "Zz9NewLobby"),
        own.replace("ioKDkLB2F3qPEMW3GfcPqy", "Zz9NewLobby")
    );
    // Nothing to learn from an invite that doesn't name the lobby, from PeerParty's
    // own kinds, or from an id too short to be one.
    assert_eq!(
        template_of("+connect 10.0.0.2", "ioKDkLB2F3qPEMW3GfcPqy"),
        None
    );
    assert_eq!(template_of(JOIN_REQUEST, "join"), None);
    assert_eq!(template_of(&format!("{CODE_PREFIX}ABCD"), "ABCD"), None);
    assert_eq!(template_of("gameId:1|x", "1"), None);
}

#[test]
fn says_why_there_is_nothing_to_invite_to() {
    use crate::net::Front;
    let names = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    // PlayFab Party only, whose invites PeerParty can't carry.
    let party = why_not_for(&[Front::Party], &[], &[], None, false);
    assert_eq!(party, InviteBlock::Unsupported(names(&["PlayFab Party"])));
    assert!(party.english().contains("PlayFab Party"), "{party:?}");
    // A game with a lobby service just hasn't hosted yet, nor has one that hasn't
    // started any online service.
    assert_eq!(
        why_not_for(&[Front::Party, Front::Eos], &[], &[], None, false),
        InviteBlock::HostFirst
    );
    assert_eq!(
        why_not_for(&[], &[], &[], None, false),
        InviteBlock::HostFirst
    );
    assert_eq!(
        InviteBlock::HostFirst.english(),
        "Host or join a game first"
    );
    // In a lobby (a Unity lobby, say) PeerParty can't hand over until the game has
    // shown it an invite of its own.
    assert_eq!(
        why_not_for(&[Front::Steam, Front::Ugs], &[], &[], None, true),
        InviteBlock::LearnFirst
    );
    // Rooms on Photon's own cloud (a Steam game whose multiplayer is Photon's):
    // no room the player makes is one PeerParty can invite to.
    let photon = why_not_for(&[Front::Steam], &["Photon"], &[], None, false);
    assert_eq!(photon, InviteBlock::Official(names(&["Photon"])));
    let said = photon.english();
    assert!(
        said.contains("Photon's own servers") && said.contains("room codes"),
        "{said}"
    );
    // A room on PeerParty's own Photon servers: the game has hosted, and its players
    // join from its own menu (Photon has no invites), not "host first".
    let room = why_not_for(&[Front::Steam], &[], &[], Some("EUCSH".into()), false);
    assert_eq!(room, InviteBlock::PhotonRoom("EUCSH".into()));
    assert!(room.english().ends_with("(room EUCSH)"));
}

/// A Steam game whose Steam layer the player turned off makes its lobbies where
/// PeerParty never sees them: it's told the layer is off, not to host first.
#[test]
fn a_turned_off_service_is_named() {
    use crate::net::Front;
    let names = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    assert_eq!(
        why_not_for(&[], &[], &["steam"], None, false),
        InviteBlock::LayersOff(names(&["steam"]))
    );
    assert_eq!(
        why_not_for(&[Front::Party], &[], &["eos", "galaxy"], None, false),
        InviteBlock::LayersOff(names(&["eos", "galaxy"]))
    );
    // RallyHere's sessions are LAN lobbies too.
    assert_eq!(
        why_not_for(&[Front::RallyHere], &[], &["rallyhere"], None, false),
        InviteBlock::LayersOff(names(&["rallyhere"]))
    );
    // Voice off doesn't stop invites.
    assert_eq!(
        why_not_for(&[], &[], &["vivox"], None, false),
        InviteBlock::HostFirst
    );
    // Another service PeerParty answers carries the invite: hosting there is what's missing.
    assert_eq!(
        why_not_for(&[Front::Eos], &[], &["steam"], None, false),
        InviteBlock::HostFirst
    );
}

/// A game in a real SDK lobby (Steam, EOS, PlayFab, Galaxy) sends that lobby invite
/// rather than a Photon room code, even when it also has a Photon room open.
#[test]
fn real_lobby_beats_photon_room_code() {
    assert_eq!(pick_connect(None, true, Some("ABCD".into())), "");
    assert_eq!(
        pick_connect(Some("+connect 1".into()), true, Some("ABCD".into())),
        "+connect 1"
    );
    assert_eq!(
        pick_connect(None, false, Some("ABCD".into())),
        format!("{CODE_PREFIX}ABCD")
    );
    assert_eq!(pick_connect(None, false, None), "");
}

/// A received room code stays in the overlay after being typed (so the player can
/// retry if it missed the input box) until overwritten by a new code or dismissed.
#[test]
fn room_code_stays_until_overwritten_or_dismissed() {
    let a = PeerId([31; 16]);
    let b = PeerId([32; 16]);
    code_arrived(a, "FIRST1");
    let first_id = pending()
        .iter()
        .find(|x| x.code() == Some("FIRST1"))
        .expect("first code")
        .id;
    // Accepting a room code returns it for typing without removing it from PENDING.
    match accept_pending(first_id) {
        Some(Accepted::Code { from, code }) => {
            assert_eq!(from, a);
            assert_eq!(code, "FIRST1");
        }
        _ => panic!("expected room code"),
    }
    assert!(
        pending()
            .iter()
            .any(|x| x.id == first_id && x.code() == Some("FIRST1"))
    );
    // Can be accepted again.
    assert!(
        matches!(accept_pending(first_id), Some(Accepted::Code { code, .. }) if code == "FIRST1")
    );
    // A new room code overwrites the old one.
    code_arrived(b, "NEXT2");
    assert!(pending().iter().all(|x| x.code() != Some("FIRST1")));
    let next_id = pending()
        .iter()
        .find(|x| x.code() == Some("NEXT2"))
        .expect("next code")
        .id;
    // Dismissing still removes it.
    assert!(decline(next_id));
    assert!(pending().iter().all(|x| x.code() != Some("NEXT2")));
}
