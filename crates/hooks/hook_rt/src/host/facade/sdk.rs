//! Compile-time-checked cross-SDK bridge facade.

use std::fmt::Write as _;

use peerparty_core::PeerId;

use crate::host::traits::{
    CurlSdkHost, DemonwareSdkHost, PlatformIdentitySdkHost, PlayFabSdkHost, UgsSdkHost,
    XboxLiveSdkHost,
};

/// Deterministic fallback PlayFab entity ID (uppercase hex of the first 8 bytes).
pub(crate) fn fallback_playfab_entity_of(peer: PeerId) -> String {
    let mut out = String::with_capacity(16);
    for b in peer.0.iter().take(8) {
        let _ = write!(out, "{b:02X}");
    }
    out
}

/// Returns whether general HTTP request tracing is enabled.
pub fn curl_trace() -> bool {
    crate::host::host().is_some_and(CurlSdkHost::curl_trace)
}

/// Returns whether XCurl HTTP request tracing is enabled.
pub fn curl_xcurl_traced() -> bool {
    crate::host::host().is_some_and(CurlSdkHost::curl_xcurl_traced)
}

/// Returns whether the Unity Gaming Services stand-in is wanted.
pub fn ugs_wanted() -> bool {
    crate::host::host().is_some_and(UgsSdkHost::ugs_wanted)
}

/// Returns whether the Demonware stand-in is currently active.
pub fn demonware_active() -> bool {
    crate::host::host().is_some_and(DemonwareSdkHost::demonware_active)
}

/// Returns whether two Steam IDs are in the same Demonware matchmaking session.
pub fn demonware_mm_together(my_steam_id: u64, other_steam_id: u64) -> bool {
    crate::host::host()
        .is_some_and(|h| DemonwareSdkHost::demonware_mm_together(h, my_steam_id, other_steam_id))
}

/// Generates or retrieves a Demonware auth app ticket for the given Steam ID and payload.
pub fn demonware_app_ticket(steam_id: u64, included: &[u8]) -> Vec<u8> {
    crate::host::host().map_or_else(Vec::new, |h| {
        DemonwareSdkHost::demonware_app_ticket(h, steam_id, included)
    })
}

/// Returns whether Demonware LPC storage harvesting is currently requested.
pub fn demonware_harvest_wanted() -> bool {
    crate::host::host().is_some_and(DemonwareSdkHost::demonware_harvest_wanted)
}

/// Records a Demonware LPC file write and whether it has been finalized.
pub fn demonware_note_lpc_write(path: &str, finalized: bool) {
    if let Some(h) = crate::host::host() {
        DemonwareSdkHost::demonware_note_lpc_write(h, path, finalized);
    }
}

/// Returns the address advertised by a player's PlayFab lobby for the given game port.
pub fn playfab_lobby_address(owner: PeerId, port: u16) -> Option<String> {
    crate::host::host().and_then(|h| PlayFabSdkHost::playfab_lobby_address(h, owner, port))
}

/// Resolves a PeerParty [`PeerId`] to its PlayFab entity ID string.
pub fn playfab_entity_of(peer: PeerId) -> String {
    crate::host::host().map_or_else(
        || fallback_playfab_entity_of(peer),
        |h| PlayFabSdkHost::playfab_entity_of(h, peer),
    )
}

/// Returns whether the GFWL stand-in is currently active.
pub fn gfwl_active() -> bool {
    crate::host::host().is_some_and(PlatformIdentitySdkHost::gfwl_active)
}

/// Resolves a PeerParty [`PeerId`] to its GFWL XUID.
pub fn gfwl_peer_xuid(peer: PeerId) -> u64 {
    crate::host::host().map_or_else(
        || peerparty_protocol::saves::lan_gfwl_xuid(&peer.0),
        |h| PlatformIdentitySdkHost::gfwl_peer_xuid(h, peer),
    )
}

/// Resolves a PeerParty [`PeerId`] to its synthetic LAN Steam ID.
pub fn steam_lan_steam_id(peer: PeerId) -> u64 {
    crate::host::host().map_or_else(
        || peerparty_protocol::saves::lan_steam_id(&peer.0),
        |h| PlatformIdentitySdkHost::steam_lan_steam_id(h, peer),
    )
}

/// Returns the EOS product user ID string for the given [`PeerId`].
pub fn eos_product_user_id(peer: PeerId) -> String {
    crate::host::host().map_or_else(
        || peer.hex(),
        |h| PlatformIdentitySdkHost::eos_product_user_id(h, peer),
    )
}

/// Records an observed Xbox Live XUID for the local player.
pub fn xboxlive_learn(xuid: u64) {
    if let Some(h) = crate::host::host() {
        XboxLiveSdkHost::xboxlive_learn(h, xuid);
    }
}

/// Returns the local player's Xbox Live XUID, if known.
pub fn xboxlive_my_xuid() -> Option<u64> {
    crate::host::host().and_then(XboxLiveSdkHost::xboxlive_my_xuid)
}

/// Resolves an Xbox Live XUID to its PeerParty [`PeerId`], if known.
pub fn xboxlive_peer_of(xuid: u64) -> Option<PeerId> {
    crate::host::host().and_then(|h| XboxLiveSdkHost::xboxlive_peer_of(h, xuid))
}
