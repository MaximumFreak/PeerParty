//! Host configuration, SDK detection, and synthetic identity helpers for the
//! WB Games Hydra local LAN stand-in.
//!
//! Built-in hosts cover `wbgames.com`, `*.wbgames.com`, `wbagora.com`, and
//! `*.wbagora.com` (including `wb-hydra.wbgames.com`, `dokken-api.wbgames.com`,
//! `api.wbgames.com`, `account.wbgames.com`, `api.wbagora.com`, and realtime
//! subdomains). Custom deployments can be added via `PEERPARTY_HYDRA_HOSTS` or
//! `%LOCALAPPDATA%\peerparty\hydra\<game>\config.json` (`{"hosts": [...]}`).

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use peerparty_core::PeerId;

use crate::config::HookConfig;
use crate::util::json::Json;
use crate::util::local_store;

/// Maximum size of `config.json` read from disk.
pub const MAX_CONFIG_BYTES: usize = 64 * 1024;
/// Maximum number of custom host patterns accepted from config + env.
pub const MAX_HOSTS: usize = 64;
/// Maximum length of a single host pattern.
const MAX_HOST_LEN: usize = 255;

/// Built-in cloud apexes and suffixes covering WB Games Hydra endpoints.
const BUILTIN_APEXES: &[&str] = &["wbgames.com", "wbagora.com"];
const BUILTIN_SUFFIXES: &[&str] = &[".wbgames.com", ".wbagora.com"];

/// Known Hydra SDK module prefixes beside the game executable.
const SDK_MARKER_PREFIXES: &[&str] = &["hydrasdk", "wbhydra", "wbgames"];

/// Normalizes a Host header or hostname: trims whitespace, strips `:port`,
/// strips trailing dots, and lowercases ASCII.
pub fn normalize_host(raw: &str) -> String {
    let trimmed = raw.trim();
    let without_port = if let Some(rest) = trimmed.strip_prefix('[') {
        rest.split(']').next().unwrap_or(trimmed)
    } else {
        trimmed.split(':').next().unwrap_or(trimmed)
    };
    without_port.trim_end_matches('.').to_ascii_lowercase()
}

/// Validates and normalizes a configured host pattern (exact hostname or `*.suffix`).
pub fn sanitize_pattern(raw: &str) -> Option<String> {
    let mut s = normalize_host(raw);
    if s.is_empty() || s.len() > MAX_HOST_LEN {
        return None;
    }
    if let Some(rest) = s.strip_prefix("*.") {
        if rest.is_empty() || rest.contains('*') || !rest.contains('.') {
            return None;
        }
        if !rest
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
        {
            return None;
        }
        s = format!("*.{rest}");
    } else {
        if s.contains('*') {
            return None;
        }
        if !s
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
        {
            return None;
        }
    }
    Some(s)
}

/// Whether `host` matches a sanitized pattern (exact or `*.suffix`).
pub fn matches_pattern(host: &str, pattern: &str) -> bool {
    if let Some(suffix) = pattern.strip_prefix("*.") {
        host.len() > suffix.len()
            && host.ends_with(suffix)
            && host.as_bytes()[host.len() - suffix.len() - 1] == b'.'
    } else {
        host == pattern
    }
}

/// Parses bounded custom host patterns from a `config.json` text.
pub fn parse_config_hosts(text: &str) -> Vec<String> {
    if text.len() > MAX_CONFIG_BYTES {
        return Vec::new();
    }
    let Some(root) = Json::parse(text) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in root.get("hosts").as_arr() {
        if let Some(raw) = item.as_str()
            && let Some(pat) = sanitize_pattern(raw)
            && !out.contains(&pat)
        {
            out.push(pat);
            if out.len() >= MAX_HOSTS {
                break;
            }
        }
    }
    out
}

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
        let mut out = Vec::new();
        for raw in &HookConfig::global().sdk.hydra_hosts {
            if let Some(pat) = sanitize_pattern(raw)
                && !out.contains(&pat)
                && out.len() < MAX_HOSTS
            {
                out.push(pat);
            }
        }
        let cfg_path = storage_dir().join("config.json");
        if let Ok(meta) = std::fs::metadata(&cfg_path)
            && meta.len() <= MAX_CONFIG_BYTES as u64
            && let Ok(text) = std::fs::read_to_string(&cfg_path)
        {
            for pat in parse_config_hosts(&text) {
                if !out.contains(&pat) && out.len() < MAX_HOSTS {
                    out.push(pat);
                }
            }
        }
        out
    })
}

/// Whether `host` belongs to WB Games Hydra or a configured custom deployment.
pub fn is_host(host: &str) -> bool {
    let norm = normalize_host(host);
    if norm.is_empty() {
        return false;
    }
    if BUILTIN_APEXES.contains(&norm.as_str()) || BUILTIN_SUFFIXES.iter().any(|s| norm.ends_with(s))
    {
        return true;
    }
    custom_hosts().iter().any(|pat| matches_pattern(&norm, pat))
}

fn dir_has_sdk_marker(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten().take(256) {
        let name = entry.file_name();
        let lower = name.to_string_lossy().to_ascii_lowercase();
        if SDK_MARKER_PREFIXES.iter().any(|p| lower.starts_with(p)) {
            return true;
        }
    }
    false
}

/// Checks whether Hydra SDK modules exist beside the running game executable.
pub fn sdk_detected() -> bool {
    static DETECTED: OnceLock<bool> = OnceLock::new();
    *DETECTED.get_or_init(|| {
        let Ok(exe) = std::env::current_exe() else {
            return false;
        };
        let Some(root) = exe.parent() else {
            return false;
        };
        dir_has_sdk_marker(root)
    })
}

/// Derives a deterministic 32-character hex Hydra account ID from a PeerParty [`PeerId`].
pub fn account_id_of(peer: PeerId) -> String {
    crate::util::encoding::hex(&peer.0)
}

/// Recovers a PeerParty [`PeerId`] from a 32-character hex Hydra account ID.
pub fn peer_from_account_id(id: &str) -> Option<PeerId> {
    let hex_only: String = id.trim().chars().filter(|c| *c != '-').collect();
    if hex_only.len() != 32 || !hex_only.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut bytes = [0u8; 16];
    for (i, slot) in bytes.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&hex_only[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(PeerId(bytes))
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
    let (_, my_id, _, my_name) = local_identity();
    if account_id == my_id {
        return my_name;
    }
    if let Some(peer) = peer_from_account_id(account_id)
        && let Some(lan) = crate::net::lan()
        && let Some((_, name)) = lan.peers().into_iter().find(|(id, _)| *id == peer)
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
