//! Host configuration and SDK detection for the Pragma Engine local LAN stand-in.
//!
//! Pragma Engine cloud traffic targets `pragma.gg`, `*.pragma.gg`,
//! `pragmaplatform.com`, `*.pragmaplatform.com`, `pragmaengine.com`, and
//! `*.pragmaengine.com` (including `*.cloud.pragmaengine.com`). Custom self-hosted or
//! studio deployments can be added via `PEERPARTY_PRAGMA_HOSTS` or
//! `%LOCALAPPDATA%\peerparty\pragma\<game>\config.json` (`{"hosts": [...]}`).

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

/// Built-in cloud apexes and suffixes covering Pragma Engine endpoints.
const HOST_RULES: HostRules<'static> = HostRules {
    apexes: &["pragma.gg", "pragmaplatform.com", "pragmaengine.com"],
    suffixes: &[".pragma.gg", ".pragmaplatform.com", ".pragmaengine.com"],
    excluded: &[],
};

/// Root directory for per-game Pragma storage (`config.json`).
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
        let dir = storage_dir();
        baas::load_custom_hosts(&HookConfig::global().sdk.pragma_hosts, Some(dir.as_path()))
    })
}

/// Whether `host` belongs to Pragma Engine cloud (`pragma.gg`, `*.pragma.gg`,
/// `pragmaplatform.com`, `*.pragmaplatform.com`, `pragmaengine.com`,
/// `*.pragmaengine.com`) or a configured custom deployment.
pub fn is_host(host: &str) -> bool {
    let norm = normalize_host(host);
    if norm.is_empty() {
        return false;
    }
    HOST_RULES.matches(&norm, custom_hosts()) || crate::https::learn::is_learned("pragma", &norm)
}

/// Checks whether Pragma SDK assemblies exist beside the running game executable.
pub fn sdk_detected() -> bool {
    static DETECTED: OnceLock<bool> = OnceLock::new();
    *DETECTED.get_or_init(|| baas::exe_dir_has_sdk(DetectedSdk::Pragma))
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
        assert!(is_host("pragmaengine.com"));
        assert!(is_host("game.sample.studio.cloud.pragmaengine.com"));
        assert!(is_host("SOCIAL.SAMPLE.STUDIO.CLOUD.PRAGMAENGINE.COM:443"));
        assert!(!is_host("notpragma.gg"));
        assert!(!is_host("notpragmaplatform.com"));
        assert!(!is_host("notpragmaengine.com"));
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
