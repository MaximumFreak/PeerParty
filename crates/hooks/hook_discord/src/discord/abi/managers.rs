//! Manager vtables, callback typedefs, `IDiscordCore`, and `DiscordCreateParams`
//! for the Discord Game SDK (`discord_game_sdk.h`, versions 2 and 3).

use std::ffi::{c_char, c_void};

use super::*;

// ---- Manager Tables ----

pub type ResultCallback = Option<unsafe extern "C" fn(*mut c_void, i32)>;
pub type UserCallback = Option<unsafe extern "C" fn(*mut c_void, i32, *mut DiscordUser)>;
pub type LobbyCallback = Option<unsafe extern "C" fn(*mut c_void, i32, *mut DiscordLobby)>;
pub type OAuth2Callback = Option<unsafe extern "C" fn(*mut c_void, i32, *mut DiscordOAuth2Token)>;
pub type TicketCallback = Option<unsafe extern "C" fn(*mut c_void, i32, *const c_char)>;
pub type ImageCallback = Option<unsafe extern "C" fn(*mut c_void, i32, DiscordImageHandle)>;
pub type ReadAsyncCallback = Option<unsafe extern "C" fn(*mut c_void, i32, *mut u8, u32)>;
pub type LogHookFn = Option<unsafe extern "C" fn(*mut c_void, i32, *const c_char)>;
pub type RelationshipFilterFn = Option<unsafe extern "C" fn(*mut c_void, *mut c_void) -> bool>;

#[repr(C)]
pub struct IDiscordApplicationManager {
    pub validate_or_exit:
        unsafe extern "C" fn(*mut IDiscordApplicationManager, *mut c_void, ResultCallback),
    pub get_current_locale: unsafe extern "C" fn(*mut IDiscordApplicationManager, *mut c_char),
    pub get_current_branch: unsafe extern "C" fn(*mut IDiscordApplicationManager, *mut c_char),
    pub get_oauth2_token:
        unsafe extern "C" fn(*mut IDiscordApplicationManager, *mut c_void, OAuth2Callback),
    pub get_ticket:
        unsafe extern "C" fn(*mut IDiscordApplicationManager, *mut c_void, TicketCallback),
}

#[repr(C)]
pub struct IDiscordUserManager {
    pub get_current_user: unsafe extern "C" fn(*mut IDiscordUserManager, *mut DiscordUser) -> i32,
    pub get_user:
        unsafe extern "C" fn(*mut IDiscordUserManager, DiscordUserId, *mut c_void, UserCallback),
    pub get_current_user_premium_type:
        unsafe extern "C" fn(*mut IDiscordUserManager, *mut i32) -> i32,
    pub current_user_has_flag:
        unsafe extern "C" fn(*mut IDiscordUserManager, i32, *mut bool) -> i32,
}

#[repr(C)]
pub struct IDiscordImageManager {
    pub fetch: unsafe extern "C" fn(
        *mut IDiscordImageManager,
        DiscordImageHandle,
        bool,
        *mut c_void,
        ImageCallback,
    ),
    pub get_dimensions: unsafe extern "C" fn(
        *mut IDiscordImageManager,
        DiscordImageHandle,
        *mut DiscordImageDimensions,
    ) -> i32,
    pub get_data:
        unsafe extern "C" fn(*mut IDiscordImageManager, DiscordImageHandle, *mut u8, u32) -> i32,
}

#[repr(C)]
pub struct IDiscordActivityManager {
    pub register_command: unsafe extern "C" fn(*mut IDiscordActivityManager, *const c_char) -> i32,
    pub register_steam: unsafe extern "C" fn(*mut IDiscordActivityManager, u32) -> i32,
    pub update_activity: unsafe extern "C" fn(
        *mut IDiscordActivityManager,
        *mut c_void,
        *mut c_void,
        ResultCallback,
    ),
    pub clear_activity:
        unsafe extern "C" fn(*mut IDiscordActivityManager, *mut c_void, ResultCallback),
    pub send_request_reply: unsafe extern "C" fn(
        *mut IDiscordActivityManager,
        DiscordUserId,
        i32,
        *mut c_void,
        ResultCallback,
    ),
    pub send_invite: unsafe extern "C" fn(
        *mut IDiscordActivityManager,
        DiscordUserId,
        i32,
        *const c_char,
        *mut c_void,
        ResultCallback,
    ),
    pub accept_invite: unsafe extern "C" fn(
        *mut IDiscordActivityManager,
        DiscordUserId,
        *mut c_void,
        ResultCallback,
    ),
}

#[repr(C)]
pub struct IDiscordRelationshipManager {
    pub filter:
        unsafe extern "C" fn(*mut IDiscordRelationshipManager, *mut c_void, RelationshipFilterFn),
    pub count: unsafe extern "C" fn(*mut IDiscordRelationshipManager, *mut i32) -> i32,
    pub get:
        unsafe extern "C" fn(*mut IDiscordRelationshipManager, DiscordUserId, *mut c_void) -> i32,
    pub get_at: unsafe extern "C" fn(*mut IDiscordRelationshipManager, u32, *mut c_void) -> i32,
}

#[repr(C)]
pub struct IDiscordLobbyManager {
    pub get_lobby_create_transaction:
        unsafe extern "C" fn(*mut IDiscordLobbyManager, *mut *mut IDiscordLobbyTransaction) -> i32,
    pub get_lobby_update_transaction: unsafe extern "C" fn(
        *mut IDiscordLobbyManager,
        DiscordLobbyId,
        *mut *mut IDiscordLobbyTransaction,
    ) -> i32,
    pub get_member_update_transaction: unsafe extern "C" fn(
        *mut IDiscordLobbyManager,
        DiscordLobbyId,
        DiscordUserId,
        *mut *mut IDiscordLobbyMemberTransaction,
    ) -> i32,
    pub create_lobby: unsafe extern "C" fn(
        *mut IDiscordLobbyManager,
        *mut IDiscordLobbyTransaction,
        *mut c_void,
        LobbyCallback,
    ),
    pub update_lobby: unsafe extern "C" fn(
        *mut IDiscordLobbyManager,
        DiscordLobbyId,
        *mut IDiscordLobbyTransaction,
        *mut c_void,
        ResultCallback,
    ),
    pub delete_lobby: unsafe extern "C" fn(
        *mut IDiscordLobbyManager,
        DiscordLobbyId,
        *mut c_void,
        ResultCallback,
    ),
    pub connect_lobby: unsafe extern "C" fn(
        *mut IDiscordLobbyManager,
        DiscordLobbyId,
        *const c_char,
        *mut c_void,
        LobbyCallback,
    ),
    pub connect_lobby_with_activity_secret:
        unsafe extern "C" fn(*mut IDiscordLobbyManager, *const c_char, *mut c_void, LobbyCallback),
    pub disconnect_lobby: unsafe extern "C" fn(
        *mut IDiscordLobbyManager,
        DiscordLobbyId,
        *mut c_void,
        ResultCallback,
    ),
    pub get_lobby:
        unsafe extern "C" fn(*mut IDiscordLobbyManager, DiscordLobbyId, *mut DiscordLobby) -> i32,
    pub get_lobby_activity_secret:
        unsafe extern "C" fn(*mut IDiscordLobbyManager, DiscordLobbyId, *mut c_char) -> i32,
    pub get_lobby_metadata_value: unsafe extern "C" fn(
        *mut IDiscordLobbyManager,
        DiscordLobbyId,
        *const c_char,
        *mut c_char,
    ) -> i32,
    pub get_lobby_metadata_key:
        unsafe extern "C" fn(*mut IDiscordLobbyManager, DiscordLobbyId, i32, *mut c_char) -> i32,
    pub lobby_metadata_count:
        unsafe extern "C" fn(*mut IDiscordLobbyManager, DiscordLobbyId, *mut i32) -> i32,
    pub member_count:
        unsafe extern "C" fn(*mut IDiscordLobbyManager, DiscordLobbyId, *mut i32) -> i32,
    pub get_member_user_id: unsafe extern "C" fn(
        *mut IDiscordLobbyManager,
        DiscordLobbyId,
        i32,
        *mut DiscordUserId,
    ) -> i32,
    pub get_member_user: unsafe extern "C" fn(
        *mut IDiscordLobbyManager,
        DiscordLobbyId,
        DiscordUserId,
        *mut DiscordUser,
    ) -> i32,
    pub get_member_metadata_value: unsafe extern "C" fn(
        *mut IDiscordLobbyManager,
        DiscordLobbyId,
        DiscordUserId,
        *const c_char,
        *mut c_char,
    ) -> i32,
    pub get_member_metadata_key: unsafe extern "C" fn(
        *mut IDiscordLobbyManager,
        DiscordLobbyId,
        DiscordUserId,
        i32,
        *mut c_char,
    ) -> i32,
    pub member_metadata_count: unsafe extern "C" fn(
        *mut IDiscordLobbyManager,
        DiscordLobbyId,
        DiscordUserId,
        *mut i32,
    ) -> i32,
    pub update_member: unsafe extern "C" fn(
        *mut IDiscordLobbyManager,
        DiscordLobbyId,
        DiscordUserId,
        *mut IDiscordLobbyMemberTransaction,
        *mut c_void,
        ResultCallback,
    ),
    pub send_lobby_message: unsafe extern "C" fn(
        *mut IDiscordLobbyManager,
        DiscordLobbyId,
        *mut u8,
        u32,
        *mut c_void,
        ResultCallback,
    ),
    pub get_search_query:
        unsafe extern "C" fn(*mut IDiscordLobbyManager, *mut *mut IDiscordLobbySearchQuery) -> i32,
    pub search: unsafe extern "C" fn(
        *mut IDiscordLobbyManager,
        *mut IDiscordLobbySearchQuery,
        *mut c_void,
        ResultCallback,
    ),
    pub lobby_count: unsafe extern "C" fn(*mut IDiscordLobbyManager, *mut i32),
    pub get_lobby_id:
        unsafe extern "C" fn(*mut IDiscordLobbyManager, i32, *mut DiscordLobbyId) -> i32,
    pub connect_voice: unsafe extern "C" fn(
        *mut IDiscordLobbyManager,
        DiscordLobbyId,
        *mut c_void,
        ResultCallback,
    ),
    pub disconnect_voice: unsafe extern "C" fn(
        *mut IDiscordLobbyManager,
        DiscordLobbyId,
        *mut c_void,
        ResultCallback,
    ),
    pub connect_network: unsafe extern "C" fn(*mut IDiscordLobbyManager, DiscordLobbyId) -> i32,
    pub disconnect_network: unsafe extern "C" fn(*mut IDiscordLobbyManager, DiscordLobbyId) -> i32,
    pub flush_network: unsafe extern "C" fn(*mut IDiscordLobbyManager) -> i32,
    pub open_network_channel:
        unsafe extern "C" fn(*mut IDiscordLobbyManager, DiscordLobbyId, u8, bool) -> i32,
    pub send_network_message: unsafe extern "C" fn(
        *mut IDiscordLobbyManager,
        DiscordLobbyId,
        DiscordUserId,
        u8,
        *mut u8,
        u32,
    ) -> i32,
}

#[repr(C)]
pub struct IDiscordNetworkManager {
    pub get_peer_id: unsafe extern "C" fn(*mut IDiscordNetworkManager, *mut DiscordNetworkPeerId),
    pub flush: unsafe extern "C" fn(*mut IDiscordNetworkManager) -> i32,
    pub open_peer: unsafe extern "C" fn(
        *mut IDiscordNetworkManager,
        DiscordNetworkPeerId,
        *const c_char,
    ) -> i32,
    pub update_peer: unsafe extern "C" fn(
        *mut IDiscordNetworkManager,
        DiscordNetworkPeerId,
        *const c_char,
    ) -> i32,
    pub close_peer: unsafe extern "C" fn(*mut IDiscordNetworkManager, DiscordNetworkPeerId) -> i32,
    pub open_channel: unsafe extern "C" fn(
        *mut IDiscordNetworkManager,
        DiscordNetworkPeerId,
        DiscordNetworkChannelId,
        bool,
    ) -> i32,
    pub close_channel: unsafe extern "C" fn(
        *mut IDiscordNetworkManager,
        DiscordNetworkPeerId,
        DiscordNetworkChannelId,
    ) -> i32,
    pub send_message: unsafe extern "C" fn(
        *mut IDiscordNetworkManager,
        DiscordNetworkPeerId,
        DiscordNetworkChannelId,
        *mut u8,
        u32,
    ) -> i32,
}

#[repr(C)]
pub struct IDiscordOverlayManager {
    pub is_enabled: unsafe extern "C" fn(*mut IDiscordOverlayManager, *mut bool),
    pub is_locked: unsafe extern "C" fn(*mut IDiscordOverlayManager, *mut bool),
    pub set_locked:
        unsafe extern "C" fn(*mut IDiscordOverlayManager, bool, *mut c_void, ResultCallback),
    pub open_activity_invite:
        unsafe extern "C" fn(*mut IDiscordOverlayManager, i32, *mut c_void, ResultCallback),
    pub open_guild_invite: unsafe extern "C" fn(
        *mut IDiscordOverlayManager,
        *const c_char,
        *mut c_void,
        ResultCallback,
    ),
    pub open_voice_settings:
        unsafe extern "C" fn(*mut IDiscordOverlayManager, *mut c_void, ResultCallback),
    // v3 (OVERLAY_MANAGER_VERSION 2) drawing & IME slots appended at the end; v1 callers ignore them.
    pub init_drawing_dxgi:
        unsafe extern "C" fn(*mut IDiscordOverlayManager, *mut c_void, bool) -> i32,
    pub on_present: unsafe extern "C" fn(*mut IDiscordOverlayManager),
    pub forward_message: unsafe extern "C" fn(*mut IDiscordOverlayManager, *mut c_void),
    pub key_event: unsafe extern "C" fn(*mut IDiscordOverlayManager, bool, *const c_char, i32),
    pub char_event: unsafe extern "C" fn(*mut IDiscordOverlayManager, *const c_char),
    pub mouse_button_event:
        unsafe extern "C" fn(*mut IDiscordOverlayManager, u8, i32, i32, i32, i32),
    pub mouse_motion_event: unsafe extern "C" fn(*mut IDiscordOverlayManager, i32, i32),
    pub ime_commit_text: unsafe extern "C" fn(*mut IDiscordOverlayManager, *const c_char),
    pub ime_set_composition: unsafe extern "C" fn(
        *mut IDiscordOverlayManager,
        *const c_char,
        *mut DiscordImeUnderline,
        u32,
        i32,
        i32,
    ),
    pub ime_cancel_composition: unsafe extern "C" fn(*mut IDiscordOverlayManager),
    pub set_ime_composition_range_callback: unsafe extern "C" fn(
        *mut IDiscordOverlayManager,
        *mut c_void,
        Option<unsafe extern "C" fn(*mut c_void, i32, i32, *mut DiscordRect, u32)>,
    ),
    pub set_ime_selection_bounds_callback: unsafe extern "C" fn(
        *mut IDiscordOverlayManager,
        *mut c_void,
        Option<unsafe extern "C" fn(*mut c_void, DiscordRect, DiscordRect, bool)>,
    ),
    pub is_point_inside_click_zone:
        unsafe extern "C" fn(*mut IDiscordOverlayManager, i32, i32) -> bool,
}

#[repr(C)]
pub struct IDiscordStorageManager {
    pub read: unsafe extern "C" fn(
        *mut IDiscordStorageManager,
        *const c_char,
        *mut u8,
        u32,
        *mut u32,
    ) -> i32,
    pub read_async: unsafe extern "C" fn(
        *mut IDiscordStorageManager,
        *const c_char,
        *mut c_void,
        ReadAsyncCallback,
    ),
    pub read_async_partial: unsafe extern "C" fn(
        *mut IDiscordStorageManager,
        *const c_char,
        u64,
        u64,
        *mut c_void,
        ReadAsyncCallback,
    ),
    pub write:
        unsafe extern "C" fn(*mut IDiscordStorageManager, *const c_char, *mut u8, u32) -> i32,
    pub write_async: unsafe extern "C" fn(
        *mut IDiscordStorageManager,
        *const c_char,
        *mut u8,
        u32,
        *mut c_void,
        ResultCallback,
    ),
    pub delete_: unsafe extern "C" fn(*mut IDiscordStorageManager, *const c_char) -> i32,
    pub exists: unsafe extern "C" fn(*mut IDiscordStorageManager, *const c_char, *mut bool) -> i32,
    pub count: unsafe extern "C" fn(*mut IDiscordStorageManager, *mut i32),
    pub stat: unsafe extern "C" fn(
        *mut IDiscordStorageManager,
        *const c_char,
        *mut DiscordFileStat,
    ) -> i32,
    pub stat_at:
        unsafe extern "C" fn(*mut IDiscordStorageManager, i32, *mut DiscordFileStat) -> i32,
    pub get_path: unsafe extern "C" fn(*mut IDiscordStorageManager, *mut c_char) -> i32,
}

#[repr(C)]
pub struct IDiscordStoreManager {
    pub fetch_skus: unsafe extern "C" fn(*mut IDiscordStoreManager, *mut c_void, ResultCallback),
    pub count_skus: unsafe extern "C" fn(*mut IDiscordStoreManager, *mut i32),
    pub get_sku:
        unsafe extern "C" fn(*mut IDiscordStoreManager, DiscordSnowflake, *mut DiscordSku) -> i32,
    pub get_sku_at: unsafe extern "C" fn(*mut IDiscordStoreManager, i32, *mut DiscordSku) -> i32,
    pub fetch_entitlements:
        unsafe extern "C" fn(*mut IDiscordStoreManager, *mut c_void, ResultCallback),
    pub count_entitlements: unsafe extern "C" fn(*mut IDiscordStoreManager, *mut i32),
    pub get_entitlement: unsafe extern "C" fn(
        *mut IDiscordStoreManager,
        DiscordSnowflake,
        *mut DiscordEntitlement,
    ) -> i32,
    pub get_entitlement_at:
        unsafe extern "C" fn(*mut IDiscordStoreManager, i32, *mut DiscordEntitlement) -> i32,
    pub has_sku_entitlement:
        unsafe extern "C" fn(*mut IDiscordStoreManager, DiscordSnowflake, *mut bool) -> i32,
    pub start_purchase: unsafe extern "C" fn(
        *mut IDiscordStoreManager,
        DiscordSnowflake,
        *mut c_void,
        ResultCallback,
    ),
}

#[repr(C)]
pub struct IDiscordVoiceManager {
    pub get_input_mode:
        unsafe extern "C" fn(*mut IDiscordVoiceManager, *mut DiscordInputMode) -> i32,
    pub set_input_mode: unsafe extern "C" fn(
        *mut IDiscordVoiceManager,
        DiscordInputMode,
        *mut c_void,
        ResultCallback,
    ),
    pub is_self_mute: unsafe extern "C" fn(*mut IDiscordVoiceManager, *mut bool) -> i32,
    pub set_self_mute: unsafe extern "C" fn(*mut IDiscordVoiceManager, bool) -> i32,
    pub is_self_deaf: unsafe extern "C" fn(*mut IDiscordVoiceManager, *mut bool) -> i32,
    pub set_self_deaf: unsafe extern "C" fn(*mut IDiscordVoiceManager, bool) -> i32,
    pub is_local_mute:
        unsafe extern "C" fn(*mut IDiscordVoiceManager, DiscordSnowflake, *mut bool) -> i32,
    pub set_local_mute:
        unsafe extern "C" fn(*mut IDiscordVoiceManager, DiscordSnowflake, bool) -> i32,
    pub get_local_volume:
        unsafe extern "C" fn(*mut IDiscordVoiceManager, DiscordSnowflake, *mut u8) -> i32,
    pub set_local_volume:
        unsafe extern "C" fn(*mut IDiscordVoiceManager, DiscordSnowflake, u8) -> i32,
}

#[repr(C)]
pub struct IDiscordAchievementManager {
    pub set_user_achievement: unsafe extern "C" fn(
        *mut IDiscordAchievementManager,
        DiscordSnowflake,
        u8,
        *mut c_void,
        ResultCallback,
    ),
    pub fetch_user_achievements:
        unsafe extern "C" fn(*mut IDiscordAchievementManager, *mut c_void, ResultCallback),
    pub count_user_achievements: unsafe extern "C" fn(*mut IDiscordAchievementManager, *mut i32),
    pub get_user_achievement: unsafe extern "C" fn(
        *mut IDiscordAchievementManager,
        DiscordSnowflake,
        *mut DiscordUserAchievement,
    ) -> i32,
    pub get_user_achievement_at: unsafe extern "C" fn(
        *mut IDiscordAchievementManager,
        i32,
        *mut DiscordUserAchievement,
    ) -> i32,
}

#[repr(C)]
pub struct IDiscordCore {
    pub destroy: unsafe extern "C" fn(*mut IDiscordCore),
    pub run_callbacks: unsafe extern "C" fn(*mut IDiscordCore) -> i32,
    pub set_log_hook: unsafe extern "C" fn(*mut IDiscordCore, i32, *mut c_void, LogHookFn),
    pub get_application_manager:
        unsafe extern "C" fn(*mut IDiscordCore) -> *mut IDiscordApplicationManager,
    pub get_user_manager: unsafe extern "C" fn(*mut IDiscordCore) -> *mut IDiscordUserManager,
    pub get_image_manager: unsafe extern "C" fn(*mut IDiscordCore) -> *mut IDiscordImageManager,
    pub get_activity_manager:
        unsafe extern "C" fn(*mut IDiscordCore) -> *mut IDiscordActivityManager,
    pub get_relationship_manager:
        unsafe extern "C" fn(*mut IDiscordCore) -> *mut IDiscordRelationshipManager,
    pub get_lobby_manager: unsafe extern "C" fn(*mut IDiscordCore) -> *mut IDiscordLobbyManager,
    pub get_network_manager: unsafe extern "C" fn(*mut IDiscordCore) -> *mut IDiscordNetworkManager,
    pub get_overlay_manager: unsafe extern "C" fn(*mut IDiscordCore) -> *mut IDiscordOverlayManager,
    pub get_storage_manager: unsafe extern "C" fn(*mut IDiscordCore) -> *mut IDiscordStorageManager,
    pub get_store_manager: unsafe extern "C" fn(*mut IDiscordCore) -> *mut IDiscordStoreManager,
    pub get_voice_manager: unsafe extern "C" fn(*mut IDiscordCore) -> *mut IDiscordVoiceManager,
    pub get_achievement_manager:
        unsafe extern "C" fn(*mut IDiscordCore) -> *mut IDiscordAchievementManager,
}

#[repr(C)]
pub struct DiscordCreateParams {
    pub client_id: DiscordClientId,
    pub flags: u64,
    pub events: *mut c_void,
    pub event_data: *mut c_void,
    pub application_events: *mut c_void,
    pub application_version: DiscordVersion,
    pub user_events: *mut IDiscordUserEvents,
    pub user_version: DiscordVersion,
    pub image_events: *mut c_void,
    pub image_version: DiscordVersion,
    pub activity_events: *mut IDiscordActivityEvents,
    pub activity_version: DiscordVersion,
    pub relationship_events: *mut IDiscordRelationshipEvents,
    pub relationship_version: DiscordVersion,
    pub lobby_events: *mut IDiscordLobbyEvents,
    pub lobby_version: DiscordVersion,
    pub network_events: *mut IDiscordNetworkEvents,
    pub network_version: DiscordVersion,
    pub overlay_events: *mut IDiscordOverlayEvents,
    pub overlay_version: DiscordVersion,
    pub storage_events: *mut c_void,
    pub storage_version: DiscordVersion,
    pub store_events: *mut IDiscordStoreEvents,
    pub store_version: DiscordVersion,
    pub voice_events: *mut IDiscordVoiceEvents,
    pub voice_version: DiscordVersion,
    pub achievement_events: *mut IDiscordAchievementEvents,
    pub achievement_version: DiscordVersion,
}

impl Default for DiscordCreateParams {
    fn default() -> Self {
        Self {
            client_id: 0,
            flags: 0,
            events: std::ptr::null_mut(),
            event_data: std::ptr::null_mut(),
            application_events: std::ptr::null_mut(),
            application_version: 1,
            user_events: std::ptr::null_mut(),
            user_version: 1,
            image_events: std::ptr::null_mut(),
            image_version: 1,
            activity_events: std::ptr::null_mut(),
            activity_version: 1,
            relationship_events: std::ptr::null_mut(),
            relationship_version: 1,
            lobby_events: std::ptr::null_mut(),
            lobby_version: 1,
            network_events: std::ptr::null_mut(),
            network_version: 1,
            overlay_events: std::ptr::null_mut(),
            overlay_version: 2,
            storage_events: std::ptr::null_mut(),
            storage_version: 1,
            store_events: std::ptr::null_mut(),
            store_version: 1,
            voice_events: std::ptr::null_mut(),
            voice_version: 1,
            achievement_events: std::ptr::null_mut(),
            achievement_version: 1,
        }
    }
}
