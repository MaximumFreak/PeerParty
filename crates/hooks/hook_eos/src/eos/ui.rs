//! EOS_UI, Epic's social overlay, answered by PeerParty's overlay: `ShowFriends` opens
//! its Players page, `ShowNativeProfile` / `ShowBlockPlayer` / `ShowReportPlayer` a
//! player's page, and games listening for the display settings hear PeerParty's overlay
//! open and close as Epic's. Without a launcher to show the overlay, `ShowFriends` and
//! the rest complete with `EOS_NotConfigured`, as on a platform without the overlay.
//!
//! Layouts: eos_ui_types.h (SDK 1.19).

use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

use super::abi::result::*;
use super::abi::{CompletionId, CompletionTwoIds};
use super::ids;
use super::{Kind, add_listener, call, for_each_listener, later, remove_listener};

/// EOS_NotConfigured (31 is EOS_Invalid_Sandbox).
const NOT_CONFIGURED: i32 = 14;
/// EOS_UI_ENotificationLocation::EOS_UNL_TopRight.
const NOTIFY_TOP_RIGHT: i32 = 1;

struct UiState {
    paused: AtomicBool,
    notification_location: AtomicI32,
    toggle_key: AtomicI32,
    toggle_button: AtomicI32,
}

impl UiState {
    const fn new() -> Self {
        Self {
            paused: AtomicBool::new(false),
            notification_location: AtomicI32::new(NOTIFY_TOP_RIGHT),
            toggle_key: AtomicI32::new(0),
            toggle_button: AtomicI32::new(0),
        }
    }
}

static STATE: UiState = UiState::new();

#[expect(non_snake_case, reason = "EOS C ABI struct fields")]
#[repr(C)]
struct LocalUserOptions {
    ApiVersion: i32,
    LocalUserId: usize,
}

#[expect(non_snake_case, reason = "EOS C ABI struct fields")]
#[repr(C)]
struct LocalTargetOptions {
    ApiVersion: i32,
    LocalUserId: usize,
    TargetUserId: usize,
}

#[expect(non_snake_case, reason = "EOS C ABI struct fields")]
#[repr(C)]
struct PauseOptions {
    ApiVersion: i32,
    bIsPaused: i32,
}

#[expect(non_snake_case, reason = "EOS C ABI struct fields")]
#[repr(C)]
struct DisplayPreferenceOptions {
    ApiVersion: i32,
    NotificationLocation: i32,
}

#[expect(non_snake_case, reason = "EOS C ABI struct fields")]
#[repr(C)]
struct KeyCombinationOptions {
    ApiVersion: i32,
    KeyCombination: i32,
}

#[expect(non_snake_case, reason = "EOS C ABI struct fields")]
#[repr(C)]
struct ButtonCombinationOptions {
    ApiVersion: i32,
    ButtonCombination: i32,
}

#[expect(non_snake_case, reason = "EOS C ABI struct fields")]
#[repr(C)]
struct DisplaySettingsInfo {
    ClientData: usize,
    bIsVisible: i32,
    bIsExclusiveInput: i32,
}

pub(crate) fn resolve(name: &str) -> Option<usize> {
    Some(match name {
        "EOS_UI_ShowFriends" => show_friends as *const () as usize,
        "EOS_UI_HideFriends" => hide_friends as *const () as usize,
        "EOS_UI_GetFriendsVisible" => friends_visible as *const () as usize,
        "EOS_UI_GetFriendsExclusiveInput" => friends_visible as *const () as usize,
        "EOS_UI_ShowNativeProfile" | "EOS_UI_ShowBlockPlayer" | "EOS_UI_ShowReportPlayer" => {
            show_profile as *const () as usize
        }
        "EOS_UI_AddNotifyDisplaySettingsUpdated" => notify_display as *const () as usize,
        "EOS_UI_RemoveNotifyDisplaySettingsUpdated" => remove_notify as *const () as usize,
        "EOS_UI_AcknowledgeEventId" | "EOS_UI_PrePresent" | "EOS_UI_ReportInputState" => {
            success as *const () as usize
        }
        "EOS_UI_PauseSocialOverlay" => pause_overlay as *const () as usize,
        "EOS_UI_IsSocialOverlayPaused" => is_overlay_paused as *const () as usize,
        "EOS_UI_SetDisplayPreference" => set_display_preference as *const () as usize,
        "EOS_UI_GetNotificationLocationPreference" => {
            get_notification_location as *const () as usize
        }
        "EOS_UI_SetToggleFriendsKey" => set_toggle_key as *const () as usize,
        "EOS_UI_GetToggleFriendsKey" => get_toggle_key as *const () as usize,
        "EOS_UI_IsValidKeyCombination" => is_valid_combination as *const () as usize,
        "EOS_UI_SetToggleFriendsButton" => set_toggle_button as *const () as usize,
        "EOS_UI_GetToggleFriendsButton" => get_toggle_button as *const () as usize,
        "EOS_UI_IsValidButtonCombination" => is_valid_combination as *const () as usize,
        _ => return None,
    })
}

fn user(o: *const LocalUserOptions) -> usize {
    if o.is_null() {
        0
    } else {
        // SAFETY: `o` is non-null and points to a caller-provided `LocalUserOptions` struct.
        unsafe { (*o).LocalUserId }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn show_friends(_h: usize, o: *const LocalUserOptions, cd: usize, cb: usize) {
        let local = user(o);
        let r = if crate::overlay::page("friends", None) { SUCCESS } else { NOT_CONFIGURED };
        // SAFETY: `cb` is the game's EOS completion callback for `CompletionId`.
        later(move || unsafe { call(cb, &CompletionId { ResultCode: r, ClientData: cd, Id: local }) });
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn hide_friends(_h: usize, o: *const LocalUserOptions, cd: usize, cb: usize) {
        let local = user(o);
        crate::overlay::close();
        // SAFETY: `cb` is the game's EOS completion callback for `CompletionId`.
        later(move || unsafe { call(cb, &CompletionId { ResultCode: SUCCESS, ClientData: cd, Id: local }) });
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn friends_visible(_h: usize, _o: *const LocalUserOptions) -> i32 {
        i32::from(crate::overlay::visible())
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn show_profile(_h: usize, o: *const LocalTargetOptions, cd: usize, cb: usize) {
        let (local, target) = if o.is_null() {
            (0, 0)
        } else {
            // SAFETY: `o` is non-null and points to a caller-provided `LocalTargetOptions` struct.
            unsafe { ((*o).LocalUserId, (*o).TargetUserId) }
        };
        let peer = ids::peer_of_epic(target);
        let r = if crate::overlay::page("profile", peer) { SUCCESS } else { NOT_CONFIGURED };
        // SAFETY: `cb` is the game's EOS completion callback for `CompletionTwoIds`.
        later(move || unsafe { call(cb, &CompletionTwoIds { ResultCode: r, ClientData: cd, First: local, Second: target }) });
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn notify_display(_h: usize, _o: usize, cd: usize, f: usize) -> u64 {
        add_listener(Kind::DisplaySettings, f, cd, None)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn remove_notify(_h: usize, id: u64) {
        remove_listener(id);
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn success(_h: usize, _o: usize) -> i32 {
        SUCCESS
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn pause_overlay(_h: usize, o: *const PauseOptions) -> i32 {
        if o.is_null() {
            return INVALID_PARAMETERS;
        }
        // SAFETY: `o` is non-null and points to a caller-provided `PauseOptions` struct.
        STATE.paused.store(unsafe { (*o).bIsPaused } != 0, Ordering::Relaxed);
        SUCCESS
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn is_overlay_paused(_h: usize, _o: usize) -> i32 {
        i32::from(STATE.paused.load(Ordering::Relaxed))
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn set_display_preference(
        _h: usize,
        o: *const DisplayPreferenceOptions,
    ) -> i32 {
        if o.is_null() {
            return INVALID_PARAMETERS;
        }
        STATE
            .notification_location
            // SAFETY: `o` is non-null and points to a caller-provided `DisplayPreferenceOptions` struct.
            .store(unsafe { (*o).NotificationLocation }, Ordering::Relaxed);
        SUCCESS
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn get_notification_location(_h: usize) -> i32 {
        STATE.notification_location.load(Ordering::Relaxed)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn set_toggle_key(_h: usize, o: *const KeyCombinationOptions) -> i32 {
        if o.is_null() {
            return INVALID_PARAMETERS;
        }
        STATE
            .toggle_key
            // SAFETY: `o` is non-null and points to a caller-provided `KeyCombinationOptions` struct.
            .store(unsafe { (*o).KeyCombination }, Ordering::Relaxed);
        SUCCESS
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn get_toggle_key(_h: usize, _o: usize) -> i32 {
        STATE.toggle_key.load(Ordering::Relaxed)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn set_toggle_button(
        _h: usize,
        o: *const ButtonCombinationOptions,
    ) -> i32 {
        if o.is_null() {
            return INVALID_PARAMETERS;
        }
        STATE
            .toggle_button
            // SAFETY: `o` is non-null and points to a caller-provided `ButtonCombinationOptions` struct.
            .store(unsafe { (*o).ButtonCombination }, Ordering::Relaxed);
        SUCCESS
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn get_toggle_button(_h: usize, _o: usize) -> i32 {
        STATE.toggle_button.load(Ordering::Relaxed)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn is_valid_combination(_h: usize, combo: i32) -> i32 {
        i32::from(combo != 0)
    }
}

/// PeerParty's overlay opened or closed (overlay.rs tells every `OverlayListener`):
/// `DisplaySettingsUpdated` on the game's tick.
pub(crate) fn overlay_visible(on: bool) {
    later(move || {
        for_each_listener(Kind::DisplaySettings, None, |f, cd| {
            let info = DisplaySettingsInfo {
                ClientData: cd,
                bIsVisible: i32::from(on),
                bIsExclusiveInput: i32::from(on),
            };
            // SAFETY: `f` was registered via `EOS_UI_AddNotifyDisplaySettingsUpdated` for `DisplaySettingsInfo`.
            unsafe { call(f, &info) };
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};

    #[test]
    fn resolve_covers_ui_exports_and_rejects_unknown() {
        for name in [
            "EOS_UI_ShowFriends",
            "EOS_UI_HideFriends",
            "EOS_UI_GetFriendsVisible",
            "EOS_UI_GetFriendsExclusiveInput",
            "EOS_UI_ShowNativeProfile",
            "EOS_UI_ShowBlockPlayer",
            "EOS_UI_ShowReportPlayer",
            "EOS_UI_AddNotifyDisplaySettingsUpdated",
            "EOS_UI_RemoveNotifyDisplaySettingsUpdated",
            "EOS_UI_AcknowledgeEventId",
            "EOS_UI_PauseSocialOverlay",
            "EOS_UI_IsSocialOverlayPaused",
            "EOS_UI_SetDisplayPreference",
            "EOS_UI_GetNotificationLocationPreference",
            "EOS_UI_SetToggleFriendsKey",
            "EOS_UI_GetToggleFriendsKey",
            "EOS_UI_IsValidKeyCombination",
            "EOS_UI_SetToggleFriendsButton",
            "EOS_UI_GetToggleFriendsButton",
            "EOS_UI_IsValidButtonCombination",
            "EOS_UI_PrePresent",
            "EOS_UI_ReportInputState",
        ] {
            assert!(resolve(name).is_some(), "missing {name}");
        }
        assert!(resolve("EOS_UI_Unknown").is_none());
    }

    #[test]
    fn overlay_pause_preferences_and_toggle_bindings_round_trip() {
        let _guard = super::super::test_lock();
        assert_eq!(
            // SAFETY: Null options pointer is checked before dereferencing.
            unsafe { pause_overlay(0, std::ptr::null()) },
            INVALID_PARAMETERS
        );
        let pause_on = PauseOptions {
            ApiVersion: 1,
            bIsPaused: 1,
        };
        let pause_off = PauseOptions {
            ApiVersion: 1,
            bIsPaused: 0,
        };
        // SAFETY: `pause_on` is a valid stack `PauseOptions`.
        assert_eq!(unsafe { pause_overlay(0, &pause_on) }, SUCCESS);
        // SAFETY: `is_overlay_paused` ignores both arguments.
        assert_eq!(unsafe { is_overlay_paused(0, 0) }, 1);
        // SAFETY: `pause_off` is a valid stack `PauseOptions`.
        assert_eq!(unsafe { pause_overlay(0, &pause_off) }, SUCCESS);
        // SAFETY: `is_overlay_paused` ignores both arguments.
        assert_eq!(unsafe { is_overlay_paused(0, 0) }, 0);

        let pref = DisplayPreferenceOptions {
            ApiVersion: 1,
            NotificationLocation: 2,
        };
        // SAFETY: `pref` is a valid stack `DisplayPreferenceOptions`.
        assert_eq!(unsafe { set_display_preference(0, &pref) }, SUCCESS);
        // SAFETY: `get_notification_location` ignores its handle argument.
        assert_eq!(unsafe { get_notification_location(0) }, 2);

        let key = KeyCombinationOptions {
            ApiVersion: 1,
            KeyCombination: 0x10028,
        };
        // SAFETY: `key` is a valid stack `KeyCombinationOptions`.
        assert_eq!(unsafe { set_toggle_key(0, &key) }, SUCCESS);
        // SAFETY: `get_toggle_key` ignores both arguments.
        assert_eq!(unsafe { get_toggle_key(0, 0) }, 0x10028);
        // SAFETY: `is_valid_combination` operates only on the integer value.
        assert_eq!(unsafe { is_valid_combination(0, 0x10028) }, 1);
        // SAFETY: `is_valid_combination` operates only on the integer value.
        assert_eq!(unsafe { is_valid_combination(0, 0) }, 0);

        let btn = ButtonCombinationOptions {
            ApiVersion: 1,
            ButtonCombination: 0x10,
        };
        // SAFETY: `btn` is a valid stack `ButtonCombinationOptions`.
        assert_eq!(unsafe { set_toggle_button(0, &btn) }, SUCCESS);
        // SAFETY: `get_toggle_button` ignores both arguments.
        assert_eq!(unsafe { get_toggle_button(0, 0) }, 0x10);
    }

    #[test]
    fn toggle_key_and_hide_friends_complete_cleanly() {
        let _guard = super::super::test_lock();
        // SAFETY: `success` ignores both arguments.
        assert_eq!(unsafe { success(0, 0) }, SUCCESS);
        static GOT_RES: AtomicI32 = AtomicI32::new(-1);
        static GOT_CD: AtomicUsize = AtomicUsize::new(0);
        static GOT_ID: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "system" fn cb(info: *const CompletionId) {
            // SAFETY: `hide_friends` passes a valid `&CompletionId`.
            let info = unsafe { &*info };
            GOT_RES.store(info.ResultCode, Ordering::SeqCst);
            GOT_CD.store(info.ClientData, Ordering::SeqCst);
            GOT_ID.store(info.Id, Ordering::SeqCst);
        }
        let opts = LocalUserOptions {
            ApiVersion: 1,
            LocalUserId: 0x42,
        };
        // SAFETY: `opts` is valid for the call and `cb` matches `CompletionId`.
        unsafe { hide_friends(0, &opts, 0x99, cb as *const () as usize) };
        super::super::run_later();
        assert_eq!(GOT_RES.load(Ordering::SeqCst), SUCCESS);
        assert_eq!(GOT_CD.load(Ordering::SeqCst), 0x99);
        assert_eq!(GOT_ID.load(Ordering::SeqCst), 0x42);

        // Null options still completes with Id = 0.
        // SAFETY: Null options pointer is handled safely and `cb` matches `CompletionId`.
        unsafe { hide_friends(0, std::ptr::null(), 0x77, cb as *const () as usize) };
        super::super::run_later();
        assert_eq!(GOT_ID.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn overlay_visible_notifies_and_stops_after_remove() {
        let _guard = super::super::test_lock();
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        static LAST_VIS: AtomicI32 = AtomicI32::new(-1);
        static LAST_EXCL: AtomicI32 = AtomicI32::new(-1);
        unsafe extern "system" fn on_display(info: *const DisplaySettingsInfo) {
            // SAFETY: `overlay_visible` passes a valid `&DisplaySettingsInfo`.
            let info = unsafe { &*info };
            CALLS.fetch_add(1, Ordering::SeqCst);
            LAST_VIS.store(info.bIsVisible, Ordering::SeqCst);
            LAST_EXCL.store(info.bIsExclusiveInput, Ordering::SeqCst);
        }
        // SAFETY: `on_display` matches the `DisplaySettingsInfo` callback signature.
        let id = unsafe { notify_display(0, 0, 0x123, on_display as *const () as usize) };
        assert_ne!(id, 0);
        overlay_visible(true);
        super::super::run_later();
        assert_eq!(CALLS.load(Ordering::SeqCst), 1);
        assert_eq!(
            (
                LAST_VIS.load(Ordering::SeqCst),
                LAST_EXCL.load(Ordering::SeqCst)
            ),
            (1, 1)
        );

        overlay_visible(false);
        super::super::run_later();
        assert_eq!(CALLS.load(Ordering::SeqCst), 2);
        assert_eq!(
            (
                LAST_VIS.load(Ordering::SeqCst),
                LAST_EXCL.load(Ordering::SeqCst)
            ),
            (0, 0)
        );

        // SAFETY: `id` was returned by `notify_display`.
        unsafe { remove_notify(0, id) };
        overlay_visible(true);
        super::super::run_later();
        assert_eq!(CALLS.load(Ordering::SeqCst), 2);
    }
}
