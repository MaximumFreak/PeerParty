//! Lightweight native Wayland Launching Curtain (`wl_shm` + `xdg_toplevel` fullscreen).
//!
//! Shown immediately at the start of a SteamOS multi-display appliance handoff — before
//! `kscreen-doctor` configures external outputs and before the game session opens its
//! Vulkan compositor — so players see a dark, branded backdrop from the very first frame
//! instead of an empty KWin compositor background or display mode-set flicker.
//!
//! Dynamically tracks `wl_output` hotplugs (attaching a fullscreen surface to every output
//! KWin exposes) and marks every surface with an empty input region so it never intercepts
//! pointer or keyboard input. Dismisses automatically when the child session touches its
//! readiness sentinel, on explicit `dismiss()`, or after a safety timeout.

#![cfg_attr(not(unix), allow(dead_code))]

/// Compact XRGB8888 buffer size scaled via `wp_viewporter` across every fullscreen output.
pub const CURTAIN_W: u32 = 320;
pub const CURTAIN_H: u32 = 180;

/// Renders PeerParty's dark OLED-friendly backdrop (deep slate-navy `#0c0e14` with a soft
/// central indigo/cyan radial glow and subtle twin-ring emblem) into little-endian
/// `XRGB8888` bytes (`[b, g, r, 0xff]`).
pub fn render_curtain_xrgb(width: u32, height: u32) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    if w == 0 || h == 0 {
        return Vec::new();
    }
    let mut out = vec![0u8; w * h * 4];
    let cx = width as f32 * 0.5;
    let cy = height as f32 * 0.5;
    let min_dim = (width.min(height) as f32).max(1.0);
    let ring_r = min_dim * 0.13;
    let ring_dx = ring_r * 0.52;
    let ring_thick = (min_dim * 0.022).max(1.25);

    for y in 0..h {
        let fy = y as f32 + 0.5;
        let ny = (fy - cy) / (height as f32 * 0.5);
        for x in 0..w {
            let fx = x as f32 + 0.5;
            let nx = (fx - cx) / (width as f32 * 0.5);
            // Soft centered radial glow over deep OLED-friendly slate (#0c0e14 -> #161d2e).
            let r2 = nx * nx + ny * ny;
            let glow = (-r2 * 1.8).exp();
            let mut r = 12.0 + glow * 14.0;
            let mut g = 14.0 + glow * 20.0;
            let mut b = 20.0 + glow * 34.0;

            // Subtle twin interlocking rings representing PeerParty split-screen.
            let d_left = ((fx - (cx - ring_dx)).hypot(fy - cy) - ring_r).abs();
            let d_right = ((fx - (cx + ring_dx)).hypot(fy - cy) - ring_r).abs();
            let a_left = (1.0 - (d_left / ring_thick)).clamp(0.0, 1.0);
            let a_right = (1.0 - (d_right / ring_thick)).clamp(0.0, 1.0);
            if a_left > 0.0 {
                // Soft sky-cyan (#38bdf8) at subtle opacity so it feels calm, not glaring.
                let a = a_left * 0.65;
                r = r * (1.0 - a) + 56.0 * a;
                g = g * (1.0 - a) + 189.0 * a;
                b = b * (1.0 - a) + 248.0 * a;
            }
            if a_right > 0.0 {
                // Soft indigo (#818cf8)
                let a = a_right * 0.65;
                r = r * (1.0 - a) + 129.0 * a;
                g = g * (1.0 - a) + 140.0 * a;
                b = b * (1.0 - a) + 248.0 * a;
            }

            let off = (y * w + x) * 4;
            out[off] = b.round().clamp(0.0, 255.0) as u8;
            out[off + 1] = g.round().clamp(0.0, 255.0) as u8;
            out[off + 2] = r.round().clamp(0.0, 255.0) as u8;
            out[off + 3] = 0xff;
        }
    }
    out
}

#[cfg(unix)]
mod imp {
    use std::collections::HashMap;
    use std::fs::File;
    use std::io::Write;
    use std::os::fd::{AsFd, AsRawFd};
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant};

    use wayland_client::protocol::{wl_buffer, wl_compositor, wl_output, wl_region, wl_registry, wl_shm, wl_shm_pool, wl_surface};
    use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, delegate_noop};
    use wayland_protocols::wp::viewporter::client::{wp_viewport, wp_viewporter};
    use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

    use super::{CURTAIN_H, CURTAIN_W, render_curtain_xrgb};

    struct OutputCurtain {
        output: wl_output::WlOutput,
        surface: wl_surface::WlSurface,
        viewport: Option<wp_viewport::WpViewport>,
        xdg_surface: xdg_surface::XdgSurface,
        toplevel: xdg_toplevel::XdgToplevel,
        pending_size: Option<(u32, u32)>,
        logical_size: (u32, u32),
        committed: bool,
    }

    impl OutputCurtain {
        fn destroy(self) {
            self.toplevel.destroy();
            self.xdg_surface.destroy();
            if let Some(vp) = self.viewport {
                vp.destroy();
            }
            self.surface.destroy();
            if self.output.version() >= 3 {
                self.output.release();
            }
        }
    }

    struct CurtainState {
        label: &'static str,
        started: Instant,
        compositor: Option<wl_compositor::WlCompositor>,
        shm: Option<wl_shm::WlShm>,
        wm_base: Option<xdg_wm_base::XdgWmBase>,
        viewporter: Option<wp_viewporter::WpViewporter>,
        _shm_file: Option<File>,
        _pool: Option<wl_shm_pool::WlShmPool>,
        buffer: Option<wl_buffer::WlBuffer>,
        pending_outputs: Vec<(u32, wl_output::WlOutput)>,
        curtains: HashMap<u32, OutputCurtain>,
        total_attached: usize,
        initialized: bool,
        closed: bool,
    }

    impl CurtainState {
        fn ensure_buffer(&mut self, qh: &QueueHandle<Self>) -> bool {
            if self.buffer.is_some() {
                return true;
            }
            let Some(shm) = &self.shm else { return false };
            let pixels = render_curtain_xrgb(CURTAIN_W, CURTAIN_H);
            let Some(mut file) = create_shm_file() else { return false };
            if file.write_all(&pixels).is_err() || file.flush().is_err() {
                return false;
            }
            let pool = shm.create_pool(file.as_fd(), pixels.len() as i32, qh, ());
            let buf = pool.create_buffer(
                0,
                CURTAIN_W as i32,
                CURTAIN_H as i32,
                (CURTAIN_W * 4) as i32,
                wl_shm::Format::Xrgb8888,
                qh,
                (),
            );
            self._shm_file = Some(file);
            self._pool = Some(pool);
            self.buffer = Some(buf);
            true
        }

        fn attach_output(&mut self, global_name: u32, output: wl_output::WlOutput, qh: &QueueHandle<Self>) {
            if self.compositor.is_none() || self.wm_base.is_none() || !self.ensure_buffer(qh) {
                self.pending_outputs.push((global_name, output));
                return;
            }
            let compositor = self.compositor.as_ref().expect("checked");
            let wm_base = self.wm_base.as_ref().expect("checked");
            let surface = compositor.create_surface(qh, ());
            // Empty input region guarantees the curtain never intercepts pointer/touch events.
            let empty_region = compositor.create_region(qh, ());
            surface.set_input_region(Some(&empty_region));
            empty_region.destroy();

            let viewport = self.viewporter.as_ref().map(|vp| vp.get_viewport(&surface, qh, ()));
            let xdg_surface = wm_base.get_xdg_surface(&surface, qh, global_name);
            let toplevel = xdg_surface.get_toplevel(qh, global_name);
            toplevel.set_title("PeerParty".to_string());
            toplevel.set_app_id("peerparty-curtain".to_string());
            toplevel.set_fullscreen(Some(&output));
            surface.commit();

            self.curtains.insert(
                global_name,
                OutputCurtain {
                    output,
                    surface,
                    viewport,
                    xdg_surface,
                    toplevel,
                    pending_size: None,
                    logical_size: (1280, 800),
                    committed: false,
                },
            );
            self.total_attached += 1;
            crate::launch::shell_note(&format!(
                "curtain[{}]: attached output global={global_name} active={} t+{}ms",
                self.label,
                self.curtains.len(),
                self.started.elapsed().as_millis(),
            ));
        }

        fn flush_pending_outputs(&mut self, qh: &QueueHandle<Self>) {
            if self.compositor.is_none() || self.wm_base.is_none() || self.shm.is_none() {
                return;
            }
            let pending = std::mem::take(&mut self.pending_outputs);
            for (name, out) in pending {
                self.attach_output(name, out, qh);
            }
        }
    }

    delegate_noop!(CurtainState: ignore wl_compositor::WlCompositor);
    delegate_noop!(CurtainState: ignore wl_surface::WlSurface);
    delegate_noop!(CurtainState: ignore wl_region::WlRegion);
    delegate_noop!(CurtainState: ignore wl_shm::WlShm);
    delegate_noop!(CurtainState: ignore wl_shm_pool::WlShmPool);
    delegate_noop!(CurtainState: ignore wl_buffer::WlBuffer);
    delegate_noop!(CurtainState: ignore wp_viewporter::WpViewporter);
    delegate_noop!(CurtainState: ignore wp_viewport::WpViewport);

    impl Dispatch<wl_output::WlOutput, u32> for CurtainState {
        fn event(_: &mut Self, _: &wl_output::WlOutput, _: wl_output::Event, _: &u32, _: &Connection, _: &QueueHandle<Self>) {}
    }

    impl Dispatch<xdg_wm_base::XdgWmBase, ()> for CurtainState {
        fn event(_: &mut Self, wm: &xdg_wm_base::XdgWmBase, event: xdg_wm_base::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
            if let xdg_wm_base::Event::Ping { serial } = event {
                wm.pong(serial);
            }
        }
    }

    impl Dispatch<wl_registry::WlRegistry, ()> for CurtainState {
        fn event(
            state: &mut Self,
            registry: &wl_registry::WlRegistry,
            event: wl_registry::Event,
            _: &(),
            _: &Connection,
            qh: &QueueHandle<Self>,
        ) {
            match event {
                wl_registry::Event::Global { name, interface, version } => {
                    match interface.as_str() {
                        "wl_compositor" if state.compositor.is_none() => {
                            state.compositor = Some(registry.bind::<wl_compositor::WlCompositor, _, _>(name, version.min(4), qh, ()));
                        }
                        "wl_shm" if state.shm.is_none() => {
                            state.shm = Some(registry.bind::<wl_shm::WlShm, _, _>(name, 1, qh, ()));
                        }
                        "xdg_wm_base" if state.wm_base.is_none() => {
                            state.wm_base = Some(registry.bind::<xdg_wm_base::XdgWmBase, _, _>(name, version.min(2), qh, ()));
                        }
                        "wp_viewporter" if state.viewporter.is_none() => {
                            state.viewporter = Some(registry.bind::<wp_viewporter::WpViewporter, _, _>(name, 1, qh, ()));
                        }
                        "wl_output" => {
                            let out = registry.bind::<wl_output::WlOutput, _, _>(name, version.min(4), qh, name);
                            if state.initialized {
                                state.attach_output(name, out, qh);
                            } else {
                                state.pending_outputs.push((name, out));
                            }
                        }
                        _ => {}
                    }
                    if state.initialized {
                        state.flush_pending_outputs(qh);
                    }
                }
                wl_registry::Event::GlobalRemove { name } => {
                    if let Some(old) = state.curtains.remove(&name) {
                        old.destroy();
                        crate::launch::shell_note(&format!(
                            "curtain[{}]: detached removed output global={name} active={}",
                            state.label,
                            state.curtains.len(),
                        ));
                    }
                    state.pending_outputs.retain(|(n, _)| *n != name);
                }
                _ => {}
            }
        }
    }

    impl Dispatch<xdg_toplevel::XdgToplevel, u32> for CurtainState {
        fn event(
            state: &mut Self,
            _: &xdg_toplevel::XdgToplevel,
            event: xdg_toplevel::Event,
            &global_name: &u32,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match event {
                xdg_toplevel::Event::Configure { width, height, .. } => {
                    if width > 0
                        && height > 0
                        && let Some(c) = state.curtains.get_mut(&global_name)
                    {
                        c.pending_size = Some((width as u32, height as u32));
                    }
                }
                xdg_toplevel::Event::Close => {
                    state.closed = true;
                }
                _ => {}
            }
        }
    }

    impl Dispatch<xdg_surface::XdgSurface, u32> for CurtainState {
        fn event(
            state: &mut Self,
            xdg_surf: &xdg_surface::XdgSurface,
            event: xdg_surface::Event,
            &global_name: &u32,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let xdg_surface::Event::Configure { serial } = event {
                xdg_surf.ack_configure(serial);
                let Some(buf) = state.buffer.as_ref() else { return };
                let Some(c) = state.curtains.get_mut(&global_name) else { return };
                if let Some((w, h)) = c.pending_size.take() {
                    c.logical_size = (w, h);
                }
                if let Some(vp) = &c.viewport {
                    vp.set_destination(c.logical_size.0.max(1) as i32, c.logical_size.1.max(1) as i32);
                }
                c.surface.attach(Some(buf), 0, 0);
                if c.surface.version() >= 4 {
                    c.surface.damage_buffer(0, 0, CURTAIN_W as i32, CURTAIN_H as i32);
                } else {
                    c.surface.damage(0, 0, c.logical_size.0.max(1) as i32, c.logical_size.1.max(1) as i32);
                }
                c.surface.commit();
                if !c.committed {
                    c.committed = true;
                    crate::launch::shell_note(&format!(
                        "curtain[{}]: painted output global={global_name} logical={}x{} t+{}ms",
                        state.label,
                        c.logical_size.0,
                        c.logical_size.1,
                        state.started.elapsed().as_millis(),
                    ));
                }
            }
        }
    }

    fn create_shm_file() -> Option<File> {
        #[cfg(target_os = "linux")]
        {
            use std::os::fd::{FromRawFd, OwnedFd};
            let fd = unsafe { libc::syscall(libc::SYS_memfd_create, c"peerparty-curtain".as_ptr(), libc::MFD_CLOEXEC as libc::c_uint) };
            if fd >= 0 {
                return Some(File::from(unsafe { OwnedFd::from_raw_fd(fd as libc::c_int) }));
            }
        }
        let dir = std::env::var_os("XDG_RUNTIME_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/tmp"));
        let path = dir.join(format!("peerparty-curtain-{}.shm", std::process::id()));
        let file = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&path).ok()?;
        let _ = std::fs::remove_file(&path);
        Some(file)
    }

    /// Background native Wayland curtain covering every connected output until dismissed.
    pub struct WaylandCurtain {
        stop: Arc<AtomicBool>,
        thread: Option<JoinHandle<&'static str>>,
    }

    impl WaylandCurtain {
        /// Starts a fullscreen Wayland curtain on a background thread. Returns `None` if no
        /// live Wayland compositor is reachable.
        pub fn start(dismiss_file: Option<PathBuf>, max_lifetime: Duration, label: &'static str) -> Option<Self> {
            let conn = Connection::connect_to_env().ok()?;
            let stop = Arc::new(AtomicBool::new(false));
            let stop_bg = stop.clone();
            let thread = std::thread::Builder::new()
                .name(format!("peerparty-curtain-{label}"))
                .spawn(move || run_curtain(conn, stop_bg, dismiss_file, max_lifetime, label))
                .ok()?;
            Some(Self { stop, thread: Some(thread) })
        }

        /// Dismisses the curtain and waits briefly for its Wayland surfaces to be destroyed.
        pub fn dismiss(&mut self) {
            self.stop.store(true, Ordering::Release);
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
        }

        /// Waits for the curtain thread to exit on its own (compositor disconnect/hangup or
        /// `max_lifetime`) without dismissing its surfaces early. Returns `true` if the
        /// Wayland compositor disconnected (e.g. KWin exited cleanly), or `false` if the
        /// safety timeout elapsed with the compositor still alive.
        pub fn wait(&mut self) -> bool {
            let Some(t) = self.thread.take() else { return false };
            matches!(
                t.join().ok(),
                Some("compositor-closed" | "compositor-hangup" | "read-error" | "dispatch-error" | "roundtrip-error")
            )
        }
    }

    impl Drop for WaylandCurtain {
        fn drop(&mut self) {
            self.dismiss();
        }
    }

    fn run_curtain(
        conn: Connection,
        stop: Arc<AtomicBool>,
        dismiss_file: Option<PathBuf>,
        max_lifetime: Duration,
        label: &'static str,
    ) -> &'static str {
        let started = Instant::now();
        let mut queue = conn.new_event_queue::<CurtainState>();
        let qh = queue.handle();
        let _reg = conn.display().get_registry(&qh, ());
        let mut state = CurtainState {
            label,
            started,
            compositor: None,
            shm: None,
            wm_base: None,
            viewporter: None,
            _shm_file: None,
            _pool: None,
            buffer: None,
            pending_outputs: Vec::new(),
            curtains: HashMap::new(),
            total_attached: 0,
            initialized: false,
            closed: false,
        };
        if queue.roundtrip(&mut state).is_err() {
            crate::launch::shell_note(&format!("curtain[{label}]: initial roundtrip failed"));
            return "roundtrip-error";
        }
        state.initialized = true;
        state.flush_pending_outputs(&qh);
        let _ = queue.roundtrip(&mut state);
        let _ = conn.flush();

        let reason = loop {
            if stop.load(Ordering::Acquire) {
                break "explicit";
            }
            if state.closed {
                break "compositor-closed";
            }
            if let Some(p) = &dismiss_file
                && p.exists()
            {
                let _ = std::fs::remove_file(p);
                break "session-ready";
            }
            if started.elapsed() >= max_lifetime {
                break "timeout";
            }
            if queue.dispatch_pending(&mut state).is_err() {
                break "dispatch-error";
            }
            let _ = conn.flush();
            if let Some(guard) = queue.prepare_read() {
                let mut pfd = libc::pollfd { fd: guard.connection_fd().as_raw_fd(), events: libc::POLLIN, revents: 0 };
                let rc = unsafe { libc::poll(&mut pfd, 1, 40) };
                if rc > 0 {
                    if pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                        drop(guard);
                        break "compositor-hangup";
                    }
                    if pfd.revents & libc::POLLIN != 0 {
                        if guard.read().is_err() {
                            break "read-error";
                        }
                    } else {
                        drop(guard);
                    }
                } else {
                    drop(guard);
                }
            }
        };

        let active = state.curtains.len();
        let total = state.total_attached;
        for (_, c) in state.curtains.drain() {
            c.destroy();
        }
        if let Some(buf) = state.buffer.take() {
            buf.destroy();
        }
        if let Some(pool) = state._pool.take() {
            pool.destroy();
        }
        let _ = conn.flush();
        crate::launch::shell_note(&format!(
            "curtain[{label}]: dismissed reason={reason} elapsed={}ms attached={total} active={active}",
            started.elapsed().as_millis(),
        ));
        reason
    }
}

#[cfg(unix)]
pub use imp::WaylandCurtain;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_dark_branded_xrgb_curtain_buffer() {
        assert!(render_curtain_xrgb(0, 180).is_empty());
        assert!(render_curtain_xrgb(320, 0).is_empty());

        let buf = render_curtain_xrgb(CURTAIN_W, CURTAIN_H);
        assert_eq!(buf.len(), (CURTAIN_W * CURTAIN_H * 4) as usize);

        // Corner pixel is deep OLED-friendly slate with full XRGB alpha byte.
        assert_eq!(buf[3], 0xff);
        assert!(buf[0] <= 28 && buf[1] <= 22 && buf[2] <= 20, "corner should be dark slate: {:?}", &buf[0..4]);

        // Center region has a brighter glow/emblem than the dark corner.
        let center_off = (((CURTAIN_H / 2) * CURTAIN_W + (CURTAIN_W / 2)) * 4) as usize;
        assert_eq!(buf[center_off + 3], 0xff);
        let corner_luma = u32::from(buf[0]) + u32::from(buf[1]) + u32::from(buf[2]);
        let center_luma = u32::from(buf[center_off]) + u32::from(buf[center_off + 1]) + u32::from(buf[center_off + 2]);
        assert!(center_luma > corner_luma, "center glow/emblem should lift above dark corner");
    }
}
