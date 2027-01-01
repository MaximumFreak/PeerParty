use std::env;
use std::ffi::OsString;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use peerparty_host::{self as host, SessionLaunch};
use peerparty_protocol::env as penv;
use peerparty_protocol::session::{InstanceId, InstanceSpec};

use super::run::{
    GroupStop, ProcessGroup, Target, Waiter, abandon, apply_cpu_affinity,
    disable_wine_x11_pointer_grab, is_unified_launch_canceled, prepare_command,
    stop_and_wait_copies,
};
use crate::backend::linux::control;
use crate::launch::{self, ChildEnv, Exited, LaunchError, SplitScreen};
use crate::ui::store::Prefs;

struct SlotAudioEnv {
    chosen_sink: Option<String>,
    target: peerparty_sys::audio::SlotAudioTarget,
    merged_pulse_prop: String,
    pw_props: String,
}

struct SlotSpawnContext {
    command: Vec<OsString>,
    base_env: ChildEnv,
    game_exe: PathBuf,
    split: SplitScreen,
    compositor: Option<String>,
    monitors: Vec<host::MonitorBounds>,
    monitor_names: Vec<Option<String>>,
    slots: Vec<peerparty_protocol::session::PaneSlot>,
    count: u32,
    simultaneous: bool,
    host_pid: u32,
    audio_routing_any: bool,
    initial_audio_snap: Option<crate::backend::linux::audio_map::LiveAudioSnapshot>,
    vk_layer_dir: Option<PathBuf>,
    host_dmabuf_caps: Option<peerparty_gfx::dmabuf::DmabufHostCaps>,
    cpu_cores: Option<u32>,
    shared_waiters: Arc<peerparty_core::sync::Mutex<Vec<(u32, Waiter)>>>,
    shared_pids: SharedPids,
}

type SharedPids = Arc<peerparty_core::sync::Mutex<Vec<ProcessGroup>>>;

impl SlotSpawnContext {
    fn build_slot_spec(
        &self,
        slot: u32,
        pane: Option<peerparty_protocol::session::PaneRect>,
        virt: Option<(u32, u32)>,
        env: &mut ChildEnv,
    ) -> InstanceSpec {
        let mut spec = InstanceSpec::solo(InstanceId(slot), slot);
        // The session's window draws the copy's frames itself (host/x11.rs), read back
        // into a file by its hook, unless told to leave the copies' windows be.
        let (compositor_capture, focus_spoof) =
            super::slot_capture_and_focus_spoof(self.count, self.compositor.as_deref());
        spec.compositor_capture = compositor_capture;
        // Compositor capture puts the session window in front of the game's real window,
        // so engines checking foreground/focus need focus_spoof even for 1 player.
        spec.focus_spoof = focus_spoof;
        spec.input_assignment = self.split.input(slot).assignment(slot);
        spec.identity_override = self.split.name(slot);
        env.set(penv::PLAYER_SLOT, slot.to_string());
        if !self.split.no_vram_budget && self.count >= 2 {
            env.set_default(penv::VRAM_SHARE, self.count.to_string());
        }
        if self.count >= 2 {
            // Keep SDL2/SDL3 split-screen instances polling gamepads, staying unminimized,
            // accepting focus clicks without swallowing them, and FNA using local mouse coords.
            crate::launch::set_pane_input_env_defaults(env);
        }
        if let Some(cores) = self.cpu_cores {
            env.set_default(penv::CPU_CORES, cores.to_string());
        }
        if let Some(pane) = pane {
            let players = self.count as usize;
            let (vw, vh) = virt.unwrap_or_else(|| {
                peerparty_protocol::session::scale_dimensions_for(
                    pane.width,
                    pane.height,
                    self.split.render_scale,
                    players,
                )
            });
            let eff = peerparty_protocol::session::resolve_render_scale_for(
                pane.width,
                pane.height,
                self.split.render_scale,
                players,
            );
            let cfg = if self.split.render_scale == peerparty_protocol::session::RENDER_SCALE_AUTO {
                format!(
                    "auto(budget={}px)",
                    peerparty_protocol::session::auto_low_power_pixel_budget(players)
                )
            } else {
                format!("{}%", self.split.render_scale)
            };
            let mon = self
                .slots
                .get(slot as usize)
                .map_or(0, |s| usize::from(s.monitor))
                .min(self.monitors.len().saturating_sub(1));
            let dpi = self.monitors.get(mon).map_or(96, |b| b.dpi);
            crate::launch::shell_note(&format!(
                "scale: launch P{} mon={mon} pane={}x{} players={players} cfg={cfg} -> {eff}% virtual={vw}x{vh} cas={}",
                slot + 1,
                pane.width,
                pane.height,
                !self.split.no_upscale && (vw < pane.width || vh < pane.height),
            ));
            spec.pane = Some(peerparty_protocol::session::PaneRect {
                x: pane.x,
                y: pane.y,
                width: vw,
                height: vh,
            });
            spec.virtual_width = Some(vw);
            spec.virtual_height = Some(vh);
            spec.dpi = Some(dpi);
            let mon_size = self.monitors.get(mon).map(|b| (b.width, b.height));
            if super::should_disable_wine_fullscreen_hack(
                spec.compositor_capture,
                Some((vw, vh)),
                mon_size,
            ) {
                env.set_default("WINE_DISABLE_FULLSCREEN_HACK", "1");
            }
        }
        env.set(penv::INSTANCE, spec.to_json().to_string());
        spec
    }

    fn setup_slot_dmabuf(
        &self,
        slot: u32,
        env: &mut ChildEnv,
    ) -> Option<Arc<peerparty_gfx::dmabuf::DmabufReceiver>> {
        let Some(layer_dir) = &self.vk_layer_dir else {
            env.remove(penv::VK_LAYER);
            env.remove(penv::DMABUF_SOCK);
            return None;
        };
        let Some(rx) = peerparty_gfx::dmabuf::DmabufReceiver::create(
            &crate::backend::linux::shared_frame_dir(),
            self.host_pid,
            slot,
        ) else {
            env.remove(penv::VK_LAYER);
            env.remove(penv::DMABUF_SOCK);
            launch::shell_note(&format!(
                "dmabuf: couldn't create socket for slot {slot}; using CPU SHM frame path"
            ));
            return None;
        };
        if let Some(caps) = &self.host_dmabuf_caps {
            rx.set_host_caps(Some(caps.clone()));
        }
        env.set(penv::DMABUF_SOCK, rx.sock_path());
        env.set(penv::VK_LAYER, "1");
        let existing = env
            .get("VK_ADD_IMPLICIT_LAYER_PATH")
            .map(|v| v.to_string_lossy().into_owned());
        let merged =
            crate::backend::linux::vk_layer::append_vk_layer_path(existing.as_deref(), layer_dir);
        env.set("VK_ADD_IMPLICIT_LAYER_PATH", merged);
        let existing_implicit = env
            .get("VK_IMPLICIT_LAYER_PATH")
            .map(|v| v.to_string_lossy().into_owned());
        if let Some(merged_implicit) =
            super::merge_vk_implicit_layer_path(existing_implicit.as_deref(), layer_dir)
        {
            env.set("VK_IMPLICIT_LAYER_PATH", merged_implicit);
        }
        let gl_layer_env = env
            .get(penv::GL_LAYER)
            .map(|v| v.to_string_lossy().into_owned());
        if crate::backend::linux::vk_layer::should_preload_gl_layer(gl_layer_env.as_deref()) {
            let preload_so = crate::backend::linux::vk_layer::ld_preload_path(layer_dir);
            let existing_preload = env
                .get("LD_PRELOAD")
                .map(|v| v.to_string_lossy().into_owned());
            let merged_preload = crate::backend::linux::vk_layer::prepend_ld_preload(
                existing_preload.as_deref(),
                &preload_so,
            );
            env.set("LD_PRELOAD", merged_preload);
        }
        Some(rx)
    }

    fn configure_slot_proton(&self, slot: u32, env: &mut ChildEnv) {
        let home = env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        let is_umu = super::is_umu_command(&self.command);
        if is_umu {
            super::apply_umu_env(env, &self.game_exe, slot, self.count, self.simultaneous);
        }
        let mut extra_mounts: Vec<PathBuf> = Vec::new();
        let has_compat = env
            .get("STEAM_COMPAT_DATA_PATH")
            .is_some_and(|v| !v.is_empty())
            || (is_umu && env.get("WINEPREFIX").is_some_and(|v| !v.is_empty()));
        if let Some((slot_compat, slot_pfx)) =
            crate::backend::linux::proton::compat_data_for_split_slot(
                &self.game_exe,
                &crate::platform::data_dir(),
                slot,
                self.count,
                has_compat,
            )
        {
            match std::fs::create_dir_all(&slot_compat) {
                Ok(()) => extra_mounts.push(slot_compat.clone()),
                Err(e) => launch::shell_note(&format!(
                    "proton: failed to create slot compat dir {}: {e}",
                    slot_compat.display()
                )),
            }
            env.set(
                "STEAM_COMPAT_DATA_PATH",
                slot_compat.to_string_lossy().into_owned(),
            );
            let wineprefix = super::slot_wineprefix_path(&slot_compat, &slot_pfx, is_umu);
            env.set("WINEPREFIX", wineprefix.to_string_lossy().into_owned());
        }
        if slot > 0 {
            // Under Flatpak Steam, secondary split-screen slots launching concurrently
            // should not trigger pressure-vessel's runtime GC while slot 0 is running.
            env.set_default("PRESSURE_VESSEL_GC_RUNTIMES", "0");
        }
        if self.count >= 2 {
            // Keep Wine's `clip_fullscreen_window()` from grabbing the host X11/Wayland
            // pointer when a split-screen pane activates. Only patch an existing `user.reg`
            // so a fresh Proton prefix still copies its full `default_pfx/user.reg`.
            let pfx = env
                .get("WINEPREFIX")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .or_else(|| {
                    env.get("STEAM_COMPAT_DATA_PATH")
                        .filter(|v| !v.is_empty())
                        .map(|v| PathBuf::from(v).join("pfx"))
                })
                .or_else(|| home.as_ref().map(|h| h.join(".wine")));
            if let Some(pfx) = pfx {
                disable_wine_x11_pointer_grab(&pfx);
            }

            // Force XWayland/X11 over native Wine Wayland (overriding any
            // `PROTON_ENABLE_WAYLAND=1` inherited from Heroic) so split-screen window
            // positioning and capture continue to work.
            env.set("PROTON_ENABLE_WAYLAND", "0");
            if slot == 0 && env.get("DISPLAY").is_none_or(|v| v.is_empty()) {
                launch::shell_note(
                    "DISPLAY is empty while forcing PROTON_ENABLE_WAYLAND=0 for split-screen; XWayland/X11 is required for split-screen positioning and capture",
                );
            }

            // Keep Steam's Vulkan overlay layer, preloaded `gameoverlayrenderer.so`,
            // MangoHud/vkBasalt/obs-vkcapture/Proton FSR scaling, Heroic's EOS Overlay,
            // and host steamclient overlay callbacks from conflicting with split-screen
            // slots, and disable Proton's Xalia gamepad-to-UI shim so launchers don't
            // react across slots.
            env.set_default("DISABLE_VK_LAYER_VALVE_steam_overlay_1", "1");
            env.set_default("PRESSURE_VESSEL_REMOVE_GAME_OVERLAY", "1");
            env.set_default("DISABLE_MANGOHUD", "1");
            env.set_default("DISABLE_VKBASALT", "1");
            env.set_default("DISABLE_OBS_VKCAPTURE", "1");
            // Override ambient `WINE_FULLSCREEN_FSR=1` inherited from launchers
            // (FSR is off when unset, so `set_default` would be a no-op).
            env.set_if_not_explicit("WINE_FULLSCREEN_FSR", "0");
            env.set_if_not_explicit("SteamOverlayGameId", "");
            env.set_default("PROTON_USE_XALIA", "0");
            let existing_overrides = env
                .get("WINEDLLOVERRIDES")
                .map(|v| v.to_string_lossy().into_owned());
            let merged_overrides = super::append_wine_dll_overrides(
                existing_overrides.as_deref(),
                &["EOSOVH-Win64-Shipping=d", "EOSOVH-Win32-Shipping=d"],
            );
            env.set("WINEDLLOVERRIDES", merged_overrides);
            if let Some(existing_preload) = env
                .get("LD_PRELOAD")
                .map(|v| v.to_string_lossy().into_owned())
            {
                let filtered = crate::backend::linux::vk_layer::strip_mangohud_ld_preload(Some(
                    &existing_preload,
                ));
                match crate::backend::linux::vk_layer::strip_obs_glcapture_ld_preload(
                    filtered.as_deref(),
                ) {
                    Some(kept) => env.set("LD_PRELOAD", kept),
                    None => env.remove("LD_PRELOAD"),
                }
            }
            if slot == 0 && !self.split.no_cpu_balance {
                let has_gamemode_cmd = self.command.iter().any(|arg| {
                    Path::new(arg)
                        .file_name()
                        .is_some_and(|n| n == "gamemoderun")
                });
                let preload_str = env
                    .get("LD_PRELOAD")
                    .map(|v| v.to_string_lossy().into_owned());
                if has_gamemode_cmd
                    || crate::backend::linux::vk_layer::has_gamemode_preload(preload_str.as_deref())
                {
                    launch::shell_note(
                        "GameMode detected with split-screen CPU balancing; set pin_cores=no in gamemode.ini if gamemoded overrides per-slot core pinning",
                    );
                }
            }

            let data_dir = crate::platform::data_dir();
            // Isolate PROTON_LOG output per slot so later slots don't unlink earlier
            // slots' `steam-$SteamGameId.log` files.
            if env
                .get("PROTON_LOG")
                .is_some_and(|v| !v.is_empty() && v != "0")
            {
                let base = env
                    .get("PROTON_LOG_DIR")
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from);
                let slot_log_dir = crate::backend::linux::proton::proton_log_dir_for_slot(
                    base.as_deref(),
                    home.as_deref(),
                    &data_dir,
                    slot,
                );
                if std::fs::create_dir_all(&slot_log_dir).is_ok() {
                    extra_mounts.push(slot_log_dir.clone());
                    env.set("PROTON_LOG_DIR", slot_log_dir);
                }
            }
            if !self.split.no_cpu_balance
                && !env.is_set("WINE_CPU_TOPOLOGY")
                && let Some((cpus, _)) =
                    peerparty_host::perf::slot_cpu_partition(slot as usize, self.count as usize)
                && let Some(topo) = peerparty_host::perf::format_proton_cpu_topology(&cpus)
            {
                env.set_default("PROTON_CPU_TOPOLOGY", topo);
            }
            for (var, dir) in crate::backend::linux::proton::shared_shader_cache_env(
                &self.game_exe,
                &data_dir,
                slot,
            ) {
                if !env.is_set(var) && std::fs::create_dir_all(&dir).is_ok() {
                    if var == "VKD3D_SHADER_CACHE_PATH" && slot > 0 {
                        crate::backend::linux::proton::seed_vkd3d_slot_cache(
                            &self.game_exe,
                            &data_dir,
                            slot,
                        );
                    }
                    extra_mounts.push(dir.clone());
                    env.set_default(var, dir.to_string_lossy().into_owned());
                }
            }
        }
        if !extra_mounts.is_empty() {
            let refs: Vec<&Path> = extra_mounts.iter().map(PathBuf::as_path).collect();
            if let Some(mounts) = crate::backend::linux::proton::compat_mounts_for_paths(
                home.as_deref().unwrap_or_else(|| Path::new("")),
                &refs,
            ) {
                let existing = env
                    .get("STEAM_COMPAT_MOUNTS")
                    .map(|s| s.to_string_lossy().into_owned());
                let merged = crate::backend::linux::proton::merge_compat_mounts(
                    existing.as_deref(),
                    &mounts,
                );
                if !merged.is_empty() {
                    env.set("STEAM_COMPAT_MOUNTS", merged);
                }
                if is_umu {
                    let existing_rw = env
                        .get("PRESSURE_VESSEL_FILESYSTEMS_RW")
                        .map(|s| s.to_string_lossy().into_owned());
                    let merged_rw =
                        super::merge_pressure_vessel_rw(existing_rw.as_deref(), &mounts);
                    if !merged_rw.is_empty() {
                        env.set("PRESSURE_VESSEL_FILESYSTEMS_RW", merged_rw);
                    }
                }
            }
        }
    }

    fn configure_slot_audio(&self, slot: u32, env: &mut ChildEnv) -> SlotAudioEnv {
        // Stamp each split-screen copy with session+slot PipeWire/PulseAudio metadata
        // so streams survive `pressure-vessel` PID namespaces and never pollute
        // WirePlumber's solo-launch `restore-stream` profile.
        let pulse_tag = format!(
            "peerparty.session={} peerparty.slot={slot} application.id=peerparty.slot.{slot}",
            self.host_pid
        );
        let merged_pulse_prop = match env.get("PULSE_PROP") {
            Some(prev) if !prev.is_empty() => {
                format!("{} {pulse_tag}", prev.to_string_lossy())
            }
            _ => pulse_tag,
        };
        env.set("PULSE_PROP", merged_pulse_prop.clone());
        let pw_props = format!(
            "{{ peerparty.session = {} peerparty.slot = {slot} }}",
            self.host_pid
        );
        env.set_default("PIPEWIRE_PROPS", pw_props.clone());

        let mut chosen_sink: Option<String> = None;
        let slot_tok = self
            .split
            .audio_outputs
            .get(slot as usize)
            .map(String::as_str)
            .unwrap_or("");
        let target = peerparty_sys::audio::SlotAudioTarget::from_token(
            slot_tok,
            self.split.audio_per_display,
        );
        match &target {
            peerparty_sys::audio::SlotAudioTarget::Sink(s) => {
                chosen_sink = Some(s.clone());
            }
            peerparty_sys::audio::SlotAudioTarget::FollowDisplay => {
                if let Some(snap) = &self.initial_audio_snap {
                    let mon_idx = self
                        .slots
                        .get(slot as usize)
                        .map_or(0, |s| usize::from(s.monitor))
                        .min(self.monitors.len().saturating_sub(1));
                    chosen_sink = super::resolve_initial_display_sink(
                        &snap.routes,
                        &self.monitor_names,
                        mon_idx,
                    );
                }
            }
            peerparty_sys::audio::SlotAudioTarget::SystemDefault => {}
        }
        if let Some(sink) = &chosen_sink {
            env.set_default("PULSE_SINK", sink.clone());
            env.set_default("PIPEWIRE_NODE", sink.clone());
        }
        SlotAudioEnv {
            chosen_sink,
            target,
            merged_pulse_prop,
            pw_props,
        }
    }

    fn spawn_slot(
        &self,
        slot: u32,
        pane: Option<peerparty_protocol::session::PaneRect>,
        virt: Option<(u32, u32)>,
        initial_snap: Option<peerparty_protocol::input_shm::InputSnapshot>,
    ) -> Result<SessionLaunch, LaunchError> {
        let mut env = self.base_env.clone();
        if slot == 0 {
            env.remove(penv::COPY_SAVES);
        }
        let pipe = host::pipe::Pipe::for_game(env.get(penv::IPC).as_deref()).ok_or_else(|| {
            LaunchError::Other(format!(
                "couldn't create IPC socket for player {}",
                slot + 1
            ))
        })?;
        launch::connect(&mut env, &pipe);
        let spec = self.build_slot_spec(slot, pane, virt, &mut env);

        let mut input_block = (self.count > 1)
            .then(|| host::create_input_block_for_slot(slot, &pipe))
            .flatten();
        if let Some(b) = &mut input_block {
            if let Some(snap) = &initial_snap {
                b.publish(snap);
            }
            env.set(penv::INPUT_SHM, b.name.clone());
        }
        let dmabuf = self.setup_slot_dmabuf(slot, &mut env);

        let slot_cmd = crate::backend::linux::proton::command_for_split_slot(
            &self.command,
            slot,
            self.count,
            self.simultaneous,
        );
        self.configure_slot_proton(slot, &mut env);
        let audio_env = self.configure_slot_audio(slot, &mut env);

        let Some((program, rest)) = slot_cmd.split_first() else {
            return Err(LaunchError::Other("empty launch command".into()));
        };
        let mut cmd = std::process::Command::new(program);
        cmd.args(rest);
        env.apply(&mut cmd);
        cmd.process_group(0);
        let child = cmd
            .spawn()
            .map_err(|e| LaunchError::os(format!("{}: {e}", Path::new(program).display()), &e))?;
        let pid = child.id();
        if self.audio_routing_any {
            crate::launch::shell_note(&format!(
                "[audio-route] spawn P{} launch_pid={pid} target={:?} initial_sink={:?} PULSE_PROP={:?} PIPEWIRE_PROPS={:?}",
                slot + 1,
                audio_env.target,
                audio_env.chosen_sink.as_deref().unwrap_or("<default>"),
                audio_env.merged_pulse_prop,
                audio_env.pw_props
            ));
        }
        launch::shell_note(&format!(
            "session: started player {}/{} (pid {pid}, bin={}{})",
            slot + 1,
            self.count,
            Path::new(program)
                .file_name()
                .map(|n| n.to_string_lossy())
                .unwrap_or_default(),
            if slot_cmd != self.command {
                ", proton verb=run"
            } else {
                ""
            },
        ));
        if !self.split.no_cpu_balance && self.count >= 2 {
            apply_cpu_affinity(pid, slot, self.count);
        }
        let started = Instant::now();
        let group = ProcessGroup::new(pid);
        let waiter_group = group.clone();
        // How long this copy ran, its own clock.
        let waiter = Waiter::spawn(move || {
            let status = waiter_group.wait_and_reap(child);
            (status, started.elapsed())
        });
        self.shared_pids.lock().push(group.clone());
        self.shared_waiters.lock().push((pid, waiter));
        let ended = group.ended.clone();
        let stop = GroupStop { group };
        Ok(SessionLaunch {
            process: ended,
            pid,
            pipe,
            spec,
            input: self.split.input(slot),
            input_block,
            dmabuf,
            stop: Some(Box::new(stop)),
        })
    }
}

fn initial_slot_geometry(
    panes: &[(host::MonitorBounds, peerparty_protocol::session::PaneRect)],
    slots: &[peerparty_protocol::session::PaneSlot],
    slot: u32,
    render_scale: u8,
    count: u32,
) -> (
    Option<peerparty_protocol::session::PaneRect>,
    Option<(u32, u32)>,
) {
    let pane = panes
        .get(slot as usize)
        .map(|&(b, p)| peerparty_protocol::session::PaneRect {
            x: b.x.saturating_add(p.x),
            y: b.y.saturating_add(p.y),
            width: p.width,
            height: p.height,
        });
    let virt = pane.and_then(|p| {
        let b = panes.get(slot as usize)?.0;
        let sl = slots.get(slot as usize)?;
        let (w, h) = sl.aspect.size_for(p, sl.fit, b.width, b.height);
        Some(peerparty_protocol::session::scale_dimensions_for(
            w,
            h,
            render_scale,
            count as usize,
        ))
    });
    (pane, virt)
}

fn spawn_initial_slots(
    ctx: &Arc<SlotSpawnContext>,
    panes: &[(host::MonitorBounds, peerparty_protocol::session::PaneRect)],
    slots: &[peerparty_protocol::session::PaneSlot],
    prewarmed_input: &mut Option<host::PrewarmedInput>,
    initial_count: u32,
) -> Result<Option<Vec<SessionLaunch>>, LaunchError> {
    if ctx.simultaneous && initial_count > 1 {
        if is_unified_launch_canceled() {
            return Ok(None);
        }
        let specs: Vec<_> = (0..initial_count)
            .map(|slot| {
                let (pane, virt) =
                    initial_slot_geometry(panes, slots, slot, ctx.split.render_scale, ctx.count);
                let snap = prewarmed_input
                    .as_mut()
                    .map(|p| p.initial_snapshot(slot as usize));
                (slot, pane, virt, snap)
            })
            .collect();
        let results: Vec<Result<Option<SessionLaunch>, LaunchError>> = std::thread::scope(|s| {
            let handles: Vec<_> = specs
                .into_iter()
                .map(|(slot, pane, virt, snap)| {
                    let ctx = ctx.as_ref();
                    s.spawn(move || {
                        if is_unified_launch_canceled() {
                            return Ok(None);
                        }
                        ctx.spawn_slot(slot, pane, virt, snap).map(Some)
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| {
                    h.join()
                        .unwrap_or_else(|_| Err(LaunchError::Other("slot spawn panicked".into())))
                })
                .collect()
        });
        let mut launches = Vec::with_capacity(results.len());
        let mut first_err: Option<LaunchError> = None;
        let mut canceled = false;
        for res in results {
            match res {
                Ok(Some(l)) => launches.push(l),
                Ok(None) => canceled = true,
                Err(e) => {
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                }
            }
        }
        if let Some(e) = first_err {
            return Err(e);
        }
        if canceled {
            return Ok(None);
        }
        return Ok(Some(launches));
    }
    let mut launches = Vec::with_capacity(initial_count as usize);
    for slot in 0..initial_count {
        if is_unified_launch_canceled() {
            return Ok(None);
        }
        let (pane, virt) =
            initial_slot_geometry(panes, slots, slot, ctx.split.render_scale, ctx.count);
        let initial_snap = prewarmed_input
            .as_mut()
            .map(|p| p.initial_snapshot(slot as usize));
        launches.push(ctx.spawn_slot(slot, pane, virt, initial_snap)?);
    }
    Ok(Some(launches))
}

fn collect_session_exits(
    groups: &[ProcessGroup],
    waiters: Vec<(u32, Waiter)>,
    log_dir: &Path,
    exe: &Path,
) -> Result<Exited, LaunchError> {
    // The first player's exit, unless another player's game ended with an error.
    // Share a single bounded deadline across all waiters so a wedged child never
    // delays teardown linearly with player count.
    const WAITER_JOIN_TIMEOUT: Duration = Duration::from_secs(3);
    const SIGKILL_GRACE_TIMEOUT: Duration = Duration::from_millis(500);
    let until = Instant::now() + WAITER_JOIN_TIMEOUT;
    let mut killed_remaining = false;
    let mut kill_until = until;
    let mut exits = Vec::with_capacity(waiters.len());
    for (i, (pid, waiter)) in waiters.into_iter().enumerate() {
        let mut finished = waiter.wait_until(until);
        if !finished {
            if !killed_remaining {
                killed_remaining = true;
                for group in groups {
                    group.signal(libc::SIGKILL);
                }
                kill_until = Instant::now() + SIGKILL_GRACE_TIMEOUT;
            }
            finished = waiter.wait_until(kill_until);
        }
        if !finished {
            launch::shell_note(&format!(
                "session: player {} (pid {pid}) waiter did not exit within {}s + {}ms SIGKILL grace; detaching (unreaped)",
                i + 1,
                WAITER_JOIN_TIMEOUT.as_secs(),
                SIGKILL_GRACE_TIMEOUT.as_millis()
            ));
            exits.push(launch::report_exit(log_dir, exe, pid, Some(137), None));
            continue;
        }
        let (status, ran) = waiter
            .join()
            .map_err(|_| LaunchError::Other("waiting for the game failed".into()))?;
        let status =
            status.map_err(|e| LaunchError::Other(format!("waiting for the game: {e}")))?;
        let code = status
            .code()
            .map(|c| c as u32)
            .or_else(|| status.signal().map(|s| 128 + s as u32));
        if code != Some(0) {
            launch::shell_note(&format!(
                "player {}'s game ended with {}",
                i + 1,
                code.map_or("no exit code".into(), |c| format!("exit code {c}"))
            ));
        }
        exits.push(launch::report_exit(log_dir, exe, pid, code, Some(ran)));
    }
    let first = exits.first().map_or(Exited(Some(0)), |e| Exited(e.0));
    Ok(if first.0 == Some(0) {
        exits.into_iter().find(|e| e.0 != Some(0)).unwrap_or(first)
    } else {
        first
    })
}

/// Runs `split.instances` copies in one `SessionHost` (`run_session`), with prewarmed
/// controller seating, smart ready-gate launch staggering, multi-monitor pane sizing,
/// and fair-share CPU affinity matching the Windows launcher.
pub fn start_session(
    t: Target,
    mut base_env: ChildEnv,
    split: &SplitScreen,
    prefs: Prefs,
    log_dir: &Path,
    _root: Option<&Path>,
) -> Result<Exited, LaunchError> {
    launch::set_log_dir(log_dir);
    let count = split.instances.clamp(1, SplitScreen::MAX_INSTANCES);

    let monitor_info = host::MonitorBounds::all_info();
    let monitors = host::order_session_monitors(
        monitor_info.iter().map(|m| m.bounds).collect(),
        split.monitor,
    );
    let mut monitor_names: Vec<Option<String>> = monitors
        .iter()
        .map(|b| {
            monitor_info
                .iter()
                .find(|m| m.bounds == *b)
                .or_else(|| {
                    monitor_info
                        .iter()
                        .find(|m| m.bounds.x == b.x && m.bounds.y == b.y)
                })
                .filter(|m| !m.name.is_empty())
                .map(|m| m.name.clone())
        })
        .collect();
    let bounds = monitors
        .first()
        .copied()
        .ok_or_else(|| LaunchError::Other("no monitors found".into()))?;
    let compositor = base_env
        .get(penv::COMPOSITOR)
        .map(|v| v.to_string_lossy().into_owned());
    let want_companion = split.companion || penv::env_bool(penv::COMPANION).unwrap_or(false);
    let (spawn_monitors, slots) = host::resolve_initial_launch_layout(
        &split.layout,
        &monitors,
        count as usize,
        want_companion,
    );
    while monitor_names.len() < spawn_monitors.len() {
        monitor_names.push(None);
    }
    let panes: Vec<(host::MonitorBounds, peerparty_protocol::session::PaneRect)> = slots
        .iter()
        .map(|sl| {
            let m_idx = usize::from(sl.monitor).min(spawn_monitors.len().saturating_sub(1));
            let b = spawn_monitors.get(m_idx).copied().unwrap_or(bounds);
            (b, sl.rect.to_pane_rect(b.width, b.height))
        })
        .collect();

    let all_inputs: Vec<launch::SlotInput> = (0..count).map(|s| split.input(s)).collect();
    if is_unified_launch_canceled() {
        return Ok(Exited(Some(0)));
    }
    let simultaneous = count <= 1 || split.stagger == launch::StaggerMode::Fixed(0);
    let initial_count = if simultaneous { count } else { 1 };

    let shared_waiters: Arc<peerparty_core::sync::Mutex<Vec<(u32, Waiter)>>> = Arc::new(
        peerparty_core::sync::Mutex::new(Vec::with_capacity(count as usize)),
    );
    let shared_pids: SharedPids = Arc::new(peerparty_core::sync::Mutex::new(Vec::with_capacity(
        count as usize,
    )));

    let audio_routing_any = split.audio_per_display
        || split
            .audio_outputs
            .iter()
            .take(count as usize)
            .any(|s| !s.trim().is_empty());
    let use_dmabuf = !compositor.as_deref().is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "pixels" | "dwm" | "off" | "none"
        )
    });
    let current_exe = use_dmabuf.then(|| env::current_exe().ok()).flatten();
    let data_dir = use_dmabuf.then(crate::platform::data_dir);
    let cpu_cores = if !split.no_cpu_balance && count >= 2 {
        let total = std::thread::available_parallelism()
            .map(|n| n.get() as u32)
            .unwrap_or(0);
        super::recommended_worker_cores(total, count)
    } else {
        None
    };

    let (command, mut prewarmed_input, initial_audio_snap, vk_layer_dir, host_dmabuf_caps) =
        std::thread::scope(|s| {
            let cmd_h = s.spawn(|| prepare_command(&t, &mut base_env));
            let audio_h = audio_routing_any
                .then(|| s.spawn(crate::backend::linux::audio_map::resolve_live_snapshot));
            let layer_h = use_dmabuf.then(|| {
                let exe_ref = current_exe.as_deref();
                let data_ref = data_dir.as_deref();
                s.spawn(move || {
                    let dir = data_ref?;
                    crate::backend::linux::vk_layer::stage_layer(exe_ref, dir)
                })
            });
            let caps_h = use_dmabuf.then(|| s.spawn(peerparty_gfx::vkblit::probe_host_dmabuf_caps));
            let prewarmed = (count > 1).then(|| host::PrewarmedInput::prepare(&all_inputs));
            let cmd = cmd_h
                .join()
                .map_err(|_| LaunchError::Other("command preparation panicked".into()));
            let audio_snap = audio_h.and_then(|h| h.join().ok());
            let layer_dir = layer_h.and_then(|h| h.join().ok().flatten());
            let dmabuf_caps = if layer_dir.is_some() {
                caps_h.and_then(|h| h.join().ok().flatten())
            } else {
                None
            };
            (cmd, prewarmed, audio_snap, layer_dir, dmabuf_caps)
        });
    let command = command?;

    let ctx = Arc::new(SlotSpawnContext {
        command,
        base_env,
        game_exe: t.exe.clone(),
        split: split.clone(),
        compositor: compositor.clone(),
        monitors: spawn_monitors,
        monitor_names,
        slots: slots.clone(),
        count,
        simultaneous,
        host_pid: std::process::id(),
        audio_routing_any,
        initial_audio_snap,
        vk_layer_dir,
        host_dmabuf_caps,
        cpu_cores,
        shared_waiters: shared_waiters.clone(),
        shared_pids: shared_pids.clone(),
    });

    let launches =
        match spawn_initial_slots(&ctx, &panes, &slots, &mut prewarmed_input, initial_count) {
            Ok(Some(l)) => l,
            Ok(None) => {
                let pids = std::mem::take(&mut *shared_pids.lock());
                let waiters = std::mem::take(&mut *shared_waiters.lock());
                stop_and_wait_copies(&pids, waiters);
                return Ok(Exited(Some(0)));
            }
            Err(e) => {
                let pids = std::mem::take(&mut *shared_pids.lock());
                let waiters = std::mem::take(&mut *shared_waiters.lock());
                return Err(abandon(&pids, waiters, e));
            }
        };

    let spawner: Option<host::PendingSpawner> = (!simultaneous).then(|| {
        let ctx = ctx.clone();
        Box::new(move |slot, pane, virt, initial_snap| {
            ctx.spawn_slot(slot, pane, virt, initial_snap)
                .map_err(|e| host::SessionSpawnError(e.to_string()))
        }) as host::PendingSpawner
    });

    launch::remember(&t.listed);
    let _control = control::listen(|| false, host::close_session);
    let look = host::SessionLook {
        layout: split.layout.clone(),
        bounds,
        monitors,
        dwm: compositor
            .as_deref()
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("dwm")),
        pixels: host::pixel_frames(compositor.as_deref()),
        no_kbm: split.no_kbm,
        stagger: split.stagger,
        perf: host::SessionPerf {
            sync: !split.no_sync,
            render_scale: split.render_scale,
            upscale: !split.no_upscale,
            fps: split.fps,
            vram_budget: !split.no_vram_budget,
            cpu_balance: !split.no_cpu_balance,
        },
        total_count: count as usize,
        all_inputs,
        prewarmed_input,
        audio_per_display: split.audio_per_display,
        audio_outputs: split.audio_outputs.clone(),
        companion: split.companion,
        backend: crate::ui::backend(),
    };
    host::run_session(launches, look, spawner, &t.exe, prefs, false);

    let groups = std::mem::take(&mut *shared_pids.lock());
    let waiters = std::mem::take(&mut *shared_waiters.lock());
    collect_session_exits(&groups, waiters, log_dir, &t.exe)
}
