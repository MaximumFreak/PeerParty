use crate::compositor::types::CompositorWindow;
use crate::instance::InstanceConn;
use peerparty_gfx::geometry::map_point_to_source_uv_rotated;

struct UnixMouseButton {
    monitor: usize,
    pos: (i32, i32),
    bit: u32,
    down: bool,
}

struct UnixForwardCtx<'a> {
    mons: &'a [usize],
    forward_kb: bool,
    forward_mouse: bool,
    use_x11_kb: bool,
    use_x11_ms: bool,
    can_click_focus: &'a [bool],
    instances: &'a [InstanceConn],
}

impl CompositorWindow {
    pub(super) fn forward_input_unix(
        &mut self,
        focus: usize,
        forward_kb: bool,
        forward_mouse: bool,
        can_click_focus: &[bool],
        instances: &[InstanceConn],
    ) -> Option<usize> {
        use crate::x11::{self, ForwardedInput};
        use peerparty_input::input_hub::linux_raw;

        if !forward_kb {
            self.release_unix_pressed_keys(instances);
        }
        if !forward_mouse {
            self.release_unix_pressed_buttons(instances);
        }
        let events = x11::drain_input();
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
        let ctx = UnixForwardCtx {
            mons,
            forward_kb,
            forward_mouse,
            use_x11_kb: !linux_raw::evdev_has_keyboard(),
            use_x11_ms: !linux_raw::evdev_has_mouse(),
            can_click_focus,
            instances,
        };
        let mut cur_focus = focus;
        let mut switched = None;
        for ev in events {
            match ev {
                ForwardedInput::ReleaseAll => self.release_all_unix_inputs(ctx.instances),
                ForwardedInput::Key {
                    monitor: _,
                    vk,
                    down,
                } => self.forward_unix_key(vk, down, cur_focus, &ctx),
                ForwardedInput::MouseButton {
                    monitor,
                    cx,
                    cy,
                    bit,
                    down,
                } => self.forward_unix_mouse_button(
                    UnixMouseButton {
                        monitor,
                        pos: (cx, cy),
                        bit,
                        down,
                    },
                    &mut cur_focus,
                    &mut switched,
                    &ctx,
                ),
                ForwardedInput::MouseMove {
                    monitor,
                    cx,
                    cy,
                    dx,
                    dy,
                } => self.forward_unix_mouse_move(
                    monitor,
                    (cx, cy),
                    (dx, dy),
                    cur_focus,
                    switched,
                    &ctx,
                ),
                ForwardedInput::MouseWheel {
                    monitor,
                    cx,
                    cy,
                    delta,
                } => self.forward_unix_mouse_wheel(
                    monitor,
                    (cx, cy),
                    delta,
                    cur_focus,
                    switched,
                    &ctx,
                ),
            }
        }
        switched
    }

    fn release_unix_pressed_buttons(&mut self, instances: &[InstanceConn]) {
        use peerparty_protocol::ipc::{HostMsg, WinInput};

        for (bit, target, gx, gy) in self.platform.unix_pressed_buttons.drain(..) {
            if let Some(inst) = instances.get(target).filter(|i| !i.is_gone()) {
                inst.send(&HostMsg::WinInput(WinInput::MouseButton {
                    x: gx,
                    y: gy,
                    bit,
                    down: false,
                    buttons: 0,
                }));
            }
        }
    }

    fn release_unix_pressed_keys(&mut self, instances: &[InstanceConn]) {
        use peerparty_protocol::ipc::{HostMsg, WinInput};

        for (vk, target) in self.platform.unix_pressed_keys.drain(..) {
            if let Some(inst) = instances.get(target).filter(|i| !i.is_gone()) {
                inst.send(&HostMsg::WinInput(WinInput::Key { vk, down: false }));
            }
        }
    }

    fn release_all_unix_inputs(&mut self, instances: &[InstanceConn]) {
        peerparty_input::input_hub::linux_raw::release_x11_fallback();
        self.release_unix_pressed_buttons(instances);
        self.release_unix_pressed_keys(instances);
    }

    fn forward_unix_key(&mut self, vk: u8, down: bool, cur_focus: usize, ctx: &UnixForwardCtx<'_>) {
        use peerparty_input::input_hub::linux_raw;
        use peerparty_protocol::ipc::{HostMsg, WinInput};

        if linux_raw::should_drop_synthetic_wayland_key(vk, down) {
            return;
        }
        if ctx.use_x11_kb && (ctx.forward_kb || !down) {
            linux_raw::feed_x11_key(vk, down);
        }
        if down {
            if ctx.forward_kb
                && let Some(cur_inst) = ctx.instances.get(cur_focus).filter(|i| !i.is_gone())
            {
                if let Some(pos) = self
                    .platform
                    .unix_pressed_keys
                    .iter()
                    .position(|(k, _)| *k == vk)
                {
                    let (_, old_target) = self.platform.unix_pressed_keys.swap_remove(pos);
                    if old_target != cur_focus
                        && let Some(old_inst) =
                            ctx.instances.get(old_target).filter(|i| !i.is_gone())
                    {
                        old_inst.send(&HostMsg::WinInput(WinInput::Key { vk, down: false }));
                    }
                }
                if self.platform.unix_pressed_keys.len() >= 64 {
                    return;
                }
                self.platform.unix_pressed_keys.push((vk, cur_focus));
                cur_inst.send(&HostMsg::WinInput(WinInput::Key { vk, down: true }));
            }
        } else if let Some(pos) = self
            .platform
            .unix_pressed_keys
            .iter()
            .position(|(k, _)| *k == vk)
        {
            let (_, target) = self.platform.unix_pressed_keys.swap_remove(pos);
            if let Some(inst) = ctx.instances.get(target).filter(|i| !i.is_gone()) {
                inst.send(&HostMsg::WinInput(WinInput::Key { vk, down: false }));
            }
        }
    }

    fn forward_unix_mouse_button(
        &mut self,
        btn: UnixMouseButton,
        cur_focus: &mut usize,
        switched: &mut Option<usize>,
        ctx: &UnixForwardCtx<'_>,
    ) {
        let UnixMouseButton {
            monitor,
            pos: (cx, cy),
            bit,
            down,
        } = btn;
        use peerparty_input::input_hub::linux_raw;
        use peerparty_protocol::input_shm::MOUSE_LEFT;
        use peerparty_protocol::ipc::{HostMsg, WinInput};

        if linux_raw::should_drop_synthetic_wayland_mouse_button(down) {
            return;
        }
        let mut just_switched = false;
        if down
            && bit == MOUSE_LEFT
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
            just_switched = true;
        }
        let target_mon = ctx.mons.get(*cur_focus).copied().unwrap_or(0);
        if !just_switched
            && ctx.use_x11_ms
            && ((ctx.forward_mouse && monitor == target_mon) || !down)
        {
            linux_raw::feed_x11_button(bit, down);
        }
        if down {
            if ctx.forward_mouse
                && let Some(cur_inst) = ctx.instances.get(*cur_focus).filter(|i| !i.is_gone())
                && let Some((gx, gy)) = self.map_unix_pane_client(*cur_focus, monitor, cx, cy, true)
            {
                let prev_buttons = just_switched.then(|| self.unix_buttons_for(*cur_focus));
                self.platform
                    .unix_pressed_buttons
                    .retain(|(b, _, _, _)| *b != bit);
                if self.platform.unix_pressed_buttons.len() < 16 {
                    self.platform
                        .unix_pressed_buttons
                        .push((bit, *cur_focus, gx, gy));
                }
                if let Some(prev_buttons) = prev_buttons {
                    cur_inst.send(&HostMsg::WinInput(WinInput::MouseMove {
                        x: gx,
                        y: gy,
                        buttons: prev_buttons,
                    }));
                }
                let buttons = self.unix_buttons_for(*cur_focus);
                cur_inst.send(&HostMsg::WinInput(WinInput::MouseButton {
                    x: gx,
                    y: gy,
                    bit,
                    down: true,
                    buttons,
                }));
            }
        } else if let Some(pos) = self
            .platform
            .unix_pressed_buttons
            .iter()
            .position(|(b, _, _, _)| *b == bit)
        {
            let (_, target, last_gx, last_gy) = self.platform.unix_pressed_buttons.swap_remove(pos);
            if let Some(inst) = ctx.instances.get(target).filter(|i| !i.is_gone()) {
                let (gx, gy) = self
                    .map_unix_pane_client(target, monitor, cx, cy, false)
                    .unwrap_or((last_gx, last_gy));
                let buttons = self.unix_buttons_for(target);
                inst.send(&HostMsg::WinInput(WinInput::MouseButton {
                    x: gx,
                    y: gy,
                    bit,
                    down: false,
                    buttons,
                }));
            }
        }
    }

    fn forward_unix_mouse_move(
        &self,
        monitor: usize,
        (cx, cy): (i32, i32),
        (dx, dy): (i32, i32),
        cur_focus: usize,
        switched: Option<usize>,
        ctx: &UnixForwardCtx<'_>,
    ) {
        use peerparty_input::input_hub::linux_raw;
        use peerparty_protocol::ipc::{HostMsg, WinInput};

        let target_mon = ctx.mons.get(cur_focus).copied().unwrap_or(0);
        if ctx.use_x11_ms
            && ctx.forward_mouse
            && monitor == target_mon
            && switched.is_none()
            && (dx != 0 || dy != 0)
        {
            linux_raw::feed_x11_motion(dx, dy);
        }
        if ctx.forward_mouse
            && monitor == target_mon
            && switched.is_none()
            && let Some(cur_inst) = ctx.instances.get(cur_focus).filter(|i| !i.is_gone())
            && let Some((gx, gy)) = self.map_unix_pane_client(cur_focus, monitor, cx, cy, false)
        {
            let buttons = self.unix_buttons_for(cur_focus);
            cur_inst.send(&HostMsg::WinInput(WinInput::MouseMove {
                x: gx,
                y: gy,
                buttons,
            }));
        }
    }

    fn forward_unix_mouse_wheel(
        &self,
        monitor: usize,
        (cx, cy): (i32, i32),
        delta: i32,
        cur_focus: usize,
        switched: Option<usize>,
        ctx: &UnixForwardCtx<'_>,
    ) {
        use peerparty_input::input_hub::linux_raw;
        use peerparty_protocol::ipc::{HostMsg, WinInput};

        let target_mon = ctx.mons.get(cur_focus).copied().unwrap_or(0);
        if ctx.use_x11_ms && ctx.forward_mouse && monitor == target_mon && switched.is_none() {
            linux_raw::feed_x11_wheel(delta);
        }
        if ctx.forward_mouse
            && monitor == target_mon
            && switched.is_none()
            && let Some(cur_inst) = ctx.instances.get(cur_focus).filter(|i| !i.is_gone())
            && let Some((gx, gy)) = self.map_unix_pane_client(cur_focus, monitor, cx, cy, true)
        {
            let buttons = self.unix_buttons_for(cur_focus);
            cur_inst.send(&HostMsg::WinInput(WinInput::MouseWheel {
                x: gx,
                y: gy,
                delta,
                buttons,
            }));
        }
    }

    /// Held `MOUSE_*` button bitmask currently pressed on `target` via Unix WinInput forwarding.
    fn unix_buttons_for(&self, target: usize) -> u32 {
        self.platform
            .unix_pressed_buttons
            .iter()
            .filter(|(_, t, _, _)| *t == target)
            .fold(0u32, |acc, (b, _, _, _)| acc | *b)
    }

    /// Maps monitor-client coordinates `(cx, cy)` on `monitor` into pane `pane_idx`'s
    /// game client pixels. When `require_on_frames` is true, clicks outside the pane's
    /// drawn frame rect (e.g. letterbox bars or another pane) return `None`.
    pub(in crate::compositor) fn map_unix_pane_client(
        &self,
        pane_idx: usize,
        monitor: usize,
        cx: i32,
        cy: i32,
        require_on_frames: bool,
    ) -> Option<(i32, i32)> {
        if self.pane_monitor(pane_idx) != monitor {
            return None;
        }
        let (dest, uv, rot) = if let Some(w) = self.outputs.get(monitor).and_then(Option::as_ref) {
            w.raw().pane_dest_uv_rot(pane_idx)?
        } else {
            let d = self.display_pane(pane_idx)?;
            let r = self.slots.get(pane_idx).map_or(0, |s| s.rotation);
            (d, [0.0, 0.0, 1.0, 1.0], r)
        };
        if dest.width == 0 || dest.height == 0 {
            return None;
        }
        if require_on_frames {
            let inside = cx >= dest.x
                && cy >= dest.y
                && cx < dest.x.saturating_add(dest.width as i32)
                && cy < dest.y.saturating_add(dest.height as i32);
            if !inside {
                return None;
            }
        }
        let (src_w, src_h) = self
            .unix_source_size(pane_idx)
            .unwrap_or((dest.width, dest.height));
        map_point_to_source_uv_rotated(cx, cy, dest, uv, src_w, src_h, rot)
    }
}
