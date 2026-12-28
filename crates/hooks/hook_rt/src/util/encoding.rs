//! Text encodings the stand-ins' services speak: base64 (RFC 4648), GUID-shaped ids and
//! random text from an alphabet.

use crate::util::crypto::random_bytes;

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const B64URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
const HEX: &[u8; 16] = b"0123456789abcdef";

fn encode_base64(data: &[u8], alphabet: &[u8; 64], pad: bool) -> String {
    let (chunks, rem) = data.as_chunks::<3>();
    let cap = chunks.len() * 4
        + if pad {
            usize::from(!rem.is_empty()) * 4
        } else {
            match rem.len() {
                0 => 0,
                1 => 2,
                _ => 3,
            }
        };
    let mut out = Vec::with_capacity(cap);
    let b64 = |idx: u32| alphabet.get((idx & 63) as usize).copied().unwrap_or(b'A');
    for &[a, b, c] in chunks {
        let n = (u32::from(a) << 16) | (u32::from(b) << 8) | u32::from(c);
        out.extend_from_slice(&[b64(n >> 18), b64(n >> 12), b64(n >> 6), b64(n)]);
    }
    match *rem {
        [a] => {
            let n = u32::from(a) << 16;
            out.push(b64(n >> 18));
            out.push(b64(n >> 12));
            if pad {
                out.extend_from_slice(b"==");
            }
        }
        [a, b] => {
            let n = (u32::from(a) << 16) | (u32::from(b) << 8);
            out.push(b64(n >> 18));
            out.push(b64(n >> 12));
            out.push(b64(n >> 6));
            if pad {
                out.push(b'=');
            }
        }
        _ => {}
    }
    String::from_utf8(out).unwrap_or_default()
}

/// Base64 (RFC 4648 section 4), padded.
pub fn base64(data: &[u8]) -> String {
    encode_base64(data, B64, true)
}

/// Base64url without padding (RFC 4648 section 5), as JWTs use.
pub fn base64url(data: &[u8]) -> String {
    encode_base64(data, B64URL, false)
}

/// Either alphabet, padded or not, line breaks skipped. None for any other character.
pub fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity((text.len() / 4) * 3 + 2);
    let mut acc = 0u32;
    let mut bits = 0;
    for c in text.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' | b'\r' | b'\n' => continue,
            _ => return None,
        };
        acc = acc << 6 | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

/// Lowercase hex.
pub fn hex(data: &[u8]) -> String {
    let mut out = Vec::with_capacity(data.len() * 2);
    for &b in data {
        out.push(HEX.get((b >> 4) as usize).copied().unwrap_or(b'0'));
        out.push(HEX.get((b & 0x0f) as usize).copied().unwrap_or(b'0'));
    }
    String::from_utf8(out).unwrap_or_default()
}

/// Decodes an even-length hexadecimal string (upper or lower case) into bytes.
/// Returns `None` if `s` has odd length or contains any non-hex character.
pub fn unhex(s: &str) -> Option<Vec<u8>> {
    let bytes = s.as_bytes();
    if !bytes.len().is_multiple_of(2) {
        return None;
    }
    let val = |b: u8| match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    };
    let (pairs, _) = bytes.as_chunks::<2>();
    let mut out = Vec::with_capacity(pairs.len());
    for &[hi, lo] in pairs {
        out.push((val(hi)? << 4) | val(lo)?);
    }
    Some(out)
}

/// 16 bytes as a GUID's text (`8-4-4-4-12` lowercase hex digits).
pub fn guid(id: &[u8; 16]) -> String {
    let mut buf = [0u8; 36];
    let mut pos = 0;
    for (i, &b) in id.iter().enumerate() {
        if matches!(i, 4 | 6 | 8 | 10) {
            if let Some(slot) = buf.get_mut(pos) {
                *slot = b'-';
            }
            pos += 1;
        }
        if let Some(hi) = buf.get_mut(pos) {
            *hi = HEX.get((b >> 4) as usize).copied().unwrap_or(b'0');
        }
        if let Some(lo) = buf.get_mut(pos + 1) {
            *lo = HEX.get((b & 0x0f) as usize).copied().unwrap_or(b'0');
        }
        pos += 2;
    }
    std::str::from_utf8(&buf).unwrap_or_default().to_owned()
}

/// A random GUID-shaped id.
pub fn uuid() -> String {
    let bytes = random_bytes(16);
    guid(&std::array::from_fn(|i| bytes.get(i).copied().unwrap_or(0)))
}

/// Parses a 32-hex-digit id (with optional `-` separators and surrounding whitespace)
/// into a [`peerparty_core::PeerId`]. Rejects signed prefixes like `+1` or non-hex input.
pub fn peer_from_hex(raw: &str) -> Option<peerparty_core::PeerId> {
    let mut out = [0u8; 16];
    let mut nibbles = 0usize;
    for b in raw.trim().bytes() {
        let nibble = match b {
            b'-' => continue,
            b'0'..=b'9' => b - b'0',
            b'a'..=b'f' => b - b'a' + 10,
            b'A'..=b'F' => b - b'A' + 10,
            _ => return None,
        };
        if nibbles >= 32 {
            return None;
        }
        if let Some(slot) = out.get_mut(nibbles >> 1) {
            if nibbles & 1 == 0 {
                *slot = nibble << 4;
            } else {
                *slot |= nibble;
            }
        }
        nibbles += 1;
    }
    if nibbles == 32 {
        Some(peerparty_core::PeerId(out))
    } else {
        None
    }
}

/// Random text from `alphabet`.
pub fn random_text(len: usize, alphabet: &[u8]) -> String {
    let mut out = String::with_capacity(len);
    if alphabet.is_empty() {
        return out;
    }
    while out.len() < len {
        for b in random_bytes(16) {
            if out.len() < len
                && let Some(&ch) = alphabet.get(b as usize % alphabet.len())
            {
                out.push(ch as char);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_rfc_4648_vectors() {
        for (plain, enc) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64(plain.as_bytes()), enc);
            assert_eq!(base64_decode(enc).unwrap(), plain.as_bytes());
        }
        assert_eq!(base64url(&[0xfb, 0xff]), "-_8");
        assert_eq!(base64_decode("-_8").unwrap(), vec![0xfb, 0xff]);
        assert_eq!(base64_decode("Zm9v!"), None);
    }

    #[test]
    fn base64_matches_legacy_for_all_padding_and_binary_inputs() {
        let legacy = |data: &[u8]| {
            let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
            for chunk in data.chunks(3) {
                let n = (chunk[0] as u32) << 16
                    | (*chunk.get(1).unwrap_or(&0) as u32) << 8
                    | *chunk.get(2).unwrap_or(&0) as u32;
                for i in 0..4 {
                    if i <= chunk.len() {
                        out.push(B64[(n >> (18 - 6 * i)) as usize & 63] as char);
                    } else {
                        out.push('=');
                    }
                }
            }
            out
        };
        let cases: &[&[u8]] = &[
            &[],
            &[0x00],
            &[0xfb],
            &[0xff],
            &[0xfb, 0xff],
            &[0xfb, 0xef, 0xff],
            &[0x00, 0x01, 0x02, 0x03],
            b"f",
            b"fo",
            b"foo",
            b"foob",
            b"fooba",
            b"foobar",
        ];
        for &input in cases {
            let got = base64(input);
            assert_eq!(got, legacy(input), "mismatch for {input:02x?}");
            assert_eq!(got.len() % 4, 0);
            assert_eq!(base64_decode(&got), Some(input.to_vec()));
        }
        let full: Vec<u8> = (0u8..=255).collect();
        let got_full = base64(&full);
        assert_eq!(got_full, legacy(&full));
        assert_eq!(base64_decode(&got_full), Some(full));
        let buf: Vec<u8> = (0..4096).map(|i| (i * 37 + 13) as u8).collect();
        let got = base64(&buf);
        assert_eq!(got, legacy(&buf));
        assert_eq!(base64_decode(&got), Some(buf));
    }

    #[test]
    fn random_text_uses_the_alphabet() {
        let t = random_text(40, b"AB");
        assert_eq!(t.len(), 40);
        assert!(t.bytes().all(|b| b == b'A' || b == b'B'));
    }

    #[test]
    fn guids_are_8_4_4_4_12() {
        assert_eq!(guid(&[0xab; 16]), "abababab-abab-abab-abab-abababababab");
        let u = uuid();
        assert_eq!(
            u.split('-').map(str::len).collect::<Vec<_>>(),
            [8, 4, 4, 4, 12]
        );
        assert_ne!(u, uuid());
    }

    #[test]
    fn peer_from_hex_parses_uuids_and_rejects_bad_input() {
        let bytes = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
        let expected = peerparty_core::PeerId(bytes);
        let zeros = peerparty_core::PeerId([0u8; 16]);
        let ones = peerparty_core::PeerId([0xffu8; 16]);
        assert_eq!(
            peer_from_hex("  01020304-0506-0708-090a-0b0c0d0e0f10 \n"),
            Some(expected)
        );
        assert_eq!(
            peer_from_hex("\t01020304-0506-0708-090a-0b0c0d0e0f10\r\n"),
            Some(expected)
        );
        assert_eq!(
            peer_from_hex("\u{00a0}01020304-0506-0708-090a-0b0c0d0e0f10\u{00a0}"),
            Some(expected)
        );
        assert_eq!(
            peer_from_hex("0102030405060708090a0b0c0d0e0f10"),
            Some(expected)
        );
        assert_eq!(
            peer_from_hex("0102030405060708090A0B0C0D0E0F10"),
            Some(expected)
        );
        assert_eq!(
            peer_from_hex("01020304-0506-0708-090A-0b0C0d0E0f10"),
            Some(expected)
        );
        assert_eq!(
            peer_from_hex("--01020304-0506-0708-090a-0b0c0d0e0f10--"),
            Some(expected)
        );
        assert_eq!(
            peer_from_hex("00000000-0000-0000-0000-000000000000"),
            Some(zeros)
        );
        assert_eq!(
            peer_from_hex("ffffffff-ffff-ffff-ffff-ffffffffffff"),
            Some(ones)
        );
        assert_eq!(
            peer_from_hex("FFFFFFFF-FFFF-FFFF-FFFF-FFFFFFFFFFFF"),
            Some(ones)
        );

        // Braced UUIDs are rejected because only '-' separators are skipped.
        assert_eq!(
            peer_from_hex("{01020304-0506-0708-090a-0b0c0d0e0f10}"),
            None
        );
        assert_eq!(peer_from_hex(""), None);
        assert_eq!(peer_from_hex("   "), None);
        assert_eq!(peer_from_hex("--------------------------------"), None);
        assert_eq!(peer_from_hex("+102030405060708090a0b0c0d0e0f10"), None);
        assert_eq!(peer_from_hex("01020304"), None);
        assert_eq!(peer_from_hex("0102030405060708090a0b0c0d0e0f1"), None);
        assert_eq!(peer_from_hex("0102030405060708090a0b0c0d0e0f100"), None);
        assert_eq!(peer_from_hex("0102030405060708090a0b0c0d0e0f1000"), None);
        assert_eq!(peer_from_hex("zz02030405060708090a0b0c0d0e0f10"), None);
        assert_eq!(peer_from_hex("01020304-0506-0708-090g-0b0c0d0e0f10"), None);
        assert_eq!(peer_from_hex("01020304-0506-0708-090G-0b0c0d0e0f10"), None);
        assert_eq!(peer_from_hex("01020304 05060708090a0b0c0d0e0f10"), None);
        assert_eq!(peer_from_hex("01020304\t05060708090a0b0c0d0e0f10"), None);
        assert_eq!(peer_from_hex("0102é304-0506-0708-090a-0b0c0d0e0f10"), None);
        assert_eq!(peer_from_hex("01020304-0506-0708-090a-0b0c0d0e0f1🦀"), None);
    }

    #[test]
    fn base64url_matches_legacy_for_all_padding_and_binary_inputs() {
        let legacy = |d: &[u8]| {
            base64(d)
                .trim_end_matches('=')
                .replace('+', "-")
                .replace('/', "_")
        };
        let cases: &[&[u8]] = &[
            &[],
            &[0x00],
            &[0xfb],
            &[0xff],
            &[0xfb, 0xff],
            &[0xfb, 0xef, 0xff],
            &[0x00, 0x01, 0x02, 0x03],
            b"f",
            b"fo",
            b"foo",
            b"foob",
        ];
        for &input in cases {
            let got = base64url(input);
            assert_eq!(got, legacy(input), "mismatch for {input:02x?}");
            assert!(!got.contains('='));
            assert!(!got.contains('+'));
            assert!(!got.contains('/'));
            assert_eq!(base64_decode(&got), Some(input.to_vec()));
        }
        let buf: Vec<u8> = (0..4096).map(|i| (i * 37 + 13) as u8).collect();
        let got = base64url(&buf);
        assert_eq!(got, legacy(&buf));
        assert_eq!(base64_decode(&got), Some(buf));
    }

    #[test]
    fn hex_matches_legacy_for_edges_all_bytes_and_large_buffer() {
        let legacy = |d: &[u8]| -> String { d.iter().map(|b| format!("{b:02x}")).collect() };
        assert_eq!(hex(&[]), "");
        assert_eq!(hex(&[0x00, 0x0f, 0x10, 0xff]), "000f10ff");
        let all_bytes: Vec<u8> = (0u8..=255).collect();
        assert_eq!(hex(&all_bytes), legacy(&all_bytes));
        let large: Vec<u8> = (0..65536).map(|i| (i * 73 + 5) as u8).collect();
        assert_eq!(hex(&large), legacy(&large));
    }

    #[test]
    fn unhex_round_trips_and_rejects_invalid_input() {
        assert_eq!(unhex(""), Some(vec![]));
        assert_eq!(
            unhex("000f10FFaB"),
            Some(vec![0x00, 0x0f, 0x10, 0xff, 0xab])
        );
        assert_eq!(unhex("0"), None);
        assert_eq!(unhex("abc"), None);
        assert_eq!(unhex("zz"), None);
        assert_eq!(unhex("0g"), None);
        assert_eq!(unhex("éé"), None);
        let all_bytes: Vec<u8> = (0u8..=255).collect();
        assert_eq!(unhex(&hex(&all_bytes)), Some(all_bytes));
    }

    #[test]
    fn guid_matches_legacy_format_and_edges() {
        let legacy = |id: &[u8; 16]| {
            let h = hex(id);
            format!(
                "{}-{}-{}-{}-{}",
                &h[..8],
                &h[8..12],
                &h[12..16],
                &h[16..20],
                &h[20..]
            )
        };
        let samples: &[[u8; 16]] = &[
            [0x00; 16],
            [0xff; 16],
            [
                0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd,
                0xee, 0xff,
            ],
            [
                0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e,
                0x0f, 0x10,
            ],
        ];
        for id in samples {
            let got = guid(id);
            assert_eq!(got.len(), 36);
            assert_eq!(got, legacy(id));
        }
        assert_eq!(guid(&[0x00; 16]), "00000000-0000-0000-0000-000000000000");
        assert_eq!(guid(&[0xff; 16]), "ffffffff-ffff-ffff-ffff-ffffffffffff");
        assert_eq!(
            guid(&[
                0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e,
                0x0f, 0x10,
            ]),
            "01020304-0506-0708-090a-0b0c0d0e0f10"
        );
    }

    #[test]
    fn base64_decode_handles_empty_invalid_and_160b() {
        assert_eq!(base64_decode(""), Some(Vec::new()));
        assert_eq!(base64_decode("ab$d"), None);
        let payload: Vec<u8> = (0u8..160).collect();
        let encoded = base64(&payload);
        assert_eq!(base64_decode(&encoded), Some(payload));
    }
}
