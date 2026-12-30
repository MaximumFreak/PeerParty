//! PeerParty `InitiateGameConnection` auth blob encoding/verification and LAN game-server check.

use super::{lan, peer_of};

const GAME_CONN_MAGIC: &[u8; 4] = b"PPGC";
pub(super) const PPAT_MAGIC: &[u8; 4] = b"PPAT";
pub(super) const PPAT_LEN: usize = 4 + 32 + 16 + 64;
pub(crate) const GAME_CONN_LEN: usize = 4 + 8 + PPAT_LEN;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum GameConnBlob {
    NotOurs,
    Valid(peerparty_core::PeerId),
    Invalid,
}

/// Writes a PeerParty `InitiateGameConnection` auth blob (`PPGC` + `steam_id` + `PPAT`
/// proof) into `dst`, bounded by `max`. Returns bytes written, or `0` on failure.
pub(crate) fn write_game_conn_blob(dst: *mut u8, max: i32, steam_id: u64, proof: &[u8]) -> i32 {
    if dst.is_null() || max <= 0 || steam_id == 0 || proof.len() != PPAT_LEN {
        return 0;
    }
    if (max as usize) < GAME_CONN_LEN || proof.get(..4) != Some(PPAT_MAGIC.as_slice()) {
        return 0;
    }
    // SAFETY: checked `dst` is non-null and `max >= GAME_CONN_LEN`, and source slices are in bounds.
    unsafe {
        std::ptr::copy_nonoverlapping(GAME_CONN_MAGIC.as_ptr(), dst, 4);
        std::ptr::copy_nonoverlapping(steam_id.to_le_bytes().as_ptr(), dst.add(4), 8);
        std::ptr::copy_nonoverlapping(proof.as_ptr(), dst.add(12), PPAT_LEN);
    }
    GAME_CONN_LEN as i32
}

/// Verifies a `SendUserConnectAndAuthenticate` auth blob. Non-PeerParty blobs return
/// `NotOurs`; PeerParty (`PPGC`) blobs must carry a valid Ed25519 `PPAT` proof.
pub(crate) fn verify_game_conn_blob(blob: &[u8]) -> GameConnBlob {
    if blob.get(..4) != Some(GAME_CONN_MAGIC.as_slice()) {
        return GameConnBlob::NotOurs;
    }
    let Some(id_bytes) = blob.get(4..12).and_then(|s| <[u8; 8]>::try_from(s).ok()) else {
        return GameConnBlob::Invalid;
    };
    let claimed_id = u64::from_le_bytes(id_bytes);
    if claimed_id == 0 {
        return GameConnBlob::Invalid;
    }
    let Some(proof) = blob.get(12..GAME_CONN_LEN) else {
        return GameConnBlob::Invalid;
    };
    if proof.get(..4) != Some(PPAT_MAGIC.as_slice()) {
        return GameConnBlob::Invalid;
    }
    let Some(key) = proof.get(4..36).and_then(|s| <[u8; 32]>::try_from(s).ok()) else {
        return GameConnBlob::Invalid;
    };
    let Some(nonce) = proof.get(36..52).and_then(|s| <[u8; 16]>::try_from(s).ok()) else {
        return GameConnBlob::Invalid;
    };
    let Some(sig) = proof
        .get(52..116)
        .and_then(|s| <[u8; 64]>::try_from(s).ok())
    else {
        return GameConnBlob::Invalid;
    };
    if !peerparty_core::identity_key::ticket_proves(&key, &sig, "", &nonce) {
        return GameConnBlob::Invalid;
    }
    let peer = peerparty_core::PeerId::of_key(&key);
    if claimed_id != crate::steam::ids::lan_steam_id(peer) {
        return GameConnBlob::Invalid;
    }
    GameConnBlob::Valid(peer)
}

pub(super) fn is_peerparty_game_server(server_id: u64, server_ip: u32) -> bool {
    if !crate::steam::lan::real_steam_client() {
        return true;
    }
    if crate::steam::gs::host_of(server_id).is_some() || peer_of(server_id).is_some() {
        return true;
    }
    if server_ip == 0 {
        return crate::steam::gs::my_server_id() != 0 || crate::net::vlan::active();
    }
    let v4 = std::net::Ipv4Addr::from(server_ip);
    if v4.is_loopback()
        || peerparty_core::fwd::is_vlan_ip(v4)
        || peerparty_core::fwd::is_stand_in(v4)
    {
        return true;
    }
    if let Some(lan) = lan() {
        let addr = std::net::IpAddr::V4(v4);
        if lan.any_peer_has_ip(addr) {
            return true;
        }
    }
    false
}
