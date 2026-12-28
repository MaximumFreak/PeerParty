//! DXVK `d3d9.dll` path resolution and lazy loading for Direct3D 9 capture.

use std::path::{Path, PathBuf};

use super::com;
use crate::log;

/// Where DXVK's d3d9.dll is for this process, from `PEERPARTY_DXVK`: a DXVK release's
/// folder (its x64 and x32 folders inside), one of those folders, or `1` for
/// PeerParty's folder's `dxvk` (`%LOCALAPPDATA%\peerparty\dxvk`).
pub(super) fn dxvk_dll(setting: &str, peerparty_dir: Option<&Path>) -> Vec<PathBuf> {
    let s = setting.trim();
    if s.is_empty() || s == "0" || s.eq_ignore_ascii_case("off") {
        return Vec::new();
    }
    let dir = if s == "1" || s.eq_ignore_ascii_case("on") {
        match peerparty_dir {
            Some(l) => l.join("dxvk"),
            None => return Vec::new(),
        }
    } else {
        PathBuf::from(s)
    };
    let arch = if cfg!(target_pointer_width = "64") {
        "x64"
    } else {
        "x32"
    };
    vec![dir.join(arch).join("d3d9.dll"), dir.join("d3d9.dll")]
}

/// Loads DXVK's `d3d9.dll` and resolves `Direct3DCreate9` and `Direct3DCreate9Ex`.
pub(super) fn load_dxvk(path: &Path, system: usize) -> Option<(usize, usize)> {
    use windows_sys::Win32::System::LibraryLoader::{
        LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW,
    };
    let wide: Vec<u16> = path
        .as_os_str()
        .to_string_lossy()
        .encode_utf16()
        .chain(Some(0))
        .collect();
    // SAFETY: `wide` is a NUL-terminated UTF-16 path to DXVK's `d3d9.dll`.
    let dxvk = unsafe {
        LoadLibraryExW(
            wide.as_ptr(),
            std::ptr::null_mut(),
            LOAD_WITH_ALTERED_SEARCH_PATH,
        )
    };
    if dxvk.is_null() || dxvk as usize == system {
        log!(
            "video: DXVK's d3d9.dll ({}) didn't load; Direct3D 9 is drawn as it is",
            path.display()
        );
        return None;
    }
    let (Some(c9), Some(c9ex)) = (
        com::proc(dxvk, c"Direct3DCreate9"),
        com::proc(dxvk, c"Direct3DCreate9Ex"),
    ) else {
        log!(
            "video: DXVK's d3d9.dll ({}) has no Direct3DCreate9; Direct3D 9 is drawn as it is",
            path.display()
        );
        return None;
    };
    log!("video: Direct3D 9 drawn through DXVK ({})", path.display());
    Some((c9, c9ex))
}
