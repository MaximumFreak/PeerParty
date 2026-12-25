//! Downward-only leaf types, Win32 creation flags, and filename predicates shared across `child`.

pub(super) type CreateInternal = unsafe extern "system" fn(
    usize,
    *const u16,
    *mut u16,
    usize,
    usize,
    i32,
    u32,
    usize,
    *const u16,
    usize,
    *mut ProcessInformation,
    usize,
) -> i32;

#[repr(C)]
pub(super) struct ProcessInformation {
    pub(super) process: usize,
    pub(super) thread: usize,
    pub(super) pid: u32,
    pub(super) tid: u32,
}

pub(super) const CREATE_SUSPENDED: u32 = 0x4;
pub(super) const DETACHED_PROCESS: u32 = 0x8;
pub(super) const CREATE_NEW_CONSOLE: u32 = 0x10;
pub(super) const CREATE_UNICODE_ENVIRONMENT: u32 = 0x400;
pub(super) const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Thin starter/bridge launcher spawned by hybrid-store games (after loading the store
/// SDK) that relaunches the real game process outside `PEERPARTY_GAME_ROOT`.
/// Store clients and embedded browsers remain blocked in `HELPERS`.
pub(super) fn is_bridge_launcher(path: &str) -> bool {
    let file = path.rsplit('\\').next().unwrap_or(path);
    file.eq_ignore_ascii_case("ubisoftgamelauncher.exe")
}

/// Whether a lowercase executable filename is a pure starter/bridge helper that never
/// hosts the game itself.
pub(super) fn is_helper_exe_name(file_name: &str) -> bool {
    file_name.eq_ignore_ascii_case("gamelaunchhelper.exe") || is_bridge_launcher(file_name)
}
