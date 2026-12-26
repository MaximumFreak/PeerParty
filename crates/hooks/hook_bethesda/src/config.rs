//! Host matching, certificate names, and synthetic LAN identity helpers for the
//! Bethesda.net local LAN stand-in.
//!
//! Built-in hosts cover `bethesda.net` and `*.bethesda.net` (including
//! `api.bethesda.net`, `cert-api.bethesda.net`, `titlestorage.bethesda.net`,
//! `prod-notification-websocket.bethesda.net`, and
//! `cert-notification-websocket.bethesda.net`).

use peerparty_base::PeerId;

use crate::config::HookConfig;
use crate::https::Request;
use crate::util::baas::HostRules;

/// Built-in apex and suffix rules covering Bethesda.net REST and WebSocket endpoints.
const HOST_RULES: HostRules<'static> = HostRules {
    apexes: &["bethesda.net"],
    suffixes: &[".bethesda.net"],
    excluded: &[],
};

/// TLS SAN entries required by the local stand-in certificate.
pub fn cert_names() -> Vec<&'static str> {
    vec![
        "bethesda.net",
        "*.bethesda.net",
        "api.bethesda.net",
        "cert-api.bethesda.net",
        "titlestorage.bethesda.net",
        "prod-notification-websocket.bethesda.net",
        "cert-notification-websocket.bethesda.net",
    ]
}

/// Whether `host` belongs to Bethesda.net (`bethesda.net` or `*.bethesda.net`).
pub fn is_host(host: &str) -> bool {
    HOST_RULES.matches(host, &[])
}

/// Whether `host` is a Bethesda.net notification WebSocket host.
#[cfg(test)]
pub fn is_notification_ws_host(host: &str) -> bool {
    let h = peerparty_hook_rt::util::baas::normalize_host(host);
    h.ends_with("-notification-websocket.bethesda.net")
        || h == "notification-websocket.bethesda.net"
}

/// Reads `X-Access-Token` presence/value without ever logging the secret itself.
pub(crate) fn read_access_token(req: &Request) -> Option<&str> {
    req.header("x-access-token")
        .map(str::trim)
        .filter(|v| !v.is_empty())
}

/// Reads `X-Client-API-key` presence/value without ever logging the secret itself.
pub(crate) fn read_client_api_key(req: &Request) -> Option<&str> {
    req.header("x-client-api-key")
        .map(str::trim)
        .filter(|v| !v.is_empty())
}

/// Derives a deterministic 32-character hex account ID from a PeerParty [`PeerId`].
pub fn account_id_of(peer: PeerId) -> String {
    peerparty_hook_rt::util::encoding::hex(&peer.0)
}

/// Derives a deterministic GUID-shaped user/buid ID from a PeerParty [`PeerId`].
pub fn user_guid_of(peer: PeerId) -> String {
    peerparty_hook_rt::util::encoding::guid(&peer.0)
}

/// Derives a deterministic short numeric-ish account handle from a PeerParty [`PeerId`].
pub fn display_handle_of(peer: PeerId) -> String {
    let tail = u32::from_be_bytes([peer.0[12], peer.0[13], peer.0[14], peer.0[15]]);
    format!("pp-{tail:08x}")
}

/// Decodes one ASCII hex nibble into `0..=15`.
#[inline]
fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Recovers a PeerParty [`PeerId`] from a 32-character hex or hyphenated GUID account ID.
pub fn peer_from_account_id(id: &str) -> Option<PeerId> {
    let mut bytes = [0u8; 16];
    let mut nibbles = 0usize;
    for &b in id.trim().as_bytes() {
        if b == b'-' {
            continue;
        }
        if nibbles >= 32 {
            return None;
        }
        let n = hex_nibble(b)?;
        let slot = &mut bytes[nibbles / 2];
        if nibbles & 1 == 0 {
            *slot = n << 4;
        } else {
            *slot |= n;
        }
        nibbles += 1;
    }
    (nibbles == 32).then_some(PeerId(bytes))
}

/// Resolves the local player's `(PeerId, account_id, user_guid, display_name)`.
pub fn local_identity() -> (PeerId, String, String, String) {
    let slot = HookConfig::global().split.player_slot.unwrap_or(0);
    let fallback_peer = PeerId([
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        slot.saturating_add(1) as u8,
    ]);
    let peer = crate::net::lan_if_started().map_or(fallback_peer, |l| l.me());
    let name = crate::net::lan_if_started()
        .map(|l| l.name().to_string())
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| format!("Player{}", slot + 1));
    (peer, account_id_of(peer), user_guid_of(peer), name)
}

/// Resolves the display name for a PeerParty-derived account ID.
pub fn resolve_display_name(account_id: &str) -> String {
    let (_, my_id, _, my_name) = local_identity();
    if account_id.eq_ignore_ascii_case(&my_id) {
        return my_name;
    }
    if let Some(peer) = peer_from_account_id(account_id)
        && let Some(lan) = crate::net::lan_if_started()
        && let Some((_, name)) = lan.peers().into_iter().find(|(id, _)| *id == peer)
        && !name.trim().is_empty()
    {
        return name;
    }
    let tail_start = account_id
        .char_indices()
        .rev()
        .nth(5)
        .map_or(0, |(idx, _)| idx);
    format!("Player-{}", &account_id[tail_start..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_from_account_id_decodes_hex_and_guid() {
        let expected = PeerId([
            0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0xfe, 0xdc, 0xba, 0x98, 0x76, 0x54,
            0x32, 0x10,
        ]);
        assert_eq!(
            peer_from_account_id("0123456789AbCdEfFeDcBa9876543210"),
            Some(expected),
        );
        assert_eq!(
            peer_from_account_id("  01234567-89ab-CDEF-fedc-ba9876543210 \n\t"),
            Some(expected),
        );
    }

    #[test]
    fn peer_from_account_id_rejects_invalid_inputs() {
        // 31-char short
        assert_eq!(
            peer_from_account_id("0123456789abcdef0123456789abcde"),
            None
        );
        // 33-char long
        assert_eq!(
            peer_from_account_id("0123456789abcdef0123456789abcdef0"),
            None
        );
        // Non-hex
        assert_eq!(
            peer_from_account_id("zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"),
            None
        );
        // Sign-prefixed
        assert_eq!(
            peer_from_account_id("+f23456789abcdef0123456789abcdef"),
            None
        );
        // Empty string and whitespace
        assert_eq!(peer_from_account_id(""), None);
        assert_eq!(peer_from_account_id("   \n"), None);
        // Hyphens only
        assert_eq!(peer_from_account_id("----"), None);
        assert_eq!(
            peer_from_account_id("--------------------------------"),
            None
        );
    }
}
