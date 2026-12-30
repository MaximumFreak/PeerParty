//! Zero-dependency RFC 8446 TLS 1.3 server for Companion Screen HTTPS/WSS.
//!
//! Uses PeerParty's existing workspace cryptography (`x25519-dalek`, `chacha20poly1305`,
//! `sha2`, `hkdf`, `hmac`) plus a pure-Rust NIST P-256 (`secp256r1`) ECDSA signer
//! (`p256.rs`) with `TLS_CHACHA20_POLY1305_SHA256` (`0x1303`), `X25519` (`0x001d`),
//! `ecdsa_secp256r1_sha256` (`0x0403`), and a self-signed ECDSA P-256 X.509 v3
//! certificate with dynamic `[now - 1d, now + 365d]` validity and LAN IP SANs.
//!
//! Universally supported by Chrome, Safari (iOS/iPadOS/macOS), Firefox, and Edge to
//! unlock Secure Context APIs (`WebGPU`, `WebCodecs`, `Gamepad API`, `Screen Wake Lock`,
//! `Pointer Lock`) with zero external TLS crates or OS DLL imports.

mod cert;
mod handshake;
mod p256;
#[cfg(test)]
mod tests;

use std::io::{self, IoSlice, Read, Write};
use std::net::{Ipv4Addr, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use chacha20poly1305::aead::{AeadInPlace, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Nonce, Tag};
use sha2::{Digest, Sha256};
use x25519_dalek::{PublicKey as X25519Public, StaticSecret};
use zeroize::Zeroize;

use cert::build_p256_x509_cert;
use handshake::*;
use p256::P256SigningKey;

pub(super) const CIPHER_CHACHA20_POLY1305_SHA256: u16 = 0x1303;
pub(super) const GROUP_X25519: u16 = 0x001D;
pub(super) const SIG_ECDSA_SECP256R1_SHA256: u16 = 0x0403;
pub(super) const TLS_1_3_VERSION: u16 = 0x0304;

pub(super) const REC_CHANGE_CIPHER_SPEC: u8 = 20;
pub(super) const REC_ALERT: u8 = 21;
pub(super) const REC_HANDSHAKE: u8 = 22;
pub(super) const REC_APP_DATA: u8 = 23;

pub(super) const HS_CLIENT_HELLO: u8 = 1;
pub(super) const HS_SERVER_HELLO: u8 = 2;
pub(super) const HS_ENCRYPTED_EXTENSIONS: u8 = 8;
pub(super) const HS_CERTIFICATE: u8 = 11;
pub(super) const HS_CERTIFICATE_VERIFY: u8 = 15;
pub(super) const HS_FINISHED: u8 = 20;
const HS_KEY_UPDATE: u8 = 24;

pub(super) const MAX_RECORD_PLAINTEXT: usize = 16_384;
pub(super) const MAX_HANDSHAKE_LEN: usize = 65_536;
pub(super) const MAX_CCS_RECORDS: usize = 4;
pub(super) const MAX_SKIPPED_RECORDS: usize = 16;
/// Total wall-clock deadline for completing a TLS 1.3 handshake.
pub const HANDSHAKE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Ephemeral self-signed ECDSA P-256 certificate and signing key shared by a `CompanionServer`.
#[derive(Clone)]
pub struct SelfSignedIdentity {
    signing_key: P256SigningKey,
    cert_der: Vec<u8>,
}

impl SelfSignedIdentity {
    /// Generates a fresh NIST P-256 key pair and self-signed X.509 v3 DER certificate
    /// covering `localhost`, `127.0.0.1`, and all provided LAN IPv4 addresses.
    pub fn generate(lan_ips: &[Ipv4Addr]) -> Self {
        let signing_key = P256SigningKey::generate();
        let cert_der = build_p256_x509_cert(&signing_key, lan_ips);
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
pub(super) struct TrafficCipher {
    secret: [u8; 32],
    cipher: ChaCha20Poly1305,
    iv: [u8; 12],
    seq: u64,
}

impl Drop for TrafficCipher {
    fn drop(&mut self) {
        self.secret.zeroize();
        self.iv.zeroize();
    }
}

impl TrafficCipher {
    fn from_secret(secret: &[u8; 32]) -> io::Result<Self> {
        let mut key = [0u8; 32];
        let mut iv = [0u8; 12];
        hkdf_expand_label(secret, b"key", b"", &mut key)?;
        hkdf_expand_label(secret, b"iv", b"", &mut iv)?;
        let cipher = ChaCha20Poly1305::new((&key).into());
        key.zeroize();
        Ok(Self {
            secret: *secret,
            cipher,
            iv,
            seq: 0,
        })
    }

    /// Advances traffic keys per RFC 8446 §7.2 on a peer `KeyUpdate` message.
    fn advance_key_update(&mut self) -> io::Result<()> {
        let mut next = [0u8; 32];
        hkdf_expand_label(&self.secret, b"traffic upd", b"", &mut next)?;
        let mut key = [0u8; 32];
        let mut iv = [0u8; 12];
        hkdf_expand_label(&next, b"key", b"", &mut key)?;
        hkdf_expand_label(&next, b"iv", b"", &mut iv)?;
        self.secret = next;
        self.cipher = ChaCha20Poly1305::new((&key).into());
        self.iv = iv;
        self.seq = 0;
        next.zeroize();
        key.zeroize();
        Ok(())
    }

    fn next_nonce(&mut self) -> io::Result<[u8; 12]> {
        if self.seq == u64::MAX {
            return Err(io::Error::other("tls13 sequence overflow"));
        }
        let mut nonce = self.iv;
        let seq_be = self.seq.to_be_bytes();
        for (dst, &src) in nonce.iter_mut().skip(4).zip(seq_be.iter()) {
            *dst ^= src;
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
        out.clear();
        out.reserve(5 + plaintext.len() + 1 + 16);
        out.extend_from_slice(&[0u8; 5]);
        out.extend_from_slice(plaintext);
        self.encrypt_record_in_place(inner_type, out)
    }

    /// Encrypts plaintext already staged in `out[5..]` in place as a single TLS 1.3 record.
    fn encrypt_record_in_place(&mut self, inner_type: u8, out: &mut Vec<u8>) -> io::Result<()> {
        let plain_len = out
            .len()
            .checked_sub(5)
            .ok_or_else(|| io::Error::other("tls13 encrypt buffer error"))?;
        let nonce = self.next_nonce()?;
        let cipher_len = plain_len + 1 + 16;
        let hdr = [
            REC_APP_DATA,
            0x03,
            0x03,
            (cipher_len >> 8) as u8,
            (cipher_len & 0xFF) as u8,
        ];
        if let Some(dst_hdr) = out.get_mut(..5) {
            dst_hdr.copy_from_slice(&hdr);
        } else {
            return Err(io::Error::other("tls13 encrypt buffer error"));
        }
        out.push(inner_type);
        let body = out
            .get_mut(5..)
            .ok_or_else(|| io::Error::other("tls13 encrypt buffer error"))?;
        let tag = self
            .cipher
            .encrypt_in_place_detached(Nonce::from_slice(&nonce), &hdr, body)
            .map_err(|_| io::Error::other("tls13 encrypt failed"))?;
        out.extend_from_slice(tag.as_slice());
        Ok(())
    }

    pub(super) fn decrypt_record(
        &mut self,
        hdr: &[u8; 5],
        payload: &mut [u8],
    ) -> io::Result<(u8, usize)> {
        if payload.len() < 17 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "tls13 record too short",
            ));
        }
        let nonce = self.next_nonce()?;
        let ct_len = payload.len() - 16;
        let (ct, tag_slice) = payload
            .split_at_mut_checked(ct_len)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "tls13 record too short"))?;
        let mut tag_bytes = [0u8; 16];
        tag_bytes.copy_from_slice(tag_slice);
        let tag = Tag::from_slice(&tag_bytes);
        self.cipher
            .decrypt_in_place_detached(Nonce::from_slice(&nonce), hdr, ct, tag)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "tls13 bad record mac"))?;
        // Strip trailing zero padding per RFC 8446 §5.4 to find inner ContentType.
        let mut end = ct_len;
        while end > 0 && ct.get(end - 1) == Some(&0) {
            end -= 1;
        }
        let Some(&inner_type) = end.checked_sub(1).and_then(|idx| ct.get(idx)) else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "tls13 missing inner content type",
            ));
        };
        Ok((inner_type, end - 1))
    }
}

#[derive(Default)]
struct TlsReadCounters {
    ccs: usize,
    skipped: usize,
}

/// Decrypts the next application-data TLS 1.3 record into `read_buf`.
fn fill_tls_read_buf<R: Read>(
    inner: &mut R,
    cipher: &mut TrafficCipher,
    read_buf: &mut Vec<u8>,
    read_pos: &mut usize,
    eof: &mut bool,
    counters: &mut TlsReadCounters,
    key_update_requested: &AtomicBool,
) -> io::Result<usize> {
    let mut key_updates = 0usize;
    loop {
        read_buf.clear();
        if *eof {
            return Ok(0);
        }
        let mut hdr = [0u8; 5];
        if !read_exact_or_eof(inner, &mut hdr)? {
            *eof = true;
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
        read_buf.resize(rec_len, 0);
        *read_pos = 0;
        if let Err(e) = inner.read_exact(read_buf) {
            read_buf.clear();
            return Err(e);
        }

        if rec_type == REC_CHANGE_CIPHER_SPEC {
            counters.ccs = counters.ccs.saturating_add(1);
            if counters.ccs > MAX_CCS_RECORDS {
                read_buf.clear();
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "too many ChangeCipherSpec records",
                ));
            }
            continue;
        }
        if rec_type == REC_ALERT {
            read_buf.clear();
            *read_pos = 0;
            *eof = true;
            return Ok(0);
        }
        if rec_type != REC_APP_DATA {
            read_buf.clear();
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unexpected non-appdata tls13 record",
            ));
        }
        let (inner_type, plain_len) = match cipher.decrypt_record(&hdr, read_buf) {
            Ok(v) => v,
            Err(e) => {
                read_buf.clear();
                return Err(e);
            }
        };
        match inner_type {
            REC_APP_DATA => {
                if plain_len == 0 {
                    counters.skipped = counters.skipped.saturating_add(1);
                    if counters.skipped > MAX_SKIPPED_RECORDS {
                        read_buf.clear();
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "too many empty TLS application data records",
                        ));
                    }
                    continue;
                }
                read_buf.truncate(plain_len);
                *read_pos = 0;
                return Ok(plain_len);
            }
            REC_HANDSHAKE => {
                // Handle RFC 8446 §4.6.3 KeyUpdate by rotating the read traffic secret
                // and flagging the writer to reciprocate when `update_requested == 1`.
                // Bound valid KeyUpdates per read call so long-lived sessions can rotate
                // keys without permanently exhausting `counters.skipped`.
                if plain_len >= 1 && read_buf.first() == Some(&HS_KEY_UPDATE) {
                    key_updates += 1;
                    if key_updates > MAX_SKIPPED_RECORDS {
                        read_buf.clear();
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "too many consecutive TLS KeyUpdate records",
                        ));
                    }
                    let Some([_, 0x00, 0x00, 0x01, req @ 0..=1]) = read_buf.get(..plain_len) else {
                        read_buf.clear();
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "invalid tls13 KeyUpdate message",
                        ));
                    };
                    let update_requested = *req == 1;
                    if let Err(e) = cipher.advance_key_update() {
                        read_buf.clear();
                        return Err(e);
                    }
                    if update_requested {
                        key_update_requested.store(true, Ordering::Release);
                    }
                } else {
                    counters.skipped = counters.skipped.saturating_add(1);
                    if counters.skipped > MAX_SKIPPED_RECORDS {
                        read_buf.clear();
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "too many post-handshake TLS records",
                        ));
                    }
                }
                continue;
            }
            REC_ALERT => {
                read_buf.clear();
                *read_pos = 0;
                *eof = true;
                return Ok(0);
            }
            _ => {
                read_buf.clear();
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "unexpected inner tls13 content type",
                ));
            }
        }
    }
}

/// Sends a reciprocal `KeyUpdate(update_not_requested)` record and rotates `write_cipher`
/// when the peer requested a key update per RFC 8446 §4.6.3.
fn maybe_send_reciprocal_key_update<W: Write>(
    inner: &mut W,
    write_cipher: &mut TrafficCipher,
    write_scratch: &mut Vec<u8>,
    key_update_requested: &AtomicBool,
) -> io::Result<()> {
    if key_update_requested.swap(false, Ordering::AcqRel) {
        let ku = [HS_KEY_UPDATE, 0x00, 0x00, 0x01, 0x00];
        write_cipher.encrypt_record(REC_HANDSHAKE, &ku, write_scratch)?;
        inner.write_all(write_scratch)?;
        write_cipher.advance_key_update()?;
    }
    Ok(())
}

/// Active RFC 8446 TLS 1.3 server stream wrapping an underlying byte transport.
pub struct TlsServerStream<S> {
    inner: S,
    read_cipher: TrafficCipher,
    write_cipher: TrafficCipher,
    read_buf: Vec<u8>,
    read_pos: usize,
    write_scratch: Vec<u8>,
    key_update_requested: Arc<AtomicBool>,
    eof: bool,
    counters: TlsReadCounters,
}

/// Independent read half of a split [`TlsServerStream`], safe to move to a reader thread.
pub struct TlsReader<R> {
    inner: R,
    cipher: TrafficCipher,
    read_buf: Vec<u8>,
    read_pos: usize,
    key_update_requested: Arc<AtomicBool>,
    eof: bool,
    counters: TlsReadCounters,
}

/// Independent write half of a split [`TlsServerStream`], safe to move to a writer thread.
pub struct TlsWriter<W> {
    inner: W,
    cipher: TrafficCipher,
    write_scratch: Vec<u8>,
    key_update_requested: Arc<AtomicBool>,
}

impl<R: Read> Read for TlsReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.read_pos >= self.read_buf.len()
            && fill_tls_read_buf(
                &mut self.inner,
                &mut self.cipher,
                &mut self.read_buf,
                &mut self.read_pos,
                &mut self.eof,
                &mut self.counters,
                &self.key_update_requested,
            )? == 0
        {
            return Ok(0);
        }
        let Some(avail) = self.read_buf.get(self.read_pos..) else {
            return Ok(0);
        };
        let n = avail.len().min(buf.len());
        if let (Some(dst), Some(src)) = (buf.get_mut(..n), avail.get(..n)) {
            dst.copy_from_slice(src);
        }
        self.read_pos += n;
        Ok(n)
    }
}

impl<W: Write> Write for TlsWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        maybe_send_reciprocal_key_update(
            &mut self.inner,
            &mut self.cipher,
            &mut self.write_scratch,
            &self.key_update_requested,
        )?;
        let chunk_len = buf.len().min(MAX_RECORD_PLAINTEXT);
        let chunk = buf.get(..chunk_len).unwrap_or(buf);
        self.cipher
            .encrypt_record(REC_APP_DATA, chunk, &mut self.write_scratch)?;
        self.inner.write_all(&self.write_scratch)?;
        Ok(chunk_len)
    }

    fn write_vectored(&mut self, bufs: &[IoSlice<'_>]) -> io::Result<usize> {
        let mut total_avail = 0usize;
        for buf in bufs {
            total_avail = total_avail.saturating_add(buf.len());
            if total_avail >= MAX_RECORD_PLAINTEXT {
                break;
            }
        }
        if total_avail == 0 {
            return Ok(0);
        }
        maybe_send_reciprocal_key_update(
            &mut self.inner,
            &mut self.cipher,
            &mut self.write_scratch,
            &self.key_update_requested,
        )?;
        let cap = total_avail.min(MAX_RECORD_PLAINTEXT);
        self.write_scratch.clear();
        self.write_scratch.reserve(5 + cap + 1 + 16);
        self.write_scratch.extend_from_slice(&[0u8; 5]);
        let mut remaining = cap;
        let mut written = 0usize;
        for buf in bufs {
            if remaining == 0 {
                break;
            }
            let take = buf.len().min(remaining);
            if let Some(src) = buf.get(..take) {
                self.write_scratch.extend_from_slice(src);
                written += take;
                remaining -= take;
            }
        }
        self.cipher
            .encrypt_record_in_place(REC_APP_DATA, &mut self.write_scratch)?;
        self.inner.write_all(&self.write_scratch)?;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

impl<S: Read + Write> TlsServerStream<S> {
    /// Performs an RFC 8446 TLS 1.3 server handshake over `inner`.
    pub fn accept(inner: S, identity: &SelfSignedIdentity) -> io::Result<Self> {
        Self::accept_with_deadline(inner, identity, HANDSHAKE_TIMEOUT, |_, _| {})
    }

    /// Performs an RFC 8446 TLS 1.3 server handshake over `inner`, enforcing a single
    /// wall-clock `timeout` across ClientHello and client Finished reads via `set_timeout`.
    pub fn accept_with_deadline(
        mut inner: S,
        identity: &SelfSignedIdentity,
        timeout: std::time::Duration,
        mut set_timeout: impl FnMut(&S, std::time::Duration),
    ) -> io::Result<Self> {
        let deadline = std::time::Instant::now() + timeout;
        let mut transcript = Sha256::new();

        // 1. Read ClientHello handshake message.
        let ch_msg = read_plaintext_handshake(&mut inner, deadline, &mut set_timeout)?;
        if ch_msg.first().copied() != Some(HS_CLIENT_HELLO) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "expected TLS ClientHello",
            ));
        }
        let ch_body = ch_msg
            .get(4..)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "ClientHello truncated"))?;
        let parsed = parse_client_hello(ch_body)?;
        transcript.update(&ch_msg);

        // 2. X25519 ephemeral key exchange (reject non-contributory low-order points).
        let server_secret = StaticSecret::from(peerparty_base::random_array::<32>());
        let server_public = X25519Public::from(&server_secret);
        let client_public = X25519Public::from(parsed.x25519_key);
        let shared = server_secret.diffie_hellman(&client_public);
        if !shared.was_contributory() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "tls13 non-contributory X25519 key share",
            ));
        }
        let mut shared_bytes = shared.to_bytes();

        // 3. Build ServerHello + derive handshake keys (RFC 8446 §7.1).
        let sh_msg = build_server_hello(&parsed.session_id, server_public.as_bytes());
        transcript.update(&sh_msg);
        let sh_hash: [u8; 32] = transcript.clone().finalize().into();

        let zero32 = [0u8; 32];
        let early_secret = hkdf_extract(&zero32, &zero32);
        let empty_hash: [u8; 32] = Sha256::digest([]).into();
        let mut derived = [0u8; 32];
        hkdf_expand_label(&early_secret, b"derived", &empty_hash, &mut derived)?;
        let handshake_secret = hkdf_extract(&derived, &shared_bytes);
        shared_bytes.zeroize();

        let mut c_hs_secret = [0u8; 32];
        let mut s_hs_secret = [0u8; 32];
        hkdf_expand_label(
            &handshake_secret,
            b"c hs traffic",
            &sh_hash,
            &mut c_hs_secret,
        )?;
        hkdf_expand_label(
            &handshake_secret,
            b"s hs traffic",
            &sh_hash,
            &mut s_hs_secret,
        )?;

        let mut s_hs_cipher = TrafficCipher::from_secret(&s_hs_secret)?;
        let mut c_hs_cipher = TrafficCipher::from_secret(&c_hs_secret)?;

        // Build EncryptedExtensions, Certificate, CertificateVerify (ECDSA P-256), Finished.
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
        hkdf_expand_label(&handshake_secret, b"derived", &empty_hash, &mut derived)?;
        let master_secret = hkdf_extract(&derived, &zero32);
        let mut c_ap_secret = [0u8; 32];
        let mut s_ap_secret = [0u8; 32];
        hkdf_expand_label(
            &master_secret,
            b"c ap traffic",
            &server_fin_hash,
            &mut c_ap_secret,
        )?;
        hkdf_expand_label(
            &master_secret,
            b"s ap traffic",
            &server_fin_hash,
            &mut s_ap_secret,
        )?;

        // Flush ServerHello + middlebox CCS + encrypted handshake flight in one buffer.
        let mut flight = Vec::with_capacity(sh_msg.len() + cert_msg.len() + 256);
        write_plaintext_record(REC_HANDSHAKE, &sh_msg, &mut flight);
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

        // 4. Read client Finished (skipping bounded optional client ChangeCipherSpec).
        let client_fin = read_encrypted_client_finished(
            &mut inner,
            &mut c_hs_cipher,
            deadline,
            &mut set_timeout,
        )?;
        let expected_cfin = compute_finished_verify_data(&c_hs_secret, &server_fin_hash)?;
        let (Some(&HS_FINISHED), Some(verify_data)) = (client_fin.first(), client_fin.get(4..36))
        else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "tls13 client Finished verification failed",
            ));
        };
        if client_fin.len() != 36 || !constant_time_eq(verify_data, &expected_cfin) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "tls13 client Finished verification failed",
            ));
        }

        let read_cipher = TrafficCipher::from_secret(&c_ap_secret)?;
        let write_cipher = TrafficCipher::from_secret(&s_ap_secret)?;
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
            key_update_requested: Arc::new(AtomicBool::new(false)),
            eof: false,
            counters: TlsReadCounters::default(),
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
}

impl TlsServerStream<TcpStream> {
    /// Splits this TLS 1.3 TCP stream into independent reader and writer halves so the
    /// reader can block cleanly on incoming client frames without stalling video writes.
    pub fn into_split(self) -> io::Result<(TlsReader<TcpStream>, TlsWriter<TcpStream>)> {
        let write_sock = self.inner.try_clone()?;
        let reader = TlsReader {
            inner: self.inner,
            cipher: self.read_cipher,
            read_buf: self.read_buf,
            read_pos: self.read_pos,
            key_update_requested: Arc::clone(&self.key_update_requested),
            eof: self.eof,
            counters: self.counters,
        };
        let writer = TlsWriter {
            inner: write_sock,
            cipher: self.write_cipher,
            write_scratch: self.write_scratch,
            key_update_requested: self.key_update_requested,
        };
        Ok((reader, writer))
    }
}

impl<S: Read + Write> Read for TlsServerStream<S> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.read_pos >= self.read_buf.len()
            && fill_tls_read_buf(
                &mut self.inner,
                &mut self.read_cipher,
                &mut self.read_buf,
                &mut self.read_pos,
                &mut self.eof,
                &mut self.counters,
                &self.key_update_requested,
            )? == 0
        {
            return Ok(0);
        }
        let Some(avail) = self.read_buf.get(self.read_pos..) else {
            return Ok(0);
        };
        let n = avail.len().min(buf.len());
        if let (Some(dst), Some(src)) = (buf.get_mut(..n), avail.get(..n)) {
            dst.copy_from_slice(src);
        }
        self.read_pos += n;
        Ok(n)
    }
}

impl<S: Read + Write> Write for TlsServerStream<S> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        maybe_send_reciprocal_key_update(
            &mut self.inner,
            &mut self.write_cipher,
            &mut self.write_scratch,
            &self.key_update_requested,
        )?;
        let chunk_len = buf.len().min(MAX_RECORD_PLAINTEXT);
        let chunk = buf.get(..chunk_len).unwrap_or(buf);
        self.write_cipher
            .encrypt_record(REC_APP_DATA, chunk, &mut self.write_scratch)?;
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

/// Read half produced by [`MaybeTlsStream::into_split`].
pub enum MaybeTlsReader {
    /// Plain TCP read half.
    Plain(TcpStream),
    /// TLS 1.3 decrypting read half.
    Tls(Box<TlsReader<TcpStream>>),
}

/// Write half produced by [`MaybeTlsStream::into_split`].
pub enum MaybeTlsWriter {
    /// Plain TCP write half.
    Plain(TcpStream),
    /// TLS 1.3 encrypting write half.
    Tls(Box<TlsWriter<TcpStream>>),
}

impl MaybeTlsReader {
    /// Returns a reference to the underlying `TcpStream`.
    pub fn get_ref(&self) -> &TcpStream {
        match self {
            MaybeTlsReader::Plain(s) => s,
            MaybeTlsReader::Tls(t) => &t.inner,
        }
    }
}

impl MaybeTlsWriter {
    /// Returns a reference to the underlying `TcpStream`.
    pub fn get_ref(&self) -> &TcpStream {
        match self {
            MaybeTlsWriter::Plain(s) => s,
            MaybeTlsWriter::Tls(t) => &t.inner,
        }
    }
}

impl Read for MaybeTlsReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            MaybeTlsReader::Plain(s) => s.read(buf),
            MaybeTlsReader::Tls(t) => t.read(buf),
        }
    }
}

impl Write for MaybeTlsWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            MaybeTlsWriter::Plain(s) => s.write(buf),
            MaybeTlsWriter::Tls(t) => t.write(buf),
        }
    }

    fn write_vectored(&mut self, bufs: &[IoSlice<'_>]) -> io::Result<usize> {
        match self {
            MaybeTlsWriter::Plain(s) => s.write_vectored(bufs),
            MaybeTlsWriter::Tls(t) => t.write_vectored(bufs),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            MaybeTlsWriter::Plain(s) => s.flush(),
            MaybeTlsWriter::Tls(t) => t.flush(),
        }
    }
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

impl MaybeTlsStream<TcpStream> {
    /// Splits this connection into independent reader and writer halves for full-duplex WS.
    pub fn into_split(self) -> io::Result<(MaybeTlsReader, MaybeTlsWriter)> {
        match self {
            MaybeTlsStream::Plain(s) => {
                let w = s.try_clone()?;
                Ok((MaybeTlsReader::Plain(s), MaybeTlsWriter::Plain(w)))
            }
            MaybeTlsStream::Tls(t) => {
                let (r, w) = t.into_split()?;
                Ok((
                    MaybeTlsReader::Tls(Box::new(r)),
                    MaybeTlsWriter::Tls(Box::new(w)),
                ))
            }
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

/// Fuzz helper: parses a TLS 1.3 `ClientHello` handshake body.
#[cfg(feature = "test-util")]
pub fn fuzz_parse_client_hello(body: &[u8]) -> io::Result<()> {
    parse_client_hello(body).map(|_| ())
}

/// Fuzz helper: reads and reassembles plaintext TLS 1.3 handshake records from `data`.
#[cfg(feature = "test-util")]
pub fn fuzz_read_plaintext_handshake(data: &[u8]) -> io::Result<Vec<u8>> {
    let mut cursor = io::Cursor::new(data);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
    read_plaintext_handshake(&mut cursor, deadline, &mut |_, _| {})
}

/// Fuzz helper: attempts to decrypt a single TLS 1.3 record using a traffic secret.
#[cfg(feature = "test-util")]
pub fn fuzz_decrypt_record(
    secret: &[u8; 32],
    hdr: &[u8; 5],
    payload: &mut [u8],
) -> io::Result<(u8, usize)> {
    let mut cipher = TrafficCipher::from_secret(secret)?;
    cipher.decrypt_record(hdr, payload)
}

/// Fuzz helper: reads and decrypts a client `Finished` flight from `data`.
#[cfg(feature = "test-util")]
pub fn fuzz_read_encrypted_client_finished(secret: &[u8; 32], data: &[u8]) -> io::Result<Vec<u8>> {
    let mut cipher = TrafficCipher::from_secret(secret)?;
    let mut cursor = io::Cursor::new(data);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
    read_encrypted_client_finished(&mut cursor, &mut cipher, deadline, &mut |_, _| {})
}

/// Fuzz helper: drives the TLS 1.3 post-handshake record loop (including `KeyUpdate`,
/// `ChangeCipherSpec`, alerts, and empty records) against `data`.
#[cfg(feature = "test-util")]
pub fn fuzz_fill_tls_read_buf(secret: &[u8; 32], data: &[u8]) -> io::Result<usize> {
    let mut cipher = TrafficCipher::from_secret(secret)?;
    let mut cursor = io::Cursor::new(data);
    let mut read_buf = Vec::new();
    let mut read_pos = 0usize;
    let mut eof = false;
    let mut counters = TlsReadCounters::default();
    let key_update_requested = AtomicBool::new(false);
    fill_tls_read_buf(
        &mut cursor,
        &mut cipher,
        &mut read_buf,
        &mut read_pos,
        &mut eof,
        &mut counters,
        &key_update_requested,
    )
}

/// Fuzz helper: runs RFC 8446 `HKDF-Expand-Label` with bounded `label` and `context`.
#[cfg(feature = "test-util")]
pub fn fuzz_hkdf_expand_label(
    secret: &[u8; 32],
    label: &[u8],
    context: &[u8],
    out: &mut [u8],
) -> io::Result<()> {
    if label.len() > 249 || context.len() > 255 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "hkdf label or context exceeds RFC 8446 u8 length",
        ));
    }
    hkdf_expand_label(secret, label, context, out)
}
