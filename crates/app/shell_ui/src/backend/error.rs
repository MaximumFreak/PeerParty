//! Structured error type returned across the `AppBackend` trait boundary.

/// Structured error returned across the `AppBackend` trait boundary.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum BackendError {
    /// Operation is unsupported on this backend or platform.
    #[error("{0}")]
    Unsupported(String),
    /// SteamOS Gaming Mode registration or synchronization failed.
    #[error("{0}")]
    Steamos(String),
    /// Linux Gamescope-to-Plasma handoff failed.
    #[error("{0}")]
    Handoff(String),
    /// Generic backend failure.
    #[error("{0}")]
    Failed(String),
}
