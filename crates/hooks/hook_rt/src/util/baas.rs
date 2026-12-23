//! Shared host-pattern matching, bounded `config.json` loading, and SDK directory
//! marker detection used by BaaS stand-ins.

use std::path::Path;

use peerparty_protocol::detect::{DetectedSdk, classify_sdk_filename};

use crate::util::json::Json;

/// Maximum size of `config.json` read from disk.
pub const MAX_CONFIG_BYTES: usize = 64 * 1024;
/// Maximum number of custom host patterns accepted from config + env.
pub const MAX_HOSTS: usize = 64;
/// Maximum length of a single host pattern (RFC 1035 hostname cap + wildcard prefix).
pub const MAX_HOST_LEN: usize = 255;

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

/// Parses bounded custom host patterns from a `config.json` text (`{"hosts":[...]}`).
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

/// Merges custom host patterns from environment variables and `<store_dir>/config.json`.
pub fn load_custom_hosts(env_hosts: &[String], store_dir: Option<&Path>) -> Vec<String> {
    let mut hosts = Vec::new();
    for raw in env_hosts {
        if hosts.len() >= MAX_HOSTS {
            break;
        }
        if let Some(pat) = sanitize_pattern(raw)
            && !hosts.contains(&pat)
        {
            hosts.push(pat);
        }
    }
    if let Some(dir) = store_dir {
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

/// Built-in apex, subdomain suffix, and exclusion rules for a BaaS service.
#[derive(Clone, Copy, Debug)]
pub struct HostRules<'a> {
    /// Exact hostnames matched by default.
    pub apexes: &'a [&'a str],
    /// Subdomain suffixes (including the leading dot) matched by default.
    pub suffixes: &'a [&'a str],
    /// Exact or wildcard patterns excluded from the built-in match unless overridden.
    pub excluded: &'a [&'a str],
}

impl HostRules<'_> {
    /// Whether `host` matches a built-in rule (unless excluded) or any custom host pattern.
    /// Explicit custom entries override `excluded`.
    pub fn matches(&self, host: &str, custom: &[String]) -> bool {
        let h = normalize_host(host);
        if h.is_empty() {
            return false;
        }
        let builtin = self.apexes.contains(&h.as_str())
            || self
                .suffixes
                .iter()
                .any(|suf| h.len() > suf.len() && h.ends_with(suf));
        if builtin && !self.excluded.iter().any(|pat| matches_pattern(&h, pat)) {
            return true;
        }
        custom.iter().any(|p| matches_pattern(&h, p))
    }
}

fn dir_has_sdk(dir: &Path, sdk: DetectedSdk) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if classify_sdk_filename(&name.to_string_lossy()) == Some(sdk) {
            return true;
        }
    }
    false
}

/// Scans `root`, Unity `*_Data/{Managed,Plugins}`, and Godot `data_*` subfolders
/// (up to 64 direct children) for modules matching `sdk`.
pub fn dir_tree_has_sdk(root: &Path, sdk: DetectedSdk) -> bool {
    if dir_has_sdk(root, sdk) {
        return true;
    }
    let Ok(entries) = std::fs::read_dir(root) else {
        return false;
    };
    for entry in entries.flatten().take(64) {
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        let path = entry.path();
        if name.ends_with("_data") {
            if dir_has_sdk(&path.join("Managed"), sdk) || dir_has_sdk(&path.join("Plugins"), sdk) {
                return true;
            }
        } else if name.starts_with("data_") && dir_has_sdk(&path, sdk) {
            return true;
        }
    }
    false
}

/// Checks whether the current executable's folder tree contains modules for `sdk`.
pub fn exe_dir_has_sdk(sdk: DetectedSdk) -> bool {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| dir_tree_has_sdk(d, sdk)))
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_rules_match_apex_suffix_exclusion_and_custom_override() {
        let rules = HostRules {
            apexes: &["example.io"],
            suffixes: &[".example.io"],
            excluded: &["telemetry.example.io", "*.telemetry.example.io"],
        };
        let custom = parse_config_hosts(
            r#"{"hosts":["telemetry.example.io","*.private.test:443","bad host","*.tld"]}"#,
        );
        assert_eq!(custom, ["telemetry.example.io", "*.private.test"]);
        assert!(rules.matches("EXAMPLE.IO:443", &[]));
        assert!(rules.matches("api.example.io.", &[]));
        assert!(!rules.matches("telemetry.example.io", &[]));
        assert!(!rules.matches("sub.telemetry.example.io", &[]));
        assert!(rules.matches("telemetry.example.io", &custom));
        assert!(!rules.matches("sub.telemetry.example.io", &custom));
        assert!(rules.matches("eu.private.test", &custom));
        assert!(!rules.matches("private.test", &custom));
    }

    #[test]
    fn parse_config_hosts_rejects_oversized_and_malformed_input() {
        let huge = format!(r#"{{"hosts":["{}"]}}"#, "a".repeat(MAX_CONFIG_BYTES + 16));
        assert!(parse_config_hosts(&huge).is_empty());
        assert!(parse_config_hosts("not json").is_empty());
        assert_eq!(sanitize_pattern(""), None);
        assert_eq!(sanitize_pattern("*.bad.*.host"), None);
        assert_eq!(sanitize_pattern("bad/path.test"), None);
    }

    #[test]
    fn dir_tree_has_sdk_checks_root_unity_and_godot_layouts() {
        let base =
            std::env::temp_dir().join(format!("peerparty-baas-detect-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        assert!(!dir_tree_has_sdk(&base, DetectedSdk::Nakama));

        let managed = base.join("Game_Data").join("Managed");
        std::fs::create_dir_all(&managed).unwrap();
        std::fs::write(managed.join("Nakama.dll"), b"").unwrap();
        assert!(dir_tree_has_sdk(&base, DetectedSdk::Nakama));

        let _ = std::fs::remove_dir_all(&base);
        let plugins = base.join("Game_Data").join("Plugins");
        std::fs::create_dir_all(&plugins).unwrap();
        std::fs::write(plugins.join("normcore.dll"), b"").unwrap();
        assert!(dir_tree_has_sdk(&base, DetectedSdk::Normcore));

        let _ = std::fs::remove_dir_all(&base);
        let godot = base.join("data_Sample_windows_x86_64");
        std::fs::create_dir_all(&godot).unwrap();
        std::fs::write(godot.join("Nakama.dll"), b"").unwrap();
        assert!(dir_tree_has_sdk(&base, DetectedSdk::Nakama));

        let _ = std::fs::remove_dir_all(&base);
    }
}
