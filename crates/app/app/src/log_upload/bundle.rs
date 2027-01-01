//! Redacted log-bundle collection, tail truncation, and system-info manifest generation.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::backend::http;

/// Error returned while bundling logs or talking to GitHub during log upload.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct LogUploadError(pub String);

impl From<http::HttpError> for LogUploadError {
    fn from(e: http::HttpError) -> Self {
        Self(e.to_string())
    }
}

const BUILD_SHA: &str = env!("PEERPARTY_BUILD_SHA");
const MAX_FILES: usize = 12;
const MAX_FILE_BYTES: usize = 384 * 1024;
const MAX_TOTAL_BYTES: usize = 1536 * 1024;

pub(super) struct LogBundle {
    pub(super) files: BTreeMap<String, String>,
    pub(super) log_count: usize,
}

pub(super) fn collect_log_paths(log_dir: &Path) -> Vec<(PathBuf, SystemTime, u64)> {
    let Ok(entries) = fs::read_dir(log_dir) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("log") {
            continue;
        }
        if !entry.file_type().is_ok_and(|t| t.is_file()) {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        if meta.len() == 0 {
            continue;
        }
        let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        found.push((path, mtime, meta.len()));
    }
    found.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.0.cmp(&a.0)));
    found.truncate(MAX_FILES);
    found
}

pub(super) fn build_bundle(log_dir: &Path) -> Result<LogBundle, LogUploadError> {
    let paths = collect_log_paths(log_dir);
    if paths.is_empty() {
        return Err(LogUploadError(
            "No PeerParty log files found yet. Launch a game through PeerParty first.".into(),
        ));
    }

    let mut files = BTreeMap::new();
    let mut total = 0usize;
    let mut manifest = Vec::with_capacity(paths.len());

    for (path, _, orig_len) in &paths {
        if total >= MAX_TOTAL_BYTES {
            break;
        }
        let remaining = (MAX_TOTAL_BYTES - total).min(MAX_FILE_BYTES);
        let Ok((bytes, truncated)) = read_tail(path, remaining) else {
            continue;
        };
        let slice = if truncated {
            // Advance to the next newline so we don't split a UTF-8 sequence or line mid-way;
            // drop the entire tail when no newline is present.
            let nl = bytes
                .iter()
                .position(|&b| b == b'\n')
                .map_or(bytes.len(), |i| i + 1);
            bytes.get(nl..).unwrap_or_default()
        } else {
            bytes.as_slice()
        };

        let raw_text = String::from_utf8_lossy(slice);
        if raw_text.trim().is_empty() {
            continue;
        }
        let mut redacted = String::with_capacity(raw_text.len() + 64);
        if truncated {
            redacted.push_str("[... earlier lines truncated to fit upload limit ...]\n");
        }
        for line in raw_text.lines() {
            redacted.push_str(&peerparty_core::redact::log_line(line));
            redacted.push('\n');
        }

        let name = safe_gist_filename(path, &files);
        total += redacted.len();
        manifest.push(format!(
            "- {name} ({orig_len} bytes{})",
            if truncated { ", tail" } else { "" }
        ));
        files.insert(name, redacted);
    }

    let log_count = files.len();
    if log_count == 0 {
        return Err(LogUploadError(
            "Could not read any non-empty PeerParty log files.".into(),
        ));
    }

    files.insert("00-system-info.txt".into(), system_info_text(&manifest));
    Ok(LogBundle { files, log_count })
}

fn read_tail(path: &Path, max_bytes: usize) -> std::io::Result<(Vec<u8>, bool)> {
    use std::io::{Read, Seek, SeekFrom};

    #[cfg(unix)]
    let mut f = {
        use std::os::unix::fs::OpenOptionsExt;
        fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)?
    };
    #[cfg(not(unix))]
    let mut f = fs::File::open(path)?;
    let len = f.metadata()?.len();
    let cap = max_bytes as u64;
    if len > cap {
        f.seek(SeekFrom::End(-(cap as i64)))?;
        let mut buf = Vec::with_capacity(max_bytes);
        f.take(cap).read_to_end(&mut buf)?;
        Ok((buf, true))
    } else {
        let mut buf = Vec::with_capacity(len as usize);
        f.take(cap).read_to_end(&mut buf)?;
        Ok((buf, false))
    }
}

fn safe_gist_filename(path: &Path, existing: &BTreeMap<String, String>) -> String {
    let raw = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("peerparty.log");
    let redacted = peerparty_core::redact::log_line(raw);
    let base: String = redacted
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let base = if base.is_empty() {
        "peerparty.log".to_string()
    } else {
        base
    };
    if !existing.contains_key(&base) {
        return base;
    }
    for i in 2..=99 {
        let candidate = format!("{i}-{base}");
        if !existing.contains_key(&candidate) {
            return candidate;
        }
    }
    format!("extra-{base}")
}

fn system_info_text(manifest: &[String]) -> String {
    use std::fmt::Write as _;

    let mut out = String::new();
    if crate::update::is_nightly_build() {
        let _ = writeln!(
            out,
            "PeerParty: {} (base v{})",
            crate::update::current_version_tag(),
            env!("CARGO_PKG_VERSION")
        );
    } else {
        let sha = if BUILD_SHA.is_empty() {
            "dev"
        } else {
            BUILD_SHA
                .char_indices()
                .nth(7)
                .map_or(BUILD_SHA, |(i, _)| BUILD_SHA.get(..i).unwrap_or(BUILD_SHA))
        };
        let _ = writeln!(
            out,
            "PeerParty: {} ({sha})",
            crate::update::current_version_tag()
        );
    }
    let _ = writeln!(
        out,
        "OS: {}/{}",
        std::env::consts::OS,
        std::env::consts::ARCH
    );
    #[cfg(target_os = "linux")]
    {
        if let Ok(os_release) = fs::read_to_string("/etc/os-release") {
            for key in ["PRETTY_NAME=", "VERSION_ID="] {
                if let Some(raw_val) = os_release.lines().find_map(|l| l.strip_prefix(key)) {
                    let val = raw_val.trim().trim_matches('"');
                    let label = if key.starts_with("PRETTY") {
                        "Distro"
                    } else {
                        "Distro Version"
                    };
                    let _ = writeln!(out, "{label}: {}", peerparty_core::redact::log_line(val));
                }
            }
        }
        let gaming = crate::backend::linux::display::in_gamescope();
        let _ = writeln!(
            out,
            "SteamOS Gaming Mode: {}",
            if gaming { "yes" } else { "no" }
        );
    }
    out.push_str("\nAttached logs:\n");
    for item in manifest {
        out.push_str(item);
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncated_single_line_without_newline_is_dropped() {
        let dir = std::env::temp_dir().join(format!(
            "peerparty-bundle-single-line-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");

        let single = "a".repeat(MAX_FILE_BYTES + 128);
        fs::write(dir.join("single.log"), &single).expect("write single.log");
        assert!(
            build_bundle(&dir).is_err(),
            "single truncated line without newline should be dropped"
        );

        fs::write(dir.join("good.log"), "hello\n").expect("write good.log");
        let bundle = build_bundle(&dir).expect("bundle with good.log");
        let _ = fs::remove_dir_all(&dir);

        assert_eq!(bundle.log_count, 1);
        assert!(bundle.files.contains_key("good.log"));
        assert!(!bundle.files.contains_key("single.log"));
    }
}
