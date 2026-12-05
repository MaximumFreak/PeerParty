use std::time::{Duration, Instant};

use eframe::egui;
use peerparty_protocol::ipc::HostMsg;

use super::*;

impl SessionHost {
    /// Opening hotkeys and buttons while the game is in front, for each overlay that's
    /// closed: the keyboard's hotkeys open the focused copy's, a controller's Home or
    /// chord the overlay of the copy it plays.
    pub(super) fn check_open(&mut self) {
        self.nav.diag_keys = [true; 4];
        self.nav.diag_home = true;
        let shift = down(VK_SHIFT);
        let keys = self.hotkeys();
        // (copy, what opened it, Home / Guide did)
        let mut opens: Vec<(usize, String, bool)> = Vec::new();
        // Taken from the game by the keyboard hook (which keeps it from the key state
        // read below), or seen by polling where there's no hook.
        let hit = input::take_hotkey();
        for (k, (on, vk)) in keys.iter().enumerate() {
            let d = down(*vk as i32);
            if *on && ((shift && d && !self.nav.keys_down[k]) || hit == Some(*vk)) {
                opens.push((self.focus, HOTKEY_NAMES[k].to_string(), false));
            }
            self.nav.keys_down[k] = d;
        }
        if let Some(inst_idx) = self.input.take_overlay_hotkey_instance()
            && inst_idx < self.panes.len()
            && !opens.iter().any(|(i, _, _)| *i == inst_idx)
        {
            opens.push((inst_idx, "Shift+Tab".to_string(), false));
        }
        let styles = self.pane_styles();
        for (p, style) in self.panes.iter_mut().zip(styles) {
            p.overlay.style = style;
        }
        self.log_pads();
        if self.guide_opens() {
            let split = self.compositor.is_some() && self.instances.len() > 1;
            let homes: Vec<(Option<usize>, String, bool)> = self
                .pads
                .homes
                .iter()
                .map(|(k, name)| {
                    let seated = k.and_then(|k| self.instance_for_flat_seat(k).map(|(inst, _)| inst).or_else(|| self.instance_for_pad(k))).is_some();
                    (*k, name.clone(), split && seated)
                })
                .collect();
            let (homes, twins) = real_homes(homes, &mut self.nav.given_home_at, Instant::now());
            for name in twins {
                self.cur().send(&HostMsg::Note {
                    text: format!("overlay: Home / Guide on {name} came with another player's: the same controller seen twice, so it opens only theirs"),
                });
            }
            for (k, name) in homes {
                opens.push((self.pane_for_pad(k), format!("Home / Guide on {name}"), true));
            }
        }
        let chord = self.prefs.hotkeys.chord;
        let chord_on = self.chord_opens();
        for i in 0..self.panes.len() {
            if self.instances[i].gone || self.panes[i].visible {
                continue;
            }
            let held = chord_on && self.pane_pad(i) & chord == chord;
            let nav = &mut self.panes[i].nav;
            match (held, nav.chord_since) {
                (true, None) => nav.chord_since = Some(Instant::now()),
                (true, Some(t)) if !nav.chord_fired && t.elapsed() >= CHORD_HOLD => {
                    nav.chord_fired = true;
                    opens.push((i, format!("{} held", pad::names(chord)), false));
                }
                (false, _) => {
                    nav.chord_since = None;
                    nav.chord_fired = false;
                }
                _ => {}
            }
        }
        for (i, why, home) in opens {
            // In split-screen sessions, summoning the overlay opens the Unified Zoom-Out
            // Top-Tab Shell directly on the `Players` tab.
            if self.compositor.as_ref().is_some_and(|c| c.hwnd() != 0) {
                if !self.shell_ui.is_visible() {
                    self.open_shell(shell_ui::ShellTab::Players, &why, !home, home);
                }
                break;
            }
            // Already open (Home only opens it), or opened by another way this tick.
            if self.panes[i].visible {
                continue;
            }
            if home && !self.prefs.guide_tip_shown {
                self.panes[i].overlay.tip = Some(crate::t!("toast.gamebar_tip").into());
                self.prefs.guide_tip_shown = true;
                self.save_prefs();
            }
            let page = self.landing(i);
            self.show(i, page, false, &why);
        }
    }

    /// Game Bar's overlay opened or closed over the game. While it's open the keyboard,
    /// mouse and controller go to it; the overlays and Unified Shell stay open underneath
    /// (also when the same Guide press opened both) and take them back once Game Bar closes.
    pub(super) fn gamebar_changed(&mut self, open: bool) {
        let text = if open { "overlay: Game Bar opened over the game; input goes to it" } else { "overlay: Game Bar closed" };
        crate::launch::shell_note(&format!("{text} (shell_visible={})", self.shell_ui.is_visible()));
        self.cur().send(&HostMsg::Note { text: text.into() });
        if open && self.shell_ui.is_visible() && self.shell_opened_by_guide_at.is_some_and(|t| t.elapsed() < Duration::from_secs(3)) {
            self.shell_ui.show_gamebar_tip();
        }
        if !self.any_open() && !self.shell_active() {
            return;
        }
        self.update_capture();
        if !open {
            if self.shell_ui.is_visible() {
                let pad_btns = self.studio_pad().buttons;
                self.shell_ui.sync_pad_held(pad_btns);
            }
            for i in 0..self.panes.len() {
                if self.panes[i].visible {
                    let pad = self.pane_pad(i);
                    let p = &mut self.panes[i];
                    p.nav.pad_prev = pad;
                    p.render.dirty = true;
                }
            }
        }
    }

    /// Where copy `i`'s overlay opens by itself (`Overlay::landing`), with its session's
    /// players known first.
    pub(super) fn landing(&mut self, i: usize) -> Page {
        let seats = self.seats(i);
        self.panes[i].overlay.seats = seats;
        self.panes[i].overlay.landing()
    }

    /// Settings changed in the launcher window while the game runs (ui.json, looked at
    /// about once a second): the overlay showing, its size and button pictures, what
    /// opens it, notifications and accepting invites apply at once. Only what changed in
    /// the file is taken, so a `--set` or environment answer for this run stays until
    /// that very setting is changed.
    pub(super) fn reload_prefs(&mut self) {
        if self.file_checked.elapsed() < Duration::from_secs(1) {
            return;
        }
        self.file_checked = Instant::now();
        let m = crate::ui::store::Settings::modified();
        if m.is_none() || m == self.file_seen {
            return;
        }
        let loaded = crate::ui::store::Settings::load();
        if loaded.unread {
            return;
        }
        self.file_seen = m;
        let now = loaded.prefs.effective_for(&loaded.options(&self.key));
        let was = std::mem::replace(&mut self.file_prefs, now.clone());
        let mut p = self.prefs.clone();
        let mut what = Vec::new();
        macro_rules! take {
            ($($f:ident),*) => {$(
                if now.$f != was.$f && p.$f != now.$f {
                    p.$f = now.$f.clone();
                    what.push(stringify!($f));
                }
            )*};
        }
        take!(overlay, overlay_scale, glyphs, hotkeys, toasts, auto_accept);
        if what.is_empty() {
            return;
        }
        self.cur().send(&HostMsg::Note { text: format!("overlay: settings changed in the PeerParty window, applied now: {}", what.join(", ")) });
        let accept = p.auto_accept != self.prefs.auto_accept;
        self.prefs = p;
        if accept {
            for k in 0..self.instances.len() {
                self.send_settings(k);
            }
        }
        // The footers name the hotkeys; the size and pictures show at once.
        self.shell_ui.sync_prefs(&self.prefs);
        self.refresh_hints();
        self.redraw_all();
    }

    /// Opens copy `i`'s overlay on `page`. `why` goes into the game's log: what opened it.
    pub(super) fn show(&mut self, i: usize, page: Page, invite_mode: bool, why: &str) {
        if !self.in_front() || self.instances[i].gone {
            return;
        }
        self.panes[i].overlay.open(page, invite_mode);
        if self.panes[i].visible {
            self.panes[i].render.dirty = true;
            return;
        }
        let Some(r) = self.pane_rect(i) else {
            let pid = self.instances[i].pid;
            self.instances[i].send(&HostMsg::Note { text: format!("overlay: {why} can't open it: no window of the game's (process {pid}) to draw over") });
            return;
        };
        let pad = self.pane_pad(i);
        // The scale the first frame will have (`frame_open`), not the last one's: the
        // pointer starts in the middle of the panel.
        let (w, h) = self.canvas_size(i, &r);
        let ppp = scale_for(h as f32, self.prefs.overlay_scale);
        let p = &mut self.panes[i];
        p.visible = true;
        p.render.dirty = true;
        p.render.render.invalidate();
        p.nav.cursor = egui::Pos2::new(w as f32 / 2.0 / ppp, h as f32 / 2.0 / ppp);
        p.nav.pointer = false;
        p.nav.click_shown = None;
        // Buttons held while opening don't act on the first frame.
        p.nav.pad_prev = pad;
        p.nav.repeat.reset();
        // Opening ends a hold from the last close (in the hook too). Buttons down now
        // (the game's invite button, pressed to ask for it) are waited for instead: the
        // game's HID controllers are held at a report with them up.
        let held = pad & PAD_BUTTONS != 0;
        p.nav.pads_held = held.then(Instant::now);
        p.nav.game_asked = None;
        p.render.hide_toast_window();
        #[cfg(windows)]
        if let Some(c) = self.compositor.as_mut() {
            c.set_pane_toast(i, None);
        }
        if i == self.focus {
            self.nav.shift = down(VK_SHIFT);
            self.nav.esc_down = down(VK_ESCAPE);
            self.nav.close_keys_down = [down(VK_TAB as i32), down(VK_F3 as i32), down(VK_F1 as i32), down(VK_F2 as i32)];
        }
        self.update_capture();
        self.instances[i].send(&HostMsg::Overlay { visible: true, why: Some(why.to_string()), pads_held: held });
    }

    /// Closes copy `i`'s overlay.
    pub(super) fn hide(&mut self, i: usize) {
        if !self.panes[i].visible {
            return;
        }
        let pad = self.pane_pad(i);
        let p = &mut self.panes[i];
        p.visible = false;
        // Buttons still held when it closed don't reach the game as a fresh press
        // (`PAD_BUTTONS`).
        p.nav.pad_prev = pad;
        let held = pad & PAD_BUTTONS != 0;
        p.nav.pads_held = held.then(Instant::now);
        p.render.hide_window();
        p.overlay.tip = None;
        // Keys still held when it closed don't reopen it.
        self.nav.keys_down = [true; 4];
        let _ = input::take_hotkey();
        self.update_capture();
        let inst = &mut self.instances[i];
        inst.unseen.reset();
        inst.send(&HostMsg::Overlay { visible: false, why: None, pads_held: held });
        if let Some(f) = inst.frame.as_mut() {
            f.hide();
        }
    }

    pub(super) fn save_prefs(&mut self) {
        self.saver.save(&self.key, &self.prefs);
        self.shell_ui.sync_prefs(&self.prefs);
    }

    /// The overlay's settings the hook in copy `i` acts on.
    pub(super) fn send_settings(&self, i: usize) {
        let inst = &self.instances[i];
        inst.send(&HostMsg::Set { key: "auto_accept".into(), value: if self.prefs.auto_accept { "auto" } else { "ask" }.into() });
    }

    /// Navigation for copy `i`'s open overlay: from the keyboard (through the hooks) and
    /// mouse while it's the focused copy's, and from its player's controller, with
    /// repeat for held directions. Also closes on a hotkey.
    pub(super) fn gather(&mut self, i: usize) -> (Nav, Vec<egui::Event>, bool) {
        let mut nav = Nav::default();
        let mut events = Vec::new();
        let mut moved = false;
        let screen = self.panes[i].render.screen_points();
        let ppp = self.panes[i].render.ppp;
        let hotkeys = self.hotkeys();
        // The PC's keyboard and mouse are the focused copy's (another copy's input was
        // never taken: `update_capture`).
        let taken = if i == self.focus { input::take() } else { Vec::new() };
        let shift = &mut self.nav.shift;
        let n = &mut self.panes[i].nav;
        let mut hook_esc = false;
        let mut hook_close = [false; 4];
        for ev in taken {
            match ev {
                input::Input::Key { vk, down: is_down } => {
                    if vk == 0x10 || vk == 0xA0 || vk == 0xA1 {
                        *shift = is_down;
                        continue;
                    }
                    if !is_down {
                        continue;
                    }
                    let shift_now = *shift || down(VK_SHIFT);
                    if shift_now && !down(VK_MENU) {
                        if let Some(k) = hotkeys.iter().position(|(on, k)| *on && *k == vk) {
                            nav.close = true;
                            hook_close[k] = true;
                            continue;
                        }
                    }
                    match vk {
                        0x26 => nav.up = true,
                        0x28 => nav.down = true,
                        0x25 => nav.left = true,
                        0x27 => nav.right = true,
                        0x0D | 0x20 => nav.select = true,
                        0x2E | 0x58 => nav.second = true,
                        0x59 => nav.third = true,
                        0x1B => {
                            nav.back = true;
                            hook_esc = true;
                        }
                        0x08 => nav.back = true,
                        0x51 | 0x21 => nav.prev_tab = true,
                        0x45 | 0x22 => nav.next_tab = true,
                        0x09 if shift_now => nav.prev_tab = true,
                        0x09 => nav.next_tab = true,
                        _ => {}
                    }
                }
                input::Input::Move { dx, dy } => {
                    n.cursor.x = (n.cursor.x + dx as f32 / ppp).clamp(0.0, screen.x - 1.0);
                    n.cursor.y = (n.cursor.y + dy as f32 / ppp).clamp(0.0, screen.y - 1.0);
                    moved = true;
                    // A click after a move acts: the pointer shows from the move on.
                    n.pointer = true;
                }
                input::Input::Button { left, down } => {
                    // A click while the pointer is hidden only shows it: the player
                    // hasn't seen where it is, so it doesn't act there.
                    if !n.pointer && down {
                        n.pointer = true;
                        n.click_shown = Some(left);
                        events.push(egui::Event::PointerMoved(n.cursor));
                        continue;
                    }
                    if !down && n.click_shown == Some(left) {
                        n.click_shown = None;
                        continue;
                    }
                    if !n.pointer {
                        n.pointer = true;
                        events.push(egui::Event::PointerMoved(n.cursor));
                    }
                    events.push(egui::Event::PointerButton {
                        pos: n.cursor,
                        button: if left { egui::PointerButton::Primary } else { egui::PointerButton::Secondary },
                        pressed: down,
                        modifiers: egui::Modifiers::NONE,
                    });
                }
                input::Input::Wheel(d) => events.push(egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Line,
                    delta: egui::vec2(0.0, d),
                    phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Unknown,
                    modifiers: egui::Modifiers::NONE,
                }),
                input::Input::Pos { .. } => {}
            }
        }
        if moved {
            n.pointer = true;
            events.insert(0, egui::Event::PointerMoved(n.cursor));
        }
        if i == self.focus {
            let keys_now = [down(VK_TAB as i32), down(VK_F3 as i32), down(VK_F1 as i32), down(VK_F2 as i32)];
            let (poll_back, poll_close) = poll_dismiss_keys(
                hotkeys,
                down(VK_SHIFT),
                down(VK_MENU),
                down(VK_ESCAPE),
                keys_now,
                &mut self.nav.esc_down,
                &mut self.nav.close_keys_down,
            );
            nav.back |= poll_back;
            nav.close |= poll_close;
            if hook_esc {
                self.nav.esc_down = true;
            }
            for k in 0..4 {
                if hook_close[k] {
                    self.nav.close_keys_down[k] = true;
                }
            }
        }
        let pad = self.pane_pad(i);
        if let Some(&style) = self.pane_styles().get(i) {
            self.panes[i].overlay.style = style;
        }
        let n = &mut self.panes[i].nav;
        let pressed = pad & !n.pad_prev;
        n.pad_prev = pad;
        // Held directions repeat after 400 ms, every 110 ms.
        let dirs = pad & (pad::UP | pad::DOWN | pad::LEFT | pad::RIGHT);
        let fire = pressed | n.repeat.step(dirs, Instant::now());
        nav.up |= fire & pad::UP != 0;
        nav.down |= fire & pad::DOWN != 0;
        nav.left |= fire & pad::LEFT != 0;
        nav.right |= fire & pad::RIGHT != 0;
        nav.select |= pressed & pad::SOUTH != 0;
        nav.second |= pressed & pad::WEST != 0;
        nav.third |= pressed & pad::NORTH != 0;
        nav.back |= pressed & pad::EAST != 0;
        nav.prev_tab |= pressed & pad::LB != 0;
        nav.next_tab |= pressed & pad::RB != 0;
        // Home only opens the overlay (B goes back and closes, Start closes).
        nav.close |= pressed & pad::START != 0;
        // Controller or keyboard navigation hides the pointer (and its hover) until the
        // mouse moves again.
        if n.pointer && !moved && nav.any() {
            n.pointer = false;
            events.push(egui::Event::PointerGone);
        }
        (nav, events, moved)
    }

    /// Copy `i`'s open overlay: its input, and a frame when something changed.
    pub(super) fn frame_open(&mut self, i: usize) {
        self.panes[i].render.fonts();
        let Some(r) = self.pane_rect(i) else { return };
        let pending = i == self.focus && input::pending();
        if pending && self.panes[i].render.last_frame.elapsed() < FRAME_GAP {
            // Soon: the loop wakes again when the gap is over.
            return;
        }
        let (w, h) = self.canvas_size(i, &r);
        let scale = scale_for(h as f32, self.prefs.overlay_scale);
        {
            let canvas = &self.panes[i].render.render.canvas;
            let pane = (usize::try_from(r.right - r.left).unwrap_or(0), usize::try_from(r.bottom - r.top).unwrap_or(0));
            if (canvas.w, canvas.h) != (w, h) && (w, h) != pane {
                self.instances[i].send(&HostMsg::Note { text: format!("overlay: drawn inside the game's {w}x{h} frames (its pane on screen is {}x{})", pane.0, pane.1) });
            }
            let p = &mut self.panes[i];
            p.render.fit(w, h, scale);
            if p.overlay.notice.as_ref().is_some_and(|(_, until)| *until <= Instant::now()) {
                p.overlay.notice = None;
                p.render.dirty = true;
            }
        }
        let seats = self.seats(i);
        if self.panes[i].overlay.seats != seats {
            self.panes[i].overlay.seats = seats;
            self.panes[i].render.dirty = true;
        }
        let (nav, events, moved) = self.gather(i);
        let mut cmds = Vec::new();
        let mut prefs = self.prefs.clone();
        let started = self.started;
        let p = &mut self.panes[i];
        if nav.any() || !events.is_empty() {
            p.render.dirty = true;
        }
        let want_pointer = p.nav.pointer && !matches!(p.render.cursor_icon, egui::CursorIcon::None);
        let pointer_changed = moved || want_pointer != p.render.render.pointer_shown();
        if !p.render.dirty && !pointer_changed {
            return;
        }
        p.render.last_frame = Instant::now();
        let mut rects: Vec<[i32; 4]> = Vec::new();
        // The pointer comes off first: what's under it is the frame without it.
        p.render.render.pointer_off(&mut rects);
        let PaneOverlay { overlay, render: draw, nav: pnav, .. } = p;
        if draw.dirty {
            draw.dirty = false;
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, draw.screen_points())),
                time: Some(started.elapsed().as_secs_f64()),
                events,
                ..Default::default()
            };
            draw.ctx.set_pixels_per_point(draw.ppp);
            overlay.paints_background = false;
            let out = draw.ctx.run_ui(input, |ui| overlay.frame(ui, nav, &mut prefs, &mut cmds));
            draw.cursor_icon = out.platform_output.cursor_icon;
            if out.viewport_output.values().any(|v| v.repaint_delay < Duration::from_millis(100)) {
                draw.dirty = true;
            }
            draw.render.draw(&draw.ctx, out, |screen| ui::background(ui::panel_rect(screen)), &mut rects);
        }
        if pnav.pointer {
            draw.render.pointer_on(&draw.ctx, pnav.cursor, draw.ppp, draw.cursor_icon, &mut rects);
        }
        if !rects.is_empty() {
            let ingame = self.use_ingame_for(i);
            let p = &mut self.panes[i];
            p.render.present(&mut self.instances[i], &p.overlay, ingame, r.left, r.top, &rects);
        }
        let prefs_changed = prefs != self.prefs;
        self.prefs = prefs;
        if prefs_changed {
            self.save_prefs();
            for k in 0..self.instances.len() {
                self.send_settings(k);
            }
            // The footers name the hotkeys.
            self.refresh_hints();
            self.redraw_all();
        }
        for c in cmds {
            match c {
                // Internet play is the session's, not one player's: every copy switches.
                Cmd::Hook(m @ HostMsg::Set { .. }) if matches!(&m, HostMsg::Set { key, .. } if key == "internet") => {
                    for inst in self.instances.iter().filter(|c| !c.gone) {
                        inst.send(&m);
                    }
                }
                Cmd::Hook(m) => self.instances[i].send(&m),
                Cmd::Close => self.hide(i),
                Cmd::Prefs => {}
                Cmd::FixFirewall(_) if self.firewall.fixing() => {}
                Cmd::FixFirewall(public) => {
                    if desktop::exclusive_fullscreen() {
                        // Windows' permission prompt would hide behind the game.
                        let p = &mut self.panes[i];
                        p.overlay.notice = Some((crate::t!("toast.fullscreen_fix").into(), Instant::now() + Duration::from_secs(10)));
                        p.render.dirty = true;
                    } else {
                        self.hide(i);
                        self.firewall.fix(public);
                    }
                }
                Cmd::SwapSeat(k) => self.swap_seat(k, i),
                Cmd::FreeSeat(k) => self.free_seat(k, i),
                Cmd::AddPadSlot(k) => {
                    if let Some(mut prof) = self.profiles.get(k).cloned()
                        && prof.pads.len() < peerparty_protocol::input_shm::MAX_PADS_PER_INSTANCE
                    {
                        prof.pads.push(PadPortBinding::AnyPad);
                        self.apply_live_profile(k, prof);
                    }
                }
                Cmd::KeyboardStep(d) => self.keyboard_step(d),
                Cmd::OpenLayoutStudio => self.open_layout_studio(),
            }
        }
    }

    /// Checks Windows Firewall for the game now and then (only while PeerParty's engine
    /// runs in it), and picks up a fix's result.
    pub(super) fn firewall_tick(&mut self) {
        let f = self.focus;
        match self.firewall.tick(self.panes[f].overlay.state.lan_unreachable.is_some()) {
            Some(FirewallEvent::Fixed { message, ok }) => {
                if self.shell_ui.is_visible() {
                    let col = if ok { crate::ui::theme::GOOD } else { crate::ui::theme::WARN };
                    self.shell_ui.show_toast(message.clone(), col);
                }
                let p = &mut self.panes[f];
                if p.visible {
                    p.overlay.notice = Some((message, Instant::now() + Duration::from_secs(10)));
                } else {
                    p.overlay.toast(if ok { crate::t!("toast.firewall_fixed") } else { crate::t!("toast.firewall") }, message);
                }
                p.render.dirty = true;
            }
            Some(FirewallEvent::Checked { verdict, newly_blocked }) => {
                let fw = firewall_row(&verdict);
                if newly_blocked && !self.panes[f].visible {
                    let hint = self.open_hint();
                    let title = fw.as_ref().map(|f| f.title.clone()).unwrap_or_default();
                    self.panes[f].overlay.toast(title, crate::t!("toast.firewall_blocks", keys = hint));
                }
                for p in &mut self.panes {
                    if p.overlay.firewall != fw {
                        p.overlay.firewall = fw.clone();
                        p.render.dirty = true;
                    }
                }
            }
            None => {}
        }
    }

    /// Whether to draw inside copy `i`'s frames (`draws_inside`).
    pub(super) fn use_ingame_for(&self, i: usize) -> bool {
        let c = &self.instances[i];
        draws_inside(desktop::DRAWS_OVER_GAMES, c.prefer_ingame, &self.prefs.draw, c.ingame, desktop::exclusive_fullscreen)
    }

    /// Whether to draw inside the focused copy's frames (`draws_inside`).
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn use_ingame(&self) -> bool {
        self.use_ingame_for(self.focus)
    }

    /// Each copy's corner notifications, inside its own pane, while its overlay is closed.
    pub(super) fn frame_toasts(&mut self) {
        let front = self.in_front();
        let shell_open = self.shell_active();
        let time = self.started.elapsed().as_secs_f64();
        let scale = self.prefs.overlay_scale;
        for i in 0..self.panes.len() {
            if self.panes[i].visible {
                #[cfg(windows)]
                if let Some(c) = self.compositor.as_mut() {
                    c.set_pane_toast(i, None);
                }
                continue;
            }
            if self.instances[i].gone || !self.panes[i].overlay.has_toasts() {
                self.panes[i].render.hide_toast_window();
                #[cfg(windows)]
                if let Some(c) = self.compositor.as_mut() {
                    c.set_pane_toast(i, None);
                }
                self.panes[i].toasts_held = None;
                if let Some(f) = self.instances[i].frame.as_mut() {
                    f.hide();
                }
                continue;
            }
            // In composited split screen, draw toasts inside each pane in Layer 1 so they
            // scale with the pane and stay under the Shell UI / Layout Studio.
            #[cfg(windows)]
            if self.compositor.as_ref().is_some_and(|c| c.has_gpu_toast(i)) {
                self.panes[i].toasts_held = None;
                let Some(r) = self.pane_rect(i) else {
                    self.panes[i].render.hide_toast_window();
                    if let Some(c) = self.compositor.as_mut() {
                        c.set_pane_toast(i, None);
                    }
                    continue;
                };
                let update = {
                    let p = &mut self.panes[i];
                    p.render.toasts_compositor(&mut p.overlay, r, scale, time)
                };
                if let Some(update) = update
                    && let Some(c) = self.compositor.as_mut()
                {
                    c.set_pane_toast(i, update);
                }
                continue;
            }
            // A toast in a window of its own is topmost: while another program or the
            // split-screen shell UI is in front it would sit over it, so it waits (one
            // drawn inside the game goes wherever the game goes), and the time away
            // doesn't count against it (the last three are kept).
            let ingame = self.use_ingame_for(i);
            if !(ingame && self.instances[i].frame.is_some()) && (!front || shell_open) {
                let p = &mut self.panes[i];
                p.render.hide_toast_window();
                let now = Instant::now();
                if let Some(last) = p.toasts_held.replace(now) {
                    p.overlay.delay_toasts(now - last);
                }
                continue;
            }
            self.panes[i].toasts_held = None;
            let Some(r) = self.pane_rect(i) else {
                self.panes[i].render.hide_toast_window();
                continue;
            };
            let frames = self.instances[i].viewport.as_ref().filter(|v| ingame && v.width > 100 && v.height > 100).map(|v| (v.width, v.height));
            let p = &mut self.panes[i];
            p.render.fonts();
            p.render.toasts(&mut self.instances[i], &mut p.overlay, ingame, r, frames, scale, time);
        }
    }
}
