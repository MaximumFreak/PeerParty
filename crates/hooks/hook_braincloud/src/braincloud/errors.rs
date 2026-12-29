//! Shared typed error definitions for brainCloud hook modules.

/// Maximum size in bytes of the persisted brainCloud storage snapshot.
pub(super) const MAX_DISK_BYTES: usize = 2 * 1024 * 1024;

/// Error returned when persisting brainCloud storage to disk fails.
#[derive(Debug)]
pub(super) enum StoragePersistError {
    /// Serialized snapshot exceeded `MAX_DISK_BYTES`.
    TooLarge(usize),
    /// Atomic file write failed.
    Write(std::io::Error),
}

impl std::fmt::Display for StoragePersistError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooLarge(len) => {
                write!(
                    f,
                    "storage snapshot exceeds max size ({len} > {MAX_DISK_BYTES})"
                )
            }
            Self::Write(err) => write!(f, "storage write failed: {err}"),
        }
    }
}

impl std::error::Error for StoragePersistError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::TooLarge(_) => None,
            Self::Write(err) => Some(err),
        }
    }
}

/// Error returned when synchronizing a brainCloud lobby with LAN discovery.
#[derive(Debug, Clone)]
pub(super) enum LobbySyncError {
    /// Updating the backing LAN lobby failed.
    Update(String),
    /// Creating the backing LAN lobby failed.
    Create(String),
    /// Joining the backing LAN lobby failed.
    Join(String),
}

impl std::fmt::Display for LobbySyncError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Update(detail) => write!(f, "lan.update failed: {detail}"),
            Self::Create(detail) => write!(f, "lan.create_lobby failed: {detail}"),
            Self::Join(detail) => write!(f, "lan.join failed: {detail}"),
        }
    }
}

impl std::error::Error for LobbySyncError {}
