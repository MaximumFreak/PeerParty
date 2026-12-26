use super::*;

/// Held by the tests that log a player in or open a match: they share this copy's one list.
pub(in super::super) static ALONE: Mutex<()> = Mutex::new("ubisoft.matches.tests", ());

const URL: &str = "prudp:/address=192.168.1.20;port=3074;sid=15;type=2";

/// `answer`, for a request of these numbers after the method.
fn ask(protocol: u16, method: u32, params: &[u32]) -> Option<Vec<u32>> {
    let params: Vec<u8> = params.iter().flat_map(|n| n.to_le_bytes()).collect();
    let bytes = rmc::encode_rmc_request(protocol, 1, method, &params);
    let out = answer(&rmc::parse_rmc_request(&bytes).expect("a request"))?;
    let (words, _) = out.as_chunks::<4>();
    Some(words.iter().map(|w| u32::from_le_bytes(*w)).collect())
}

#[test]
fn a_match_is_opened_changed_and_closed() {
    let _alone = ALONE.lock();
    let mut urls = DdlWriter::new();
    urls.write_u32(1);
    urls.write_string(URL);
    let request = rmc::encode_rmc_request(PROTO_MATCHES, 1, 21, &urls.into_bytes());
    let request = rmc::parse_rmc_request(&request).expect("a request");
    assert_eq!(answer(&request), Some(Vec::new()), "nothing to say");

    let key = ask(PROTO_MATCHES, 1, &[7, 2, 100, 5, 101, 6]).expect("a key");
    let [7, id] = key[..] else {
        panic!("{key:?}");
    };
    assert_eq!(ask(PROTO_MATCHES, 2, &[7, id, 1, 101, 9]), Some(vec![]));
    assert_eq!(
        ask(PROTO_MATCHES, 8, &[7, id, 1, 1234, 1, 5678]),
        Some(vec![])
    );
    assert_eq!(ask(PROTO_MATCHES, 10, &[7, id]), Some(vec![2]));
    assert_eq!(ask(PROTO_MATCHES, 9, &[7, id, 1, 1234]), Some(vec![]));
    let repeated = ask(PROTO_MATCHES, 25, &[2, 7, id, 7, id]).expect("sessions");
    assert_eq!(repeated[0], 1, "repeated id is returned once");
    let kept = by_id(id).expect("the match");
    assert_eq!(kept.urls, [URL]);
    assert_eq!(kept.properties, BTreeMap::from([(100, 5), (101, 9)]));
    assert_eq!(kept.players, [5678]);

    // Never found by the copy that opened it.
    assert_eq!(ask(PROTO_MATCHES, 7, &[7, 1, 0]), Some(vec![0]));
    assert_eq!(ask(PROTO_MATCHES_EX, 1, &[7, 1, 0]), Some(vec![0]));

    let moved = ask(PROTO_MATCHES, 4, &[7, id]).expect("a new key")[1];
    assert!(by_id(id).is_none() && by_id(moved).is_some());

    // Given up, then split: a game does both to its party before it joins a match.
    assert_eq!(ask(PROTO_MATCHES, 23, &[7, moved]), Some(vec![]));
    assert!(by_id(moved).is_none(), "not found meanwhile");
    assert_eq!(ask(PROTO_MATCHES, 28, &[7, id]), None, "another one");
    let old = moved;
    let moved = ask(PROTO_MATCHES, 28, &[7, old]).expect("a new key")[1];
    let kept = by_id(moved).expect("the match");
    assert_eq!(kept.properties, BTreeMap::from([(100, 5), (101, 9)]));
    assert_eq!(ask(PROTO_MATCHES, 28, &[7, old]), None, "once");
    assert_eq!(ask(PROTO_MATCHES, 3, &[7, moved]), Some(vec![]));
    assert_eq!(ask(PROTO_MATCHES, 22, &[7, moved]), None, "gone");
    assert_eq!(ask(PROTO_MATCHES, 1, &[7]), None, "cut short");
}

/// The oldest goes first, whatever its number.
#[test]
fn a_copy_keeps_its_last_matches() {
    let _alone = ALONE.lock();
    forget_mine();
    let opened: Vec<u32> = (0..=MAX_MINE as u32)
        .map(|kind| open(kind, BTreeMap::new()))
        .collect();
    let kept: Vec<u32> = MINE.lock().matches.iter().map(|m| m.id).collect();
    assert_eq!(kept, opened[1..]);
    forget_mine();
    assert!(MINE.lock().matches.is_empty());
}

/// Every address goes, however it is written, and one that cannot be found is not shared.
#[test]
fn no_address_is_left_in_a_shared_url() {
    let ip = Ipv4Addr::new(10, 0, 0, 5);
    let twice = "prudp:/Address=1.2.3.4;port=1;address=5.6.7.8";
    assert_eq!(
        at(twice, ip).as_deref(),
        Some("prudp:/Address=10.0.0.5;port=1;address=10.0.0.5")
    );
    for none in ["", "1.2.3.4:3074", "prudp:/1.2.3.4;port=1"] {
        assert_eq!(at(none, ip), None, "{none}");
    }
}

#[test]
fn a_shared_match_hides_its_address_and_gets_the_readers() {
    let m = Match {
        kind: 7,
        id: 42,
        host: 1234,
        urls: vec![URL.into(), URL.replace("192.168.1.20", "203.0.113.9")],
        properties: BTreeMap::from([(100, 5)]),
        players: vec![1234, 5678],
    };
    let text = m.encode();
    assert!(
        !text.contains("192.168") && !text.contains("203.0"),
        "{text}"
    );
    let read = Match::decode(42, 1234, Ipv4Addr::new(10, 0, 0, 5), &text).expect("the match");
    let urls = vec![URL.replace("192.168.1.20", "10.0.0.5")];
    assert_eq!(read, Match { urls, ..m });
    let none = Match::default().encode();
    let ip = Ipv4Addr::LOCALHOST;
    assert_eq!(Match::decode(0, 0, ip, &none), Some(Match::default()));
    for bad in ["", "7", "x   ", "7  100 ", "7   x"] {
        assert_eq!(Match::decode(42, 1234, ip, bad), None, "{bad:?}");
    }
}

/// A party beside the matches is not one of them.
#[test]
fn a_search_leaves_out_what_has_nothing_it_asks_about() {
    let of = |properties: &[(u32, u32)]| Match {
        properties: properties.iter().copied().collect(),
        ..Match::default()
    };
    let (party, game) = (of(&[(3, 0), (113, 1)]), of(&[(3, 4), (109, 0), (110, 2)]));
    let asked = BTreeMap::from([(109, 0), (110, 3)]);
    assert!(game.has_any(&asked) && !party.has_any(&asked));
    assert!(party.has_any(&BTreeMap::new()), "no condition");
}

/// A player in a party and in its match gives two, each ending in the players asked for: read
/// without them, the second one is garbage and the game's network thread crashes.
#[test]
fn each_match_of_a_player_ends_in_the_players_asked_for() {
    let of = |id, players: &[u32]| Match {
        kind: 1,
        id,
        host: 1234,
        players: players.to_vec(),
        ..Match::default()
    };
    let all = [of(41, &[1234]), of(42, &[5678]), of(43, &[5678, 1234])];
    let mut w = DdlWriter::new();
    write_with_players(&mut w, &all, &[1234, 99]);
    let out = w.into_bytes();
    let words: Vec<u32> = out
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| u32::from_le_bytes(*b))
        .collect();
    let one = |id| [1, id, 1234, 0, 0, 1, 1234];
    assert_eq!(words, [&[2][..], &one(41), &one(43)].concat());
}
