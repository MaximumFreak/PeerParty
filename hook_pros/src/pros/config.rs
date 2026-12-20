//! Host configuration and SDK detection for the Prism Ray Online Services (PROS / Hydra) stand-in.
//!
//! PROS / Hydra titles bootstrap against `global-eds.prismray.io` and route gRPC and Push
//! WebSocket traffic across `*.prismray.io` and `*.hydrapi.net`. Custom deployments can be
//! added via `PEERPARTY_PROS_HOSTS` or `%LOCALAPPDATA%\peerparty\pros\<game>\config.json`
//! (`{"hosts": [...]}`).

use std::path::PathBuf;
use std::sync::OnceLock;

use peerparty_protocol::detect::DetectedSdk;

use crate::config::HookConfig;
use crate::util::baas::{self, HostRules};
use crate::util::local_store;

pub use crate::util::baas::{
    MAX_CONFIG_BYTES, MAX_HOSTS, matches_pattern, normalize_host, parse_config_hosts,
    sanitize_pattern,
};

/// Built-in cloud suffixes covering PROS and Hydra 5 endpoints (bare apexes do not match).
const HOST_RULES: HostRules<'static> = HostRules {
    apexes: &[],
    suffixes: &[".prismray.io", ".hydrapi.net"],
    excluded: &[],
};

/// Directory holding this game's PROS config and local storage.
pub fn store_dir() -> Option<PathBuf> {
    HookConfig::global()
        .pros_dir()
        .or_else(|| local_store::game_dir("pros"))
}

/// Custom hosts from `PEERPARTY_PROS_HOSTS` and `config.json`, cached once per process.
pub fn custom_hosts() -> &'static [String] {
    static HOSTS: OnceLock<Vec<String>> = OnceLock::new();
    HOSTS.get_or_init(|| {
        let dir = store_dir();
        baas::load_custom_hosts(&HookConfig::global().sdk.pros_hosts, dir.as_deref())
    })
}

/// Whether `host` belongs to a PROS / Hydra service (built-in suffix or custom hosts).
pub fn is_host_with(host: &str, custom: &[String]) -> bool {
    HOST_RULES.matches(host, custom)
}

/// Whether `host` is a PROS / Hydra host for this process.
pub fn is_host(host: &str) -> bool {
    is_host_with(host, custom_hosts())
}

/// Scans the game folder (and Unity `*_Data/Managed` if present) for PROS / Hydra SDK DLLs.
pub fn sdk_detected() -> bool {
    static DETECTED: OnceLock<bool> = OnceLock::new();
    *DETECTED.get_or_init(|| baas::exe_dir_has_sdk(DetectedSdk::Pros))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_and_matches_builtin_and_custom_hosts() {
        let custom = parse_config_hosts(
            r#"{"hosts":["pros.example.test:443","*.private-pros.test","bad host","*.tld"]}"#,
        );
        assert_eq!(custom, ["pros.example.test", "*.private-pros.test"]);
        assert!(is_host_with("global-eds.prismray.io:443", &custom));
        assert!(is_host_with("local.prismray.io", &custom));
        assert!(is_host_with("eu-west.hydrapi.net:443", &custom));
        assert!(!is_host_with("prismray.io", &custom));
        assert!(!is_host_with("hydrapi.net", &custom));
        assert!(is_host_with("PROS.EXAMPLE.TEST:443", &custom));
        assert!(is_host_with("eu.private-pros.test.", &custom));
        assert!(!is_host_with("private-pros.test", &custom));
        assert!(!is_host_with("www.example.com", &custom));
    }

    #[test]
    fn rejects_oversized_or_malformed_config() {
        let huge = format!(r#"{{"hosts":["{}"]}}"#, "a".repeat(MAX_CONFIG_BYTES + 16));
        assert!(parse_config_hosts(&huge).is_empty());
        assert!(parse_config_hosts("not json").is_empty());
        assert_eq!(sanitize_pattern(""), None);
        assert_eq!(sanitize_pattern("*.bad.*.host"), None);
        assert_eq!(sanitize_pattern("bad/path.test"), None);
    }
}
