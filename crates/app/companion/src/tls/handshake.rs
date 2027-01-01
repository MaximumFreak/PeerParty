//! RFC 8446 TLS 1.3 handshake record parsing, message construction, and HKDF helpers.

use std::io::{self, Read};
use std::time::{Duration, Instant};

use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use sha2::Sha256;
use zeroize::Zeroize;

use super::p256::P256SigningKey;
use super::{
    CIPHER_CHACHA20_POLY1305_SHA256, GROUP_X25519, HS_CERTIFICATE, HS_CERTIFICATE_VERIFY,
    HS_ENCRYPTED_EXTENSIONS, HS_FINISHED, HS_SERVER_HELLO, MAX_CCS_RECORDS, MAX_HANDSHAKE_LEN,
    MAX_RECORD_PLAINTEXT, MAX_SKIPPED_RECORDS, REC_ALERT, REC_APP_DATA, REC_CHANGE_CIPHER_SPEC,
    REC_HANDSHAKE, SIG_ECDSA_SECP256R1_SHA256, TLS_1_3_VERSION, TrafficCipher,
};

pub(super) struct ParsedClientHello {
    pub(super) session_id: Vec<u8>,
    pub(super) x25519_key: [u8; 32],
}

pub(super) fn read_exact_or_eof<R: Read>(r: &mut R, buf: &mut [u8]) -> io::Result<bool> {
    let mut read = 0;
    while let Some(dst) = buf.get_mut(read..).filter(|d| !d.is_empty()) {
        match r.read(dst) {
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

pub(super) fn read_exact_with_deadline<R: Read>(
    r: &mut R,
    buf: &mut [u8],
    deadline: Instant,
    set_timeout: &mut impl FnMut(&R, Duration),
) -> io::Result<()> {
    let mut read = 0;
    while let Some(dst) = buf.get_mut(read..).filter(|d| !d.is_empty()) {
        let now = Instant::now();
        if now >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "TLS handshake timed out",
            ));
        }
        let remaining = deadline.saturating_duration_since(now);
        set_timeout(r, remaining.max(Duration::from_millis(1)));
        match r.read(dst) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "unexpected EOF during TLS handshake",
                ));
            }
            Ok(n) => read += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

pub(super) fn read_plaintext_handshake<R: Read>(
    r: &mut R,
    deadline: Instant,
    set_timeout: &mut impl FnMut(&R, Duration),
) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut expected_total: Option<usize> = None;
    let mut record_count = 0usize;
    loop {
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "TLS handshake timed out",
            ));
        }
        record_count += 1;
        if record_count > MAX_SKIPPED_RECORDS {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "too many TLS ClientHello records",
            ));
        }
        let mut hdr = [0u8; 5];
        read_exact_with_deadline(r, &mut hdr, deadline, set_timeout)?;
        if hdr[0] != REC_HANDSHAKE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "expected TLS handshake record",
            ));
        }
        if hdr[1] != 0x03 || !matches!(hdr[2], 0x01..=0x03) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid TLS legacy_record_version",
            ));
        }
        let len = u16::from_be_bytes([hdr[3], hdr[4]]) as usize;
        if len == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "empty TLS handshake record",
            ));
        }
        if out.len() + len > MAX_HANDSHAKE_LEN {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "ClientHello too large",
            ));
        }
        let start = out.len();
        out.resize(start + len, 0);
        let tail = out.get_mut(start..).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "ClientHello buffer error")
        })?;
        read_exact_with_deadline(r, tail, deadline, set_timeout)?;
        if expected_total.is_none()
            && let Some([_, b1, b2, b3, ..]) = out.get(..4)
        {
            let hs_len = ((*b1 as usize) << 16) | ((*b2 as usize) << 8) | (*b3 as usize);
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

pub(super) fn read_encrypted_client_finished<R: Read>(
    r: &mut R,
    c_hs_cipher: &mut TrafficCipher,
    deadline: Instant,
    set_timeout: &mut impl FnMut(&R, Duration),
) -> io::Result<Vec<u8>> {
    let mut hs_buf = Vec::new();
    let mut payload = Vec::new();
    let mut ccs_count = 0usize;
    let mut skipped_count = 0usize;
    loop {
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "TLS handshake timed out",
            ));
        }
        let mut hdr = [0u8; 5];
        read_exact_with_deadline(r, &mut hdr, deadline, set_timeout)?;
        let len = u16::from_be_bytes([hdr[3], hdr[4]]) as usize;
        if len > MAX_RECORD_PLAINTEXT + 256 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "client handshake record too large",
            ));
        }
        payload.resize(len, 0);
        read_exact_with_deadline(r, &mut payload, deadline, set_timeout)?;
        if hdr[0] == REC_CHANGE_CIPHER_SPEC {
            ccs_count += 1;
            if ccs_count > MAX_CCS_RECORDS {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "too many client ChangeCipherSpec records",
                ));
            }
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
            skipped_count += 1;
            if skipped_count > MAX_SKIPPED_RECORDS {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "too many non-handshake records during client Finished",
                ));
            }
            continue;
        }
        if hs_buf.len() + plain_len > MAX_HANDSHAKE_LEN {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "client Finished buffer exceeded limit",
            ));
        }
        if let Some(chunk) = payload.get(..plain_len) {
            hs_buf.extend_from_slice(chunk);
        }
        if let Some([_, b1, b2, b3, ..]) = hs_buf.get(..4) {
            let need = 4 + (((*b1 as usize) << 16) | ((*b2 as usize) << 8) | (*b3 as usize));
            if need > MAX_HANDSHAKE_LEN {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "client Finished message too large",
                ));
            }
            if hs_buf.len() >= need {
                hs_buf.truncate(need);
                return Ok(hs_buf);
            }
        }
    }
}

pub(super) fn parse_client_hello(body: &[u8]) -> io::Result<ParsedClientHello> {
    let inv = |msg: &str| io::Error::new(io::ErrorKind::InvalidData, msg);
    if body.len() < 35 {
        return Err(inv("ClientHello truncated"));
    }
    let mut pos = 34;
    let sid_len = usize::from(*body.get(pos).ok_or_else(|| inv("ClientHello truncated"))?);
    pos += 1;
    let sid_end = pos.saturating_add(sid_len);
    let session_id = body
        .get(pos..sid_end)
        .ok_or_else(|| inv("ClientHello session_id truncated"))?
        .to_vec();
    pos = sid_end;

    let cs_len_bytes: [u8; 2] = body
        .get(pos..pos.saturating_add(2))
        .and_then(|s| s.try_into().ok())
        .ok_or_else(|| inv("ClientHello session_id truncated"))?;
    let cs_len = u16::from_be_bytes(cs_len_bytes) as usize;
    pos += 2;
    let cs_end = pos.saturating_add(cs_len);
    let cs_slice = body
        .get(pos..cs_end)
        .filter(|_| cs_len % 2 == 0)
        .ok_or_else(|| inv("ClientHello cipher_suites invalid"))?;
    let mut supports_chacha = false;
    for chunk in cs_slice.as_chunks::<2>().0 {
        if u16::from_be_bytes([chunk[0], chunk[1]]) == CIPHER_CHACHA20_POLY1305_SHA256 {
            supports_chacha = true;
            break;
        }
    }
    if !supports_chacha {
        return Err(inv("client does not offer TLS_CHACHA20_POLY1305_SHA256"));
    }
    pos = cs_end;

    let comp_len = usize::from(
        *body
            .get(pos)
            .ok_or_else(|| inv("ClientHello cipher_suites invalid"))?,
    );
    pos = pos.saturating_add(1 + comp_len);
    let ext_len_bytes: [u8; 2] = body
        .get(pos..pos.saturating_add(2))
        .and_then(|s| s.try_into().ok())
        .ok_or_else(|| inv("ClientHello extensions missing"))?;
    let ext_total = u16::from_be_bytes(ext_len_bytes) as usize;
    pos += 2;
    let ext_end = pos.saturating_add(ext_total);
    if ext_end > body.len() {
        return Err(inv("ClientHello extensions truncated"));
    }

    let mut supports_tls13 = false;
    let mut supports_ecdsa_p256 = false;
    let mut saw_sig_algs = false;
    let mut x25519_key: Option<[u8; 32]> = None;

    while pos + 4 <= ext_end {
        let Some(&[e0, e1, l0, l1]) = body.get(pos..pos + 4) else {
            return Err(inv("ClientHello extension truncated"));
        };
        let etype = u16::from_be_bytes([e0, e1]);
        let elen = u16::from_be_bytes([l0, l1]) as usize;
        pos += 4;
        let data_end = pos.saturating_add(elen);
        if data_end > ext_end {
            return Err(inv("ClientHello extension truncated"));
        }
        let edata = body
            .get(pos..data_end)
            .ok_or_else(|| inv("ClientHello extension truncated"))?;
        pos = data_end;

        match etype {
            // signature_algorithms (13)
            0x000D if let Some([b0, b1, rest @ ..]) = edata.get(..) => {
                saw_sig_algs = true;
                let slen = u16::from_be_bytes([*b0, *b1]) as usize;
                let end = slen.min(rest.len());
                if let Some(sig_slice) = rest.get(..end) {
                    for chunk in sig_slice.as_chunks::<2>().0 {
                        if u16::from_be_bytes([chunk[0], chunk[1]]) == SIG_ECDSA_SECP256R1_SHA256 {
                            supports_ecdsa_p256 = true;
                        }
                    }
                }
            }
            // supported_versions (43)
            0x002B if let Some((&vlen, rest)) = edata.split_first() => {
                if let Some(v_slice) = rest.get(..usize::from(vlen)) {
                    for v in v_slice.as_chunks::<2>().0 {
                        if u16::from_be_bytes([v[0], v[1]]) == TLS_1_3_VERSION {
                            supports_tls13 = true;
                        }
                    }
                }
            }
            // key_share (51)
            0x0033 if let Some([b0, b1, rest @ ..]) = edata.get(..) => {
                let klen = u16::from_be_bytes([*b0, *b1]) as usize;
                let mut kp = 0;
                let key_end = klen.min(rest.len());
                while kp + 4 <= key_end {
                    let Some(&[g0, g1, l0, l1]) = rest.get(kp..kp + 4) else {
                        break;
                    };
                    let group = u16::from_be_bytes([g0, g1]);
                    let glen = u16::from_be_bytes([l0, l1]) as usize;
                    kp += 4;
                    let gend = kp.saturating_add(glen);
                    if gend > key_end {
                        break;
                    }
                    if group == GROUP_X25519
                        && glen == 32
                        && let Some(k_slice) = rest.get(kp..kp + 32)
                    {
                        if x25519_key.is_some() {
                            return Err(inv("duplicate X25519 key_share"));
                        }
                        let mut k = [0u8; 32];
                        k.copy_from_slice(k_slice);
                        x25519_key = Some(k);
                    }
                    kp = gend;
                }
            }
            _ => {}
        }
    }

    if !supports_tls13 {
        return Err(inv("client does not support TLS 1.3"));
    }
    if !saw_sig_algs {
        return Err(inv("client did not offer signature_algorithms"));
    }
    if !supports_ecdsa_p256 {
        return Err(inv("client does not offer ecdsa_secp256r1_sha256"));
    }
    let Some(x25519_key) = x25519_key else {
        return Err(inv("client did not offer X25519 key_share"));
    };
    Ok(ParsedClientHello {
        session_id,
        x25519_key,
    })
}

pub(super) fn wrap_handshake(hs_type: u8, body: &[u8]) -> Vec<u8> {
    let len = body.len();
    let mut out = Vec::with_capacity(4 + len);
    out.push(hs_type);
    out.push(((len >> 16) & 0xFF) as u8);
    out.push(((len >> 8) & 0xFF) as u8);
    out.push((len & 0xFF) as u8);
    out.extend_from_slice(body);
    out
}

pub(super) fn write_plaintext_record(
    rec_type: u8,
    body: &[u8],
    out: &mut Vec<u8>,
) -> io::Result<()> {
    let len = u16::try_from(body.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "TLS record too large"))?;
    out.push(rec_type);
    out.extend_from_slice(&[0x03, 0x03]);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(body);
    Ok(())
}

pub(super) fn build_server_hello(session_id: &[u8], x25519_pub: &[u8; 32]) -> Vec<u8> {
    let mut body = Vec::with_capacity(128);
    body.extend_from_slice(&[0x03, 0x03]);
    body.extend_from_slice(&peerparty_base::random_array::<32>());
    body.push(session_id.len() as u8);
    body.extend_from_slice(session_id);
    body.extend_from_slice(&CIPHER_CHACHA20_POLY1305_SHA256.to_be_bytes());
    body.push(0);

    body.extend_from_slice(&46u16.to_be_bytes());
    body.extend_from_slice(&[0x00, 0x2B, 0x00, 0x02, 0x03, 0x04]);
    body.extend_from_slice(&[0x00, 0x33, 0x00, 0x24]);
    body.extend_from_slice(&GROUP_X25519.to_be_bytes());
    body.extend_from_slice(&32u16.to_be_bytes());
    body.extend_from_slice(x25519_pub);
    wrap_handshake(HS_SERVER_HELLO, &body)
}

pub(super) fn build_encrypted_extensions() -> Vec<u8> {
    wrap_handshake(HS_ENCRYPTED_EXTENSIONS, &[0x00, 0x00])
}

pub(super) fn build_certificate_msg(cert_der: &[u8]) -> Vec<u8> {
    let entry_len = 3 + cert_der.len() + 2;
    let mut body = Vec::with_capacity(4 + entry_len);
    body.push(0);
    body.push(((entry_len >> 16) & 0xFF) as u8);
    body.push(((entry_len >> 8) & 0xFF) as u8);
    body.push((entry_len & 0xFF) as u8);
    body.push(((cert_der.len() >> 16) & 0xFF) as u8);
    body.push(((cert_der.len() >> 8) & 0xFF) as u8);
    body.push((cert_der.len() & 0xFF) as u8);
    body.extend_from_slice(cert_der);
    body.extend_from_slice(&[0x00, 0x00]);
    wrap_handshake(HS_CERTIFICATE, &body)
}

pub(super) fn build_certificate_verify(
    signing_key: &P256SigningKey,
    transcript_hash: &[u8; 32],
) -> Vec<u8> {
    let mut content = [0x20u8; 130];
    content[64..97].copy_from_slice(b"TLS 1.3, server CertificateVerify");
    content[97] = 0x00;
    content[98..130].copy_from_slice(transcript_hash);
    let sig_der = signing_key.sign_der(&content);

    let mut body = Vec::with_capacity(4 + sig_der.len());
    body.extend_from_slice(&SIG_ECDSA_SECP256R1_SHA256.to_be_bytes());
    body.extend_from_slice(&(sig_der.len() as u16).to_be_bytes());
    body.extend_from_slice(&sig_der);
    wrap_handshake(HS_CERTIFICATE_VERIFY, &body)
}

pub(super) fn build_finished(
    base_key: &[u8; 32],
    transcript_hash: &[u8; 32],
) -> io::Result<Vec<u8>> {
    let verify = compute_finished_verify_data(base_key, transcript_hash)?;
    Ok(wrap_handshake(HS_FINISHED, &verify))
}

pub(super) fn compute_finished_verify_data(
    base_key: &[u8; 32],
    transcript_hash: &[u8; 32],
) -> io::Result<[u8; 32]> {
    let mut fin_key = [0u8; 32];
    hkdf_expand_label(base_key, b"finished", b"", &mut fin_key)?;
    type HmacSha256 = Hmac<Sha256>;
    let mut mac = <HmacSha256 as Mac>::new_from_slice(&fin_key)
        .map_err(|_| io::Error::other("hmac init failed"))?;
    fin_key.zeroize();
    mac.update(transcript_hash);
    let out: [u8; 32] = mac.finalize().into_bytes().into();
    Ok(out)
}

pub(super) fn hkdf_extract(salt: &[u8], ikm: &[u8]) -> [u8; 32] {
    let (prk, _) = Hkdf::<Sha256>::extract(Some(salt), ikm);
    prk.into()
}

pub(super) fn hkdf_expand_label(
    secret: &[u8; 32],
    label: &[u8],
    context: &[u8],
    out: &mut [u8],
) -> io::Result<()> {
    let full_label_len = 6 + label.len();
    let info_len = 2 + 1 + full_label_len + 1 + context.len();
    let hk = Hkdf::<Sha256>::from_prk(secret).map_err(|_| io::Error::other("hkdf invalid prk"))?;
    let mut stack = [0u8; 64];
    if info_len <= stack.len() {
        let mut pos = 0usize;
        let len_bytes = (out.len() as u16).to_be_bytes();
        if let Some(dst) = stack.get_mut(pos..pos + 2) {
            dst.copy_from_slice(&len_bytes);
        }
        pos += 2;
        if let Some(b) = stack.get_mut(pos) {
            *b = full_label_len as u8;
        }
        pos += 1;
        if let Some(dst) = stack.get_mut(pos..pos + 6) {
            dst.copy_from_slice(b"tls13 ");
        }
        pos += 6;
        if let Some(dst) = stack.get_mut(pos..pos + label.len()) {
            dst.copy_from_slice(label);
        }
        pos += label.len();
        if let Some(b) = stack.get_mut(pos) {
            *b = context.len() as u8;
        }
        pos += 1;
        if let Some(dst) = stack.get_mut(pos..pos + context.len()) {
            dst.copy_from_slice(context);
        }
        pos += context.len();
        let info = stack
            .get(..pos)
            .ok_or_else(|| io::Error::other("hkdf info buffer error"))?;
        return hk
            .expand(info, out)
            .map_err(|_| io::Error::other("hkdf expand failed"));
    }
    let mut info = Vec::with_capacity(info_len);
    info.extend_from_slice(&(out.len() as u16).to_be_bytes());
    info.push(full_label_len as u8);
    info.extend_from_slice(b"tls13 ");
    info.extend_from_slice(label);
    info.push(context.len() as u8);
    info.extend_from_slice(context);
    hk.expand(&info, out)
        .map_err(|_| io::Error::other("hkdf expand failed"))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct SlowReader {
        delay: Duration,
    }

    impl Read for SlowReader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            std::thread::sleep(self.delay);
            buf[0] = REC_HANDSHAKE;
            Ok(1)
        }
    }

    #[test]
    fn read_plaintext_handshake_enforces_total_deadline() {
        let mut reader = SlowReader {
            delay: Duration::from_millis(25),
        };
        let mut timeouts = Vec::new();
        let deadline = Instant::now() + Duration::from_millis(60);
        let err = read_plaintext_handshake(&mut reader, deadline, &mut |_, rem| {
            timeouts.push(rem);
        })
        .expect_err("expected TimedOut when slow reader exceeds total deadline");
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(
            timeouts.len() >= 2,
            "expected timeout callback before each read, got {timeouts:?}"
        );
        assert!(timeouts.iter().all(|d| !d.is_zero()));
        assert!(timeouts[timeouts.len() - 1] < timeouts[0]);
    }
}
