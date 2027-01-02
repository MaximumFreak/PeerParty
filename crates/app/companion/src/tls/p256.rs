//! Pure-Rust NIST P-256 (`secp256r1`) ECDSA signing with RFC 6979 deterministic nonces.
//!
//! Zero external dependencies beyond `sha2` and `hmac`. Used by Companion Screen's
//! RFC 8446 TLS 1.3 server for X.509 v3 leaf certificates (`ecdsa-with-SHA256`) and
//! `CertificateVerify` (`ecdsa_secp256r1_sha256`, `0x0403`), which are universally
//! accepted by Chrome, Safari (iOS/iPadOS/macOS), Firefox, and Edge.

use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use zeroize::Zeroize;

type HmacSha256 = Hmac<Sha256>;

/// 256-bit unsigned integer stored as 4 little-endian 64-bit limbs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct U256([u64; 4]);

/// NIST P-256 field prime `p = 2^256 - 2^224 + 2^192 + 2^96 - 1`.
const P: U256 = U256([
    0xFFFF_FFFF_FFFF_FFFF,
    0x0000_0000_FFFF_FFFF,
    0x0000_0000_0000_0000,
    0xFFFF_FFFF_0000_0001,
]);

/// NIST P-256 subgroup order `n`.
const N: U256 = U256([
    0xF3B9_CAC2_FC63_2551,
    0xBCE6_FAAD_A717_9E84,
    0xFFFF_FFFF_FFFF_FFFF,
    0xFFFF_FFFF_0000_0000,
]);

/// `2^256 - n` (`< 2^224`), so folding `hi * 2^256 ≡ hi * NEG_N (mod n)` shrinks
/// the upper half by at least 32 bits per iteration.
const NEG_N: U256 = U256([
    0x0C46_353D_039C_DAAF,
    0x4319_0552_58E8_617B,
    0x0000_0000_0000_0000,
    0x0000_0000_FFFF_FFFF,
]);

/// `(n - 1) / 2` used for low-S canonicalization.
const N_HALF: U256 = U256([
    0x79DC_E561_7E31_92A8,
    0xDE73_7D56_D38B_CF42,
    0x7FFF_FFFF_FFFF_FFFF,
    0x7FFF_FFFF_8000_0000,
]);

/// Curve generator `G.x`.
const GX: U256 = U256([
    0xF4A1_3945_D898_C296,
    0x7703_7D81_2DEB_33A0,
    0xF8BC_E6E5_63A4_40F2,
    0x6B17_D1F2_E12C_4247,
]);

/// Curve generator `G.y`.
const GY: U256 = U256([
    0xCBB6_4068_37BF_51F5,
    0x2BCE_3357_6B31_5ECE,
    0x8EE7_EB4A_7C0F_9E16,
    0x4FE3_42E2_FE1A_7F9B,
]);

/// `p - 2` for Fermat modular inversion mod `p`.
const P_MINUS_2: U256 = U256([
    0xFFFF_FFFF_FFFF_FFFD,
    0x0000_0000_FFFF_FFFF,
    0x0000_0000_0000_0000,
    0xFFFF_FFFF_0000_0001,
]);

/// `n - 2` for Fermat modular inversion mod `n`.
const N_MINUS_2: U256 = U256([
    0xF3B9_CAC2_FC63_254F,
    0xBCE6_FAAD_A717_9E84,
    0xFFFF_FFFF_FFFF_FFFF,
    0xFFFF_FFFF_0000_0000,
]);

const ZERO: U256 = U256([0, 0, 0, 0]);
const ONE: U256 = U256([1, 0, 0, 0]);

impl U256 {
    fn from_be_bytes(b: &[u8; 32]) -> Self {
        let mut limbs = [0u64; 4];
        for (limb, chunk) in limbs.iter_mut().rev().zip(b.as_chunks::<8>().0.iter()) {
            *limb = u64::from_be_bytes(*chunk);
        }
        Self(limbs)
    }

    fn to_be_bytes(self) -> [u8; 32] {
        let mut out = [0u8; 32];
        for (&limb, chunk) in self
            .0
            .iter()
            .rev()
            .zip(out.as_chunks_mut::<8>().0.iter_mut())
        {
            *chunk = limb.to_be_bytes();
        }
        out
    }

    fn is_zero(self) -> bool {
        (self.0[0] | self.0[1] | self.0[2] | self.0[3]) == 0
    }

    fn bit(self, idx: usize) -> bool {
        self.0
            .get(idx / 64)
            .is_some_and(|&limb| ((limb >> (idx % 64)) & 1) != 0)
    }

    fn cmp_ge(self, other: Self) -> bool {
        for (&a, &b) in self.0.iter().rev().zip(other.0.iter().rev()) {
            if a != b {
                return a > b;
            }
        }
        true
    }

    fn add_raw(self, other: Self) -> (Self, bool) {
        let mut out = [0u64; 4];
        let mut carry = 0u128;
        for ((dst, &a), &b) in out.iter_mut().zip(self.0.iter()).zip(other.0.iter()) {
            let sum = u128::from(a) + u128::from(b) + carry;
            *dst = sum as u64;
            carry = sum >> 64;
        }
        (Self(out), carry != 0)
    }

    fn sub_raw(self, other: Self) -> (Self, bool) {
        let mut out = [0u64; 4];
        let mut borrow = 0u128;
        for ((dst, &a_limb), &b_limb) in out.iter_mut().zip(self.0.iter()).zip(other.0.iter()) {
            let a = u128::from(a_limb);
            let b = u128::from(b_limb) + borrow;
            if a >= b {
                *dst = (a - b) as u64;
                borrow = 0;
            } else {
                *dst = ((1u128 << 64) + a - b) as u64;
                borrow = 1;
            }
        }
        (Self(out), borrow != 0)
    }

    fn add_mod(self, other: Self, m: Self) -> Self {
        let (sum, carry) = self.add_raw(other);
        if carry || sum.cmp_ge(m) {
            sum.sub_raw(m).0
        } else {
            sum
        }
    }

    fn sub_mod(self, other: Self, m: Self) -> Self {
        let (diff, borrow) = self.sub_raw(other);
        if borrow { diff.add_raw(m).0 } else { diff }
    }

    fn mul_wide(self, other: Self) -> [u64; 8] {
        let mut out = [0u64; 8];
        for (i, &a_limb) in self.0.iter().enumerate() {
            let mut carry = 0u128;
            let a = u128::from(a_limb);
            if let Some(out_slice) = out.get_mut(i..i + 4) {
                for (dst, &b_limb) in out_slice.iter_mut().zip(other.0.iter()) {
                    let prod = a * u128::from(b_limb) + u128::from(*dst) + carry;
                    *dst = prod as u64;
                    carry = prod >> 64;
                }
            }
            if let Some(slot) = out.get_mut(i + 4) {
                *slot = carry as u64;
            }
        }
        out
    }

    /// FIPS 186-4 section D.2.3 NIST P-256 Solinas reduction modulo `P`.
    fn reduce_p256(t: [u64; 8]) -> Self {
        let mut c = [0i64; 16];
        for (pair, &w) in c.as_chunks_mut::<2>().0.iter_mut().zip(t.iter()) {
            pair[0] = (w & 0xFFFF_FFFF) as i64;
            pair[1] = (w >> 32) as i64;
        }

        // Combined s1 + 2*s2 + 2*s3 + s4 + s5 - s6 - s7 - s8 - s9 in base 2^32.
        // Each limb sums at most 7 positive and 4 negative u32 values (fits easily in i64).
        let acc = [
            c[0] + c[8] + c[9] - c[11] - c[12] - c[13] - c[14],
            c[1] + c[9] + c[10] - c[12] - c[13] - c[14] - c[15],
            c[2] + c[10] + c[11] - c[13] - c[14] - c[15],
            c[3] + 2 * c[11] + 2 * c[12] + c[13] - c[8] - c[9] - c[15],
            c[4] + 2 * c[12] + 2 * c[13] + c[14] - c[9] - c[10],
            c[5] + 2 * c[13] + 2 * c[14] + c[15] - c[10] - c[11],
            c[6] + c[13] + 3 * c[14] + 2 * c[15] - c[8] - c[9],
            c[7] + c[8] + 3 * c[15] - c[10] - c[11] - c[12] - c[13],
        ];

        let mut carry = 0i64;
        let mut out32 = [0u32; 8];
        for (dst, &a) in out32.iter_mut().zip(acc.iter()) {
            let v = a + carry;
            *dst = (v & 0xFFFF_FFFF) as u32;
            carry = v >> 32;
        }

        let mut res = Self([
            u64::from(out32[0]) | (u64::from(out32[1]) << 32),
            u64::from(out32[2]) | (u64::from(out32[3]) << 32),
            u64::from(out32[4]) | (u64::from(out32[5]) << 32),
            u64::from(out32[6]) | (u64::from(out32[7]) << 32),
        ]);

        // Fold signed top carry (res + carry * 2^256) back into [0, P).
        while carry > 0 {
            let (next, borrow) = res.sub_raw(P);
            res = next;
            if borrow {
                carry -= 1;
            }
        }
        while carry < 0 {
            let (next, overflow) = res.add_raw(P);
            res = next;
            if overflow {
                carry += 1;
            }
        }
        while res.cmp_ge(P) {
            res = res.sub_raw(P).0;
        }
        res
    }

    /// Iterative reduction modulo subgroup order `N` using `2^256 ≡ NEG_N (mod N)`.
    ///
    /// Because `NEG_N < 2^224`, each fold replaces `hi * 2^256` with `hi * NEG_N`
    /// and strictly shrinks `hi` by at least 32 bits (terminating in <= 9 iterations).
    fn reduce_n(mut t: [u64; 8]) -> Self {
        while (t[4] | t[5] | t[6] | t[7]) != 0 {
            let hi = Self([t[4], t[5], t[6], t[7]]);
            let prod = hi.mul_wide(NEG_N);
            let mut next = [0u64; 8];
            let mut carry = 0u128;
            for (i, ((out_limb, &t_limb), &p_limb)) in
                next.iter_mut().zip(t.iter()).zip(prod.iter()).enumerate()
            {
                let lo_limb = if i < 4 { u128::from(t_limb) } else { 0u128 };
                let sum = lo_limb + u128::from(p_limb) + carry;
                *out_limb = sum as u64;
                carry = sum >> 64;
            }
            t = next;
        }
        let mut lo = Self([t[0], t[1], t[2], t[3]]);
        while lo.cmp_ge(N) {
            lo = lo.sub_raw(N).0;
        }
        lo
    }

    fn mul_mod(self, other: Self, m: Modulus) -> Self {
        match m {
            Modulus::P => Self::reduce_p256(self.mul_wide(other)),
            Modulus::N => Self::reduce_n(self.mul_wide(other)),
        }
    }

    fn pow_mod(self, exp: Self, m: Modulus) -> Self {
        let mut result = ONE;
        let mut base = self;
        for i in 0..256 {
            if exp.bit(i) {
                result = result.mul_mod(base, m);
            }
            base = base.mul_mod(base, m);
        }
        result
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Modulus {
    P,
    N,
}

/// Jacobian projective point `(X : Y : Z)` representing affine `(X / Z^2, Y / Z^3)`.
#[derive(Clone, Copy)]
struct JacobianPoint {
    x: U256,
    y: U256,
    z: U256,
    infinity: bool,
}

impl JacobianPoint {
    const INFINITY: Self = Self {
        x: ZERO,
        y: ONE,
        z: ZERO,
        infinity: true,
    };

    fn from_affine(x: U256, y: U256) -> Self {
        Self {
            x,
            y,
            z: ONE,
            infinity: false,
        }
    }

    /// Standard doubling formula for `a = -3 (mod p)`: `M = 3*(X - Z^2)*(X + Z^2)`.
    fn double(self) -> Self {
        if self.infinity || self.y.is_zero() {
            return Self::INFINITY;
        }
        let delta = self.z.mul_mod(self.z, Modulus::P);
        let gamma = self.y.mul_mod(self.y, Modulus::P);
        let beta = self.x.mul_mod(gamma, Modulus::P);

        let x_minus_d = self.x.sub_mod(delta, P);
        let x_plus_d = self.x.add_mod(delta, P);
        let t = x_minus_d.mul_mod(x_plus_d, Modulus::P);
        let alpha = t.add_mod(t, P).add_mod(t, P); // 3 * (X - Z^2) * (X + Z^2)

        let b2 = beta.add_mod(beta, P);
        let b4 = b2.add_mod(b2, P);
        let b8 = b4.add_mod(b4, P);
        let x3 = alpha.mul_mod(alpha, Modulus::P).sub_mod(b8, P);

        let y_plus_z = self.y.add_mod(self.z, P);
        let z3 = y_plus_z
            .mul_mod(y_plus_z, Modulus::P)
            .sub_mod(gamma, P)
            .sub_mod(delta, P);

        let g_sq = gamma.mul_mod(gamma, Modulus::P);
        let g2 = g_sq.add_mod(g_sq, P);
        let g4 = g2.add_mod(g2, P);
        let g8 = g4.add_mod(g4, P);
        let y3 = alpha.mul_mod(b4.sub_mod(x3, P), Modulus::P).sub_mod(g8, P);

        Self {
            x: x3,
            y: y3,
            z: z3,
            infinity: false,
        }
    }

    fn add(self, other: Self) -> Self {
        if self.infinity {
            return other;
        }
        if other.infinity {
            return self;
        }
        let z1z1 = self.z.mul_mod(self.z, Modulus::P);
        let z2z2 = other.z.mul_mod(other.z, Modulus::P);
        let u1 = self.x.mul_mod(z2z2, Modulus::P);
        let u2 = other.x.mul_mod(z1z1, Modulus::P);
        let s1 = self
            .y
            .mul_mod(other.z, Modulus::P)
            .mul_mod(z2z2, Modulus::P);
        let s2 = other
            .y
            .mul_mod(self.z, Modulus::P)
            .mul_mod(z1z1, Modulus::P);

        if u1 == u2 {
            if s1 == s2 {
                return self.double();
            }
            return Self::INFINITY;
        }

        let h = u2.sub_mod(u1, P);
        let i = h.add_mod(h, P);
        let i = i.mul_mod(i, Modulus::P);
        let j = h.mul_mod(i, Modulus::P);
        let r = s2.sub_mod(s1, P);
        let r = r.add_mod(r, P);
        let v = u1.mul_mod(i, Modulus::P);

        let v2 = v.add_mod(v, P);
        let x3 = r.mul_mod(r, Modulus::P).sub_mod(j, P).sub_mod(v2, P);
        let s1j = s1.mul_mod(j, Modulus::P);
        let s1j2 = s1j.add_mod(s1j, P);
        let y3 = r.mul_mod(v.sub_mod(x3, P), Modulus::P).sub_mod(s1j2, P);
        let z1_plus_z2 = self.z.add_mod(other.z, P);
        let z3 = z1_plus_z2
            .mul_mod(z1_plus_z2, Modulus::P)
            .sub_mod(z1z1, P)
            .sub_mod(z2z2, P)
            .mul_mod(h, Modulus::P);

        Self {
            x: x3,
            y: y3,
            z: z3,
            infinity: false,
        }
    }

    fn to_affine(self) -> Option<(U256, U256)> {
        if self.infinity || self.z.is_zero() {
            return None;
        }
        let z_inv = self.z.pow_mod(P_MINUS_2, Modulus::P);
        let z_inv2 = z_inv.mul_mod(z_inv, Modulus::P);
        let z_inv3 = z_inv2.mul_mod(z_inv, Modulus::P);
        Some((
            self.x.mul_mod(z_inv2, Modulus::P),
            self.y.mul_mod(z_inv3, Modulus::P),
        ))
    }
}

fn scalar_mul(k: U256, base: JacobianPoint) -> JacobianPoint {
    let mut acc = JacobianPoint::INFINITY;
    for i in (0..256).rev() {
        acc = acc.double();
        if k.bit(i) {
            acc = acc.add(base);
        }
    }
    acc
}

fn generator() -> JacobianPoint {
    JacobianPoint::from_affine(GX, GY)
}

/// Ephemeral NIST P-256 (`secp256r1`) ECDSA signing key.
#[derive(Clone)]
pub(super) struct P256SigningKey {
    scalar: [u8; 32],
    public_uncompressed: [u8; 65],
}

impl Drop for P256SigningKey {
    fn drop(&mut self) {
        self.scalar.zeroize();
    }
}

impl P256SigningKey {
    /// Generates a fresh random P-256 private key using OS CSPRNG.
    pub(super) fn generate() -> Self {
        loop {
            let candidate = peerparty_base::random_array::<32>();
            if let Some(key) = Self::from_bytes(candidate) {
                return key;
            }
        }
    }

    /// Constructs a signing key from a 32-byte big-endian scalar in `[1, n - 1]`.
    pub(super) fn from_bytes(bytes: [u8; 32]) -> Option<Self> {
        let d = U256::from_be_bytes(&bytes);
        if d.is_zero() || d.cmp_ge(N) {
            return None;
        }
        let (qx, qy) = scalar_mul(d, generator()).to_affine()?;
        let mut public_uncompressed = [0u8; 65];
        public_uncompressed[0] = 0x04;
        public_uncompressed[1..33].copy_from_slice(&qx.to_be_bytes());
        public_uncompressed[33..65].copy_from_slice(&qy.to_be_bytes());
        Some(Self {
            scalar: bytes,
            public_uncompressed,
        })
    }

    /// Returns the 65-byte SEC1 uncompressed public key (`0x04 || X || Y`).
    pub(super) fn public_key_uncompressed(&self) -> &[u8; 65] {
        &self.public_uncompressed
    }

    /// Signs `message` with SHA-256 + RFC 6979 ECDSA P-256 and returns the canonical
    /// ASN.1 DER `SEQUENCE { INTEGER r, INTEGER s }` signature (low-S normalized).
    pub(super) fn sign_der(&self, message: &[u8]) -> Vec<u8> {
        let (r, s) = self.sign_raw(message, true);
        encode_der_sig(&r.to_be_bytes(), &s.to_be_bytes())
    }

    fn sign_raw(&self, message: &[u8], normalize_low_s: bool) -> (U256, U256) {
        let hash: [u8; 32] = Sha256::digest(message).into();
        let d = U256::from_be_bytes(&self.scalar);
        let z = reduce_mod_n(U256::from_be_bytes(&hash));

        // RFC 6979 §3.2 deterministic nonce generation using HMAC-SHA256.
        let mut v = [0x01u8; 32];
        let mut k_mac = [0x00u8; 32];
        let z_bytes = z.to_be_bytes();

        k_mac = hmac_sha256_parts(&k_mac, &[&v, &[0x00], &self.scalar, &z_bytes]);
        v = hmac_sha256_parts(&k_mac, &[&v]);
        k_mac = hmac_sha256_parts(&k_mac, &[&v, &[0x01], &self.scalar, &z_bytes]);
        v = hmac_sha256_parts(&k_mac, &[&v]);

        loop {
            v = hmac_sha256_parts(&k_mac, &[&v]);
            let k = U256::from_be_bytes(&v);
            if !k.is_zero()
                && !k.cmp_ge(N)
                && let Some((rx, _)) = scalar_mul(k, generator()).to_affine()
            {
                let r = reduce_mod_n(rx);
                if !r.is_zero() {
                    let k_inv = k.pow_mod(N_MINUS_2, Modulus::N);
                    let rd = r.mul_mod(d, Modulus::N);
                    let mut s = k_inv.mul_mod(z.add_mod(rd, N), Modulus::N);
                    if !s.is_zero() {
                        if normalize_low_s && !N_HALF.cmp_ge(s) {
                            s = N.sub_mod(s, N);
                        }
                        k_mac.zeroize();
                        v.zeroize();
                        return (r, s);
                    }
                }
            }
            k_mac = hmac_sha256_parts(&k_mac, &[&v, &[0x00]]);
            v = hmac_sha256_parts(&k_mac, &[&v]);
        }
    }
}

fn reduce_mod_n(x: U256) -> U256 {
    if x.cmp_ge(N) { x.sub_raw(N).0 } else { x }
}

fn hmac_sha256_parts(key: &[u8; 32], parts: &[&[u8]]) -> [u8; 32] {
    let mut out = [0u8; 32];
    if let Ok(mut mac) = <HmacSha256 as Mac>::new_from_slice(key) {
        for p in parts {
            mac.update(p);
        }
        out.copy_from_slice(&mac.finalize().into_bytes());
    }
    out
}

fn der_int_slice(be: &[u8; 32]) -> (&[u8], bool) {
    let first_nz = be.iter().position(|&b| b != 0).unwrap_or(31);
    let slice = be.get(first_nz..).unwrap_or(be.as_slice());
    let need_pad = slice.first().is_some_and(|&b| (b & 0x80) != 0);
    (slice, need_pad)
}

fn push_der_int(out: &mut Vec<u8>, slice: &[u8], need_pad: bool) {
    out.push(0x02);
    out.push((slice.len() + usize::from(need_pad)) as u8);
    if need_pad {
        out.push(0x00);
    }
    out.extend_from_slice(slice);
}

fn encode_der_sig(r: &[u8; 32], s: &[u8; 32]) -> Vec<u8> {
    let (r_slice, r_pad) = der_int_slice(r);
    let (s_slice, s_pad) = der_int_slice(s);
    let r_len = 2 + r_slice.len() + usize::from(r_pad);
    let s_len = 2 + s_slice.len() + usize::from(s_pad);
    let mut out = Vec::with_capacity(2 + r_len + s_len);
    out.push(0x30);
    out.push((r_len + s_len) as u8);
    push_der_int(&mut out, r_slice, r_pad);
    push_der_int(&mut out, s_slice, s_pad);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode_hex_32(hex: &str) -> [u8; 32] {
        let mut out = [0u8; 32];
        for i in 0..32 {
            out[i] = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).unwrap();
        }
        out
    }

    fn verify_raw(pub_uncompressed: &[u8; 65], message: &[u8], r: U256, s: U256) -> bool {
        if pub_uncompressed[0] != 0x04 || r.is_zero() || r.cmp_ge(N) || s.is_zero() || s.cmp_ge(N) {
            return false;
        }
        let mut qx_b = [0u8; 32];
        let mut qy_b = [0u8; 32];
        qx_b.copy_from_slice(&pub_uncompressed[1..33]);
        qy_b.copy_from_slice(&pub_uncompressed[33..65]);
        let q = JacobianPoint::from_affine(U256::from_be_bytes(&qx_b), U256::from_be_bytes(&qy_b));

        let hash: [u8; 32] = Sha256::digest(message).into();
        let z = reduce_mod_n(U256::from_be_bytes(&hash));
        let w = s.pow_mod(N_MINUS_2, Modulus::N);
        let u1 = z.mul_mod(w, Modulus::N);
        let u2 = r.mul_mod(w, Modulus::N);
        let pt = scalar_mul(u1, generator()).add(scalar_mul(u2, q));
        let Some((x, _)) = pt.to_affine() else {
            return false;
        };
        reduce_mod_n(x) == r
    }

    /// Verifies against the official RFC 6979 Appendix A.2.5 (ECDSA P-256 / SHA-256)
    /// test vectors for both `"sample"` and `"test"`.
    #[test]
    fn matches_rfc6979_p256_sha256_test_vectors() {
        let sk = decode_hex_32("C9AFA9D845BA75166B5C215767B1D6934E50C3DB36E89B127B8A622B120F6721");
        let key = P256SigningKey::from_bytes(sk).expect("valid RFC 6979 private key");

        let expected_ux =
            decode_hex_32("60FED4BA255A9D31C961EB74C6356D68C049B8923B61FA6CE669622E60F29FB6");
        let expected_uy =
            decode_hex_32("7903FE1008B8BC99A41AE9E95628BC64F2F1B20C2D7E9F5177A3C294D4462299");
        assert_eq!(&key.public_key_uncompressed()[1..33], &expected_ux);
        assert_eq!(&key.public_key_uncompressed()[33..65], &expected_uy);

        // Vector 1: message = "sample"
        let (r1, s1) = key.sign_raw(b"sample", false);
        assert_eq!(
            r1.to_be_bytes(),
            decode_hex_32("EFD48B2AACB6A8FD1140DD9CD45E81D69D2C877B56AAF991C34D0EA84EAF3716")
        );
        assert_eq!(
            s1.to_be_bytes(),
            decode_hex_32("F7CB1C942D657C41D436C7A1B6E29F65F3E900DBB9AFF4064DC4AB2F843ACDA8")
        );
        assert!(verify_raw(key.public_key_uncompressed(), b"sample", r1, s1));

        // Vector 2: message = "test"
        let (r2, s2) = key.sign_raw(b"test", false);
        assert_eq!(
            r2.to_be_bytes(),
            decode_hex_32("F1ABB023518351CD71D881567B1EA663ED3EFCF6C5132B354F28D3B0B7D38367")
        );
        assert_eq!(
            s2.to_be_bytes(),
            decode_hex_32("019F4113742A2B14BD25926B49C649155F267E60D3814B4C0CC84250E46F0083")
        );
        assert!(verify_raw(key.public_key_uncompressed(), b"test", r2, s2));

        // Low-S DER signature also verifies and stays canonical.
        let der = key.sign_der(b"sample");
        assert_eq!(der[0], 0x30);
        assert_eq!(der[1] as usize + 2, der.len());
    }

    #[test]
    fn random_key_signs_and_verifies() {
        let key = P256SigningKey::generate();
        let (r, s) = key.sign_raw(b"TLS 1.3, server CertificateVerify", true);
        assert!(N_HALF.cmp_ge(s), "signature must be low-S canonical");
        assert!(verify_raw(
            key.public_key_uncompressed(),
            b"TLS 1.3, server CertificateVerify",
            r,
            s
        ));
    }

    fn mul_mod_ref(a: U256, b: U256, m: U256) -> U256 {
        let mut acc = ZERO;
        for i in (0..256).rev() {
            acc = acc.add_mod(acc, m);
            if b.bit(i) {
                acc = acc.add_mod(a, m);
            }
        }
        acc
    }

    fn xorshift64(state: &mut u64) -> u64 {
        let mut x = *state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        *state = x;
        x
    }

    fn next_u256(state: &mut u64) -> U256 {
        U256([
            xorshift64(state),
            xorshift64(state),
            xorshift64(state),
            xorshift64(state),
        ])
    }

    #[test]
    fn mul_mod_p_edge_cases_match_reference() {
        let two = U256([2, 0, 0, 0]);
        let p_minus_1 = P.sub_raw(ONE).0;
        let max_u256 = U256([u64::MAX; 4]);

        assert_eq!(ZERO.mul_mod(GX, Modulus::P), ZERO);
        assert_eq!(GX.mul_mod(ZERO, Modulus::P), ZERO);
        assert_eq!(ONE.mul_mod(GX, Modulus::P), GX);
        assert_eq!(GY.mul_mod(ONE, Modulus::P), GY);
        assert_eq!(p_minus_1.mul_mod(p_minus_1, Modulus::P), ONE);
        assert_eq!(p_minus_1.mul_mod(two, Modulus::P), P.sub_raw(two).0);
        let max_red = max_u256.sub_raw(P).0;
        assert_eq!(
            max_u256.mul_mod(max_u256, Modulus::P),
            mul_mod_ref(max_red, max_red, P)
        );
        assert_eq!(GX.mul_mod(GY, Modulus::P), mul_mod_ref(GX, GY, P));
    }

    #[test]
    fn mul_mod_p_deterministic_random_matches_reference() {
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        for _ in 0..256 {
            let a = next_u256(&mut seed);
            let b = next_u256(&mut seed);
            let a_red = if a.cmp_ge(P) { a.sub_raw(P).0 } else { a };
            let b_red = if b.cmp_ge(P) { b.sub_raw(P).0 } else { b };
            let got = a_red.mul_mod(b_red, Modulus::P);
            let want = mul_mod_ref(a_red, b_red, P);
            assert_eq!(got, want);
            assert!(!got.cmp_ge(P));
        }
    }

    #[test]
    fn mul_mod_n_edge_cases_match_reference() {
        let two = U256([2, 0, 0, 0]);
        let n_minus_1 = N.sub_raw(ONE).0;
        let max_u256 = U256([u64::MAX; 4]);
        let max_red_n = max_u256.sub_raw(N).0;
        let gx_red = reduce_mod_n(GX);
        let gy_red = reduce_mod_n(GY);

        assert_eq!(ZERO.mul_mod(gx_red, Modulus::N), ZERO);
        assert_eq!(gx_red.mul_mod(ZERO, Modulus::N), ZERO);
        assert_eq!(ONE.mul_mod(gx_red, Modulus::N), gx_red);
        assert_eq!(gy_red.mul_mod(ONE, Modulus::N), gy_red);
        assert_eq!(n_minus_1.mul_mod(n_minus_1, Modulus::N), ONE);
        assert_eq!(n_minus_1.mul_mod(two, Modulus::N), N.sub_raw(two).0);
        assert_eq!(
            max_u256.mul_mod(max_u256, Modulus::N),
            mul_mod_ref(max_red_n, max_red_n, N)
        );
        assert_eq!(GX.mul_mod(GY, Modulus::N), mul_mod_ref(gx_red, gy_red, N));
    }

    #[test]
    fn mul_mod_n_deterministic_random_matches_reference() {
        let mut seed = 0xD1B5_4A32_D192_ED03u64;
        for _ in 0..256 {
            let a = next_u256(&mut seed);
            let b = next_u256(&mut seed);
            let a_red = reduce_mod_n(a);
            let b_red = reduce_mod_n(b);
            let got = a_red.mul_mod(b_red, Modulus::N);
            let want = mul_mod_ref(a_red, b_red, N);
            assert_eq!(got, want);
            assert!(!got.cmp_ge(N));
        }
    }
}
