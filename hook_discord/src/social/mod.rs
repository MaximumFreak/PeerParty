//! Discord Social SDK (`discord_partner_sdk.dll`) on PeerParty's LAN.
//!
//! Intercepts the C ABI (`cdiscord.h`) via name-based swap (`swap::register`),
//! leaving the DLL's own allocator (`Discord_Alloc` / `Discord_Free` /
//! `Discord_FreeProperties`) and stateless version/enum string helpers intact.
//! Clients authenticate locally, see LAN peers as friends, publish rich presence
//! and activity invites through PeerParty's LAN engine, join secret-keyed lobbies
//! in the `discord.lobby` namespace, and exchange lobby and direct messages over
//! LAN sockets.

pub mod abi;
mod client;
mod handles;
mod state;
#[cfg(test)]
mod tests;

use peerparty_core::Lobby;

use crate::discord::NS;
use crate::discord::state::lan;
use crate::net::{self, Front};
use crate::sys::pe::Export;
use crate::{log, swap};

use abi::set_real_allocator;
use state::{active_social, lock_social};

/// Registers name-based swaps for `discord_partner_sdk.dll` exports.
pub fn attach(base: usize, name: &str, exports: &[Export]) -> Vec<usize> {
    let alloc_addr = exports
        .iter()
        .find(|e| e.name == "Discord_Alloc")
        .map_or(0, |e| e.addr as usize);
    let free_addr = exports
        .iter()
        .find(|e| e.name == "Discord_Free")
        .map_or(0, |e| e.addr as usize);
    if alloc_addr != 0 && free_addr != 0 {
        set_real_allocator(alloc_addr, free_addr);
    }
    swap::register(base, name, resolve);
    net::subscribe(Front::Discord);
    let hooked: Vec<usize> = exports
        .iter()
        .filter(|e| resolve(&e.name).is_some())
        .map(|e| e.addr as usize)
        .collect();
    log!(
        "discord-social on for {name}: LAN players are friends, lobbies/invites/chat go over the LAN ({} exports swapped)",
        hooked.len()
    );
    hooked
}

/// Our published Discord Social SDK activity join secret, if any.
pub fn my_connect() -> Option<String> {
    let state = active_social()?;
    let st = lock_social(&state, "discord.social.connect");
    st.activity
        .as_ref()
        .and_then(|a| a.secrets.as_ref())
        .map(|s| s.join.clone())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            st.lobbies
                .values()
                .next()
                .map(|l| l.secret.clone())
                .filter(|s| !s.is_empty())
        })
}

/// Our currently connected Discord Social LAN lobby, if any.
pub fn current_lobby() -> Option<Lobby> {
    let state = active_social()?;
    let lan_id = {
        let st = lock_social(&state, "discord.social.lobby");
        st.lobbies.values().next().map(|l| l.lan_id.clone())
    }?;
    lan()?.lobby(&lan_id).filter(|l| l.namespace == NS)
}

/// Whether the game has registered Discord Social activity join/invite listeners.
pub fn takes_joins() -> bool {
    let Some(state) = active_social() else {
        return false;
    };
    let st = lock_social(&state, "discord.social.joins");
    st.on_activity_join.is_some()
        || st.on_activity_join_with_app.is_some()
        || st.on_activity_invite_created.is_some()
}

pub(crate) fn resolve(name: &str) -> Option<usize> {
    let addr = match name {
        "Discord_Client_AbortAuthorize" => {
            client::Discord_Client_AbortAuthorize as *const () as usize
        }
        "Discord_Client_AbortGetTokenFromDevice" => {
            client::Discord_Client_AbortGetTokenFromDevice as *const () as usize
        }
        "Discord_Client_AcceptActivityInvite" => {
            client::Discord_Client_AcceptActivityInvite as *const () as usize
        }
        "Discord_Client_AcceptDiscordFriendRequest" => {
            client::Discord_Client_AcceptDiscordFriendRequest as *const () as usize
        }
        "Discord_Client_AcceptGameFriendRequest" => {
            client::Discord_Client_AcceptGameFriendRequest as *const () as usize
        }
        "Discord_Client_AddLogCallback" => {
            client::Discord_Client_AddLogCallback as *const () as usize
        }
        "Discord_Client_AddVoiceLogCallback" => {
            client::Discord_Client_AddVoiceLogCallback as *const () as usize
        }
        "Discord_Client_Authorize" => client::Discord_Client_Authorize as *const () as usize,
        "Discord_Client_BlockUser" => client::Discord_Client_BlockUser as *const () as usize,
        "Discord_Client_CanOpenMessageInDiscord" => {
            client::Discord_Client_CanOpenMessageInDiscord as *const () as usize
        }
        "Discord_Client_CancelDiscordFriendRequest" => {
            client::Discord_Client_CancelDiscordFriendRequest as *const () as usize
        }
        "Discord_Client_CancelGameFriendRequest" => {
            client::Discord_Client_CancelGameFriendRequest as *const () as usize
        }
        "Discord_Client_ClearRichPresence" => {
            client::Discord_Client_ClearRichPresence as *const () as usize
        }
        "Discord_Client_CloseAuthorizeDeviceScreen" => {
            client::Discord_Client_CloseAuthorizeDeviceScreen as *const () as usize
        }
        "Discord_Client_Connect" => client::Discord_Client_Connect as *const () as usize,
        "Discord_Client_CreateAuthorizationCodeVerifier" => {
            client::Discord_Client_CreateAuthorizationCodeVerifier as *const () as usize
        }
        "Discord_Client_CreateOrJoinLobby" => {
            client::Discord_Client_CreateOrJoinLobby as *const () as usize
        }
        "Discord_Client_CreateOrJoinLobbyWithMetadata" => {
            client::Discord_Client_CreateOrJoinLobbyWithMetadata as *const () as usize
        }
        "Discord_Client_DeleteUserMessage" => {
            client::Discord_Client_DeleteUserMessage as *const () as usize
        }
        "Discord_Client_Disconnect" => client::Discord_Client_Disconnect as *const () as usize,
        "Discord_Client_Drop" => client::Discord_Client_Drop as *const () as usize,
        "Discord_Client_EditUserMessage" => {
            client::Discord_Client_EditUserMessage as *const () as usize
        }
        "Discord_Client_EndCall" => client::Discord_Client_EndCall as *const () as usize,
        "Discord_Client_EndCalls" => client::Discord_Client_EndCalls as *const () as usize,
        "Discord_Client_ExchangeChildToken" => {
            client::Discord_Client_ExchangeChildToken as *const () as usize
        }
        "Discord_Client_FetchCurrentUser" => {
            client::Discord_Client_FetchCurrentUser as *const () as usize
        }
        "Discord_Client_GetApplicationId" => {
            client::Discord_Client_GetApplicationId as *const () as usize
        }
        "Discord_Client_GetCall" => client::Discord_Client_GetCall as *const () as usize,
        "Discord_Client_GetCalls" => client::Discord_Client_GetCalls as *const () as usize,
        "Discord_Client_GetChannelHandle" => {
            client::Discord_Client_GetChannelHandle as *const () as usize
        }
        "Discord_Client_GetCurrentInputDevice" => {
            client::Discord_Client_GetCurrentInputDevice as *const () as usize
        }
        "Discord_Client_GetCurrentOutputDevice" => {
            client::Discord_Client_GetCurrentOutputDevice as *const () as usize
        }
        "Discord_Client_GetCurrentUser" => {
            client::Discord_Client_GetCurrentUser as *const () as usize
        }
        "Discord_Client_GetCurrentUserV2" => {
            client::Discord_Client_GetCurrentUserV2 as *const () as usize
        }
        "Discord_Client_GetDiscordClientConnectedUser" => {
            client::Discord_Client_GetDiscordClientConnectedUser as *const () as usize
        }
        "Discord_Client_GetDiscordClientGuildVoiceChannel" => {
            client::Discord_Client_GetDiscordClientGuildVoiceChannel as *const () as usize
        }
        "Discord_Client_GetDiscordClientGuildVoiceChannels" => {
            client::Discord_Client_GetDiscordClientGuildVoiceChannels as *const () as usize
        }
        "Discord_Client_GetGuildChannels" => {
            client::Discord_Client_GetGuildChannels as *const () as usize
        }
        "Discord_Client_GetInputDevices" => {
            client::Discord_Client_GetInputDevices as *const () as usize
        }
        "Discord_Client_GetInputVolume" => {
            client::Discord_Client_GetInputVolume as *const () as usize
        }
        "Discord_Client_GetLobbyHandle" => {
            client::Discord_Client_GetLobbyHandle as *const () as usize
        }
        "Discord_Client_GetLobbyIds" => client::Discord_Client_GetLobbyIds as *const () as usize,
        "Discord_Client_GetLobbyMessagesWithLimit" => {
            client::Discord_Client_GetLobbyMessagesWithLimit as *const () as usize
        }
        "Discord_Client_GetMessageHandle" => {
            client::Discord_Client_GetMessageHandle as *const () as usize
        }
        "Discord_Client_GetOutputDevices" => {
            client::Discord_Client_GetOutputDevices as *const () as usize
        }
        "Discord_Client_GetOutputVolume" => {
            client::Discord_Client_GetOutputVolume as *const () as usize
        }
        "Discord_Client_GetProvisionalToken" => {
            client::Discord_Client_GetProvisionalToken as *const () as usize
        }
        "Discord_Client_GetRelationshipHandle" => {
            client::Discord_Client_GetRelationshipHandle as *const () as usize
        }
        "Discord_Client_GetRelationships" => {
            client::Discord_Client_GetRelationships as *const () as usize
        }
        "Discord_Client_GetRelationshipsByGroup" => {
            client::Discord_Client_GetRelationshipsByGroup as *const () as usize
        }
        "Discord_Client_GetSelfDeafAll" => {
            client::Discord_Client_GetSelfDeafAll as *const () as usize
        }
        "Discord_Client_GetSelfMuteAll" => {
            client::Discord_Client_GetSelfMuteAll as *const () as usize
        }
        "Discord_Client_GetStatus" => client::Discord_Client_GetStatus as *const () as usize,
        "Discord_Client_GetToken" => client::Discord_Client_GetToken as *const () as usize,
        "Discord_Client_GetTokenFromDevice" => {
            client::Discord_Client_GetTokenFromDevice as *const () as usize
        }
        "Discord_Client_GetTokenFromDeviceProvisionalMerge" => {
            client::Discord_Client_GetTokenFromDeviceProvisionalMerge as *const () as usize
        }
        "Discord_Client_GetTokenFromProvisionalMerge" => {
            client::Discord_Client_GetTokenFromProvisionalMerge as *const () as usize
        }
        "Discord_Client_GetUser" => client::Discord_Client_GetUser as *const () as usize,
        "Discord_Client_GetUserGuilds" => {
            client::Discord_Client_GetUserGuilds as *const () as usize
        }
        "Discord_Client_GetUserMessageSummaries" => {
            client::Discord_Client_GetUserMessageSummaries as *const () as usize
        }
        "Discord_Client_GetUserMessagesWithLimit" => {
            client::Discord_Client_GetUserMessagesWithLimit as *const () as usize
        }
        "Discord_Client_GetVoiceSettings" => {
            client::Discord_Client_GetVoiceSettings as *const () as usize
        }
        "Discord_Client_Init" => client::Discord_Client_Init as *const () as usize,
        "Discord_Client_InitWithBases" => {
            client::Discord_Client_InitWithBases as *const () as usize
        }
        "Discord_Client_InitWithOptions" => {
            client::Discord_Client_InitWithOptions as *const () as usize
        }
        "Discord_Client_IsAuthenticated" => {
            client::Discord_Client_IsAuthenticated as *const () as usize
        }
        "Discord_Client_IsDiscordAppInstalled" => {
            client::Discord_Client_IsDiscordAppInstalled as *const () as usize
        }
        "Discord_Client_JoinDiscordClientGuildVoiceChannel" => {
            client::Discord_Client_JoinDiscordClientGuildVoiceChannel as *const () as usize
        }
        "Discord_Client_JoinLinkedLobbyGuild" => {
            client::Discord_Client_JoinLinkedLobbyGuild as *const () as usize
        }
        "Discord_Client_LeaveDiscordClientGuildVoiceChannel" => {
            client::Discord_Client_LeaveDiscordClientGuildVoiceChannel as *const () as usize
        }
        "Discord_Client_LeaveLobby" => client::Discord_Client_LeaveLobby as *const () as usize,
        "Discord_Client_LinkChannelToLobby" => {
            client::Discord_Client_LinkChannelToLobby as *const () as usize
        }
        "Discord_Client_OpenAuthorizeDeviceScreen" => {
            client::Discord_Client_OpenAuthorizeDeviceScreen as *const () as usize
        }
        "Discord_Client_OpenConnectedGamesSettingsInDiscord" => {
            client::Discord_Client_OpenConnectedGamesSettingsInDiscord as *const () as usize
        }
        "Discord_Client_OpenMessageInDiscord" => {
            client::Discord_Client_OpenMessageInDiscord as *const () as usize
        }
        "Discord_Client_ProvisionalUserMergeCompleted" => {
            client::Discord_Client_ProvisionalUserMergeCompleted as *const () as usize
        }
        "Discord_Client_RefreshToken" => client::Discord_Client_RefreshToken as *const () as usize,
        "Discord_Client_RegisterAuthorizeRequestCallback" => {
            client::Discord_Client_RegisterAuthorizeRequestCallback as *const () as usize
        }
        "Discord_Client_RegisterLaunchCommand" => {
            client::Discord_Client_RegisterLaunchCommand as *const () as usize
        }
        "Discord_Client_RegisterLaunchSteamApplication" => {
            client::Discord_Client_RegisterLaunchSteamApplication as *const () as usize
        }
        "Discord_Client_RejectDiscordFriendRequest" => {
            client::Discord_Client_RejectDiscordFriendRequest as *const () as usize
        }
        "Discord_Client_RejectGameFriendRequest" => {
            client::Discord_Client_RejectGameFriendRequest as *const () as usize
        }
        "Discord_Client_RemoveAuthorizeRequestCallback" => {
            client::Discord_Client_RemoveAuthorizeRequestCallback as *const () as usize
        }
        "Discord_Client_RemoveDiscordAndGameFriend" => {
            client::Discord_Client_RemoveDiscordAndGameFriend as *const () as usize
        }
        "Discord_Client_RemoveGameFriend" => {
            client::Discord_Client_RemoveGameFriend as *const () as usize
        }
        "Discord_Client_RevokeToken" => client::Discord_Client_RevokeToken as *const () as usize,
        "Discord_Client_SearchFriendsByUsername" => {
            client::Discord_Client_SearchFriendsByUsername as *const () as usize
        }
        "Discord_Client_SendActivityInvite" => {
            client::Discord_Client_SendActivityInvite as *const () as usize
        }
        "Discord_Client_SendActivityJoinRequest" => {
            client::Discord_Client_SendActivityJoinRequest as *const () as usize
        }
        "Discord_Client_SendActivityJoinRequestReply" => {
            client::Discord_Client_SendActivityJoinRequestReply as *const () as usize
        }
        "Discord_Client_SendDiscordFriendRequest" => {
            client::Discord_Client_SendDiscordFriendRequest as *const () as usize
        }
        "Discord_Client_SendDiscordFriendRequestById" => {
            client::Discord_Client_SendDiscordFriendRequestById as *const () as usize
        }
        "Discord_Client_SendGameFriendRequest" => {
            client::Discord_Client_SendGameFriendRequest as *const () as usize
        }
        "Discord_Client_SendGameFriendRequestById" => {
            client::Discord_Client_SendGameFriendRequestById as *const () as usize
        }
        "Discord_Client_SendLobbyMessage" => {
            client::Discord_Client_SendLobbyMessage as *const () as usize
        }
        "Discord_Client_SendLobbyMessageWithMetadata" => {
            client::Discord_Client_SendLobbyMessageWithMetadata as *const () as usize
        }
        "Discord_Client_SendUserMessage" => {
            client::Discord_Client_SendUserMessage as *const () as usize
        }
        "Discord_Client_SendUserMessageWithMetadata" => {
            client::Discord_Client_SendUserMessageWithMetadata as *const () as usize
        }
        "Discord_Client_SetActivityInviteCreatedCallback" => {
            client::Discord_Client_SetActivityInviteCreatedCallback as *const () as usize
        }
        "Discord_Client_SetActivityInviteUpdatedCallback" => {
            client::Discord_Client_SetActivityInviteUpdatedCallback as *const () as usize
        }
        "Discord_Client_SetActivityJoinCallback" => {
            client::Discord_Client_SetActivityJoinCallback as *const () as usize
        }
        "Discord_Client_SetActivityJoinWithApplicationCallback" => {
            client::Discord_Client_SetActivityJoinWithApplicationCallback as *const () as usize
        }
        "Discord_Client_SetAecDump" => client::Discord_Client_SetAecDump as *const () as usize,
        "Discord_Client_SetApplicationId" => {
            client::Discord_Client_SetApplicationId as *const () as usize
        }
        "Discord_Client_SetAuthorizeDeviceScreenClosedCallback" => {
            client::Discord_Client_SetAuthorizeDeviceScreenClosedCallback as *const () as usize
        }
        "Discord_Client_SetAutomaticGainControl" => {
            client::Discord_Client_SetAutomaticGainControl as *const () as usize
        }
        "Discord_Client_SetDeviceChangeCallback" => {
            client::Discord_Client_SetDeviceChangeCallback as *const () as usize
        }
        "Discord_Client_SetDiscordClientGuildVoiceChannelErrorCallback" => {
            client::Discord_Client_SetDiscordClientGuildVoiceChannelErrorCallback as *const ()
                as usize
        }
        "Discord_Client_SetDiscordClientGuildVoiceMemberAddedCallback" => {
            client::Discord_Client_SetDiscordClientGuildVoiceMemberAddedCallback as *const ()
                as usize
        }
        "Discord_Client_SetDiscordClientGuildVoiceMemberRemovedCallback" => {
            client::Discord_Client_SetDiscordClientGuildVoiceMemberRemovedCallback as *const ()
                as usize
        }
        "Discord_Client_SetDiscordClientGuildVoiceMemberUpdatedCallback" => {
            client::Discord_Client_SetDiscordClientGuildVoiceMemberUpdatedCallback as *const ()
                as usize
        }
        "Discord_Client_SetDiscordClientGuildVoiceSpeakingStartedCallback" => {
            client::Discord_Client_SetDiscordClientGuildVoiceSpeakingStartedCallback as *const ()
                as usize
        }
        "Discord_Client_SetDiscordClientGuildVoiceSpeakingStoppedCallback" => {
            client::Discord_Client_SetDiscordClientGuildVoiceSpeakingStoppedCallback as *const ()
                as usize
        }
        "Discord_Client_SetDiscordClientVoiceChannelSelectedCallback" => {
            client::Discord_Client_SetDiscordClientVoiceChannelSelectedCallback as *const ()
                as usize
        }
        "Discord_Client_SetDiscordClientVoiceConnectionStatusChangedCallback" => {
            client::Discord_Client_SetDiscordClientVoiceConnectionStatusChangedCallback as *const ()
                as usize
        }
        "Discord_Client_SetEchoCancellation" => {
            client::Discord_Client_SetEchoCancellation as *const () as usize
        }
        "Discord_Client_SetEngineManagedAudioSession" => {
            client::Discord_Client_SetEngineManagedAudioSession as *const () as usize
        }
        "Discord_Client_SetGameWindowPid" => {
            client::Discord_Client_SetGameWindowPid as *const () as usize
        }
        "Discord_Client_SetHttpRequestTimeout" => {
            client::Discord_Client_SetHttpRequestTimeout as *const () as usize
        }
        "Discord_Client_SetInputDevice" => {
            client::Discord_Client_SetInputDevice as *const () as usize
        }
        "Discord_Client_SetInputVolume" => {
            client::Discord_Client_SetInputVolume as *const () as usize
        }
        "Discord_Client_SetLobbyCreatedCallback" => {
            client::Discord_Client_SetLobbyCreatedCallback as *const () as usize
        }
        "Discord_Client_SetLobbyDeletedCallback" => {
            client::Discord_Client_SetLobbyDeletedCallback as *const () as usize
        }
        "Discord_Client_SetLobbyMemberAddedCallback" => {
            client::Discord_Client_SetLobbyMemberAddedCallback as *const () as usize
        }
        "Discord_Client_SetLobbyMemberRemovedCallback" => {
            client::Discord_Client_SetLobbyMemberRemovedCallback as *const () as usize
        }
        "Discord_Client_SetLobbyMemberUpdatedCallback" => {
            client::Discord_Client_SetLobbyMemberUpdatedCallback as *const () as usize
        }
        "Discord_Client_SetLobbyUpdatedCallback" => {
            client::Discord_Client_SetLobbyUpdatedCallback as *const () as usize
        }
        "Discord_Client_SetLogDir" => client::Discord_Client_SetLogDir as *const () as usize,
        "Discord_Client_SetMessageCreatedCallback" => {
            client::Discord_Client_SetMessageCreatedCallback as *const () as usize
        }
        "Discord_Client_SetMessageDeletedCallback" => {
            client::Discord_Client_SetMessageDeletedCallback as *const () as usize
        }
        "Discord_Client_SetMessageUpdatedCallback" => {
            client::Discord_Client_SetMessageUpdatedCallback as *const () as usize
        }
        "Discord_Client_SetNoAudioInputCallback" => {
            client::Discord_Client_SetNoAudioInputCallback as *const () as usize
        }
        "Discord_Client_SetNoAudioInputThreshold" => {
            client::Discord_Client_SetNoAudioInputThreshold as *const () as usize
        }
        "Discord_Client_SetNoiseCancellation" => {
            client::Discord_Client_SetNoiseCancellation as *const () as usize
        }
        "Discord_Client_SetNoiseSuppression" => {
            client::Discord_Client_SetNoiseSuppression as *const () as usize
        }
        "Discord_Client_SetOnlineStatus" => {
            client::Discord_Client_SetOnlineStatus as *const () as usize
        }
        "Discord_Client_SetOpusHardwareCoding" => {
            client::Discord_Client_SetOpusHardwareCoding as *const () as usize
        }
        "Discord_Client_SetOutputDevice" => {
            client::Discord_Client_SetOutputDevice as *const () as usize
        }
        "Discord_Client_SetOutputVolume" => {
            client::Discord_Client_SetOutputVolume as *const () as usize
        }
        "Discord_Client_SetRelationshipCreatedCallback" => {
            client::Discord_Client_SetRelationshipCreatedCallback as *const () as usize
        }
        "Discord_Client_SetRelationshipDeletedCallback" => {
            client::Discord_Client_SetRelationshipDeletedCallback as *const () as usize
        }
        "Discord_Client_SetRelationshipGroupsUpdatedCallback" => {
            client::Discord_Client_SetRelationshipGroupsUpdatedCallback as *const () as usize
        }
        "Discord_Client_SetSelfDeafAll" => {
            client::Discord_Client_SetSelfDeafAll as *const () as usize
        }
        "Discord_Client_SetSelfMuteAll" => {
            client::Discord_Client_SetSelfMuteAll as *const () as usize
        }
        "Discord_Client_SetShowingChat" => {
            client::Discord_Client_SetShowingChat as *const () as usize
        }
        "Discord_Client_SetSpeakerMode" => {
            client::Discord_Client_SetSpeakerMode as *const () as usize
        }
        "Discord_Client_SetStatusChangedCallback" => {
            client::Discord_Client_SetStatusChangedCallback as *const () as usize
        }
        "Discord_Client_SetThreadPriority" => {
            client::Discord_Client_SetThreadPriority as *const () as usize
        }
        "Discord_Client_SetTokenExpirationCallback" => {
            client::Discord_Client_SetTokenExpirationCallback as *const () as usize
        }
        "Discord_Client_SetUserUpdatedCallback" => {
            client::Discord_Client_SetUserUpdatedCallback as *const () as usize
        }
        "Discord_Client_SetVoiceLogDir" => {
            client::Discord_Client_SetVoiceLogDir as *const () as usize
        }
        "Discord_Client_SetVoiceParticipantChangedCallback" => {
            client::Discord_Client_SetVoiceParticipantChangedCallback as *const () as usize
        }
        "Discord_Client_SetVoiceSettingsUpdatedCallback" => {
            client::Discord_Client_SetVoiceSettingsUpdatedCallback as *const () as usize
        }
        "Discord_Client_ShowAudioRoutePicker" => {
            client::Discord_Client_ShowAudioRoutePicker as *const () as usize
        }
        "Discord_Client_StartCall" => client::Discord_Client_StartCall as *const () as usize,
        "Discord_Client_StartCallWithAudioCallbacks" => {
            client::Discord_Client_StartCallWithAudioCallbacks as *const () as usize
        }
        "Discord_Client_SubscribeDiscordClientGuildVoiceChannel" => {
            client::Discord_Client_SubscribeDiscordClientGuildVoiceChannel as *const () as usize
        }
        "Discord_Client_UnblockUser" => client::Discord_Client_UnblockUser as *const () as usize,
        "Discord_Client_UnlinkChannelFromLobby" => {
            client::Discord_Client_UnlinkChannelFromLobby as *const () as usize
        }
        "Discord_Client_UnmergeIntoProvisionalAccount" => {
            client::Discord_Client_UnmergeIntoProvisionalAccount as *const () as usize
        }
        "Discord_Client_UnsubscribeDiscordClientGuildVoiceChannel" => {
            client::Discord_Client_UnsubscribeDiscordClientGuildVoiceChannel as *const () as usize
        }
        "Discord_Client_UpdateProvisionalAccountDisplayName" => {
            client::Discord_Client_UpdateProvisionalAccountDisplayName as *const () as usize
        }
        "Discord_Client_UpdateRichPresence" => {
            client::Discord_Client_UpdateRichPresence as *const () as usize
        }
        "Discord_Client_UpdateToken" => client::Discord_Client_UpdateToken as *const () as usize,
        "Discord_ResetCallbacks" => client::Discord_ResetCallbacks as *const () as usize,
        "Discord_RunCallbacks" => client::Discord_RunCallbacks as *const () as usize,
        "Discord_SetFreeThreaded" => client::Discord_SetFreeThreaded as *const () as usize,
        "Discord_ActivityAssets_Clone" => {
            handles::Discord_ActivityAssets_Clone as *const () as usize
        }
        "Discord_ActivityAssets_Drop" => handles::Discord_ActivityAssets_Drop as *const () as usize,
        "Discord_ActivityAssets_Init" => handles::Discord_ActivityAssets_Init as *const () as usize,
        "Discord_ActivityAssets_InviteCoverImage" => {
            handles::Discord_ActivityAssets_InviteCoverImage as *const () as usize
        }
        "Discord_ActivityAssets_LargeImage" => {
            handles::Discord_ActivityAssets_LargeImage as *const () as usize
        }
        "Discord_ActivityAssets_LargeText" => {
            handles::Discord_ActivityAssets_LargeText as *const () as usize
        }
        "Discord_ActivityAssets_LargeUrl" => {
            handles::Discord_ActivityAssets_LargeUrl as *const () as usize
        }
        "Discord_ActivityAssets_SetInviteCoverImage" => {
            handles::Discord_ActivityAssets_SetInviteCoverImage as *const () as usize
        }
        "Discord_ActivityAssets_SetLargeImage" => {
            handles::Discord_ActivityAssets_SetLargeImage as *const () as usize
        }
        "Discord_ActivityAssets_SetLargeText" => {
            handles::Discord_ActivityAssets_SetLargeText as *const () as usize
        }
        "Discord_ActivityAssets_SetLargeUrl" => {
            handles::Discord_ActivityAssets_SetLargeUrl as *const () as usize
        }
        "Discord_ActivityAssets_SetSmallImage" => {
            handles::Discord_ActivityAssets_SetSmallImage as *const () as usize
        }
        "Discord_ActivityAssets_SetSmallText" => {
            handles::Discord_ActivityAssets_SetSmallText as *const () as usize
        }
        "Discord_ActivityAssets_SetSmallUrl" => {
            handles::Discord_ActivityAssets_SetSmallUrl as *const () as usize
        }
        "Discord_ActivityAssets_SmallImage" => {
            handles::Discord_ActivityAssets_SmallImage as *const () as usize
        }
        "Discord_ActivityAssets_SmallText" => {
            handles::Discord_ActivityAssets_SmallText as *const () as usize
        }
        "Discord_ActivityAssets_SmallUrl" => {
            handles::Discord_ActivityAssets_SmallUrl as *const () as usize
        }
        "Discord_ActivityButton_Clone" => {
            handles::Discord_ActivityButton_Clone as *const () as usize
        }
        "Discord_ActivityButton_Drop" => handles::Discord_ActivityButton_Drop as *const () as usize,
        "Discord_ActivityButton_Init" => handles::Discord_ActivityButton_Init as *const () as usize,
        "Discord_ActivityButton_Label" => {
            handles::Discord_ActivityButton_Label as *const () as usize
        }
        "Discord_ActivityButton_SetLabel" => {
            handles::Discord_ActivityButton_SetLabel as *const () as usize
        }
        "Discord_ActivityButton_SetUrl" => {
            handles::Discord_ActivityButton_SetUrl as *const () as usize
        }
        "Discord_ActivityButton_Url" => handles::Discord_ActivityButton_Url as *const () as usize,
        "Discord_ActivityInvite_ApplicationId" => {
            handles::Discord_ActivityInvite_ApplicationId as *const () as usize
        }
        "Discord_ActivityInvite_ChannelId" => {
            handles::Discord_ActivityInvite_ChannelId as *const () as usize
        }
        "Discord_ActivityInvite_Clone" => {
            handles::Discord_ActivityInvite_Clone as *const () as usize
        }
        "Discord_ActivityInvite_Drop" => handles::Discord_ActivityInvite_Drop as *const () as usize,
        "Discord_ActivityInvite_Init" => handles::Discord_ActivityInvite_Init as *const () as usize,
        "Discord_ActivityInvite_IsValid" => {
            handles::Discord_ActivityInvite_IsValid as *const () as usize
        }
        "Discord_ActivityInvite_MessageId" => {
            handles::Discord_ActivityInvite_MessageId as *const () as usize
        }
        "Discord_ActivityInvite_ParentApplicationId" => {
            handles::Discord_ActivityInvite_ParentApplicationId as *const () as usize
        }
        "Discord_ActivityInvite_PartyId" => {
            handles::Discord_ActivityInvite_PartyId as *const () as usize
        }
        "Discord_ActivityInvite_SenderId" => {
            handles::Discord_ActivityInvite_SenderId as *const () as usize
        }
        "Discord_ActivityInvite_SessionId" => {
            handles::Discord_ActivityInvite_SessionId as *const () as usize
        }
        "Discord_ActivityInvite_SetApplicationId" => {
            handles::Discord_ActivityInvite_SetApplicationId as *const () as usize
        }
        "Discord_ActivityInvite_SetChannelId" => {
            handles::Discord_ActivityInvite_SetChannelId as *const () as usize
        }
        "Discord_ActivityInvite_SetIsValid" => {
            handles::Discord_ActivityInvite_SetIsValid as *const () as usize
        }
        "Discord_ActivityInvite_SetMessageId" => {
            handles::Discord_ActivityInvite_SetMessageId as *const () as usize
        }
        "Discord_ActivityInvite_SetParentApplicationId" => {
            handles::Discord_ActivityInvite_SetParentApplicationId as *const () as usize
        }
        "Discord_ActivityInvite_SetPartyId" => {
            handles::Discord_ActivityInvite_SetPartyId as *const () as usize
        }
        "Discord_ActivityInvite_SetSenderId" => {
            handles::Discord_ActivityInvite_SetSenderId as *const () as usize
        }
        "Discord_ActivityInvite_SetSessionId" => {
            handles::Discord_ActivityInvite_SetSessionId as *const () as usize
        }
        "Discord_ActivityInvite_SetType" => {
            handles::Discord_ActivityInvite_SetType as *const () as usize
        }
        "Discord_ActivityInvite_Type" => handles::Discord_ActivityInvite_Type as *const () as usize,
        "Discord_ActivityParty_Clone" => handles::Discord_ActivityParty_Clone as *const () as usize,
        "Discord_ActivityParty_CurrentSize" => {
            handles::Discord_ActivityParty_CurrentSize as *const () as usize
        }
        "Discord_ActivityParty_Drop" => handles::Discord_ActivityParty_Drop as *const () as usize,
        "Discord_ActivityParty_Id" => handles::Discord_ActivityParty_Id as *const () as usize,
        "Discord_ActivityParty_Init" => handles::Discord_ActivityParty_Init as *const () as usize,
        "Discord_ActivityParty_MaxSize" => {
            handles::Discord_ActivityParty_MaxSize as *const () as usize
        }
        "Discord_ActivityParty_Privacy" => {
            handles::Discord_ActivityParty_Privacy as *const () as usize
        }
        "Discord_ActivityParty_SetCurrentSize" => {
            handles::Discord_ActivityParty_SetCurrentSize as *const () as usize
        }
        "Discord_ActivityParty_SetId" => handles::Discord_ActivityParty_SetId as *const () as usize,
        "Discord_ActivityParty_SetMaxSize" => {
            handles::Discord_ActivityParty_SetMaxSize as *const () as usize
        }
        "Discord_ActivityParty_SetPrivacy" => {
            handles::Discord_ActivityParty_SetPrivacy as *const () as usize
        }
        "Discord_ActivitySecrets_Clone" => {
            handles::Discord_ActivitySecrets_Clone as *const () as usize
        }
        "Discord_ActivitySecrets_Drop" => {
            handles::Discord_ActivitySecrets_Drop as *const () as usize
        }
        "Discord_ActivitySecrets_Init" => {
            handles::Discord_ActivitySecrets_Init as *const () as usize
        }
        "Discord_ActivitySecrets_Join" => {
            handles::Discord_ActivitySecrets_Join as *const () as usize
        }
        "Discord_ActivitySecrets_SetJoin" => {
            handles::Discord_ActivitySecrets_SetJoin as *const () as usize
        }
        "Discord_ActivityTimestamps_Clone" => {
            handles::Discord_ActivityTimestamps_Clone as *const () as usize
        }
        "Discord_ActivityTimestamps_Drop" => {
            handles::Discord_ActivityTimestamps_Drop as *const () as usize
        }
        "Discord_ActivityTimestamps_End" => {
            handles::Discord_ActivityTimestamps_End as *const () as usize
        }
        "Discord_ActivityTimestamps_Init" => {
            handles::Discord_ActivityTimestamps_Init as *const () as usize
        }
        "Discord_ActivityTimestamps_SetEnd" => {
            handles::Discord_ActivityTimestamps_SetEnd as *const () as usize
        }
        "Discord_ActivityTimestamps_SetStart" => {
            handles::Discord_ActivityTimestamps_SetStart as *const () as usize
        }
        "Discord_ActivityTimestamps_Start" => {
            handles::Discord_ActivityTimestamps_Start as *const () as usize
        }
        "Discord_Activity_AddButton" => handles::Discord_Activity_AddButton as *const () as usize,
        "Discord_Activity_ApplicationId" => {
            handles::Discord_Activity_ApplicationId as *const () as usize
        }
        "Discord_Activity_Assets" => handles::Discord_Activity_Assets as *const () as usize,
        "Discord_Activity_Clone" => handles::Discord_Activity_Clone as *const () as usize,
        "Discord_Activity_Details" => handles::Discord_Activity_Details as *const () as usize,
        "Discord_Activity_DetailsUrl" => handles::Discord_Activity_DetailsUrl as *const () as usize,
        "Discord_Activity_Drop" => handles::Discord_Activity_Drop as *const () as usize,
        "Discord_Activity_Equals" => handles::Discord_Activity_Equals as *const () as usize,
        "Discord_Activity_GetButtons" => handles::Discord_Activity_GetButtons as *const () as usize,
        "Discord_Activity_Init" => handles::Discord_Activity_Init as *const () as usize,
        "Discord_Activity_Name" => handles::Discord_Activity_Name as *const () as usize,
        "Discord_Activity_ParentApplicationId" => {
            handles::Discord_Activity_ParentApplicationId as *const () as usize
        }
        "Discord_Activity_Party" => handles::Discord_Activity_Party as *const () as usize,
        "Discord_Activity_Secrets" => handles::Discord_Activity_Secrets as *const () as usize,
        "Discord_Activity_SetApplicationId" => {
            handles::Discord_Activity_SetApplicationId as *const () as usize
        }
        "Discord_Activity_SetAssets" => handles::Discord_Activity_SetAssets as *const () as usize,
        "Discord_Activity_SetDetails" => handles::Discord_Activity_SetDetails as *const () as usize,
        "Discord_Activity_SetDetailsUrl" => {
            handles::Discord_Activity_SetDetailsUrl as *const () as usize
        }
        "Discord_Activity_SetName" => handles::Discord_Activity_SetName as *const () as usize,
        "Discord_Activity_SetParentApplicationId" => {
            handles::Discord_Activity_SetParentApplicationId as *const () as usize
        }
        "Discord_Activity_SetParty" => handles::Discord_Activity_SetParty as *const () as usize,
        "Discord_Activity_SetSecrets" => handles::Discord_Activity_SetSecrets as *const () as usize,
        "Discord_Activity_SetState" => handles::Discord_Activity_SetState as *const () as usize,
        "Discord_Activity_SetStateUrl" => {
            handles::Discord_Activity_SetStateUrl as *const () as usize
        }
        "Discord_Activity_SetStatusDisplayType" => {
            handles::Discord_Activity_SetStatusDisplayType as *const () as usize
        }
        "Discord_Activity_SetSupportedPlatforms" => {
            handles::Discord_Activity_SetSupportedPlatforms as *const () as usize
        }
        "Discord_Activity_SetTimestamps" => {
            handles::Discord_Activity_SetTimestamps as *const () as usize
        }
        "Discord_Activity_SetType" => handles::Discord_Activity_SetType as *const () as usize,
        "Discord_Activity_State" => handles::Discord_Activity_State as *const () as usize,
        "Discord_Activity_StateUrl" => handles::Discord_Activity_StateUrl as *const () as usize,
        "Discord_Activity_StatusDisplayType" => {
            handles::Discord_Activity_StatusDisplayType as *const () as usize
        }
        "Discord_Activity_SupportedPlatforms" => {
            handles::Discord_Activity_SupportedPlatforms as *const () as usize
        }
        "Discord_Activity_Timestamps" => handles::Discord_Activity_Timestamps as *const () as usize,
        "Discord_Activity_Type" => handles::Discord_Activity_Type as *const () as usize,
        "Discord_AdditionalContent_Clone" => {
            handles::Discord_AdditionalContent_Clone as *const () as usize
        }
        "Discord_AdditionalContent_Count" => {
            handles::Discord_AdditionalContent_Count as *const () as usize
        }
        "Discord_AdditionalContent_Drop" => {
            handles::Discord_AdditionalContent_Drop as *const () as usize
        }
        "Discord_AdditionalContent_Equals" => {
            handles::Discord_AdditionalContent_Equals as *const () as usize
        }
        "Discord_AdditionalContent_Init" => {
            handles::Discord_AdditionalContent_Init as *const () as usize
        }
        "Discord_AdditionalContent_SetCount" => {
            handles::Discord_AdditionalContent_SetCount as *const () as usize
        }
        "Discord_AdditionalContent_SetTitle" => {
            handles::Discord_AdditionalContent_SetTitle as *const () as usize
        }
        "Discord_AdditionalContent_SetType" => {
            handles::Discord_AdditionalContent_SetType as *const () as usize
        }
        "Discord_AdditionalContent_Title" => {
            handles::Discord_AdditionalContent_Title as *const () as usize
        }
        "Discord_AdditionalContent_Type" => {
            handles::Discord_AdditionalContent_Type as *const () as usize
        }
        "Discord_AudioDevice_Clone" => handles::Discord_AudioDevice_Clone as *const () as usize,
        "Discord_AudioDevice_Drop" => handles::Discord_AudioDevice_Drop as *const () as usize,
        "Discord_AudioDevice_Equals" => handles::Discord_AudioDevice_Equals as *const () as usize,
        "Discord_AudioDevice_Id" => handles::Discord_AudioDevice_Id as *const () as usize,
        "Discord_AudioDevice_IsDefault" => {
            handles::Discord_AudioDevice_IsDefault as *const () as usize
        }
        "Discord_AudioDevice_Name" => handles::Discord_AudioDevice_Name as *const () as usize,
        "Discord_AudioDevice_SetId" => handles::Discord_AudioDevice_SetId as *const () as usize,
        "Discord_AudioDevice_SetIsDefault" => {
            handles::Discord_AudioDevice_SetIsDefault as *const () as usize
        }
        "Discord_AudioDevice_SetName" => handles::Discord_AudioDevice_SetName as *const () as usize,
        "Discord_AuthorizationArgs_ClientId" => {
            handles::Discord_AuthorizationArgs_ClientId as *const () as usize
        }
        "Discord_AuthorizationArgs_Clone" => {
            handles::Discord_AuthorizationArgs_Clone as *const () as usize
        }
        "Discord_AuthorizationArgs_CodeChallenge" => {
            handles::Discord_AuthorizationArgs_CodeChallenge as *const () as usize
        }
        "Discord_AuthorizationArgs_CustomSchemeParam" => {
            handles::Discord_AuthorizationArgs_CustomSchemeParam as *const () as usize
        }
        "Discord_AuthorizationArgs_Drop" => {
            handles::Discord_AuthorizationArgs_Drop as *const () as usize
        }
        "Discord_AuthorizationArgs_Init" => {
            handles::Discord_AuthorizationArgs_Init as *const () as usize
        }
        "Discord_AuthorizationArgs_IntegrationType" => {
            handles::Discord_AuthorizationArgs_IntegrationType as *const () as usize
        }
        "Discord_AuthorizationArgs_Nonce" => {
            handles::Discord_AuthorizationArgs_Nonce as *const () as usize
        }
        "Discord_AuthorizationArgs_Scopes" => {
            handles::Discord_AuthorizationArgs_Scopes as *const () as usize
        }
        "Discord_AuthorizationArgs_SetClientId" => {
            handles::Discord_AuthorizationArgs_SetClientId as *const () as usize
        }
        "Discord_AuthorizationArgs_SetCodeChallenge" => {
            handles::Discord_AuthorizationArgs_SetCodeChallenge as *const () as usize
        }
        "Discord_AuthorizationArgs_SetCustomSchemeParam" => {
            handles::Discord_AuthorizationArgs_SetCustomSchemeParam as *const () as usize
        }
        "Discord_AuthorizationArgs_SetIntegrationType" => {
            handles::Discord_AuthorizationArgs_SetIntegrationType as *const () as usize
        }
        "Discord_AuthorizationArgs_SetNonce" => {
            handles::Discord_AuthorizationArgs_SetNonce as *const () as usize
        }
        "Discord_AuthorizationArgs_SetScopes" => {
            handles::Discord_AuthorizationArgs_SetScopes as *const () as usize
        }
        "Discord_AuthorizationArgs_SetState" => {
            handles::Discord_AuthorizationArgs_SetState as *const () as usize
        }
        "Discord_AuthorizationArgs_State" => {
            handles::Discord_AuthorizationArgs_State as *const () as usize
        }
        "Discord_AuthorizationCodeChallenge_Challenge" => {
            handles::Discord_AuthorizationCodeChallenge_Challenge as *const () as usize
        }
        "Discord_AuthorizationCodeChallenge_Clone" => {
            handles::Discord_AuthorizationCodeChallenge_Clone as *const () as usize
        }
        "Discord_AuthorizationCodeChallenge_Drop" => {
            handles::Discord_AuthorizationCodeChallenge_Drop as *const () as usize
        }
        "Discord_AuthorizationCodeChallenge_Init" => {
            handles::Discord_AuthorizationCodeChallenge_Init as *const () as usize
        }
        "Discord_AuthorizationCodeChallenge_Method" => {
            handles::Discord_AuthorizationCodeChallenge_Method as *const () as usize
        }
        "Discord_AuthorizationCodeChallenge_SetChallenge" => {
            handles::Discord_AuthorizationCodeChallenge_SetChallenge as *const () as usize
        }
        "Discord_AuthorizationCodeChallenge_SetMethod" => {
            handles::Discord_AuthorizationCodeChallenge_SetMethod as *const () as usize
        }
        "Discord_AuthorizationCodeVerifier_Challenge" => {
            handles::Discord_AuthorizationCodeVerifier_Challenge as *const () as usize
        }
        "Discord_AuthorizationCodeVerifier_Clone" => {
            handles::Discord_AuthorizationCodeVerifier_Clone as *const () as usize
        }
        "Discord_AuthorizationCodeVerifier_Drop" => {
            handles::Discord_AuthorizationCodeVerifier_Drop as *const () as usize
        }
        "Discord_AuthorizationCodeVerifier_SetChallenge" => {
            handles::Discord_AuthorizationCodeVerifier_SetChallenge as *const () as usize
        }
        "Discord_AuthorizationCodeVerifier_SetVerifier" => {
            handles::Discord_AuthorizationCodeVerifier_SetVerifier as *const () as usize
        }
        "Discord_AuthorizationCodeVerifier_Verifier" => {
            handles::Discord_AuthorizationCodeVerifier_Verifier as *const () as usize
        }
        "Discord_CallInfoHandle_ChannelId" => {
            handles::Discord_CallInfoHandle_ChannelId as *const () as usize
        }
        "Discord_CallInfoHandle_Clone" => {
            handles::Discord_CallInfoHandle_Clone as *const () as usize
        }
        "Discord_CallInfoHandle_Drop" => handles::Discord_CallInfoHandle_Drop as *const () as usize,
        "Discord_CallInfoHandle_GetParticipants" => {
            handles::Discord_CallInfoHandle_GetParticipants as *const () as usize
        }
        "Discord_CallInfoHandle_GetVoiceStateHandle" => {
            handles::Discord_CallInfoHandle_GetVoiceStateHandle as *const () as usize
        }
        "Discord_CallInfoHandle_GuildId" => {
            handles::Discord_CallInfoHandle_GuildId as *const () as usize
        }
        "Discord_Call_Clone" => handles::Discord_Call_Clone as *const () as usize,
        "Discord_Call_Drop" => handles::Discord_Call_Drop as *const () as usize,
        "Discord_Call_GetAudioMode" => handles::Discord_Call_GetAudioMode as *const () as usize,
        "Discord_Call_GetChannelId" => handles::Discord_Call_GetChannelId as *const () as usize,
        "Discord_Call_GetGuildId" => handles::Discord_Call_GetGuildId as *const () as usize,
        "Discord_Call_GetLocalMute" => handles::Discord_Call_GetLocalMute as *const () as usize,
        "Discord_Call_GetPTTActive" => handles::Discord_Call_GetPTTActive as *const () as usize,
        "Discord_Call_GetPTTReleaseDelay" => {
            handles::Discord_Call_GetPTTReleaseDelay as *const () as usize
        }
        "Discord_Call_GetParticipantVolume" => {
            handles::Discord_Call_GetParticipantVolume as *const () as usize
        }
        "Discord_Call_GetParticipants" => {
            handles::Discord_Call_GetParticipants as *const () as usize
        }
        "Discord_Call_GetSelfDeaf" => handles::Discord_Call_GetSelfDeaf as *const () as usize,
        "Discord_Call_GetSelfMute" => handles::Discord_Call_GetSelfMute as *const () as usize,
        "Discord_Call_GetStatus" => handles::Discord_Call_GetStatus as *const () as usize,
        "Discord_Call_GetVADThreshold" => {
            handles::Discord_Call_GetVADThreshold as *const () as usize
        }
        "Discord_Call_GetVoiceStateHandle" => {
            handles::Discord_Call_GetVoiceStateHandle as *const () as usize
        }
        "Discord_Call_SetAudioMode" => handles::Discord_Call_SetAudioMode as *const () as usize,
        "Discord_Call_SetLocalMute" => handles::Discord_Call_SetLocalMute as *const () as usize,
        "Discord_Call_SetOnVoiceStateChangedCallback" => {
            handles::Discord_Call_SetOnVoiceStateChangedCallback as *const () as usize
        }
        "Discord_Call_SetPTTActive" => handles::Discord_Call_SetPTTActive as *const () as usize,
        "Discord_Call_SetPTTReleaseDelay" => {
            handles::Discord_Call_SetPTTReleaseDelay as *const () as usize
        }
        "Discord_Call_SetParticipantChangedCallback" => {
            handles::Discord_Call_SetParticipantChangedCallback as *const () as usize
        }
        "Discord_Call_SetParticipantVolume" => {
            handles::Discord_Call_SetParticipantVolume as *const () as usize
        }
        "Discord_Call_SetSelfDeaf" => handles::Discord_Call_SetSelfDeaf as *const () as usize,
        "Discord_Call_SetSelfMute" => handles::Discord_Call_SetSelfMute as *const () as usize,
        "Discord_Call_SetSpeakingStatusChangedCallback" => {
            handles::Discord_Call_SetSpeakingStatusChangedCallback as *const () as usize
        }
        "Discord_Call_SetStatusChangedCallback" => {
            handles::Discord_Call_SetStatusChangedCallback as *const () as usize
        }
        "Discord_Call_SetVADThreshold" => {
            handles::Discord_Call_SetVADThreshold as *const () as usize
        }
        "Discord_ChannelHandle_Clone" => handles::Discord_ChannelHandle_Clone as *const () as usize,
        "Discord_ChannelHandle_Drop" => handles::Discord_ChannelHandle_Drop as *const () as usize,
        "Discord_ChannelHandle_Id" => handles::Discord_ChannelHandle_Id as *const () as usize,
        "Discord_ChannelHandle_Name" => handles::Discord_ChannelHandle_Name as *const () as usize,
        "Discord_ChannelHandle_Recipients" => {
            handles::Discord_ChannelHandle_Recipients as *const () as usize
        }
        "Discord_ChannelHandle_Type" => handles::Discord_ChannelHandle_Type as *const () as usize,
        "Discord_ClientCreateOptions_ApiBase" => {
            handles::Discord_ClientCreateOptions_ApiBase as *const () as usize
        }
        "Discord_ClientCreateOptions_Clone" => {
            handles::Discord_ClientCreateOptions_Clone as *const () as usize
        }
        "Discord_ClientCreateOptions_CpuAffinityMask" => {
            handles::Discord_ClientCreateOptions_CpuAffinityMask as *const () as usize
        }
        "Discord_ClientCreateOptions_Drop" => {
            handles::Discord_ClientCreateOptions_Drop as *const () as usize
        }
        "Discord_ClientCreateOptions_ExperimentalAndroidPreventCommsForBluetooth" => {
            handles::Discord_ClientCreateOptions_ExperimentalAndroidPreventCommsForBluetooth
                as *const () as usize
        }
        "Discord_ClientCreateOptions_ExperimentalAudioSystem" => {
            handles::Discord_ClientCreateOptions_ExperimentalAudioSystem as *const () as usize
        }
        "Discord_ClientCreateOptions_Init" => {
            handles::Discord_ClientCreateOptions_Init as *const () as usize
        }
        "Discord_ClientCreateOptions_SetApiBase" => {
            handles::Discord_ClientCreateOptions_SetApiBase as *const () as usize
        }
        "Discord_ClientCreateOptions_SetCpuAffinityMask" => {
            handles::Discord_ClientCreateOptions_SetCpuAffinityMask as *const () as usize
        }
        "Discord_ClientCreateOptions_SetExperimentalAndroidPreventCommsForBluetooth" => {
            handles::Discord_ClientCreateOptions_SetExperimentalAndroidPreventCommsForBluetooth
                as *const () as usize
        }
        "Discord_ClientCreateOptions_SetExperimentalAudioSystem" => {
            handles::Discord_ClientCreateOptions_SetExperimentalAudioSystem as *const () as usize
        }
        "Discord_ClientCreateOptions_SetWebBase" => {
            handles::Discord_ClientCreateOptions_SetWebBase as *const () as usize
        }
        "Discord_ClientCreateOptions_WebBase" => {
            handles::Discord_ClientCreateOptions_WebBase as *const () as usize
        }
        "Discord_ClientResult_Clone" => handles::Discord_ClientResult_Clone as *const () as usize,
        "Discord_ClientResult_Drop" => handles::Discord_ClientResult_Drop as *const () as usize,
        "Discord_ClientResult_Error" => handles::Discord_ClientResult_Error as *const () as usize,
        "Discord_ClientResult_ErrorCode" => {
            handles::Discord_ClientResult_ErrorCode as *const () as usize
        }
        "Discord_ClientResult_ResponseBody" => {
            handles::Discord_ClientResult_ResponseBody as *const () as usize
        }
        "Discord_ClientResult_RetryAfter" => {
            handles::Discord_ClientResult_RetryAfter as *const () as usize
        }
        "Discord_ClientResult_Retryable" => {
            handles::Discord_ClientResult_Retryable as *const () as usize
        }
        "Discord_ClientResult_SetError" => {
            handles::Discord_ClientResult_SetError as *const () as usize
        }
        "Discord_ClientResult_SetErrorCode" => {
            handles::Discord_ClientResult_SetErrorCode as *const () as usize
        }
        "Discord_ClientResult_SetResponseBody" => {
            handles::Discord_ClientResult_SetResponseBody as *const () as usize
        }
        "Discord_ClientResult_SetRetryAfter" => {
            handles::Discord_ClientResult_SetRetryAfter as *const () as usize
        }
        "Discord_ClientResult_SetRetryable" => {
            handles::Discord_ClientResult_SetRetryable as *const () as usize
        }
        "Discord_ClientResult_SetStatus" => {
            handles::Discord_ClientResult_SetStatus as *const () as usize
        }
        "Discord_ClientResult_SetSuccessful" => {
            handles::Discord_ClientResult_SetSuccessful as *const () as usize
        }
        "Discord_ClientResult_SetType" => {
            handles::Discord_ClientResult_SetType as *const () as usize
        }
        "Discord_ClientResult_Status" => handles::Discord_ClientResult_Status as *const () as usize,
        "Discord_ClientResult_Successful" => {
            handles::Discord_ClientResult_Successful as *const () as usize
        }
        "Discord_ClientResult_ToString" => {
            handles::Discord_ClientResult_ToString as *const () as usize
        }
        "Discord_ClientResult_Type" => handles::Discord_ClientResult_Type as *const () as usize,
        "Discord_DeviceAuthorizationArgs_ClientId" => {
            handles::Discord_DeviceAuthorizationArgs_ClientId as *const () as usize
        }
        "Discord_DeviceAuthorizationArgs_Clone" => {
            handles::Discord_DeviceAuthorizationArgs_Clone as *const () as usize
        }
        "Discord_DeviceAuthorizationArgs_Drop" => {
            handles::Discord_DeviceAuthorizationArgs_Drop as *const () as usize
        }
        "Discord_DeviceAuthorizationArgs_Init" => {
            handles::Discord_DeviceAuthorizationArgs_Init as *const () as usize
        }
        "Discord_DeviceAuthorizationArgs_Scopes" => {
            handles::Discord_DeviceAuthorizationArgs_Scopes as *const () as usize
        }
        "Discord_DeviceAuthorizationArgs_SetClientId" => {
            handles::Discord_DeviceAuthorizationArgs_SetClientId as *const () as usize
        }
        "Discord_DeviceAuthorizationArgs_SetScopes" => {
            handles::Discord_DeviceAuthorizationArgs_SetScopes as *const () as usize
        }
        "Discord_DiscordClientGuildVoiceMember_AvatarHash" => {
            handles::Discord_DiscordClientGuildVoiceMember_AvatarHash as *const () as usize
        }
        "Discord_DiscordClientGuildVoiceMember_Clone" => {
            handles::Discord_DiscordClientGuildVoiceMember_Clone as *const () as usize
        }
        "Discord_DiscordClientGuildVoiceMember_Deaf" => {
            handles::Discord_DiscordClientGuildVoiceMember_Deaf as *const () as usize
        }
        "Discord_DiscordClientGuildVoiceMember_DisplayName" => {
            handles::Discord_DiscordClientGuildVoiceMember_DisplayName as *const () as usize
        }
        "Discord_DiscordClientGuildVoiceMember_Drop" => {
            handles::Discord_DiscordClientGuildVoiceMember_Drop as *const () as usize
        }
        "Discord_DiscordClientGuildVoiceMember_Init" => {
            handles::Discord_DiscordClientGuildVoiceMember_Init as *const () as usize
        }
        "Discord_DiscordClientGuildVoiceMember_Mute" => {
            handles::Discord_DiscordClientGuildVoiceMember_Mute as *const () as usize
        }
        "Discord_DiscordClientGuildVoiceMember_SelfDeaf" => {
            handles::Discord_DiscordClientGuildVoiceMember_SelfDeaf as *const () as usize
        }
        "Discord_DiscordClientGuildVoiceMember_SelfMute" => {
            handles::Discord_DiscordClientGuildVoiceMember_SelfMute as *const () as usize
        }
        "Discord_DiscordClientGuildVoiceMember_SetAvatarHash" => {
            handles::Discord_DiscordClientGuildVoiceMember_SetAvatarHash as *const () as usize
        }
        "Discord_DiscordClientGuildVoiceMember_SetDeaf" => {
            handles::Discord_DiscordClientGuildVoiceMember_SetDeaf as *const () as usize
        }
        "Discord_DiscordClientGuildVoiceMember_SetDisplayName" => {
            handles::Discord_DiscordClientGuildVoiceMember_SetDisplayName as *const () as usize
        }
        "Discord_DiscordClientGuildVoiceMember_SetMute" => {
            handles::Discord_DiscordClientGuildVoiceMember_SetMute as *const () as usize
        }
        "Discord_DiscordClientGuildVoiceMember_SetSelfDeaf" => {
            handles::Discord_DiscordClientGuildVoiceMember_SetSelfDeaf as *const () as usize
        }
        "Discord_DiscordClientGuildVoiceMember_SetSelfMute" => {
            handles::Discord_DiscordClientGuildVoiceMember_SetSelfMute as *const () as usize
        }
        "Discord_DiscordClientGuildVoiceMember_SetSpeaking" => {
            handles::Discord_DiscordClientGuildVoiceMember_SetSpeaking as *const () as usize
        }
        "Discord_DiscordClientGuildVoiceMember_SetUserId" => {
            handles::Discord_DiscordClientGuildVoiceMember_SetUserId as *const () as usize
        }
        "Discord_DiscordClientGuildVoiceMember_SetUsername" => {
            handles::Discord_DiscordClientGuildVoiceMember_SetUsername as *const () as usize
        }
        "Discord_DiscordClientGuildVoiceMember_Speaking" => {
            handles::Discord_DiscordClientGuildVoiceMember_Speaking as *const () as usize
        }
        "Discord_DiscordClientGuildVoiceMember_UserId" => {
            handles::Discord_DiscordClientGuildVoiceMember_UserId as *const () as usize
        }
        "Discord_DiscordClientGuildVoiceMember_Username" => {
            handles::Discord_DiscordClientGuildVoiceMember_Username as *const () as usize
        }
        "Discord_DiscordClientGuildVoiceSnapshot_Channel" => {
            handles::Discord_DiscordClientGuildVoiceSnapshot_Channel as *const () as usize
        }
        "Discord_DiscordClientGuildVoiceSnapshot_Clone" => {
            handles::Discord_DiscordClientGuildVoiceSnapshot_Clone as *const () as usize
        }
        "Discord_DiscordClientGuildVoiceSnapshot_Drop" => {
            handles::Discord_DiscordClientGuildVoiceSnapshot_Drop as *const () as usize
        }
        "Discord_DiscordClientGuildVoiceSnapshot_Members" => {
            handles::Discord_DiscordClientGuildVoiceSnapshot_Members as *const () as usize
        }
        "Discord_DiscordClientGuildVoiceSnapshot_Selected" => {
            handles::Discord_DiscordClientGuildVoiceSnapshot_Selected as *const () as usize
        }
        "Discord_DiscordClientGuildVoiceSnapshot_SetChannel" => {
            handles::Discord_DiscordClientGuildVoiceSnapshot_SetChannel as *const () as usize
        }
        "Discord_DiscordClientGuildVoiceSnapshot_SetSelected" => {
            handles::Discord_DiscordClientGuildVoiceSnapshot_SetSelected as *const () as usize
        }
        "Discord_DiscordClientGuildVoiceSnapshot_SetSpeakingAvailable" => {
            handles::Discord_DiscordClientGuildVoiceSnapshot_SetSpeakingAvailable as *const ()
                as usize
        }
        "Discord_DiscordClientGuildVoiceSnapshot_SpeakingAvailable" => {
            handles::Discord_DiscordClientGuildVoiceSnapshot_SpeakingAvailable as *const () as usize
        }
        "Discord_GuildChannel_Clone" => handles::Discord_GuildChannel_Clone as *const () as usize,
        "Discord_GuildChannel_Drop" => handles::Discord_GuildChannel_Drop as *const () as usize,
        "Discord_GuildChannel_Id" => handles::Discord_GuildChannel_Id as *const () as usize,
        "Discord_GuildChannel_IsLinkable" => {
            handles::Discord_GuildChannel_IsLinkable as *const () as usize
        }
        "Discord_GuildChannel_IsViewableAndWriteableByAllMembers" => {
            handles::Discord_GuildChannel_IsViewableAndWriteableByAllMembers as *const () as usize
        }
        "Discord_GuildChannel_LinkedLobby" => {
            handles::Discord_GuildChannel_LinkedLobby as *const () as usize
        }
        "Discord_GuildChannel_Name" => handles::Discord_GuildChannel_Name as *const () as usize,
        "Discord_GuildChannel_ParentId" => {
            handles::Discord_GuildChannel_ParentId as *const () as usize
        }
        "Discord_GuildChannel_Position" => {
            handles::Discord_GuildChannel_Position as *const () as usize
        }
        "Discord_GuildChannel_SetId" => handles::Discord_GuildChannel_SetId as *const () as usize,
        "Discord_GuildChannel_SetIsLinkable" => {
            handles::Discord_GuildChannel_SetIsLinkable as *const () as usize
        }
        "Discord_GuildChannel_SetIsViewableAndWriteableByAllMembers" => {
            handles::Discord_GuildChannel_SetIsViewableAndWriteableByAllMembers as *const ()
                as usize
        }
        "Discord_GuildChannel_SetLinkedLobby" => {
            handles::Discord_GuildChannel_SetLinkedLobby as *const () as usize
        }
        "Discord_GuildChannel_SetName" => {
            handles::Discord_GuildChannel_SetName as *const () as usize
        }
        "Discord_GuildChannel_SetParentId" => {
            handles::Discord_GuildChannel_SetParentId as *const () as usize
        }
        "Discord_GuildChannel_SetPosition" => {
            handles::Discord_GuildChannel_SetPosition as *const () as usize
        }
        "Discord_GuildChannel_SetType" => {
            handles::Discord_GuildChannel_SetType as *const () as usize
        }
        "Discord_GuildChannel_Type" => handles::Discord_GuildChannel_Type as *const () as usize,
        "Discord_GuildMinimal_Clone" => handles::Discord_GuildMinimal_Clone as *const () as usize,
        "Discord_GuildMinimal_Drop" => handles::Discord_GuildMinimal_Drop as *const () as usize,
        "Discord_GuildMinimal_Id" => handles::Discord_GuildMinimal_Id as *const () as usize,
        "Discord_GuildMinimal_Name" => handles::Discord_GuildMinimal_Name as *const () as usize,
        "Discord_GuildMinimal_SetId" => handles::Discord_GuildMinimal_SetId as *const () as usize,
        "Discord_GuildMinimal_SetName" => {
            handles::Discord_GuildMinimal_SetName as *const () as usize
        }
        "Discord_LinkedChannel_Clone" => handles::Discord_LinkedChannel_Clone as *const () as usize,
        "Discord_LinkedChannel_Drop" => handles::Discord_LinkedChannel_Drop as *const () as usize,
        "Discord_LinkedChannel_GuildId" => {
            handles::Discord_LinkedChannel_GuildId as *const () as usize
        }
        "Discord_LinkedChannel_Id" => handles::Discord_LinkedChannel_Id as *const () as usize,
        "Discord_LinkedChannel_Name" => handles::Discord_LinkedChannel_Name as *const () as usize,
        "Discord_LinkedChannel_SetGuildId" => {
            handles::Discord_LinkedChannel_SetGuildId as *const () as usize
        }
        "Discord_LinkedChannel_SetId" => handles::Discord_LinkedChannel_SetId as *const () as usize,
        "Discord_LinkedChannel_SetName" => {
            handles::Discord_LinkedChannel_SetName as *const () as usize
        }
        "Discord_LinkedLobby_ApplicationId" => {
            handles::Discord_LinkedLobby_ApplicationId as *const () as usize
        }
        "Discord_LinkedLobby_Clone" => handles::Discord_LinkedLobby_Clone as *const () as usize,
        "Discord_LinkedLobby_Drop" => handles::Discord_LinkedLobby_Drop as *const () as usize,
        "Discord_LinkedLobby_Init" => handles::Discord_LinkedLobby_Init as *const () as usize,
        "Discord_LinkedLobby_LobbyId" => handles::Discord_LinkedLobby_LobbyId as *const () as usize,
        "Discord_LinkedLobby_SetApplicationId" => {
            handles::Discord_LinkedLobby_SetApplicationId as *const () as usize
        }
        "Discord_LinkedLobby_SetLobbyId" => {
            handles::Discord_LinkedLobby_SetLobbyId as *const () as usize
        }
        "Discord_LobbyHandle_Clone" => handles::Discord_LobbyHandle_Clone as *const () as usize,
        "Discord_LobbyHandle_Drop" => handles::Discord_LobbyHandle_Drop as *const () as usize,
        "Discord_LobbyHandle_GetCallInfoHandle" => {
            handles::Discord_LobbyHandle_GetCallInfoHandle as *const () as usize
        }
        "Discord_LobbyHandle_GetLobbyMemberHandle" => {
            handles::Discord_LobbyHandle_GetLobbyMemberHandle as *const () as usize
        }
        "Discord_LobbyHandle_Id" => handles::Discord_LobbyHandle_Id as *const () as usize,
        "Discord_LobbyHandle_LinkedChannel" => {
            handles::Discord_LobbyHandle_LinkedChannel as *const () as usize
        }
        "Discord_LobbyHandle_LobbyMemberIds" => {
            handles::Discord_LobbyHandle_LobbyMemberIds as *const () as usize
        }
        "Discord_LobbyHandle_LobbyMembers" => {
            handles::Discord_LobbyHandle_LobbyMembers as *const () as usize
        }
        "Discord_LobbyHandle_Metadata" => {
            handles::Discord_LobbyHandle_Metadata as *const () as usize
        }
        "Discord_LobbyMemberHandle_CanLinkLobby" => {
            handles::Discord_LobbyMemberHandle_CanLinkLobby as *const () as usize
        }
        "Discord_LobbyMemberHandle_Clone" => {
            handles::Discord_LobbyMemberHandle_Clone as *const () as usize
        }
        "Discord_LobbyMemberHandle_Connected" => {
            handles::Discord_LobbyMemberHandle_Connected as *const () as usize
        }
        "Discord_LobbyMemberHandle_Drop" => {
            handles::Discord_LobbyMemberHandle_Drop as *const () as usize
        }
        "Discord_LobbyMemberHandle_Id" => {
            handles::Discord_LobbyMemberHandle_Id as *const () as usize
        }
        "Discord_LobbyMemberHandle_Metadata" => {
            handles::Discord_LobbyMemberHandle_Metadata as *const () as usize
        }
        "Discord_LobbyMemberHandle_User" => {
            handles::Discord_LobbyMemberHandle_User as *const () as usize
        }
        "Discord_MessageHandle_AdditionalContent" => {
            handles::Discord_MessageHandle_AdditionalContent as *const () as usize
        }
        "Discord_MessageHandle_AdditionalName" => {
            handles::Discord_MessageHandle_AdditionalName as *const () as usize
        }
        "Discord_MessageHandle_ApplicationId" => {
            handles::Discord_MessageHandle_ApplicationId as *const () as usize
        }
        "Discord_MessageHandle_Author" => {
            handles::Discord_MessageHandle_Author as *const () as usize
        }
        "Discord_MessageHandle_AuthorId" => {
            handles::Discord_MessageHandle_AuthorId as *const () as usize
        }
        "Discord_MessageHandle_Channel" => {
            handles::Discord_MessageHandle_Channel as *const () as usize
        }
        "Discord_MessageHandle_ChannelId" => {
            handles::Discord_MessageHandle_ChannelId as *const () as usize
        }
        "Discord_MessageHandle_Clone" => handles::Discord_MessageHandle_Clone as *const () as usize,
        "Discord_MessageHandle_Content" => {
            handles::Discord_MessageHandle_Content as *const () as usize
        }
        "Discord_MessageHandle_DisclosureType" => {
            handles::Discord_MessageHandle_DisclosureType as *const () as usize
        }
        "Discord_MessageHandle_Drop" => handles::Discord_MessageHandle_Drop as *const () as usize,
        "Discord_MessageHandle_EditedTimestamp" => {
            handles::Discord_MessageHandle_EditedTimestamp as *const () as usize
        }
        "Discord_MessageHandle_Id" => handles::Discord_MessageHandle_Id as *const () as usize,
        "Discord_MessageHandle_Lobby" => handles::Discord_MessageHandle_Lobby as *const () as usize,
        "Discord_MessageHandle_Metadata" => {
            handles::Discord_MessageHandle_Metadata as *const () as usize
        }
        "Discord_MessageHandle_ModerationMetadata" => {
            handles::Discord_MessageHandle_ModerationMetadata as *const () as usize
        }
        "Discord_MessageHandle_RawContent" => {
            handles::Discord_MessageHandle_RawContent as *const () as usize
        }
        "Discord_MessageHandle_Recipient" => {
            handles::Discord_MessageHandle_Recipient as *const () as usize
        }
        "Discord_MessageHandle_RecipientId" => {
            handles::Discord_MessageHandle_RecipientId as *const () as usize
        }
        "Discord_MessageHandle_SentFromGame" => {
            handles::Discord_MessageHandle_SentFromGame as *const () as usize
        }
        "Discord_MessageHandle_SentTimestamp" => {
            handles::Discord_MessageHandle_SentTimestamp as *const () as usize
        }
        "Discord_RelationshipHandle_Clone" => {
            handles::Discord_RelationshipHandle_Clone as *const () as usize
        }
        "Discord_RelationshipHandle_DiscordRelationshipType" => {
            handles::Discord_RelationshipHandle_DiscordRelationshipType as *const () as usize
        }
        "Discord_RelationshipHandle_Drop" => {
            handles::Discord_RelationshipHandle_Drop as *const () as usize
        }
        "Discord_RelationshipHandle_GameRelationshipType" => {
            handles::Discord_RelationshipHandle_GameRelationshipType as *const () as usize
        }
        "Discord_RelationshipHandle_Id" => {
            handles::Discord_RelationshipHandle_Id as *const () as usize
        }
        "Discord_RelationshipHandle_IsSpamRequest" => {
            handles::Discord_RelationshipHandle_IsSpamRequest as *const () as usize
        }
        "Discord_RelationshipHandle_User" => {
            handles::Discord_RelationshipHandle_User as *const () as usize
        }
        "Discord_UserApplicationProfileHandle_AvatarHash" => {
            handles::Discord_UserApplicationProfileHandle_AvatarHash as *const () as usize
        }
        "Discord_UserApplicationProfileHandle_Clone" => {
            handles::Discord_UserApplicationProfileHandle_Clone as *const () as usize
        }
        "Discord_UserApplicationProfileHandle_Drop" => {
            handles::Discord_UserApplicationProfileHandle_Drop as *const () as usize
        }
        "Discord_UserApplicationProfileHandle_Metadata" => {
            handles::Discord_UserApplicationProfileHandle_Metadata as *const () as usize
        }
        "Discord_UserApplicationProfileHandle_ProviderId" => {
            handles::Discord_UserApplicationProfileHandle_ProviderId as *const () as usize
        }
        "Discord_UserApplicationProfileHandle_ProviderIssuedUserId" => {
            handles::Discord_UserApplicationProfileHandle_ProviderIssuedUserId as *const () as usize
        }
        "Discord_UserApplicationProfileHandle_ProviderType" => {
            handles::Discord_UserApplicationProfileHandle_ProviderType as *const () as usize
        }
        "Discord_UserApplicationProfileHandle_Username" => {
            handles::Discord_UserApplicationProfileHandle_Username as *const () as usize
        }
        "Discord_UserHandle_Avatar" => handles::Discord_UserHandle_Avatar as *const () as usize,
        "Discord_UserHandle_AvatarUrl" => {
            handles::Discord_UserHandle_AvatarUrl as *const () as usize
        }
        "Discord_UserHandle_Clone" => handles::Discord_UserHandle_Clone as *const () as usize,
        "Discord_UserHandle_DisplayName" => {
            handles::Discord_UserHandle_DisplayName as *const () as usize
        }
        "Discord_UserHandle_Drop" => handles::Discord_UserHandle_Drop as *const () as usize,
        "Discord_UserHandle_GameActivity" => {
            handles::Discord_UserHandle_GameActivity as *const () as usize
        }
        "Discord_UserHandle_GlobalName" => {
            handles::Discord_UserHandle_GlobalName as *const () as usize
        }
        "Discord_UserHandle_Id" => handles::Discord_UserHandle_Id as *const () as usize,
        "Discord_UserHandle_IsProvisional" => {
            handles::Discord_UserHandle_IsProvisional as *const () as usize
        }
        "Discord_UserHandle_Relationship" => {
            handles::Discord_UserHandle_Relationship as *const () as usize
        }
        "Discord_UserHandle_Status" => handles::Discord_UserHandle_Status as *const () as usize,
        "Discord_UserHandle_UserApplicationProfiles" => {
            handles::Discord_UserHandle_UserApplicationProfiles as *const () as usize
        }
        "Discord_UserHandle_Username" => handles::Discord_UserHandle_Username as *const () as usize,
        "Discord_UserMessageSummary_Clone" => {
            handles::Discord_UserMessageSummary_Clone as *const () as usize
        }
        "Discord_UserMessageSummary_Drop" => {
            handles::Discord_UserMessageSummary_Drop as *const () as usize
        }
        "Discord_UserMessageSummary_LastMessageId" => {
            handles::Discord_UserMessageSummary_LastMessageId as *const () as usize
        }
        "Discord_UserMessageSummary_UserId" => {
            handles::Discord_UserMessageSummary_UserId as *const () as usize
        }
        "Discord_VADThresholdSettings_Automatic" => {
            handles::Discord_VADThresholdSettings_Automatic as *const () as usize
        }
        "Discord_VADThresholdSettings_Drop" => {
            handles::Discord_VADThresholdSettings_Drop as *const () as usize
        }
        "Discord_VADThresholdSettings_SetAutomatic" => {
            handles::Discord_VADThresholdSettings_SetAutomatic as *const () as usize
        }
        "Discord_VADThresholdSettings_SetVadThreshold" => {
            handles::Discord_VADThresholdSettings_SetVadThreshold as *const () as usize
        }
        "Discord_VADThresholdSettings_VadThreshold" => {
            handles::Discord_VADThresholdSettings_VadThreshold as *const () as usize
        }
        "Discord_VoiceSettings_AutomaticGainControl" => {
            handles::Discord_VoiceSettings_AutomaticGainControl as *const () as usize
        }
        "Discord_VoiceSettings_Clone" => handles::Discord_VoiceSettings_Clone as *const () as usize,
        "Discord_VoiceSettings_Drop" => handles::Discord_VoiceSettings_Drop as *const () as usize,
        "Discord_VoiceSettings_EchoCancellation" => {
            handles::Discord_VoiceSettings_EchoCancellation as *const () as usize
        }
        "Discord_VoiceSettings_InputMode" => {
            handles::Discord_VoiceSettings_InputMode as *const () as usize
        }
        "Discord_VoiceSettings_InputVolume" => {
            handles::Discord_VoiceSettings_InputVolume as *const () as usize
        }
        "Discord_VoiceSettings_NoiseCancellation" => {
            handles::Discord_VoiceSettings_NoiseCancellation as *const () as usize
        }
        "Discord_VoiceSettings_NoiseSuppression" => {
            handles::Discord_VoiceSettings_NoiseSuppression as *const () as usize
        }
        "Discord_VoiceSettings_OutputVolume" => {
            handles::Discord_VoiceSettings_OutputVolume as *const () as usize
        }
        "Discord_VoiceSettings_PttKey" => {
            handles::Discord_VoiceSettings_PttKey as *const () as usize
        }
        "Discord_VoiceSettings_SelfDeaf" => {
            handles::Discord_VoiceSettings_SelfDeaf as *const () as usize
        }
        "Discord_VoiceSettings_SelfMute" => {
            handles::Discord_VoiceSettings_SelfMute as *const () as usize
        }
        "Discord_VoiceSettings_SetAutomaticGainControl" => {
            handles::Discord_VoiceSettings_SetAutomaticGainControl as *const () as usize
        }
        "Discord_VoiceSettings_SetEchoCancellation" => {
            handles::Discord_VoiceSettings_SetEchoCancellation as *const () as usize
        }
        "Discord_VoiceSettings_SetInputMode" => {
            handles::Discord_VoiceSettings_SetInputMode as *const () as usize
        }
        "Discord_VoiceSettings_SetInputVolume" => {
            handles::Discord_VoiceSettings_SetInputVolume as *const () as usize
        }
        "Discord_VoiceSettings_SetNoiseCancellation" => {
            handles::Discord_VoiceSettings_SetNoiseCancellation as *const () as usize
        }
        "Discord_VoiceSettings_SetNoiseSuppression" => {
            handles::Discord_VoiceSettings_SetNoiseSuppression as *const () as usize
        }
        "Discord_VoiceSettings_SetOutputVolume" => {
            handles::Discord_VoiceSettings_SetOutputVolume as *const () as usize
        }
        "Discord_VoiceSettings_SetPttKey" => {
            handles::Discord_VoiceSettings_SetPttKey as *const () as usize
        }
        "Discord_VoiceSettings_SetSelfDeaf" => {
            handles::Discord_VoiceSettings_SetSelfDeaf as *const () as usize
        }
        "Discord_VoiceSettings_SetSelfMute" => {
            handles::Discord_VoiceSettings_SetSelfMute as *const () as usize
        }
        "Discord_VoiceStateHandle_Clone" => {
            handles::Discord_VoiceStateHandle_Clone as *const () as usize
        }
        "Discord_VoiceStateHandle_Drop" => {
            handles::Discord_VoiceStateHandle_Drop as *const () as usize
        }
        "Discord_VoiceStateHandle_SelfDeaf" => {
            handles::Discord_VoiceStateHandle_SelfDeaf as *const () as usize
        }
        "Discord_VoiceStateHandle_SelfMute" => {
            handles::Discord_VoiceStateHandle_SelfMute as *const () as usize
        }
        _ => return None,
    };
    Some(addr)
}
