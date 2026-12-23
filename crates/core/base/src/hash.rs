//! Non-cryptographic FNV-1a hashing primitives shared across crates.

use std::hash::Hasher;

/// Initial offset basis for 64-bit FNV-1a.
pub const FNV1A64_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
/// Multiplication prime for 64-bit FNV-1a.
pub const FNV1A64_PRIME: u64 = 0x0100_0000_01b3;

/// Initial offset basis for 32-bit FNV-1a.
pub const FNV1A32_OFFSET: u32 = 0x811c_9dc5;
/// Multiplication prime for 32-bit FNV-1a.
pub const FNV1A32_PRIME: u32 = 0x0100_0193;

/// Streaming 64-bit FNV-1a hasher (also implements [`std::hash::Hasher`]).
#[derive(Clone, Copy, Debug)]
pub struct Fnv1a64(u64);

impl Fnv1a64 {
    /// Creates a new hasher initialized with [`FNV1A64_OFFSET`].
    #[inline]
    pub const fn new() -> Self {
        Self(FNV1A64_OFFSET)
    }

    /// Feeds `bytes` into the running hash state.
    #[inline]
    pub fn write_bytes(&mut self, bytes: &[u8]) {
        let mut h = self.0;
        for &b in bytes {
            h ^= u64::from(b);
            h = h.wrapping_mul(FNV1A64_PRIME);
        }
        self.0 = h;
    }

    /// Returns the current 64-bit hash value.
    #[inline]
    pub const fn finish_u64(&self) -> u64 {
        self.0
    }
}

impl Default for Fnv1a64 {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl Hasher for Fnv1a64 {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        self.write_bytes(bytes);
    }
}

/// One-shot 64-bit FNV-1a hash.
#[inline]
pub fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut h = Fnv1a64::new();
    h.write_bytes(bytes);
    h.finish_u64()
}

/// One-shot 32-bit FNV-1a hash.
#[inline]
pub fn fnv1a32(bytes: &[u8]) -> u32 {
    let mut h = FNV1A32_OFFSET;
    for &b in bytes {
        h ^= u32::from(b);
        h = h.wrapping_mul(FNV1A32_PRIME);
    }
    h
}

#[cfg(test)]
mod tests {
    use std::hash::{Hash, Hasher};

    use super::{Fnv1a64, fnv1a32, fnv1a64};

    #[test]
    fn fnv1a64_known_vectors() {
        assert_eq!(fnv1a64(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a64(b"a"), 0xaf63_dc4c_8601_ec8c);
        assert_eq!(fnv1a64(b"foobar"), 0x8594_4171_f739_67e8);
    }

    #[test]
    fn fnv1a32_known_vectors() {
        assert_eq!(fnv1a32(b""), 0x811c_9dc5);
        assert_eq!(fnv1a32(b"a"), 0xe40c_292c);
        assert_eq!(fnv1a32(b"foobar"), 0xbf9c_f968);
    }

    #[test]
    fn streaming_matches_oneshot() {
        let mut h = Fnv1a64::new();
        h.write_bytes(b"foo");
        h.write_bytes(b"bar");
        assert_eq!(h.finish_u64(), fnv1a64(b"foobar"));

        let mut std_h = Fnv1a64::default();
        b"foobar".hash(&mut std_h);
        assert_ne!(std_h.finish(), 0);
    }
}
