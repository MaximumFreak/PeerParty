//! Opaque handle FFI implementations (`Init`, `Drop`, `Clone`, getters, setters)
//! for all Discord Social SDK value/handle structs in `cdiscord.h`.

use std::any::TypeId;
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::LazyLock;

use peerparty_core::sync::traced::Mutex;

// ---- Generic boxing helpers ----

static LIVE_OPAQUES: LazyLock<Mutex<HashMap<usize, TypeId>>> =
    LazyLock::new(|| Mutex::new("discord.social.opaques", HashMap::new()));

#[inline]
pub fn box_opaque<T: 'static>(val: T) -> *mut c_void {
    let ptr: *mut c_void = Box::into_raw(Box::new(val)).cast();
    LIVE_OPAQUES.lock().insert(ptr as usize, TypeId::of::<T>());
    ptr
}

#[cfg(test)]
pub(crate) fn is_opaque_live(ptr: *mut c_void) -> bool {
    LIVE_OPAQUES.lock().contains_key(&(ptr as usize))
}

#[cfg(test)]
pub(crate) fn live_opaque_count() -> usize {
    LIVE_OPAQUES.lock().len()
}

/// Drops the boxed value stored in `slot` if it was allocated by [`box_opaque`]
/// with type `T`, then clears `slot` to null.
///
/// # Safety
///
/// If `slot` is non-null, it must be valid for reads and writes and properly
/// aligned for `*mut c_void`. The pointer stored in `*slot`, if previously
/// registered in `LIVE_OPAQUES` as `T`, must still be uniquely owned and not
/// aliased elsewhere when dropped.
#[inline]
pub unsafe fn drop_opaque<T: 'static>(slot: *mut *mut c_void) {
    if slot.is_null() {
        return;
    }
    // SAFETY: Caller guarantees `slot` is valid for reads and aligned when non-null.
    let ptr = unsafe { *slot };
    if ptr.is_null() {
        return;
    }
    // SAFETY: Caller guarantees `slot` is valid for writes when non-null.
    unsafe { *slot = std::ptr::null_mut() };
    let matched = {
        let mut live = LIVE_OPAQUES.lock();
        if live.get(&(ptr as usize)) == Some(&TypeId::of::<T>()) {
            live.remove(&(ptr as usize));
            true
        } else {
            false
        }
    };
    if matched {
        // SAFETY: `ptr` was allocated via `Box::into_raw(Box::new(val))` for `T`
        // and removed from `LIVE_OPAQUES` so it is dropped at most once.
        drop(unsafe { Box::from_raw(ptr.cast::<T>()) });
    }
}

/// Borrows the opaque value pointed to by `ptr` as `&T`.
///
/// # Safety
///
/// If `ptr` is non-null, it must point to a valid, initialized value of type `T`
/// that remains alive and unmutated for lifetime `'a`.
#[inline]
pub unsafe fn ref_opaque<'a, T>(ptr: *mut c_void) -> Option<&'a T> {
    if ptr.is_null() {
        None
    } else {
        // SAFETY: Caller guarantees non-null `ptr` points to a valid `T` for `'a`.
        Some(unsafe { &*ptr.cast::<T>() })
    }
}

/// Mutably borrows the opaque value pointed to by `ptr` as `&mut T`.
///
/// # Safety
///
/// If `ptr` is non-null, it must point to a valid, initialized value of type `T`
/// with exclusive access for lifetime `'a`.
#[inline]
pub unsafe fn mut_opaque<'a, T>(ptr: *mut c_void) -> Option<&'a mut T> {
    if ptr.is_null() {
        None
    } else {
        // SAFETY: Caller guarantees non-null `ptr` points to an exclusively accessible `T` for `'a`.
        Some(unsafe { &mut *ptr.cast::<T>() })
    }
}

/// Boxes `val` and stores its opaque pointer in `out` via `set`.
///
/// # Safety
///
/// If `out` is non-null, it must be valid for reads and writes, properly
/// aligned for `H`, and exclusively accessible for the duration of the call.
pub unsafe fn write_handle<H, T: 'static>(out: *mut H, val: T, set: fn(&mut H, *mut c_void)) {
    if !out.is_null() {
        // SAFETY: Caller guarantees non-null `out` is valid and exclusively accessible.
        set(unsafe { &mut *out }, box_opaque(val));
    }
}

macro_rules! impl_opaque_ref {
    ($fn:ident, $c_ty:ty, $data:ty) => {
        fn $fn<'a>(h: *mut $c_ty) -> Option<&'a $data> {
            if h.is_null() {
                None
            } else {
                // SAFETY: Internal helper called with SDK-owned handle pointers validated non-null.
                unsafe { crate::social::handles::ref_opaque::<$data>((*h).opaque) }
            }
        }
    };
    ($fn:ident, $c_ty:ty, $data:ty, [$idx:expr]) => {
        fn $fn<'a>(h: *mut $c_ty) -> Option<&'a $data> {
            if h.is_null() {
                None
            } else {
                // SAFETY: Internal helper called with SDK-owned handle pointers validated non-null.
                unsafe { crate::social::handles::ref_opaque::<$data>((*h).opaque[$idx]) }
            }
        }
    };
}

macro_rules! impl_lifecycle {
    ($c_ty:ty, $data:ty, init = $init:ident, drop = $drop:ident, clone = $clone:ident) => {
        ffi_fn! {
            pub unsafe extern "C" fn $init(h: *mut $c_ty) {
                if !h.is_null() {
                    // SAFETY: Caller guarantees non-null `h` points to a writable handle slot.
                    unsafe { (*h).opaque = crate::social::handles::box_opaque(<$data>::default()) };
                }
            }
        }
        impl_lifecycle!($c_ty, $data, drop = $drop, clone = $clone);
    };
    ($c_ty:ty, $data:ty, drop = $drop:ident, clone = $clone:ident) => {
        ffi_fn! {
            pub unsafe extern "C" fn $drop(h: *mut $c_ty) {
                if !h.is_null() {
                    // SAFETY: Caller guarantees non-null `h` points to a valid handle slot owning `$data` or null.
                    unsafe { crate::social::handles::drop_opaque::<$data>(&mut (*h).opaque) };
                }
            }
        }
        ffi_fn! {
            pub unsafe extern "C" fn $clone(dst: *mut $c_ty, src: *const $c_ty) {
                if dst.is_null() {
                    return;
                }
                let cloned = if src.is_null() {
                    std::ptr::null_mut()
                } else {
                    // SAFETY: Caller guarantees non-null `src` points to a valid handle containing `$data` or null.
                    if let Some(v) = unsafe { crate::social::handles::ref_opaque::<$data>((*src).opaque) } {
                        crate::social::handles::box_opaque(v.clone())
                    } else {
                        std::ptr::null_mut()
                    }
                };
                // SAFETY: Caller guarantees non-null `dst` points to a writable handle slot.
                unsafe { (*dst).opaque = cloned };
            }
        }
    };
}

macro_rules! impl_copy_prop {
    ($c_ty:ty, $data:ty, $field:ident, $val_ty:ty, set = $set:ident, get = $get:ident, default = $def:expr) => {
        ffi_fn! {
            pub unsafe extern "C" fn $set(h: *mut $c_ty, value: $val_ty) {
                if !h.is_null() {
                    // SAFETY: Caller guarantees non-null `h` points to a valid handle containing `$data` or null.
                    if let Some(d) = unsafe { crate::social::handles::mut_opaque::<$data>((*h).opaque) } {
                        d.$field = value;
                    }
                }
            }
        }
        ffi_fn! {
            pub unsafe extern "C" fn $get(h: *mut $c_ty) -> $val_ty {
                if !h.is_null() {
                    // SAFETY: Caller guarantees non-null `h` points to a valid handle containing `$data` or null.
                    if let Some(d) = unsafe { crate::social::handles::ref_opaque::<$data>((*h).opaque) } {
                        return d.$field;
                    }
                }
                $def
            }
        }
    };
}

macro_rules! impl_str_prop {
    ($c_ty:ty, $data:ty, $field:ident, set = $set:ident, get = $get:ident) => {
        ffi_fn! {
            pub unsafe extern "C" fn $set(h: *mut $c_ty, value: crate::social::abi::Discord_String) {
                if !h.is_null() {
                    // SAFETY: Caller guarantees non-null `h` points to a valid handle containing `$data` or null.
                    if let Some(d) = unsafe { crate::social::handles::mut_opaque::<$data>((*h).opaque) } {
                        d.$field = crate::social::abi::read_string(value);
                    }
                }
            }
        }
        ffi_fn! {
            pub unsafe extern "C" fn $get(h: *mut $c_ty, out: *mut crate::social::abi::Discord_String) {
                let text = if !h.is_null() {
                    // SAFETY: Caller guarantees non-null `h` points to a valid handle containing `$data` or null.
                    unsafe { crate::social::handles::ref_opaque::<$data>((*h).opaque) }
                        .map_or("", |d| d.$field.as_str())
                } else {
                    ""
                };
                // SAFETY: Caller guarantees non-null `out` is a writable `Discord_String` slot.
                unsafe { crate::social::abi::write_string_out(out, text) };
            }
        }
    };
}

macro_rules! impl_opt_str_prop {
    ($c_ty:ty, $data:ty, $field:ident, set = $set:ident, get = $get:ident) => {
        ffi_fn! {
            pub unsafe extern "C" fn $set(h: *mut $c_ty, value: *const crate::social::abi::Discord_String) {
                if !h.is_null() {
                    // SAFETY: Caller guarantees non-null `h` points to a valid handle containing `$data` or null.
                    if let Some(d) = unsafe { crate::social::handles::mut_opaque::<$data>((*h).opaque) } {
                        // SAFETY: Caller guarantees non-null `value` points to a valid `Discord_String`.
                        d.$field = unsafe { crate::social::abi::read_opt_string(value) };
                    }
                }
            }
        }
        ffi_fn! {
            pub unsafe extern "C" fn $get(h: *mut $c_ty, out: *mut crate::social::abi::Discord_String) -> bool {
                if !h.is_null() {
                    // SAFETY: Caller guarantees non-null `h` points to a valid handle containing `$data` or null.
                    if let Some(d) = unsafe { crate::social::handles::ref_opaque::<$data>((*h).opaque) } {
                        // SAFETY: Caller guarantees non-null `out` is a writable `Discord_String` slot.
                        return unsafe { crate::social::abi::write_opt_string_out(out, d.$field.as_deref()) };
                    }
                }
                false
            }
        }
    };
}

macro_rules! impl_opt_copy_prop {
    ($c_ty:ty, $data:ty, $field:ident, $val_ty:ty, set = $set:ident, get = $get:ident) => {
        ffi_fn! {
            pub unsafe extern "C" fn $set(h: *mut $c_ty, value: *const $val_ty) {
                if !h.is_null() {
                    // SAFETY: Caller guarantees non-null `h` points to a valid handle containing `$data` or null.
                    if let Some(d) = unsafe { crate::social::handles::mut_opaque::<$data>((*h).opaque) } {
                        d.$field = if value.is_null() {
                            None
                        } else {
                            // SAFETY: Caller guarantees non-null `value` points to a valid `$val_ty`.
                            Some(unsafe { *value })
                        };
                    }
                }
            }
        }
        ffi_fn! {
            pub unsafe extern "C" fn $get(h: *mut $c_ty, out: *mut $val_ty) -> bool {
                if !h.is_null() {
                    // SAFETY: Caller guarantees non-null `h` points to a valid handle containing `$data` or null.
                    if let Some(d) = unsafe { crate::social::handles::ref_opaque::<$data>((*h).opaque) }
                        && let Some(v) = d.$field
                    {
                        if !out.is_null() {
                            // SAFETY: Caller guarantees non-null `out` is valid for writes.
                            unsafe { *out = v };
                        }
                        return true;
                    }
                }
                false
            }
        }
    };
}

macro_rules! impl_opt_handle_prop {
    ($c_ty:ty, $data:ty, $field:ident, $sub_c:ty, $sub_data:ty, set = $set:ident, get = $get:ident) => {
        ffi_fn! {
            pub unsafe extern "C" fn $set(h: *mut $c_ty, value: *const $sub_c) {
                if !h.is_null() {
                    // SAFETY: Caller guarantees non-null `h` points to a valid handle containing `$data` or null.
                    if let Some(d) = unsafe { crate::social::handles::mut_opaque::<$data>((*h).opaque) } {
                        d.$field = if value.is_null() {
                            None
                        } else {
                            // SAFETY: Caller guarantees non-null `value` points to a valid `$sub_c` handle.
                            unsafe { crate::social::handles::ref_opaque::<$sub_data>((*value).opaque) }.cloned()
                        };
                    }
                }
            }
        }
        ffi_fn! {
            pub unsafe extern "C" fn $get(h: *mut $c_ty, out: *mut $sub_c) -> bool {
                if !h.is_null() {
                    // SAFETY: Caller guarantees non-null `h` points to a valid handle containing `$data` or null.
                    if let Some(d) = unsafe { crate::social::handles::ref_opaque::<$data>((*h).opaque) }
                        && let Some(v) = &d.$field
                    {
                        if !out.is_null() {
                            // SAFETY: Caller guarantees non-null `out` is a writable `$sub_c` handle slot.
                            unsafe { (*out).opaque = crate::social::handles::box_opaque(v.clone()) };
                        }
                        return true;
                    }
                }
                false
            }
        }
    };
}

mod activity;
mod auth_voice;
mod call;
mod channels_users;
mod lobby_msg;

pub use activity::{
    Discord_Activity_AddButton, Discord_Activity_ApplicationId, Discord_Activity_Assets,
    Discord_Activity_Clone, Discord_Activity_Details, Discord_Activity_DetailsUrl,
    Discord_Activity_Drop, Discord_Activity_Equals, Discord_Activity_GetButtons,
    Discord_Activity_Init, Discord_Activity_Name, Discord_Activity_ParentApplicationId,
    Discord_Activity_Party, Discord_Activity_Secrets, Discord_Activity_SetApplicationId,
    Discord_Activity_SetAssets, Discord_Activity_SetDetails, Discord_Activity_SetDetailsUrl,
    Discord_Activity_SetName, Discord_Activity_SetParentApplicationId, Discord_Activity_SetParty,
    Discord_Activity_SetSecrets, Discord_Activity_SetState, Discord_Activity_SetStateUrl,
    Discord_Activity_SetStatusDisplayType, Discord_Activity_SetSupportedPlatforms,
    Discord_Activity_SetTimestamps, Discord_Activity_SetType, Discord_Activity_State,
    Discord_Activity_StateUrl, Discord_Activity_StatusDisplayType,
    Discord_Activity_SupportedPlatforms, Discord_Activity_Timestamps, Discord_Activity_Type,
    Discord_ActivityAssets_Clone, Discord_ActivityAssets_Drop, Discord_ActivityAssets_Init,
    Discord_ActivityAssets_InviteCoverImage, Discord_ActivityAssets_LargeImage,
    Discord_ActivityAssets_LargeText, Discord_ActivityAssets_LargeUrl,
    Discord_ActivityAssets_SetInviteCoverImage, Discord_ActivityAssets_SetLargeImage,
    Discord_ActivityAssets_SetLargeText, Discord_ActivityAssets_SetLargeUrl,
    Discord_ActivityAssets_SetSmallImage, Discord_ActivityAssets_SetSmallText,
    Discord_ActivityAssets_SetSmallUrl, Discord_ActivityAssets_SmallImage,
    Discord_ActivityAssets_SmallText, Discord_ActivityAssets_SmallUrl,
    Discord_ActivityButton_Clone, Discord_ActivityButton_Drop, Discord_ActivityButton_Init,
    Discord_ActivityButton_Label, Discord_ActivityButton_SetLabel, Discord_ActivityButton_SetUrl,
    Discord_ActivityButton_Url, Discord_ActivityInvite_ApplicationId,
    Discord_ActivityInvite_ChannelId, Discord_ActivityInvite_Clone, Discord_ActivityInvite_Drop,
    Discord_ActivityInvite_Init, Discord_ActivityInvite_IsValid, Discord_ActivityInvite_MessageId,
    Discord_ActivityInvite_ParentApplicationId, Discord_ActivityInvite_PartyId,
    Discord_ActivityInvite_SenderId, Discord_ActivityInvite_SessionId,
    Discord_ActivityInvite_SetApplicationId, Discord_ActivityInvite_SetChannelId,
    Discord_ActivityInvite_SetIsValid, Discord_ActivityInvite_SetMessageId,
    Discord_ActivityInvite_SetParentApplicationId, Discord_ActivityInvite_SetPartyId,
    Discord_ActivityInvite_SetSenderId, Discord_ActivityInvite_SetSessionId,
    Discord_ActivityInvite_SetType, Discord_ActivityInvite_Type, Discord_ActivityParty_Clone,
    Discord_ActivityParty_CurrentSize, Discord_ActivityParty_Drop, Discord_ActivityParty_Id,
    Discord_ActivityParty_Init, Discord_ActivityParty_MaxSize, Discord_ActivityParty_Privacy,
    Discord_ActivityParty_SetCurrentSize, Discord_ActivityParty_SetId,
    Discord_ActivityParty_SetMaxSize, Discord_ActivityParty_SetPrivacy,
    Discord_ActivitySecrets_Clone, Discord_ActivitySecrets_Drop, Discord_ActivitySecrets_Init,
    Discord_ActivitySecrets_Join, Discord_ActivitySecrets_SetJoin,
    Discord_ActivityTimestamps_Clone, Discord_ActivityTimestamps_Drop,
    Discord_ActivityTimestamps_End, Discord_ActivityTimestamps_Init,
    Discord_ActivityTimestamps_SetEnd, Discord_ActivityTimestamps_SetStart,
    Discord_ActivityTimestamps_Start, Discord_ClientResult_Clone, Discord_ClientResult_Drop,
    Discord_ClientResult_Error, Discord_ClientResult_ErrorCode, Discord_ClientResult_ResponseBody,
    Discord_ClientResult_RetryAfter, Discord_ClientResult_Retryable, Discord_ClientResult_SetError,
    Discord_ClientResult_SetErrorCode, Discord_ClientResult_SetResponseBody,
    Discord_ClientResult_SetRetryAfter, Discord_ClientResult_SetRetryable,
    Discord_ClientResult_SetStatus, Discord_ClientResult_SetSuccessful,
    Discord_ClientResult_SetType, Discord_ClientResult_Status, Discord_ClientResult_Successful,
    Discord_ClientResult_ToString, Discord_ClientResult_Type,
};
pub use auth_voice::{
    Discord_AudioDevice_Clone, Discord_AudioDevice_Drop, Discord_AudioDevice_Equals,
    Discord_AudioDevice_Id, Discord_AudioDevice_IsDefault, Discord_AudioDevice_Name,
    Discord_AudioDevice_SetId, Discord_AudioDevice_SetIsDefault, Discord_AudioDevice_SetName,
    Discord_AuthorizationArgs_ClientId, Discord_AuthorizationArgs_Clone,
    Discord_AuthorizationArgs_CodeChallenge, Discord_AuthorizationArgs_CustomSchemeParam,
    Discord_AuthorizationArgs_Drop, Discord_AuthorizationArgs_Init,
    Discord_AuthorizationArgs_IntegrationType, Discord_AuthorizationArgs_Nonce,
    Discord_AuthorizationArgs_Scopes, Discord_AuthorizationArgs_SetClientId,
    Discord_AuthorizationArgs_SetCodeChallenge, Discord_AuthorizationArgs_SetCustomSchemeParam,
    Discord_AuthorizationArgs_SetIntegrationType, Discord_AuthorizationArgs_SetNonce,
    Discord_AuthorizationArgs_SetScopes, Discord_AuthorizationArgs_SetState,
    Discord_AuthorizationArgs_State, Discord_AuthorizationCodeChallenge_Challenge,
    Discord_AuthorizationCodeChallenge_Clone, Discord_AuthorizationCodeChallenge_Drop,
    Discord_AuthorizationCodeChallenge_Init, Discord_AuthorizationCodeChallenge_Method,
    Discord_AuthorizationCodeChallenge_SetChallenge, Discord_AuthorizationCodeChallenge_SetMethod,
    Discord_AuthorizationCodeVerifier_Challenge, Discord_AuthorizationCodeVerifier_Clone,
    Discord_AuthorizationCodeVerifier_Drop, Discord_AuthorizationCodeVerifier_SetChallenge,
    Discord_AuthorizationCodeVerifier_SetVerifier, Discord_AuthorizationCodeVerifier_Verifier,
    Discord_ClientCreateOptions_ApiBase, Discord_ClientCreateOptions_Clone,
    Discord_ClientCreateOptions_CpuAffinityMask, Discord_ClientCreateOptions_Drop,
    Discord_ClientCreateOptions_ExperimentalAndroidPreventCommsForBluetooth,
    Discord_ClientCreateOptions_ExperimentalAudioSystem, Discord_ClientCreateOptions_Init,
    Discord_ClientCreateOptions_SetApiBase, Discord_ClientCreateOptions_SetCpuAffinityMask,
    Discord_ClientCreateOptions_SetExperimentalAndroidPreventCommsForBluetooth,
    Discord_ClientCreateOptions_SetExperimentalAudioSystem, Discord_ClientCreateOptions_SetWebBase,
    Discord_ClientCreateOptions_WebBase, Discord_DeviceAuthorizationArgs_ClientId,
    Discord_DeviceAuthorizationArgs_Clone, Discord_DeviceAuthorizationArgs_Drop,
    Discord_DeviceAuthorizationArgs_Init, Discord_DeviceAuthorizationArgs_Scopes,
    Discord_DeviceAuthorizationArgs_SetClientId, Discord_DeviceAuthorizationArgs_SetScopes,
    Discord_VADThresholdSettings_Automatic, Discord_VADThresholdSettings_Drop,
    Discord_VADThresholdSettings_SetAutomatic, Discord_VADThresholdSettings_SetVadThreshold,
    Discord_VADThresholdSettings_VadThreshold, Discord_VoiceSettings_AutomaticGainControl,
    Discord_VoiceSettings_Clone, Discord_VoiceSettings_Drop,
    Discord_VoiceSettings_EchoCancellation, Discord_VoiceSettings_InputMode,
    Discord_VoiceSettings_InputVolume, Discord_VoiceSettings_NoiseCancellation,
    Discord_VoiceSettings_NoiseSuppression, Discord_VoiceSettings_OutputVolume,
    Discord_VoiceSettings_PttKey, Discord_VoiceSettings_SelfDeaf, Discord_VoiceSettings_SelfMute,
    Discord_VoiceSettings_SetAutomaticGainControl, Discord_VoiceSettings_SetEchoCancellation,
    Discord_VoiceSettings_SetInputMode, Discord_VoiceSettings_SetInputVolume,
    Discord_VoiceSettings_SetNoiseCancellation, Discord_VoiceSettings_SetNoiseSuppression,
    Discord_VoiceSettings_SetOutputVolume, Discord_VoiceSettings_SetPttKey,
    Discord_VoiceSettings_SetSelfDeaf, Discord_VoiceSettings_SetSelfMute,
    Discord_VoiceStateHandle_Clone, Discord_VoiceStateHandle_Drop,
    Discord_VoiceStateHandle_SelfDeaf, Discord_VoiceStateHandle_SelfMute,
};
pub use call::{
    Discord_Call_Clone, Discord_Call_Drop, Discord_Call_GetAudioMode, Discord_Call_GetChannelId,
    Discord_Call_GetGuildId, Discord_Call_GetLocalMute, Discord_Call_GetPTTActive,
    Discord_Call_GetPTTReleaseDelay, Discord_Call_GetParticipantVolume,
    Discord_Call_GetParticipants, Discord_Call_GetSelfDeaf, Discord_Call_GetSelfMute,
    Discord_Call_GetStatus, Discord_Call_GetVADThreshold, Discord_Call_GetVoiceStateHandle,
    Discord_Call_SetAudioMode, Discord_Call_SetLocalMute,
    Discord_Call_SetOnVoiceStateChangedCallback, Discord_Call_SetPTTActive,
    Discord_Call_SetPTTReleaseDelay, Discord_Call_SetParticipantChangedCallback,
    Discord_Call_SetParticipantVolume, Discord_Call_SetSelfDeaf, Discord_Call_SetSelfMute,
    Discord_Call_SetSpeakingStatusChangedCallback, Discord_Call_SetStatusChangedCallback,
    Discord_Call_SetVADThreshold, Discord_CallInfoHandle_ChannelId, Discord_CallInfoHandle_Clone,
    Discord_CallInfoHandle_Drop, Discord_CallInfoHandle_GetParticipants,
    Discord_CallInfoHandle_GetVoiceStateHandle, Discord_CallInfoHandle_GuildId,
};
pub use channels_users::{
    Discord_ChannelHandle_Clone, Discord_ChannelHandle_Drop, Discord_ChannelHandle_Id,
    Discord_ChannelHandle_Name, Discord_ChannelHandle_Recipients, Discord_ChannelHandle_Type,
    Discord_GuildChannel_Clone, Discord_GuildChannel_Drop, Discord_GuildChannel_Id,
    Discord_GuildChannel_IsLinkable, Discord_GuildChannel_IsViewableAndWriteableByAllMembers,
    Discord_GuildChannel_LinkedLobby, Discord_GuildChannel_Name, Discord_GuildChannel_ParentId,
    Discord_GuildChannel_Position, Discord_GuildChannel_SetId, Discord_GuildChannel_SetIsLinkable,
    Discord_GuildChannel_SetIsViewableAndWriteableByAllMembers,
    Discord_GuildChannel_SetLinkedLobby, Discord_GuildChannel_SetName,
    Discord_GuildChannel_SetParentId, Discord_GuildChannel_SetPosition,
    Discord_GuildChannel_SetType, Discord_GuildChannel_Type, Discord_GuildMinimal_Clone,
    Discord_GuildMinimal_Drop, Discord_GuildMinimal_Id, Discord_GuildMinimal_Name,
    Discord_GuildMinimal_SetId, Discord_GuildMinimal_SetName, Discord_LinkedChannel_Clone,
    Discord_LinkedChannel_Drop, Discord_LinkedChannel_GuildId, Discord_LinkedChannel_Id,
    Discord_LinkedChannel_Name, Discord_LinkedChannel_SetGuildId, Discord_LinkedChannel_SetId,
    Discord_LinkedChannel_SetName, Discord_LinkedLobby_ApplicationId, Discord_LinkedLobby_Clone,
    Discord_LinkedLobby_Drop, Discord_LinkedLobby_Init, Discord_LinkedLobby_LobbyId,
    Discord_LinkedLobby_SetApplicationId, Discord_LinkedLobby_SetLobbyId,
    Discord_RelationshipHandle_Clone, Discord_RelationshipHandle_DiscordRelationshipType,
    Discord_RelationshipHandle_Drop, Discord_RelationshipHandle_GameRelationshipType,
    Discord_RelationshipHandle_Id, Discord_RelationshipHandle_IsSpamRequest,
    Discord_RelationshipHandle_User, Discord_UserApplicationProfileHandle_AvatarHash,
    Discord_UserApplicationProfileHandle_Clone, Discord_UserApplicationProfileHandle_Drop,
    Discord_UserApplicationProfileHandle_Metadata, Discord_UserApplicationProfileHandle_ProviderId,
    Discord_UserApplicationProfileHandle_ProviderIssuedUserId,
    Discord_UserApplicationProfileHandle_ProviderType,
    Discord_UserApplicationProfileHandle_Username, Discord_UserHandle_Avatar,
    Discord_UserHandle_AvatarUrl, Discord_UserHandle_Clone, Discord_UserHandle_DisplayName,
    Discord_UserHandle_Drop, Discord_UserHandle_GameActivity, Discord_UserHandle_GlobalName,
    Discord_UserHandle_Id, Discord_UserHandle_IsProvisional, Discord_UserHandle_Relationship,
    Discord_UserHandle_Status, Discord_UserHandle_UserApplicationProfiles,
    Discord_UserHandle_Username,
};
pub use lobby_msg::{
    Discord_AdditionalContent_Clone, Discord_AdditionalContent_Count,
    Discord_AdditionalContent_Drop, Discord_AdditionalContent_Equals,
    Discord_AdditionalContent_Init, Discord_AdditionalContent_SetCount,
    Discord_AdditionalContent_SetTitle, Discord_AdditionalContent_SetType,
    Discord_AdditionalContent_Title, Discord_AdditionalContent_Type,
    Discord_DiscordClientGuildVoiceMember_AvatarHash, Discord_DiscordClientGuildVoiceMember_Clone,
    Discord_DiscordClientGuildVoiceMember_Deaf, Discord_DiscordClientGuildVoiceMember_DisplayName,
    Discord_DiscordClientGuildVoiceMember_Drop, Discord_DiscordClientGuildVoiceMember_Init,
    Discord_DiscordClientGuildVoiceMember_Mute, Discord_DiscordClientGuildVoiceMember_SelfDeaf,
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
    Discord_DiscordClientGuildVoiceMember_Speaking, Discord_DiscordClientGuildVoiceMember_UserId,
    Discord_DiscordClientGuildVoiceMember_Username,
    Discord_DiscordClientGuildVoiceSnapshot_Channel, Discord_DiscordClientGuildVoiceSnapshot_Clone,
    Discord_DiscordClientGuildVoiceSnapshot_Drop, Discord_DiscordClientGuildVoiceSnapshot_Members,
    Discord_DiscordClientGuildVoiceSnapshot_Selected,
    Discord_DiscordClientGuildVoiceSnapshot_SetChannel,
    Discord_DiscordClientGuildVoiceSnapshot_SetSelected,
    Discord_DiscordClientGuildVoiceSnapshot_SetSpeakingAvailable,
    Discord_DiscordClientGuildVoiceSnapshot_SpeakingAvailable, Discord_LobbyHandle_Clone,
    Discord_LobbyHandle_Drop, Discord_LobbyHandle_GetCallInfoHandle,
    Discord_LobbyHandle_GetLobbyMemberHandle, Discord_LobbyHandle_Id,
    Discord_LobbyHandle_LinkedChannel, Discord_LobbyHandle_LobbyMemberIds,
    Discord_LobbyHandle_LobbyMembers, Discord_LobbyHandle_Metadata,
    Discord_LobbyMemberHandle_CanLinkLobby, Discord_LobbyMemberHandle_Clone,
    Discord_LobbyMemberHandle_Connected, Discord_LobbyMemberHandle_Drop,
    Discord_LobbyMemberHandle_Id, Discord_LobbyMemberHandle_Metadata,
    Discord_LobbyMemberHandle_User, Discord_MessageHandle_AdditionalContent,
    Discord_MessageHandle_AdditionalName, Discord_MessageHandle_ApplicationId,
    Discord_MessageHandle_Author, Discord_MessageHandle_AuthorId, Discord_MessageHandle_Channel,
    Discord_MessageHandle_ChannelId, Discord_MessageHandle_Clone, Discord_MessageHandle_Content,
    Discord_MessageHandle_DisclosureType, Discord_MessageHandle_Drop,
    Discord_MessageHandle_EditedTimestamp, Discord_MessageHandle_Id, Discord_MessageHandle_Lobby,
    Discord_MessageHandle_Metadata, Discord_MessageHandle_ModerationMetadata,
    Discord_MessageHandle_RawContent, Discord_MessageHandle_Recipient,
    Discord_MessageHandle_RecipientId, Discord_MessageHandle_SentFromGame,
    Discord_MessageHandle_SentTimestamp, Discord_UserMessageSummary_Clone,
    Discord_UserMessageSummary_Drop, Discord_UserMessageSummary_LastMessageId,
    Discord_UserMessageSummary_UserId,
};
