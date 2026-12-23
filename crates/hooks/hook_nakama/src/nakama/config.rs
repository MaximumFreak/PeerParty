//! Host configuration and SDK detection for the Nakama stand-in.
//!
//! Heroic Cloud titles resolve under `*.heroiclabs.com` (and `*.nakamacloud.io`);
//! self-hosted Nakama deployments can be added via `PEERPARTY_NAKAMA_HOSTS` or
//! `%LOCALAPPDATA%\peerparty\nakama\<game>\config.json` (`{"hosts": [...]}`).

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

/// Built-in cloud suffixes for managed Nakama deployments.
const HOST_RULES: HostRules<'static> = HostRules {
    apexes: &[],
    suffixes: &[".heroiclabs.com", ".nakamacloud.io"],
    excluded: &[],
};

/// Directory holding this game's Nakama config and local storage.
pub fn store_dir() -> Option<PathBuf> {
    HookConfig::global()
        .nakama_dir()
        .or_else(|| local_store::game_dir("nakama"))
}

/// Custom hosts from `PEERPARTY_NAKAMA_HOSTS` and `config.json`, cached once per process.
pub fn custom_hosts() -> &'static [String] {
    static HOSTS: OnceLock<Vec<String>> = OnceLock::new();
    HOSTS.get_or_init(|| {
        let dir = store_dir();
        baas::load_custom_hosts(&HookConfig::global().sdk.nakama_hosts, dir.as_deref())
    })
}

/// Whether `host` belongs to a Nakama service (built-in cloud suffixes or custom hosts).
pub fn is_host_with(host: &str, custom: &[String]) -> bool {
    HOST_RULES.matches(host, custom)
}

/// Whether `host` is a Nakama host for this process.
pub fn is_host(host: &str) -> bool {
    is_host_with(host, custom_hosts()) || crate::https::learn::is_learned("nakama", host)
}

#[cfg(test)]
fn dir_tree_has_sdk_marker(dir: &std::path::Path) -> bool {
    baas::dir_tree_has_sdk(dir, DetectedSdk::Nakama)
}

/// Scans the game folder (Unity `*_Data/{Managed,Plugins}` and Godot C# `data_*` if present)
/// for Nakama SDK assemblies.
pub fn sdk_detected() -> bool {
    static DETECTED: OnceLock<bool> = OnceLock::new();
    *DETECTED.get_or_init(|| baas::exe_dir_has_sdk(DetectedSdk::Nakama))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_and_matches_builtin_and_custom_hosts() {
        let custom = parse_config_hosts(
            r#"{"hosts":["nk.example.test:7350","*.game-backend.test","bad host","*.tld"]}"#,
        );
        assert_eq!(custom, ["nk.example.test", "*.game-backend.test"]);
        assert!(is_host_with("cloud.heroiclabs.com:443", &custom));
        assert!(is_host_with("prod.nakamacloud.io:7350", &custom));
        assert!(!is_host_with("heroiclabs.com", &custom));
        assert!(is_host_with("NK.EXAMPLE.TEST:7350", &custom));
        assert!(is_host_with("eu.game-backend.test.", &custom));
        assert!(!is_host_with("game-backend.test", &custom));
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

    #[test]
    fn detects_sdk_marker_in_root_unity_and_godot_data_dirs() {
        let base = std::env::temp_dir().join(format!("peerparty-nakama-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        assert!(!dir_tree_has_sdk_marker(&base));

        let godot = base.join("data_TestGame_windows_x86_64");
        std::fs::create_dir_all(&godot).unwrap();
        std::fs::write(godot.join("Nakama.dll"), b"").unwrap();
        assert!(dir_tree_has_sdk_marker(&base));

        let _ = std::fs::remove_dir_all(&base);
        let unity = base.join("TestGame_Data").join("Managed");
        std::fs::create_dir_all(&unity).unwrap();
        std::fs::write(unity.join("Nakama.dll"), b"").unwrap();
        assert!(dir_tree_has_sdk_marker(&base));

        let _ = std::fs::remove_dir_all(&base);
    }
}
