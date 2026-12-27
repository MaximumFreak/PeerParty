//! Narrow backend trait and UI-facing DTOs decoupling `peerparty_shell_ui` from the
//! `app` binary crate (`scan`, `steamos`, `update`, `log_upload`, `platform`, `launch`,
//! `cli`, `covers`, `rfd`).
//!
//! The backend surface is decomposed into cohesive domain sub-traits under
//! `backend::{platform, library, saves, session, updates, diagnostics, steamos}` and
//! composed via [`AppBackend`] with a blanket implementation so existing `&dyn AppBackend`
//! and `Arc<dyn AppBackend>` callsites remain unchanged.

mod diagnostics;
mod library;
mod platform;
mod saves;
mod session;
mod steamos;
mod updates;

pub use diagnostics::{DiagnosticsBackend, LogUploadStatus, RunLogAnalysisRequest};
pub use library::{
    CompatInfo, DetectedSdk, GameEntry, GameSource, LibraryBackend, RgbaImageData, ScanEvent,
    SteamIdLook,
};
pub use platform::PlatformBackend;
pub use saves::{SaveBackupInfo, SaveOpError, SavePlayerInfo, SaveSourceKind, SavesBackend};
pub use session::{LaunchArgsRequest, RoomCodeInfo, SessionBackend};
pub use steamos::{LinuxHandoffRequest, SteamosBackend, SteamosInstallReport};
pub use updates::{UpdateBackend, UpdateChannel, UpdatePreview, UpdateRelease, UpdateStatus};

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

/// Composite backend interface implemented by the `app` binary crate (and test fakes)
/// by implementing each domain sub-trait: [`PlatformBackend`], [`LibraryBackend`],
/// [`SavesBackend`], [`SessionBackend`], [`UpdateBackend`], [`DiagnosticsBackend`],
/// and [`SteamosBackend`].
pub trait AppBackend:
    PlatformBackend
    + LibraryBackend
    + SavesBackend
    + SessionBackend
    + UpdateBackend
    + DiagnosticsBackend
    + SteamosBackend
    + Send
    + Sync
    + 'static
{
}

impl<T> AppBackend for T where
    T: PlatformBackend
        + LibraryBackend
        + SavesBackend
        + SessionBackend
        + UpdateBackend
        + DiagnosticsBackend
        + SteamosBackend
        + Send
        + Sync
        + 'static
{
}

/// Default no-op [`AppBackend`] for standalone unit tests.
#[derive(Default)]
pub struct NoopAppBackend;

impl PlatformBackend for NoopAppBackend {}
impl LibraryBackend for NoopAppBackend {}
impl SavesBackend for NoopAppBackend {}
impl SessionBackend for NoopAppBackend {}
impl UpdateBackend for NoopAppBackend {}
impl DiagnosticsBackend for NoopAppBackend {}
impl SteamosBackend for NoopAppBackend {}
