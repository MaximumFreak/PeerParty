//! `IDiscord*Manager` FFI implementations backed by PeerParty's LAN engine.
//!
//! Every top-level `extern "C" fn` is wrapped in `ffi_fn!` so panics cannot unwind
//! across the C ABI boundary.

pub(super) use std::collections::BTreeMap;
pub(super) use std::ffi::{CString, c_char, c_void};
pub(super) use std::path::PathBuf;
pub(super) use std::sync::atomic::Ordering;

pub(super) use peerparty_core::{Attr, Lobby, PeerId, Permission, Query, Value};

pub(super) use super::abi::{
    DISCORD_BRANCH_LEN, DISCORD_LOBBY_SECRET_LEN, DISCORD_LOBBY_TYPE_PUBLIC, DISCORD_LOCALE_LEN,
    DISCORD_METADATA_KEY_LEN, DISCORD_METADATA_VALUE_LEN, DISCORD_PATH_LEN,
    DISCORD_PREMIUM_TYPE_NONE, DISCORD_RESULT_INSUFFICIENT_BUFFER, DISCORD_RESULT_INTERNAL_ERROR,
    DISCORD_RESULT_INVALID_FILENAME, DISCORD_RESULT_INVALID_LOBBY_SECRET,
    DISCORD_RESULT_INVALID_PAYLOAD, DISCORD_RESULT_INVALID_PERMISSIONS,
    DISCORD_RESULT_NO_ELIGIBLE_ACTIVITY, DISCORD_RESULT_NOT_FETCHED, DISCORD_RESULT_NOT_FOUND,
    DISCORD_RESULT_OK, DISCORD_RESULT_SERVICE_UNAVAILABLE, DISCORD_VERSION_3, DiscordEntitlement,
    DiscordFileStat, DiscordImageDimensions, DiscordImageHandle, DiscordInputMode, DiscordLobby,
    DiscordLobbyId, DiscordNetworkChannelId, DiscordNetworkPeerId, DiscordOAuth2Token, DiscordRect,
    DiscordSku, DiscordSnowflake, DiscordUser, DiscordUserAchievement, DiscordUserId,
    IDiscordAchievementManager, IDiscordActivityManager, IDiscordApplicationManager, IDiscordCore,
    IDiscordImageManager, IDiscordLobbyManager, IDiscordLobbyMemberTransaction,
    IDiscordLobbySearchQuery, IDiscordLobbyTransaction, IDiscordNetworkManager,
    IDiscordOverlayManager, IDiscordRelationshipManager, IDiscordStorageManager,
    IDiscordStoreManager, IDiscordUserManager, IDiscordVoiceManager, ImageCallback, LobbyCallback,
    LogHookFn, OAuth2Callback, ReadAsyncCallback, RelationshipFilterFn, ResultCallback,
    TicketCallback, UserCallback,
};
pub(super) use super::pump_core;
pub(super) use super::state::{
    ActivityData, ActivityManagerObj, AppManagerObj, CoreObject, HIDDEN_PREFIX, ImageManagerObj,
    LobbyManagerObj, LobbyMemberTransactionObj, LobbySearchQueryObj, LobbyTransactionObj,
    LocalLobby, MetaOp, NS, NetworkManagerObj, OVERLAY_VISIBLE, OverlayManagerObj, PendingJoin,
    PendingSearch, RelationshipManagerObj, SOCK_LOBBY_CHAT, SOCK_LOBBY_NET, SOCK_NET, SearchFilter,
    SearchSort, State, StorageManagerObj, StoreManagerObj, UserManagerObj, VoiceManagerObj,
    clear_active_state_if, copy_cstr_out, discord_lobby_id, generate_lobby_id,
    generate_lobby_secret, lan, lobby_matches_filters, lock_sdk, make_user, my_network_peer_id,
    my_user_id, my_username, parse_activity_secret, peer_from_route, peer_of_user, read_cstr,
    sort_search_results, write_fixed_cstr,
};
pub(super) use crate::sys::ffi::ffi_fn;
pub(super) use crate::{invite, ipc, log, net, overlay};

/// Resolves the owning `CoreObject` from a manager object pointer.
///
/// # Safety
///
/// When non-null, `mgr` must point to a live manager wrapper object embedded inside
/// a live `CoreObject` whose `core` field points to that `CoreObject`.
pub(super) unsafe fn core_of_mgr<'a, T>(
    mgr: *mut T,
    get_core: impl FnOnce(&T) -> *mut CoreObject,
) -> Option<&'a CoreObject> {
    if mgr.is_null() {
        return None;
    }
    // SAFETY: Caller guarantees non-null `mgr` points to a live manager wrapper.
    let c = get_core(unsafe { &*mgr });
    if c.is_null() {
        None
    } else {
        // SAFETY: Caller guarantees `c` points to a live `CoreObject`.
        Some(unsafe { &*c })
    }
}

/// Maximum payload accepted from a game calling `SendLobbyMessage` (64 KiB).
pub(super) const MAX_LOBBY_MESSAGE_LEN: usize = 64 * 1024;
/// Maximum payload accepted from a game calling lobby/P2P network send (1 MiB).
pub(super) const MAX_NETWORK_MESSAGE_LEN: usize = 1024 * 1024;
/// Maximum file size accepted from a game calling `StorageManager::Write` (16 MiB).
pub(super) const MAX_STORAGE_WRITE_LEN: usize = 16 * 1024 * 1024;

/// Validates a game-supplied `(ptr, len)` byte buffer against `max_len`, `isize::MAX`,
/// address wraparound, and memory readability before creating a slice.
///
/// # Safety
///
/// When `len > 0` and `ptr` is readable, the bytes must remain valid and unmodified
/// for the lifetime `'a`.
pub(super) unsafe fn bounded_payload<'a>(
    ptr: *const u8,
    len: u32,
    max_len: usize,
) -> Option<&'a [u8]> {
    let len = usize::try_from(len).ok()?;
    if len == 0 {
        return Some(&[]);
    }
    if ptr.is_null() || len > max_len {
        return None;
    }
    if !crate::sys::read::readable(ptr as usize, len) {
        return None;
    }
    // SAFETY: `ptr` was checked non-null, bounded by `max_len`, and readable for `len` bytes.
    unsafe { crate::sys::ffi::bounded_bytes(ptr, len, max_len) }
}

pub(super) fn invoke_result(cb: ResultCallback, data: usize, result: i32) {
    if let Some(f) = cb {
        // SAFETY: Callback pointer and `data` were supplied by the game for this operation.
        unsafe { f(data as *mut c_void, result) };
    }
}

mod lobby;
mod lobby_ops;
mod network_overlay;
mod social;
mod storage_voice;

pub use lobby::lobby_vtable;
pub use network_overlay::{network_vtable, overlay_vtable};
pub use social::{activity_vtable, relationship_vtable};
pub use storage_voice::{achievement_vtable, storage_vtable, store_vtable, voice_vtable};

// ============================================================================
// IDiscordCore
// ============================================================================

pub fn core_vtable() -> IDiscordCore {
    IDiscordCore {
        destroy: core_destroy,
        run_callbacks: core_run_callbacks,
        set_log_hook: core_set_log_hook,
        get_application_manager: core_get_application_manager,
        get_user_manager: core_get_user_manager,
        get_image_manager: core_get_image_manager,
        get_activity_manager: core_get_activity_manager,
        get_relationship_manager: core_get_relationship_manager,
        get_lobby_manager: core_get_lobby_manager,
        get_network_manager: core_get_network_manager,
        get_overlay_manager: core_get_overlay_manager,
        get_storage_manager: core_get_storage_manager,
        get_store_manager: core_get_store_manager,
        get_voice_manager: core_get_voice_manager,
        get_achievement_manager: core_get_achievement_manager,
    }
}

ffi_fn! {
    unsafe extern "C" fn core_destroy(core: *mut IDiscordCore) {
        if core.is_null() {
            return;
        }
        let ptr = core.cast::<CoreObject>();
        // SAFETY: `ptr` is a live `CoreObject` allocated by `create_core`.
        let was_active = clear_active_state_if(&unsafe { &*ptr }.state);
        // Leave any LAN lobbies this instance owned or joined and close open P2P peers.
        let (lan_ids, net_peers): (Vec<String>, Vec<PeerId>) = {
            // SAFETY: `ptr` is still live and uniquely owned during `core_destroy`.
            let st = lock_sdk(&unsafe { &*ptr }.state, "discord.destroy");
            let lobbies = st
                .lobbies
                .values()
                .filter(|l| l.connected && !l.lan_id.is_empty())
                .map(|l| l.lan_id.clone())
                .collect();
            let peers = st.net_peers.values().flatten().copied().collect();
            (lobbies, peers)
        };
        if let Some(lan) = lan() {
            for id in lan_ids {
                let _ = lan.leave(&id);
            }
            for peer in net_peers {
                lan.close(peer, Some(SOCK_NET));
            }
            if was_active {
                net::set_presence("discord", Vec::new());
            }
        }
        // SAFETY: `ptr` was created with `Box::into_raw` in `create_core` and is freed once.
        drop(unsafe { Box::from_raw(ptr) });
    }
}

ffi_fn! {
    unsafe extern "C" fn core_run_callbacks(core: *mut IDiscordCore) -> i32 {
        if core.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        // SAFETY: Non-null `core` is a live `CoreObject` allocated by `create_core`.
        let obj = unsafe { &*core.cast::<CoreObject>() };
        pump_core(obj);
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn core_set_log_hook(
        _core: *mut IDiscordCore,
        _min_level: i32,
        _hook_data: *mut c_void,
        _hook: LogHookFn,
    ) {
    }
}

ffi_fn! {
    unsafe extern "C" fn core_get_application_manager(
        core: *mut IDiscordCore,
    ) -> *mut IDiscordApplicationManager {
        if core.is_null() {
            return std::ptr::null_mut();
        }
        let obj = core.cast::<CoreObject>();
        // SAFETY: Non-null `core` points to a live `CoreObject`.
        unsafe { std::ptr::addr_of_mut!((*obj).app.vtable) }
    }
}

ffi_fn! {
    unsafe extern "C" fn core_get_user_manager(core: *mut IDiscordCore) -> *mut IDiscordUserManager {
        if core.is_null() {
            return std::ptr::null_mut();
        }
        let obj = core.cast::<CoreObject>();
        // SAFETY: Non-null `core` points to a live `CoreObject`.
        unsafe { std::ptr::addr_of_mut!((*obj).user.vtable) }
    }
}

ffi_fn! {
    unsafe extern "C" fn core_get_image_manager(core: *mut IDiscordCore) -> *mut IDiscordImageManager {
        if core.is_null() {
            return std::ptr::null_mut();
        }
        let obj = core.cast::<CoreObject>();
        // SAFETY: Non-null `core` points to a live `CoreObject`.
        unsafe { std::ptr::addr_of_mut!((*obj).image.vtable) }
    }
}

ffi_fn! {
    unsafe extern "C" fn core_get_activity_manager(
        core: *mut IDiscordCore,
    ) -> *mut IDiscordActivityManager {
        if core.is_null() {
            return std::ptr::null_mut();
        }
        let obj = core.cast::<CoreObject>();
        // SAFETY: Non-null `core` points to a live `CoreObject`.
        unsafe { std::ptr::addr_of_mut!((*obj).activity.vtable) }
    }
}

ffi_fn! {
    unsafe extern "C" fn core_get_relationship_manager(
        core: *mut IDiscordCore,
    ) -> *mut IDiscordRelationshipManager {
        if core.is_null() {
            return std::ptr::null_mut();
        }
        let obj = core.cast::<CoreObject>();
        // SAFETY: Non-null `core` points to a live `CoreObject`.
        unsafe { std::ptr::addr_of_mut!((*obj).relationship.vtable) }
    }
}

ffi_fn! {
    unsafe extern "C" fn core_get_lobby_manager(core: *mut IDiscordCore) -> *mut IDiscordLobbyManager {
        if core.is_null() {
            return std::ptr::null_mut();
        }
        let obj = core.cast::<CoreObject>();
        // SAFETY: Non-null `core` points to a live `CoreObject`.
        unsafe { std::ptr::addr_of_mut!((*obj).lobby.vtable) }
    }
}

ffi_fn! {
    unsafe extern "C" fn core_get_network_manager(
        core: *mut IDiscordCore,
    ) -> *mut IDiscordNetworkManager {
        if core.is_null() {
            return std::ptr::null_mut();
        }
        let obj = core.cast::<CoreObject>();
        // SAFETY: Non-null `core` points to a live `CoreObject`.
        unsafe { std::ptr::addr_of_mut!((*obj).network.vtable) }
    }
}

ffi_fn! {
    unsafe extern "C" fn core_get_overlay_manager(
        core: *mut IDiscordCore,
    ) -> *mut IDiscordOverlayManager {
        if core.is_null() {
            return std::ptr::null_mut();
        }
        let obj = core.cast::<CoreObject>();
        // SAFETY: Non-null `core` points to a live `CoreObject`.
        unsafe { std::ptr::addr_of_mut!((*obj).overlay.vtable) }
    }
}

ffi_fn! {
    unsafe extern "C" fn core_get_storage_manager(
        core: *mut IDiscordCore,
    ) -> *mut IDiscordStorageManager {
        if core.is_null() {
            return std::ptr::null_mut();
        }
        let obj = core.cast::<CoreObject>();
        // SAFETY: Non-null `core` points to a live `CoreObject`.
        unsafe { std::ptr::addr_of_mut!((*obj).storage.vtable) }
    }
}

ffi_fn! {
    unsafe extern "C" fn core_get_store_manager(core: *mut IDiscordCore) -> *mut IDiscordStoreManager {
        if core.is_null() {
            return std::ptr::null_mut();
        }
        let obj = core.cast::<CoreObject>();
        // SAFETY: Non-null `core` points to a live `CoreObject`.
        unsafe { std::ptr::addr_of_mut!((*obj).store.vtable) }
    }
}

ffi_fn! {
    unsafe extern "C" fn core_get_voice_manager(core: *mut IDiscordCore) -> *mut IDiscordVoiceManager {
        if core.is_null() {
            return std::ptr::null_mut();
        }
        let obj = core.cast::<CoreObject>();
        // SAFETY: Non-null `core` points to a live `CoreObject`.
        unsafe { std::ptr::addr_of_mut!((*obj).voice.vtable) }
    }
}

ffi_fn! {
    unsafe extern "C" fn core_get_achievement_manager(
        core: *mut IDiscordCore,
    ) -> *mut IDiscordAchievementManager {
        if core.is_null() {
            return std::ptr::null_mut();
        }
        let obj = core.cast::<CoreObject>();
        // SAFETY: Non-null `core` points to a live `CoreObject`.
        unsafe { std::ptr::addr_of_mut!((*obj).achievement.vtable) }
    }
}

// ============================================================================
// IDiscordApplicationManager
// ============================================================================

pub fn app_vtable() -> IDiscordApplicationManager {
    IDiscordApplicationManager {
        validate_or_exit: app_validate_or_exit,
        get_current_locale: app_get_current_locale,
        get_current_branch: app_get_current_branch,
        get_oauth2_token: app_get_oauth2_token,
        get_ticket: app_get_ticket,
    }
}

ffi_fn! {
    unsafe extern "C" fn app_validate_or_exit(
        mgr: *mut IDiscordApplicationManager,
        callback_data: *mut c_void,
        callback: ResultCallback,
    ) {
        let data = callback_data as usize;
        // SAFETY: `mgr` is the `AppManagerObj` vtable pointer returned by `IDiscordCore`.
        if let Some(core) = unsafe { core_of_mgr(mgr.cast::<AppManagerObj>(), |m| m.core) } {
            lock_sdk(&core.state, "discord.app").push_cb(move || {
                invoke_result(callback, data, DISCORD_RESULT_OK);
            });
        }
    }
}

ffi_fn! {
    unsafe extern "C" fn app_get_current_locale(
        _mgr: *mut IDiscordApplicationManager,
        locale: *mut c_char,
    ) {
        copy_cstr_out(locale, DISCORD_LOCALE_LEN, "en-US");
    }
}

ffi_fn! {
    unsafe extern "C" fn app_get_current_branch(
        _mgr: *mut IDiscordApplicationManager,
        branch: *mut c_char,
    ) {
        copy_cstr_out(branch, DISCORD_BRANCH_LEN, "live");
    }
}

ffi_fn! {
    unsafe extern "C" fn app_get_oauth2_token(
        mgr: *mut IDiscordApplicationManager,
        callback_data: *mut c_void,
        callback: OAuth2Callback,
    ) {
        let data = callback_data as usize;
        // SAFETY: `mgr` is the `AppManagerObj` vtable pointer returned by `IDiscordCore`.
        if let Some(core) = unsafe { core_of_mgr(mgr.cast::<AppManagerObj>(), |m| m.core) } {
            lock_sdk(&core.state, "discord.app").push_cb(move || {
                if let Some(f) = callback {
                    let mut tok = DiscordOAuth2Token::default();
                    // SAFETY: Callback pointer and `data` come from the game; `tok` is live.
                    unsafe { f(data as *mut c_void, DISCORD_RESULT_SERVICE_UNAVAILABLE, &mut tok) };
                }
            });
        }
    }
}

ffi_fn! {
    unsafe extern "C" fn app_get_ticket(
        mgr: *mut IDiscordApplicationManager,
        callback_data: *mut c_void,
        callback: TicketCallback,
    ) {
        let data = callback_data as usize;
        // SAFETY: `mgr` is the `AppManagerObj` vtable pointer returned by `IDiscordCore`.
        if let Some(core) = unsafe { core_of_mgr(mgr.cast::<AppManagerObj>(), |m| m.core) } {
            lock_sdk(&core.state, "discord.app").push_cb(move || {
                if let Some(f) = callback {
                    // SAFETY: Callback receives valid `data` and a static NUL-terminated string.
                    unsafe { f(data as *mut c_void, DISCORD_RESULT_SERVICE_UNAVAILABLE, c"".as_ptr()) };
                }
            });
        }
    }
}

// ============================================================================
// IDiscordUserManager
// ============================================================================

pub fn user_vtable() -> IDiscordUserManager {
    IDiscordUserManager {
        get_current_user: user_get_current_user,
        get_user: user_get_user,
        get_current_user_premium_type: user_get_current_user_premium_type,
        current_user_has_flag: user_current_user_has_flag,
    }
}

ffi_fn! {
    unsafe extern "C" fn user_get_current_user(
        _mgr: *mut IDiscordUserManager,
        current_user: *mut DiscordUser,
    ) -> i32 {
        if current_user.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        // SAFETY: Non-null `current_user` is the out-parameter provided by the caller.
        unsafe { *current_user = make_user(my_user_id(), &my_username()) };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn user_get_user(
        mgr: *mut IDiscordUserManager,
        user_id: DiscordUserId,
        callback_data: *mut c_void,
        callback: UserCallback,
    ) {
        // SAFETY: `mgr` is the `UserManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<UserManagerObj>(), |m| m.core) }) else {
            return;
        };
        let data = callback_data as usize;
        let mut st = lock_sdk(&core.state, "discord.user");
        let resolved = if user_id == my_user_id() {
            Some(make_user(my_user_id(), &my_username()))
        } else if let Some(peer) = peer_of_user(&mut st, user_id) {
            let name = lan()
                .and_then(|l| l.peer_name(peer))
                .unwrap_or_else(|| "Player".into());
            Some(make_user(user_id, &name))
        } else {
            None
        };
        st.push_cb(move || {
            if let Some(f) = callback {
                match resolved {
                    // SAFETY: Callback pointer and `data` come from the game; `u` is live.
                    Some(mut u) => unsafe { f(data as *mut c_void, DISCORD_RESULT_OK, &mut u) },
                    None => {
                        let mut u = DiscordUser::default();
                        // SAFETY: Callback pointer and `data` come from the game; `u` is live.
                        unsafe { f(data as *mut c_void, DISCORD_RESULT_NOT_FOUND, &mut u) };
                    }
                }
            }
        });
    }
}

ffi_fn! {
    unsafe extern "C" fn user_get_current_user_premium_type(
        _mgr: *mut IDiscordUserManager,
        premium_type: *mut i32,
    ) -> i32 {
        if premium_type.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        // SAFETY: Non-null `premium_type` is the out-parameter provided by the caller.
        unsafe { *premium_type = DISCORD_PREMIUM_TYPE_NONE };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn user_current_user_has_flag(
        _mgr: *mut IDiscordUserManager,
        _flag: i32,
        has_flag: *mut bool,
    ) -> i32 {
        if has_flag.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        // SAFETY: Non-null `has_flag` is the out-parameter provided by the caller.
        unsafe { *has_flag = false };
        DISCORD_RESULT_OK
    }
}

// ============================================================================
// IDiscordImageManager
// ============================================================================

pub fn image_vtable() -> IDiscordImageManager {
    IDiscordImageManager {
        fetch: image_fetch,
        get_dimensions: image_get_dimensions,
        get_data: image_get_data,
    }
}

ffi_fn! {
    unsafe extern "C" fn image_fetch(
        mgr: *mut IDiscordImageManager,
        handle: DiscordImageHandle,
        _refresh: bool,
        callback_data: *mut c_void,
        callback: ImageCallback,
    ) {
        let data = callback_data as usize;
        // SAFETY: `mgr` is the `ImageManagerObj` vtable pointer returned by `IDiscordCore`.
        if let Some(core) = unsafe { core_of_mgr(mgr.cast::<ImageManagerObj>(), |m| m.core) } {
            lock_sdk(&core.state, "discord.image").push_cb(move || {
                if let Some(f) = callback {
                    // SAFETY: Callback pointer and `data` come from the game.
                    unsafe { f(data as *mut c_void, DISCORD_RESULT_NOT_FOUND, handle) };
                }
            });
        }
    }
}

ffi_fn! {
    unsafe extern "C" fn image_get_dimensions(
        _mgr: *mut IDiscordImageManager,
        _handle: DiscordImageHandle,
        dimensions: *mut DiscordImageDimensions,
    ) -> i32 {
        if !dimensions.is_null() {
            // SAFETY: Non-null `dimensions` is the out-parameter provided by the caller.
            unsafe { *dimensions = DiscordImageDimensions::default() };
        }
        DISCORD_RESULT_NOT_FETCHED
    }
}

ffi_fn! {
    unsafe extern "C" fn image_get_data(
        _mgr: *mut IDiscordImageManager,
        _handle: DiscordImageHandle,
        _data: *mut u8,
        _data_length: u32,
    ) -> i32 {
        DISCORD_RESULT_NOT_FETCHED
    }
}
