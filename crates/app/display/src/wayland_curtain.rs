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

/// HD XRGB8888 buffer width scaled via `wp_viewporter` across every fullscreen output.
pub const CURTAIN_W: u32 = 1280;
/// HD XRGB8888 buffer height scaled via `wp_viewporter` across every fullscreen output.
pub const CURTAIN_H: u32 = 720;

/// Minimal 5x7 uppercase bitmap font used for the native Wayland loading curtain so it
/// renders crisp branded typography with zero external font dependencies.
fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch.to_ascii_uppercase() {
        'A' => [
            0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001,
        ],
        'D' => [
            0b11110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b11110,
        ],
        'E' => [
            0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111,
        ],
        'G' => [
            0b01110, 0b10001, 0b10000, 0b10111, 0b10001, 0b10001, 0b01110,
        ],
        'I' => [
            0b01110, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110,
        ],
        'M' => [
            0b10001, 0b11011, 0b10101, 0b10101, 0b10001, 0b10001, 0b10001,
        ],
        'N' => [
            0b10001, 0b11001, 0b10101, 0b10011, 0b10001, 0b10001, 0b10001,
        ],
        'O' => [
            0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110,
        ],
        'P' => [
            0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000, 0b10000,
        ],
        'R' => [
            0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001,
        ],
        'S' => [
            0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110,
        ],
        'T' => [
            0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100,
        ],
        'U' => [
            0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110,
        ],
        'Y' => [
            0b10001, 0b10001, 0b01010, 0b00100, 0b00100, 0b00100, 0b00100,
        ],
        '.' => [
            0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b01100, 0b01100,
        ],
        _ => [0; 7],
    }
}

struct XrgbBuf<'a> {
    buf: &'a mut [u8],
    w: usize,
    h: usize,
}

struct CurtainTextStyle {
    center_y: i32,
    scale: i32,
    tracking: i32,
    rgb: (u8, u8, u8),
}

fn blend_xrgb(dst: &mut XrgbBuf<'_>, x: i32, y: i32, rgba: (u8, u8, u8, f32)) {
    let (r, g, b, a) = rgba;
    if x < 0 || y < 0 || x as usize >= dst.w || y as usize >= dst.h || a <= 0.0 {
        return;
    }
    let off = (y as usize * dst.w + x as usize) * 4;
    let Some([px_b, px_g, px_r, px_a]) = dst.buf.get_mut(off..off + 4) else {
        return;
    };
    let a = a.clamp(0.0, 1.0);
    let inv = 1.0 - a;
    *px_b = (*px_b as f32 * inv + b as f32 * a)
        .round()
        .clamp(0.0, 255.0) as u8;
    *px_g = (*px_g as f32 * inv + g as f32 * a)
        .round()
        .clamp(0.0, 255.0) as u8;
    *px_r = (*px_r as f32 * inv + r as f32 * a)
        .round()
        .clamp(0.0, 255.0) as u8;
    *px_a = 0xff;
}

fn draw_centered_text(dst: &mut XrgbBuf<'_>, text: &str, style: CurtainTextStyle) {
    let CurtainTextStyle {
        center_y,
        scale,
        tracking,
        rgb,
    } = style;
    let chars: Vec<char> = text.chars().collect();
    if chars.is_empty() || scale <= 0 {
        return;
    }
    let glyph_w = 5 * scale;
    let glyph_h = 7 * scale;
    let total_w = chars.len() as i32 * glyph_w + (chars.len() as i32 - 1) * tracking;
    let start_x = (dst.w as i32 - total_w) / 2;
    let start_y = center_y - glyph_h / 2;
    for (idx, ch) in chars.into_iter().enumerate() {
        let rows = glyph_5x7(ch);
        let gx = start_x + idx as i32 * (glyph_w + tracking);
        for (ry, bits) in rows.iter().enumerate() {
            for rx in 0..5 {
                if (bits >> (4 - rx)) & 1 != 0 {
                    let px = gx + rx * scale;
                    let py = start_y + ry as i32 * scale;
                    for dy in 0..scale {
                        for dx in 0..scale {
                            blend_xrgb(dst, px + dx, py + dy, (rgb.0, rgb.1, rgb.2, 1.0));
                        }
                    }
                }
            }
        }
    }
}

/// Renders PeerParty's dark OLED-friendly branded loading screen (official PeerParty emblem,
/// title, status message for `label`, and cyan-to-indigo accent bar) into little-endian
/// `XRGB8888` bytes (`[b, g, r, 0xff]`).
pub fn render_curtain_xrgb_for(width: u32, height: u32, label: &str) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    if w == 0 || h == 0 {
        return Vec::new();
    }
    let Some(byte_len) = w.checked_mul(h).and_then(|px| px.checked_mul(4)) else {
        return Vec::new();
    };
    let mut out = vec![0u8; byte_len];
    let cx = width as f32 * 0.5;
    let cy = height as f32 * 0.44;
    let inv_rx = 1.0 / (width as f32 * 0.52);
    let inv_ry = 1.0 / (height as f32 * 0.52);
    let exp_x: Vec<f32> = (0..w)
        .map(|x| {
            let nx = (x as f32 + 0.5 - cx) * inv_rx;
            (-nx * nx * 1.9).exp()
        })
        .collect();

    for (y, row) in out.as_chunks_mut::<4>().0.chunks_exact_mut(w).enumerate() {
        let ny = (y as f32 + 0.5 - cy) * inv_ry;
        let exp_y = (-ny * ny * 1.9).exp();
        // Soft centered radial glow over deep OLED-friendly slate (#0b0e15 -> #151e34).
        for (px, &ex) in row.iter_mut().zip(&exp_x) {
            let glow = ex * exp_y;
            let r = 11.0 + glow * 13.0;
            let g = 14.0 + glow * 19.0;
            let b = 21.0 + glow * 34.0;
            *px = [
                b.round().clamp(0.0, 255.0) as u8,
                g.round().clamp(0.0, 255.0) as u8,
                r.round().clamp(0.0, 255.0) as u8,
                0xff,
            ];
        }
    }

    let mut dst = XrgbBuf {
        buf: &mut out,
        w,
        h,
    };
    let min_dim = width.min(height) as i32;
    let icon_size = ((min_dim as f32 * 0.19).round() as usize).clamp(32, 160);
    let icon_rgba = peerparty_rt::icon_art::icon_rgba(icon_size);
    let icon_x0 = (w as i32 - icon_size as i32) / 2;
    let icon_y0 = (h as f32 * 0.36) as i32 - (icon_size as i32 / 2);
    for iy in 0..icon_size {
        for ix in 0..icon_size {
            let s = (iy * icon_size + ix) * 4;
            let Some(&[ir, ig, ib, ia]) = icon_rgba.get(s..s + 4) else {
                continue;
            };
            let a = ia as f32 / 255.0;
            if a > 0.0 {
                blend_xrgb(
                    &mut dst,
                    icon_x0 + ix as i32,
                    icon_y0 + iy as i32,
                    (ir, ig, ib, a),
                );
            }
        }
    }

    let title_scale = (min_dim / 140).clamp(2, 6);
    let title_y = icon_y0 + icon_size as i32 + (min_dim / 14).max(20);
    draw_centered_text(
        &mut dst,
        "PEERPARTY",
        CurtainTextStyle {
            center_y: title_y,
            scale: title_scale,
            tracking: title_scale * 2,
            rgb: (241, 245, 249),
        },
    );

    let sub_text = if label == "return" {
        "RETURNING TO GAMING MODE..."
    } else {
        "STARTING YOUR SESSION..."
    };
    let sub_scale = (min_dim / 260).clamp(1, 3);
    let sub_y = title_y + 7 * title_scale + (min_dim / 24).max(16);
    draw_centered_text(
        &mut dst,
        sub_text,
        CurtainTextStyle {
            center_y: sub_y,
            scale: sub_scale,
            tracking: sub_scale + 1,
            rgb: (148, 163, 184),
        },
    );

    // Sleek rounded cyan -> indigo accent bar under the loading message.
    let bar_w = (width as f32 * 0.22).round() as i32;
    let bar_h = (min_dim / 160).clamp(2, 5);
    let bar_x0 = (w as i32 - bar_w) / 2;
    let bar_y0 = sub_y + 7 * sub_scale + (min_dim / 28).max(14);
    for dy in 0..bar_h {
        for dx in 0..bar_w {
            let t = dx as f32 / bar_w.max(1) as f32;
            let edge = (t * 8.0).min((1.0 - t) * 8.0).clamp(0.0, 1.0);
            let r = (56.0 * (1.0 - t) + 129.0 * t).round() as u8;
            let g = (189.0 * (1.0 - t) + 140.0 * t).round() as u8;
            let b = 248u8;
            blend_xrgb(&mut dst, bar_x0 + dx, bar_y0 + dy, (r, g, b, 0.85 * edge));
        }
    }

    out
}

/// Renders PeerParty's launch loading curtain into little-endian `XRGB8888` bytes.
#[cfg(test)]
pub fn render_curtain_xrgb(width: u32, height: u32) -> Vec<u8> {
    render_curtain_xrgb_for(width, height, "launch")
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

    use wayland_client::protocol::{
        wl_buffer, wl_compositor, wl_output, wl_region, wl_registry, wl_shm, wl_shm_pool,
        wl_surface,
    };
    use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, delegate_noop};
    use wayland_protocols::wp::viewporter::client::{wp_viewport, wp_viewporter};
    use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

    use super::{CURTAIN_H, CURTAIN_W, render_curtain_xrgb_for};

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

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum CurtainPhase {
        Initializing,
        Active,
        Closed,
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
        buffer_failed: bool,
        pending_outputs: Vec<(u32, wl_output::WlOutput)>,
        curtains: HashMap<u32, OutputCurtain>,
        total_attached: usize,
        phase: CurtainPhase,
    }

    impl CurtainState {
        fn ensure_buffer(&mut self, qh: &QueueHandle<Self>) -> bool {
            if self.buffer.is_some() {
                return true;
            }
            if self.buffer_failed {
                return false;
            }
            let Some(shm) = &self.shm else { return false };
            let pixels = render_curtain_xrgb_for(CURTAIN_W, CURTAIN_H, self.label);
            let Some(mut file) = create_shm_file() else {
                self.buffer_failed = true;
                return false;
            };
            if file.write_all(&pixels).is_err() || file.flush().is_err() {
                self.buffer_failed = true;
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

        fn attach_output(
            &mut self,
            global_name: u32,
            output: wl_output::WlOutput,
            qh: &QueueHandle<Self>,
        ) {
            if self.compositor.is_none() || self.wm_base.is_none() || !self.ensure_buffer(qh) {
                self.pending_outputs.push((global_name, output));
                return;
            }
            let (Some(compositor), Some(wm_base)) =
                (self.compositor.as_ref(), self.wm_base.as_ref())
            else {
                self.pending_outputs.push((global_name, output));
                return;
            };
            let surface = compositor.create_surface(qh, ());
            // Empty input region guarantees the curtain never intercepts pointer/touch events.
            let empty_region = compositor.create_region(qh, ());
            surface.set_input_region(Some(&empty_region));
            empty_region.destroy();

            let viewport = self
                .viewporter
                .as_ref()
                .map(|vp| vp.get_viewport(&surface, qh, ()));
            let xdg_surface = wm_base.get_xdg_surface(&surface, qh, global_name);
            let toplevel = xdg_surface.get_toplevel(qh, global_name);
            toplevel.set_title("PeerParty".to_string());
            toplevel.set_app_id("peerparty-curtain".to_string());
            toplevel.set_fullscreen(Some(&output));
            surface.commit();

            if let Some(old) = self.curtains.insert(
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
            ) {
                old.destroy();
            }
            self.total_attached += 1;
            peerparty_rt::logging::shell_note(&format!(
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
        fn event(
            _: &mut Self,
            _: &wl_output::WlOutput,
            _: wl_output::Event,
            _: &u32,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    impl Dispatch<xdg_wm_base::XdgWmBase, ()> for CurtainState {
        fn event(
            _: &mut Self,
            wm: &xdg_wm_base::XdgWmBase,
            event: xdg_wm_base::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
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
                wl_registry::Event::Global {
                    name,
                    interface,
                    version,
                } => {
                    match interface.as_str() {
                        "wl_compositor" if state.compositor.is_none() => {
                            state.compositor =
                                Some(registry.bind::<wl_compositor::WlCompositor, _, _>(
                                    name,
                                    version.min(4),
                                    qh,
                                    (),
                                ));
                        }
                        "wl_shm" if state.shm.is_none() => {
                            state.shm = Some(registry.bind::<wl_shm::WlShm, _, _>(name, 1, qh, ()));
                        }
                        "xdg_wm_base" if state.wm_base.is_none() => {
                            state.wm_base = Some(registry.bind::<xdg_wm_base::XdgWmBase, _, _>(
                                name,
                                version.min(2),
                                qh,
                                (),
                            ));
                        }
                        "wp_viewporter" if state.viewporter.is_none() => {
                            state.viewporter = Some(
                                registry.bind::<wp_viewporter::WpViewporter, _, _>(name, 1, qh, ()),
                            );
                        }
                        "wl_output" => {
                            let out = registry.bind::<wl_output::WlOutput, _, _>(
                                name,
                                version.min(4),
                                qh,
                                name,
                            );
                            if state.phase == CurtainPhase::Active {
                                state.attach_output(name, out, qh);
                            } else {
                                state.pending_outputs.push((name, out));
                            }
                        }
                        _ => {}
                    }
                    if state.phase == CurtainPhase::Active {
                        state.flush_pending_outputs(qh);
                    }
                }
                wl_registry::Event::GlobalRemove { name } => {
                    if let Some(old) = state.curtains.remove(&name) {
                        old.destroy();
                        peerparty_rt::logging::shell_note(&format!(
                            "curtain[{}]: detached removed output global={name} active={}",
                            state.label,
                            state.curtains.len(),
                        ));
                    }
                    state.pending_outputs.retain(|(n, out)| {
                        if *n == name {
                            if out.version() >= 3 {
                                out.release();
                            }
                            false
                        } else {
                            true
                        }
                    });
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
                    state.phase = CurtainPhase::Closed;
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
                let Some(buf) = state.buffer.as_ref() else {
                    return;
                };
                let Some(c) = state.curtains.get_mut(&global_name) else {
                    return;
                };
                if let Some((w, h)) = c.pending_size.take() {
                    c.logical_size = (w, h);
                }
                if let Some(vp) = &c.viewport {
                    vp.set_destination(
                        c.logical_size.0.max(1) as i32,
                        c.logical_size.1.max(1) as i32,
                    );
                }
                c.surface.attach(Some(buf), 0, 0);
                if c.surface.version() >= 4 {
                    c.surface
                        .damage_buffer(0, 0, CURTAIN_W as i32, CURTAIN_H as i32);
                } else {
                    c.surface.damage(
                        0,
                        0,
                        c.logical_size.0.max(1) as i32,
                        c.logical_size.1.max(1) as i32,
                    );
                }
                c.surface.commit();
                if !c.committed {
                    c.committed = true;
                    peerparty_rt::logging::shell_note(&format!(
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
            // SAFETY: `c"peerparty-curtain"` is a valid NUL-terminated static C string
            // and `SYS_memfd_create` accepts `(const char *, unsigned int)` flags.
            let fd = unsafe {
                libc::syscall(
                    libc::SYS_memfd_create,
                    c"peerparty-curtain".as_ptr(),
                    libc::MFD_CLOEXEC as libc::c_uint,
                )
            };
            if fd >= 0 {
                // SAFETY: `memfd_create` succeeded and returned a fresh owned file descriptor.
                let owned = unsafe { OwnedFd::from_raw_fd(fd as libc::c_int) };
                return Some(File::from(owned));
            }
        }
        use std::os::unix::fs::OpenOptionsExt;
        use std::sync::atomic::AtomicU64;
        static SHM_NONCE: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::var_os("XDG_RUNTIME_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/tmp"));
        let pid = std::process::id();
        for _ in 0..8 {
            let n = SHM_NONCE.fetch_add(1, Ordering::Relaxed);
            let path = dir.join(format!("peerparty-curtain-{pid}-{n}.shm"));
            match std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
            {
                Ok(file) => {
                    let _ = std::fs::remove_file(&path);
                    return Some(file);
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(_) => return None,
            }
        }
        None
    }

    /// Background native Wayland curtain covering every connected output until dismissed.
    pub struct WaylandCurtain {
        stop: Arc<AtomicBool>,
        thread: Option<JoinHandle<&'static str>>,
    }

    impl WaylandCurtain {
        /// Starts a fullscreen Wayland curtain on a background thread. Returns `None` if no
        /// live Wayland compositor is reachable.
        pub fn start(
            dismiss_file: Option<PathBuf>,
            max_lifetime: Duration,
            label: &'static str,
        ) -> Option<Self> {
            let conn = Connection::connect_to_env().ok()?;
            let stop = Arc::new(AtomicBool::new(false));
            let stop_bg = stop.clone();
            let thread = std::thread::Builder::new()
                .name(format!("peerparty-curtain-{label}"))
                .spawn(move || run_curtain(conn, stop_bg, dismiss_file, max_lifetime, label))
                .ok()?;
            Some(Self {
                stop,
                thread: Some(thread),
            })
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
            let Some(t) = self.thread.take() else {
                return false;
            };
            matches!(
                t.join().ok(),
                Some(
                    "compositor-closed"
                        | "compositor-hangup"
                        | "read-error"
                        | "dispatch-error"
                        | "roundtrip-error"
                )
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
            buffer_failed: false,
            pending_outputs: Vec::new(),
            curtains: HashMap::new(),
            total_attached: 0,
            phase: CurtainPhase::Initializing,
        };
        if queue.roundtrip(&mut state).is_err() {
            peerparty_rt::logging::shell_note(&format!(
                "curtain[{label}]: initial roundtrip failed"
            ));
            return "roundtrip-error";
        }
        if state.phase == CurtainPhase::Initializing {
            state.phase = CurtainPhase::Active;
        }
        state.flush_pending_outputs(&qh);
        let _ = queue.roundtrip(&mut state);
        let _ = conn.flush();

        let reason = loop {
            if stop.load(Ordering::Acquire) {
                break "explicit";
            }
            if state.phase == CurtainPhase::Closed {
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
                let mut pfd = libc::pollfd {
                    fd: guard.connection_fd().as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                // SAFETY: `pfd` is a valid stack-allocated `pollfd` array of length 1.
                let rc = unsafe { libc::poll(&mut pfd, 1, 40) };
                if rc > 0 {
                    if pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                        drop(guard);
                        break "compositor-hangup";
                    }
                    if pfd.revents & libc::POLLIN != 0 {
                        match guard.read() {
                            Ok(_) => {}
                            Err(wayland_client::backend::WaylandError::Io(e))
                                if matches!(
                                    e.kind(),
                                    std::io::ErrorKind::WouldBlock
                                        | std::io::ErrorKind::Interrupted
                                ) => {}
                            Err(_) => break "read-error",
                        }
                    } else {
                        drop(guard);
                    }
                } else {
                    drop(guard);
                    if rc < 0
                        && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted
                    {
                        break "poll-error";
                    }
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
        peerparty_rt::logging::shell_note(&format!(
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
        assert!(
            buf[0] <= 28 && buf[1] <= 22 && buf[2] <= 20,
            "corner should be dark slate: {:?}",
            &buf[0..4]
        );

        // Center region has a brighter glow/emblem than the dark corner.
        let center_off = (((CURTAIN_H / 2) * CURTAIN_W + (CURTAIN_W / 2)) * 4) as usize;
        assert_eq!(buf[center_off + 3], 0xff);
        let corner_luma = u32::from(buf[0]) + u32::from(buf[1]) + u32::from(buf[2]);
        let center_luma = u32::from(buf[center_off])
            + u32::from(buf[center_off + 1])
            + u32::from(buf[center_off + 2]);
        assert!(
            center_luma > corner_luma,
            "center glow/emblem should lift above dark corner"
        );
    }
}
