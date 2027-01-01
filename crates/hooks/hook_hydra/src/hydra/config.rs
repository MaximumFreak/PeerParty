//! Host configuration, SDK detection, and synthetic identity helpers for the
//! WB Games Hydra local LAN stand-in.
//!
//! Built-in hosts cover `wbgames.com`, `*.wbgames.com`, `wbagora.com`, and
//! `*.wbagora.com` (including `wb-hydra.wbgames.com`, `dokken-api.wbgames.com`,
//! `api.wbgames.com`, `account.wbgames.com`, `api.wbagora.com`, and realtime
//! subdomains). Custom deployments can be added via `PEERPARTY_HYDRA_HOSTS` or
//! `%LOCALAPPDATA%\peerparty\hydra\<game>\config.json` (`{"hosts": [...]}`).

use std::path::PathBuf;
use std::sync::OnceLock;

use peerparty_core::PeerId;
use peerparty_protocol::detect::DetectedSdk;

use crate::config::HookConfig;
use crate::util::baas::{self, HostRules};
use crate::util::local_store;

pub use crate::util::baas::{
    MAX_CONFIG_BYTES, MAX_HOSTS, matches_pattern, normalize_host, parse_config_hosts,
    sanitize_pattern,
};

/// Built-in cloud apexes and suffixes covering WB Games Hydra endpoints.
const HOST_RULES: HostRules<'static> = HostRules {
    apexes: &["wbgames.com", "wbagora.com"],
    suffixes: &[".wbgames.com", ".wbagora.com"],
    excluded: &[],
};

/// Root directory for per-game Hydra storage (`config.json`, local objects/inventory).
pub fn storage_dir() -> PathBuf {
    HookConfig::global()
        .hydra_dir()
        .or_else(|| local_store::game_dir("hydra"))
        .unwrap_or_else(|| std::env::temp_dir().join("peerparty-hydra"))
}

/// Cached list of custom host patterns from `PEERPARTY_HYDRA_HOSTS` and `config.json`.
pub fn custom_hosts() -> &'static [String] {
    static HOSTS: OnceLock<Vec<String>> = OnceLock::new();
    HOSTS.get_or_init(|| {
        let dir = storage_dir();
        baas::load_custom_hosts(&HookConfig::global().sdk.hydra_hosts, Some(dir.as_path()))
    })
}

/// Whether `host` belongs to WB Games Hydra or a configured custom deployment.
pub fn is_host(host: &str) -> bool {
    HOST_RULES.matches(host, custom_hosts())
}

/// Checks whether Hydra SDK modules exist beside the running game executable.
pub fn sdk_detected() -> bool {
    static DETECTED: OnceLock<bool> = OnceLock::new();
    *DETECTED.get_or_init(|| baas::exe_dir_has_sdk(DetectedSdk::Hydra))
}

/// Derives a deterministic 32-character hex Hydra account ID from a PeerParty [`PeerId`].
pub fn account_id_of(peer: PeerId) -> String {
    crate::util::encoding::hex(&peer.0)
}

/// Recovers a PeerParty [`PeerId`] from a 32-character hex Hydra account ID.
pub fn peer_from_account_id(id: &str) -> Option<PeerId> {
    crate::util::encoding::peer_from_hex(id)
}

/// Derives a deterministic Hydra `public_id` (e.g. `pp-a1b2c3d4`) from a [`PeerId`].
pub fn public_id_of(peer: PeerId) -> String {
    let tail = u32::from_be_bytes([peer.0[12], peer.0[13], peer.0[14], peer.0[15]]);
    format!("pp-{tail:08x}")
}

/// Resolves the local player's `(PeerId, account_id, public_id, display_name)`.
pub fn local_identity() -> (PeerId, String, String, String) {
    let peer = crate::net::lan().map_or(
        PeerId([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]),
        |l| l.me(),
    );
    let name = crate::net::lan()
        .map(|l| l.name().to_string())
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| {
            format!(
                "Player{}",
                HookConfig::global().split.player_slot.unwrap_or(0) + 1
            )
        });
    (peer, account_id_of(peer), public_id_of(peer), name)
}

/// Returns the last `max_chars` Unicode scalar values of `s` without splitting UTF-8 bytes.
pub(crate) fn tail_chars(s: &str, max_chars: usize) -> &str {
    if max_chars == 0 {
        return "";
    }
    let start = s
        .char_indices()
        .rev()
        .nth(max_chars.saturating_sub(1))
        .map_or(0, |(idx, _)| idx);
    &s[start..]
}

/// Resolves a display name for a PeerParty-derived Hydra account ID.
pub fn resolve_display_name(account_id: &str) -> String {
    let lan = crate::net::lan();
    let me = lan.map_or(
        PeerId([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]),
        |l| l.me(),
    );
    if account_id == account_id_of(me) {
        return lan
            .map(|l| l.name().to_string())
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(|| {
                format!(
                    "Player{}",
                    HookConfig::global().split.player_slot.unwrap_or(0) + 1
                )
            });
    }
    if let Some(peer) = peer_from_account_id(account_id)
        && let Some(lan) = lan
        && peer != me
        && let Some(name) = lan.peer_name(peer)
        && !name.trim().is_empty()
    {
        return name;
    }
    format!("Player-{}", tail_chars(account_id, 6))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_builtin_hydra_hosts() {
        assert!(is_host("wb-hydra.wbgames.com"));
        assert!(is_host("dokken-api.wbgames.com:443"));
        assert!(is_host("API.WBGAMES.COM"));
        assert!(is_host("account.wbgames.com."));
        assert!(is_host("wbgames.com"));
        assert!(is_host("wbagora.com"));
        assert!(is_host("api.wbagora.com"));
        assert!(is_host("app-api.wbagora.com:443"));
        assert!(!is_host("notwbgames.com"));
        assert!(!is_host("notwbagora.com"));
        assert!(!is_host("example.org"));
    }

    #[test]
    fn roundtrips_peer_account_id() {
        let p = PeerId([
            0x01, 0x23, 0x45, 0x67, 0x89, 0xAB, 0xCD, 0xEF, 0x10, 0x20, 0x30, 0x40, 0x50, 0x60,
            0x70, 0x80,
        ]);
        let id = account_id_of(p);
        assert_eq!(id.len(), 32);
        assert_eq!(peer_from_account_id(&id), Some(p));
        assert_eq!(peer_from_account_id("deadbeef"), None);
    }

    #[test]
    fn tail_chars_handles_multibyte_utf8_without_panicking() {
        assert_eq!(tail_chars("abcdefghij", 6), "efghij");
        assert_eq!(tail_chars("abc", 8), "abc");
        assert_eq!(tail_chars("ñññññññññ", 6), "ññññññ");
        assert_eq!(tail_chars("aébécé", 4), "bécé");
        assert_eq!(tail_chars("", 4), "");
        assert_eq!(tail_chars("abc", 0), "");
        assert!(resolve_display_name("ñññññññññ").starts_with("Player-"));
    }
}
