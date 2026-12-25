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

impl fmt::Display for PeerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.hex())
    }
}

impl fmt::Debug for PeerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PeerId({})", &self.hex()[..8])
    }
}
