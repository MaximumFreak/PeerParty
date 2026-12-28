//! Hash, cipher, JWT, and randomness primitives checked against the standards' test
//! vectors below: SHA-256 (via `sha2`), HMAC-SHA256 (via `peerparty_core`), SHA-1,
//! MD5 (RFC 1321), AES-128/256 (FIPS 197) with CBC and GCM (NIST SP 800-38D), HS256 JWT
//! signing, and the OS's secure random bytes.
//!
//! Shared by the stand-ins: Photon's payload encryption (photon/crypto.rs), Unity
//! Relay's DTLS (ugs/dtls.rs), Demonware's tickets (demonware/crypto.rs), the
//! WebSocket handshake (util/ws.rs) and storage checksums (eos/storage.rs,
//! galaxy/ext.rs). None of it needs to resist an attacker on the LAN.

// ---------------------------------------------------------------- randomness

/// Random bytes from the OS's secure random source.
pub fn random_bytes(n: usize) -> Vec<u8> {
    let mut out = vec![0u8; n];
    peerparty_core::inet::crypto::random(&mut out);
    out
}

// ---------------------------------------------------------------- SHA-256

/// Computes the SHA-256 digest of `data` (FIPS 180-4).
pub fn sha256(data: &[u8]) -> [u8; 32] {
    use sha2::Digest;
    sha2::Sha256::digest(data).into()
}

// ---------------------------------------------------------------- AES-256

fn sbox() -> &'static ([u8; 256], [u8; 256]) {
    use std::sync::OnceLock;
    static T: OnceLock<([u8; 256], [u8; 256])> = OnceLock::new();
    T.get_or_init(|| {
        // Build the S-box from the multiplicative inverse in GF(2^8) and the affine map.
        let mut s = [0u8; 256];
        let mut inv = [0u8; 256];
        let (mut p, mut q) = (1u8, 1u8);
        loop {
            // p walks the field by multiplying by 3, q by dividing by 3.
            p = p ^ (p << 1) ^ if p & 0x80 != 0 { 0x1B } else { 0 };
            q ^= q << 1;
            q ^= q << 2;
            q ^= q << 4;
            if q & 0x80 != 0 {
                q ^= 0x09;
            }
            let x = q ^ q.rotate_left(1) ^ q.rotate_left(2) ^ q.rotate_left(3) ^ q.rotate_left(4);
            s[p as usize] = x ^ 0x63;
            if p == 1 {
                break;
            }
        }
        s[0] = 0x63;
        for (i, v) in s.iter().enumerate() {
            inv[*v as usize] = i as u8;
        }
        (s, inv)
    })
}

const fn xtime(x: u8) -> u8 {
    (x << 1) ^ if x & 0x80 != 0 { 0x1B } else { 0 }
}

const fn gmul_const(mut a: u8, mut b: u8) -> u8 {
    let mut p = 0;
    while b != 0 {
        if b & 1 != 0 {
            p ^= a;
        }
        a = xtime(a);
        b >>= 1;
    }
    p
}

const fn mul_table(k: u8) -> [u8; 256] {
    let mut t = [0u8; 256];
    let mut i = 0;
    while i < 256 {
        t[i] = gmul_const(i as u8, k);
        i += 1;
    }
    t
}

const MUL9: [u8; 256] = mul_table(9);
const MUL11: [u8; 256] = mul_table(11);
const MUL13: [u8; 256] = mul_table(13);
const MUL14: [u8; 256] = mul_table(14);

/// AES with a 128-, 192- or 256-bit key.
pub struct Aes {
    rk: Vec<[u8; 16]>,
}

impl Aes {
    /// `key` is 16, 24 or 32 bytes.
    pub fn new(key: &[u8]) -> Self {
        assert!(matches!(key.len(), 16 | 24 | 32), "AES key length");
        let (s, _) = sbox();
        let nk = key.len() / 4;
        let rounds = nk + 6;
        let words = 4 * (rounds + 1);
        let mut w = [[0u8; 4]; 60];
        for i in 0..nk {
            w[i].copy_from_slice(&key[i * 4..i * 4 + 4]);
        }
        let mut rcon = 1u8;
        for i in nk..words {
            let mut t = w[i - 1];
            if i % nk == 0 {
                t = [
                    s[t[1] as usize] ^ rcon,
                    s[t[2] as usize],
                    s[t[3] as usize],
                    s[t[0] as usize],
                ];
                rcon = xtime(rcon);
            } else if nk > 6 && i % nk == 4 {
                t = t.map(|b| s[b as usize]);
            }
            for j in 0..4 {
                w[i][j] = w[i - nk][j] ^ t[j];
            }
        }
        let mut rk = vec![[0u8; 16]; rounds + 1];
        for (r, k) in rk.iter_mut().enumerate() {
            for c in 0..4 {
                k[c * 4..c * 4 + 4].copy_from_slice(&w[r * 4 + c]);
            }
        }
        Aes { rk }
    }

    /// Encrypts a single 16-byte block in place.
    pub fn encrypt_block(&self, b: &mut [u8; 16]) {
        let (s, _) = sbox();
        let last = self.rk.len() - 1;
        xor16(b, &self.rk[0]);
        for (round, rk) in self.rk.iter().enumerate().skip(1) {
            for x in b.iter_mut() {
                *x = s[*x as usize];
            }
            shift_rows(b);
            if round != last {
                let (cols, _) = b.as_chunks_mut::<4>();
                for col in cols {
                    let [a0, a1, a2, a3] = *col;
                    let all = a0 ^ a1 ^ a2 ^ a3;
                    col[0] = a0 ^ all ^ xtime(a0 ^ a1);
                    col[1] = a1 ^ all ^ xtime(a1 ^ a2);
                    col[2] = a2 ^ all ^ xtime(a2 ^ a3);
                    col[3] = a3 ^ all ^ xtime(a3 ^ a0);
                }
            }
            xor16(b, rk);
        }
    }

    /// Decrypts a single 16-byte block in place.
    pub fn decrypt_block(&self, b: &mut [u8; 16]) {
        let (_, inv) = sbox();
        let last = self.rk.len() - 1;
        xor16(b, &self.rk[last]);
        for round in (0..last).rev() {
            inv_shift_rows(b);
            for x in b.iter_mut() {
                *x = inv[*x as usize];
            }
            xor16(b, &self.rk[round]);
            if round != 0 {
                for c in 0..4 {
                    let i = c * 4;
                    let c0 = b[i] as usize;
                    let c1 = b[i + 1] as usize;
                    let c2 = b[i + 2] as usize;
                    let c3 = b[i + 3] as usize;
                    b[i] = MUL14[c0] ^ MUL11[c1] ^ MUL13[c2] ^ MUL9[c3];
                    b[i + 1] = MUL9[c0] ^ MUL14[c1] ^ MUL11[c2] ^ MUL13[c3];
                    b[i + 2] = MUL13[c0] ^ MUL9[c1] ^ MUL14[c2] ^ MUL11[c3];
                    b[i + 3] = MUL11[c0] ^ MUL13[c1] ^ MUL9[c2] ^ MUL14[c3];
                }
            }
        }
    }

    /// AES-256-CBC with a caller-provided IV and PKCS#7 padding.
    pub fn encrypt_cbc_iv(&self, iv: &[u8; 16], data: &[u8]) -> Vec<u8> {
        let pad = 16 - data.len() % 16;
        let total = data.len() + pad;
        let mut buf = Vec::with_capacity(total);
        buf.extend_from_slice(data);
        buf.resize(total, pad as u8);
        let mut prev = *iv;
        for chunk in buf.chunks_mut(16) {
            let mut b = [0u8; 16];
            b.copy_from_slice(chunk);
            xor16(&mut b, &prev);
            self.encrypt_block(&mut b);
            chunk.copy_from_slice(&b);
            prev = b;
        }
        buf
    }

    /// Decrypts AES-CBC ciphertext with a caller-provided IV and removes PKCS#7 padding.
    pub fn decrypt_cbc_iv(&self, iv: &[u8; 16], data: &[u8]) -> Option<Vec<u8>> {
        if data.is_empty() || !data.len().is_multiple_of(16) {
            return None;
        }
        let mut out = Vec::with_capacity(data.len());
        let mut prev = *iv;
        for chunk in data.chunks(16) {
            let mut c = [0u8; 16];
            c.copy_from_slice(chunk);
            let mut b = c;
            self.decrypt_block(&mut b);
            xor16(&mut b, &prev);
            out.extend_from_slice(&b);
            prev = c;
        }
        let pad = *out.last()? as usize;
        if pad == 0 || pad > 16 || out[out.len() - pad..].iter().any(|b| *b as usize != pad) {
            return None;
        }
        out.truncate(out.len() - pad);
        Some(out)
    }

    /// AES-256-CBC, zero IV, PKCS#7 padding: Photon's payload encryption.
    pub fn encrypt_cbc(&self, data: &[u8]) -> Vec<u8> {
        self.encrypt_cbc_iv(&[0u8; 16], data)
    }

    /// Decrypts AES-CBC ciphertext with a zero IV and removes PKCS#7 padding.
    pub fn decrypt_cbc(&self, data: &[u8]) -> Option<Vec<u8>> {
        self.decrypt_cbc_iv(&[0u8; 16], data)
    }

    /// AES-GCM with a 96-bit nonce: the ciphertext followed by the 16-byte tag.
    pub fn gcm_seal(&self, nonce: &[u8; 12], aad: &[u8], data: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(data.len() + 16);
        out.extend_from_slice(data);
        self.gcm_ctr(nonce, &mut out);
        let tag = self.gcm_tag(nonce, aad, &out);
        out.extend_from_slice(&tag);
        out
    }

    /// Opens what `gcm_seal` made; None if the tag doesn't match.
    pub fn gcm_open(&self, nonce: &[u8; 12], aad: &[u8], sealed: &[u8]) -> Option<Vec<u8>> {
        let n = sealed.len().checked_sub(16)?;
        let (ct, tag) = sealed.split_at(n);
        let want = self.gcm_tag(nonce, aad, ct);
        // Constant time isn't needed on the LAN, but it costs nothing.
        if want.iter().zip(tag).fold(0u8, |a, (x, y)| a | (x ^ y)) != 0 {
            return None;
        }
        let mut out = ct.to_vec();
        self.gcm_ctr(nonce, &mut out);
        Some(out)
    }

    /// Counter mode from inc32(J0).
    fn gcm_ctr(&self, nonce: &[u8; 12], data: &mut [u8]) {
        let mut ctr = [0u8; 16];
        ctr[..12].copy_from_slice(nonce);
        for (i, chunk) in data.chunks_mut(16).enumerate() {
            let mut ks = ctr;
            ks[12..].copy_from_slice(&(i as u32 + 2).to_be_bytes());
            self.encrypt_block(&mut ks);
            for (d, k) in chunk.iter_mut().zip(ks) {
                *d ^= k;
            }
        }
    }

    fn gcm_tag(&self, nonce: &[u8; 12], aad: &[u8], ct: &[u8]) -> [u8; 16] {
        let mut h = [0u8; 16];
        self.encrypt_block(&mut h);
        let shoup = gf128_shoup_table(u128::from_be_bytes(h));
        let mut y = 0u128;
        for part in [aad, ct] {
            let (chunks, rem) = part.as_chunks::<16>();
            for chunk in chunks {
                y = gf128_mul_shoup(y ^ u128::from_be_bytes(*chunk), &shoup);
            }
            if !rem.is_empty() {
                let mut b = [0u8; 16];
                b[..rem.len()].copy_from_slice(rem);
                y = gf128_mul_shoup(y ^ u128::from_be_bytes(b), &shoup);
            }
        }
        let lens = ((aad.len() as u128 * 8) << 64) | (ct.len() as u128 * 8);
        y = gf128_mul_shoup(y ^ lens, &shoup);
        let mut j0 = [0u8; 16];
        j0[..12].copy_from_slice(nonce);
        j0[15] = 1;
        self.encrypt_block(&mut j0);
        (y ^ u128::from_be_bytes(j0)).to_be_bytes()
    }
}

const fn gf128_r4_table() -> [u16; 16] {
    let mut r = [0u16; 16];
    let mut i = 0u16;
    while i < 16 {
        let mut v = i as u128;
        let mut bit = 0;
        while bit < 4 {
            let lsb = v & 1;
            v >>= 1;
            if lsb != 0 {
                v ^= 0xE1u128 << 120;
            }
            bit += 1;
        }
        r[i as usize] = (v >> 112) as u16;
        i += 1;
    }
    r
}

const R4: [u16; 16] = gf128_r4_table();

/// Builds the 4-bit Shoup table for `h` in GCM's GF(2^128) (SP 800-38D; bit 0 is the MSB).
fn gf128_shoup_table(h: u128) -> [u128; 16] {
    let mut table = [0u128; 16];
    table[8] = h;
    let mut i = 4usize;
    while i > 0 {
        let prev = table[i * 2];
        table[i] = (prev >> 1) ^ if prev & 1 != 0 { 0xE1u128 << 120 } else { 0 };
        i /= 2;
    }
    let mut i = 2usize;
    while i < 16 {
        let mut j = 1usize;
        while j < i {
            table[i + j] = table[i] ^ table[j];
            j += 1;
        }
        i *= 2;
    }
    table
}

/// Multiplies `x` by the precomputed 4-bit Shoup table in GCM's GF(2^128) (32 nibble steps).
fn gf128_mul_shoup(x: u128, table: &[u128; 16]) -> u128 {
    let mut z = 0u128;
    for i in 0..32 {
        let rem = (z & 0xF) as usize;
        z = (z >> 4) ^ ((R4[rem] as u128) << 112);
        let nib = ((x >> (i * 4)) & 0xF) as usize;
        z ^= table[nib];
    }
    z
}

/// Multiplication in GCM's GF(2^128) (SP 800-38D, algorithm 1; bit 0 is the MSB).
#[cfg(test)]
fn gf128_mul(x: u128, y: u128) -> u128 {
    let mut z = 0u128;
    let mut v = y;
    for i in 0..128 {
        if (x >> (127 - i)) & 1 == 1 {
            z ^= v;
        }
        let lsb = v & 1;
        v >>= 1;
        if lsb == 1 {
            v ^= 0xE1 << 120;
        }
    }
    z
}

// ---------------------------------------------------------------- HMAC-SHA256

/// Computes the HMAC-SHA256 tag for `data` under `key` (RFC 2104).
pub fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    peerparty_core::hmac_sha256(key, data)
}

/// Signs `payload` as a compact HS256 JWT (`base64url(header).base64url(payload).base64url(sig)`).
pub fn sign_hs256_jwt(payload: &crate::util::json::Json, key: &[u8]) -> String {
    let header = crate::util::encoding::base64url(br#"{"alg":"HS256","typ":"JWT"}"#);
    let body = crate::util::encoding::base64url(payload.to_string().as_bytes());
    let mut out = String::with_capacity(header.len() + 1 + body.len() + 1 + 43);
    out.push_str(&header);
    out.push('.');
    out.push_str(&body);
    let sig = hmac_sha256(key, out.as_bytes());
    out.push('.');
    out.push_str(&crate::util::encoding::base64url(&sig));
    out
}

fn xor16(a: &mut [u8; 16], b: &[u8; 16]) {
    for i in 0..16 {
        a[i] ^= b[i];
    }
}

// State is column-major: byte (row r, column c) is b[c * 4 + r].
fn shift_rows(b: &mut [u8; 16]) {
    let t = *b;
    *b = [
        t[0], t[5], t[10], t[15], t[4], t[9], t[14], t[3], t[8], t[13], t[2], t[7], t[12], t[1],
        t[6], t[11],
    ];
}

fn inv_shift_rows(b: &mut [u8; 16]) {
    let t = *b;
    *b = [
        t[0], t[13], t[10], t[7], t[4], t[1], t[14], t[11], t[8], t[5], t[2], t[15], t[12], t[9],
        t[6], t[3],
    ];
}

// ---------------------------------------------------------------- SHA-1

// One copy for the hook and the core (the DHT's room topics).
pub use peerparty_core::sha1::sha1;

// ---------------------------------------------------------------- MD5

const MD5_S: [u32; 64] = [
    7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9,
    14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10, 15,
    21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
];

const K_MD5: [u32; 64] = [
    0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501,
    0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193, 0xa679438e, 0x49b40821,
    0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d, 0x02441453, 0xd8a1e681, 0xe7d3fbc8,
    0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed, 0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a,
    0xfffa3942, 0x8771f681, 0x6d9d6122, 0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70,
    0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665,
    0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
    0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
];

fn md5_compress(state: &mut [u32; 4], block: &[u8; 64]) {
    let mut m = [0u32; 16];
    let (words, _) = block.as_chunks::<4>();
    for (dst, w) in m.iter_mut().zip(words) {
        *dst = u32::from_le_bytes(*w);
    }
    let (mut a, mut b, mut c, mut d) = (state[0], state[1], state[2], state[3]);
    for i in 0..64 {
        let (f, g) = match i / 16 {
            0 => ((b & c) | (!b & d), i),
            1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
            2 => (b ^ c ^ d, (3 * i + 5) % 16),
            _ => (c ^ (b | !d), (7 * i) % 16),
        };
        let f = f.wrapping_add(a).wrapping_add(K_MD5[i]).wrapping_add(m[g]);
        a = d;
        d = c;
        c = b;
        b = b.wrapping_add(f.rotate_left(MD5_S[i]));
    }
    state[0] = state[0].wrapping_add(a);
    state[1] = state[1].wrapping_add(b);
    state[2] = state[2].wrapping_add(c);
    state[3] = state[3].wrapping_add(d);
}

/// MD5, hex (the metadata's MD5Hash).
pub fn md5_hex(data: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut state = [0x67452301u32, 0xefcdab89u32, 0x98badcfeu32, 0x10325476u32];
    let (chunks, rem) = data.as_chunks::<64>();
    for chunk in chunks {
        md5_compress(&mut state, chunk);
    }
    let mut tail = [0u8; 128];
    tail[..rem.len()].copy_from_slice(rem);
    tail[rem.len()] = 0x80;
    let total_len = if rem.len() < 56 { 64 } else { 128 };
    let bits = (data.len() as u64).wrapping_mul(8);
    tail[total_len - 8..total_len].copy_from_slice(&bits.to_le_bytes());
    let (tail_chunks, _) = tail[..total_len].as_chunks::<64>();
    for chunk in tail_chunks {
        md5_compress(&mut state, chunk);
    }
    let mut out = String::with_capacity(32);
    for word in state {
        for byte in word.to_le_bytes() {
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0xF) as usize] as char);
        }
    }
    out
}

/// Computes the MD5 digest of `r` in streaming 64 KiB chunks, failing with
/// `ErrorKind::InvalidData` if more than `max_bytes` are read.
pub fn md5_reader<R: std::io::Read>(mut r: R, max_bytes: u64) -> std::io::Result<[u8; 16]> {
    let mut state = [0x67452301u32, 0xefcdab89u32, 0x98badcfeu32, 0x10325476u32];
    let mut buf = vec![0u8; 64 * 1024];
    let mut block = [0u8; 64];
    let mut block_len = 0usize;
    let mut total = 0u64;
    loop {
        let n = match r.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        total = total.checked_add(n as u64).ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "input exceeds maximum size",
            )
        })?;
        if total > max_bytes {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "input exceeds maximum size",
            ));
        }
        let mut slice = &buf[..n];
        if block_len > 0 {
            let need = 64 - block_len;
            let take = slice.len().min(need);
            block[block_len..block_len + take].copy_from_slice(&slice[..take]);
            block_len += take;
            slice = &slice[take..];
            if block_len == 64 {
                md5_compress(&mut state, &block);
                block_len = 0;
            }
        }
        let (chunks, rem) = slice.as_chunks::<64>();
        for chunk in chunks {
            md5_compress(&mut state, chunk);
        }
        if !rem.is_empty() {
            block[..rem.len()].copy_from_slice(rem);
            block_len = rem.len();
        }
    }
    let mut tail = [0u8; 128];
    tail[..block_len].copy_from_slice(&block[..block_len]);
    tail[block_len] = 0x80;
    let total_len = if block_len < 56 { 64 } else { 128 };
    let bits = total.wrapping_mul(8);
    tail[total_len - 8..total_len].copy_from_slice(&bits.to_le_bytes());
    let (tail_chunks, _) = tail[..total_len].as_chunks::<64>();
    for chunk in tail_chunks {
        md5_compress(&mut state, chunk);
    }
    let mut digest = [0u8; 16];
    for (i, word) in state.into_iter().enumerate() {
        digest[i * 4..i * 4 + 4].copy_from_slice(&word.to_le_bytes());
    }
    Ok(digest)
}

/// Computes the lowercase hex MD5 digest of `r` in streaming 64 KiB chunks, failing with
/// `ErrorKind::InvalidData` if more than `max_bytes` are read.
pub fn md5_hex_reader<R: std::io::Read>(r: R, max_bytes: u64) -> std::io::Result<String> {
    md5_reader(r, max_bytes).map(|d| crate::util::encoding::hex(&d))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    fn unhex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn sha256_matches_fips_180_vectors() {
        assert_eq!(
            hex(&sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            hex(&sha256(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            hex(&sha256(
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
            )),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn aes256_matches_fips_197_vector() {
        let key: [u8; 32] =
            unhex("000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f")
                .try_into()
                .unwrap();
        let aes = Aes::new(&key);
        let mut b: [u8; 16] = unhex("00112233445566778899aabbccddeeff")
            .try_into()
            .unwrap();
        aes.encrypt_block(&mut b);
        assert_eq!(hex(&b), "8ea2b7ca516745bfeafc49904b496089");
        aes.decrypt_block(&mut b);
        assert_eq!(hex(&b), "00112233445566778899aabbccddeeff");
    }

    #[test]
    fn aes128_matches_fips_197_vector() {
        let aes = Aes::new(&unhex("000102030405060708090a0b0c0d0e0f"));
        let mut b: [u8; 16] = unhex("00112233445566778899aabbccddeeff")
            .try_into()
            .unwrap();
        aes.encrypt_block(&mut b);
        assert_eq!(hex(&b), "69c4e0d86a7b0430d8cdb78070b4c55a");
        aes.decrypt_block(&mut b);
        assert_eq!(hex(&b), "00112233445566778899aabbccddeeff");
        // FIPS 197 C.2 (AES-192) too, for the key schedule's middle case.
        let mut b: [u8; 16] = unhex("00112233445566778899aabbccddeeff")
            .try_into()
            .unwrap();
        Aes::new(&unhex("000102030405060708090a0b0c0d0e0f1011121314151617")).encrypt_block(&mut b);
        assert_eq!(hex(&b), "dda97ca4864cdfe06eaf70a0ec0d7191");
    }

    #[test]
    fn gcm_matches_the_gcm_specs_test_cases() {
        // McGrew & Viega, "The Galois/Counter Mode of Operation", test cases 1, 2 and 4.
        let zero = Aes::new(&[0u8; 16]);
        assert_eq!(
            hex(&zero.gcm_seal(&[0; 12], &[], &[])),
            "58e2fccefa7e3061367f1d57a4e7455a"
        );
        assert_eq!(
            hex(&zero.gcm_seal(&[0; 12], &[], &[0; 16])),
            "0388dace60b6a392f328c2b971b2fe78ab6e47d42cec13bdf53a67b21257bddf"
        );
        let aes = Aes::new(&unhex("feffe9928665731c6d6a8f9467308308"));
        let iv: [u8; 12] = unhex("cafebabefacedbaddecaf888").try_into().unwrap();
        let pt = unhex(
            "d9313225f88406e5a55909c5aff5269a86a7a9531534f7da2e4c303d8a318a721c3c0c95956809532fcf0e2449a6b525b16aedf5aa0de657ba637b39",
        );
        let aad = unhex("feedfacedeadbeeffeedfacedeadbeefabaddad2");
        let sealed = aes.gcm_seal(&iv, &aad, &pt);
        assert_eq!(
            hex(&sealed),
            "42831ec2217774244b7221b784d0d49ce3aa212f2c02a4e035c17e2329aca12e21d514b25466931c7d8f6a5aac84aa051ba30b396a0aac973d58e0915bc94fbc3221a5db94fae95ae7121a47"
        );
        assert_eq!(aes.gcm_open(&iv, &aad, &sealed).unwrap(), pt);
        let mut bad = sealed.clone();
        bad[3] ^= 1;
        assert!(aes.gcm_open(&iv, &aad, &bad).is_none());
        assert!(aes.gcm_open(&iv, b"other", &sealed).is_none());
    }

    #[test]
    fn hmac_sha256_matches_rfc_4231() {
        assert_eq!(
            hex(&hmac_sha256(&[0x0b; 20], b"Hi There")),
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );
        assert_eq!(
            hex(&hmac_sha256(b"Jefe", b"what do ya want for nothing?")),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        // Test case 6: a key longer than the block is hashed first.
        assert_eq!(
            hex(&hmac_sha256(
                &[0xaa; 131],
                b"Test Using Larger Than Block-Size Key - Hash Key First"
            )),
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
        );
    }

    #[test]
    fn aes256_cbc_matches_sp800_38a_vector() {
        // NIST SP 800-38A F.2.5 (CBC-AES256), with the IV folded into the first block
        // since Photon's IV is zero.
        let key: [u8; 32] =
            unhex("603deb1015ca71be2b73aef0857d77811f352c073b6108d72d9810a30914dff4")
                .try_into()
                .unwrap();
        let iv = unhex("000102030405060708090a0b0c0d0e0f");
        let mut pt = unhex("6bc1bee22e409f96e93d7e117393172a");
        for i in 0..16 {
            pt[i] ^= iv[i];
        }
        let ct = Aes::new(&key).encrypt_cbc(&pt);
        assert_eq!(hex(&ct[..16]), "f58c4c04d6e5f1ba779eabfb5f7bfbd6");
        assert_eq!(Aes::new(&key).decrypt_cbc(&ct).unwrap(), pt);
    }

    #[test]
    fn cbc_round_trips_every_length_and_rejects_bad_padding() {
        let key = [7u8; 32];
        let aes = Aes::new(&key);
        for n in 0..70 {
            let data: Vec<u8> = (0..n as u8).collect();
            let ct = aes.encrypt_cbc(&data);
            assert_eq!(ct.len(), (n / 16 + 1) * 16);
            assert_eq!(aes.decrypt_cbc(&ct).unwrap(), data);
        }
        assert!(aes.decrypt_cbc(&[0u8; 15]).is_none());
        assert!(
            Aes::new(&[8u8; 32])
                .decrypt_cbc(&aes.encrypt_cbc(b"hello"))
                .is_none_or(|v| v != b"hello")
        );
    }

    #[test]
    fn aes256_cbc_iv_matches_sp800_38a_and_round_trips() {
        let key: [u8; 32] =
            unhex("603deb1015ca71be2b73aef0857d77811f352c073b6108d72d9810a30914dff4")
                .try_into()
                .unwrap();
        let iv: [u8; 16] = unhex("000102030405060708090a0b0c0d0e0f")
            .try_into()
            .unwrap();
        let pt = unhex("6bc1bee22e409f96e93d7e117393172aae2d8a571e03ac9c9eb76fac45af8e51");
        let aes = Aes::new(&key);
        let ct = aes.encrypt_cbc_iv(&iv, &pt);
        assert_eq!(
            hex(&ct[..32]),
            "f58c4c04d6e5f1ba779eabfb5f7bfbd69cfc4e967edb808d679f777bc6702c7d"
        );
        assert_eq!(aes.decrypt_cbc_iv(&iv, &ct).unwrap(), pt);
        let wrong_iv = [0xFFu8; 16];
        assert_ne!(aes.decrypt_cbc_iv(&wrong_iv, &ct), Some(pt));
        assert!(aes.decrypt_cbc_iv(&iv, &ct[..15]).is_none());
    }

    #[test]
    fn sha1_matches_fips_180_vectors() {
        assert_eq!(
            hex(&sha1(b"abc")),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
        assert_eq!(hex(&sha1(b"")), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(
            hex(&sha1(
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
            )),
            "84983e441c3bd26ebaae4aa1f95129e5e54670f1"
        );
    }

    #[test]
    fn md5_matches_rfc_1321() {
        assert_eq!(md5_hex(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5_hex(b"a"), "0cc175b9c0f1b6a831c399e269772661");
        assert_eq!(md5_hex(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(
            md5_hex(b"message digest"),
            "f96b697d7cb7938d525a2f31aaf161d0"
        );
        assert_eq!(
            md5_hex(b"abcdefghijklmnopqrstuvwxyz"),
            "c3fcd3d76192e4007dfb496cca67e13b"
        );
        assert_eq!(
            md5_hex(b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789"),
            "d174ab98d277d9f5a5611c2c9f419d9f"
        );
        assert_eq!(
            md5_hex(
                b"12345678901234567890123456789012345678901234567890123456789012345678901234567890"
            ),
            "57edf4a22be3c955ac49da2e2107b67a"
        );
        assert_eq!(md5_hex(&[b'a'; 1000]), "cabe45dcc9ae5b66ba86600cca6b8ba8");
    }

    #[test]
    fn md5_boundary_lengths_and_64kb_match_reference() {
        fn md5_ref(data: &[u8]) -> String {
            let mut msg = data.to_vec();
            let bits = (data.len() as u64).wrapping_mul(8);
            msg.push(0x80);
            while msg.len() % 64 != 56 {
                msg.push(0);
            }
            msg.extend_from_slice(&bits.to_le_bytes());
            let mut state = [0x67452301u32, 0xefcdab89u32, 0x98badcfeu32, 0x10325476u32];
            for block in msg.chunks(64) {
                let mut arr = [0u8; 64];
                arr.copy_from_slice(block);
                md5_compress(&mut state, &arr);
            }
            state
                .iter()
                .flat_map(|v| v.to_le_bytes())
                .map(|b| format!("{b:02x}"))
                .collect()
        }
        for len in [0usize, 1, 55, 56, 63, 64, 65, 119, 120, 128, 65_536] {
            let buf: Vec<u8> = (0..len).map(|i| (i * 37 + 13) as u8).collect();
            assert_eq!(md5_hex(&buf), md5_ref(&buf), "len={len}");
        }
    }

    #[test]
    fn md5_reader_matches_md5_hex_and_enforces_limit() {
        for len in [0usize, 1, 55, 56, 63, 64, 65, 119, 120, 128, 65_536, 70_000] {
            let buf: Vec<u8> = (0..len).map(|i| (i * 37 + 13) as u8).collect();
            assert_eq!(
                md5_hex_reader(std::io::Cursor::new(&buf), len as u64).unwrap(),
                md5_hex(&buf),
                "len={len}"
            );
        }
        let sample = vec![0x42u8; 65_537];
        let err = md5_reader(std::io::Cursor::new(&sample), 65_536).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
        let err = md5_hex_reader(std::io::Cursor::new(&sample), 65_536).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
    }

    #[test]
    fn aes_mul_tables_match_gmul_for_all_bytes() {
        fn gmul_ref(mut a: u8, mut b: u8) -> u8 {
            let mut p = 0u8;
            while b != 0 {
                if b & 1 != 0 {
                    p ^= a;
                }
                a = (a << 1) ^ if a & 0x80 != 0 { 0x1B } else { 0 };
                b >>= 1;
            }
            p
        }
        for i in 0..=u8::MAX {
            let idx = i as usize;
            assert_eq!(MUL9[idx], gmul_ref(i, 9), "MUL9[{i}]");
            assert_eq!(MUL11[idx], gmul_ref(i, 11), "MUL11[{i}]");
            assert_eq!(MUL13[idx], gmul_ref(i, 13), "MUL13[{i}]");
            assert_eq!(MUL14[idx], gmul_ref(i, 14), "MUL14[{i}]");
        }
    }

    #[test]
    fn aes_round_trips_all_key_sizes_and_lengths() {
        let keys: [&[u8]; 3] = [&[0x11u8; 16], &[0x22u8; 24], &[0x33u8; 32]];
        let iv = [0x44u8; 16];
        for key in keys {
            let aes = Aes::new(key);
            let mut blk = [0xA5u8; 16];
            let orig = blk;
            aes.encrypt_block(&mut blk);
            aes.decrypt_block(&mut blk);
            assert_eq!(blk, orig);
            for len in [0usize, 16, 23, 65_536] {
                let data: Vec<u8> = (0..len).map(|i| (i * 29 + 7) as u8).collect();
                let ct = aes.encrypt_cbc_iv(&iv, &data);
                let Some(pt) = aes.decrypt_cbc_iv(&iv, &ct) else {
                    panic!("cbc decrypt failed for key_len={} len={len}", key.len());
                };
                assert_eq!(pt, data);
            }
        }
    }

    #[test]
    fn gf128_shoup_matches_bit_by_bit_reference() {
        let xs = [
            0u128,
            1,
            1u128 << 127,
            u128::MAX,
            0x0123_4567_89ab_cdef_fedc_ba98_7654_3210,
            0x8000_0000_0000_0000_0000_0000_0000_0001,
            0xaaaa_5555_aaaa_5555_5555_aaaa_5555_aaaa,
        ];
        let hs = [
            0u128,
            1,
            1u128 << 127,
            u128::MAX,
            0x66e9_4bd4_ef8a_2c3b_884c_fa59_ca34_2b2e,
            0xb83b_5337_08bf_535d_0aa6_e529_80d5_3b78,
        ];
        for h in hs {
            let table = gf128_shoup_table(h);
            for x in xs {
                assert_eq!(
                    gf128_mul_shoup(x, &table),
                    gf128_mul(x, h),
                    "x={x:#x} h={h:#x}"
                );
            }
        }
    }

    #[test]
    fn gcm_multi_kb_and_non_aligned_round_trip() {
        let aes = Aes::new(&[0x5Au8; 32]);
        let iv = [0x01u8; 12];
        for (aad_len, pt_len) in [(0usize, 0usize), (13, 17), (16, 4096), (37, 8193)] {
            let aad: Vec<u8> = (0..aad_len).map(|i| (i * 11) as u8).collect();
            let pt: Vec<u8> = (0..pt_len).map(|i| (i * 17 + 3) as u8).collect();
            let sealed = aes.gcm_seal(&iv, &aad, &pt);
            let Some(opened) = aes.gcm_open(&iv, &aad, &sealed) else {
                panic!("gcm open failed for aad={aad_len} pt={pt_len}");
            };
            assert_eq!(opened, pt);
            let mut tampered = sealed.clone();
            let last = tampered.len() - 1;
            tampered[last] ^= 0x80;
            assert!(aes.gcm_open(&iv, &aad, &tampered).is_none());
        }
    }

    #[test]
    fn sign_hs256_jwt_produces_verifiable_header_payload_and_sig() {
        use crate::util::encoding::{base64_decode, base64url};
        use crate::util::json::Json;

        let payload = Json::obj(vec![("sub", Json::str("alice")), ("iat", Json::int(1))]);
        let key = b"test-secret";
        let jwt = sign_hs256_jwt(&payload, key);
        let parts: Vec<&str> = jwt.split('.').collect();
        assert_eq!(parts.len(), 3);
        let header_bytes = base64_decode(parts[0]).unwrap();
        let header = Json::parse(std::str::from_utf8(&header_bytes).unwrap()).unwrap();
        assert_eq!(header.get_str("alg"), Some("HS256"));
        assert_eq!(header.get_str("typ"), Some("JWT"));
        let payload_bytes = base64_decode(parts[1]).unwrap();
        let decoded = Json::parse(std::str::from_utf8(&payload_bytes).unwrap()).unwrap();
        assert_eq!(decoded.get_str("sub"), Some("alice"));
        assert_eq!(decoded.get("iat").as_i64(), Some(1));
        let expected_sig = base64url(&hmac_sha256(
            key,
            format!("{}.{}", parts[0], parts[1]).as_bytes(),
        ));
        assert_eq!(parts[2], expected_sig);
    }

    #[test]
    fn gcm_seal_empty_and_256b_round_trip() {
        let aes = Aes::new(&[0x3Cu8; 32]);
        let iv = [0x11u8; 12];
        let aad = b"hdr";
        for pt in [Vec::new(), (0u8..=255).collect::<Vec<u8>>()] {
            let sealed = aes.gcm_seal(&iv, aad, &pt);
            assert_eq!(sealed.len(), pt.len() + 16);
            assert_eq!(aes.gcm_open(&iv, aad, &sealed), Some(pt));
        }
    }

    #[test]
    fn shift_rows_matches_formula_and_inverts() {
        let orig: [u8; 16] = std::array::from_fn(|i| i as u8);
        let mut expected = [0u8; 16];
        for c in 0..4 {
            for r in 0..4 {
                expected[c * 4 + r] = orig[((c + r) % 4) * 4 + r];
            }
        }
        let mut got = orig;
        shift_rows(&mut got);
        assert_eq!(got, expected);
        inv_shift_rows(&mut got);
        assert_eq!(got, orig);
    }
}
