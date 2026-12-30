use peerparty_display::desktop;
use peerparty_protocol::ipc::HostMsg;

use crate::{
    CompositorWindow, InputRoutingState, InstanceConn, OverlayController, ShellState, input,
};

pub(crate) struct PointerUpdateArgs<'a> {
    pub(crate) front: bool,
    pub(crate) focus: usize,
    pub(crate) focus_blocked: bool,
    pub(crate) instances: &'a [InstanceConn],
    pub(crate) compositor: &'a mut Option<CompositorWindow>,
    pub(crate) overlay: &'a OverlayController,
    pub(crate) shell: &'a ShellState,
}

impl InputRoutingState {
    /// Keeps the real mouse in the focused pane while its game has locked its cursor (an
    /// aiming game), and hides the pointer while locked, while the focused overlay or
    /// Layout Studio owns the cursor (`WH_MOUSE_LL` anchors the system cursor while the
    /// overlay draws its own), while the game hid its cursor (`ShowCursor`), or while the
    /// mouse sits idle with controllers active (or KBM off).
    pub(crate) fn update_pointer(&mut self, args: PointerUpdateArgs<'_>) {
        let PointerUpdateArgs {
            front,
            focus,
            focus_blocked,
            instances,
            compositor,
            overlay,
            shell,
        } = args;
        let f = focus;
        // The mouse went to another player: a pointer left over another pane would hold
        // the game's cursor at its pane's edge until it crossed over. Not while an overlay
        // or Layout Studio is open (the pointer is working it): once it closes.
        if self.pointer_to_focus && (*self.kbm_off || instances.get(f).is_none_or(|i| i.is_gone()))
        {
            self.pointer_to_focus = false;
        }
        if self.pointer_to_focus
            && front
            && !focus_blocked
            && let Some(c) = compositor.as_ref()
        {
            self.pointer_to_focus = false;
            if desktop::in_front(std::process::id())
                && c.pointer_into(f)
                && let Some(inst) = instances.get(f)
            {
                inst.send(&HostMsg::Note {
                    text: "session: the mouse was over another pane: the pointer moved to the middle of this one, whose player has it now".into(),
                });
            }
        }
        // Only idle-hide the pointer when KBM is off OR the *focused* pane itself is
        // driven by a controller (never hide a KB/M player's cursor just because another
        // pane in the session uses a controller).
        let focused_has_pad = instances
            .get(f)
            .is_some_and(|i| i.input.as_ref().is_some_and(|b| b.pad_connected()));
        let fb = instances
            .get(f)
            .and_then(|i| i.input.as_ref())
            .and_then(|b| b.cursor_channel())
            .and_then(|ch| ch.read_feedback());
        let cursor_bmp = instances
            .get(f)
            .and_then(|i| i.input.as_ref())
            .and_then(|b| b.cursor_bitmap());
        let multi_mouse = self.multi_mouse_active(f, instances);
        let shell_visible = shell.ui.is_visible();
        let shell_on = shell.is_active();
        let shell_mon = shell.monitor.unwrap_or(0);
        let (ours, hw_shell_cursor, shell_mon_bounds) = {
            let Some(c) = compositor.as_ref() else {
                return;
            };
            let ours = front && c.hwnd() != 0 && desktop::in_front(std::process::id());
            let hw_shell_cursor = cfg!(windows)
                && ours
                && shell_visible
                && !overlay.under_gamebar
                && c.supports_gpu_overlay(shell_mon);
            let shell_mon_bounds = hw_shell_cursor.then(|| {
                let b = c
                    .monitors()
                    .get(shell_mon)
                    .copied()
                    .unwrap_or_else(|| c.bounds());
                (
                    b.x,
                    b.y,
                    b.x.saturating_add(b.width as i32),
                    b.y.saturating_add(b.height as i32),
                )
            });
            (ours, hw_shell_cursor, shell_mon_bounds)
        };
        input::set_hardware_cursor(hw_shell_cursor, shell_mon_bounds);
        let shell_ptr_visible = shell.ui.pointer_visible();
        let studio_on = shell.studio.active;
        let overlay_owns_mask =
            overlay.overlay_owns_mask(shell, compositor.as_ref(), ours, hw_shell_cursor);
        let Some(c) = compositor.as_mut() else {
            return;
        };
        let active = ours && !focus_blocked && instances.get(f).is_some_and(|i| !i.is_gone());
        let (clipped, recentering, hidden_show, hidden_shape, shape, shape_gen, clip_norm) =
            match fb {
                Some((fb, sgen)) => (
                    fb.clipped(),
                    fb.recentering(),
                    fb.hidden_show(),
                    fb.hidden_shape(),
                    fb.has_shape().then_some(fb.handle),
                    sgen,
                    fb.clip_norm(),
                ),
                None => {
                    let Some(inst) = instances.get(f) else {
                        return;
                    };
                    (
                        inst.cursor_locked,
                        false,
                        inst.cursor_hidden,
                        inst.cursor_shape == Some(0),
                        inst.cursor_shape,
                        0,
                        None,
                    )
                }
            };
        // Never confine the OS pointer to a game pane on another monitor while ShellUi
        // or Layout Studio is open, so the cursor remains free to reach the overlay.
        let lock = active
            && !shell_on
            && !studio_on
            && !*self.kbm_off
            && !multi_mouse
            && (clipped || recentering);
        let shape = if active && !*self.kbm_off && !multi_mouse {
            shape
        } else {
            None
        };
        let game_hide = active
            && (multi_mouse || (!*self.kbm_off && (hidden_show || hidden_shape || recentering)));
        let idle_hide = active && (*self.kbm_off || focused_has_pad);
        let pointer_changed = c.update_pointer(crate::compositor::PointerUpdate {
            focus: f,
            confine: lock.then_some(f),
            clip_norm,
            overlay_owns_mask,
            game_hide,
            idle_hide,
            shape: shape.unwrap_or(0),
            shape_gen,
            cursor_bmp,
        });
        c.set_shell_cursor_on(
            shell_mon,
            (hw_shell_cursor && shell_ptr_visible).then(|| shell.ui.cursor_icon()),
        );
        if pointer_changed && let Some(inst) = instances.get(f) {
            let text = if lock {
                if game_hide {
                    "session: the game locked its cursor: the mouse stays in its pane, the pointer hidden, while the session is in front".to_string()
                } else {
                    "session: the game confined its cursor: the mouse stays in its pane while the session is in front".to_string()
                }
            } else {
                "session: the mouse is free of the pane again (the cursor unlocked, the overlay opened, or the session left the front)".to_string()
            };
            inst.send(&HostMsg::Note { text });
        }
        if let Some((hidden, still)) = c.take_pointer_change()
            && let Some(inst) = instances.get(f)
        {
            let text = if hidden {
                format!(
                    "session: the pointer hides: the mouse sat still while {} ({still} mouse moves that didn't move it left out)",
                    if *self.kbm_off {
                        "keyboard and mouse are off"
                    } else {
                        "controllers play"
                    }
                )
            } else {
                format!(
                    "session: the pointer shows: the mouse moved ({still} mouse moves that didn't move it left out)"
                )
            };
            inst.send(&HostMsg::Note { text });
        }
    }
}
