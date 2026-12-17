//! Platform clipboard and URL-opening helpers used by `ShellUi`.

#[cfg(windows)]
use windows_sys::Win32::Foundation::HWND;

#[cfg(windows)]
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

#[cfg(windows)]
pub(crate) fn read_clipboard_text(hwnd: HWND) -> Option<String> {
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, GetClipboardData, OpenClipboard,
    };
    use windows_sys::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
    const CF_UNICODETEXT: u32 = 13;

    if unsafe { OpenClipboard(hwnd) } == 0 {
        return None;
    }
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
    unsafe { CloseClipboard() };
    out
}

#[cfg(windows)]
pub(crate) fn write_clipboard_text(hwnd: HWND, text: &str) {
    use windows_sys::Win32::Foundation::GlobalFree;
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
    };
    use windows_sys::Win32::System::Memory::{
        GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock,
    };
    const CF_UNICODETEXT: u32 = 13;

    let w = wide(text);
    if unsafe { OpenClipboard(hwnd) } == 0 {
        return;
    }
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

#[cfg(windows)]
pub(crate) fn open_url(url: &str) {
    use windows_sys::Win32::Foundation::FreeLibrary;
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    if !url.starts_with("https://") && !url.starts_with("http://") {
        return;
    }
    let dll = wide("shell32.dll");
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
    if let Some(p) = unsafe { GetProcAddress(h, c"ShellExecuteW".as_ptr().cast()) } {
        let f: ShellExec = unsafe { std::mem::transmute(p) };
        let op = wide("open");
        let target = wide(url);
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
    unsafe { FreeLibrary(h) };
}

#[cfg(not(windows))]
pub(crate) fn open_url(url: &str) {
    if url.starts_with("https://") {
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
