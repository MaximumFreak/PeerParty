//! Host configuration and SDK detection for the Beamable local LAN stand-in.
//!
//! Beamable Cloud traffic targets `api.beamable.com` (plus `*.beamable.com`
//! staging/dev/websocket endpoints). Custom self-hosted or private deployments can
//! be added via `PEERPARTY_BEAMABLE_HOSTS` or
//! `%LOCALAPPDATA%\peerparty\beamable\<game>\config.json` (`{"hosts": [...]}`).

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

/// Built-in cloud apex and suffix covering Beamable Cloud endpoints.
const HOST_RULES: HostRules<'static> = HostRules {
    apexes: &["beamable.com"],
    suffixes: &[".beamable.com"],
    excluded: &[],
};

/// Root directory for per-game Beamable storage (`config.json`, stats, cloud saves).
pub fn storage_dir() -> PathBuf {
    HookConfig::global()
        .beamable_dir()
        .or_else(|| local_store::game_dir("beamable"))
        .unwrap_or_else(|| std::env::temp_dir().join("peerparty-beamable"))
}

/// Cached list of custom host patterns from `PEERPARTY_BEAMABLE_HOSTS` and `config.json`.
pub fn custom_hosts() -> &'static [String] {
    static HOSTS: OnceLock<Vec<String>> = OnceLock::new();
    HOSTS.get_or_init(|| {
        let dir = storage_dir();
        baas::load_custom_hosts(&HookConfig::global().sdk.beamable_hosts, Some(&dir))
    })
}

/// Whether `host` belongs to Beamable Cloud (`beamable.com` / `*.beamable.com`) or a
/// configured custom Beamable deployment.
pub fn is_host(host: &str) -> bool {
    HOST_RULES.matches(host, custom_hosts()) || crate::https::learn::is_learned("beamable", host)
}

/// Checks whether Beamable SDK assemblies exist beside the running game executable.
pub fn sdk_detected() -> bool {
    static DETECTED: OnceLock<bool> = OnceLock::new();
    *DETECTED.get_or_init(|| baas::exe_dir_has_sdk(DetectedSdk::Beamable))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_builtin_and_custom_hosts() {
        assert!(is_host("api.beamable.com"));
        assert!(is_host("API.BEAMABLE.COM:443"));
        assert!(is_host("staging-api.beamable.com"));
        assert!(is_host("beamable.com."));
        assert!(!is_host("notbeamable.com"));
        assert!(!is_host("example.org"));
    }

    #[test]
    fn sanitizes_and_matches_custom_patterns() {
        assert_eq!(
            sanitize_pattern(" *.Beam.Local:443 "),
            Some("*.beam.local".to_string())
        );
        assert_eq!(sanitize_pattern("*"), None);
        assert_eq!(sanitize_pattern("*.localhost"), None);
        assert!(matches_pattern("api.beam.local", "*.beam.local"));
        assert!(!matches_pattern("beam.local", "*.beam.local"));
    }

    #[test]
    fn parses_config_hosts_safely() {
        let hosts = parse_config_hosts(r#"{"hosts":["api.custom.test","*.beam.lan","bad host"]}"#);
        assert_eq!(hosts, vec!["api.custom.test", "*.beam.lan"]);
    }
}
