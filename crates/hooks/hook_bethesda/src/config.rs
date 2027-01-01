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
    vec!["bethesda.net", "*.bethesda.net"]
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

/// Recovers a PeerParty [`PeerId`] from a 32-character hex or hyphenated GUID account ID.
pub fn peer_from_account_id(id: &str) -> Option<PeerId> {
    peerparty_hook_rt::util::encoding::peer_from_hex(id)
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
    let lan = crate::net::lan_if_started();
    let peer = lan.map_or(fallback_peer, |l| l.me());
    let my_id = account_id_of(peer);
    if account_id.eq_ignore_ascii_case(&my_id) {
        let my_name = lan
            .map(|l| l.name().to_string())
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(|| format!("Player{}", slot + 1));
        return my_name;
    }
    if let Some(peer) = peer_from_account_id(account_id)
        && let Some(lan) = lan
        && let Some(name) = lan.peer_name(peer)
        && !name.trim().is_empty()
    {
        return name;
    }
    let tail_start = account_id
        .char_indices()
        .rev()
        .nth(5)
        .map_or(0, |(idx, _)| idx);
    format!(
        "Player-{}",
        account_id.get(tail_start..).unwrap_or(account_id)
    )
}
