//! `IUtils` implementation split from `ext.rs`.

use super::*;

vtable_group! {
    pub fn utils() {
        // GetNotification's id was a uint32_t before 1.95 and a uint64_t NotificationID after.
        "GetNotification~5" => (if crate::galaxy::sdk() < (1, 95, 0) {
            get_notification_5_u32 as *const () as usize
        } else {
            get_notification_5 as *const () as usize
        });

        "GetImageSize" fn image_size(_this: usize, _id: u32, w: *mut i32, h: *mut i32) {
            ours();
            // SAFETY: caller provides writable `w` and `h` out-pointers when non-null.
            unsafe {
                if !w.is_null() {
                    *w = 0;
                }
                if !h.is_null() {
                    *h = 0;
                }
            }
        }
        // `unsigned char*` before 1.114.9: the same call.
        "GetImageRGBA" | "GetImageRGBA~3" fn image_rgba(_this: usize, _id: u32, buf: *mut u8, len: u32) {
            ours();
            if !buf.is_null() {
                // SAFETY: caller provides a writable buffer of at least `len` bytes when `buf` is non-null.
                unsafe { std::ptr::write_bytes(buf, 0, len as usize) };
            }
        }
        "RegisterForNotification" | "DisableOverlayPopups" fn nothing_for_name(_this: usize, _name: *const c_char) { ours(); }
        "GetNotification" fn get_notification(_this: usize, _id: u64, consumable: *mut bool, kind: *mut c_char, klen: u32, _content: *mut u8, _size: u32) -> u32 {
            ours();
            if !consumable.is_null() {
                // SAFETY: caller provides a writable `bool` out-pointer when non-null.
                unsafe { *consumable = false };
            }
            copy_out("", kind, klen);
            0
        }
        "ShowOverlayWithWebPage" fn show_web_page(_this: usize, url: *const c_char) {
            ours();
            let u = s(url);
            if web_url(&u) {
                log!("galaxy: the game opened {u}, in the player's browser");
                open_in_browser(u);
            } else {
                log!("galaxy: the game asked the overlay for {u:?}, not a web page; ignored");
            }
        }
        "IsOverlayVisible" fn overlay_visible(_this: usize) -> bool { ours(); crate::overlay::visible() }
        "GetOverlayState" fn overlay_state(_this: usize) -> u32 {
            ours();
            if crate::ipc::enabled() { OVERLAY_STATE_INITIALIZED } else { OVERLAY_STATE_NOT_SUPPORTED }
        }
        "GetGogServicesConnectionState" fn services_state(_this: usize) -> u32 { ours(); GOG_SERVICES_CONNECTED }
    }
}

/// An http(s) address with nothing a shell could read as more than one: no spaces,
/// quotes or control characters.
pub(super) fn web_url(u: &str) -> bool {
    let b = u.as_bytes();
    let is_http = b
        .get(..8)
        .is_some_and(|p| p.eq_ignore_ascii_case(b"https://"))
        || b.get(..7)
            .is_some_and(|p| p.eq_ignore_ascii_case(b"http://"));
    is_http
        && u.len() > "http://".len()
        && !u
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == '"' || c == '\'' || c == '`')
}

/// Opens a web address with the default browser through the shell's URL handler (not a
/// program given the address on its command line), on a thread of its own so the
/// game's thread isn't held while it starts.
#[cfg(windows)]
fn open_in_browser(url: String) {
    #[link(name = "shell32")]
    unsafe extern "system" {
        fn ShellExecuteW(
            hwnd: usize,
            op: *const u16,
            file: *const u16,
            params: *const u16,
            dir: *const u16,
            show: i32,
        ) -> isize;
    }
    #[link(name = "ole32")]
    unsafe extern "system" {
        fn CoInitializeEx(reserved: *const core::ffi::c_void, flags: u32) -> i32;
        fn CoUninitialize();
    }
    const COINIT_APARTMENTTHREADED: u32 = 0x2;
    const COINIT_DISABLE_OLE1DDE: u32 = 0x4;
    const SW_SHOWNORMAL: i32 = 1;
    let wide = |s: &str| {
        s.encode_utf16()
            .chain(std::iter::once(0))
            .collect::<Vec<u16>>()
    };
    if let Err(err) = std::thread::Builder::new()
        .name("peerparty-url".into())
        .spawn(move || {
            let (op, file) = (wide("open"), wide(&url));
            // SAFETY: `op` and `file` are valid NUL-terminated UTF-16 buffers on this thread;
            // `CoUninitialize` is only called when `CoInitializeEx` succeeded (`hr >= 0`).
            unsafe {
                let hr = CoInitializeEx(
                    std::ptr::null(),
                    COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE,
                );
                let r = ShellExecuteW(
                    0,
                    op.as_ptr(),
                    file.as_ptr(),
                    std::ptr::null(),
                    std::ptr::null(),
                    SW_SHOWNORMAL,
                );
                if r <= 32 {
                    log!("galaxy: the browser didn't open {url} (error {r})");
                }
                if hr >= 0 {
                    CoUninitialize();
                }
            }
        })
    {
        log!("galaxy: failed to spawn peerparty-url thread: {err}");
    }
}

#[cfg(not(windows))]
fn open_in_browser(_url: String) {}

/// PeerParty's overlay showed or hid: Galaxy's overlay visibility listeners hear it.
pub fn overlay_changed(on: bool) {
    if SIGNED_IN.load(Ordering::Relaxed) {
        notify(OVERLAY_VISIBILITY_CHANGE, 0, move |l| {
            virt!(l, 1, fn(bool), on)
        });
    }
}

legacy_forward! {
    /// 1.95 to 1.128: no "consumable" flag.
    fn get_notification_5(this: usize, id: u64, kind: *mut c_char, klen: u32, content: *mut u8, size: u32) -> u32 => get_notification(this, id, std::ptr::null_mut(), kind, klen, content, size);
    /// Before 1.95: a uint32_t id too.
    fn get_notification_5_u32(this: usize, id: u32, kind: *mut c_char, klen: u32, content: *mut u8, size: u32) -> u32 => get_notification(this, id as u64, std::ptr::null_mut(), kind, klen, content, size);
}

#[cfg(test)]
mod tests {
    use super::web_url;

    #[test]
    fn web_url_handles_scheme_case_short_and_utf8() {
        assert!(web_url("https://example.com"));
        assert!(web_url("HTTPS://EXAMPLE.COM/path"));
        assert!(web_url("Http://a"));
        assert!(!web_url("http://"));
        assert!(!web_url("ht"));
        assert!(!web_url(""));
        assert!(!web_url("ftp://example.com"));
        assert!(!web_url("https://example.com/a b"));
        assert!(!web_url("htéps://example.com"));
    }
}
