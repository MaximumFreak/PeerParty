//! C ABI types, constants, and function-pointer tables for the Discord Game SDK
//! (`discord_game_sdk.h`, versions 2 and 3).
//!
//! All SDK functions and callbacks use the C calling convention (`__cdecl` on x86
//! Windows, Win64 on x86_64 Windows, SysV on non-Windows), i.e. Rust's `extern "C"`.

#![expect(dead_code, reason = "mirrors vendor C ABI declarations")]

use std::ffi::{c_char, c_void};

mod managers;
pub use managers::{
    DiscordCreateParams, IDiscordAchievementManager, IDiscordActivityManager,
    IDiscordApplicationManager, IDiscordCore, IDiscordImageManager, IDiscordLobbyManager,
    IDiscordNetworkManager, IDiscordOverlayManager, IDiscordRelationshipManager,
    IDiscordStorageManager, IDiscordStoreManager, IDiscordUserManager, IDiscordVoiceManager,
    ImageCallback, LobbyCallback, LogHookFn, OAuth2Callback, ReadAsyncCallback,
    RelationshipFilterFn, ResultCallback, TicketCallback, UserCallback,
};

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
    pub set_type: unsafe extern "C" fn(*mut IDiscordLobbyTransaction, i32) -> i32,
    pub set_owner: unsafe extern "C" fn(*mut IDiscordLobbyTransaction, DiscordUserId) -> i32,
    pub set_capacity: unsafe extern "C" fn(*mut IDiscordLobbyTransaction, u32) -> i32,
    pub set_metadata:
        unsafe extern "C" fn(*mut IDiscordLobbyTransaction, *const c_char, *const c_char) -> i32,
    pub delete_metadata: unsafe extern "C" fn(*mut IDiscordLobbyTransaction, *const c_char) -> i32,
    pub set_locked: unsafe extern "C" fn(*mut IDiscordLobbyTransaction, bool) -> i32,
}

#[repr(C)]
pub struct IDiscordLobbyMemberTransaction {
    pub set_metadata: unsafe extern "C" fn(
        *mut IDiscordLobbyMemberTransaction,
        *const c_char,
        *const c_char,
    ) -> i32,
    pub delete_metadata:
        unsafe extern "C" fn(*mut IDiscordLobbyMemberTransaction, *const c_char) -> i32,
}

#[repr(C)]
pub struct IDiscordLobbySearchQuery {
    pub filter: unsafe extern "C" fn(
        *mut IDiscordLobbySearchQuery,
        *const c_char,
        i32,
        i32,
        *const c_char,
    ) -> i32,
    pub sort: unsafe extern "C" fn(
        *mut IDiscordLobbySearchQuery,
        *const c_char,
        i32,
        *const c_char,
    ) -> i32,
    pub limit: unsafe extern "C" fn(*mut IDiscordLobbySearchQuery, u32) -> i32,
    pub distance: unsafe extern "C" fn(*mut IDiscordLobbySearchQuery, i32) -> i32,
}

// ---- Event Tables ----

#[repr(C)]
#[derive(Clone, Copy)]
pub struct IDiscordUserEvents {
    pub on_current_user_update: Option<unsafe extern "C" fn(*mut c_void)>,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct IDiscordActivityEvents {
    pub on_activity_join: Option<unsafe extern "C" fn(*mut c_void, *const c_char)>,
    pub on_activity_spectate: Option<unsafe extern "C" fn(*mut c_void, *const c_char)>,
    pub on_activity_join_request: Option<unsafe extern "C" fn(*mut c_void, *mut DiscordUser)>,
    pub on_activity_invite:
        Option<unsafe extern "C" fn(*mut c_void, i32, *mut DiscordUser, *mut c_void)>,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct IDiscordRelationshipEvents {
    pub on_refresh: Option<unsafe extern "C" fn(*mut c_void)>,
    pub on_relationship_update: Option<unsafe extern "C" fn(*mut c_void, *mut c_void)>,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct IDiscordLobbyEvents {
    pub on_lobby_update: Option<unsafe extern "C" fn(*mut c_void, i64)>,
    pub on_lobby_delete: Option<unsafe extern "C" fn(*mut c_void, i64, u32)>,
    pub on_member_connect: Option<unsafe extern "C" fn(*mut c_void, i64, i64)>,
    pub on_member_update: Option<unsafe extern "C" fn(*mut c_void, i64, i64)>,
    pub on_member_disconnect: Option<unsafe extern "C" fn(*mut c_void, i64, i64)>,
    pub on_lobby_message: Option<unsafe extern "C" fn(*mut c_void, i64, i64, *mut u8, u32)>,
    pub on_speaking: Option<unsafe extern "C" fn(*mut c_void, i64, i64, bool)>,
    pub on_network_message: Option<unsafe extern "C" fn(*mut c_void, i64, i64, u8, *mut u8, u32)>,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct IDiscordNetworkEvents {
    pub on_message: Option<
        unsafe extern "C" fn(
            *mut c_void,
            DiscordNetworkPeerId,
            DiscordNetworkChannelId,
            *mut u8,
            u32,
        ),
    >,
    pub on_route_update: Option<unsafe extern "C" fn(*mut c_void, *const c_char)>,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct IDiscordOverlayEvents {
    pub on_toggle: Option<unsafe extern "C" fn(*mut c_void, bool)>,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct IDiscordStoreEvents {
    pub on_entitlement_create: Option<unsafe extern "C" fn(*mut c_void, *mut DiscordEntitlement)>,
    pub on_entitlement_delete: Option<unsafe extern "C" fn(*mut c_void, *mut DiscordEntitlement)>,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct IDiscordVoiceEvents {
    pub on_settings_update: Option<unsafe extern "C" fn(*mut c_void)>,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct IDiscordAchievementEvents {
    pub on_user_achievement_update:
        Option<unsafe extern "C" fn(*mut c_void, *mut DiscordUserAchievement)>,
}
