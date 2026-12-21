//! Opaque handle FFI implementations (`Init`, `Drop`, `Clone`, getters, setters)
//! for all Discord Social SDK value/handle structs in `cdiscord.h`.

#![allow(non_snake_case, reason = "vendor C ABI PascalCase naming")]

use std::any::TypeId;
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::LazyLock;

use peerparty_core::sync::traced::Mutex;

use crate::sys::ffi::ffi_fn;

use super::abi::{
    CHANNEL_TYPE_DM, CHANNEL_TYPE_LOBBY, CallOnParticipantChanged, CallOnSpeakingStatusChanged,
    CallOnStatusChanged, CallOnVoiceStateChanged, CallbackBox, Discord_Activity,
    Discord_ActivityAssets, Discord_ActivityButton, Discord_ActivityButtonSpan,
    Discord_ActivityInvite, Discord_ActivityParty, Discord_ActivitySecrets,
    Discord_ActivityTimestamps, Discord_AdditionalContent, Discord_AudioDevice, Discord_Call,
    Discord_CallInfoHandle, Discord_ChannelHandle, Discord_ClientCreateOptions,
    Discord_ClientResult, Discord_DiscordClientGuildVoiceMember,
    Discord_DiscordClientGuildVoiceMemberSpan, Discord_DiscordClientGuildVoiceSnapshot,
    Discord_FreeFn, Discord_GuildChannel, Discord_GuildMinimal, Discord_LinkedChannel,
    Discord_LinkedLobby, Discord_LobbyHandle, Discord_LobbyMemberHandle,
    Discord_LobbyMemberHandleSpan, Discord_MessageHandle, Discord_Properties,
    Discord_RelationshipHandle, Discord_String, Discord_UInt64Span,
    Discord_UserApplicationProfileHandle, Discord_UserApplicationProfileHandleSpan,
    Discord_UserHandle, Discord_UserMessageSummary, Discord_VADThresholdSettings,
    Discord_VoiceSettings, Discord_VoiceStateHandle, alloc_span_raw, read_opt_string, read_string,
    write_opt_string_out, write_properties_out, write_string_out,
};
use super::state::{
    ActivityAssetsData, ActivityButtonData, ActivityData, ActivityInviteData, ActivityPartyData,
    ActivitySecretsData, ActivityTimestampsData, AdditionalContentData, AudioDeviceData,
    AuthCodeChallengeData, AuthCodeVerifierData, AuthorizationArgsData, CallHandleData,
    CallInfoData, ChannelData, ClientCreateOptionsData, ClientResultData,
    DeviceAuthorizationArgsData, GuildChannelData, GuildMinimalData, GuildVoiceMemberData,
    GuildVoiceSnapshotData, LinkedChannelData, LinkedLobbyData, LobbyMemberData, MessageData,
    RelationshipData, SocialLobbyData, UserAppProfileData, UserData, UserMessageSummaryData,
    VadThresholdData, VoiceSettingsData,
};

// ---- Generic boxing helpers ----

static LIVE_OPAQUES: LazyLock<Mutex<HashMap<usize, TypeId>>> =
    LazyLock::new(|| Mutex::new("discord.social.opaques", HashMap::new()));

#[inline]
pub fn box_opaque<T: 'static>(val: T) -> *mut c_void {
    let ptr: *mut c_void = Box::into_raw(Box::new(val)).cast();
    LIVE_OPAQUES.lock().insert(ptr as usize, TypeId::of::<T>());
    ptr
}

#[inline]
pub unsafe fn drop_opaque<T: 'static>(slot: *mut *mut c_void) {
    if slot.is_null() {
        return;
    }
    let ptr = unsafe { *slot };
    if ptr.is_null() {
        return;
    }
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
        drop(unsafe { Box::from_raw(ptr.cast::<T>()) });
    }
}

#[inline]
pub unsafe fn ref_opaque<'a, T>(ptr: *mut c_void) -> Option<&'a T> {
    if ptr.is_null() {
        None
    } else {
        Some(unsafe { &*ptr.cast::<T>() })
    }
}

#[inline]
pub unsafe fn mut_opaque<'a, T>(ptr: *mut c_void) -> Option<&'a mut T> {
    if ptr.is_null() {
        None
    } else {
        Some(unsafe { &mut *ptr.cast::<T>() })
    }
}

pub unsafe fn write_handle<H, T: 'static>(out: *mut H, val: T, set: fn(&mut H, *mut c_void)) {
    if !out.is_null() {
        set(unsafe { &mut *out }, box_opaque(val));
    }
}

macro_rules! impl_lifecycle {
    ($c_ty:ty, $data:ty, init = $init:ident, drop = $drop:ident, clone = $clone:ident) => {
        ffi_fn! {
            pub unsafe extern "C" fn $init(h: *mut $c_ty) {
                if !h.is_null() {
                    unsafe { (*h).opaque = box_opaque(<$data>::default()) };
                }
            }
        }
        impl_lifecycle!($c_ty, $data, drop = $drop, clone = $clone);
    };
    ($c_ty:ty, $data:ty, drop = $drop:ident, clone = $clone:ident) => {
        ffi_fn! {
            pub unsafe extern "C" fn $drop(h: *mut $c_ty) {
                if !h.is_null() {
                    unsafe { drop_opaque::<$data>(&mut (*h).opaque) };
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
                } else if let Some(v) = unsafe { ref_opaque::<$data>((*src).opaque) } {
                    box_opaque(v.clone())
                } else {
                    std::ptr::null_mut()
                };
                unsafe { (*dst).opaque = cloned };
            }
        }
    };
}

macro_rules! impl_copy_prop {
    ($c_ty:ty, $data:ty, $field:ident, $val_ty:ty, set = $set:ident, get = $get:ident, default = $def:expr) => {
        ffi_fn! {
            pub unsafe extern "C" fn $set(h: *mut $c_ty, value: $val_ty) {
                if !h.is_null()
                    && let Some(d) = unsafe { mut_opaque::<$data>((*h).opaque) }
                {
                    d.$field = value;
                }
            }
        }
        ffi_fn! {
            pub unsafe extern "C" fn $get(h: *mut $c_ty) -> $val_ty {
                if !h.is_null()
                    && let Some(d) = unsafe { ref_opaque::<$data>((*h).opaque) }
                {
                    d.$field
                } else {
                    $def
                }
            }
        }
    };
}

macro_rules! impl_str_prop {
    ($c_ty:ty, $data:ty, $field:ident, set = $set:ident, get = $get:ident) => {
        ffi_fn! {
            pub unsafe extern "C" fn $set(h: *mut $c_ty, value: Discord_String) {
                if !h.is_null()
                    && let Some(d) = unsafe { mut_opaque::<$data>((*h).opaque) }
                {
                    d.$field = read_string(value);
                }
            }
        }
        ffi_fn! {
            pub unsafe extern "C" fn $get(h: *mut $c_ty, out: *mut Discord_String) {
                let text = if !h.is_null()
                    && let Some(d) = unsafe { ref_opaque::<$data>((*h).opaque) }
                {
                    d.$field.as_str()
                } else {
                    ""
                };
                unsafe { write_string_out(out, text) };
            }
        }
    };
}

macro_rules! impl_opt_str_prop {
    ($c_ty:ty, $data:ty, $field:ident, set = $set:ident, get = $get:ident) => {
        ffi_fn! {
            pub unsafe extern "C" fn $set(h: *mut $c_ty, value: *const Discord_String) {
                if !h.is_null()
                    && let Some(d) = unsafe { mut_opaque::<$data>((*h).opaque) }
                {
                    d.$field = unsafe { read_opt_string(value) };
                }
            }
        }
        ffi_fn! {
            pub unsafe extern "C" fn $get(h: *mut $c_ty, out: *mut Discord_String) -> bool {
                if !h.is_null()
                    && let Some(d) = unsafe { ref_opaque::<$data>((*h).opaque) }
                {
                    unsafe { write_opt_string_out(out, d.$field.as_deref()) }
                } else {
                    false
                }
            }
        }
    };
}

macro_rules! impl_opt_copy_prop {
    ($c_ty:ty, $data:ty, $field:ident, $val_ty:ty, set = $set:ident, get = $get:ident) => {
        ffi_fn! {
            pub unsafe extern "C" fn $set(h: *mut $c_ty, value: *const $val_ty) {
                if !h.is_null()
                    && let Some(d) = unsafe { mut_opaque::<$data>((*h).opaque) }
                {
                    d.$field = (!value.is_null()).then(|| unsafe { *value });
                }
            }
        }
        ffi_fn! {
            pub unsafe extern "C" fn $get(h: *mut $c_ty, out: *mut $val_ty) -> bool {
                if !h.is_null()
                    && let Some(d) = unsafe { ref_opaque::<$data>((*h).opaque) }
                    && let Some(v) = d.$field
                {
                    if !out.is_null() {
                        unsafe { *out = v };
                    }
                    true
                } else {
                    false
                }
            }
        }
    };
}

macro_rules! impl_opt_handle_prop {
    ($c_ty:ty, $data:ty, $field:ident, $sub_c:ty, $sub_data:ty, set = $set:ident, get = $get:ident) => {
        ffi_fn! {
            pub unsafe extern "C" fn $set(h: *mut $c_ty, value: *const $sub_c) {
                if !h.is_null()
                    && let Some(d) = unsafe { mut_opaque::<$data>((*h).opaque) }
                {
                    d.$field = if value.is_null() {
                        None
                    } else {
                        unsafe { ref_opaque::<$sub_data>((*value).opaque) }.cloned()
                    };
                }
            }
        }
        ffi_fn! {
            pub unsafe extern "C" fn $get(h: *mut $c_ty, out: *mut $sub_c) -> bool {
                if !h.is_null()
                    && let Some(d) = unsafe { ref_opaque::<$data>((*h).opaque) }
                    && let Some(v) = &d.$field
                {
                    if !out.is_null() {
                        unsafe { (*out).opaque = box_opaque(v.clone()) };
                    }
                    true
                } else {
                    false
                }
            }
        }
    };
}

// ============================================================================
// ActivityInvite
// ============================================================================

impl_lifecycle!(
    Discord_ActivityInvite,
    ActivityInviteData,
    init = Discord_ActivityInvite_Init,
    drop = Discord_ActivityInvite_Drop,
    clone = Discord_ActivityInvite_Clone
);
impl_copy_prop!(
    Discord_ActivityInvite,
    ActivityInviteData,
    sender_id,
    u64,
    set = Discord_ActivityInvite_SetSenderId,
    get = Discord_ActivityInvite_SenderId,
    default = 0
);
impl_copy_prop!(
    Discord_ActivityInvite,
    ActivityInviteData,
    channel_id,
    u64,
    set = Discord_ActivityInvite_SetChannelId,
    get = Discord_ActivityInvite_ChannelId,
    default = 0
);
impl_copy_prop!(
    Discord_ActivityInvite,
    ActivityInviteData,
    message_id,
    u64,
    set = Discord_ActivityInvite_SetMessageId,
    get = Discord_ActivityInvite_MessageId,
    default = 0
);
impl_copy_prop!(
    Discord_ActivityInvite,
    ActivityInviteData,
    r#type,
    i32,
    set = Discord_ActivityInvite_SetType,
    get = Discord_ActivityInvite_Type,
    default = 0
);
impl_copy_prop!(
    Discord_ActivityInvite,
    ActivityInviteData,
    application_id,
    u64,
    set = Discord_ActivityInvite_SetApplicationId,
    get = Discord_ActivityInvite_ApplicationId,
    default = 0
);
impl_copy_prop!(
    Discord_ActivityInvite,
    ActivityInviteData,
    parent_application_id,
    u64,
    set = Discord_ActivityInvite_SetParentApplicationId,
    get = Discord_ActivityInvite_ParentApplicationId,
    default = 0
);
impl_str_prop!(
    Discord_ActivityInvite,
    ActivityInviteData,
    party_id,
    set = Discord_ActivityInvite_SetPartyId,
    get = Discord_ActivityInvite_PartyId
);
impl_str_prop!(
    Discord_ActivityInvite,
    ActivityInviteData,
    session_id,
    set = Discord_ActivityInvite_SetSessionId,
    get = Discord_ActivityInvite_SessionId
);
impl_copy_prop!(
    Discord_ActivityInvite,
    ActivityInviteData,
    is_valid,
    bool,
    set = Discord_ActivityInvite_SetIsValid,
    get = Discord_ActivityInvite_IsValid,
    default = false
);

// ============================================================================
// ActivityAssets, ActivityTimestamps, ActivityParty, ActivitySecrets, ActivityButton
// ============================================================================

impl_lifecycle!(
    Discord_ActivityAssets,
    ActivityAssetsData,
    init = Discord_ActivityAssets_Init,
    drop = Discord_ActivityAssets_Drop,
    clone = Discord_ActivityAssets_Clone
);
impl_opt_str_prop!(
    Discord_ActivityAssets,
    ActivityAssetsData,
    large_image,
    set = Discord_ActivityAssets_SetLargeImage,
    get = Discord_ActivityAssets_LargeImage
);
impl_opt_str_prop!(
    Discord_ActivityAssets,
    ActivityAssetsData,
    large_text,
    set = Discord_ActivityAssets_SetLargeText,
    get = Discord_ActivityAssets_LargeText
);
impl_opt_str_prop!(
    Discord_ActivityAssets,
    ActivityAssetsData,
    large_url,
    set = Discord_ActivityAssets_SetLargeUrl,
    get = Discord_ActivityAssets_LargeUrl
);
impl_opt_str_prop!(
    Discord_ActivityAssets,
    ActivityAssetsData,
    small_image,
    set = Discord_ActivityAssets_SetSmallImage,
    get = Discord_ActivityAssets_SmallImage
);
impl_opt_str_prop!(
    Discord_ActivityAssets,
    ActivityAssetsData,
    small_text,
    set = Discord_ActivityAssets_SetSmallText,
    get = Discord_ActivityAssets_SmallText
);
impl_opt_str_prop!(
    Discord_ActivityAssets,
    ActivityAssetsData,
    small_url,
    set = Discord_ActivityAssets_SetSmallUrl,
    get = Discord_ActivityAssets_SmallUrl
);
impl_opt_str_prop!(
    Discord_ActivityAssets,
    ActivityAssetsData,
    invite_cover_image,
    set = Discord_ActivityAssets_SetInviteCoverImage,
    get = Discord_ActivityAssets_InviteCoverImage
);

impl_lifecycle!(
    Discord_ActivityTimestamps,
    ActivityTimestampsData,
    init = Discord_ActivityTimestamps_Init,
    drop = Discord_ActivityTimestamps_Drop,
    clone = Discord_ActivityTimestamps_Clone
);
impl_copy_prop!(
    Discord_ActivityTimestamps,
    ActivityTimestampsData,
    start,
    u64,
    set = Discord_ActivityTimestamps_SetStart,
    get = Discord_ActivityTimestamps_Start,
    default = 0
);
impl_copy_prop!(
    Discord_ActivityTimestamps,
    ActivityTimestampsData,
    end,
    u64,
    set = Discord_ActivityTimestamps_SetEnd,
    get = Discord_ActivityTimestamps_End,
    default = 0
);

impl_lifecycle!(
    Discord_ActivityParty,
    ActivityPartyData,
    init = Discord_ActivityParty_Init,
    drop = Discord_ActivityParty_Drop,
    clone = Discord_ActivityParty_Clone
);
impl_str_prop!(
    Discord_ActivityParty,
    ActivityPartyData,
    id,
    set = Discord_ActivityParty_SetId,
    get = Discord_ActivityParty_Id
);
impl_copy_prop!(
    Discord_ActivityParty,
    ActivityPartyData,
    current_size,
    i32,
    set = Discord_ActivityParty_SetCurrentSize,
    get = Discord_ActivityParty_CurrentSize,
    default = 0
);
impl_copy_prop!(
    Discord_ActivityParty,
    ActivityPartyData,
    max_size,
    i32,
    set = Discord_ActivityParty_SetMaxSize,
    get = Discord_ActivityParty_MaxSize,
    default = 0
);
impl_copy_prop!(
    Discord_ActivityParty,
    ActivityPartyData,
    privacy,
    i32,
    set = Discord_ActivityParty_SetPrivacy,
    get = Discord_ActivityParty_Privacy,
    default = 0
);

impl_lifecycle!(
    Discord_ActivitySecrets,
    ActivitySecretsData,
    init = Discord_ActivitySecrets_Init,
    drop = Discord_ActivitySecrets_Drop,
    clone = Discord_ActivitySecrets_Clone
);
impl_str_prop!(
    Discord_ActivitySecrets,
    ActivitySecretsData,
    join,
    set = Discord_ActivitySecrets_SetJoin,
    get = Discord_ActivitySecrets_Join
);

impl_lifecycle!(
    Discord_ActivityButton,
    ActivityButtonData,
    init = Discord_ActivityButton_Init,
    drop = Discord_ActivityButton_Drop,
    clone = Discord_ActivityButton_Clone
);
impl_str_prop!(
    Discord_ActivityButton,
    ActivityButtonData,
    label,
    set = Discord_ActivityButton_SetLabel,
    get = Discord_ActivityButton_Label
);
impl_str_prop!(
    Discord_ActivityButton,
    ActivityButtonData,
    url,
    set = Discord_ActivityButton_SetUrl,
    get = Discord_ActivityButton_Url
);

// ============================================================================
// Activity
// ============================================================================

impl_lifecycle!(
    Discord_Activity,
    ActivityData,
    init = Discord_Activity_Init,
    drop = Discord_Activity_Drop,
    clone = Discord_Activity_Clone
);
impl_str_prop!(
    Discord_Activity,
    ActivityData,
    name,
    set = Discord_Activity_SetName,
    get = Discord_Activity_Name
);
impl_copy_prop!(
    Discord_Activity,
    ActivityData,
    r#type,
    i32,
    set = Discord_Activity_SetType,
    get = Discord_Activity_Type,
    default = 0
);
impl_opt_copy_prop!(
    Discord_Activity,
    ActivityData,
    status_display_type,
    i32,
    set = Discord_Activity_SetStatusDisplayType,
    get = Discord_Activity_StatusDisplayType
);
impl_opt_str_prop!(
    Discord_Activity,
    ActivityData,
    state,
    set = Discord_Activity_SetState,
    get = Discord_Activity_State
);
impl_opt_str_prop!(
    Discord_Activity,
    ActivityData,
    state_url,
    set = Discord_Activity_SetStateUrl,
    get = Discord_Activity_StateUrl
);
impl_opt_str_prop!(
    Discord_Activity,
    ActivityData,
    details,
    set = Discord_Activity_SetDetails,
    get = Discord_Activity_Details
);
impl_opt_str_prop!(
    Discord_Activity,
    ActivityData,
    details_url,
    set = Discord_Activity_SetDetailsUrl,
    get = Discord_Activity_DetailsUrl
);
impl_opt_copy_prop!(
    Discord_Activity,
    ActivityData,
    application_id,
    u64,
    set = Discord_Activity_SetApplicationId,
    get = Discord_Activity_ApplicationId
);
impl_opt_copy_prop!(
    Discord_Activity,
    ActivityData,
    parent_application_id,
    u64,
    set = Discord_Activity_SetParentApplicationId,
    get = Discord_Activity_ParentApplicationId
);
impl_opt_handle_prop!(
    Discord_Activity,
    ActivityData,
    assets,
    Discord_ActivityAssets,
    ActivityAssetsData,
    set = Discord_Activity_SetAssets,
    get = Discord_Activity_Assets
);
impl_opt_handle_prop!(
    Discord_Activity,
    ActivityData,
    timestamps,
    Discord_ActivityTimestamps,
    ActivityTimestampsData,
    set = Discord_Activity_SetTimestamps,
    get = Discord_Activity_Timestamps
);
impl_opt_handle_prop!(
    Discord_Activity,
    ActivityData,
    party,
    Discord_ActivityParty,
    ActivityPartyData,
    set = Discord_Activity_SetParty,
    get = Discord_Activity_Party
);
impl_opt_handle_prop!(
    Discord_Activity,
    ActivityData,
    secrets,
    Discord_ActivitySecrets,
    ActivitySecretsData,
    set = Discord_Activity_SetSecrets,
    get = Discord_Activity_Secrets
);
impl_copy_prop!(
    Discord_Activity,
    ActivityData,
    supported_platforms,
    i32,
    set = Discord_Activity_SetSupportedPlatforms,
    get = Discord_Activity_SupportedPlatforms,
    default = 1
);

ffi_fn! {
    pub unsafe extern "C" fn Discord_Activity_AddButton(
        h: *mut Discord_Activity,
        button: *const Discord_ActivityButton,
    ) {
        if !h.is_null()
            && !button.is_null()
            && let Some(d) = unsafe { mut_opaque::<ActivityData>((*h).opaque) }
            && let Some(b) = unsafe { ref_opaque::<ActivityButtonData>((*button).opaque) }
        {
            d.buttons.push(b.clone());
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Activity_Equals(
        h: *mut Discord_Activity,
        other: *const Discord_Activity,
    ) -> bool {
        if h.is_null() || other.is_null() {
            return false;
        }
        let a = unsafe { ref_opaque::<ActivityData>((*h).opaque) };
        let b = unsafe { ref_opaque::<ActivityData>((*other).opaque) };
        a == b
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Activity_GetButtons(
        h: *mut Discord_Activity,
        out: *mut Discord_ActivityButtonSpan,
    ) {
        if out.is_null() {
            return;
        }
        let Some(d) = (!h.is_null())
            .then(|| unsafe { ref_opaque::<ActivityData>((*h).opaque) })
            .flatten()
        else {
            unsafe { *out = Discord_ActivityButtonSpan::default() };
            return;
        };
        let handles: Vec<Discord_ActivityButton> = d
            .buttons
            .iter()
            .map(|b| Discord_ActivityButton {
                opaque: box_opaque(b.clone()),
            })
            .collect();
        let (ptr, size) = alloc_span_raw(&handles);
        unsafe { *out = Discord_ActivityButtonSpan { ptr, size } };
    }
}

// ============================================================================
// ClientResult
// ============================================================================

impl_lifecycle!(
    Discord_ClientResult,
    ClientResultData,
    drop = Discord_ClientResult_Drop,
    clone = Discord_ClientResult_Clone
);
impl_copy_prop!(
    Discord_ClientResult,
    ClientResultData,
    error_type,
    i32,
    set = Discord_ClientResult_SetType,
    get = Discord_ClientResult_Type,
    default = 0
);
impl_str_prop!(
    Discord_ClientResult,
    ClientResultData,
    error,
    set = Discord_ClientResult_SetError,
    get = Discord_ClientResult_Error
);
impl_copy_prop!(
    Discord_ClientResult,
    ClientResultData,
    error_code,
    i32,
    set = Discord_ClientResult_SetErrorCode,
    get = Discord_ClientResult_ErrorCode,
    default = 0
);
impl_copy_prop!(
    Discord_ClientResult,
    ClientResultData,
    status,
    i32,
    set = Discord_ClientResult_SetStatus,
    get = Discord_ClientResult_Status,
    default = 0
);
impl_str_prop!(
    Discord_ClientResult,
    ClientResultData,
    response_body,
    set = Discord_ClientResult_SetResponseBody,
    get = Discord_ClientResult_ResponseBody
);
impl_copy_prop!(
    Discord_ClientResult,
    ClientResultData,
    successful,
    bool,
    set = Discord_ClientResult_SetSuccessful,
    get = Discord_ClientResult_Successful,
    default = false
);
impl_copy_prop!(
    Discord_ClientResult,
    ClientResultData,
    retryable,
    bool,
    set = Discord_ClientResult_SetRetryable,
    get = Discord_ClientResult_Retryable,
    default = false
);
impl_copy_prop!(
    Discord_ClientResult,
    ClientResultData,
    retry_after,
    f32,
    set = Discord_ClientResult_SetRetryAfter,
    get = Discord_ClientResult_RetryAfter,
    default = 0.0
);

ffi_fn! {
    pub unsafe extern "C" fn Discord_ClientResult_ToString(
        h: *mut Discord_ClientResult,
        out: *mut Discord_String,
    ) {
        let text = if !h.is_null()
            && let Some(d) = unsafe { ref_opaque::<ClientResultData>((*h).opaque) }
        {
            if d.successful {
                "Ok".to_string()
            } else if !d.error.is_empty() {
                d.error.clone()
            } else {
                format!("Error({})", d.error_type)
            }
        } else {
            String::new()
        };
        unsafe { write_string_out(out, &text) };
    }
}

// ============================================================================
// Authorization types & ClientCreateOptions
// ============================================================================

impl_lifecycle!(
    super::abi::Discord_AuthorizationCodeChallenge,
    AuthCodeChallengeData,
    init = Discord_AuthorizationCodeChallenge_Init,
    drop = Discord_AuthorizationCodeChallenge_Drop,
    clone = Discord_AuthorizationCodeChallenge_Clone
);
impl_copy_prop!(
    super::abi::Discord_AuthorizationCodeChallenge,
    AuthCodeChallengeData,
    method,
    i32,
    set = Discord_AuthorizationCodeChallenge_SetMethod,
    get = Discord_AuthorizationCodeChallenge_Method,
    default = 0
);
impl_str_prop!(
    super::abi::Discord_AuthorizationCodeChallenge,
    AuthCodeChallengeData,
    challenge,
    set = Discord_AuthorizationCodeChallenge_SetChallenge,
    get = Discord_AuthorizationCodeChallenge_Challenge
);

impl_lifecycle!(
    super::abi::Discord_AuthorizationCodeVerifier,
    AuthCodeVerifierData,
    drop = Discord_AuthorizationCodeVerifier_Drop,
    clone = Discord_AuthorizationCodeVerifier_Clone
);
impl_str_prop!(
    super::abi::Discord_AuthorizationCodeVerifier,
    AuthCodeVerifierData,
    verifier,
    set = Discord_AuthorizationCodeVerifier_SetVerifier,
    get = Discord_AuthorizationCodeVerifier_Verifier
);

ffi_fn! {
    pub unsafe extern "C" fn Discord_AuthorizationCodeVerifier_SetChallenge(
        h: *mut super::abi::Discord_AuthorizationCodeVerifier,
        val: *mut super::abi::Discord_AuthorizationCodeChallenge,
    ) {
        if !h.is_null()
            && !val.is_null()
            && let Some(d) = unsafe { mut_opaque::<AuthCodeVerifierData>((*h).opaque) }
            && let Some(c) = unsafe { ref_opaque::<AuthCodeChallengeData>((*val).opaque) }
        {
            d.challenge = c.clone();
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_AuthorizationCodeVerifier_Challenge(
        h: *mut super::abi::Discord_AuthorizationCodeVerifier,
        out: *mut super::abi::Discord_AuthorizationCodeChallenge,
    ) {
        let c = if !h.is_null()
            && let Some(d) = unsafe { ref_opaque::<AuthCodeVerifierData>((*h).opaque) }
        {
            d.challenge.clone()
        } else {
            AuthCodeChallengeData::default()
        };
        if !out.is_null() {
            unsafe { (*out).opaque = box_opaque(c) };
        }
    }
}

impl_lifecycle!(
    super::abi::Discord_AuthorizationArgs,
    AuthorizationArgsData,
    init = Discord_AuthorizationArgs_Init,
    drop = Discord_AuthorizationArgs_Drop,
    clone = Discord_AuthorizationArgs_Clone
);
impl_copy_prop!(
    super::abi::Discord_AuthorizationArgs,
    AuthorizationArgsData,
    client_id,
    u64,
    set = Discord_AuthorizationArgs_SetClientId,
    get = Discord_AuthorizationArgs_ClientId,
    default = 0
);
impl_str_prop!(
    super::abi::Discord_AuthorizationArgs,
    AuthorizationArgsData,
    scopes,
    set = Discord_AuthorizationArgs_SetScopes,
    get = Discord_AuthorizationArgs_Scopes
);
impl_opt_str_prop!(
    super::abi::Discord_AuthorizationArgs,
    AuthorizationArgsData,
    state,
    set = Discord_AuthorizationArgs_SetState,
    get = Discord_AuthorizationArgs_State
);
impl_opt_str_prop!(
    super::abi::Discord_AuthorizationArgs,
    AuthorizationArgsData,
    nonce,
    set = Discord_AuthorizationArgs_SetNonce,
    get = Discord_AuthorizationArgs_Nonce
);
impl_opt_handle_prop!(
    super::abi::Discord_AuthorizationArgs,
    AuthorizationArgsData,
    code_challenge,
    super::abi::Discord_AuthorizationCodeChallenge,
    AuthCodeChallengeData,
    set = Discord_AuthorizationArgs_SetCodeChallenge,
    get = Discord_AuthorizationArgs_CodeChallenge
);
impl_opt_copy_prop!(
    super::abi::Discord_AuthorizationArgs,
    AuthorizationArgsData,
    integration_type,
    i32,
    set = Discord_AuthorizationArgs_SetIntegrationType,
    get = Discord_AuthorizationArgs_IntegrationType
);
impl_opt_str_prop!(
    super::abi::Discord_AuthorizationArgs,
    AuthorizationArgsData,
    custom_scheme_param,
    set = Discord_AuthorizationArgs_SetCustomSchemeParam,
    get = Discord_AuthorizationArgs_CustomSchemeParam
);

impl_lifecycle!(
    super::abi::Discord_DeviceAuthorizationArgs,
    DeviceAuthorizationArgsData,
    init = Discord_DeviceAuthorizationArgs_Init,
    drop = Discord_DeviceAuthorizationArgs_Drop,
    clone = Discord_DeviceAuthorizationArgs_Clone
);
impl_copy_prop!(
    super::abi::Discord_DeviceAuthorizationArgs,
    DeviceAuthorizationArgsData,
    client_id,
    u64,
    set = Discord_DeviceAuthorizationArgs_SetClientId,
    get = Discord_DeviceAuthorizationArgs_ClientId,
    default = 0
);
impl_str_prop!(
    super::abi::Discord_DeviceAuthorizationArgs,
    DeviceAuthorizationArgsData,
    scopes,
    set = Discord_DeviceAuthorizationArgs_SetScopes,
    get = Discord_DeviceAuthorizationArgs_Scopes
);

impl_lifecycle!(
    Discord_ClientCreateOptions,
    ClientCreateOptionsData,
    init = Discord_ClientCreateOptions_Init,
    drop = Discord_ClientCreateOptions_Drop,
    clone = Discord_ClientCreateOptions_Clone
);
impl_str_prop!(
    Discord_ClientCreateOptions,
    ClientCreateOptionsData,
    web_base,
    set = Discord_ClientCreateOptions_SetWebBase,
    get = Discord_ClientCreateOptions_WebBase
);
impl_str_prop!(
    Discord_ClientCreateOptions,
    ClientCreateOptionsData,
    api_base,
    set = Discord_ClientCreateOptions_SetApiBase,
    get = Discord_ClientCreateOptions_ApiBase
);
impl_copy_prop!(
    Discord_ClientCreateOptions,
    ClientCreateOptionsData,
    experimental_audio_system,
    i32,
    set = Discord_ClientCreateOptions_SetExperimentalAudioSystem,
    get = Discord_ClientCreateOptions_ExperimentalAudioSystem,
    default = 0
);
impl_copy_prop!(
    Discord_ClientCreateOptions,
    ClientCreateOptionsData,
    android_prevent_comms,
    bool,
    set = Discord_ClientCreateOptions_SetExperimentalAndroidPreventCommsForBluetooth,
    get = Discord_ClientCreateOptions_ExperimentalAndroidPreventCommsForBluetooth,
    default = false
);
impl_opt_copy_prop!(
    Discord_ClientCreateOptions,
    ClientCreateOptionsData,
    cpu_affinity_mask,
    u64,
    set = Discord_ClientCreateOptions_SetCpuAffinityMask,
    get = Discord_ClientCreateOptions_CpuAffinityMask
);

// ============================================================================
// VoiceStateHandle, VADThresholdSettings, AudioDevice, VoiceSettings
// ============================================================================

impl_lifecycle!(
    Discord_VoiceStateHandle,
    super::state::VoiceStateData,
    drop = Discord_VoiceStateHandle_Drop,
    clone = Discord_VoiceStateHandle_Clone
);

ffi_fn! {
    pub unsafe extern "C" fn Discord_VoiceStateHandle_SelfDeaf(
        h: *mut Discord_VoiceStateHandle,
    ) -> bool {
        !h.is_null()
            && unsafe { ref_opaque::<super::state::VoiceStateData>((*h).opaque) }
                .is_some_and(|v| v.self_deaf)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_VoiceStateHandle_SelfMute(
        h: *mut Discord_VoiceStateHandle,
    ) -> bool {
        !h.is_null()
            && unsafe { ref_opaque::<super::state::VoiceStateData>((*h).opaque) }
                .is_some_and(|v| v.self_mute)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_VADThresholdSettings_Drop(
        h: *mut Discord_VADThresholdSettings,
    ) {
        if !h.is_null() {
            unsafe { drop_opaque::<VadThresholdData>(&mut (*h).opaque) };
        }
    }
}
impl_copy_prop!(
    Discord_VADThresholdSettings,
    VadThresholdData,
    threshold,
    f32,
    set = Discord_VADThresholdSettings_SetVadThreshold,
    get = Discord_VADThresholdSettings_VadThreshold,
    default = -60.0
);
impl_copy_prop!(
    Discord_VADThresholdSettings,
    VadThresholdData,
    automatic,
    bool,
    set = Discord_VADThresholdSettings_SetAutomatic,
    get = Discord_VADThresholdSettings_Automatic,
    default = true
);

impl_lifecycle!(
    Discord_AudioDevice,
    AudioDeviceData,
    drop = Discord_AudioDevice_Drop,
    clone = Discord_AudioDevice_Clone
);
impl_str_prop!(
    Discord_AudioDevice,
    AudioDeviceData,
    id,
    set = Discord_AudioDevice_SetId,
    get = Discord_AudioDevice_Id
);
impl_str_prop!(
    Discord_AudioDevice,
    AudioDeviceData,
    name,
    set = Discord_AudioDevice_SetName,
    get = Discord_AudioDevice_Name
);
impl_copy_prop!(
    Discord_AudioDevice,
    AudioDeviceData,
    is_default,
    bool,
    set = Discord_AudioDevice_SetIsDefault,
    get = Discord_AudioDevice_IsDefault,
    default = false
);

ffi_fn! {
    pub unsafe extern "C" fn Discord_AudioDevice_Equals(
        h: *mut Discord_AudioDevice,
        rhs: *const Discord_AudioDevice,
    ) -> bool {
        if h.is_null() || rhs.is_null() {
            return false;
        }
        let a = unsafe { ref_opaque::<AudioDeviceData>((*h).opaque) };
        let b = unsafe { ref_opaque::<AudioDeviceData>((*rhs).opaque) };
        a == b
    }
}

impl_lifecycle!(
    Discord_VoiceSettings,
    VoiceSettingsData,
    drop = Discord_VoiceSettings_Drop,
    clone = Discord_VoiceSettings_Clone
);
impl_copy_prop!(
    Discord_VoiceSettings,
    VoiceSettingsData,
    self_mute,
    bool,
    set = Discord_VoiceSettings_SetSelfMute,
    get = Discord_VoiceSettings_SelfMute,
    default = false
);
impl_copy_prop!(
    Discord_VoiceSettings,
    VoiceSettingsData,
    self_deaf,
    bool,
    set = Discord_VoiceSettings_SetSelfDeaf,
    get = Discord_VoiceSettings_SelfDeaf,
    default = false
);
impl_copy_prop!(
    Discord_VoiceSettings,
    VoiceSettingsData,
    input_mode,
    i32,
    set = Discord_VoiceSettings_SetInputMode,
    get = Discord_VoiceSettings_InputMode,
    default = 0
);
impl_str_prop!(
    Discord_VoiceSettings,
    VoiceSettingsData,
    ptt_key,
    set = Discord_VoiceSettings_SetPttKey,
    get = Discord_VoiceSettings_PttKey
);
impl_copy_prop!(
    Discord_VoiceSettings,
    VoiceSettingsData,
    input_volume,
    f32,
    set = Discord_VoiceSettings_SetInputVolume,
    get = Discord_VoiceSettings_InputVolume,
    default = 100.0
);
impl_copy_prop!(
    Discord_VoiceSettings,
    VoiceSettingsData,
    output_volume,
    f32,
    set = Discord_VoiceSettings_SetOutputVolume,
    get = Discord_VoiceSettings_OutputVolume,
    default = 100.0
);
impl_copy_prop!(
    Discord_VoiceSettings,
    VoiceSettingsData,
    agc,
    bool,
    set = Discord_VoiceSettings_SetAutomaticGainControl,
    get = Discord_VoiceSettings_AutomaticGainControl,
    default = true
);
impl_copy_prop!(
    Discord_VoiceSettings,
    VoiceSettingsData,
    echo_cancellation,
    bool,
    set = Discord_VoiceSettings_SetEchoCancellation,
    get = Discord_VoiceSettings_EchoCancellation,
    default = true
);
impl_copy_prop!(
    Discord_VoiceSettings,
    VoiceSettingsData,
    noise_suppression,
    bool,
    set = Discord_VoiceSettings_SetNoiseSuppression,
    get = Discord_VoiceSettings_NoiseSuppression,
    default = true
);
impl_copy_prop!(
    Discord_VoiceSettings,
    VoiceSettingsData,
    noise_cancellation,
    bool,
    set = Discord_VoiceSettings_SetNoiseCancellation,
    get = Discord_VoiceSettings_NoiseCancellation,
    default = false
);

// ============================================================================
// Call & CallInfoHandle
// ============================================================================

fn call_ref<'a>(h: *mut Discord_Call) -> Option<&'a CallHandleData> {
    if h.is_null() {
        None
    } else {
        unsafe { ref_opaque::<CallHandleData>((*h).opaque[0]) }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Call_Drop(h: *mut Discord_Call) {
        if !h.is_null() {
            unsafe {
                drop_opaque::<CallHandleData>(&mut (*h).opaque[0]);
                (*h).opaque[1] = std::ptr::null_mut();
                (*h).opaque[2] = std::ptr::null_mut();
            }
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Call_Clone(dst: *mut Discord_Call, src: *mut Discord_Call) {
        if dst.is_null() {
            return;
        }
        let cloned = call_ref(src)
            .map(|c| box_opaque(c.clone()))
            .unwrap_or(std::ptr::null_mut());
        unsafe { (*dst).opaque = [cloned, std::ptr::null_mut(), std::ptr::null_mut()] };
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Call_GetAudioMode(h: *mut Discord_Call) -> i32 {
        call_ref(h).map_or(0, |c| c.0.lock().audio_mode)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Call_GetChannelId(h: *mut Discord_Call) -> u64 {
        call_ref(h).map_or(0, |c| c.0.lock().channel_id)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Call_GetGuildId(h: *mut Discord_Call) -> u64 {
        call_ref(h).map_or(0, |c| c.0.lock().guild_id)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Call_GetLocalMute(h: *mut Discord_Call, user_id: u64) -> bool {
        call_ref(h).is_some_and(|c| c.0.lock().local_mutes.get(&user_id).copied().unwrap_or(false))
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Call_GetParticipants(
        h: *mut Discord_Call,
        out: *mut Discord_UInt64Span,
    ) {
        if out.is_null() {
            return;
        }
        let ids = call_ref(h).map(|c| c.0.lock().participants.clone()).unwrap_or_default();
        let (ptr, size) = alloc_span_raw(&ids);
        unsafe { *out = Discord_UInt64Span { ptr, size } };
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Call_GetParticipantVolume(
        h: *mut Discord_Call,
        user_id: u64,
    ) -> f32 {
        call_ref(h).map_or(100.0, |c| {
            c.0.lock()
                .participant_volumes
                .get(&user_id)
                .copied()
                .unwrap_or(100.0)
        })
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Call_GetPTTActive(h: *mut Discord_Call) -> bool {
        call_ref(h).is_some_and(|c| c.0.lock().ptt_active)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Call_GetPTTReleaseDelay(h: *mut Discord_Call) -> u32 {
        call_ref(h).map_or(20, |c| c.0.lock().ptt_release_delay)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Call_GetSelfDeaf(h: *mut Discord_Call) -> bool {
        call_ref(h).is_some_and(|c| c.0.lock().self_deaf)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Call_GetSelfMute(h: *mut Discord_Call) -> bool {
        call_ref(h).is_some_and(|c| c.0.lock().self_mute)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Call_GetStatus(h: *mut Discord_Call) -> i32 {
        call_ref(h).map_or(0, |c| c.0.lock().status)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Call_GetVADThreshold(
        h: *mut Discord_Call,
        out: *mut Discord_VADThresholdSettings,
    ) {
        let data = call_ref(h).map_or_else(VadThresholdData::default, |c| {
            let g = c.0.lock();
            VadThresholdData {
                threshold: g.vad_threshold,
                automatic: g.vad_automatic,
            }
        });
        unsafe { write_handle(out, data, |dst, p| dst.opaque = p) };
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Call_GetVoiceStateHandle(
        h: *mut Discord_Call,
        user_id: u64,
        out: *mut Discord_VoiceStateHandle,
    ) -> bool {
        let Some(c) = call_ref(h) else { return false };
        let g = c.0.lock();
        if !g.participants.contains(&user_id) {
            return false;
        }
        let vs = super::state::VoiceStateData {
            self_deaf: user_id == super::state::my_social_user_id() && g.self_deaf,
            self_mute: user_id == super::state::my_social_user_id() && g.self_mute,
        };
        unsafe { write_handle(out, vs, |dst, p| dst.opaque = p) };
        true
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Call_SetAudioMode(h: *mut Discord_Call, mode: i32) {
        if let Some(c) = call_ref(h) {
            c.0.lock().audio_mode = mode;
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Call_SetLocalMute(
        h: *mut Discord_Call,
        user_id: u64,
        mute: bool,
    ) {
        if let Some(c) = call_ref(h) {
            c.0.lock().local_mutes.insert(user_id, mute);
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Call_SetParticipantVolume(
        h: *mut Discord_Call,
        user_id: u64,
        vol: f32,
    ) {
        if let Some(c) = call_ref(h) {
            c.0.lock().participant_volumes.insert(user_id, vol);
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Call_SetPTTActive(h: *mut Discord_Call, active: bool) {
        if let Some(c) = call_ref(h) {
            c.0.lock().ptt_active = active;
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Call_SetPTTReleaseDelay(h: *mut Discord_Call, ms: u32) {
        if let Some(c) = call_ref(h) {
            c.0.lock().ptt_release_delay = ms;
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Call_SetSelfDeaf(h: *mut Discord_Call, deaf: bool) {
        if let Some(c) = call_ref(h) {
            c.0.lock().self_deaf = deaf;
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Call_SetSelfMute(h: *mut Discord_Call, mute: bool) {
        if let Some(c) = call_ref(h) {
            c.0.lock().self_mute = mute;
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Call_SetVADThreshold(
        h: *mut Discord_Call,
        automatic: bool,
        threshold: f32,
    ) {
        if let Some(c) = call_ref(h) {
            let mut g = c.0.lock();
            g.vad_automatic = automatic;
            g.vad_threshold = threshold;
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Call_SetOnVoiceStateChangedCallback(
        h: *mut Discord_Call,
        cb: CallOnVoiceStateChanged,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        let _old = call_ref(h).and_then(|c| c.0.lock().on_voice_state.replace(boxed));
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Call_SetParticipantChangedCallback(
        h: *mut Discord_Call,
        cb: CallOnParticipantChanged,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        let _old = call_ref(h).and_then(|c| c.0.lock().on_participant.replace(boxed));
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Call_SetSpeakingStatusChangedCallback(
        h: *mut Discord_Call,
        cb: CallOnSpeakingStatusChanged,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        let _old = call_ref(h).and_then(|c| c.0.lock().on_speaking.replace(boxed));
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Call_SetStatusChangedCallback(
        h: *mut Discord_Call,
        cb: CallOnStatusChanged,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        let _old = call_ref(h).and_then(|c| c.0.lock().on_status.replace(boxed));
    }
}

impl_lifecycle!(
    Discord_CallInfoHandle,
    CallInfoData,
    drop = Discord_CallInfoHandle_Drop,
    clone = Discord_CallInfoHandle_Clone
);

ffi_fn! {
    pub unsafe extern "C" fn Discord_CallInfoHandle_ChannelId(
        h: *mut Discord_CallInfoHandle,
    ) -> u64 {
        (!h.is_null())
            .then(|| unsafe { ref_opaque::<CallInfoData>((*h).opaque) })
            .flatten()
            .map_or(0, |d| d.channel_id)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_CallInfoHandle_GuildId(h: *mut Discord_CallInfoHandle) -> u64 {
        (!h.is_null())
            .then(|| unsafe { ref_opaque::<CallInfoData>((*h).opaque) })
            .flatten()
            .map_or(0, |d| d.guild_id)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_CallInfoHandle_GetParticipants(
        h: *mut Discord_CallInfoHandle,
        out: *mut Discord_UInt64Span,
    ) {
        if out.is_null() {
            return;
        }
        let ids = (!h.is_null())
            .then(|| unsafe { ref_opaque::<CallInfoData>((*h).opaque) })
            .flatten()
            .map(|d| d.participants.clone())
            .unwrap_or_default();
        let (ptr, size) = alloc_span_raw(&ids);
        unsafe { *out = Discord_UInt64Span { ptr, size } };
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_CallInfoHandle_GetVoiceStateHandle(
        h: *mut Discord_CallInfoHandle,
        user_id: u64,
        out: *mut Discord_VoiceStateHandle,
    ) -> bool {
        let Some(d) = (!h.is_null())
            .then(|| unsafe { ref_opaque::<CallInfoData>((*h).opaque) })
            .flatten()
        else {
            return false;
        };
        let Some(vs) = d.voice_states.get(&user_id) else {
            return false;
        };
        unsafe { write_handle(out, vs.clone(), |dst, p| dst.opaque = p) };
        true
    }
}

// ============================================================================
// ChannelHandle, GuildMinimal, GuildChannel, LinkedLobby, LinkedChannel
// ============================================================================

impl_lifecycle!(
    Discord_ChannelHandle,
    ChannelData,
    drop = Discord_ChannelHandle_Drop,
    clone = Discord_ChannelHandle_Clone
);

ffi_fn! {
    pub unsafe extern "C" fn Discord_ChannelHandle_Id(h: *mut Discord_ChannelHandle) -> u64 {
        (!h.is_null())
            .then(|| unsafe { ref_opaque::<ChannelData>((*h).opaque) })
            .flatten()
            .map_or(0, |d| d.id)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_ChannelHandle_Name(
        h: *mut Discord_ChannelHandle,
        out: *mut Discord_String,
    ) {
        let text = (!h.is_null())
            .then(|| unsafe { ref_opaque::<ChannelData>((*h).opaque) })
            .flatten()
            .map_or("", |d| d.name.as_str());
        unsafe { write_string_out(out, text) };
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_ChannelHandle_Recipients(
        h: *mut Discord_ChannelHandle,
        out: *mut Discord_UInt64Span,
    ) {
        if out.is_null() {
            return;
        }
        let ids = (!h.is_null())
            .then(|| unsafe { ref_opaque::<ChannelData>((*h).opaque) })
            .flatten()
            .map(|d| d.recipients.clone())
            .unwrap_or_default();
        let (ptr, size) = alloc_span_raw(&ids);
        unsafe { *out = Discord_UInt64Span { ptr, size } };
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_ChannelHandle_Type(h: *mut Discord_ChannelHandle) -> i32 {
        (!h.is_null())
            .then(|| unsafe { ref_opaque::<ChannelData>((*h).opaque) })
            .flatten()
            .map_or(CHANNEL_TYPE_DM, |d| d.r#type)
    }
}

impl_lifecycle!(
    Discord_GuildMinimal,
    GuildMinimalData,
    drop = Discord_GuildMinimal_Drop,
    clone = Discord_GuildMinimal_Clone
);
impl_copy_prop!(
    Discord_GuildMinimal,
    GuildMinimalData,
    id,
    u64,
    set = Discord_GuildMinimal_SetId,
    get = Discord_GuildMinimal_Id,
    default = 0
);
impl_str_prop!(
    Discord_GuildMinimal,
    GuildMinimalData,
    name,
    set = Discord_GuildMinimal_SetName,
    get = Discord_GuildMinimal_Name
);

impl_lifecycle!(
    Discord_LinkedLobby,
    LinkedLobbyData,
    init = Discord_LinkedLobby_Init,
    drop = Discord_LinkedLobby_Drop,
    clone = Discord_LinkedLobby_Clone
);
impl_copy_prop!(
    Discord_LinkedLobby,
    LinkedLobbyData,
    application_id,
    u64,
    set = Discord_LinkedLobby_SetApplicationId,
    get = Discord_LinkedLobby_ApplicationId,
    default = 0
);
impl_copy_prop!(
    Discord_LinkedLobby,
    LinkedLobbyData,
    lobby_id,
    u64,
    set = Discord_LinkedLobby_SetLobbyId,
    get = Discord_LinkedLobby_LobbyId,
    default = 0
);

impl_lifecycle!(
    Discord_LinkedChannel,
    LinkedChannelData,
    drop = Discord_LinkedChannel_Drop,
    clone = Discord_LinkedChannel_Clone
);
impl_copy_prop!(
    Discord_LinkedChannel,
    LinkedChannelData,
    id,
    u64,
    set = Discord_LinkedChannel_SetId,
    get = Discord_LinkedChannel_Id,
    default = 0
);
impl_str_prop!(
    Discord_LinkedChannel,
    LinkedChannelData,
    name,
    set = Discord_LinkedChannel_SetName,
    get = Discord_LinkedChannel_Name
);
impl_copy_prop!(
    Discord_LinkedChannel,
    LinkedChannelData,
    guild_id,
    u64,
    set = Discord_LinkedChannel_SetGuildId,
    get = Discord_LinkedChannel_GuildId,
    default = 0
);

impl_lifecycle!(
    Discord_GuildChannel,
    GuildChannelData,
    drop = Discord_GuildChannel_Drop,
    clone = Discord_GuildChannel_Clone
);
impl_copy_prop!(
    Discord_GuildChannel,
    GuildChannelData,
    id,
    u64,
    set = Discord_GuildChannel_SetId,
    get = Discord_GuildChannel_Id,
    default = 0
);
impl_str_prop!(
    Discord_GuildChannel,
    GuildChannelData,
    name,
    set = Discord_GuildChannel_SetName,
    get = Discord_GuildChannel_Name
);
impl_copy_prop!(
    Discord_GuildChannel,
    GuildChannelData,
    r#type,
    i32,
    set = Discord_GuildChannel_SetType,
    get = Discord_GuildChannel_Type,
    default = 0
);
impl_copy_prop!(
    Discord_GuildChannel,
    GuildChannelData,
    position,
    i32,
    set = Discord_GuildChannel_SetPosition,
    get = Discord_GuildChannel_Position,
    default = 0
);
impl_opt_copy_prop!(
    Discord_GuildChannel,
    GuildChannelData,
    parent_id,
    u64,
    set = Discord_GuildChannel_SetParentId,
    get = Discord_GuildChannel_ParentId
);
impl_copy_prop!(
    Discord_GuildChannel,
    GuildChannelData,
    is_linkable,
    bool,
    set = Discord_GuildChannel_SetIsLinkable,
    get = Discord_GuildChannel_IsLinkable,
    default = false
);
impl_copy_prop!(
    Discord_GuildChannel,
    GuildChannelData,
    is_viewable_and_writeable,
    bool,
    set = Discord_GuildChannel_SetIsViewableAndWriteableByAllMembers,
    get = Discord_GuildChannel_IsViewableAndWriteableByAllMembers,
    default = false
);
impl_opt_handle_prop!(
    Discord_GuildChannel,
    GuildChannelData,
    linked_lobby,
    Discord_LinkedLobby,
    LinkedLobbyData,
    set = Discord_GuildChannel_SetLinkedLobby,
    get = Discord_GuildChannel_LinkedLobby
);

// ============================================================================
// RelationshipHandle, UserApplicationProfileHandle, UserHandle
// ============================================================================

impl_lifecycle!(
    Discord_RelationshipHandle,
    RelationshipData,
    drop = Discord_RelationshipHandle_Drop,
    clone = Discord_RelationshipHandle_Clone
);

ffi_fn! {
    pub unsafe extern "C" fn Discord_RelationshipHandle_DiscordRelationshipType(
        h: *mut Discord_RelationshipHandle,
    ) -> i32 {
        (!h.is_null())
            .then(|| unsafe { ref_opaque::<RelationshipData>((*h).opaque) })
            .flatten()
            .map_or(0, |d| d.discord_type)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_RelationshipHandle_GameRelationshipType(
        h: *mut Discord_RelationshipHandle,
    ) -> i32 {
        (!h.is_null())
            .then(|| unsafe { ref_opaque::<RelationshipData>((*h).opaque) })
            .flatten()
            .map_or(0, |d| d.game_type)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_RelationshipHandle_Id(
        h: *mut Discord_RelationshipHandle,
    ) -> u64 {
        (!h.is_null())
            .then(|| unsafe { ref_opaque::<RelationshipData>((*h).opaque) })
            .flatten()
            .map_or(0, |d| d.id)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_RelationshipHandle_IsSpamRequest(
        h: *mut Discord_RelationshipHandle,
    ) -> bool {
        (!h.is_null())
            .then(|| unsafe { ref_opaque::<RelationshipData>((*h).opaque) })
            .flatten()
            .is_some_and(|d| d.is_spam_request)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_RelationshipHandle_User(
        h: *mut Discord_RelationshipHandle,
        out: *mut Discord_UserHandle,
    ) -> bool {
        let Some(u) = (!h.is_null())
            .then(|| unsafe { ref_opaque::<RelationshipData>((*h).opaque) })
            .flatten()
            .and_then(|d| d.user.as_deref())
        else {
            return false;
        };
        unsafe { write_handle(out, u.clone(), |dst, p| dst.opaque = p) };
        true
    }
}

impl_lifecycle!(
    Discord_UserApplicationProfileHandle,
    UserAppProfileData,
    drop = Discord_UserApplicationProfileHandle_Drop,
    clone = Discord_UserApplicationProfileHandle_Clone
);

ffi_fn! {
    pub unsafe extern "C" fn Discord_UserApplicationProfileHandle_AvatarHash(
        h: *mut Discord_UserApplicationProfileHandle,
        out: *mut Discord_String,
    ) {
        let s = (!h.is_null())
            .then(|| unsafe { ref_opaque::<UserAppProfileData>((*h).opaque) })
            .flatten()
            .map_or("", |d| d.avatar_hash.as_str());
        unsafe { write_string_out(out, s) };
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_UserApplicationProfileHandle_Metadata(
        h: *mut Discord_UserApplicationProfileHandle,
        out: *mut Discord_String,
    ) {
        let s = (!h.is_null())
            .then(|| unsafe { ref_opaque::<UserAppProfileData>((*h).opaque) })
            .flatten()
            .map_or("", |d| d.metadata.as_str());
        unsafe { write_string_out(out, s) };
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_UserApplicationProfileHandle_ProviderId(
        h: *mut Discord_UserApplicationProfileHandle,
        out: *mut Discord_String,
    ) -> bool {
        let s = (!h.is_null())
            .then(|| unsafe { ref_opaque::<UserAppProfileData>((*h).opaque) })
            .flatten()
            .and_then(|d| d.provider_id.as_deref());
        unsafe { write_opt_string_out(out, s) }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_UserApplicationProfileHandle_ProviderIssuedUserId(
        h: *mut Discord_UserApplicationProfileHandle,
        out: *mut Discord_String,
    ) {
        let s = (!h.is_null())
            .then(|| unsafe { ref_opaque::<UserAppProfileData>((*h).opaque) })
            .flatten()
            .map_or("", |d| d.provider_issued_user_id.as_str());
        unsafe { write_string_out(out, s) };
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_UserApplicationProfileHandle_ProviderType(
        h: *mut Discord_UserApplicationProfileHandle,
    ) -> i32 {
        (!h.is_null())
            .then(|| unsafe { ref_opaque::<UserAppProfileData>((*h).opaque) })
            .flatten()
            .map_or(0, |d| d.provider_type)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_UserApplicationProfileHandle_Username(
        h: *mut Discord_UserApplicationProfileHandle,
        out: *mut Discord_String,
    ) {
        let s = (!h.is_null())
            .then(|| unsafe { ref_opaque::<UserAppProfileData>((*h).opaque) })
            .flatten()
            .map_or("", |d| d.username.as_str());
        unsafe { write_string_out(out, s) };
    }
}

impl_lifecycle!(
    Discord_UserHandle,
    UserData,
    drop = Discord_UserHandle_Drop,
    clone = Discord_UserHandle_Clone
);

ffi_fn! {
    pub unsafe extern "C" fn Discord_UserHandle_Avatar(
        h: *mut Discord_UserHandle,
        out: *mut Discord_String,
    ) -> bool {
        let s = (!h.is_null())
            .then(|| unsafe { ref_opaque::<UserData>((*h).opaque) })
            .flatten()
            .and_then(|d| d.avatar.as_deref());
        unsafe { write_opt_string_out(out, s) }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_UserHandle_AvatarUrl(
        _h: *mut Discord_UserHandle,
        _animated_type: i32,
        _static_type: i32,
        out: *mut Discord_String,
    ) {
        unsafe { write_string_out(out, "") };
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_UserHandle_DisplayName(
        h: *mut Discord_UserHandle,
        out: *mut Discord_String,
    ) {
        let s = (!h.is_null())
            .then(|| unsafe { ref_opaque::<UserData>((*h).opaque) })
            .flatten()
            .map_or("Player", |d| d.display_name.as_str());
        unsafe { write_string_out(out, s) };
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_UserHandle_GameActivity(
        h: *mut Discord_UserHandle,
        out: *mut Discord_Activity,
    ) -> bool {
        let Some(act) = (!h.is_null())
            .then(|| unsafe { ref_opaque::<UserData>((*h).opaque) })
            .flatten()
            .and_then(|d| d.activity.as_ref())
        else {
            return false;
        };
        unsafe { write_handle(out, act.clone(), |dst, p| dst.opaque = p) };
        true
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_UserHandle_GlobalName(
        h: *mut Discord_UserHandle,
        out: *mut Discord_String,
    ) -> bool {
        let s = (!h.is_null())
            .then(|| unsafe { ref_opaque::<UserData>((*h).opaque) })
            .flatten()
            .and_then(|d| d.global_name.as_deref());
        unsafe { write_opt_string_out(out, s) }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_UserHandle_Id(h: *mut Discord_UserHandle) -> u64 {
        (!h.is_null())
            .then(|| unsafe { ref_opaque::<UserData>((*h).opaque) })
            .flatten()
            .map_or(0, |d| d.id)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_UserHandle_IsProvisional(h: *mut Discord_UserHandle) -> bool {
        (!h.is_null())
            .then(|| unsafe { ref_opaque::<UserData>((*h).opaque) })
            .flatten()
            .is_some_and(|d| d.is_provisional)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_UserHandle_Relationship(
        h: *mut Discord_UserHandle,
        out: *mut Discord_RelationshipHandle,
    ) {
        let rel = (!h.is_null())
            .then(|| unsafe { ref_opaque::<UserData>((*h).opaque) })
            .flatten()
            .map(UserData::relationship)
            .unwrap_or_default();
        unsafe { write_handle(out, rel, |dst, p| dst.opaque = p) };
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_UserHandle_Status(h: *mut Discord_UserHandle) -> i32 {
        (!h.is_null())
            .then(|| unsafe { ref_opaque::<UserData>((*h).opaque) })
            .flatten()
            .map_or(super::abi::STATUS_UNKNOWN, |d| d.status)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_UserHandle_UserApplicationProfiles(
        _h: *mut Discord_UserHandle,
        out: *mut Discord_UserApplicationProfileHandleSpan,
    ) {
        if !out.is_null() {
            unsafe { *out = Discord_UserApplicationProfileHandleSpan::default() };
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_UserHandle_Username(
        h: *mut Discord_UserHandle,
        out: *mut Discord_String,
    ) {
        let s = (!h.is_null())
            .then(|| unsafe { ref_opaque::<UserData>((*h).opaque) })
            .flatten()
            .map_or("Player", |d| d.username.as_str());
        unsafe { write_string_out(out, s) };
    }
}

// ============================================================================
// LobbyMemberHandle & LobbyHandle
// ============================================================================

impl_lifecycle!(
    Discord_LobbyMemberHandle,
    LobbyMemberData,
    drop = Discord_LobbyMemberHandle_Drop,
    clone = Discord_LobbyMemberHandle_Clone
);

ffi_fn! {
    pub unsafe extern "C" fn Discord_LobbyMemberHandle_CanLinkLobby(
        h: *mut Discord_LobbyMemberHandle,
    ) -> bool {
        (!h.is_null())
            .then(|| unsafe { ref_opaque::<LobbyMemberData>((*h).opaque) })
            .flatten()
            .is_some_and(|d| d.can_link_lobby)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_LobbyMemberHandle_Connected(
        h: *mut Discord_LobbyMemberHandle,
    ) -> bool {
        (!h.is_null())
            .then(|| unsafe { ref_opaque::<LobbyMemberData>((*h).opaque) })
            .flatten()
            .is_some_and(|d| d.connected)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_LobbyMemberHandle_Id(
        h: *mut Discord_LobbyMemberHandle,
    ) -> u64 {
        (!h.is_null())
            .then(|| unsafe { ref_opaque::<LobbyMemberData>((*h).opaque) })
            .flatten()
            .map_or(0, |d| d.id)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_LobbyMemberHandle_Metadata(
        h: *mut Discord_LobbyMemberHandle,
        out: *mut Discord_Properties,
    ) {
        let empty = std::collections::BTreeMap::new();
        let map = (!h.is_null())
            .then(|| unsafe { ref_opaque::<LobbyMemberData>((*h).opaque) })
            .flatten()
            .map_or(&empty, |d| &d.metadata);
        unsafe { write_properties_out(out, map) };
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_LobbyMemberHandle_User(
        h: *mut Discord_LobbyMemberHandle,
        out: *mut Discord_UserHandle,
    ) -> bool {
        let Some(u) = (!h.is_null())
            .then(|| unsafe { ref_opaque::<LobbyMemberData>((*h).opaque) })
            .flatten()
            .and_then(|d| d.user.as_ref())
        else {
            return false;
        };
        unsafe { write_handle(out, u.clone(), |dst, p| dst.opaque = p) };
        true
    }
}

impl_lifecycle!(
    Discord_LobbyHandle,
    SocialLobbyData,
    drop = Discord_LobbyHandle_Drop,
    clone = Discord_LobbyHandle_Clone
);

ffi_fn! {
    pub unsafe extern "C" fn Discord_LobbyHandle_GetCallInfoHandle(
        h: *mut Discord_LobbyHandle,
        out: *mut Discord_CallInfoHandle,
    ) -> bool {
        let Some(d) = (!h.is_null())
            .then(|| unsafe { ref_opaque::<SocialLobbyData>((*h).opaque) })
            .flatten()
        else {
            return false;
        };
        let Some(state) = super::state::active_social() else {
            return false;
        };
        let st = super::state::lock_social(&state, "discord.social.callinfo");
        let Some(call) = st.calls.get(&d.id) else {
            return false;
        };
        let info = call.lock().to_info();
        unsafe { write_handle(out, info, |dst, p| dst.opaque = p) };
        true
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_LobbyHandle_GetLobbyMemberHandle(
        h: *mut Discord_LobbyHandle,
        member_id: u64,
        out: *mut Discord_LobbyMemberHandle,
    ) -> bool {
        let Some(m) = (!h.is_null())
            .then(|| unsafe { ref_opaque::<SocialLobbyData>((*h).opaque) })
            .flatten()
            .and_then(|d| d.members.iter().find(|m| m.id == member_id))
        else {
            return false;
        };
        unsafe { write_handle(out, m.clone(), |dst, p| dst.opaque = p) };
        true
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_LobbyHandle_Id(h: *mut Discord_LobbyHandle) -> u64 {
        (!h.is_null())
            .then(|| unsafe { ref_opaque::<SocialLobbyData>((*h).opaque) })
            .flatten()
            .map_or(0, |d| d.id)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_LobbyHandle_LinkedChannel(
        _h: *mut Discord_LobbyHandle,
        _out: *mut Discord_LinkedChannel,
    ) -> bool {
        false
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_LobbyHandle_LobbyMemberIds(
        h: *mut Discord_LobbyHandle,
        out: *mut Discord_UInt64Span,
    ) {
        if out.is_null() {
            return;
        }
        let ids: Vec<u64> = (!h.is_null())
            .then(|| unsafe { ref_opaque::<SocialLobbyData>((*h).opaque) })
            .flatten()
            .map(|d| d.members.iter().map(|m| m.id).collect())
            .unwrap_or_default();
        let (ptr, size) = alloc_span_raw(&ids);
        unsafe { *out = Discord_UInt64Span { ptr, size } };
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_LobbyHandle_LobbyMembers(
        h: *mut Discord_LobbyHandle,
        out: *mut Discord_LobbyMemberHandleSpan,
    ) {
        if out.is_null() {
            return;
        }
        let handles: Vec<Discord_LobbyMemberHandle> = (!h.is_null())
            .then(|| unsafe { ref_opaque::<SocialLobbyData>((*h).opaque) })
            .flatten()
            .map(|d| {
                d.members
                    .iter()
                    .map(|m| Discord_LobbyMemberHandle {
                        opaque: box_opaque(m.clone()),
                    })
                    .collect()
            })
            .unwrap_or_default();
        let (ptr, size) = alloc_span_raw(&handles);
        unsafe { *out = Discord_LobbyMemberHandleSpan { ptr, size } };
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_LobbyHandle_Metadata(
        h: *mut Discord_LobbyHandle,
        out: *mut Discord_Properties,
    ) {
        let empty = std::collections::BTreeMap::new();
        let map = (!h.is_null())
            .then(|| unsafe { ref_opaque::<SocialLobbyData>((*h).opaque) })
            .flatten()
            .map_or(&empty, |d| &d.metadata);
        unsafe { write_properties_out(out, map) };
    }
}

// ============================================================================
// AdditionalContent, MessageHandle, UserMessageSummary
// ============================================================================

impl_lifecycle!(
    Discord_AdditionalContent,
    AdditionalContentData,
    init = Discord_AdditionalContent_Init,
    drop = Discord_AdditionalContent_Drop,
    clone = Discord_AdditionalContent_Clone
);
impl_copy_prop!(
    Discord_AdditionalContent,
    AdditionalContentData,
    r#type,
    i32,
    set = Discord_AdditionalContent_SetType,
    get = Discord_AdditionalContent_Type,
    default = 0
);
impl_opt_str_prop!(
    Discord_AdditionalContent,
    AdditionalContentData,
    title,
    set = Discord_AdditionalContent_SetTitle,
    get = Discord_AdditionalContent_Title
);
impl_copy_prop!(
    Discord_AdditionalContent,
    AdditionalContentData,
    count,
    u8,
    set = Discord_AdditionalContent_SetCount,
    get = Discord_AdditionalContent_Count,
    default = 0
);

ffi_fn! {
    pub unsafe extern "C" fn Discord_AdditionalContent_Equals(
        h: *mut Discord_AdditionalContent,
        rhs: *const Discord_AdditionalContent,
    ) -> bool {
        if h.is_null() || rhs.is_null() {
            return false;
        }
        let a = unsafe { ref_opaque::<AdditionalContentData>((*h).opaque) };
        let b = unsafe { ref_opaque::<AdditionalContentData>((*rhs).opaque) };
        a == b
    }
}

impl_lifecycle!(
    Discord_MessageHandle,
    MessageData,
    drop = Discord_MessageHandle_Drop,
    clone = Discord_MessageHandle_Clone
);

ffi_fn! {
    pub unsafe extern "C" fn Discord_MessageHandle_AdditionalContent(
        _h: *mut Discord_MessageHandle,
        _out: *mut Discord_AdditionalContent,
    ) -> bool {
        false
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_MessageHandle_AdditionalName(
        _h: *mut Discord_MessageHandle,
        _out: *mut Discord_String,
    ) -> bool {
        false
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_MessageHandle_ApplicationId(
        h: *mut Discord_MessageHandle,
        out: *mut u64,
    ) -> bool {
        let Some(id) = (!h.is_null())
            .then(|| unsafe { ref_opaque::<MessageData>((*h).opaque) })
            .flatten()
            .and_then(|d| d.application_id)
        else {
            return false;
        };
        if !out.is_null() {
            unsafe { *out = id };
        }
        true
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_MessageHandle_Author(
        h: *mut Discord_MessageHandle,
        out: *mut Discord_UserHandle,
    ) -> bool {
        let Some(u) = (!h.is_null())
            .then(|| unsafe { ref_opaque::<MessageData>((*h).opaque) })
            .flatten()
            .and_then(|d| d.author.as_ref())
        else {
            return false;
        };
        unsafe { write_handle(out, u.clone(), |dst, p| dst.opaque = p) };
        true
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_MessageHandle_AuthorId(h: *mut Discord_MessageHandle) -> u64 {
        (!h.is_null())
            .then(|| unsafe { ref_opaque::<MessageData>((*h).opaque) })
            .flatten()
            .map_or(0, |d| d.author_id)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_MessageHandle_Channel(
        h: *mut Discord_MessageHandle,
        out: *mut Discord_ChannelHandle,
    ) -> bool {
        let Some(d) = (!h.is_null())
            .then(|| unsafe { ref_opaque::<MessageData>((*h).opaque) })
            .flatten()
        else {
            return false;
        };
        let ch = ChannelData {
            id: d.channel_id,
            name: String::new(),
            recipients: if d.lobby_id.is_some() {
                Vec::new()
            } else {
                vec![d.author_id, d.recipient_id]
            },
            r#type: if d.lobby_id.is_some() {
                CHANNEL_TYPE_LOBBY
            } else {
                CHANNEL_TYPE_DM
            },
        };
        unsafe { write_handle(out, ch, |dst, p| dst.opaque = p) };
        true
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_MessageHandle_ChannelId(h: *mut Discord_MessageHandle) -> u64 {
        (!h.is_null())
            .then(|| unsafe { ref_opaque::<MessageData>((*h).opaque) })
            .flatten()
            .map_or(0, |d| d.channel_id)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_MessageHandle_Content(
        h: *mut Discord_MessageHandle,
        out: *mut Discord_String,
    ) {
        let s = (!h.is_null())
            .then(|| unsafe { ref_opaque::<MessageData>((*h).opaque) })
            .flatten()
            .map_or("", |d| d.content.as_str());
        unsafe { write_string_out(out, s) };
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_MessageHandle_DisclosureType(
        _h: *mut Discord_MessageHandle,
        _out: *mut i32,
    ) -> bool {
        false
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_MessageHandle_EditedTimestamp(
        h: *mut Discord_MessageHandle,
    ) -> u64 {
        (!h.is_null())
            .then(|| unsafe { ref_opaque::<MessageData>((*h).opaque) })
            .flatten()
            .map_or(0, |d| d.edited_timestamp)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_MessageHandle_Id(h: *mut Discord_MessageHandle) -> u64 {
        (!h.is_null())
            .then(|| unsafe { ref_opaque::<MessageData>((*h).opaque) })
            .flatten()
            .map_or(0, |d| d.id)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_MessageHandle_Lobby(
        h: *mut Discord_MessageHandle,
        out: *mut Discord_LobbyHandle,
    ) -> bool {
        let Some(l) = (!h.is_null())
            .then(|| unsafe { ref_opaque::<MessageData>((*h).opaque) })
            .flatten()
            .and_then(|d| d.lobby.as_ref())
        else {
            return false;
        };
        unsafe { write_handle(out, l.clone(), |dst, p| dst.opaque = p) };
        true
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_MessageHandle_Metadata(
        h: *mut Discord_MessageHandle,
        out: *mut Discord_Properties,
    ) {
        let empty = std::collections::BTreeMap::new();
        let map = (!h.is_null())
            .then(|| unsafe { ref_opaque::<MessageData>((*h).opaque) })
            .flatten()
            .map_or(&empty, |d| &d.metadata);
        unsafe { write_properties_out(out, map) };
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_MessageHandle_ModerationMetadata(
        _h: *mut Discord_MessageHandle,
        out: *mut Discord_Properties,
    ) {
        if !out.is_null() {
            unsafe { *out = Discord_Properties::default() };
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_MessageHandle_RawContent(
        h: *mut Discord_MessageHandle,
        out: *mut Discord_String,
    ) {
        let s = (!h.is_null())
            .then(|| unsafe { ref_opaque::<MessageData>((*h).opaque) })
            .flatten()
            .map_or("", |d| d.content.as_str());
        unsafe { write_string_out(out, s) };
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_MessageHandle_Recipient(
        h: *mut Discord_MessageHandle,
        out: *mut Discord_UserHandle,
    ) -> bool {
        let Some(u) = (!h.is_null())
            .then(|| unsafe { ref_opaque::<MessageData>((*h).opaque) })
            .flatten()
            .and_then(|d| d.recipient.as_ref())
        else {
            return false;
        };
        unsafe { write_handle(out, u.clone(), |dst, p| dst.opaque = p) };
        true
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_MessageHandle_RecipientId(
        h: *mut Discord_MessageHandle,
    ) -> u64 {
        (!h.is_null())
            .then(|| unsafe { ref_opaque::<MessageData>((*h).opaque) })
            .flatten()
            .map_or(0, |d| d.recipient_id)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_MessageHandle_SentFromGame(
        h: *mut Discord_MessageHandle,
    ) -> bool {
        (!h.is_null())
            .then(|| unsafe { ref_opaque::<MessageData>((*h).opaque) })
            .flatten()
            .is_some_and(|d| d.sent_from_game)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_MessageHandle_SentTimestamp(
        h: *mut Discord_MessageHandle,
    ) -> u64 {
        (!h.is_null())
            .then(|| unsafe { ref_opaque::<MessageData>((*h).opaque) })
            .flatten()
            .map_or(0, |d| d.sent_timestamp)
    }
}

impl_lifecycle!(
    Discord_UserMessageSummary,
    UserMessageSummaryData,
    drop = Discord_UserMessageSummary_Drop,
    clone = Discord_UserMessageSummary_Clone
);

ffi_fn! {
    pub unsafe extern "C" fn Discord_UserMessageSummary_LastMessageId(
        h: *mut Discord_UserMessageSummary,
    ) -> u64 {
        (!h.is_null())
            .then(|| unsafe { ref_opaque::<UserMessageSummaryData>((*h).opaque) })
            .flatten()
            .map_or(0, |d| d.last_message_id)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_UserMessageSummary_UserId(
        h: *mut Discord_UserMessageSummary,
    ) -> u64 {
        (!h.is_null())
            .then(|| unsafe { ref_opaque::<UserMessageSummaryData>((*h).opaque) })
            .flatten()
            .map_or(0, |d| d.user_id)
    }
}

// ============================================================================
// DiscordClientGuildVoiceMember & DiscordClientGuildVoiceSnapshot
// ============================================================================

impl_lifecycle!(
    Discord_DiscordClientGuildVoiceMember,
    GuildVoiceMemberData,
    init = Discord_DiscordClientGuildVoiceMember_Init,
    drop = Discord_DiscordClientGuildVoiceMember_Drop,
    clone = Discord_DiscordClientGuildVoiceMember_Clone
);
impl_copy_prop!(
    Discord_DiscordClientGuildVoiceMember,
    GuildVoiceMemberData,
    user_id,
    u64,
    set = Discord_DiscordClientGuildVoiceMember_SetUserId,
    get = Discord_DiscordClientGuildVoiceMember_UserId,
    default = 0
);
impl_str_prop!(
    Discord_DiscordClientGuildVoiceMember,
    GuildVoiceMemberData,
    display_name,
    set = Discord_DiscordClientGuildVoiceMember_SetDisplayName,
    get = Discord_DiscordClientGuildVoiceMember_DisplayName
);
impl_str_prop!(
    Discord_DiscordClientGuildVoiceMember,
    GuildVoiceMemberData,
    username,
    set = Discord_DiscordClientGuildVoiceMember_SetUsername,
    get = Discord_DiscordClientGuildVoiceMember_Username
);
impl_opt_str_prop!(
    Discord_DiscordClientGuildVoiceMember,
    GuildVoiceMemberData,
    avatar_hash,
    set = Discord_DiscordClientGuildVoiceMember_SetAvatarHash,
    get = Discord_DiscordClientGuildVoiceMember_AvatarHash
);
impl_copy_prop!(
    Discord_DiscordClientGuildVoiceMember,
    GuildVoiceMemberData,
    mute,
    bool,
    set = Discord_DiscordClientGuildVoiceMember_SetMute,
    get = Discord_DiscordClientGuildVoiceMember_Mute,
    default = false
);
impl_copy_prop!(
    Discord_DiscordClientGuildVoiceMember,
    GuildVoiceMemberData,
    deaf,
    bool,
    set = Discord_DiscordClientGuildVoiceMember_SetDeaf,
    get = Discord_DiscordClientGuildVoiceMember_Deaf,
    default = false
);
impl_copy_prop!(
    Discord_DiscordClientGuildVoiceMember,
    GuildVoiceMemberData,
    self_mute,
    bool,
    set = Discord_DiscordClientGuildVoiceMember_SetSelfMute,
    get = Discord_DiscordClientGuildVoiceMember_SelfMute,
    default = false
);
impl_copy_prop!(
    Discord_DiscordClientGuildVoiceMember,
    GuildVoiceMemberData,
    self_deaf,
    bool,
    set = Discord_DiscordClientGuildVoiceMember_SetSelfDeaf,
    get = Discord_DiscordClientGuildVoiceMember_SelfDeaf,
    default = false
);
impl_copy_prop!(
    Discord_DiscordClientGuildVoiceMember,
    GuildVoiceMemberData,
    speaking,
    i32,
    set = Discord_DiscordClientGuildVoiceMember_SetSpeaking,
    get = Discord_DiscordClientGuildVoiceMember_Speaking,
    default = 0
);

impl_lifecycle!(
    Discord_DiscordClientGuildVoiceSnapshot,
    GuildVoiceSnapshotData,
    drop = Discord_DiscordClientGuildVoiceSnapshot_Drop,
    clone = Discord_DiscordClientGuildVoiceSnapshot_Clone
);
impl_copy_prop!(
    Discord_DiscordClientGuildVoiceSnapshot,
    GuildVoiceSnapshotData,
    selected,
    bool,
    set = Discord_DiscordClientGuildVoiceSnapshot_SetSelected,
    get = Discord_DiscordClientGuildVoiceSnapshot_Selected,
    default = false
);
impl_copy_prop!(
    Discord_DiscordClientGuildVoiceSnapshot,
    GuildVoiceSnapshotData,
    speaking_available,
    bool,
    set = Discord_DiscordClientGuildVoiceSnapshot_SetSpeakingAvailable,
    get = Discord_DiscordClientGuildVoiceSnapshot_SpeakingAvailable,
    default = false
);

ffi_fn! {
    pub unsafe extern "C" fn Discord_DiscordClientGuildVoiceSnapshot_Members(
        h: *mut Discord_DiscordClientGuildVoiceSnapshot,
        out: *mut Discord_DiscordClientGuildVoiceMemberSpan,
    ) {
        if out.is_null() {
            return;
        }
        let handles: Vec<Discord_DiscordClientGuildVoiceMember> = (!h.is_null())
            .then(|| unsafe { ref_opaque::<GuildVoiceSnapshotData>((*h).opaque) })
            .flatten()
            .map(|d| {
                d.members
                    .iter()
                    .map(|m| Discord_DiscordClientGuildVoiceMember {
                        opaque: box_opaque(m.clone()),
                    })
                    .collect()
            })
            .unwrap_or_default();
        let (ptr, size) = alloc_span_raw(&handles);
        unsafe { *out = Discord_DiscordClientGuildVoiceMemberSpan { ptr, size } };
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_DiscordClientGuildVoiceSnapshot_SetChannel(
        h: *mut Discord_DiscordClientGuildVoiceSnapshot,
        val: *mut Discord_GuildChannel,
    ) {
        if !h.is_null()
            && !val.is_null()
            && let Some(d) = unsafe { mut_opaque::<GuildVoiceSnapshotData>((*h).opaque) }
            && let Some(c) = unsafe { ref_opaque::<GuildChannelData>((*val).opaque) }
        {
            d.channel = c.clone();
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_DiscordClientGuildVoiceSnapshot_Channel(
        h: *mut Discord_DiscordClientGuildVoiceSnapshot,
        out: *mut Discord_GuildChannel,
    ) {
        let ch = (!h.is_null())
            .then(|| unsafe { ref_opaque::<GuildVoiceSnapshotData>((*h).opaque) })
            .flatten()
            .map(|d| d.channel.clone())
            .unwrap_or_default();
        unsafe { write_handle(out, ch, |dst, p| dst.opaque = p) };
    }
}
