//! EOS Sessions on the LAN core's lobbies (namespace "eos.session"). This layer's rules:
//!
//! - a new session is Pending; StartSession makes it InProgress and EndSession Ended.
//! - the host is registered in its own session; only a registered player registers
//!   others, and open connections are capacity minus registered players.
//! - destroying a session we host ends it for everyone; one we joined, we just leave.
//!
//! Sessions are named locally ("GameSession"); the core lobby id is the session id.
//! The host address, join-in-progress, state and registered players ride along as
//! hidden attributes ("PeerParty:..."), never listed to the game. A session whose
//! host never set an address reads as the host's LAN IP on the other copies.

#[path = "sessions_events.rs"]
mod events;
mod lifecycle;
#[path = "sessions_query_events.rs"]
mod query_events;
#[path = "sessions_state.rs"]
mod state;

pub use events::on_event;
pub(super) use state::{NS, current, is_session};

#[cfg(test)]
use state::*;

#[cfg(test)]
use std::ffi::c_char;

#[cfg(test)]
use peerparty_core::{Attr, Lobby, LobbyError, Value};

#[cfg(test)]
use super::abi::{self, result::*};
#[cfg(test)]
use super::ids;
#[cfg(test)]
use super::shared_handles::handle_key;

#[cfg(test)]
use lifecycle::{players, players_done};

use lifecycle::{
    create_modification, destroy_session, end_session, join_session, mod_add_attribute, mod_ignore,
    mod_remove_attribute, mod_set_bucket, mod_set_host, mod_set_invites, mod_set_jip, mod_set_max,
    mod_set_permission, register_players, start_session, unregister_players, update_modification,
    update_session,
};
use query_events::{
    active_copy_info, active_player_by_index, active_player_count, active_release, copy_active,
    copy_by_invite, copy_by_ui_event, copy_for_presence, create_search, details_attr_by_index,
    details_attr_by_key, details_attr_count, details_copy_info, details_release, dump_state, free,
    invite_count, invite_id_by_index, is_user_in_session, mod_release, notify_invite_accepted,
    notify_invite_received, notify_join_accepted, notify_never, query_invites, reject_invite,
    remove_notify, search_copy, search_count, search_find, search_release, search_remove_parameter,
    search_set_id, search_set_max, search_set_parameter, search_set_target, send_invite,
};

pub fn resolve(name: &str) -> Option<usize> {
    Some(match name {
        "EOS_Sessions_CreateSessionModification" => create_modification as *const () as usize,
        "EOS_Sessions_UpdateSessionModification" => update_modification as *const () as usize,
        "EOS_Sessions_UpdateSession" => update_session as *const () as usize,
        "EOS_Sessions_DestroySession" => destroy_session as *const () as usize,
        "EOS_Sessions_JoinSession" => join_session as *const () as usize,
        "EOS_Sessions_StartSession" => start_session as *const () as usize,
        "EOS_Sessions_EndSession" => end_session as *const () as usize,
        "EOS_Sessions_RegisterPlayers" => register_players as *const () as usize,
        "EOS_Sessions_UnregisterPlayers" => unregister_players as *const () as usize,
        "EOS_Sessions_SendInvite" => send_invite as *const () as usize,
        "EOS_Sessions_RejectInvite" => reject_invite as *const () as usize,
        "EOS_Sessions_QueryInvites" => query_invites as *const () as usize,
        "EOS_Sessions_GetInviteCount" => invite_count as *const () as usize,
        "EOS_Sessions_GetInviteIdByIndex" => invite_id_by_index as *const () as usize,
        "EOS_Sessions_CreateSessionSearch" => create_search as *const () as usize,
        "EOS_Sessions_CopyActiveSessionHandle" => copy_active as *const () as usize,
        "EOS_Sessions_CopySessionHandleByInviteId" => copy_by_invite as *const () as usize,
        "EOS_Sessions_CopySessionHandleByUiEventId" => copy_by_ui_event as *const () as usize,
        "EOS_Sessions_CopySessionHandleForPresence" => copy_for_presence as *const () as usize,
        "EOS_Sessions_IsUserInSession" => is_user_in_session as *const () as usize,
        "EOS_Sessions_DumpSessionState" => dump_state as *const () as usize,
        "EOS_Sessions_AddNotifySessionInviteReceived" => {
            notify_invite_received as *const () as usize
        }
        "EOS_Sessions_AddNotifySessionInviteAccepted" => {
            notify_invite_accepted as *const () as usize
        }
        "EOS_Sessions_AddNotifyJoinSessionAccepted" => notify_join_accepted as *const () as usize,
        n if n.starts_with("EOS_Sessions_AddNotify") => notify_never as *const () as usize,
        n if n.starts_with("EOS_Sessions_RemoveNotify") => remove_notify as *const () as usize,

        "EOS_SessionModification_SetBucketId" => mod_set_bucket as *const () as usize,
        "EOS_SessionModification_SetHostAddress" => mod_set_host as *const () as usize,
        "EOS_SessionModification_SetPermissionLevel" => mod_set_permission as *const () as usize,
        "EOS_SessionModification_SetJoinInProgressAllowed" => mod_set_jip as *const () as usize,
        "EOS_SessionModification_SetMaxPlayers" => mod_set_max as *const () as usize,
        "EOS_SessionModification_SetInvitesAllowed" => mod_set_invites as *const () as usize,
        "EOS_SessionModification_SetAllowedPlatformIds" => mod_ignore as *const () as usize,
        "EOS_SessionModification_AddAttribute" => mod_add_attribute as *const () as usize,
        "EOS_SessionModification_RemoveAttribute" => mod_remove_attribute as *const () as usize,
        "EOS_SessionModification_Release" => mod_release as *const () as usize,

        "EOS_SessionSearch_SetParameter" => search_set_parameter as *const () as usize,
        "EOS_SessionSearch_RemoveParameter" => search_remove_parameter as *const () as usize,
        "EOS_SessionSearch_SetSessionId" => search_set_id as *const () as usize,
        "EOS_SessionSearch_SetTargetUserId" => search_set_target as *const () as usize,
        "EOS_SessionSearch_SetMaxResults" => search_set_max as *const () as usize,
        "EOS_SessionSearch_Find" => search_find as *const () as usize,
        "EOS_SessionSearch_GetSearchResultCount" => search_count as *const () as usize,
        "EOS_SessionSearch_CopySearchResultByIndex" => search_copy as *const () as usize,
        "EOS_SessionSearch_Release" => search_release as *const () as usize,

        "EOS_SessionDetails_CopyInfo" => details_copy_info as *const () as usize,
        "EOS_SessionDetails_GetSessionAttributeCount" => details_attr_count as *const () as usize,
        "EOS_SessionDetails_CopySessionAttributeByIndex" => {
            details_attr_by_index as *const () as usize
        }
        "EOS_SessionDetails_CopySessionAttributeByKey" => details_attr_by_key as *const () as usize,
        "EOS_SessionDetails_Release" => details_release as *const () as usize,
        "EOS_SessionDetails_Info_Release"
        | "EOS_SessionDetails_Attribute_Release"
        | "EOS_ActiveSession_Info_Release" => free as *const () as usize,

        "EOS_ActiveSession_CopyInfo" => active_copy_info as *const () as usize,
        "EOS_ActiveSession_GetRegisteredPlayerCount" => active_player_count as *const () as usize,
        "EOS_ActiveSession_GetRegisteredPlayerByIndex" => {
            active_player_by_index as *const () as usize
        }
        "EOS_ActiveSession_Release" => active_release as *const () as usize,
        _ => return None,
    })
}

#[cfg(test)]
#[path = "sessions_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "sessions_tests_extra.rs"]
mod tests_extra;
