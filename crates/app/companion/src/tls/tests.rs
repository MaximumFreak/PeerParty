use super::*;

#[test]
fn cert_der_is_valid_ecdsa_p256_asn1_sequence() {
    let id = SelfSignedIdentity::generate(&[Ipv4Addr::new(192, 168, 1, 50)]);
    let der = id.cert_der();
    assert_eq!(der[0], 0x30);
    assert!(der.len() > 250);
    // Contains LAN IPv4 SAN entry.
    assert!(der.windows(4).any(|w| w == [192, 168, 1, 50]));
    // Contains ecdsa-with-SHA256 OID (1.2.840.10045.4.3.2).
    assert!(
        der.windows(8)
            .any(|w| w == [0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x04, 0x03, 0x02])
    );
    // Contains secp256r1 / prime256v1 OID (1.2.840.10045.3.1.7).
    assert!(
        der.windows(8)
            .any(|w| w == [0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x03, 0x01, 0x07])
    );
}

#[test]
fn rejects_zero_length_handshake_record_and_unsupported_sig_alg() {
    let mut cursor = std::io::Cursor::new([REC_HANDSHAKE, 0x03, 0x03, 0x00, 0x00]);
    assert!(
        read_plaintext_handshake(
            &mut cursor,
            std::time::Instant::now() + HANDSHAKE_TIMEOUT,
            &mut |_, _| {},
        )
        .is_err()
    );

    let c_priv = StaticSecret::from([9u8; 32]);
    let c_pub = X25519Public::from(&c_priv);
    // ClientHello offering only Ed25519 (0x0807) and not ecdsa_secp256r1_sha256 (0x0403).
    let ch = build_test_client_hello_with_sig(c_pub.as_bytes(), 0x0807);
    assert!(parse_client_hello(&ch[4..]).is_err());
}

#[test]
fn tls13_full_handshake_and_split_appdata_roundtrip() {
    let id = SelfSignedIdentity::generate(&[Ipv4Addr::LOCALHOST]);
    let (mut client_sock, server_sock) = loopback_pair();

    let id_clone = id.clone();
    let server_thread = std::thread::spawn(move || {
        let tls = TlsServerStream::accept(server_sock, &id_clone).expect("tls accept");
        let (mut reader, mut writer) = tls.into_split().expect("tls split");
        let mut buf = [0u8; 64];
        let n = reader.read(&mut buf).expect("tls read");
        assert_eq!(&buf[..n], b"hello companion");
        writer.write_all(b"pong companion").expect("tls write");
        writer.flush().expect("tls flush");
        // Second message arrives after client sends KeyUpdate(update_requested=1).
        let n2 = reader.read(&mut buf).expect("tls read post-ku");
        assert_eq!(&buf[..n2], b"after key update");
        writer
            .write_all(b"rotated reply")
            .expect("tls write post-ku");
        writer.flush().expect("tls flush post-ku");
    });

    let c_priv = StaticSecret::from([7u8; 32]);
    let c_pub = X25519Public::from(&c_priv);
    let ch = build_test_client_hello_with_sig(c_pub.as_bytes(), SIG_ECDSA_SECP256R1_SHA256);
    let mut transcript = Sha256::new();
    transcript.update(&ch);

    let mut ch_rec = Vec::new();
    write_plaintext_record(REC_HANDSHAKE, &ch, &mut ch_rec).expect("write CH record");
    client_sock.write_all(&ch_rec).expect("send CH");
    client_sock.flush().expect("flush CH");

    let sh = read_plaintext_handshake(
        &mut client_sock,
        std::time::Instant::now() + HANDSHAKE_TIMEOUT,
        &mut |_, _| {},
    )
    .expect("read SH");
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
    hkdf_expand_label(&early, b"derived", &empty_hash, &mut derived).expect("hkdf derived");
    let hs_secret = hkdf_extract(&derived, shared.as_bytes());
    let mut c_hs = [0u8; 32];
    let mut s_hs = [0u8; 32];
    hkdf_expand_label(&hs_secret, b"c hs traffic", &sh_hash, &mut c_hs).expect("hkdf c_hs");
    hkdf_expand_label(&hs_secret, b"s hs traffic", &sh_hash, &mut s_hs).expect("hkdf s_hs");
    let mut s_hs_dec = TrafficCipher::from_secret(&s_hs).expect("s_hs cipher");
    let mut c_hs_enc = TrafficCipher::from_secret(&c_hs).expect("c_hs cipher");

    let mut hs_plain = Vec::new();
    let mut saw_p256_cv = false;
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
            if t == HS_CERTIFICATE_VERIFY && l >= 4 {
                let scheme = u16::from_be_bytes([hs_plain[p + 4], hs_plain[p + 5]]);
                assert_eq!(scheme, SIG_ECDSA_SECP256R1_SHA256);
                saw_p256_cv = true;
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
    assert!(
        saw_p256_cv,
        "server must sign CertificateVerify with 0x0403"
    );
    transcript.update(&hs_plain);
    let sfin_hash: [u8; 32] = transcript.clone().finalize().into();

    let cfin = build_finished(&c_hs, &sfin_hash).expect("build cfin");
    let mut out = Vec::new();
    c_hs_enc
        .encrypt_record(REC_HANDSHAKE, &cfin, &mut out)
        .expect("enc cfin");
    client_sock.write_all(&out).expect("send cfin");

    hkdf_expand_label(&hs_secret, b"derived", &empty_hash, &mut derived).expect("hkdf derived2");
    let master = hkdf_extract(&derived, &zero32);
    let mut c_ap = [0u8; 32];
    let mut s_ap = [0u8; 32];
    hkdf_expand_label(&master, b"c ap traffic", &sfin_hash, &mut c_ap).expect("hkdf c_ap");
    hkdf_expand_label(&master, b"s ap traffic", &sfin_hash, &mut s_ap).expect("hkdf s_ap");
    let mut c_ap_enc = TrafficCipher::from_secret(&c_ap).expect("c_ap cipher");
    let mut s_ap_dec = TrafficCipher::from_secret(&s_ap).expect("s_ap cipher");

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

    // Send KeyUpdate(update_requested = 1), rotate client write key, and send app data.
    let ku = [HS_KEY_UPDATE, 0x00, 0x00, 0x01, 0x01];
    c_ap_enc
        .encrypt_record(REC_HANDSHAKE, &ku, &mut out)
        .expect("enc ku");
    client_sock.write_all(&out).expect("send ku");
    c_ap_enc.advance_key_update().expect("client ku");
    c_ap_enc
        .encrypt_record(REC_APP_DATA, b"after key update", &mut out)
        .expect("enc app2");
    client_sock.write_all(&out).expect("send app2");
    client_sock.flush().expect("flush app2");

    // Server must first emit reciprocal KeyUpdate(update_not_requested = 0) under old key.
    client_sock.read_exact(&mut hdr).expect("read ku hdr");
    let rlen = u16::from_be_bytes([hdr[3], hdr[4]]) as usize;
    let mut ku_body = vec![0u8; rlen];
    client_sock.read_exact(&mut ku_body).expect("read ku body");
    let (itype, plen) = s_ap_dec
        .decrypt_record(&hdr, &mut ku_body)
        .expect("decrypt ku");
    assert_eq!(itype, REC_HANDSHAKE);
    assert_eq!(&ku_body[..plen], &[HS_KEY_UPDATE, 0, 0, 1, 0]);
    s_ap_dec.advance_key_update().expect("server ku");

    // Server's application data must decrypt cleanly under the rotated key.
    client_sock.read_exact(&mut hdr).expect("read reply2 hdr");
    let rlen = u16::from_be_bytes([hdr[3], hdr[4]]) as usize;
    let mut body2 = vec![0u8; rlen];
    client_sock
        .read_exact(&mut body2)
        .expect("read reply2 body");
    let (itype, plen) = s_ap_dec
        .decrypt_record(&hdr, &mut body2)
        .expect("decrypt reply2");
    assert_eq!(itype, REC_APP_DATA);
    assert_eq!(&body2[..plen], b"rotated reply");

    server_thread.join().expect("server thread");
}

fn loopback_pair() -> (std::net::TcpStream, std::net::TcpStream) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    let client = std::net::TcpStream::connect(addr).expect("connect");
    let (server, _) = listener.accept().expect("accept");
    (client, server)
}

fn build_test_client_hello_with_sig(x25519_pub: &[u8; 32], sig_alg: u16) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&[0x03, 0x03]);
    body.extend_from_slice(&[1u8; 32]);
    body.push(0);
    body.extend_from_slice(&[0x00, 0x02, 0x13, 0x03]);
    body.extend_from_slice(&[0x01, 0x00]);
    let mut exts = Vec::new();
    // signature_algorithms (13)
    exts.extend_from_slice(&[0x00, 0x0D, 0x00, 0x04, 0x00, 0x02]);
    exts.extend_from_slice(&sig_alg.to_be_bytes());
    // supported_versions (43)
    exts.extend_from_slice(&[0x00, 0x2B, 0x00, 0x03, 0x02, 0x03, 0x04]);
    // key_share (51)
    exts.extend_from_slice(&[0x00, 0x33, 0x00, 0x26, 0x00, 0x24]);
    exts.extend_from_slice(&GROUP_X25519.to_be_bytes());
    exts.extend_from_slice(&32u16.to_be_bytes());
    exts.extend_from_slice(x25519_pub);
    body.extend_from_slice(&(exts.len() as u16).to_be_bytes());
    body.extend_from_slice(&exts);
    wrap_handshake(HS_CLIENT_HELLO, &body)
}

#[test]
fn tls_reader_bounds_skipped_and_ccs_records_across_calls() {
    let secret = [0x42u8; 32];
    let mut c_enc = TrafficCipher::from_secret(&secret).expect("enc");
    let mut s_dec = TrafficCipher::from_secret(&secret).expect("dec");
    let mut wire = Vec::new();
    let mut rec = Vec::new();

    // Alternate 1-byte app-data records with empty app-data records so a per-call
    // counter would reset on every real byte, while a connection-scoped counter trips.
    for _ in 0..=MAX_SKIPPED_RECORDS {
        c_enc
            .encrypt_record(REC_APP_DATA, &[], &mut rec)
            .expect("empty");
        wire.extend_from_slice(&rec);
        c_enc
            .encrypt_record(REC_APP_DATA, b"x", &mut rec)
            .expect("one byte");
        wire.extend_from_slice(&rec);
    }

    let mut reader = TlsReader {
        inner: io::Cursor::new(wire),
        cipher: s_dec,
        read_buf: Vec::new(),
        read_pos: 0,
        key_update_requested: Arc::new(AtomicBool::new(false)),
        eof: false,
        counters: TlsReadCounters::default(),
    };
    let mut byte = [0u8; 1];
    let mut saw_err = false;
    for _ in 0..=MAX_SKIPPED_RECORDS {
        match reader.read(&mut byte) {
            Ok(1) => assert_eq!(byte[0], b'x'),
            Err(e) => {
                assert_eq!(e.kind(), io::ErrorKind::InvalidData);
                saw_err = true;
                break;
            }
            Ok(other) => panic!("unexpected read len {other}"),
        }
    }
    assert!(saw_err, "connection-scoped skipped record cap must trigger");

    // Verify CCS cap also persists across calls returning real app-data bytes.
    let mut ccs_wire = Vec::new();
    c_enc = TrafficCipher::from_secret(&secret).expect("enc2");
    s_dec = TrafficCipher::from_secret(&secret).expect("dec2");
    for _ in 0..=MAX_CCS_RECORDS {
        ccs_wire.extend_from_slice(&[REC_CHANGE_CIPHER_SPEC, 0x03, 0x03, 0x00, 0x01, 0x01]);
        c_enc
            .encrypt_record(REC_APP_DATA, b"y", &mut rec)
            .expect("one byte ccs");
        ccs_wire.extend_from_slice(&rec);
    }
    let mut reader = TlsReader {
        inner: io::Cursor::new(ccs_wire),
        cipher: s_dec,
        read_buf: Vec::new(),
        read_pos: 0,
        key_update_requested: Arc::new(AtomicBool::new(false)),
        eof: false,
        counters: TlsReadCounters::default(),
    };
    let mut saw_ccs_err = false;
    for _ in 0..=MAX_CCS_RECORDS {
        match reader.read(&mut byte) {
            Ok(1) => assert_eq!(byte[0], b'y'),
            Err(e) => {
                assert_eq!(e.kind(), io::ErrorKind::InvalidData);
                saw_ccs_err = true;
                break;
            }
            Ok(other) => panic!("unexpected read len {other}"),
        }
    }
    assert!(saw_ccs_err, "connection-scoped CCS cap must trigger");
}

#[test]
fn tls_writer_write_vectored_coalesces_into_single_record() -> io::Result<()> {
    let secret = [0x55u8; 32];
    let mut writer = TlsWriter {
        inner: Vec::new(),
        cipher: TrafficCipher::from_secret(&secret)?,
        write_scratch: Vec::new(),
        key_update_requested: Arc::new(AtomicBool::new(false)),
    };
    let slices = [
        IoSlice::new(b"hello "),
        IoSlice::new(b""),
        IoSlice::new(b"vectored "),
        IoSlice::new(b"tls13"),
    ];
    let n = writer.write_vectored(&slices)?;
    assert_eq!(n, b"hello vectored tls13".len());

    // Must produce exactly one TLS 1.3 record containing all non-empty slices.
    let mut wire = writer.inner;
    assert_eq!(wire.len(), 5 + n + 1 + 16);
    let hdr_slice = wire
        .get(..5)
        .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "missing hdr"))?;
    let hdr: [u8; 5] = hdr_slice
        .try_into()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bad hdr len"))?;
    let mut dec = TrafficCipher::from_secret(&secret)?;
    let body = wire
        .get_mut(5..)
        .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "missing body"))?;
    let (inner_type, plain_len) = dec.decrypt_record(&hdr, body)?;
    assert_eq!(inner_type, REC_APP_DATA);
    assert_eq!(
        body.get(..plain_len),
        Some(b"hello vectored tls13".as_slice())
    );

    // Batches across record boundaries up to MAX_BATCH_PLAINTEXT (2 TLS 1.3 records here).
    let mut batched = TlsWriter {
        inner: Vec::new(),
        cipher: TrafficCipher::from_secret(&secret)?,
        write_scratch: Vec::new(),
        key_update_requested: Arc::new(AtomicBool::new(false)),
    };
    let a = vec![b'A'; MAX_RECORD_PLAINTEXT - 10];
    let b = vec![b'B'; 64];
    let big_slices = [IoSlice::new(&a), IoSlice::new(&b)];
    let written = batched.write_vectored(&big_slices)?;
    assert_eq!(written, MAX_RECORD_PLAINTEXT + 54);
    assert_eq!(batched.inner.len(), written + 2 * (5 + 1 + 16));
    Ok(())
}

struct CountingWriter {
    buf: Vec<u8>,
    writes: usize,
}

impl CountingWriter {
    fn new() -> Self {
        Self {
            buf: Vec::new(),
            writes: 0,
        }
    }
}

impl Write for CountingWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.writes = self.writes.saturating_add(1);
        self.buf.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn decrypt_all_records(secret: &[u8; 32], mut wire: &[u8]) -> io::Result<(Vec<u8>, usize)> {
    let mut dec = TrafficCipher::from_secret(secret)?;
    let mut plain = Vec::new();
    let mut record_count = 0usize;
    while !wire.is_empty() {
        let Some(hdr_slice) = wire.get(..5) else {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "truncated record header",
            ));
        };
        let hdr: [u8; 5] = hdr_slice
            .try_into()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bad header len"))?;
        let Some(&len_hi) = hdr.get(3) else {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "missing hi"));
        };
        let Some(&len_lo) = hdr.get(4) else {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "missing lo"));
        };
        let rec_len = usize::from(u16::from_be_bytes([len_hi, len_lo]));
        let rec_end = 5usize.saturating_add(rec_len);
        let Some(body_slice) = wire.get(5..rec_end) else {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "truncated record body",
            ));
        };
        let mut body = body_slice.to_vec();
        let (inner_type, plen) = dec.decrypt_record(&hdr, &mut body)?;
        assert_eq!(inner_type, REC_APP_DATA);
        let Some(chunk) = body.get(..plen) else {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "bad plain len"));
        };
        plain.extend_from_slice(chunk);
        record_count = record_count.saturating_add(1);
        wire = wire.get(rec_end..).unwrap_or_default();
    }
    Ok((plain, record_count))
}

#[test]
fn tls_write_all_and_vectored_batch_large_payloads_with_parity() -> io::Result<()> {
    let secret = [0x33u8; 32];

    // 1. write_all on >64 KB payload coalesces into a single inner write call.
    let large_payload: Vec<u8> = (0..(120 * 1024 + 73)).map(|i| (i % 251) as u8).collect();
    let mut writer_all = TlsWriter {
        inner: CountingWriter::new(),
        cipher: TrafficCipher::from_secret(&secret)?,
        write_scratch: Vec::new(),
        key_update_requested: Arc::new(AtomicBool::new(false)),
    };
    writer_all.write_all(&large_payload)?;
    assert_eq!(writer_all.inner.writes, 1);
    let (decoded_all, recs_all) = decrypt_all_records(&secret, &writer_all.inner.buf)?;
    assert_eq!(recs_all, large_payload.len().div_ceil(MAX_RECORD_PLAINTEXT));
    assert_eq!(decoded_all, large_payload);

    // 2. write_vectored with [hdr, prefix, 120 KB payload] coalesces into a single inner write.
    let hdr = [0x82u8, 0x7E, 0xFF, 0xEE];
    let prefix = b"frame-prefix:";
    let body: Vec<u8> = (0..(120 * 1024)).map(|i| ((i * 7) % 253) as u8).collect();
    let mut expected_vec = Vec::with_capacity(hdr.len() + prefix.len() + body.len());
    expected_vec.extend_from_slice(&hdr);
    expected_vec.extend_from_slice(prefix);
    expected_vec.extend_from_slice(&body);
    let mut writer_vec = TlsWriter {
        inner: CountingWriter::new(),
        cipher: TrafficCipher::from_secret(&secret)?,
        write_scratch: Vec::new(),
        key_update_requested: Arc::new(AtomicBool::new(false)),
    };
    let slices = [
        IoSlice::new(&hdr),
        IoSlice::new(b""),
        IoSlice::new(prefix),
        IoSlice::new(&body),
    ];
    let n = writer_vec.write_vectored(&slices)?;
    assert_eq!(n, expected_vec.len());
    assert_eq!(writer_vec.inner.writes, 1);
    let (decoded_vec, recs_vec) = decrypt_all_records(&secret, &writer_vec.inner.buf)?;
    assert_eq!(recs_vec, expected_vec.len().div_ceil(MAX_RECORD_PLAINTEXT));
    assert_eq!(decoded_vec, expected_vec);

    // 3. MaybeTlsWriter::write_all forwards to TlsWriter::write_all with byte-for-byte parity.
    let (mut client_sock, server_sock) = loopback_pair();
    let mut maybe_writer = MaybeTlsWriter::Tls(Box::new(TlsWriter {
        inner: server_sock,
        cipher: TrafficCipher::from_secret(&secret)?,
        write_scratch: Vec::new(),
        key_update_requested: Arc::new(AtomicBool::new(false)),
    }));
    let payload_clone = large_payload.clone();
    let sender = std::thread::spawn(move || -> io::Result<()> {
        maybe_writer.write_all(&payload_clone)?;
        maybe_writer.flush()?;
        Ok(())
    });
    let mut wire = Vec::new();
    client_sock.read_to_end(&mut wire)?;
    sender
        .join()
        .map_err(|_| io::Error::other("sender thread panicked"))??;
    let (decoded_maybe, recs_maybe) = decrypt_all_records(&secret, &wire)?;
    assert_eq!(
        recs_maybe,
        large_payload.len().div_ceil(MAX_RECORD_PLAINTEXT)
    );
    assert_eq!(decoded_maybe, large_payload);
    Ok(())
}

#[test]
fn tls_reader_allows_many_key_updates_across_reads() {
    let secret = [0x77u8; 32];
    let mut c_enc = TrafficCipher::from_secret(&secret).expect("enc");
    let s_dec = TrafficCipher::from_secret(&secret).expect("dec");
    let mut wire = Vec::new();
    let mut rec = Vec::new();
    let ku = [HS_KEY_UPDATE, 0x00, 0x00, 0x01, 0x00];
    let total = MAX_SKIPPED_RECORDS + 4;
    for _ in 0..total {
        c_enc
            .encrypt_record(REC_HANDSHAKE, &ku, &mut rec)
            .expect("ku");
        wire.extend_from_slice(&rec);
        c_enc.advance_key_update().expect("rotate");
        c_enc
            .encrypt_record(REC_APP_DATA, b"k", &mut rec)
            .expect("app");
        wire.extend_from_slice(&rec);
    }
    let mut reader = TlsReader {
        inner: io::Cursor::new(wire),
        cipher: s_dec,
        read_buf: Vec::new(),
        read_pos: 0,
        key_update_requested: Arc::new(AtomicBool::new(false)),
        eof: false,
        counters: TlsReadCounters::default(),
    };
    let mut byte = [0u8; 1];
    for _ in 0..total {
        assert_eq!(reader.read(&mut byte).expect("read"), 1);
        assert_eq!(byte[0], b'k');
    }
    assert_eq!(reader.counters.skipped, 0);
}
