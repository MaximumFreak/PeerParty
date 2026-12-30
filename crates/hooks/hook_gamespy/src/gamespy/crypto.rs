//! Pure-Rust GameSpy wire-format, MD5, password XOR, and Master Server stream-cipher helpers.

pub(crate) use peerparty_core::md5::{md5, md5_hex};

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
        if let Some(&k) = KEY.get(i % KEY.len()) {
            *b ^= k;
        }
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
    while let Some(rest) = buf.get(cursor..) {
        if rest.is_empty() {
            break;
        }
        let Some(pos) = rest.windows(FINAL.len()).position(|w| w == FINAL) else {
            break;
        };
        let Some(msg_bytes) = rest.get(..pos) else {
            break;
        };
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
    let mut out = Vec::new();
    let mut parts = trimmed.split('\\');
    while let Some(key) = parts.next() {
        let val = parts.next().unwrap_or("");
        if !key.is_empty() {
            out.push((key.to_string(), val.to_string()));
        }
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
                let k = key.get(i % key_len).copied().unwrap_or(0);
                let idx = (usize::from(k).wrapping_mul(i)) % vlen;
                let prev = combined.get(i % vlen).copied().unwrap_or(0);
                if let Some(slot) = combined.get_mut(idx) {
                    *slot ^= prev ^ s;
                }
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
        enc[260] = enc.get(usize::from(n1)).copied().unwrap_or(0);
        Self { enc }
    }

    fn func5(enc: &mut [u8; 261], id: u8, key: &[u8], n1: &mut u8, n2: &mut u8) -> u8 {
        if id == 0 || key.is_empty() {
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
            let e = enc.get(usize::from(*n2)).copied().unwrap_or(0);
            let k = key.get(idx).copied().unwrap_or(0);
            *n2 = e.wrapping_add(k);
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

    #[inline]
    fn enc_get(&self, idx: usize) -> u8 {
        self.enc.get(idx).copied().unwrap_or(0)
    }

    #[inline]
    fn enc_set(&mut self, idx: usize, val: u8) {
        if let Some(slot) = self.enc.get_mut(idx) {
            *slot = val;
        }
    }

    fn step(&mut self) -> u8 {
        let old_rotor = self.enc[256];
        let new_rotor = old_rotor.wrapping_add(1);
        self.enc[256] = new_rotor;
        let ratchet = self.enc[257].wrapping_add(self.enc_get(usize::from(old_rotor)));
        self.enc[257] = ratchet;

        let last_cipher = usize::from(self.enc[260]);
        let last_plain = usize::from(self.enc[259]);
        let r_idx = usize::from(ratchet);
        let rot_idx = usize::from(new_rotor);

        let swap = self.enc_get(last_cipher);
        self.enc_set(last_cipher, self.enc_get(r_idx));
        self.enc_set(r_idx, self.enc_get(last_plain));
        self.enc_set(last_plain, self.enc_get(rot_idx));
        self.enc_set(rot_idx, swap);

        let avalanche = self.enc[258].wrapping_add(self.enc_get(usize::from(swap)));
        self.enc[258] = avalanche;

        let t1 = self.enc_get(usize::from(
            self.enc_get(r_idx).wrapping_add(self.enc_get(rot_idx)),
        ));
        let inner = self
            .enc_get(last_plain)
            .wrapping_add(self.enc_get(last_cipher))
            .wrapping_add(self.enc_get(usize::from(avalanche)));
        let t2 = self.enc_get(usize::from(self.enc_get(usize::from(inner))));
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
        let expected = peerparty_core::hex(&md5(&all_bytes));
        assert_eq!(md5_hex(&all_bytes), expected);
    }
}
