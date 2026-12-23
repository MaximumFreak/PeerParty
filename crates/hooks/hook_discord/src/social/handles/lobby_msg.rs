//! Lobby, Message, UserMessageSummary, and GuildVoice handle FFI implementations.

#![expect(non_snake_case, reason = "vendor C ABI PascalCase naming")]

use crate::sys::ffi::ffi_fn;

use super::super::abi::{
    CHANNEL_TYPE_DM, CHANNEL_TYPE_LOBBY, Discord_AdditionalContent, Discord_CallInfoHandle,
    Discord_ChannelHandle, Discord_DiscordClientGuildVoiceMember,
    Discord_DiscordClientGuildVoiceMemberSpan, Discord_DiscordClientGuildVoiceSnapshot,
    Discord_GuildChannel, Discord_LinkedChannel, Discord_LobbyHandle, Discord_LobbyMemberHandle,
    Discord_LobbyMemberHandleSpan, Discord_MessageHandle, Discord_Properties, Discord_String,
    Discord_UInt64Span, Discord_UserHandle, Discord_UserMessageSummary, alloc_span_raw,
    write_properties_out, write_string_out,
};
use super::super::state::{
    AdditionalContentData, ChannelData, GuildChannelData, GuildVoiceMemberData,
    GuildVoiceSnapshotData, LobbyMemberData, MessageData, SocialLobbyData, UserMessageSummaryData,
    active_social, lock_social,
};
use super::{box_opaque, mut_opaque, ref_opaque, write_handle};

// ============================================================================
// LobbyMemberHandle & LobbyHandle
// ============================================================================

impl_lifecycle!(
    Discord_LobbyMemberHandle,
    LobbyMemberData,
    drop = Discord_LobbyMemberHandle_Drop,
    clone = Discord_LobbyMemberHandle_Clone
);

fn lobby_member_ref<'a>(h: *mut Discord_LobbyMemberHandle) -> Option<&'a LobbyMemberData> {
    if h.is_null() {
        None
    } else {
        // SAFETY: Internal helper called with SDK-owned `Discord_LobbyMemberHandle` pointers validated non-null.
        unsafe { ref_opaque::<LobbyMemberData>((*h).opaque) }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_LobbyMemberHandle_CanLinkLobby(
        h: *mut Discord_LobbyMemberHandle,
    ) -> bool {
        lobby_member_ref(h).is_some_and(|d| d.can_link_lobby)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_LobbyMemberHandle_Connected(
        h: *mut Discord_LobbyMemberHandle,
    ) -> bool {
        lobby_member_ref(h).is_some_and(|d| d.connected)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_LobbyMemberHandle_Id(
        h: *mut Discord_LobbyMemberHandle,
    ) -> u64 {
        lobby_member_ref(h).map_or(0, |d| d.id)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_LobbyMemberHandle_Metadata(
        h: *mut Discord_LobbyMemberHandle,
        out: *mut Discord_Properties,
    ) {
        let empty = std::collections::BTreeMap::new();
        let map = lobby_member_ref(h).map_or(&empty, |d| &d.metadata);
        // SAFETY: Caller guarantees non-null `out` is a writable `Discord_Properties` slot.
        unsafe { write_properties_out(out, map) };
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_LobbyMemberHandle_User(
        h: *mut Discord_LobbyMemberHandle,
        out: *mut Discord_UserHandle,
    ) -> bool {
        let Some(u) = lobby_member_ref(h).and_then(|d| d.user.as_ref()) else {
            return false;
        };
        // SAFETY: Caller guarantees non-null `out` is a writable `Discord_UserHandle` slot.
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

fn lobby_ref<'a>(h: *mut Discord_LobbyHandle) -> Option<&'a SocialLobbyData> {
    if h.is_null() {
        None
    } else {
        // SAFETY: Internal helper called with SDK-owned `Discord_LobbyHandle` pointers validated non-null.
        unsafe { ref_opaque::<SocialLobbyData>((*h).opaque) }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_LobbyHandle_GetCallInfoHandle(
        h: *mut Discord_LobbyHandle,
        out: *mut Discord_CallInfoHandle,
    ) -> bool {
        let Some(d) = lobby_ref(h) else {
            return false;
        };
        let Some(state) = active_social() else {
            return false;
        };
        let st = lock_social(&state, "discord.social.callinfo");
        let Some(call) = st.calls.get(&d.id) else {
            return false;
        };
        let info = call.lock().to_info();
        // SAFETY: Caller guarantees non-null `out` is a writable `Discord_CallInfoHandle` slot.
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
        let Some(m) = lobby_ref(h).and_then(|d| d.members.iter().find(|m| m.id == member_id))
        else {
            return false;
        };
        // SAFETY: Caller guarantees non-null `out` is a writable `Discord_LobbyMemberHandle` slot.
        unsafe { write_handle(out, m.clone(), |dst, p| dst.opaque = p) };
        true
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_LobbyHandle_Id(h: *mut Discord_LobbyHandle) -> u64 {
        lobby_ref(h).map_or(0, |d| d.id)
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
        let ids: Vec<u64> = lobby_ref(h)
            .map(|d| d.members.iter().map(|m| m.id).collect())
            .unwrap_or_default();
        let (ptr, size) = alloc_span_raw(&ids);
        // SAFETY: Caller guarantees non-null `out` is valid for writes.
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
        let handles: Vec<Discord_LobbyMemberHandle> = lobby_ref(h)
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
        // SAFETY: Caller guarantees non-null `out` is valid for writes.
        unsafe { *out = Discord_LobbyMemberHandleSpan { ptr, size } };
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_LobbyHandle_Metadata(
        h: *mut Discord_LobbyHandle,
        out: *mut Discord_Properties,
    ) {
        let empty = std::collections::BTreeMap::new();
        let map = lobby_ref(h).map_or(&empty, |d| &d.metadata);
        // SAFETY: Caller guarantees non-null `out` is a writable `Discord_Properties` slot.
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
        // SAFETY: Caller guarantees non-null `h` points to a valid `Discord_AdditionalContent` handle.
        let a = unsafe { ref_opaque::<AdditionalContentData>((*h).opaque) };
        // SAFETY: Caller guarantees non-null `rhs` points to a valid `Discord_AdditionalContent` handle.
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

fn message_ref<'a>(h: *mut Discord_MessageHandle) -> Option<&'a MessageData> {
    if h.is_null() {
        None
    } else {
        // SAFETY: Internal helper called with SDK-owned `Discord_MessageHandle` pointers validated non-null.
        unsafe { ref_opaque::<MessageData>((*h).opaque) }
    }
}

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
        let Some(id) = message_ref(h).and_then(|d| d.application_id) else {
            return false;
        };
        if !out.is_null() {
            // SAFETY: Caller guarantees non-null `out` is valid for writes.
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
        let Some(u) = message_ref(h).and_then(|d| d.author.as_ref()) else {
            return false;
        };
        // SAFETY: Caller guarantees non-null `out` is a writable `Discord_UserHandle` slot.
        unsafe { write_handle(out, u.clone(), |dst, p| dst.opaque = p) };
        true
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_MessageHandle_AuthorId(h: *mut Discord_MessageHandle) -> u64 {
        message_ref(h).map_or(0, |d| d.author_id)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_MessageHandle_Channel(
        h: *mut Discord_MessageHandle,
        out: *mut Discord_ChannelHandle,
    ) -> bool {
        let Some(d) = message_ref(h) else {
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
        // SAFETY: Caller guarantees non-null `out` is a writable `Discord_ChannelHandle` slot.
        unsafe { write_handle(out, ch, |dst, p| dst.opaque = p) };
        true
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_MessageHandle_ChannelId(h: *mut Discord_MessageHandle) -> u64 {
        message_ref(h).map_or(0, |d| d.channel_id)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_MessageHandle_Content(
        h: *mut Discord_MessageHandle,
        out: *mut Discord_String,
    ) {
        let s = message_ref(h).map_or("", |d| d.content.as_str());
        // SAFETY: Caller guarantees non-null `out` is a writable `Discord_String` slot.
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
        message_ref(h).map_or(0, |d| d.edited_timestamp)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_MessageHandle_Id(h: *mut Discord_MessageHandle) -> u64 {
        message_ref(h).map_or(0, |d| d.id)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_MessageHandle_Lobby(
        h: *mut Discord_MessageHandle,
        out: *mut Discord_LobbyHandle,
    ) -> bool {
        let Some(l) = message_ref(h).and_then(|d| d.lobby.as_ref()) else {
            return false;
        };
        // SAFETY: Caller guarantees non-null `out` is a writable `Discord_LobbyHandle` slot.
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
        let map = message_ref(h).map_or(&empty, |d| &d.metadata);
        // SAFETY: Caller guarantees non-null `out` is a writable `Discord_Properties` slot.
        unsafe { write_properties_out(out, map) };
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_MessageHandle_ModerationMetadata(
        _h: *mut Discord_MessageHandle,
        out: *mut Discord_Properties,
    ) {
        if !out.is_null() {
            // SAFETY: Caller guarantees non-null `out` is valid for writes.
            unsafe { *out = Discord_Properties::default() };
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_MessageHandle_RawContent(
        h: *mut Discord_MessageHandle,
        out: *mut Discord_String,
    ) {
        let s = message_ref(h).map_or("", |d| d.content.as_str());
        // SAFETY: Caller guarantees non-null `out` is a writable `Discord_String` slot.
        unsafe { write_string_out(out, s) };
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_MessageHandle_Recipient(
        h: *mut Discord_MessageHandle,
        out: *mut Discord_UserHandle,
    ) -> bool {
        let Some(u) = message_ref(h).and_then(|d| d.recipient.as_ref()) else {
            return false;
        };
        // SAFETY: Caller guarantees non-null `out` is a writable `Discord_UserHandle` slot.
        unsafe { write_handle(out, u.clone(), |dst, p| dst.opaque = p) };
        true
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_MessageHandle_RecipientId(
        h: *mut Discord_MessageHandle,
    ) -> u64 {
        message_ref(h).map_or(0, |d| d.recipient_id)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_MessageHandle_SentFromGame(
        h: *mut Discord_MessageHandle,
    ) -> bool {
        message_ref(h).is_some_and(|d| d.sent_from_game)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_MessageHandle_SentTimestamp(
        h: *mut Discord_MessageHandle,
    ) -> u64 {
        message_ref(h).map_or(0, |d| d.sent_timestamp)
    }
}

impl_lifecycle!(
    Discord_UserMessageSummary,
    UserMessageSummaryData,
    drop = Discord_UserMessageSummary_Drop,
    clone = Discord_UserMessageSummary_Clone
);

fn user_message_summary_ref<'a>(
    h: *mut Discord_UserMessageSummary,
) -> Option<&'a UserMessageSummaryData> {
    if h.is_null() {
        None
    } else {
        // SAFETY: Internal helper called with SDK-owned `Discord_UserMessageSummary` pointers validated non-null.
        unsafe { ref_opaque::<UserMessageSummaryData>((*h).opaque) }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_UserMessageSummary_LastMessageId(
        h: *mut Discord_UserMessageSummary,
    ) -> u64 {
        user_message_summary_ref(h).map_or(0, |d| d.last_message_id)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_UserMessageSummary_UserId(
        h: *mut Discord_UserMessageSummary,
    ) -> u64 {
        user_message_summary_ref(h).map_or(0, |d| d.user_id)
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

fn guild_voice_snapshot_ref<'a>(
    h: *mut Discord_DiscordClientGuildVoiceSnapshot,
) -> Option<&'a GuildVoiceSnapshotData> {
    if h.is_null() {
        None
    } else {
        // SAFETY: Internal helper called with SDK-owned `Discord_DiscordClientGuildVoiceSnapshot` pointers validated non-null.
        unsafe { ref_opaque::<GuildVoiceSnapshotData>((*h).opaque) }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_DiscordClientGuildVoiceSnapshot_Members(
        h: *mut Discord_DiscordClientGuildVoiceSnapshot,
        out: *mut Discord_DiscordClientGuildVoiceMemberSpan,
    ) {
        if out.is_null() {
            return;
        }
        let handles: Vec<Discord_DiscordClientGuildVoiceMember> = guild_voice_snapshot_ref(h)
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
        // SAFETY: Caller guarantees non-null `out` is valid for writes.
        unsafe { *out = Discord_DiscordClientGuildVoiceMemberSpan { ptr, size } };
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_DiscordClientGuildVoiceSnapshot_SetChannel(
        h: *mut Discord_DiscordClientGuildVoiceSnapshot,
        val: *mut Discord_GuildChannel,
    ) {
        if !h.is_null() && !val.is_null() {
            // SAFETY: Caller guarantees non-null `h` points to a valid snapshot handle.
            let Some(d) = (unsafe { mut_opaque::<GuildVoiceSnapshotData>((*h).opaque) }) else {
                return;
            };
            // SAFETY: Caller guarantees non-null `val` points to a valid guild channel handle.
            if let Some(c) = unsafe { ref_opaque::<GuildChannelData>((*val).opaque) } {
                d.channel = c.clone();
            }
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_DiscordClientGuildVoiceSnapshot_Channel(
        h: *mut Discord_DiscordClientGuildVoiceSnapshot,
        out: *mut Discord_GuildChannel,
    ) {
        let ch = guild_voice_snapshot_ref(h)
            .map(|d| d.channel.clone())
            .unwrap_or_default();
        // SAFETY: Caller guarantees non-null `out` is a writable `Discord_GuildChannel` slot.
        unsafe { write_handle(out, ch, |dst, p| dst.opaque = p) };
    }
}
