//! Channel, Guild, Relationship, UserApplicationProfile, and User handle FFI implementations.

#![expect(non_snake_case, reason = "vendor C ABI PascalCase naming")]

use crate::sys::ffi::ffi_fn;

use super::super::abi::{
    CHANNEL_TYPE_DM, Discord_Activity, Discord_ChannelHandle, Discord_GuildChannel,
    Discord_GuildMinimal, Discord_LinkedChannel, Discord_LinkedLobby, Discord_RelationshipHandle,
    Discord_String, Discord_UInt64Span, Discord_UserApplicationProfileHandle,
    Discord_UserApplicationProfileHandleSpan, Discord_UserHandle, STATUS_UNKNOWN, alloc_span_raw,
    write_opt_string_out, write_string_out,
};
use super::super::state::{
    ChannelData, GuildChannelData, GuildMinimalData, LinkedChannelData, LinkedLobbyData,
    RelationshipData, UserAppProfileData, UserData,
};
use super::{ref_opaque, write_handle};

// ============================================================================
// ChannelHandle, GuildMinimal, GuildChannel, LinkedLobby, LinkedChannel
// ============================================================================

impl_lifecycle!(
    Discord_ChannelHandle,
    ChannelData,
    drop = Discord_ChannelHandle_Drop,
    clone = Discord_ChannelHandle_Clone
);

fn channel_ref<'a>(h: *mut Discord_ChannelHandle) -> Option<&'a ChannelData> {
    if h.is_null() {
        None
    } else {
        // SAFETY: Internal helper called with SDK-owned `Discord_ChannelHandle` pointers validated non-null.
        unsafe { ref_opaque::<ChannelData>((*h).opaque) }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_ChannelHandle_Id(h: *mut Discord_ChannelHandle) -> u64 {
        channel_ref(h).map_or(0, |d| d.id)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_ChannelHandle_Name(
        h: *mut Discord_ChannelHandle,
        out: *mut Discord_String,
    ) {
        let text = channel_ref(h).map_or("", |d| d.name.as_str());
        // SAFETY: Caller guarantees non-null `out` is a writable `Discord_String` slot.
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
        let ids = channel_ref(h)
            .map(|d| d.recipients.clone())
            .unwrap_or_default();
        let (ptr, size) = alloc_span_raw(&ids);
        // SAFETY: Caller guarantees non-null `out` is valid for writes.
        unsafe { *out = Discord_UInt64Span { ptr, size } };
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_ChannelHandle_Type(h: *mut Discord_ChannelHandle) -> i32 {
        channel_ref(h).map_or(CHANNEL_TYPE_DM, |d| d.r#type)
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

fn relationship_ref<'a>(h: *mut Discord_RelationshipHandle) -> Option<&'a RelationshipData> {
    if h.is_null() {
        None
    } else {
        // SAFETY: Internal helper called with SDK-owned `Discord_RelationshipHandle` pointers validated non-null.
        unsafe { ref_opaque::<RelationshipData>((*h).opaque) }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_RelationshipHandle_DiscordRelationshipType(
        h: *mut Discord_RelationshipHandle,
    ) -> i32 {
        relationship_ref(h).map_or(0, |d| d.discord_type)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_RelationshipHandle_GameRelationshipType(
        h: *mut Discord_RelationshipHandle,
    ) -> i32 {
        relationship_ref(h).map_or(0, |d| d.game_type)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_RelationshipHandle_Id(
        h: *mut Discord_RelationshipHandle,
    ) -> u64 {
        relationship_ref(h).map_or(0, |d| d.id)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_RelationshipHandle_IsSpamRequest(
        h: *mut Discord_RelationshipHandle,
    ) -> bool {
        relationship_ref(h).is_some_and(|d| d.is_spam_request)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_RelationshipHandle_User(
        h: *mut Discord_RelationshipHandle,
        out: *mut Discord_UserHandle,
    ) -> bool {
        let Some(u) = relationship_ref(h).and_then(|d| d.user.as_deref()) else {
            return false;
        };
        // SAFETY: Caller guarantees non-null `out` is a writable `Discord_UserHandle` slot.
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

fn user_app_profile_ref<'a>(
    h: *mut Discord_UserApplicationProfileHandle,
) -> Option<&'a UserAppProfileData> {
    if h.is_null() {
        None
    } else {
        // SAFETY: Internal helper called with SDK-owned `Discord_UserApplicationProfileHandle` pointers validated non-null.
        unsafe { ref_opaque::<UserAppProfileData>((*h).opaque) }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_UserApplicationProfileHandle_AvatarHash(
        h: *mut Discord_UserApplicationProfileHandle,
        out: *mut Discord_String,
    ) {
        let s = user_app_profile_ref(h).map_or("", |d| d.avatar_hash.as_str());
        // SAFETY: Caller guarantees non-null `out` is a writable `Discord_String` slot.
        unsafe { write_string_out(out, s) };
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_UserApplicationProfileHandle_Metadata(
        h: *mut Discord_UserApplicationProfileHandle,
        out: *mut Discord_String,
    ) {
        let s = user_app_profile_ref(h).map_or("", |d| d.metadata.as_str());
        // SAFETY: Caller guarantees non-null `out` is a writable `Discord_String` slot.
        unsafe { write_string_out(out, s) };
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_UserApplicationProfileHandle_ProviderId(
        h: *mut Discord_UserApplicationProfileHandle,
        out: *mut Discord_String,
    ) -> bool {
        let s = user_app_profile_ref(h).and_then(|d| d.provider_id.as_deref());
        // SAFETY: Caller guarantees non-null `out` is a writable `Discord_String` slot.
        unsafe { write_opt_string_out(out, s) }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_UserApplicationProfileHandle_ProviderIssuedUserId(
        h: *mut Discord_UserApplicationProfileHandle,
        out: *mut Discord_String,
    ) {
        let s = user_app_profile_ref(h).map_or("", |d| d.provider_issued_user_id.as_str());
        // SAFETY: Caller guarantees non-null `out` is a writable `Discord_String` slot.
        unsafe { write_string_out(out, s) };
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_UserApplicationProfileHandle_ProviderType(
        h: *mut Discord_UserApplicationProfileHandle,
    ) -> i32 {
        user_app_profile_ref(h).map_or(0, |d| d.provider_type)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_UserApplicationProfileHandle_Username(
        h: *mut Discord_UserApplicationProfileHandle,
        out: *mut Discord_String,
    ) {
        let s = user_app_profile_ref(h).map_or("", |d| d.username.as_str());
        // SAFETY: Caller guarantees non-null `out` is a writable `Discord_String` slot.
        unsafe { write_string_out(out, s) };
    }
}

impl_lifecycle!(
    Discord_UserHandle,
    UserData,
    drop = Discord_UserHandle_Drop,
    clone = Discord_UserHandle_Clone
);

fn user_ref<'a>(h: *mut Discord_UserHandle) -> Option<&'a UserData> {
    if h.is_null() {
        None
    } else {
        // SAFETY: Internal helper called with SDK-owned `Discord_UserHandle` pointers validated non-null.
        unsafe { ref_opaque::<UserData>((*h).opaque) }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_UserHandle_Avatar(
        h: *mut Discord_UserHandle,
        out: *mut Discord_String,
    ) -> bool {
        let s = user_ref(h).and_then(|d| d.avatar.as_deref());
        // SAFETY: Caller guarantees non-null `out` is a writable `Discord_String` slot.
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
        // SAFETY: Caller guarantees non-null `out` is a writable `Discord_String` slot.
        unsafe { write_string_out(out, "") };
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_UserHandle_DisplayName(
        h: *mut Discord_UserHandle,
        out: *mut Discord_String,
    ) {
        let s = user_ref(h).map_or("Player", |d| d.display_name.as_str());
        // SAFETY: Caller guarantees non-null `out` is a writable `Discord_String` slot.
        unsafe { write_string_out(out, s) };
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_UserHandle_GameActivity(
        h: *mut Discord_UserHandle,
        out: *mut Discord_Activity,
    ) -> bool {
        let Some(act) = user_ref(h).and_then(|d| d.activity.as_ref()) else {
            return false;
        };
        // SAFETY: Caller guarantees non-null `out` is a writable `Discord_Activity` slot.
        unsafe { write_handle(out, act.clone(), |dst, p| dst.opaque = p) };
        true
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_UserHandle_GlobalName(
        h: *mut Discord_UserHandle,
        out: *mut Discord_String,
    ) -> bool {
        let s = user_ref(h).and_then(|d| d.global_name.as_deref());
        // SAFETY: Caller guarantees non-null `out` is a writable `Discord_String` slot.
        unsafe { write_opt_string_out(out, s) }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_UserHandle_Id(h: *mut Discord_UserHandle) -> u64 {
        user_ref(h).map_or(0, |d| d.id)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_UserHandle_IsProvisional(h: *mut Discord_UserHandle) -> bool {
        user_ref(h).is_some_and(|d| d.is_provisional)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_UserHandle_Relationship(
        h: *mut Discord_UserHandle,
        out: *mut Discord_RelationshipHandle,
    ) {
        let rel = user_ref(h)
            .map(UserData::relationship)
            .unwrap_or_default();
        // SAFETY: Caller guarantees non-null `out` is a writable `Discord_RelationshipHandle` slot.
        unsafe { write_handle(out, rel, |dst, p| dst.opaque = p) };
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_UserHandle_Status(h: *mut Discord_UserHandle) -> i32 {
        user_ref(h).map_or(STATUS_UNKNOWN, |d| d.status)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_UserHandle_UserApplicationProfiles(
        _h: *mut Discord_UserHandle,
        out: *mut Discord_UserApplicationProfileHandleSpan,
    ) {
        if !out.is_null() {
            // SAFETY: Caller guarantees non-null `out` is valid for writes.
            unsafe { *out = Discord_UserApplicationProfileHandleSpan::default() };
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_UserHandle_Username(
        h: *mut Discord_UserHandle,
        out: *mut Discord_String,
    ) {
        let s = user_ref(h).map_or("Player", |d| d.username.as_str());
        // SAFETY: Caller guarantees non-null `out` is a writable `Discord_String` slot.
        unsafe { write_string_out(out, s) };
    }
}
