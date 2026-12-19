//! Host configuration and SDK detection for the Pragma Engine local LAN stand-in.
//!
//! Pragma Engine cloud traffic targets `pragma.gg`, `*.pragma.gg`,
//! `pragmaplatform.com`, and `*.pragmaplatform.com`. Custom self-hosted or studio
//! deployments can be added via `PEERPARTY_PRAGMA_HOSTS` or
//! `%LOCALAPPDATA%\peerparty\pragma\<game>\config.json` (`{"hosts": [...]}`).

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

/// Built-in cloud apexes and suffixes covering Pragma Engine endpoints.
const BUILTIN_APEXES: &[&str] = &["pragma.gg", "pragmaplatform.com"];
const BUILTIN_SUFFIXES: &[&str] = &[".pragma.gg", ".pragmaplatform.com"];

/// Known Pragma Engine Unreal/Unity/C++ SDK module prefixes beside the game
/// executable or in `*_Data/Managed` / Unreal plugin binaries.
const SDK_MARKER_PREFIXES: &[&str] = &[
    "pragmasdk",
    "pragma.core",
    "pragma.runtime",
    "pragmaruntime",
    "unrealeditor-pragmasdk",
    "pragmasdkaux",
    "pragmacore",
];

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

/// Parses bounded custom host patterns from a `config.json` text.
pub fn parse_config_hosts(text: &str) -> Vec<String> {
    if text.len() > MAX_CONFIG_BYTES {
        return Vec::new();
    }
    let Some(root) = Json::parse(text) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in root.get("hosts").as_arr() {
        if let Some(raw) = item.as_str()
            && let Some(pat) = sanitize_pattern(raw)
            && !out.contains(&pat)
        {
            out.push(pat);
            if out.len() >= MAX_HOSTS {
                break;
            }
        }
    }
    out
}

/// Root directory for per-game Pragma storage (`config.json`, player data).
pub fn storage_dir() -> PathBuf {
    HookConfig::global()
        .pragma_dir()
        .or_else(|| local_store::game_dir("pragma"))
        .unwrap_or_else(|| std::env::temp_dir().join("peerparty-pragma"))
}

/// Cached list of custom host patterns from `PEERPARTY_PRAGMA_HOSTS` and `config.json`.
pub fn custom_hosts() -> &'static [String] {
    static HOSTS: OnceLock<Vec<String>> = OnceLock::new();
    HOSTS.get_or_init(|| {
        let mut out = Vec::new();
        for raw in &HookConfig::global().sdk.pragma_hosts {
            if let Some(pat) = sanitize_pattern(raw)
                && !out.contains(&pat)
                && out.len() < MAX_HOSTS
            {
                out.push(pat);
            }
        }
        let cfg_path = storage_dir().join("config.json");
        if let Ok(meta) = std::fs::metadata(&cfg_path)
            && meta.len() <= MAX_CONFIG_BYTES as u64
            && let Ok(text) = std::fs::read_to_string(&cfg_path)
        {
            for pat in parse_config_hosts(&text) {
                if !out.contains(&pat) && out.len() < MAX_HOSTS {
                    out.push(pat);
                }
            }
        }
        out
    })
}

/// Whether `host` belongs to Pragma Engine cloud (`pragma.gg`, `*.pragma.gg`,
/// `pragmaplatform.com`, `*.pragmaplatform.com`) or a configured custom deployment.
pub fn is_host(host: &str) -> bool {
    let norm = normalize_host(host);
    if norm.is_empty() {
        return false;
    }
    if BUILTIN_APEXES.contains(&norm.as_str()) || BUILTIN_SUFFIXES.iter().any(|s| norm.ends_with(s))
    {
        return true;
    }
    custom_hosts().iter().any(|pat| matches_pattern(&norm, pat))
        || crate::https::learn::is_learned("pragma", &norm)
}

fn dir_has_sdk_marker(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten().take(256) {
        let name = entry.file_name();
        let lower = name.to_string_lossy().to_ascii_lowercase();
        if SDK_MARKER_PREFIXES.iter().any(|p| lower.starts_with(p)) {
            return true;
        }
    }
    false
}

/// Checks whether Pragma SDK assemblies/modules exist beside the running game executable.
pub fn sdk_detected() -> bool {
    static DETECTED: OnceLock<bool> = OnceLock::new();
    *DETECTED.get_or_init(|| {
        let Ok(exe) = std::env::current_exe() else {
            return false;
        };
        let Some(root) = exe.parent() else {
            return false;
        };
        if dir_has_sdk_marker(root) {
            return true;
        }
        let Ok(entries) = std::fs::read_dir(root) else {
            return false;
        };
        for entry in entries.flatten().take(64) {
            let name = entry.file_name();
            let lower = name.to_string_lossy().to_ascii_lowercase();
            if lower.ends_with("_data") && dir_has_sdk_marker(&entry.path().join("Managed")) {
                return true;
            }
        }
        false
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_builtin_pragma_hosts() {
        assert!(is_host("pragma.gg"));
        assert!(is_host("api.pragma.gg"));
        assert!(is_host("SOCIAL.PRAGMA.GG:10000"));
        assert!(is_host("pragmaplatform.com."));
        assert!(is_host("game.pragmaplatform.com:10100"));
        assert!(!is_host("notpragma.gg"));
        assert!(!is_host("notpragmaplatform.com"));
        assert!(!is_host("example.org"));
    }

    #[test]
    fn sanitizes_and_matches_custom_patterns() {
        assert_eq!(
            sanitize_pattern(" *.Pragma.Local:10000 "),
            Some("*.pragma.local".to_string())
        );
        assert_eq!(sanitize_pattern("*"), None);
        assert_eq!(sanitize_pattern("*.localhost"), None);
        assert_eq!(sanitize_pattern("bad host"), None);
        assert!(matches_pattern("social.pragma.local", "*.pragma.local"));
        assert!(!matches_pattern("pragma.local", "*.pragma.local"));
    }

    #[test]
    fn parses_config_hosts_with_bounds() {
        let hosts =
            parse_config_hosts(r#"{"hosts":["api.custom.test","*.pragma.lan","bad host"]}"#);
        assert_eq!(hosts, vec!["api.custom.test", "*.pragma.lan"]);

        let oversized = " ".repeat(MAX_CONFIG_BYTES + 1);
        assert!(parse_config_hosts(&oversized).is_empty());

        let many: Vec<String> = (0..(MAX_HOSTS + 10))
            .map(|i| format!("\"h{i}.pragma.test\""))
            .collect();
        let json = format!(r#"{{"hosts":[{}]}}"#, many.join(","));
        assert_eq!(parse_config_hosts(&json).len(), MAX_HOSTS);
    }
}
