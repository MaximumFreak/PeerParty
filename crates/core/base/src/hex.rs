//! Lowercase hex for keys, ids and checksums.

pub(crate) const HEX: &[u8; 16] = b"0123456789abcdef";

pub(crate) fn encode_hex_buf(bytes: &[u8], out: &mut [u8]) {
    for ([hi, lo], &b) in out.as_chunks_mut::<2>().0.iter_mut().zip(bytes) {
        *hi = HEX.get(usize::from(b >> 4)).copied().unwrap_or(b'0');
        *lo = HEX.get(usize::from(b & 0x0f)).copied().unwrap_or(b'0');
    }
}

/// Encodes `b` as a lowercase hexadecimal string.
pub fn hex(b: &[u8]) -> String {
    let mut out = vec![0u8; b.len() * 2];
    encode_hex_buf(b, &mut out);
    // `encode_hex_buf` writes only ASCII lowercase hex digits from `HEX`.
    String::from_utf8(out).unwrap_or_default()
}

#[inline]
const fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Exactly `N` bytes' worth of hex digits (either case; surrounding whitespace is
/// ignored), else `None`.
pub fn unhex<const N: usize>(s: &str) -> Option<[u8; N]> {
    let bytes = s.trim().as_bytes();
    let (pairs, rem) = bytes.as_chunks::<2>();
    if !rem.is_empty() || pairs.len() != N {
        return None;
    }
    let mut out = [0u8; N];
    for (x, &[hi_b, lo_b]) in out.iter_mut().zip(pairs) {
        let hi = hex_nibble(hi_b)?;
        let lo = hex_nibble(lo_b)?;
        *x = (hi << 4) | lo;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_and_rejects_junk() {
        assert_eq!(hex(&[0x00, 0xab, 0x7f]), "00ab7f");
        assert_eq!(unhex::<3>(" 00AB7f\n"), Some([0x00, 0xab, 0x7f]));
        assert_eq!(unhex::<3>("00ab7"), None);
        assert_eq!(unhex::<3>("00ab7f00"), None);
        // from_str_radix alone takes a sign: "+f" would read as 0x0f.
        assert_eq!(unhex::<2>("+f+f"), None);
        assert_eq!(unhex::<2>("xyzw"), None);
        assert_eq!(unhex::<1>("\u{e9}"), None);
    }

    #[test]
    fn hex_edge_cases_and_parity() {
        assert_eq!(hex(&[]), "");
        assert_eq!(hex(&[0x00]), "00");
        assert_eq!(hex(&[0x0f]), "0f");
        assert_eq!(hex(&[0x10]), "10");
        assert_eq!(hex(&[0xff]), "ff");

        let all_bytes: Vec<u8> = (0u8..=255).collect();
        let expected_all: String = all_bytes.iter().map(|x| format!("{x:02x}")).collect();
        assert_eq!(hex(&all_bytes), expected_all);
    }

    #[test]
    fn unhex_edge_cases() {
        assert_eq!(unhex::<0>(""), Some([]));
        assert_eq!(unhex::<0>("  \t\n "), Some([]));
        assert_eq!(unhex::<0>("00"), None);

        assert_eq!(unhex::<4>("0a1B2c3D"), Some([0x0a, 0x1b, 0x2c, 0x3d]));
        assert_eq!(unhex::<1>("+f"), None);
        assert_eq!(unhex::<1>("-1"), None);
        assert_eq!(unhex::<2>("00"), None);
        assert_eq!(unhex::<2>("001"), None);
        assert_eq!(unhex::<2>("00112"), None);
        assert_eq!(unhex::<2>("001122"), None);

        for invalid in [
            "0/", "0:", "0@", "0G", "0`", "0g", "/0", ":0", "@0", "G0", "`0", "g0",
        ] {
            assert_eq!(unhex::<1>(invalid), None);
        }

        assert_eq!(unhex::<1>("\u{e9}"), None);
        assert_eq!(unhex::<2>("00\u{e9}"), None);
        assert_eq!(unhex::<2>("\u{00ff}\u{00ff}"), None);

        for byte in 0u8..=255 {
            assert_eq!(unhex::<1>(&format!("{byte:02x}")), Some([byte]));
            assert_eq!(unhex::<1>(&format!("{byte:02X}")), Some([byte]));
        }
    }
}
