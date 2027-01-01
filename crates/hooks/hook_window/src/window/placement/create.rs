use super::*;

pub fn should_contain_created_window(
    ex_style: u32,
    style: u32,
    w: i32,
    h: i32,
    parent: isize,
) -> bool {
    if parent != 0 {
        return false;
    }
    if style & (WS_CHILD | WS_DISABLED) != 0 || ex_style & WS_EX_TOOLWINDOW != 0 {
        return false;
    }
    const CW_USEDEFAULT: i32 = i32::MIN;
    if w == CW_USEDEFAULT || h == CW_USEDEFAULT {
        return (style & (WS_CAPTION | WS_OVERLAPPEDWINDOW | WS_POPUP)) != 0;
    }
    w >= 320 && h >= 200
}

pub(in crate::window) const DIALOG_CLASS_ATOM: usize = 32770;

/// Whether a `CreateWindowExW/A` `lpClassName` names the standard Win32 dialog class
/// (`MAKEINTATOM(32770)` or `"#32770"`). Values below `0x10000` are atoms, never pointers.
fn is_dialog_class<C: Copy + PartialEq + From<u8>>(class_name: *const C) -> bool {
    let addr = class_name as usize;
    if addr == 0 {
        return false;
    }
    if addr < 0x10000 {
        return addr == DIALOG_CLASS_ATOM;
    }
    const DIALOG_CLASS: &[u8] = b"#32770\0";
    if !crate::sys::read::readable(addr, DIALOG_CLASS.len() * std::mem::size_of::<C>()) {
        return false;
    }
    for (i, &b) in DIALOG_CLASS.iter().enumerate() {
        // SAFETY: `crate::sys::read::readable` verified all `DIALOG_CLASS.len()` code units
        // starting at `class_name` are committed and readable.
        if unsafe { class_name.add(i).read_unaligned() } != C::from(b) {
            return false;
        }
    }
    true
}

#[cfg(test)]
pub(in crate::window) fn is_dialog_class_w(class_name: *const u16) -> bool {
    is_dialog_class(class_name)
}

/// ANSI form of `is_dialog_class_w`.
#[cfg(test)]
pub(in crate::window) fn is_dialog_class_a(class_name: *const u8) -> bool {
    is_dialog_class(class_name)
}

/// Pure helper: whether `CreateWindowEx` should strip `WS_VISIBLE` so a newly created
/// top-level window does not surface at `HWND_TOP` above the fullscreen compositor before
/// being shown atomically behind it.
pub fn should_defer_create_visible(
    is_contained_create: bool,
    style: u32,
    has_live_compositor: bool,
) -> bool {
    is_contained_create
        && (style & WS_VISIBLE) != 0
        && (style & WS_CHILD) == 0
        && has_live_compositor
}

/// Pure helper: whether a non-contained, non-dialog, non-child top-level helper/splash
/// window should be sunk behind the fullscreen compositor while split-screen containment
/// is active.
pub fn should_sink_helper_window(
    is_contained: bool,
    is_dialog: bool,
    style: u32,
    containment_active: bool,
    has_live_compositor: bool,
) -> bool {
    !is_contained
        && !is_dialog
        && (style & WS_CHILD) == 0
        && containment_active
        && has_live_compositor
}

/// Restores visibility for a top-level window whose `WS_VISIBLE` was stripped during
/// `CreateWindowEx`, showing it atomically behind the compositor and falling back to
/// `ShowWindow` only if the compositor vanished.
pub(super) fn show_deferred_created_window(hwnd: isize) {
    if show_behind_compositor(hwnd) {
        return;
    }
    if let Some(show) = SHOW_WINDOW.get() {
        // SAFETY: Calls original `ShowWindow` trampoline with `SW_SHOWNOACTIVATE`.
        unsafe { show.call(hwnd, SW_SHOWNOACTIVATE) };
    } else {
        // SAFETY: `ShowWindow` accepts any `HWND` handle safely.
        unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::ShowWindow(hwnd as HWND, SW_SHOWNOACTIVATE)
        };
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "mirrors Win32 CreateWindowEx geometry/style parameters plus forwarding closure"
)]
fn create_window_ex_impl<C: Copy + PartialEq + From<u8>>(
    ex_style: u32,
    class_name: *const C,
    style: u32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    parent: isize,
    call: impl FnOnce(u32, u32, i32, i32, i32, i32) -> isize,
) -> isize {
    let (mut ex_style, mut style, mut x, mut y, mut w, mut h) = (ex_style, style, x, y, w, h);
    let is_dlg = is_dialog_class(class_name);
    let is_contained = !is_dlg
        && contain_created(
            &mut ex_style,
            &mut style,
            &mut x,
            &mut y,
            &mut w,
            &mut h,
            parent,
        );
    let asked = (x, y);
    if !is_contained {
        place_other_created(style, is_dlg, &mut x, &mut y, w, h, parent);
    }
    const HWND_MESSAGE: isize = -3;
    let has_comp = live_compositor_hwnd() != 0;
    let defer_visible = should_defer_create_visible(is_contained, style, has_comp)
        || ((style & WS_VISIBLE) != 0
            && parent != HWND_MESSAGE
            && !(parent != 0 && is_dialog(parent as HWND))
            && should_sink_helper_window(
                is_contained,
                is_dlg,
                style,
                current_pane().is_some(),
                has_comp,
            ));
    if defer_visible {
        style &= !WS_VISIBLE;
    }
    let hwnd = call(ex_style, style, x, y, w, h);
    if is_contained && hwnd != 0 {
        note_created_window(hwnd as usize, defer_visible);
    } else if hwnd != 0 {
        if asked != (x, y) {
            told_other_placed(hwnd, asked, (x, y), is_dlg);
        } else if is_dlg {
            place_other_window_now(hwnd);
        }
    }
    if defer_visible && hwnd != 0 {
        show_deferred_created_window(hwnd);
    }
    hwnd
}

crate::sys::ffi::ffi_fn! {
    pub(in crate::window) unsafe extern "system" fn detour_create_window_ex_w(
        ex_style: u32,
        class_name: *const u16,
        window_name: *const u16,
        style: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        parent: isize,
        menu: isize,
        instance: isize,
        param: *const core::ffi::c_void,
    ) -> isize {
        let Some(hook) = CREATE_WINDOW_EX_W.get() else { return 0 };
        create_window_ex_impl(ex_style, class_name, style, x, y, w, h, parent, |ex, st, x, y, w, h| {
            // SAFETY: Forwards caller arguments (with adjusted placement/style) to `CreateWindowExW`.
            unsafe {
                hook.call(ex, class_name, window_name, st, x, y, w, h, parent, menu, instance, param)
            }
        })
    }
}

/// A window the game is making goes straight into its pane, as `reposition_window`
/// puts one already there (the pane's size: the window is the pane). Whether it did.
pub(in crate::window) fn contain_created(
    ex_style: &mut u32,
    style: &mut u32,
    x: &mut i32,
    y: &mut i32,
    w: &mut i32,
    h: &mut i32,
    parent: isize,
) -> bool {
    let Some(pane) = current_pane() else {
        return false;
    };
    if !should_contain_created_window(*ex_style, *style, *w, *h, parent) {
        return false;
    }
    *style = (*style & !CHROME_STYLES) | WS_POPUP;
    *ex_style = contained_ex_style(*ex_style, crate::sys::wine::is_wine());
    (*x, *y, *w, *h) = (
        pane.x,
        pane.y,
        clamp_i32(pane.width),
        clamp_i32(pane.height),
    );
    true
}

crate::sys::ffi::ffi_fn! {
    /// The ANSI form, for games built without Unicode.
    pub(in crate::window) unsafe extern "system" fn detour_create_window_ex_a(
        ex_style: u32,
        class_name: *const u8,
        window_name: *const u8,
        style: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        parent: isize,
        menu: isize,
        instance: isize,
        param: *const core::ffi::c_void,
    ) -> isize {
        let Some(hook) = CREATE_WINDOW_EX_A.get() else { return 0 };
        create_window_ex_impl(ex_style, class_name, style, x, y, w, h, parent, |ex, st, x, y, w, h| {
            // SAFETY: Forwards caller arguments (with adjusted placement/style) to `CreateWindowExA`.
            unsafe {
                hook.call(ex, class_name, window_name, st, x, y, w, h, parent, menu, instance, param)
            }
        })
    }
}

pub(in crate::window) const WDA_MONITOR: u32 = 0x0000_0001;
pub(in crate::window) const WDA_EXCLUDEFROMCAPTURE: u32 = 0x0000_0011;

/// Pure helper: returns the `(dx, dy)` offset between screen and workspace coordinates
/// for `WINDOWPLACEMENT::rcNormalPosition`. Top-level windows without `WS_CHILD` or
/// `WS_EX_TOOLWINDOW` interpret `rcNormalPosition` relative to the monitor's work-area
/// origin (`rcWork.left - rcMonitor.left`, `rcWork.top - rcMonitor.top`), while child
/// and tool windows use screen coordinates directly (`(0, 0)`).
pub fn workspace_origin_offset(
    style: u32,
    ex_style: u32,
    rc_monitor: RECT,
    rc_work: RECT,
) -> (i32, i32) {
    if (style & WS_CHILD) != 0 || (ex_style & WS_EX_TOOLWINDOW) != 0 {
        return (0, 0);
    }
    (
        rc_work.left.saturating_sub(rc_monitor.left),
        rc_work.top.saturating_sub(rc_monitor.top),
    )
}

fn window_placement_work_offset(h: isize, pane: PaneRect) -> (i32, i32) {
    let _err = LastErrorGuard::new();
    // SAFETY: `GetWindowLongW` accepts any `HWND` handle safely.
    let style = unsafe { GetWindowLongW(h as HWND, GWL_STYLE) } as u32;
    // SAFETY: `GetWindowLongW` accepts any `HWND` handle safely.
    let ex_style = unsafe { GetWindowLongW(h as HWND, GWL_EXSTYLE) } as u32;
    if (style & WS_CHILD) != 0 || (ex_style & WS_EX_TOOLWINDOW) != 0 {
        return (0, 0);
    }
    let Some((rc_monitor, rc_work)) = real_monitor_rects_for_pane(h, pane) else {
        return (0, 0);
    };
    workspace_origin_offset(style, ex_style, rc_monitor, rc_work)
}

/// Pure helper: sanitizes a `WINDOWPLACEMENT` for a contained game window in `pane`,
/// converting `pane`'s screen coordinates into workspace coordinates by subtracting
/// `work_offset` (`(rcWork.left - rcMonitor.left, rcWork.top - rcMonitor.top)` for
/// top-level non-tool windows, or `(0, 0)` for `WS_CHILD` / `WS_EX_TOOLWINDOW`), and
/// maps activating, maximizing, and minimizing `show_cmd` values through `kept_show`
/// to `SW_SHOWNOACTIVATE` (4).
pub fn kept_window_placement(
    mut wp: WindowPlacement,
    pane: PaneRect,
    exclusive: Option<(u32, u32)>,
    work_offset: (i32, i32),
) -> WindowPlacement {
    let (tw, th) = target_window_size(pane, exclusive);
    let left = pane.x.saturating_sub(work_offset.0);
    let top = pane.y.saturating_sub(work_offset.1);
    wp.rc_normal_position = RECT {
        left,
        top,
        right: left.saturating_add(tw),
        bottom: top.saturating_add(th),
    };
    wp.show_cmd = kept_show(wp.show_cmd as i32) as u32;
    wp
}

/// Pure helper: whether `SetWindowDisplayAffinity(hwnd, affinity)` should be no-oped
/// (returning `TRUE` / `1`) so a contained window cannot exclude itself from DWM/WGC
/// capture.
pub fn should_noop_display_affinity(affinity: u32, is_contained: bool) -> bool {
    is_contained && matches!(affinity, WDA_MONITOR | WDA_EXCLUDEFROMCAPTURE)
}

crate::sys::ffi::ffi_fn! {
    pub(in crate::window) unsafe extern "system" fn detour_set_window_placement(
        h: isize,
        lpwndpl: *const WindowPlacement,
    ) -> i32 {
        let Some(hook) = SET_WINDOW_PLACEMENT.get() else {
            return 0;
        };
        if lpwndpl.is_null() {
            // SAFETY: Forwards null pointer to original `SetWindowPlacement`.
            return unsafe { hook.call(h, lpwndpl) };
        }
        // Validate `length` before copying the full `WindowPlacement` struct so a
        // truncated caller buffer cannot be read past its end.
        // SAFETY: `lpwndpl` is non-null and Win32 `WINDOWPLACEMENT` begins with `length`.
        let len = unsafe { (*lpwndpl).length } as usize;
        if len < std::mem::size_of::<WindowPlacement>() {
            // SAFETY: Forwards undersized caller buffer unchanged to `SetWindowPlacement`.
            return unsafe { hook.call(h, lpwndpl) };
        }
        // SAFETY: `len >= size_of::<WindowPlacement>()` was validated above.
        let orig = unsafe { *lpwndpl };
        if orig.show_cmd == SW_HIDE as u32 {
            hand_foreground_on_leaving(h, false);
        } else {
            maybe_promote_contained(h);
        }
        let Some(pane) = contained(h) else {
            // SAFETY: Forwards non-contained window placement unchanged to `SetWindowPlacement`.
            return unsafe { hook.call(h, lpwndpl) };
        };
        let work_offset = window_placement_work_offset(h, pane);
        let patched = kept_window_placement(
            orig,
            pane,
            crate::video::fullscreen::frame_window_size(),
            work_offset,
        );
        let moved = (orig.rc_normal_position.left, orig.rc_normal_position.top)
            != (patched.rc_normal_position.left, patched.rc_normal_position.top);
        if moved
            || patched.rc_normal_position.right != orig.rc_normal_position.right
            || patched.rc_normal_position.bottom != orig.rc_normal_position.bottom
            || patched.show_cmd != orig.show_cmd
        {
            told_kept("SetWindowPlacement");
        }
        // SAFETY: `patched` is a valid initialized `WindowPlacement` struct.
        let rc = unsafe { hook.call(h, &patched) };
        if rc != 0 && patched.show_cmd != SW_HIDE as u32 {
            sink_behind_compositor(h);
        }
        if rc != 0 && moved {
            tell_true_place(
                h,
                (
                    orig.rc_normal_position.left.saturating_add(work_offset.0),
                    orig.rc_normal_position.top.saturating_add(work_offset.1),
                ),
            );
        }
        rc
    }
}

crate::sys::ffi::ffi_fn! {
    pub(in crate::window) unsafe extern "system" fn detour_set_window_display_affinity(
        h: isize,
        affinity: u32,
    ) -> i32 {
        maybe_promote_contained(h);
        if should_noop_display_affinity(affinity, contained(h).is_some()) {
            crate::log_throttled!(3, |_| {
                log!(
                    "window: suppressed SetWindowDisplayAffinity(0x{h:x}, {affinity:#x}) on contained window so capture stays visible"
                );
            });
            return 1;
        }
        SET_WINDOW_DISPLAY_AFFINITY
            .get()
            .map_or(0, |hook| {
                // SAFETY: Forwards caller arguments to original `SetWindowDisplayAffinity`.
                unsafe { hook.call(h, affinity) }
            })
    }
}

#[cfg(test)]
mod placement_tests {
    use super::target_window_size;

    #[test]
    fn exclusive_window_size_keeps_valid_backbuffer() {
        let pane = peerparty_protocol::session::PaneRect {
            x: 0,
            y: 0,
            width: 1720,
            height: 1440,
        };
        assert_eq!(target_window_size(pane, None), (1720, 1440));
        assert_eq!(target_window_size(pane, Some((720, 576))), (720, 576));
        assert_eq!(target_window_size(pane, Some((1024, 768))), (1024, 768));
        assert_eq!(
            target_window_size(pane, Some((64, 64))),
            (1720, 1440),
            "tiny throwaway ignored"
        );
    }
}
