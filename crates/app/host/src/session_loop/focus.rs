use peerparty_protocol::ipc::HostMsg;

use super::super::*;
use peerparty_display::desktop;
use peerparty_input::pad;

/// Per-pane compositor window handles (one per instance slot), so each pane carries
/// its own monitor's compositor HWND even when unfocused or while a UI layer is open.
pub(in super::super) fn pane_compositor_hwnds(
    compositor: Option<&CompositorWindow>,
    instance_count: usize,
) -> Vec<u64> {
    let Some(c) = compositor else {
        return Vec::new();
    };
    (0..instance_count).map(|i| c.hwnd_for_pane(i)).collect()
}

/// Fills `out` with per-pane compositor window handles without allocating.
pub(in super::super) fn fill_pane_compositor_hwnds(
    out: &mut Vec<u64>,
    compositor: Option<&CompositorWindow>,
    instance_count: usize,
) {
    out.clear();
    let Some(c) = compositor else {
        return;
    };
    for i in 0..instance_count {
        out.push(c.hwnd_for_pane(i));
    }
}

/// Screen-space pane projection of `focus` (with live-OS-pointer flag and foreground
/// status), for in-process hardware `GetCursorPos` and one-shot `SetCursorPos` warps.
pub(in super::super) fn focus_pane_projection(
    compositor: Option<&CompositorWindow>,
    focus: Option<usize>,
    front: bool,
    overlay_open: bool,
    kbm_off: bool,
) -> peerparty_protocol::input_shm::PaneProjection {
    let Some(c) = compositor else {
        return peerparty_protocol::input_shm::PaneProjection::default();
    };
    let hwnd = focus.map_or_else(|| c.hwnd(), |f| c.hwnd_for_pane(f));
    let comp_front =
        front && !overlay_open && !kbm_off && hwnd != 0 && desktop::in_front(std::process::id());
    match focus {
        // Live in-process OS cursor projection requires native Win32 cursor coordinates;
        // under Linux/Wine the compositor projects X11/Wayland coordinates into SHM and
        // forwards `WM_MOUSEMOVE` directly.
        Some(f) => c.pane_projection(f, cfg!(windows), comp_front),
        None => peerparty_protocol::input_shm::PaneProjection {
            compositor_hwnd: hwnd,
            ..Default::default()
        },
    }
}

/// The copy in front: while a session's window is in front, the copy in its focused
/// pane; otherwise the copy whose own window is in front.
pub(in super::super) fn front_copy(
    compositor: Option<&CompositorWindow>,
    instances: &[InstanceConn],
) -> Option<usize> {
    if let Some(c) = compositor.filter(|c| c.hwnd() != 0)
        && desktop::in_front(std::process::id())
    {
        let i = c.focused();
        if instances.get(i).is_some_and(|i| !i.is_gone()) {
            return Some(i);
        }
    }
    instances.iter().position(|i| i.in_front())
}

/// Each copy's window: in front as it opened, or since (`Front`). A split-screen
/// session's only; a copy alone follows the front as before.
pub(in super::super) fn note_fronts(
    compositor: Option<&CompositorWindow>,
    focus: usize,
    instances: &mut [InstanceConn],
) {
    if compositor.is_none() || instances.len() <= 1 {
        return;
    }
    if instances
        .iter()
        .all(|inst| inst.is_gone() || inst.front == instance::Front::Since)
    {
        return;
    }
    let fg = desktop::foreground().pid;
    for k in 0..instances.len() {
        let Some(inst) = instances.get_mut(k) else {
            continue;
        };
        if inst.is_gone() {
            continue;
        }
        let was = inst.front;
        inst.front = was.next(inst.pid == fg);
        if inst.front == instance::Front::Opened && was == instance::Front::Never && k != focus {
            let text = format!(
                "session: player {}'s window came to the front as it opened: the keyboard and mouse stay with player {} (click a pane, or Ctrl+Alt+1-4, to move them)",
                k + 1,
                focus + 1
            );
            inst.send(&HostMsg::Note { text: text.clone() });
            if let Some(focused) = instances.get_mut(focus) {
                focused.send(&HostMsg::Note { text });
            }
        }
    }
}

/// Copy `i`'s window is in front only because it just opened (`Front::Opened`).
pub(in super::super) fn opened_in_front(instances: &[InstanceConn], i: usize) -> bool {
    instances
        .get(i)
        .is_some_and(|c| c.in_front() && c.front == instance::Front::Opened)
}

/// Where the overlay or a toast goes for copy `i`: copy `i`'s pane of a session's
/// window, else copy `i`'s own window.
pub(in super::super) fn pane_rect(
    compositor: Option<&CompositorWindow>,
    instances: &mut [InstanceConn],
    i: usize,
) -> Option<Rect> {
    if let Some(c) = compositor.filter(|c| c.hwnd() != 0) {
        let b = c.pane_bounds(i);
        let p = c
            .display_panes()
            .get(i)
            .copied()
            .filter(|p| p.width > 100 && p.height > 100)?;
        let (w, h) = (
            i32::try_from(p.width).unwrap_or(i32::MAX),
            i32::try_from(p.height).unwrap_or(i32::MAX),
        );
        let (left, top) = (b.x.saturating_add(p.x), b.y.saturating_add(p.y));
        return Some(Rect {
            left,
            top,
            right: left.saturating_add(w),
            bottom: top.saturating_add(h),
        });
    }
    instances.get_mut(i)?.game_rect()
}

/// The size of copy `i`'s overlay canvas over `r` (its pane on screen): the game's
/// frames' when it's drawn inside them (the session's window shows them scaled into
/// the pane, letterboxed), else the pane's.
pub(in super::super) fn canvas_size(
    inst: &InstanceConn,
    r: &Rect,
    uses_compositor_overlay: bool,
    use_ingame: bool,
) -> (usize, usize) {
    let pane = (
        usize::try_from(r.right.saturating_sub(r.left)).unwrap_or(0),
        usize::try_from(r.bottom.saturating_sub(r.top)).unwrap_or(0),
    );
    if uses_compositor_overlay || !use_ingame {
        return pane;
    }
    match inst
        .viewport
        .as_ref()
        .filter(|v| v.width > 100 && v.height > 100)
    {
        Some(v) => (v.width as usize, v.height as usize),
        None => pane,
    }
}

thread_local! {
    /// Reused per-thread scratch buffer for [`fill_pane_styles`].
    pub(in super::super) static PANE_STYLES_SCRATCH: std::cell::RefCell<Vec<pad::Style>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Fills `out` with the controller kind whose button pictures each copy's overlay shows:
/// its own player's controller in a split-screen session, else the one last used.
pub(in super::super) fn fill_pane_styles(
    out: &mut Vec<pad::Style>,
    input: &mut InputHub,
    routing: &InputRoutingState,
    instance_count: usize,
    pane_count: usize,
    has_compositor: bool,
) {
    out.clear();
    let pads = input.pads();
    let last = pads.style;
    if !has_compositor || instance_count <= 1 {
        out.resize(pane_count, last);
        return;
    }
    let seats = pads.seat_info();
    out.reserve(pane_count);
    for i in 0..pane_count {
        let style = routing
            .seat_map
            .get(i)
            .and_then(|ports| {
                ports
                    .iter()
                    .find_map(|&flat| seats.get(flat).and_then(|s| s.as_ref()))
            })
            .map_or(last, |s| s.style);
        out.push(style);
    }
}

/// Returns which monitor currently hosts an active UI overlay for capture-scoping purposes.
pub(in super::super) fn active_ui_monitor(
    shell: &ShellState,
    overlay: &OverlayController,
    focus: usize,
    compositor: Option<&CompositorWindow>,
) -> Option<usize> {
    let c = compositor?;
    let max_mon = c.monitors().len().saturating_sub(1);
    if shell.ui.is_visible() {
        Some(shell.monitor.unwrap_or(0).min(max_mon))
    } else if shell.studio.active {
        Some(shell.studio.active_monitor.min(max_mon))
    } else if overlay.is_open(focus) {
        Some(c.pane_monitor(focus))
    } else {
        None
    }
}

/// The keyboard and mouse are taken from the games while the focused copy's overlay
/// or Layout Studio is open (and neither Game Bar nor a foreground popup is over it);
/// another copy's open overlay is worked with its player's controller alone.
pub(in super::super) fn update_capture(
    focus: usize,
    overlay: &OverlayController,
    shell: &ShellState,
    compositor: Option<&CompositorWindow>,
    avoid_swallow: bool,
    focus_blocked: bool,
) {
    let overlay_open = overlay.panes.get(focus).is_some_and(|p| p.visible);
    let shell_on = shell.is_active() && !shell.unfocused;
    let max_mon = compositor.map_or(0, |c| c.monitors().len().saturating_sub(1));
    let target_mon = if shell.ui.is_visible() && !shell.unfocused {
        Some(shell.monitor.unwrap_or(0).min(max_mon))
    } else if shell.studio.active && !shell.unfocused {
        Some(shell.studio.active_monitor.min(max_mon))
    } else if overlay_open {
        compositor.map(|c| c.pane_monitor(focus))
    } else {
        None
    };
    let ui_wants_capture = (overlay_open || shell_on) && !overlay.any_system_overlay();
    let want_capture = ui_wants_capture && !avoid_swallow;
    platform::apply_input_capture(
        want_capture,
        ui_wants_capture,
        avoid_swallow,
        target_mon,
        focus_blocked,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fill_pane_styles_reuses_scratch_capacity() {
        let mut hub = InputHub::new();
        let routing = InputRoutingState::default();
        let mut buf = Vec::with_capacity(8);
        let cap = buf.capacity();
        fill_pane_styles(&mut buf, &mut hub, &routing, 1, 3, false);
        assert_eq!(buf.len(), 3);
        assert_eq!(buf.capacity(), cap);
        let first = buf.first().copied();
        assert!(buf.iter().all(|&s| Some(s) == first));

        fill_pane_styles(&mut buf, &mut hub, &routing, 2, 2, true);
        assert_eq!(buf.len(), 2);
        assert_eq!(buf.capacity(), cap);
    }
}
