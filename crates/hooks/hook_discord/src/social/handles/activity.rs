//! Activity and ClientResult handle FFI implementations.

#![expect(non_snake_case, reason = "vendor C ABI PascalCase naming")]

use crate::sys::ffi::ffi_fn;

use super::super::abi::{
    Discord_Activity, Discord_ActivityAssets, Discord_ActivityButton, Discord_ActivityButtonSpan,
    Discord_ActivityInvite, Discord_ActivityParty, Discord_ActivitySecrets,
    Discord_ActivityTimestamps, Discord_ClientResult, Discord_String, alloc_span_raw,
    write_string_out,
};
use super::super::state::{
    ActivityAssetsData, ActivityButtonData, ActivityData, ActivityInviteData, ActivityPartyData,
    ActivitySecretsData, ActivityTimestampsData, ClientResultData,
};
use super::{box_opaque, drop_opaque, mut_opaque, ref_opaque};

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

const MAX_ACTIVITY_BUTTONS: usize = 32;

ffi_fn! {
    pub unsafe extern "C" fn Discord_Activity_AddButton(
        h: *mut Discord_Activity,
        button: *const Discord_ActivityButton,
    ) {
        if !h.is_null() && !button.is_null() {
            // SAFETY: Caller guarantees non-null `h` points to a valid `Discord_Activity` handle.
            let Some(d) = (unsafe { mut_opaque::<ActivityData>((*h).opaque) }) else {
                return;
            };
            // SAFETY: Caller guarantees non-null `button` points to a valid `Discord_ActivityButton` handle.
            if let Some(b) = unsafe { ref_opaque::<ActivityButtonData>((*button).opaque) }
                && d.buttons.len() < MAX_ACTIVITY_BUTTONS
            {
                d.buttons.push(b.clone());
            }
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
        // SAFETY: Caller guarantees non-null `h` points to a valid `Discord_Activity` handle.
        let a = unsafe { ref_opaque::<ActivityData>((*h).opaque) };
        // SAFETY: Caller guarantees non-null `other` points to a valid `Discord_Activity` handle.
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
        let d = if h.is_null() {
            None
        } else {
            // SAFETY: Caller guarantees non-null `h` points to a valid `Discord_Activity` handle.
            unsafe { ref_opaque::<ActivityData>((*h).opaque) }
        };
        let Some(d) = d else {
            // SAFETY: Caller guarantees non-null `out` is valid for writes.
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
        if ptr.is_null() && !handles.is_empty() {
            for mut item in handles {
                // SAFETY: `item.opaque` was freshly allocated by `box_opaque` and not handed to caller.
                unsafe { drop_opaque::<ActivityButtonData>(&mut item.opaque) };
            }
            // SAFETY: Caller guarantees non-null `out` is valid for writes.
            unsafe { *out = Discord_ActivityButtonSpan::default() };
            return;
        }
        // SAFETY: Caller guarantees non-null `out` is valid for writes.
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
        let text: std::borrow::Cow<'_, str> = if !h.is_null() {
            // SAFETY: Caller guarantees non-null `h` points to a valid `Discord_ClientResult` handle.
            if let Some(d) = unsafe { ref_opaque::<ClientResultData>((*h).opaque) } {
                if d.successful {
                    std::borrow::Cow::Borrowed("Ok")
                } else if !d.error.is_empty() {
                    std::borrow::Cow::Borrowed(d.error.as_str())
                } else {
                    std::borrow::Cow::Owned(format!("Error({})", d.error_type))
                }
            } else {
                std::borrow::Cow::Borrowed("")
            }
        } else {
            std::borrow::Cow::Borrowed("")
        };
        // SAFETY: Caller guarantees non-null `out` is a writable `Discord_String` slot.
        unsafe { write_string_out(out, &text) };
    }
}
