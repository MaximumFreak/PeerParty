//! C ABI types, constants, callback signatures, and allocation helpers for the
//! Discord Social SDK (`discord_partner_sdk.dll`, `cdiscord.h`).
//!
//! All exports use the C calling convention (`extern "C"`). Handle types are
//! single-pointer opaque structs (`struct { void* opaque; }`), except
//! `Discord_Call`, which is `struct { void* opaque[3]; }`.

#![expect(
    non_camel_case_types,
    dead_code,
    reason = "mirrors vendor C ABI declarations"
)]

use std::alloc::{Layout, alloc, dealloc};
use std::collections::{BTreeMap, HashMap};
use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};

use peerparty_core::sync::traced::Mutex;

// ---- Allocator bridge ----

type DiscordAllocFn = unsafe extern "C" fn(usize) -> *mut c_void;
type DiscordFreeFn = unsafe extern "C" fn(*mut c_void);

/// Real `Discord_Alloc` from `discord_partner_sdk.dll` when attached, so memory
/// returned in out-parameters (`Discord_String`, `Discord_*Span`, `Discord_Properties`)
/// can be freed safely by the DLL's own `Discord_Free` / `Discord_FreeProperties`.
static REAL_ALLOC: AtomicUsize = AtomicUsize::new(0);
static REAL_FREE: AtomicUsize = AtomicUsize::new(0);

/// Fallback allocation table used only in unit tests when no DLL is attached.
static FALLBACK_ALLOCS: std::sync::LazyLock<Mutex<HashMap<usize, Layout>>> =
    std::sync::LazyLock::new(|| Mutex::new("discord.social.alloc", HashMap::new()));

pub fn set_real_allocator(alloc_addr: usize, free_addr: usize) {
    REAL_ALLOC.store(alloc_addr, Ordering::Release);
    REAL_FREE.store(free_addr, Ordering::Release);
}

pub fn alloc_bytes(size: usize) -> *mut c_void {
    let real = REAL_ALLOC.load(Ordering::Acquire);
    if real != 0 {
        // SAFETY: `REAL_ALLOC` is populated once from `discord_partner_sdk.dll`'s `Discord_Alloc` export.
        let f: DiscordAllocFn = unsafe { std::mem::transmute(real) };
        // SAFETY: `f` is the vendor C allocator accepting a byte count.
        return unsafe { f(size) };
    }
    let actual = size.max(1);
    let Ok(layout) = Layout::from_size_align(actual, align_of::<usize>()) else {
        return std::ptr::null_mut();
    };
    // SAFETY: `actual >= 1`, so `layout` has non-zero size.
    let ptr = unsafe { alloc(layout) };
    if !ptr.is_null() {
        FALLBACK_ALLOCS.lock().insert(ptr as usize, layout);
    }
    ptr.cast()
}

pub fn free_bytes(ptr: *mut c_void) {
    if ptr.is_null() {
        return;
    }
    let real = REAL_FREE.load(Ordering::Acquire);
    if real != 0 {
        // SAFETY: `REAL_FREE` is populated once from `discord_partner_sdk.dll`'s `Discord_Free` export.
        let f: DiscordFreeFn = unsafe { std::mem::transmute(real) };
        // SAFETY: `ptr` is non-null and was allocated by `alloc_bytes`.
        unsafe { f(ptr) };
        return;
    }
    if let Some(layout) = FALLBACK_ALLOCS.lock().remove(&(ptr as usize)) {
        // SAFETY: `ptr` was allocated with `layout` via the fallback allocator and removed from the table.
        unsafe { dealloc(ptr.cast::<u8>(), layout) };
    }
}

#[cfg(test)]
pub fn free_properties_fallback(props: Discord_Properties) {
    if props.size > 0 {
        if !props.keys.is_null() {
            for i in 0..props.size {
                // SAFETY: `props.keys` points to `props.size` initialized `Discord_String` entries.
                let s = unsafe { *props.keys.add(i) };
                free_bytes(s.ptr.cast());
            }
            free_bytes(props.keys.cast());
        }
        if !props.values.is_null() {
            for i in 0..props.size {
                // SAFETY: `props.values` points to `props.size` initialized `Discord_String` entries.
                let s = unsafe { *props.values.add(i) };
                free_bytes(s.ptr.cast());
            }
            free_bytes(props.values.cast());
        }
    }
}

// ---- Core primitive C types ----

pub type Discord_FreeFn = Option<unsafe extern "C" fn(*mut c_void)>;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Discord_String {
    pub ptr: *mut u8,
    pub size: usize,
}

impl Default for Discord_String {
    fn default() -> Self {
        Self {
            ptr: std::ptr::null_mut(),
            size: 0,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Discord_Properties {
    pub size: usize,
    pub keys: *mut Discord_String,
    pub values: *mut Discord_String,
}

impl Default for Discord_Properties {
    fn default() -> Self {
        Self {
            size: 0,
            keys: std::ptr::null_mut(),
            values: std::ptr::null_mut(),
        }
    }
}

/// Reads a borrowed `Discord_String` into an owned Rust `String`.
pub fn read_string(s: Discord_String) -> String {
    if s.ptr.is_null() || s.size == 0 || s.size > 1_048_576 {
        return String::new();
    }
    if !crate::sys::read::readable(s.ptr as usize, s.size) {
        return String::new();
    }
    // SAFETY: `readable` confirmed `s.ptr..s.ptr+s.size` is mapped and readable.
    let slice = unsafe { std::slice::from_raw_parts(s.ptr, s.size) };
    String::from_utf8_lossy(slice).into_owned()
}

/// Reads an optional `Discord_String*` (`null` -> `None`).
///
/// # Safety
/// If `ptr` is non-null, it must point to a valid, initialized `Discord_String`.
pub unsafe fn read_opt_string(ptr: *const Discord_String) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: Caller guarantees non-null `ptr` is valid and initialized.
    Some(read_string(unsafe { *ptr }))
}

/// Allocates a `Discord_String` owned by the caller (freed with `Discord_Free`).
pub fn alloc_string(text: &str) -> Discord_String {
    let bytes = text.as_bytes();
    if bytes.is_empty() {
        return Discord_String::default();
    }
    let ptr = alloc_bytes(bytes.len()).cast::<u8>();
    if ptr.is_null() {
        return Discord_String::default();
    }
    // SAFETY: `ptr` is a freshly allocated buffer of `bytes.len()` bytes, non-overlapping with `bytes`.
    unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len()) };
    Discord_String {
        ptr,
        size: bytes.len(),
    }
}

/// Writes an allocated `Discord_String` to `out` if non-null.
///
/// # Safety
/// If `out` is non-null, it must be valid for writing a `Discord_String`.
pub unsafe fn write_string_out(out: *mut Discord_String, text: &str) {
    if !out.is_null() {
        // SAFETY: Caller guarantees non-null `out` is writable.
        unsafe { *out = alloc_string(text) };
    }
}

/// Writes an optional allocated `Discord_String` to `out` if both `text` is `Some` and `out` is non-null.
///
/// # Safety
/// If `out` is non-null, it must be valid for writing a `Discord_String`.
pub unsafe fn write_opt_string_out(out: *mut Discord_String, text: Option<&str>) -> bool {
    let Some(s) = text else {
        return false;
    };
    // SAFETY: Caller guarantees `out` validity for `write_string_out`.
    unsafe { write_string_out(out, s) };
    true
}

/// Borrows a Rust string slice as a `Discord_String` for passing into callbacks.
pub fn borrowed_string(text: &str) -> Discord_String {
    if text.is_empty() {
        return Discord_String::default();
    }
    Discord_String {
        ptr: text.as_ptr().cast_mut(),
        size: text.len(),
    }
}

/// Reads a `Discord_Properties` map into a `BTreeMap<String, String>`.
pub fn read_properties(props: Discord_Properties) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    if props.size == 0 || props.keys.is_null() || props.values.is_null() || props.size > 4096 {
        return map;
    }
    let Some(bytes) = props.size.checked_mul(size_of::<Discord_String>()) else {
        return map;
    };
    if !crate::sys::read::readable(props.keys as usize, bytes)
        || !crate::sys::read::readable(props.values as usize, bytes)
    {
        return map;
    }
    for i in 0..props.size {
        // SAFETY: `readable` confirmed `props.keys` spans at least `props.size` `Discord_String` entries.
        let k = read_string(unsafe { *props.keys.add(i) });
        // SAFETY: `readable` confirmed `props.values` spans at least `props.size` `Discord_String` entries.
        let v = read_string(unsafe { *props.values.add(i) });
        if !k.is_empty() {
            map.insert(k, v);
        }
    }
    map
}

/// Allocates a `Discord_Properties` owned by the caller (freed with `Discord_FreeProperties`).
pub fn alloc_properties(map: &BTreeMap<String, String>) -> Discord_Properties {
    let n = map.len();
    if n == 0 {
        return Discord_Properties::default();
    }
    let Some(bytes) = n.checked_mul(size_of::<Discord_String>()) else {
        return Discord_Properties::default();
    };
    let keys = alloc_bytes(bytes).cast::<Discord_String>();
    let values = alloc_bytes(bytes).cast::<Discord_String>();
    if keys.is_null() || values.is_null() {
        free_bytes(keys.cast());
        free_bytes(values.cast());
        return Discord_Properties::default();
    }
    for (i, (k, v)) in map.iter().enumerate() {
        // SAFETY: `keys` and `values` each have capacity for `n` `Discord_String` elements.
        unsafe {
            *keys.add(i) = alloc_string(k);
            *values.add(i) = alloc_string(v);
        }
    }
    Discord_Properties {
        size: n,
        keys,
        values,
    }
}

/// Writes an allocated `Discord_Properties` to `out` if non-null.
///
/// # Safety
/// If `out` is non-null, it must be valid for writing a `Discord_Properties`.
pub unsafe fn write_properties_out(out: *mut Discord_Properties, map: &BTreeMap<String, String>) {
    if !out.is_null() {
        // SAFETY: Caller guarantees non-null `out` is writable.
        unsafe { *out = alloc_properties(map) };
    }
}

/// Allocates a contiguous array of `T` via `alloc_bytes`, returning `(ptr, len)`.
pub fn alloc_span_raw<T: Copy>(items: &[T]) -> (*mut T, usize) {
    if items.is_empty() {
        return (std::ptr::null_mut(), 0);
    }
    let Some(byte_len) = items.len().checked_mul(size_of::<T>()) else {
        return (std::ptr::null_mut(), 0);
    };
    let ptr = alloc_bytes(byte_len).cast::<T>();
    if ptr.is_null() {
        return (std::ptr::null_mut(), 0);
    }
    // SAFETY: `ptr` is a freshly allocated buffer of `byte_len` bytes, non-overlapping with `items`.
    unsafe { std::ptr::copy_nonoverlapping(items.as_ptr(), ptr, items.len()) };
    (ptr, items.len())
}

// ---- RAII Callback wrapper ----

/// Holds an optional C callback function pointer, its `userData` pointer, and its
/// `userDataFree` destructor. Dropping frees `userData` via `userDataFree` automatically.
pub struct CallbackBox<F: Copy> {
    pub func: F,
    free: Discord_FreeFn,
    user_data: usize,
}

// SAFETY: C SDK callbacks and their user data are passed across the callback-pump thread boundary.
unsafe impl<F: Copy> Send for CallbackBox<F> {}
// SAFETY: C SDK callbacks and their user data are shared read-only across threads via `Arc`.
unsafe impl<F: Copy> Sync for CallbackBox<F> {}

impl<F: Copy> CallbackBox<F> {
    pub fn new(func: F, free: Discord_FreeFn, user_data: *mut c_void) -> Self {
        Self {
            func,
            free,
            user_data: user_data as usize,
        }
    }

    pub fn user_data(&self) -> *mut c_void {
        self.user_data as *mut c_void
    }
}

impl<F: Copy> Drop for CallbackBox<F> {
    fn drop(&mut self) {
        if let Some(free) = self.free
            && self.user_data != 0
        {
            // SAFETY: `free` is the caller-supplied destructor for `user_data`, invoked once on drop.
            unsafe { free(self.user_data as *mut c_void) };
            self.user_data = 0;
        }
    }
}

// ---- Enums (exact values from cdiscord.h) ----

pub const ACTIVITY_ACTION_INVALID: i32 = 0;
pub const ACTIVITY_ACTION_JOIN: i32 = 1;
pub const ACTIVITY_ACTION_JOIN_REQUEST: i32 = 5;

pub const ACTIVITY_PARTY_PRIVACY_PRIVATE: i32 = 0;
pub const ACTIVITY_PARTY_PRIVACY_PUBLIC: i32 = 1;

pub const ACTIVITY_TYPE_PLAYING: i32 = 0;

pub const ERROR_TYPE_NONE: i32 = 0;
pub const ERROR_TYPE_NETWORK_ERROR: i32 = 1;
pub const ERROR_TYPE_HTTP_ERROR: i32 = 2;
pub const ERROR_TYPE_CLIENT_NOT_READY: i32 = 3;
pub const ERROR_TYPE_DISABLED: i32 = 4;
pub const ERROR_TYPE_CLIENT_DESTROYED: i32 = 5;
pub const ERROR_TYPE_VALIDATION_ERROR: i32 = 6;
pub const ERROR_TYPE_ABORTED: i32 = 7;
pub const ERROR_TYPE_AUTHORIZATION_FAILED: i32 = 8;
pub const ERROR_TYPE_RPC_ERROR: i32 = 9;

pub const HTTP_STATUS_NONE: i32 = 0;
pub const HTTP_STATUS_OK: i32 = 200;
pub const HTTP_STATUS_NOT_FOUND: i32 = 404;

pub const CLIENT_STATUS_DISCONNECTED: i32 = 0;
pub const CLIENT_STATUS_CONNECTING: i32 = 1;
pub const CLIENT_STATUS_CONNECTED: i32 = 2;
pub const CLIENT_STATUS_READY: i32 = 3;
pub const CLIENT_STATUS_RECONNECTING: i32 = 4;
pub const CLIENT_STATUS_DISCONNECTING: i32 = 5;
pub const CLIENT_STATUS_HTTP_WAIT: i32 = 6;

pub const CLIENT_ERROR_NONE: i32 = 0;

pub const AUTH_TOKEN_USER: i32 = 0;
pub const AUTH_TOKEN_BEARER: i32 = 1;

pub const RELATIONSHIP_NONE: i32 = 0;
pub const RELATIONSHIP_FRIEND: i32 = 1;
pub const RELATIONSHIP_BLOCKED: i32 = 2;
pub const RELATIONSHIP_PENDING_INCOMING: i32 = 3;
pub const RELATIONSHIP_PENDING_OUTGOING: i32 = 4;

pub const RELATIONSHIP_GROUP_ONLINE_PLAYING_GAME: i32 = 0;
pub const RELATIONSHIP_GROUP_ONLINE_ELSEWHERE: i32 = 1;
pub const RELATIONSHIP_GROUP_OFFLINE: i32 = 2;

pub const STATUS_ONLINE: i32 = 0;
pub const STATUS_OFFLINE: i32 = 1;
pub const STATUS_BLOCKED: i32 = 2;
pub const STATUS_IDLE: i32 = 3;
pub const STATUS_DND: i32 = 4;
pub const STATUS_INVISIBLE: i32 = 5;
pub const STATUS_STREAMING: i32 = 6;
pub const STATUS_UNKNOWN: i32 = 7;

pub const CHANNEL_TYPE_GUILD_TEXT: i32 = 0;
pub const CHANNEL_TYPE_DM: i32 = 1;
pub const CHANNEL_TYPE_LOBBY: i32 = 17;

pub const AUDIO_MODE_UNINIT: i32 = 0;
pub const AUDIO_MODE_VAD: i32 = 1;
pub const AUDIO_MODE_PTT: i32 = 2;

pub const CALL_STATUS_DISCONNECTED: i32 = 0;
pub const CALL_STATUS_JOINING: i32 = 1;
pub const CALL_STATUS_CONNECTING: i32 = 2;
pub const CALL_STATUS_SIGNALING_CONNECTED: i32 = 3;
pub const CALL_STATUS_CONNECTED: i32 = 4;
pub const CALL_STATUS_RECONNECTING: i32 = 5;
pub const CALL_STATUS_DISCONNECTING: i32 = 6;

pub const CALL_ERROR_NONE: i32 = 0;

pub const VOICE_INPUT_MODE_VAD: i32 = 0;
pub const VOICE_INPUT_MODE_PTT: i32 = 1;

pub const AUTH_CHALLENGE_S256: i32 = 0;

// ---- Opaque handle structs ----

macro_rules! opaque_handle {
    ($($name:ident),* $(,)?) => {
        $(
            #[repr(C)]
            #[derive(Clone, Copy, Debug)]
            pub struct $name {
                pub opaque: *mut c_void,
            }

            impl Default for $name {
                fn default() -> Self {
                    Self {
                        opaque: std::ptr::null_mut(),
                    }
                }
            }
        )*
    };
}

opaque_handle!(
    Discord_ActivityInvite,
    Discord_ActivityAssets,
    Discord_ActivityTimestamps,
    Discord_ActivityParty,
    Discord_ActivitySecrets,
    Discord_ActivityButton,
    Discord_Activity,
    Discord_ClientResult,
    Discord_AuthorizationCodeChallenge,
    Discord_AuthorizationCodeVerifier,
    Discord_AuthorizationArgs,
    Discord_DeviceAuthorizationArgs,
    Discord_VoiceStateHandle,
    Discord_VADThresholdSettings,
    Discord_ChannelHandle,
    Discord_GuildMinimal,
    Discord_GuildChannel,
    Discord_LinkedLobby,
    Discord_LinkedChannel,
    Discord_RelationshipHandle,
    Discord_UserApplicationProfileHandle,
    Discord_UserHandle,
    Discord_LobbyMemberHandle,
    Discord_LobbyHandle,
    Discord_AdditionalContent,
    Discord_MessageHandle,
    Discord_AudioDevice,
    Discord_VoiceSettings,
    Discord_DiscordClientGuildVoiceMember,
    Discord_DiscordClientGuildVoiceSnapshot,
    Discord_UserMessageSummary,
    Discord_ClientCreateOptions,
    Discord_Client,
    Discord_CallInfoHandle,
);

/// `struct Discord_Call { void* opaque[3]; };`
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Discord_Call {
    pub opaque: [*mut c_void; 3],
}

impl Default for Discord_Call {
    fn default() -> Self {
        Self {
            opaque: [std::ptr::null_mut(); 3],
        }
    }
}

// ---- Span structs ----

macro_rules! define_span {
    ($($span:ident => $elem:ty),* $(,)?) => {
        $(
            #[repr(C)]
            #[derive(Clone, Copy, Debug)]
            pub struct $span {
                pub ptr: *mut $elem,
                pub size: usize,
            }

            impl Default for $span {
                fn default() -> Self {
                    Self {
                        ptr: std::ptr::null_mut(),
                        size: 0,
                    }
                }
            }
        )*
    };
}

define_span!(
    Discord_ActivityButtonSpan => Discord_ActivityButton,
    Discord_UInt64Span => u64,
    Discord_UserApplicationProfileHandleSpan => Discord_UserApplicationProfileHandle,
    Discord_LobbyMemberHandleSpan => Discord_LobbyMemberHandle,
    Discord_DiscordClientGuildVoiceMemberSpan => Discord_DiscordClientGuildVoiceMember,
    Discord_GuildChannelSpan => Discord_GuildChannel,
    Discord_CallSpan => Discord_Call,
    Discord_AudioDeviceSpan => Discord_AudioDevice,
    Discord_MessageHandleSpan => Discord_MessageHandle,
    Discord_UserMessageSummarySpan => Discord_UserMessageSummary,
    Discord_GuildMinimalSpan => Discord_GuildMinimal,
    Discord_RelationshipHandleSpan => Discord_RelationshipHandle,
    Discord_UserHandleSpan => Discord_UserHandle,
);

// ---- Callback function pointer typedefs ----

pub type CallOnVoiceStateChanged = Option<unsafe extern "C" fn(u64, *mut c_void)>;
pub type CallOnParticipantChanged = Option<unsafe extern "C" fn(u64, bool, *mut c_void)>;
pub type CallOnSpeakingStatusChanged = Option<unsafe extern "C" fn(u64, bool, *mut c_void)>;
pub type CallOnStatusChanged = Option<unsafe extern "C" fn(i32, i32, i32, *mut c_void)>;

pub type ResultCb = Option<unsafe extern "C" fn(*mut Discord_ClientResult, *mut c_void)>;
pub type VoidCb = Option<unsafe extern "C" fn(*mut c_void)>;
pub type BoolCb = Option<unsafe extern "C" fn(bool, *mut c_void)>;
pub type U64Cb = Option<unsafe extern "C" fn(u64, *mut c_void)>;
pub type U64BoolCb = Option<unsafe extern "C" fn(u64, bool, *mut c_void)>;
pub type U64U64Cb = Option<unsafe extern "C" fn(u64, u64, *mut c_void)>;
pub type U64U64BoolCb = Option<unsafe extern "C" fn(u64, u64, bool, *mut c_void)>;
pub type ResultU64Cb = Option<unsafe extern "C" fn(*mut Discord_ClientResult, u64, *mut c_void)>;
pub type ResultStringCb =
    Option<unsafe extern "C" fn(*mut Discord_ClientResult, Discord_String, *mut c_void)>;
pub type StringCb = Option<unsafe extern "C" fn(Discord_String, *mut c_void)>;
pub type U64StringCb = Option<unsafe extern "C" fn(u64, Discord_String, *mut c_void)>;
pub type StatusChangedCb = Option<unsafe extern "C" fn(i32, i32, i32, *mut c_void)>;
pub type ActivityInviteCb = Option<unsafe extern "C" fn(*mut Discord_ActivityInvite, *mut c_void)>;
pub type LogCb = Option<unsafe extern "C" fn(Discord_String, i32, *mut c_void)>;

pub type AuthorizationCb = Option<
    unsafe extern "C" fn(*mut Discord_ClientResult, Discord_String, Discord_String, *mut c_void),
>;
pub type TokenExchangeCb = Option<
    unsafe extern "C" fn(
        *mut Discord_ClientResult,
        Discord_String,
        Discord_String,
        i32,
        i32,
        Discord_String,
        *mut c_void,
    ),
>;
pub type ExchangeChildTokenCb = Option<
    unsafe extern "C" fn(
        *mut Discord_ClientResult,
        Discord_String,
        i32,
        i32,
        Discord_String,
        *mut c_void,
    ),
>;
pub type FetchCurrentUserCb =
    Option<unsafe extern "C" fn(*mut Discord_ClientResult, u64, Discord_String, *mut c_void)>;
pub type GetConnectedUserCb =
    Option<unsafe extern "C" fn(*mut Discord_ClientResult, *mut Discord_UserHandle, *mut c_void)>;
pub type GetMessagesCb =
    Option<unsafe extern "C" fn(*mut Discord_ClientResult, Discord_MessageHandleSpan, *mut c_void)>;
pub type GetSummariesCb = Option<
    unsafe extern "C" fn(*mut Discord_ClientResult, Discord_UserMessageSummarySpan, *mut c_void),
>;
pub type GetGuildsCb =
    Option<unsafe extern "C" fn(*mut Discord_ClientResult, Discord_GuildMinimalSpan, *mut c_void)>;
pub type GetGuildChannelsCb =
    Option<unsafe extern "C" fn(*mut Discord_ClientResult, Discord_GuildChannelSpan, *mut c_void)>;
pub type GetGuildVoiceChannelCb = Option<
    unsafe extern "C" fn(
        *mut Discord_ClientResult,
        *mut Discord_DiscordClientGuildVoiceSnapshot,
        *mut c_void,
    ),
>;
pub type GuildVoiceErrorCb =
    Option<unsafe extern "C" fn(u64, *mut Discord_ClientResult, *mut c_void)>;
pub type AudioDeviceCb = Option<unsafe extern "C" fn(*const Discord_AudioDevice, *mut c_void)>;
pub type AudioDeviceSpanCb = Option<unsafe extern "C" fn(Discord_AudioDeviceSpan, *mut c_void)>;
pub type DeviceChangeCb =
    Option<unsafe extern "C" fn(Discord_AudioDeviceSpan, Discord_AudioDeviceSpan, *mut c_void)>;
pub type GetVoiceSettingsCb = Option<
    unsafe extern "C" fn(*mut Discord_ClientResult, *mut Discord_VoiceSettings, *mut c_void),
>;
pub type VoiceSettingsUpdatedCb =
    Option<unsafe extern "C" fn(*mut Discord_VoiceSettings, *mut c_void)>;
pub type UserAudioReceivedCb =
    Option<unsafe extern "C" fn(u64, *mut i16, u64, i32, u64, *mut bool, *mut c_void)>;
pub type UserAudioCapturedCb = Option<unsafe extern "C" fn(*mut i16, u64, i32, u64, *mut c_void)>;
