//! Self-update checks/downloads/installs and redacted Gist log upload
//! helpers for [`super::AppBackendImpl`].

use std::path::Path;
use std::sync::Mutex;

use peerparty_shell_ui::backend::{LogUploadStatus, UpdateChannel, UpdateRelease, UpdateStatus};

fn map_release(
    last_release: &Mutex<Option<crate::update::Release>>,
    r: &crate::update::Release,
) -> UpdateRelease {
    *last_release.lock().unwrap_or_else(|e| e.into_inner()) = Some(r.clone());
    UpdateRelease {
        version: r.version.clone(),
        tag: if r.version.starts_with("nightly") {
            r.version.clone()
        } else {
            format!("v{}", r.version)
        },
        url: r.page.clone(),
        notes: r.why.clone().unwrap_or_default(),
        asset_url: None,
        asset_name: None,
        asset_size: None,
        sha256: None,
        prerelease: r.version.contains('-'),
        installable: r.installable(),
    }
}

fn resolve_release(
    last_release: &Mutex<Option<crate::update::Release>>,
    release: &UpdateRelease,
) -> Option<crate::update::Release> {
    let guard = last_release.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .as_ref()
        .filter(|r| r.version == release.version)
        .cloned()
        .or_else(|| {
            if let Some(crate::update::Status::Available(r))
            | Some(crate::update::Status::Downloading(r, ..))
            | Some(crate::update::Status::Ready(r, _)) = crate::update::status()
                && r.version == release.version
            {
                return Some(r);
            }
            None
        })
}

pub(super) fn update_status(
    last_release: &Mutex<Option<crate::update::Release>>,
) -> Option<UpdateStatus> {
    crate::update::status().map(|s| match s {
        crate::update::Status::Checking => UpdateStatus::Checking,
        crate::update::Status::UpToDate => UpdateStatus::UpToDate,
        crate::update::Status::Available(r) => {
            UpdateStatus::Available(map_release(last_release, &r))
        }
        crate::update::Status::Downloading(r, got, total) => {
            UpdateStatus::Downloading(map_release(last_release, &r), got, total)
        }
        crate::update::Status::Ready(r, path) => {
            UpdateStatus::Ready(map_release(last_release, &r), path)
        }
        crate::update::Status::Restarting => UpdateStatus::Restarting,
        crate::update::Status::Failed(why) => UpdateStatus::Failed(why),
    })
}

pub(super) fn update_available(
    last_release: &Mutex<Option<crate::update::Release>>,
) -> Option<UpdateRelease> {
    crate::update::available().map(|r| map_release(last_release, &r))
}

pub(super) fn update_busy() -> bool {
    crate::update::busy()
}

pub(super) fn update_in_addon() -> bool {
    crate::update::in_addon()
}

pub(super) fn update_now_secs() -> u64 {
    peerparty_rt::os::now_unix_secs()
}

pub(super) fn update_every_secs() -> u64 {
    crate::update::EVERY.as_secs()
}

pub(super) fn update_check(channel: UpdateChannel, wake: Box<dyn Fn() + Send + Sync>) {
    crate::update::check_in_background(channel, wake);
}

pub(super) fn update_download(
    last_release: &Mutex<Option<crate::update::Release>>,
    release: &UpdateRelease,
    wake: Box<dyn Fn() + Send + Sync>,
) {
    if let Some(r) = resolve_release(last_release, release) {
        crate::update::download(r, wake);
    } else {
        let msg = format!(
            "update download skipped: release {} is no longer available",
            release.version
        );
        crate::launch::shell_note(&msg);
        crate::update::report_failed(msg);
        wake();
    }
}

pub(super) fn update_install(
    last_release: &Mutex<Option<crate::update::Release>>,
    release: &UpdateRelease,
    path: &Path,
) -> bool {
    let Some(r) = resolve_release(last_release, release) else {
        return false;
    };
    crate::update::install(r, path.to_path_buf())
}

pub(super) fn update_cancel() {
    crate::update::cancel();
}

pub(super) fn update_reset() {
    crate::update::reset();
}

pub(super) fn log_upload_status() -> Option<LogUploadStatus> {
    crate::log_upload::status().map(|s| match s {
        crate::log_upload::Status::RequestingCode => LogUploadStatus::RequestingCode,
        crate::log_upload::Status::AwaitingAuth {
            user_code,
            verification_uri,
        } => LogUploadStatus::AwaitingAuth {
            user_code,
            verification_uri,
        },
        crate::log_upload::Status::Uploading { file_count } => {
            LogUploadStatus::Uploading { file_count }
        }
        crate::log_upload::Status::Done {
            gist_url,
            issue_url,
            file_count,
        } => LogUploadStatus::Done {
            gist_url,
            issue_url,
            file_count,
        },
        crate::log_upload::Status::Failed(e) => LogUploadStatus::Failed(e),
    })
}

pub(super) fn log_upload_has_saved_token() -> bool {
    crate::log_upload::has_saved_token()
}

pub(super) fn log_upload_recent_count() -> usize {
    crate::log_upload::recent_log_count()
}

pub(super) fn start_log_upload(wake: Box<dyn Fn() + Send + Sync>) {
    crate::log_upload::start_in_background(wake);
}

pub(super) fn cancel_log_upload() {
    crate::log_upload::cancel();
}

pub(super) fn sign_out_log_upload() {
    crate::log_upload::forget_saved_token();
}
