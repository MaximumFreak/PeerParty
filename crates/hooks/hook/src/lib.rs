//! Injected into the game before its entry point: watches SDK modules load and gives
//! each one's multiplayer calls PeerParty's backend (watch/mod.rs). A loaded EasyAntiCheat or
//! BattlEye module stops the process, as does an EOS Anti-Cheat session (eos.rs).

#![deny(clippy::undocumented_unsafe_blocks)]
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::panic, clippy::unreachable)
)]

// Shared infrastructure (re-exported from `peerparty_hook_rt` where extracted).
pub(crate) use peerparty_hook_rt::{log, log_throttled, util};
mod config;
mod curl;
mod host;
mod https;
mod hub;
mod sdk_shim;
mod service_types;
mod sys;

// The process: module watching, the host's pipe, the overlay, the LAN engine.
mod child;
mod cpu;
mod instance;
mod invite;
mod ipc;
mod net;
mod overlay;
pub(crate) use peerparty_hook_saves::saves;
mod screen_prefs;
mod voice;
mod vr;
mod watch;

// Input, video, overlapped I/O dispatch, and per-instance window/viewport spoofing.
mod input;
mod overlapped;
mod video;
mod window;

// The SDK layers.
mod accelbyte;
mod beamable;
mod bethesda;
mod blaze;
mod braincloud;
mod coherence;
mod colyseus;
mod demonware;
mod discord;
mod eos;
mod galaxy;
mod gamespy;
mod gfwl;
mod hydra;
mod lootlocker;
mod nakama;
mod normcore;
mod photon;
mod playfab;
mod pragma;
mod pros;
mod rallyhere;
mod shift;
mod steam;
mod ubisoft;
mod ugs;
mod xboxlive;
// new_sdk:hook-mod-end

#[cfg(test)]
mod untrusted_tests;

/// A test that needs something this PC may not have (an SDK DLL from an installed game,
/// named by a PPTEST_* variable) and returns without it says so on stderr; with
/// `PPTEST_REQUIRE=1` (a run that should have everything) it fails instead, so a missing
/// file can't pass for a test that ran.
#[cfg(test)]
pub(crate) use peerparty_hook_rt::skip_test as skip;

use std::panic::AssertUnwindSafe;

use windows_sys::Win32::System::SystemServices::DLL_PROCESS_ATTACH;

/// Registers the unified host capability adapter and static hub tables (idempotent).
pub(crate) fn register_host_services() {
    peerparty_hook_rt::host::set_host(&host::HookHost);
    hub::init_tables();
}

/// Pins the hook DLL in process memory so an unexpected `FreeLibrary` can never unmap
/// active detours while game threads are executing through them.
///
/// Returns `true` when `GetModuleHandleExW` succeeded.
fn pin_self() -> bool {
    use windows_sys::Win32::Foundation::HMODULE;
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_PIN, GetModuleHandleExW,
    };
    let mut pinned: HMODULE = std::ptr::null_mut();
    // SAFETY: `DllMain` is a valid code address inside this module and `pinned` is a valid local out-pointer.
    let ok = unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_PIN,
            DllMain as *const () as *const u16,
            &mut pinned,
        )
    };
    ok != 0
}

/// DLL entry point invoked by the Windows loader on process attach.
#[unsafe(no_mangle)]
pub extern "system" fn DllMain(
    module: *mut core::ffi::c_void,
    reason: u32,
    _: *mut core::ffi::c_void,
) -> i32 {
    if reason == DLL_PROCESS_ATTACH {
        // LoadLibrary of the hook runs on the game's main thread, under the
        // loader lock, before the entry point. Keep going even if init panics
        // so a bug here doesn't fail the load with an empty error.
        let _ = std::panic::catch_unwind(AssertUnwindSafe(|| {
            let pinned_ok = pin_self();
            // Before any lock of core's traced mutexes is taken: what a wait on one finds goes to the log
            // (`deadlock: ...` for a cycle or a lock held twice, `lock: ...` for a gone holder or a long wait).
            peerparty_core::sync::set_reporter(|text| log!("{text}"));
            watch::init(module);
            if !pinned_ok {
                log!("hook: GetModuleHandleExW failed to pin hook DLL in process memory");
            }
            loaded();
        }));
    }
    1
}

/// Tells PeerParty the hook is in (its event, made before the game ran:
/// crates/app/app/src/backend/windows/launch/inject.rs `watch_hook_load`). Nothing when it didn't make one.
fn loaded() {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        EVENT_MODIFY_STATE, GetCurrentProcessId, OpenEventW, SetEvent,
    };
    // SAFETY: `GetCurrentProcessId` has no preconditions and always succeeds.
    let pid = unsafe { GetCurrentProcessId() };
    // Format `Local\peerparty-loaded-{pid}\0` into a stack buffer to avoid heap allocation
    // while running under the Windows loader lock.
    let mut name = [0u16; 64];
    let mut pos = 0usize;
    for &b in b"Local\\peerparty-loaded-" {
        if let Some(slot) = name.get_mut(pos) {
            *slot = u16::from(b);
            pos += 1;
        }
    }
    let mut digits = [0u8; 10];
    let mut d = digits.len();
    let mut n = pid;
    loop {
        d -= 1;
        if let Some(slot) = digits.get_mut(d) {
            *slot = b'0' + (n % 10) as u8;
        }
        n /= 10;
        if n == 0 {
            break;
        }
    }
    for &b in digits.get(d..).unwrap_or(&[]) {
        if let Some(slot) = name.get_mut(pos) {
            *slot = u16::from(b);
            pos += 1;
        }
    }
    // SAFETY: `name` is NUL-terminated UTF-16 and lives for the duration of the call.
    let e = unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr()) };
    if !e.is_null() {
        // SAFETY: `e` is a valid non-null event handle opened with `EVENT_MODIFY_STATE` and is closed once here.
        unsafe {
            SetEvent(e);
            CloseHandle(e);
        }
    }
}
