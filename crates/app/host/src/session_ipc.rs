use std::time::Instant;

use peerparty_protocol::ipc::{HookMsg, HostMsg};

use super::*;
use peerparty_display::desktop;
use peerparty_input::pad;
use peerparty_overlay as ui;

/// Request from a game hook to open its pane overlay on a specific page.
pub(super) struct IpcOpenRequest {
    pub pane: usize,
    pub page: String,
    pub peer: Option<String>,
}

/// Typed side-effects returned by IPC message processing for `SessionHost` to orchestrate.
#[derive(Default)]
pub(super) struct IpcEffects {
    pub panes_stale: bool,
    pub hide_pane: Option<usize>,
    pub open_request: Option<IpcOpenRequest>,
    pub refresh_hints: bool,
}

/// Narrow borrows needed to dispatch a hook IPC message.
pub(super) struct IpcMessageCtx<'a> {
    pub focus: usize,
    pub instances: &'a mut [InstanceConn],
    pub overlay: &'a mut OverlayController,
    pub compositor: &'a mut Option<CompositorWindow>,
    pub audio: &'a mut AudioState,
    pub firewall: &'a mut FirewallState,
    pub prefs: &'a PrefsState,
}

/// Processes a single message from copy `i`'s hook using narrow explicit borrows.
pub(super) fn handle_message(i: usize, msg: HookMsg, ctx: IpcMessageCtx<'_>) -> IpcEffects {
    let IpcMessageCtx {
        focus,
        instances,
        overlay,
        compositor,
        audio,
        firewall,
        prefs,
    } = ctx;
    let mut effects = IpcEffects::default();
    match msg {
        HookMsg::State(state) => {
            return handle_state(
                i,
                &state,
                IpcStateCtx {
                    focus,
                    instances,
                    overlay,
                    compositor: compositor.as_ref(),
                    audio,
                    firewall,
                    prefs,
                },
            );
        }
        HookMsg::Note(note) => {
            if let Some(p) = overlay.panes.get_mut(i) {
                p.overlay.notice(&note, p.visible);
                p.render.dirty = true;
            }
        }
        HookMsg::LocalSaves { service, .. } => {
            if let Some(p) = overlay.panes.get_mut(i) {
                p.overlay.note(
                    peerparty_rt::t!("toast.local_saves", service = service),
                    peerparty_rt::t!("toast.local_saves_detail").into(),
                    p.visible,
                );
                p.render.dirty = true;
            }
        }
        HookMsg::Close => {
            effects.hide_pane = Some(i);
        }
        HookMsg::Open { page, peer } => {
            effects.open_request = Some(IpcOpenRequest {
                pane: i,
                page,
                peer,
            });
        }
        HookMsg::Log(_) => {}
        HookMsg::CursorLock { on } => {
            if let Some(inst) = instances.get_mut(i) {
                inst.cursor_locked = on;
            }
        }
        HookMsg::CursorHide { hidden } => {
            if let Some(inst) = instances.get_mut(i) {
                inst.cursor_hidden = hidden;
            }
        }
        HookMsg::CursorShape { handle } => {
            if let Some(inst) = instances.get_mut(i) {
                inst.cursor_shape = Some(handle);
            }
        }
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
            if let Some(inst) = instances.get_mut(i)
                && inst.viewport.as_ref() != Some(&v)
            {
                // A session's window shows the copy's window once it's known and
                // re-fits its thumbnail when backbuffer dimensions change.
                inst.set_viewport(v);
                effects.panes_stale = true;
                if let Some(pane) = overlay.panes.get_mut(i) {
                    pane.render.dirty = true;
                }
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
            let Some(inst) = instances.get_mut(i) else {
                return effects;
            };
            // Its handles come out of the copy's process now, while they're still
            // open there (the hook keeps two sets back), or its pixel file is mapped.
            if let Some(c) = compositor.as_mut() {
                let ok = c.set_frames(i, &m, inst.ring.clone());
                if !ok {
                    eprintln!(
                        "peerparty: session: player {}'s frames couldn't be shared with the window; its window is shown instead",
                        i + 1
                    );
                }
                // Each new set in a burst isn't worth a line: the first few, then now and then.
                let n = m.generation;
                if n <= 3 || n.is_power_of_two() {
                    let how = if m.pixels.is_some() {
                        "pixels"
                    } else {
                        "shared textures"
                    };
                    let line = if ok {
                        format!(
                            "session: player {}'s frames come as {}x{} {how} (format {}, colour space {}, {}, set {}): the window draws them",
                            i + 1,
                            m.width,
                            m.height,
                            m.format,
                            m.color_space,
                            m.api,
                            m.generation
                        )
                    } else {
                        format!(
                            "session: player {}'s frames ({}x{} {how} (format {}, colour space {}, {}, set {})) couldn't be opened by the window: its window's thumbnail is shown instead",
                            i + 1,
                            m.width,
                            m.height,
                            m.format,
                            m.color_space,
                            m.api,
                            m.generation
                        )
                    };
                    peerparty_rt::logging::note_for_slot(inst.pid, Some(inst.spec.slot), &line);
                }
            }
            inst.surface.set(Some(s));
        }
        HookMsg::SurfaceCleared => {
            if let Some(c) = compositor.as_mut() {
                c.clear_frames(i);
            }
            if let Some(inst) = instances.get_mut(i) {
                inst.surface.set(None);
            }
        }
    }
    effects
}

/// Narrow borrows needed to process a hook state snapshot.
struct IpcStateCtx<'a> {
    focus: usize,
    instances: &'a mut [InstanceConn],
    overlay: &'a mut OverlayController,
    compositor: Option<&'a CompositorWindow>,
    audio: &'a mut AudioState,
    firewall: &'a mut FirewallState,
    prefs: &'a PrefsState,
}

/// Copies live network, room, peer, and invite state from `bridge` into `target`
/// without overwriting the child game's UI/overlay/voice/foreign-overlay fields.
fn merge_bridge_net_state(target: &mut ui::GameState, bridge: &ui::GameState) {
    target.me.clone_from(&bridge.me);
    target.me_id.clone_from(&bridge.me_id);
    target.me_slot = bridge.me_slot;
    target.me_ip.clone_from(&bridge.me_ip);
    target.me_stand_in.clone_from(&bridge.me_stand_in);
    target.official_servers = bridge.official_servers;
    target.peers.clone_from(&bridge.peers);
    target.lobby.clone_from(&bridge.lobby);
    target.pending.clone_from(&bridge.pending);
    target.can_invite = bridge.can_invite;
    target.codes = bridge.codes;
    target.invite_block.clone_from(&bridge.invite_block);
    target.invite_note.clone_from(&bridge.invite_note);
    target.sdks.clone_from(&bridge.sdks);
    target.internet.clone_from(&bridge.internet);
    target.internet_on = bridge.internet_on;
    target.internet_configured = bridge.internet_configured;
    target.lan_unreachable = bridge.lan_unreachable;
    target.other_version = bridge.other_version;
    target.newer_version = bridge.newer_version;
}

/// Processes copy `i`'s state snapshot: updates its overlay state and queues notifications
/// for newly-arrived invites, peers, and unreachable LAN peers.
fn handle_state(i: usize, state: &peerparty_protocol::Json, ctx: IpcStateCtx<'_>) -> IpcEffects {
    let IpcStateCtx {
        focus,
        instances,
        overlay,
        compositor,
        audio,
        firewall,
        prefs,
    } = ctx;
    let mut effects = IpcEffects::default();
    let is_bridge = state.get("bridge").as_bool().unwrap_or(false);
    // A starter program handed over to the game it started (pipe.rs): the overlay
    // follows the process that's talking now. A bridge process sharing the overlay
    // (`Follow::Share`) only feeds live network/peer state and must never pull
    // `inst.pid`, focus, audio, or viewport back away from the rendered game.
    let pid = state
        .get("pid")
        .as_u64()
        .and_then(|p| u32::try_from(p).ok())
        .unwrap_or(0);
    let Some(inst) = instances.get_mut(i) else {
        return effects;
    };
    if is_bridge {
        inst.bridge_active = true;
    } else {
        let old_pid = inst.pid;
        let handoff = inst.follow_pid(pid);
        let connected = inst.first_state || handoff;
        if handoff {
            audio.get_mut().follow_pid(old_pid, pid);
            if i == focus
                && let Some(exe) = peerparty_rt::os::process_exe(pid)
            {
                firewall.watcher.set_exe(exe);
            }
        }
        // Messages sent before the hook opened the pipe (during `run_session` start-up)
        // are dropped while no client is attached, so send the copy's session setup and
        // clear cached hotkeys now that its hook is talking.
        if connected {
            prefs.send_settings(inst);
            if let Some(pane) = overlay.panes.get_mut(i) {
                pane.sent_hotkeys = None;
            }
            if let Some(c) = compositor {
                let ev = c.frame_event_for(i);
                inst.send_instance();
                inst.send_input_shm();
                inst.send_capture(ev.as_deref());
                effects.panes_stale = true;
            }
        }
    }
    let mut st = ui::GameState::from_protocol_json(state);
    if is_bridge {
        let mut merged = (*inst.state).clone();
        merge_bridge_net_state(&mut merged, &st);
        st = merged;
    } else if inst.bridge_active
        && st.peers.is_empty()
        && st.internet.is_empty()
        && st.pending.is_empty()
        && st.lobby.is_none()
    {
        merge_bridge_net_state(&mut st, &inst.state);
    }
    // On Linux/Proton, each split-screen copy runs in its own WINEPREFIX so its hook
    // cannot see the other copies' identity files on disk (`this_pc` comes back false).
    // Mark any peer whose id matches another local copy managed by this session host.
    for (j, other) in instances.iter().enumerate() {
        if j != i && !other.state.me_id.is_empty() {
            for p in &mut st.peers {
                if p.id == other.state.me_id {
                    p.this_pc = true;
                }
            }
        }
    }
    let my_id = (instances.len() > 1 && !st.me_id.is_empty()).then(|| st.me_id.clone());
    let focused = i == focus;
    let toasts = prefs.ui.toasts;
    let has_comp = compositor.is_some();
    let has_new_pending = instances.get(i).is_some_and(|inst| {
        !inst.first_state
            && toasts
            && !overlay.panes.get(i).is_some_and(|p| p.visible)
            && st
                .pending
                .iter()
                .any(|p| !inst.seen_pending.contains(&p.id))
    });
    let hint = has_new_pending.then(|| overlay.open_hint(prefs, focus, has_comp));
    let Some(inst) = instances.get_mut(i) else {
        return effects;
    };
    let Some(pane) = overlay.panes.get_mut(i) else {
        return effects;
    };
    let visible = pane.visible;
    if !is_bridge {
        inst.ingame = state.get("present").as_str().is_some_and(|s| !s.is_empty());
        inst.prefer_ingame = state.get("prefer_ingame").as_bool().unwrap_or(false);
        if inst.ingame {
            inst.unseen.reset();
        }
    }
    // Notifications for what's new since the last state.
    if !inst.first_state && toasts && !visible {
        for p in &st.pending {
            if !inst.seen_pending.contains(&p.id)
                && let Some(keys) = hint.as_deref()
            {
                pane.overlay.toast(
                    ui::invite_text(&p.name, &p.kind),
                    peerparty_rt::t!("toast.press_to_answer", keys = keys),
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
            peerparty_rt::t!("toast.later_slot", name = st.me),
            peerparty_rt::t!("toast.later_slot_detail").to_string(),
        );
    }
    // Players of this game on another PeerParty, who never show up.
    if st.other_version > 0 && inst.other_version == 0 && !visible {
        pane.overlay
            .toast(ui::other_version_title(&st), ui::other_version_detail(&st));
    }
    inst.other_version = st.other_version;
    inst.seen_pending.clear();
    inst.seen_pending.extend(st.pending.iter().map(|p| p.id));
    inst.seen_peers.clear();
    inst.seen_peers
        .extend(st.peers.iter().map(|p| p.id.clone()));
    inst.first_state = false;
    if *inst.state != st {
        pane.overlay.state.clone_from(&st);
        pane.render.dirty = true;
    }
    inst.state.set(st);
    let unreachable = inst.state.lan_unreachable.unwrap_or(0);
    if let Some(my_id) = my_id.as_deref() {
        for j in 0..instances.len() {
            if j == i {
                continue;
            }
            let Some(other) = instances.get_mut(j) else {
                continue;
            };
            let mut changed = other.state.edit_if(|st| {
                let mut dirty = false;
                for p in &mut st.peers {
                    if p.id == my_id && !p.this_pc {
                        p.this_pc = true;
                        dirty = true;
                    }
                }
                dirty
            });
            if let Some(other_pane) = overlay.panes.get_mut(j) {
                for p in &mut other_pane.overlay.state.peers {
                    if p.id == my_id && !p.this_pc {
                        p.this_pc = true;
                        changed = true;
                    }
                }
                if changed {
                    other_pane.render.dirty = true;
                }
            }
        }
    }
    if !focused {
        return effects;
    }
    // Players on our network we can't reach: say so once, when it starts.
    if unreachable > 0
        && firewall.watcher.unreachable == 0
        && !visible
        && let Some(pane) = overlay.panes.get_mut(i)
    {
        pane.overlay.toast(
            peerparty_rt::t!("overlay.unreachable", n = unreachable),
            peerparty_rt::t!("toast.unreachable_detail"),
        );
    }
    firewall.watcher.unreachable = unreachable;
    effects.refresh_hints = true;
    // A hotkey left to a store's overlay: said once, with what opens ours.
    if let Some((key, store)) = overlay
        .key_left(prefs, focus, has_comp)
        .filter(|_| !overlay.key_left_told)
    {
        overlay.key_left_told = true;
        if let Some(inst) = instances.get(focus) {
            inst.send(&HostMsg::Note {
                text: format!(
                    "overlay: {key} isn't used in this game: {store}'s overlay is loaded and opens on it too"
                ),
            });
        }
        if prefs.ui.toasts {
            let hint = overlay.open_hint(prefs, focus, has_comp);
            if let Some(pane) = overlay.panes.get_mut(i) {
                pane.overlay.toast(
                    peerparty_rt::t!("toast.key_left", key = key, store = store),
                    peerparty_rt::t!("toast.key_left_detail", keys = hint),
                );
            }
        }
    }
    effects
}

/// Inputs for diagnosing why an overlay open hotkey did not trigger.
pub(super) struct WhyNotOpenCtx<'a> {
    pub overlay: &'a mut OverlayController,
    pub front: bool,
    pub gamebar: bool,
    pub prefs: &'a Prefs,
    pub focus: usize,
    pub has_compositor: bool,
    pub pads: &'a PadFrame,
    pub input: &'a mut InputHub,
    pub pads_logged: &'a mut Option<Vec<String>>,
    pub check_pads: bool,
    pub cur: &'a InstanceConn,
}

const PADS_LOG_INTERVAL: std::time::Duration = std::time::Duration::from_secs(2);

/// Returns whether unfocused ticks should run `log_pads()` now: before the first scan
/// is recorded, after a device/seat change, or once per `PADS_LOG_INTERVAL` fallback.
pub(super) fn should_log_pads(
    pads_logged: &Option<Vec<String>>,
    dirty: bool,
    last_checked: Option<Instant>,
    now: Instant,
) -> bool {
    pads_logged.is_none()
        || dirty
        || last_checked.is_none_or(|t| now.saturating_duration_since(t) >= PADS_LOG_INTERVAL)
}

/// An opening hotkey or Home / Guide pressed while the overlay can't open: the game's
/// log says why (another window in front, a console window such as a mod loader's
/// among them, or Game Bar over the game), so a player's "it didn't open" has an
/// answer. Returns `true` when `check_pads` ran and observed a completed pad scan.
pub(super) fn why_not_open(ctx: WhyNotOpenCtx<'_>) -> bool {
    let WhyNotOpenCtx {
        overlay,
        front,
        gamebar,
        prefs,
        focus,
        has_compositor,
        pads,
        input,
        pads_logged,
        check_pads,
        cur,
    } = ctx;
    let shift = down(VK_SHIFT);
    let mut pressed = None;
    for (i, (on, vk)) in overlay
        .hotkeys(prefs, focus, has_compositor)
        .iter()
        .enumerate()
    {
        let rose = overlay.nav.diag_keys.update(i, down(*vk as i32));
        if *on
            && shift
            && rose
            && let Some(&name) = HOTKEY_NAMES.get(i)
        {
            pressed = Some(name);
        }
    }
    // Controllers are logged on initial scan, device/seat change, or the periodic fallback,
    // so unfocused ticks don't lock HID and allocate every frame. Home with Game Bar over
    // the game is Game Bar's (it closes it).
    let home = pads.all & pad::HOME != 0;
    let scanned = check_pads && log_pads(input, pads_logged, cur);
    let home_rose = overlay.nav.diag_home.update(home);
    if home_rose && !front && guide_opens(prefs) {
        pressed = pressed.or(Some("Home / Guide"));
    }
    let Some(key) = pressed else {
        return scanned;
    };
    let why = if !prefs.overlay {
        "the overlay is turned off for this game".to_string()
    } else if gamebar {
        "Game Bar looks open over the game (it has the keyboard and controller meanwhile)"
            .to_string()
    } else if !front {
        let fg = desktop::foreground();
        let pid = fg.pid;
        let name = peerparty_rt::os::process_exe(pid)
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_else(|| format!("process {pid}"));
        let console = if fg.console {
            ", a console window, like the one a mod loader opens: click the game to bring it to the front"
        } else {
            ""
        };
        format!(
            "the game isn't the window in front ({name} is{console}; the game is process {})",
            cur.pid
        )
    } else {
        return scanned;
    };
    cur.send(&HostMsg::Note {
        text: format!("overlay: {key} pressed but the overlay can't open: {why}"),
    });
    scanned
}

/// Into the game's log whenever the game stops being the window in front, with what
/// took it (a Windows prompt, another program), and when it's back: a game that seems
/// frozen or deaf to input may just not have the keyboard and controller.
pub(super) fn track_focus(inst: &mut InstanceConn, front: bool) {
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
    if matches!(inst.focus, FocusHistory::Never) {
        return;
    }
    let fg = desktop::foreground();
    let pid = fg.pid;
    match inst.focus {
        FocusHistory::Never => return,
        FocusHistory::Away { owner, .. } if owner == pid => return,
        FocusHistory::Away { since, .. } => inst.focus = FocusHistory::Away { since, owner: pid },
        FocusHistory::InFront => {
            inst.focus = FocusHistory::Away {
                since: Instant::now(),
                owner: pid,
            }
        }
    }
    let who = if fg.none {
        "no window (a Windows prompt, such as the administrator one, has the screen)".to_string()
    } else if pid == std::process::id() {
        "PeerParty's own window".to_string()
    } else {
        let name = peerparty_rt::os::process_exe(pid)
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_else(|| format!("process {pid}"));
        if fg.console {
            format!("{name}, a console window")
        } else {
            name
        }
    };
    inst.send(&HostMsg::Note {
        text: format!(
            "focus: the game isn't the window in front: {who} is (many games ignore the keyboard and controller meanwhile)"
        ),
    });
}

/// The controllers the overlay reads, into the game's log whenever they change, so a
/// button that doesn't open it shows whether its controller is read at all.
/// "none" too, once the first scan is done: a log without the line can't tell no
/// controller from controllers never read. Returns `true` if a scan has completed.
pub(super) fn log_pads(
    input: &mut InputHub,
    pads_logged: &mut Option<Vec<String>>,
    cur: &InstanceConn,
) -> bool {
    if !input.pads().scanned() {
        return false;
    }
    let found = input.pads().found();
    if pads_logged.as_ref() != Some(&found) {
        let list = if found.is_empty() {
            "none".to_string()
        } else {
            found.join(", ")
        };
        cur.send(&HostMsg::Note {
            text: format!("overlay: controllers read: {list}"),
        });
        *pads_logged = Some(found);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_log_pads_gates_on_initial_dirty_and_interval() {
        let t0 = Instant::now();
        let none: Option<Vec<String>> = None;
        let logged = Some(Vec::new());

        assert!(should_log_pads(&none, false, Some(t0), t0));
        assert!(should_log_pads(&logged, true, Some(t0), t0));
        assert!(should_log_pads(&logged, false, None, t0));
        assert!(!should_log_pads(
            &logged,
            false,
            Some(t0),
            t0 + std::time::Duration::from_secs(1)
        ));
        assert!(should_log_pads(
            &logged,
            false,
            Some(t0),
            t0 + PADS_LOG_INTERVAL
        ));
    }
}
