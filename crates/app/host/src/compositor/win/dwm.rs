mod ops;
mod thumbs;

use windows_sys::Win32::Foundation::{HWND, RECT};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use peerparty_display::win_dwm;

use super::state::{GAME_CHROME, is_peer_compositor, notify_active, restore_dialog_focus};
use crate::compositor::{MonitorBounds, PaneFit, PaneRect};
use peerparty_protocol::session::VirtualAspect;

pub(super) use win_dwm::{
    Thumbnail, ThumbnailProperties, dwm_thumbnail_source_size as dwm_source_size,
    dwm_thumbnails as dwm,
};

/// Where a dialog box of `size` goes in `pane` (client coordinates): centred, or at
/// the pane's top left when it's bigger than the pane.
pub(in super::super) fn dialog_spot(pane: PaneRect, size: (i32, i32)) -> (i32, i32) {
    let free = |room: u32, n: i32| ((room as i32).saturating_sub(n) / 2).max(0);
    (
        pane.x + free(pane.width, size.0),
        pane.y + free(pane.height, size.1),
    )
}

/// What a pane has to show.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(in super::super) enum PaneState {
    /// Its game's window or frames.
    Game,
    /// Its copy ended.
    Closed,
    /// Its copy started, with no window or frames yet.
    Starting,
    /// A staggered start hasn't started its copy yet.
    Waiting,
}

/// Each pane's label: a copy that ended says so; one with nothing to show yet (no
/// window, no frames) is starting, and one not started yet is starting soon. A pane
/// hidden (another one zoomed) has none.
pub(in super::super) fn pane_labels(
    panes: &[(PaneRect, PaneState)],
) -> Vec<(usize, PaneRect, String)> {
    panes
        .iter()
        .enumerate()
        .filter(|(_, (p, _))| p.width > 0 && p.height > 0)
        .filter_map(|(i, &(p, state))| {
            let n = i + 1;
            let text = match state {
                PaneState::Game => return None,
                PaneState::Closed => peerparty_rt::t!("overlay.pane_closed", n = n),
                PaneState::Starting => peerparty_rt::t!("overlay.pane_starting", n = n),
                PaneState::Waiting => peerparty_rt::t!("overlay.pane_waiting", n = n),
            };
            Some((i, p, text))
        })
        .collect()
}

/// True if `candidate` sits above `anchor` in the Win32 Z-order.
pub(super) fn is_above(candidate: HWND, anchor: HWND) -> bool {
    const MAX_Z_WALK: usize = 512;
    // SAFETY: `GetWindow` accepts any HWND and returns null when reaching the top of the Z-order.
    let mut cur = unsafe { GetWindow(anchor, GW_HWNDPREV) };
    let mut steps = 0usize;
    while !cur.is_null() {
        if steps >= MAX_Z_WALK {
            return false;
        }
        if cur == candidate {
            return true;
        }
        // SAFETY: `cur` is a non-null HWND returned by the previous `GetWindow` call.
        cur = unsafe { GetWindow(cur, GW_HWNDPREV) };
        steps += 1;
    }
    false
}

/// Strips chrome & taskbar/Alt+Tab presence from a game window, resizes it to its
/// pane, and tucks it strictly behind `compositor`. The calls that wait on the game's
/// window thread are asked of it without waiting (`ShowWindowAsync`,
/// `SWP_ASYNCWINDOWPOS`): a game busy loading, or hung, mustn't stall the session's
/// window, its overlays and every other player's input with it. A hung one isn't
/// touched at all (its style changes would wait for it). False when it wasn't.
pub(super) fn contain_window(
    compositor: HWND,
    src: HWND,
    pane: PaneRect,
    bounds: MonitorBounds,
    hidden: bool,
) -> bool {
    // SAFETY: `src` is checked non-null before querying `IsWindow` and `IsHungAppWindow`.
    if src.is_null() || unsafe { IsWindow(src) } == 0 || unsafe { IsHungAppWindow(src) } != 0 {
        return false;
    }
    // A window in front that's hidden, or tucked behind the session's, would hand the
    // foreground to the next window Windows finds when it goes, under the session's
    // (some other program): the session's takes it first.
    // SAFETY: `GetForegroundWindow` takes no arguments and may return null.
    if !hidden && unsafe { GetForegroundWindow() } == src {
        restore_dialog_focus(compositor, src, true);
    }
    // SAFETY: `src` is a live, non-hung window handle and `compositor` is a valid compositor HWND.
    unsafe {
        let style = GetWindowLongW(src, GWL_STYLE) as u32;
        let want_style = (style & !GAME_CHROME) | WS_POPUP;
        let ex = GetWindowLongW(src, GWL_EXSTYLE) as u32;
        let want_ex = (ex | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE) & !WS_EX_APPWINDOW;
        let had_taskbar = (ex & WS_EX_TOOLWINDOW) == 0 || (ex & WS_EX_APPWINDOW) != 0;
        if had_taskbar && IsWindowVisible(src) != 0 {
            // Shell removes an existing taskbar button only across a hide/show transition.
            ShowWindowAsync(src, SW_HIDE);
        }
        if want_style != style {
            SetWindowLongW(src, GWL_STYLE, want_style as i32);
        }
        if want_ex != ex {
            SetWindowLongW(src, GWL_EXSTYLE, want_ex as i32);
        }
        // A topmost window stays above the session's whatever goes behind what: it's
        // made a plain one first.
        if ex & WS_EX_TOPMOST != 0 {
            SetWindowPos(
                src,
                HWND_NOTOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS,
            );
        }
        if hidden {
            ShowWindowAsync(src, SW_HIDE);
            return true;
        }
        let iconic = IsIconic(src) != 0;
        if iconic {
            ShowWindowAsync(src, SW_RESTORE);
        }
        let (w, h) = (
            i32::try_from(pane.width).unwrap_or(i32::MAX),
            i32::try_from(pane.height).unwrap_or(i32::MAX),
        );
        if w > 0 && h > 0 {
            SetWindowPos(
                src,
                compositor,
                bounds.x.saturating_add(pane.x),
                bounds.y.saturating_add(pane.y),
                w,
                h,
                SWP_NOACTIVATE | SWP_FRAMECHANGED | SWP_SHOWWINDOW | SWP_ASYNCWINDOWPOS,
            );
        } else {
            SetWindowPos(
                src,
                compositor,
                0,
                0,
                0,
                0,
                SWP_NOMOVE
                    | SWP_NOSIZE
                    | SWP_NOACTIVATE
                    | SWP_FRAMECHANGED
                    | SWP_SHOWWINDOW
                    | SWP_ASYNCWINDOWPOS,
            );
        }
        if iconic {
            SetForegroundWindow(compositor);
        }
    }
    notify_active(src as u64);
    true
}

/// Returns `true` when `keep_behind` needs to inspect `src` via `IsWindow`/`IsHungAppWindow`.
pub(super) fn should_check_keep_behind(
    src_is_null: bool,
    fg_matches_src: bool,
    check_zorder: bool,
) -> bool {
    !src_is_null && (fg_matches_src || check_zorder)
}

fn clamp_window_origin(
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    bounds: MonitorBounds,
) -> (i32, i32) {
    let actual_w = right.saturating_sub(left).max(0);
    let actual_h = bottom.saturating_sub(top).max(0);
    let bw = i32::try_from(bounds.width).unwrap_or(i32::MAX);
    let bh = i32::try_from(bounds.height).unwrap_or(i32::MAX);
    let max_x = bounds
        .x
        .saturating_add(bw)
        .saturating_sub(actual_w)
        .max(bounds.x);
    let max_y = bounds
        .y
        .saturating_add(bh)
        .saturating_sub(actual_h)
        .max(bounds.y);
    (left.clamp(bounds.x, max_x), top.clamp(bounds.y, max_y))
}

/// Keeps `src` strictly behind `compositor` and inside `bounds` (without fighting a
/// game that refuses to shrink below its minimum size). Walks the Win32 Z-order via
/// `is_above` only when `check_zorder` is true (foreground change, startup grace, or
/// periodic safety check).
pub(super) fn keep_behind(
    compositor: HWND,
    src: HWND,
    bounds: MonitorBounds,
    fg: HWND,
    check_zorder: bool,
) {
    if !should_check_keep_behind(src.is_null(), fg == src, check_zorder) {
        return;
    }
    // SAFETY: `src` is checked non-null before querying `IsWindow` and `IsHungAppWindow`.
    if unsafe { IsWindow(src) } == 0 || unsafe { IsHungAppWindow(src) } != 0 {
        return;
    }
    if fg == src {
        restore_dialog_focus(compositor, src, true);
    }
    if !check_zorder {
        return;
    }
    // SAFETY: `src` is a live non-hung window handle.
    if unsafe { GetWindowLongW(src, GWL_EXSTYLE) } as u32 & WS_EX_TOPMOST != 0 {
        // SAFETY: `src` is a live non-hung window handle.
        unsafe {
            SetWindowPos(
                src,
                HWND_NOTOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS,
            )
        };
    }
    // SAFETY: `RECT` is plain-old-data; `src` and `compositor` are valid window handles.
    unsafe {
        let mut wr: RECT = std::mem::zeroed();
        let have_rect = GetWindowRect(src, &mut wr) != 0;
        let (clamped_x, clamped_y) =
            clamp_window_origin(wr.left, wr.top, wr.right, wr.bottom, bounds);
        let needs_move = have_rect && (clamped_x != wr.left || clamped_y != wr.top);
        let above = is_above(src, compositor);
        if above && (is_peer_compositor(fg as usize) || fg == src) {
            let mut flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
            if GetWindowThreadProcessId(compositor, std::ptr::null_mut())
                != windows_sys::Win32::System::Threading::GetCurrentThreadId()
            {
                flags |= SWP_ASYNCWINDOWPOS;
            }
            SetWindowPos(compositor, HWND_TOP, 0, 0, 0, 0, flags);
        }
        if needs_move {
            SetWindowPos(
                src,
                compositor,
                clamped_x,
                clamped_y,
                0,
                0,
                SWP_NOSIZE | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS,
            );
        } else if above {
            SetWindowPos(
                src,
                compositor,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS,
            );
        }
    }
}

/// Inputs for `HostWindow::preview_pane`.
pub(in crate::compositor) struct PreviewPaneArgs {
    pub i: usize,
    pub display_pane: PaneRect,
    pub fit: PaneFit,
    pub z: u8,
    pub rotation: u8,
    pub aspect: VirtualAspect,
    pub viewport: Option<(u32, u32)>,
}

/// Inputs for `HostWindow::show`.
pub(in crate::compositor) struct ShowPaneArgs {
    pub i: usize,
    pub source: u64,
    pub layout_pane: PaneRect,
    pub display_pane: PaneRect,
    pub fit: PaneFit,
    pub z: u8,
    pub rotation: u8,
    pub aspect: VirtualAspect,
    pub bounds: MonitorBounds,
    pub viewport: Option<(u32, u32)>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_window_origin_handles_normal_inverted_and_overflow_bounds() {
        let bounds = MonitorBounds {
            x: 100,
            y: 200,
            width: 1920,
            height: 1080,
            dpi: 96,
        };
        assert_eq!(clamp_window_origin(150, 250, 950, 850, bounds), (150, 250));
        assert_eq!(clamp_window_origin(0, 0, 800, 600, bounds), (100, 200));
        assert_eq!(
            clamp_window_origin(2000, 2000, 2800, 2600, bounds),
            (1220, 680)
        );
        // Inverted rect (right < left) saturates size to 0 rather than panicking or expanding max.
        assert_eq!(
            clamp_window_origin(i32::MIN, i32::MAX, i32::MAX, i32::MIN, bounds),
            (100, 1280)
        );
        // Oversized u32 monitor dimensions clamp cleanly via `i32::try_from`.
        let huge = MonitorBounds {
            x: 0,
            y: 0,
            width: u32::MAX,
            height: u32::MAX,
            dpi: 96,
        };
        assert_eq!(clamp_window_origin(50, 60, 450, 360, huge), (50, 60));
    }
}
