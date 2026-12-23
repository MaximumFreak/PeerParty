//! Host configuration and SDK detection for the Normcore local LAN stand-in.
//!
//! Normcore Public targets `normcore-matcher.normcore.io:3000` (plus `*.normcore.io`
//! on TCP 443/3000). Custom Normcore Private / On-Premises matcher deployments can be
//! added via `PEERPARTY_NORMCORE_HOSTS` or
//! `%LOCALAPPDATA%\peerparty\normcore\<game>\config.json` (`{"hosts": [...]}`).

use std::path::PathBuf;
use std::sync::OnceLock;

use peerparty_protocol::detect::DetectedSdk;

use crate::config::HookConfig;
use crate::util::baas::{self, HostRules};
use crate::util::local_store;

pub use crate::util::baas::{
    MAX_CONFIG_BYTES, MAX_HOSTS, matches_pattern, normalize_host, sanitize_pattern,
};

/// Built-in apex and suffix covering Normcore Cloud endpoints.
const HOST_RULES: HostRules<'static> = HostRules {
    apexes: &["normcore.io"],
    suffixes: &[".normcore.io"],
    excluded: &[],
};

/// Root directory for per-game Normcore storage (`config.json`).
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
        let dir = storage_dir();
        baas::load_custom_hosts(
            &HookConfig::global().sdk.normcore_hosts,
            Some(dir.as_path()),
        )
    })
}

/// Whether `raw_host` (optional `:port`) belongs to Normcore Cloud or a configured custom host.
pub fn is_host(raw_host: &str) -> bool {
    HOST_RULES.matches(raw_host, custom_hosts())
}

/// Best-effort detection of Normcore SDK assemblies next to the game executable.
pub fn sdk_detected() -> bool {
    static DETECTED: OnceLock<bool> = OnceLock::new();
    *DETECTED.get_or_init(|| baas::exe_dir_has_sdk(DetectedSdk::Normcore))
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
