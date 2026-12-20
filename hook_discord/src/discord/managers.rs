//! `IDiscord*Manager` FFI implementations backed by PeerParty's LAN engine.
//!
//! Every top-level `extern "C" fn` is wrapped in `ffi_fn!` so panics cannot unwind
//! across the C ABI boundary.

use std::collections::BTreeMap;
use std::ffi::{CString, c_char, c_void};
use std::path::PathBuf;
use std::sync::atomic::Ordering;

use peerparty_core::{Attr, Lobby, PeerId, Permission, Query, Value};

use super::abi::{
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
use super::pump_core;
use super::state::{
    ActivityData, ActivityManagerObj, AppManagerObj, CoreObject, HIDDEN_PREFIX, ImageManagerObj,
    LobbyManagerObj, LobbyMemberTransactionObj, LobbySearchQueryObj, LobbyTransactionObj,
    LocalLobby, MetaOp, NS, NetworkManagerObj, OVERLAY_VISIBLE, OverlayManagerObj, PendingJoin,
    PendingSearch, RelationshipManagerObj, SOCK_LOBBY_CHAT, SOCK_LOBBY_NET, SOCK_NET, SearchFilter,
    SearchSort, StorageManagerObj, StoreManagerObj, UserManagerObj, VoiceManagerObj,
    clear_active_state_if, copy_cstr_out, discord_lobby_id, generate_lobby_id,
    generate_lobby_secret, lan, lobby_matches_filters, lock_sdk, make_user, my_network_peer_id,
    my_user_id, my_username, parse_activity_secret, peer_from_route, peer_of_user, read_cstr,
    sort_search_results, write_fixed_cstr,
};
use crate::sys::ffi::ffi_fn;
use crate::{invite, ipc, log, net, overlay};

unsafe fn core_of_mgr<'a, T>(
    mgr: *mut T,
    get_core: impl FnOnce(&T) -> *mut CoreObject,
) -> Option<&'a CoreObject> {
    if mgr.is_null() {
        return None;
    }
    let c = get_core(unsafe { &*mgr });
    if c.is_null() {
        None
    } else {
        Some(unsafe { &*c })
    }
}

/// Maximum payload accepted from a game calling `SendLobbyMessage` (64 KiB).
const MAX_LOBBY_MESSAGE_LEN: usize = 64 * 1024;
/// Maximum payload accepted from a game calling lobby/P2P network send (1 MiB).
const MAX_NETWORK_MESSAGE_LEN: usize = 1024 * 1024;
/// Maximum file size accepted from a game calling `StorageManager::Write` (16 MiB).
const MAX_STORAGE_WRITE_LEN: usize = 16 * 1024 * 1024;

/// Validates a game-supplied `(ptr, len)` byte buffer against `max_len`, `isize::MAX`,
/// address wraparound, and memory readability before creating a slice.
unsafe fn bounded_payload<'a>(ptr: *const u8, len: u32, max_len: usize) -> Option<&'a [u8]> {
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
    unsafe { crate::sys::ffi::bounded_bytes(ptr, len, max_len) }
}

fn invoke_result(cb: ResultCallback, data: usize, result: i32) {
    if let Some(f) = cb {
        unsafe { f(data as *mut c_void, result) };
    }
}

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
        let was_active = clear_active_state_if(&unsafe { &*ptr }.state);
        // Leave any LAN lobbies this instance owned or joined and close open P2P peers.
        let (lan_ids, net_peers): (Vec<String>, Vec<PeerId>) = {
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
        drop(unsafe { Box::from_raw(ptr) });
    }
}

ffi_fn! {
    unsafe extern "C" fn core_run_callbacks(core: *mut IDiscordCore) -> i32 {
        if core.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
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
        unsafe { std::ptr::addr_of_mut!((*obj).app.vtable) }
    }
}

ffi_fn! {
    unsafe extern "C" fn core_get_user_manager(core: *mut IDiscordCore) -> *mut IDiscordUserManager {
        if core.is_null() {
            return std::ptr::null_mut();
        }
        let obj = core.cast::<CoreObject>();
        unsafe { std::ptr::addr_of_mut!((*obj).user.vtable) }
    }
}

ffi_fn! {
    unsafe extern "C" fn core_get_image_manager(core: *mut IDiscordCore) -> *mut IDiscordImageManager {
        if core.is_null() {
            return std::ptr::null_mut();
        }
        let obj = core.cast::<CoreObject>();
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
        unsafe { std::ptr::addr_of_mut!((*obj).relationship.vtable) }
    }
}

ffi_fn! {
    unsafe extern "C" fn core_get_lobby_manager(core: *mut IDiscordCore) -> *mut IDiscordLobbyManager {
        if core.is_null() {
            return std::ptr::null_mut();
        }
        let obj = core.cast::<CoreObject>();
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
        unsafe { std::ptr::addr_of_mut!((*obj).storage.vtable) }
    }
}

ffi_fn! {
    unsafe extern "C" fn core_get_store_manager(core: *mut IDiscordCore) -> *mut IDiscordStoreManager {
        if core.is_null() {
            return std::ptr::null_mut();
        }
        let obj = core.cast::<CoreObject>();
        unsafe { std::ptr::addr_of_mut!((*obj).store.vtable) }
    }
}

ffi_fn! {
    unsafe extern "C" fn core_get_voice_manager(core: *mut IDiscordCore) -> *mut IDiscordVoiceManager {
        if core.is_null() {
            return std::ptr::null_mut();
        }
        let obj = core.cast::<CoreObject>();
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
        if let Some(core) = unsafe { core_of_mgr(mgr.cast::<AppManagerObj>(), |m| m.core) } {
            lock_sdk(&core.state, "discord.app").push_cb(move || {
                if let Some(f) = callback {
                    let mut tok = DiscordOAuth2Token::default();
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
        if let Some(core) = unsafe { core_of_mgr(mgr.cast::<AppManagerObj>(), |m| m.core) } {
            lock_sdk(&core.state, "discord.app").push_cb(move || {
                if let Some(f) = callback {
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
                    Some(mut u) => unsafe { f(data as *mut c_void, DISCORD_RESULT_OK, &mut u) },
                    None => {
                        let mut u = DiscordUser::default();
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
        if let Some(core) = unsafe { core_of_mgr(mgr.cast::<ImageManagerObj>(), |m| m.core) } {
            lock_sdk(&core.state, "discord.image").push_cb(move || {
                if let Some(f) = callback {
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

// ============================================================================
// IDiscordActivityManager
// ============================================================================

pub fn activity_vtable() -> IDiscordActivityManager {
    IDiscordActivityManager {
        register_command: activity_register_command,
        register_steam: activity_register_steam,
        update_activity: activity_update_activity,
        clear_activity: activity_clear_activity,
        send_request_reply: activity_send_request_reply,
        send_invite: activity_send_invite,
        accept_invite: activity_accept_invite,
    }
}

ffi_fn! {
    unsafe extern "C" fn activity_register_command(
        _mgr: *mut IDiscordActivityManager,
        _command: *const c_char,
    ) -> i32 {
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn activity_register_steam(
        _mgr: *mut IDiscordActivityManager,
        _steam_id: u32,
    ) -> i32 {
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn activity_update_activity(
        mgr: *mut IDiscordActivityManager,
        activity: *mut c_void,
        callback_data: *mut c_void,
        callback: ResultCallback,
    ) {
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<ActivityManagerObj>(), |m| m.core) }) else {
            return;
        };
        let data = callback_data as usize;
        let mut st = lock_sdk(&core.state, "discord.activity");
        let parsed = unsafe { ActivityData::from_ptr(activity, st.version) };
        let res = match parsed {
            Some(act) => {
                st.activity = Some(act);
                st.publish_presence();
                DISCORD_RESULT_OK
            }
            None => DISCORD_RESULT_INVALID_PAYLOAD,
        };
        st.push_cb(move || invoke_result(callback, data, res));
    }
}

ffi_fn! {
    unsafe extern "C" fn activity_clear_activity(
        mgr: *mut IDiscordActivityManager,
        callback_data: *mut c_void,
        callback: ResultCallback,
    ) {
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<ActivityManagerObj>(), |m| m.core) }) else {
            return;
        };
        let data = callback_data as usize;
        let mut st = lock_sdk(&core.state, "discord.activity");
        st.activity = None;
        st.publish_presence();
        st.push_cb(move || invoke_result(callback, data, DISCORD_RESULT_OK));
    }
}

ffi_fn! {
    unsafe extern "C" fn activity_send_request_reply(
        mgr: *mut IDiscordActivityManager,
        user_id: DiscordUserId,
        reply: i32,
        callback_data: *mut c_void,
        callback: ResultCallback,
    ) {
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<ActivityManagerObj>(), |m| m.core) }) else {
            return;
        };
        let data = callback_data as usize;
        let to_send = {
            let mut st = lock_sdk(&core.state, "discord.activity");
            let pair = if reply == super::abi::DISCORD_ACTIVITY_JOIN_REQUEST_YES
                && let Some(peer) = peer_of_user(&mut st, user_id)
                && let Some(secret) = st
                    .activity
                    .as_ref()
                    .map(|a| a.secret_join.clone())
                    .filter(|s| !s.is_empty())
            {
                Some((peer, secret))
            } else {
                None
            };
            st.push_cb(move || invoke_result(callback, data, DISCORD_RESULT_OK));
            pair
        };
        // Send outside `core.state` so `invite::send` can query other SDK carriers safely.
        if let Some((peer, secret)) = to_send {
            invite::send(Some(peer), &secret);
        }
    }
}

ffi_fn! {
    unsafe extern "C" fn activity_send_invite(
        mgr: *mut IDiscordActivityManager,
        user_id: DiscordUserId,
        _action_type: i32,
        _content: *const c_char,
        callback_data: *mut c_void,
        callback: ResultCallback,
    ) {
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<ActivityManagerObj>(), |m| m.core) }) else {
            return;
        };
        let data = callback_data as usize;
        let to_send = {
            let mut st = lock_sdk(&core.state, "discord.activity");
            let secret = st
                .activity
                .as_ref()
                .map(|a| a.secret_join.clone())
                .filter(|s| !s.is_empty());
            let (res, pair) = match secret {
                None => (DISCORD_RESULT_NO_ELIGIBLE_ACTIVITY, None),
                Some(sec) => match peer_of_user(&mut st, user_id) {
                    Some(peer) => (DISCORD_RESULT_OK, Some((peer, sec))),
                    None => (DISCORD_RESULT_NOT_FOUND, None),
                },
            };
            st.push_cb(move || invoke_result(callback, data, res));
            pair
        };
        if let Some((peer, sec)) = to_send {
            invite::send(Some(peer), &sec);
        }
    }
}

ffi_fn! {
    unsafe extern "C" fn activity_accept_invite(
        mgr: *mut IDiscordActivityManager,
        user_id: DiscordUserId,
        callback_data: *mut c_void,
        callback: ResultCallback,
    ) {
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<ActivityManagerObj>(), |m| m.core) }) else {
            return;
        };
        let data = callback_data as usize;
        let mut st = lock_sdk(&core.state, "discord.activity");
        let secret = st.pending_invites.remove(&user_id);
        let events = st.activity_events;
        let event_data = st.event_data;
        let res = if secret.is_some() {
            DISCORD_RESULT_OK
        } else {
            DISCORD_RESULT_NOT_FOUND
        };
        st.push_cb(move || {
            invoke_result(callback, data, res);
            if let Some(sec) = secret
                && let Some(on_join) = events.and_then(|e| e.on_activity_join)
                && let Ok(c) = CString::new(sec)
            {
                unsafe { on_join(event_data as *mut c_void, c.as_ptr()) };
            }
        });
    }
}

// ============================================================================
// IDiscordRelationshipManager
// ============================================================================

pub fn relationship_vtable() -> IDiscordRelationshipManager {
    IDiscordRelationshipManager {
        filter: rel_filter,
        count: rel_count,
        get: rel_get,
        get_at: rel_get_at,
    }
}

ffi_fn! {
    unsafe extern "C" fn rel_filter(
        mgr: *mut IDiscordRelationshipManager,
        filter_data: *mut c_void,
        filter: RelationshipFilterFn,
    ) {
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<RelationshipManagerObj>(), |m| m.core) }) else {
            return;
        };
        let (all, version, app_id) = {
            let st = lock_sdk(&core.state, "discord.rel");
            (st.relationships.clone(), st.version, st.client_id)
        };
        let kept = match filter {
            None => all,
            Some(f) => all
                .into_iter()
                .filter(|r| {
                    if version >= DISCORD_VERSION_3 {
                        let mut c = r.to_v3(app_id);
                        unsafe { f(filter_data, (&mut c as *mut super::abi::DiscordRelationshipV3).cast()) }
                    } else {
                        let mut c = r.to_v2(app_id);
                        unsafe { f(filter_data, (&mut c as *mut super::abi::DiscordRelationshipV2).cast()) }
                    }
                })
                .collect(),
        };
        lock_sdk(&core.state, "discord.rel").filtered_relationships = kept;
    }
}

ffi_fn! {
    unsafe extern "C" fn rel_count(
        mgr: *mut IDiscordRelationshipManager,
        count: *mut i32,
    ) -> i32 {
        if count.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<RelationshipManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        let n = lock_sdk(&core.state, "discord.rel").filtered_relationships.len() as i32;
        unsafe { *count = n };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn rel_get(
        mgr: *mut IDiscordRelationshipManager,
        user_id: DiscordUserId,
        relationship: *mut c_void,
    ) -> i32 {
        if relationship.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<RelationshipManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        let st = lock_sdk(&core.state, "discord.rel");
        let Some(r) = st.relationships.iter().find(|r| r.user_id == user_id) else {
            return DISCORD_RESULT_NOT_FOUND;
        };
        unsafe { r.write_to(relationship, st.version, st.client_id) };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn rel_get_at(
        mgr: *mut IDiscordRelationshipManager,
        index: u32,
        relationship: *mut c_void,
    ) -> i32 {
        if relationship.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<RelationshipManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        let st = lock_sdk(&core.state, "discord.rel");
        let Some(r) = st.filtered_relationships.get(index as usize) else {
            return DISCORD_RESULT_NOT_FOUND;
        };
        unsafe { r.write_to(relationship, st.version, st.client_id) };
        DISCORD_RESULT_OK
    }
}

// ============================================================================
// IDiscordLobbyTransaction / IDiscordLobbyMemberTransaction / IDiscordLobbySearchQuery
// ============================================================================

fn lobby_txn_vtable() -> IDiscordLobbyTransaction {
    IDiscordLobbyTransaction {
        set_type: ltxn_set_type,
        set_owner: ltxn_set_owner,
        set_capacity: ltxn_set_capacity,
        set_metadata: ltxn_set_metadata,
        delete_metadata: ltxn_delete_metadata,
        set_locked: ltxn_set_locked,
    }
}

ffi_fn! {
    unsafe extern "C" fn ltxn_set_type(txn: *mut IDiscordLobbyTransaction, lobby_type: i32) -> i32 {
        if txn.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        unsafe { (*txn.cast::<LobbyTransactionObj>()).lobby_type = Some(lobby_type) };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn ltxn_set_owner(txn: *mut IDiscordLobbyTransaction, owner_id: DiscordUserId) -> i32 {
        if txn.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        unsafe { (*txn.cast::<LobbyTransactionObj>()).owner_id = Some(owner_id) };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn ltxn_set_capacity(txn: *mut IDiscordLobbyTransaction, capacity: u32) -> i32 {
        if txn.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        unsafe { (*txn.cast::<LobbyTransactionObj>()).capacity = Some(capacity) };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn ltxn_set_metadata(
        txn: *mut IDiscordLobbyTransaction,
        key: *const c_char,
        value: *const c_char,
    ) -> i32 {
        if txn.is_null() || key.is_null() || value.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        let k = read_cstr(key);
        if k.is_empty() || k.starts_with(HIDDEN_PREFIX) {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        let v = read_cstr(value);
        unsafe { (*txn.cast::<LobbyTransactionObj>()).meta_ops.push(MetaOp::Set(k, v)) };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn ltxn_delete_metadata(
        txn: *mut IDiscordLobbyTransaction,
        key: *const c_char,
    ) -> i32 {
        if txn.is_null() || key.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        let k = read_cstr(key);
        if k.is_empty() || k.starts_with(HIDDEN_PREFIX) {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        unsafe { (*txn.cast::<LobbyTransactionObj>()).meta_ops.push(MetaOp::Delete(k)) };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn ltxn_set_locked(txn: *mut IDiscordLobbyTransaction, locked: bool) -> i32 {
        if txn.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        unsafe { (*txn.cast::<LobbyTransactionObj>()).locked = Some(locked) };
        DISCORD_RESULT_OK
    }
}

fn member_txn_vtable() -> IDiscordLobbyMemberTransaction {
    IDiscordLobbyMemberTransaction {
        set_metadata: mtxn_set_metadata,
        delete_metadata: mtxn_delete_metadata,
    }
}

ffi_fn! {
    unsafe extern "C" fn mtxn_set_metadata(
        txn: *mut IDiscordLobbyMemberTransaction,
        key: *const c_char,
        value: *const c_char,
    ) -> i32 {
        if txn.is_null() || key.is_null() || value.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        let k = read_cstr(key);
        if k.is_empty() || k.starts_with(HIDDEN_PREFIX) {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        let v = read_cstr(value);
        unsafe { (*txn.cast::<LobbyMemberTransactionObj>()).meta_ops.push(MetaOp::Set(k, v)) };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn mtxn_delete_metadata(
        txn: *mut IDiscordLobbyMemberTransaction,
        key: *const c_char,
    ) -> i32 {
        if txn.is_null() || key.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        let k = read_cstr(key);
        if k.is_empty() || k.starts_with(HIDDEN_PREFIX) {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        unsafe { (*txn.cast::<LobbyMemberTransactionObj>()).meta_ops.push(MetaOp::Delete(k)) };
        DISCORD_RESULT_OK
    }
}

fn search_query_vtable() -> IDiscordLobbySearchQuery {
    IDiscordLobbySearchQuery {
        filter: lsq_filter,
        sort: lsq_sort,
        limit: lsq_limit,
        distance: lsq_distance,
    }
}

ffi_fn! {
    unsafe extern "C" fn lsq_filter(
        q: *mut IDiscordLobbySearchQuery,
        key: *const c_char,
        comparison: i32,
        cast: i32,
        value: *const c_char,
    ) -> i32 {
        if q.is_null() || key.is_null() || value.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        unsafe {
            (*q.cast::<LobbySearchQueryObj>()).filters.push(SearchFilter {
                key: read_cstr(key),
                comparison,
                cast,
                value: read_cstr(value),
            });
        }
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn lsq_sort(
        q: *mut IDiscordLobbySearchQuery,
        key: *const c_char,
        cast: i32,
        value: *const c_char,
    ) -> i32 {
        if q.is_null() || key.is_null() || value.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        unsafe {
            (*q.cast::<LobbySearchQueryObj>()).sort = Some(SearchSort {
                key: read_cstr(key),
                cast,
                target: read_cstr(value),
            });
        }
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn lsq_limit(q: *mut IDiscordLobbySearchQuery, limit: u32) -> i32 {
        if q.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        unsafe { (*q.cast::<LobbySearchQueryObj>()).limit = Some(limit) };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn lsq_distance(q: *mut IDiscordLobbySearchQuery, distance: i32) -> i32 {
        if q.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        unsafe { (*q.cast::<LobbySearchQueryObj>()).distance = distance };
        DISCORD_RESULT_OK
    }
}

// ============================================================================
// IDiscordLobbyManager
// ============================================================================

pub fn lobby_vtable() -> IDiscordLobbyManager {
    IDiscordLobbyManager {
        get_lobby_create_transaction: lobby_get_create_txn,
        get_lobby_update_transaction: lobby_get_update_txn,
        get_member_update_transaction: lobby_get_member_update_txn,
        create_lobby: lobby_create,
        update_lobby: lobby_update,
        delete_lobby: lobby_delete,
        connect_lobby: lobby_connect,
        connect_lobby_with_activity_secret: lobby_connect_with_activity_secret,
        disconnect_lobby: lobby_disconnect,
        get_lobby: lobby_get,
        get_lobby_activity_secret: lobby_get_activity_secret,
        get_lobby_metadata_value: lobby_get_metadata_value,
        get_lobby_metadata_key: lobby_get_metadata_key,
        lobby_metadata_count,
        member_count: lobby_member_count,
        get_member_user_id: lobby_get_member_user_id,
        get_member_user: lobby_get_member_user,
        get_member_metadata_value: lobby_get_member_metadata_value,
        get_member_metadata_key: lobby_get_member_metadata_key,
        member_metadata_count: lobby_member_metadata_count,
        update_member: lobby_update_member,
        send_lobby_message: lobby_send_message,
        get_search_query: lobby_get_search_query,
        search: lobby_search,
        lobby_count,
        get_lobby_id: lobby_get_lobby_id,
        connect_voice: lobby_connect_voice,
        disconnect_voice: lobby_disconnect_voice,
        connect_network: lobby_connect_network,
        disconnect_network: lobby_disconnect_network,
        flush_network: lobby_flush_network,
        open_network_channel: lobby_open_network_channel,
        send_network_message: lobby_send_network_message,
    }
}

ffi_fn! {
    unsafe extern "C" fn lobby_get_create_txn(
        _mgr: *mut IDiscordLobbyManager,
        transaction: *mut *mut IDiscordLobbyTransaction,
    ) -> i32 {
        if transaction.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        let obj = Box::new(LobbyTransactionObj {
            vtable: lobby_txn_vtable(),
            lobby_type: None,
            owner_id: None,
            capacity: None,
            locked: None,
            meta_ops: Vec::new(),
        });
        unsafe { *transaction = Box::into_raw(obj).cast() };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn lobby_get_update_txn(
        _mgr: *mut IDiscordLobbyManager,
        _lobby_id: DiscordLobbyId,
        transaction: *mut *mut IDiscordLobbyTransaction,
    ) -> i32 {
        unsafe { lobby_get_create_txn(_mgr, transaction) }
    }
}

ffi_fn! {
    unsafe extern "C" fn lobby_get_member_update_txn(
        _mgr: *mut IDiscordLobbyManager,
        _lobby_id: DiscordLobbyId,
        _user_id: DiscordUserId,
        transaction: *mut *mut IDiscordLobbyMemberTransaction,
    ) -> i32 {
        if transaction.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        let obj = Box::new(LobbyMemberTransactionObj {
            vtable: member_txn_vtable(),
            meta_ops: Vec::new(),
        });
        unsafe { *transaction = Box::into_raw(obj).cast() };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn lobby_create(
        mgr: *mut IDiscordLobbyManager,
        transaction: *mut IDiscordLobbyTransaction,
        callback_data: *mut c_void,
        callback: LobbyCallback,
    ) {
        let txn = (!transaction.is_null())
            .then(|| unsafe { Box::from_raw(transaction.cast::<LobbyTransactionObj>()) });
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<LobbyManagerObj>(), |m| m.core) }) else {
            return;
        };
        let data = callback_data as usize;
        let Some(txn) = txn else {
            lock_sdk(&core.state, "discord.lobby").push_cb(move || {
                if let Some(f) = callback {
                    let mut l = DiscordLobby::default();
                    unsafe { f(data as *mut c_void, DISCORD_RESULT_INVALID_PAYLOAD, &mut l) };
                }
            });
            return;
        };
        let lobby_type = txn.lobby_type.unwrap_or(DISCORD_LOBBY_TYPE_PUBLIC);
        let capacity = txn.capacity.unwrap_or(16).max(1);
        let locked = txn.locked.unwrap_or(false);
        let mut metadata = BTreeMap::new();
        for op in txn.meta_ops {
            match op {
                MetaOp::Set(k, v) => {
                    metadata.insert(k, v);
                }
                MetaOp::Delete(k) => {
                    metadata.remove(&k);
                }
            }
        }

        let me_id = my_user_id();
        let me_name = my_username();
        let mut st = lock_sdk(&core.state, "discord.lobby");
        let seq = st.lobby_seq;
        st.lobby_seq = st.lobby_seq.wrapping_add(1);
        let lid = generate_lobby_id(seq);
        let secret = generate_lobby_secret(lid);

        let mut local = LocalLobby {
            id: lid,
            lan_id: lid.to_string(),
            r#type: lobby_type,
            owner_id: me_id,
            secret,
            capacity,
            locked,
            metadata,
            members: vec![me_id],
            member_names: [(me_id, me_name)].into_iter().collect(),
            member_metadata: [(me_id, BTreeMap::new())].into_iter().collect(),
            connected: true,
        };

        if let Some(lan) = lan() {
            let lan_lobby = Lobby {
                id: local.lan_id.clone(),
                namespace: NS.into(),
                owner: lan.me(),
                bucket: String::new(),
                max_members: capacity,
                permission: if lobby_type == DISCORD_LOBBY_TYPE_PUBLIC {
                    Permission::Public
                } else {
                    Permission::InviteOnly
                },
                allow_invites: true,
                host_migration: true,
                join_by_id: true,
                attrs: local.build_lan_attrs(),
                members: Vec::new(),
                claim: Default::default(),
            };
            match lan.create_lobby(lan_lobby) {
                Ok(created) => {
                    local.lan_id = created.id.clone();
                    local.id = discord_lobby_id(&created.id);
                    // Re-sync attrs if lan assigned a different id
                    let created_id = created.id.clone();
                    let _ = lan.update(
                        &created_id,
                        Some(&Lobby {
                            attrs: local.build_lan_attrs(),
                            ..created
                        }),
                        &[],
                        &[],
                    );
                }
                Err(e) => {
                    log!("discord: create_lobby LAN error: {e:?}");
                    st.push_cb(move || {
                        if let Some(f) = callback {
                            let mut out = DiscordLobby::default();
                            unsafe { f(data as *mut c_void, DISCORD_RESULT_INTERNAL_ERROR, &mut out) };
                        }
                    });
                    return;
                }
            }
        }

        let c_lobby = local.to_c();
        st.lan_to_discord_lobby.insert(local.lan_id.clone(), local.id);
        st.lobbies.insert(local.id, local);
        st.push_cb(move || {
            if let Some(f) = callback {
                let mut out = c_lobby;
                unsafe { f(data as *mut c_void, DISCORD_RESULT_OK, &mut out) };
            }
        });
    }
}

ffi_fn! {
    unsafe extern "C" fn lobby_update(
        mgr: *mut IDiscordLobbyManager,
        lobby_id: DiscordLobbyId,
        transaction: *mut IDiscordLobbyTransaction,
        callback_data: *mut c_void,
        callback: ResultCallback,
    ) {
        let txn = (!transaction.is_null())
            .then(|| unsafe { Box::from_raw(transaction.cast::<LobbyTransactionObj>()) });
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<LobbyManagerObj>(), |m| m.core) }) else {
            return;
        };
        let data = callback_data as usize;
        let Some(txn) = txn else {
            lock_sdk(&core.state, "discord.lobby").push_cb(move || {
                invoke_result(callback, data, DISCORD_RESULT_INVALID_PAYLOAD);
            });
            return;
        };
        let mut st = lock_sdk(&core.state, "discord.lobby");
        let new_owner_peer = txn.owner_id.and_then(|uid| peer_of_user(&mut st, uid));
        let res = if let Some(local) = st.lobbies.get_mut(&lobby_id) {
            if let Some(t) = txn.lobby_type {
                local.r#type = t;
            }
            if let Some(c) = txn.capacity {
                local.capacity = c.max(1);
            }
            if let Some(lk) = txn.locked {
                local.locked = lk;
            }
            if let Some(uid) = txn.owner_id {
                local.owner_id = uid;
            }
            for op in txn.meta_ops {
                match op {
                    MetaOp::Set(k, v) => {
                        local.metadata.insert(k, v);
                    }
                    MetaOp::Delete(k) => {
                        local.metadata.remove(&k);
                    }
                }
            }
            if let Some(lan) = lan() {
                if let Some(owner_peer) = new_owner_peer
                    && owner_peer != lan.me()
                {
                    let _ = lan.promote(&local.lan_id, owner_peer);
                }
                if let Some(mut cur) = lan.lobby(&local.lan_id) {
                    cur.max_members = local.capacity;
                    cur.permission = if local.r#type == DISCORD_LOBBY_TYPE_PUBLIC {
                        Permission::Public
                    } else {
                        Permission::InviteOnly
                    };
                    cur.attrs = local.build_lan_attrs();
                    let _ = lan.update(&local.lan_id, Some(&cur), &[], &[]);
                }
            }
            DISCORD_RESULT_OK
        } else {
            DISCORD_RESULT_NOT_FOUND
        };
        st.push_cb(move || invoke_result(callback, data, res));
    }
}

ffi_fn! {
    unsafe extern "C" fn lobby_delete(
        mgr: *mut IDiscordLobbyManager,
        lobby_id: DiscordLobbyId,
        callback_data: *mut c_void,
        callback: ResultCallback,
    ) {
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<LobbyManagerObj>(), |m| m.core) }) else {
            return;
        };
        let data = callback_data as usize;
        let mut st = lock_sdk(&core.state, "discord.lobby");
        let res = if let Some(local) = st.lobbies.remove(&lobby_id) {
            st.lan_to_discord_lobby.remove(&local.lan_id);
            st.lobby_network_connected.remove(&lobby_id);
            st.lobby_channels.retain(|&(lid, _), _| lid != lobby_id);
            if let Some(lan) = lan() {
                let _ = lan.destroy(&local.lan_id);
            }
            DISCORD_RESULT_OK
        } else {
            DISCORD_RESULT_NOT_FOUND
        };
        st.push_cb(move || invoke_result(callback, data, res));
    }
}

ffi_fn! {
    unsafe extern "C" fn lobby_connect(
        mgr: *mut IDiscordLobbyManager,
        lobby_id: DiscordLobbyId,
        secret: *const c_char,
        callback_data: *mut c_void,
        callback: LobbyCallback,
    ) {
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<LobbyManagerObj>(), |m| m.core) }) else {
            return;
        };
        let data = callback_data as usize;
        let secret_str = read_cstr(secret);
        let mut st = lock_sdk(&core.state, "discord.lobby");

        // If already known locally (e.g. search result or local test), validate secret & connect.
        if let Some(existing) = st.lobbies.get_mut(&lobby_id) {
            if !existing.secret.is_empty() && !secret_str.is_empty() && existing.secret != secret_str {
                st.push_cb(move || {
                    if let Some(f) = callback {
                        let mut l = DiscordLobby::default();
                        unsafe { f(data as *mut c_void, DISCORD_RESULT_INVALID_LOBBY_SECRET, &mut l) };
                    }
                });
                return;
            }
            if existing.connected {
                let c_lobby = existing.to_c();
                st.push_cb(move || {
                    if let Some(f) = callback {
                        let mut out = c_lobby;
                        unsafe { f(data as *mut c_void, DISCORD_RESULT_OK, &mut out) };
                    }
                });
                return;
            }
            let lan_id = existing.lan_id.clone();
            if let Some(lan) = lan() {
                if lan.join_by_id_with(NS, &lan_id, &secret_str).is_ok() {
                    st.pending_joins.entry(lan_id).or_default().push(PendingJoin {
                        discord_id: lobby_id,
                        callback_data: data,
                        callback,
                    });
                    return;
                }
            } else {
                existing.connected = true;
                let me = my_user_id();
                if !existing.members.contains(&me) {
                    existing.members.push(me);
                    existing.member_names.insert(me, my_username());
                    existing.member_metadata.entry(me).or_default();
                }
                let c_lobby = existing.to_c();
                st.push_cb(move || {
                    if let Some(f) = callback {
                        let mut out = c_lobby;
                        unsafe { f(data as *mut c_void, DISCORD_RESULT_OK, &mut out) };
                    }
                });
                return;
            }
        }

        // Not yet known locally: ask LAN to join by id.
        let lan_id = lobby_id.to_string();
        if let Some(lan) = lan()
            && lan.join_by_id_with(NS, &lan_id, &secret_str).is_ok()
        {
            st.pending_joins.entry(lan_id).or_default().push(PendingJoin {
                discord_id: lobby_id,
                callback_data: data,
                callback,
            });
            return;
        }

        st.push_cb(move || {
            if let Some(f) = callback {
                let mut l = DiscordLobby::default();
                unsafe { f(data as *mut c_void, DISCORD_RESULT_NOT_FOUND, &mut l) };
            }
        });
    }
}

ffi_fn! {
    unsafe extern "C" fn lobby_connect_with_activity_secret(
        mgr: *mut IDiscordLobbyManager,
        activity_secret: *const c_char,
        callback_data: *mut c_void,
        callback: LobbyCallback,
    ) {
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<LobbyManagerObj>(), |m| m.core) }) else {
            return;
        };
        let raw = read_cstr(activity_secret);
        let Some((lid, sec)) = parse_activity_secret(&raw) else {
            let data = callback_data as usize;
            lock_sdk(&core.state, "discord.lobby").push_cb(move || {
                if let Some(f) = callback {
                    let mut l = DiscordLobby::default();
                    unsafe { f(data as *mut c_void, DISCORD_RESULT_INVALID_LOBBY_SECRET, &mut l) };
                }
            });
            return;
        };
        if let Ok(c_sec) = CString::new(sec) {
            unsafe { lobby_connect(mgr, lid, c_sec.as_ptr(), callback_data, callback) };
        }
    }
}

ffi_fn! {
    unsafe extern "C" fn lobby_disconnect(
        mgr: *mut IDiscordLobbyManager,
        lobby_id: DiscordLobbyId,
        callback_data: *mut c_void,
        callback: ResultCallback,
    ) {
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<LobbyManagerObj>(), |m| m.core) }) else {
            return;
        };
        let data = callback_data as usize;
        let mut st = lock_sdk(&core.state, "discord.lobby");
        let res = if let Some(local) = st.lobbies.get_mut(&lobby_id) {
            local.connected = false;
            let lan_id = local.lan_id.clone();
            st.lobby_network_connected.remove(&lobby_id);
            st.lobby_channels.retain(|&(lid, _), _| lid != lobby_id);
            if let Some(lan) = lan() {
                let _ = lan.leave(&lan_id);
            }
            DISCORD_RESULT_OK
        } else {
            DISCORD_RESULT_NOT_FOUND
        };
        st.push_cb(move || invoke_result(callback, data, res));
    }
}

ffi_fn! {
    unsafe extern "C" fn lobby_get(
        mgr: *mut IDiscordLobbyManager,
        lobby_id: DiscordLobbyId,
        lobby: *mut DiscordLobby,
    ) -> i32 {
        if lobby.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<LobbyManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        let st = lock_sdk(&core.state, "discord.lobby");
        let Some(local) = st.lobbies.get(&lobby_id) else {
            return DISCORD_RESULT_NOT_FOUND;
        };
        unsafe { *lobby = local.to_c() };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn lobby_get_activity_secret(
        mgr: *mut IDiscordLobbyManager,
        lobby_id: DiscordLobbyId,
        secret: *mut c_char,
    ) -> i32 {
        if secret.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<LobbyManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        let st = lock_sdk(&core.state, "discord.lobby");
        let Some(local) = st.lobbies.get(&lobby_id) else {
            return DISCORD_RESULT_NOT_FOUND;
        };
        copy_cstr_out(secret, DISCORD_LOBBY_SECRET_LEN, &local.activity_secret());
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn lobby_get_metadata_value(
        mgr: *mut IDiscordLobbyManager,
        lobby_id: DiscordLobbyId,
        key: *const c_char,
        value: *mut c_char,
    ) -> i32 {
        if key.is_null() || value.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<LobbyManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        let k = read_cstr(key);
        let st = lock_sdk(&core.state, "discord.lobby");
        let Some(local) = st.lobbies.get(&lobby_id) else {
            return DISCORD_RESULT_NOT_FOUND;
        };
        let Some(v) = local.metadata.get(&k) else {
            return DISCORD_RESULT_NOT_FOUND;
        };
        copy_cstr_out(value, DISCORD_METADATA_VALUE_LEN, v);
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn lobby_get_metadata_key(
        mgr: *mut IDiscordLobbyManager,
        lobby_id: DiscordLobbyId,
        index: i32,
        key: *mut c_char,
    ) -> i32 {
        if key.is_null() || index < 0 {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<LobbyManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        let st = lock_sdk(&core.state, "discord.lobby");
        let Some(local) = st.lobbies.get(&lobby_id) else {
            return DISCORD_RESULT_NOT_FOUND;
        };
        let Some(k) = local.metadata.keys().nth(index as usize) else {
            return DISCORD_RESULT_NOT_FOUND;
        };
        copy_cstr_out(key, DISCORD_METADATA_KEY_LEN, k);
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn lobby_metadata_count(
        mgr: *mut IDiscordLobbyManager,
        lobby_id: DiscordLobbyId,
        count: *mut i32,
    ) -> i32 {
        if count.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<LobbyManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        let st = lock_sdk(&core.state, "discord.lobby");
        let Some(local) = st.lobbies.get(&lobby_id) else {
            return DISCORD_RESULT_NOT_FOUND;
        };
        unsafe { *count = local.metadata.len() as i32 };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn lobby_member_count(
        mgr: *mut IDiscordLobbyManager,
        lobby_id: DiscordLobbyId,
        count: *mut i32,
    ) -> i32 {
        if count.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<LobbyManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        let st = lock_sdk(&core.state, "discord.lobby");
        let Some(local) = st.lobbies.get(&lobby_id) else {
            return DISCORD_RESULT_NOT_FOUND;
        };
        unsafe { *count = local.members.len() as i32 };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn lobby_get_member_user_id(
        mgr: *mut IDiscordLobbyManager,
        lobby_id: DiscordLobbyId,
        index: i32,
        user_id: *mut DiscordUserId,
    ) -> i32 {
        if user_id.is_null() || index < 0 {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<LobbyManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        let st = lock_sdk(&core.state, "discord.lobby");
        let Some(local) = st.lobbies.get(&lobby_id) else {
            return DISCORD_RESULT_NOT_FOUND;
        };
        let Some(uid) = local.members.get(index as usize).copied() else {
            return DISCORD_RESULT_NOT_FOUND;
        };
        unsafe { *user_id = uid };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn lobby_get_member_user(
        mgr: *mut IDiscordLobbyManager,
        lobby_id: DiscordLobbyId,
        user_id: DiscordUserId,
        user: *mut DiscordUser,
    ) -> i32 {
        if user.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<LobbyManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        let st = lock_sdk(&core.state, "discord.lobby");
        let Some(local) = st.lobbies.get(&lobby_id) else {
            return DISCORD_RESULT_NOT_FOUND;
        };
        if !local.members.contains(&user_id) {
            return DISCORD_RESULT_NOT_FOUND;
        }
        let name = local
            .member_names
            .get(&user_id)
            .map_or("Player", String::as_str);
        unsafe { *user = make_user(user_id, name) };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn lobby_get_member_metadata_value(
        mgr: *mut IDiscordLobbyManager,
        lobby_id: DiscordLobbyId,
        user_id: DiscordUserId,
        key: *const c_char,
        value: *mut c_char,
    ) -> i32 {
        if key.is_null() || value.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<LobbyManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        let k = read_cstr(key);
        let st = lock_sdk(&core.state, "discord.lobby");
        let Some(local) = st.lobbies.get(&lobby_id) else {
            return DISCORD_RESULT_NOT_FOUND;
        };
        let Some(v) = local.member_metadata.get(&user_id).and_then(|m| m.get(&k)) else {
            return DISCORD_RESULT_NOT_FOUND;
        };
        copy_cstr_out(value, DISCORD_METADATA_VALUE_LEN, v);
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn lobby_get_member_metadata_key(
        mgr: *mut IDiscordLobbyManager,
        lobby_id: DiscordLobbyId,
        user_id: DiscordUserId,
        index: i32,
        key: *mut c_char,
    ) -> i32 {
        if key.is_null() || index < 0 {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<LobbyManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        let st = lock_sdk(&core.state, "discord.lobby");
        let Some(local) = st.lobbies.get(&lobby_id) else {
            return DISCORD_RESULT_NOT_FOUND;
        };
        let Some(k) = local
            .member_metadata
            .get(&user_id)
            .and_then(|m| m.keys().nth(index as usize))
        else {
            return DISCORD_RESULT_NOT_FOUND;
        };
        copy_cstr_out(key, DISCORD_METADATA_KEY_LEN, k);
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn lobby_member_metadata_count(
        mgr: *mut IDiscordLobbyManager,
        lobby_id: DiscordLobbyId,
        user_id: DiscordUserId,
        count: *mut i32,
    ) -> i32 {
        if count.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<LobbyManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        let st = lock_sdk(&core.state, "discord.lobby");
        let Some(local) = st.lobbies.get(&lobby_id) else {
            return DISCORD_RESULT_NOT_FOUND;
        };
        let n = local
            .member_metadata
            .get(&user_id)
            .map_or(0, |m| m.len() as i32);
        unsafe { *count = n };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn lobby_update_member(
        mgr: *mut IDiscordLobbyManager,
        lobby_id: DiscordLobbyId,
        user_id: DiscordUserId,
        transaction: *mut IDiscordLobbyMemberTransaction,
        callback_data: *mut c_void,
        callback: ResultCallback,
    ) {
        let txn = (!transaction.is_null())
            .then(|| unsafe { Box::from_raw(transaction.cast::<LobbyMemberTransactionObj>()) });
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<LobbyManagerObj>(), |m| m.core) }) else {
            return;
        };
        let data = callback_data as usize;
        let Some(txn) = txn else {
            lock_sdk(&core.state, "discord.lobby").push_cb(move || {
                invoke_result(callback, data, DISCORD_RESULT_INVALID_PAYLOAD);
            });
            return;
        };
        let mut st = lock_sdk(&core.state, "discord.lobby");
        let res = if user_id != my_user_id() {
            DISCORD_RESULT_INVALID_PERMISSIONS
        } else if let Some(local) = st.lobbies.get_mut(&lobby_id) {
            let entry = local.member_metadata.entry(user_id).or_default();
            let mut net_ops: BTreeMap<String, Option<String>> = BTreeMap::new();
            for op in txn.meta_ops {
                match op {
                    MetaOp::Set(k, v) => {
                        entry.insert(k.clone(), v.clone());
                        net_ops.insert(k, Some(v));
                    }
                    MetaOp::Delete(k) => {
                        entry.remove(&k);
                        net_ops.insert(k, None);
                    }
                }
            }
            let mut set_attrs = Vec::new();
            let mut del_keys = Vec::new();
            for (k, v) in net_ops {
                match v {
                    Some(val) => set_attrs.push(Attr {
                        key: k,
                        value: Value::Str(val),
                        public: true,
                    }),
                    None => del_keys.push(k),
                }
            }
            if let Some(lan) = lan() {
                let _ = lan.update(&local.lan_id, None, &set_attrs, &del_keys);
            }
            DISCORD_RESULT_OK
        } else {
            DISCORD_RESULT_NOT_FOUND
        };
        st.push_cb(move || invoke_result(callback, data, res));
    }
}

ffi_fn! {
    unsafe extern "C" fn lobby_send_message(
        mgr: *mut IDiscordLobbyManager,
        lobby_id: DiscordLobbyId,
        data_ptr: *mut u8,
        data_length: u32,
        callback_data: *mut c_void,
        callback: ResultCallback,
    ) {
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<LobbyManagerObj>(), |m| m.core) }) else {
            return;
        };
        let cb_data = callback_data as usize;
        let Some(payload) =
            (unsafe { bounded_payload(data_ptr, data_length, MAX_LOBBY_MESSAGE_LEN) })
        else {
            lock_sdk(&core.state, "discord.lobby").push_cb(move || {
                invoke_result(callback, cb_data, DISCORD_RESULT_INVALID_PAYLOAD);
            });
            return;
        };
        let payload = payload.to_vec();
        let mut st = lock_sdk(&core.state, "discord.lobby");
        let Some(local) = st.lobbies.get(&lobby_id) else {
            st.push_cb(move || invoke_result(callback, cb_data, DISCORD_RESULT_NOT_FOUND));
            return;
        };
        let members = local.members.clone();
        let events = st.lobby_events;
        let event_data = st.event_data;
        let me = my_user_id();

        if let Some(lan) = lan() {
            let mut framed = Vec::with_capacity(8 + payload.len());
            framed.extend_from_slice(&lobby_id.to_le_bytes());
            framed.extend_from_slice(&payload);
            for uid in members {
                if uid != me
                    && let Some(peer) = peer_of_user(&mut st, uid)
                {
                    lan.send(peer, SOCK_LOBBY_CHAT, 0, &framed, true, true, true);
                }
            }
        }

        // Echo to self as Discord Game SDK does for lobby messages.
        st.push_cb(move || {
            invoke_result(callback, cb_data, DISCORD_RESULT_OK);
            if let Some(on_msg) = events.and_then(|e| e.on_lobby_message) {
                let mut buf = payload;
                unsafe {
                    on_msg(
                        event_data as *mut c_void,
                        lobby_id,
                        me,
                        buf.as_mut_ptr(),
                        buf.len() as u32,
                    );
                }
            }
        });
    }
}

ffi_fn! {
    unsafe extern "C" fn lobby_get_search_query(
        _mgr: *mut IDiscordLobbyManager,
        query: *mut *mut IDiscordLobbySearchQuery,
    ) -> i32 {
        if query.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        let obj = Box::new(LobbySearchQueryObj {
            vtable: search_query_vtable(),
            filters: Vec::new(),
            sort: None,
            limit: None,
            distance: 0,
        });
        unsafe { *query = Box::into_raw(obj).cast() };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn lobby_search(
        mgr: *mut IDiscordLobbyManager,
        query: *mut IDiscordLobbySearchQuery,
        callback_data: *mut c_void,
        callback: ResultCallback,
    ) {
        let q = (!query.is_null())
            .then(|| unsafe { Box::from_raw(query.cast::<LobbySearchQueryObj>()) });
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<LobbyManagerObj>(), |m| m.core) }) else {
            return;
        };
        let data = callback_data as usize;
        let Some(q) = q else {
            lock_sdk(&core.state, "discord.lobby").push_cb(move || {
                invoke_result(callback, data, DISCORD_RESULT_INVALID_PAYLOAD);
            });
            return;
        };
        let mut st = lock_sdk(&core.state, "discord.lobby");
        if let Some(lan) = lan() {
            // Always over-fetch before local filtering (which also drops locked/non-public lobbies)
            // and sorting, then truncate to `q.limit` in `Event::SearchDone`.
            let max_results = q.limit.unwrap_or(50).max(256);
            let sid = lan.search(Query {
                namespace: NS.into(),
                lobby_id: None,
                member: None,
                filters: Vec::new(),
                max_results,
            });
            st.pending_searches.insert(
                sid,
                PendingSearch {
                    filters: q.filters,
                    sort: q.sort,
                    limit: q.limit,
                    callback_data: data,
                    callback,
                },
            );
        } else {
            // Local/offline fallback (unit tests without LAN): filter known lobbies in memory.
            let mut matched: Vec<LocalLobby> = st
                .lobbies
                .values()
                .filter(|l| lobby_matches_filters(l, &q.filters))
                .cloned()
                .collect();
            sort_search_results(&mut matched, q.sort.as_ref());
            if let Some(lim) = q.limit {
                matched.truncate(lim as usize);
            }
            st.search_results = matched.into_iter().map(|l| l.id).collect();
            st.push_cb(move || invoke_result(callback, data, DISCORD_RESULT_OK));
        }
    }
}

ffi_fn! {
    unsafe extern "C" fn lobby_count(mgr: *mut IDiscordLobbyManager, count: *mut i32) {
        if count.is_null() {
            return;
        }
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<LobbyManagerObj>(), |m| m.core) }) else {
            unsafe { *count = 0 };
            return;
        };
        let n = lock_sdk(&core.state, "discord.lobby").search_results.len() as i32;
        unsafe { *count = n };
    }
}

ffi_fn! {
    unsafe extern "C" fn lobby_get_lobby_id(
        mgr: *mut IDiscordLobbyManager,
        index: i32,
        lobby_id: *mut DiscordLobbyId,
    ) -> i32 {
        if lobby_id.is_null() || index < 0 {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<LobbyManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        let st = lock_sdk(&core.state, "discord.lobby");
        let Some(id) = st.search_results.get(index as usize).copied() else {
            return DISCORD_RESULT_NOT_FOUND;
        };
        unsafe { *lobby_id = id };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn lobby_connect_voice(
        mgr: *mut IDiscordLobbyManager,
        _lobby_id: DiscordLobbyId,
        callback_data: *mut c_void,
        callback: ResultCallback,
    ) {
        let data = callback_data as usize;
        if let Some(core) = unsafe { core_of_mgr(mgr.cast::<LobbyManagerObj>(), |m| m.core) } {
            lock_sdk(&core.state, "discord.lobby").push_cb(move || {
                invoke_result(callback, data, DISCORD_RESULT_OK);
            });
        }
    }
}

ffi_fn! {
    unsafe extern "C" fn lobby_disconnect_voice(
        mgr: *mut IDiscordLobbyManager,
        _lobby_id: DiscordLobbyId,
        callback_data: *mut c_void,
        callback: ResultCallback,
    ) {
        let data = callback_data as usize;
        if let Some(core) = unsafe { core_of_mgr(mgr.cast::<LobbyManagerObj>(), |m| m.core) } {
            lock_sdk(&core.state, "discord.lobby").push_cb(move || {
                invoke_result(callback, data, DISCORD_RESULT_OK);
            });
        }
    }
}

ffi_fn! {
    unsafe extern "C" fn lobby_connect_network(
        mgr: *mut IDiscordLobbyManager,
        lobby_id: DiscordLobbyId,
    ) -> i32 {
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<LobbyManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        let mut st = lock_sdk(&core.state, "discord.lobby");
        if !st.lobbies.contains_key(&lobby_id) {
            return DISCORD_RESULT_NOT_FOUND;
        }
        st.lobby_network_connected.insert(lobby_id);
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn lobby_disconnect_network(
        mgr: *mut IDiscordLobbyManager,
        lobby_id: DiscordLobbyId,
    ) -> i32 {
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<LobbyManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        let mut st = lock_sdk(&core.state, "discord.lobby");
        st.lobby_network_connected.remove(&lobby_id);
        st.lobby_channels.retain(|&(lid, _), _| lid != lobby_id);
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn lobby_flush_network(_mgr: *mut IDiscordLobbyManager) -> i32 {
        if let Some(lan) = lan() {
            lan.tick();
        }
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn lobby_open_network_channel(
        mgr: *mut IDiscordLobbyManager,
        lobby_id: DiscordLobbyId,
        channel_id: u8,
        reliable: bool,
    ) -> i32 {
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<LobbyManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        let mut st = lock_sdk(&core.state, "discord.lobby");
        if !st.lobbies.contains_key(&lobby_id) {
            return DISCORD_RESULT_NOT_FOUND;
        }
        st.lobby_channels.insert((lobby_id, channel_id), reliable);
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn lobby_send_network_message(
        mgr: *mut IDiscordLobbyManager,
        lobby_id: DiscordLobbyId,
        user_id: DiscordUserId,
        channel_id: u8,
        data: *mut u8,
        data_length: u32,
    ) -> i32 {
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<LobbyManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        let Some(payload) = (unsafe { bounded_payload(data, data_length, MAX_NETWORK_MESSAGE_LEN) })
        else {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        };
        let mut st = lock_sdk(&core.state, "discord.lobby");
        let reliable = st
            .lobby_channels
            .get(&(lobby_id, channel_id))
            .copied()
            .unwrap_or(true);
        let Some(peer) = peer_of_user(&mut st, user_id) else {
            return DISCORD_RESULT_NOT_FOUND;
        };
        if let Some(lan) = lan() {
            let mut framed = Vec::with_capacity(8 + payload.len());
            framed.extend_from_slice(&lobby_id.to_le_bytes());
            framed.extend_from_slice(payload);
            lan.send(peer, SOCK_LOBBY_NET, channel_id, &framed, reliable, true, true);
        }
        DISCORD_RESULT_OK
    }
}

// ============================================================================
// IDiscordNetworkManager
// ============================================================================

pub fn network_vtable() -> IDiscordNetworkManager {
    IDiscordNetworkManager {
        get_peer_id: net_get_peer_id,
        flush: net_flush,
        open_peer: net_open_peer,
        update_peer: net_update_peer,
        close_peer: net_close_peer,
        open_channel: net_open_channel,
        close_channel: net_close_channel,
        send_message: net_send_message,
    }
}

ffi_fn! {
    unsafe extern "C" fn net_get_peer_id(
        _mgr: *mut IDiscordNetworkManager,
        peer_id: *mut DiscordNetworkPeerId,
    ) {
        if !peer_id.is_null() {
            unsafe { *peer_id = my_network_peer_id() };
        }
    }
}

ffi_fn! {
    unsafe extern "C" fn net_flush(_mgr: *mut IDiscordNetworkManager) -> i32 {
        if let Some(lan) = lan() {
            lan.tick();
        }
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn net_open_peer(
        mgr: *mut IDiscordNetworkManager,
        peer_id: DiscordNetworkPeerId,
        route_data: *const c_char,
    ) -> i32 {
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<NetworkManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        let route = read_cstr(route_data);
        let mut st = lock_sdk(&core.state, "discord.net");
        let resolved = peer_from_route(&route).or_else(|| peer_of_user(&mut st, peer_id as i64));
        st.net_peers.insert(peer_id, resolved);
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn net_update_peer(
        mgr: *mut IDiscordNetworkManager,
        peer_id: DiscordNetworkPeerId,
        route_data: *const c_char,
    ) -> i32 {
        unsafe { net_open_peer(mgr, peer_id, route_data) }
    }
}

ffi_fn! {
    unsafe extern "C" fn net_close_peer(
        mgr: *mut IDiscordNetworkManager,
        peer_id: DiscordNetworkPeerId,
    ) -> i32 {
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<NetworkManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        let mut st = lock_sdk(&core.state, "discord.net");
        if let Some(Some(peer)) = st.net_peers.remove(&peer_id)
            && let Some(lan) = lan()
        {
            lan.close(peer, Some(SOCK_NET));
        }
        st.net_channels.retain(|&(pid, _), _| pid != peer_id);
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn net_open_channel(
        mgr: *mut IDiscordNetworkManager,
        peer_id: DiscordNetworkPeerId,
        channel_id: DiscordNetworkChannelId,
        reliable: bool,
    ) -> i32 {
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<NetworkManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        lock_sdk(&core.state, "discord.net")
            .net_channels
            .insert((peer_id, channel_id), reliable);
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn net_close_channel(
        mgr: *mut IDiscordNetworkManager,
        peer_id: DiscordNetworkPeerId,
        channel_id: DiscordNetworkChannelId,
    ) -> i32 {
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<NetworkManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        lock_sdk(&core.state, "discord.net")
            .net_channels
            .remove(&(peer_id, channel_id));
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn net_send_message(
        mgr: *mut IDiscordNetworkManager,
        peer_id: DiscordNetworkPeerId,
        channel_id: DiscordNetworkChannelId,
        data: *mut u8,
        data_length: u32,
    ) -> i32 {
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<NetworkManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        let Some(payload) = (unsafe { bounded_payload(data, data_length, MAX_NETWORK_MESSAGE_LEN) })
        else {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        };
        let mut st = lock_sdk(&core.state, "discord.net");
        let reliable = st
            .net_channels
            .get(&(peer_id, channel_id))
            .copied()
            .unwrap_or(true);
        let peer = st
            .net_peers
            .get(&peer_id)
            .copied()
            .flatten()
            .or_else(|| peer_of_user(&mut st, peer_id as i64));
        let Some(peer) = peer else {
            return DISCORD_RESULT_NOT_FOUND;
        };
        if let Some(lan) = lan() {
            lan.send(peer, SOCK_NET, channel_id, payload, reliable, true, true);
        }
        DISCORD_RESULT_OK
    }
}

// ============================================================================
// IDiscordOverlayManager
// ============================================================================

pub fn overlay_vtable() -> IDiscordOverlayManager {
    IDiscordOverlayManager {
        is_enabled: overlay_is_enabled,
        is_locked: overlay_is_locked,
        set_locked: overlay_set_locked,
        open_activity_invite: overlay_open_activity_invite,
        open_guild_invite: overlay_open_guild_invite,
        open_voice_settings: overlay_open_voice_settings,
        init_drawing_dxgi: overlay_init_drawing_dxgi,
        on_present: overlay_on_present,
        forward_message: overlay_forward_message,
        key_event: overlay_key_event,
        char_event: overlay_char_event,
        mouse_button_event: overlay_mouse_button_event,
        mouse_motion_event: overlay_mouse_motion_event,
        ime_commit_text: overlay_ime_commit_text,
        ime_set_composition: overlay_ime_set_composition,
        ime_cancel_composition: overlay_ime_cancel_composition,
        set_ime_composition_range_callback: overlay_set_ime_composition_range_callback,
        set_ime_selection_bounds_callback: overlay_set_ime_selection_bounds_callback,
        is_point_inside_click_zone: overlay_is_point_inside_click_zone,
    }
}

ffi_fn! {
    unsafe extern "C" fn overlay_is_enabled(_mgr: *mut IDiscordOverlayManager, enabled: *mut bool) {
        if !enabled.is_null() {
            unsafe { *enabled = true };
        }
    }
}

ffi_fn! {
    unsafe extern "C" fn overlay_is_locked(_mgr: *mut IDiscordOverlayManager, locked: *mut bool) {
        if !locked.is_null() {
            let visible = OVERLAY_VISIBLE.load(Ordering::Acquire) || overlay::visible();
            unsafe { *locked = !visible };
        }
    }
}

ffi_fn! {
    unsafe extern "C" fn overlay_set_locked(
        mgr: *mut IDiscordOverlayManager,
        locked: bool,
        callback_data: *mut c_void,
        callback: ResultCallback,
    ) {
        if locked {
            overlay::close();
        } else {
            overlay::page("players", None);
        }
        let data = callback_data as usize;
        if let Some(core) = unsafe { core_of_mgr(mgr.cast::<OverlayManagerObj>(), |m| m.core) } {
            lock_sdk(&core.state, "discord.overlay").push_cb(move || {
                invoke_result(callback, data, DISCORD_RESULT_OK);
            });
        }
    }
}

ffi_fn! {
    unsafe extern "C" fn overlay_open_activity_invite(
        mgr: *mut IDiscordOverlayManager,
        _action_type: i32,
        callback_data: *mut c_void,
        callback: ResultCallback,
    ) {
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<OverlayManagerObj>(), |m| m.core) }) else {
            return;
        };
        let connect = {
            let st = lock_sdk(&core.state, "discord.overlay");
            st.activity
                .as_ref()
                .map(|a| a.secret_join.clone())
                .unwrap_or_default()
        };
        overlay::invite_dialog(&connect, None);
        let data = callback_data as usize;
        lock_sdk(&core.state, "discord.overlay").push_cb(move || {
            invoke_result(callback, data, DISCORD_RESULT_OK);
        });
    }
}

ffi_fn! {
    unsafe extern "C" fn overlay_open_guild_invite(
        mgr: *mut IDiscordOverlayManager,
        _code: *const c_char,
        callback_data: *mut c_void,
        callback: ResultCallback,
    ) {
        let data = callback_data as usize;
        if let Some(core) = unsafe { core_of_mgr(mgr.cast::<OverlayManagerObj>(), |m| m.core) } {
            lock_sdk(&core.state, "discord.overlay").push_cb(move || {
                invoke_result(callback, data, DISCORD_RESULT_OK);
            });
        }
    }
}

ffi_fn! {
    unsafe extern "C" fn overlay_open_voice_settings(
        mgr: *mut IDiscordOverlayManager,
        callback_data: *mut c_void,
        callback: ResultCallback,
    ) {
        let data = callback_data as usize;
        if let Some(core) = unsafe { core_of_mgr(mgr.cast::<OverlayManagerObj>(), |m| m.core) } {
            lock_sdk(&core.state, "discord.overlay").push_cb(move || {
                invoke_result(callback, data, DISCORD_RESULT_OK);
            });
        }
    }
}

ffi_fn! {
    unsafe extern "C" fn overlay_init_drawing_dxgi(
        _mgr: *mut IDiscordOverlayManager,
        _swapchain: *mut c_void,
        _use_message_forwarding: bool,
    ) -> i32 {
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn overlay_on_present(_mgr: *mut IDiscordOverlayManager) {}
}

ffi_fn! {
    unsafe extern "C" fn overlay_forward_message(_mgr: *mut IDiscordOverlayManager, _msg: *mut c_void) {}
}

ffi_fn! {
    unsafe extern "C" fn overlay_key_event(
        _mgr: *mut IDiscordOverlayManager,
        _down: bool,
        _key_code: *const c_char,
        _variant: i32,
    ) {}
}

ffi_fn! {
    unsafe extern "C" fn overlay_char_event(
        _mgr: *mut IDiscordOverlayManager,
        _character: *const c_char,
    ) {}
}

ffi_fn! {
    unsafe extern "C" fn overlay_mouse_button_event(
        _mgr: *mut IDiscordOverlayManager,
        _down: u8,
        _click_count: i32,
        _which: i32,
        _x: i32,
        _y: i32,
    ) {}
}

ffi_fn! {
    unsafe extern "C" fn overlay_mouse_motion_event(
        _mgr: *mut IDiscordOverlayManager,
        _x: i32,
        _y: i32,
    ) {}
}

ffi_fn! {
    unsafe extern "C" fn overlay_ime_commit_text(
        _mgr: *mut IDiscordOverlayManager,
        _text: *const c_char,
    ) {}
}

ffi_fn! {
    unsafe extern "C" fn overlay_ime_set_composition(
        _mgr: *mut IDiscordOverlayManager,
        _text: *const c_char,
        _underlines: *mut super::abi::DiscordImeUnderline,
        _underlines_length: u32,
        _from: i32,
        _to: i32,
    ) {}
}

ffi_fn! {
    unsafe extern "C" fn overlay_ime_cancel_composition(_mgr: *mut IDiscordOverlayManager) {}
}

ffi_fn! {
    unsafe extern "C" fn overlay_set_ime_composition_range_callback(
        _mgr: *mut IDiscordOverlayManager,
        _data: *mut c_void,
        _cb: Option<unsafe extern "C" fn(*mut c_void, i32, i32, *mut DiscordRect, u32)>,
    ) {}
}

ffi_fn! {
    unsafe extern "C" fn overlay_set_ime_selection_bounds_callback(
        _mgr: *mut IDiscordOverlayManager,
        _data: *mut c_void,
        _cb: Option<unsafe extern "C" fn(*mut c_void, DiscordRect, DiscordRect, bool)>,
    ) {}
}

ffi_fn! {
    unsafe extern "C" fn overlay_is_point_inside_click_zone(
        _mgr: *mut IDiscordOverlayManager,
        _x: i32,
        _y: i32,
    ) -> bool {
        false
    }
}

// ============================================================================
// IDiscordStorageManager
// ============================================================================

pub fn storage_vtable() -> IDiscordStorageManager {
    IDiscordStorageManager {
        read: storage_read,
        read_async: storage_read_async,
        read_async_partial: storage_read_async_partial,
        write: storage_write,
        write_async: storage_write_async,
        delete_: storage_delete,
        exists: storage_exists,
        count: storage_count,
        stat: storage_stat,
        stat_at: storage_stat_at,
        get_path: storage_get_path,
    }
}

fn storage_file_path(core: &CoreObject, name: *const c_char) -> Result<PathBuf, i32> {
    if name.is_null() {
        return Err(DISCORD_RESULT_INVALID_FILENAME);
    }
    let raw = read_cstr(name);
    if raw.is_empty() || raw.contains("..") || raw.contains('/') || raw.contains('\\') {
        return Err(DISCORD_RESULT_INVALID_FILENAME);
    }
    let safe = crate::util::local_store::file_name(&raw).ok_or(DISCORD_RESULT_INVALID_FILENAME)?;
    let dir = lock_sdk(&core.state, "discord.storage")
        .storage_dir()
        .ok_or(DISCORD_RESULT_INTERNAL_ERROR)?;
    Ok(dir.join(safe))
}

fn storage_list_files(core: &CoreObject) -> Vec<(String, u64, u64)> {
    let Some(dir) = lock_sdk(&core.state, "discord.storage").storage_dir() else {
        return Vec::new();
    };
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut files = Vec::new();
    for entry in rd.flatten() {
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_secs());
        files.push((name, meta.len(), mtime));
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    files
}

ffi_fn! {
    unsafe extern "C" fn storage_read(
        mgr: *mut IDiscordStorageManager,
        name: *const c_char,
        data: *mut u8,
        data_length: u32,
        read: *mut u32,
    ) -> i32 {
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<StorageManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        if data.is_null() && data_length > 0 {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        let path = match storage_file_path(core, name) {
            Ok(p) => p,
            Err(e) => return e,
        };
        let Ok(bytes) = std::fs::read(&path) else {
            return DISCORD_RESULT_NOT_FOUND;
        };
        let Ok(byte_len) = u32::try_from(bytes.len()) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        if byte_len > data_length {
            if !read.is_null() {
                unsafe { *read = byte_len };
            }
            return DISCORD_RESULT_INSUFFICIENT_BUFFER;
        }
        if !data.is_null() && !bytes.is_empty() {
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), data, bytes.len()) };
        }
        if !read.is_null() {
            unsafe { *read = byte_len };
        }
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn storage_read_async(
        mgr: *mut IDiscordStorageManager,
        name: *const c_char,
        callback_data: *mut c_void,
        callback: ReadAsyncCallback,
    ) {
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<StorageManagerObj>(), |m| m.core) }) else {
            return;
        };
        let cb_data = callback_data as usize;
        let outcome = storage_file_path(core, name).and_then(|p| {
            std::fs::read(&p).map_err(|_| DISCORD_RESULT_NOT_FOUND)
        });
        lock_sdk(&core.state, "discord.storage").push_cb(move || {
            if let Some(f) = callback {
                match outcome {
                    Ok(mut bytes) => {
                        if let Ok(len) = u32::try_from(bytes.len()) {
                            unsafe {
                                f(
                                    cb_data as *mut c_void,
                                    DISCORD_RESULT_OK,
                                    bytes.as_mut_ptr(),
                                    len,
                                );
                            }
                        } else {
                            unsafe {
                                f(
                                    cb_data as *mut c_void,
                                    DISCORD_RESULT_INTERNAL_ERROR,
                                    std::ptr::null_mut(),
                                    0,
                                );
                            }
                        }
                    }
                    Err(e) => unsafe {
                        f(cb_data as *mut c_void, e, std::ptr::null_mut(), 0);
                    },
                }
            }
        });
    }
}

ffi_fn! {
    unsafe extern "C" fn storage_read_async_partial(
        mgr: *mut IDiscordStorageManager,
        name: *const c_char,
        offset: u64,
        length: u64,
        callback_data: *mut c_void,
        callback: ReadAsyncCallback,
    ) {
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<StorageManagerObj>(), |m| m.core) }) else {
            return;
        };
        let cb_data = callback_data as usize;
        let outcome = storage_file_path(core, name).and_then(|p| {
            let bytes = std::fs::read(&p).map_err(|_| DISCORD_RESULT_NOT_FOUND)?;
            let start = usize::try_from(offset).unwrap_or(bytes.len()).min(bytes.len());
            let len = usize::try_from(length).unwrap_or(usize::MAX);
            let end = start.saturating_add(len).min(bytes.len());
            Ok(bytes[start..end].to_vec())
        });
        lock_sdk(&core.state, "discord.storage").push_cb(move || {
            if let Some(f) = callback {
                match outcome {
                    Ok(mut slice) => unsafe {
                        f(cb_data as *mut c_void, DISCORD_RESULT_OK, slice.as_mut_ptr(), slice.len() as u32);
                    },
                    Err(e) => unsafe {
                        f(cb_data as *mut c_void, e, std::ptr::null_mut(), 0);
                    },
                }
            }
        });
    }
}

ffi_fn! {
    unsafe extern "C" fn storage_write(
        mgr: *mut IDiscordStorageManager,
        name: *const c_char,
        data: *mut u8,
        data_length: u32,
    ) -> i32 {
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<StorageManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        let Some(bytes) = (unsafe { bounded_payload(data, data_length, MAX_STORAGE_WRITE_LEN) })
        else {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        };
        let path = match storage_file_path(core, name) {
            Ok(p) => p,
            Err(e) => return e,
        };
        if let Some(parent) = path.parent() {
            if std::fs::create_dir_all(parent).is_err() {
                return DISCORD_RESULT_INTERNAL_ERROR;
            }
            ipc::local_store("Discord", parent);
        }
        if std::fs::write(&path, bytes).is_err() {
            return DISCORD_RESULT_INTERNAL_ERROR;
        }
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn storage_write_async(
        mgr: *mut IDiscordStorageManager,
        name: *const c_char,
        data: *mut u8,
        data_length: u32,
        callback_data: *mut c_void,
        callback: ResultCallback,
    ) {
        let res = unsafe { storage_write(mgr, name, data, data_length) };
        let cb_data = callback_data as usize;
        if let Some(core) = unsafe { core_of_mgr(mgr.cast::<StorageManagerObj>(), |m| m.core) } {
            lock_sdk(&core.state, "discord.storage").push_cb(move || {
                invoke_result(callback, cb_data, res);
            });
        }
    }
}

ffi_fn! {
    unsafe extern "C" fn storage_delete(
        mgr: *mut IDiscordStorageManager,
        name: *const c_char,
    ) -> i32 {
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<StorageManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        let path = match storage_file_path(core, name) {
            Ok(p) => p,
            Err(e) => return e,
        };
        match std::fs::remove_file(&path) {
            Ok(()) => DISCORD_RESULT_OK,
            Err(_) => DISCORD_RESULT_NOT_FOUND,
        }
    }
}

ffi_fn! {
    unsafe extern "C" fn storage_exists(
        mgr: *mut IDiscordStorageManager,
        name: *const c_char,
        exists: *mut bool,
    ) -> i32 {
        if exists.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<StorageManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        let path = match storage_file_path(core, name) {
            Ok(p) => p,
            Err(e) => return e,
        };
        unsafe { *exists = path.is_file() };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn storage_count(mgr: *mut IDiscordStorageManager, count: *mut i32) {
        if count.is_null() {
            return;
        }
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<StorageManagerObj>(), |m| m.core) }) else {
            unsafe { *count = 0 };
            return;
        };
        unsafe { *count = storage_list_files(core).len() as i32 };
    }
}

ffi_fn! {
    unsafe extern "C" fn storage_stat(
        mgr: *mut IDiscordStorageManager,
        name: *const c_char,
        stat: *mut DiscordFileStat,
    ) -> i32 {
        if stat.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<StorageManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        let path = match storage_file_path(core, name) {
            Ok(p) => p,
            Err(e) => return e,
        };
        let Ok(meta) = std::fs::metadata(&path) else {
            return DISCORD_RESULT_NOT_FOUND;
        };
        if !meta.is_file() {
            return DISCORD_RESULT_NOT_FOUND;
        }
        let mut out = DiscordFileStat {
            size: meta.len(),
            last_modified: meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs()),
            ..Default::default()
        };
        let fname = path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        write_fixed_cstr(&mut out.filename, &fname);
        unsafe { *stat = out };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn storage_stat_at(
        mgr: *mut IDiscordStorageManager,
        index: i32,
        stat: *mut DiscordFileStat,
    ) -> i32 {
        if stat.is_null() || index < 0 {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<StorageManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        let files = storage_list_files(core);
        let Some((name, size, mtime)) = files.get(index as usize) else {
            return DISCORD_RESULT_NOT_FOUND;
        };
        let mut out = DiscordFileStat {
            size: *size,
            last_modified: *mtime,
            ..Default::default()
        };
        write_fixed_cstr(&mut out.filename, name);
        unsafe { *stat = out };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn storage_get_path(
        mgr: *mut IDiscordStorageManager,
        path: *mut c_char,
    ) -> i32 {
        if path.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<StorageManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        let Some(dir) = lock_sdk(&core.state, "discord.storage").storage_dir() else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        copy_cstr_out(path, DISCORD_PATH_LEN, &dir.to_string_lossy());
        DISCORD_RESULT_OK
    }
}

// ============================================================================
// IDiscordStoreManager (never unlocks SKUs or entitlements)
// ============================================================================

pub fn store_vtable() -> IDiscordStoreManager {
    IDiscordStoreManager {
        fetch_skus: store_fetch_skus,
        count_skus: store_count_skus,
        get_sku: store_get_sku,
        get_sku_at: store_get_sku_at,
        fetch_entitlements: store_fetch_entitlements,
        count_entitlements: store_count_entitlements,
        get_entitlement: store_get_entitlement,
        get_entitlement_at: store_get_entitlement_at,
        has_sku_entitlement: store_has_sku_entitlement,
        start_purchase: store_start_purchase,
    }
}

ffi_fn! {
    unsafe extern "C" fn store_fetch_skus(
        mgr: *mut IDiscordStoreManager,
        callback_data: *mut c_void,
        callback: ResultCallback,
    ) {
        let data = callback_data as usize;
        if let Some(core) = unsafe { core_of_mgr(mgr.cast::<StoreManagerObj>(), |m| m.core) } {
            lock_sdk(&core.state, "discord.store").push_cb(move || {
                invoke_result(callback, data, DISCORD_RESULT_SERVICE_UNAVAILABLE);
            });
        }
    }
}

ffi_fn! {
    unsafe extern "C" fn store_count_skus(_mgr: *mut IDiscordStoreManager, count: *mut i32) {
        if !count.is_null() {
            unsafe { *count = 0 };
        }
    }
}

ffi_fn! {
    unsafe extern "C" fn store_get_sku(
        _mgr: *mut IDiscordStoreManager,
        _sku_id: DiscordSnowflake,
        _sku: *mut DiscordSku,
    ) -> i32 {
        DISCORD_RESULT_NOT_FOUND
    }
}

ffi_fn! {
    unsafe extern "C" fn store_get_sku_at(
        _mgr: *mut IDiscordStoreManager,
        _index: i32,
        _sku: *mut DiscordSku,
    ) -> i32 {
        DISCORD_RESULT_NOT_FOUND
    }
}

ffi_fn! {
    unsafe extern "C" fn store_fetch_entitlements(
        mgr: *mut IDiscordStoreManager,
        callback_data: *mut c_void,
        callback: ResultCallback,
    ) {
        let data = callback_data as usize;
        if let Some(core) = unsafe { core_of_mgr(mgr.cast::<StoreManagerObj>(), |m| m.core) } {
            lock_sdk(&core.state, "discord.store").push_cb(move || {
                invoke_result(callback, data, DISCORD_RESULT_SERVICE_UNAVAILABLE);
            });
        }
    }
}

ffi_fn! {
    unsafe extern "C" fn store_count_entitlements(
        _mgr: *mut IDiscordStoreManager,
        count: *mut i32,
    ) {
        if !count.is_null() {
            unsafe { *count = 0 };
        }
    }
}

ffi_fn! {
    unsafe extern "C" fn store_get_entitlement(
        _mgr: *mut IDiscordStoreManager,
        _entitlement_id: DiscordSnowflake,
        _entitlement: *mut DiscordEntitlement,
    ) -> i32 {
        DISCORD_RESULT_NOT_FOUND
    }
}

ffi_fn! {
    unsafe extern "C" fn store_get_entitlement_at(
        _mgr: *mut IDiscordStoreManager,
        _index: i32,
        _entitlement: *mut DiscordEntitlement,
    ) -> i32 {
        DISCORD_RESULT_NOT_FOUND
    }
}

ffi_fn! {
    unsafe extern "C" fn store_has_sku_entitlement(
        _mgr: *mut IDiscordStoreManager,
        _sku_id: DiscordSnowflake,
        has_entitlement: *mut bool,
    ) -> i32 {
        if has_entitlement.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        unsafe { *has_entitlement = false };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn store_start_purchase(
        mgr: *mut IDiscordStoreManager,
        _sku_id: DiscordSnowflake,
        callback_data: *mut c_void,
        callback: ResultCallback,
    ) {
        let data = callback_data as usize;
        if let Some(core) = unsafe { core_of_mgr(mgr.cast::<StoreManagerObj>(), |m| m.core) } {
            lock_sdk(&core.state, "discord.store").push_cb(move || {
                invoke_result(callback, data, DISCORD_RESULT_SERVICE_UNAVAILABLE);
            });
        }
    }
}

// ============================================================================
// IDiscordVoiceManager
// ============================================================================

pub fn voice_vtable() -> IDiscordVoiceManager {
    IDiscordVoiceManager {
        get_input_mode: voice_get_input_mode,
        set_input_mode: voice_set_input_mode,
        is_self_mute: voice_is_self_mute,
        set_self_mute: voice_set_self_mute,
        is_self_deaf: voice_is_self_deaf,
        set_self_deaf: voice_set_self_deaf,
        is_local_mute: voice_is_local_mute,
        set_local_mute: voice_set_local_mute,
        get_local_volume: voice_get_local_volume,
        set_local_volume: voice_set_local_volume,
    }
}

ffi_fn! {
    unsafe extern "C" fn voice_get_input_mode(
        mgr: *mut IDiscordVoiceManager,
        input_mode: *mut DiscordInputMode,
    ) -> i32 {
        if input_mode.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<VoiceManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        unsafe { *input_mode = lock_sdk(&core.state, "discord.voice").voice_input_mode };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn voice_set_input_mode(
        mgr: *mut IDiscordVoiceManager,
        input_mode: DiscordInputMode,
        callback_data: *mut c_void,
        callback: ResultCallback,
    ) {
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<VoiceManagerObj>(), |m| m.core) }) else {
            return;
        };
        let data = callback_data as usize;
        let mut st = lock_sdk(&core.state, "discord.voice");
        st.voice_input_mode = input_mode;
        st.push_cb(move || invoke_result(callback, data, DISCORD_RESULT_OK));
    }
}

ffi_fn! {
    unsafe extern "C" fn voice_is_self_mute(
        mgr: *mut IDiscordVoiceManager,
        mute: *mut bool,
    ) -> i32 {
        if mute.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<VoiceManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        unsafe { *mute = lock_sdk(&core.state, "discord.voice").voice_self_mute };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn voice_set_self_mute(
        mgr: *mut IDiscordVoiceManager,
        mute: bool,
    ) -> i32 {
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<VoiceManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        lock_sdk(&core.state, "discord.voice").voice_self_mute = mute;
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn voice_is_self_deaf(
        mgr: *mut IDiscordVoiceManager,
        deaf: *mut bool,
    ) -> i32 {
        if deaf.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<VoiceManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        unsafe { *deaf = lock_sdk(&core.state, "discord.voice").voice_self_deaf };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn voice_set_self_deaf(
        mgr: *mut IDiscordVoiceManager,
        deaf: bool,
    ) -> i32 {
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<VoiceManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        lock_sdk(&core.state, "discord.voice").voice_self_deaf = deaf;
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn voice_is_local_mute(
        mgr: *mut IDiscordVoiceManager,
        user_id: DiscordSnowflake,
        mute: *mut bool,
    ) -> i32 {
        if mute.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<VoiceManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        let v = lock_sdk(&core.state, "discord.voice")
            .voice_local_mute
            .get(&user_id)
            .copied()
            .unwrap_or(false);
        unsafe { *mute = v };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn voice_set_local_mute(
        mgr: *mut IDiscordVoiceManager,
        user_id: DiscordSnowflake,
        mute: bool,
    ) -> i32 {
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<VoiceManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        lock_sdk(&core.state, "discord.voice")
            .voice_local_mute
            .insert(user_id, mute);
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn voice_get_local_volume(
        mgr: *mut IDiscordVoiceManager,
        user_id: DiscordSnowflake,
        volume: *mut u8,
    ) -> i32 {
        if volume.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<VoiceManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        let v = lock_sdk(&core.state, "discord.voice")
            .voice_local_volume
            .get(&user_id)
            .copied()
            .unwrap_or(100);
        unsafe { *volume = v };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn voice_set_local_volume(
        mgr: *mut IDiscordVoiceManager,
        user_id: DiscordSnowflake,
        volume: u8,
    ) -> i32 {
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<VoiceManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        lock_sdk(&core.state, "discord.voice")
            .voice_local_volume
            .insert(user_id, volume.min(200));
        DISCORD_RESULT_OK
    }
}

// ============================================================================
// IDiscordAchievementManager
// ============================================================================

pub fn achievement_vtable() -> IDiscordAchievementManager {
    IDiscordAchievementManager {
        set_user_achievement: ach_set,
        fetch_user_achievements: ach_fetch,
        count_user_achievements: ach_count,
        get_user_achievement: ach_get,
        get_user_achievement_at: ach_get_at,
    }
}

ffi_fn! {
    unsafe extern "C" fn ach_set(
        mgr: *mut IDiscordAchievementManager,
        achievement_id: DiscordSnowflake,
        percent_complete: u8,
        callback_data: *mut c_void,
        callback: ResultCallback,
    ) {
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<super::state::AchievementManagerObj>(), |m| m.core) }) else {
            return;
        };
        let data = callback_data as usize;
        let pct = percent_complete.min(100);
        let mut st = lock_sdk(&core.state, "discord.ach");
        st.achievements.insert(achievement_id, (pct, String::new()));
        st.push_cb(move || invoke_result(callback, data, DISCORD_RESULT_OK));
    }
}

ffi_fn! {
    unsafe extern "C" fn ach_fetch(
        mgr: *mut IDiscordAchievementManager,
        callback_data: *mut c_void,
        callback: ResultCallback,
    ) {
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<super::state::AchievementManagerObj>(), |m| m.core) }) else {
            return;
        };
        let data = callback_data as usize;
        lock_sdk(&core.state, "discord.ach").push_cb(move || {
            invoke_result(callback, data, DISCORD_RESULT_OK);
        });
    }
}

ffi_fn! {
    unsafe extern "C" fn ach_count(mgr: *mut IDiscordAchievementManager, count: *mut i32) {
        if count.is_null() {
            return;
        }
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<super::state::AchievementManagerObj>(), |m| m.core) }) else {
            unsafe { *count = 0 };
            return;
        };
        unsafe { *count = lock_sdk(&core.state, "discord.ach").achievements.len() as i32 };
    }
}

ffi_fn! {
    unsafe extern "C" fn ach_get(
        mgr: *mut IDiscordAchievementManager,
        achievement_id: DiscordSnowflake,
        out: *mut DiscordUserAchievement,
    ) -> i32 {
        if out.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<super::state::AchievementManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        let st = lock_sdk(&core.state, "discord.ach");
        let Some((pct, unlocked_at)) = st.achievements.get(&achievement_id) else {
            return DISCORD_RESULT_NOT_FOUND;
        };
        let mut a = DiscordUserAchievement {
            user_id: my_user_id(),
            achievement_id,
            percent_complete: *pct,
            ..Default::default()
        };
        write_fixed_cstr(&mut a.unlocked_at, unlocked_at);
        unsafe { *out = a };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn ach_get_at(
        mgr: *mut IDiscordAchievementManager,
        index: i32,
        out: *mut DiscordUserAchievement,
    ) -> i32 {
        if out.is_null() || index < 0 {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<super::state::AchievementManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        let st = lock_sdk(&core.state, "discord.ach");
        let Some((aid, (pct, unlocked_at))) = st.achievements.iter().nth(index as usize) else {
            return DISCORD_RESULT_NOT_FOUND;
        };
        let mut a = DiscordUserAchievement {
            user_id: my_user_id(),
            achievement_id: *aid,
            percent_complete: *pct,
            ..Default::default()
        };
        write_fixed_cstr(&mut a.unlocked_at, unlocked_at);
        unsafe { *out = a };
        DISCORD_RESULT_OK
    }
}
