//! C ABI types, constants, and function-pointer tables for the Discord Game SDK
//! (`discord_game_sdk.h`, versions 2 and 3).
//!
//! All SDK functions and callbacks use `DISCORD_API` (`__stdcall` on x86 Windows, C on
//! x86_64 Windows and non-Windows), which corresponds to Rust's `extern "system"`.

#![allow(dead_code)]

use std::ffi::{c_char, c_void};

pub const DISCORD_VERSION_2: i32 = 2;
pub const DISCORD_VERSION_3: i32 = 3;

pub const DISCORD_RESULT_OK: i32 = 0;
pub const DISCORD_RESULT_SERVICE_UNAVAILABLE: i32 = 1;
pub const DISCORD_RESULT_INVALID_VERSION: i32 = 2;
pub const DISCORD_RESULT_INTERNAL_ERROR: i32 = 4;
pub const DISCORD_RESULT_INVALID_PAYLOAD: i32 = 5;
pub const DISCORD_RESULT_INVALID_PERMISSIONS: i32 = 7;
pub const DISCORD_RESULT_NOT_FETCHED: i32 = 8;
pub const DISCORD_RESULT_NOT_FOUND: i32 = 9;
pub const DISCORD_RESULT_NO_ELIGIBLE_ACTIVITY: i32 = 13;
pub const DISCORD_RESULT_LOBBY_FULL: i32 = 21;
pub const DISCORD_RESULT_INVALID_LOBBY_SECRET: i32 = 22;
pub const DISCORD_RESULT_INVALID_FILENAME: i32 = 23;
pub const DISCORD_RESULT_INSUFFICIENT_BUFFER: i32 = 28;

pub const DISCORD_PREMIUM_TYPE_NONE: i32 = 0;

pub const DISCORD_ACTIVITY_TYPE_PLAYING: i32 = 0;
pub const DISCORD_ACTIVITY_ACTION_JOIN: i32 = 1;
pub const DISCORD_ACTIVITY_ACTION_SPECTATE: i32 = 2;
pub const DISCORD_ACTIVITY_JOIN_REQUEST_YES: i32 = 1;

pub const DISCORD_STATUS_OFFLINE: i32 = 0;
pub const DISCORD_STATUS_ONLINE: i32 = 1;

pub const DISCORD_RELATIONSHIP_NONE: i32 = 0;
pub const DISCORD_RELATIONSHIP_FRIEND: i32 = 1;

pub const DISCORD_LOBBY_TYPE_PRIVATE: i32 = 1;
pub const DISCORD_LOBBY_TYPE_PUBLIC: i32 = 2;

pub const DISCORD_SEARCH_CMP_LE: i32 = -2;
pub const DISCORD_SEARCH_CMP_LT: i32 = -1;
pub const DISCORD_SEARCH_CMP_EQ: i32 = 0;
pub const DISCORD_SEARCH_CMP_GT: i32 = 1;
pub const DISCORD_SEARCH_CMP_GE: i32 = 2;
pub const DISCORD_SEARCH_CMP_NE: i32 = 3;

pub const DISCORD_SEARCH_CAST_STRING: i32 = 1;
pub const DISCORD_SEARCH_CAST_NUMBER: i32 = 2;

pub const DISCORD_INPUT_MODE_VOICE_ACTIVITY: i32 = 0;

pub const DISCORD_LOCALE_LEN: usize = 128;
pub const DISCORD_BRANCH_LEN: usize = 4096;
pub const DISCORD_LOBBY_SECRET_LEN: usize = 128;
pub const DISCORD_METADATA_KEY_LEN: usize = 256;
pub const DISCORD_METADATA_VALUE_LEN: usize = 4096;
pub const DISCORD_PATH_LEN: usize = 4096;

pub type DiscordClientId = i64;
pub type DiscordVersion = i32;
pub type DiscordSnowflake = i64;
pub type DiscordTimestamp = i64;
pub type DiscordUserId = DiscordSnowflake;
pub type DiscordLobbyId = DiscordSnowflake;
pub type DiscordNetworkPeerId = u64;
pub type DiscordNetworkChannelId = u8;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DiscordUser {
    pub id: DiscordUserId,
    pub username: [c_char; 256],
    pub discriminator: [c_char; 8],
    pub avatar: [c_char; 128],
    pub bot: bool,
}

impl Default for DiscordUser {
    fn default() -> Self {
        Self {
            id: 0,
            username: [0; 256],
            discriminator: [0; 8],
            avatar: [0; 128],
            bot: false,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DiscordOAuth2Token {
    pub access_token: [c_char; 128],
    pub scopes: [c_char; 1024],
    pub expires: DiscordTimestamp,
}

impl Default for DiscordOAuth2Token {
    fn default() -> Self {
        Self {
            access_token: [0; 128],
            scopes: [0; 1024],
            expires: 0,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct DiscordImageHandle {
    pub r#type: i32,
    pub id: i64,
    pub size: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct DiscordImageDimensions {
    pub width: u32,
    pub height: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct DiscordActivityTimestamps {
    pub start: DiscordTimestamp,
    pub end: DiscordTimestamp,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DiscordActivityAssets {
    pub large_image: [c_char; 128],
    pub large_text: [c_char; 128],
    pub small_image: [c_char; 128],
    pub small_text: [c_char; 128],
}

impl Default for DiscordActivityAssets {
    fn default() -> Self {
        Self {
            large_image: [0; 128],
            large_text: [0; 128],
            small_image: [0; 128],
            small_text: [0; 128],
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct DiscordPartySize {
    pub current_size: i32,
    pub max_size: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DiscordActivityPartyV2 {
    pub id: [c_char; 128],
    pub size: DiscordPartySize,
}

impl Default for DiscordActivityPartyV2 {
    fn default() -> Self {
        Self {
            id: [0; 128],
            size: DiscordPartySize::default(),
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DiscordActivityPartyV3 {
    pub id: [c_char; 128],
    pub size: DiscordPartySize,
    pub privacy: i32,
}

impl Default for DiscordActivityPartyV3 {
    fn default() -> Self {
        Self {
            id: [0; 128],
            size: DiscordPartySize::default(),
            privacy: 0,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DiscordActivitySecrets {
    pub r#match: [c_char; 128],
    pub join: [c_char; 128],
    pub spectate: [c_char; 128],
}

impl Default for DiscordActivitySecrets {
    fn default() -> Self {
        Self {
            r#match: [0; 128],
            join: [0; 128],
            spectate: [0; 128],
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DiscordActivityV2 {
    pub r#type: i32,
    pub application_id: i64,
    pub name: [c_char; 128],
    pub state: [c_char; 128],
    pub details: [c_char; 128],
    pub timestamps: DiscordActivityTimestamps,
    pub assets: DiscordActivityAssets,
    pub party: DiscordActivityPartyV2,
    pub secrets: DiscordActivitySecrets,
    pub instance: bool,
}

impl Default for DiscordActivityV2 {
    fn default() -> Self {
        Self {
            r#type: DISCORD_ACTIVITY_TYPE_PLAYING,
            application_id: 0,
            name: [0; 128],
            state: [0; 128],
            details: [0; 128],
            timestamps: DiscordActivityTimestamps::default(),
            assets: DiscordActivityAssets::default(),
            party: DiscordActivityPartyV2::default(),
            secrets: DiscordActivitySecrets::default(),
            instance: false,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DiscordActivityV3 {
    pub r#type: i32,
    pub application_id: i64,
    pub name: [c_char; 128],
    pub state: [c_char; 128],
    pub details: [c_char; 128],
    pub timestamps: DiscordActivityTimestamps,
    pub assets: DiscordActivityAssets,
    pub party: DiscordActivityPartyV3,
    pub secrets: DiscordActivitySecrets,
    pub instance: bool,
    pub supported_platforms: u32,
}

impl Default for DiscordActivityV3 {
    fn default() -> Self {
        Self {
            r#type: DISCORD_ACTIVITY_TYPE_PLAYING,
            application_id: 0,
            name: [0; 128],
            state: [0; 128],
            details: [0; 128],
            timestamps: DiscordActivityTimestamps::default(),
            assets: DiscordActivityAssets::default(),
            party: DiscordActivityPartyV3::default(),
            secrets: DiscordActivitySecrets::default(),
            instance: false,
            supported_platforms: 1,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct DiscordPresenceV2 {
    pub status: i32,
    pub activity: DiscordActivityV2,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct DiscordPresenceV3 {
    pub status: i32,
    pub activity: DiscordActivityV3,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct DiscordRelationshipV2 {
    pub r#type: i32,
    pub user: DiscordUser,
    pub presence: DiscordPresenceV2,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct DiscordRelationshipV3 {
    pub r#type: i32,
    pub user: DiscordUser,
    pub presence: DiscordPresenceV3,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DiscordLobby {
    pub id: DiscordLobbyId,
    pub r#type: i32,
    pub owner_id: DiscordUserId,
    pub secret: [c_char; DISCORD_LOBBY_SECRET_LEN],
    pub capacity: u32,
    pub locked: bool,
}

impl Default for DiscordLobby {
    fn default() -> Self {
        Self {
            id: 0,
            r#type: DISCORD_LOBBY_TYPE_PUBLIC,
            owner_id: 0,
            secret: [0; DISCORD_LOBBY_SECRET_LEN],
            capacity: 0,
            locked: false,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct DiscordImeUnderline {
    pub from: i32,
    pub to: i32,
    pub color: u32,
    pub background_color: u32,
    pub thick: bool,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct DiscordRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DiscordFileStat {
    pub filename: [c_char; 260],
    pub size: u64,
    pub last_modified: u64,
}

impl Default for DiscordFileStat {
    fn default() -> Self {
        Self {
            filename: [0; 260],
            size: 0,
            last_modified: 0,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct DiscordEntitlement {
    pub id: DiscordSnowflake,
    pub r#type: i32,
    pub sku_id: DiscordSnowflake,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct DiscordSkuPrice {
    pub amount: u32,
    pub currency: [c_char; 16],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DiscordSku {
    pub id: DiscordSnowflake,
    pub r#type: i32,
    pub name: [c_char; 256],
    pub price: DiscordSkuPrice,
}

impl Default for DiscordSku {
    fn default() -> Self {
        Self {
            id: 0,
            r#type: 0,
            name: [0; 256],
            price: DiscordSkuPrice::default(),
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DiscordInputMode {
    pub r#type: i32,
    pub shortcut: [c_char; 256],
}

impl Default for DiscordInputMode {
    fn default() -> Self {
        Self {
            r#type: DISCORD_INPUT_MODE_VOICE_ACTIVITY,
            shortcut: [0; 256],
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DiscordUserAchievement {
    pub user_id: DiscordSnowflake,
    pub achievement_id: DiscordSnowflake,
    pub percent_complete: u8,
    pub unlocked_at: [c_char; 64],
}

impl Default for DiscordUserAchievement {
    fn default() -> Self {
        Self {
            user_id: 0,
            achievement_id: 0,
            percent_complete: 0,
            unlocked_at: [0; 64],
        }
    }
}

// ---- Transaction & Query Interfaces ----

#[repr(C)]
pub struct IDiscordLobbyTransaction {
    pub set_type: unsafe extern "system" fn(*mut IDiscordLobbyTransaction, i32) -> i32,
    pub set_owner: unsafe extern "system" fn(*mut IDiscordLobbyTransaction, DiscordUserId) -> i32,
    pub set_capacity: unsafe extern "system" fn(*mut IDiscordLobbyTransaction, u32) -> i32,
    pub set_metadata: unsafe extern "system" fn(
        *mut IDiscordLobbyTransaction,
        *const c_char,
        *const c_char,
    ) -> i32,
    pub delete_metadata:
        unsafe extern "system" fn(*mut IDiscordLobbyTransaction, *const c_char) -> i32,
    pub set_locked: unsafe extern "system" fn(*mut IDiscordLobbyTransaction, bool) -> i32,
}

#[repr(C)]
pub struct IDiscordLobbyMemberTransaction {
    pub set_metadata: unsafe extern "system" fn(
        *mut IDiscordLobbyMemberTransaction,
        *const c_char,
        *const c_char,
    ) -> i32,
    pub delete_metadata:
        unsafe extern "system" fn(*mut IDiscordLobbyMemberTransaction, *const c_char) -> i32,
}

#[repr(C)]
pub struct IDiscordLobbySearchQuery {
    pub filter: unsafe extern "system" fn(
        *mut IDiscordLobbySearchQuery,
        *const c_char,
        i32,
        i32,
        *const c_char,
    ) -> i32,
    pub sort: unsafe extern "system" fn(
        *mut IDiscordLobbySearchQuery,
        *const c_char,
        i32,
        *const c_char,
    ) -> i32,
    pub limit: unsafe extern "system" fn(*mut IDiscordLobbySearchQuery, u32) -> i32,
    pub distance: unsafe extern "system" fn(*mut IDiscordLobbySearchQuery, i32) -> i32,
}

// ---- Event Tables ----

#[repr(C)]
#[derive(Clone, Copy)]
pub struct IDiscordUserEvents {
    pub on_current_user_update: Option<unsafe extern "system" fn(*mut c_void)>,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct IDiscordActivityEvents {
    pub on_activity_join: Option<unsafe extern "system" fn(*mut c_void, *const c_char)>,
    pub on_activity_spectate: Option<unsafe extern "system" fn(*mut c_void, *const c_char)>,
    pub on_activity_join_request: Option<unsafe extern "system" fn(*mut c_void, *mut DiscordUser)>,
    pub on_activity_invite:
        Option<unsafe extern "system" fn(*mut c_void, i32, *mut DiscordUser, *mut c_void)>,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct IDiscordRelationshipEvents {
    pub on_refresh: Option<unsafe extern "system" fn(*mut c_void)>,
    pub on_relationship_update: Option<unsafe extern "system" fn(*mut c_void, *mut c_void)>,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct IDiscordLobbyEvents {
    pub on_lobby_update: Option<unsafe extern "system" fn(*mut c_void, i64)>,
    pub on_lobby_delete: Option<unsafe extern "system" fn(*mut c_void, i64, u32)>,
    pub on_member_connect: Option<unsafe extern "system" fn(*mut c_void, i64, i64)>,
    pub on_member_update: Option<unsafe extern "system" fn(*mut c_void, i64, i64)>,
    pub on_member_disconnect: Option<unsafe extern "system" fn(*mut c_void, i64, i64)>,
    pub on_lobby_message: Option<unsafe extern "system" fn(*mut c_void, i64, i64, *mut u8, u32)>,
    pub on_speaking: Option<unsafe extern "system" fn(*mut c_void, i64, i64, bool)>,
    pub on_network_message:
        Option<unsafe extern "system" fn(*mut c_void, i64, i64, u8, *mut u8, u32)>,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct IDiscordNetworkEvents {
    pub on_message: Option<
        unsafe extern "system" fn(
            *mut c_void,
            DiscordNetworkPeerId,
            DiscordNetworkChannelId,
            *mut u8,
            u32,
        ),
    >,
    pub on_route_update: Option<unsafe extern "system" fn(*mut c_void, *const c_char)>,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct IDiscordOverlayEvents {
    pub on_toggle: Option<unsafe extern "system" fn(*mut c_void, bool)>,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct IDiscordStoreEvents {
    pub on_entitlement_create:
        Option<unsafe extern "system" fn(*mut c_void, *mut DiscordEntitlement)>,
    pub on_entitlement_delete:
        Option<unsafe extern "system" fn(*mut c_void, *mut DiscordEntitlement)>,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct IDiscordVoiceEvents {
    pub on_settings_update: Option<unsafe extern "system" fn(*mut c_void)>,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct IDiscordAchievementEvents {
    pub on_user_achievement_update:
        Option<unsafe extern "system" fn(*mut c_void, *mut DiscordUserAchievement)>,
}

// ---- Manager Tables ----

pub type ResultCallback = Option<unsafe extern "system" fn(*mut c_void, i32)>;
pub type UserCallback = Option<unsafe extern "system" fn(*mut c_void, i32, *mut DiscordUser)>;
pub type LobbyCallback = Option<unsafe extern "system" fn(*mut c_void, i32, *mut DiscordLobby)>;
pub type OAuth2Callback =
    Option<unsafe extern "system" fn(*mut c_void, i32, *mut DiscordOAuth2Token)>;
pub type TicketCallback = Option<unsafe extern "system" fn(*mut c_void, i32, *const c_char)>;
pub type ImageCallback = Option<unsafe extern "system" fn(*mut c_void, i32, DiscordImageHandle)>;
pub type ReadAsyncCallback = Option<unsafe extern "system" fn(*mut c_void, i32, *mut u8, u32)>;
pub type LogHookFn = Option<unsafe extern "system" fn(*mut c_void, i32, *const c_char)>;
pub type RelationshipFilterFn = Option<unsafe extern "system" fn(*mut c_void, *mut c_void) -> bool>;

#[repr(C)]
pub struct IDiscordApplicationManager {
    pub validate_or_exit:
        unsafe extern "system" fn(*mut IDiscordApplicationManager, *mut c_void, ResultCallback),
    pub get_current_locale: unsafe extern "system" fn(*mut IDiscordApplicationManager, *mut c_char),
    pub get_current_branch: unsafe extern "system" fn(*mut IDiscordApplicationManager, *mut c_char),
    pub get_oauth2_token:
        unsafe extern "system" fn(*mut IDiscordApplicationManager, *mut c_void, OAuth2Callback),
    pub get_ticket:
        unsafe extern "system" fn(*mut IDiscordApplicationManager, *mut c_void, TicketCallback),
}

#[repr(C)]
pub struct IDiscordUserManager {
    pub get_current_user:
        unsafe extern "system" fn(*mut IDiscordUserManager, *mut DiscordUser) -> i32,
    pub get_user: unsafe extern "system" fn(
        *mut IDiscordUserManager,
        DiscordUserId,
        *mut c_void,
        UserCallback,
    ),
    pub get_current_user_premium_type:
        unsafe extern "system" fn(*mut IDiscordUserManager, *mut i32) -> i32,
    pub current_user_has_flag:
        unsafe extern "system" fn(*mut IDiscordUserManager, i32, *mut bool) -> i32,
}

#[repr(C)]
pub struct IDiscordImageManager {
    pub fetch: unsafe extern "system" fn(
        *mut IDiscordImageManager,
        DiscordImageHandle,
        bool,
        *mut c_void,
        ImageCallback,
    ),
    pub get_dimensions: unsafe extern "system" fn(
        *mut IDiscordImageManager,
        DiscordImageHandle,
        *mut DiscordImageDimensions,
    ) -> i32,
    pub get_data: unsafe extern "system" fn(
        *mut IDiscordImageManager,
        DiscordImageHandle,
        *mut u8,
        u32,
    ) -> i32,
}

#[repr(C)]
pub struct IDiscordActivityManager {
    pub register_command:
        unsafe extern "system" fn(*mut IDiscordActivityManager, *const c_char) -> i32,
    pub register_steam: unsafe extern "system" fn(*mut IDiscordActivityManager, u32) -> i32,
    pub update_activity: unsafe extern "system" fn(
        *mut IDiscordActivityManager,
        *mut c_void,
        *mut c_void,
        ResultCallback,
    ),
    pub clear_activity:
        unsafe extern "system" fn(*mut IDiscordActivityManager, *mut c_void, ResultCallback),
    pub send_request_reply: unsafe extern "system" fn(
        *mut IDiscordActivityManager,
        DiscordUserId,
        i32,
        *mut c_void,
        ResultCallback,
    ),
    pub send_invite: unsafe extern "system" fn(
        *mut IDiscordActivityManager,
        DiscordUserId,
        i32,
        *const c_char,
        *mut c_void,
        ResultCallback,
    ),
    pub accept_invite: unsafe extern "system" fn(
        *mut IDiscordActivityManager,
        DiscordUserId,
        *mut c_void,
        ResultCallback,
    ),
}

#[repr(C)]
pub struct IDiscordRelationshipManager {
    pub filter: unsafe extern "system" fn(
        *mut IDiscordRelationshipManager,
        *mut c_void,
        RelationshipFilterFn,
    ),
    pub count: unsafe extern "system" fn(*mut IDiscordRelationshipManager, *mut i32) -> i32,
    pub get: unsafe extern "system" fn(
        *mut IDiscordRelationshipManager,
        DiscordUserId,
        *mut c_void,
    ) -> i32,
    pub get_at:
        unsafe extern "system" fn(*mut IDiscordRelationshipManager, u32, *mut c_void) -> i32,
}

#[repr(C)]
pub struct IDiscordLobbyManager {
    pub get_lobby_create_transaction: unsafe extern "system" fn(
        *mut IDiscordLobbyManager,
        *mut *mut IDiscordLobbyTransaction,
    ) -> i32,
    pub get_lobby_update_transaction: unsafe extern "system" fn(
        *mut IDiscordLobbyManager,
        DiscordLobbyId,
        *mut *mut IDiscordLobbyTransaction,
    ) -> i32,
    pub get_member_update_transaction: unsafe extern "system" fn(
        *mut IDiscordLobbyManager,
        DiscordLobbyId,
        DiscordUserId,
        *mut *mut IDiscordLobbyMemberTransaction,
    ) -> i32,
    pub create_lobby: unsafe extern "system" fn(
        *mut IDiscordLobbyManager,
        *mut IDiscordLobbyTransaction,
        *mut c_void,
        LobbyCallback,
    ),
    pub update_lobby: unsafe extern "system" fn(
        *mut IDiscordLobbyManager,
        DiscordLobbyId,
        *mut IDiscordLobbyTransaction,
        *mut c_void,
        ResultCallback,
    ),
    pub delete_lobby: unsafe extern "system" fn(
        *mut IDiscordLobbyManager,
        DiscordLobbyId,
        *mut c_void,
        ResultCallback,
    ),
    pub connect_lobby: unsafe extern "system" fn(
        *mut IDiscordLobbyManager,
        DiscordLobbyId,
        *const c_char,
        *mut c_void,
        LobbyCallback,
    ),
    pub connect_lobby_with_activity_secret: unsafe extern "system" fn(
        *mut IDiscordLobbyManager,
        *const c_char,
        *mut c_void,
        LobbyCallback,
    ),
    pub disconnect_lobby: unsafe extern "system" fn(
        *mut IDiscordLobbyManager,
        DiscordLobbyId,
        *mut c_void,
        ResultCallback,
    ),
    pub get_lobby: unsafe extern "system" fn(
        *mut IDiscordLobbyManager,
        DiscordLobbyId,
        *mut DiscordLobby,
    ) -> i32,
    pub get_lobby_activity_secret:
        unsafe extern "system" fn(*mut IDiscordLobbyManager, DiscordLobbyId, *mut c_char) -> i32,
    pub get_lobby_metadata_value: unsafe extern "system" fn(
        *mut IDiscordLobbyManager,
        DiscordLobbyId,
        *const c_char,
        *mut c_char,
    ) -> i32,
    pub get_lobby_metadata_key: unsafe extern "system" fn(
        *mut IDiscordLobbyManager,
        DiscordLobbyId,
        i32,
        *mut c_char,
    ) -> i32,
    pub lobby_metadata_count:
        unsafe extern "system" fn(*mut IDiscordLobbyManager, DiscordLobbyId, *mut i32) -> i32,
    pub member_count:
        unsafe extern "system" fn(*mut IDiscordLobbyManager, DiscordLobbyId, *mut i32) -> i32,
    pub get_member_user_id: unsafe extern "system" fn(
        *mut IDiscordLobbyManager,
        DiscordLobbyId,
        i32,
        *mut DiscordUserId,
    ) -> i32,
    pub get_member_user: unsafe extern "system" fn(
        *mut IDiscordLobbyManager,
        DiscordLobbyId,
        DiscordUserId,
        *mut DiscordUser,
    ) -> i32,
    pub get_member_metadata_value: unsafe extern "system" fn(
        *mut IDiscordLobbyManager,
        DiscordLobbyId,
        DiscordUserId,
        *const c_char,
        *mut c_char,
    ) -> i32,
    pub get_member_metadata_key: unsafe extern "system" fn(
        *mut IDiscordLobbyManager,
        DiscordLobbyId,
        DiscordUserId,
        i32,
        *mut c_char,
    ) -> i32,
    pub member_metadata_count: unsafe extern "system" fn(
        *mut IDiscordLobbyManager,
        DiscordLobbyId,
        DiscordUserId,
        *mut i32,
    ) -> i32,
    pub update_member: unsafe extern "system" fn(
        *mut IDiscordLobbyManager,
        DiscordLobbyId,
        DiscordUserId,
        *mut IDiscordLobbyMemberTransaction,
        *mut c_void,
        ResultCallback,
    ),
    pub send_lobby_message: unsafe extern "system" fn(
        *mut IDiscordLobbyManager,
        DiscordLobbyId,
        *mut u8,
        u32,
        *mut c_void,
        ResultCallback,
    ),
    pub get_search_query: unsafe extern "system" fn(
        *mut IDiscordLobbyManager,
        *mut *mut IDiscordLobbySearchQuery,
    ) -> i32,
    pub search: unsafe extern "system" fn(
        *mut IDiscordLobbyManager,
        *mut IDiscordLobbySearchQuery,
        *mut c_void,
        ResultCallback,
    ),
    pub lobby_count: unsafe extern "system" fn(*mut IDiscordLobbyManager, *mut i32),
    pub get_lobby_id:
        unsafe extern "system" fn(*mut IDiscordLobbyManager, i32, *mut DiscordLobbyId) -> i32,
    pub connect_voice: unsafe extern "system" fn(
        *mut IDiscordLobbyManager,
        DiscordLobbyId,
        *mut c_void,
        ResultCallback,
    ),
    pub disconnect_voice: unsafe extern "system" fn(
        *mut IDiscordLobbyManager,
        DiscordLobbyId,
        *mut c_void,
        ResultCallback,
    ),
    pub connect_network:
        unsafe extern "system" fn(*mut IDiscordLobbyManager, DiscordLobbyId) -> i32,
    pub disconnect_network:
        unsafe extern "system" fn(*mut IDiscordLobbyManager, DiscordLobbyId) -> i32,
    pub flush_network: unsafe extern "system" fn(*mut IDiscordLobbyManager) -> i32,
    pub open_network_channel:
        unsafe extern "system" fn(*mut IDiscordLobbyManager, DiscordLobbyId, u8, bool) -> i32,
    pub send_network_message: unsafe extern "system" fn(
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
    pub get_peer_id:
        unsafe extern "system" fn(*mut IDiscordNetworkManager, *mut DiscordNetworkPeerId),
    pub flush: unsafe extern "system" fn(*mut IDiscordNetworkManager) -> i32,
    pub open_peer: unsafe extern "system" fn(
        *mut IDiscordNetworkManager,
        DiscordNetworkPeerId,
        *const c_char,
    ) -> i32,
    pub update_peer: unsafe extern "system" fn(
        *mut IDiscordNetworkManager,
        DiscordNetworkPeerId,
        *const c_char,
    ) -> i32,
    pub close_peer:
        unsafe extern "system" fn(*mut IDiscordNetworkManager, DiscordNetworkPeerId) -> i32,
    pub open_channel: unsafe extern "system" fn(
        *mut IDiscordNetworkManager,
        DiscordNetworkPeerId,
        DiscordNetworkChannelId,
        bool,
    ) -> i32,
    pub close_channel: unsafe extern "system" fn(
        *mut IDiscordNetworkManager,
        DiscordNetworkPeerId,
        DiscordNetworkChannelId,
    ) -> i32,
    pub send_message: unsafe extern "system" fn(
        *mut IDiscordNetworkManager,
        DiscordNetworkPeerId,
        DiscordNetworkChannelId,
        *mut u8,
        u32,
    ) -> i32,
}

#[repr(C)]
pub struct IDiscordOverlayManager {
    pub is_enabled: unsafe extern "system" fn(*mut IDiscordOverlayManager, *mut bool),
    pub is_locked: unsafe extern "system" fn(*mut IDiscordOverlayManager, *mut bool),
    pub set_locked:
        unsafe extern "system" fn(*mut IDiscordOverlayManager, bool, *mut c_void, ResultCallback),
    pub open_activity_invite:
        unsafe extern "system" fn(*mut IDiscordOverlayManager, i32, *mut c_void, ResultCallback),
    pub open_guild_invite: unsafe extern "system" fn(
        *mut IDiscordOverlayManager,
        *const c_char,
        *mut c_void,
        ResultCallback,
    ),
    pub open_voice_settings:
        unsafe extern "system" fn(*mut IDiscordOverlayManager, *mut c_void, ResultCallback),
    // v3 (OVERLAY_MANAGER_VERSION 2) drawing & IME slots appended at the end; v1 callers ignore them.
    pub init_drawing_dxgi:
        unsafe extern "system" fn(*mut IDiscordOverlayManager, *mut c_void, bool) -> i32,
    pub on_present: unsafe extern "system" fn(*mut IDiscordOverlayManager),
    pub forward_message: unsafe extern "system" fn(*mut IDiscordOverlayManager, *mut c_void),
    pub key_event: unsafe extern "system" fn(*mut IDiscordOverlayManager, bool, *const c_char, i32),
    pub char_event: unsafe extern "system" fn(*mut IDiscordOverlayManager, *const c_char),
    pub mouse_button_event:
        unsafe extern "system" fn(*mut IDiscordOverlayManager, u8, i32, i32, i32, i32),
    pub mouse_motion_event: unsafe extern "system" fn(*mut IDiscordOverlayManager, i32, i32),
    pub ime_commit_text: unsafe extern "system" fn(*mut IDiscordOverlayManager, *const c_char),
    pub ime_set_composition: unsafe extern "system" fn(
        *mut IDiscordOverlayManager,
        *const c_char,
        *mut DiscordImeUnderline,
        u32,
        i32,
        i32,
    ),
    pub ime_cancel_composition: unsafe extern "system" fn(*mut IDiscordOverlayManager),
    pub set_ime_composition_range_callback: unsafe extern "system" fn(
        *mut IDiscordOverlayManager,
        *mut c_void,
        Option<unsafe extern "system" fn(*mut c_void, i32, i32, *mut DiscordRect, u32)>,
    ),
    pub set_ime_selection_bounds_callback: unsafe extern "system" fn(
        *mut IDiscordOverlayManager,
        *mut c_void,
        Option<unsafe extern "system" fn(*mut c_void, DiscordRect, DiscordRect, bool)>,
    ),
    pub is_point_inside_click_zone:
        unsafe extern "system" fn(*mut IDiscordOverlayManager, i32, i32) -> bool,
}

#[repr(C)]
pub struct IDiscordStorageManager {
    pub read: unsafe extern "system" fn(
        *mut IDiscordStorageManager,
        *const c_char,
        *mut u8,
        u32,
        *mut u32,
    ) -> i32,
    pub read_async: unsafe extern "system" fn(
        *mut IDiscordStorageManager,
        *const c_char,
        *mut c_void,
        ReadAsyncCallback,
    ),
    pub read_async_partial: unsafe extern "system" fn(
        *mut IDiscordStorageManager,
        *const c_char,
        u64,
        u64,
        *mut c_void,
        ReadAsyncCallback,
    ),
    pub write:
        unsafe extern "system" fn(*mut IDiscordStorageManager, *const c_char, *mut u8, u32) -> i32,
    pub write_async: unsafe extern "system" fn(
        *mut IDiscordStorageManager,
        *const c_char,
        *mut u8,
        u32,
        *mut c_void,
        ResultCallback,
    ),
    pub delete_: unsafe extern "system" fn(*mut IDiscordStorageManager, *const c_char) -> i32,
    pub exists:
        unsafe extern "system" fn(*mut IDiscordStorageManager, *const c_char, *mut bool) -> i32,
    pub count: unsafe extern "system" fn(*mut IDiscordStorageManager, *mut i32),
    pub stat: unsafe extern "system" fn(
        *mut IDiscordStorageManager,
        *const c_char,
        *mut DiscordFileStat,
    ) -> i32,
    pub stat_at:
        unsafe extern "system" fn(*mut IDiscordStorageManager, i32, *mut DiscordFileStat) -> i32,
    pub get_path: unsafe extern "system" fn(*mut IDiscordStorageManager, *mut c_char) -> i32,
}

#[repr(C)]
pub struct IDiscordStoreManager {
    pub fetch_skus:
        unsafe extern "system" fn(*mut IDiscordStoreManager, *mut c_void, ResultCallback),
    pub count_skus: unsafe extern "system" fn(*mut IDiscordStoreManager, *mut i32),
    pub get_sku: unsafe extern "system" fn(
        *mut IDiscordStoreManager,
        DiscordSnowflake,
        *mut DiscordSku,
    ) -> i32,
    pub get_sku_at:
        unsafe extern "system" fn(*mut IDiscordStoreManager, i32, *mut DiscordSku) -> i32,
    pub fetch_entitlements:
        unsafe extern "system" fn(*mut IDiscordStoreManager, *mut c_void, ResultCallback),
    pub count_entitlements: unsafe extern "system" fn(*mut IDiscordStoreManager, *mut i32),
    pub get_entitlement: unsafe extern "system" fn(
        *mut IDiscordStoreManager,
        DiscordSnowflake,
        *mut DiscordEntitlement,
    ) -> i32,
    pub get_entitlement_at:
        unsafe extern "system" fn(*mut IDiscordStoreManager, i32, *mut DiscordEntitlement) -> i32,
    pub has_sku_entitlement:
        unsafe extern "system" fn(*mut IDiscordStoreManager, DiscordSnowflake, *mut bool) -> i32,
    pub start_purchase: unsafe extern "system" fn(
        *mut IDiscordStoreManager,
        DiscordSnowflake,
        *mut c_void,
        ResultCallback,
    ),
}

#[repr(C)]
pub struct IDiscordVoiceManager {
    pub get_input_mode:
        unsafe extern "system" fn(*mut IDiscordVoiceManager, *mut DiscordInputMode) -> i32,
    pub set_input_mode: unsafe extern "system" fn(
        *mut IDiscordVoiceManager,
        DiscordInputMode,
        *mut c_void,
        ResultCallback,
    ),
    pub is_self_mute: unsafe extern "system" fn(*mut IDiscordVoiceManager, *mut bool) -> i32,
    pub set_self_mute: unsafe extern "system" fn(*mut IDiscordVoiceManager, bool) -> i32,
    pub is_self_deaf: unsafe extern "system" fn(*mut IDiscordVoiceManager, *mut bool) -> i32,
    pub set_self_deaf: unsafe extern "system" fn(*mut IDiscordVoiceManager, bool) -> i32,
    pub is_local_mute:
        unsafe extern "system" fn(*mut IDiscordVoiceManager, DiscordSnowflake, *mut bool) -> i32,
    pub set_local_mute:
        unsafe extern "system" fn(*mut IDiscordVoiceManager, DiscordSnowflake, bool) -> i32,
    pub get_local_volume:
        unsafe extern "system" fn(*mut IDiscordVoiceManager, DiscordSnowflake, *mut u8) -> i32,
    pub set_local_volume:
        unsafe extern "system" fn(*mut IDiscordVoiceManager, DiscordSnowflake, u8) -> i32,
}

#[repr(C)]
pub struct IDiscordAchievementManager {
    pub set_user_achievement: unsafe extern "system" fn(
        *mut IDiscordAchievementManager,
        DiscordSnowflake,
        u8,
        *mut c_void,
        ResultCallback,
    ),
    pub fetch_user_achievements:
        unsafe extern "system" fn(*mut IDiscordAchievementManager, *mut c_void, ResultCallback),
    pub count_user_achievements:
        unsafe extern "system" fn(*mut IDiscordAchievementManager, *mut i32),
    pub get_user_achievement: unsafe extern "system" fn(
        *mut IDiscordAchievementManager,
        DiscordSnowflake,
        *mut DiscordUserAchievement,
    ) -> i32,
    pub get_user_achievement_at: unsafe extern "system" fn(
        *mut IDiscordAchievementManager,
        i32,
        *mut DiscordUserAchievement,
    ) -> i32,
}

#[repr(C)]
pub struct IDiscordCore {
    pub destroy: unsafe extern "system" fn(*mut IDiscordCore),
    pub run_callbacks: unsafe extern "system" fn(*mut IDiscordCore) -> i32,
    pub set_log_hook: unsafe extern "system" fn(*mut IDiscordCore, i32, *mut c_void, LogHookFn),
    pub get_application_manager:
        unsafe extern "system" fn(*mut IDiscordCore) -> *mut IDiscordApplicationManager,
    pub get_user_manager: unsafe extern "system" fn(*mut IDiscordCore) -> *mut IDiscordUserManager,
    pub get_image_manager:
        unsafe extern "system" fn(*mut IDiscordCore) -> *mut IDiscordImageManager,
    pub get_activity_manager:
        unsafe extern "system" fn(*mut IDiscordCore) -> *mut IDiscordActivityManager,
    pub get_relationship_manager:
        unsafe extern "system" fn(*mut IDiscordCore) -> *mut IDiscordRelationshipManager,
    pub get_lobby_manager:
        unsafe extern "system" fn(*mut IDiscordCore) -> *mut IDiscordLobbyManager,
    pub get_network_manager:
        unsafe extern "system" fn(*mut IDiscordCore) -> *mut IDiscordNetworkManager,
    pub get_overlay_manager:
        unsafe extern "system" fn(*mut IDiscordCore) -> *mut IDiscordOverlayManager,
    pub get_storage_manager:
        unsafe extern "system" fn(*mut IDiscordCore) -> *mut IDiscordStorageManager,
    pub get_store_manager:
        unsafe extern "system" fn(*mut IDiscordCore) -> *mut IDiscordStoreManager,
    pub get_voice_manager:
        unsafe extern "system" fn(*mut IDiscordCore) -> *mut IDiscordVoiceManager,
    pub get_achievement_manager:
        unsafe extern "system" fn(*mut IDiscordCore) -> *mut IDiscordAchievementManager,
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
