//! SHA-1 (FIPS 180-4), for the BitTorrent DHT's 20-byte info-hashes (room topics),
//! Companion Screen's WebSocket handshake, and the hook's stand-ins that need it
//! (the WebSocket handshake, Demonware's tickets).
//! A textbook implementation, checked against the standard's vectors below; nothing
//! here relies on SHA-1 resisting collisions.

/// Computes the 20-byte SHA-1 digest of `data` without heap allocation.
pub fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [
        0x6745_2301,
        0xEFCD_AB89,
        0x98BA_DCFE,
        0x1032_5476,
        0xC3D2_E1F0,
    ];
    let bits = (data.len() as u64).wrapping_mul(8);
    let (blocks, rem) = data.as_chunks::<64>();
    for block in blocks {
        compress_block(&mut h, block);
    }
    let mut tail = [0u8; 128];
    if let Some(dst) = tail.get_mut(..rem.len()) {
        dst.copy_from_slice(rem);
    }
    if let Some(slot) = tail.get_mut(rem.len()) {
        *slot = 0x80;
    }
    let total_tail_len = if rem.len() < 56 { 64 } else { 128 };
    if let Some(dst) = tail.get_mut(total_tail_len - 8..total_tail_len) {
        dst.copy_from_slice(&bits.to_be_bytes());
    }
    if let Some(active) = tail.get(..total_tail_len) {
        let (tail_blocks, _) = active.as_chunks::<64>();
        for block in tail_blocks {
            compress_block(&mut h, block);
        }
    }
    let mut out = [0u8; 20];
    for (dst, x) in out.as_chunks_mut::<4>().0.iter_mut().zip(h.iter()) {
        *dst = x.to_be_bytes();
    }
    out
}

fn compress_block(h: &mut [u32; 5], block: &[u8; 64]) {
    let mut w = [0u32; 80];
    for (dst, chunk) in w.iter_mut().take(16).zip(block.as_chunks::<4>().0) {
        *dst = u32::from_be_bytes(*chunk);
    }
    for i in 16..80 {
        let v = (w.get(i - 3).copied().unwrap_or(0)
            ^ w.get(i - 8).copied().unwrap_or(0)
            ^ w.get(i - 14).copied().unwrap_or(0)
            ^ w.get(i - 16).copied().unwrap_or(0))
        .rotate_left(1);
        if let Some(slot) = w.get_mut(i) {
            *slot = v;
        }
    }
    let [mut a, mut b, mut c, mut d, mut e] = *h;
    for (i, wi) in w.iter().enumerate() {
        let (f, k) = match i {
            0..=19 => ((b & c) | (!b & d), 0x5A82_7999),
            20..=39 => (b ^ c ^ d, 0x6ED9_EBA1),
            40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
            _ => (b ^ c ^ d, 0xCA62_C1D6),
        };
        let t = a
            .rotate_left(5)
            .wrapping_add(f)
            .wrapping_add(e)
            .wrapping_add(k)
            .wrapping_add(*wi);
        e = d;
        d = c;
        c = b.rotate_left(30);
        b = a;
        a = t;
    }
    for (x, y) in h.iter_mut().zip([a, b, c, d, e]) {
        *x = x.wrapping_add(y);
    }
}

#[cfg(test)]
mod tests {
    use super::sha1;
    use crate::hex::hex;

    #[test]
    fn matches_fips_180_vectors() {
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
        // Lengths around single- and double-block padding boundaries.
        assert_eq!(
            hex(&sha1(&[b'a'; 55])),
            "c1c8bbdc22796e28c0e15163d20899b65621d65a"
        );
        assert_eq!(
            hex(&sha1(&[b'a'; 56])),
            "c2db330f6083854c99d4b5bfb6e8f29f201be699"
        );
        assert_eq!(
            hex(&sha1(&[b'a'; 63])),
            "03f09f5b158a7a8cdad920bddc29b81c18a551f5"
        );
        assert_eq!(
            hex(&sha1(&[b'a'; 64])),
            "0098ba824b5c16427bd7a1122a5a442a25ec644d"
        );
        assert_eq!(
            hex(&sha1(&[b'a'; 119])),
            "ee971065aaa017e0632a8ca6c77bb3bf8b1dfc56"
        );
        assert_eq!(
            hex(&sha1(&[b'a'; 128])),
            "ad5b3fdbcb526778c2839d2f151ea753995e26a0"
        );
    }
}
