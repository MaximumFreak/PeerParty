//! Unix PipeWire / PulseAudio background audio router and `pactl subscribe` loop.

use peerparty_base::sync::{Condvar, Mutex};
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::linux_audio_map::{
    self as audio_map, LiveAudioSnapshot, contains_ascii_ci, format_snapshot_diagnostics,
    short_sink_label,
};

use super::{AudioSinkOption, SlotAudioTarget};

#[path = "unix_sync.rs"]
mod sync;
#[cfg(test)]
#[path = "unix_tests.rs"]
mod tests;

use sync::sync_streams_once;

#[derive(Clone, Debug, Default)]
pub(super) struct SlotState {
    pub(super) launch_pid: u32,
    pub(super) monitor_name: Option<String>,
    pub(super) target: SlotAudioTarget,
    pub(super) muted: bool,
    /// Set when transitioning `muted: true -> false` so `sync_streams_once` does not
    /// return early when no other slot is muted or routed.
    pub(super) pending_unmute: bool,
    pub(super) resolved_label: String,
    pub(super) pinned_missing_notified: bool,
    /// Set when switching back to `SystemDefault` mid-session so streams previously
    /// routed to another sink move back to the system default sink immediately.
    pub(super) restore_default: bool,
    /// When `launch_pid` was registered, used to avoid noisy unmatched-stream logs
    /// before the game finishes initializing audio.
    pub(super) registered_at: Option<Instant>,
    /// True once at least one PipeWire stream has been matched to this slot.
    pub(super) ever_matched: bool,
}

pub(super) struct SharedState {
    pub(super) host_pid: u32,
    pub(super) per_display: bool,
    pub(super) slots: Vec<SlotState>,
    pub(super) legacy_muted_pids: HashSet<u32>,
    pub(super) legacy_unmute_pids: HashSet<u32>,
    /// Monotonic generation per PID in `legacy_unmute_pids` so a finished
    /// `sync_streams_once` pass does not clear a newer concurrent unmute request.
    pub(super) legacy_unmute_epochs: HashMap<u32, u64>,
    pub(super) next_legacy_unmute_epoch: u64,
    pub(super) snapshot: LiveAudioSnapshot,
    pub(super) last_logged_sig: String,
    /// Remembered `(stream_id -> (slot, sink_index))` so we log transitions once.
    pub(super) last_stream_routes: HashMap<u32, (usize, u32)>,
    /// Original system default sink captured before temporarily setting the default sink
    /// to Player 1's sink during split-audio sessions so hardware volume buttons control P1.
    pub(super) saved_default_sink: Option<String>,
    /// Throttled unmatched-stream diagnostic counter.
    pub(super) unmatched_log_count: u8,
    pub(super) last_unmatched_log: Option<Instant>,
    pub(super) pending_toast: Option<String>,
    pub(super) subscribe_alive: bool,
    pub(super) dirty_sinks: bool,
    pub(super) dirty_streams: bool,
    pub(super) stop: bool,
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

pub(super) const PACTL_TIMEOUT: Duration = Duration::from_secs(2);

/// Runs `cmd` with null stdio and kills + reaps it if it does not exit within `timeout`.
pub(super) fn run_cmd_with_timeout(
    cmd: &mut Command,
    timeout: Duration,
) -> Option<std::process::ExitStatus> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status),
            Ok(None) => {
                let now = Instant::now();
                if now >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(
                    Duration::from_millis(10).min(deadline.saturating_duration_since(now)),
                );
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

/// Reads `/proc/<pid>/stat` fields `(ppid, pgrp, starttime)`.
fn proc_stat_fields(pid: u32) -> Option<(u32, u32, u64)> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let (_, after_comm) = stat.rsplit_once(')')?;
    let mut fields = after_comm.split_whitespace();
    // fields: 0=state, 1=ppid, 2=pgrp, ..., 19=starttime (field 22)
    let ppid = fields.nth(1)?.parse::<u32>().ok()?;
    let pgrp = fields.next()?.parse::<u32>().ok()?;
    let starttime = fields.nth(16)?.parse::<u64>().ok()?;
    Some((ppid, pgrp, starttime))
}

/// Reads `/proc/<pid>/stat` field 22 (`starttime`) to guard against PID/PGID reuse.
fn proc_starttime(pid: u32) -> Option<u64> {
    proc_stat_fields(pid).map(|(_, _, st)| st)
}

pub(in crate::audio) struct UnixAudioRouter {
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

    pub(in crate::audio) fn configure(&mut self, per_display: bool, targets: Vec<SlotAudioTarget>) {
        {
            let mut g = self.state.0.lock();
            g.per_display = per_display;
            if g.slots.len() < targets.len() {
                g.slots.resize_with(targets.len(), SlotState::default);
            }
            for (slot, t) in g.slots.iter_mut().zip(targets) {
                slot.target = t;
            }
            g.dirty_sinks = true;
            g.dirty_streams = true;
        }
        self.ensure_started();
        self.state.1.notify_all();
    }

    pub(in crate::audio) fn register_slot(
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
            if let Some(st) = g.slots.get_mut(slot) {
                st.launch_pid = launch_pid;
                st.monitor_name = monitor_name;
                st.registered_at = Some(Instant::now());
                st.ever_matched = false;
            }
            g.dirty_streams = true;
        }
        self.ensure_started();
        self.state.1.notify_all();
    }

    pub(in crate::audio) fn update_slot_monitors(&mut self, monitors: Vec<Option<String>>) {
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
            for (st, mon) in g.slots.iter_mut().zip(monitors) {
                if st.monitor_name != mon {
                    st.monitor_name = mon;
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

    pub(in crate::audio) fn set_per_display(&mut self, on: bool) {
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
        peerparty_rt::logging::shell_note(&format!("[audio-route] live toggle per_display={on}"));
        self.ensure_started();
        self.state.1.notify_all();
    }

    pub(in crate::audio) fn set_slot_target(&mut self, slot: usize, target: SlotAudioTarget) {
        {
            let mut g = self.state.0.lock();
            if g.slots.len() <= slot {
                g.slots.resize_with(slot + 1, SlotState::default);
            }
            if let Some(st) = g.slots.get_mut(slot) {
                st.restore_default = matches!(target, SlotAudioTarget::SystemDefault);
                st.target = target.clone();
                st.pinned_missing_notified = false;
            }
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

    pub(in crate::audio) fn cycle_slot_target(&mut self, slot: usize) -> SlotAudioTarget {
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
            choices
                .get((pos + 1) % choices.len())
                .cloned()
                .unwrap_or(SlotAudioTarget::SystemDefault)
        };
        self.set_slot_target(slot, next.clone());
        next
    }

    pub(in crate::audio) fn set_slot_muted(&mut self, slot: usize, mute: bool) {
        {
            let mut g = self.state.0.lock();
            if g.slots.len() <= slot {
                g.slots.resize_with(slot + 1, SlotState::default);
            }
            if let Some(st) = g.slots.get_mut(slot) {
                if st.muted && !mute {
                    st.pending_unmute = true;
                } else if mute {
                    st.pending_unmute = false;
                }
                st.muted = mute;
            }
            g.dirty_streams = true;
        }
        self.ensure_started();
        self.state.1.notify_all();
    }

    pub(in crate::audio) fn is_slot_muted(&self, slot: usize) -> Option<bool> {
        let g = self.state.0.lock();
        g.slots.get(slot).map(|s| s.muted)
    }

    pub(in crate::audio) fn set_pid_muted(&mut self, pid: u32, mute: bool) {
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

    pub(in crate::audio) fn follow_pid(&mut self, old: u32, new: u32) -> bool {
        if old == 0 || new == 0 || old == new {
            return false;
        }
        // Guard both slot launch_pid and legacy_muted_pids against virtual PIDs reported
        // by compatibility layers (a non-host PID outside `old`'s Linux process tree and PGID)
        // and against PID reuse via `/proc/<pid>/stat` starttime.
        let old_start = proc_starttime(old);
        let new_start = proc_starttime(new);
        let same_linux_tree = in_same_process_tree(old, new)
            && old_start.is_some()
            && proc_starttime(old) == old_start
            && new_start.is_some_and(|ns| old_start.is_some_and(|os| ns >= os));
        if !same_linux_tree {
            self.wake();
            return false;
        }
        let mut updated = false;
        {
            let mut g = self.state.0.lock();
            let mut slot_updated = false;
            for s in &mut g.slots {
                if s.launch_pid == old {
                    s.launch_pid = new;
                    slot_updated = true;
                }
            }
            if slot_updated {
                g.dirty_streams = true;
                updated = true;
            }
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
        true
    }

    pub(in crate::audio) fn per_display_enabled(&self) -> bool {
        self.state.0.lock().per_display
    }

    pub(in crate::audio) fn available_sinks(&self) -> Vec<AudioSinkOption> {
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

    pub(in crate::audio) fn slot_output_label(&self, slot: usize) -> String {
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

    pub(in crate::audio) fn take_fallback_toast(&self) -> Option<String> {
        self.state.0.lock().pending_toast.take()
    }

    pub(in crate::audio) fn wake(&self) {
        if !self.started.load(Ordering::Acquire) {
            return;
        }
        {
            let mut g = self.state.0.lock();
            g.dirty_streams = true;
        }
        self.state.1.notify_all();
    }

    pub(in crate::audio) fn shutdown(&mut self) {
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
                    let _ = run_cmd_with_timeout(
                        Command::new("pactl").args([
                            "set-sink-input-mute",
                            &si.index.to_string(),
                            "0",
                        ]),
                        PACTL_TIMEOUT,
                    );
                }
            }
        }
        let saved_default_sink = self.state.0.lock().saved_default_sink.take();
        if let Some(orig) = saved_default_sink {
            let ok = sync::set_default_sink(&orig);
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
    let has_nc = contains_ascii_ci(line, b"'new'") || contains_ascii_ci(line, b"'change'");
    let has_ncr = has_nc || contains_ascii_ci(line, b"'remove'");
    let is_sink_input = has_nc && contains_ascii_ci(line, b"on sink-input");
    let is_sink = has_ncr
        && contains_ascii_ci(line, b"on sink ")
        && !contains_ascii_ci(line, b"on sink-input");
    let is_server = contains_ascii_ci(line, b"on server") && contains_ascii_ci(line, b"'change'");
    let is_card = has_ncr && contains_ascii_ci(line, b"on card");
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
            state.1.notify_all();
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
                g = if g.subscribe_alive {
                    cv.wait(g)
                } else {
                    cv.wait_timeout(g, Duration::from_secs(2)).0
                };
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

        // Brief debounce (~150 ms) to coalesce bursts of PipeWire events while waking
        // immediately on shutdown.
        if refresh_sinks || refresh_streams {
            let deadline = Instant::now() + Duration::from_millis(150);
            let mut g = lock.lock();
            loop {
                if g.stop {
                    return;
                }
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                let (ng, _) = cv.wait_timeout(g, deadline.saturating_duration_since(now));
                g = ng;
            }
            let do_sinks = refresh_sinks || g.dirty_sinks;
            g.dirty_sinks = false;
            g.dirty_streams = false;
            drop(g);

            if do_sinks {
                last_sink_poll = Instant::now();
                let snap = audio_map::resolve_live_snapshot();
                let sig = format_poll_signature(&snap);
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

fn format_poll_signature(snap: &LiveAudioSnapshot) -> String {
    let default_sink = snap.default_sink.as_deref().unwrap_or("");
    let cap = default_sink.len()
        + 2
        + snap.sinks.iter().map(|s| s.name.len() + 7).sum::<usize>()
        + snap
            .routes
            .iter()
            .map(|r| r.connector.len() + r.sink_name.as_deref().unwrap_or("").len() + 2)
            .sum::<usize>();
    let mut sig = String::with_capacity(cap);
    sig.push_str(default_sink);
    sig.push('|');
    for (i, s) in snap.sinks.iter().enumerate() {
        if i > 0 {
            sig.push(',');
        }
        sig.push_str(&s.name);
        sig.push(':');
        sig.push_str(if s.active_port_available {
            "true"
        } else {
            "false"
        });
    }
    sig.push('|');
    for (i, r) in snap.routes.iter().enumerate() {
        if i > 0 {
            sig.push(',');
        }
        sig.push_str(&r.connector);
        sig.push('=');
        sig.push_str(r.sink_name.as_deref().unwrap_or(""));
    }
    sig
}

/// Direct fast-path check for whether `candidate` is `root_pid`, a descendant of
/// `root_pid`, or shares process group `root_pid` (with `starttime >= root_start`
/// guard against PID/PGID reuse), without scanning `/proc` or allocating a `HashSet`.
pub(super) fn in_same_process_tree(root_pid: u32, candidate: u32) -> bool {
    if root_pid == 0 || candidate == 0 {
        return false;
    }
    if candidate == root_pid {
        return true;
    }
    let root_start = proc_starttime(root_pid);
    let mut cur = candidate;
    for _ in 0..64 {
        let Some((ppid, pgrp, start)) = proc_stat_fields(cur) else {
            return false;
        };
        if pgrp == root_pid && root_start.is_none_or(|rs| start >= rs) {
            return true;
        }
        if ppid == root_pid {
            return root_start.is_none_or(|rs| start >= rs);
        }
        if ppid <= 1 || ppid == cur {
            return false;
        }
        cur = ppid;
    }
    false
}

/// Collects `root_pid`, every descendant in `/proc/<pid>/task/*/children`, and every
/// process sharing process group `root_pid` (since `spawn_slot` sets `process_group(0)`).
pub(super) fn process_tree_and_pgid(root_pid: u32) -> HashSet<u32> {
    let root_start = proc_starttime(root_pid);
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
    // Guard against PGID reuse by verifying the candidate did not start before `root_pid`.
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
                // fields: 0=state, 1=ppid, 2=pgrp, ..., 19=starttime (field 22)
                if let Some(pgrp) = fields.nth(2).and_then(|s| s.parse::<u32>().ok())
                    && pgrp == root_pid
                    && root_start.is_none_or(|rs| {
                        fields
                            .nth(16)
                            .and_then(|s| s.parse::<u64>().ok())
                            .is_some_and(|st| st >= rs)
                    })
                {
                    seen.insert(pid);
                }
            }
        }
    }
    seen
}
