//! Host configuration and SDK detection for the coherence 2.x local LAN stand-in.
//!
//! coherence Cloud traffic targets `api.prod.coherence.io` (plus `*.coherence.io`
//! staging/dev/play endpoints and `/.well-known/coherence`). Custom self-hosted or
//! private deployments can be added via `PEERPARTY_COHERENCE_HOSTS` or
//! `%LOCALAPPDATA%\peerparty\coherence\<game>\config.json` (`{"hosts": [...]}`).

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

/// Built-in cloud suffix and apex host covering coherence Cloud endpoints.
const HOST_RULES: HostRules<'static> = HostRules {
    apexes: &["coherence.io"],
    suffixes: &[".coherence.io"],
    excluded: &[],
};

/// Directory holding this game's coherence config and local Cloud Storage / KV files.
pub fn store_dir() -> Option<PathBuf> {
    HookConfig::global()
        .coherence_dir()
        .or_else(|| local_store::game_dir("coherence"))
}

/// Custom hosts from `PEERPARTY_COHERENCE_HOSTS` and `config.json`, cached once per process.
pub fn custom_hosts() -> &'static [String] {
    static HOSTS: OnceLock<Vec<String>> = OnceLock::new();
    HOSTS.get_or_init(|| {
        let dir = store_dir();
        baas::load_custom_hosts(&HookConfig::global().sdk.coherence_hosts, dir.as_deref())
    })
}

/// Whether `host` belongs to coherence Cloud (built-in suffix/apex or custom hosts).
pub fn is_host_with(host: &str, custom: &[String]) -> bool {
    HOST_RULES.matches(host, custom)
}

/// Whether `host` is a coherence Cloud host for this process.
pub fn is_host(host: &str) -> bool {
    is_host_with(host, custom_hosts())
}

/// Scans the game folder (and Unity `*_Data/{Managed,Plugins}` / Godot `data_*`) for coherence SDK DLLs.
pub fn sdk_detected() -> bool {
    static DETECTED: OnceLock<bool> = OnceLock::new();
    *DETECTED.get_or_init(|| baas::exe_dir_has_sdk(DetectedSdk::Coherence))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_and_matches_builtin_and_custom_hosts() {
        let custom = parse_config_hosts(
            r#"{"hosts":["coh.example.test:443","*.private-coh.test","bad host","*.tld"]}"#,
        );
        assert_eq!(custom, ["coh.example.test", "*.private-coh.test"]);
        assert!(is_host_with("api.prod.coherence.io:443", &custom));
        assert!(is_host_with("api.dev.coherence.io", &custom));
        assert!(is_host_with("coherence.io", &custom));
        assert!(is_host_with("COH.EXAMPLE.TEST:443", &custom));
        assert!(is_host_with("eu.private-coh.test.", &custom));
        assert!(!is_host_with("private-coh.test", &custom));
        assert!(!is_host_with("notcoherence.io", &custom));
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
