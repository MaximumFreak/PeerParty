//! What the overlay's host asks of the desktop around the game: whether the game is in
//! front and where its window is, the keyboard's state, waiting for the game to end
//! while the host's windows get their messages, and where the overlay's frame file goes.
//!
//! On Windows that's the game's window and Windows' own state. On Linux the game is a
//! Windows program under Wine, usually inside Gamescope (SteamOS), where the game has the
//! screen: it's always in front, its "window" is the screen, and the overlay is drawn
//! inside the game's frames only (`DRAWS_OVER_GAMES` is false).

/// An area on screen, in pixels (right and bottom exclusive).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    /// Left edge X coordinate in pixels.
    pub left: i32,
    /// Top edge Y coordinate in pixels.
    pub top: i32,
    /// Exclusive right edge X coordinate in pixels.
    pub right: i32,
    /// Exclusive bottom edge Y coordinate in pixels.
    pub bottom: i32,
}

/// Who has the foreground: a process, whether its window is a console's or a standard
/// Win32 dialog box (`#32770`), or nothing (`none`: a Windows prompt has the screen).
pub struct Foreground {
    /// Process ID owning the foreground window, or `0` if none.
    pub pid: u32,
    /// Whether no window currently holds foreground focus.
    pub none: bool,
    /// Whether the foreground window is a console or terminal host.
    pub console: bool,
    /// Whether the foreground window is a standard Win32 dialog box.
    pub dialog: bool,
}

#[cfg(windows)]
pub use win::*;

#[cfg(windows)]
mod win {
    use windows_sys::Win32::Foundation::{HANDLE, HWND, POINT, RECT, WAIT_OBJECT_0};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    use super::{Foreground, Rect};

    /// What signals the game's end: its process, or tree.rs's event for its programs.
    pub type Ended = HANDLE;

    /// A window over the game can show (unless the game is in exclusive fullscreen).
    pub const DRAWS_OVER_GAMES: bool = true;

    /// Per-monitor DPI awareness, so the game's window is measured in real pixels.
    pub fn dpi_aware() {
        // SAFETY: Passing the standard per-monitor-v2 awareness context constant.
        unsafe {
            windows_sys::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(
                windows_sys::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
            )
        };
    }

    fn input_wake_event() -> HANDLE {
        use std::sync::OnceLock;
        static EVENT: OnceLock<usize> = OnceLock::new();
        *EVENT.get_or_init(|| {
            // SAFETY: Creating an unnamed auto-reset event with default security attributes.
            let h = unsafe {
                windows_sys::Win32::System::Threading::CreateEventW(
                    std::ptr::null(),
                    0, // auto-reset: stays signaled until one wait consumes it
                    0,
                    std::ptr::null(),
                )
            };
            h as usize
        }) as HANDLE
    }

    /// Wakes `wait()` immediately when a Windows HID gamepad reader observes a state change,
    /// cutting virtualized HID-to-SHM latency from 0-16.7 ms down to ~1-2 ms without
    /// raising the 60 Hz idle tick rate.
    pub fn notify_input() {
        let ev = input_wake_event();
        if !ev.is_null() {
            // SAFETY: `ev` is a valid non-null event handle created once for the process.
            unsafe { windows_sys::Win32::System::Threading::SetEvent(ev) };
        }
    }

    /// Waits up to `ms` for the game to end or fresh gamepad input to arrive, handing the
    /// host's windows their messages meanwhile. True once it has ended.
    pub fn wait(process: &Ended, ms: u32) -> bool {
        let wake = input_wake_event();
        let rc = if !wake.is_null() {
            let handles = [*process, wake];
            // SAFETY: `handles` contains two valid waitable handles live for the call.
            unsafe { MsgWaitForMultipleObjects(2, handles.as_ptr(), 0, ms, QS_ALLINPUT) }
        } else {
            // SAFETY: `process` points to a single valid waitable handle live for the call.
            unsafe { MsgWaitForMultipleObjects(1, process, 0, ms, QS_ALLINPUT) }
        };
        if rc == WAIT_OBJECT_0 {
            return true;
        }
        // SAFETY: `MSG` is plain-old-data and message pumping runs on the owning UI thread.
        unsafe {
            let mut msg: MSG = std::mem::zeroed();
            while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        false
    }

    /// Whether the game has ended, without waiting.
    pub fn has_ended(process: &Ended) -> bool {
        // SAFETY: `process` is a valid waitable handle; zero timeout polls without blocking.
        let rc = unsafe { windows_sys::Win32::System::Threading::WaitForSingleObject(*process, 0) };
        rc == WAIT_OBJECT_0
    }

    /// Whether key `vk` is down.
    pub fn key_down(vk: i32) -> bool {
        // SAFETY: `GetAsyncKeyState` accepts any virtual-key code with no preconditions.
        let state = unsafe { GetAsyncKeyState(vk) };
        state as u16 & 0x8000 != 0
    }

    /// Returns information about the process currently owning the foreground window.
    pub fn foreground() -> Foreground {
        let mut pid = 0u32;
        // SAFETY: `GetForegroundWindow` takes no arguments and may return null.
        let fg = unsafe { GetForegroundWindow() };
        // SAFETY: `GetWindowThreadProcessId` handles null HWNDs and `pid` is a valid out-pointer.
        unsafe { GetWindowThreadProcessId(fg, &mut pid) };
        Foreground {
            pid,
            none: fg.is_null(),
            console: !fg.is_null() && is_console(fg),
            dialog: !fg.is_null() && is_dialog(fg),
        }
    }

    /// Whether `hwnd` is still a valid window.
    pub fn window_alive(hwnd: u64) -> bool {
        if hwnd == 0 {
            return false;
        }
        // SAFETY: `IsWindow` safely validates any candidate HWND value.
        unsafe { IsWindow(hwnd as usize as HWND) != 0 }
    }

    /// Returns `true` if the foreground window belongs to process `pid`.
    pub fn in_front(pid: u32) -> bool {
        if pid == 0 {
            return false;
        }
        // SAFETY: `GetForegroundWindow` takes no arguments and may return null.
        let fg = unsafe { GetForegroundWindow() };
        if fg.is_null() {
            return false;
        }
        let mut fg_pid = 0u32;
        // SAFETY: `fg` is non-null and `fg_pid` is a valid out-pointer.
        unsafe { GetWindowThreadProcessId(fg, &mut fg_pid) };
        fg_pid == pid
    }

    /// Whether a Direct3D game holds the screen in exclusive fullscreen (Windows' own
    /// notification state, which is what keeps notifications away from such games).
    pub fn exclusive_fullscreen() -> bool {
        let mut state = 0;
        // SAFETY: `state` is a valid out-pointer for `SHQueryUserNotificationState`.
        let hr = unsafe { windows_sys::Win32::UI::Shell::SHQueryUserNotificationState(&mut state) };
        hr >= 0 && state == 3 // QUNS_RUNNING_D3D_FULL_SCREEN
    }

    /// Where a frame file goes, for a game reached over TCP.
    pub fn frame_dir() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join("peerparty");
        let _ = std::fs::create_dir_all(&dir);
        dir
    }

    /// UTF-16 class names for zero-allocation foreground / dialog classification.
    const CONSOLE_CLASS: [u16; 18] = [
        b'C' as u16,
        b'o' as u16,
        b'n' as u16,
        b's' as u16,
        b'o' as u16,
        b'l' as u16,
        b'e' as u16,
        b'W' as u16,
        b'i' as u16,
        b'n' as u16,
        b'd' as u16,
        b'o' as u16,
        b'w' as u16,
        b'C' as u16,
        b'l' as u16,
        b'a' as u16,
        b's' as u16,
        b's' as u16,
    ];
    const TERMINAL_CLASS: [u16; 29] = [
        b'C' as u16,
        b'A' as u16,
        b'S' as u16,
        b'C' as u16,
        b'A' as u16,
        b'D' as u16,
        b'I' as u16,
        b'A' as u16,
        b'_' as u16,
        b'H' as u16,
        b'O' as u16,
        b'S' as u16,
        b'T' as u16,
        b'I' as u16,
        b'N' as u16,
        b'G' as u16,
        b'_' as u16,
        b'W' as u16,
        b'I' as u16,
        b'N' as u16,
        b'D' as u16,
        b'O' as u16,
        b'W' as u16,
        b'_' as u16,
        b'C' as u16,
        b'L' as u16,
        b'A' as u16,
        b'S' as u16,
        b'S' as u16,
    ];
    const DIALOG_CLASS: [u16; 6] = [
        b'#' as u16,
        b'3' as u16,
        b'2' as u16,
        b'7' as u16,
        b'7' as u16,
        b'0' as u16,
    ];

    /// A console's window: the classic console host's, or Windows Terminal's (where Windows 11
    /// opens a program's console by default, a mod loader's log window among them).
    fn is_console(h: HWND) -> bool {
        let mut class = [0u16; 64];
        // SAFETY: `class` provides a writable UTF-16 buffer of `class.len()` elements.
        let n = unsafe { GetClassNameW(h, class.as_mut_ptr(), class.len() as i32) }.max(0) as usize;
        class[..n] == CONSOLE_CLASS || class[..n] == TERMINAL_CLASS
    }

    /// A standard dialog box (a message box, a game's start-up prompt): Windows' dialog
    /// class. It's answered as it is, never taken for the game's main window.
    #[expect(
        clippy::not_unsafe_ptr_arg_deref,
        reason = "HWND is an opaque Win32 handle, not a dereferenced pointer"
    )]
    pub fn is_dialog(h: HWND) -> bool {
        let mut class = [0u16; 16];
        // SAFETY: `class` provides a writable UTF-16 buffer of `class.len()` elements.
        let n = unsafe { GetClassNameW(h, class.as_mut_ptr(), class.len() as i32) }.max(0) as usize;
        class[..n] == DIALOG_CLASS
    }

    /// Collects visible top-level dialog boxes for every requested PID in a single
    /// `EnumWindows` pass (avoiding N full desktop walks per session tick).
    pub fn dialogs_for_pids(pids: &[u32]) -> Vec<(u32, HWND)> {
        if pids.is_empty() {
            return Vec::new();
        }
        struct Find<'a> {
            pids: &'a [u32],
            found: Vec<(u32, HWND)>,
        }
        unsafe extern "system" fn each(h: HWND, l: isize) -> i32 {
            // SAFETY: `EnumWindows` passes back `&mut f` from `dialogs_for_pids` synchronously.
            let f = unsafe { &mut *(l as *mut Find<'_>) };
            let mut pid = 0u32;
            // SAFETY: `h` is a valid HWND from `EnumWindows` and `pid` is a valid out-pointer.
            unsafe { GetWindowThreadProcessId(h, &mut pid) };
            // SAFETY: `IsWindowVisible` accepts any valid HWND from `EnumWindows`.
            let visible = unsafe { IsWindowVisible(h) };
            if pid != 0 && f.pids.contains(&pid) && visible != 0 && is_dialog(h) {
                f.found.push((pid, h));
            }
            1
        }
        let mut f = Find {
            pids,
            found: Vec::new(),
        };
        // SAFETY: `f` outlives the synchronous `EnumWindows` call.
        unsafe { EnumWindows(Some(each), &mut f as *mut Find<'_> as isize) };
        f.found
    }

    /// The game's main window.
    pub struct GameWindow(HWND);

    impl GameWindow {
        /// Returns an empty handle representing no window.
        pub fn none() -> GameWindow {
            GameWindow(std::ptr::null_mut())
        }

        /// Still a window (and one at all).
        pub fn alive(&self) -> bool {
            if self.0.is_null() {
                return false;
            }
            // SAFETY: `self.0` is a non-null HWND handle; `IsWindow` validates it safely.
            unsafe { IsWindow(self.0) != 0 }
        }

        /// The raw window handle (0 if none).
        pub fn hwnd(&self) -> u64 {
            self.0 as usize as u64
        }

        /// The game's main window: its biggest visible unowned top-level window (preferring
        /// regular app windows, falling back to a tool window when split-screen containment
        /// hid it from the taskbar).
        pub fn find(pid: u32) -> GameWindow {
            struct Find {
                pid: u32,
                best: HWND,
                area: i64,
                best_tool: HWND,
                tool_area: i64,
            }
            unsafe extern "system" fn each(h: HWND, l: isize) -> i32 {
                // SAFETY: `EnumWindows` passes back `&mut f` from `GameWindow::find` synchronously.
                let f = unsafe { &mut *(l as *mut Find) };
                let mut pid = 0u32;
                // SAFETY: `h` is a valid HWND from `EnumWindows` and `pid` is a valid out-pointer.
                unsafe { GetWindowThreadProcessId(h, &mut pid) };
                // SAFETY: `IsWindowVisible` accepts any valid HWND from `EnumWindows`.
                let visible = unsafe { IsWindowVisible(h) };
                if pid != f.pid || visible == 0 {
                    return 1;
                }
                // SAFETY: `GetWindow(h, GW_OWNER)` safely queries the owner HWND.
                let owner = unsafe { GetWindow(h, GW_OWNER) };
                if !owner.is_null() || is_dialog(h) {
                    return 1;
                }
                // SAFETY: `RECT` is plain-old-data and valid when zero-initialized.
                let mut r: RECT = unsafe { std::mem::zeroed() };
                // SAFETY: `r` is a valid out-pointer for `GetClientRect`.
                let ok = unsafe { GetClientRect(h, &mut r) };
                if ok == 0 {
                    return 1;
                }
                let (w, h_px) = (r.right - r.left, r.bottom - r.top);
                let area = i64::from(w) * i64::from(h_px);
                // SAFETY: `GetWindowLongW` safely reads extended style flags for `h`.
                let ex = unsafe { GetWindowLongW(h, GWL_EXSTYLE) } as u32;
                if ex & WS_EX_TOOLWINDOW != 0 {
                    if w > 100 && h_px > 100 && area > f.tool_area {
                        f.tool_area = area;
                        f.best_tool = h;
                    }
                } else if area > f.area {
                    f.area = area;
                    f.best = h;
                }
                1
            }
            let mut f = Find {
                pid,
                best: std::ptr::null_mut(),
                area: 0,
                best_tool: std::ptr::null_mut(),
                tool_area: 0,
            };
            // SAFETY: `f` outlives the synchronous `EnumWindows` call.
            unsafe { EnumWindows(Some(each), &mut f as *mut Find as isize) };
            GameWindow(if !f.best.is_null() {
                f.best
            } else {
                f.best_tool
            })
        }

        /// Its client area on screen, when it's big enough to draw over.
        pub fn rect(&self) -> Option<Rect> {
            if self.0.is_null() {
                return None;
            }
            // SAFETY: `RECT` is plain-old-data and valid when zero-initialized.
            let mut r: RECT = unsafe { std::mem::zeroed() };
            let mut tl = POINT { x: 0, y: 0 };
            // SAFETY: `r` is a valid out-pointer for `GetClientRect`.
            let got_rect = unsafe { GetClientRect(self.0, &mut r) };
            // SAFETY: `tl` is an initialized in/out `POINT` for `ClientToScreen`.
            let got_pos =
                unsafe { windows_sys::Win32::Graphics::Gdi::ClientToScreen(self.0, &mut tl) };
            if got_rect == 0 || got_pos == 0 {
                return None;
            }
            let (w, h) = (r.right - r.left, r.bottom - r.top);
            (w > 100 && h > 100).then_some(Rect {
                left: tl.x,
                top: tl.y,
                right: tl.x + w,
                bottom: tl.y + h,
            })
        }
    }
}

#[cfg(unix)]
pub use unix::*;

#[cfg(unix)]
mod unix {
    use peerparty_base::sync::{Condvar, Mutex};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    use super::{Foreground, Rect};

    /// Set once the game has ended (by the thread waiting for it, backend/linux/launch.rs).
    pub type Ended = Arc<AtomicBool>;

    static EXIT_WAKE: (Mutex<()>, Condvar) = (Mutex::new(()), Condvar::new());
    static PENDING_INPUT: AtomicBool = AtomicBool::new(false);

    /// Wakes `wait()` immediately when a child game exits, eliminating 200 Hz sleep polling.
    pub fn notify_ended() {
        let _g = EXIT_WAKE.0.lock();
        EXIT_WAKE.1.notify_all();
    }

    /// Wakes `wait()` immediately when a Linux gamepad reader observes a state change,
    /// eliminating 250 Hz idle polling while cutting gamepad-to-SHM latency to sub-millisecond.
    pub fn notify_input() {
        PENDING_INPUT.store(true, Ordering::Release);
        let _g = EXIT_WAKE.0.lock();
        EXIT_WAKE.1.notify_all();
    }

    /// Under Gamescope nothing shows over the game but what it draws itself.
    pub const DRAWS_OVER_GAMES: bool = false;

    /// No-op on Unix; DPI scaling is handled by the compositor backend.
    pub fn dpi_aware() {}

    /// Waits up to `ms` for the game to end or fresh gamepad input to arrive. True once
    /// the game has ended.
    pub fn wait(ended: &Ended, ms: u32) -> bool {
        if ended.load(Ordering::Acquire) {
            return true;
        }
        if PENDING_INPUT.swap(false, Ordering::AcqRel) {
            return ended.load(Ordering::Acquire);
        }
        if ms == 0 {
            return false;
        }
        let until = Instant::now() + Duration::from_millis(u64::from(ms));
        let mut guard = EXIT_WAKE.0.lock();
        loop {
            if ended.load(Ordering::Acquire) {
                return true;
            }
            if PENDING_INPUT.swap(false, Ordering::AcqRel) {
                return false;
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            let (g, _) = EXIT_WAKE.1.wait_timeout(guard, left);
            guard = g;
        }
    }

    /// Whether the game has ended, without waiting.
    pub fn has_ended(ended: &Ended) -> bool {
        ended.load(Ordering::Acquire)
    }

    /// Reads live keyboard state captured by the Linux X11 compositor window (`unix::input`).
    pub fn key_down(vk: i32) -> bool {
        crate::unix::input::key_down(vk)
    }

    /// Returns a placeholder [`Foreground`] on Unix (no Win32 foreground window).
    pub fn foreground() -> Foreground {
        Foreground {
            pid: 0,
            none: true,
            console: false,
            dialog: false,
        }
    }

    /// Off Windows there are no window handles to outlive.
    pub fn window_alive(_hwnd: u64) -> bool {
        true
    }

    /// Returns whether the PeerParty compositor window currently holds focus on Unix.
    pub fn in_front(_pid: u32) -> bool {
        crate::x11::peer_focused()
    }

    /// Always `false` on Unix; exclusive fullscreen probing is Windows-only.
    pub fn exclusive_fullscreen() -> bool {
        false
    }

    /// The frame/input/overlay shared files go in the container-visible shared directory
    /// (`/tmp/peerparty-<uid>`) so Proton's `pressure-vessel` sandbox always reaches them.
    pub fn frame_dir() -> std::path::PathBuf {
        peerparty_rt::os::linux::shared_frame_dir()
    }

    /// The primary screen size: `PEERPARTY_SCREEN`, else XRandR / X11 / enabled DRM, else 1280x800.
    fn screen() -> (i32, i32) {
        let b = peerparty_rt::display::MonitorBounds::primary();
        (b.width as i32, b.height as i32)
    }

    /// The game's "window": the whole screen.
    pub struct GameWindow(Option<Rect>);

    impl GameWindow {
        /// Returns an empty handle representing no window.
        pub fn none() -> GameWindow {
            GameWindow(None)
        }

        /// Returns whether this handle holds a screen rectangle.
        pub fn alive(&self) -> bool {
            self.0.is_some()
        }

        /// Always `0` on Unix where there are no Win32 HWNDs.
        pub fn hwnd(&self) -> u64 {
            0
        }

        /// Returns a [`GameWindow`] covering the primary screen.
        pub fn find(_pid: u32) -> GameWindow {
            let (w, h) = screen();
            GameWindow(Some(Rect {
                left: 0,
                top: 0,
                right: w,
                bottom: h,
            }))
        }

        /// Returns the screen rectangle represented by this handle.
        pub fn rect(&self) -> Option<Rect> {
            self.0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The `(width, height)` of a mode line such as `1280x800`, landscape (the Steam Deck's
    /// panel is a portrait one turned on its side).
    fn landscape_mode(line: &str) -> Option<(i32, i32)> {
        let (w, h) = line.trim().split_once('x')?;
        let (w, h): (i32, i32) = (
            w.trim().parse().ok()?,
            h.trim()
                .trim_end_matches(|c: char| !c.is_ascii_digit())
                .parse()
                .ok()?,
        );
        (w > 0 && h > 0).then_some((w.max(h), w.min(h)))
    }

    #[test]
    fn display_modes_read_landscape() {
        assert_eq!(landscape_mode("1280x800"), Some((1280, 800)));
        assert_eq!(
            landscape_mode("800x1280\n"),
            Some((1280, 800)),
            "a portrait panel turned on its side"
        );
        assert_eq!(landscape_mode("1920x1080i"), Some((1920, 1080)));
        assert_eq!(landscape_mode("0x0"), None);
        assert_eq!(landscape_mode("wide"), None);
    }

    #[cfg(unix)]
    #[test]
    fn unix_wait_wakes_immediately_on_notify_input() {
        use std::sync::Arc;
        use std::sync::atomic::AtomicBool;
        use std::time::{Duration, Instant};

        let ended = Arc::new(AtomicBool::new(false));
        // Clear any leftover flag from another test.
        let _ = wait(&ended, 0);

        let start = Instant::now();
        let handle = std::thread::spawn(|| {
            std::thread::sleep(Duration::from_millis(20));
            notify_input();
        });
        assert!(!wait(&ended, 1000));
        let elapsed = start.elapsed();
        handle.join().unwrap();
        assert!(
            elapsed < Duration::from_millis(250),
            "wait() should wake on notify_input(), took {elapsed:?}"
        );
    }

    #[cfg(windows)]
    #[test]
    fn win_wait_wakes_immediately_on_notify_input() {
        use std::time::{Duration, Instant};

        // SAFETY: Creating a manual-reset test event with default security attributes.
        let ended = unsafe {
            windows_sys::Win32::System::Threading::CreateEventW(
                std::ptr::null(),
                1,
                0,
                std::ptr::null(),
            )
        };
        assert!(!ended.is_null());
        // Clear any leftover wake signal from another test.
        let _ = wait(&ended, 0);

        let start = Instant::now();
        let handle = std::thread::spawn(|| {
            std::thread::sleep(Duration::from_millis(20));
            notify_input();
        });
        assert!(!wait(&ended, 1000));
        let elapsed = start.elapsed();
        handle.join().unwrap();
        // SAFETY: `ended` was created in this test and is closed once.
        unsafe { windows_sys::Win32::Foundation::CloseHandle(ended) };
        assert!(
            elapsed < Duration::from_millis(250),
            "wait() should wake on notify_input(), took {elapsed:?}"
        );
    }
}
