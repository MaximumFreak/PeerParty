use std::time::Instant;

use peerparty_protocol::ipc::{HookMsg, HostMsg};

use super::*;

impl SessionHost {
    /// Every copy's messages since the last tick.
    pub(super) fn messages(&mut self) {
        for i in 0..self.instances.len() {
            let msgs: Vec<HookMsg> = self.instances[i]
                .pipe()
                .map(|p| p.rx.try_iter().collect())
                .unwrap_or_default();
            for msg in msgs {
                self.message(i, msg);
            }
        }
    }

    /// A message from copy `i`'s hook.
    pub(super) fn message(&mut self, i: usize, msg: HookMsg) {
        match msg {
            HookMsg::State(state) => {
                self.state(i, &state);
            }
            HookMsg::Note(note) => {
                let p = &mut self.overlay.panes[i];
                p.overlay.notice(&note, p.visible);
                p.render.dirty = true;
            }
            HookMsg::LocalSaves { service, .. } => {
                let p = &mut self.overlay.panes[i];
                p.overlay.note(
                    peerparty_launcher_rt::t!("toast.local_saves", service = service),
                    peerparty_launcher_rt::t!("toast.local_saves_detail").into(),
                    p.visible,
                );
                p.render.dirty = true;
            }
            HookMsg::Close => self.hide(i),
            HookMsg::Open { page, peer } => {
                let asked = format!("{page} {}", peer.as_deref().unwrap_or(""));
                let invite = page == "invite";
                // The game's "Add friend": the players, saying they're friends already.
                let friend_add = page == "friendadd";
                // Anything else (the game's "settings", its overlay's home) opens where
                // the overlay opens by itself; its settings are the launcher window's.
                let landing = self.landing(i);
                let page = match page.as_str() {
                    "friends" | "invite" | "invites" | "friendadd" => Page::Players,
                    "profile" => match peer {
                        Some(p) => Page::Profile(p),
                        None => Page::Players,
                    },
                    _ => landing,
                };
                // The game asked: its own copy's overlay opens, over its own pane. Asked
                // again for the same page while it's open (a game pressing its invite
                // button over and over), it stays where its player has gone on it.
                let again = self.overlay.panes[i].visible
                    && self.overlay.panes[i].nav.game_asked.as_deref() == Some(asked.as_str());
                if self.prefs.overlay && !again {
                    self.show(i, page, invite, "the game");
                    if self.overlay.panes[i].visible {
                        if friend_add {
                            self.overlay.panes[i].overlay.players_mode = ui::PlayersMode::FriendAdd;
                        }
                        self.overlay.panes[i].render.dirty = true;
                        self.overlay.panes[i].nav.game_asked = Some(asked);
                    }
                }
            }
            HookMsg::Log(_) => {}
            HookMsg::CursorLock { on } => self.instances[i].cursor_locked = on,
            HookMsg::CursorHide { hidden } => self.instances[i].cursor_hidden = hidden,
            HookMsg::CursorShape { handle } => self.instances[i].cursor_shape = Some(handle),
            HookMsg::Viewport {
                width,
                height,
                hwnd,
                api,
            } => {
                let v = Viewport {
                    width,
                    height,
                    hwnd,
                    api,
                };
                let inst = &mut self.instances[i];
                if inst.viewport.as_ref() != Some(&v) {
                    // A session's window shows the copy's window once it's known and
                    // re-fits its thumbnail when backbuffer dimensions change.
                    inst.set_viewport(v);
                    self.panes_stale = true;
                    self.overlay.panes[i].render.dirty = true;
                }
            }
            HookMsg::Surface(m) => {
                let s = Surface {
                    generation: m.generation,
                    width: m.width,
                    height: m.height,
                    format: m.format,
                    api: m.api.clone(),
                };
                // Its handles come out of the copy's process now, while they're still
                // open there (the hook keeps two sets back), or its pixel file is mapped.
                if let Some(c) = self.compositor.as_mut() {
                    let how = if m.pixels.is_some() {
                        "pixels"
                    } else {
                        "shared textures"
                    };
                    let what = format!(
                        "{}x{} {how} (format {}, colour space {}, {}, set {})",
                        m.width, m.height, m.format, m.color_space, m.api, m.generation
                    );
                    // Each new set in a burst isn't worth a line: the first few, then now and then.
                    let n = m.generation;
                    let line = if c.set_frames(i, &m, self.instances[i].ring.clone()) {
                        format!(
                            "session: player {}'s frames come as {what}: the window draws them",
                            i + 1
                        )
                    } else {
                        eprintln!(
                            "peerparty: session: player {}'s frames couldn't be shared with the window; its window is shown instead",
                            i + 1
                        );
                        format!(
                            "session: player {}'s frames ({what}) couldn't be opened by the window: its window's thumbnail is shown instead",
                            i + 1
                        )
                    };
                    if n <= 3 || n.is_power_of_two() {
                        peerparty_launcher_rt::logging::note(self.instances[i].pid, &line);
                    }
                }
                self.instances[i].surface.set(Some(s));
            }
            HookMsg::SurfaceCleared => {
                if let Some(c) = self.compositor.as_mut() {
                    c.clear_frames(i);
                }
                self.instances[i].surface.set(None);
            }
        }
    }

    /// Copy `i`'s state: what its overlay shows, and notifications on its own screen for
    /// what's new since its last one.
    pub(super) fn state(&mut self, i: usize, state: &peerparty_protocol::Json) {
        // A starter program handed over to the game it started (pipe.rs): the overlay
        // follows the process that's talking now.
        let pid = state
            .get("pid")
            .as_u64()
            .and_then(|p| u32::try_from(p).ok())
            .unwrap_or(0);
        let old_pid = self.instances[i].pid;
        let handoff = self.instances[i].follow_pid(pid);
        let connected = self.instances[i].first_state || handoff;
        if handoff {
            self.audio.get_mut().follow_pid(old_pid, pid);
            self.send_settings(i);
            if i == *self.focus
                && let Some(exe) = peerparty_launcher_rt::os::process_exe(pid)
            {
                self.firewall.watcher.set_exe(exe);
            }
        }
        // Messages sent before the hook opened the pipe (during `run_session` start-up)
        // are dropped while no client is attached, so send the copy's session setup now
        // that its hook is talking.
        if connected && self.compositor.is_some() {
            let ev = self.compositor.as_ref().and_then(|c| c.frame_event_for(i));
            let inst = &mut self.instances[i];
            inst.send_instance();
            inst.send_input_shm();
            inst.send_capture(ev.as_deref());

            self.panes_stale = true;
        }
        let mut st = ui::GameState::from_json(&pipe::to_value(state));
        // On Linux/Proton, each split-screen copy runs in its own WINEPREFIX so its hook
        // cannot see the other copies' identity files on disk (`this_pc` comes back false).
        // Mark any peer whose id matches another local copy managed by this session host.
        for (j, other) in self.instances.iter().enumerate() {
            if j != i && !other.state.me_id.is_empty() {
                for p in &mut st.peers {
                    if p.id == other.state.me_id {
                        p.this_pc = true;
                    }
                }
            }
        }
        let my_id = st.me_id.clone();
        let focused = i == *self.focus;
        let toasts = self.prefs.toasts;
        let hint = self.open_hint();
        let inst = &mut self.instances[i];
        let pane = &mut self.overlay.panes[i];
        let visible = pane.visible;
        inst.ingame = state.get("present").as_str().is_some_and(|s| !s.is_empty());
        inst.prefer_ingame = state.get("prefer_ingame").as_bool().unwrap_or(false);
        if inst.ingame {
            inst.unseen.reset();
        }
        // Notifications for what's new since the last state.
        if !inst.first_state && toasts && !visible {
            for p in &st.pending {
                if !inst.seen_pending.contains(&p.id) {
                    pane.overlay.toast(
                        ui::invite_text(&p.name, &p.kind),
                        peerparty_launcher_rt::t!("toast.press_to_answer", keys = hint),
                    );
                }
            }
            for p in &st.peers {
                if !inst.seen_peers.contains(&p.id)
                    && let Some(text) = ui::arrival_text(p)
                {
                    pane.overlay.toast(text, p.reach());
                }
            }
        }
        // Another copy of this game holds the PC's first player: this one is another
        // player (its own name, id and saves). Said once.
        if st.me_slot > 0 && !inst.slot_told && toasts {
            inst.slot_told = true;
            pane.overlay.toast(
                peerparty_launcher_rt::t!("toast.later_slot", name = st.me),
                peerparty_launcher_rt::t!("toast.later_slot_detail").to_string(),
            );
        }
        // Players of this game on another PeerParty, who never show up.
        if st.other_version > 0 && inst.other_version == 0 && !visible {
            pane.overlay
                .toast(ui::other_version_title(&st), ui::other_version_detail(&st));
        }
        inst.other_version = st.other_version;
        inst.seen_pending = st.pending.iter().map(|p| p.id).collect();
        inst.seen_peers = st.peers.iter().map(|p| p.id.clone()).collect();
        inst.first_state = false;
        pane.overlay.state = st.clone();
        pane.render.dirty = true;
        inst.state.set(st);
        let unreachable = inst.state.lan_unreachable.unwrap_or(0);
        if !my_id.is_empty() {
            for j in 0..self.instances.len() {
                if j == i {
                    continue;
                }
                let mut changed = self.instances[j].state.edit_if(|st| {
                    let mut dirty = false;
                    for p in &mut st.peers {
                        if p.id == my_id && !p.this_pc {
                            p.this_pc = true;
                            dirty = true;
                        }
                    }
                    dirty
                });
                for p in &mut self.overlay.panes[j].overlay.state.peers {
                    if p.id == my_id && !p.this_pc {
                        p.this_pc = true;
                        changed = true;
                    }
                }
                if changed {
                    self.overlay.panes[j].render.dirty = true;
                }
            }
        }
        if !focused {
            return;
        }
        // Players on our network we can't reach: say so once, when it starts.
        if unreachable > 0 && self.firewall.watcher.unreachable == 0 && !visible {
            self.overlay.panes[i].overlay.toast(
                peerparty_launcher_rt::t!("overlay.unreachable", n = unreachable),
                peerparty_launcher_rt::t!("toast.unreachable_detail"),
            );
        }
        self.firewall.watcher.unreachable = unreachable;
        self.refresh_hints();
        // A hotkey left to a store's overlay: said once, with what opens ours.
        if let Some((key, store)) = self.key_left().filter(|_| !self.overlay.key_left_told) {
            self.overlay.key_left_told = true;
            self.cur().send(&HostMsg::Note { text: format!("overlay: {key} isn't used in this game: {store}'s overlay is loaded and opens on it too") });
            if self.prefs.toasts {
                let hint = self.open_hint();
                self.overlay.panes[i].overlay.toast(
                    peerparty_launcher_rt::t!("toast.key_left", key = key, store = store),
                    peerparty_launcher_rt::t!("toast.key_left_detail", keys = hint),
                );
            }
        }
    }

    /// An opening hotkey or Home / Guide pressed while the overlay can't open: the game's
    /// log says why (another window in front, a console window such as a mod loader's
    /// among them, or Game Bar over the game), so a player's "it didn't open" has an
    /// answer.
    pub(super) fn why_not_open(&mut self, front: bool, gamebar: bool) {
        let shift = down(VK_SHIFT);
        let mut pressed = None;
        for (i, (on, vk)) in self.hotkeys().iter().enumerate() {
            let d = down(*vk as i32);
            if *on && shift && d && !self.overlay.nav.diag_keys[i] {
                pressed = Some(HOTKEY_NAMES[i]);
            }
            self.overlay.nav.diag_keys[i] = d;
        }
        // Controllers are read every tick, so the log names them whether or not the
        // game is ever in front. Home with Game Bar over the game is Game Bar's (it
        // closes it).
        let home = self.pads.all & pad::HOME != 0;
        self.log_pads();
        if home && !self.overlay.nav.diag_home && !front && self.guide_opens() {
            pressed = pressed.or(Some("Home / Guide"));
        }
        self.overlay.nav.diag_home = home;
        let Some(key) = pressed else { return };
        let why = if !self.prefs.overlay {
            "the overlay is turned off for this game".to_string()
        } else if gamebar {
            "Game Bar looks open over the game (it has the keyboard and controller meanwhile)"
                .to_string()
        } else if !front {
            let fg = desktop::foreground();
            let pid = fg.pid;
            let name = peerparty_launcher_rt::os::process_exe(pid)
                .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
                .unwrap_or_else(|| format!("process {pid}"));
            let console = if fg.console {
                ", a console window, like the one a mod loader opens: click the game to bring it to the front"
            } else {
                ""
            };
            format!(
                "the game isn't the window in front ({name} is{console}; the game is process {})",
                self.cur().pid
            )
        } else {
            return;
        };
        self.cur().send(&HostMsg::Note {
            text: format!("overlay: {key} pressed but the overlay can't open: {why}"),
        });
    }

    /// Into the game's log whenever the game stops being the window in front, with what
    /// took it (a Windows prompt, another program), and when it's back: a game that seems
    /// frozen or deaf to input may just not have the keyboard and controller.
    pub(super) fn track_focus(&mut self, front: bool) {
        let inst = &mut self.instances[*self.focus];
        if front {
            if let FocusHistory::Away { since, .. } = inst.focus {
                inst.send(&HostMsg::Note {
                    text: format!(
                        "focus: the game is the window in front again, after {:.1} s",
                        since.elapsed().as_secs_f32()
                    ),
                });
            }
            inst.focus = FocusHistory::InFront;
            return;
        }
        let fg = desktop::foreground();
        let pid = fg.pid;
        match inst.focus {
            FocusHistory::Never => return,
            FocusHistory::Away { owner, .. } if owner == pid => return,
            FocusHistory::Away { since, .. } => {
                inst.focus = FocusHistory::Away { since, owner: pid }
            }
            FocusHistory::InFront => {
                inst.focus = FocusHistory::Away {
                    since: Instant::now(),
                    owner: pid,
                }
            }
        }
        let who = if fg.none {
            "no window (a Windows prompt, such as the administrator one, has the screen)"
                .to_string()
        } else if pid == std::process::id() {
            "PeerParty's own window".to_string()
        } else {
            let name = peerparty_launcher_rt::os::process_exe(pid)
                .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
                .unwrap_or_else(|| format!("process {pid}"));
            if fg.console {
                format!("{name}, a console window")
            } else {
                name
            }
        };
        inst.send(&HostMsg::Note { text: format!("focus: the game isn't the window in front: {who} is (many games ignore the keyboard and controller meanwhile)") });
    }

    /// The controllers the overlay reads, into the game's log whenever they change, so a
    /// button that doesn't open it shows whether its controller is read at all.
    /// "none" too, once the first scan is done: a log without the line can't tell no
    /// controller from controllers never read.
    pub(super) fn log_pads(&mut self) {
        if !self.input.pads().scanned() {
            return;
        }
        let found = self.input.pads().found();
        if self.pads_logged.as_ref() != Some(&found) {
            let list = if found.is_empty() {
                "none".to_string()
            } else {
                found.join(", ")
            };
            self.cur().send(&HostMsg::Note {
                text: format!("overlay: controllers read: {list}"),
            });
            self.pads_logged = Some(found);
        }
    }
}
