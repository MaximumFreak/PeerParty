use super::client::Client;
use super::*;

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

#[test]
fn prf_matches_the_published_tls12_sha256_vector() {
    // The TLS 1.2 PRF (SHA-256) test vector posted to the IETF TLS list.
    let out = prf(
        &unhex("9bbe436ba940f017b17652849a71db35"),
        "test label",
        &unhex("a0ba9f936cda311827a6f796ffd5198c"),
        100,
    );
    assert_eq!(hex(&out[..16]), "e3f229ba727be17b8d122620557cd453");
    assert_eq!(out.len(), 100);
}

fn handshake(ems: bool) {
    let now = Instant::now();
    let psk = vec![7u8; 64];
    let id = [3u8; 16];
    let key = psk.clone();
    let lookup = move |i: &[u8]| (i == id).then(|| key.clone());
    let mut s = Session::new(now);
    let mut c = Client::new(&id, &psk, ems);
    let hello = c.hello();
    assert!(is_dtls(&hello));
    let r = s.recv(&hello, now, &lookup);
    assert_eq!(r.send.len(), 1);
    // The ClientHello again (our flight was lost) gets the same flight back.
    assert_eq!(s.recv(&hello, now, &lookup).send, r.send);
    let (flight3, _) = c.recv(&r.send[0]);
    let flight3 = flight3.unwrap();
    let r = s.recv(&flight3, now, &lookup);
    assert!(r.opened, "{:?}", r.problem);
    assert_eq!(s.ems, ems);
    c.recv(&r.send[0]);
    assert!(c.open);
    // Flight 3 again: flight 4 again.
    assert_eq!(s.recv(&flight3, now, &lookup).send, r.send);
    // Data both ways; a record replayed, or older than the window, is dropped.
    let first = c.seal(b"bind me");
    let r = s.recv(&first, now, &lookup);
    assert_eq!(r.data, vec![b"bind me".to_vec()]);
    assert!(s.recv(&first, now, &lookup).data.is_empty(), "replayed");
    let later: Vec<Vec<u8>> = (0..70).map(|i| c.seal(&[i])).collect();
    assert_eq!(s.recv(&later[69], now, &lookup).data, vec![vec![69u8]]);
    assert_eq!(
        s.recv(&later[10], now, &lookup).data,
        vec![vec![10u8]],
        "late but inside the window"
    );
    assert!(s.recv(&later[10], now, &lookup).data.is_empty(), "replayed");
    assert!(
        s.recv(&later[2], now, &lookup).data.is_empty(),
        "older than the window"
    );
    let down = s.seal(&[0xDA, 0x72, 0, 1]).unwrap();
    assert_eq!(c.recv(&down).1, vec![vec![0xDA, 0x72, 0, 1]]);
    assert_eq!(s.identity, id);
}

#[test]
fn a_cookie_is_asked_for_and_checked_without_keeping_state() {
    let secret = [5u8; 32];
    let mut c = Client::new(&[3u8; 16], &[7u8; 64], true);
    let first = c.hello();
    let Hello::Verify(hvr) = check_hello(&secret, b"10.0.0.2:5000", &first) else {
        panic!("no HelloVerifyRequest")
    };
    let (again, _) = c.recv(&hvr);
    let again = again.unwrap();
    assert_eq!(
        check_hello(&secret, b"10.0.0.2:5000", &again),
        Hello::Verified
    );
    // The same cookie from another address, or under another secret, isn't one.
    assert!(matches!(
        check_hello(&secret, b"10.0.0.9:5000", &again),
        Hello::Verify(_)
    ));
    assert!(matches!(
        check_hello(&[6u8; 32], b"10.0.0.2:5000", &again),
        Hello::Verify(_)
    ));
    assert_eq!(
        check_hello(
            &secret,
            b"x",
            &[23, 0xFE, 0xFD, 0, 1, 0, 0, 0, 0, 0, 0, 0, 1, 0]
        ),
        Hello::Other
    );
    // The session then completes with message_seq following the second ClientHello.
    let lookup = |i: &[u8]| (i == [3u8; 16]).then(|| vec![7u8; 64]);
    let now = Instant::now();
    let mut s = Session::new(now);
    let r = s.recv(&again, now, &lookup);
    let (f3, _) = c.recv(&r.send[0]);
    let r = s.recv(&f3.unwrap(), now, &lookup);
    assert!(r.opened, "{:?}", r.problem);
    c.recv(&r.send[0]);
    assert!(c.open);
}

#[test]
fn a_psk_handshake_opens_and_carries_data() {
    handshake(true);
    handshake(false);
}

#[test]
fn a_wrong_psk_or_identity_is_refused() {
    let now = Instant::now();
    let lookup = |i: &[u8]| (i == [3u8; 16]).then(|| vec![7u8; 64]);
    for (id, psk) in [([3u8; 16], vec![8u8; 64]), ([4u8; 16], vec![7u8; 64])] {
        let mut s = Session::new(now);
        let mut c = Client::new(&id, &psk, true);
        let r = s.recv(&c.hello(), now, &lookup);
        let (f3, _) = c.recv(&r.send[0]);
        let r = s.recv(&f3.unwrap(), now, &lookup);
        assert!(r.closed && !r.opened);
        assert!(r.problem.is_some());
        assert!(s.seal(b"x").is_none());
    }
}

fn openssl() -> Option<std::path::PathBuf> {
    let candidates = [
        "openssl".into(),
        std::path::PathBuf::from(r"C:\Program Files\Git\mingw64\bin\openssl.exe"),
        std::path::PathBuf::from(r"C:\Program Files\Git\usr\bin\openssl.exe"),
    ];
    candidates.into_iter().find(|p| {
        let mut cmd = std::process::Command::new(p);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // No console window of its own (tests mustn't flash one on screen).
            cmd.creation_flags(0x0800_0000);
        }
        cmd.arg("version")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    })
}

/// An independent client: OpenSSL's s_client in DTLS 1.2 PSK mode, against a
/// session on a real UDP socket that echoes what it gets. Skipped without OpenSSL
/// (Git for Windows ships one).
#[test]
fn openssl_s_client_completes_the_handshake() {
    use std::io::{Read, Write};
    use std::net::UdpSocket;
    use std::process::{Command, Stdio};
    use std::time::Duration;

    let Some(openssl) = openssl() else {
        eprintln!("openssl not found; skipped");
        return;
    };
    let identity = b"peerparty-alloc!"; // 16 bytes, like an allocation id
    let psk: Vec<u8> = (0..64u8).collect();
    let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    let port = sock.local_addr().unwrap().port();
    sock.set_read_timeout(Some(Duration::from_millis(200)))
        .unwrap();
    let (open_tx, open_rx) = std::sync::mpsc::channel();
    let server = {
        let psk = psk.clone();
        std::thread::spawn(move || {
            let lookup = move |i: &[u8]| (i == identity).then(|| psk.clone());
            let secret = random_bytes(32);
            let mut session: Option<Session> = None;
            let mut verified = false;
            let mut notified_open = false;
            let mut got = vec![];
            let deadline = Instant::now() + Duration::from_secs(20);
            let mut buf = [0u8; 2048];
            while Instant::now() < deadline && !got.ends_with(b"\n") {
                let Ok((n, from)) = sock.recv_from(&mut buf) else {
                    continue;
                };
                // As the relay does: a session only for an address that echoed its cookie.
                if session.is_none() {
                    match check_hello(&secret, from.to_string().as_bytes(), &buf[..n]) {
                        Hello::Verify(hvr) => {
                            sock.send_to(&hvr, from).unwrap();
                            continue;
                        }
                        Hello::Other => continue,
                        Hello::Verified => {
                            verified = true;
                            session = Some(Session::new(Instant::now()));
                        }
                    }
                }
                let s = session.as_mut().unwrap();
                let r = s.recv(&buf[..n], Instant::now(), &lookup);
                for p in r.send {
                    sock.send_to(&p, from).unwrap();
                }
                if !notified_open && s.is_open() {
                    notified_open = true;
                    let _ = open_tx.send(());
                }
                for d in r.data {
                    got.extend_from_slice(&d);
                    let mut echo = b"echo:".to_vec();
                    echo.extend_from_slice(&d);
                    sock.send_to(&s.seal(&echo).unwrap(), from).unwrap();
                }
                assert!(r.problem.is_none(), "{:?}", r.problem);
            }
            let s = session.expect("a session");
            assert!(verified);
            (s.is_open(), s.ems, got)
        })
    };
    let psk_hex: String = psk.iter().map(|b| format!("{b:02x}")).collect();
    let mut cmd = Command::new(openssl);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // No console window of its own (tests mustn't flash one on screen).
        cmd.creation_flags(0x0800_0000);
    }
    let mut child = cmd
        .args([
            "s_client",
            "-dtls1_2",
            "-connect",
            &format!("127.0.0.1:{port}"),
            "-cipher",
            "PSK-AES128-GCM-SHA256",
        ])
        .args([
            "-psk",
            &psk_hex,
            "-psk_identity",
            std::str::from_utf8(identity).unwrap(),
            "-quiet",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    // Wait until the server completes the DTLS handshake before sending stdin.
    open_rx
        .recv_timeout(Duration::from_secs(15))
        .expect("server handshake opened");
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"hello relay\n")
        .unwrap();
    child.stdin.as_mut().unwrap().flush().unwrap();
    let (open, ems, got) = server.join().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        let mut out = Vec::new();
        let mut chunk = [0u8; 256];
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && !out.ends_with(b"\n") {
            match stdout.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => out.extend_from_slice(&chunk[..n]),
            }
        }
        let _ = done_tx.send(());
        out
    });
    let _ = done_rx.recv_timeout(Duration::from_secs(5));
    let _ = child.kill();
    let _ = child.wait();
    let echoed = reader.join().unwrap();
    assert!(open, "handshake with s_client");
    assert!(ems, "OpenSSL offers the extended master secret");
    assert_eq!(got, b"hello relay\n");
    assert_eq!(String::from_utf8_lossy(&echoed), "echo:hello relay\n");
}

#[test]
fn plain_relay_messages_are_not_dtls() {
    assert!(!is_dtls(&[0xDA, 0x72, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]));
    assert!(!is_dtls(&[22, 0xFE, 0xFD]));
}

#[test]
fn spoofed_or_malformed_client_hello_does_not_disrupt_open_session() {
    let now = Instant::now();
    let psk = vec![7u8; 64];
    let id = [3u8; 16];
    let key = psk.clone();
    let lookup = move |i: &[u8]| (i == id).then(|| key.clone());
    let mut s = Session::new(now);
    let mut c = Client::new(&id, &psk, true);
    let r = s.recv(&c.hello(), now, &lookup);
    let (f3, _) = c.recv(&r.send[0]);
    let r = s.recv(&f3.unwrap(), now, &lookup);
    assert!(r.opened);
    c.recv(&r.send[0]);
    assert!(c.open && s.is_open());

    // Malformed epoch-0 ClientHello (truncated body).
    let mut bad_body = vec![CT_HANDSHAKE, DTLS12[0], DTLS12[1], 0, 0, 0, 0, 0, 0, 0, 5];
    let m = handshake_msg(HS_CLIENT_HELLO, 0, &[0xFE, 0xFD, 1, 2, 3]);
    bad_body.extend_from_slice(&(m.len() as u16).to_be_bytes());
    bad_body.extend_from_slice(&m);
    let r = s.recv(&bad_body, now, &lookup);
    assert!(!r.closed && r.send.is_empty() && s.is_open());

    // Valid epoch-0 ClientHello with a different random (unauthenticated spoof).
    let mut other = Client::new(&id, &psk, true);
    let r = s.recv(&other.hello(), now, &lookup);
    assert!(!r.closed && r.send.is_empty() && s.is_open());

    // Epoch-0 ClientHello with no supported cipher suite.
    let mut b = DTLS12.to_vec();
    b.extend_from_slice(&[0x55; 32]);
    b.extend_from_slice(&[0, 0, 0, 2, 0xC0, 0x2B, 1, 0]);
    let m = handshake_msg(HS_CLIENT_HELLO, 0, &b);
    let mut bad_suite = vec![CT_HANDSHAKE, DTLS12[0], DTLS12[1], 0, 0, 0, 0, 0, 0, 0, 6];
    bad_suite.extend_from_slice(&(m.len() as u16).to_be_bytes());
    bad_suite.extend_from_slice(&m);
    let r = s.recv(&bad_suite, now, &lookup);
    assert!(!r.closed && r.send.is_empty() && s.is_open());

    // Live session still exchanges sealed application data both ways.
    let r = s.recv(&c.seal(b"still alive"), now, &lookup);
    assert_eq!(r.data, vec![b"still alive".to_vec()]);
    let down = s.seal(b"reply").unwrap();
    assert_eq!(c.recv(&down).1, vec![b"reply".to_vec()]);
    // Oversized application data is refused rather than truncating its u16 record length.
    assert!(s.seal(&vec![0u8; 16_385]).is_none());
}

#[test]
fn client_hello_with_overflowing_msg_seq_or_record_seq_is_handled_safely() {
    let now = Instant::now();
    let lookup = |_: &[u8]| Some(vec![7u8; 64]);

    // msg_seq = u16::MAX would overflow msg_seq + 1 / msg_seq + 2 without a guard.
    let mut b = DTLS12.to_vec();
    b.extend_from_slice(&[0x11; 32]);
    b.extend_from_slice(&[0, 0, 0, 2]);
    b.extend_from_slice(&PSK_AES_128_GCM_SHA256.to_be_bytes());
    b.extend_from_slice(&[1, 0]);
    let m = handshake_msg(HS_CLIENT_HELLO, u16::MAX, &b);
    let mut pkt = vec![CT_HANDSHAKE, DTLS12[0], DTLS12[1], 0, 0, 0, 0, 0, 0, 0, 1];
    pkt.extend_from_slice(&(m.len() as u16).to_be_bytes());
    pkt.extend_from_slice(&m);
    let mut s = Session::new(now);
    let r = s.recv(&pkt, now, &lookup);
    assert!(r.closed && !r.opened);

    // Epoch-0 ClientHello at max 48-bit sequence must not spill into epoch 1.
    let m = handshake_msg(HS_CLIENT_HELLO, 0, &b);
    let mut pkt = vec![
        CT_HANDSHAKE,
        DTLS12[0],
        DTLS12[1],
        0,
        0,
        0xFF,
        0xFF,
        0xFF,
        0xFF,
        0xFF,
        0xFF,
    ];
    pkt.extend_from_slice(&(m.len() as u16).to_be_bytes());
    pkt.extend_from_slice(&m);
    let mut s = Session::new(now);
    let r = s.recv(&pkt, now, &lookup);
    assert_eq!(r.send.len(), 1);
    for (_, _, seq, _) in records(&r.send[0]) {
        assert_eq!(
            seq >> 48,
            0,
            "epoch-0 handshake record must stay in epoch 0"
        );
    }
}

#[test]
fn aad_psk_and_prf_match_expected_layouts() {
    let a = aad(0x0001_0000_0000_0005, CT_APP, DTLS12, 42);
    assert_eq!(a.len(), 13);
    assert_eq!(&a[..8], &0x0001_0000_0000_0005u64.to_be_bytes());
    assert_eq!(a[8], CT_APP);
    assert_eq!(&a[9..11], &DTLS12);
    assert_eq!(&a[11..13], &42u16.to_be_bytes());

    let pms = psk_premaster(&[1, 2, 3]);
    assert_eq!(pms, vec![0, 3, 0, 0, 0, 0, 3, 1, 2, 3]);

    let out = prf(b"secret", "label", b"seed", 80);
    assert_eq!(out.len(), 80);
    assert_eq!(&out[..40], &prf(b"secret", "label", b"seed", 40)[..]);
}
