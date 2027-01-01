//! Photon's payload encryption: Diffie-Hellman over the 768-bit Oakley group 1 prime
//! (RFC 2409, generator 22) to agree a secret, SHA-256 of the secret (big-endian,
//! leading zeros trimmed) as an AES-256 key, and AES-256-CBC with a zero IV and PKCS#7
//! padding over each encrypted message's payload.
//!
//! The scheme is Luxon's `src/ser/ser_encryption.cpp` (BSD-3-Clause, see
//! LICENSE-Luxon). Luxon uses mbedTLS; PeerParty has no crypto dependency, so the
//! primitives are small textbook implementations: SHA-256 and AES are util/crypto.rs's
//! (shared with the other stand-ins), and the Montgomery modular exponentiation for the
//! key exchange is here, checked against independently computed values in the tests
//! below. None of this needs to resist an attacker on the LAN: it exists because Photon
//! clients insist on the handshake.

use crate::util::crypto::{random_bytes, sha256};

/// RFC 2409 section 6.1, the First Oakley Group (768 bits).
const OAKLEY768: [u8; 96] = [
    0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xC9, 0x0F, 0xDA, 0xA2, 0x21, 0x68, 0xC2, 0x34,
    0xC4, 0xC6, 0x62, 0x8B, 0x80, 0xDC, 0x1C, 0xD1, 0x29, 0x02, 0x4E, 0x08, 0x8A, 0x67, 0xCC, 0x74,
    0x02, 0x0B, 0xBE, 0xA6, 0x3B, 0x13, 0x9B, 0x22, 0x51, 0x4A, 0x08, 0x79, 0x8E, 0x34, 0x04, 0xDD,
    0xEF, 0x95, 0x19, 0xB3, 0xCD, 0x3A, 0x43, 0x1B, 0x30, 0x2B, 0x0A, 0x6D, 0xF2, 0x5F, 0x14, 0x37,
    0x4F, 0xE1, 0x35, 0x6D, 0x6D, 0x51, 0xC2, 0x45, 0xE4, 0x85, 0xB5, 0x76, 0x62, 0x5E, 0x7E, 0xC6,
    0xF4, 0x4C, 0x42, 0xE9, 0xA6, 0x3A, 0x36, 0x20, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
];
const GENERATOR: u64 = 22;

// ---------------------------------------------------------------- big integers

/// 12 little-endian 64-bit limbs (768 bits, matching `OAKLEY768`).
const LIMBS: usize = 12;
type Big = [u64; LIMBS];

fn from_be(bytes: &[u8]) -> Big {
    let mut out = [0u64; LIMBS];
    for (i, b) in bytes.iter().rev().enumerate() {
        if let Some(limb) = out.get_mut(i / 8) {
            *limb |= (*b as u64) << (8 * (i % 8));
        }
    }
    out
}

fn to_be_trimmed(x: &Big) -> Vec<u8> {
    let mut buf = [0u8; LIMBS * 8];
    for (dst, limb) in buf.chunks_exact_mut(8).zip(x.iter().rev()) {
        dst.copy_from_slice(&limb.to_be_bytes());
    }
    let first = buf.iter().position(|b| *b != 0).unwrap_or(buf.len());
    let tail = buf.get(first..).unwrap_or(&[]);
    if tail.is_empty() {
        vec![0]
    } else {
        tail.to_vec()
    }
}

fn geq(a: &[u64], b: &[u64]) -> bool {
    for i in (0..a.len().max(b.len())).rev() {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        if x != y {
            return x > y;
        }
    }
    true
}

fn sub_in_place(a: &mut [u64], b: &[u64]) {
    let mut borrow = 0u64;
    for (i, ai) in a.iter_mut().enumerate() {
        let bi = b.get(i).copied().unwrap_or(0);
        let (d1, b1) = ai.overflowing_sub(bi);
        let (d2, b2) = d1.overflowing_sub(borrow);
        *ai = d2;
        borrow = u64::from(b1 || b2);
    }
}

struct Mont {
    n: Big,
    ninv: u64,
    r2: Big,
}

impl Mont {
    fn new(n: Big) -> Self {
        // -n^-1 mod 2^64 by 6 Newton-Raphson iterations.
        let mut inv: u64 = 1;
        for _ in 0..6 {
            inv = inv.wrapping_mul(2u64.wrapping_sub(n[0].wrapping_mul(inv)));
        }
        let ninv = inv.wrapping_neg();
        // R^2 mod n, R = 2^(64 * LIMBS), by doubling 1 that many times.
        let mut x = [0u64; LIMBS + 1];
        x[0] = 1;
        for _ in 0..(128 * LIMBS) {
            let mut carry = 0u64;
            for l in &mut x {
                let next_carry = *l >> 63;
                *l = (*l << 1) | carry;
                carry = next_carry;
            }
            if geq(&x, &n) {
                sub_in_place(&mut x, &n);
            }
        }
        let mut r2 = [0u64; LIMBS];
        r2.copy_from_slice(&x[..LIMBS]);
        Mont { n, ninv, r2 }
    }

    fn mul(&self, a: &Big, b: &Big) -> Big {
        let n = &self.n;
        let mut t = [0u64; LIMBS + 2];
        for &bi in b {
            let mut c = 0u128;
            for (tj, &aj) in t[..LIMBS].iter_mut().zip(a.iter()) {
                let x = *tj as u128 + aj as u128 * bi as u128 + c;
                *tj = x as u64;
                c = x >> 64;
            }
            let x = t[LIMBS] as u128 + c;
            t[LIMBS] = x as u64;
            t[LIMBS + 1] = (x >> 64) as u64;
            let m = t[0].wrapping_mul(self.ninv);
            let mut c = (t[0] as u128 + m as u128 * n[0] as u128) >> 64;
            for (j, &nj) in n.iter().enumerate().skip(1) {
                let Some(&tj) = t.get(j) else { break };
                let x = tj as u128 + m as u128 * nj as u128 + c;
                if let Some(prev) = t.get_mut(j - 1) {
                    *prev = x as u64;
                }
                c = x >> 64;
            }
            let x = t[LIMBS] as u128 + c;
            t[LIMBS - 1] = x as u64;
            t[LIMBS] = t[LIMBS + 1] + (x >> 64) as u64;
            t[LIMBS + 1] = 0;
        }
        if geq(&t, n) {
            sub_in_place(&mut t, n);
        }
        let mut out = [0u64; LIMBS];
        out.copy_from_slice(&t[..LIMBS]);
        out
    }

    /// base^exp mod n; `base` must be below n.
    fn pow(&self, base: &Big, exp: &[u8]) -> Big {
        let mut one = [0u64; LIMBS];
        one[0] = 1;
        let bm = self.mul(base, &self.r2);
        let mut acc = self.mul(&one, &self.r2);
        for byte in exp {
            for bit in (0..8).rev() {
                acc = self.mul(&acc, &acc);
                if byte >> bit & 1 == 1 {
                    acc = self.mul(&acc, &bm);
                }
            }
        }
        self.mul(&acc, &one)
    }
}

fn group() -> &'static Mont {
    use std::sync::OnceLock;
    static G: OnceLock<Mont> = OnceLock::new();
    G.get_or_init(|| Mont::new(from_be(&OAKLEY768)))
}

/// One side of the key exchange.
pub struct Dh {
    secret: Vec<u8>,
    pub public: Vec<u8>,
}

impl Dh {
    pub fn new() -> Self {
        // 160 random bits, as the Photon client picks its own.
        let mut secret = random_bytes(20);
        if let Some(first) = secret.first_mut() {
            *first |= 0x80;
        }
        Self::with_secret(secret)
    }

    pub fn with_secret(secret: Vec<u8>) -> Self {
        let g = group();
        let mut base = [0u64; LIMBS];
        base[0] = GENERATOR;
        let public = to_be_trimmed(&g.pow(&base, &secret));
        Dh { secret, public }
    }

    /// The AES key both sides end up with: SHA-256 of the shared secret's big-endian
    /// bytes with leading zeros trimmed (Luxon `DeriveFromPeerPublicKey`).
    pub fn derive(&self, peer_public: &[u8]) -> Option<[u8; 32]> {
        let g = group();
        if peer_public.is_empty() || peer_public.len() > 96 {
            return None;
        }
        let y = from_be(peer_public);
        // 1 < y < p - 1, or the "shared secret" is predictable.
        let mut p_minus_1 = g.n;
        p_minus_1[0] -= 1;
        let mut two = [0u64; LIMBS];
        two[0] = 2;
        if geq(&y, &p_minus_1) || !geq(&y, &two) {
            return None;
        }
        let shared = g.pow(&y, &self.secret);
        Some(sha256(&to_be_trimmed(&shared)))
    }
}

impl Default for Dh {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::encoding::hex;

    #[test]
    fn modpow_matches_known_values() {
        // 22^5 mod p is just 22^5.
        let d = Dh::with_secret(vec![5]);
        assert_eq!(
            d.public,
            to_be_trimmed(&from_be(&(22u64.pow(5)).to_be_bytes()))
        );
        // 22^(2^200) mod p, computed independently with Python's pow().
        let mut e = vec![1u8];
        e.extend(std::iter::repeat_n(0u8, 25));
        let d = Dh::with_secret(e);
        assert_eq!(
            hex(&d.public),
            "e467249761b66261f2df461ed0a39411f92b8ee41322811b2d60ce9460a5f14d039993d278eada5fb20f5acc6b05bef7d598245563bcc07c5ebfd3bacfba87404e2c60532ea16d61c6c55bd6f50bf795c28c551d0789f920760616b0cdc456db"
        );
        // (p - 1)^2 mod p == 1.
        let mut p_minus_1 = OAKLEY768;
        p_minus_1[95] -= 1;
        let sq = group().pow(&from_be(&p_minus_1), &[2]);
        let mut one = [0u64; LIMBS];
        one[0] = 1;
        assert_eq!(sq, one);
    }

    #[test]
    fn both_sides_derive_the_same_key() {
        let a = Dh::new();
        let b = Dh::new();
        assert_ne!(a.public, b.public);
        let (Some(ka), Some(kb)) = (a.derive(&b.public), b.derive(&a.public)) else {
            panic!("valid DH peer public keys should derive a shared key");
        };
        assert_eq!(ka, kb);
    }

    #[test]
    fn derive_rejects_boundary_and_invalid_inputs() {
        let a = Dh::new();
        assert!(a.derive(&[]).is_none());
        assert!(a.derive(&[0]).is_none());
        assert!(a.derive(&[1]).is_none());
        let mut p_minus_1 = OAKLEY768;
        p_minus_1[95] -= 1;
        assert!(a.derive(&p_minus_1).is_none());
        assert!(a.derive(&OAKLEY768).is_none());
        let p_plus_1 = [0xFFu8; 96];
        assert!(a.derive(&p_plus_1).is_none());
        let too_long = [1u8; 97];
        assert!(a.derive(&too_long).is_none());
    }
}
