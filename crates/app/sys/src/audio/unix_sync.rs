//! Unix stream-sync and default-sink pinning logic split out of `audio/unix.rs`.

use peerparty_base::sync::Mutex;
use std::collections::{HashMap, HashSet};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::linux_audio_map::{self as audio_map, LiveAudioSnapshot, SinkInput, short_sink_label};

use super::super::SlotAudioTarget;
use super::{SharedState, SlotState, process_tree_and_pgid};

pub(super) fn needs_mute_sync(
    slots: &[SlotState],
    legacy_muted: &HashSet<u32>,
    legacy_unmute: &HashSet<u32>,
) -> bool {
    slots.iter().any(|s| s.muted || s.pending_unmute)
        || !legacy_muted.is_empty()
        || !legacy_unmute.is_empty()
}

pub(super) struct DesiredSink {
    pub(super) target: Option<(u32, String)>,
    pub(super) label: String,
    pub(super) toast: Option<String>,
    pub(super) pinned_available: bool,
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
pub(super) fn desired_p1_default_pin(
    slots_cfg: &[SlotState],
    snap: &LiveAudioSnapshot,
    any_routing_active: bool,
) -> Option<String> {
    if !any_routing_active || slots_cfg.len() < 2 {
        return None;
    }
    let (_, p1_sink) = explicit_slot_sink(slots_cfg.first()?, snap)?;
    let other_distinct = slots_cfg
        .iter()
        .skip(1)
        .any(|st| explicit_slot_sink(st, snap).is_some_and(|(_, name)| name != p1_sink));
    other_distinct.then_some(p1_sink)
}

pub(super) fn can_restore_default_sink(orig: &str, snap: &LiveAudioSnapshot) -> bool {
    snap.sinks
        .iter()
        .any(|s| s.name == orig && s.active_port_available)
}

pub(super) fn resolve_desired_sinks(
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

/// Points the system default sink at Player 1's sink during split-audio sessions so
/// hardware Volume +/- keys adjust Player 1, and restores the original default sink once
/// split audio is no longer active.
fn update_default_sink_pin(
    lock: &Mutex<SharedState>,
    slots_cfg: &[SlotState],
    snap: &mut LiveAudioSnapshot,
    any_routing_active: bool,
    saved_default_sink: Option<String>,
) {
    if let Some(p1_sink) = desired_p1_default_pin(slots_cfg, snap, any_routing_active) {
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
        if can_restore_default_sink(&orig, snap) {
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
}

fn match_stream_slot(
    si: &SinkInput,
    host_pid: u32,
    slots_len: usize,
    slot_pid_sets: &[HashSet<u32>],
) -> Option<(usize, &'static str)> {
    if si.peerparty_session == Some(host_pid)
        && let Some(sl) = si.peerparty_slot
        && sl < slots_len
    {
        return Some((sl, "tag"));
    }
    if let Some(pid) = si.process_id {
        for (sl, set) in slot_pid_sets.iter().enumerate() {
            if set.contains(&pid) {
                return Some((sl, "pgid/tree"));
            }
        }
    }
    None
}

struct SlotStreamRoute<'a> {
    si: &'a SinkInput,
    sl: usize,
    how: &'static str,
    want_mute: bool,
    target: Option<&'a (u32, String)>,
}

fn apply_slot_stream(
    lock: &Mutex<SharedState>,
    route: SlotStreamRoute<'_>,
    slot_mute_failed: &mut HashSet<usize>,
    slot_move_failed: &mut HashSet<usize>,
) {
    let SlotStreamRoute {
        si,
        sl,
        how,
        want_mute,
        target,
    } = route;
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
    if let Some((target_idx, target_name)) = target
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
    } else if let Some((target_idx, target_name)) = target {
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
}

fn apply_legacy_stream_mute(
    si: &SinkInput,
    legacy_pid_set: &HashSet<u32>,
    legacy_unmute_set: &HashSet<u32>,
    legacy_unmute_trees: &[(u32, HashSet<u32>)],
    legacy_unmute_failed: &mut HashSet<u32>,
) {
    if !legacy_pid_set.is_empty()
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
            for (root_pid, tree) in legacy_unmute_trees {
                if tree.contains(&p) {
                    legacy_unmute_failed.insert(*root_pid);
                }
            }
        }
    }
}

struct SyncInputs {
    host_pid: u32,
    slots_cfg: Vec<SlotState>,
    snap: LiveAudioSnapshot,
    legacy_muted: HashSet<u32>,
    legacy_unmute: HashSet<u32>,
    legacy_unmute_epochs: HashMap<u32, u64>,
    saved_default_sink: Option<String>,
}

fn snapshot_sync_inputs(lock: &Mutex<SharedState>) -> Option<SyncInputs> {
    let g = lock.lock();
    if g.stop
        || (g.slots.is_empty() && g.legacy_muted_pids.is_empty() && g.legacy_unmute_pids.is_empty())
    {
        return None;
    }
    Some(SyncInputs {
        host_pid: g.host_pid,
        slots_cfg: g.slots.clone(),
        snap: g.snapshot.clone(),
        legacy_muted: g.legacy_muted_pids.clone(),
        legacy_unmute: g.legacy_unmute_pids.clone(),
        legacy_unmute_epochs: g.legacy_unmute_epochs.clone(),
        saved_default_sink: g.saved_default_sink.clone(),
    })
}

pub(super) fn sync_streams_once(lock: &Mutex<SharedState>) {
    let Some(mut inp) = snapshot_sync_inputs(lock) else {
        return;
    };
    let any_routing_active = inp
        .slots_cfg
        .iter()
        .any(|s| !matches!(s.target, SlotAudioTarget::SystemDefault) || s.restore_default);
    let any_mute_active = needs_mute_sync(&inp.slots_cfg, &inp.legacy_muted, &inp.legacy_unmute);

    update_default_sink_pin(
        lock,
        &inp.slots_cfg,
        &mut inp.snap,
        any_routing_active,
        inp.saved_default_sink.clone(),
    );

    let desired = resolve_desired_sinks(&inp.slots_cfg, &inp.snap);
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
    let slot_pid_sets: Vec<HashSet<u32>> = inp
        .slots_cfg
        .iter()
        .map(|s| {
            if s.launch_pid != 0 {
                process_tree_and_pgid(s.launch_pid)
            } else {
                HashSet::new()
            }
        })
        .collect();
    let legacy_pid_set: HashSet<u32> = inp
        .legacy_muted
        .iter()
        .flat_map(|&p| process_tree_and_pgid(p))
        .collect();
    let legacy_unmute_trees: Vec<(u32, HashSet<u32>)> = inp
        .legacy_unmute
        .iter()
        .map(|&p| (p, process_tree_and_pgid(p)))
        .collect();
    let legacy_unmute_set: HashSet<u32> = legacy_unmute_trees
        .iter()
        .flat_map(|(_, tree)| tree.iter().copied())
        .collect();

    let mut matched_slots = HashSet::new();
    let mut slot_mute_failed = HashSet::new();
    let mut slot_move_failed = HashSet::new();
    let mut legacy_unmute_failed = HashSet::new();
    for si in &streams {
        if let Some((sl, how)) =
            match_stream_slot(si, inp.host_pid, inp.slots_cfg.len(), &slot_pid_sets)
            && let (Some(cfg), Some(des)) = (inp.slots_cfg.get(sl), desired.get(sl))
        {
            matched_slots.insert(sl);
            apply_slot_stream(
                lock,
                SlotStreamRoute {
                    si,
                    sl,
                    how,
                    want_mute: cfg.muted,
                    target: des.target.as_ref(),
                },
                &mut slot_mute_failed,
                &mut slot_move_failed,
            );
        } else {
            apply_legacy_stream_mute(
                si,
                &legacy_pid_set,
                &legacy_unmute_set,
                &legacy_unmute_trees,
                &mut legacy_unmute_failed,
            );
        }
    }

    finalize_sync_flags(
        lock,
        &inp,
        &matched_slots,
        &slot_mute_failed,
        &slot_move_failed,
        &legacy_unmute_failed,
    );

    if any_routing_active && !streams.is_empty() {
        maybe_log_unmatched(
            lock,
            &inp.slots_cfg,
            &desired,
            &matched_slots,
            &streams,
            inp.host_pid,
        );
    }
}

fn finalize_sync_flags(
    lock: &Mutex<SharedState>,
    inp: &SyncInputs,
    matched_slots: &HashSet<usize>,
    slot_mute_failed: &HashSet<usize>,
    slot_move_failed: &HashSet<usize>,
    legacy_unmute_failed: &HashSet<u32>,
) {
    let mut g = lock.lock();
    for (sl, cfg) in inp.slots_cfg.iter().enumerate() {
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
    for pid in &inp.legacy_unmute {
        if !legacy_unmute_failed.contains(pid)
            && !g.legacy_muted_pids.contains(pid)
            && g.legacy_unmute_epochs.get(pid) == inp.legacy_unmute_epochs.get(pid)
        {
            g.legacy_unmute_pids.remove(pid);
            g.legacy_unmute_epochs.remove(pid);
        }
    }
}

fn maybe_log_unmatched(
    lock: &Mutex<SharedState>,
    slots_cfg: &[SlotState],
    desired: &[DesiredSink],
    matched_slots: &HashSet<usize>,
    streams: &[SinkInput],
    host_pid: u32,
) {
    let missing_any = slots_cfg.iter().enumerate().any(|(i, s)| {
        s.launch_pid != 0
            && !s.ever_matched
            && s.registered_at
                .is_some_and(|t| t.elapsed() >= Duration::from_secs(10))
            && desired.get(i).is_some_and(|d| d.target.is_some())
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
            log_unmatched_streams(streams, host_pid);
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
