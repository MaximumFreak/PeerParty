//! Pure-Rust GameSpy wire-format, MD5, password XOR, and Master Server stream-cipher helpers.

/// Computes an RFC 1321 MD5 digest and returns it as 32 lowercase hexadecimal characters.
pub(crate) fn md5_hex(input: &[u8]) -> String {
    let digest = md5(input);
    peerparty_core::hex(&digest)
}

/// Computes an RFC 1321 16-byte MD5 digest.
pub(crate) fn md5(input: &[u8]) -> [u8; 16] {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10,
        15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613,
        0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193,
        0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d,
        0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122,
        0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa,
        0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244,
        0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb,
        0xeb86d391,
    ];

    let bit_len = (input.len() as u64).wrapping_mul(8);
    let mut msg = Vec::with_capacity(input.len() + 72);
    msg.extend_from_slice(input);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_le_bytes());

    let mut a0: u32 = 0x67452301;
    let mut b0: u32 = 0xefcdab89;
    let mut c0: u32 = 0x98badcfe;
    let mut d0: u32 = 0x10325476;

    let (chunks, _) = msg.as_chunks::<64>();
    for chunk in chunks {
        let mut m = [0u32; 16];
        let (words, _) = chunk.as_chunks::<4>();
        for (dst, src) in m.iter_mut().zip(words.iter()) {
            *dst = u32::from_le_bytes(*src);
        }
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | ((!b) & d), i),
                16..=31 => ((d & b) | ((!d) & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | (!d)), (7 * i) % 16),
            };
            let tmp = d;
            d = c;
            c = b;
            let sum = a.wrapping_add(f).wrapping_add(K[i]).wrapping_add(m[g]);
            b = b.wrapping_add(sum.rotate_left(S[i]));
            a = tmp;
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }

    let mut out = [0u8; 16];
    out[0..4].copy_from_slice(&a0.to_le_bytes());
    out[4..8].copy_from_slice(&b0.to_le_bytes());
    out[8..12].copy_from_slice(&c0.to_le_bytes());
    out[12..16].copy_from_slice(&d0.to_le_bytes());
    out
}

/// GameSpy `gspassenc` linear-congruential XOR obfuscation used for `passwordenc` in GP.
pub(crate) fn gs_pass_xor(data: &mut [u8]) {
    let mut num: i32 = 0x79707367; // "gspy"
    for b in data.iter_mut() {
        num = gs_lcg_next(num);
        let mask = (num % 0xFF) as u8;
        *b ^= mask;
    }
}

fn gs_lcg_next(seed: i32) -> i32 {
    let c = seed.wrapping_mul(0x41C64E6D).wrapping_add(12345);
    c & 0x7FFF_FFFF
}

/// Decodes a GameSpy base64-encoded `passwordenc` string (uses `[` `]` `_` in place of `+` `/` `=`).
pub fn decode_gs_password(encoded: &str) -> Option<String> {
    let mut raw = gs_b64_decode(encoded)?;
    gs_pass_xor(&mut raw);
    // Trim any trailing NUL bytes.
    while raw.last() == Some(&0) {
        raw.pop();
    }
    String::from_utf8(raw).ok()
}

/// Encodes a password using GameSpy `gspassenc` + GameSpy base64.
#[cfg(test)]
pub(crate) fn encode_gs_password(plain: &str) -> String {
    let mut raw = plain.as_bytes().to_vec();
    gs_pass_xor(&mut raw);
    gs_b64_encode(&raw)
}

fn gs_b64_val(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'[' | b'+' => Some(62),
        b']' | b'/' => Some(63),
        _ => None,
    }
}

pub(crate) fn gs_b64_decode(s: &str) -> Option<Vec<u8>> {
    let bytes = s.as_bytes();
    if bytes.len() > 1024 {
        return None;
    }
    let mut out = Vec::with_capacity((bytes.len() * 3) / 4);
    let mut buf: u32 = 0;
    let mut bits: u32 = 0;
    for &b in bytes {
        if b == b'_' || b == b'=' {
            break;
        }
        let v = gs_b64_val(b)?;
        buf = (buf << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xFF) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
pub(crate) fn gs_b64_encode(data: &[u8]) -> String {
    const ALPHA: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789[]";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    let mut i = 0;
    while i < data.len() {
        let b0 = u32::from(data[i]);
        let b1 = if i + 1 < data.len() {
            u32::from(data[i + 1])
        } else {
            0
        };
        let b2 = if i + 2 < data.len() {
            u32::from(data[i + 2])
        } else {
            0
        };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(ALPHA[((triple >> 18) & 0x3F) as usize] as char);
        out.push(ALPHA[((triple >> 12) & 0x3F) as usize] as char);
        if i + 1 < data.len() {
            out.push(ALPHA[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('_');
        }
        if i + 2 < data.len() {
            out.push(ALPHA[(triple & 0x3F) as usize] as char);
        } else {
            out.push('_');
        }
        i += 3;
    }
    out
}

/// GameStats repeating-key XOR obfuscation (`"GameSpy3D"`).
pub(crate) fn gstats_xor(data: &mut [u8]) {
    const KEY: &[u8] = b"GameSpy3D";
    for (i, b) in data.iter_mut().enumerate() {
        *b ^= KEY[i % KEY.len()];
    }
}

/// Computes the GPCM authentication proof:
/// `MD5(md5(password) + 48 spaces + user + challenge_a + challenge_b + md5(password))`.
pub(crate) fn gpcm_proof(
    password: &str,
    user: &str,
    challenge_a: &str,
    challenge_b: &str,
) -> String {
    let pass_hash = md5_hex(password.as_bytes());
    let mut preimage = String::with_capacity(
        pass_hash.len() * 2 + 48 + user.len() + challenge_a.len() + challenge_b.len(),
    );
    preimage.push_str(&pass_hash);
    for _ in 0..48 {
        preimage.push(' ');
    }
    preimage.push_str(user);
    preimage.push_str(challenge_a);
    preimage.push_str(challenge_b);
    preimage.push_str(&pass_hash);
    md5_hex(preimage.as_bytes())
}

/// GameSpy `\key\value\...\final\` message parser.
///
/// Splits a buffer into zero or more complete `\final\`-terminated messages and returns
/// the parsed messages plus the byte offset consumed from `buf`.
pub fn extract_kv_messages(buf: &[u8]) -> (Vec<Vec<(String, String)>>, usize) {
    const FINAL: &[u8] = b"\\final\\";
    let mut messages = Vec::new();
    let mut cursor = 0usize;
    while cursor < buf.len() {
        let rest = &buf[cursor..];
        let Some(pos) = rest.windows(FINAL.len()).position(|w| w == FINAL) else {
            break;
        };
        let msg_bytes = &rest[..pos];
        messages.push(parse_kv_pairs(msg_bytes));
        cursor += pos + FINAL.len();
    }
    (messages, cursor)
}

/// Parses a single GameSpy backslash-delimited key-value payload (without trailing `\final\`).
pub(crate) fn parse_kv_pairs(bytes: &[u8]) -> Vec<(String, String)> {
    let text = String::from_utf8_lossy(bytes);
    let trimmed = text.strip_prefix('\\').unwrap_or(&text);
    if trimmed.is_empty() {
        return Vec::new();
    }
    let parts: Vec<&str> = trimmed.split('\\').collect();
    let mut out = Vec::with_capacity(parts.len() / 2 + 1);
    let mut i = 0;
    while i < parts.len() {
        let key = parts[i];
        let val = parts.get(i + 1).copied().unwrap_or("");
        if !key.is_empty() {
            out.push((key.to_string(), val.to_string()));
        }
        i += 2;
    }
    out
}

/// Looks up a key case-insensitively in a parsed GameSpy KV message.
pub(crate) fn kv_get<'a>(pairs: &'a [(String, String)], key: &str) -> Option<&'a str> {
    pairs
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, v)| v.as_str())
}

/// Builder for `\key\value\...\final\` GameSpy text frames.
pub(crate) struct KvBuilder {
    buf: String,
}

impl KvBuilder {
    pub(crate) fn new() -> Self {
        Self {
            buf: String::with_capacity(128),
        }
    }

    pub(crate) fn pair(&mut self, key: &str, val: &str) -> &mut Self {
        self.buf.push('\\');
        for ch in key.chars() {
            if ch != '\\' && ch != '\0' {
                self.buf.push(ch);
            }
        }
        self.buf.push('\\');
        for ch in val.chars() {
            if ch != '\\' && ch != '\0' {
                self.buf.push(ch);
            }
        }
        self
    }

    pub(crate) fn flag(&mut self, key: &str) -> &mut Self {
        self.pair(key, "")
    }

    pub(crate) fn finish(mut self) -> Vec<u8> {
        self.buf.push_str("\\final\\");
        self.buf.into_bytes()
    }
}

/// Master Server Browser `enctypex` stream cipher state.
///
/// Symmetric stream cipher keyed by `(game_key, validate_token, random_salt)`.
#[derive(Clone, Debug)]
pub(crate) struct EnctypeX {
    enc: [u8; 261],
}

impl EnctypeX {
    /// Initializes the cipher from `key` (secret game key), `validate` (8-byte client
    /// challenge), and `salt` (server-chosen header salt bytes).
    pub(crate) fn init(key: &[u8], validate: &[u8], salt: &[u8]) -> Self {
        let mut combined = validate.to_vec();
        let key_len = key.len();
        if key_len > 0 && !combined.is_empty() {
            let vlen = combined.len();
            for (i, &s) in salt.iter().enumerate() {
                let k = key[i % key_len];
                let idx = (usize::from(k).wrapping_mul(i)) % vlen;
                let prev = combined[i % vlen];
                combined[idx] ^= prev ^ s;
            }
        }

        let mut enc = [0u8; 261];
        for (i, slot) in enc[..256].iter_mut().enumerate() {
            *slot = i as u8;
        }
        let mut n1: u8 = 0;
        let mut n2: u8 = 0;
        if !combined.is_empty() {
            for i in (0..256usize).rev() {
                let t1 = Self::func5(&mut enc, i as u8, &combined, &mut n1, &mut n2);
                enc.swap(i, usize::from(t1));
            }
        }
        enc[256] = enc[1];
        enc[257] = enc[3];
        enc[258] = enc[5];
        enc[259] = enc[7];
        enc[260] = enc[usize::from(n1)];
        Self { enc }
    }

    fn func5(enc: &mut [u8; 261], id: u8, key: &[u8], n1: &mut u8, n2: &mut u8) -> u8 {
        if id == 0 {
            return 0;
        }
        let mut mask: u8 = 1;
        while mask < id {
            mask = (mask << 1) | 1;
        }
        let mut i = 0usize;
        let mut tmp: u8;
        loop {
            let idx = usize::from(*n1) % key.len();
            *n1 = (*n1).wrapping_add(1);
            if usize::from(*n1) >= key.len() {
                *n1 = 0;
            }
            *n2 = enc[usize::from(*n2)].wrapping_add(key[idx]);
            tmp = (*n2) & mask;
            i += 1;
            if tmp <= id || i > 11 {
                break;
            }
        }
        if tmp > id {
            tmp %= id;
        }
        tmp
    }

    /// Encrypts a buffer in place.
    pub(crate) fn encrypt(&mut self, data: &mut [u8]) {
        for b in data.iter_mut() {
            *b = self.encrypt_byte(*b);
        }
    }

    /// Decrypts a buffer in place.
    #[cfg(test)]
    pub(crate) fn decrypt(&mut self, data: &mut [u8]) {
        for b in data.iter_mut() {
            *b = self.decrypt_byte(*b);
        }
    }

    fn step(&mut self) -> u8 {
        let old_rotor = self.enc[256];
        let new_rotor = old_rotor.wrapping_add(1);
        self.enc[256] = new_rotor;
        let ratchet = self.enc[257].wrapping_add(self.enc[usize::from(old_rotor)]);
        self.enc[257] = ratchet;

        let last_cipher = usize::from(self.enc[260]);
        let last_plain = usize::from(self.enc[259]);
        let r_idx = usize::from(ratchet);
        let rot_idx = usize::from(new_rotor);

        let swap = self.enc[last_cipher];
        self.enc[last_cipher] = self.enc[r_idx];
        self.enc[r_idx] = self.enc[last_plain];
        self.enc[last_plain] = self.enc[rot_idx];
        self.enc[rot_idx] = swap;

        let avalanche = self.enc[258].wrapping_add(self.enc[usize::from(swap)]);
        self.enc[258] = avalanche;

        let t1 = self.enc[usize::from(self.enc[r_idx].wrapping_add(self.enc[rot_idx]))];
        let inner = self.enc[last_plain]
            .wrapping_add(self.enc[last_cipher])
            .wrapping_add(self.enc[usize::from(avalanche)]);
        let t2 = self.enc[usize::from(self.enc[usize::from(inner)])];
        t1 ^ t2
    }

    fn encrypt_byte(&mut self, plain: u8) -> u8 {
        let ks = self.step();
        let cipher = plain ^ ks;
        self.enc[259] = plain;
        self.enc[260] = cipher;
        cipher
    }

    #[cfg(test)]
    fn decrypt_byte(&mut self, cipher: u8) -> u8 {
        let ks = self.step();
        let plain = cipher ^ ks;
        self.enc[259] = plain;
        self.enc[260] = cipher;
        plain
    }
}

#[cfg(test)]
mod hex_tests {
    use super::{md5, md5_hex};

    #[test]
    fn md5_hex_matches_rfc1321_and_lowercase_format() {
        assert_eq!(md5_hex(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5_hex(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
        let all_bytes: Vec<u8> = (0u8..=255).collect();
        let expected: String = md5(&all_bytes).iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(md5_hex(&all_bytes), expected);
    }
}
