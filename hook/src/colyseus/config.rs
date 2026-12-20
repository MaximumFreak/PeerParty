//! Host configuration and SDK detection for the Colyseus local LAN stand-in.
//!
//! Colyseus Cloud and Tunnel traffic targets `*.colyseus.cloud` and
//! `*.colyseus.dev`. Self-hosted game servers can be added via
//! `PEERPARTY_COLYSEUS_HOSTS` or
//! `%LOCALAPPDATA%\peerparty\colyseus\<game>\config.json` (`{"hosts": [...]}`).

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

/// Built-in Colyseus Cloud & Tunnel apex hosts and suffixes.
const BUILTIN_HOSTS: &[(&str, &str)] = &[
    ("colyseus.cloud", ".colyseus.cloud"),
    ("colyseus.dev", ".colyseus.dev"),
];

/// Known Colyseus Unity/.NET SDK assembly prefixes beside the game executable or in
/// `*_Data/Managed`.
const SDK_MARKER_PREFIXES: &[&str] = &["colyseus"];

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
    out
}

/// Directory holding this game's Colyseus config.
pub fn store_dir() -> Option<PathBuf> {
    HookConfig::global()
        .colyseus_dir()
        .or_else(|| local_store::game_dir("colyseus"))
}

fn load_custom_hosts() -> Vec<String> {
    let mut hosts = Vec::new();
    for raw in &HookConfig::global().sdk.colyseus_hosts {
        if hosts.len() >= MAX_HOSTS {
            break;
        }
        if let Some(pat) = sanitize_pattern(raw)
            && !hosts.contains(&pat)
        {
            hosts.push(pat);
        }
    }
    if let Some(dir) = store_dir() {
        let path = dir.join("config.json");
        if let Ok(meta) = std::fs::metadata(&path)
            && meta.len() <= MAX_CONFIG_BYTES as u64
            && let Ok(text) = std::fs::read_to_string(&path)
        {
            for pat in parse_config_hosts(&text) {
                if hosts.len() >= MAX_HOSTS {
                    break;
                }
                if !hosts.contains(&pat) {
                    hosts.push(pat);
                }
            }
        }
    }
    hosts
}

/// Custom hosts from `PEERPARTY_COLYSEUS_HOSTS` and `config.json`, cached once per process.
pub fn custom_hosts() -> &'static [String] {
    static HOSTS: OnceLock<Vec<String>> = OnceLock::new();
    HOSTS.get_or_init(load_custom_hosts)
}

/// Whether `host` belongs to Colyseus Cloud/Tunnel or configured custom hosts.
pub fn is_host_with(host: &str, custom: &[String]) -> bool {
    let h = normalize_host(host);
    if h.is_empty() {
        return false;
    }
    for (apex, suffix) in BUILTIN_HOSTS {
        if h == *apex || (h.len() > suffix.len() && h.ends_with(suffix)) {
            return true;
        }
    }
    custom.iter().any(|p| matches_pattern(&h, p))
}

/// Whether `host` is a Colyseus host for this process.
pub fn is_host(host: &str) -> bool {
    is_host_with(host, custom_hosts()) || crate::https::learn::is_learned("colyseus", host)
}

fn dir_has_sdk_marker(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if name.ends_with(".dll") && SDK_MARKER_PREFIXES.iter().any(|p| name.starts_with(p)) {
            return true;
        }
    }
    false
}

fn electron_package_has_colyseus(dir: &Path) -> bool {
    let pkg = dir.join("resources").join("app").join("package.json");
    let Ok(meta) = std::fs::metadata(&pkg) else {
        return false;
    };
    if meta.len() > MAX_CONFIG_BYTES as u64 {
        return false;
    }
    let Ok(text) = std::fs::read_to_string(&pkg) else {
        return false;
    };
    text.to_ascii_lowercase().contains("colyseus")
}

/// Scans the game folder (Unity `*_Data/Managed` or Electron `resources/app/package.json`)
/// for Colyseus SDK markers.
pub fn sdk_detected() -> bool {
    static DETECTED: OnceLock<bool> = OnceLock::new();
    *DETECTED.get_or_init(|| {
        let Ok(exe) = std::env::current_exe() else {
            return false;
        };
        let Some(dir) = exe.parent() else {
            return false;
        };
        if dir_has_sdk_marker(dir) || electron_package_has_colyseus(dir) {
            return true;
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            return false;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if name.ends_with("_data") {
                let managed = entry.path().join("Managed");
                if dir_has_sdk_marker(&managed) {
                    return true;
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
        let custom = parse_config_hosts(
            r#"{"hosts":["game.example.test:2567","*.coly-self.test","bad host","*.tld"]}"#,
        );
        assert_eq!(custom, ["game.example.test", "*.coly-self.test"]);
        assert!(is_host_with("us-east.colyseus.cloud:443", &custom));
        assert!(is_host_with("mygame.play.colyseus.dev", &custom));
        assert!(is_host_with("colyseus.cloud", &custom));
        assert!(is_host_with("GAME.EXAMPLE.TEST:2567", &custom));
        assert!(is_host_with("eu.coly-self.test.", &custom));
        assert!(!is_host_with("coly-self.test", &custom));
        assert!(!is_host_with("notcolyseus.cloud", &custom));
        assert!(!is_host_with("www.example.com", &custom));
    }

    #[test]
    fn rejects_malformed_or_oversized_config() {
        let huge = format!(r#"{{"hosts":["{}"]}}"#, "a".repeat(MAX_CONFIG_BYTES + 16));
        assert!(parse_config_hosts(&huge).is_empty());
        assert!(parse_config_hosts("not json").is_empty());
        assert_eq!(sanitize_pattern(""), None);
        assert_eq!(sanitize_pattern("*.bad.*.host"), None);
        assert_eq!(sanitize_pattern("bad/path.test"), None);
    }

    #[test]
    fn detects_colyseus_in_electron_package_json() {
        let base = std::env::temp_dir().join(format!(
            "peerparty_colyseus_electron_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        assert!(!electron_package_has_colyseus(&base));

        let app_dir = base.join("resources").join("app");
        std::fs::create_dir_all(&app_dir).expect("create app dir");
        let pkg = app_dir.join("package.json");

        std::fs::write(&pkg, r#"{"dependencies":{"other":"1.0.0"}}"#).expect("write pkg");
        assert!(!electron_package_has_colyseus(&base));

        std::fs::write(&pkg, r#"{"dependencies":{"Colyseus.js":"0.15.0"}}"#).expect("write pkg");
        assert!(electron_package_has_colyseus(&base));

        let oversized = " ".repeat(MAX_CONFIG_BYTES + 1) + "colyseus";
        std::fs::write(&pkg, oversized).expect("write oversized pkg");
        assert!(!electron_package_has_colyseus(&base));

        let _ = std::fs::remove_dir_all(&base);
    }
}
