//! Minimal DER X.509 v3 Ed25519 self-signed certificate builder for Companion Screen TLS 1.3.

use std::net::Ipv4Addr;

use ed25519_dalek::{Signer, SigningKey};

fn der_tlv(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(content.len() + 5);
    out.push(tag);
    let len = content.len();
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
    out.extend_from_slice(content);
    out
}

fn der_seq(parts: &[Vec<u8>]) -> Vec<u8> {
    let total: usize = parts.iter().map(Vec::len).sum();
    let mut body = Vec::with_capacity(total);
    for p in parts {
        body.extend_from_slice(p);
    }
    der_tlv(0x30, &body)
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

/// Builds a self-signed Ed25519 X.509 v3 DER certificate with Subject Alternative Names
/// covering `localhost`, `127.0.0.1`, and every IPv4 in `lan_ips`.
pub(super) fn build_ed25519_x509_cert(
    signing_key: &SigningKey,
    pub_bytes: &[u8; 32],
    lan_ips: &[Ipv4Addr],
) -> Vec<u8> {
    // OID 1.3.101.112 (id-Ed25519) -> 2B 65 70
    let alg_id = der_seq(&[der_oid(&[0x2B, 0x65, 0x70])]);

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

    // Validity: 2025-01-01T00:00:00Z to 2035-01-01T00:00:00Z
    let validity = der_seq(&[
        der_tlv(0x17, b"250101000000Z"),
        der_tlv(0x17, b"350101000000Z"),
    ]);

    // SubjectPublicKeyInfo
    let spki = der_seq(&[alg_id.clone(), der_bit_string(pub_bytes)]);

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
        alg_id.clone(),
        name.clone(),
        validity,
        name,
        spki,
        extensions,
    ]);
    let sig = signing_key.sign(&tbs).to_bytes();
    der_seq(&[tbs, alg_id, der_bit_string(&sig)])
}
