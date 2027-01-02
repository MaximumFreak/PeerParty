use crate::compositor::types::CompositorWindow;
use crate::compositor::win;
use crate::instance::InstanceConn;

struct WinForwardCtx<'a> {
    mons: &'a [usize],
    forward_kb: bool,
    forward_mouse: bool,
    can_click_focus: &'a [bool],
    instances: &'a [InstanceConn],
}

impl CompositorWindow {
    pub(super) fn forward_input_windows(
        &mut self,
        focus: usize,
        forward_kb: bool,
        forward_mouse: bool,
        can_click_focus: &[bool],
        instances: &[InstanceConn],
    ) -> Option<usize> {
        if !forward_kb || !forward_mouse {
            for w in self.outputs.iter_mut().flatten() {
                w.raw_mut()
                    .release_pressed_matching(!forward_kb, !forward_mouse);
            }
        }
        thread_local! {
            static WIN_EVENTS: std::cell::RefCell<Vec<win::ForwardedInput>> =
                const { std::cell::RefCell::new(Vec::new()) };
        }
        WIN_EVENTS.with(|cell| {
            let mut events = cell.borrow_mut();
            win::drain_input_into(&mut events);
            if events.is_empty() {
                return None;
            }
            let mut mons_buf = [0usize; 8];
            let mons_vec: Vec<usize>;
            let mons: &[usize] = if self.panes.len() <= mons_buf.len() {
                let n = self.panes.len();
                for (i, slot) in mons_buf.iter_mut().take(n).enumerate() {
                    *slot = self.pane_monitor(i);
                }
                mons_buf.get(..n).unwrap_or(&[])
            } else {
                mons_vec = (0..self.panes.len())
                    .map(|i| self.pane_monitor(i))
                    .collect();
                &mons_vec
            };
            let ctx = WinForwardCtx {
                mons,
                forward_kb,
                forward_mouse,
                can_click_focus,
                instances,
            };
            let mut cur_focus = focus;
            let mut switched = None;
            for ev in events.drain(..) {
                if let win::ForwardedInput::ReleaseAll = ev {
                    for w in self.outputs.iter_mut().flatten() {
                        w.raw_mut().release_all_pressed(cur_focus);
                    }
                    continue;
                }
                self.forward_windows_event(ev, &ctx, &mut cur_focus, &mut switched);
            }
            switched
        })
    }

    fn forward_windows_event(
        &mut self,
        ev: win::ForwardedInput,
        ctx: &WinForwardCtx<'_>,
        cur_focus: &mut usize,
        switched: &mut Option<usize>,
    ) {
        let hit_mon = match ev {
            win::ForwardedInput::Mouse { monitor, .. } => Some(monitor),
            _ => None,
        };
        if let win::ForwardedInput::Mouse {
            monitor,
            cx,
            cy,
            is_button_down: true,
            ..
        } = ev
            && let Some(hit) = self.try_click_focus(
                monitor,
                (cx, cy),
                *cur_focus,
                ctx.forward_mouse,
                ctx.can_click_focus,
                ctx.instances,
            )
        {
            *cur_focus = hit;
            *switched = Some(hit);
            if let Some(w) = self.outputs.get(monitor).and_then(Option::as_ref)
                && let Some(h) = w.source_hwnd(hit)
            {
                win::notify_active(h as u64);
            }
        }
        if let Some(held) = win::released(&ev)
            && self.handle_windows_release(ev, held, *cur_focus, hit_mon, ctx)
        {
            return;
        }
        let target_mon = ctx.mons.get(*cur_focus).copied().unwrap_or(0);
        if let Some(hm) = hit_mon
            && hm != target_mon
        {
            return;
        }
        let allow = match ev {
            win::ForwardedInput::Key {
                only_if_held: true, ..
            } => false,
            win::ForwardedInput::Key { .. } => ctx.forward_kb,
            win::ForwardedInput::Mouse { .. } => ctx.forward_mouse,
            win::ForwardedInput::ReleaseAll => false,
        };
        if allow && let Some(w) = self.outputs.get_mut(target_mon).and_then(Option::as_mut) {
            w.raw_mut().forward_event(ev, *cur_focus, ctx.instances);
        }
    }

    fn handle_windows_release(
        &mut self,
        ev: win::ForwardedInput,
        held: win::Held,
        cur_focus: usize,
        hit_mon: Option<usize>,
        ctx: &WinForwardCtx<'_>,
    ) -> bool {
        for (m, w) in self.outputs.iter_mut().enumerate() {
            let Some(w) = w.as_mut() else { continue };
            if w.raw().has_pressed(held) {
                let is_focus_out = ctx.mons.get(cur_focus).copied().unwrap_or(0) == m
                    && hit_mon.is_none_or(|hm| hm == m);
                w.raw_mut().handle_release(win::ReleaseArgs {
                    ev,
                    held,
                    focus: cur_focus,
                    is_focus_out,
                    forward_kb: ctx.forward_kb,
                    forward_mouse: ctx.forward_mouse,
                    instances: ctx.instances,
                });
                return true;
            }
        }
        false
    }
}
