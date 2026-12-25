mod cursor;
mod dwm;
mod input;
mod maintain;
#[cfg(test)]
mod tests;

use peerparty_core::sync::Mutex;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use windows_sys::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{BLACK_BRUSH, GetStockObject, HBRUSH};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use peerparty_display::lifecycle::{AtomicShellLifecycle, LifecycleEvent};
use peerparty_display::win_dwm;

#[cfg(test)]
pub(super) use cursor::moved;
pub use cursor::{desired_cursor_at, drain_deferred_cursors, drain_deferred_cursors_except};
#[cfg(test)]
pub(super) use dwm::{PaneState, dialog_spot, pane_labels};
pub(in crate::compositor) use dwm::{PreviewPaneArgs, ShowPaneArgs};
pub use input::handle_session_msg;
pub(super) use input::{Held, ReleaseArgs, drain_input, released, unpack};
#[cfg(test)]
pub(super) use maintain::dialog_closed_focus;

use crate::compositor::{MonitorBounds, PaneFit, PaneRect};
use crate::gpu::{Gpu, RingBlock, SharedSurface};
use cursor::{
    CONFINED_POINTER, FORCE_HIDE_POINTER, HIDE_POINTER, defer_drop_game_cursor, drop_game_cursor,
    has_borrowed_window, post_borrowed_cursor_update, register_borrowed_window,
    reset_session_pointer_statics, take_game_cursor, unregister_borrowed_window,
};
use dwm::{Thumbnail, dwm};
use input::{NO_CLICK, proc};

/// Borderless fullscreen style for the compositor window: zero non-client border.
pub const COMPOSITOR_STYLE: u32 =
    WS_POPUP | WS_MINIMIZEBOX | WS_SYSMENU | WS_VISIBLE | WS_CLIPSIBLINGS | WS_CLIPCHILDREN;

/// Chrome flags stripped from contained split-screen game windows.
const GAME_CHROME: u32 = WS_CAPTION
    | WS_THICKFRAME
    | WS_BORDER
    | WS_DLGFRAME
    | WS_MAXIMIZEBOX
    | WS_MINIMIZEBOX
    | WS_SYSMENU;

/// Ends process `pid` with exit code 1 (ended, not finished).
pub(in super::super) fn terminate(pid: u32) {
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};
    if pid == 0 {
        return;
    }
    // SAFETY: `OpenProcess` returns null on failure; the handle is closed immediately after `TerminateProcess`.
    unsafe {
        let h = OpenProcess(PROCESS_TERMINATE, 0, pid);
        if !h.is_null() {
            TerminateProcess(h, 1);
            windows_sys::Win32::Foundation::CloseHandle(h);
        }
    }
}

pub(in super::super) fn post_close(hwnd: u64) {
    if hwnd != 0 {
        // SAFETY: `hwnd` is non-zero; `PostMessageW` safely rejects invalid window handles.
        unsafe { PostMessageW(hwnd as HWND, WM_CLOSE, 0, 0) };
    }
}

/// Tells a contained game window that it is active/focused without stealing Win32
/// foreground from the compositor window.
pub(in super::super) fn notify_active(hwnd: u64) {
    if hwnd == 0 {
        return;
    }
    let h = hwnd as HWND;
    // SAFETY: `h` is non-zero; `PostMessageW` safely rejects invalid window handles.
    unsafe {
        PostMessageW(h, WM_ACTIVATEAPP, 1, 0);
        PostMessageW(h, WM_ACTIVATE, 1, 0);
        PostMessageW(h, WM_SETFOCUS, 0, 0);
    }
}

#[derive(Clone, Copy)]
pub(in super::super) enum ForwardedInput {
    Mouse {
        monitor: usize,
        msg: u32,
        w: WPARAM,
        cx: i32,
        cy: i32,
        is_wheel: bool,
        is_button_down: bool,
    },
    Key {
        msg: u32,
        w: WPARAM,
        l: LPARAM,
        /// True for `WM_KEYUP` / `WM_SYSKEYUP` whose VK matches a session chord while
        /// `Ctrl+Alt` is held: deliver if the key was already pressed in a game window
        /// (preventing stuck keys), but do not forward a stray unmatched release when
        /// the chord press itself was suppressed.
        only_if_held: bool,
    },
    /// The session's window lost the keyboard (Alt+Tab, a menu, a dialog): what's
    /// down in the games is let go, as its releases go elsewhere now.
    ReleaseAll,
}

/// The message that lets `held` go, for a game window it went down in with `lp`.
fn release_of(held: Held, lp: LPARAM) -> (u32, WPARAM, LPARAM) {
    match held {
        // A key's release: the previous state and transition bits set.
        Held::Key(vk) => (
            WM_KEYUP,
            vk,
            lp | 0xC000_0000u32 as i32 as LPARAM | peerparty_protocol::session::FORWARDED_KEY,
        ),
        Held::Button(msg, x) => (msg, (x as WPARAM) << 16, lp),
    }
}

/// Whether client point `(x, y)` is on the frames drawn in `dest` (not in the bars
/// beside them, or an empty grid cell).
fn on_frames(dest: PaneRect, x: i32, y: i32) -> bool {
    x >= dest.x
        && y >= dest.y
        && i64::from(x) < i64::from(dest.x) + i64::from(dest.width)
        && i64::from(y) < i64::from(dest.y) + i64::from(dest.height)
}

/// Runs `f` with this thread's DPI awareness the game window `h`'s own, so window
/// coordinates come out as the game counts them: a game that isn't DPI aware works
/// in scaled pixels, and a mouse message or cursor position in real ones would land
/// off where the player pointed.
fn in_dpi_of<T>(h: HWND, f: impl FnOnce() -> T) -> T {
    use windows_sys::Win32::UI::HiDpi::{
        GetWindowDpiAwarenessContext, SetThreadDpiAwarenessContext,
    };
    // SAFETY: `h` is a valid HWND; `GetWindowDpiAwarenessContext` returns null on failure.
    let ctx = unsafe { GetWindowDpiAwarenessContext(h) };
    if ctx.is_null() {
        return f();
    }
    // SAFETY: `ctx` is a valid non-null DPI awareness context returned for `h`.
    let was = unsafe { SetThreadDpiAwarenessContext(ctx) };
    let out = f();
    if !was.is_null() {
        // SAFETY: Restores the previous non-null thread DPI awareness context.
        unsafe { SetThreadDpiAwarenessContext(was) };
    }
    out
}

/// Per-window state attached to each compositor HWND via `GWLP_USERDATA` (or borrowed
/// in `shell_win::ShellState` for the persistent primary window), eliminating
/// single-window globals so multiple monitor outputs coexist cleanly.
pub struct WindowData {
    monitor: usize,
    resized: AtomicBool,
    display_changed: AtomicBool,
    close_requested: AtomicBool,
    click: AtomicU64,
    cursor_dirty: AtomicBool,
    focused_dest: [AtomicI32; 4],
    last_move: AtomicU64,
    stage_active: AtomicBool,
    pub(super) shell_cursor: AtomicU8,
    /// Whether an active overlay or shell owns the pointer and hides the native cursor.
    pub overlay_owns_pointer: AtomicBool,
    pub(super) idle_hide_pointer: AtomicBool,
    /// Shared lifecycle state machine for this compositor window.
    pub lifecycle: AtomicShellLifecycle,
    labels: Mutex<Vec<(usize, PaneRect, String)>>,
}

impl WindowData {
    /// Creates fresh per-window state for `monitor`.
    pub fn new(monitor: usize) -> WindowData {
        WindowData {
            monitor,
            resized: AtomicBool::new(false),
            display_changed: AtomicBool::new(false),
            close_requested: AtomicBool::new(false),
            click: AtomicU64::new(NO_CLICK),
            cursor_dirty: AtomicBool::new(false),
            focused_dest: [const { AtomicI32::new(0) }; 4],
            last_move: AtomicU64::new(NO_CLICK),
            stage_active: AtomicBool::new(false),
            shell_cursor: AtomicU8::new(0),
            overlay_owns_pointer: AtomicBool::new(false),
            idle_hide_pointer: AtomicBool::new(false),
            lifecycle: AtomicShellLifecycle::new_session(),
            labels: Mutex::new(Vec::new()),
        }
    }
}

fn window_data<'a>(h: HWND) -> Option<&'a WindowData> {
    // SAFETY: `GetWindowLongPtrW` reads the per-window pointer slot stored by `HostWindow`.
    let p = unsafe { GetWindowLongPtrW(h, GWLP_USERDATA) } as *const WindowData;
    // SAFETY: When non-null, `GWLP_USERDATA` points to a live `WindowData` owned by the window
    // until `HostWindow::drop` clears the slot and frees it.
    (!p.is_null()).then(|| unsafe { &*p })
}

/// Registry of active PeerParty compositor `(hwnd, monitor)` pairs so switching focus
/// between Monitor 1 and Monitor 2's compositor windows never emits `ReleaseAll`, and
/// wheel routing can resolve any compositor HWND's monitor without reading `GWLP_USERDATA`
/// (which holds `*const ShellState` on the persistent `shell_win` HWND).
fn compositor_hwnds() -> &'static Mutex<Vec<(usize, usize)>> {
    static HWNDS: OnceLock<Mutex<Vec<(usize, usize)>>> = OnceLock::new();
    HWNDS.get_or_init(|| Mutex::new(Vec::new()))
}

fn is_peer_compositor(hwnd: usize) -> bool {
    hwnd != 0 && compositor_hwnds().lock().iter().any(|&(h, _)| h == hwnd)
}

fn compositor_monitor(hwnd: usize) -> Option<usize> {
    (hwnd != 0)
        .then(|| {
            compositor_hwnds()
                .lock()
                .iter()
                .find_map(|&(h, m)| (h == hwnd).then_some(m))
        })
        .flatten()
}

fn primary_compositor_hwnd() -> Option<usize> {
    compositor_hwnds()
        .lock()
        .first()
        .map(|&(h, _)| h)
        .filter(|&h| h != 0)
}

fn extract_icon(exe: &Path, size: i32) -> HICON {
    use std::os::windows::ffi::OsStrExt;
    let path: Vec<u16> = exe.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut icon: HICON = std::ptr::null_mut();
    let mut id = 0u32;
    // SAFETY: `path` is NUL-terminated UTF-16 and `&mut icon`/`&mut id` are valid out-pointers.
    let n = unsafe { PrivateExtractIconsW(path.as_ptr(), 0, size, size, &mut icon, &mut id, 1, 0) };
    if n == 0 || n == u32::MAX {
        std::ptr::null_mut()
    } else {
        icon
    }
}

/// A copy shown in a pane: its window, thumbnail, layout pane, monitor bounds, and fitted rect.
struct Shown {
    source: u64,
    thumbnail: Thumbnail,
    layout_pane: PaneRect,
    bounds: MonitorBounds,
    display_pane: PaneRect,
    dest: PaneRect,
    uv: [f32; 4],
    fit: PaneFit,
    z: u8,
    rotation: u8,
    aspect: peerparty_protocol::session::VirtualAspect,
    src_size: (u32, u32),
    adopted_at: Instant,
    grace_retried: bool,
    /// The window draws its frames itself: its thumbnail is hidden.
    drawn: bool,
    /// Whether this pane is currently allowed to show a DWM fallback thumbnail.
    dwm_allowed: bool,
    /// Its window's style and extended style before it was put in its pane, given
    /// back when the session's window goes while it's still there.
    style: (u32, u32),
}

type PaneSurfaceEntry = (Option<Arc<RingBlock>>, Option<Arc<SharedSurface>>, bool);

/// Win32 compositor output window owning pane containment, DWM thumbnails, and GPU presentation.
pub struct HostWindow {
    /// Native Win32 handle for this compositor output window.
    pub hwnd: HWND,
    /// True when `hwnd` and `gpu` are borrowed from `shell_win`'s single persistent
    /// window rather than owned/created by `create_for_monitor`.
    borrowed: bool,
    /// True for secondary `WS_EX_TOOLWINDOW` monitor outputs (`m > 0`).
    is_secondary: bool,
    /// Mirror of Monitor 0's minimized state propagated into secondary outputs.
    parent_minimized: bool,
    /// Heap-allocated per-window state stored in `GWLP_USERDATA` (or in `ShellState`
    /// when `borrowed == true`) and freed in `Drop`.
    wdata: *mut WindowData,
    shown: Vec<Option<Shown>>,
    /// Draws the copies' frames from their shared textures (gpu.rs).
    pub gpu: Option<Gpu>,
    /// Explicit DWM thumbnail mode (`PEERPARTY_COMPOSITOR=dwm`).
    dwm_mode: bool,
    /// Per copy: `SharedSurface::duplicate` failed so DWM fallback is allowed.
    surface_failed: Vec<bool>,
    /// Per copy: its ring block and textures, once its hook reported them.
    surfaces: Vec<PaneSurfaceEntry>,
    /// Per copy: shared input mapping for GPU multi-mouse virtual cursor rendering.
    pane_inputs: Vec<Option<Arc<crate::input_hub::InputMapping>>>,
    /// Per copy: corner toast bitmap drawn inside its pane in Layer 1.
    pane_toasts: Vec<Option<Arc<crate::gpu::PaneToast>>>,
    pane_huds: Vec<Option<Arc<crate::gpu::PaneToast>>>,
    hidden_for_minimize: bool,
    icon_big: HICON,
    icon_small: HICON,
    /// Where the mouse last was over each copy's pane, on screen as that game counts
    /// it (`cursor_for`).
    cursor_screen: Vec<Option<(i32, i32)>>,
    /// Last coalesced `WM_MOUSEMOVE` sequence posted to each copy, and when.
    last_move_posted: Vec<u32>,
    last_move_at: Vec<Instant>,
    /// The real cursor is kept inside this copy's pane (`confine`).
    confined: Option<usize>,
    /// Each copy's display pane, fit, z, rotation, and virtual aspect, as `show`/`preview_pane`
    /// last saw them (whether or not its window is known yet).
    display: Vec<(
        PaneRect,
        PaneFit,
        u8,
        u8,
        peerparty_protocol::session::VirtualAspect,
    )>,
    /// Keys and buttons down in a game window, where (and how) they went.
    pressed: Vec<(Held, isize, LPARAM)>,
    /// What changed in each copy's pane, for its log (`take_notes`).
    pub notes: Vec<(usize, String)>,
    /// Whether CAS sharpening is enabled for upscaled panes.
    upscale: bool,
    /// When the copies' dialog boxes were last looked for (`place_dialogs`).
    dialogs_checked: Option<Instant>,
    /// The dialog boxes put over their panes, already said in the copies' logs.
    dialogs: Vec<usize>,
    /// How often the session's window went under a dialog box (the first few logged).
    dialogs_sunk: u32,
    /// A copy's window in front that isn't its pane's (`keep_session_next`), the copy,
    /// and when it was last seen there.
    copy_front: Option<(usize, usize, Instant)>,
    /// When the session's window last went under a copy's window in front.
    docked_at: Option<Instant>,
    /// How often it went under one, and took the foreground back (the first few logged).
    docked: u32,
    reclaimed: u32,
    /// Current stage zoom transform applied to DWM fallback thumbnails as well as GPU panes.
    stage_transform: Option<crate::gpu::StageTransform>,
    /// True when local pane geometry, surfaces, inputs, toasts, HUDs, or upscale changed
    /// since the last `push_panes()`.
    panes_dirty: bool,
    /// Last `Gpu::state_rev()` observed by `push_panes()`.
    last_gpu_state_rev: u64,
    /// Signature of the last inputs to `label_panes()`, to skip per-tick allocations when unchanged.
    last_label_sig: u64,
    /// Last foreground HWND observed by `maintain()`, used to trigger immediate Z-order checks.
    last_fg: usize,
    /// Last time `maintain()` ran a periodic Z-order check (`is_above`) on game windows.
    zorder_checked_at: Option<Instant>,
}

impl HostWindow {
    /// Borrows the main thread's persistent `shell_win` window and its live `Gpu` for
    /// monitor 0, morphing it in-place to borderless fullscreen with the game's title
    /// and icon — zero window hide/recreate and zero D3D11 teardown.
    pub(crate) fn attach_persistent(
        monitor: usize,
        hwnd: HWND,
        bounds: MonitorBounds,
        title: &str,
        exe: &Path,
    ) -> Option<HostWindow> {
        // SAFETY: `hwnd` is checked non-null before querying `IsWindow`.
        if hwnd.is_null() || unsafe { IsWindow(hwnd) } == 0 {
            return None;
        }
        let first_output = compositor_hwnds().lock().is_empty();
        register_borrowed_window(hwnd);
        if first_output {
            reset_session_pointer_statics();
        }
        let title_text = if title.trim().is_empty() {
            "PeerParty"
        } else {
            title.trim()
        };
        let title_w: Vec<u16> = title_text.encode_utf16().chain(Some(0)).collect();
        let hidden =
            std::env::var(peerparty_protocol::env::SESSION_HIDDEN).is_ok_and(|v| v.trim() == "1");
        let wdata_val = WindowData::new(monitor);
        if crate::is_unified_shell_mode() {
            wdata_val.stage_active.store(true, Ordering::Release);
        }
        let wdata = Box::into_raw(Box::new(wdata_val));
        compositor_hwnds().lock().push((hwnd as usize, monitor));
        let icon_big = extract_icon(exe, 32);
        let icon_small = extract_icon(exe, 16);
        let mut params = crate::shell_bridge::MorphParams {
            bounds,
            title: title_w,
            icon_big,
            icon_small,
            wdata,
            hidden,
            out_gpu: None,
            accepted: false,
        };
        // SAFETY: `hwnd` is a live `shell_win` window and `params` lives on the stack for the
        // synchronous `SendMessageW` call.
        unsafe {
            SendMessageW(
                hwnd,
                crate::shell_bridge::WM_APP_MORPH_TO_SESSION,
                0,
                &mut params as *mut crate::shell_bridge::MorphParams as LPARAM,
            );
        }
        if !params.accepted {
            unregister_borrowed_window(hwnd);
            compositor_hwnds()
                .lock()
                .retain(|&(h, _)| h != hwnd as usize);
            // SAFETY: `shell_win` rejected ownership, so `wdata`, `icon_big`, and `icon_small`
            // are still exclusively owned here and must be freed.
            unsafe {
                drop(Box::from_raw(wdata));
                if !icon_big.is_null() {
                    DestroyIcon(icon_big);
                }
                if !icon_small.is_null() {
                    DestroyIcon(icon_small);
                }
            }
            return None;
        }
        let gpu = params.out_gpu.take().or_else(|| Gpu::start(hwnd));
        // Ownership of game icons transferred to `shell_win` so they are destroyed
        // safely only after PeerParty's own icons are restored.
        Some(HostWindow::new_with_handles(
            hwnd,
            true,
            false,
            wdata,
            gpu,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        ))
    }

    /// A borderless fullscreen top-level window over `bounds` for `monitor` (secondary
    /// outputs use `WS_EX_TOOLWINDOW` so only the primary output shows on the taskbar).
    pub fn create_for_monitor(
        monitor: usize,
        bounds: MonitorBounds,
        title: &str,
        exe: &Path,
        secondary: bool,
    ) -> Option<HostWindow> {
        static CLASS: std::sync::Once = std::sync::Once::new();
        let class: Vec<u16> = "peerparty-compositor"
            .encode_utf16()
            .chain(Some(0))
            .collect();
        let title_text = if title.trim().is_empty() {
            "PeerParty"
        } else {
            title.trim()
        };
        let title_w: Vec<u16> = title_text.encode_utf16().chain(Some(0)).collect();
        // SAFETY: Passing null returns the current process executable's module handle.
        let module = unsafe { GetModuleHandleW(std::ptr::null()) };
        CLASS.call_once(|| {
            let wc = WNDCLASSW {
                lpfnWndProc: Some(proc),
                hInstance: module,
                // SAFETY: `IDC_ARROW` is a built-in system cursor with a null module handle.
                hCursor: unsafe { LoadCursorW(std::ptr::null_mut(), IDC_ARROW) },
                // SAFETY: `BLACK_BRUSH` is a built-in stock GDI brush.
                hbrBackground: unsafe { GetStockObject(BLACK_BRUSH) } as HBRUSH,
                lpszClassName: class.as_ptr(),
                // SAFETY: `WNDCLASSW` is plain-old-data where all zeroes is a valid default.
                ..unsafe { std::mem::zeroed() }
            };
            // SAFETY: `wc` is initialized with a valid NUL-terminated `class` name and `proc`.
            unsafe { RegisterClassW(&wc) };
        });
        let first_output = compositor_hwnds().lock().is_empty();
        if first_output {
            reset_session_pointer_statics();
        }
        let (w, h) = (
            i32::try_from(bounds.width).unwrap_or(i32::MAX),
            i32::try_from(bounds.height).unwrap_or(i32::MAX),
        );
        // A test's session stays out of sight (PEERPARTY_SESSION_HIDDEN).
        let hidden =
            std::env::var(peerparty_protocol::env::SESSION_HIDDEN).is_ok_and(|v| v.trim() == "1");
        let ex_style = if secondary {
            WS_EX_TOOLWINDOW
        } else {
            WS_EX_APPWINDOW
        };
        // SAFETY: `class` and `title_w` are NUL-terminated UTF-16 and `class` was registered above.
        let hwnd = unsafe {
            CreateWindowExW(
                ex_style,
                class.as_ptr(),
                title_w.as_ptr(),
                if hidden {
                    COMPOSITOR_STYLE & !WS_VISIBLE
                } else {
                    COMPOSITOR_STYLE
                },
                bounds.x,
                bounds.y,
                w,
                h,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                module,
                std::ptr::null(),
            )
        };
        if hwnd.is_null() {
            return None;
        }
        let wdata = Box::into_raw(Box::new(WindowData::new(monitor)));
        // SAFETY: `hwnd` is a newly created compositor window; ownership of `wdata` stays with `HostWindow`.
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, wdata as isize) };
        compositor_hwnds().lock().push((hwnd as usize, monitor));
        let icon_big = extract_icon(exe, 32);
        let icon_small = extract_icon(exe, 16);
        // SAFETY: `hwnd` is a live compositor window handle just created above.
        unsafe {
            if !icon_big.is_null() {
                SendMessageW(hwnd, WM_SETICON, ICON_BIG as WPARAM, icon_big as LPARAM);
            }
            if !icon_small.is_null() {
                SendMessageW(hwnd, WM_SETICON, ICON_SMALL as WPARAM, icon_small as LPARAM);
            }
            if hidden {
                SetWindowPos(
                    hwnd,
                    HWND_TOP,
                    bounds.x,
                    bounds.y,
                    w,
                    h,
                    SWP_FRAMECHANGED | SWP_NOACTIVATE,
                );
                if !secondary {
                    eprintln!(
                        "peerparty: session: its window is hidden (PEERPARTY_SESSION_HIDDEN=1)"
                    );
                }
            } else if secondary {
                SetWindowPos(
                    hwnd,
                    HWND_TOP,
                    bounds.x,
                    bounds.y,
                    w,
                    h,
                    SWP_FRAMECHANGED | SWP_SHOWWINDOW | SWP_NOACTIVATE,
                );
            } else {
                SetWindowPos(
                    hwnd,
                    HWND_TOP,
                    bounds.x,
                    bounds.y,
                    w,
                    h,
                    SWP_FRAMECHANGED | SWP_SHOWWINDOW,
                );
                SetForegroundWindow(hwnd);
            }
        }
        let gpu = Gpu::start(hwnd);
        Some(HostWindow::new_with_handles(
            hwnd, false, secondary, wdata, gpu, icon_big, icon_small,
        ))
    }

    fn new_with_handles(
        hwnd: HWND,
        borrowed: bool,
        is_secondary: bool,
        wdata: *mut WindowData,
        gpu: Option<Gpu>,
        icon_big: HICON,
        icon_small: HICON,
    ) -> HostWindow {
        HostWindow {
            hwnd,
            borrowed,
            is_secondary,
            parent_minimized: false,
            wdata,
            shown: Vec::new(),
            gpu,
            dwm_mode: false,
            surface_failed: Vec::new(),
            surfaces: Vec::new(),
            pane_inputs: Vec::new(),
            pane_toasts: Vec::new(),
            pane_huds: Vec::new(),
            hidden_for_minimize: false,
            icon_big,
            icon_small,
            cursor_screen: Vec::new(),
            last_move_posted: Vec::new(),
            last_move_at: Vec::new(),
            confined: None,
            display: Vec::new(),
            pressed: Vec::new(),
            notes: Vec::new(),
            upscale: true,
            dialogs_checked: None,
            dialogs: Vec::new(),
            dialogs_sunk: 0,
            copy_front: None,
            docked_at: None,
            docked: 0,
            reclaimed: 0,
            stage_transform: None,
            panes_dirty: true,
            last_gpu_state_rev: u64::MAX,
            last_label_sig: u64::MAX,
            last_fg: 0,
            zorder_checked_at: None,
        }
    }

    fn restore_shown_windows(&mut self) {
        for s in self.shown.drain(..).flatten() {
            if s.thumbnail != 0
                && let Some(dwm) = dwm()
            {
                // SAFETY: `s.thumbnail` is a registered non-zero DWM thumbnail handle owned by `s`.
                unsafe { (dwm.unregister)(s.thumbnail) };
            }
            // A game still running gets its window back as it was: its frame, its
            // taskbar button, shown (it ends up on its own if the session's window
            // goes first).
            let src = s.source as HWND;
            // SAFETY: `IsWindow` and `IsHungAppWindow` safely accept any HWND.
            if unsafe { IsWindow(src) } != 0 && unsafe { IsHungAppWindow(src) } == 0 {
                // SAFETY: `src` is a live, non-hung game window handle.
                unsafe {
                    // `s.style.1` may already carry `WS_EX_TOOLWINDOW` from the hook's
                    // `CreateWindowEx` containment: always clear it and toggle visibility
                    // so Windows Shell restores the game's taskbar button.
                    let want_ex =
                        (s.style.1 & !(WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE)) | WS_EX_APPWINDOW;
                    let visible = IsWindowVisible(src) != 0;
                    if visible {
                        ShowWindowAsync(src, SW_HIDE);
                    }
                    SetWindowLongW(src, GWL_STYLE, s.style.0 as i32);
                    SetWindowLongW(src, GWL_EXSTYLE, want_ex as i32);
                    SetWindowPos(
                        src,
                        std::ptr::null_mut(),
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE
                            | SWP_NOSIZE
                            | SWP_NOZORDER
                            | SWP_NOACTIVATE
                            | SWP_FRAMECHANGED
                            | SWP_ASYNCWINDOWPOS,
                    );
                    ShowWindowAsync(src, SW_SHOWNOACTIVATE);
                }
            }
        }
    }

    fn data(&self) -> &WindowData {
        // SAFETY: `self.wdata` is allocated in `attach_persistent`/`create_for_monitor` and only
        // freed in `HostWindow::drop` after clearing `GWLP_USERDATA` or restoring `shell_win`.
        unsafe { &*self.wdata }
    }

    /// Clears this output's `focused_dest` when focus is on another monitor.
    pub fn clear_focused_dest(&mut self) {
        for slot in &self.data().focused_dest {
            slot.store(0, Ordering::Relaxed);
        }
        if self.confined.take().is_some() {
            // SAFETY: Passing null to `ClipCursor` releases any active cursor confinement.
            unsafe { ClipCursor(std::ptr::null()) };
        }
    }

    /// Enables or disables CAS sharpening for upscaled panes.
    pub fn set_upscale(&mut self, on: bool) {
        if self.upscale != on {
            self.upscale = on;
            self.panes_dirty = true;
            // Only push when panes already exist so startup `set_quality` never clears
            // `Gpu::hold_frame` before `open_shell_launching()` presents.
            if !self.shown.is_empty() || !self.surfaces.is_empty() || !self.display.is_empty() {
                self.push_panes();
            }
        }
    }

    /// Sets the GPU swap-chain VSync interval (`0` = unsynced, `1..=4` = divisor).
    pub fn set_sync_interval(&mut self, interval: u8) {
        if let Some(gpu) = &self.gpu {
            gpu.set_sync_interval(interval);
        }
    }

    /// Returns and clears whether a `WM_DISPLAYCHANGE` notification was received.
    pub fn take_display_changed(&mut self) -> bool {
        self.data().display_changed.swap(false, Ordering::AcqRel)
    }

    /// Returns whether this compositor window is currently minimized.
    pub fn is_minimized(&self) -> bool {
        // SAFETY: `self.hwnd` is a live compositor window handle.
        unsafe { IsIconic(self.hwnd) != 0 }
    }

    /// Mirrors Monitor 0's minimized state into a secondary output window.
    pub fn set_parent_minimized(&mut self, minimized: bool) {
        self.parent_minimized = minimized;
    }

    /// Moves and resizes this compositor window to `bounds` without activating it.
    pub fn move_to_bounds(&mut self, bounds: MonitorBounds) {
        // SAFETY: `self.hwnd` is a live compositor window handle.
        unsafe {
            SetWindowPos(
                self.hwnd,
                HWND_TOP,
                bounds.x,
                bounds.y,
                bounds.width.max(1) as i32,
                bounds.height.max(1) as i32,
                SWP_NOACTIVATE,
            );
        }
    }

    /// Returns the adopted game window handle for pane `i`, if any.
    pub fn source_hwnd(&self, i: usize) -> Option<isize> {
        self.shown
            .get(i)
            .and_then(|s| s.as_ref())
            .map(|s| s.source as isize)
            .filter(|&h| h != 0)
    }

    /// The client area on screen, with the window's monitor's DPI.
    pub fn client_bounds(&self) -> Option<MonitorBounds> {
        // Minimized, the window is parked off screen with no client area: panes of
        // 0x0 would let every copy out of its pane until it's restored (a game going
        // fullscreen meanwhile sizes itself to the whole monitor, or changes its mode).
        let (x, y, width, height, dpi) = win_dwm::client_screen_bounds(self.hwnd)?;
        Some(MonitorBounds {
            x,
            y,
            width,
            height,
            dpi,
        })
    }

    /// Whether it was resized or moved since the last look.
    pub fn take_resized(&mut self) -> Option<()> {
        self.data()
            .resized
            .swap(false, Ordering::AcqRel)
            .then_some(())
    }

    /// The last click since the last look.
    pub fn take_click(&mut self) -> Option<(i32, i32)> {
        unpack(self.data().click.swap(NO_CLICK, Ordering::AcqRel))
    }

    /// Returns and clears whether the user requested closing this compositor window.
    pub fn take_close_requested(&mut self) -> bool {
        self.data().close_requested.swap(false, Ordering::AcqRel)
    }
}

impl Drop for HostWindow {
    fn drop(&mut self) {
        if self.confined.is_some() {
            // SAFETY: Passing null to `ClipCursor` releases any active cursor confinement.
            unsafe { ClipCursor(std::ptr::null()) };
        }
        let last_output = {
            let mut list = compositor_hwnds().lock();
            list.retain(|&(h, _)| h != self.hwnd as usize);
            list.is_empty()
        };
        if last_output {
            HIDE_POINTER.store(false, Ordering::Relaxed);
            CONFINED_POINTER.store(false, Ordering::Relaxed);
            FORCE_HIDE_POINTER.store(false, Ordering::Relaxed);
            if let Some(old) = take_game_cursor(0, 0, None) {
                if self.borrowed || has_borrowed_window() {
                    defer_drop_game_cursor(old);
                    if !self.borrowed && old != 0 {
                        post_borrowed_cursor_update();
                    }
                } else {
                    // SAFETY: `IDC_ARROW` is a built-in system cursor loaded with a null module handle.
                    unsafe { SetCursor(LoadCursorW(std::ptr::null_mut(), IDC_ARROW)) };
                    drop_game_cursor(old);
                }
            }
        }
        if self.borrowed {
            // Keep the persistent window and its live `Gpu` alive: reset session panes
            // and overlay state, restore surviving game windows, and hand `Gpu` back to
            // `shell_win` synchronously before freeing `self.wdata`.
            if let Some(g) = self.gpu.as_ref() {
                g.reset_for_idle();
            }
            self.restore_shown_windows();
            self.data().shell_cursor.store(0, Ordering::Relaxed);
            self.data()
                .overlay_owns_pointer
                .store(false, Ordering::Relaxed);
            self.data()
                .lifecycle
                .transition(LifecycleEvent::SetOverlayActive(false));
            self.data()
                .idle_hide_pointer
                .store(false, Ordering::Relaxed);
            let mut params = crate::shell_bridge::RestoreParams {
                gpu: self.gpu.take(),
                keep_fullscreen: crate::has_pending_split_switch(),
                defer_geometry: true,
            };
            // SAFETY: `self.hwnd` is a live borrowed `shell_win` HWND and `params` lives on the
            // stack for the synchronous `SendMessageW` call.
            unsafe {
                SendMessageW(
                    self.hwnd,
                    crate::shell_bridge::WM_APP_RESTORE_TO_SHELL,
                    0,
                    &mut params as *mut crate::shell_bridge::RestoreParams as LPARAM,
                );
            }
            // If `SendMessageW` couldn't deliver (window already gone), drop `params.gpu` cleanly.
            drop(params.gpu.take());
            // SAFETY: `IsWindow` safely accepts any HWND.
            if unsafe { IsWindow(self.hwnd) } == 0 {
                drain_deferred_cursors();
            }
            unregister_borrowed_window(self.hwnd);
            // SAFETY: `shell_win` released its borrow of `self.wdata` in `WM_APP_RESTORE_TO_SHELL`;
            // we own the unique allocation and null it out after freeing.
            unsafe {
                if !self.wdata.is_null() {
                    drop(Box::from_raw(self.wdata));
                    self.wdata = std::ptr::null_mut();
                }
            }
            return;
        }
        // The drawing thread goes before the window it draws in; one that won't stop
        // keeps the window (hidden), rather than presenting to a destroyed one.
        let stopped = self.gpu.as_mut().is_none_or(|g| g.stop());
        self.gpu = None;
        self.restore_shown_windows();
        // SAFETY: `self.hwnd` is owned by this `HostWindow`; clearing `GWLP_USERDATA` prevents
        // any later message from dereferencing `self.wdata` before freeing it and the owned icons.
        unsafe {
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            if stopped {
                DestroyWindow(self.hwnd);
            } else {
                ShowWindow(self.hwnd, SW_HIDE);
            }
            if !self.wdata.is_null() {
                drop(Box::from_raw(self.wdata));
                self.wdata = std::ptr::null_mut();
            }
            if !self.icon_big.is_null() {
                DestroyIcon(self.icon_big);
            }
            if !self.icon_small.is_null() {
                DestroyIcon(self.icon_small);
            }
        }
    }
}
