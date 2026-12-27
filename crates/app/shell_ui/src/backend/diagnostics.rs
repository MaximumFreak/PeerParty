//! Diagnostic log uploads and post-run failure analysis.

use std::path::Path;
use std::time::{Duration, SystemTime};

use peerparty_sys::diagnostics::RunDiagnosis;

/// Current state of the diagnostic log upload flow.
#[derive(Clone, Debug)]
pub enum LogUploadStatus {
    /// No upload in progress.
    Idle,
    /// Requesting a device-authorization code.
    RequestingCode,
    /// Waiting for the user to authorize via browser.
    AwaitingAuth {
        /// One-time device code to enter.
        user_code: String,
        /// Verification URL.
        verification_uri: String,
    },
    /// Uploading collected log files.
    Uploading {
        /// Number of files being uploaded.
        file_count: usize,
    },
    /// Upload completed successfully.
    Done {
        /// URL of the created gist.
        gist_url: String,
        /// URL of the filed issue.
        issue_url: String,
        /// Number of uploaded files.
        file_count: usize,
    },
    /// Upload failed with an error message.
    Failed(String),
}

/// Parameters for [`DiagnosticsBackend::analyze_run_logs`].
#[derive(Clone, Copy)]
pub struct RunLogAnalysisRequest<'a> {
    /// Path to the game executable.
    pub exe: &'a Path,
    /// Wall-clock start time of the session.
    pub started: SystemTime,
    /// Total duration of the session.
    pub dur: Duration,
    /// Exit code reported by the game process, if available.
    pub code: Option<i32>,
    /// Captured stderr output.
    pub stderr: &'a str,
    /// Whether official-server mode was enabled.
    pub official_servers: bool,
    /// Whether the user closed the session manually.
    pub user_closed: bool,
}

/// Backend operations for diagnostic log uploading and post-run analysis.
pub trait DiagnosticsBackend: Send + Sync + 'static {
    /// Returns the current diagnostic log upload status.
    fn log_upload_status(&self) -> Option<LogUploadStatus> {
        None
    }
    /// Returns `true` if a log-upload authorization token is saved.
    fn log_upload_has_saved_token(&self) -> bool {
        false
    }
    /// Returns the number of recent logs eligible for upload.
    fn log_upload_recent_count(&self) -> usize {
        0
    }
    /// Starts the diagnostic log upload flow.
    fn start_log_upload(&self, _wake: Box<dyn Fn() + Send + Sync>) {}
    /// Cancels an in-progress diagnostic log upload.
    fn cancel_log_upload(&self) {}
    /// Clears the saved authorization token for log uploads.
    fn sign_out_log_upload(&self) {}

    /// Analyzes logs from a finished run to produce an optional diagnosis.
    fn analyze_run_logs(&self, _req: RunLogAnalysisRequest<'_>) -> Option<RunDiagnosis> {
        None
    }
}
