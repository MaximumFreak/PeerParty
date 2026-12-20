//! Host configuration and SDK detection for the Colyseus local LAN stand-in.
//!
//! Colyseus Cloud and Tunnel traffic targets `*.colyseus.cloud` and
//! `*.colyseus.dev`. Self-hosted game servers can be added via
//! `PEERPARTY_COLYSEUS_HOSTS` or
//! `%LOCALAPPDATA%\peerparty\colyseus\<game>\config.json` (`{"hosts": [...]}`).

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use peerparty_protocol::detect::DetectedSdk;

use crate::config::HookConfig;
use crate::util::baas::{self, HostRules};
use crate::util::local_store;

pub use crate::util::baas::{
    MAX_CONFIG_BYTES, MAX_HOSTS, matches_pattern, normalize_host, parse_config_hosts,
    sanitize_pattern,
};

/// Built-in Colyseus Cloud & Tunnel apex hosts and suffixes.
const HOST_RULES: HostRules<'static> = HostRules {
    apexes: &["colyseus.cloud", "colyseus.dev"],
    suffixes: &[".colyseus.cloud", ".colyseus.dev"],
    excluded: &[],
};

/// Directory holding this game's Colyseus config.
pub fn store_dir() -> Option<PathBuf> {
    HookConfig::global()
        .colyseus_dir()
        .or_else(|| local_store::game_dir("colyseus"))
}

/// Custom hosts from `PEERPARTY_COLYSEUS_HOSTS` and `config.json`, cached once per process.
pub fn custom_hosts() -> &'static [String] {
    static HOSTS: OnceLock<Vec<String>> = OnceLock::new();
    HOSTS.get_or_init(|| {
        let dir = store_dir();
        baas::load_custom_hosts(&HookConfig::global().sdk.colyseus_hosts, dir.as_deref())
    })
}

/// Whether `host` belongs to Colyseus Cloud/Tunnel or configured custom hosts.
pub fn is_host_with(host: &str, custom: &[String]) -> bool {
    HOST_RULES.matches(host, custom)
}

/// Whether `host` is a Colyseus host for this process.
pub fn is_host(host: &str) -> bool {
    is_host_with(host, custom_hosts()) || crate::https::learn::is_learned("colyseus", host)
}

fn electron_package_has_colyseus(dir: &Path) -> bool {
    let pkg = dir.join("resources").join("app").join("package.json");
    let Ok(meta) = std::fs::metadata(&pkg) else {
        return false;
    };
    if meta.len() > MAX_CONFIG_BYTES as u64 {
        return false;
    }
    let Ok(text) = std::fs::read_to_string(&pkg) else {
        return false;
    };
    text.to_ascii_lowercase().contains("colyseus")
}

/// Scans the game folder (Unity `*_Data/{Managed,Plugins}`, Godot `data_*`, or Electron
/// `resources/app/package.json`) for Colyseus SDK markers.
pub fn sdk_detected() -> bool {
    static DETECTED: OnceLock<bool> = OnceLock::new();
    *DETECTED.get_or_init(|| {
        let Ok(exe) = std::env::current_exe() else {
            return false;
        };
        let Some(dir) = exe.parent() else {
            return false;
        };
        baas::dir_tree_has_sdk(dir, DetectedSdk::Colyseus) || electron_package_has_colyseus(dir)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_builtin_and_custom_hosts() {
        let custom = parse_config_hosts(
            r#"{"hosts":["game.example.test:2567","*.coly-self.test","bad host","*.tld"]}"#,
        );
        assert_eq!(custom, ["game.example.test", "*.coly-self.test"]);
        assert!(is_host_with("us-east.colyseus.cloud:443", &custom));
        assert!(is_host_with("mygame.play.colyseus.dev", &custom));
        assert!(is_host_with("colyseus.cloud", &custom));
        assert!(is_host_with("GAME.EXAMPLE.TEST:2567", &custom));
        assert!(is_host_with("eu.coly-self.test.", &custom));
        assert!(!is_host_with("coly-self.test", &custom));
        assert!(!is_host_with("notcolyseus.cloud", &custom));
        assert!(!is_host_with("www.example.com", &custom));
    }

    #[test]
    fn rejects_malformed_or_oversized_config() {
        let huge = format!(r#"{{"hosts":["{}"]}}"#, "a".repeat(MAX_CONFIG_BYTES + 16));
        assert!(parse_config_hosts(&huge).is_empty());
        assert!(parse_config_hosts("not json").is_empty());
        assert_eq!(sanitize_pattern(""), None);
        assert_eq!(sanitize_pattern("*.bad.*.host"), None);
        assert_eq!(sanitize_pattern("bad/path.test"), None);
    }

    #[test]
    fn detects_colyseus_in_electron_package_json() {
        let base = std::env::temp_dir().join(format!(
            "peerparty_colyseus_electron_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        assert!(!electron_package_has_colyseus(&base));

        let app_dir = base.join("resources").join("app");
        std::fs::create_dir_all(&app_dir).expect("create app dir");
        let pkg = app_dir.join("package.json");

        std::fs::write(&pkg, r#"{"dependencies":{"other":"1.0.0"}}"#).expect("write pkg");
        assert!(!electron_package_has_colyseus(&base));

        std::fs::write(&pkg, r#"{"dependencies":{"Colyseus.js":"0.15.0"}}"#).expect("write pkg");
        assert!(electron_package_has_colyseus(&base));

        let oversized = " ".repeat(MAX_CONFIG_BYTES + 1) + "colyseus";
        std::fs::write(&pkg, oversized).expect("write oversized pkg");
        assert!(!electron_package_has_colyseus(&base));

        let _ = std::fs::remove_dir_all(&base);
    }
}
