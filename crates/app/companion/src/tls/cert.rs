//! Minimal DER X.509 v3 ECDSA P-256 self-signed certificate builder for Companion Screen TLS 1.3.
//!
//! Uses `ecdsa-with-SHA256` (`1.2.840.10045.4.3.2`) + `secp256r1` (`1.2.840.10045.3.1.7`)
//! and dynamic `[now - 1 day, now + 365 days]` UTC validity so Chrome, Safari (iOS/iPadOS/
//! macOS `trustd` <=825 days), Firefox, and Edge all accept the certificate cleanly.

use std::net::Ipv4Addr;
use std::time::{SystemTime, UNIX_EPOCH};

use super::p256::P256SigningKey;

fn push_der_tlv_header(out: &mut Vec<u8>, tag: u8, len: usize) {
    out.push(tag);
    if len < 0x80 {
        out.push(len as u8);
    } else if len <= 0xFF {
        out.push(0x81);
        out.push(len as u8);
    } else {
        out.push(0x82);
        out.push((len >> 8) as u8);
        out.push((len & 0xFF) as u8);
    }
}

fn der_tlv(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(content.len() + 5);
    push_der_tlv_header(&mut out, tag, content.len());
    out.extend_from_slice(content);
    out
}

fn der_seq(parts: &[Vec<u8>]) -> Vec<u8> {
    let total: usize = parts.iter().map(Vec::len).sum();
    let mut out = Vec::with_capacity(total + 5);
    push_der_tlv_header(&mut out, 0x30, total);
    for p in parts {
        out.extend_from_slice(p);
    }
    out
}

fn der_bit_string(bytes: &[u8]) -> Vec<u8> {
    let mut body = Vec::with_capacity(bytes.len() + 1);
    body.push(0x00); // 0 unused bits
    body.extend_from_slice(bytes);
    der_tlv(0x03, &body)
}

fn der_oid(encoded: &[u8]) -> Vec<u8> {
    der_tlv(0x06, encoded)
}

/// Converts a Unix timestamp (seconds since 1970-01-01) into civil `(year, month, day, h, m, s)`
/// using Howard Hinnant's branchless Gregorian calendar algorithm.
fn unix_to_utc(secs: i64) -> (i64, u32, u32, u32, u32, u32) {
    let days = secs.div_euclid(86_400);
    let sec_of_day = secs.rem_euclid(86_400) as u32;
    let hour = sec_of_day / 3600;
    let min = (sec_of_day % 3600) / 60;
    let sec = sec_of_day % 60;

    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097) as u64;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36524 - day_of_era / 146_096) / 365;
    let y = year_of_era as i64 + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_part = (5 * day_of_year + 2) / 153;
    let d = day_of_year - (153 * month_part + 2) / 5 + 1;
    let m = if month_part < 10 {
        month_part + 3
    } else {
        month_part - 9
    };
    let year = y + i64::from(m <= 2);
    (year, m as u32, d as u32, hour, min, sec)
}

fn der_time(unix_secs: i64) -> Vec<u8> {
    let (year, month, day, hour, min, sec) = unix_to_utc(unix_secs);
    if (1950..=2049).contains(&year) {
        let s = format!(
            "{:02}{:02}{:02}{:02}{:02}{:02}Z",
            year.rem_euclid(100),
            month,
            day,
            hour,
            min,
            sec
        );
        der_tlv(0x17, s.as_bytes()) // UTCTime
    } else {
        let s = format!(
            "{:04}{:02}{:02}{:02}{:02}{:02}Z",
            year, month, day, hour, min, sec
        );
        der_tlv(0x18, s.as_bytes()) // GeneralizedTime
    }
}

/// Builds a self-signed ECDSA P-256 (`secp256r1`) X.509 v3 DER certificate with Subject
/// Alternative Names covering `localhost`, `127.0.0.1`, and every IPv4 in `lan_ips`, and
/// a dynamic `[now - 1 day, now + 365 days]` validity window.
pub(super) fn build_p256_x509_cert(signing_key: &P256SigningKey, lan_ips: &[Ipv4Addr]) -> Vec<u8> {
    // Signature AlgorithmIdentifier: ecdsa-with-SHA256 (1.2.840.10045.4.3.2)
    // RFC 5758 §3.2: parameters MUST be omitted.
    let sig_alg_id = der_seq(&[der_oid(&[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x04, 0x03, 0x02])]);

    // SubjectPublicKeyInfo AlgorithmIdentifier:
    // id-ecPublicKey (1.2.840.10045.2.1) + secp256r1 / prime256v1 (1.2.840.10045.3.1.7)
    let pub_alg_id = der_seq(&[
        der_oid(&[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x02, 0x01]),
        der_oid(&[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x03, 0x01, 0x07]),
    ]);

    // Version v3: [0] EXPLICIT INTEGER 2
    let version = der_tlv(0xA0, &der_tlv(0x02, &[0x02]));

    // Positive 16-byte serial number (clear MSB so ASN.1 integer stays positive)
    let mut serial = peerparty_base::random_array::<16>();
    serial[0] = (serial[0] & 0x7F) | 0x01;
    let serial_der = der_tlv(0x02, &serial);

    // Subject & Issuer: CN=PeerParty Companion Screen
    let cn_atv = der_seq(&[
        der_oid(&[0x55, 0x04, 0x03]),
        der_tlv(0x0C, b"PeerParty Companion Screen"),
    ]);
    let rdn = der_tlv(0x31, &cn_atv);
    let name = der_seq(&[rdn]);

    // Dynamic validity: [now - 1 day, now + 365 days] (<= 398d Chrome / <= 825d Apple).
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(1_735_689_600); // 2025-01-01 fallback if clock unset
    let not_before = now_secs.saturating_sub(86_400);
    let not_after = now_secs.saturating_add(365 * 86_400);
    let validity = der_seq(&[der_time(not_before), der_time(not_after)]);

    // SubjectPublicKeyInfo: uncompressed SEC1 P-256 public key (65 bytes)
    let spki = der_seq(&[
        pub_alg_id,
        der_bit_string(signing_key.public_key_uncompressed()),
    ]);

    // Extensions: BasicConstraints, KeyUsage, ExtendedKeyUsage, SubjectAltName
    let ext_bc = der_seq(&[
        der_oid(&[0x55, 0x1D, 0x13]), // 2.5.29.19
        der_tlv(0x01, &[0xFF]),       // critical = TRUE
        der_tlv(0x04, &der_seq(&[])), // CA = FALSE (default)
    ]);
    let ext_ku = der_seq(&[
        der_oid(&[0x55, 0x1D, 0x0F]),                 // 2.5.29.15
        der_tlv(0x01, &[0xFF]),                       // critical = TRUE
        der_tlv(0x04, &der_tlv(0x03, &[0x07, 0x80])), // digitalSignature
    ]);
    let ext_eku = der_seq(&[
        der_oid(&[0x55, 0x1D, 0x25]), // 2.5.29.37
        der_tlv(
            0x04,
            &der_seq(&[der_oid(&[0x2B, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x01])]),
        ),
    ]);

    let mut san_entries = vec![
        der_tlv(0x82, b"localhost"),
        der_tlv(0x87, &Ipv4Addr::LOCALHOST.octets()),
    ];
    for &ip in lan_ips {
        if ip != Ipv4Addr::LOCALHOST {
            san_entries.push(der_tlv(0x87, &ip.octets()));
        }
    }
    let ext_san = der_seq(&[
        der_oid(&[0x55, 0x1D, 0x11]), // 2.5.29.17
        der_tlv(0x04, &der_seq(&san_entries)),
    ]);

    let extensions = der_tlv(0xA3, &der_seq(&[ext_bc, ext_ku, ext_eku, ext_san]));

    let tbs = der_seq(&[
        version,
        serial_der,
        sig_alg_id.clone(),
        name.clone(),
        validity,
        name,
        spki,
        extensions,
    ]);
    let sig_der = signing_key.sign_der(&tbs);
    der_seq(&[tbs, sig_alg_id, der_bit_string(&sig_der)])
}
