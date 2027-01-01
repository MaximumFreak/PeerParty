//! Desktop clipboard, URL-opening, and keyboard-text helpers shared by UI crates.

#[cfg(windows)]
use peerparty_rt::os::windows::wide;
#[cfg(windows)]
use windows_sys::Win32::Foundation::HWND;

/// Reads UTF-16 text from the Windows clipboard for window handle `hwnd`.
#[cfg(windows)]
pub fn read_clipboard_text(hwnd: usize) -> Option<String> {
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, GetClipboardData, OpenClipboard,
    };
    use windows_sys::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
    const CF_UNICODETEXT: u32 = 13;

    // SAFETY: `OpenClipboard` accepts null or any HWND value; matching `CloseClipboard` runs below.
    if unsafe { OpenClipboard(hwnd as HWND) } == 0 {
        return None;
    }
    // SAFETY: Clipboard is open on this thread. `GlobalSize`/`GlobalLock` operate on the
    // clipboard-owned `HGLOBAL` returned for `CF_UNICODETEXT`; reads are bounded by `max_u16`
    // and we unlock before closing the clipboard.
    let out = unsafe {
        let h = GetClipboardData(CF_UNICODETEXT);
        if h.is_null() {
            None
        } else {
            let max_u16 = (GlobalSize(h) / 2).min(65_536);
            let ptr = GlobalLock(h) as *const u16;
            if ptr.is_null() || max_u16 == 0 {
                if !ptr.is_null() {
                    GlobalUnlock(h);
                }
                None
            } else {
                let mut len = 0usize;
                while len < max_u16 && *ptr.add(len) != 0 {
                    len += 1;
                }
                let s = String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len));
                GlobalUnlock(h);
                Some(s)
            }
        }
    };
    // SAFETY: Paired with the successful `OpenClipboard` call above on the same thread.
    unsafe { CloseClipboard() };
    out
}

/// Writes UTF-16 `text` to the Windows clipboard for window handle `hwnd`.
#[cfg(windows)]
pub fn write_clipboard_text(hwnd: usize, text: &str) {
    use windows_sys::Win32::Foundation::GlobalFree;
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
    };
    use windows_sys::Win32::System::Memory::{
        GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock,
    };
    const CF_UNICODETEXT: u32 = 13;

    let w = wide(text);
    // SAFETY: `OpenClipboard` accepts null or any HWND value; matching `CloseClipboard` runs below.
    if unsafe { OpenClipboard(hwnd as HWND) } == 0 {
        return;
    }
    // SAFETY: Clipboard is open on this thread. `GlobalAlloc` allocates `w.len() * 2` bytes
    // matching `copy_nonoverlapping`; ownership transfers to the OS only if `SetClipboardData`
    // succeeds, otherwise `GlobalFree` frees the block.
    unsafe {
        EmptyClipboard();
        let bytes = w.len() * 2;
        let h = GlobalAlloc(GMEM_MOVEABLE, bytes);
        if !h.is_null() {
            let dst = GlobalLock(h) as *mut u16;
            if !dst.is_null() {
                std::ptr::copy_nonoverlapping(w.as_ptr(), dst, w.len());
                GlobalUnlock(h);
                if SetClipboardData(CF_UNICODETEXT, h).is_null() {
                    GlobalFree(h);
                }
            } else {
                GlobalFree(h);
            }
        }
        CloseClipboard();
    }
}

fn is_safe_https_url(url: &str) -> bool {
    url.starts_with("https://")
        && !url
            .chars()
            .any(|c| c.is_ascii_control() || c.is_whitespace())
}

/// Opens an `https://` URL in the user's default browser without inheriting exe-dir DLL search.
#[cfg(windows)]
pub fn open_url(url: &str) {
    use windows_sys::Win32::Foundation::FreeLibrary;
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    if !is_safe_https_url(url) {
        return;
    }
    let dll = wide("shell32.dll");
    // SAFETY: `dll` is NUL-terminated UTF-16 and `LOAD_LIBRARY_SEARCH_SYSTEM32` restricts
    // resolution strictly to System32.
    let h = unsafe {
        LoadLibraryExW(
            dll.as_ptr(),
            std::ptr::null_mut(),
            LOAD_LIBRARY_SEARCH_SYSTEM32,
        )
    };
    if h.is_null() {
        return;
    }
    type ShellExec = unsafe extern "system" fn(
        HWND,
        *const u16,
        *const u16,
        *const u16,
        *const u16,
        i32,
    ) -> isize;
    // SAFETY: `h` is a loaded handle to `shell32.dll` and the symbol name is NUL-terminated ASCII.
    if let Some(p) = unsafe { GetProcAddress(h, c"ShellExecuteW".as_ptr().cast()) } {
        // SAFETY: `shell32!ShellExecuteW` has the exact `ShellExec` system ABI signature.
        let f: ShellExec = unsafe { std::mem::transmute(p) };
        let op = wide("open");
        let target = wide(url);
        // SAFETY: `op` and `target` are valid NUL-terminated UTF-16 strings for the call.
        unsafe {
            f(
                std::ptr::null_mut(),
                op.as_ptr(),
                target.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            )
        };
    }
    // SAFETY: Paired with the successful `LoadLibraryExW` call above.
    unsafe { FreeLibrary(h) };
}

/// Opens an `https://` URL via `xdg-open` on a detached background thread.
#[cfg(not(windows))]
pub fn open_url(url: &str) {
    if is_safe_https_url(url) {
        let target = std::ffi::OsString::from(url);
        let _ = std::thread::Builder::new()
            .name("peerparty-xdg".into())
            .spawn(move || {
                let _ = std::process::Command::new("xdg-open")
                    .arg(target)
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status();
            });
    }
}

/// Translates a pressed virtual key and modifier state into printable text.
pub fn vk_to_text(vk: u32, shift: bool, ctrl: bool, alt: bool) -> Option<String> {
    // Allow AltGr (Ctrl+Alt on European layouts) while skipping plain Ctrl or Alt shortcuts.
    if ctrl ^ alt {
        return None;
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
            GetKeyState, MapVirtualKeyW, ToUnicode,
        };
        let mut state = [0u8; 256];
        if shift {
            state[0x10] = 0x80;
        }
        if ctrl && alt {
            state[0x11] = 0x80;
            state[0x12] = 0x80;
        }
        // SAFETY: `GetKeyState` has no preconditions.
        if unsafe { GetKeyState(0x14) } & 1 != 0 {
            state[0x14] = 0x01; // Caps Lock
        }
        // SAFETY: `GetKeyState` has no preconditions.
        if unsafe { GetKeyState(0x90) } & 1 != 0 {
            state[0x90] = 0x01; // Num Lock
        }
        // SAFETY: `MapVirtualKeyW` has no preconditions.
        let scan = unsafe { MapVirtualKeyW(vk, 0) };
        let mut buf = [0u16; 8];
        // SAFETY: `state` is 256 bytes and `buf` holds `buf.len()` UTF-16 code units;
        // flag `0x04` preserves kernel dead-key state instead of mutating it.
        let n = unsafe {
            ToUnicode(
                vk,
                scan,
                state.as_ptr(),
                buf.as_mut_ptr(),
                buf.len() as i32,
                0x04,
            )
        };
        if n > 0
            && let Some(units) = buf.get(..n as usize)
        {
            let s = String::from_utf16_lossy(units);
            if !s.chars().any(char::is_control) {
                return (!s.is_empty()).then_some(s);
            }
            let clean: String = s.chars().filter(|c| !c.is_control()).collect();
            if !clean.is_empty() {
                return Some(clean);
            }
        }
        None
    }
    #[cfg(not(windows))]
    {
        let ch = match vk {
            0x20 => ' ',
            0x30..=0x39 => {
                let d = (vk - 0x30) as usize;
                if shift {
                    b")!@#$%^&*(".get(d).copied().unwrap_or(b'0' + d as u8) as char
                } else {
                    (b'0' + d as u8) as char
                }
            }
            0x41..=0x5A => {
                let base = if shift { b'A' } else { b'a' };
                (base + (vk - 0x41) as u8) as char
            }
            0x60..=0x69 => (b'0' + (vk - 0x60) as u8) as char,
            0xBD => {
                if shift {
                    '_'
                } else {
                    '-'
                }
            }
            0xBB => {
                if shift {
                    '+'
                } else {
                    '='
                }
            }
            0xBC => {
                if shift {
                    '<'
                } else {
                    ','
                }
            }
            0xBE => {
                if shift {
                    '>'
                } else {
                    '.'
                }
            }
            0xBF => {
                if shift {
                    '?'
                } else {
                    '/'
                }
            }
            0xBA => {
                if shift {
                    ':'
                } else {
                    ';'
                }
            }
            0xDE => {
                if shift {
                    '"'
                } else {
                    '\''
                }
            }
            0xDB => {
                if shift {
                    '{'
                } else {
                    '['
                }
            }
            0xDD => {
                if shift {
                    '}'
                } else {
                    ']'
                }
            }
            0xDC => {
                if shift {
                    '|'
                } else {
                    '\\'
                }
            }
            _ => return None,
        };
        Some(ch.to_string())
    }
}
