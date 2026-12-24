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

#[cfg(test)]
mod tests;
#[cfg(unix)]
#[path = "audio/unix.rs"]
mod unix_audio;
#[cfg(windows)]
mod win;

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
    /// PipeWire/PulseAudio sink identifier.
    pub name: String,
    /// Human-readable short label for UI display.
    pub label: String,
    /// Whether this sink is currently the system default.
    pub is_default: bool,
}

/// Per-copy audio mute and (on Unix) per-display sink routing controller.
#[derive(Default)]
pub struct AudioMixer {
    muted: HashSet<u32>,
    #[cfg(unix)]
    router: unix_audio::UnixAudioRouter,
}

impl AudioMixer {
    /// Creates a new `AudioMixer` with no muted processes.
    pub fn new() -> AudioMixer {
        AudioMixer::default()
    }

    /// Returns whether process `pid` is currently tracked as muted.
    pub fn is_muted(&self, pid: u32) -> bool {
        pid != 0 && self.muted.contains(&pid)
    }

    /// Toggles mute for `pid` and returns the new muted state.
    pub fn toggle(&mut self, pid: u32) -> bool {
        if pid == 0 {
            return false;
        }
        let mute = !self.muted.contains(&pid);
        self.set_muted(pid, mute);
        mute
    }
}

#[cfg(windows)]
impl AudioMixer {
    /// Sets whether process `pid` is muted.
    pub fn set_muted(&mut self, pid: u32, mute: bool) {
        if pid == 0 {
            return;
        }
        if mute {
            self.muted.insert(pid);
        } else {
            self.muted.remove(&pid);
        }
        win::apply_pid_mute(pid, mute);
    }

    /// Slot-aware mute query: on Windows queries by `pid`.
    pub fn is_slot_muted(&self, _slot: usize, pid: u32) -> bool {
        self.is_muted(pid)
    }

    /// Slot-aware mute toggle: on Windows delegates to [`Self::toggle`].
    pub fn toggle_slot(&mut self, _slot: usize, pid: u32) -> bool {
        self.toggle(pid)
    }

    /// Re-applies active mutes (a game that starts audio lazily after launch opens its
    /// audio session after the user may already have muted it). Batches all muted PIDs
    /// into one off-thread COM pass instead of blocking the host thread.
    pub fn refresh(&self) {
        if self.muted.is_empty() {
            return;
        }
        let pids: Vec<u32> = self.muted.iter().copied().collect();
        win::apply_pids_mute_async(pids, true);
    }

    /// Updates tracked PID when a starter process hands off to the real game process.
    pub fn follow_pid(&mut self, old: u32, new: u32) {
        if old != new && self.muted.remove(&old) && new != 0 {
            self.muted.insert(new);
            win::apply_pid_mute(new, true);
        }
    }
}

#[cfg(unix)]
impl AudioMixer {
    /// Sets whether process `pid` is muted.
    pub fn set_muted(&mut self, pid: u32, mute: bool) {
        if pid == 0 {
            return;
        }
        if mute {
            self.muted.insert(pid);
        } else {
            self.muted.remove(&pid);
        }
        self.router.set_pid_muted(pid, mute);
    }

    /// Slot-aware mute query: on Unix uses the slot's tracked mute state (immune to
    /// Wine's Windows-PID overwrite), falling back to `pid`.
    pub fn is_slot_muted(&self, slot: usize, pid: u32) -> bool {
        if let Some(m) = self.router.is_slot_muted(slot) {
            return m;
        }
        self.is_muted(pid)
    }

    /// Slot-aware mute toggle: updates both `muted` PID tracking and Unix slot routing.
    pub fn toggle_slot(&mut self, slot: usize, pid: u32) -> bool {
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

    /// Wakes the Unix audio worker to re-apply active mutes and routing.
    pub fn refresh(&self) {
        self.router.wake();
    }

    /// Updates tracked PID when a starter process hands off to the real game process.
    pub fn follow_pid(&mut self, old: u32, new: u32) {
        if old != new && self.muted.remove(&old) && new != 0 {
            self.muted.insert(new);
            self.router.follow_pid(old, new);
        }
    }

    /// Configures per-display routing mode and optional initial per-slot targets (Unix).
    pub fn configure_routing(&mut self, per_display: bool, targets: Vec<SlotAudioTarget>) {
        self.router.configure(per_display, targets);
    }

    /// Registers a launched split-screen slot's real Linux host `launch_pid` and current
    /// display connector name (e.g. `eDP-1`, `HDMI-A-1`).
    pub fn register_slot(&mut self, slot: usize, launch_pid: u32, monitor_name: Option<String>) {
        self.router.register_slot(slot, launch_pid, monitor_name);
    }

    /// Updates the current display connector names for all slots (after layout change or hotplug).
    pub fn update_slot_monitors(&mut self, monitors: Vec<Option<String>>) {
        self.router.update_slot_monitors(monitors);
    }

    /// Live toggle for per-display routing in the Unified Shell.
    pub fn set_per_display(&mut self, on: bool) {
        self.router.set_per_display(on);
    }

    /// Cycles slot `slot`'s audio output through Auto (Display) -> Default -> each available sink.
    pub fn cycle_slot_target(&mut self, slot: usize) -> SlotAudioTarget {
        self.router.cycle_slot_target(slot)
    }

    /// Whether per-display routing is currently enabled.
    pub fn per_display_enabled(&self) -> bool {
        self.router.per_display_enabled()
    }

    /// Non-blocking snapshot of selectable PipeWire sinks for the Unified Shell.
    pub fn available_sinks(&self) -> Vec<AudioSinkOption> {
        self.router.available_sinks()
    }

    /// Compact label describing slot `slot`'s current audio output for Unified Shell & Overlay.
    pub fn slot_output_label(&self, slot: usize) -> String {
        self.router.slot_output_label(slot)
    }

    /// Pops any pending fallback toast (e.g. when a pinned Bluetooth headset disconnects).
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
