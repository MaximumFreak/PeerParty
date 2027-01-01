//! Low-level primitives shared across PeerParty's crates (hooks, app, and LAN core):
//!
//! - [`sync`]: non-poisoning `Mutex`, `RwLock`, `Condvar`, and [`sync::traced::Mutex`]
//! - [`seqlock`]: lightweight lock-free-reader [`seqlock::SeqLock`] over `AtomicU32` or `AtomicU64`
//! - [`hash`]: FNV-1a 32-bit and 64-bit hashing
//! - [`md5`]: zero-allocation MD5 (RFC 1321) and HMAC-MD5 (RFC 2104)
//! - [`sha1`]: zero-allocation SHA-1 (FIPS 180-4)
//! - [`hex`] / [`unhex`]: lowercase hex encoding and fixed-size decoding
//! - [`own`]: tracking PeerParty's own listening TCP/UDP ports
//! - [`redact`]: keeping peer IP addresses and personal paths/details out of logs and game data
//! - [`random`] / [`random_array`] / [`mac16`] / [`mac16_ok`]: OS CSPRNG and HMAC-SHA256 helpers
//! - [`loopback_only`] and [`wide_str`]

#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::panic, clippy::unreachable)
)]

use hmac::{Hmac, Mac};
use sha2::Sha256;

pub mod com;
pub mod hash;
mod hex;
pub mod md5;
pub mod own;
pub mod pattern;
mod peer_id;
pub mod redact;
pub mod seqlock;
pub mod sha1;
pub mod sync;
#[cfg(windows)]
pub mod wake;

pub use hex::{hex, unhex};
pub use peer_id::PeerId;
#[cfg(windows)]
pub use wake::WakeHandle;

/// Feeds `data` into `compress` as 64-byte Merkle–Damgård blocks with `0x80` padding,
/// zero fill, and the caller-encoded 8-byte bit-length trailer.
pub(crate) fn for_each_padded_block(
    data: &[u8],
    len_bytes: [u8; 8],
    mut compress: impl FnMut(&[u8; 64]),
) {
    let (blocks, rem) = data.as_chunks::<64>();
    for block in blocks {
        compress(block);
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
        dst.copy_from_slice(&len_bytes);
    }
    if let Some(active) = tail.get(..total_tail_len) {
        let (tail_blocks, _) = active.as_chunks::<64>();
        for block in tail_blocks {
            compress(block);
        }
    }
}

/// Fills `buf` from the OS's secure random source.
pub fn random(buf: &mut [u8]) {
    #[expect(clippy::expect_used, reason = "OS CSPRNG failure is unrecoverable")]
    getrandom::getrandom(buf).expect("the OS random source failed");
}

/// Returns `N` bytes from the OS's secure random source.
pub fn random_array<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    random(&mut b);
    b
}

/// HMAC-SHA256 over `data` using `key` (RFC 2104).
pub fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    #[expect(clippy::expect_used, reason = "HMAC-SHA256 accepts any key length")]
    let mut m = <Hmac<Sha256> as Mac>::new_from_slice(key).expect("any key length works");
    m.update(data);
    m.finalize().into_bytes().into()
}

/// HMAC-SHA256 over `parts`, cut to 16 bytes.
pub fn mac16(key: &[u8; 32], parts: &[&[u8]]) -> [u8; 16] {
    #[expect(clippy::expect_used, reason = "HMAC-SHA256 accepts any key length")]
    let mut m = <Hmac<Sha256> as Mac>::new_from_slice(key).expect("any key length works");
    for p in parts {
        m.update(p);
    }
    let bytes: [u8; 32] = m.finalize().into_bytes().into();
    let mut out = [0u8; 16];
    if let Some(head) = bytes.first_chunk::<16>() {
        out = *head;
    }
    out
}

/// Checks a `mac16` in constant time.
pub fn mac16_ok(key: &[u8; 32], parts: &[&[u8]], tag: &[u8]) -> bool {
    #[expect(clippy::expect_used, reason = "HMAC-SHA256 accepts any key length")]
    let mut m = <Hmac<Sha256> as Mac>::new_from_slice(key).expect("any key length works");
    for p in parts {
        m.update(p);
    }
    tag.len() == 16 && m.verify_truncated_left(tag).is_ok()
}

#[cfg(any(test, feature = "test-util"))]
static LOOPBACK_OVERRIDE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Forces [`loopback_only`] on for this test binary without mutating the process environment.
#[cfg(any(test, feature = "test-util"))]
#[doc(hidden)]
pub fn force_loopback_for_test() {
    LOOPBACK_OVERRIDE.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// `PEERPARTY_LOOPBACK=1`: sockets bind to 127.0.0.1 and no beacons are broadcast, so
/// nothing listens on the network (the tests: no Windows Firewall prompts). Copies on one
/// PC still meet through the peer board.
pub fn loopback_only() -> bool {
    #[cfg(any(test, feature = "test-util"))]
    if LOOPBACK_OVERRIDE.load(std::sync::atomic::Ordering::Relaxed) {
        return true;
    }
    std::env::var(peerparty_protocol::env::LOOPBACK).is_ok_and(|v| v == "1")
}

/// Encodes `s` as a NUL-terminated UTF-16 string for Win32 wide APIs.
pub fn wide_str(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::{mac16, mac16_ok, random_array, wide_str};

    #[test]
    fn wide_str_nul_terminates_ascii_and_unicode() {
        assert_eq!(wide_str(""), vec![0]);
        assert_eq!(wide_str("AB"), vec![b'A' as u16, b'B' as u16, 0]);
        let w = wide_str("a\u{1F3AE}");
        assert_eq!(w, vec![b'a' as u16, 0xD83C, 0xDFAE, 0]);
    }

    #[test]
    fn mac16_verifies_and_rejects_mismatches() {
        let k = random_array::<32>();
        let t = mac16(&k, &[b"a", b"bc"]);
        assert!(mac16_ok(&k, &[b"ab", b"c"], &t));
        assert!(!mac16_ok(&k, &[b"abd"], &t));
        assert!(!mac16_ok(&random_array::<32>(), &[b"abc"], &t));
        assert!(!mac16_ok(&k, &[b"abc"], &t[..15]));
    }
}
