use peerparty_input::pad;
use peerparty_shell_ui as shell_ui;

use crate::{
    CompositorWindow, InputAssignment, InputController, InputHub, InstanceConn, PadFrame, Prefs,
    ShellState, StudioPad,
};

/// Controller button glyph style for Layout Studio (honors the user's glyph setting).
fn studio_glyph_style(prefs: &Prefs, input: &mut InputHub) -> pad::Style {
    shell_ui::resolve_glyph_style(&prefs.glyphs, input.pads().style)
}

/// Snapshot of combined controller buttons, triggers, right stick and style for Layout Studio.
pub(crate) fn studio_pad(prefs: &Prefs, pads: &PadFrame, input: &mut InputHub) -> StudioPad {
    let (lt, rt, rx, ry, connected) = input.pads().studio_analog();
    let style = studio_glyph_style(prefs, input);
    StudioPad {
        buttons: pads.all,
        lt,
        rt,
        rx,
        ry,
        style,
        connected,
    }
}

/// Monitor-scoped snapshot of controller buttons, triggers, right stick and style for
/// `ShellUi` on `target_mon`, isolating gamepads on other monitors while preserving
/// navigation if the invoking pane (or all panes) moved off `target_mon`.
pub(crate) fn shell_pad(
    target_mon: usize,
    focus: usize,
    instances: &[InstanceConn],
    compositor: Option<&CompositorWindow>,
    shell: &ShellState,
    prefs: &Prefs,
    input: &mut InputController,
) -> StudioPad {
    struct SeatBuf {
        buf: [usize; 8],
        len: usize,
        overflow: Vec<usize>,
        has_seated: bool,
    }
    impl SeatBuf {
        fn push<T>(&mut self, seat: usize, seat_info: &[Option<T>]) {
            self.has_seated |= seat_info.get(seat).is_some_and(Option::is_some);
            if self.overflow.is_empty() {
                if let Some(slot) = self.buf.get_mut(self.len) {
                    *slot = seat;
                    self.len += 1;
                    return;
                }
                self.overflow
                    .extend_from_slice(self.buf.get(..self.len).unwrap_or(&[]));
            }
            self.overflow.push(seat);
        }
        fn as_slice(&self) -> &[usize] {
            if self.overflow.is_empty() {
                self.buf.get(..self.len).unwrap_or(&[])
            } else {
                &self.overflow
            }
        }
        fn contains(&self, target: usize) -> bool {
            self.as_slice().contains(&target)
        }
    }
    let routing = &input.routing;
    let pads = &input.pads;
    let seat_info = input.hub.pads().seat_info();
    let mut seats = SeatBuf {
        buf: [0usize; 8],
        len: 0,
        overflow: Vec::new(),
        has_seated: false,
    };
    routing.for_each_seat_on_monitor(target_mon, instances, compositor, |seat| {
        seats.push(seat, &seat_info);
    });
    let mut buttons = 0u32;
    for (i, inst) in instances.iter().enumerate() {
        if inst.is_gone() {
            continue;
        }
        let on_mon = compositor.is_none_or(|c| c.pane_monitor(i) == target_mon);
        if on_mon {
            buttons |= routing.pane_pad(i, focus, instances, compositor, pads);
        }
    }
    // Keep `shell_invoker` wired into `ShellUi` even if the player just moved their
    // own pane onto another monitor in Layout Studio.
    if shell.ui.is_visible()
        && shell.monitor == Some(target_mon)
        && let Some(inv) = shell.invoker
        && let Some(inv_inst) = instances.get(inv).filter(|c| !c.is_gone())
    {
        buttons |= routing.pane_pad(inv, focus, instances, compositor, pads);
        if let Some(ports) = routing.seat_map.get(inv) {
            for &seat in ports {
                if !seats.contains(seat) {
                    seats.push(seat, &seat_info);
                }
            }
        } else if let InputAssignment::Controller { index } = inv_inst.spec.input_assignment
            && let Ok(k) = usize::try_from(index)
            && !seats.contains(k)
        {
            seats.push(k, &seat_info);
        }
    }
    let has_seated = seats.has_seated;
    let invoker_unseated = shell.invoker.is_none_or(|inv| {
        routing.seat_map.get(inv).is_none_or(|ports| {
            !ports
                .iter()
                .any(|&flat| seat_info.get(flat).is_some_and(Option::is_some))
        })
    });
    if !has_seated || invoker_unseated {
        buttons |= pads.spare;
    }
    // Last-resort anti-softlock: if `ShellUi` is open on an emptied monitor with no
    // seated invoker or spare controller left, allow any connected controller to drive it.
    let fallback_all =
        shell.uses_all_pads_fallback(target_mon, instances, routing, compositor, pads);
    let (lt, rt, rx, ry, connected) = if fallback_all {
        buttons |= pads.all;
        input.hub.pads().studio_analog()
    } else {
        let (lt_val, rt_val, rx, ry) = input.hub.pads().studio_analog_for(seats.as_slice());
        let connected = has_seated || pads.spare != 0 || input.hub.pads().has_any_physical_pad();
        (lt_val > 0.5, rt_val > 0.5, rx, ry, connected)
    };
    let style = studio_glyph_style(prefs, &mut input.hub);
    StudioPad {
        buttons,
        lt,
        rt,
        rx,
        ry,
        style,
        connected,
    }
}
