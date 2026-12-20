//! Host configuration and SDK detection for the LootLocker local LAN stand-in.
//!
//! LootLocker Game API traffic targets `api.lootlocker.io`,
//! `<domain_key>.api.lootlocker.io`, `api.lootlocker.com`,
//! `<domain_key>.api.lootlocker.com`, `*.lootlocker.io`, and `*.lootlocker.com`.
//! Custom or proxy hosts can be added via `PEERPARTY_LOOTLOCKER_HOSTS` or
//! `%LOCALAPPDATA%\peerparty\lootlocker\<game>\config.json` (`{"hosts": [...]}`).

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

/// Built-in cloud suffixes and apex hosts covering LootLocker Game API endpoints.
const HOST_RULES: HostRules<'static> = HostRules {
    apexes: &["lootlocker.io", "lootlocker.com"],
    suffixes: &[".lootlocker.io", ".lootlocker.com"],
    excluded: &[],
};

/// Directory holding this game's LootLocker config and local player storage/files/boards.
pub fn store_dir() -> Option<PathBuf> {
    HookConfig::global()
        .lootlocker_dir()
        .or_else(|| local_store::game_dir("lootlocker"))
}

/// Custom hosts from `PEERPARTY_LOOTLOCKER_HOSTS` and `config.json`, cached once per process.
pub fn custom_hosts() -> &'static [String] {
    static HOSTS: OnceLock<Vec<String>> = OnceLock::new();
    HOSTS.get_or_init(|| {
        let dir = store_dir();
        baas::load_custom_hosts(&HookConfig::global().sdk.lootlocker_hosts, dir.as_deref())
    })
}

/// Whether `host` belongs to LootLocker (built-in suffix/apex or custom hosts).
pub fn is_host_with(host: &str, custom: &[String]) -> bool {
    HOST_RULES.matches(host, custom)
}

/// Whether `host` is a LootLocker host for this process.
pub fn is_host(host: &str) -> bool {
    is_host_with(host, custom_hosts()) || crate::https::learn::is_learned("lootlocker", host)
}

/// Scans the game folder (and Unity `*_Data/{Managed,Plugins}` / Godot `data_*`) for LootLocker SDK DLLs.
pub fn sdk_detected() -> bool {
    static DETECTED: OnceLock<bool> = OnceLock::new();
    *DETECTED.get_or_init(|| baas::exe_dir_has_sdk(DetectedSdk::LootLocker))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_and_matches_builtin_and_custom_hosts() {
        let custom = parse_config_hosts(
            r#"{"hosts":["ll.example.test:443","*.private-ll.test","bad host","*.tld"]}"#,
        );
        assert_eq!(custom, ["ll.example.test", "*.private-ll.test"]);
        assert!(is_host_with("api.lootlocker.io:443", &custom));
        assert!(is_host_with("11aaa11.api.lootlocker.io", &custom));
        assert!(is_host_with("lootlocker.io", &custom));
        assert!(is_host_with("api.lootlocker.com:443", &custom));
        assert!(is_host_with("11aaa11.api.lootlocker.com", &custom));
        assert!(is_host_with("lootlocker.com", &custom));
        assert!(is_host_with("LL.EXAMPLE.TEST:443", &custom));
        assert!(is_host_with("eu.private-ll.test.", &custom));
        assert!(!is_host_with("private-ll.test", &custom));
        assert!(!is_host_with("notlootlocker.io", &custom));
        assert!(!is_host_with("notlootlocker.com", &custom));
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
