//! Per-copy audio mute and (on Linux/SteamOS) per-display / per-player PipeWire sink routing
//! for split-screen sessions.
//!
//! - On Windows: walks WASAPI's audio session enumerator (`IAudioSessionManager2`) via
//!   `ole32.dll` in System32 only (no new import-table dependencies) and mutes or unmutes
//!   every audio session belonging to a copy's PID.
//! - On Unix (SteamOS / Linux): runs a single debounced background worker (`peerparty-audio`)
//!   fed by `pactl subscribe` + explicit session wakeups. Streams are matched by launch-time
//!   `PULSE_PROP` / `PIPEWIRE_PROPS` (`peerparty.session` + `peerparty.slot`) with a fallback
//!   to each copy's Linux host `launch_pid` process group & `/proc` tree (surviving Wine's
//!   Windows-PID handoff and `pressure-vessel` PID namespaces).
//!
//! Anything we muted is unmuted on Drop, and the `pactl subscribe` child is killed and reaped
//! cleanly so no orphan process or residual audio state is left behind.

use std::collections::HashSet;

/// Desired audio output target for one split-screen player slot.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum SlotAudioTarget {
    /// Follow the system default sink (no forced stream moves).
    #[default]
    SystemDefault,
    /// Follow the PipeWire sink mapped to this pane's current display connector.
    FollowDisplay,
    /// Explicitly pinned to a specific PipeWire sink name (e.g. Bluetooth earbuds or TV).
    Sink(String),
}

impl SlotAudioTarget {
    /// Parses a persisted/CLI token (`""`/`"auto"` -> `FollowDisplay` when `per_display`
    /// else `SystemDefault`, `"default"` -> `SystemDefault`, `"display"` -> `FollowDisplay`,
    /// anything else -> `Sink(token)`).
    #[cfg_attr(not(unix), allow(dead_code, reason = "used only on Unix targets"))]
    pub fn from_token(raw: &str, per_display_default: bool) -> SlotAudioTarget {
        let t = raw.trim();
        if t.is_empty() || t.eq_ignore_ascii_case("auto") {
            if per_display_default {
                SlotAudioTarget::FollowDisplay
            } else {
                SlotAudioTarget::SystemDefault
            }
        } else if t.eq_ignore_ascii_case("default") {
            SlotAudioTarget::SystemDefault
        } else if t.eq_ignore_ascii_case("display") {
            SlotAudioTarget::FollowDisplay
        } else {
            SlotAudioTarget::Sink(t.to_string())
        }
    }

    /// Serializes to a CLI / `ui.json` token.
    pub fn to_token(&self) -> String {
        match self {
            SlotAudioTarget::SystemDefault => "default".into(),
            SlotAudioTarget::FollowDisplay => "auto".into(),
            SlotAudioTarget::Sink(name) => name.clone(),
        }
    }
}

/// Lightweight selectable audio output entry surfaced to the Unified Shell UI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioSinkOption {
    pub name: String,
    pub label: String,
    pub is_default: bool,
}

#[derive(Default)]
pub struct AudioMixer {
    muted: HashSet<u32>,
    #[cfg(unix)]
    router: unix_audio::UnixAudioRouter,
}

impl AudioMixer {
    pub fn new() -> AudioMixer {
        AudioMixer::default()
    }

    #[cfg_attr(unix, allow(dead_code, reason = "used only on non-Unix targets"))]
    pub fn is_muted(&self, pid: u32) -> bool {
        pid != 0 && self.muted.contains(&pid)
    }

    /// Toggles mute for `pid` and returns the new muted state.
    #[cfg_attr(unix, allow(dead_code, reason = "used only on non-Unix targets"))]
    pub fn toggle(&mut self, pid: u32) -> bool {
        if pid == 0 {
            return false;
        }
        let mute = !self.muted.contains(&pid);
        self.set_muted(pid, mute);
        mute
    }

    /// Sets whether process `pid` is muted.
    #[cfg_attr(unix, allow(dead_code, reason = "used only on non-Unix targets"))]
    pub fn set_muted(&mut self, pid: u32, mute: bool) {
        if pid == 0 {
            return;
        }
        if mute {
            self.muted.insert(pid);
        } else {
            self.muted.remove(&pid);
        }
        #[cfg(windows)]
        win::apply_pid_mute(pid, mute);
        #[cfg(unix)]
        self.router.set_pid_muted(pid, mute);
    }

    /// Slot-aware mute query: on Unix uses the slot's tracked mute state (immune to
    /// Wine's Windows-PID overwrite), on Windows queries by `pid`.
    pub fn is_slot_muted(&self, slot: usize, pid: u32) -> bool {
        #[cfg(unix)]
        {
            if let Some(m) = self.router.is_slot_muted(slot) {
                return m;
            }
        }
        let _ = slot;
        self.is_muted(pid)
    }

    /// Slot-aware mute toggle: updates both `muted` PID tracking and Unix slot routing.
    pub fn toggle_slot(&mut self, slot: usize, pid: u32) -> bool {
        #[cfg(unix)]
        {
            let mute = !self.is_slot_muted(slot, pid);
            if pid != 0 {
                if mute {
                    self.muted.insert(pid);
                } else {
                    self.muted.remove(&pid);
                }
            }
            self.router.set_slot_muted(slot, mute);
            mute
        }
        #[cfg(not(unix))]
        {
            let _ = slot;
            self.toggle(pid)
        }
    }

    /// Re-applies active mutes (a game that starts audio lazily after launch opens its
    /// audio session after the user may already have muted it). Batches all muted PIDs
    /// into one off-thread COM / `pactl` pass instead of blocking the host thread.
    pub fn refresh(&self) {
        #[cfg(windows)]
        {
            if self.muted.is_empty() {
                return;
            }
            let pids: Vec<u32> = self.muted.iter().copied().collect();
            win::apply_pids_mute_async(pids, true);
        }
        #[cfg(unix)]
        {
            self.router.wake();
        }
    }

    /// Updates tracked PID when a starter process hands off to the real game process.
    pub fn follow_pid(&mut self, old: u32, new: u32) {
        if old != new && self.muted.remove(&old) && new != 0 {
            self.muted.insert(new);
            #[cfg(windows)]
            win::apply_pid_mute(new, true);
            #[cfg(unix)]
            self.router.follow_pid(old, new);
        }
    }

    /// Configures per-display routing mode and optional initial per-slot targets (Unix).
    #[cfg(unix)]
    pub fn configure_routing(&mut self, per_display: bool, targets: Vec<SlotAudioTarget>) {
        self.router.configure(per_display, targets);
    }

    /// Registers a launched split-screen slot's real Linux host `launch_pid` and current
    /// display connector name (e.g. `eDP-1`, `HDMI-A-1`).
    #[cfg(unix)]
    pub fn register_slot(&mut self, slot: usize, launch_pid: u32, monitor_name: Option<String>) {
        self.router.register_slot(slot, launch_pid, monitor_name);
    }

    /// Updates the current display connector names for all slots (after layout change or hotplug).
    #[cfg(unix)]
    pub fn update_slot_monitors(&mut self, monitors: Vec<Option<String>>) {
        self.router.update_slot_monitors(monitors);
    }

    /// Live toggle for per-display routing in the Unified Shell.
    #[cfg(unix)]
    pub fn set_per_display(&mut self, on: bool) {
        self.router.set_per_display(on);
    }

    /// Cycles slot `slot`'s audio output through Auto (Display) -> Default -> each available sink.
    #[cfg(unix)]
    pub fn cycle_slot_target(&mut self, slot: usize) -> SlotAudioTarget {
        self.router.cycle_slot_target(slot)
    }

    /// Whether per-display routing is currently enabled.
    #[cfg(unix)]
    pub fn per_display_enabled(&self) -> bool {
        self.router.per_display_enabled()
    }

    /// Non-blocking snapshot of selectable PipeWire sinks for the Unified Shell.
    #[cfg(unix)]
    pub fn available_sinks(&self) -> Vec<AudioSinkOption> {
        self.router.available_sinks()
    }

    /// Compact label describing slot `slot`'s current audio output for Unified Shell & Overlay.
    #[cfg(unix)]
    pub fn slot_output_label(&self, slot: usize) -> String {
        self.router.slot_output_label(slot)
    }

    /// Pops any pending fallback toast (e.g. when a pinned Bluetooth headset disconnects).
    #[cfg(unix)]
    pub fn take_fallback_toast(&self) -> Option<String> {
        self.router.take_fallback_toast()
    }
}

impl Drop for AudioMixer {
    fn drop(&mut self) {
        #[cfg(windows)]
        if !self.muted.is_empty() {
            let pids: Vec<u32> = self.muted.iter().copied().collect();
            win::apply_pids_mute_sync(&pids, false);
        }
        #[cfg(unix)]
        self.router.shutdown();
    }
}

/// Parses `pactl list sink-inputs` output and returns every sink-input index whose
/// `application.process.id` matches any PID in `pids` (and, when `only_needing_mute` is
/// `Some(want)`, skips streams whose `Mute:` state already matches `want`).
#[cfg(test)]
fn parse_pactl_sink_inputs_filtered(
    output: &str,
    pids: &HashSet<u32>,
    only_needing_mute: Option<bool>,
) -> Vec<u32> {
    let mut out = Vec::new();
    let mut cur_id: Option<u32> = None;
    let mut cur_muted: Option<bool> = None;
    let mut cur_pid_match = false;
    let flush =
        |out: &mut Vec<u32>, cur_id: Option<u32>, cur_muted: Option<bool>, matched: bool| {
            if let Some(id) = cur_id
                && matched
                && only_needing_mute.is_none_or(|want| cur_muted != Some(want))
                && !out.contains(&id)
            {
                out.push(id);
            }
        };
    for line in output.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("Sink Input #") {
            flush(&mut out, cur_id, cur_muted, cur_pid_match);
            cur_id = rest.trim().parse::<u32>().ok();
            cur_muted = None;
            cur_pid_match = false;
        } else if cur_id.is_some() {
            if let Some(rest) = trimmed.strip_prefix("Mute:") {
                cur_muted = Some(rest.trim().eq_ignore_ascii_case("yes"));
            } else if let Some(rest) = trimmed.strip_prefix("application.process.id =")
                && let Ok(p) = rest.trim().trim_matches('"').parse::<u32>()
                && pids.contains(&p)
            {
                cur_pid_match = true;
            }
        }
    }
    flush(&mut out, cur_id, cur_muted, cur_pid_match);
    out
}

#[cfg(test)]
fn parse_pactl_sink_inputs(output: &str, pids: &HashSet<u32>) -> Vec<u32> {
    parse_pactl_sink_inputs_filtered(output, pids, None)
}

#[cfg(unix)]
mod unix_audio {
    use peerparty_base::sync::{Condvar, Mutex};
    use std::collections::{HashMap, HashSet};
    use std::io::{BufRead, BufReader};
    use std::process::{Child, Command, Stdio};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant};

    use crate::linux_audio_map::{
        self as audio_map, LiveAudioSnapshot, SinkInput, format_snapshot_diagnostics,
        short_sink_label,
    };

    use super::{AudioSinkOption, SlotAudioTarget};

    #[derive(Clone, Debug, Default)]
    struct SlotState {
        launch_pid: u32,
        monitor_name: Option<String>,
        target: SlotAudioTarget,
        muted: bool,
        /// Set when transitioning `muted: true -> false` so `sync_streams_once` does not
        /// return early when no other slot is muted or routed.
        pending_unmute: bool,
        resolved_label: String,
        pinned_missing_notified: bool,
        /// Set when switching back to `SystemDefault` mid-session so streams previously
        /// routed to another sink move back to the system default sink immediately.
        restore_default: bool,
        /// When `launch_pid` was registered, used to avoid noisy unmatched-stream logs
        /// before the game finishes initializing audio.
        registered_at: Option<Instant>,
        /// True once at least one PipeWire stream has been matched to this slot.
        ever_matched: bool,
    }

    struct SharedState {
        host_pid: u32,
        per_display: bool,
        slots: Vec<SlotState>,
        legacy_muted_pids: HashSet<u32>,
        legacy_unmute_pids: HashSet<u32>,
        /// Monotonic generation per PID in `legacy_unmute_pids` so a finished
        /// `sync_streams_once` pass does not clear a newer concurrent unmute request.
        legacy_unmute_epochs: HashMap<u32, u64>,
        next_legacy_unmute_epoch: u64,
        snapshot: LiveAudioSnapshot,
        last_logged_sig: String,
        /// Remembered `(stream_id -> (slot, sink_index))` so we log transitions once.
        last_stream_routes: HashMap<u32, (usize, u32)>,
        /// Original system default sink captured before temporarily setting the default sink
        /// to Player 1's sink during split-audio sessions so hardware volume buttons control P1.
        saved_default_sink: Option<String>,
        /// Throttled unmatched-stream diagnostic counter.
        unmatched_log_count: u8,
        last_unmatched_log: Option<Instant>,
        pending_toast: Option<String>,
        subscribe_alive: bool,
        dirty_sinks: bool,
        dirty_streams: bool,
        stop: bool,
    }

    impl Default for SharedState {
        fn default() -> Self {
            SharedState {
                host_pid: std::process::id(),
                per_display: false,
                slots: Vec::new(),
                legacy_muted_pids: HashSet::new(),
                legacy_unmute_pids: HashSet::new(),
                legacy_unmute_epochs: HashMap::new(),
                next_legacy_unmute_epoch: 0,
                snapshot: LiveAudioSnapshot::default(),
                last_logged_sig: String::new(),
                last_stream_routes: HashMap::new(),
                saved_default_sink: None,
                unmatched_log_count: 0,
                last_unmatched_log: None,
                pending_toast: None,
                subscribe_alive: false,
                dirty_sinks: true,
                dirty_streams: true,
                stop: false,
            }
        }
    }

    pub(super) struct UnixAudioRouter {
        state: Arc<(Mutex<SharedState>, Condvar)>,
        subscribe_child: Arc<Mutex<Option<Child>>>,
        started: AtomicBool,
        worker: Option<JoinHandle<()>>,
        sub_thread: Option<JoinHandle<()>>,
    }

    impl Default for UnixAudioRouter {
        fn default() -> Self {
            UnixAudioRouter {
                state: Arc::new((Mutex::new(SharedState::default()), Condvar::new())),
                subscribe_child: Arc::new(Mutex::new(None)),
                started: AtomicBool::new(false),
                worker: None,
                sub_thread: None,
            }
        }
    }

    impl UnixAudioRouter {
        fn ensure_started(&mut self) {
            if self.started.swap(true, Ordering::AcqRel) {
                return;
            }
            let st_w = self.state.clone();
            let worker = std::thread::Builder::new()
                .name("peerparty-audio".into())
                .spawn(move || worker_loop(st_w))
                .ok();
            let st_s = self.state.clone();
            let sub_child = self.subscribe_child.clone();
            let sub_thread = std::thread::Builder::new()
                .name("peerparty-audio-sub".into())
                .spawn(move || subscribe_loop(st_s, sub_child))
                .ok();
            self.worker = worker;
            self.sub_thread = sub_thread;
        }

        pub(super) fn configure(&mut self, per_display: bool, targets: Vec<SlotAudioTarget>) {
            {
                let mut g = self.state.0.lock();
                g.per_display = per_display;
                if g.slots.len() < targets.len() {
                    g.slots.resize_with(targets.len(), SlotState::default);
                }
                for (i, t) in targets.into_iter().enumerate() {
                    g.slots[i].target = t;
                }
                g.dirty_sinks = true;
                g.dirty_streams = true;
            }
            self.ensure_started();
            self.state.1.notify_all();
        }

        pub(super) fn register_slot(
            &mut self,
            slot: usize,
            launch_pid: u32,
            monitor_name: Option<String>,
        ) {
            {
                let mut g = self.state.0.lock();
                if g.slots.len() <= slot {
                    let per_display = g.per_display;
                    g.slots.resize_with(slot + 1, || SlotState {
                        target: if per_display {
                            SlotAudioTarget::FollowDisplay
                        } else {
                            SlotAudioTarget::SystemDefault
                        },
                        ..SlotState::default()
                    });
                }
                g.slots[slot].launch_pid = launch_pid;
                g.slots[slot].monitor_name = monitor_name;
                g.slots[slot].registered_at = Some(Instant::now());
                g.slots[slot].ever_matched = false;
                g.dirty_streams = true;
            }
            self.ensure_started();
            self.state.1.notify_all();
        }

        pub(super) fn update_slot_monitors(&mut self, monitors: Vec<Option<String>>) {
            let mut changed = false;
            {
                let mut g = self.state.0.lock();
                if g.slots.len() < monitors.len() {
                    let per_display = g.per_display;
                    g.slots.resize_with(monitors.len(), || SlotState {
                        target: if per_display {
                            SlotAudioTarget::FollowDisplay
                        } else {
                            SlotAudioTarget::SystemDefault
                        },
                        ..SlotState::default()
                    });
                }
                for (i, mon) in monitors.into_iter().enumerate() {
                    if g.slots[i].monitor_name != mon {
                        g.slots[i].monitor_name = mon;
                        changed = true;
                    }
                }
                if changed {
                    g.dirty_sinks = true;
                    g.dirty_streams = true;
                }
            }
            if changed {
                peerparty_rt::logging::shell_note(
                    "[audio-route] monitor assignment changed -> resyncing streams",
                );
                self.ensure_started();
                self.state.1.notify_all();
            }
        }

        pub(super) fn set_per_display(&mut self, on: bool) {
            {
                let mut g = self.state.0.lock();
                g.per_display = on;
                for s in &mut g.slots {
                    if !matches!(s.target, SlotAudioTarget::Sink(_)) {
                        s.target = if on {
                            SlotAudioTarget::FollowDisplay
                        } else {
                            s.restore_default = true;
                            SlotAudioTarget::SystemDefault
                        };
                    }
                }
                g.dirty_sinks = true;
                g.dirty_streams = true;
            }
            peerparty_rt::logging::shell_note(&format!(
                "[audio-route] live toggle per_display={on}"
            ));
            self.ensure_started();
            self.state.1.notify_all();
        }

        pub(super) fn set_slot_target(&mut self, slot: usize, target: SlotAudioTarget) {
            {
                let mut g = self.state.0.lock();
                if g.slots.len() <= slot {
                    g.slots.resize_with(slot + 1, SlotState::default);
                }
                g.slots[slot].restore_default = matches!(target, SlotAudioTarget::SystemDefault);
                g.slots[slot].target = target.clone();
                g.slots[slot].pinned_missing_notified = false;
                g.dirty_streams = true;
            }
            peerparty_rt::logging::shell_note(&format!(
                "[audio-route] P{} target set to {:?}",
                slot + 1,
                target
            ));
            self.ensure_started();
            self.state.1.notify_all();
        }

        pub(super) fn cycle_slot_target(&mut self, slot: usize) -> SlotAudioTarget {
            let next = {
                let g = self.state.0.lock();
                let cur = g
                    .slots
                    .get(slot)
                    .map(|s| s.target.clone())
                    .unwrap_or_default();
                let mut choices = vec![
                    SlotAudioTarget::FollowDisplay,
                    SlotAudioTarget::SystemDefault,
                ];
                for s in &g.snapshot.sinks {
                    if s.active_port_available {
                        choices.push(SlotAudioTarget::Sink(s.name.clone()));
                    }
                }
                let pos = choices.iter().position(|c| c == &cur).unwrap_or(0);
                choices[(pos + 1) % choices.len()].clone()
            };
            self.set_slot_target(slot, next.clone());
            next
        }

        pub(super) fn set_slot_muted(&mut self, slot: usize, mute: bool) {
            {
                let mut g = self.state.0.lock();
                if g.slots.len() <= slot {
                    g.slots.resize_with(slot + 1, SlotState::default);
                }
                let st = &mut g.slots[slot];
                if st.muted && !mute {
                    st.pending_unmute = true;
                } else if mute {
                    st.pending_unmute = false;
                }
                st.muted = mute;
                g.dirty_streams = true;
            }
            self.ensure_started();
            self.state.1.notify_all();
        }

        pub(super) fn is_slot_muted(&self, slot: usize) -> Option<bool> {
            let g = self.state.0.lock();
            g.slots.get(slot).map(|s| s.muted)
        }

        pub(super) fn set_pid_muted(&mut self, pid: u32, mute: bool) {
            {
                let mut g = self.state.0.lock();
                if mute {
                    g.legacy_muted_pids.insert(pid);
                    g.legacy_unmute_pids.remove(&pid);
                    g.legacy_unmute_epochs.remove(&pid);
                } else if g.legacy_muted_pids.remove(&pid) {
                    g.legacy_unmute_pids.insert(pid);
                    g.next_legacy_unmute_epoch = g.next_legacy_unmute_epoch.wrapping_add(1);
                    let epoch = g.next_legacy_unmute_epoch;
                    g.legacy_unmute_epochs.insert(pid, epoch);
                }
                g.dirty_streams = true;
            }
            self.ensure_started();
            self.state.1.notify_all();
        }

        pub(super) fn follow_pid(&mut self, old: u32, new: u32) {
            let mut updated = false;
            {
                let mut g = self.state.0.lock();
                if g.legacy_muted_pids.remove(&old) {
                    g.legacy_muted_pids.insert(new);
                    g.legacy_unmute_pids.remove(&new);
                    g.legacy_unmute_epochs.remove(&new);
                    g.dirty_streams = true;
                    updated = true;
                }
            }
            if updated {
                self.ensure_started();
                self.state.1.notify_all();
            } else {
                self.wake();
            }
        }

        pub(super) fn per_display_enabled(&self) -> bool {
            self.state.0.lock().per_display
        }

        pub(super) fn available_sinks(&self) -> Vec<AudioSinkOption> {
            let g = self.state.0.lock();
            g.snapshot
                .sinks
                .iter()
                .filter(|s| s.active_port_available)
                .map(|s| AudioSinkOption {
                    name: s.name.clone(),
                    label: short_sink_label(s),
                    is_default: s.is_default,
                })
                .collect()
        }

        pub(super) fn slot_output_label(&self, slot: usize) -> String {
            let g = self.state.0.lock();
            let Some(st) = g.slots.get(slot) else {
                return "Default".into();
            };
            if !st.resolved_label.is_empty() {
                return st.resolved_label.clone();
            }
            match &st.target {
                SlotAudioTarget::SystemDefault => "Default".into(),
                SlotAudioTarget::FollowDisplay => "Auto".into(),
                SlotAudioTarget::Sink(name) => g
                    .snapshot
                    .sinks
                    .iter()
                    .find(|s| &s.name == name)
                    .map(short_sink_label)
                    .unwrap_or_else(|| "Pinned".into()),
            }
        }

        pub(super) fn take_fallback_toast(&self) -> Option<String> {
            self.state.0.lock().pending_toast.take()
        }

        pub(super) fn wake(&self) {
            if !self.started.load(Ordering::Acquire) {
                return;
            }
            {
                let mut g = self.state.0.lock();
                g.dirty_streams = true;
            }
            self.state.1.notify_all();
        }

        pub(super) fn shutdown(&mut self) {
            if !self.started.load(Ordering::Acquire) {
                return;
            }
            // Signal stop & kill `pactl subscribe` child so the reader thread unblocks immediately.
            let (muted_roots, legacy_muted): (Vec<(usize, u32)>, Vec<u32>) = {
                let mut g = self.state.0.lock();
                g.stop = true;
                let roots = g
                    .slots
                    .iter()
                    .enumerate()
                    .filter(|(_, s)| s.muted || s.pending_unmute)
                    .map(|(i, s)| (i, s.launch_pid))
                    .collect();
                let legacy = g
                    .legacy_muted_pids
                    .iter()
                    .chain(g.legacy_unmute_pids.iter())
                    .copied()
                    .collect();
                (roots, legacy)
            };
            self.state.1.notify_all();

            if let Some(mut child) = self.subscribe_child.lock().take() {
                let _ = child.kill();
                let _ = child.wait();
            }
            if let Some(h) = self.worker.take() {
                let _ = h.join();
            }
            if let Some(h) = self.sub_thread.take() {
                let _ = h.join();
            }

            // Unmute any streams we muted during the session before exiting.
            if !muted_roots.is_empty() || !legacy_muted.is_empty() {
                let host_pid = std::process::id();
                let streams = audio_map::list_sink_inputs();
                let mut pid_trees: Vec<HashSet<u32>> = Vec::new();
                for &(_, lpid) in &muted_roots {
                    if lpid != 0 {
                        pid_trees.push(process_tree_and_pgid(lpid));
                    }
                }
                for &lpid in &legacy_muted {
                    if lpid != 0 {
                        pid_trees.push(process_tree_and_pgid(lpid));
                    }
                }
                for si in &streams {
                    if !si.muted {
                        continue;
                    }
                    let tag_match = si.peerparty_session == Some(host_pid)
                        && si
                            .peerparty_slot
                            .is_some_and(|sl| muted_roots.iter().any(|(i, _)| *i == sl));
                    let pid_match = si
                        .process_id
                        .is_some_and(|p| pid_trees.iter().any(|t| t.contains(&p)));
                    if tag_match || pid_match {
                        let _ = Command::new("pactl")
                            .args(["set-sink-input-mute", &si.index.to_string(), "0"])
                            .stdin(Stdio::null())
                            .stdout(Stdio::null())
                            .stderr(Stdio::null())
                            .status();
                    }
                }
            }
            let saved_default_sink = self.state.0.lock().saved_default_sink.take();
            if let Some(orig) = saved_default_sink {
                let ok = Command::new("pactl")
                    .args(["set-default-sink", &orig])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .is_ok_and(|s| s.success());
                peerparty_rt::logging::shell_note(&format!(
                    "[audio-route] restored default sink to {:?} (ok={ok})",
                    orig
                ));
            }
            peerparty_rt::logging::shell_note(
                "[audio-route] worker & pactl subscribe shut down cleanly",
            );
        }
    }

    /// Classifies one line of `pactl subscribe` output into `(dirty_sinks, dirty_streams)`.
    fn classify_pactl_event(line: &str) -> (bool, bool) {
        let lower = line.to_ascii_lowercase();
        let is_sink_input = lower.contains("on sink-input")
            && (lower.contains("'new'") || lower.contains("'change'"));
        let is_sink = lower.contains("on sink ")
            && !lower.contains("on sink-input")
            && (lower.contains("'new'")
                || lower.contains("'change'")
                || lower.contains("'remove'"));
        let is_server = lower.contains("on server") && lower.contains("'change'");
        let is_card = lower.contains("on card")
            && (lower.contains("'new'")
                || lower.contains("'change'")
                || lower.contains("'remove'"));
        let dirty_sinks = is_sink || is_server || is_card;
        let dirty_streams = dirty_sinks || is_sink_input;
        (dirty_sinks, dirty_streams)
    }

    /// Whether the worker should fall back to periodic sink+stream polling when
    /// `pactl subscribe` is not currently connected.
    fn should_periodic_poll(subscribe_alive: bool, last_poll: Instant, now: Instant) -> bool {
        !subscribe_alive && now.duration_since(last_poll) >= Duration::from_secs(2)
    }

    /// Waits for `duration` unless `SharedState::stop` is set, ignoring unrelated
    /// `notify_all()` wakeups from `wake()` / UI actions and spurious condvar wakeups.
    /// Returns `true` when shutdown was requested.
    fn wait_backoff_or_stop(state: &(Mutex<SharedState>, Condvar), duration: Duration) -> bool {
        let deadline = Instant::now() + duration;
        let mut g = state.0.lock();
        loop {
            if g.stop {
                return true;
            }
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let (ng, _) = state
                .1
                .wait_timeout(g, deadline.saturating_duration_since(now));
            g = ng;
        }
    }

    fn subscribe_loop(
        state: Arc<(Mutex<SharedState>, Condvar)>,
        child_slot: Arc<Mutex<Option<Child>>>,
    ) {
        let mut logged_unavailable = false;
        let mut logged_disconnected = false;
        loop {
            if state.0.lock().stop {
                return;
            }
            let Ok(mut child) = Command::new("pactl")
                .args(["subscribe"])
                .env("LC_ALL", "C")
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
            else {
                if !logged_unavailable {
                    logged_unavailable = true;
                    peerparty_rt::logging::shell_note(
                        "[audio-route] pactl subscribe unavailable; using periodic polling",
                    );
                }
                {
                    let mut g = state.0.lock();
                    g.subscribe_alive = false;
                    if g.stop {
                        return;
                    }
                }
                if wait_backoff_or_stop(&state, Duration::from_secs(5)) {
                    return;
                }
                continue;
            };
            let Some(stdout) = child.stdout.take() else {
                let _ = child.kill();
                let _ = child.wait();
                return;
            };
            // Atomically check `stop` under `child_slot` so `shutdown()` can never miss `child`
            // and deadlock in `sub_thread.join()`.
            {
                let mut cg = child_slot.lock();
                let mut g = state.0.lock();
                if g.stop {
                    drop(g);
                    let _ = child.kill();
                    let _ = child.wait();
                    return;
                }
                g.subscribe_alive = true;
                g.dirty_sinks = true;
                g.dirty_streams = true;
                *cg = Some(child);
                state.1.notify_all();
            }
            let started = Instant::now();
            let reader = BufReader::new(stdout);
            for line in reader.lines().map_while(Result::ok) {
                logged_disconnected = false;
                let (is_sink, is_stream) = classify_pactl_event(&line);
                if !is_sink && !is_stream {
                    continue;
                }
                let mut g = state.0.lock();
                if g.stop {
                    break;
                }
                if is_sink {
                    g.dirty_sinks = true;
                }
                if is_stream {
                    g.dirty_streams = true;
                }
                state.1.notify_all();
            }
            if started.elapsed() >= Duration::from_secs(2) {
                logged_disconnected = false;
            }
            if let Some(mut c) = child_slot.lock().take() {
                let _ = c.kill();
                let _ = c.wait();
            }
            {
                let mut g = state.0.lock();
                g.subscribe_alive = false;
                if g.stop {
                    return;
                }
            }
            if !logged_disconnected {
                logged_disconnected = true;
                peerparty_rt::logging::shell_note(
                    "[audio-route] pactl subscribe disconnected; polling and retrying",
                );
            }
            if wait_backoff_or_stop(&state, Duration::from_secs(2)) {
                return;
            }
        }
    }

    fn worker_loop(state: Arc<(Mutex<SharedState>, Condvar)>) {
        let (lock, cv) = &*state;
        let mut last_sink_poll = Instant::now();
        loop {
            let (refresh_sinks, refresh_streams) = {
                let mut g = lock.lock();
                if g.stop {
                    return;
                }
                if !g.dirty_sinks && !g.dirty_streams {
                    let (ng, _) = cv.wait_timeout(g, Duration::from_secs(2));
                    g = ng;
                    if g.stop {
                        return;
                    }
                }
                if should_periodic_poll(g.subscribe_alive, last_sink_poll, Instant::now()) {
                    g.dirty_sinks = true;
                    g.dirty_streams = true;
                }
                let ds = g.dirty_sinks;
                let dr = g.dirty_streams || ds;
                g.dirty_sinks = false;
                g.dirty_streams = false;
                (ds, dr)
            };

            // Brief debounce (~150 ms) to coalesce bursts of PipeWire events.
            if refresh_sinks || refresh_streams {
                std::thread::sleep(Duration::from_millis(150));
                let mut g = lock.lock();
                if g.stop {
                    return;
                }
                let do_sinks = refresh_sinks || g.dirty_sinks;
                g.dirty_sinks = false;
                g.dirty_streams = false;
                drop(g);

                if do_sinks {
                    last_sink_poll = Instant::now();
                    let snap = audio_map::resolve_live_snapshot();
                    let sig = format!(
                        "{}|{}|{}",
                        snap.default_sink.as_deref().unwrap_or(""),
                        snap.sinks
                            .iter()
                            .map(|s| format!("{}:{}", s.name, s.active_port_available))
                            .collect::<Vec<_>>()
                            .join(","),
                        snap.routes
                            .iter()
                            .map(|r| format!(
                                "{}={}",
                                r.connector,
                                r.sink_name.as_deref().unwrap_or("")
                            ))
                            .collect::<Vec<_>>()
                            .join(",")
                    );
                    let mut g = lock.lock();
                    if g.stop {
                        return;
                    }
                    if sig != g.last_logged_sig {
                        g.last_logged_sig = sig;
                        for line in format_snapshot_diagnostics(&snap) {
                            peerparty_rt::logging::shell_note(&line);
                        }
                    }
                    g.snapshot = snap;
                }
                sync_streams_once(lock);
            }
        }
    }

    fn needs_mute_sync(
        slots: &[SlotState],
        legacy_muted: &HashSet<u32>,
        legacy_unmute: &HashSet<u32>,
    ) -> bool {
        slots.iter().any(|s| s.muted || s.pending_unmute)
            || !legacy_muted.is_empty()
            || !legacy_unmute.is_empty()
    }

    struct DesiredSink {
        target: Option<(u32, String)>,
        label: String,
        toast: Option<String>,
        pinned_available: bool,
    }

    fn explicit_slot_sink(st: &SlotState, snap: &LiveAudioSnapshot) -> Option<(u32, String)> {
        match &st.target {
            SlotAudioTarget::SystemDefault => None,
            SlotAudioTarget::FollowDisplay => st
                .monitor_name
                .as_deref()
                .and_then(|mon| {
                    snap.routes
                        .iter()
                        .find(|r| r.connector.eq_ignore_ascii_case(mon))
                })
                .and_then(|r| Some((r.sink_index?, r.sink_name.clone()?))),
            SlotAudioTarget::Sink(sink_name) => snap
                .sinks
                .iter()
                .find(|s| &s.name == sink_name && s.active_port_available)
                .map(|s| (s.index, s.name.clone())),
        }
    }

    /// Returns Player 1's sink name when multi-player routing assigns Player 1 and at least
    /// one other player to distinct sinks so hardware Volume +/- keys control Player 1.
    fn desired_p1_default_pin(
        slots_cfg: &[SlotState],
        snap: &LiveAudioSnapshot,
        any_routing_active: bool,
    ) -> Option<String> {
        if !any_routing_active || slots_cfg.len() < 2 {
            return None;
        }
        let (_, p1_sink) = explicit_slot_sink(&slots_cfg[0], snap)?;
        let other_distinct = slots_cfg
            .iter()
            .skip(1)
            .any(|st| explicit_slot_sink(st, snap).is_some_and(|(_, name)| name != p1_sink));
        other_distinct.then_some(p1_sink)
    }

    fn can_restore_default_sink(orig: &str, snap: &LiveAudioSnapshot) -> bool {
        snap.sinks
            .iter()
            .any(|s| s.name == orig && s.active_port_available)
    }

    fn resolve_desired_sinks(
        slots_cfg: &[SlotState],
        snap: &LiveAudioSnapshot,
    ) -> Vec<DesiredSink> {
        let default_sink_pair: Option<(u32, String)> = snap
            .default_sink
            .as_deref()
            .and_then(|def| {
                snap.sinks
                    .iter()
                    .find(|s| s.name == def && s.active_port_available)
            })
            .map(|s| (s.index, s.name.clone()));

        let mut desired = Vec::with_capacity(slots_cfg.len());
        for (i, st) in slots_cfg.iter().enumerate() {
            match &st.target {
                SlotAudioTarget::SystemDefault => {
                    let target = if st.restore_default {
                        default_sink_pair.clone()
                    } else {
                        None
                    };
                    desired.push(DesiredSink {
                        target,
                        label: "Default".into(),
                        toast: None,
                        pinned_available: false,
                    });
                }
                SlotAudioTarget::FollowDisplay => {
                    if let Some((idx, name)) = explicit_slot_sink(st, snap) {
                        let short = snap
                            .sinks
                            .iter()
                            .find(|s| s.index == idx)
                            .map(short_sink_label)
                            .unwrap_or_else(|| {
                                st.monitor_name.clone().unwrap_or_else(|| "Display".into())
                            });
                        desired.push(DesiredSink {
                            target: Some((idx, name)),
                            label: format!("Auto ({short})"),
                            toast: None,
                            pinned_available: false,
                        });
                    } else {
                        desired.push(DesiredSink {
                            target: None,
                            label: "Auto (Default)".into(),
                            toast: None,
                            pinned_available: false,
                        });
                    }
                }
                SlotAudioTarget::Sink(sink_name) => {
                    if let Some(s) = snap
                        .sinks
                        .iter()
                        .find(|s| &s.name == sink_name && s.active_port_available)
                    {
                        desired.push(DesiredSink {
                            target: Some((s.index, s.name.clone())),
                            label: short_sink_label(s),
                            toast: None,
                            pinned_available: true,
                        });
                    } else {
                        let toast = (!st.pinned_missing_notified)
                            .then(|| format!("Player {} audio fell back to System Default", i + 1));
                        desired.push(DesiredSink {
                            target: default_sink_pair.clone(),
                            label: "Default (Offline)".into(),
                            toast,
                            pinned_available: false,
                        });
                    }
                }
            }
        }
        desired
    }

    fn sync_streams_once(lock: &Mutex<SharedState>) {
        let (
            host_pid,
            slots_cfg,
            mut snap,
            legacy_muted,
            legacy_unmute,
            legacy_unmute_epochs,
            saved_default_sink,
        ) = {
            let g = lock.lock();
            if g.stop
                || (g.slots.is_empty()
                    && g.legacy_muted_pids.is_empty()
                    && g.legacy_unmute_pids.is_empty())
            {
                return;
            }
            (
                g.host_pid,
                g.slots.clone(),
                g.snapshot.clone(),
                g.legacy_muted_pids.clone(),
                g.legacy_unmute_pids.clone(),
                g.legacy_unmute_epochs.clone(),
                g.saved_default_sink.clone(),
            )
        };

        let any_routing_active = slots_cfg
            .iter()
            .any(|s| !matches!(s.target, SlotAudioTarget::SystemDefault) || s.restore_default);
        let any_mute_active = needs_mute_sync(&slots_cfg, &legacy_muted, &legacy_unmute);

        // When multi-player per-display routing assigns Player 1 and another player to
        // distinct sinks (e.g. P1 on built-in speakers, P2 on TV HDMI), point the system
        // default sink at Player 1's sink so hardware Volume +/- keys adjust Player 1.
        // Restore the original default sink as soon as split audio is no longer active
        // (before resolving `SystemDefault` restore targets so streams return to it).
        if let Some(p1_sink) = desired_p1_default_pin(&slots_cfg, &snap, any_routing_active) {
            if snap.default_sink.as_deref() != Some(p1_sink.as_str()) {
                let prev = snap.default_sink.clone();
                let ok = Command::new("pactl")
                    .args(["set-default-sink", &p1_sink])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .is_ok_and(|s| s.success());
                if ok {
                    {
                        let mut g = lock.lock();
                        if g.saved_default_sink.is_none() {
                            g.saved_default_sink = prev.clone();
                        }
                        g.snapshot.default_sink = Some(p1_sink.clone());
                    }
                    snap.default_sink = Some(p1_sink.clone());
                    peerparty_rt::logging::shell_note(&format!(
                        "[audio-route] set default sink to P1's sink {:?} (was {:?}) so hardware volume buttons control Player 1",
                        p1_sink,
                        prev.as_deref().unwrap_or("<none>")
                    ));
                }
            }
        } else if let Some(orig) = saved_default_sink {
            if can_restore_default_sink(&orig, &snap) {
                let ok = Command::new("pactl")
                    .args(["set-default-sink", &orig])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .is_ok_and(|s| s.success());
                if ok {
                    {
                        let mut g = lock.lock();
                        g.saved_default_sink = None;
                        g.snapshot.default_sink = Some(orig.clone());
                    }
                    snap.default_sink = Some(orig.clone());
                    peerparty_rt::logging::shell_note(&format!(
                        "[audio-route] restored default sink to {:?} (split audio no longer active)",
                        orig
                    ));
                }
            } else {
                lock.lock().saved_default_sink = None;
            }
        }

        let desired = resolve_desired_sinks(&slots_cfg, &snap);

        // Update cached labels & fallback toast.
        {
            let mut g = lock.lock();
            for (i, d) in desired.iter().enumerate() {
                if let Some(s) = g.slots.get_mut(i) {
                    s.resolved_label = d.label.clone();
                    if d.pinned_available {
                        s.pinned_missing_notified = false;
                    } else if let Some(msg) = &d.toast {
                        s.pinned_missing_notified = true;
                        g.pending_toast = Some(msg.clone());
                        peerparty_rt::logging::shell_note(&format!("[audio-route] {msg}"));
                    }
                }
            }
        }

        if !any_routing_active && !any_mute_active {
            return;
        }

        let streams = audio_map::list_sink_inputs();
        // Pre-build PID/PGID sets for slots as fallback when `peerparty.slot` isn't present.
        let slot_pid_sets: Vec<HashSet<u32>> = slots_cfg
            .iter()
            .map(|s| {
                if s.launch_pid != 0 {
                    process_tree_and_pgid(s.launch_pid)
                } else {
                    HashSet::new()
                }
            })
            .collect();
        let legacy_pid_set: HashSet<u32> = legacy_muted
            .iter()
            .flat_map(|&p| process_tree_and_pgid(p))
            .collect();
        let legacy_unmute_trees: Vec<(u32, HashSet<u32>)> = legacy_unmute
            .iter()
            .map(|&p| (p, process_tree_and_pgid(p)))
            .collect();
        let legacy_unmute_set: HashSet<u32> = legacy_unmute_trees
            .iter()
            .flat_map(|(_, tree)| tree.iter().copied())
            .collect();

        let mut matched_slots: HashSet<usize> = HashSet::new();
        let mut slot_mute_failed: HashSet<usize> = HashSet::new();
        let mut slot_move_failed: HashSet<usize> = HashSet::new();
        let mut legacy_unmute_failed: HashSet<u32> = HashSet::new();
        for si in &streams {
            let mut matched: Option<(usize, &'static str)> = None;
            if si.peerparty_session == Some(host_pid)
                && let Some(sl) = si.peerparty_slot
                && sl < slots_cfg.len()
            {
                matched = Some((sl, "tag"));
            }
            if matched.is_none()
                && let Some(pid) = si.process_id
            {
                for (sl, set) in slot_pid_sets.iter().enumerate() {
                    if set.contains(&pid) {
                        matched = Some((sl, "pgid/tree"));
                        break;
                    }
                }
            }

            if let Some((sl, how)) = matched {
                matched_slots.insert(sl);
                // 1. Apply mute if needed.
                let want_mute = slots_cfg[sl].muted;
                if si.muted != want_mute {
                    let flag = if want_mute { "1" } else { "0" };
                    let ok = Command::new("pactl")
                        .args(["set-sink-input-mute", &si.index.to_string(), flag])
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status()
                        .is_ok_and(|s| s.success());
                    if !ok {
                        slot_mute_failed.insert(sl);
                    }
                    peerparty_rt::logging::shell_note(&format!(
                        "[audio-route] mute P{} stream=#{} app={:?} match={how} mute={want_mute} ok={ok}",
                        sl + 1,
                        si.index,
                        si.app_name
                    ));
                }
                // 2. Move stream if a target sink is resolved and differs from current sink.
                if let Some((target_idx, target_name)) = &desired[sl].target
                    && si.sink_index != *target_idx
                {
                    let out = Command::new("pactl")
                        .args(["move-sink-input", &si.index.to_string(), target_name])
                        .stdin(Stdio::null())
                        .output();
                    let (ok, err) = match out {
                        Ok(o) => (
                            o.status.success(),
                            String::from_utf8_lossy(&o.stderr).trim().to_string(),
                        ),
                        Err(e) => (false, e.to_string()),
                    };
                    peerparty_rt::logging::shell_note(&format!(
                        "[audio-route] move P{} stream=#{} app={:?} pid={:?} match={how} sink {} -> {} ({target_name}) ok={ok}{}",
                        sl + 1,
                        si.index,
                        si.app_name,
                        si.process_id,
                        si.sink_index,
                        target_idx,
                        if err.is_empty() {
                            String::new()
                        } else {
                            format!(" err={err:?}")
                        }
                    ));
                    if ok {
                        let mut g = lock.lock();
                        g.last_stream_routes.insert(si.index, (sl, *target_idx));
                    } else {
                        slot_move_failed.insert(sl);
                    }
                } else if let Some((target_idx, target_name)) = &desired[sl].target {
                    // Log once when a stream is already on its target sink (e.g. via PULSE_SINK).
                    let mut g = lock.lock();
                    if g.last_stream_routes.get(&si.index) != Some(&(sl, *target_idx)) {
                        g.last_stream_routes.insert(si.index, (sl, *target_idx));
                        peerparty_rt::logging::shell_note(&format!(
                            "[audio-route] verified P{} stream=#{} app={:?} pid={:?} match={how} already on sink {} ({target_name})",
                            sl + 1,
                            si.index,
                            si.app_name,
                            si.process_id,
                            target_idx
                        ));
                    }
                }
            } else if !legacy_pid_set.is_empty()
                && si.process_id.is_some_and(|p| legacy_pid_set.contains(&p))
                && !si.muted
            {
                let _ = Command::new("pactl")
                    .args(["set-sink-input-mute", &si.index.to_string(), "1"])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            } else if !legacy_unmute_set.is_empty()
                && si
                    .process_id
                    .is_some_and(|p| legacy_unmute_set.contains(&p))
                && si.muted
            {
                let ok = Command::new("pactl")
                    .args(["set-sink-input-mute", &si.index.to_string(), "0"])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .is_ok_and(|s| s.success());
                if !ok && let Some(p) = si.process_id {
                    for (root_pid, tree) in &legacy_unmute_trees {
                        if tree.contains(&p) {
                            legacy_unmute_failed.insert(*root_pid);
                        }
                    }
                }
            }
        }

        // Clear one-shot unmute / restore-default flags only after all streams for a slot
        // have been processed without error (and without clobbering concurrent mutations).
        {
            let mut g = lock.lock();
            for (sl, cfg) in slots_cfg.iter().enumerate() {
                if let Some(s) = g.slots.get_mut(sl) {
                    if matched_slots.contains(&sl) {
                        s.ever_matched = true;
                        if cfg.restore_default
                            && matches!(s.target, SlotAudioTarget::SystemDefault)
                            && !slot_move_failed.contains(&sl)
                        {
                            s.restore_default = false;
                        }
                    }
                    if cfg.pending_unmute && !s.muted && !slot_mute_failed.contains(&sl) {
                        s.pending_unmute = false;
                    }
                }
            }
            for pid in &legacy_unmute {
                if !legacy_unmute_failed.contains(pid)
                    && !g.legacy_muted_pids.contains(pid)
                    && g.legacy_unmute_epochs.get(pid) == legacy_unmute_epochs.get(pid)
                {
                    g.legacy_unmute_pids.remove(pid);
                    g.legacy_unmute_epochs.remove(pid);
                }
            }
        }

        // Throttled diagnostic dump only if a slot has been running >= 10 s with routing
        // active and has never matched a stream yet (avoids startup/shutdown log noise).
        if any_routing_active && !streams.is_empty() {
            let missing_any = slots_cfg.iter().enumerate().any(|(i, s)| {
                s.launch_pid != 0
                    && !s.ever_matched
                    && s.registered_at
                        .is_some_and(|t| t.elapsed() >= Duration::from_secs(10))
                    && desired[i].target.is_some()
                    && !matched_slots.contains(&i)
            });
            if missing_any {
                let mut g = lock.lock();
                let due = g.unmatched_log_count < 3
                    && g.last_unmatched_log
                        .is_none_or(|t| t.elapsed() >= Duration::from_secs(10));
                if due {
                    g.unmatched_log_count += 1;
                    g.last_unmatched_log = Some(Instant::now());
                    drop(g);
                    log_unmatched_streams(&streams, host_pid);
                }
            }
        }
    }

    fn log_unmatched_streams(streams: &[SinkInput], host_pid: u32) {
        peerparty_rt::logging::shell_note(&format!(
            "[audio-route] diagnostic: {} active sink-inputs (host_pid={host_pid}):",
            streams.len()
        ));
        for si in streams {
            peerparty_rt::logging::shell_note(&format!(
                "[audio-route]   stream #{}: sink={} app={:?} pid={:?} pp_session={:?} pp_slot={:?} muted={}",
                si.index,
                si.sink_index,
                si.app_name,
                si.process_id,
                si.peerparty_session,
                si.peerparty_slot,
                si.muted
            ));
        }
    }

    /// Collects `root_pid`, every descendant in `/proc/<pid>/task/*/children`, and every
    /// process sharing process group `root_pid` (since `spawn_slot` sets `process_group(0)`).
    fn process_tree_and_pgid(root_pid: u32) -> HashSet<u32> {
        let mut seen = HashSet::new();
        let mut stack = vec![root_pid];
        while let Some(pid) = stack.pop() {
            if !seen.insert(pid) || seen.len() > 256 {
                continue;
            }
            let tasks = format!("/proc/{pid}/task");
            let Ok(rd) = std::fs::read_dir(&tasks) else {
                continue;
            };
            for entry in rd.flatten() {
                let children = entry.path().join("children");
                if let Ok(text) = std::fs::read_to_string(&children) {
                    for tok in text.split_whitespace() {
                        if let Ok(child) = tok.parse::<u32>() {
                            stack.push(child);
                        }
                    }
                }
            }
        }
        // Also scan `/proc/*/stat` for PGID == root_pid to catch reparented Wine/Proton helpers.
        if let Ok(rd) = std::fs::read_dir("/proc") {
            for entry in rd.flatten() {
                let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
                    continue;
                };
                if seen.contains(&pid) || seen.len() > 512 {
                    continue;
                }
                if let Ok(stat) = std::fs::read_to_string(entry.path().join("stat"))
                    && let Some((_, after_comm)) = stat.rsplit_once(')')
                {
                    let mut fields = after_comm.split_whitespace();
                    // fields: 0=state, 1=ppid, 2=pgrp
                    if let Some(pgrp) = fields.nth(2).and_then(|s| s.parse::<u32>().ok())
                        && pgrp == root_pid
                    {
                        seen.insert(pid);
                    }
                }
            }
        }
        seen
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::audio::AudioMixer;

        #[test]
        fn unix_unmute_and_follow_pid_keep_stream_sync_active() {
            let mut m = AudioMixer::new();
            // Mute and then unmute the sole slot with SystemDefault target:
            // pending_unmute must stay set so sync_streams_once does not skip unmuting.
            assert!(m.toggle_slot(0, 0));
            assert!(m.is_slot_muted(0, 0));
            assert!(!m.toggle_slot(0, 0));
            assert!(!m.is_slot_muted(0, 0));
            {
                let g = m.router.state.0.lock();
                assert!(g.slots[0].pending_unmute);
                assert!(needs_mute_sync(
                    &g.slots,
                    &g.legacy_muted_pids,
                    &g.legacy_unmute_pids
                ));
            }

            // Legacy PID handoff via follow_pid must migrate legacy_muted_pids,
            // and unmuting must record legacy_unmute_pids so sync_streams_once unmutes it.
            let old_pid = 0x7FFF_FFFD;
            let new_pid = 0x7FFF_FFFC;
            m.set_muted(old_pid, true);
            m.follow_pid(old_pid, new_pid);
            {
                let g = m.router.state.0.lock();
                assert!(!g.legacy_muted_pids.contains(&old_pid));
                assert!(g.legacy_muted_pids.contains(&new_pid));
            }
            m.set_muted(new_pid, false);
            {
                let g = m.router.state.0.lock();
                assert!(!g.legacy_muted_pids.contains(&new_pid));
                assert!(g.legacy_unmute_pids.contains(&new_pid));
                assert!(needs_mute_sync(
                    &g.slots,
                    &g.legacy_muted_pids,
                    &g.legacy_unmute_pids
                ));
            }
        }

        #[test]
        fn p1_default_pin_drops_when_split_routing_disabled_and_offline_sink_falls_back_to_default()
        {
            use crate::linux_audio_map::{AudioSink, DisplayAudioRoute};

            let snap = LiveAudioSnapshot {
                default_sink: Some("tv-hdmi".into()),
                sinks: vec![
                    AudioSink {
                        index: 1,
                        name: "deck-speakers".into(),
                        description: "Built-in Speakers".into(),
                        active_port_available: true,
                        ..AudioSink::default()
                    },
                    AudioSink {
                        index: 2,
                        name: "tv-hdmi".into(),
                        description: "HDMI TV".into(),
                        active_port_available: true,
                        ..AudioSink::default()
                    },
                    AudioSink {
                        index: 3,
                        name: "bt-headset".into(),
                        description: "BT Headset".into(),
                        active_port_available: false,
                        ..AudioSink::default()
                    },
                ],
                routes: vec![
                    DisplayAudioRoute {
                        connector: "eDP-1".into(),
                        sink_name: Some("deck-speakers".into()),
                        sink_index: Some(1),
                        ..DisplayAudioRoute::default()
                    },
                    DisplayAudioRoute {
                        connector: "DP-1".into(),
                        sink_name: Some("tv-hdmi".into()),
                        sink_index: Some(2),
                        ..DisplayAudioRoute::default()
                    },
                ],
                ..LiveAudioSnapshot::default()
            };

            let split_slots = vec![
                SlotState {
                    monitor_name: Some("eDP-1".into()),
                    target: SlotAudioTarget::FollowDisplay,
                    ..SlotState::default()
                },
                SlotState {
                    monitor_name: Some("DP-1".into()),
                    target: SlotAudioTarget::FollowDisplay,
                    ..SlotState::default()
                },
            ];
            assert_eq!(
                desired_p1_default_pin(&split_slots, &snap, true).as_deref(),
                Some("deck-speakers")
            );

            // Disabling per-display sets slots to SystemDefault with restore_default=true;
            // P1 pin must clear so the original default sink is restored before moving streams.
            let restored_slots = vec![
                SlotState {
                    target: SlotAudioTarget::SystemDefault,
                    restore_default: true,
                    ..SlotState::default()
                },
                SlotState {
                    target: SlotAudioTarget::SystemDefault,
                    restore_default: true,
                    ..SlotState::default()
                },
            ];
            assert_eq!(desired_p1_default_pin(&restored_slots, &snap, true), None);
            let restored_desired = resolve_desired_sinks(&restored_slots, &snap);
            assert_eq!(restored_desired[0].target, Some((2, "tv-hdmi".into())));
            assert_eq!(restored_desired[1].target, Some((2, "tv-hdmi".into())));

            // An offline pinned sink must actively target the system default sink so streams
            // move off an unavailable port, and mark pinned_available=false with a fallback toast.
            let offline_slots = vec![SlotState {
                target: SlotAudioTarget::Sink("bt-headset".into()),
                ..SlotState::default()
            }];
            let offline_desired = resolve_desired_sinks(&offline_slots, &snap);
            assert_eq!(offline_desired[0].target, Some((2, "tv-hdmi".into())));
            assert_eq!(offline_desired[0].label, "Default (Offline)");
            assert!(offline_desired[0].toast.is_some());
            assert!(!offline_desired[0].pinned_available);

            // Once the pinned sink is available again, pinned_available=true lets the caller
            // re-arm disconnect notifications.
            let mut online_snap = snap.clone();
            online_snap.sinks[2].active_port_available = true;
            let online_desired = resolve_desired_sinks(&offline_slots, &online_snap);
            assert_eq!(online_desired[0].target, Some((3, "bt-headset".into())));
            assert!(online_desired[0].toast.is_none());
            assert!(online_desired[0].pinned_available);

            // Restoring a saved default sink must require an available port (not an unplugged
            // sink node that still appears in `pactl list sinks` as unavailable).
            assert!(can_restore_default_sink("tv-hdmi", &snap));
            assert!(!can_restore_default_sink("bt-headset", &snap));
            assert!(!can_restore_default_sink("missing-sink", &snap));

            // When the system default sink is itself unavailable (including when it is the
            // same sink as an offline pinned target), fallback must not route back to it.
            let mut offline_default_snap = snap;
            offline_default_snap.default_sink = Some("bt-headset".into());
            let offline_default_desired =
                resolve_desired_sinks(&offline_slots, &offline_default_snap);
            assert_eq!(offline_default_desired[0].target, None);
            assert_eq!(offline_default_desired[0].label, "Default (Offline)");
            assert!(offline_default_desired[0].toast.is_some());
            assert!(!offline_default_desired[0].pinned_available);
        }

        #[test]
        fn pactl_event_classification_and_periodic_fallback_polling() {
            assert_eq!(
                classify_pactl_event("Event 'new' on sink-input #42"),
                (false, true)
            );
            assert_eq!(
                classify_pactl_event("Event 'remove' on sink-input #42"),
                (false, false)
            );
            assert_eq!(
                classify_pactl_event("Event 'new' on sink #43"),
                (true, true)
            );
            assert_eq!(
                classify_pactl_event("Event 'remove' on sink #43"),
                (true, true)
            );
            assert_eq!(
                classify_pactl_event("Event 'change' on server #0"),
                (true, true)
            );
            assert_eq!(
                classify_pactl_event("Event 'change' on card #12"),
                (true, true)
            );
            assert_eq!(
                classify_pactl_event("Event 'new' on client #7"),
                (false, false)
            );

            let base = Instant::now();
            assert!(!should_periodic_poll(
                true,
                base,
                base + Duration::from_secs(10)
            ));
            assert!(!should_periodic_poll(
                false,
                base,
                base + Duration::from_secs(1)
            ));
            assert!(should_periodic_poll(
                false,
                base,
                base + Duration::from_secs(2)
            ));
        }

        #[test]
        fn subscribe_backoff_ignores_unrelated_wakeups_and_wakes_on_stop() {
            let state = Arc::new((Mutex::new(SharedState::default()), Condvar::new()));

            // Unrelated notify_all() wakeups (e.g. periodic wake() / UI actions) must not cut
            // the reconnect backoff short.
            let st_wake = Arc::clone(&state);
            let waker = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(15));
                st_wake.1.notify_all();
            });
            let t0 = Instant::now();
            assert!(!wait_backoff_or_stop(&state, Duration::from_millis(75)));
            let _ = waker.join();
            assert!(t0.elapsed() >= Duration::from_millis(60));

            // Setting stop + notify_all() must wake immediately without waiting out the backoff.
            let st_stop = Arc::clone(&state);
            let stopper = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(15));
                st_stop.0.lock().stop = true;
                st_stop.1.notify_all();
            });
            let t1 = Instant::now();
            assert!(wait_backoff_or_stop(&state, Duration::from_secs(5)));
            let _ = stopper.join();
            assert!(t1.elapsed() < Duration::from_secs(1));
        }
    }
}

/// Serializes Windows WASAPI mute passes so a background `refresh()` pass can never
/// pile up threads or overwrite a subsequent synchronous unmute / `Drop` cleanup.
#[cfg(any(windows, test))]
struct AsyncMuteGate {
    generation: std::sync::atomic::AtomicU64,
    in_flight: std::sync::atomic::AtomicBool,
    lock: peerparty_base::sync::Mutex<()>,
}

#[cfg(any(windows, test))]
impl AsyncMuteGate {
    const fn new() -> Self {
        Self {
            generation: std::sync::atomic::AtomicU64::new(0),
            in_flight: std::sync::atomic::AtomicBool::new(false),
            lock: peerparty_base::sync::Mutex::new(()),
        }
    }

    fn run_sync<R>(&self, f: impl FnOnce() -> R) -> R {
        self.generation
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        let _guard = self.lock.lock();
        f()
    }

    fn try_begin_async(&self) -> Option<u64> {
        if self
            .in_flight
            .swap(true, std::sync::atomic::Ordering::AcqRel)
        {
            return None;
        }
        Some(self.generation.load(std::sync::atomic::Ordering::Acquire))
    }

    fn end_async(&self) {
        self.in_flight
            .store(false, std::sync::atomic::Ordering::Release);
    }

    fn is_current(&self, expected_gen: u64) -> bool {
        self.generation.load(std::sync::atomic::Ordering::Acquire) == expected_gen
    }

    fn run_async_if_current(&self, expected_gen: u64, f: impl FnOnce()) -> bool {
        let _guard = self.lock.lock();
        if !self.is_current(expected_gen) {
            return false;
        }
        f();
        true
    }
}

#[cfg(windows)]
mod win {
    use std::sync::OnceLock;

    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
    };

    macro_rules! vcall {
        ($obj:expr, $slot:expr, fn($($t:ty),*) -> $r:ty $(, $arg:expr)* $(,)?) => {{
            let obj = $obj as usize;
            let vt = unsafe { *(obj as *const *const usize) };
            let f: unsafe extern "system" fn(usize $(, $t)*) -> $r = unsafe { std::mem::transmute(*vt.add($slot)) };
            unsafe { f(obj $(, $arg)*) }
        }};
    }

    use peerparty_rt::os::windows::{Guid, com_release as release};

    const CLSID_MM_DEVICE_ENUMERATOR: Guid = Guid(
        0xBCDE0395,
        0xE52F,
        0x467C,
        [0x8E, 0x3D, 0xC4, 0x57, 0x92, 0x91, 0x69, 0x2E],
    );
    const IID_IMM_DEVICE_ENUMERATOR: Guid = Guid(
        0xA95664D2,
        0x9614,
        0x4F35,
        [0xA7, 0x46, 0xDE, 0x8D, 0xB6, 0x36, 0x17, 0xE6],
    );
    const IID_IAUDIO_SESSION_MANAGER2: Guid = Guid(
        0x77AA99A0,
        0x1BD6,
        0x484F,
        [0x8B, 0xC7, 0x2C, 0x65, 0x4C, 0x9A, 0x9B, 0x6F],
    );
    const IID_IAUDIO_SESSION_CONTROL2: Guid = Guid(
        0xBFB7FF88,
        0x7239,
        0x4FC9,
        [0x8F, 0xA2, 0x07, 0xC9, 0x50, 0xBE, 0x9C, 0x6D],
    );
    const IID_ISIMPLE_AUDIO_VOLUME: Guid = Guid(
        0x87CE5498,
        0x68D6,
        0x44E5,
        [0x92, 0x15, 0x6D, 0xA4, 0x7E, 0xF8, 0x83, 0xD8],
    );

    struct Ole32 {
        co_init: unsafe extern "system" fn(usize, u32) -> i32,
        co_uninit: unsafe extern "system" fn(),
        co_create:
            unsafe extern "system" fn(*const Guid, usize, u32, *const Guid, *mut usize) -> i32,
    }

    fn ole32() -> Option<&'static Ole32> {
        static OLE: OnceLock<Option<Ole32>> = OnceLock::new();
        OLE.get_or_init(|| {
            let name: Vec<u16> = "ole32.dll".encode_utf16().chain(Some(0)).collect();
            let m = unsafe {
                LoadLibraryExW(
                    name.as_ptr(),
                    std::ptr::null_mut(),
                    LOAD_LIBRARY_SEARCH_SYSTEM32,
                )
            };
            if m.is_null() {
                return None;
            }
            let get = |f: &std::ffi::CStr| unsafe { GetProcAddress(m, f.as_ptr().cast()) };
            let (init, uninit, create) = (
                get(c"CoInitializeEx")?,
                get(c"CoUninitialize")?,
                get(c"CoCreateInstance")?,
            );
            unsafe {
                Some(Ole32 {
                    co_init: std::mem::transmute(init),
                    co_uninit: std::mem::transmute(uninit),
                    co_create: std::mem::transmute(create),
                })
            }
        })
        .as_ref()
    }

    fn query(obj: usize, iid: &Guid) -> usize {
        let mut out = 0usize;
        if obj == 0 || vcall!(obj, 0, fn(*const Guid, *mut usize) -> i32, iid, &mut out) < 0 {
            0
        } else {
            out
        }
    }

    static MUTE_GATE: super::AsyncMuteGate = super::AsyncMuteGate::new();

    /// Sets mute on every active WASAPI render session belonging to `pid`.
    pub(super) fn apply_pid_mute(pid: u32, mute: bool) {
        apply_pids_mute_sync(&[pid], mute);
    }

    /// Synchronously sets mute on every active WASAPI render session belonging to any PID
    /// in `pids`, preempting any in-flight background `refresh()` pass.
    pub(super) fn apply_pids_mute_sync(pids: &[u32], mute: bool) {
        if pids.is_empty() {
            return;
        }
        MUTE_GATE.run_sync(|| apply_pids_mute(pids, mute, None));
    }

    /// Runs a batched WASAPI mute pass off the main host thread so periodic refreshes
    /// never stall the 60 Hz / 1000 Hz compositor input loop, while coalescing concurrent
    /// refreshes and aborting if a synchronous mute/unmute supersedes it.
    pub(super) fn apply_pids_mute_async(pids: Vec<u32>, mute: bool) {
        if pids.is_empty() {
            return;
        }
        let Some(expected_gen) = MUTE_GATE.try_begin_async() else {
            return;
        };
        let spawned = std::thread::Builder::new()
            .name("peerparty-audio-mute".into())
            .spawn(move || {
                struct Reset;
                impl Drop for Reset {
                    fn drop(&mut self) {
                        MUTE_GATE.end_async();
                    }
                }
                let _reset = Reset;
                MUTE_GATE.run_async_if_current(expected_gen, || {
                    apply_pids_mute(&pids, mute, Some(expected_gen));
                });
            });
        if spawned.is_err() {
            MUTE_GATE.end_async();
        }
    }

    fn apply_device_mute(device: usize, pids: &[u32], mute: bool, expected_gen: Option<u64>) {
        let mut mgr = 0usize;
        // IMMDevice::Activate (slot 3).
        if vcall!(
            device,
            3,
            fn(*const Guid, u32, usize, *mut usize) -> i32,
            &IID_IAUDIO_SESSION_MANAGER2,
            0x17,
            0,
            &mut mgr
        ) >= 0
            && mgr != 0
        {
            let mut list = 0usize;
            // IAudioSessionManager2::GetSessionEnumerator (slot 5).
            if vcall!(mgr, 5, fn(*mut usize) -> i32, &mut list) >= 0 && list != 0 {
                let mut count = 0i32;
                // IAudioSessionEnumerator::GetCount (slot 3).
                if vcall!(list, 3, fn(*mut i32) -> i32, &mut count) >= 0 {
                    for i in 0..count.max(0) {
                        if expected_gen.is_some_and(|g| !MUTE_GATE.is_current(g)) {
                            break;
                        }
                        let mut ctl = 0usize;
                        // IAudioSessionEnumerator::GetSession (slot 4).
                        if vcall!(list, 4, fn(i32, *mut usize) -> i32, i, &mut ctl) < 0 || ctl == 0
                        {
                            continue;
                        }
                        let ctl2 = query(ctl, &IID_IAUDIO_SESSION_CONTROL2);
                        if ctl2 != 0 {
                            let mut spid = 0u32;
                            // IAudioSessionControl2::GetProcessId (slot 14).
                            if vcall!(ctl2, 14, fn(*mut u32) -> i32, &mut spid) >= 0
                                && pids.contains(&spid)
                            {
                                let vol = query(ctl, &IID_ISIMPLE_AUDIO_VOLUME);
                                if vol != 0 {
                                    if expected_gen.is_none_or(|g| MUTE_GATE.is_current(g)) {
                                        // ISimpleAudioVolume::SetMute (slot 5).
                                        vcall!(
                                            vol,
                                            5,
                                            fn(i32, *const Guid) -> i32,
                                            i32::from(mute),
                                            std::ptr::null()
                                        );
                                    }
                                    // SAFETY: `vol` is a non-null owned `ISimpleAudioVolume` returned by `QueryInterface` above.
                                    unsafe { release(vol) };
                                }
                            }
                            // SAFETY: `ctl2` is a non-null owned `IAudioSessionControl2` returned by `QueryInterface` above.
                            unsafe { release(ctl2) };
                        }
                        // SAFETY: `ctl` is a non-null owned `IAudioSessionControl` returned by `GetSession` above.
                        unsafe { release(ctl) };
                    }
                }
                // SAFETY: `list` is a non-null owned `IAudioSessionEnumerator` returned by `GetSessionEnumerator` above.
                unsafe { release(list) };
            }
            // SAFETY: `mgr` is a non-null owned `IAudioSessionManager2` returned by `Activate` above.
            unsafe { release(mgr) };
        }
    }

    /// Sets mute on every active WASAPI render session belonging to any PID in `pids`
    /// across all active render endpoints in a single COM / `IMMDeviceEnumerator` pass.
    fn apply_pids_mute(pids: &[u32], mute: bool, expected_gen: Option<u64>) {
        if pids.is_empty() {
            return;
        }
        let Some(ole) = ole32() else { return };
        // COINIT_MULTITHREADED = 0. RPC_E_CHANGED_MODE means COM is already initialized
        // in STA on this thread, which is fine; only uninitialize if we succeeded here.
        let init_hr = unsafe { (ole.co_init)(0, 0) };
        let did_init = init_hr == 0 || init_hr == 1;
        // CLSCTX_ALL = 0x17
        let mut enumerator = 0usize;
        if unsafe {
            (ole.co_create)(
                &CLSID_MM_DEVICE_ENUMERATOR,
                0,
                0x17,
                &IID_IMM_DEVICE_ENUMERATOR,
                &mut enumerator,
            )
        } >= 0
            && enumerator != 0
        {
            let mut collection = 0usize;
            // IMMDeviceEnumerator::EnumAudioEndpoints (slot 3): eRender=0, DEVICE_STATE_ACTIVE=1.
            if vcall!(
                enumerator,
                3,
                fn(u32, u32, *mut usize) -> i32,
                0,
                1,
                &mut collection
            ) >= 0
                && collection != 0
            {
                let mut dev_count = 0u32;
                // IMMDeviceCollection::GetCount (slot 3).
                if vcall!(collection, 3, fn(*mut u32) -> i32, &mut dev_count) >= 0 {
                    for di in 0..dev_count {
                        if expected_gen.is_some_and(|g| !MUTE_GATE.is_current(g)) {
                            break;
                        }
                        let mut device = 0usize;
                        // IMMDeviceCollection::Item (slot 4).
                        if vcall!(collection, 4, fn(u32, *mut usize) -> i32, di, &mut device) >= 0
                            && device != 0
                        {
                            apply_device_mute(device, pids, mute, expected_gen);
                            // SAFETY: `device` is a non-null owned `IMMDevice` returned by `Item` above.
                            unsafe { release(device) };
                        }
                    }
                }
                // SAFETY: `collection` is a non-null owned `IMMDeviceCollection` returned by `EnumAudioEndpoints` above.
                unsafe { release(collection) };
            }
            // SAFETY: `enumerator` is a non-null owned `IMMDeviceEnumerator` returned by `CoCreateInstance` above.
            unsafe { release(enumerator) };
        }
        if did_init {
            unsafe { (ole.co_uninit)() };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixer_tracks_mute_and_pid_handoff() {
        let mut m = AudioMixer::new();
        assert!(!m.is_muted(0));
        assert!(!m.toggle(0));
        // Use a non-existent dummy PID so toggling touches no real system audio session.
        let dummy = 0x7FFF_FFFE;
        assert!(m.toggle(dummy));
        assert!(m.is_muted(dummy));
        m.follow_pid(dummy, dummy - 1);
        assert!(!m.is_muted(dummy));
        assert!(m.is_muted(dummy - 1));
        assert!(!m.toggle(dummy - 1));
        assert!(!m.is_muted(dummy - 1));
    }

    #[test]
    fn slot_audio_target_tokens_round_trip() {
        assert_eq!(
            SlotAudioTarget::from_token("", true),
            SlotAudioTarget::FollowDisplay
        );
        assert_eq!(
            SlotAudioTarget::from_token("", false),
            SlotAudioTarget::SystemDefault
        );
        assert_eq!(
            SlotAudioTarget::from_token("default", true),
            SlotAudioTarget::SystemDefault
        );
        assert_eq!(
            SlotAudioTarget::from_token("display", false),
            SlotAudioTarget::FollowDisplay
        );
        assert_eq!(
            SlotAudioTarget::from_token("bluez_output.AA_BB", false),
            SlotAudioTarget::Sink("bluez_output.AA_BB".into())
        );
    }

    #[test]
    fn pactl_parser_matches_sink_inputs_by_process_tree_pid() {
        let sample = "Sink Input #42\n\tDriver: PipeWire\n\tProperties:\n\t\tapplication.process.id = \"1024\"\nSink Input #43\n\tProperties:\n\t\tapplication.process.id = \"2048\"\n";
        let pids: HashSet<u32> = [1000, 1024].into_iter().collect();
        assert_eq!(parse_pactl_sink_inputs(sample, &pids), vec![42]);
    }

    #[test]
    fn async_mute_gate_coalesces_refreshes_and_cancels_stale_pass_on_sync_unmute() {
        let gate = AsyncMuteGate::new();

        // Only one async refresh may be in flight at a time.
        let gen0 = gate.try_begin_async().expect("first async claim succeeds");
        assert!(gate.try_begin_async().is_none());
        assert!(gate.is_current(gen0));

        // A synchronous mute/unmute bumps generation and invalidates the in-flight refresh.
        gate.run_sync(|| {});
        assert!(!gate.is_current(gen0));
        let mut stale_ran = false;
        assert!(!gate.run_async_if_current(gen0, || stale_ran = true));
        assert!(!stale_ran);
        gate.end_async();

        // A fresh async refresh after the sync operation runs normally.
        let gen1 = gate.try_begin_async().expect("new async claim succeeds");
        let mut fresh_ran = false;
        assert!(gate.run_async_if_current(gen1, || fresh_ran = true));
        assert!(fresh_ran);
        gate.end_async();
    }
}
