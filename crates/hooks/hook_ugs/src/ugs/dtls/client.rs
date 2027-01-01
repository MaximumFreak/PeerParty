use super::*;

pub struct Client {
    pub identity: Vec<u8>,
    pub psk: Vec<u8>,
    pub random: [u8; 32],
    pub ems: bool,
    transcript: Vec<u8>,
    master: Vec<u8>,
    out: Option<Cipher>,
    inn: Option<Cipher>,
    seq: [u64; 2],
    /// The next handshake message's message_seq.
    msg_seq: u16,
    cookie: Vec<u8>,
    pub open: bool,
}

impl Client {
    pub fn new(identity: &[u8], psk: &[u8], ems: bool) -> Self {
        Client {
            identity: identity.to_vec(),
            psk: psk.to_vec(),
            random: random_bytes(32).try_into().unwrap(),
            ems,
            transcript: vec![],
            master: vec![],
            out: None,
            inn: None,
            seq: [0; 2],
            msg_seq: 0,
            cookie: vec![],
            open: false,
        }
    }

    fn next_msg(&mut self) -> u16 {
        self.msg_seq += 1;
        self.msg_seq - 1
    }

    fn record(&mut self, kind: u8, epoch: u16, data: &[u8]) -> Vec<u8> {
        let seq = (epoch as u64) << 48 | self.seq[epoch as usize];
        self.seq[epoch as usize] += 1;
        let frag = match (epoch, &self.out) {
            (1, Some(c)) => c.seal(seq, kind, DTLS12, data),
            _ => data.to_vec(),
        };
        let mut out = vec![kind, 0xFE, 0xFD];
        out.extend_from_slice(&seq.to_be_bytes());
        out.extend_from_slice(&(frag.len() as u16).to_be_bytes());
        out.extend_from_slice(&frag);
        out
    }

    pub fn hello(&mut self) -> Vec<u8> {
        let mut b = DTLS12.to_vec();
        b.extend_from_slice(&self.random);
        b.push(0); // session id
        b.push(self.cookie.len() as u8);
        b.extend_from_slice(&self.cookie);
        let suites = [
            0xC02Bu16,
            PSK_AES_128_GCM_SHA256,
            0x00A9,
            SCSV_RENEGOTIATION,
        ];
        b.extend_from_slice(&((suites.len() * 2) as u16).to_be_bytes());
        for s in suites {
            b.extend_from_slice(&s.to_be_bytes());
        }
        b.extend_from_slice(&[1, 0]);
        let mut ext = vec![0x00, 0x0d, 0, 4, 0, 2, 4, 1]; // signature_algorithms, ignored
        if self.ems {
            ext.extend_from_slice(&[0x00, 0x17, 0, 0]);
        }
        b.extend_from_slice(&(ext.len() as u16).to_be_bytes());
        b.extend_from_slice(&ext);
        let ms = self.next_msg();
        let m = handshake_msg(HS_CLIENT_HELLO, ms, &b);
        // A ClientHello answered by a HelloVerifyRequest isn't in the transcript.
        self.transcript = m.clone();
        self.record(CT_HANDSHAKE, 0, &m)
    }

    /// The server's datagram: what to send back, and application data received.
    pub fn recv(&mut self, d: &[u8]) -> (Option<Vec<u8>>, Vec<Vec<u8>>) {
        let mut reply = None;
        let mut data = vec![];
        for (kind, version, seq, frag) in records(d) {
            let body = if seq >> 48 == 0 {
                frag.to_vec()
            } else {
                self.inn
                    .as_ref()
                    .unwrap()
                    .open(seq, kind, version, frag)
                    .expect("server record opens")
            };
            match kind {
                CT_HANDSHAKE => {
                    for (t, ms, b, whole) in handshake_msgs(&body).unwrap() {
                        match t {
                            HS_HELLO_VERIFY_REQUEST => {
                                assert_eq!(ms, 0, "HelloVerifyRequest's message_seq");
                                self.cookie = b[3..3 + b[2] as usize].to_vec();
                                reply = Some(self.hello());
                            }
                            HS_SERVER_HELLO => {
                                assert_eq!(
                                    ms,
                                    self.msg_seq - 1,
                                    "ServerHello's message_seq is the ClientHello's"
                                );
                                self.transcript.extend_from_slice(whole);
                                let sr: [u8; 32] = b[2..34].try_into().unwrap();
                                assert_eq!(
                                    u16::from_be_bytes([b[35], b[36]]),
                                    PSK_AES_128_GCM_SHA256
                                );
                                self.master = sr.to_vec(); // server random, until the key exchange
                            }
                            HS_SERVER_HELLO_DONE => {
                                self.transcript.extend_from_slice(whole);
                                let sr: [u8; 32] = self.master[..32].try_into().unwrap();
                                let mut cke = (self.identity.len() as u16).to_be_bytes().to_vec();
                                cke.extend_from_slice(&self.identity);
                                let ms = self.next_msg();
                                let m = handshake_msg(HS_CLIENT_KEY_EXCHANGE, ms, &cke);
                                self.transcript.extend_from_slice(&m);
                                let pms = psk_premaster(&self.psk);
                                self.master = if self.ems {
                                    prf(
                                        &pms,
                                        "extended master secret",
                                        &sha256(&self.transcript),
                                        48,
                                    )
                                } else {
                                    let mut seed = self.random.to_vec();
                                    seed.extend_from_slice(&sr);
                                    prf(&pms, "master secret", &seed, 48)
                                };
                                let Some((c, s)) = ciphers(&self.master, &self.random, &sr) else {
                                    return (None, Vec::new());
                                };
                                let mut out = self.record(CT_HANDSHAKE, 0, &m);
                                out.extend_from_slice(&self.record(CT_CCS, 0, &[1]));
                                self.out = Some(c);
                                self.inn = Some(s);
                                let v = prf(
                                    &self.master,
                                    "client finished",
                                    &sha256(&self.transcript),
                                    12,
                                );
                                let ms = self.next_msg();
                                let fin = handshake_msg(HS_FINISHED, ms, &v);
                                self.transcript.extend_from_slice(&fin);
                                out.extend_from_slice(&self.record(CT_HANDSHAKE, 1, &fin));
                                reply = Some(out);
                            }
                            HS_FINISHED => {
                                let v = prf(
                                    &self.master,
                                    "server finished",
                                    &sha256(&self.transcript),
                                    12,
                                );
                                assert_eq!(b, v.as_slice(), "server Finished");
                                self.open = true;
                            }
                            _ => {}
                        }
                    }
                }
                CT_APP => data.push(body),
                _ => {}
            }
        }
        (reply, data)
    }

    pub fn seal(&mut self, data: &[u8]) -> Vec<u8> {
        self.record(CT_APP, 1, data)
    }

    pub fn close_notify(&mut self) -> Vec<u8> {
        self.record(CT_ALERT, 1, &[1, 0])
    }
}
