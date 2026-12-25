//! Zero-dependency RFC 8446 TLS 1.3 server for Companion Screen HTTPS/WSS.
//!
//! Uses PeerParty's existing workspace cryptography (`x25519-dalek`, `ed25519-dalek`,
//! `chacha20poly1305`, `sha2`, `hkdf`, `hmac`) with `TLS_CHACHA20_POLY1305_SHA256`
//! (`0x1303`), `X25519` (`0x001d`), and a self-signed `Ed25519` X.509 v3 certificate
//! carrying IP/DNS Subject Alternative Names for the host's LAN interfaces.
//!
//! Because Chrome 137+, Safari 17+, and Firefox 129+ all support TLS 1.3 with Ed25519
//! leaf certificates and `TLS_CHACHA20_POLY1305_SHA256`, this unlocks browser Secure
//! Context APIs (`WebGPU`, `WebCodecs`, `Gamepad API`, `Screen Wake Lock`, `Pointer Lock`)
//! across Windows and Linux/SteamOS with zero external TLS crates or OS DLL imports.

mod cert;
#[cfg(test)]
mod tests;

use cert::build_ed25519_x509_cert;

use std::io::{self, Read, Write};
use std::net::Ipv4Addr;

use chacha20poly1305::aead::{AeadInPlace, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Nonce, Tag};
use ed25519_dalek::{Signer, SigningKey};
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use x25519_dalek::{PublicKey as X25519Public, StaticSecret};
use zeroize::Zeroize;

const CIPHER_CHACHA20_POLY1305_SHA256: u16 = 0x1303;
const GROUP_X25519: u16 = 0x001D;
const SIG_ED25519: u16 = 0x0807;
const TLS_1_3_VERSION: u16 = 0x0304;

const REC_CHANGE_CIPHER_SPEC: u8 = 20;
const REC_ALERT: u8 = 21;
const REC_HANDSHAKE: u8 = 22;
const REC_APP_DATA: u8 = 23;

const HS_CLIENT_HELLO: u8 = 1;
const HS_SERVER_HELLO: u8 = 2;
const HS_ENCRYPTED_EXTENSIONS: u8 = 8;
const HS_CERTIFICATE: u8 = 11;
const HS_CERTIFICATE_VERIFY: u8 = 15;
const HS_FINISHED: u8 = 20;

const MAX_RECORD_PLAINTEXT: usize = 16_384;
const MAX_HANDSHAKE_LEN: usize = 65_536;

/// Ephemeral self-signed Ed25519 certificate and signing key shared by a `CompanionServer`.
#[derive(Clone)]
pub struct SelfSignedIdentity {
    signing_key: SigningKey,
    cert_der: Vec<u8>,
}

impl SelfSignedIdentity {
    /// Generates a fresh Ed25519 key pair and self-signed X.509 v3 DER certificate
    /// covering `localhost`, `127.0.0.1`, and all provided LAN IPv4 addresses.
    pub fn generate(lan_ips: &[Ipv4Addr]) -> Self {
        let seed = peerparty_base::random_array::<32>();
        let signing_key = SigningKey::from_bytes(&seed);
        let pub_bytes = signing_key.verifying_key().to_bytes();
        let cert_der = build_ed25519_x509_cert(&signing_key, &pub_bytes, lan_ips);
        Self {
            signing_key,
            cert_der,
        }
    }

    /// Returns the raw DER-encoded X.509 v3 certificate bytes.
    pub fn cert_der(&self) -> &[u8] {
        &self.cert_der
    }
}

/// Encrypted record-layer direction state.
struct TrafficCipher {
    cipher: ChaCha20Poly1305,
    iv: [u8; 12],
    seq: u64,
}

impl Drop for TrafficCipher {
    fn drop(&mut self) {
        self.iv.zeroize();
    }
}

impl TrafficCipher {
    fn from_secret(secret: &[u8; 32]) -> Self {
        let mut key = [0u8; 32];
        let mut iv = [0u8; 12];
        hkdf_expand_label(secret, b"key", b"", &mut key);
        hkdf_expand_label(secret, b"iv", b"", &mut iv);
        let cipher = ChaCha20Poly1305::new((&key).into());
        key.zeroize();
        Self { cipher, iv, seq: 0 }
    }

    fn next_nonce(&mut self) -> io::Result<[u8; 12]> {
        if self.seq == u64::MAX {
            return Err(io::Error::other("tls13 sequence overflow"));
        }
        let mut nonce = self.iv;
        let seq_be = self.seq.to_be_bytes();
        for i in 0..8 {
            nonce[4 + i] ^= seq_be[i];
        }
        self.seq += 1;
        Ok(nonce)
    }

    fn encrypt_record(
        &mut self,
        inner_type: u8,
        plaintext: &[u8],
        out: &mut Vec<u8>,
    ) -> io::Result<()> {
        let nonce = self.next_nonce()?;
        let cipher_len = plaintext.len() + 1 + 16;
        let hdr = [
            REC_APP_DATA,
            0x03,
            0x03,
            (cipher_len >> 8) as u8,
            (cipher_len & 0xFF) as u8,
        ];
        out.clear();
        out.reserve(5 + cipher_len);
        out.extend_from_slice(&hdr);
        let body_start = out.len();
        out.extend_from_slice(plaintext);
        out.push(inner_type);
        let tag = self
            .cipher
            .encrypt_in_place_detached(Nonce::from_slice(&nonce), &hdr, &mut out[body_start..])
            .map_err(|_| io::Error::other("tls13 encrypt failed"))?;
        out.extend_from_slice(tag.as_slice());
        Ok(())
    }

    fn decrypt_record(&mut self, hdr: &[u8; 5], payload: &mut [u8]) -> io::Result<(u8, usize)> {
        if payload.len() < 17 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "tls13 record too short",
            ));
        }
        let nonce = self.next_nonce()?;
        let ct_len = payload.len() - 16;
        let mut tag_bytes = [0u8; 16];
        tag_bytes.copy_from_slice(&payload[ct_len..]);
        let tag = Tag::from_slice(&tag_bytes);
        self.cipher
            .decrypt_in_place_detached(Nonce::from_slice(&nonce), hdr, &mut payload[..ct_len], tag)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "tls13 bad record mac"))?;
        // Strip trailing zero padding per RFC 8446 Â§5.4 to find inner ContentType.
        let mut end = ct_len;
        while end > 0 && payload[end - 1] == 0 {
            end -= 1;
        }
        if end == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "tls13 missing inner content type",
            ));
        }
        let inner_type = payload[end - 1];
        Ok((inner_type, end - 1))
    }
}

/// Active RFC 8446 TLS 1.3 server stream wrapping an underlying byte transport.
pub struct TlsServerStream<S> {
    inner: S,
    read_cipher: TrafficCipher,
    write_cipher: TrafficCipher,
    read_buf: Vec<u8>,
    read_pos: usize,
    write_scratch: Vec<u8>,
    eof: bool,
}

impl<S: Read + Write> TlsServerStream<S> {
    /// Performs an RFC 8446 TLS 1.3 server handshake over `inner`.
    pub fn accept(mut inner: S, identity: &SelfSignedIdentity) -> io::Result<Self> {
        let mut transcript = Sha256::new();

        // 1. Read ClientHello handshake message.
        let ch_msg = read_plaintext_handshake(&mut inner)?;
        if ch_msg.first().copied() != Some(HS_CLIENT_HELLO) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "expected TLS ClientHello",
            ));
        }
        let parsed = parse_client_hello(&ch_msg[4..])?;
        transcript.update(&ch_msg);

        // 2. X25519 ephemeral key exchange.
        let server_secret = StaticSecret::from(peerparty_base::random_array::<32>());
        let server_public = X25519Public::from(&server_secret);
        let client_public = X25519Public::from(parsed.x25519_key);
        let shared = server_secret.diffie_hellman(&client_public);
        let mut shared_bytes = shared.to_bytes();

        // 3. Build and send ServerHello + middlebox CCS.
        let sh_msg = build_server_hello(&parsed.session_id, server_public.as_bytes());
        transcript.update(&sh_msg);
        let sh_hash: [u8; 32] = transcript.clone().finalize().into();

        // Derive handshake secrets (RFC 8446 Â§7.1).
        let zero32 = [0u8; 32];
        let early_secret = hkdf_extract(&zero32, &zero32);
        let empty_hash: [u8; 32] = Sha256::digest([]).into();
        let mut derived = [0u8; 32];
        hkdf_expand_label(&early_secret, b"derived", &empty_hash, &mut derived);
        let handshake_secret = hkdf_extract(&derived, &shared_bytes);
        shared_bytes.zeroize();

        let mut c_hs_secret = [0u8; 32];
        let mut s_hs_secret = [0u8; 32];
        hkdf_expand_label(
            &handshake_secret,
            b"c hs traffic",
            &sh_hash,
            &mut c_hs_secret,
        );
        hkdf_expand_label(
            &handshake_secret,
            b"s hs traffic",
            &sh_hash,
            &mut s_hs_secret,
        );

        let mut s_hs_cipher = TrafficCipher::from_secret(&s_hs_secret);
        let mut c_hs_cipher = TrafficCipher::from_secret(&c_hs_secret);

        // Build EncryptedExtensions, Certificate, CertificateVerify, Finished.
        let ee_msg = build_encrypted_extensions();
        let cert_msg = build_certificate_msg(&identity.cert_der);
        transcript.update(&ee_msg);
        transcript.update(&cert_msg);
        let cert_hash: [u8; 32] = transcript.clone().finalize().into();
        let cv_msg = build_certificate_verify(&identity.signing_key, &cert_hash);
        transcript.update(&cv_msg);
        let cv_hash: [u8; 32] = transcript.clone().finalize().into();
        let fin_msg = build_finished(&s_hs_secret, &cv_hash)?;
        transcript.update(&fin_msg);
        let server_fin_hash: [u8; 32] = transcript.clone().finalize().into();

        // Derive application traffic secrets.
        hkdf_expand_label(&handshake_secret, b"derived", &empty_hash, &mut derived);
        let master_secret = hkdf_extract(&derived, &zero32);
        let mut c_ap_secret = [0u8; 32];
        let mut s_ap_secret = [0u8; 32];
        hkdf_expand_label(
            &master_secret,
            b"c ap traffic",
            &server_fin_hash,
            &mut c_ap_secret,
        );
        hkdf_expand_label(
            &master_secret,
            b"s ap traffic",
            &server_fin_hash,
            &mut s_ap_secret,
        );

        // Flush ServerHello + CCS + encrypted handshake flight in one coalesced buffer.
        let mut flight = Vec::with_capacity(sh_msg.len() + cert_msg.len() + 256);
        write_plaintext_record(REC_HANDSHAKE, &sh_msg, &mut flight);
        // Middlebox compatibility dummy ChangeCipherSpec (RFC 8446 Â§D.4).
        flight.extend_from_slice(&[REC_CHANGE_CIPHER_SPEC, 0x03, 0x03, 0x00, 0x01, 0x01]);

        let mut hs_plain =
            Vec::with_capacity(ee_msg.len() + cert_msg.len() + cv_msg.len() + fin_msg.len());
        hs_plain.extend_from_slice(&ee_msg);
        hs_plain.extend_from_slice(&cert_msg);
        hs_plain.extend_from_slice(&cv_msg);
        hs_plain.extend_from_slice(&fin_msg);

        let mut enc_rec = Vec::new();
        for chunk in hs_plain.chunks(MAX_RECORD_PLAINTEXT) {
            s_hs_cipher.encrypt_record(REC_HANDSHAKE, chunk, &mut enc_rec)?;
            flight.extend_from_slice(&enc_rec);
        }
        inner.write_all(&flight)?;
        inner.flush()?;

        // 4. Read client Finished (skipping optional client ChangeCipherSpec).
        let client_fin = read_encrypted_client_finished(&mut inner, &mut c_hs_cipher)?;
        let expected_cfin = compute_finished_verify_data(&c_hs_secret, &server_fin_hash)?;
        if client_fin.len() != 36
            || client_fin[0] != HS_FINISHED
            || !constant_time_eq(&client_fin[4..36], &expected_cfin)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "tls13 client Finished verification failed",
            ));
        }

        let read_cipher = TrafficCipher::from_secret(&c_ap_secret);
        let write_cipher = TrafficCipher::from_secret(&s_ap_secret);
        c_hs_secret.zeroize();
        s_hs_secret.zeroize();
        c_ap_secret.zeroize();
        s_ap_secret.zeroize();
        derived.zeroize();

        Ok(Self {
            inner,
            read_cipher,
            write_cipher,
            read_buf: Vec::new(),
            read_pos: 0,
            write_scratch: Vec::with_capacity(4096),
            eof: false,
        })
    }

    /// Consumes the wrapper and returns the inner stream.
    pub fn into_inner(self) -> S {
        self.inner
    }

    /// Returns a shared reference to the underlying stream.
    pub fn get_ref(&self) -> &S {
        &self.inner
    }

    fn fill_read_buf(&mut self) -> io::Result<usize> {
        loop {
            if self.eof {
                return Ok(0);
            }
            let mut hdr = [0u8; 5];
            if !read_exact_or_eof(&mut self.inner, &mut hdr)? {
                self.eof = true;
                return Ok(0);
            }
            let rec_type = hdr[0];
            let rec_len = u16::from_be_bytes([hdr[3], hdr[4]]) as usize;
            if rec_len > MAX_RECORD_PLAINTEXT + 256 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "tls13 record exceeds max size",
                ));
            }
            let mut payload = vec![0u8; rec_len];
            self.inner.read_exact(&mut payload)?;

            if rec_type == REC_CHANGE_CIPHER_SPEC {
                continue;
            }
            if rec_type == REC_ALERT {
                self.eof = true;
                return Ok(0);
            }
            if rec_type != REC_APP_DATA {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "unexpected non-appdata tls13 record",
                ));
            }
            let (inner_type, plain_len) = self.read_cipher.decrypt_record(&hdr, &mut payload)?;
            match inner_type {
                REC_APP_DATA => {
                    if plain_len == 0 {
                        continue;
                    }
                    self.read_buf.clear();
                    self.read_buf.extend_from_slice(&payload[..plain_len]);
                    self.read_pos = 0;
                    return Ok(plain_len);
                }
                REC_HANDSHAKE => {
                    // Post-handshake messages (e.g., KeyUpdate / NewSessionTicket): ignore safely.
                    continue;
                }
                REC_ALERT => {
                    self.eof = true;
                    return Ok(0);
                }
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "unexpected inner tls13 content type",
                    ));
                }
            }
        }
    }
}

impl<S: Read + Write> Read for TlsServerStream<S> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.read_pos >= self.read_buf.len() && self.fill_read_buf()? == 0 {
            return Ok(0);
        }
        let avail = &self.read_buf[self.read_pos..];
        let n = avail.len().min(buf.len());
        buf[..n].copy_from_slice(&avail[..n]);
        self.read_pos += n;
        Ok(n)
    }
}

impl<S: Read + Write> Write for TlsServerStream<S> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let chunk_len = buf.len().min(MAX_RECORD_PLAINTEXT);
        self.write_cipher.encrypt_record(
            REC_APP_DATA,
            &buf[..chunk_len],
            &mut self.write_scratch,
        )?;
        self.inner.write_all(&self.write_scratch)?;
        Ok(chunk_len)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// Either a plain TCP stream or an RFC 8446 TLS 1.3 wrapped TCP stream, multiplexed on one port.
pub enum MaybeTlsStream<S> {
    /// Plain HTTP / WebSocket connection.
    Plain(S),
    /// Encrypted HTTPS / WSS connection (TLS 1.3).
    Tls(Box<TlsServerStream<S>>),
}

impl<S: Read + Write> MaybeTlsStream<S> {
    /// Returns `true` when this connection is protected by TLS 1.3.
    pub fn is_tls(&self) -> bool {
        matches!(self, MaybeTlsStream::Tls(_))
    }

    /// Returns a reference to the underlying stream.
    pub fn get_ref(&self) -> &S {
        match self {
            MaybeTlsStream::Plain(s) => s,
            MaybeTlsStream::Tls(t) => t.get_ref(),
        }
    }
}

impl<S: Read + Write> Read for MaybeTlsStream<S> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            MaybeTlsStream::Plain(s) => s.read(buf),
            MaybeTlsStream::Tls(t) => t.read(buf),
        }
    }
}

impl<S: Read + Write> Write for MaybeTlsStream<S> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            MaybeTlsStream::Plain(s) => s.write(buf),
            MaybeTlsStream::Tls(t) => t.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            MaybeTlsStream::Plain(s) => s.flush(),
            MaybeTlsStream::Tls(t) => t.flush(),
        }
    }
}

/// Constant-time byte slice equality for secrets, tokens, and MAC verification.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

// --- Handshake parsing & construction ---------------------------------------------------

struct ParsedClientHello {
    session_id: Vec<u8>,
    x25519_key: [u8; 32],
}

fn read_exact_or_eof<R: Read>(r: &mut R, buf: &mut [u8]) -> io::Result<bool> {
    let mut read = 0;
    while read < buf.len() {
        match r.read(&mut buf[read..]) {
            Ok(0) => {
                if read == 0 {
                    return Ok(false);
                }
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated tls record header",
                ));
            }
            Ok(n) => read += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(true)
}

fn read_plaintext_handshake<R: Read>(r: &mut R) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut expected_total: Option<usize> = None;
    loop {
        let mut hdr = [0u8; 5];
        r.read_exact(&mut hdr)?;
        if hdr[0] != REC_HANDSHAKE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "expected TLS handshake record",
            ));
        }
        let len = u16::from_be_bytes([hdr[3], hdr[4]]) as usize;
        if out.len() + len > MAX_HANDSHAKE_LEN {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "ClientHello too large",
            ));
        }
        let start = out.len();
        out.resize(start + len, 0);
        r.read_exact(&mut out[start..])?;
        if expected_total.is_none() && out.len() >= 4 {
            let hs_len = ((out[1] as usize) << 16) | ((out[2] as usize) << 8) | (out[3] as usize);
            if hs_len + 4 > MAX_HANDSHAKE_LEN {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "ClientHello body too large",
                ));
            }
            expected_total = Some(hs_len + 4);
        }
        if let Some(total) = expected_total
            && out.len() >= total
        {
            out.truncate(total);
            return Ok(out);
        }
    }
}

fn read_encrypted_client_finished<R: Read>(
    r: &mut R,
    c_hs_cipher: &mut TrafficCipher,
) -> io::Result<Vec<u8>> {
    let mut hs_buf = Vec::new();
    loop {
        let mut hdr = [0u8; 5];
        r.read_exact(&mut hdr)?;
        let len = u16::from_be_bytes([hdr[3], hdr[4]]) as usize;
        if len > MAX_RECORD_PLAINTEXT + 256 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "client handshake record too large",
            ));
        }
        let mut payload = vec![0u8; len];
        r.read_exact(&mut payload)?;
        if hdr[0] == REC_CHANGE_CIPHER_SPEC {
            continue;
        }
        if hdr[0] == REC_ALERT {
            return Err(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                "client sent TLS alert during handshake",
            ));
        }
        if hdr[0] != REC_APP_DATA {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unexpected record while awaiting client Finished",
            ));
        }
        let (inner_type, plain_len) = c_hs_cipher.decrypt_record(&hdr, &mut payload)?;
        if inner_type == REC_ALERT {
            return Err(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                "client sent encrypted TLS alert",
            ));
        }
        if inner_type != REC_HANDSHAKE {
            continue;
        }
        hs_buf.extend_from_slice(&payload[..plain_len]);
        if hs_buf.len() >= 4 {
            let need = 4
                + (((hs_buf[1] as usize) << 16) | ((hs_buf[2] as usize) << 8) | hs_buf[3] as usize);
            if hs_buf.len() >= need {
                hs_buf.truncate(need);
                return Ok(hs_buf);
            }
        }
    }
}

fn parse_client_hello(body: &[u8]) -> io::Result<ParsedClientHello> {
    let inv = |msg: &str| io::Error::new(io::ErrorKind::InvalidData, msg);
    // legacy_version(2) + random(32) + sid_len(1)
    if body.len() < 35 {
        return Err(inv("ClientHello truncated"));
    }
    let mut pos = 34;
    let sid_len = body[pos] as usize;
    pos += 1;
    if pos + sid_len + 2 > body.len() {
        return Err(inv("ClientHello session_id truncated"));
    }
    let session_id = body[pos..pos + sid_len].to_vec();
    pos += sid_len;

    let cs_len = u16::from_be_bytes([body[pos], body[pos + 1]]) as usize;
    pos += 2;
    if pos + cs_len + 1 > body.len() || cs_len % 2 != 0 {
        return Err(inv("ClientHello cipher_suites invalid"));
    }
    let mut supports_chacha = false;
    for chunk in body[pos..pos + cs_len].as_chunks::<2>().0 {
        if u16::from_be_bytes([chunk[0], chunk[1]]) == CIPHER_CHACHA20_POLY1305_SHA256 {
            supports_chacha = true;
            break;
        }
    }
    if !supports_chacha {
        return Err(inv("client does not offer TLS_CHACHA20_POLY1305_SHA256"));
    }
    pos += cs_len;

    let comp_len = body[pos] as usize;
    pos += 1 + comp_len;
    if pos + 2 > body.len() {
        return Err(inv("ClientHello extensions missing"));
    }
    let ext_total = u16::from_be_bytes([body[pos], body[pos + 1]]) as usize;
    pos += 2;
    if pos + ext_total > body.len() {
        return Err(inv("ClientHello extensions truncated"));
    }
    let ext_end = pos + ext_total;

    let mut supports_tls13 = false;
    let mut x25519_key: Option<[u8; 32]> = None;

    while pos + 4 <= ext_end {
        let etype = u16::from_be_bytes([body[pos], body[pos + 1]]);
        let elen = u16::from_be_bytes([body[pos + 2], body[pos + 3]]) as usize;
        pos += 4;
        if pos + elen > ext_end {
            return Err(inv("ClientHello extension truncated"));
        }
        let edata = &body[pos..pos + elen];
        pos += elen;

        match etype {
            // supported_versions (43)
            0x002B if !edata.is_empty() => {
                let vlen = edata[0] as usize;
                if vlen < edata.len() {
                    for v in edata[1..1 + vlen].as_chunks::<2>().0 {
                        if u16::from_be_bytes([v[0], v[1]]) == TLS_1_3_VERSION {
                            supports_tls13 = true;
                        }
                    }
                }
            }
            // key_share (51)
            0x0033 if edata.len() >= 2 => {
                let klen = u16::from_be_bytes([edata[0], edata[1]]) as usize;
                let mut kp = 2;
                let key_end = (2 + klen).min(edata.len());
                while kp + 4 <= key_end {
                    let group = u16::from_be_bytes([edata[kp], edata[kp + 1]]);
                    let glen = u16::from_be_bytes([edata[kp + 2], edata[kp + 3]]) as usize;
                    kp += 4;
                    if kp + glen > key_end {
                        break;
                    }
                    if group == GROUP_X25519 && glen == 32 {
                        let mut k = [0u8; 32];
                        k.copy_from_slice(&edata[kp..kp + 32]);
                        x25519_key = Some(k);
                    }
                    kp += glen;
                }
            }
            _ => {}
        }
    }

    if !supports_tls13 {
        return Err(inv("client does not support TLS 1.3"));
    }
    let Some(x25519_key) = x25519_key else {
        return Err(inv("client did not offer X25519 key_share"));
    };
    Ok(ParsedClientHello {
        session_id,
        x25519_key,
    })
}

fn wrap_handshake(hs_type: u8, body: &[u8]) -> Vec<u8> {
    let len = body.len();
    let mut out = Vec::with_capacity(4 + len);
    out.push(hs_type);
    out.push(((len >> 16) & 0xFF) as u8);
    out.push(((len >> 8) & 0xFF) as u8);
    out.push((len & 0xFF) as u8);
    out.extend_from_slice(body);
    out
}

fn write_plaintext_record(rec_type: u8, body: &[u8], out: &mut Vec<u8>) {
    out.push(rec_type);
    out.extend_from_slice(&[0x03, 0x03]);
    out.extend_from_slice(&(body.len() as u16).to_be_bytes());
    out.extend_from_slice(body);
}

fn build_server_hello(session_id: &[u8], x25519_pub: &[u8; 32]) -> Vec<u8> {
    let mut body = Vec::with_capacity(128);
    // legacy_version = TLS 1.2 (0x0303)
    body.extend_from_slice(&[0x03, 0x03]);
    // server random (32 bytes)
    body.extend_from_slice(&peerparty_base::random_array::<32>());
    // legacy_session_id_echo
    body.push(session_id.len() as u8);
    body.extend_from_slice(session_id);
    // cipher_suite = TLS_CHACHA20_POLY1305_SHA256
    body.extend_from_slice(&CIPHER_CHACHA20_POLY1305_SHA256.to_be_bytes());
    // legacy_compression_method = 0
    body.push(0);

    // Extensions: supported_versions (0x002b) + key_share (0x0033)
    let mut exts = Vec::with_capacity(46);
    exts.extend_from_slice(&[0x00, 0x2B, 0x00, 0x02, 0x03, 0x04]);
    exts.extend_from_slice(&[0x00, 0x33, 0x00, 0x24]); // 2 + 2 + 32 = 36
    exts.extend_from_slice(&GROUP_X25519.to_be_bytes());
    exts.extend_from_slice(&32u16.to_be_bytes());
    exts.extend_from_slice(x25519_pub);

    body.extend_from_slice(&(exts.len() as u16).to_be_bytes());
    body.extend_from_slice(&exts);
    wrap_handshake(HS_SERVER_HELLO, &body)
}

fn build_encrypted_extensions() -> Vec<u8> {
    // Empty extensions list (length 0).
    wrap_handshake(HS_ENCRYPTED_EXTENSIONS, &[0x00, 0x00])
}

fn build_certificate_msg(cert_der: &[u8]) -> Vec<u8> {
    // certificate_request_context (0) + certificate_list (3-byte len)
    // entry: cert_data (3-byte len) + extensions (2-byte len = 0)
    let entry_len = 3 + cert_der.len() + 2;
    let mut body = Vec::with_capacity(4 + entry_len);
    body.push(0); // empty context
    body.push(((entry_len >> 16) & 0xFF) as u8);
    body.push(((entry_len >> 8) & 0xFF) as u8);
    body.push((entry_len & 0xFF) as u8);
    body.push(((cert_der.len() >> 16) & 0xFF) as u8);
    body.push(((cert_der.len() >> 8) & 0xFF) as u8);
    body.push((cert_der.len() & 0xFF) as u8);
    body.extend_from_slice(cert_der);
    body.extend_from_slice(&[0x00, 0x00]); // no cert extensions
    wrap_handshake(HS_CERTIFICATE, &body)
}

fn build_certificate_verify(signing_key: &SigningKey, transcript_hash: &[u8; 32]) -> Vec<u8> {
    let mut content = Vec::with_capacity(64 + 33 + 1 + 32);
    content.extend_from_slice(&[0x20u8; 64]);
    content.extend_from_slice(b"TLS 1.3, server CertificateVerify");
    content.push(0x00);
    content.extend_from_slice(transcript_hash);
    let sig = signing_key.sign(&content).to_bytes();

    let mut body = Vec::with_capacity(4 + sig.len());
    body.extend_from_slice(&SIG_ED25519.to_be_bytes());
    body.extend_from_slice(&(sig.len() as u16).to_be_bytes());
    body.extend_from_slice(&sig);
    wrap_handshake(HS_CERTIFICATE_VERIFY, &body)
}

fn build_finished(base_key: &[u8; 32], transcript_hash: &[u8; 32]) -> io::Result<Vec<u8>> {
    let verify = compute_finished_verify_data(base_key, transcript_hash)?;
    Ok(wrap_handshake(HS_FINISHED, &verify))
}

fn compute_finished_verify_data(
    base_key: &[u8; 32],
    transcript_hash: &[u8; 32],
) -> io::Result<[u8; 32]> {
    let mut fin_key = [0u8; 32];
    hkdf_expand_label(base_key, b"finished", b"", &mut fin_key);
    type HmacSha256 = Hmac<Sha256>;
    let mut mac = <HmacSha256 as Mac>::new_from_slice(&fin_key)
        .map_err(|_| io::Error::other("hmac init failed"))?;
    fin_key.zeroize();
    mac.update(transcript_hash);
    let out: [u8; 32] = mac.finalize().into_bytes().into();
    Ok(out)
}

fn hkdf_extract(salt: &[u8], ikm: &[u8]) -> [u8; 32] {
    let (prk, _) = Hkdf::<Sha256>::extract(Some(salt), ikm);
    prk.into()
}

fn hkdf_expand_label(secret: &[u8; 32], label: &[u8], context: &[u8], out: &mut [u8]) {
    let full_label_len = 6 + label.len();
    let mut info = Vec::with_capacity(2 + 1 + full_label_len + 1 + context.len());
    info.extend_from_slice(&(out.len() as u16).to_be_bytes());
    info.push(full_label_len as u8);
    info.extend_from_slice(b"tls13 ");
    info.extend_from_slice(label);
    info.push(context.len() as u8);
    info.extend_from_slice(context);
    let hk = Hkdf::<Sha256>::from_prk(secret);
    if let Ok(hk) = hk {
        let _ = hk.expand(&info, out);
    }
}
