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
#[cfg(test)]
mod dispatch_tests;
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
    crate::events::register(crate::events::Consumer::Social);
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
                .min_by_key(|l| l.id)
                .map(|l| l.secret.clone())
                .filter(|s| !s.is_empty())
        })
}

/// Our currently connected Discord Social LAN lobby, if any.
pub fn current_lobby() -> Option<Lobby> {
    let state = active_social()?;
    let lan_id = {
        let st = lock_social(&state, "discord.social.lobby");
        st.lobbies
            .values()
            .min_by_key(|l| l.id)
            .map(|l| l.lan_id.clone())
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

macro_rules! resolve_exports {
    ($name:expr; $($module:ident => [ $($sym:ident),* $(,)? ]);+ $(;)?) => {
        match $name {
            $($(stringify!($sym) => Some($module::$sym as *const () as usize),)*)+
            _ => None,
        }
    };
}

pub(crate) fn resolve(name: &str) -> Option<usize> {
    resolve_client(name)
        .or_else(|| resolve_activity_handles(name))
        .or_else(|| resolve_misc_handles(name))
        .or_else(|| resolve_social_handles(name))
}

fn resolve_client(name: &str) -> Option<usize> {
    resolve_exports! {
        name;
        client => [
        Discord_Client_AbortAuthorize,
        Discord_Client_AbortGetTokenFromDevice,
        Discord_Client_AcceptActivityInvite,
        Discord_Client_AcceptDiscordFriendRequest,
        Discord_Client_AcceptGameFriendRequest,
        Discord_Client_AddLogCallback,
        Discord_Client_AddVoiceLogCallback,
        Discord_Client_Authorize,
        Discord_Client_BlockUser,
        Discord_Client_CanOpenMessageInDiscord,
        Discord_Client_CancelDiscordFriendRequest,
        Discord_Client_CancelGameFriendRequest,
        Discord_Client_ClearRichPresence,
        Discord_Client_CloseAuthorizeDeviceScreen,
        Discord_Client_Connect,
        Discord_Client_CreateAuthorizationCodeVerifier,
        Discord_Client_CreateOrJoinLobby,
        Discord_Client_CreateOrJoinLobbyWithMetadata,
        Discord_Client_DeleteUserMessage,
        Discord_Client_Disconnect,
        Discord_Client_Drop,
        Discord_Client_EditUserMessage,
        Discord_Client_EndCall,
        Discord_Client_EndCalls,
        Discord_Client_ExchangeChildToken,
        Discord_Client_FetchCurrentUser,
        Discord_Client_GetApplicationId,
        Discord_Client_GetCall,
        Discord_Client_GetCalls,
        Discord_Client_GetChannelHandle,
        Discord_Client_GetCurrentInputDevice,
        Discord_Client_GetCurrentOutputDevice,
        Discord_Client_GetCurrentUser,
        Discord_Client_GetCurrentUserV2,
        Discord_Client_GetDiscordClientConnectedUser,
        Discord_Client_GetDiscordClientGuildVoiceChannel,
        Discord_Client_GetDiscordClientGuildVoiceChannels,
        Discord_Client_GetGuildChannels,
        Discord_Client_GetInputDevices,
        Discord_Client_GetInputVolume,
        Discord_Client_GetLobbyHandle,
        Discord_Client_GetLobbyIds,
        Discord_Client_GetLobbyMessagesWithLimit,
        Discord_Client_GetMessageHandle,
        Discord_Client_GetOutputDevices,
        Discord_Client_GetOutputVolume,
        Discord_Client_GetProvisionalToken,
        Discord_Client_GetRelationshipHandle,
        Discord_Client_GetRelationships,
        Discord_Client_GetRelationshipsByGroup,
        Discord_Client_GetSelfDeafAll,
        Discord_Client_GetSelfMuteAll,
        Discord_Client_GetStatus,
        Discord_Client_GetToken,
        Discord_Client_GetTokenFromDevice,
        Discord_Client_GetTokenFromDeviceProvisionalMerge,
        Discord_Client_GetTokenFromProvisionalMerge,
        Discord_Client_GetUser,
        Discord_Client_GetUserGuilds,
        Discord_Client_GetUserMessageSummaries,
        Discord_Client_GetUserMessagesWithLimit,
        Discord_Client_GetVoiceSettings,
        Discord_Client_Init,
        Discord_Client_InitWithBases,
        Discord_Client_InitWithOptions,
        Discord_Client_IsAuthenticated,
        Discord_Client_IsDiscordAppInstalled,
        Discord_Client_JoinDiscordClientGuildVoiceChannel,
        Discord_Client_JoinLinkedLobbyGuild,
        Discord_Client_LeaveDiscordClientGuildVoiceChannel,
        Discord_Client_LeaveLobby,
        Discord_Client_LinkChannelToLobby,
        Discord_Client_OpenAuthorizeDeviceScreen,
        Discord_Client_OpenConnectedGamesSettingsInDiscord,
        Discord_Client_OpenMessageInDiscord,
        Discord_Client_ProvisionalUserMergeCompleted,
        Discord_Client_RefreshToken,
        Discord_Client_RegisterAuthorizeRequestCallback,
        Discord_Client_RegisterLaunchCommand,
        Discord_Client_RegisterLaunchSteamApplication,
        Discord_Client_RejectDiscordFriendRequest,
        Discord_Client_RejectGameFriendRequest,
        Discord_Client_RemoveAuthorizeRequestCallback,
        Discord_Client_RemoveDiscordAndGameFriend,
        Discord_Client_RemoveGameFriend,
        Discord_Client_RevokeToken,
        Discord_Client_SearchFriendsByUsername,
        Discord_Client_SendActivityInvite,
        Discord_Client_SendActivityJoinRequest,
        Discord_Client_SendActivityJoinRequestReply,
        Discord_Client_SendDiscordFriendRequest,
        Discord_Client_SendDiscordFriendRequestById,
        Discord_Client_SendGameFriendRequest,
        Discord_Client_SendGameFriendRequestById,
        Discord_Client_SendLobbyMessage,
        Discord_Client_SendLobbyMessageWithMetadata,
        Discord_Client_SendUserMessage,
        Discord_Client_SendUserMessageWithMetadata,
        Discord_Client_SetActivityInviteCreatedCallback,
        Discord_Client_SetActivityInviteUpdatedCallback,
        Discord_Client_SetActivityJoinCallback,
        Discord_Client_SetActivityJoinWithApplicationCallback,
        Discord_Client_SetAecDump,
        Discord_Client_SetApplicationId,
        Discord_Client_SetAuthorizeDeviceScreenClosedCallback,
        Discord_Client_SetAutomaticGainControl,
        Discord_Client_SetDeviceChangeCallback,
        Discord_Client_SetDiscordClientGuildVoiceChannelErrorCallback,
        Discord_Client_SetDiscordClientGuildVoiceMemberAddedCallback,
        Discord_Client_SetDiscordClientGuildVoiceMemberRemovedCallback,
        Discord_Client_SetDiscordClientGuildVoiceMemberUpdatedCallback,
        Discord_Client_SetDiscordClientGuildVoiceSpeakingStartedCallback,
        Discord_Client_SetDiscordClientGuildVoiceSpeakingStoppedCallback,
        Discord_Client_SetDiscordClientVoiceChannelSelectedCallback,
        Discord_Client_SetDiscordClientVoiceConnectionStatusChangedCallback,
        Discord_Client_SetEchoCancellation,
        Discord_Client_SetEngineManagedAudioSession,
        Discord_Client_SetGameWindowPid,
        Discord_Client_SetHttpRequestTimeout,
        Discord_Client_SetInputDevice,
        Discord_Client_SetInputVolume,
        Discord_Client_SetLobbyCreatedCallback,
        Discord_Client_SetLobbyDeletedCallback,
        Discord_Client_SetLobbyMemberAddedCallback,
        Discord_Client_SetLobbyMemberRemovedCallback,
        Discord_Client_SetLobbyMemberUpdatedCallback,
        Discord_Client_SetLobbyUpdatedCallback,
        Discord_Client_SetLogDir,
        Discord_Client_SetMessageCreatedCallback,
        Discord_Client_SetMessageDeletedCallback,
        Discord_Client_SetMessageUpdatedCallback,
        Discord_Client_SetNoAudioInputCallback,
        Discord_Client_SetNoAudioInputThreshold,
        Discord_Client_SetNoiseCancellation,
        Discord_Client_SetNoiseSuppression,
        Discord_Client_SetOnlineStatus,
        Discord_Client_SetOpusHardwareCoding,
        Discord_Client_SetOutputDevice,
        Discord_Client_SetOutputVolume,
        Discord_Client_SetRelationshipCreatedCallback,
        Discord_Client_SetRelationshipDeletedCallback,
        Discord_Client_SetRelationshipGroupsUpdatedCallback,
        Discord_Client_SetSelfDeafAll,
        Discord_Client_SetSelfMuteAll,
        Discord_Client_SetShowingChat,
        Discord_Client_SetSpeakerMode,
        Discord_Client_SetStatusChangedCallback,
        Discord_Client_SetThreadPriority,
        Discord_Client_SetTokenExpirationCallback,
        Discord_Client_SetUserUpdatedCallback,
        Discord_Client_SetVoiceLogDir,
        Discord_Client_SetVoiceParticipantChangedCallback,
        Discord_Client_SetVoiceSettingsUpdatedCallback,
        Discord_Client_ShowAudioRoutePicker,
        Discord_Client_StartCall,
        Discord_Client_StartCallWithAudioCallbacks,
        Discord_Client_SubscribeDiscordClientGuildVoiceChannel,
        Discord_Client_UnblockUser,
        Discord_Client_UnlinkChannelFromLobby,
        Discord_Client_UnmergeIntoProvisionalAccount,
        Discord_Client_UnsubscribeDiscordClientGuildVoiceChannel,
        Discord_Client_UpdateProvisionalAccountDisplayName,
        Discord_Client_UpdateRichPresence,
        Discord_Client_UpdateToken,
        Discord_ResetCallbacks,
        Discord_RunCallbacks,
        Discord_SetFreeThreaded,
        ];
    }
}

fn resolve_activity_handles(name: &str) -> Option<usize> {
    resolve_exports! {
        name;
        handles => [
        Discord_ActivityAssets_Clone,
        Discord_ActivityAssets_Drop,
        Discord_ActivityAssets_Init,
        Discord_ActivityAssets_InviteCoverImage,
        Discord_ActivityAssets_LargeImage,
        Discord_ActivityAssets_LargeText,
        Discord_ActivityAssets_LargeUrl,
        Discord_ActivityAssets_SetInviteCoverImage,
        Discord_ActivityAssets_SetLargeImage,
        Discord_ActivityAssets_SetLargeText,
        Discord_ActivityAssets_SetLargeUrl,
        Discord_ActivityAssets_SetSmallImage,
        Discord_ActivityAssets_SetSmallText,
        Discord_ActivityAssets_SetSmallUrl,
        Discord_ActivityAssets_SmallImage,
        Discord_ActivityAssets_SmallText,
        Discord_ActivityAssets_SmallUrl,
        Discord_ActivityButton_Clone,
        Discord_ActivityButton_Drop,
        Discord_ActivityButton_Init,
        Discord_ActivityButton_Label,
        Discord_ActivityButton_SetLabel,
        Discord_ActivityButton_SetUrl,
        Discord_ActivityButton_Url,
        Discord_ActivityInvite_ApplicationId,
        Discord_ActivityInvite_ChannelId,
        Discord_ActivityInvite_Clone,
        Discord_ActivityInvite_Drop,
        Discord_ActivityInvite_Init,
        Discord_ActivityInvite_IsValid,
        Discord_ActivityInvite_MessageId,
        Discord_ActivityInvite_ParentApplicationId,
        Discord_ActivityInvite_PartyId,
        Discord_ActivityInvite_SenderId,
        Discord_ActivityInvite_SessionId,
        Discord_ActivityInvite_SetApplicationId,
        Discord_ActivityInvite_SetChannelId,
        Discord_ActivityInvite_SetIsValid,
        Discord_ActivityInvite_SetMessageId,
        Discord_ActivityInvite_SetParentApplicationId,
        Discord_ActivityInvite_SetPartyId,
        Discord_ActivityInvite_SetSenderId,
        Discord_ActivityInvite_SetSessionId,
        Discord_ActivityInvite_SetType,
        Discord_ActivityInvite_Type,
        Discord_ActivityParty_Clone,
        Discord_ActivityParty_CurrentSize,
        Discord_ActivityParty_Drop,
        Discord_ActivityParty_Id,
        Discord_ActivityParty_Init,
        Discord_ActivityParty_MaxSize,
        Discord_ActivityParty_Privacy,
        Discord_ActivityParty_SetCurrentSize,
        Discord_ActivityParty_SetId,
        Discord_ActivityParty_SetMaxSize,
        Discord_ActivityParty_SetPrivacy,
        Discord_ActivitySecrets_Clone,
        Discord_ActivitySecrets_Drop,
        Discord_ActivitySecrets_Init,
        Discord_ActivitySecrets_Join,
        Discord_ActivitySecrets_SetJoin,
        Discord_ActivityTimestamps_Clone,
        Discord_ActivityTimestamps_Drop,
        Discord_ActivityTimestamps_End,
        Discord_ActivityTimestamps_Init,
        Discord_ActivityTimestamps_SetEnd,
        Discord_ActivityTimestamps_SetStart,
        Discord_ActivityTimestamps_Start,
        Discord_Activity_AddButton,
        Discord_Activity_ApplicationId,
        Discord_Activity_Assets,
        Discord_Activity_Clone,
        Discord_Activity_Details,
        Discord_Activity_DetailsUrl,
        Discord_Activity_Drop,
        Discord_Activity_Equals,
        Discord_Activity_GetButtons,
        Discord_Activity_Init,
        Discord_Activity_Name,
        Discord_Activity_ParentApplicationId,
        Discord_Activity_Party,
        Discord_Activity_Secrets,
        Discord_Activity_SetApplicationId,
        Discord_Activity_SetAssets,
        Discord_Activity_SetDetails,
        Discord_Activity_SetDetailsUrl,
        Discord_Activity_SetName,
        Discord_Activity_SetParentApplicationId,
        Discord_Activity_SetParty,
        Discord_Activity_SetSecrets,
        Discord_Activity_SetState,
        Discord_Activity_SetStateUrl,
        Discord_Activity_SetStatusDisplayType,
        Discord_Activity_SetSupportedPlatforms,
        Discord_Activity_SetTimestamps,
        Discord_Activity_SetType,
        Discord_Activity_State,
        Discord_Activity_StateUrl,
        Discord_Activity_StatusDisplayType,
        Discord_Activity_SupportedPlatforms,
        Discord_Activity_Timestamps,
        Discord_Activity_Type,
        Discord_AdditionalContent_Clone,
        Discord_AdditionalContent_Count,
        Discord_AdditionalContent_Drop,
        Discord_AdditionalContent_Equals,
        Discord_AdditionalContent_Init,
        Discord_AdditionalContent_SetCount,
        Discord_AdditionalContent_SetTitle,
        Discord_AdditionalContent_SetType,
        Discord_AdditionalContent_Title,
        Discord_AdditionalContent_Type,
        Discord_AudioDevice_Clone,
        Discord_AudioDevice_Drop,
        Discord_AudioDevice_Equals,
        Discord_AudioDevice_Id,
        Discord_AudioDevice_IsDefault,
        Discord_AudioDevice_Name,
        Discord_AudioDevice_SetId,
        Discord_AudioDevice_SetIsDefault,
        Discord_AudioDevice_SetName,
        Discord_AuthorizationArgs_ClientId,
        Discord_AuthorizationArgs_Clone,
        Discord_AuthorizationArgs_CodeChallenge,
        Discord_AuthorizationArgs_CustomSchemeParam,
        Discord_AuthorizationArgs_Drop,
        Discord_AuthorizationArgs_Init,
        Discord_AuthorizationArgs_IntegrationType,
        Discord_AuthorizationArgs_Nonce,
        Discord_AuthorizationArgs_Scopes,
        Discord_AuthorizationArgs_SetClientId,
        Discord_AuthorizationArgs_SetCodeChallenge,
        Discord_AuthorizationArgs_SetCustomSchemeParam,
        Discord_AuthorizationArgs_SetIntegrationType,
        Discord_AuthorizationArgs_SetNonce,
        Discord_AuthorizationArgs_SetScopes,
        Discord_AuthorizationArgs_SetState,
        Discord_AuthorizationArgs_State,
        Discord_AuthorizationCodeChallenge_Challenge,
        Discord_AuthorizationCodeChallenge_Clone,
        Discord_AuthorizationCodeChallenge_Drop,
        Discord_AuthorizationCodeChallenge_Init,
        Discord_AuthorizationCodeChallenge_Method,
        Discord_AuthorizationCodeChallenge_SetChallenge,
        Discord_AuthorizationCodeChallenge_SetMethod,
        Discord_AuthorizationCodeVerifier_Challenge,
        Discord_AuthorizationCodeVerifier_Clone,
        Discord_AuthorizationCodeVerifier_Drop,
        Discord_AuthorizationCodeVerifier_SetChallenge,
        Discord_AuthorizationCodeVerifier_SetVerifier,
        Discord_AuthorizationCodeVerifier_Verifier,
        ];
    }
}

fn resolve_misc_handles(name: &str) -> Option<usize> {
    resolve_exports! {
        name;
        handles => [
        Discord_CallInfoHandle_ChannelId,
        Discord_CallInfoHandle_Clone,
        Discord_CallInfoHandle_Drop,
        Discord_CallInfoHandle_GetParticipants,
        Discord_CallInfoHandle_GetVoiceStateHandle,
        Discord_CallInfoHandle_GuildId,
        Discord_Call_Clone,
        Discord_Call_Drop,
        Discord_Call_GetAudioMode,
        Discord_Call_GetChannelId,
        Discord_Call_GetGuildId,
        Discord_Call_GetLocalMute,
        Discord_Call_GetPTTActive,
        Discord_Call_GetPTTReleaseDelay,
        Discord_Call_GetParticipantVolume,
        Discord_Call_GetParticipants,
        Discord_Call_GetSelfDeaf,
        Discord_Call_GetSelfMute,
        Discord_Call_GetStatus,
        Discord_Call_GetVADThreshold,
        Discord_Call_GetVoiceStateHandle,
        Discord_Call_SetAudioMode,
        Discord_Call_SetLocalMute,
        Discord_Call_SetOnVoiceStateChangedCallback,
        Discord_Call_SetPTTActive,
        Discord_Call_SetPTTReleaseDelay,
        Discord_Call_SetParticipantChangedCallback,
        Discord_Call_SetParticipantVolume,
        Discord_Call_SetSelfDeaf,
        Discord_Call_SetSelfMute,
        Discord_Call_SetSpeakingStatusChangedCallback,
        Discord_Call_SetStatusChangedCallback,
        Discord_Call_SetVADThreshold,
        Discord_ChannelHandle_Clone,
        Discord_ChannelHandle_Drop,
        Discord_ChannelHandle_Id,
        Discord_ChannelHandle_Name,
        Discord_ChannelHandle_Recipients,
        Discord_ChannelHandle_Type,
        Discord_ClientCreateOptions_ApiBase,
        Discord_ClientCreateOptions_Clone,
        Discord_ClientCreateOptions_CpuAffinityMask,
        Discord_ClientCreateOptions_Drop,
        Discord_ClientCreateOptions_ExperimentalAndroidPreventCommsForBluetooth,
        Discord_ClientCreateOptions_ExperimentalAudioSystem,
        Discord_ClientCreateOptions_Init,
        Discord_ClientCreateOptions_SetApiBase,
        Discord_ClientCreateOptions_SetCpuAffinityMask,
        Discord_ClientCreateOptions_SetExperimentalAndroidPreventCommsForBluetooth,
        Discord_ClientCreateOptions_SetExperimentalAudioSystem,
        Discord_ClientCreateOptions_SetWebBase,
        Discord_ClientCreateOptions_WebBase,
        Discord_ClientResult_Clone,
        Discord_ClientResult_Drop,
        Discord_ClientResult_Error,
        Discord_ClientResult_ErrorCode,
        Discord_ClientResult_ResponseBody,
        Discord_ClientResult_RetryAfter,
        Discord_ClientResult_Retryable,
        Discord_ClientResult_SetError,
        Discord_ClientResult_SetErrorCode,
        Discord_ClientResult_SetResponseBody,
        Discord_ClientResult_SetRetryAfter,
        Discord_ClientResult_SetRetryable,
        Discord_ClientResult_SetStatus,
        Discord_ClientResult_SetSuccessful,
        Discord_ClientResult_SetType,
        Discord_ClientResult_Status,
        Discord_ClientResult_Successful,
        Discord_ClientResult_ToString,
        Discord_ClientResult_Type,
        Discord_DeviceAuthorizationArgs_ClientId,
        Discord_DeviceAuthorizationArgs_Clone,
        Discord_DeviceAuthorizationArgs_Drop,
        Discord_DeviceAuthorizationArgs_Init,
        Discord_DeviceAuthorizationArgs_Scopes,
        Discord_DeviceAuthorizationArgs_SetClientId,
        Discord_DeviceAuthorizationArgs_SetScopes,
        Discord_DiscordClientGuildVoiceMember_AvatarHash,
        Discord_DiscordClientGuildVoiceMember_Clone,
        Discord_DiscordClientGuildVoiceMember_Deaf,
        Discord_DiscordClientGuildVoiceMember_DisplayName,
        Discord_DiscordClientGuildVoiceMember_Drop,
        Discord_DiscordClientGuildVoiceMember_Init,
        Discord_DiscordClientGuildVoiceMember_Mute,
        Discord_DiscordClientGuildVoiceMember_SelfDeaf,
        Discord_DiscordClientGuildVoiceMember_SelfMute,
        Discord_DiscordClientGuildVoiceMember_SetAvatarHash,
        Discord_DiscordClientGuildVoiceMember_SetDeaf,
        Discord_DiscordClientGuildVoiceMember_SetDisplayName,
        Discord_DiscordClientGuildVoiceMember_SetMute,
        Discord_DiscordClientGuildVoiceMember_SetSelfDeaf,
        Discord_DiscordClientGuildVoiceMember_SetSelfMute,
        Discord_DiscordClientGuildVoiceMember_SetSpeaking,
        Discord_DiscordClientGuildVoiceMember_SetUserId,
        Discord_DiscordClientGuildVoiceMember_SetUsername,
        Discord_DiscordClientGuildVoiceMember_Speaking,
        Discord_DiscordClientGuildVoiceMember_UserId,
        Discord_DiscordClientGuildVoiceMember_Username,
        Discord_DiscordClientGuildVoiceSnapshot_Channel,
        Discord_DiscordClientGuildVoiceSnapshot_Clone,
        Discord_DiscordClientGuildVoiceSnapshot_Drop,
        Discord_DiscordClientGuildVoiceSnapshot_Members,
        Discord_DiscordClientGuildVoiceSnapshot_Selected,
        Discord_DiscordClientGuildVoiceSnapshot_SetChannel,
        Discord_DiscordClientGuildVoiceSnapshot_SetSelected,
        Discord_DiscordClientGuildVoiceSnapshot_SetSpeakingAvailable,
        Discord_DiscordClientGuildVoiceSnapshot_SpeakingAvailable,
        Discord_GuildChannel_Clone,
        Discord_GuildChannel_Drop,
        Discord_GuildChannel_Id,
        Discord_GuildChannel_IsLinkable,
        Discord_GuildChannel_IsViewableAndWriteableByAllMembers,
        Discord_GuildChannel_LinkedLobby,
        Discord_GuildChannel_Name,
        Discord_GuildChannel_ParentId,
        Discord_GuildChannel_Position,
        Discord_GuildChannel_SetId,
        Discord_GuildChannel_SetIsLinkable,
        Discord_GuildChannel_SetIsViewableAndWriteableByAllMembers,
        Discord_GuildChannel_SetLinkedLobby,
        Discord_GuildChannel_SetName,
        Discord_GuildChannel_SetParentId,
        Discord_GuildChannel_SetPosition,
        Discord_GuildChannel_SetType,
        Discord_GuildChannel_Type,
        Discord_GuildMinimal_Clone,
        Discord_GuildMinimal_Drop,
        Discord_GuildMinimal_Id,
        Discord_GuildMinimal_Name,
        Discord_GuildMinimal_SetId,
        Discord_GuildMinimal_SetName,
        Discord_LinkedChannel_Clone,
        Discord_LinkedChannel_Drop,
        Discord_LinkedChannel_GuildId,
        Discord_LinkedChannel_Id,
        Discord_LinkedChannel_Name,
        Discord_LinkedChannel_SetGuildId,
        Discord_LinkedChannel_SetId,
        Discord_LinkedChannel_SetName,
        Discord_LinkedLobby_ApplicationId,
        Discord_LinkedLobby_Clone,
        Discord_LinkedLobby_Drop,
        Discord_LinkedLobby_Init,
        Discord_LinkedLobby_LobbyId,
        Discord_LinkedLobby_SetApplicationId,
        Discord_LinkedLobby_SetLobbyId,
        ];
    }
}

fn resolve_social_handles(name: &str) -> Option<usize> {
    resolve_exports! {
        name;
        handles => [
        Discord_LobbyHandle_Clone,
        Discord_LobbyHandle_Drop,
        Discord_LobbyHandle_GetCallInfoHandle,
        Discord_LobbyHandle_GetLobbyMemberHandle,
        Discord_LobbyHandle_Id,
        Discord_LobbyHandle_LinkedChannel,
        Discord_LobbyHandle_LobbyMemberIds,
        Discord_LobbyHandle_LobbyMembers,
        Discord_LobbyHandle_Metadata,
        Discord_LobbyMemberHandle_CanLinkLobby,
        Discord_LobbyMemberHandle_Clone,
        Discord_LobbyMemberHandle_Connected,
        Discord_LobbyMemberHandle_Drop,
        Discord_LobbyMemberHandle_Id,
        Discord_LobbyMemberHandle_Metadata,
        Discord_LobbyMemberHandle_User,
        Discord_MessageHandle_AdditionalContent,
        Discord_MessageHandle_AdditionalName,
        Discord_MessageHandle_ApplicationId,
        Discord_MessageHandle_Author,
        Discord_MessageHandle_AuthorId,
        Discord_MessageHandle_Channel,
        Discord_MessageHandle_ChannelId,
        Discord_MessageHandle_Clone,
        Discord_MessageHandle_Content,
        Discord_MessageHandle_DisclosureType,
        Discord_MessageHandle_Drop,
        Discord_MessageHandle_EditedTimestamp,
        Discord_MessageHandle_Id,
        Discord_MessageHandle_Lobby,
        Discord_MessageHandle_Metadata,
        Discord_MessageHandle_ModerationMetadata,
        Discord_MessageHandle_RawContent,
        Discord_MessageHandle_Recipient,
        Discord_MessageHandle_RecipientId,
        Discord_MessageHandle_SentFromGame,
        Discord_MessageHandle_SentTimestamp,
        Discord_RelationshipHandle_Clone,
        Discord_RelationshipHandle_DiscordRelationshipType,
        Discord_RelationshipHandle_Drop,
        Discord_RelationshipHandle_GameRelationshipType,
        Discord_RelationshipHandle_Id,
        Discord_RelationshipHandle_IsSpamRequest,
        Discord_RelationshipHandle_User,
        Discord_UserApplicationProfileHandle_AvatarHash,
        Discord_UserApplicationProfileHandle_Clone,
        Discord_UserApplicationProfileHandle_Drop,
        Discord_UserApplicationProfileHandle_Metadata,
        Discord_UserApplicationProfileHandle_ProviderId,
        Discord_UserApplicationProfileHandle_ProviderIssuedUserId,
        Discord_UserApplicationProfileHandle_ProviderType,
        Discord_UserApplicationProfileHandle_Username,
        Discord_UserHandle_Avatar,
        Discord_UserHandle_AvatarUrl,
        Discord_UserHandle_Clone,
        Discord_UserHandle_DisplayName,
        Discord_UserHandle_Drop,
        Discord_UserHandle_GameActivity,
        Discord_UserHandle_GlobalName,
        Discord_UserHandle_Id,
        Discord_UserHandle_IsProvisional,
        Discord_UserHandle_Relationship,
        Discord_UserHandle_Status,
        Discord_UserHandle_UserApplicationProfiles,
        Discord_UserHandle_Username,
        Discord_UserMessageSummary_Clone,
        Discord_UserMessageSummary_Drop,
        Discord_UserMessageSummary_LastMessageId,
        Discord_UserMessageSummary_UserId,
        Discord_VADThresholdSettings_Automatic,
        Discord_VADThresholdSettings_Drop,
        Discord_VADThresholdSettings_SetAutomatic,
        Discord_VADThresholdSettings_SetVadThreshold,
        Discord_VADThresholdSettings_VadThreshold,
        Discord_VoiceSettings_AutomaticGainControl,
        Discord_VoiceSettings_Clone,
        Discord_VoiceSettings_Drop,
        Discord_VoiceSettings_EchoCancellation,
        Discord_VoiceSettings_InputMode,
        Discord_VoiceSettings_InputVolume,
        Discord_VoiceSettings_NoiseCancellation,
        Discord_VoiceSettings_NoiseSuppression,
        Discord_VoiceSettings_OutputVolume,
        Discord_VoiceSettings_PttKey,
        Discord_VoiceSettings_SelfDeaf,
        Discord_VoiceSettings_SelfMute,
        Discord_VoiceSettings_SetAutomaticGainControl,
        Discord_VoiceSettings_SetEchoCancellation,
        Discord_VoiceSettings_SetInputMode,
        Discord_VoiceSettings_SetInputVolume,
        Discord_VoiceSettings_SetNoiseCancellation,
        Discord_VoiceSettings_SetNoiseSuppression,
        Discord_VoiceSettings_SetOutputVolume,
        Discord_VoiceSettings_SetPttKey,
        Discord_VoiceSettings_SetSelfDeaf,
        Discord_VoiceSettings_SetSelfMute,
        Discord_VoiceStateHandle_Clone,
        Discord_VoiceStateHandle_Drop,
        Discord_VoiceStateHandle_SelfDeaf,
        Discord_VoiceStateHandle_SelfMute,
        ];
    }
}
