//! Host configuration and SDK detection for the AccelByte Gaming Services (AGS) stand-in.
//!
//! Public Cloud titles resolve under `*.prod.gamingservices.accelbyte.io` (and other
//! `*.accelbyte.io` subdomains); private-cloud or custom deployments can be added via
//! `PEERPARTY_ACCELBYTE_HOSTS` or `%LOCALAPPDATA%\peerparty\accelbyte\<game>\config.json`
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

/// Built-in cloud suffix and excluded crash/telemetry hosts.
const HOST_RULES: HostRules<'static> = HostRules {
    apexes: &[],
    suffixes: &[".accelbyte.io"],
    excluded: &["blackbox.accelbyte.io", "*.blackbox.accelbyte.io"],
};

/// Directory holding this game's AccelByte config and local CloudSave storage.
pub fn store_dir() -> Option<PathBuf> {
    HookConfig::global()
        .accelbyte_dir()
        .or_else(|| local_store::game_dir("accelbyte"))
}

/// Custom hosts from `PEERPARTY_ACCELBYTE_HOSTS` and `config.json`, cached once per process.
pub fn custom_hosts() -> &'static [String] {
    static HOSTS: OnceLock<Vec<String>> = OnceLock::new();
    HOSTS.get_or_init(|| {
        let dir = store_dir();
        baas::load_custom_hosts(&HookConfig::global().sdk.accelbyte_hosts, dir.as_deref())
    })
}

/// Whether `host` belongs to an AccelByte service (built-in cloud suffix or custom hosts).
pub fn is_host_with(host: &str, custom: &[String]) -> bool {
    HOST_RULES.matches(host, custom)
}

/// Whether `host` is an AccelByte host for this process.
pub fn is_host(host: &str) -> bool {
    is_host_with(host, custom_hosts()) || crate::https::learn::is_learned("accelbyte", host)
}

/// Scans the game folder (and Unity `*_Data/{Managed,Plugins}` / Godot `data_*`) for AccelByte SDK assemblies.
pub fn sdk_detected() -> bool {
    static DETECTED: OnceLock<bool> = OnceLock::new();
    *DETECTED.get_or_init(|| baas::exe_dir_has_sdk(DetectedSdk::AccelByte))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_and_matches_builtin_and_custom_hosts() {
        let custom = parse_config_hosts(
            r#"{"hosts":["ags.example.test:443","*.private-ags.test","bad host","*.tld"]}"#,
        );
        assert_eq!(custom, ["ags.example.test", "*.private-ags.test"]);
        assert!(is_host_with(
            "studio-game.prod.gamingservices.accelbyte.io:443",
            &custom
        ));
        assert!(is_host_with("dev.customer.accelbyte.io", &custom));
        assert!(!is_host_with("accelbyte.io", &custom));
        assert!(is_host_with("AGS.EXAMPLE.TEST:443", &custom));
        assert!(is_host_with("eu.private-ags.test.", &custom));
        assert!(!is_host_with("private-ags.test", &custom));
        assert!(!is_host_with("www.example.com", &custom));
    }

    #[test]
    fn excludes_builtin_telemetry_hosts_unless_custom() {
        assert!(!is_host_with("blackbox.accelbyte.io", &[]));
        assert!(!is_host_with("BLACKBOX.ACCELBYTE.IO.:443", &[]));
        assert!(!is_host_with("sub.blackbox.accelbyte.io", &[]));
        assert!(!is_host_with("a.b.blackbox.accelbyte.io:8443", &[]));
        assert!(is_host_with("notblackbox.accelbyte.io", &[]));
        assert!(is_host_with("demo.accelbyte.io", &[]));
        assert!(is_host_with("foo.prod.gamingservices.accelbyte.io", &[]));

        let override_hosts = parse_config_hosts(r#"{"hosts":["blackbox.accelbyte.io"]}"#);
        assert!(is_host_with("blackbox.accelbyte.io", &override_hosts));
        assert!(!is_host_with("sub.blackbox.accelbyte.io", &override_hosts));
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
