//! Error type for SteamOS multi-display handoff preparation and execution.

use std::path::Path;

/// Error returned while preparing or executing a SteamOS multi-display handoff.
#[derive(Debug, thiserror::Error)]
pub enum HandoffError {
    /// Neither `steamosctl` nor `steamos-session-select` was found.
    #[error("neither steamosctl nor steamos-session-select found")]
    NoSessionSwitcher,
    /// Fewer than two physically connected DRM displays were detected.
    #[error("expected >= 2 physically connected displays, found {0}")]
    NotEnoughDisplays(usize),
    /// Could not resolve the executable path to launch after switching sessions.
    #[error("could not resolve PeerParty executable path")]
    NoExecutablePath,
    /// Neither `HOME` nor `XDG_CONFIG_HOME` is set.
    #[error("HOME / XDG_CONFIG_HOME is not set")]
    NoConfigDir,
    /// Failed serializing the one-shot `handoff-exec.json` payload.
    #[error("serialize handoff exec: {0}")]
    SerializeExec(#[source] serde_json::Error),
    /// Failed serializing the `multidisplay-handoff.json` ticket.
    #[error("serialize handoff ticket: {0}")]
    SerializeTicket(#[source] serde_json::Error),
    /// Filesystem I/O failure at `path`.
    #[error("{path}: {source}")]
    Io {
        /// Path involved in the failed I/O operation.
        path: String,
        /// Underlying OS I/O error.
        #[source]
        source: std::io::Error,
    },
    /// Session-switch command failed with the formatted diagnostic message.
    #[error("{0}")]
    SwitchFailed(String),
}

impl HandoffError {
    pub(super) fn io(path: &Path, source: std::io::Error) -> Self {
        Self::Io {
            path: path.display().to_string(),
            source,
        }
    }
}
