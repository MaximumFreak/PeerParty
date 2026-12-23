//! The sign-in and the lobby against what a game's own code sent.

use super::bits::{Reader, Value, Writer};
use super::*;

/// The game's request for a ticket, under PeerParty's certificate, and the key in it.
fn request() -> Vec<u8> {
    let text = include_str!("tests_ticket_request.hex");
    unhex(&text.lines().collect::<String>())
}
const GAME_KEY: &str = "82b70eee7f1a5039bef07ec2347f066ed08f5dc7512447e3";
/// Its request to open a match, as it stands before encryption (from the service's number).
const CREATE: &str = concat!(
    "0547c000982803000000183580e27104183580e271040000000000402a4060e07144602204000080a4a4a4a4",
    "a4a4a4a48920000000969696969696969696969696969696964e000000c01100000038000000002700000000",
    "000000000000"
);

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

fn key(s: &str) -> [u8; 24] {
    unhex(s).try_into().unwrap()
}

/// What the game's own functions gave.
#[test]
fn the_iv_is_the_games() {
    for (seed, iv) in [
        (0, "605d1b8c132bf5d1"),
        (1, "cd305316b8f4a516"),
        (0x1234_5678, "544fe1555cdfeaaf"),
    ] {
        assert_eq!(hex(&crypto::iv(seed)), iv);
    }
    let (k, plain) = (key(GAME_KEY), [7; 24]);
    let sealed = crypto::encrypt(&k, 5, &plain);
    assert_ne!(sealed, plain);
    assert_eq!(crypto::decrypt(&k, 5, &sealed), plain);
}

#[test]
fn the_game_gets_a_ticket_under_the_key_it_made() {
    let (kind, body) = auth::answer(3, &[0]).unwrap();
    let mut r = Reader::new(&body).unwrap();
    assert_eq!((kind, r.u32()), (4, Some(700)));
    let len = r.u32().unwrap() as usize;
    let cert = r.raw(len).unwrap();
    // The body its signature is over follows two DER headers of 4 bytes.
    assert!(is_our_certificate(&cert[8..8 + 576]));
    assert!(!is_our_certificate(&cert));
    assert!(!is_our_certificate(&[]));

    let (kind, body) = auth::answer(5, &[0]).unwrap();
    let mut r = Reader::new(&body).unwrap();
    assert_eq!((kind, r.u32()), (6, Some(700)));
    assert!(r.u32().unwrap() < 31, "the most the game takes");

    let (kind, body) = auth::answer(7, &request()).unwrap();
    let mut r = Reader::new(&body).unwrap();
    assert_eq!((kind, r.u32()), (8, Some(700)));
    let seed = r.u32().unwrap();
    let ticket = crypto::decrypt(&key(GAME_KEY), seed, &r.raw(128).unwrap());
    assert_eq!(ticket[..4], 0xEFBD_ADDEu32.to_le_bytes());
    assert_eq!(ticket[5..9], TITLE.to_le_bytes());
    let session_key = auth::session_key(&r.raw(128).unwrap()).unwrap();
    assert_eq!(ticket[97..121], session_key, "the same key on both sides");
}

#[test]
fn a_request_that_is_not_the_games_gets_no_ticket() {
    assert!(auth::answer(7, &[]).is_none());
    assert!(auth::answer(7, &request()[..200]).is_none());
    let mut broken = request();
    broken[100] ^= 1;
    assert!(auth::answer(7, &broken).is_none());
    assert!(auth::answer(9, &[0]).is_none());
    assert_eq!(auth::session_key(&[0; 128]), None);
}

/// The login and a request, as the game frames them.
fn sign_in(lobby: &mut lobby::Lobby) -> [u8; 24] {
    let (_, body) = auth::answer(7, &request()).unwrap();
    let mut r = Reader::new(&body).unwrap();
    r.raw(8 + 128).unwrap();
    let ticket = r.raw(128).unwrap();
    let mut w = Writer::default();
    w.bits(1, 1);
    for v in [TITLE, 1] {
        w.bits(8, 5);
        w.u32(v);
    }
    w.raw(&ticket);
    let (kind, _) = lobby.answer(&[vec![0, 7], w.finish()].concat()).unwrap();
    assert_eq!(kind, 4);
    auth::session_key(&ticket).unwrap()
}

fn encrypted(key: &[u8; 24], request: &[u8]) -> Vec<u8> {
    let mut plain = [vec![0xAA; 4], request.to_vec()].concat();
    plain.resize(plain.len().next_multiple_of(8), 0x55);
    [
        vec![1],
        9u32.to_le_bytes().to_vec(),
        crypto::encrypt(key, 9, &plain),
    ]
    .concat()
}

#[test]
fn a_match_is_opened_in_the_lobby() {
    let mut lobby = lobby::Lobby::default();
    assert!(
        lobby.answer(&[vec![0], unhex(CREATE)].concat()).is_none(),
        "not before the login"
    );
    let key = sign_in(&mut lobby);
    let (kind, body) = lobby.answer(&encrypted(&key, &unhex(CREATE))).unwrap();
    let mut r = Reader::new(&body).unwrap();
    assert_eq!(kind, 1);
    assert_eq!(r.bits(64), Some(1), "the first answer");
    assert_eq!((r.u32(), r.bits(8)), (Some(0), Some(1)));
    assert_eq!(r.u32(), Some(1), "one result");
    for len in [8, 16] {
        assert_eq!(r.u32(), Some(len));
        assert!(r.raw(len as usize).unwrap().iter().any(|&b| b != 0));
    }

    // One it does not know still gets an answer: the next would be taken for it.
    let mut unknown = unhex(CREATE);
    unknown[0] = 77;
    let (kind, body) = lobby.answer(&encrypted(&key, &unknown)).unwrap();
    let mut r = Reader::new(&body).unwrap();
    assert_eq!((kind, r.bits(64)), (1, Some(2)));
    assert_ne!(r.u32(), Some(0));
}

#[test]
fn hostile_lobby_messages_are_refused() {
    let mut lobby = lobby::Lobby::default();
    let key = sign_in(&mut lobby);
    for bytes in [
        &[][..],
        &[0],
        &[1],
        &[1, 0, 0, 0, 0],
        &[0, 5],
        &[0, 7, 1, 2],
    ] {
        assert!(lobby.answer(bytes).is_none(), "{bytes:?}");
    }
    assert!(lobby.answer(&encrypted(&key, &[5, 1])).is_none());
}

#[test]
fn values_read_back_from_text() {
    let request = unhex(CREATE);
    let mut r = Reader::new(&request[1..]).unwrap();
    let values = r.values();
    assert_eq!(values.len(), 2 + 3 + 4, "the task, a zero, then the match");
    for v in &values {
        assert_eq!(Value::decode(&v.encode()).as_ref(), Some(v));
    }
    for bad in ["16=00", "16=0"] {
        assert_eq!(Value::decode(bad), None, "{bad}");
    }
    for bad in ["", "8", "8=", "8=1ffffffff", "99=1", "19=abc", "19=é"] {
        assert_eq!(Value::decode(bad), None, "{bad}");
    }
}

#[test]
fn the_settings_after_a_text_are_read() {
    let mut w = Writer::default();
    w.bits(1, 1);
    w.bits(16, 5);
    w.raw(b"SETTING\0");
    w.bits(7, 5);
    w.u32(1);
    let bytes = w.finish();
    let values = Reader::new(&bytes).unwrap().values();
    let text = Value::Text(b"SETTING".to_vec());
    assert_eq!(values, [text.clone(), Value::Number(7, 1)]);
    assert_eq!(Value::decode(&text.encode()), Some(text.clone()));

    let mut w = Writer::new();
    text.write(&mut w);
    w.u32(1);
    let bytes = w.finish();
    let mut r = Reader::new(&bytes).unwrap();
    assert_eq!(r.raw(8).unwrap(), b"SETTING\0");
    assert_eq!(r.u32(), Some(1));
}

/// Over a real connection: the empty message the game sends when nothing else happens.
#[test]
fn a_quiet_game_stays_connected() {
    use std::io::{Read, Write};
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let mut game = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let (server, _) = listener.accept().unwrap();
    let served = std::thread::spawn(move || lobby::serve(server));
    game.write_all(&[0xB4, 0, 0, 0, 0xFF, 0xFF, 0, 0]).unwrap();
    for _ in 0..3 {
        game.write_all(&[0; 4]).unwrap();
        let mut said = [1; 4];
        game.read_exact(&mut said).unwrap();
        assert_eq!(said, [0; 4]);
    }
    drop(game);
    served.join().unwrap();
}
