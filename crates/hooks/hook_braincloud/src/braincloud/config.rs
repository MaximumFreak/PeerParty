//! Host configuration and SDK detection for the brainCloud local LAN stand-in.
//!
//! brainCloud cloud traffic targets `api.braincloudservers.com`,
//! `sharedprod.braincloudservers.com`, and `*.braincloudservers.com` (for both
//! `/dispatcherv2` REST and RTT WebSocket endpoints). Custom or dedicated deployments
//! can be added via `PEERPARTY_BRAINCLOUD_HOSTS` or
//! `%LOCALAPPDATA%\peerparty\braincloud\<game>\config.json` (`{"hosts": [...]}`).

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

/// Built-in cloud apexes and suffixes covering brainCloud REST & RTT endpoints.
const HOST_RULES: HostRules<'static> = HostRules {
    apexes: &["braincloudservers.com"],
    suffixes: &[".braincloudservers.com"],
    excluded: &[],
};

/// Root directory for per-game brainCloud storage (`config.json`, player entities, leaderboards).
pub fn storage_dir() -> PathBuf {
    HookConfig::global()
        .braincloud_dir()
        .or_else(|| local_store::game_dir("braincloud"))
        .unwrap_or_else(|| std::env::temp_dir().join("peerparty-braincloud"))
}

/// Cached list of custom host patterns from `PEERPARTY_BRAINCLOUD_HOSTS` and `config.json`.
pub fn custom_hosts() -> &'static [String] {
    static HOSTS: OnceLock<Vec<String>> = OnceLock::new();
    HOSTS.get_or_init(|| {
        let dir = storage_dir();
        baas::load_custom_hosts(&HookConfig::global().sdk.braincloud_hosts, Some(&dir))
    })
}

/// Whether `host` belongs to brainCloud (`*.braincloudservers.com`) or a configured custom host.
pub fn is_host(host: &str) -> bool {
    HOST_RULES.matches(host, custom_hosts()) || crate::https::learn::is_learned("braincloud", host)
}

/// Checks whether brainCloud SDK assemblies/modules exist beside the running game executable.
pub fn sdk_detected() -> bool {
    static DETECTED: OnceLock<bool> = OnceLock::new();
    *DETECTED.get_or_init(|| baas::exe_dir_has_sdk(DetectedSdk::BrainCloud))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_builtin_braincloud_hosts() {
        assert!(is_host("braincloudservers.com"));
        assert!(is_host("api.braincloudservers.com"));
        assert!(is_host("SHAREDPROD.BRAINCLOUDSERVERS.COM:443"));
        assert!(is_host("rtt.braincloudservers.com."));
        assert!(!is_host("notbraincloudservers.com"));
        assert!(!is_host("example.org"));
    }

    #[test]
    fn sanitizes_and_matches_custom_patterns() {
        assert_eq!(
            sanitize_pattern(" *.BrainCloud.Local:443 "),
            Some("*.braincloud.local".to_string())
        );
        assert_eq!(sanitize_pattern("*"), None);
        assert_eq!(sanitize_pattern("*.localhost"), None);
        assert_eq!(sanitize_pattern("bad host"), None);
        assert!(matches_pattern(
            "api.braincloud.local",
            "*.braincloud.local"
        ));
        assert!(!matches_pattern("braincloud.local", "*.braincloud.local"));
    }

    #[test]
    fn parses_config_hosts_with_bounds() {
        let hosts = parse_config_hosts(r#"{"hosts":["api.custom.test","*.bc.lan","bad host"]}"#);
        assert_eq!(hosts, vec!["api.custom.test", "*.bc.lan"]);

        let oversized = " ".repeat(MAX_CONFIG_BYTES + 1);
        assert!(parse_config_hosts(&oversized).is_empty());

        let many: Vec<String> = (0..(MAX_HOSTS + 10))
            .map(|i| format!("\"h{i}.bc.test\""))
            .collect();
        let json = format!(r#"{{"hosts":[{}]}}"#, many.join(","));
        assert_eq!(parse_config_hosts(&json).len(), MAX_HOSTS);
    }
}
