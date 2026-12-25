use super::*;

#[test]
fn cert_der_is_valid_asn1_sequence() {
    let id = SelfSignedIdentity::generate(&[Ipv4Addr::new(192, 168, 1, 50)]);
    assert_eq!(id.cert_der()[0], 0x30);
    assert!(id.cert_der().len() > 200);
    assert!(id.cert_der().windows(4).any(|w| w == [192, 168, 1, 50]));
}

#[test]
fn tls13_full_handshake_and_appdata_roundtrip() {
    let id = SelfSignedIdentity::generate(&[Ipv4Addr::LOCALHOST]);
    let (mut client_sock, server_sock) = loopback_pair();

    let id_clone = id.clone();
    let server_thread = std::thread::spawn(move || {
        let mut tls = TlsServerStream::accept(server_sock, &id_clone).expect("tls accept");
        let mut buf = [0u8; 64];
        let n = tls.read(&mut buf).expect("tls read");
        assert_eq!(&buf[..n], b"hello companion");
        tls.write_all(b"pong companion").expect("tls write");
        tls.flush().expect("tls flush");
    });

    let c_priv = StaticSecret::from([7u8; 32]);
    let c_pub = X25519Public::from(&c_priv);
    let ch = build_test_client_hello(c_pub.as_bytes());
    let mut transcript = Sha256::new();
    transcript.update(&ch);

    let mut ch_rec = Vec::new();
    write_plaintext_record(REC_HANDSHAKE, &ch, &mut ch_rec);
    client_sock.write_all(&ch_rec).expect("send CH");
    client_sock.flush().expect("flush CH");

    let sh = read_plaintext_handshake(&mut client_sock).expect("read SH");
    assert_eq!(sh[0], HS_SERVER_HELLO);
    transcript.update(&sh);
    let sh_hash: [u8; 32] = transcript.clone().finalize().into();

    let mut s_pub_bytes = [0u8; 32];
    s_pub_bytes.copy_from_slice(&sh[sh.len() - 32..]);
    let shared = c_priv.diffie_hellman(&X25519Public::from(s_pub_bytes));

    let zero32 = [0u8; 32];
    let early = hkdf_extract(&zero32, &zero32);
    let empty_hash: [u8; 32] = Sha256::digest([]).into();
    let mut derived = [0u8; 32];
    hkdf_expand_label(&early, b"derived", &empty_hash, &mut derived);
    let hs_secret = hkdf_extract(&derived, shared.as_bytes());
    let mut c_hs = [0u8; 32];
    let mut s_hs = [0u8; 32];
    hkdf_expand_label(&hs_secret, b"c hs traffic", &sh_hash, &mut c_hs);
    hkdf_expand_label(&hs_secret, b"s hs traffic", &sh_hash, &mut s_hs);
    let mut s_hs_dec = TrafficCipher::from_secret(&s_hs);
    let mut c_hs_enc = TrafficCipher::from_secret(&c_hs);

    let mut hs_plain = Vec::new();
    loop {
        let mut hdr = [0u8; 5];
        client_sock.read_exact(&mut hdr).expect("read rec hdr");
        let rlen = u16::from_be_bytes([hdr[3], hdr[4]]) as usize;
        let mut body = vec![0u8; rlen];
        client_sock.read_exact(&mut body).expect("read rec body");
        if hdr[0] == REC_CHANGE_CIPHER_SPEC {
            continue;
        }
        let (itype, plen) = s_hs_dec
            .decrypt_record(&hdr, &mut body)
            .expect("decrypt hs");
        assert_eq!(itype, REC_HANDSHAKE);
        hs_plain.extend_from_slice(&body[..plen]);
        let mut p = 0;
        let mut got_fin = false;
        while p + 4 <= hs_plain.len() {
            let t = hs_plain[p];
            let l = ((hs_plain[p + 1] as usize) << 16)
                | ((hs_plain[p + 2] as usize) << 8)
                | hs_plain[p + 3] as usize;
            if p + 4 + l > hs_plain.len() {
                break;
            }
            if t == HS_FINISHED {
                got_fin = true;
            }
            p += 4 + l;
        }
        if got_fin {
            break;
        }
    }
    transcript.update(&hs_plain);
    let sfin_hash: [u8; 32] = transcript.clone().finalize().into();

    let cfin = build_finished(&c_hs, &sfin_hash).expect("build cfin");
    let mut out = Vec::new();
    c_hs_enc
        .encrypt_record(REC_HANDSHAKE, &cfin, &mut out)
        .expect("enc cfin");
    client_sock.write_all(&out).expect("send cfin");

    hkdf_expand_label(&hs_secret, b"derived", &empty_hash, &mut derived);
    let master = hkdf_extract(&derived, &zero32);
    let mut c_ap = [0u8; 32];
    let mut s_ap = [0u8; 32];
    hkdf_expand_label(&master, b"c ap traffic", &sfin_hash, &mut c_ap);
    hkdf_expand_label(&master, b"s ap traffic", &sfin_hash, &mut s_ap);
    let mut c_ap_enc = TrafficCipher::from_secret(&c_ap);
    let mut s_ap_dec = TrafficCipher::from_secret(&s_ap);

    c_ap_enc
        .encrypt_record(REC_APP_DATA, b"hello companion", &mut out)
        .expect("enc app");
    client_sock.write_all(&out).expect("send app");
    client_sock.flush().expect("flush app");

    let mut hdr = [0u8; 5];
    client_sock.read_exact(&mut hdr).expect("read reply hdr");
    let rlen = u16::from_be_bytes([hdr[3], hdr[4]]) as usize;
    let mut body = vec![0u8; rlen];
    client_sock.read_exact(&mut body).expect("read reply body");
    let (itype, plen) = s_ap_dec
        .decrypt_record(&hdr, &mut body)
        .expect("decrypt reply");
    assert_eq!(itype, REC_APP_DATA);
    assert_eq!(&body[..plen], b"pong companion");

    server_thread.join().expect("server thread");
}

fn loopback_pair() -> (std::net::TcpStream, std::net::TcpStream) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    let client = std::net::TcpStream::connect(addr).expect("connect");
    let (server, _) = listener.accept().expect("accept");
    (client, server)
}

fn build_test_client_hello(x25519_pub: &[u8; 32]) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&[0x03, 0x03]);
    body.extend_from_slice(&[1u8; 32]);
    body.push(0);
    body.extend_from_slice(&[0x00, 0x02, 0x13, 0x03]);
    body.extend_from_slice(&[0x01, 0x00]);
    let mut exts = Vec::new();
    exts.extend_from_slice(&[0x00, 0x2B, 0x00, 0x03, 0x02, 0x03, 0x04]);
    exts.extend_from_slice(&[0x00, 0x33, 0x00, 0x26, 0x00, 0x24]);
    exts.extend_from_slice(&GROUP_X25519.to_be_bytes());
    exts.extend_from_slice(&32u16.to_be_bytes());
    exts.extend_from_slice(x25519_pub);
    body.extend_from_slice(&(exts.len() as u16).to_be_bytes());
    body.extend_from_slice(&exts);
    wrap_handshake(HS_CLIENT_HELLO, &body)
}
