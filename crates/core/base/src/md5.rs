//! MD5 (RFC 1321) and HMAC-MD5 (RFC 2104), for legacy game-protocol stand-ins
//! (authentication challenges, session digests, and PRUDP signatures).
//! A textbook implementation, checked against the standard's vectors below; nothing
//! here relies on MD5 resisting collisions.

const S: [u32; 64] = [
    7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9,
    14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10, 15,
    21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
];

const K: [u32; 64] = [
    0xd76a_a478,
    0xe8c7_b756,
    0x2420_70db,
    0xc1bd_ceee,
    0xf57c_0faf,
    0x4787_c62a,
    0xa830_4613,
    0xfd46_9501,
    0x6980_98d8,
    0x8b44_f7af,
    0xffff_5bb1,
    0x895c_d7be,
    0x6b90_1122,
    0xfd98_7193,
    0xa679_438e,
    0x49b4_0821,
    0xf61e_2562,
    0xc040_b340,
    0x265e_5a51,
    0xe9b6_c7aa,
    0xd62f_105d,
    0x0244_1453,
    0xd8a1_e681,
    0xe7d3_fbc8,
    0x21e1_cde6,
    0xc337_07d6,
    0xf4d5_0d87,
    0x455a_14ed,
    0xa9e3_e905,
    0xfcef_a3f8,
    0x676f_02d9,
    0x8d2a_4c8a,
    0xfffa_3942,
    0x8771_f681,
    0x6d9d_6122,
    0xfde5_380c,
    0xa4be_ea44,
    0x4bde_cfa9,
    0xf6bb_4b60,
    0xbebf_bc70,
    0x289b_7ec6,
    0xeaa1_27fa,
    0xd4ef_3085,
    0x0488_1d05,
    0xd9d4_d039,
    0xe6db_99e5,
    0x1fa2_7cf8,
    0xc4ac_5665,
    0xf429_2244,
    0x432a_ff97,
    0xab94_23a7,
    0xfc93_a039,
    0x655b_59c3,
    0x8f0c_cc92,
    0xffef_f47d,
    0x8584_5dd1,
    0x6fa8_7e4f,
    0xfe2c_e6e0,
    0xa301_4314,
    0x4e08_11a1,
    0xf753_7e82,
    0xbd3a_f235,
    0x2ad7_d2bb,
    0xeb86_d391,
];

/// Computes the 16-byte MD5 digest of `data` without heap allocation.
pub fn md5(data: &[u8]) -> [u8; 16] {
    let mut state: [u32; 4] = [0x6745_2301, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476];
    let bits = (data.len() as u64).wrapping_mul(8);
    let (blocks, rem) = data.as_chunks::<64>();
    for block in blocks {
        compress_block(&mut state, block);
    }
    let mut tail = [0u8; 128];
    tail[..rem.len()].copy_from_slice(rem);
    tail[rem.len()] = 0x80;
    let total_tail_len = if rem.len() < 56 { 64 } else { 128 };
    tail[total_tail_len - 8..total_tail_len].copy_from_slice(&bits.to_le_bytes());
    let (tail_blocks, _) = tail[..total_tail_len].as_chunks::<64>();
    for block in tail_blocks {
        compress_block(&mut state, block);
    }
    let mut out = [0u8; 16];
    for (i, x) in state.iter().enumerate() {
        out[4 * i..4 * i + 4].copy_from_slice(&x.to_le_bytes());
    }
    out
}

/// Computes the MD5 digest of `data` as 32 lowercase hexadecimal characters.
pub fn md5_hex(data: &[u8]) -> String {
    crate::hex(&md5(data))
}

/// Computes HMAC-MD5 over `data` using `key` (RFC 2104).
pub fn hmac_md5(key: &[u8], data: &[u8]) -> [u8; 16] {
    let mut k_pad = [0u8; 64];
    if key.len() > 64 {
        let hashed = md5(key);
        k_pad[..16].copy_from_slice(&hashed);
    } else {
        k_pad[..key.len()].copy_from_slice(key);
    }
    let mut inner_state = [0x6745_2301, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476];
    let mut ipad = [0u8; 64];
    for (dst, &k) in ipad.iter_mut().zip(k_pad.iter()) {
        *dst = k ^ 0x36;
    }
    compress_block(&mut inner_state, &ipad);

    let total_inner_bits = (64u64 + data.len() as u64).wrapping_mul(8);
    let (blocks, rem) = data.as_chunks::<64>();
    for block in blocks {
        compress_block(&mut inner_state, block);
    }
    let mut tail = [0u8; 128];
    tail[..rem.len()].copy_from_slice(rem);
    tail[rem.len()] = 0x80;
    let total_tail_len = if rem.len() < 56 { 64 } else { 128 };
    tail[total_tail_len - 8..total_tail_len].copy_from_slice(&total_inner_bits.to_le_bytes());
    let (tail_blocks, _) = tail[..total_tail_len].as_chunks::<64>();
    for block in tail_blocks {
        compress_block(&mut inner_state, block);
    }
    let mut inner_digest = [0u8; 16];
    for (i, x) in inner_state.iter().enumerate() {
        inner_digest[4 * i..4 * i + 4].copy_from_slice(&x.to_le_bytes());
    }

    let mut outer = [0u8; 80];
    for (dst, &k) in outer[..64].iter_mut().zip(k_pad.iter()) {
        *dst = k ^ 0x5c;
    }
    outer[64..80].copy_from_slice(&inner_digest);
    md5(&outer)
}

fn compress_block(state: &mut [u32; 4], block: &[u8; 64]) {
    let mut m = [0u32; 16];
    let (words, _) = block.as_chunks::<4>();
    for (dst, src) in m.iter_mut().zip(words.iter()) {
        *dst = u32::from_le_bytes(*src);
    }
    let [mut a, mut b, mut c, mut d] = *state;
    for i in 0..64 {
        let (f, g) = match i {
            0..=15 => ((b & c) | (!b & d), i),
            16..=31 => ((d & b) | (!d & c), (5 * i + 1) % 16),
            32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
            _ => (c ^ (b | !d), (7 * i) % 16),
        };
        let sum = a.wrapping_add(f).wrapping_add(K[i]).wrapping_add(m[g]);
        let next_b = b.wrapping_add(sum.rotate_left(S[i]));
        a = d;
        d = c;
        c = b;
        b = next_b;
    }
    state[0] = state[0].wrapping_add(a);
    state[1] = state[1].wrapping_add(b);
    state[2] = state[2].wrapping_add(c);
    state[3] = state[3].wrapping_add(d);
}

#[cfg(test)]
mod tests {
    use super::{hmac_md5, md5, md5_hex};
    use crate::hex::hex;

    #[test]
    fn matches_rfc_1321_vectors() {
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
        // Padding boundaries: 55, 56, 63, 64, 119, 128 bytes.
        assert_eq!(md5_hex(&[b'a'; 55]), "ef1772b6dff9a122358552954ad0df65");
        assert_eq!(md5_hex(&[b'a'; 56]), "3b0c8ac703f828b04c6c197006d17218");
        assert_eq!(md5_hex(&[b'a'; 63]), "b06521f39153d618550606be297466d5");
        assert_eq!(md5_hex(&[b'a'; 64]), "014842d480b571495a4a0363793f7367");
        assert_eq!(md5_hex(&[b'a'; 119]), "8a7bd0732ed6a28ce75f6dabc90e1613");
        assert_eq!(md5_hex(&[b'a'; 128]), "e510683b3f5ffe4093d021808bc6ff70");
        assert_eq!(hex(&md5(b"abc")), "900150983cd24fb0d6963f7d28e17f72");
    }

    #[test]
    fn matches_rfc_2202_hmac_md5_vectors() {
        assert_eq!(
            hex(&hmac_md5(&[0x0b; 16], b"Hi There")),
            "9294727a3638bb1c13f48ef8158bfc9d"
        );
        assert_eq!(
            hex(&hmac_md5(b"Jefe", b"what do ya want for nothing?")),
            "750c783e6ab0b503eaa86e310a5db738"
        );
        assert_eq!(
            hex(&hmac_md5(&[0xaa; 16], &[0xdd; 50])),
            "56be34521d144c88dbb8c733f0e8b3f6"
        );
        assert_eq!(
            hex(&hmac_md5(
                &[0xaa; 80],
                b"Test Using Larger Than Block-Size Key - Hash Key First"
            )),
            "6b1ab7fe4bd7bf8f0b62e6ce61b9d0cd"
        );
    }
}
