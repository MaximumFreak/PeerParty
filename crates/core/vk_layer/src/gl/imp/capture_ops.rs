use super::*;

/// Connects the shared `DmabufClient` on first use and ensures a `GlContextEntry`
/// exists for `ctx_key` (capped at 8 contexts), returning split mutable borrows across
/// `GlInner` or `None` if capture cannot proceed.
#[expect(clippy::type_complexity, reason = "split mutable borrows")]
unsafe fn ensure_client_and_context(
    inner: &mut GlInner,
    ctx_key: usize,
    prefer_egl: bool,
) -> Option<(
    &mut DmabufClient,
    &mut Option<Arc<Mutex<GlxVkAllocator>>>,
    &mut bool,
    &mut HashMap<usize, GlContextEntry>,
)> {
    if !inner.client_attempted {
        inner.client_attempted = true;
        if let Some(mut c) = DmabufClient::connect() {
            c.wait_for_host_caps(Duration::from_millis(10));
            if !c.is_dead() {
                inner.client = Some(c);
            }
        }
    }
    if inner.client.as_ref().is_none_or(DmabufClient::is_dead) {
        return None;
    }
    if !inner.contexts.contains_key(&ctx_key) {
        if inner.contexts.len() >= 8 {
            return None;
        }
        // SAFETY: Caller guarantees an active GL context.
        let gl = unsafe { GlFuncs::load(prefer_egl) }?;
        inner.contexts.insert(
            ctx_key,
            GlContextEntry {
                gl,
                capture: None,
                force_linear: false,
                pending_linear_rebuild: false,
                failed_dims: None,
                last_drawable: None,
                last_real_swap_size: None,
                skipped_since_real: 0,
                last_upgrade_caps: None,
            },
        );
    }
    let GlInner {
        client,
        vk_alloc,
        vk_alloc_attempted,
        contexts,
        ..
    } = inner;
    let client = client.as_mut()?;
    Some((client, vk_alloc, vk_alloc_attempted, contexts))
}

/// Applies a single `SurfaceReject` message to a context entry's capture state so the
/// entry's active capture is scheduled for teardown (immediately on `current_ctx`, or
/// deferred on sibling contexts).
fn apply_surface_reject(
    cap_dims: (u32, u32),
    force_linear_req: bool,
    force_linear: &mut bool,
    failed_dims: &mut Option<(u32, u32)>,
    pending_linear_rebuild: &mut bool,
) {
    if force_linear_req {
        *force_linear = true;
        *failed_dims = None;
    } else {
        *failed_dims = Some(cap_dims);
    }
    *pending_linear_rebuild = true;
}

/// Drains non-blocking host replies (`Release`, `SurfaceReject`, `PaceRing`) and
/// dispatches them across every tracked GL context so replies for sibling contexts are
/// never dropped. Only tears down `current_ctx`'s capture inline (since only its GL
/// context is current on this thread); rejected sibling contexts are marked
/// `pending_linear_rebuild` to tear down (and rebuild only when `force_linear` is set)
/// safely on their own next frame.
/// Returns `false` if the host socket failed.
unsafe fn drain_host_messages(
    client: &mut DmabufClient,
    contexts: &mut HashMap<usize, GlContextEntry>,
    current_ctx: usize,
    vk_alloc: Option<&Mutex<GlxVkAllocator>>,
) -> bool {
    let mut rejected_current = false;
    let recv_res = {
        let ctx_cell = std::cell::RefCell::new(&mut *contexts);
        client.try_recv_messages(
            |rel| {
                if let Ok(mut ctxs) = ctx_cell.try_borrow_mut() {
                    for ctx_entry in ctxs.values_mut() {
                        if let Some(cap) = ctx_entry.capture.as_mut()
                            && rel.generation == cap.generation
                            && let Some(slot) = cap.slots.get_mut(usize::from(rel.slot))
                        {
                            slot.host_busy = false;
                        }
                    }
                }
            },
            |rej| {
                if let Ok(mut ctxs) = ctx_cell.try_borrow_mut() {
                    for (&key, ctx_entry) in ctxs.iter_mut() {
                        let matched_dims = ctx_entry
                            .capture
                            .as_ref()
                            .filter(|c| c.generation == rej.generation)
                            .map(|c| (c.width, c.height));
                        if let Some(cap_dims) = matched_dims {
                            apply_surface_reject(
                                cap_dims,
                                rej.force_linear,
                                &mut ctx_entry.force_linear,
                                &mut ctx_entry.failed_dims,
                                &mut ctx_entry.pending_linear_rebuild,
                            );
                            if key == current_ctx {
                                rejected_current = true;
                            }
                        }
                    }
                }
            },
        )
    };
    if recv_res.is_err() {
        return false;
    }
    if rejected_current && let Some(entry) = contexts.get_mut(&current_ctx) {
        entry.pending_linear_rebuild = false;
        let gl = entry.gl;
        if let Some(mut old) = entry.capture.take() {
            let alloc_guard = vk_alloc.map(Mutex::lock);
            // SAFETY: `current_ctx` is current on the calling thread.
            unsafe { old.destroy(&gl, alloc_guard.as_deref()) };
        }
    }
    true
}

fn can_check_tiled_upgrade(is_egl: bool, negotiated_with_caps: bool, force_linear: bool) -> bool {
    !(is_egl || negotiated_with_caps || force_linear)
}

/// Ensures `entry.capture` matches `(width, height)` and the latest host modifier
/// capabilities, rebuilding via EGL or Vulkan external-memory export when needed.
/// Returns `Err(result)` when capture creation is suppressed or failed for these dims.
unsafe fn ensure_surface_capture<'a>(
    entry: &'a mut GlContextEntry,
    client: &mut DmabufClient,
    vk_alloc: &mut Option<Arc<Mutex<GlxVkAllocator>>>,
    vk_alloc_attempted: &mut bool,
    size: (u32, u32),
    egl_ctx_info: Option<(*mut c_void, *mut c_void)>,
) -> Result<&'a mut GlSurfaceCapture, GlCaptureResult> {
    let (width, height) = size;
    let gl = entry.gl;
    let upgrade_tiled = entry.capture.as_ref().is_some_and(|c| {
        if !can_check_tiled_upgrade(c.is_egl, c.negotiated_with_caps, entry.force_linear) {
            return false;
        }
        let Some(host_caps) = client.host_caps() else {
            return false;
        };
        if entry
            .last_upgrade_caps
            .as_deref()
            .is_some_and(|prev| std::ptr::eq(prev, host_caps))
        {
            return false;
        }
        let alloc_guard = vk_alloc.as_deref().map(Mutex::lock);
        let upgrade = should_upgrade_on_host_caps(
            c.negotiated_with_caps,
            alloc_guard
                .as_deref()
                .is_some_and(GlxVkAllocator::supports_drm_modifiers),
            entry.force_linear,
            alloc_guard
                .as_deref()
                .and_then(GlxVkAllocator::local_modifiers),
            Some(host_caps),
            37,
        );
        if !upgrade {
            entry.last_upgrade_caps = client.host_caps_arc();
        }
        upgrade
    });
    let need_rebuild = entry.pending_linear_rebuild
        || upgrade_tiled
        || entry
            .capture
            .as_ref()
            .is_none_or(|c| c.width != width || c.height != height);
    if need_rebuild {
        entry.pending_linear_rebuild = false;
        entry.last_upgrade_caps = None;
        if let Some(mut old) = entry.capture.take() {
            let alloc_guard = vk_alloc.as_deref().map(Mutex::lock);
            // SAFETY: Caller guarantees the owning GL context is current.
            unsafe { old.destroy(&gl, alloc_guard.as_deref()) };
        }
        if entry.failed_dims == Some(size) {
            reset_swap_skip(entry, size);
            return Err(GlCaptureResult {
                pace_ring: client.pace_ring(),
                skip_real_swap: false,
            });
        }
        let created = if let (Some((egl_dpy, egl_ctx)), Some(egl)) = (egl_ctx_info, egl_funcs())
            && !entry.force_linear
        {
            // SAFETY: Caller guarantees an active EGL/GL context.
            unsafe { create_egl_capture(&gl, egl, egl_dpy, egl_ctx, width, height, client) }
                .or_else(|| {
                    // SAFETY: Fallback to Vulkan external memory export on the active GL context.
                    unsafe {
                        create_vk_mem_capture(
                            &gl,
                            vk_alloc,
                            vk_alloc_attempted,
                            width,
                            height,
                            entry.force_linear,
                            client,
                        )
                    }
                })
        } else {
            // SAFETY: Caller guarantees an active GL context.
            unsafe {
                create_vk_mem_capture(
                    &gl,
                    vk_alloc,
                    vk_alloc_attempted,
                    width,
                    height,
                    entry.force_linear,
                    client,
                )
            }
        };
        match created {
            Some(c) => {
                entry.capture = Some(c);
                entry.failed_dims = None;
            }
            None => {
                entry.failed_dims = Some(size);
                reset_swap_skip(entry, size);
                return Err(GlCaptureResult::default());
            }
        }
    }
    entry.capture.as_mut().ok_or_else(GlCaptureResult::default)
}

/// Queries the default framebuffer's double-buffering, sRGB encoding, and read-buffer
/// state once per drawable so subsequent frames can use the DSA fast path.
unsafe fn query_default_fb_props(gl: GlFuncs, prev_read_buf: i32) -> DefaultFbProps {
    let mut double_buf = 1i32;
    if !gl.is_gles {
        // SAFETY: Active desktop GL context; `double_buf` is a valid out-parameter.
        unsafe { (gl.get_integerv)(GL_DOUBLEBUFFER, &mut double_buf) };
    }
    let is_double = double_buf != 0;
    let needs_srgb_disable = if gl.has_framebuffer_srgb
        && let Some(get_att) = gl.get_framebuffer_attachment_parameteriv
    {
        let attachment = if gl.is_gles {
            GL_BACK
        } else if is_double {
            GL_BACK_LEFT
        } else {
            GL_FRONT_LEFT
        };
        let mut encoding = 0i32;
        // SAFETY: Read framebuffer is bound to 0 on the active GL context.
        unsafe {
            get_att(
                GL_READ_FRAMEBUFFER,
                attachment,
                GL_FRAMEBUFFER_ATTACHMENT_COLOR_ENCODING,
                &mut encoding,
            );
        }
        if encoding == 0 {
            // SAFETY: Clear any error if an older driver rejected the query.
            unsafe { (gl.get_error)() };
        }
        // Both `slot_fbo` (GL_RGBA8) and a linear default framebuffer have
        // linear color encoding, where `GL_FRAMEBUFFER_SRGB` is a no-op.
        encoding != GL_LINEAR
    } else {
        gl.has_framebuffer_srgb
    };
    DefaultFbProps {
        is_double_buffered: is_double,
        needs_srgb_disable,
        default_read_buf_ok: is_default_read_buffer(prev_read_buf, is_double),
    }
}

/// Blits the default framebuffer upright into `slot_fbo`, preserving all caller GL state
/// via `GlBlitStateGuard` and using DSA (`glBlitNamedFramebuffer`) once default-FB
/// properties have been verified.
unsafe fn blit_backbuffer_to_slot(
    gl: GlFuncs,
    cap: &mut GlSurfaceCapture,
    slot_fbo: u32,
    rect: (i32, i32, i32, i32),
) {
    let (sx0, sy0, sx1, sy1) = rect;
    if let Some(props) = cap.default_fb_props
        && props.default_read_buf_ok
        && let Some(blit_named) = gl.blit_named_framebuffer
    {
        // DSA fast path: avoids querying/mutating READ/DRAW_FRAMEBUFFER_BINDING and
        // GL_READ_BUFFER on every frame.
        // SAFETY: Active GL context with DSA verified by `GlFuncs::load`.
        let _guard = unsafe { GlBlitStateGuard::enter_dsa(gl, props.needs_srgb_disable) };
        // SAFETY: Source is default framebuffer 0 and destination is `slot_fbo` with valid bounds.
        unsafe {
            blit_named(
                0,
                slot_fbo,
                sx0,
                sy0,
                sx1,
                sy1,
                sx0,
                sy0,
                sx1,
                sy1,
                GL_COLOR_BUFFER_BIT,
                GL_NEAREST as u32,
            );
        }
        return;
    }

    let check_srgb = cap.default_fb_props.is_none_or(|p| p.needs_srgb_disable);
    let skip_read_buf = cap.default_fb_props.is_some_and(|p| p.default_read_buf_ok);
    // SAFETY: Active GL context; guard restores modified bindings on drop.
    let mut guard = unsafe { GlBlitStateGuard::enter(gl, check_srgb, skip_read_buf) };
    // SAFETY: Active GL context with default framebuffer bound as read target.
    let props = *cap
        .default_fb_props
        .get_or_insert_with(|| unsafe { query_default_fb_props(gl, guard.prev_read_buf) });
    // Single-pass upright blit works for both MSAA resolves and non-MSAA backbuffers;
    // the host compositor performs the vertical flip in its shader (`y_flip = true`).
    // SAFETY: Active GL context; read/draw framebuffers and scissor/sRGB state are managed by `guard`.
    unsafe {
        if !skip_read_buf {
            guard.set_read_buffer(if props.is_double_buffered {
                GL_BACK
            } else {
                GL_FRONT
            });
        }
        (gl.bind_framebuffer)(GL_DRAW_FRAMEBUFFER, slot_fbo);
        (gl.blit_framebuffer)(
            sx0,
            sy0,
            sx1,
            sy1,
            sx0,
            sy0,
            sx1,
            sy1,
            GL_COLOR_BUFFER_BIT,
            GL_NEAREST as u32,
        );
    }
}

/// Exports a GPU completion sync handle for the blitted slot in priority order:
/// EGL native fence FD -> GLX/Vulkan semaphore relay -> `glFenceSync` + single `glFlush`.
unsafe fn export_slot_sync(
    gl: GlFuncs,
    cap: &mut GlSurfaceCapture,
    slot_idx: usize,
    vk_alloc: Option<&Mutex<GlxVkAllocator>>,
) -> (RawFd, GlSlotSync) {
    let Some(slot) = cap.slots.get_mut(slot_idx) else {
        return (-1, GlSlotSync::Ready);
    };
    let sync_outcome = if cap.is_egl
        && cap.has_native_fence
        && let Some(egl) = egl_funcs()
        && let (Some(create_sync), Some(destroy_sync), Some(dup_fd)) =
            (egl.create_sync, egl.destroy_sync, egl.dup_native_fence_fd)
    {
        // SAFETY: Active EGL context with `EGL_ANDROID_native_fence_sync` verified.
        let egl_sync =
            unsafe { create_sync(cap.egl_dpy, EGL_SYNC_NATIVE_FENCE_ANDROID, ptr::null()) };
        // SAFETY: Active GL context.
        unsafe { (gl.flush)() };
        if !egl_sync.is_null() {
            // SAFETY: `egl_sync` is a valid EGLSyncKHR created above.
            let fd = unsafe { dup_fd(cap.egl_dpy, egl_sync) };
            // SAFETY: Destroying the temporary EGLSyncKHR after duping the native fence fd.
            unsafe { destroy_sync(cap.egl_dpy, egl_sync) };
            if fd != EGL_NO_NATIVE_FENCE_FD_ANDROID && fd >= 0 {
                SyncRelayOutcome::SyncFd(fd)
            } else {
                SyncRelayOutcome::Fallback
            }
        } else {
            SyncRelayOutcome::Fallback
        }
    } else if let SlotBacking::VkMem { sync_relay, .. } = &mut slot.backing
        && let Some(relay) = sync_relay.as_ref().copied()
        && let Some(signal_sem) = gl.signal_semaphore_ext
        && let Some(alloc) = vk_alloc
    {
        let dst_layout = GL_LAYOUT_GENERAL_EXT;
        let slot_tex = slot.tex;
        // SAFETY: `relay.gl_sem` and `slot_tex` are valid on the active GL context.
        unsafe {
            signal_sem(relay.gl_sem, 0, ptr::null(), 1, &slot_tex, &dst_layout);
            (gl.flush)();
        }
        let alloc_guard = alloc.lock();
        // SAFETY: Relaying the signaled semaphore through the headless Vulkan device.
        let outcome =
            unsafe { alloc_guard.relay_sync_fd(relay.vk_gl_to_vk_sem, relay.vk_export_sem) };
        if outcome == SyncRelayOutcome::Fallback {
            *sync_relay = None;
            if let Some(del_sems) = gl.delete_semaphores_ext {
                // SAFETY: `relay.gl_sem` is being retired on fallback.
                unsafe { del_sems(1, &relay.gl_sem) };
            }
            // SAFETY: Retiring the headless Vulkan relay semaphores on fallback.
            unsafe { alloc_guard.free_sync_relay(relay.vk_gl_to_vk_sem, relay.vk_export_sem) };
        }
        outcome
    } else {
        SyncRelayOutcome::Fallback
    };

    match sync_outcome {
        SyncRelayOutcome::SyncFd(fd) => (fd, GlSlotSync::SyncFd(fd)),
        SyncRelayOutcome::AlreadySignaled => (-1, GlSlotSync::Ready),
        SyncRelayOutcome::Fallback => {
            if let Some(fence_sync) = gl.fence_sync {
                // SAFETY: Active GL context.
                let s = unsafe { fence_sync(GL_SYNC_GPU_COMMANDS_COMPLETE, 0) };
                // Flush once after inserting the fence so both the blit and the fence are
                // submitted together without an extra driver flush round-trip.
                // SAFETY: Active GL context.
                unsafe { (gl.flush)() };
                (
                    -1,
                    if !s.is_null() {
                        GlSlotSync::GlSync(s)
                    } else {
                        GlSlotSync::Ready
                    },
                )
            } else {
                // SAFETY: Active GL context.
                unsafe { (gl.flush)() };
                (-1, GlSlotSync::Ready)
            }
        }
    }
}

/// Publishes the captured slot to the host compositor over `client`, updates swap-skip
/// tracking, and returns the pace ring and whether the real `SwapBuffers` can be skipped.
fn publish_frame_and_decide_swap_skip(
    client: &mut DmabufClient,
    entry: &mut GlContextEntry,
    slot_idx: usize,
    sync_fd: RawFd,
    size: (u32, u32),
) -> GlCaptureResult {
    let Some(cap) = entry.capture.as_mut() else {
        reset_swap_skip(entry, size);
        return GlCaptureResult::default();
    };
    let seq = cap.seq.wrapping_add(1);
    cap.seq = seq;
    let frame = DmabufFrame {
        generation: cap.generation,
        slot: slot_idx as u8,
        has_sync_fd: sync_fd >= 0,
        seq,
    };
    let send_fds = if sync_fd >= 0 { &[sync_fd][..] } else { &[] };
    let send_ok = client.send_msg(&DmabufMsg::Frame(frame), send_fds).is_ok();
    if send_ok && let Some(slot) = cap.slots.get_mut(slot_idx) {
        slot.host_busy = true;
    }
    let pace_ring = client.pace_ring();
    let (dmabuf_active, compositor_live, pace_active) =
        pace_ring.as_ref().map_or((false, false, false), |ring| {
            let h = ring.header();
            (
                h.dmabuf_active(),
                (h.flags.load(Ordering::Acquire) & FLAG_COMPOSITOR_LIVE) != 0,
                h.pace_active(),
            )
        });
    let skip_real_swap = should_skip_real_swap(
        crate::gl::SwapSkipFrame {
            skip_enabled: gl_skip_swap_enabled(),
            captured_this_frame: send_ok,
            vk_capture_active: crate::vk_capture_active(),
        },
        crate::gl::SwapSkipHost {
            dmabuf_active,
            compositor_live,
            pace_active,
        },
        crate::gl::SwapSkipState {
            size,
            last_real_swap_size: entry.last_real_swap_size,
            skipped_since_real: entry.skipped_since_real,
        },
    );
    if skip_real_swap {
        entry.skipped_since_real = entry.skipped_since_real.saturating_add(1);
    } else {
        reset_swap_skip(entry, size);
    }
    GlCaptureResult {
        pace_ring,
        skip_real_swap,
    }
}

pub(in crate::gl::imp) unsafe fn capture_current_frame(
    ctx_key: usize,
    drawable_key: usize,
    width: u32,
    height: u32,
    egl_ctx_info: Option<(*mut c_void, *mut c_void)>,
) -> GlCaptureResult {
    if !gl_layer_enabled() || crate::vk_capture_active() {
        return GlCaptureResult::default();
    }
    if !(1..=MAX_DIMENSION).contains(&width) || !(1..=MAX_DIMENSION).contains(&height) {
        return GlCaptureResult::default();
    }
    let Some(rect) = upright_blit_rect(width, height) else {
        return GlCaptureResult::default();
    };
    let size = (width, height);

    let mut inner = gl_state().inner.lock();
    // SAFETY: Caller guarantees an active GL context (and EGL display/context if `egl_ctx_info` is `Some`).
    let Some((client, vk_alloc, vk_alloc_attempted, contexts)) =
        (unsafe { ensure_client_and_context(&mut inner, ctx_key, egl_ctx_info.is_some()) })
    else {
        return GlCaptureResult::default();
    };

    // SAFETY: `ctx_key` is current on the calling thread.
    if !unsafe { drain_host_messages(client, contexts, ctx_key, vk_alloc.as_deref()) } {
        if let Some(entry) = contexts.get_mut(&ctx_key) {
            reset_swap_skip(entry, size);
        }
        return GlCaptureResult::default();
    }

    let Some(entry) = contexts.get_mut(&ctx_key) else {
        return GlCaptureResult::default();
    };
    if on_drawable_change(
        &mut entry.last_drawable,
        drawable_key,
        &mut entry.last_real_swap_size,
        &mut entry.skipped_since_real,
        entry.capture.as_mut().map(|c| &mut c.default_fb_props),
    ) {
        entry.failed_dims = None;
    }
    let gl = entry.gl;

    // SAFETY: Active GL context.
    let cap = match unsafe {
        ensure_surface_capture(
            entry,
            client,
            vk_alloc,
            vk_alloc_attempted,
            size,
            egl_ctx_info,
        )
    } {
        Ok(cap) => cap,
        Err(res) => return res,
    };

    let mut ready = [false; SLOTS];
    let count = cap.slots.len().min(SLOTS);
    for (i, r) in ready.iter_mut().take(count).enumerate() {
        *r = cap.is_slot_ready(&gl, i);
    }
    let Some(slot_idx) = ready
        .get(..count)
        .and_then(|r| select_free_slot(cap.seq, r))
    else {
        reset_swap_skip(entry, size);
        return GlCaptureResult {
            pace_ring: client.pace_ring(),
            skip_real_swap: false,
        };
    };

    let Some(slot_fbo) = cap.slots.get(slot_idx).map(|s| s.fbo) else {
        reset_swap_skip(entry, size);
        return GlCaptureResult {
            pace_ring: client.pace_ring(),
            skip_real_swap: false,
        };
    };
    // SAFETY: Active GL context with valid `slot_fbo` and `rect`.
    unsafe { blit_backbuffer_to_slot(gl, cap, slot_fbo, rect) };
    // SAFETY: Active GL context with valid `slot_idx`.
    let (sync_fd, slot_sync) = unsafe { export_slot_sync(gl, cap, slot_idx, vk_alloc.as_deref()) };
    if let Some(slot) = cap.slots.get_mut(slot_idx) {
        slot.sync = slot_sync;
    }

    publish_frame_and_decide_swap_skip(client, entry, slot_idx, sync_fd, size)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apply_surface_reject_handles_force_linear_and_permanent_reject() {
        let mut force_linear = false;
        let mut failed_dims = Some((640, 480));
        let mut pending = false;

        // `force_linear: true` clears `failed_dims`, sets `force_linear`, and triggers rebuild.
        apply_surface_reject(
            (1280, 720),
            true,
            &mut force_linear,
            &mut failed_dims,
            &mut pending,
        );
        assert!(force_linear);
        assert_eq!(failed_dims, None);
        assert!(pending);

        // `force_linear: false` records `failed_dims` for the rejected capture and schedules
        // teardown without forcing linear mode.
        let mut force_linear_2 = false;
        let mut failed_dims_2 = None;
        let mut pending_2 = false;
        apply_surface_reject(
            (1920, 1080),
            false,
            &mut force_linear_2,
            &mut failed_dims_2,
            &mut pending_2,
        );
        assert!(!force_linear_2);
        assert_eq!(failed_dims_2, Some((1920, 1080)));
        assert!(pending_2);
    }

    #[test]
    fn can_check_tiled_upgrade_short_circuits_steady_state() {
        assert!(can_check_tiled_upgrade(false, false, false));
        assert!(!can_check_tiled_upgrade(true, false, false));
        assert!(!can_check_tiled_upgrade(false, true, false));
        assert!(!can_check_tiled_upgrade(false, false, true));
        assert!(!can_check_tiled_upgrade(true, true, true));
    }
}
