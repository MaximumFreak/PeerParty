//! Minimal safe Windows Shell known-folder helpers.

use std::path::PathBuf;

use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::UI::Shell::{
    FOLDERID_CommonPrograms, FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_LocalAppData,
    FOLDERID_LocalAppDataLow, FOLDERID_Programs, FOLDERID_PublicDesktop, FOLDERID_RoamingAppData,
    FOLDERID_SavedGames, SHGetKnownFolderPath,
};
use windows_sys::core::{GUID, PWSTR};

/// Subset of Windows `KNOWNFOLDERID` values used for save roots and shortcut discovery.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KnownFolder {
    /// Current user's Desktop folder.
    Desktop,
    /// Shared Public Desktop folder.
    PublicDesktop,
    /// Current user's Start Menu Programs folder.
    Programs,
    /// Shared All Users Start Menu Programs folder.
    CommonPrograms,
    /// Current user's `LocalAppData` folder.
    LocalAppData,
    /// Current user's `LocalAppDataLow` folder.
    LocalAppDataLow,
    /// Current user's roaming `AppData` folder.
    RoamingAppData,
    /// Current user's Documents folder.
    Documents,
    /// Current user's Saved Games folder.
    SavedGames,
}

fn folder_guid(folder: KnownFolder) -> &'static GUID {
    match folder {
        KnownFolder::Desktop => &FOLDERID_Desktop,
        KnownFolder::PublicDesktop => &FOLDERID_PublicDesktop,
        KnownFolder::Programs => &FOLDERID_Programs,
        KnownFolder::CommonPrograms => &FOLDERID_CommonPrograms,
        KnownFolder::LocalAppData => &FOLDERID_LocalAppData,
        KnownFolder::LocalAppDataLow => &FOLDERID_LocalAppDataLow,
        KnownFolder::RoamingAppData => &FOLDERID_RoamingAppData,
        KnownFolder::Documents => &FOLDERID_Documents,
        KnownFolder::SavedGames => &FOLDERID_SavedGames,
    }
}

/// Resolves a Windows known folder path via `SHGetKnownFolderPath`.
pub fn known_folder_path(folder: KnownFolder) -> Option<PathBuf> {
    let id = folder_guid(folder);
    let mut p: PWSTR = std::ptr::null_mut();
    // SAFETY: `id` is a valid KNOWNFOLDERID pointer and `p` receives a CoTaskMem-allocated PWSTR.
    let hr = unsafe { SHGetKnownFolderPath(id, 0, std::ptr::null_mut(), &mut p) };
    let ok = hr >= 0 && !p.is_null();
    let path = ok.then(|| {
        let mut n = 0;
        loop {
            // SAFETY: On success, `p` is a non-null NUL-terminated UTF-16 string valid until `CoTaskMemFree`.
            let ch = unsafe { *p.add(n) };
            if ch == 0 {
                break;
            }
            n += 1;
        }
        // SAFETY: Units `0..n` were verified initialized before the NUL terminator.
        let units = unsafe { std::slice::from_raw_parts(p, n) };
        PathBuf::from(String::from_utf16_lossy(units))
    });
    if !p.is_null() {
        // SAFETY: `p` was allocated by `SHGetKnownFolderPath` via COM task memory.
        unsafe { CoTaskMemFree(p.cast()) };
    }
    path
}

/// Returns the bitmask of currently available logical drives (bit 0 = `A:`, bit 2 = `C:`).
/// Returns `0` if the OS query fails.
pub fn logical_drives() -> u32 {
    // SAFETY: `GetLogicalDrives` takes no arguments and has no preconditions.
    unsafe { windows_sys::Win32::Storage::FileSystem::GetLogicalDrives() }
}
