//! Stable 128-bit player and lobby identifier shared across core and hook crates.

use std::fmt;

use sha2::{Digest, Sha256};

/// A stable 128-bit player identifier (the first 16 bytes of the SHA-256 hash of the
/// player's public key).
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct PeerId(
    /// Raw 16-byte peer identifier.
    pub [u8; 16],
);

impl PeerId {
    /// The id of the player with this public key.
    pub fn of_key(key: &[u8; 32]) -> Self {
        let h = Sha256::new()
            .chain_update(b"peerparty peer id")
            .chain_update(key)
            .finalize();
        PeerId(std::array::from_fn(|i| h[i]))
    }

    /// Random bytes in an id's shape (lobby ids and the like; a player's id is `of_key`),
    /// from the OS's secure random source.
    pub fn random() -> Self {
        PeerId(crate::random_array())
    }

    /// 32 lowercase hex digits, which is also the format of an EOS ProductUserId.
    pub fn hex(&self) -> String {
        crate::hex(&self.0)
    }

    /// Parses a 32-character hexadecimal string into a `PeerId`.
    pub fn from_hex(s: &str) -> Option<Self> {
        crate::unhex(s).map(PeerId)
    }
}

const HEX: &[u8; 16] = b"0123456789abcdef";

fn encode_hex_buf(bytes: &[u8], out: &mut [u8]) {
    for (dst, &b) in out.as_chunks_mut::<2>().0.iter_mut().zip(bytes) {
        dst[0] = HEX[(b >> 4) as usize];
        dst[1] = HEX[(b & 0x0f) as usize];
    }
}

impl fmt::Display for PeerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut buf = [0u8; 32];
        encode_hex_buf(&self.0, &mut buf);
        f.write_str(std::str::from_utf8(&buf).unwrap_or(""))
    }
}

impl fmt::Debug for PeerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut buf = [0u8; 8];
        encode_hex_buf(&self.0[..4], &mut buf);
        write!(f, "PeerId({})", std::str::from_utf8(&buf).unwrap_or(""))
    }
}

#[cfg(test)]
mod tests {
    use super::PeerId;

    #[test]
    fn display_and_debug_match_hex_across_all_byte_values() {
        for base in (0u16..=255).step_by(16) {
            let bytes = std::array::from_fn(|i| (base as u8).wrapping_add(i as u8));
            let id = PeerId(bytes);
            let expected = id.hex();
            assert_eq!(id.to_string(), expected);
            assert_eq!(format!("{id:?}"), format!("PeerId({})", &expected[..8]));
        }
    }
}
