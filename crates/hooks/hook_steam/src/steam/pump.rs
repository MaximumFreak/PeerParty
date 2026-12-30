//! Top-level Steam LAN attach, flat-export resolution, and event pump wiring.
//!
//! Coordinates `steam::lan`, `steam::obj`, `steam::own`, `steam::mm`, `steam::gs`,
//! `steam::p2p`, and `steam::gns` from one layer above them so none of those modules
//! form import cycles with each other.

use peerparty_core::Event;

use crate::log;
use crate::net::{self, Front};
use crate::steam::abi;
use crate::steam::lan;
use crate::sys::pe::Export;

const GAME_LOBBY_JOIN_REQUESTED: i32 = 333;
const LOBBY_INVITE: i32 = 503;
const FRIEND_RICH_PRESENCE_UPDATE: i32 = 336;
const PERSONA_STATE_CHANGE: i32 = 304;
// EPersonaChange
const CHANGE_NAME: i32 = 0x01;
const CHANGE_STATUS: i32 = 0x02;
const CHANGE_COME_ONLINE: i32 = 0x04;
const CHANGE_GONE_OFFLINE: i32 = 0x08;
const CHANGE_GAME_PLAYED: i32 = 0x10;
const CHANGE_RICH_PRESENCE: i32 = 0x1000;

#[repr(C)]
struct PersonaStateChange {
    steam_id: u64,
    change_flags: i32,
}

/// Steam's `FriendRichPresenceUpdate_t`: `CSteamID` is byte-packed (align 1), so
/// `AppId_t` (`u32`) sets alignment to 4 and total size is 12 bytes (not 16).
#[repr(C, packed(4))]
struct RichPresenceUpdate {
    friend: u64,
    app_id: u32,
}

#[repr(C)]
struct LobbyJoinRequested {
    lobby: u64,
    friend: u64,
}

#[repr(C)]
struct LobbyInvite {
    user: u64,
    lobby: u64,
    game: u64,
}

/// Attaches Steam LAN shim handlers to exported functions in `module_name`.
pub fn attach(base: usize, module_name: &str, exports: &[Export]) {
    abi::set_real_method(crate::steam::obj::real_method);
    abi::set_unwrap(crate::steam::obj::unwrap);
    abi::set_seen(crate::steam::obj::seen);
    abi::set_flat_id(crate::steam::obj::flat_id);
    abi::set_own_hooks(lan::sync_own_id, lan::own_id_on);
    abi::set_pump(pump);
    lan::register_exports(exports);
    crate::steam::obj::note_flat(exports);
    crate::steam::own::note(exports);
    crate::steam::note_dispatch(exports);
    peerparty_hook_rt::host::swap::register(base, module_name, resolve);
    net::subscribe(Front::Steam);
    lan::mark_on();
    log!("steam-lan on for {module_name}: LAN peers are friends, invites go over the LAN");
}

fn resolve(name: &str) -> Option<usize> {
    if name == "SteamAPI_ISteamFriends_GetFriendByIndex" {
        return lan::resolve_friend_by_index(crate::steam::obj::flat_returns_class());
    }
    if let Some(f) = lan::resolve_lan(name) {
        return Some(f);
    }
    crate::steam::dispatch_swap(name)
        .or_else(|| crate::steam::own::resolve(name))
        .or_else(|| crate::steam::obj::flat_swap(name))
}

/// Runs from the game's Steam dispatch (RunFrame / RunCallbacks).
pub fn pump() {
    if !lan::on() {
        return;
    }
    let _ = lan::my_steam_id();
    if lan::take_needs_publish() {
        lan::publish_presence();
    }
    crate::steam::mm::tick();
    crate::steam::gns::tick();
    crate::steam::gs::tick();
    crate::steam::gs::finish_empty();
    for ev in net::take(Front::Steam) {
        if matches!(
            ev,
            Event::PeerJoined(_) | Event::PeerLeft(_) | Event::PresenceChanged(_)
        ) {
            lan::ids_changed();
        }
        crate::steam::mm::on_event(&ev);
        crate::steam::gs::on_event(&ev);
        crate::steam::p2p::on_event(&ev);
        crate::steam::gns::on_event(&ev);
        match ev {
            Event::PeerJoined(p) => crate::steam::inject(
                PERSONA_STATE_CHANGE,
                abi::bytes(&PersonaStateChange {
                    steam_id: lan::steam_id(p),
                    change_flags: CHANGE_COME_ONLINE
                        | CHANGE_NAME
                        | CHANGE_STATUS
                        | CHANGE_GAME_PLAYED,
                }),
            ),
            Event::PeerLeft(p) => crate::steam::inject(
                PERSONA_STATE_CHANGE,
                abi::bytes(&PersonaStateChange {
                    steam_id: lan::steam_id(p),
                    change_flags: CHANGE_GONE_OFFLINE,
                }),
            ),
            Event::PresenceChanged(p) => {
                let id = lan::steam_id(p);
                crate::steam::inject(
                    FRIEND_RICH_PRESENCE_UPDATE,
                    abi::bytes(&RichPresenceUpdate {
                        friend: id,
                        app_id: lan::app_id(),
                    }),
                );
                crate::steam::inject(
                    PERSONA_STATE_CHANGE,
                    abi::bytes(&PersonaStateChange {
                        steam_id: id,
                        change_flags: CHANGE_RICH_PRESENCE,
                    }),
                );
            }
            Event::Invite {
                from,
                lobby: Some(lobby),
                connect,
            } if lobby.namespace == crate::steam::mm::NS
                && (connect.is_empty() || crate::steam::delivers(GAME_LOBBY_JOIN_REQUESTED)) =>
            {
                let lobby_id = crate::steam::mm::remember(&lobby);
                let friend = lan::steam_id(from);
                let decision = crate::invite::decision(from, &connect, Some(&lobby));
                log!(
                    "steam-lan invite from {from} to lobby {lobby_id} {}",
                    if decision.accept() {
                        "accepted"
                    } else {
                        "passed to the game; waiting for the player"
                    }
                );
                if decision == crate::invite::Decision::Forced {
                    // The game heard of it already (LobbyInvite_t); now it's accepted.
                } else {
                    crate::steam::inject(
                        LOBBY_INVITE,
                        abi::bytes(&LobbyInvite {
                            user: friend,
                            lobby: lobby_id,
                            game: lan::app_id() as u64,
                        }),
                    );
                }
                if decision.accept() {
                    crate::steam::inject(
                        GAME_LOBBY_JOIN_REQUESTED,
                        abi::bytes(&LobbyJoinRequested {
                            lobby: lobby_id,
                            friend,
                        }),
                    );
                }
            }
            Event::Invite {
                from,
                connect,
                lobby,
            } if !connect.is_empty() => {
                // Steam has no "invite received" for a rich presence join: it waits for
                // the player in the overlay.
                if !crate::invite::decision(from, &connect, lobby.as_ref()).accept() {
                    log!("steam-lan invite from {from} waits for the player: connect={connect}");
                    continue;
                }
                if crate::steam::gs::is_server_invite(&connect) {
                    // Not a string for the game: the sender's game server, joined as
                    // the overlay's Join would.
                    if lobby.is_some() {
                        continue;
                    }
                    log!("steam-lan invite from {from} to their game server accepted");
                    if !crate::steam::gs::join_server(from) {
                        log!(
                            "steam-lan invite from {from}: they host no game server we can join now"
                        );
                    }
                    continue;
                }
                log!("steam-lan invite from {from} accepted: connect={connect}");
                lan::rich_presence_join(from, &connect);
            }
            _ => {}
        }
    }
}
