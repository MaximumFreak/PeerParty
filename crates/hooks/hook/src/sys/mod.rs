pub(crate) use peerparty_hook_rt::sys::*;

pub(crate) mod exitlog;
pub(crate) mod swap;

/// The Steam multiplayer methods whose flat function, called on an object that isn't
/// one of PeerParty's stand-ins, means the game plays on steam_api's own objects:
/// a lobby made or an invite sent that way never reaches PeerParty. A flat function
/// that came to PeerParty through the by-name swap isn't traced, and one called on a
/// stand-in goes on to PeerParty's method, so neither is counted.
const MULTIPLAYER: &[&str] = &[
    "SteamAPI_ISteamMatchmaking_CreateLobby",
    "SteamAPI_ISteamMatchmaking_JoinLobby",
    "SteamAPI_ISteamMatchmaking_RequestLobbyList",
    "SteamAPI_ISteamMatchmaking_InviteUserToLobby",
    "SteamAPI_ISteamFriends_ActivateGameOverlayInviteDialog",
    "SteamAPI_ISteamNetworking_SendP2PPacket",
    "SteamAPI_ISteamNetworkingSockets_ConnectP2P",
    "SteamAPI_ISteamNetworkingMessages_SendMessageToUser",
];

/// `name`'s method ("ISteamMatchmaking CreateLobby") when it's one of `MULTIPLAYER` and
/// `this` isn't a stand-in, while PeerParty's Steam layer is on and Steam isn't left on
/// its official servers (there every such call is steam_api's own, as it should be).
fn steam_bypassed(name: &str, this: usize) -> Option<String> {
    if !MULTIPLAYER.contains(&name)
        || this == 0
        || !crate::net::enabled()
        || crate::net::skip("steam")
        || crate::config::modes::official_now("steam")
    {
        return None;
    }
    if crate::steam::obj::is_stand_in(this) {
        return None;
    }
    let (iface, method) = name.strip_prefix("SteamAPI_")?.split_once('_')?;
    Some(format!("{iface} {method}"))
}

/// Wires the host `hook` crate's loader-state and call-observer callbacks into `peerparty_hook_rt`.
pub(crate) fn register_runtime_hooks() {
    peerparty_hook_rt::sys::set_loader_hooks(crate::watch::starting, crate::watch::in_loader);
    peerparty_hook_rt::sys::hook::set_call_observer(peerparty_hook_rt::sys::hook::CallObserver {
        on_call: crate::steam::note_call,
        check_bypass: steam_bypassed,
    });
}
