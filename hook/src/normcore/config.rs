//! Host configuration and SDK detection for the Normcore local LAN stand-in.
//!
//! Normcore Public targets `normcore-matcher.normcore.io:3000` (plus `*.normcore.io`
//! on TCP 443/3000). Custom Normcore Private / On-Premises matcher deployments can be
//! added via `PEERPARTY_NORMCORE_HOSTS` or
//! `%LOCALAPPDATA%\peerparty\normcore\<game>\config.json` (`{"hosts": [...]}`).

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::config::HookConfig;
use crate::util::json::Json;
use crate::util::local_store;

/// Maximum size of `config.json` read from disk.
pub const MAX_CONFIG_BYTES: usize = 64 * 1024;
/// Maximum number of custom host patterns accepted from config + env.
pub const MAX_HOSTS: usize = 64;
/// Maximum length of a single host pattern (RFC 1035 hostname cap + wildcard prefix).
const MAX_HOST_LEN: usize = 255;

/// Built-in apex and suffix covering Normcore Cloud endpoints.
const BUILTIN_APEX: &str = "normcore.io";
const BUILTIN_SUFFIX: &str = ".normcore.io";

/// Known Normcore Unity/native assembly/module prefixes beside the game executable
/// or in `*_Data/Managed` / plugin directories.
const SDK_MARKER_PREFIXES: &[&str] = &["normal.realtime", "normal.utility", "normcore", "normalvr"];

/// Normalizes a Host header or hostname: trims whitespace, strips `:port`, strips
/// trailing dots, and lowercases ASCII.
pub fn normalize_host(raw: &str) -> String {
    let trimmed = raw.trim();
    let without_port = if let Some(rest) = trimmed.strip_prefix('[') {
        rest.split(']').next().unwrap_or(trimmed)
    } else {
        trimmed.split(':').next().unwrap_or(trimmed)
    };
    without_port.trim_end_matches('.').to_ascii_lowercase()
}

/// Validates and normalizes a configured host pattern (exact hostname or `*.suffix`).
pub fn sanitize_pattern(raw: &str) -> Option<String> {
    let mut s = normalize_host(raw);
    if s.is_empty() || s.len() > MAX_HOST_LEN {
        return None;
    }
    if let Some(rest) = s.strip_prefix("*.") {
        if rest.is_empty() || rest.contains('*') || !rest.contains('.') {
            return None;
        }
        if !rest
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
        {
            return None;
        }
        s = format!("*.{rest}");
    } else {
        if s.contains('*') {
            return None;
        }
        if !s
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
        {
            return None;
        }
    }
    Some(s)
}

/// Whether `host` matches a sanitized pattern (exact or `*.suffix`).
pub fn matches_pattern(host: &str, pattern: &str) -> bool {
    if let Some(suffix) = pattern.strip_prefix("*.") {
        host.len() > suffix.len()
            && host.ends_with(suffix)
            && host.as_bytes()[host.len() - suffix.len() - 1] == b'.'
    } else {
        host == pattern
    }
}

/// Root directory for per-game Normcore storage (`config.json` and local room metadata).
pub fn storage_dir() -> PathBuf {
    HookConfig::global()
        .normcore_dir()
        .or_else(|| local_store::game_dir("normcore"))
        .unwrap_or_else(|| std::env::temp_dir().join("peerparty-normcore"))
}

/// Cached list of custom host patterns from `PEERPARTY_NORMCORE_HOSTS` and `config.json`.
pub fn custom_hosts() -> &'static [String] {
    static HOSTS: OnceLock<Vec<String>> = OnceLock::new();
    HOSTS.get_or_init(|| {
        let mut out = Vec::new();
        for raw in &HookConfig::global().sdk.normcore_hosts {
            if out.len() >= MAX_HOSTS {
                break;
            }
            if let Some(pat) = sanitize_pattern(raw)
                && !out.contains(&pat)
            {
                out.push(pat);
            }
        }
        let cfg_path = storage_dir().join("config.json");
        if let Ok(meta) = std::fs::metadata(&cfg_path)
            && meta.len() <= MAX_CONFIG_BYTES as u64
            && let Ok(text) = std::fs::read_to_string(&cfg_path)
            && let Some(parsed) = Json::parse(&text)
        {
            for item in parsed.get("hosts").as_arr() {
                if out.len() >= MAX_HOSTS {
                    break;
                }
                if let Some(raw) = item.as_str()
                    && let Some(pat) = sanitize_pattern(raw)
                    && !out.contains(&pat)
                {
                    out.push(pat);
                }
            }
        }
        out
    })
}

/// Whether `raw_host` (optional `:port`) belongs to Normcore Cloud or a configured custom host.
pub fn is_host(raw_host: &str) -> bool {
    let host = normalize_host(raw_host);
    if host.is_empty() {
        return false;
    }
    if host == BUILTIN_APEX || host.ends_with(BUILTIN_SUFFIX) {
        return true;
    }
    custom_hosts().iter().any(|pat| matches_pattern(&host, pat))
}

fn dir_has_marker(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if SDK_MARKER_PREFIXES.iter().any(|p| name.starts_with(p)) {
            return true;
        }
    }
    false
}

/// Best-effort detection of Normcore SDK assemblies next to the game executable.
pub fn sdk_detected() -> bool {
    static DETECTED: OnceLock<bool> = OnceLock::new();
    *DETECTED.get_or_init(|| {
        let Ok(exe) = std::env::current_exe() else {
            return false;
        };
        let Some(dir) = exe.parent() else {
            return false;
        };
        if dir_has_marker(dir) {
            return true;
        }
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
                if name.ends_with("_data") {
                    let managed = entry.path().join("Managed");
                    if dir_has_marker(&managed) {
                        return true;
                    }
                    let plugins = entry.path().join("Plugins");
                    if dir_has_marker(&plugins) {
                        return true;
                    }
                }
            }
        }
        false
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_builtin_and_custom_hosts() {
        assert!(is_host("normcore.io"));
        assert!(is_host("normcore-matcher.normcore.io:3000"));
        assert!(is_host("NORMCORE-MATCHER.NORMCORE.IO:443"));
        assert!(is_host("us-east.normcore.io."));
        assert!(!is_host("notnormcore.io"));
        assert!(!is_host("evil-normcore.io.example.com"));
        assert!(!is_host(""));
    }

    #[test]
    fn sanitizes_host_patterns() {
        assert_eq!(
            sanitize_pattern("*.MyMatcher.Example:3000"),
            Some("*.mymatcher.example".to_string())
        );
        assert_eq!(sanitize_pattern("bad host"), None);
        assert_eq!(sanitize_pattern("*"), None);
        assert_eq!(sanitize_pattern("*.com"), None);
        assert_eq!(sanitize_pattern("a*b.example.com"), None);
    }
}
