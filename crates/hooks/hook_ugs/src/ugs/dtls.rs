//! DTLS 1.2 with a pre-shared key, server side: what Unity Relay speaks to a game that
//! asks for a secure relay connection, so the relay stand-in (relay.rs) can too.
//!
//! Unity Transport 2.x (Runtime/Layers/DTLSLayer.cs, Runtime/TLS/UnityTLSConfiguration.cs)
//! puts a DTLS client (UnityTLS, on MbedTLS) under its relay layer when the relay server
//! data says `IsSecure`. The PSK identity is the 16-byte allocation id and the PSK is
//! the allocation's 64-byte HMAC key (the allocation's `key`); there is no certificate.
//! Every Relay message (Bind, Ping, Relay...) then goes inside DTLS application data.
//! Its 37 bytes of DTLS overhead with a relay (13 header + 8 explicit nonce + 16 tag)
//! fit TLS_PSK_WITH_AES_128_GCM_SHA256 (RFC 5487), the one suite answered here.
//!
//! The handshake (RFC 6347 on RFC 5246, PSK as RFC 4279):
//!   client: ClientHello
//!   server: HelloVerifyRequest(cookie)            (`check_hello`, no state kept)
//!   client: ClientHello(cookie)
//!   server: ServerHello, ServerHelloDone          (no ServerKeyExchange: no hint)
//!   client: ClientKeyExchange(identity), ChangeCipherSpec, Finished
//!   server: ChangeCipherSpec, Finished
//! Extended master secret (RFC 7627) and secure renegotiation's empty
//! renegotiation_info (RFC 5746) are echoed when offered; nothing else is. A client's
//! retransmitted flight gets the last server flight again. Handshake messages must
//! arrive whole (MbedTLS doesn't fragment messages this small).
//!
//! The cookie (RFC 6347 4.2.1) is an HMAC of the client's address and random with a
//! secret of the relay's: a session, and its memory, exists only for an address that
//! answered from where it claims to be. Encrypted records pass a replay window (RFC
//! 6347 4.1.2.6) once authenticated. There's no renegotiation.

use std::time::Instant;

use crate::util::crypto::{Aes, hmac_sha256, random_bytes, sha256};
use crate::util::encoding::hex;

pub(super) use crate::util::crypto::ct_eq;

const CT_CCS: u8 = 20;
const CT_ALERT: u8 = 21;
const CT_HANDSHAKE: u8 = 22;
pub(super) const CT_APP: u8 = 23;

const HS_CLIENT_HELLO: u8 = 1;
const HS_SERVER_HELLO: u8 = 2;
const HS_HELLO_VERIFY_REQUEST: u8 = 3;
const HS_SERVER_HELLO_DONE: u8 = 14;
const HS_CLIENT_KEY_EXCHANGE: u8 = 16;
const HS_FINISHED: u8 = 20;

const DTLS12: [u8; 2] = [0xFE, 0xFD];
/// HelloVerifyRequest's version, whatever is negotiated (RFC 6347 4.2.1).
const DTLS10: [u8; 2] = [0xFE, 0xFF];
const COOKIE_LEN: usize = 16;
pub const PSK_AES_128_GCM_SHA256: u16 = 0x00A8;
const EXT_EMS: u16 = 0x0017;
const EXT_RENEGOTIATION: u16 = 0xFF01;
const SCSV_RENEGOTIATION: u16 = 0x00FF;

const ALERT_BAD_RECORD_MAC: u8 = 20;
const ALERT_HANDSHAKE_FAILURE: u8 = 40;
const ALERT_DECRYPT_ERROR: u8 = 51;
const ALERT_INTERNAL_ERROR: u8 = 80;
const ALERT_UNKNOWN_PSK_IDENTITY: u8 = 115;

/// A datagram that starts like a DTLS record (not a Relay message, whose first byte is 0xDA).
pub fn is_dtls(pkt: &[u8]) -> bool {
    pkt.len() >= 13
        && pkt.first().is_some_and(|b| (CT_CCS..=CT_APP).contains(b))
        && pkt.get(1) == Some(&0xFE)
}

/// What a datagram from an address without a session is.
#[derive(Debug, PartialEq)]
pub enum Hello {
    /// Not a ClientHello: nothing is kept or answered.
    Other,
    /// A ClientHello with this address's cookie: start a session.
    Verified,
    /// A ClientHello without it: send this HelloVerifyRequest back, and keep nothing.
    Verify(Vec<u8>),
}

fn cookie(secret: &[u8], peer: &[u8], random: &[u8; 32]) -> [u8; COOKIE_LEN] {
    let mut m = Vec::with_capacity(peer.len() + random.len());
    m.extend_from_slice(peer);
    m.extend_from_slice(random);
    let mut out = [0u8; COOKIE_LEN];
    out.copy_from_slice(&hmac_sha256(secret, &m)[..COOKIE_LEN]);
    out
}

/// The cookie exchange (RFC 6347 4.2.1), statelessly: `peer` is the sender's address
/// (any stable bytes), `secret` the relay's.
pub fn check_hello(secret: &[u8], peer: &[u8], d: &[u8]) -> Hello {
    let Some(hdr) = d.get(..13) else {
        return Hello::Other;
    };
    let (Some(&kind), Some(seq_bytes), Some(len_bytes)) =
        (hdr.first(), hdr.get(3..11), hdr.get(11..13))
    else {
        return Hello::Other;
    };
    let (Ok(seq_bytes), Ok(len_bytes)) = (
        <[u8; 8]>::try_from(seq_bytes),
        <[u8; 2]>::try_from(len_bytes),
    ) else {
        return Hello::Other;
    };
    let seq = u64::from_be_bytes(seq_bytes);
    if kind != CT_HANDSHAKE || seq >> 48 != 0 {
        return Hello::Other;
    }
    let len = u16::from_be_bytes(len_bytes) as usize;
    let Some(frag) = d.get(13..13usize.saturating_add(len)) else {
        return Hello::Other;
    };
    let Some(&(t, msg_seq, body, _)) = handshake_msgs(frag).as_ref().and_then(|m| m.first()) else {
        return Hello::Other;
    };
    if t != HS_CLIENT_HELLO {
        return Hello::Other;
    }
    let Some(hello) = ClientHello::parse(body) else {
        return Hello::Other;
    };
    let want = cookie(secret, peer, &hello.random);
    if ct_eq(&hello.cookie, &want) {
        return Hello::Verified;
    }
    let mut b = Vec::with_capacity(3 + want.len());
    b.extend_from_slice(&DTLS10);
    b.push(want.len() as u8);
    b.extend_from_slice(&want);
    let m = handshake_msg(HS_HELLO_VERIFY_REQUEST, msg_seq, &b);
    // The ClientHello's record sequence number, as RFC 6347 asks.
    let mut out = Vec::with_capacity(13 + m.len());
    out.extend_from_slice(&[CT_HANDSHAKE, DTLS10[0], DTLS10[1]]);
    out.extend_from_slice(&seq.to_be_bytes());
    out.extend_from_slice(&(m.len() as u16).to_be_bytes());
    out.extend_from_slice(&m);
    Hello::Verify(out)
}

/// TLS 1.2's PRF with SHA-256 (RFC 5246 section 5).
pub fn prf(secret: &[u8], label: &str, seed: &[u8], len: usize) -> Vec<u8> {
    let mut ls = Vec::with_capacity(label.len() + seed.len());
    ls.extend_from_slice(label.as_bytes());
    ls.extend_from_slice(seed);
    let mut out = Vec::with_capacity(len + 32);
    let mut a = hmac_sha256(secret, &ls);
    let mut m = Vec::with_capacity(a.len() + ls.len());
    while out.len() < len {
        m.clear();
        m.extend_from_slice(&a);
        m.extend_from_slice(&ls);
        out.extend_from_slice(&hmac_sha256(secret, &m));
        a = hmac_sha256(secret, &a);
    }
    out.truncate(len);
    out
}

/// The premaster secret for plain PSK (RFC 4279 section 2).
pub fn psk_premaster(psk: &[u8]) -> Vec<u8> {
    let n = (psk.len() as u16).to_be_bytes();
    let mut pms = Vec::with_capacity(4 + psk.len().saturating_mul(2));
    pms.extend_from_slice(&n);
    pms.extend(std::iter::repeat_n(0, psk.len()));
    pms.extend_from_slice(&n);
    pms.extend_from_slice(psk);
    pms
}

/// One direction's AES-128-GCM state.
pub struct Cipher {
    aes: Aes,
    salt: [u8; 4],
}

impl Cipher {
    /// `seq` is the record's epoch and sequence number (8 bytes); `header` its type and
    /// version as in the record.
    pub fn seal(&self, seq: u64, kind: u8, version: [u8; 2], data: &[u8]) -> Vec<u8> {
        let explicit = seq.to_be_bytes();
        let sealed = self.aes.gcm_seal(
            &self.nonce(&explicit),
            &aad(seq, kind, version, data.len()),
            data,
        );
        let mut out = Vec::with_capacity(8 + sealed.len());
        out.extend_from_slice(&explicit);
        out.extend_from_slice(&sealed);
        out
    }

    pub fn open(&self, seq: u64, kind: u8, version: [u8; 2], frag: &[u8]) -> Option<Vec<u8>> {
        let (explicit, rest) = frag.split_first_chunk::<8>()?;
        let len = rest.len().checked_sub(16)?;
        self.aes
            .gcm_open(&self.nonce(explicit), &aad(seq, kind, version, len), rest)
    }

    fn nonce(&self, explicit: &[u8; 8]) -> [u8; 12] {
        let mut n = [0u8; 12];
        n[..4].copy_from_slice(&self.salt);
        n[4..].copy_from_slice(explicit);
        n
    }
}

fn aad(seq: u64, kind: u8, version: [u8; 2], len: usize) -> [u8; 13] {
    let mut a = [0u8; 13];
    a[..8].copy_from_slice(&seq.to_be_bytes());
    a[8] = kind;
    a[9..11].copy_from_slice(&version);
    a[11..13].copy_from_slice(&(len as u16).to_be_bytes());
    a
}

/// Master secret -> (client write, server write) ciphers.
pub fn ciphers(
    master: &[u8],
    client_random: &[u8; 32],
    server_random: &[u8; 32],
) -> Option<(Cipher, Cipher)> {
    let mut seed = [0u8; 64];
    seed[..32].copy_from_slice(server_random);
    seed[32..].copy_from_slice(client_random);
    let kb = prf(master, "key expansion", &seed, 40);
    let c_key = kb.get(..16)?;
    let s_key = kb.get(16..32)?;
    let c_salt: [u8; 4] = kb.get(32..36)?.try_into().ok()?;
    let s_salt: [u8; 4] = kb.get(36..40)?.try_into().ok()?;
    let c = Cipher {
        aes: Aes::new(c_key)?,
        salt: c_salt,
    };
    let s = Cipher {
        aes: Aes::new(s_key)?,
        salt: s_salt,
    };
    Some((c, s))
}

/// A DTLS handshake message as one fragment (the form the transcript hashes).
pub fn handshake_msg(kind: u8, msg_seq: u16, body: &[u8]) -> Vec<u8> {
    let len = (body.len() as u32).to_be_bytes();
    let mut m = Vec::with_capacity(12 + body.len());
    m.extend_from_slice(&[kind, len[1], len[2], len[3]]);
    m.extend_from_slice(&msg_seq.to_be_bytes());
    m.extend_from_slice(&[0, 0, 0, len[1], len[2], len[3]]);
    m.extend_from_slice(body);
    m
}

/// One record from a datagram: (type, version, epoch << 48 | seq, fragment).
pub fn records(d: &[u8]) -> Vec<(u8, [u8; 2], u64, &[u8])> {
    let mut out = vec![];
    let mut at = 0;
    while let Some(hdr) = d.get(at..at + 13) {
        let Some((&kind, hdr_rest)) = hdr.split_first() else {
            break;
        };
        let Some((&version, hdr_rest)) = hdr_rest.split_first_chunk::<2>() else {
            break;
        };
        let Some((&seq_bytes, hdr_rest)) = hdr_rest.split_first_chunk::<8>() else {
            break;
        };
        let Some((&len_bytes, _)) = hdr_rest.split_first_chunk::<2>() else {
            break;
        };
        let seq = u64::from_be_bytes(seq_bytes);
        let len = u16::from_be_bytes(len_bytes) as usize;
        let Some(end) = at.checked_add(13).and_then(|v| v.checked_add(len)) else {
            break;
        };
        let Some(frag) = d.get(at + 13..end) else {
            break;
        };
        out.push((kind, version, seq, frag));
        at = end;
    }
    out
}

pub type HandshakeMsg<'a> = (u8, u16, &'a [u8], &'a [u8]);

/// Handshake messages in a record: (type, message_seq, body, whole message), or None
/// if one is fragmented or cut short.
pub fn handshake_msgs(frag: &[u8]) -> Option<Vec<HandshakeMsg<'_>>> {
    let mut out = vec![];
    let mut at = 0;
    while at < frag.len() {
        let h = frag.get(at..at + 12)?;
        let (&kind, h) = h.split_first()?;
        let (&len_b, h) = h.split_first_chunk::<3>()?;
        let (&msg_seq_b, h) = h.split_first_chunk::<2>()?;
        let (&off_b, h) = h.split_first_chunk::<3>()?;
        let (&flen_b, _) = h.split_first_chunk::<3>()?;
        let len = u32::from_be_bytes([0, len_b[0], len_b[1], len_b[2]]) as usize;
        let offset = u32::from_be_bytes([0, off_b[0], off_b[1], off_b[2]]) as usize;
        let flen = u32::from_be_bytes([0, flen_b[0], flen_b[1], flen_b[2]]) as usize;
        if offset != 0 || flen != len {
            return None;
        }
        let whole = frag.get(at..at + 12 + len)?;
        let body = whole.get(12..)?;
        out.push((kind, u16::from_be_bytes(msg_seq_b), body, whole));
        at += 12 + len;
    }
    Some(out)
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum State {
    Hello,
    KeyExchange,
    Finished,
    Open,
    Closed,
}

/// What one datagram from the client led to.
#[derive(Default)]
pub struct Received {
    /// Datagrams for the client.
    pub send: Vec<Vec<u8>>,
    /// Application data (Relay messages) from the client.
    pub data: Vec<Vec<u8>>,
    /// The handshake finished with this datagram.
    pub opened: bool,
    /// The session is over (alert, or a handshake that can't go on).
    pub closed: bool,
    /// Why, for the log.
    pub problem: Option<String>,
}

/// One client's DTLS session on the relay's socket.
pub struct Session {
    state: State,
    client_random: [u8; 32],
    server_random: [u8; 32],
    transcript: Vec<u8>,
    ems: bool,
    renegotiation: bool,
    pub identity: Vec<u8>,
    master: Vec<u8>,
    client: Option<Cipher>,
    server: Option<Cipher>,
    /// The next record sequence number per epoch.
    send_seq: [u64; 2],
    /// Our first handshake message's message_seq: the ClientHello's (1 after a cookie).
    msg_seq: u16,
    /// The client's epoch-1 records seen: the highest sequence number, and the 64 below it.
    replay_top: Option<u64>,
    replay_bits: u64,
    /// The last flight, sent again when the client repeats its own.
    flight: Option<Vec<u8>>,
    pub last_seen: Instant,
}

impl Session {
    pub fn new(now: Instant) -> Self {
        Session {
            state: State::Hello,
            client_random: [0; 32],
            server_random: [0; 32],
            transcript: vec![],
            ems: false,
            renegotiation: false,
            identity: vec![],
            master: vec![],
            client: None,
            server: None,
            send_seq: [0; 2],
            msg_seq: 0,
            replay_top: None,
            replay_bits: 0,
            flight: None,
            last_seen: now,
        }
    }

    pub fn is_open(&self) -> bool {
        self.state == State::Open
    }

    /// Whether `d` starts with a ClientHello carrying this session's `client_random`
    /// (a replay or retransmission of the handshake that opened it).
    pub fn is_own_hello(&self, d: &[u8]) -> bool {
        let Some(&(CT_HANDSHAKE, _, seq, frag)) = records(d).first() else {
            return false;
        };
        if seq >> 48 != 0 {
            return false;
        }
        let Some(&(HS_CLIENT_HELLO, _, body, _)) =
            handshake_msgs(frag).as_ref().and_then(|m| m.first())
        else {
            return false;
        };
        ClientHello::parse(body).is_some_and(|h| h.random == self.client_random)
    }

    /// Whether an authenticated epoch-1 record was seen before (or is too old to tell),
    /// and if not, notes it.
    fn replayed(&mut self, seq: u64) -> bool {
        let n = seq & 0xFFFF_FFFF_FFFF;
        match self.replay_top {
            None => {
                self.replay_top = Some(n);
                self.replay_bits = 1;
                false
            }
            Some(top) if n > top => {
                let shift = n - top;
                self.replay_bits = if shift >= 64 {
                    1
                } else {
                    self.replay_bits << shift | 1
                };
                self.replay_top = Some(n);
                false
            }
            Some(top) => {
                let back = top - n;
                if back >= 64 || self.replay_bits >> back & 1 == 1 {
                    return true;
                }
                self.replay_bits |= 1 << back;
                false
            }
        }
    }

    /// A datagram from the client. `psk_for` gives the key for a PSK identity.
    pub fn recv(
        &mut self,
        d: &[u8],
        now: Instant,
        psk_for: &dyn Fn(&[u8]) -> Option<Vec<u8>>,
    ) -> Received {
        let mut r = Received::default();
        if self.state == State::Closed {
            r.closed = true;
            return r;
        }
        self.last_seen = now;
        let mut resend = false;
        for (kind, version, seq, frag) in records(d) {
            let epoch = (seq >> 48) as u16;
            let opened = match (epoch, &self.client) {
                (1, Some(c)) => Some(c.open(seq, kind, version, frag)),
                _ => None,
            };
            let body = match (epoch, opened) {
                (0, _) => frag.to_vec(),
                (1, Some(o)) => match o {
                    Some(_) if self.replayed(seq) => continue,
                    Some(b) => b,
                    // The first encrypted record is the client's Finished: if it doesn't
                    // open, the two sides derived different keys.
                    None if self.state == State::Finished => {
                        self.fail(
                            &mut r,
                            ALERT_BAD_RECORD_MAC,
                            "the client's Finished doesn't decrypt (wrong PSK?)".into(),
                        );
                        return r;
                    }
                    None => continue,
                },
                _ => continue,
            };
            // Our epoch-0 records number on from the client's ClientHello: after a cookie
            // exchange the HelloVerifyRequest took that number, and a client drops a
            // record numbered like one it has had (RFC 6347 4.2.1). Leave room for our
            // ServerHello, ServerHelloDone, and ChangeCipherSpec without overflowing 48 bits.
            if epoch == 0 && self.state == State::Hello {
                let n = seq & 0xFFFF_FFFF_FFFF;
                if n <= 0xFFFF_FFFF_FFF0 {
                    self.send_seq[0] = self.send_seq[0].max(n);
                }
            }
            match kind {
                CT_HANDSHAKE => {
                    let Some(msgs) = handshake_msgs(&body) else {
                        r.problem = Some("a fragmented handshake message (not handled)".into());
                        continue;
                    };
                    for (t, ms, b, whole) in msgs {
                        if self.handshake((t, ms, epoch, b, whole), psk_for, &mut r, &mut resend) {
                            return r;
                        }
                    }
                }
                CT_APP if self.state == State::Open && epoch == 1 => r.data.push(body),
                // Once open, an alert counts only if it's sealed: a plain one could be anyone's.
                CT_ALERT if self.state != State::Open || epoch == 1 => {
                    // close_notify, or any fatal alert, ends the session.
                    if let (Some(&level), Some(&desc)) = (body.first(), body.get(1))
                        && (desc == 0 || level == 2)
                    {
                        r.problem = Some(format!("the client sent alert {desc} (level {level})"));
                        self.state = State::Closed;
                        r.closed = true;
                        return r;
                    }
                }
                // ChangeCipherSpec: the client's next records are epoch 1.
                _ => {}
            }
        }
        if resend
            && r.send.is_empty()
            && let Some(f) = &self.flight
        {
            r.send.push(f.clone());
        }
        r
    }

    /// One handshake message. Returns true when the session ended.
    fn handshake(
        &mut self,
        (kind, msg_seq, epoch, body, whole): (u8, u16, u16, &[u8], &[u8]),
        psk_for: &dyn Fn(&[u8]) -> Option<Vec<u8>>,
        r: &mut Received,
        resend: &mut bool,
    ) -> bool {
        match (kind, self.state) {
            (HS_CLIENT_HELLO, _) if epoch == 0 => {
                if self.state == State::Open {
                    // Once open, a plain ClientHello could be anyone's: a real reconnect
                    // proves its address through `check_hello` and starts a new Session.
                    return false;
                }
                let Some(hello) = ClientHello::parse(body) else {
                    if self.state != State::Hello {
                        return false;
                    }
                    return self.fail(
                        r,
                        ALERT_HANDSHAKE_FAILURE,
                        "an unreadable ClientHello".into(),
                    );
                };
                if self.state != State::Hello {
                    if hello.random == self.client_random {
                        *resend = true;
                        return false;
                    }
                    // A new handshake from the same address: the game reconnected.
                    *self = Session::new(self.last_seen);
                }
                if msg_seq > u16::MAX - 2 {
                    return self.fail(
                        r,
                        ALERT_HANDSHAKE_FAILURE,
                        "ClientHello message_seq out of range".into(),
                    );
                }
                if !hello.suites.contains(&PSK_AES_128_GCM_SHA256) {
                    let offered: Vec<String> =
                        hello.suites.iter().map(|s| format!("{s:04x}")).collect();
                    return self.fail(
                        r,
                        ALERT_HANDSHAKE_FAILURE,
                        format!(
                            "the client doesn't offer TLS_PSK_WITH_AES_128_GCM_SHA256 (offers {})",
                            offered.join(" ")
                        ),
                    );
                }
                self.client_random = hello.random;
                self.msg_seq = msg_seq;
                self.server_random = [0u8; 32];
                let rand = random_bytes(32);
                for (dst, src) in self.server_random.iter_mut().zip(&rand) {
                    *dst = *src;
                }
                self.ems = hello.extensions.contains(&EXT_EMS);
                self.renegotiation = hello.extensions.contains(&EXT_RENEGOTIATION)
                    || hello.suites.contains(&SCSV_RENEGOTIATION);
                self.transcript.extend_from_slice(whole);

                let mut sh = DTLS12.to_vec();
                sh.extend_from_slice(&self.server_random);
                sh.push(0); // no session id: no resumption
                sh.extend_from_slice(&PSK_AES_128_GCM_SHA256.to_be_bytes());
                sh.push(0); // no compression
                let mut ext = vec![];
                if self.renegotiation {
                    ext.extend_from_slice(&EXT_RENEGOTIATION.to_be_bytes());
                    ext.extend_from_slice(&[0, 1, 0]);
                }
                if self.ems {
                    ext.extend_from_slice(&EXT_EMS.to_be_bytes());
                    ext.extend_from_slice(&[0, 0]);
                }
                if !ext.is_empty() {
                    sh.extend_from_slice(&(ext.len() as u16).to_be_bytes());
                    sh.extend_from_slice(&ext);
                }
                let sh = handshake_msg(HS_SERVER_HELLO, self.msg_seq, &sh);
                let done = handshake_msg(HS_SERVER_HELLO_DONE, self.msg_seq + 1, &[]);
                self.transcript.extend_from_slice(&sh);
                self.transcript.extend_from_slice(&done);
                let mut flight = self.record(CT_HANDSHAKE, 0, &sh);
                flight.extend_from_slice(&self.record(CT_HANDSHAKE, 0, &done));
                self.flight = Some(flight.clone());
                r.send.push(flight);
                self.state = State::KeyExchange;
                false
            }
            (HS_CLIENT_KEY_EXCHANGE, State::KeyExchange) if epoch == 0 => {
                let n = body
                    .split_first_chunk::<2>()
                    .map(|(&b, _)| u16::from_be_bytes(b) as usize)
                    .unwrap_or(usize::MAX);
                let Some(identity) = body.get(2..2usize.saturating_add(n)) else {
                    return self.fail(
                        r,
                        ALERT_HANDSHAKE_FAILURE,
                        "an unreadable ClientKeyExchange".into(),
                    );
                };
                let Some(psk) = psk_for(identity) else {
                    return self.fail(
                        r,
                        ALERT_UNKNOWN_PSK_IDENTITY,
                        format!("unknown PSK identity {}", hex(identity)),
                    );
                };
                self.identity = identity.to_vec();
                self.transcript.extend_from_slice(whole);
                let pms = psk_premaster(&psk);
                self.master = if self.ems {
                    prf(
                        &pms,
                        "extended master secret",
                        &sha256(&self.transcript),
                        48,
                    )
                } else {
                    let mut seed = [0u8; 64];
                    seed[..32].copy_from_slice(&self.client_random);
                    seed[32..].copy_from_slice(&self.server_random);
                    prf(&pms, "master secret", &seed, 48)
                };
                let Some((c, s)) = ciphers(&self.master, &self.client_random, &self.server_random)
                else {
                    return self.fail(r, ALERT_INTERNAL_ERROR, "cipher setup failed".into());
                };
                self.client = Some(c);
                self.server = Some(s);
                self.state = State::Finished;
                false
            }
            (HS_FINISHED, State::Finished) if epoch == 1 => {
                let want = prf(
                    &self.master,
                    "client finished",
                    &sha256(&self.transcript),
                    12,
                );
                let ok = ct_eq(body, &want);
                if !ok {
                    return self.fail(
                        r,
                        ALERT_DECRYPT_ERROR,
                        "the client's Finished doesn't match (wrong PSK?)".into(),
                    );
                }
                self.transcript.extend_from_slice(whole);
                let verify = prf(
                    &self.master,
                    "server finished",
                    &sha256(&self.transcript),
                    12,
                );
                let fin = handshake_msg(HS_FINISHED, self.msg_seq + 2, &verify);
                let mut flight = self.record(CT_CCS, 0, &[1]);
                flight.extend_from_slice(&self.record(CT_HANDSHAKE, 1, &fin));
                self.flight = Some(flight.clone());
                r.send.push(flight);
                self.state = State::Open;
                r.opened = true;
                false
            }
            // The client's last flight again: ours was lost.
            (HS_CLIENT_KEY_EXCHANGE | HS_FINISHED, State::Open) => {
                *resend = true;
                false
            }
            _ => false,
        }
    }

    fn fail(&mut self, r: &mut Received, alert: u8, why: String) -> bool {
        let epoch = if self.state == State::Open { 1 } else { 0 };
        r.send.push(self.record(CT_ALERT, epoch, &[2, alert]));
        r.problem = Some(why);
        r.closed = true;
        self.state = State::Closed;
        true
    }

    /// A record from the server in `epoch` (1 is encrypted).
    fn record(&mut self, kind: u8, epoch: u16, data: &[u8]) -> Vec<u8> {
        let e = epoch as usize;
        let send_seq = self.send_seq.get_mut(e);
        let seq = match send_seq {
            Some(counter) => {
                let s = (epoch as u64) << 48 | (*counter & 0xFFFF_FFFF_FFFF);
                *counter = counter.wrapping_add(1) & 0xFFFF_FFFF_FFFF;
                s
            }
            None => (epoch as u64) << 48,
        };
        let frag = match (epoch, &self.server) {
            (1, Some(s)) => s.seal(seq, kind, DTLS12, data),
            _ => data.to_vec(),
        };
        let mut out = Vec::with_capacity(13 + frag.len());
        out.extend_from_slice(&[kind, DTLS12[0], DTLS12[1]]);
        out.extend_from_slice(&seq.to_be_bytes());
        out.extend_from_slice(&(frag.len() as u16).to_be_bytes());
        out.extend_from_slice(&frag);
        out
    }

    /// Application data for the client, once open (at most RFC 6347's 16 KiB plaintext limit).
    pub fn seal(&mut self, data: &[u8]) -> Option<Vec<u8>> {
        if !self.is_open() || data.len() > 16_384 || self.send_seq[1] >= 0xFFFF_FFFF_FFFF {
            return None;
        }
        Some(self.record(CT_APP, 1, data))
    }
}

struct ClientHello {
    random: [u8; 32],
    cookie: Vec<u8>,
    suites: Vec<u16>,
    extensions: Vec<u16>,
}

impl ClientHello {
    fn parse(b: &[u8]) -> Option<Self> {
        let random: [u8; 32] = b.get(2..34)?.try_into().ok()?;
        let mut at = 34;
        let sid = *b.get(at)? as usize;
        at += 1 + sid;
        let n = *b.get(at)? as usize;
        let cookie = b.get(at + 1..at + 1 + n)?.to_vec();
        at += 1 + n;
        let n = u16::from_be_bytes(b.get(at..at + 2)?.try_into().ok()?) as usize;
        if !n.is_multiple_of(2) {
            return None;
        }
        let suites = b
            .get(at + 2..at + 2 + n)?
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        at += 2 + n;
        let comp = *b.get(at)? as usize;
        at += 1 + comp;
        let mut extensions = vec![];
        if let Some(l) = b.get(at..at + 2).and_then(|s| <[u8; 2]>::try_from(s).ok()) {
            let end = (at + 2 + u16::from_be_bytes(l) as usize).min(b.len());
            at += 2;
            while at + 4 <= end
                && let Some(ext) = b.get(at..at + 4).and_then(|s| <[u8; 4]>::try_from(s).ok())
            {
                extensions.push(u16::from_be_bytes([ext[0], ext[1]]));
                at += 4 + u16::from_be_bytes([ext[2], ext[3]]) as usize;
            }
        }
        Some(ClientHello {
            random,
            cookie,
            suites,
            extensions,
        })
    }
}

/// A DTLS-PSK client, enough to drive the server in tests.
#[cfg(test)]
pub mod client;

#[cfg(test)]
mod tests;
