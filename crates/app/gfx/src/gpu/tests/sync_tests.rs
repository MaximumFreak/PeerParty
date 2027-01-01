use super::*;

#[test]
fn sync_shared_want_releases_replaced_ring_and_preserves_swapped_rings() {
    use peerparty_protocol::frame_ring::{FLAG_COMPOSITOR_LIVE, FLAG_HIDDEN, FLAG_SYNC_WANTED};

    let shared = Shared {
        display_changed: std::sync::atomic::AtomicBool::new(false),
        want: Mutex::new((0, Vec::new())),
        want_rev: std::sync::atomic::AtomicU64::new(0),
        live: Mutex::new(Vec::new()),
        failed: Mutex::new(Vec::new()),
        device_failed: AtomicBool::new(false),
        ui: Mutex::new(UiLayers::default()),
        ui_rev: std::sync::atomic::AtomicU64::new(0),
        stage: Mutex::new((0, None)),
        stage_rev: std::sync::atomic::AtomicU64::new(0),
        sync_interval: AtomicU32::new(1),
        need_transparency: AtomicBool::new(true),
        session_any_visible: AtomicBool::new(false),
        presented_rev: std::sync::atomic::AtomicU64::new(0),
        presented_size: std::sync::atomic::AtomicU64::new(0),
        target_size_override: std::sync::atomic::AtomicU64::new(0),
        composition_active: AtomicBool::new(false),
        state_rev: std::sync::atomic::AtomicU64::new(0),
        hold_frame: AtomicBool::new(false),
        instant_present: AtomicBool::new(false),
        quit: AtomicBool::new(false),
    };
    let ring_a = Arc::new(RingBlock::create(std::process::id()).expect("ring a"));
    let ring_b = Arc::new(RingBlock::create(std::process::id()).expect("ring b"));
    let ring_c = Arc::new(RingBlock::create(std::process::id()).expect("ring c"));
    for r in [&ring_a, &ring_b, &ring_c] {
        r.header().set_flag(FLAG_SYNC_WANTED, true);
        r.header().set_flag(FLAG_COMPOSITOR_LIVE, true);
    }
    ring_a.header().set_flag(FLAG_HIDDEN, true);

    let dummy_surface = |generation: u32| {
        Arc::new(SharedSurface {
            generation,
            pid: 1,
            textures: [std::ptr::null_mut(); SLOTS],
            content: std::ptr::null_mut(),
            release: std::ptr::null_mut(),
            format: 87,
            color_space: 0,
            size: (64, 64),
            pixels: None,
        })
    };
    let make_draw = |ring: &Arc<RingBlock>, surf: Arc<SharedSurface>| PaneDraw {
        dest: PaneRect {
            x: 0,
            y: 0,
            width: 64,
            height: 64,
        },
        pane: PaneRect {
            x: 0,
            y: 0,
            width: 64,
            height: 64,
        },
        uv: FULL_UV,
        z: 0,
        rotation: 0,
        sharpen: false,
        ring: Some(Arc::clone(ring)),
        surface: Some(surf),
        input: None,
        accent: [0xff, 0xff, 0xff, 0xff],
        toast: None,
        hud: None,
        preview: false,
    };

    let mut panes = Vec::new();
    let mut seen = u64::MAX;
    let mut dirty = false;

    // Install ring_a in slot 0 with a recorded frame count.
    {
        let mut w = shared.want.lock();
        w.0 = 1;
        w.1 = vec![make_draw(&ring_a, dummy_surface(1))];
        shared.want_rev.store(w.0, Ordering::Release);
    }
    sync_shared_want(&shared, &mut panes, &mut seen, &mut dirty);
    panes[0].shown.presented(Some(1));
    assert_eq!(panes[0].shown.presents, 1);

    // Replace slot 0 with ring_b and add slot 1 with ring_c: ring_a must be released and stats reset.
    {
        let mut w = shared.want.lock();
        w.0 = 2;
        w.1 = vec![
            make_draw(&ring_b, dummy_surface(2)),
            make_draw(&ring_c, dummy_surface(3)),
        ];
        shared.want_rev.store(w.0, Ordering::Release);
    }
    sync_shared_want(&shared, &mut panes, &mut seen, &mut dirty);
    assert!(
        !ring_a.header().sync_active(),
        "replaced ring must clear FLAG_COMPOSITOR_LIVE"
    );
    assert!(
        !ring_a.header().hidden(),
        "replaced ring must clear FLAG_HIDDEN"
    );
    assert_eq!(
        panes[0].shown.presents, 0,
        "replacing ring must reset pane frame stats"
    );

    // Swap slots 0 and 1 (ring_b <-> ring_c): neither active ring should be cleared.
    {
        let mut w = shared.want.lock();
        w.0 = 3;
        w.1 = vec![
            make_draw(&ring_c, dummy_surface(3)),
            make_draw(&ring_b, dummy_surface(2)),
        ];
        shared.want_rev.store(w.0, Ordering::Release);
    }
    sync_shared_want(&shared, &mut panes, &mut seen, &mut dirty);
    assert!(
        ring_b.header().sync_active(),
        "swapped ring_b must stay live"
    );
    assert!(
        ring_c.header().sync_active(),
        "swapped ring_c must stay live"
    );
}

#[test]
fn pipelined_fence_limit_enforces_stall_and_depth_guards() {
    // Healthy pane with 1 frame in flight pipelines to `done + 1`.
    assert_eq!(pipelined_fence_limit(true, 1, 1, 0, false, Some(2)), 2);
    // First frame (`done == 0`) always waits for CPU completion to prove the fence is alive.
    assert_eq!(pipelined_fence_limit(true, 0, 0, 0, false, Some(1)), 0);
    // Preview / disabled pipelining stays strictly CPU-completed.
    assert_eq!(pipelined_fence_limit(false, 1, 1, 0, false, Some(2)), 1);
    // Prior pipelined wait still in flight blocks stacking a second wait.
    assert_eq!(pipelined_fence_limit(true, 1, 2, 0, false, Some(3)), 1);
    // Stall cooldown falls back to strict CPU-completed gating.
    assert_eq!(pipelined_fence_limit(true, 5, 5, 1, false, Some(6)), 5);
    // An unshown CPU-completed frame is drawn before skipping ahead to an in-flight frame.
    assert_eq!(pipelined_fence_limit(true, 2, 1, 0, true, Some(3)), 2);
    // Producer backed up with 2+ uncompleted frames falls back to CPU-completed gating.
    assert_eq!(pipelined_fence_limit(true, 1, 1, 0, false, Some(3)), 1);
    // No newer published frame needs no pipelining.
    assert_eq!(pipelined_fence_limit(true, 4, 4, 0, false, Some(4)), 4);
    assert_eq!(pipelined_fence_limit(true, 4, 4, 0, false, None), 4);
}

#[test]
fn healthy_single_in_flight_frame_pipelines_on_gpu_without_backwards_regression() {
    use windows_sys::Win32::System::Threading::WaitForSingleObject;
    use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_POPUP};
    let class = wide("STATIC");
    // SAFETY: Creating a temporary hidden popup test window using the built-in STATIC class.
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class.as_ptr(),
            class.as_ptr(),
            WS_POPUP,
            0,
            0,
            32,
            32,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null(),
        )
    };
    let (dev, ctx) = create_warp_device();
    let ctx4 = ctx
        .query::<ID3D11DeviceContext4>()
        .expect("ID3D11DeviceContext4");
    let (m, objects) = shared_set(&dev, &ctx, 87, [0.0, 1.0, 0.0, 1.0], 0);
    let content_fence = &objects.fences[0];

    let surface = Arc::new(surface_again(&m));
    let ring = RingBlock::create(std::process::id()).expect("ring block");
    // SAFETY: Creating an unnamed auto-reset Win32 event with default security attributes.
    let frames = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
    assert!(!frames.is_null());
    let mut r = Renderer::new(hwnd, luid_of(surface.textures[0]).unwrap()).expect("renderer");
    let mut pane = Pane::default();
    pane.draw = PaneDraw {
        dest: PaneRect {
            x: 0,
            y: 0,
            width: 32,
            height: 32,
        },
        pane: PaneRect {
            x: 0,
            y: 0,
            width: 32,
            height: 32,
        },
        uv: FULL_UV,
        z: 0,
        rotation: 0,
        sharpen: false,
        ring: Some(ring.clone()),
        surface: Some(surface.clone()),
        input: None,
        accent: [0xff; 4],
        toast: None,
        hud: None,
        preview: false,
    };
    pane.opened = r.open(&surface);
    assert!(pane.opened.is_some());

    // Frame 1 (slot 0, ready=1) completes on GPU first (`done == 1`).
    ring.header().publish(1, 0, 1);
    ctx4.signal(content_fence, 1);
    ctx.flush();
    if !any_fresh(std::slice::from_mut(&mut pane), frames) {
        // SAFETY: `frames` is a valid non-null event handle created above.
        assert_eq!(unsafe { WaitForSingleObject(frames, 1000) }, WAIT_OBJECT_0);
    }
    let mut dirty = false;
    let (fresh, take, taken) =
        take_frames(&mut r, std::slice::from_mut(&mut pane), &mut dirty, frames);
    assert!(fresh);
    assert_eq!(take, vec![Some((0, 0))]);
    assert_eq!(taken, vec![true]);

    // Single in-flight Frame 2 (slot 1, ready=2) while `done == 1`: pipelines immediately
    // with GPU fence value `2` (`ID3D11DeviceContext4::Wait`), pinning `reading` on slot 1.
    ring.header().publish(1, 1, 2);
    assert!(
        any_fresh(std::slice::from_mut(&mut pane), frames),
        "healthy single in-flight frame is fresh"
    );
    let (fresh, take, taken) =
        take_frames(&mut r, std::slice::from_mut(&mut pane), &mut dirty, frames);
    assert!(fresh);
    assert_eq!(
        take,
        vec![Some((1, 2))],
        "passes non-zero content fence for GPU-to-GPU Wait"
    );
    assert_eq!(taken, vec![true]);
    assert_eq!(ring.header().reading.load(Ordering::SeqCst), (1 << 32) | 1);

    // While fence 2 is still uncompleted (`done == 1`), a redraw must NOT regress backwards
    // to completed slot 0, and publishing Frame 3 (ready=3) must NOT stack a 2nd GPU wait.
    ring.header().publish(1, 2, 3);
    assert!(
        !any_fresh(std::slice::from_mut(&mut pane), frames),
        "cannot stack a 2nd GPU wait while fence 2 is pending"
    );
    let (fresh, take, taken) =
        take_frames(&mut r, std::slice::from_mut(&mut pane), &mut dirty, frames);
    assert!(!fresh);
    assert_eq!(
        take,
        vec![Some((1, 2))],
        "redraws slot 1 instead of regressing to slot 0"
    );
    assert_eq!(taken, vec![true]);
    assert_eq!(ring.header().reading.load(Ordering::SeqCst), (1 << 32) | 1);

    // Once fence 2 completes (`done == 2`), Frame 3 (ready=3) is now 1 frame in flight and
    // pipelines cleanly with GPU fence value `3`.
    ctx4.signal(content_fence, 2);
    ctx.flush();
    assert_eq!(
        // SAFETY: `frames` is a valid non-null event handle created above.
        unsafe { WaitForSingleObject(frames, 1000) },
        WAIT_OBJECT_0,
        "wakes when fence 2 finishes"
    );
    assert!(any_fresh(std::slice::from_mut(&mut pane), frames));
    let (fresh, take, taken) =
        take_frames(&mut r, std::slice::from_mut(&mut pane), &mut dirty, frames);
    assert!(fresh);
    assert_eq!(take, vec![Some((2, 3))]);
    assert_eq!(taken, vec![true]);

    // Putting the pane into stall cooldown forces strict CPU completion until cooldown clears.
    pane.opened.as_mut().unwrap().stall_cooldown = STALL_COOLDOWN_PRESENTS;
    ctx4.signal(content_fence, 3);
    ctx.flush();
    while content_completed(pane.opened.as_ref().unwrap()) < Some(3) {
        std::thread::yield_now();
    }
    ring.header().publish(1, 0, 4);
    assert!(
        !any_fresh(std::slice::from_mut(&mut pane), frames),
        "stall cooldown disables pipelining"
    );

    drop(pane);
    drop(r);
    drop(surface);
    // SAFETY: Closes the test event handle created above.
    unsafe { CloseHandle(frames) };
    drop((objects, ctx4, ctx, dev));
    // SAFETY: Destroys the temporary test window created above.
    unsafe { DestroyWindow(hwnd) };
}

#[test]
fn dynamic_hud_and_toast_textures_reuse_allocation_when_size_matches() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_POPUP};
    let class = wide("STATIC");
    // SAFETY: Creating a temporary hidden popup test window using the built-in STATIC class.
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class.as_ptr(),
            class.as_ptr(),
            WS_POPUP,
            0,
            0,
            64,
            64,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null(),
        )
    };
    assert!(!hwnd.is_null());
    let r = Renderer::new(hwnd, default_luid().expect("adapter")).expect("renderer");
    let mut pane = Pane::default();

    let mk = |w: u32, h: u32, v: u8| {
        Arc::new(PaneToast {
            x: 0,
            y: 0,
            width: w,
            height: h,
            bgra: vec![v; (w * h * 4) as usize],
        })
    };
    pane.draw.hud = Some(mk(16, 8, 0x40));
    let srv1 = r.sync_hud_tex(&mut pane).expect("initial hud srv").as_raw();
    let tex1 = pane.hud_tex.as_ref().unwrap().tex.as_raw();

    // New bitmap with identical dimensions updates in place via Map(WRITE_DISCARD).
    pane.draw.hud = Some(mk(16, 8, 0x80));
    let srv2 = r.sync_hud_tex(&mut pane).expect("updated hud srv").as_raw();
    assert_eq!(srv2, srv1, "SRV reused in place when dimensions match");
    assert_eq!(
        pane.hud_tex.as_ref().unwrap().tex.as_raw(),
        tex1,
        "D3D11 texture reused in place"
    );

    // Different dimensions reallocate texture and SRV cleanly.
    pane.draw.hud = Some(mk(24, 8, 0xc0));
    let srv3 = r.sync_hud_tex(&mut pane).expect("resized hud srv").as_raw();
    assert_ne!(srv3, 0);
    assert_eq!(pane.hud_tex.as_ref().unwrap().width, 24);

    drop(pane);
    drop(r);
    // SAFETY: Destroys the temporary test window created above.
    unsafe { DestroyWindow(hwnd) };
}

#[test]
fn sync_shared_ui_shares_arc_egui_layers_without_deep_clone() {
    let shared = Shared {
        display_changed: std::sync::atomic::AtomicBool::new(false),
        want: Mutex::new((0, Vec::new())),
        want_rev: std::sync::atomic::AtomicU64::new(0),
        live: Mutex::new(Vec::new()),
        failed: Mutex::new(Vec::new()),
        device_failed: AtomicBool::new(false),
        ui: Mutex::new(UiLayers::default()),
        ui_rev: std::sync::atomic::AtomicU64::new(0),
        stage: Mutex::new((0, None)),
        stage_rev: std::sync::atomic::AtomicU64::new(0),
        sync_interval: AtomicU32::new(1),
        need_transparency: AtomicBool::new(true),
        session_any_visible: AtomicBool::new(false),
        presented_rev: std::sync::atomic::AtomicU64::new(0),
        presented_size: std::sync::atomic::AtomicU64::new(0),
        target_size_override: std::sync::atomic::AtomicU64::new(0),
        composition_active: AtomicBool::new(false),
        state_rev: std::sync::atomic::AtomicU64::new(0),
        hold_frame: AtomicBool::new(false),
        instant_present: AtomicBool::new(false),
        quit: AtomicBool::new(false),
    };

    let underlay_arc = Arc::new(crate::gpu_egui::EguiLayer {
        shapes: Vec::new(),
        pixels_per_point: 1.25,
    });
    let overlay_arc = Arc::new(crate::gpu_egui::EguiLayer {
        shapes: Vec::new(),
        pixels_per_point: 1.5,
    });
    {
        let mut ui = shared.ui.lock();
        ui.underlay = Some(Arc::clone(&underlay_arc));
        ui.overlay = Some(Arc::clone(&overlay_arc));
        ui.rev = 1;
        shared.ui_rev.store(ui.rev, Ordering::Release);
    }

    let mut ui_seen = 0u64;
    let mut underlay = None;
    let mut overlay = None;
    let mut underlay_cache = crate::gpu_egui::EguiTextureCache::default();
    let mut overlay_cache = crate::gpu_egui::EguiTextureCache::default();
    let mut dirty = false;

    super::super::render_loop::sync_shared_ui(super::super::render_loop::SyncSharedUiArgs {
        shared: &shared,
        gpu: None,
        ui_seen: &mut ui_seen,
        underlay: &mut underlay,
        overlay: &mut overlay,
        underlay_cache: &mut underlay_cache,
        overlay_cache: &mut overlay_cache,
        dirty: &mut dirty,
    });

    assert!(dirty);
    assert_eq!(ui_seen, 1);
    assert!(Arc::ptr_eq(
        underlay.as_ref().expect("synced underlay"),
        &underlay_arc
    ));
    assert!(Arc::ptr_eq(
        overlay.as_ref().expect("synced overlay"),
        &overlay_arc
    ));
}

#[test]
fn atomic_rev_guards_skip_mutex_when_unchanged_and_sync_when_incremented() {
    let shared = Shared {
        display_changed: std::sync::atomic::AtomicBool::new(false),
        want: Mutex::new((0, Vec::new())),
        want_rev: std::sync::atomic::AtomicU64::new(0),
        live: Mutex::new(Vec::new()),
        failed: Mutex::new(Vec::new()),
        device_failed: AtomicBool::new(false),
        ui: Mutex::new(UiLayers::default()),
        ui_rev: std::sync::atomic::AtomicU64::new(0),
        stage: Mutex::new((0, None)),
        stage_rev: std::sync::atomic::AtomicU64::new(0),
        sync_interval: AtomicU32::new(1),
        need_transparency: AtomicBool::new(true),
        session_any_visible: AtomicBool::new(false),
        presented_rev: std::sync::atomic::AtomicU64::new(0),
        presented_size: std::sync::atomic::AtomicU64::new(0),
        target_size_override: std::sync::atomic::AtomicU64::new(0),
        composition_active: AtomicBool::new(false),
        state_rev: std::sync::atomic::AtomicU64::new(0),
        hold_frame: AtomicBool::new(false),
        instant_present: AtomicBool::new(false),
        quit: AtomicBool::new(false),
    };

    // Hold both mutexes on this thread: if the fast-path tried to lock, it would deadlock.
    let mut panes = Vec::new();
    let mut seen = 0u64;
    let mut ui_seen = 0u64;
    let mut underlay = None;
    let mut overlay = None;
    let mut underlay_cache = crate::gpu_egui::EguiTextureCache::default();
    let mut overlay_cache = crate::gpu_egui::EguiTextureCache::default();
    let mut dirty = false;
    {
        let _want_guard = shared.want.lock();
        let _ui_guard = shared.ui.lock();
        let _stage_guard = shared.stage.lock();
        sync_shared_want(&shared, &mut panes, &mut seen, &mut dirty);
        super::super::render_loop::sync_shared_ui(super::super::render_loop::SyncSharedUiArgs {
            shared: &shared,
            gpu: None,
            ui_seen: &mut ui_seen,
            underlay: &mut underlay,
            overlay: &mut overlay,
            underlay_cache: &mut underlay_cache,
            overlay_cache: &mut overlay_cache,
            dirty: &mut dirty,
        });
        assert!(!dirty);
        assert_eq!(shared.stage_rev.load(Ordering::Acquire), 0);
    }

    // Incrementing atomic revisions causes the sync helpers to lock and apply updates.
    {
        let mut w = shared.want.lock();
        w.0 = 1;
        shared.want_rev.store(w.0, Ordering::Release);
    }
    sync_shared_want(&shared, &mut panes, &mut seen, &mut dirty);
    assert_eq!(seen, 1);
    assert!(dirty);

    dirty = false;
    let layer = Arc::new(crate::gpu_egui::EguiLayer {
        shapes: Vec::new(),
        pixels_per_point: 1.0,
    });
    {
        let mut ui = shared.ui.lock();
        ui.underlay = Some(Arc::clone(&layer));
        ui.rev = 1;
        shared.ui_rev.store(ui.rev, Ordering::Release);
    }
    super::super::render_loop::sync_shared_ui(super::super::render_loop::SyncSharedUiArgs {
        shared: &shared,
        gpu: None,
        ui_seen: &mut ui_seen,
        underlay: &mut underlay,
        overlay: &mut overlay,
        underlay_cache: &mut underlay_cache,
        overlay_cache: &mut overlay_cache,
        dirty: &mut dirty,
    });
    assert_eq!(ui_seen, 1);
    assert!(dirty);
    assert!(underlay.as_ref().is_some_and(|u| Arc::ptr_eq(u, &layer)));
}

#[test]
fn waitable_timeout_sets_stall_cooldown_and_previous_preserves_pending_fence() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_POPUP};
    let class = wide("STATIC");
    // SAFETY: Creating a temporary hidden popup test window using the built-in STATIC class.
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class.as_ptr(),
            class.as_ptr(),
            WS_POPUP,
            0,
            0,
            32,
            32,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null(),
        )
    };
    let (dev, ctx) = create_warp_device();
    let ctx4 = ctx
        .query::<ID3D11DeviceContext4>()
        .expect("ID3D11DeviceContext4");
    let (m, objects) = shared_set(&dev, &ctx, 87, [0.0, 1.0, 0.0, 1.0], 0);
    let content_fence = &objects.fences[0];

    let surface = Arc::new(surface_again(&m));
    let ring = RingBlock::create(std::process::id()).expect("ring block");
    // SAFETY: Creating an unnamed auto-reset Win32 event with default security attributes.
    let frames = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
    assert!(!frames.is_null());
    let mut r = Renderer::new(hwnd, luid_of(surface.textures[0]).unwrap()).expect("renderer");
    let mut pane = Pane::default();
    pane.draw = PaneDraw {
        dest: PaneRect {
            x: 0,
            y: 0,
            width: 32,
            height: 32,
        },
        pane: PaneRect {
            x: 0,
            y: 0,
            width: 32,
            height: 32,
        },
        uv: FULL_UV,
        z: 0,
        rotation: 0,
        sharpen: false,
        ring: Some(ring.clone()),
        surface: Some(surface.clone()),
        input: None,
        accent: [0xff; 4],
        toast: None,
        hud: None,
        preview: false,
    };
    pane.opened = r.open(&surface);
    assert!(pane.opened.is_some());

    // Frame 1 completes (`done == 1`), then Frame 2 pipelines (`last_submitted_fence == 2`).
    ring.header().publish(1, 0, 1);
    ctx4.signal(content_fence, 1);
    ctx.flush();
    while content_completed(pane.opened.as_ref().unwrap()) < Some(1) {
        std::thread::yield_now();
    }
    let mut dirty = false;
    let _ = take_frames(&mut r, std::slice::from_mut(&mut pane), &mut dirty, frames);
    ring.header().publish(1, 1, 2);
    let (_, take, _) = take_frames(&mut r, std::slice::from_mut(&mut pane), &mut dirty, frames);
    assert_eq!(take, vec![Some((1, 2))]);
    pane.opened.as_mut().unwrap().last_present_waited = true;

    // Waitable timeout while fence 2 is still unfinished puts the pane in stall cooldown
    // and reports an active GPU wait (even across repeated timeouts).
    assert!(note_waitable_timeout_gpu_waits(std::slice::from_mut(
        &mut pane
    )));
    assert_eq!(
        pane.opened.as_ref().unwrap().stall_cooldown,
        STALL_COOLDOWN_PRESENTS
    );
    assert!(!pane.opened.as_ref().unwrap().last_present_waited);
    assert!(note_waitable_timeout_gpu_waits(std::slice::from_mut(
        &mut pane
    )));

    // Moving an in-flight `opened` into `previous` keeps waiting on fence 2 until it completes.
    pane.previous = pane.opened.take();
    let (_, take_prev, _) =
        take_frames(&mut r, std::slice::from_mut(&mut pane), &mut dirty, frames);
    assert_eq!(
        take_prev,
        vec![Some((1, 2))],
        "previous set preserves pending GPU fence wait"
    );

    // Once fence 2 completes, `previous` no longer emits a GPU wait.
    ctx4.signal(content_fence, 2);
    ctx.flush();
    while content_completed(pane.previous.as_ref().unwrap()) < Some(2) {
        std::thread::yield_now();
    }
    let (_, take_prev_done, _) =
        take_frames(&mut r, std::slice::from_mut(&mut pane), &mut dirty, frames);
    assert_eq!(take_prev_done, vec![Some((1, 0))]);

    // After fence 2 completes, a waitable timeout with `last_present_waited` set consumes it
    // once and sets cooldown; a second timeout returns `false` so real swap-chain stalls fall back.
    pane.opened = pane.previous.take();
    pane.opened.as_mut().unwrap().stall_cooldown = 0;
    pane.opened.as_mut().unwrap().last_present_waited = true;
    assert!(note_waitable_timeout_gpu_waits(std::slice::from_mut(
        &mut pane
    )));
    assert_eq!(
        pane.opened.as_ref().unwrap().stall_cooldown,
        STALL_COOLDOWN_PRESENTS
    );
    assert!(!note_waitable_timeout_gpu_waits(std::slice::from_mut(
        &mut pane
    )));

    drop(pane);
    drop(r);
    drop(surface);
    // SAFETY: Closes the test event handle created above.
    unsafe { CloseHandle(frames) };
    drop((objects, ctx4, ctx, dev));
    // SAFETY: Destroys the temporary test window created above.
    unsafe { DestroyWindow(hwnd) };
}

#[test]
fn device_lost_hr_and_stop_reading_owned_unpins_non_preview_rings() {
    assert!(is_device_lost_hr(0x887A_0005_u32 as i32));
    assert!(is_device_lost_hr(0x887A_0006_u32 as i32));
    assert!(is_device_lost_hr(0x887A_0007_u32 as i32));
    assert!(!is_device_lost_hr(0));
    assert!(!is_device_lost_hr(DXGI_STATUS_OCCLUDED));
    assert!(!is_device_lost_hr(-1));

    let owned_ring = RingBlock::create(std::process::id()).expect("owned ring");
    let preview_ring = RingBlock::create(std::process::id()).expect("preview ring");
    owned_ring.header().publish(1, 0, 1);
    preview_ring.header().publish(1, 0, 1);
    assert!(owned_ring.header().take(1).is_some());
    assert!(preview_ring.header().take(1).is_some());
    assert_ne!(
        owned_ring.header().reading.load(Ordering::SeqCst),
        peerparty_protocol::frame_ring::NONE
    );
    assert_ne!(
        preview_ring.header().reading.load(Ordering::SeqCst),
        peerparty_protocol::frame_ring::NONE
    );

    let mut owned_pane = Pane::default();
    owned_pane.draw.ring = Some(owned_ring.clone());
    owned_pane.draw.preview = false;
    let mut preview_pane = Pane::default();
    preview_pane.draw.ring = Some(preview_ring.clone());
    preview_pane.draw.preview = true;

    stop_reading_owned(&[owned_pane, preview_pane]);
    assert_eq!(
        owned_ring.header().reading.load(Ordering::SeqCst),
        peerparty_protocol::frame_ring::NONE,
        "owned ring must be unpinned on device drop"
    );
    assert_ne!(
        preview_ring.header().reading.load(Ordering::SeqCst),
        peerparty_protocol::frame_ring::NONE,
        "preview ring must remain untouched"
    );
}

#[test]
fn publish_release_fence_guards_against_signal_failure_and_overflow() {
    let ring = RingBlock::create(std::process::id()).expect("ring");
    ring.header().publish(3, 1, 1);
    assert!(ring.header().take(3).is_some());

    // Normal Signal success advances `released` and records the fence value in `ring`.
    let mut released = 10u64;
    let ok = publish_release_fence(&mut released, &ring, 3, 1, |v| {
        assert_eq!(v, 11);
        0
    });
    assert_eq!(ok, ReleaseFenceOutcome::Signalled);
    assert_eq!(ok.device_lost_hr(), None);
    assert_eq!(released, 11);
    assert_eq!(ring.header().released_gen[1].load(Ordering::SeqCst), 3);
    assert_eq!(ring.header().released[1].load(Ordering::SeqCst), 11);

    // Failed Signal (e.g. DXGI_ERROR_DEVICE_REMOVED) must NOT write an unreachable
    // fence value, must unpin `reading`, and must surface the device-lost HRESULT.
    let device_removed = 0x887A_0005_u32 as i32;
    ring.header().publish(3, 2, 2);
    assert!(ring.header().take(3).is_some());
    let lost = publish_release_fence(&mut released, &ring, 3, 2, |_| device_removed);
    assert_eq!(lost, ReleaseFenceOutcome::SignalFailed(device_removed));
    assert_eq!(lost.device_lost_hr(), Some(device_removed));
    assert_eq!(released, 11);
    assert_eq!(ring.header().released[2].load(Ordering::SeqCst), 0);
    assert_eq!(
        ring.header().reading.load(Ordering::SeqCst),
        peerparty_protocol::frame_ring::NONE
    );

    // Non-device-lost Signal failure still unpins `reading` without flagging device loss.
    let e_fail = 0x8000_4005_u32 as i32;
    ring.header().publish(3, 2, 3);
    assert!(ring.header().take(3).is_some());
    let non_lost = publish_release_fence(&mut released, &ring, 3, 2, |_| e_fail);
    assert_eq!(non_lost, ReleaseFenceOutcome::SignalFailed(e_fail));
    assert_eq!(non_lost.device_lost_hr(), None);
    assert_eq!(
        ring.header().reading.load(Ordering::SeqCst),
        peerparty_protocol::frame_ring::NONE
    );

    // Saturated `u64::MAX` must not overflow or invoke `Signal`, and must unpin `reading`.
    ring.header().publish(3, 0, 4);
    assert!(ring.header().take(3).is_some());
    let mut saturated = u64::MAX;
    let mut called = false;
    let overflow = publish_release_fence(&mut saturated, &ring, 3, 0, |_| {
        called = true;
        0
    });
    assert_eq!(overflow, ReleaseFenceOutcome::Overflow);
    assert_eq!(overflow.device_lost_hr(), None);
    assert!(!called);
    assert_eq!(saturated, u64::MAX);
    assert_eq!(
        ring.header().reading.load(Ordering::SeqCst),
        peerparty_protocol::frame_ring::NONE
    );
}
