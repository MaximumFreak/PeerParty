//! The tunnel's cryptography: an X25519 key exchange keyed with the room's pre-shared key
//! (in the spirit of Noise's NNpsk0), ChaCha20-Poly1305 for every packet after it, and a
//! replay window.
//!
//! Each side of a session picks a fresh ephemeral key pair and a 16-byte nonce. The
//! session keys are HKDF-SHA256 over the X25519 result, salted with the PSK and bound to
//! both sides' public keys and nonces, one key per direction. Without the room code
//! nobody can finish the handshake, read a packet or forge one; a fresh pair per session
//! means a later leak of the room code doesn't open recorded sessions without also
//! breaking X25519.

use chacha20poly1305::aead::{Aead, AeadInPlace, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce, Tag};
use hkdf::Hkdf;
use sha2::Sha256;
use x25519_dalek::{PublicKey, StaticSecret};
use zeroize::Zeroize;

pub use peerparty_base::{mac16, mac16_ok, random, random_array};

/// One side's half of a handshake: an ephemeral key pair and a nonce.
pub struct Ephemeral {
    secret: StaticSecret,
    /// The public key followed by the nonce: what the other side sees of us.
    pub blob: [u8; 48],
}

impl Ephemeral {
    /// Generates a fresh ephemeral X25519 key pair and 16-byte nonce.
    pub fn new() -> Ephemeral {
        let secret = StaticSecret::from(random_array::<32>());
        let mut blob = [0u8; 48];
        blob[..32].copy_from_slice(PublicKey::from(&secret).as_bytes());
        random(&mut blob[32..]);
        Ephemeral { secret, blob }
    }
}

impl Default for Ephemeral {
    fn default() -> Self {
        Ephemeral::new()
    }
}

/// A session's keys: one to seal what we send, one to open what we get.
pub struct Keys {
    send: ChaCha20Poly1305,
    recv: ChaCha20Poly1305,
}

/// A nonce counter no data packet reaches: the handshake's confirmation uses it.
pub const CONFIRM_COUNTER: u64 = u64::MAX;

fn nonce(counter: u64) -> Nonce {
    let mut n = [0u8; 12];
    n[4..].copy_from_slice(&counter.to_le_bytes());
    Nonce::from(n)
}

impl Keys {
    /// The session keys between `mine` and the peer's `blob`, or `None` for a key that
    /// isn't a real one (a low-order point) or our own blob reflected back.
    pub fn derive(psk: &[u8; 32], mine: &Ephemeral, peer: &[u8; 48]) -> Option<Keys> {
        if mine.blob == *peer {
            return None;
        }
        let peer_pub: [u8; 32] = peer[..32].try_into().ok()?;
        let dh = mine.secret.diffie_hellman(&PublicKey::from(peer_pub));
        if !dh.was_contributory() {
            return None;
        }
        let (lo, hi) = if mine.blob < *peer {
            (&mine.blob, peer)
        } else {
            (peer, &mine.blob)
        };
        // The HKDF state holds the PRK and doesn't wipe it on drop: it's wiped here (it
        // is plain arrays, so all zeros is still a valid value, and it is never used or
        // dropped again).
        const {
            assert!(!std::mem::needs_drop::<Hkdf<Sha256>>());
        }
        let mut hk = std::mem::ManuallyDrop::new(Hkdf::<Sha256>::new(Some(psk), dh.as_bytes()));
        let mut okm = [0u8; 64];
        let expanded = hk.expand_multi_info(&[b"peerparty inet v1 keys", lo, hi], &mut okm);
        wipe(&mut *hk);
        if expanded.is_err() {
            okm.zeroize();
            return None;
        }
        let a = ChaCha20Poly1305::new(Key::from_slice(&okm[..32]));
        let b = ChaCha20Poly1305::new(Key::from_slice(&okm[32..]));
        // The ciphers hold (and on drop wipe) their own copies; `dh` wipes itself too.
        okm.zeroize();
        Some(if mine.blob < *peer {
            Keys { send: a, recv: b }
        } else {
            Keys { send: b, recv: a }
        })
    }

    pub(crate) fn seal_detached(&self, counter: u64, ad: &[u8], msg: &mut [u8]) -> Tag {
        #[expect(
            clippy::expect_used,
            reason = "ChaCha20-Poly1305 sealing cannot fail for valid slice lengths"
        )]
        self.send
            .encrypt_in_place_detached(&nonce(counter), ad, msg)
            .expect("ChaCha20-Poly1305 sealing can't fail")
    }

    /// Seals `plain` with associated data `ad` using the sending key and `counter`.
    pub fn seal(&self, counter: u64, ad: &[u8], plain: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(plain.len() + 16);
        out.extend_from_slice(plain);
        let tag = self.seal_detached(counter, ad, &mut out);
        out.extend_from_slice(&tag);
        out
    }

    /// Seals `plain` with a leading `prefix` byte in a single allocation.
    #[cfg(test)]
    pub(crate) fn seal_with_prefix(
        &self,
        prefix: u8,
        counter: u64,
        ad: &[u8],
        plain: &[u8],
    ) -> Vec<u8> {
        let mut out = Vec::with_capacity(1 + plain.len() + 16);
        out.push(prefix);
        out.extend_from_slice(plain);
        if let Some(payload) = out.get_mut(1..) {
            let tag = self.seal_detached(counter, ad, payload);
            out.extend_from_slice(&tag);
        }
        out
    }

    /// `seal` with the packet built in one buffer: `out[ad_len..]` is sealed where it is,
    /// `out[..ad_len]` is the associated data, and the tag goes on the end. The same bytes
    /// as `seal`'s after the associated data. Returns `None` without mutating `out` if
    /// `ad_len > out.len()`.
    pub(crate) fn seal_in_place(
        &self,
        counter: u64,
        out: &mut Vec<u8>,
        ad_len: usize,
    ) -> Option<()> {
        let (ad, msg) = out.split_at_mut_checked(ad_len)?;
        let tag = self.seal_detached(counter, ad, msg);
        out.extend_from_slice(&tag);
        Some(())
    }

    /// Like `seal_in_place`, over a caller-owned slice with at least `ad_len + plain_len + 16`
    /// bytes: `buf[ad_len..ad_len + plain_len]` is sealed in place, the 16-byte tag is written
    /// right after it, and the total sealed length is returned. Returns `None` without mutating
    /// `buf` if `buf` is shorter than `ad_len + plain_len + 16` or if the length overflows.
    pub fn seal_in_place_slice(
        &self,
        counter: u64,
        buf: &mut [u8],
        ad_len: usize,
        plain_len: usize,
    ) -> Option<usize> {
        let end = ad_len.checked_add(plain_len)?;
        let total = end.checked_add(16)?;
        if buf.len() < total {
            return None;
        }
        let (head_and_plain, tag_out) = buf.split_at_mut(end);
        let (ad, msg) = head_and_plain.split_at_mut(ad_len);
        let tag = self.seal_detached(counter, ad, msg);
        if let Some(dst) = tag_out.get_mut(..16) {
            dst.copy_from_slice(&tag);
        }
        Some(total)
    }

    /// Opens `sealed` with associated data `ad` using the receiving key and `counter`.
    pub fn open(&self, counter: u64, ad: &[u8], sealed: &[u8]) -> Option<Vec<u8>> {
        self.recv
            .decrypt(
                &nonce(counter),
                Payload {
                    msg: sealed,
                    aad: ad,
                },
            )
            .ok()
    }

    /// Like `open`, decrypting `sealed` (`ciphertext || 16-byte tag`) in place with no
    /// heap allocation and returning the decrypted plaintext prefix on success. On tag
    /// failure, Poly1305 verification fails before decryption, leaving `sealed` untouched.
    pub fn open_in_place_slice<'a>(
        &self,
        counter: u64,
        ad: &[u8],
        sealed: &'a mut [u8],
    ) -> Option<&'a [u8]> {
        let plain_len = sealed.len().checked_sub(16)?;
        let (msg, tag) = sealed.split_at_mut(plain_len);
        self.recv
            .decrypt_in_place_detached(&nonce(counter), ad, msg, Tag::from_slice(tag))
            .ok()?;
        Some(msg)
    }
}

/// Overwrites `v`'s bytes with zeros. Only for values with no heap parts or Drop of
/// their own, that are never read again.
/// Byte by byte through a raw pointer, not a `&mut [u8]`: `T` can have padding, which
/// isn't initialised, and a byte slice over it would claim it is.
fn wipe<T>(v: &mut T) {
    let p = (v as *mut T).cast::<u8>();
    for i in 0..std::mem::size_of::<T>() {
        // SAFETY: `p.add(i)` stays within the allocated size of `v`, and `v` is an
        // initialized `ManuallyDrop` plain-array value that is never read again.
        unsafe { p.add(i).write_volatile(0) };
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

/// Which packet counters we've seen: the newest and a window of 128 below it.
#[derive(Default)]
pub struct Replay {
    newest: Option<u64>,
    seen: u128,
}

impl Replay {
    /// Whether `c` is new. Doesn't record it: call `commit` once the packet opens.
    pub fn fresh(&self, c: u64) -> bool {
        match self.newest {
            None => true,
            Some(n) if c > n => true,
            Some(n) => {
                let back = n - c;
                back < 128 && self.seen & (1u128 << back) == 0
            }
        }
    }

    /// Records packet counter `c` as seen in the replay window.
    pub fn commit(&mut self, c: u64) {
        match self.newest {
            None => {
                self.newest = Some(c);
                self.seen = 1;
            }
            Some(n) if c > n => {
                let shift = c - n;
                self.seen = if shift >= 128 { 0 } else { self.seen << shift };
                self.seen |= 1;
                self.newest = Some(c);
            }
            Some(n) => {
                let back = n - c;
                if back < 128 {
                    self.seen |= 1u128 << back;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_sides_agree_and_strangers_cannot() {
        let psk = random_array::<32>();
        let (a, b) = (Ephemeral::new(), Ephemeral::new());
        let ka = Keys::derive(&psk, &a, &b.blob).unwrap();
        let kb = Keys::derive(&psk, &b, &a.blob).unwrap();
        let sealed = ka.seal(7, b"ad", b"hello");
        let mut packet = b"ad".to_vec();
        packet.extend_from_slice(b"hello");
        assert_eq!(ka.seal_in_place(7, &mut packet, 2), Some(()));
        assert_eq!(&packet[2..], &sealed[..], "sealed in place, the same bytes");
        assert_eq!(kb.open(7, b"ad", &sealed).as_deref(), Some(&b"hello"[..]));
        assert!(kb.open(8, b"ad", &sealed).is_none(), "wrong counter");
        assert!(kb.open(7, b"AD", &sealed).is_none(), "wrong ad");
        assert!(
            ka.open(7, b"ad", &sealed).is_none(),
            "keys are per direction"
        );
        let mut bent = sealed.clone();
        bent[0] ^= 1;
        assert!(kb.open(7, b"ad", &bent).is_none(), "tampered");
        // Someone without the PSK gets other keys from the same exchange.
        let kx = Keys::derive(&random_array::<32>(), &b, &a.blob).unwrap();
        assert!(kx.open(7, b"ad", &sealed).is_none());
        // A reflected blob or a zero key is refused.
        assert!(Keys::derive(&psk, &a, &a.blob).is_none());
        assert!(Keys::derive(&psk, &a, &[0u8; 48]).is_none());
    }

    #[test]
    fn open_in_place_slice_matches_open_and_preserves_buf_on_failure() {
        let psk = random_array::<32>();
        let (a, b) = (Ephemeral::new(), Ephemeral::new());
        let ka = Keys::derive(&psk, &a, &b.blob).unwrap();
        let kb = Keys::derive(&psk, &b, &a.blob).unwrap();
        let kx = Keys::derive(&random_array::<32>(), &b, &a.blob).unwrap();

        let sealed = ka.seal(42, b"header", b"payload bytes");
        let mut buf = sealed.clone();

        // Failed opens must return None and leave `buf` completely unmodified.
        assert!(kb.open_in_place_slice(43, b"header", &mut buf).is_none());
        assert_eq!(buf, sealed);
        assert!(kb.open_in_place_slice(42, b"HEADER", &mut buf).is_none());
        assert_eq!(buf, sealed);
        assert!(kx.open_in_place_slice(42, b"header", &mut buf).is_none());
        assert_eq!(buf, sealed);
        assert!(
            kb.open_in_place_slice(42, b"header", &mut buf[..15])
                .is_none()
        );
        assert_eq!(buf, sealed);

        // Valid open decrypts in place and matches `open`.
        let plain = kb.open_in_place_slice(42, b"header", &mut buf).unwrap();
        assert_eq!(plain, b"payload bytes");
    }

    #[test]
    fn seal_in_place_rejects_ad_len_past_end() {
        let psk = random_array::<32>();
        let (a, b) = (Ephemeral::new(), Ephemeral::new());
        let ka = Keys::derive(&psk, &a, &b.blob).unwrap();
        let mut packet = b"short".to_vec();
        let snapshot = packet.clone();
        let bad_ad_len = packet.len() + 1;
        assert_eq!(ka.seal_in_place(7, &mut packet, bad_ad_len), None);
        assert_eq!(packet, snapshot);
    }

    #[test]
    fn seal_in_place_slice_rejects_short_buf_and_overflow() {
        let psk = random_array::<32>();
        let (a, b) = (Ephemeral::new(), Ephemeral::new());
        let ka = Keys::derive(&psk, &a, &b.blob).unwrap();
        let kb = Keys::derive(&psk, &b, &a.blob).unwrap();

        let ad = b"header";
        let plain = b"payload bytes";
        let mut short = Vec::with_capacity(ad.len() + plain.len() + 15);
        short.extend_from_slice(ad);
        short.extend_from_slice(plain);
        short.resize(ad.len() + plain.len() + 15, 0xaa);
        let snapshot = short.clone();

        assert_eq!(
            ka.seal_in_place_slice(9, &mut short, ad.len(), plain.len()),
            None
        );
        assert_eq!(short, snapshot);
        assert_eq!(ka.seal_in_place_slice(9, &mut short, usize::MAX, 1), None);
        assert_eq!(short, snapshot);

        let mut exact = Vec::with_capacity(ad.len() + plain.len() + 16);
        exact.extend_from_slice(ad);
        exact.extend_from_slice(plain);
        exact.resize(ad.len() + plain.len() + 16, 0);
        let sealed_len = ka
            .seal_in_place_slice(9, &mut exact, ad.len(), plain.len())
            .unwrap();
        assert_eq!(sealed_len, ad.len() + plain.len() + 16);
        assert_eq!(
            &exact[ad.len()..sealed_len],
            ka.seal(9, ad, plain).as_slice()
        );
        assert_eq!(
            kb.open_in_place_slice(9, ad, &mut exact[ad.len()..sealed_len]),
            Some(&plain[..])
        );
    }

    #[test]
    fn macs() {
        let k = random_array::<32>();
        let t = mac16(&k, &[b"a", b"bc"]);
        assert!(mac16_ok(&k, &[b"ab", b"c"], &t));
        assert!(!mac16_ok(&k, &[b"abd"], &t));
        assert!(!mac16_ok(&random_array::<32>(), &[b"abc"], &t));
        assert!(!mac16_ok(&k, &[b"abc"], &t[..15]));
    }

    #[test]
    fn seal_with_prefix_matches_prefix_plus_seal() {
        let psk = random_array::<32>();
        let (a, b) = (Ephemeral::new(), Ephemeral::new());
        let Some(ka) = Keys::derive(&psk, &a, &b.blob) else {
            panic!("key derivation failed");
        };
        let ad = b"stream-id";
        let plain = b"relay payload bytes";
        let prefix = 0x42u8;
        let mut expected = Vec::with_capacity(1 + plain.len() + 16);
        expected.push(prefix);
        expected.extend_from_slice(&ka.seal(11, ad, plain));
        assert_eq!(ka.seal_with_prefix(prefix, 11, ad, plain), expected);
    }

    #[test]
    fn replay_window() {
        let mut r = Replay::default();
        for c in [5u64, 3, 9, 200, 100] {
            assert!(r.fresh(c), "{c}");
            r.commit(c);
            assert!(!r.fresh(c), "{c} twice");
        }
        assert!(!r.fresh(9), "below the window");
        assert!(r.fresh(150));
        assert!(r.fresh(201));
    }
}
