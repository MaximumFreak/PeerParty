use crate::frame_plan::resolve_target_size;

use super::*;

#[test]
fn want_composition_enables_hwnd_flip_for_opaque_sdr_vsync_and_tearing() {
    assert!(
        want_composition(true, 0, true, false),
        "transparency needs DirectComposition"
    );
    assert!(
        want_composition(true, 1, true, false),
        "transparency under VSync needs DirectComposition"
    );
    assert!(
        !want_composition(false, 1, true, false),
        "opaque SDR VSync uses HWND Independent Flip"
    );
    assert!(
        !want_composition(false, 1, false, false),
        "opaque SDR VSync uses HWND Independent Flip even without tearing"
    );
    assert!(
        !want_composition(false, 2, true, false),
        "half-rate SDR VSync uses HWND Independent Flip"
    );
    assert!(
        want_composition(false, 0, false, false),
        "unsynced without tearing stays on DirectComposition"
    );
    assert!(
        want_composition(false, 0, true, true),
        "HDR scRGB stays on DirectComposition"
    );
    assert!(
        want_composition(false, 1, true, true),
        "HDR scRGB VSync stays on DirectComposition"
    );
    assert!(
        !want_composition(false, 0, true, false),
        "unsynced SDR with tearing uses HWND flip"
    );
}

#[test]
fn late_latch_window_scales_cleanly_with_refresh_and_divisor() {
    let w60 = late_latch_window(60, 1);
    assert_eq!(w60, std::time::Duration::from_micros(16_666 - 2_500));
    let w120 = late_latch_window(120, 1);
    assert_eq!(w120, std::time::Duration::from_micros(8_333 - 2_083));
    let w240 = late_latch_window(240, 1);
    assert_eq!(w240, std::time::Duration::from_micros(4_166 - 1_041));
    let w60_half = late_latch_window(60, 2);
    assert_eq!(w60_half, std::time::Duration::from_micros(33_333 - 2_500));
}

/// An unsignalled content fence (an in-flight GPU copy or a stalled/dying copy) must
/// never block the compositor CPU thread or unpin the previously completed slot:
/// `any_fresh` and `take_frames` return immediately, arm the frame event via
/// `SetEventOnCompletion`, and take the new slot as soon as the fence completes.
#[test]
fn unready_content_fence_falls_back_to_previous_slot_without_stalling() {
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

    // Frame 1 in slot 0: signal content fence to 1 and wait for completion via `frames`.
    ring.header().publish(1, 0, 1);
    ctx4.signal(content_fence, 1);
    ctx.flush();
    if !any_fresh(std::slice::from_mut(&mut pane), frames) {
        // SAFETY: `frames` is a valid non-null event handle created above.
        assert_eq!(unsafe { WaitForSingleObject(frames, 1000) }, WAIT_OBJECT_0);
    }
    assert!(any_fresh(std::slice::from_mut(&mut pane), frames));
    let mut dirty = false;
    let (fresh, take, taken) =
        take_frames(&mut r, std::slice::from_mut(&mut pane), &mut dirty, frames);
    assert!(fresh);
    assert_eq!(
        take,
        vec![Some((0, 0))],
        "CPU-verified frame passes ready=0 (no GPU wait)"
    );
    assert_eq!(taken, vec![true]);
    assert_eq!(
        ring.header().reading.load(Ordering::SeqCst),
        1 << 32,
        "reading pinned on slot 0"
    );

    // Frame 2 in slot 1 (ready=2) AND Frame 3 in slot 2 (ready=3), both unready ->
    // returns immediately (zero CPU timer-tick stall), reports not fresh, arms `frames`
    // for the earliest pending fence (2), and keeps slot 0 pinned.
    ring.header().publish(1, 1, 2);
    ring.header().publish(1, 2, 3);
    let t0 = std::time::Instant::now();
    assert!(
        !any_fresh(std::slice::from_mut(&mut pane), frames),
        "unready fences do not trigger a stale present"
    );
    let (fresh, take, taken) =
        take_frames(&mut r, std::slice::from_mut(&mut pane), &mut dirty, frames);
    assert!(
        t0.elapsed() < std::time::Duration::from_millis(50),
        "non-blocking fence check"
    );
    assert!(!fresh);
    assert_eq!(
        take,
        vec![Some((0, 0))],
        "redraws previously completed slot 0"
    );
    assert_eq!(
        taken,
        vec![true],
        "still releases redrawn active-generation slot 0"
    );
    assert_eq!(
        ring.header().reading.load(Ordering::SeqCst),
        1 << 32,
        "reading still protects slot 0"
    );

    // Once the producer signals content fence to 2 (while Frame 3 in slot 2 is STILL
    // in flight!), `frames` wakes immediately and completed slot 1 is taken without
    // being starved by pipelined slot 2.
    ctx4.signal(content_fence, 2);
    ctx.flush();
    assert_eq!(
        // SAFETY: `frames` is a valid non-null event handle created above.
        unsafe { WaitForSingleObject(frames, 1000) },
        WAIT_OBJECT_0,
        "SetEventOnCompletion must wake frames"
    );
    assert!(any_fresh(std::slice::from_mut(&mut pane), frames));
    let (fresh, take, taken) =
        take_frames(&mut r, std::slice::from_mut(&mut pane), &mut dirty, frames);
    assert!(fresh);
    assert_eq!(take, vec![Some((1, 0))]);
    assert_eq!(taken, vec![true]);
    assert_eq!(ring.header().reading.load(Ordering::SeqCst), (1 << 32) | 1);

    // Now Frame 3 completes -> `frames` wakes and slot 2 is taken.
    ctx4.signal(content_fence, 3);
    ctx.flush();
    assert_eq!(
        // SAFETY: `frames` is a valid non-null event handle created above.
        unsafe { WaitForSingleObject(frames, 1000) },
        WAIT_OBJECT_0,
        "SetEventOnCompletion must wake frames for pipelined slot 2"
    );
    assert!(any_fresh(std::slice::from_mut(&mut pane), frames));
    let (fresh, take, taken) =
        take_frames(&mut r, std::slice::from_mut(&mut pane), &mut dirty, frames);
    assert!(fresh);
    assert_eq!(take, vec![Some((2, 0))]);
    assert_eq!(taken, vec![true]);
    assert_eq!(ring.header().reading.load(Ordering::SeqCst), (1 << 32) | 2);
    if system_proc("dcomp.dll", c"DCompositionCreateDevice").is_some() {
        assert!(
            r.dcomp_dev.is_some(),
            "DirectComposition device bound when dcomp.dll is present"
        );
        assert!(r.dcomp_target.is_some());
        assert!(r.dcomp_visual.is_some());
    }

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
fn present_args_only_allow_tearing_when_unsynced_on_hwnd_flip() {
    assert_eq!(
        present_args(0, false, true),
        (0, DXGI_PRESENT_ALLOW_TEARING)
    );
    assert_eq!(present_args(0, false, false), (0, 0));
    assert_eq!(
        present_args(0, true, true),
        (0, 0),
        "DirectComposition cannot use ALLOW_TEARING"
    );
    assert_eq!(
        present_args(1, false, true),
        (1, 0),
        "sync_interval > 0 forbids ALLOW_TEARING"
    );
    assert_eq!(present_args(2, false, true), (2, 0));
    assert_eq!(
        present_args(9, false, true),
        (4, 0),
        "clamped to DXGI max sync interval 4"
    );
}

/// Switching the live swap chain from DirectComposition to an opaque HWND flip-model
/// swap chain (Independent Flip / tearing-capable) and back succeeds on the same HWND
/// without recreating the D3D11 device.
#[test]
fn swap_chain_switches_between_dcomp_and_hwnd_flip_cleanly() {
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
    let mut r =
        Renderer::new_with_mode(hwnd, default_luid().expect("an adapter"), true).expect("renderer");
    let orig_dev = r.dev.as_raw();
    if system_proc("dcomp.dll", c"DCompositionCreateDevice").is_some() {
        assert!(r.composition, "starts in DirectComposition mode");
        assert!(r.dcomp_dev.is_some());
    }
    // Switch to opaque HWND flip-model swap chain.
    assert!(
        r.switch_swap_chain(false),
        "switching to HWND flip-model swap chain must succeed"
    );
    assert!(!r.composition);
    assert!(r.dcomp_dev.is_none());
    assert_eq!(
        r.dev.as_raw(),
        orig_dev,
        "D3D11 device stays alive across swap chain switch"
    );
    assert!(
        r.target(None).is_some(),
        "backbuffer RTV ready on HWND flip swap chain"
    );
    let (interval, flags) = present_args(0, r.composition, r.allow_tearing);
    let hr = r
        .swap
        .as_ref()
        .expect("swap chain")
        .present(interval, flags);
    assert!(
        hr >= 0,
        "Present({interval}, {flags:#x}) on HWND flip swap chain failed: {hr:#x}"
    );

    // Switch back to DirectComposition (e.g. if a player exits and a GDI label shows).
    if system_proc("dcomp.dll", c"DCompositionCreateDevice").is_some() {
        assert!(
            r.switch_swap_chain(true),
            "switching back to DirectComposition must succeed"
        );
        assert!(r.composition);
        assert!(r.dcomp_dev.is_some());
        assert_eq!(r.dev.as_raw(), orig_dev);
        assert!(
            r.target(None).is_some(),
            "backbuffer RTV ready on DirectComposition swap chain"
        );
        // DirectComposition swap chain can pre-resize larger than the 64x64 HWND.
        assert!(
            r.target(Some((128, 96))).is_some(),
            "DirectComposition target_size_override resizes independently of HWND"
        );
        assert_eq!(r.size, (128, 96));
        let hr = r.swap.as_ref().expect("swap chain").present(1, 0);
        assert!(
            hr >= 0,
            "Present(1, 0) on DirectComposition failed: {hr:#x}"
        );
    }
    drop(r);
    // SAFETY: Destroys the temporary test window created above.
    unsafe { DestroyWindow(hwnd) };
}

#[test]
fn set_failed_tracks_per_pane_and_device_failure_states() {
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
    let dummy = Arc::new(SharedSurface {
        generation: 1,
        pid: 1,
        textures: [std::ptr::null_mut(); SLOTS],
        content: std::ptr::null_mut(),
        release: std::ptr::null_mut(),
        format: 87,
        color_space: 0,
        size: (64, 64),
        pixels: None,
    });
    let mut panes = vec![Pane::default(), Pane::default()];
    set_failed(&shared, &panes, false);
    assert!(!shared.device_failed.load(Ordering::Acquire));
    assert_eq!(*shared.failed.lock(), vec![false, false]);

    panes[1].failed = Some(dummy);
    set_failed(&shared, &panes, false);
    assert_eq!(*shared.failed.lock(), vec![false, true]);

    set_failed(&shared, &panes, true);
    assert!(shared.device_failed.load(Ordering::Acquire));
    assert_eq!(*shared.failed.lock(), vec![false, true]);

    reset_gpu(&mut panes);
    set_failed(&shared, &panes, false);
    assert!(!shared.device_failed.load(Ordering::Acquire));
    assert_eq!(*shared.failed.lock(), vec![false, false]);
}

#[test]
fn target_size_override_packs_and_applies_only_to_composition() {
    assert_eq!(pack_size_override(None), 0);
    assert_eq!(pack_size_override(Some((0, 1440))), 0);
    assert_eq!(pack_size_override(Some((3440, 0))), 0);
    assert_eq!(unpack_size_override(0), None);
    let packed = pack_size_override(Some((3440, 1440)));
    assert_eq!(unpack_size_override(packed), Some((3440, 1440)));

    assert_eq!(
        resolve_target_size(true, (1280, 720), Some((3440, 1440))),
        (3440, 1440)
    );
    assert_eq!(resolve_target_size(true, (1280, 720), None), (1280, 720));
    assert_eq!(
        resolve_target_size(true, (1280, 720), Some((0, 1440))),
        (1280, 720)
    );
    assert_eq!(
        resolve_target_size(false, (1280, 720), Some((3440, 1440))),
        (1280, 720)
    );
}

#[test]
fn atomic_underlay_with_size_override_clears_hold_and_updates_size() {
    // SAFETY: Creating unnamed auto-reset Win32 events with default security attributes.
    let wake_evt = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
    // SAFETY: Creating unnamed auto-reset Win32 events with default security attributes.
    let frames_evt = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
    assert!(!wake_evt.is_null() && !frames_evt.is_null());
    let shared = Arc::new(Shared {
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
        composition_active: AtomicBool::new(true),
        state_rev: std::sync::atomic::AtomicU64::new(0),
        hold_frame: AtomicBool::new(true),
        instant_present: AtomicBool::new(false),
        quit: AtomicBool::new(false),
    });
    let gpu = Gpu {
        shared: shared.clone(),
        wake: Arc::new(WakeHandle::new(wake_evt)),
        _frames: Arc::new(Handle(frames_evt)),
        event_name: String::new(),
        thread: None,
        left_running: false,
    };
    gpu.set_underlay_with_size_override(
        Some(crate::gpu_egui::EguiLayer {
            shapes: Vec::new(),
            pixels_per_point: 1.25,
        }),
        egui::TexturesDelta::default(),
        Some((3440, 1440)),
    );
    assert!(!shared.hold_frame.load(Ordering::Acquire));
    assert!(shared.instant_present.load(Ordering::Acquire));
    assert_eq!(
        unpack_size_override(shared.target_size_override.load(Ordering::Acquire)),
        Some((3440, 1440))
    );
    assert_eq!(shared.ui.lock().rev, 1);

    // Clearing the override resets it quietly without incrementing `ui.rev`.
    gpu.clear_target_size_override();
    assert_eq!(shared.target_size_override.load(Ordering::Acquire), 0);
    assert_eq!(shared.ui.lock().rev, 1);
}

#[test]
fn project_cursor_pos_matches_rotated_input_mapping() {
    let dest = PaneRect {
        x: 100,
        y: 50,
        width: 800,
        height: 600,
    };
    let src = (1280u32, 720u32);
    let uv = [0.1, 0.2, 0.9, 0.8];
    for rot in 0..4u8 {
        let (cx, cy) = (340, 210);
        let (gx, gy) =
            crate::geometry::map_point_to_source_uv_rotated(cx, cy, dest, uv, src.0, src.1, rot)
                .expect("mapped");
        let (sx, sy) = super::super::draw::project_cursor_pos(gx, gy, src, dest, uv, rot);
        assert!(
            (sx - cx as f32).abs() <= 2.0 && (sy - cy as f32).abs() <= 2.0,
            "rot={rot}: expected ({cx}, {cy}), got ({sx}, {sy}) via game ({gx}, {gy})"
        );
    }
}
