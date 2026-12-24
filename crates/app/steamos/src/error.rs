//! Error types for SteamOS self-installation and binary synchronization.

use std::path::Path;

use crate::vdf::VdfError;

/// Error returned during SteamOS self-installation or binary synchronization.
#[derive(Debug, thiserror::Error)]
pub enum SteamosError {
    /// Failed to parse or update binary `shortcuts.vdf`.
    #[error(transparent)]
    Vdf(#[from] VdfError),
    /// Generic filesystem I/O error at `path`.
    #[error("{path}: {source}")]
    Io {
        /// Filesystem path involved in the failed operation.
        path: String,
        /// Underlying OS I/O error.
        #[source]
        source: std::io::Error,
    },
    /// Failed copying a binary or asset from `src` to `dst`.
    #[error("copy {src} -> {dst}: {source}")]
    Copy {
        /// Source file path.
        src: String,
        /// Destination file path.
        dst: String,
        /// Underlying OS I/O error.
        #[source]
        source: std::io::Error,
    },
    /// Failed atomically renaming a staged file into `path`.
    #[error("install {path}: {source}")]
    Install {
        /// Target installation path.
        path: String,
        /// Underlying OS I/O error.
        #[source]
        source: std::io::Error,
    },
    /// Failed creating the user-local symlink at `path`.
    #[error("symlink {path}: {source}")]
    Symlink {
        /// Symlink path that could not be created.
        path: String,
        /// Underlying OS I/O error.
        #[source]
        source: std::io::Error,
    },
    /// Failed encoding or saving generated PNG artwork to `path`.
    #[error("{path}: {source}")]
    Image {
        /// Destination image path.
        path: String,
        /// Underlying image encoding error.
        #[source]
        source: image::ImageError,
    },
    /// `HOME` environment variable was not set.
    #[error("HOME is not set")]
    HomeNotSet,
    /// Could not determine the running executable path.
    #[error("current_exe: {0}")]
    CurrentExe(#[source] std::io::Error),
    /// Operation is unsupported on this OS platform.
    #[error("SteamOS Gaming Mode installation is only available on Linux/SteamOS")]
    UnsupportedPlatform,
}

impl SteamosError {
    pub(crate) fn io(path: &Path, source: std::io::Error) -> Self {
        Self::Io {
            path: path.display().to_string(),
            source,
        }
    }
}
