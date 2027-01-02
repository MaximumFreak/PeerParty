use std::sync::atomic::AtomicBool;
use std::time::Duration;

use super::*;

use crate::x11::swapchain::vsync_divisor_interval_for;

#[test]
fn swapchain_recreate_preserves_acquire_suboptimal() {
    assert!(!swapchain_needs_recreate_after_present(0, 0));
    assert!(swapchain_needs_recreate_after_present(SUBOPTIMAL, 0));
    assert!(swapchain_needs_recreate_after_present(0, SUBOPTIMAL));
    assert!(swapchain_needs_recreate_after_present(0, OUT_OF_DATE));
    assert!(swapchain_needs_recreate_after_present(
        SUBOPTIMAL, SUBOPTIMAL
    ));
}

#[test]
fn sample_frame_nonblack_detects_content() {
    assert!(!sample_frame_nonblack(&[]));
    assert!(!sample_frame_nonblack(&[0u8; 64]));
    // Pure alpha with zero RGB is still black.
    let mut alpha_only = vec![0u8; 64];
    for px in alpha_only.as_chunks_mut::<4>().0 {
        px[3] = 255;
    }
    assert!(!sample_frame_nonblack(&alpha_only));
    alpha_only[1] = 12;
    assert!(sample_frame_nonblack(&alpha_only));
}

#[test]
fn mailbox_present_timestamp_compensates_small_jitter() {
    let base = Instant::now();
    let gap = vsync_divisor_interval_for(2, 60, true).unwrap();
    let slightly_late = base + gap + Duration::from_millis(2);
    // Within one frame gap of `prev + gap`, stay phase-locked to `prev + gap`.
    assert_eq!(
        next_present_timestamp(true, 2, 60, Some(base), slightly_late),
        base + gap
    );
    // After a long stall (> 2*gap), resync to `now`.
    let stalled = base + gap * 3;
    assert_eq!(
        next_present_timestamp(true, 2, 60, Some(base), stalled),
        stalled
    );
    // Non-mailbox always records `now`.
    assert_eq!(
        next_present_timestamp(false, 2, 60, Some(base), slightly_late),
        slightly_late
    );
    // Native Wayland 1x VSync in MAILBOX also stays phase-locked to `prev + 1/hz`.
    let gap1 = vsync_divisor_interval_for(1, 60, true).expect("mailbox 1x interval");
    let slightly_late1 = base + gap1 + Duration::from_millis(2);
    assert_eq!(
        next_present_timestamp(true, 1, 60, Some(base), slightly_late1),
        base + gap1
    );
    let stalled1 = base + gap1 * 3;
    assert_eq!(
        next_present_timestamp(true, 1, 60, Some(base), stalled1),
        stalled1
    );
    assert_eq!(
        next_present_timestamp(false, 1, 60, Some(base), slightly_late1),
        slightly_late1
    );
    assert_eq!(
        next_present_timestamp(true, 0, 60, Some(base), slightly_late1),
        slightly_late1
    );
}

#[test]
fn pace_action_splits_coarse_poll_and_sub_2ms_deadline_tail() {
    let base = Instant::now();
    let gap = vsync_divisor_interval_for(2, 60, true).unwrap();
    let deadline = base + gap;

    // Well before deadline: poll event fds up to 4 ms.
    assert_eq!(
        pace_action_at(true, 2, 60, Some(base), base + Duration::from_millis(4)),
        PaceAction::PollMs(4)
    );
    // Just over the 2 ms window (e.g. 2.5 ms left): poll 1 ms so we land inside the tail.
    assert_eq!(
        pace_action_at(
            true,
            2,
            60,
            Some(base),
            deadline - Duration::from_micros(2500)
        ),
        PaceAction::PollMs(1)
    );
    // Inside the final 2 ms window: finish directly on exact deadline.
    assert_eq!(
        pace_action_at(
            true,
            2,
            60,
            Some(base),
            deadline - Duration::from_micros(1500)
        ),
        PaceAction::FinishAt(deadline)
    );
    // At or past deadline: present immediately.
    assert_eq!(
        pace_action_at(true, 2, 60, Some(base), deadline),
        PaceAction::PresentNow
    );
    assert_eq!(
        pace_action_at(true, 2, 60, Some(base), deadline + Duration::from_millis(1)),
        PaceAction::PresentNow
    );
    // Native Wayland 1x VSync in MAILBOX software-paces at 1/hz.
    let gap1 = vsync_divisor_interval_for(1, 60, true).expect("mailbox 1x interval");
    let deadline1 = base + gap1;
    assert_eq!(
        pace_action_at(true, 1, 60, Some(base), base),
        PaceAction::PollMs(4)
    );
    assert_eq!(
        pace_action_at(
            true,
            1,
            60,
            Some(base),
            deadline1 - Duration::from_micros(2500)
        ),
        PaceAction::PollMs(1)
    );
    assert_eq!(
        pace_action_at(
            true,
            1,
            60,
            Some(base),
            deadline1 - Duration::from_micros(1500)
        ),
        PaceAction::FinishAt(deadline1)
    );
    assert_eq!(
        pace_action_at(true, 1, 60, Some(base), deadline1),
        PaceAction::PresentNow
    );
    // FIFO 1x VSync and unsynced modes (MAILBOX or FIFO) never software-pace.
    assert_eq!(
        pace_action_at(false, 1, 60, Some(base), base),
        PaceAction::PresentNow
    );
    assert_eq!(
        pace_action_at(true, 0, 60, Some(base), base),
        PaceAction::PresentNow
    );
    assert_eq!(
        pace_action_at(false, 0, 60, Some(base), base),
        PaceAction::PresentNow
    );
}

#[test]
fn late_latch_window_matches_refresh_and_divisor() {
    assert_eq!(
        late_latch_window(60, 1),
        Duration::from_micros(16_666 - 2_500)
    );
    assert_eq!(
        late_latch_window(90, 1),
        Duration::from_micros(11_111 - 2_500)
    );
    assert_eq!(
        late_latch_window(120, 1),
        Duration::from_micros(8_333 - 2_083)
    );
    assert_eq!(
        late_latch_window(60, 2),
        Duration::from_micros(33_333 - 2_500)
    );
}

#[test]
fn coalesce_skew_window_matches_refresh_and_divisor() {
    assert_eq!(coalesce_skew_window(60, 1), Duration::from_micros(4_000));
    assert_eq!(coalesce_skew_window(90, 1), Duration::from_micros(2_777));
    assert_eq!(coalesce_skew_window(120, 1), Duration::from_micros(2_083));
    assert_eq!(coalesce_skew_window(60, 2), Duration::from_micros(4_000));
}

#[test]
fn idle_poll_timeout_avoids_500hz_polling_for_dmabuf() {
    assert_eq!(
        idle_poll_timeout_ms(false, false, Duration::from_millis(5)),
        200
    );
    assert_eq!(
        idle_poll_timeout_ms(true, false, Duration::from_millis(5)),
        50
    );
    assert_eq!(
        idle_poll_timeout_ms(true, false, Duration::from_millis(120)),
        200
    );
    assert_eq!(
        idle_poll_timeout_ms(true, false, Duration::from_millis(200)),
        200
    );
    assert_eq!(
        idle_poll_timeout_ms(true, true, Duration::from_millis(5)),
        2
    );
    assert_eq!(
        idle_poll_timeout_ms(true, true, Duration::from_millis(200)),
        12
    );
}

fn poll_bits(fresh: u64, visible: u64, shm: bool) -> PollSummary {
    PollSummary {
        fresh_mask: fresh,
        any_fresh: fresh != 0,
        visible_source_mask: visible,
        any_visible_shm: shm,
        any_visible_source: visible != 0,
    }
}

#[test]
fn coalescer_waits_for_second_pane_then_presents_once() {
    let mut c = FrameCoalescer::new();
    let t0 = Instant::now();

    // Warm up expected_mask with both panes (0b11).
    c.note_poll_at(poll_bits(0b11, 0b11, false), t0);
    assert_eq!(
        c.action_at(1, 60, false, Some(t0), false, t0 + Duration::from_millis(4)),
        CoalesceAction::PresentNow
    );
    c.on_present(false);

    // Next refresh: P1 arrives early at +4 ms -> wait for P2 (DMA-BUF sleeps full remaining ~10 ms).
    let t1 = t0 + Duration::from_millis(4);
    c.note_poll_at(poll_bits(0b01, 0b11, false), t1);
    assert_eq!(
        c.action_at(1, 60, false, Some(t0), false, t1),
        CoalesceAction::WaitMs(10)
    );
    // SHM fallback caps wait at 2 ms so mmap rings are polled promptly.
    assert_eq!(
        c.action_at(1, 60, false, Some(t0), true, t1),
        CoalesceAction::WaitMs(2)
    );
    // VSync off or UI dirty never waits.
    assert_eq!(
        c.action_at(0, 60, false, Some(t0), false, t1),
        CoalesceAction::PresentNow
    );
    assert_eq!(
        c.action_at(1, 60, true, Some(t0), false, t1),
        CoalesceAction::PresentNow
    );

    // P2 arrives at +7 ms -> all expected panes ready, present immediately.
    let t2 = t0 + Duration::from_millis(7);
    c.note_poll_at(poll_bits(0b10, 0b11, false), t2);
    assert_eq!(
        c.action_at(1, 60, false, Some(t0), false, t2),
        CoalesceAction::PresentNow
    );
    c.on_present(false);
    assert!(!c.has_pending_frame());
}

#[test]
fn coalescer_steady_state_refresh_coalesces_without_split_oscillation() {
    let mut c = FrameCoalescer::new();
    let t0 = Instant::now();
    let period = Duration::from_micros(16_667);

    // Refresh 0: both panes present together at t0.
    c.note_poll_at(poll_bits(0b11, 0b11, false), t0);
    c.on_present(false);
    let mut last_present = Some(t0);

    // Refreshes 1..=3: panes arrive 1 period later, 0.5 ms apart.
    // Even though `now > last_present + late_latch_window`, skew window coalesces them.
    for n in 1u32..=3 {
        let p1_at = t0 + period * n;
        let p2_at = p1_at + Duration::from_micros(500);
        c.note_poll_at(poll_bits(0b01, 0b11, false), p1_at);
        assert_eq!(
            c.action_at(1, 60, false, last_present, false, p1_at),
            CoalesceAction::WaitMs(4)
        );
        c.note_poll_at(poll_bits(0b10, 0b11, false), p2_at);
        assert_eq!(
            c.action_at(1, 60, false, last_present, false, p2_at),
            CoalesceAction::PresentNow
        );
        c.on_present(false);
        last_present = Some(p2_at);
    }
}

#[test]
fn coalescer_late_peer_bypasses_wait_after_partial_present() {
    let mut c = FrameCoalescer::new();
    let t0 = Instant::now();

    // Warm up both panes.
    c.note_poll_at(poll_bits(0b11, 0b11, false), t0);
    c.on_present(false);

    // Refresh 1: P1 arrives at +16.7 ms, waits 4 ms, P2 misses -> P1 presents alone at +20.7 ms.
    let p1_at = t0 + Duration::from_micros(16_667);
    c.note_poll_at(poll_bits(0b01, 0b11, false), p1_at);
    let partial_at = p1_at + Duration::from_millis(4);
    assert_eq!(
        c.action_at(1, 60, false, Some(t0), false, partial_at),
        CoalesceAction::PresentNow
    );
    c.on_present(false);

    // P2 arrives 1 ms later: must bypass waiting (no ~13 ms stall) and not penalize P1.
    let p2_late = partial_at + Duration::from_millis(1);
    c.note_poll_at(poll_bits(0b10, 0b11, false), p2_late);
    assert_eq!(
        c.action_at(1, 60, false, Some(partial_at), false, p2_late),
        CoalesceAction::PresentNow
    );
    c.on_present(false);

    // Next refresh: P1 arrives and still waits for P2 (both remain expected).
    let next_p1 = p2_late + Duration::from_millis(12);
    c.note_poll_at(poll_bits(0b01, 0b11, false), next_p1);
    assert!(matches!(
        c.action_at(1, 60, false, Some(p2_late), false, next_p1),
        CoalesceAction::WaitMs(_)
    ));
}

#[test]
fn coalescer_tolerates_single_miss_and_retires_stalled_pane() {
    let mut c = FrameCoalescer::new();
    let t0 = Instant::now();
    let deadline = t0 + late_latch_window(60, 1);

    // Both panes expected.
    c.note_poll_at(poll_bits(0b11, 0b11, false), t0);
    c.on_present(false);

    // Refresh 1: P2 misses deadline (transient stutter) -> presents at deadline, P2 stays expected.
    c.note_poll_at(poll_bits(0b01, 0b11, false), t0 + Duration::from_millis(4));
    assert_eq!(
        c.action_at(1, 60, false, Some(t0), false, deadline),
        CoalesceAction::PresentNow
    );
    c.on_present(false);

    // Refresh 2: P1 arrives early -> still waits for P2 (1 miss < limit).
    let t2 = t0 + Duration::from_millis(4);
    c.note_poll_at(poll_bits(0b01, 0b11, false), t2);
    assert!(matches!(
        c.action_at(1, 60, false, Some(t0), false, t2),
        CoalesceAction::WaitMs(_)
    ));
    // P2 misses a 2nd consecutive refresh -> retired from expected_mask.
    c.on_present(false);

    // Refresh 3: P1 now presents immediately without waiting for paused P2.
    c.note_poll_at(poll_bits(0b01, 0b11, false), t2);
    assert_eq!(
        c.action_at(1, 60, false, Some(t0), false, t2),
        CoalesceAction::PresentNow
    );
    c.on_present(false);

    // Once P2 resumes publishing, it automatically rejoins expected_mask.
    c.note_poll_at(poll_bits(0b10, 0b11, false), t2);
    c.on_present(true); // dirty present does not penalize P1
    c.note_poll_at(poll_bits(0b01, 0b11, false), t2);
    assert!(matches!(
        c.action_at(1, 60, false, Some(t0), false, t2),
        CoalesceAction::WaitMs(_)
    ));
}

#[test]
fn coalescer_drops_hidden_pane_immediately() {
    let mut c = FrameCoalescer::new();
    let t0 = Instant::now();
    c.note_poll_at(poll_bits(0b11, 0b11, false), t0);
    c.on_present(false);

    // P2 becomes hidden (visible_source_mask drops to 0b01): P1 presents without waiting.
    let t1 = t0 + Duration::from_millis(4);
    c.note_poll_at(poll_bits(0b01, 0b01, false), t1);
    assert_eq!(
        c.action_at(1, 60, false, Some(t0), false, t1),
        CoalesceAction::PresentNow
    );
}

#[test]
fn pace_timer_waits_for_deadline_and_honors_quit() {
    let timer = PaceTimer::new();
    let quit = AtomicBool::new(false);

    // Already-elapsed deadline returns immediately.
    timer.finish_deadline(Instant::now(), &quit);

    // Short 2 ms deadline completes on or after target without hanging.
    let start = Instant::now();
    let target = start + Duration::from_millis(2);
    timer.finish_deadline(target, &quit);
    assert!(Instant::now() >= target, "timer returned before deadline");

    // Pre-set quit flag returns immediately without waiting for a long deadline.
    quit.store(true, Ordering::Release);
    let q_start = Instant::now();
    timer.finish_deadline(q_start + Duration::from_secs(1), &quit);
    assert!(q_start.elapsed() < Duration::from_millis(50));
}

#[test]
fn sync_overlays_shares_arc_egui_layers_without_deep_clone() {
    use std::sync::atomic::{AtomicI32, AtomicU8, AtomicU32, AtomicU64};

    use peerparty_base::sync::Mutex;
    use peerparty_rt::display::MonitorBounds;

    let shared = Shared {
        want_rev: AtomicU64::new(0),
        want: Mutex::new((0, Vec::new())),
        live: Mutex::new(Vec::new()),
        overlay_stage_rev: AtomicU64::new(0),
        overlay_stage: Mutex::new(crate::x11::OverlayStageState::default()),
        toast_state_rev: AtomicU64::new(0),
        toast_state: Mutex::new(crate::x11::ToastState::default()),
        supports_gpu_egui: AtomicBool::new(true),
        host_dmabuf_caps: Mutex::new(None),
        bounds: Mutex::new(MonitorBounds {
            x: 0,
            y: 0,
            width: 1280,
            height: 800,
            dpi: 96,
        }),
        origin_x: AtomicI32::new(0),
        origin_y: AtomicI32::new(0),
        pending_bounds: Mutex::new(None),
        pending_warp: Mutex::new(None),
        xid: AtomicU64::new(0),
        live_scale_120: AtomicU32::new(0),
        click: Mutex::new(None),
        session_any_visible: AtomicBool::new(false),
        hide_cursor: AtomicBool::new(false),
        idle_hide_cursor: AtomicBool::new(false),
        sync_interval: AtomicU8::new(1),
        upscale: AtomicBool::new(true),
        refresh_hz: AtomicU32::new(60),
        resized: AtomicBool::new(false),
        close: AtomicBool::new(false),
        quit: AtomicBool::new(false),
        wake: None,
    };

    let ov_arc = Arc::new(EguiLayer {
        shapes: Vec::new(),
        pixels_per_point: 1.5,
    });
    let toast_arc = Arc::new(EguiLayer {
        shapes: Vec::new(),
        pixels_per_point: 1.0,
    });
    {
        let mut os = lock(&shared.overlay_stage);
        os.egui_overlay.rev = 1;
        os.egui_overlay.layer = Some(Arc::clone(&ov_arc));
        shared.overlay_stage_rev.fetch_add(1, Ordering::Release);
    }
    {
        let mut ts = lock(&shared.toast_state);
        ts.egui_toast.rev = 1;
        ts.egui_toast.layer = Some(Arc::clone(&toast_arc));
        shared.toast_state_rev.fetch_add(1, Ordering::Release);
    }

    let mut pl = PresentLoop::new();
    pl.dirty = false;
    assert!(pl.sync_overlays(&shared));
    assert!(pl.dirty);
    assert!(
        pl.cur_egui
            .as_ref()
            .is_some_and(|l| Arc::ptr_eq(l, &ov_arc))
    );
    assert!(
        pl.cur_egui_toast
            .as_ref()
            .is_some_and(|l| Arc::ptr_eq(l, &toast_arc))
    );

    // Steady-state unchanged rev skips both overlay_stage and toast_state locks.
    pl.dirty = false;
    assert!(!pl.sync_overlays(&shared));
    assert!(!pl.dirty);

    // Delta-only push with bumped overlay_stage_rev marks dirty without changing layer rev.
    let mut delta = peerparty_gfx::gpu_egui::TexturesDelta::default();
    delta
        .free
        .insert(peerparty_gfx::gpu_egui::TextureId::Managed(42));
    {
        let mut os = lock(&shared.overlay_stage);
        os.egui_overlay.push_delta(delta);
        shared.overlay_stage_rev.fetch_add(1, Ordering::Release);
    }
    assert!(!pl.sync_overlays(&shared));
    assert!(pl.dirty);
    assert_eq!(pl.overlay_stage_seen, 2);
}
