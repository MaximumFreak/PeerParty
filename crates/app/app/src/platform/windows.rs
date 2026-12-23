//! Windows' side of `platform`: the registry, program icons, Explorer, the foreground
//! window, the user's languages, the system fonts, the animation setting, process
//! priority, PeerParty's folders and the game libraries (backend/windows/scan.rs).

use std::path::{Path, PathBuf};

pub use super::Rgba;
use std::{mem, ptr};

use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC,
    DeleteObject, GetDIBits, GetObjectW, HBITMAP,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DestroyIcon, GetIconInfo, HICON, ICONINFO, PrivateExtractIconsW,
};

pub use crate::backend::windows::invite::close_game;
use crate::backend::windows::wide;
pub use peerparty_rt::os::windows::{local_time, logs_dir, process_exe, quiet, user_name};

/// A program's own icon at about `size` pixels.
pub fn exe_icon(exe: &Path, size: i32) -> Option<Rgba> {
    let path = wide(exe);
    let mut icon: HICON = ptr::null_mut();
    let mut id = 0u32;
    // SAFETY: `path` is a live NUL-terminated UTF-16 string and `icon`/`id` are valid writable out-params.
    let n = unsafe { PrivateExtractIconsW(path.as_ptr(), 0, size, size, &mut icon, &mut id, 1, 0) };
    if n == 0 || n == u32::MAX || icon.is_null() {
        return None;
    }
    // SAFETY: `icon` is a non-null icon handle returned by `PrivateExtractIconsW`.
    let out = unsafe { icon_pixels(icon) };
    // SAFETY: `icon` is owned by this function and destroyed exactly once.
    unsafe { DestroyIcon(icon) };
    out
}

/// Reads the 32-bit BGRA pixel buffer of a GDI bitmap.
///
/// # Safety
/// `bmp` must be a valid GDI bitmap handle (or null, in which case `None` is returned).
unsafe fn bitmap_pixels(bmp: HBITMAP, width: i32, height: i32) -> Option<Vec<u8>> {
    if bmp.is_null() || width <= 0 || height <= 0 {
        return None;
    }
    let len = usize::try_from(width)
        .ok()?
        .checked_mul(usize::try_from(height).ok()?)?
        .checked_mul(4)?;
    // SAFETY: `dc` is null-checked and deleted before returning; `buf` has exact length
    // `width * height * 4` bytes matching the 32-bit `BITMAPINFOHEADER`.
    unsafe {
        let dc = CreateCompatibleDC(ptr::null_mut());
        if dc.is_null() {
            return None;
        }
        let mut info: BITMAPINFO = mem::zeroed();
        info.bmiHeader = BITMAPINFOHEADER {
            biSize: mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..mem::zeroed()
        };
        let mut buf = vec![0u8; len];
        let lines = GetDIBits(
            dc,
            bmp,
            0,
            height as u32,
            buf.as_mut_ptr().cast(),
            &mut info,
            DIB_RGB_COLORS,
        );
        DeleteDC(dc);
        (lines == height).then_some(buf)
    }
}

/// Extracts RGBA pixel data from a Win32 `HICON`.
///
/// # Safety
/// `icon` must be a valid `HICON` handle alive for the duration of the call.
unsafe fn icon_pixels(icon: HICON) -> Option<Rgba> {
    // SAFETY: `icon` is valid per caller; `ii.hbmColor` and `ii.hbmMask` returned by
    // `GetIconInfo` are deleted before returning on every path.
    unsafe {
        let mut ii: ICONINFO = mem::zeroed();
        if GetIconInfo(icon, &mut ii) == 0 {
            return None;
        }
        let cleanup = |ii: &ICONINFO| {
            if !ii.hbmColor.is_null() {
                DeleteObject(ii.hbmColor);
            }
            if !ii.hbmMask.is_null() {
                DeleteObject(ii.hbmMask);
            }
        };
        if ii.hbmColor.is_null() {
            cleanup(&ii);
            return None;
        }
        let mut bm: BITMAP = mem::zeroed();
        if GetObjectW(
            ii.hbmColor,
            mem::size_of::<BITMAP>() as i32,
            (&mut bm as *mut BITMAP).cast(),
        ) == 0
        {
            cleanup(&ii);
            return None;
        }
        let (w, h) = (bm.bmWidth, bm.bmHeight);
        let Some(mut px) = bitmap_pixels(ii.hbmColor, w, h) else {
            cleanup(&ii);
            return None;
        };
        // Old icons carry no alpha: the mask says what's transparent.
        if px.chunks(4).all(|p| p[3] == 0) {
            let mask = bitmap_pixels(ii.hbmMask, w, h);
            for (i, p) in px.chunks_mut(4).enumerate() {
                let clear = mask.as_ref().is_some_and(|m| m[i * 4] != 0);
                p[3] = if clear { 0 } else { 255 };
            }
        }
        cleanup(&ii);
        for p in px.chunks_mut(4) {
            p.swap(0, 2);
        }
        Some(Rgba {
            width: w as usize,
            height: h as usize,
            pixels: px,
        })
    }
}

/// Shows a folder (or selects a file) in Explorer.
pub fn reveal(path: &Path) {
    use std::os::windows::process::CommandExt;
    let mut cmd = std::process::Command::new("explorer.exe");
    if path.is_file() {
        // Only the path in quotes: a path with spaces quoted with the switch
        // (`"/select,C:\My Games\game.exe"`, as `arg` would) isn't a switch to Explorer,
        // which opens Documents instead.
        cmd.raw_arg(format!("/select,\"{}\"", path.display()));
    } else {
        cmd.arg(path);
    }
    let _ = cmd.spawn();
}

/// Opens a web page (an https link only) in the default browser.
pub fn open_url(url: &str) {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    if !url.starts_with("https://") {
        return;
    }
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let (verb, file) = (wide("open"), wide(url));
    // SAFETY: `verb` and `file` are live NUL-terminated UTF-16 buffers; optional pointers are null.
    unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            file.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            1,
        )
    };
}

/// This thread's window is the foreground window: Windows gives the keyboard (and so
/// the player's attention) to it, not to a game started from it or anything else.
pub fn in_front() -> bool {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow;
    use windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    // SAFETY: Both calls take no arguments and simply return window handles for comparison.
    unsafe {
        let ours = GetActiveWindow();
        !ours.is_null() && GetForegroundWindow() == ours
    }
}

const LAUNCHER_MUTEX: &str = r"Local\peerparty.launcher";

/// Takes the named mutex for the rest of the process (Windows lets go of it at exit),
/// or None when another process holds it. One that can't be made at all counts as
/// taken, so a launcher never refuses to open over it.
fn claim(name: &str) -> Option<windows_sys::Win32::Foundation::HANDLE> {
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError};
    use windows_sys::Win32::System::Threading::CreateMutexW;
    // SAFETY: `wide(name)` is a live NUL-terminated UTF-16 buffer; security attributes pointer is null.
    let h = unsafe { CreateMutexW(ptr::null(), 0, wide(name).as_ptr()) };
    // SAFETY: `GetLastError` reads this thread's last Win32 error code; `h` is non-null when closed.
    if !h.is_null() && unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        // SAFETY: `h` already existed in another process; closing our handle leaves the owner intact.
        unsafe { CloseHandle(h) };
        return None;
    }
    Some(h)
}

/// Only one launcher window runs: a second (the exe opened twice, or a shortcut and
/// the exe) would keep its own copy of the settings and save over the first's games,
/// hidden games and folders. False when another one has it: that window comes to the
/// front instead.
///
/// `after_update`: the window that put this exe in place (update.rs) started it and is
/// closing, still holding the mutex. It is waited for (10 s at most); otherwise this one
/// would bring that closing window to the front and quit, leaving none.
pub fn first_instance(after_update: bool) -> bool {
    if claim(LAUNCHER_MUTEX).is_some() {
        return true;
    }
    if after_update {
        for _ in 0..100 {
            std::thread::sleep(std::time::Duration::from_millis(100));
            if claim(LAUNCHER_MUTEX).is_some() {
                return true;
            }
        }
    }
    // The other may be starting and not have its window yet.
    for _ in 0..30 {
        if let Some(w) = launcher_window() {
            use windows_sys::Win32::UI::WindowsAndMessaging::{
                IsIconic, SW_RESTORE, SetForegroundWindow, ShowWindow,
            };
            // SAFETY: `w` is an HWND returned by `EnumWindows` for the running launcher window.
            unsafe {
                if IsIconic(w) != 0 {
                    ShowWindow(w, SW_RESTORE);
                }
                SetForegroundWindow(w);
            }
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    false
}

/// A top-level window is another launcher's: its title is the launcher's and its
/// process runs an exe of the same name as this one (a browser tab or a folder called
/// PeerParty isn't). The overlay's windows have their own title.
fn is_peerparty_window(title: &str, exe: Option<&Path>, ours: &Path) -> bool {
    title == "PeerParty"
        && exe
            .and_then(|e| e.file_name())
            .is_some_and(|n| ours.file_name().is_some_and(|o| n.eq_ignore_ascii_case(o)))
}

fn launcher_window() -> Option<windows_sys::Win32::Foundation::HWND> {
    use windows_sys::Win32::Foundation::{HWND, LPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowTextW, GetWindowThreadProcessId,
    };
    struct Find {
        ours: PathBuf,
        found: HWND,
    }
    unsafe extern "system" fn each(w: HWND, l: LPARAM) -> i32 {
        // SAFETY: `EnumWindows` passes `&mut f as *mut Find as LPARAM` from the enclosing frame,
        // which outlives the synchronous enumeration.
        let f = unsafe { &mut *(l as *mut Find) };
        let mut buf = [0u16; 32];
        // SAFETY: `buf` is valid for `buf.len()` UTF-16 code units.
        let n = unsafe { GetWindowTextW(w, buf.as_mut_ptr(), buf.len() as i32) }.max(0) as usize;
        let title = String::from_utf16_lossy(&buf[..n]);
        let mut pid = 0;
        // SAFETY: `pid` is a valid writable `u32` pointer.
        unsafe { GetWindowThreadProcessId(w, &mut pid) };
        if pid != std::process::id()
            && is_peerparty_window(&title, process_exe(pid).as_deref(), &f.ours)
        {
            f.found = w;
            return 0;
        }
        1
    }
    let mut f = Find {
        ours: std::env::current_exe().ok()?,
        found: ptr::null_mut(),
    };
    // SAFETY: `each` expects `&mut Find` passed synchronously for the duration of `EnumWindows`.
    unsafe { EnumWindows(Some(each), &mut f as *mut Find as LPARAM) };
    (!f.found.is_null()).then_some(f.found)
}

/// Background mode: this process's CPU, disk and memory priority drop below a game's.
/// The window takes it while a game it started runs and the window isn't in front.
pub fn background(on: bool) {
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, PROCESS_MODE_BACKGROUND_BEGIN, PROCESS_MODE_BACKGROUND_END,
        SetPriorityClass,
    };
    // SAFETY: `GetCurrentProcess` returns the pseudo-handle for this process and `SetPriorityClass`
    // accepts the standard background-mode flag constants.
    unsafe {
        SetPriorityClass(
            GetCurrentProcess(),
            if on {
                PROCESS_MODE_BACKGROUND_BEGIN
            } else {
                PROCESS_MODE_BACKGROUND_END
            },
        )
    };
}

/// Whether a physical pixel coordinate `(x, y)` is on any currently connected monitor.
pub fn physical_on_screen(x: i32, y: i32) -> bool {
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONULL, MonitorFromPoint};
    let p = POINT { x, y };
    // SAFETY: `MonitorFromPoint` takes `POINT` and flag constants by value with no pointers.
    !unsafe { MonitorFromPoint(p, MONITOR_DEFAULTTONULL) }.is_null()
}

/// Whether a point (egui points, at `dpi` or the system's scale) is on a monitor connected
/// now: a window put back where it was on a monitor since unplugged would be out of reach.
#[expect(dead_code, reason = "kept for Windows window-bounds placement checks")]
pub fn on_screen(x: f32, y: f32, dpi: Option<u32>) -> bool {
    if !x.is_finite() || !y.is_finite() {
        return false;
    }
    use windows_sys::Win32::UI::HiDpi::GetDpiForSystem;
    let scale = dpi.filter(|&d| (48..=576).contains(&d)).map_or_else(
        // SAFETY: `GetDpiForSystem` takes no arguments and has no aliasing invariants.
        || unsafe { GetDpiForSystem() } as f32 / 96.0,
        |d| d as f32 / 96.0,
    );
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let px = (x * scale).round();
    let py = (y * scale).round();
    if !px.is_finite() || !py.is_finite() {
        return false;
    }
    physical_on_screen(px as i32, py as i32)
}

/// How many other processes run the program `exe` (by its full path, case ignored).
pub fn copies_running(exe: &Path) -> usize {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    let mine = exe.to_string_lossy().to_ascii_lowercase();
    let Some(name) = exe
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
    else {
        return 0;
    };
    let own = std::process::id();
    let mut n = 0;
    // SAFETY: `snap` is checked against `INVALID_HANDLE_VALUE` and closed once after iteration;
    // `e.dwSize` is initialized before `Process32FirstW`.
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return 0;
        }
        let mut e: PROCESSENTRY32W = mem::zeroed();
        e.dwSize = mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut more = Process32FirstW(snap, &mut e) != 0;
        while more {
            let len = e
                .szExeFile
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(e.szExeFile.len());
            if e.th32ProcessID != own
                && String::from_utf16_lossy(&e.szExeFile[..len]).to_ascii_lowercase() == name
                && process_exe(e.th32ProcessID)
                    .is_some_and(|p| p.to_string_lossy().to_ascii_lowercase() == mine)
            {
                n += 1;
            }
            more = Process32NextW(snap, &mut e) != 0;
        }
        CloseHandle(snap);
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The second launcher finds the mutex taken; once the first is gone it's free.
    #[test]
    fn a_second_instance_finds_the_first() {
        let name = format!(r"Local\peerparty.launcher-test-{}", std::process::id());
        let first = claim(&name).expect("free");
        assert!(!first.is_null());
        assert!(claim(&name).is_none());
        // SAFETY: `first` is a valid mutex handle returned by `claim` and closed once here.
        unsafe { windows_sys::Win32::Foundation::CloseHandle(first) };
        let again = claim(&name).expect("free again");
        // SAFETY: `again` is a valid mutex handle returned by `claim` and closed once here.
        unsafe { windows_sys::Win32::Foundation::CloseHandle(again) };
    }

    #[test]
    fn only_a_peerparty_window_is_brought_up() {
        let ours = Path::new(r"C:\Apps\PeerParty\peerparty.exe");
        assert!(is_peerparty_window(
            "PeerParty",
            Some(Path::new(r"D:\Other\PEERPARTY.EXE")),
            ours
        ));
        assert!(!is_peerparty_window(
            "PeerParty",
            Some(Path::new(r"C:\Browser\browser.exe")),
            ours
        ));
        assert!(!is_peerparty_window("PeerParty", None, ours));
        assert!(!is_peerparty_window("PeerParty overlay", Some(ours), ours));
    }
}
