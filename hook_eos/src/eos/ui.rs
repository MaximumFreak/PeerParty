//! EOS_UI, Epic's social overlay, answered by PeerParty's overlay: `ShowFriends` opens
//! its Players page, `ShowNativeProfile` / `ShowBlockPlayer` / `ShowReportPlayer` a
//! player's page, and games listening for the display settings hear PeerParty's overlay
//! open and close as Epic's. Without a launcher to show the overlay, `ShowFriends` and
//! the rest complete with `EOS_NotConfigured`, as on a platform without the overlay.
//!
//! Layouts: eos_ui_types.h (SDK 1.19).

use super::abi::result::*;
use super::abi::{CompletionId, CompletionTwoIds};
use super::ids;
use super::{Kind, add_listener, call, for_each_listener, later, remove_listener};

/// EOS_NotConfigured (31 is EOS_Invalid_Sandbox).
const NOT_CONFIGURED: i32 = 14;

#[allow(non_snake_case)]
#[repr(C)]
struct LocalUserOptions {
    ApiVersion: i32,
    LocalUserId: usize,
}

#[allow(non_snake_case)]
#[repr(C)]
struct LocalTargetOptions {
    ApiVersion: i32,
    LocalUserId: usize,
    TargetUserId: usize,
}

#[allow(non_snake_case)]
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
        "EOS_UI_SetToggleFriendsKey" | "EOS_UI_SetToggleFriendsButton" => {
            success as *const () as usize
        }
        _ => return None,
    })
}

fn user(o: *const LocalUserOptions) -> usize {
    if o.is_null() {
        0
    } else {
        unsafe { (*o).LocalUserId }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn show_friends(_h: usize, o: *const LocalUserOptions, cd: usize, cb: usize) {
        let local = user(o);
        let r = if crate::overlay::page("friends", None) { SUCCESS } else { NOT_CONFIGURED };
        later(move || unsafe { call(cb, &CompletionId { ResultCode: r, ClientData: cd, Id: local }) });
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn hide_friends(_h: usize, o: *const LocalUserOptions, cd: usize, cb: usize) {
        let local = user(o);
        crate::overlay::close();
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
        let (local, target) = if o.is_null() { (0, 0) } else { unsafe { ((*o).LocalUserId, (*o).TargetUserId) } };
        let peer = ids::peer_of_epic(target);
        let r = if crate::overlay::page("profile", peer) { SUCCESS } else { NOT_CONFIGURED };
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
            "EOS_UI_SetToggleFriendsKey",
            "EOS_UI_SetToggleFriendsButton",
        ] {
            assert!(resolve(name).is_some(), "missing {name}");
        }
        assert!(resolve("EOS_UI_Unknown").is_none());
    }

    #[test]
    fn toggle_key_and_hide_friends_complete_cleanly() {
        let _guard = super::super::test_lock();
        assert_eq!(unsafe { success(0, 0) }, SUCCESS);
        static GOT_RES: AtomicI32 = AtomicI32::new(-1);
        static GOT_CD: AtomicUsize = AtomicUsize::new(0);
        static GOT_ID: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "system" fn cb(info: *const CompletionId) {
            let info = unsafe { &*info };
            GOT_RES.store(info.ResultCode, Ordering::SeqCst);
            GOT_CD.store(info.ClientData, Ordering::SeqCst);
            GOT_ID.store(info.Id, Ordering::SeqCst);
        }
        let opts = LocalUserOptions {
            ApiVersion: 1,
            LocalUserId: 0x42,
        };
        unsafe { hide_friends(0, &opts, 0x99, cb as *const () as usize) };
        super::super::run_later();
        assert_eq!(GOT_RES.load(Ordering::SeqCst), SUCCESS);
        assert_eq!(GOT_CD.load(Ordering::SeqCst), 0x99);
        assert_eq!(GOT_ID.load(Ordering::SeqCst), 0x42);

        // Null options still completes with Id = 0.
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
            let info = unsafe { &*info };
            CALLS.fetch_add(1, Ordering::SeqCst);
            LAST_VIS.store(info.bIsVisible, Ordering::SeqCst);
            LAST_EXCL.store(info.bIsExclusiveInput, Ordering::SeqCst);
        }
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

        unsafe { remove_notify(0, id) };
        overlay_visible(true);
        super::super::run_later();
        assert_eq!(CALLS.load(Ordering::SeqCst), 2);
    }
}
