use super::*;
use std::time::{Duration, Instant};

use crate::diag::{ISSUE_HIDE_STREAK, IssueTracker, suggested_lower_scale};

fn mk_copy(i: usize, fps: f32, cpu_pct: f32, capture: CaptureKind) -> CopyPerf {
    CopyPerf {
        index: i,
        name: format!("Player {}", i + 1),
        pid: 1000 + i as u32,
        gone: false,
        fps,
        frame_ms: if fps > 0.0 { 1000.0 / fps } else { 0.0 },
        fps_1pct_low: fps * 0.92,
        frame_ms_p99: if fps > 0.0 {
            1000.0 / (fps * 0.92)
        } else {
            0.0
        },
        pacing_jitter_ms: 0.4,
        has_ring_perf: true,
        cpu_pct,
        gpu_pct: Some(35.0),
        vram_mib: Some(1800),
        ram_mib: 1024,
        threads: 24,
        capture,
        api: "d3d11".into(),
        viewport: (960, 1080),
        render_scale: 100,
        monitor: 0,
        monitor_hz: 60,
        fps_history: Vec::new(),
        frame_ms_history: Vec::new(),
    }
}

#[test]
fn diagnoses_framerate_mismatch_vram_gpu_cpu_stutter_and_fallback() {
    let mut c0 = mk_copy(0, 120.0, 50.0, CaptureKind::GpuShared);
    c0.fps_1pct_low = 60.0; // triggers stutter check too
    let c1 = mk_copy(1, 50.0, 45.0, CaptureKind::DwmFallback);
    let copies = vec![c0, c1];
    let sys = SystemPerf {
        logical_cores: 8,
        cpu_pct: 95.0,
        gpu_pct: Some(98.0),
        gpu_name: "Test GPU".into(),
        gpu_temp_c: Some(72.0),
        gpu_power_w: None,
        ram_used_mib: 8000,
        ram_total_mib: 16384,
        vram_used_mib: 7500,
        vram_budget_mib: 8000,
        target_hz: 120,
        cpu_history: Vec::new(),
        gpu_history: Vec::new(),
    };
    let diag = DiagContext {
        vram_budget_on: true,
        cpu_balance_on: true,
        priority_boost_on: false,
        render_scale: 100,
    };
    let issues = diagnose_issues(&copies, &sys, diag);
    assert!(
        issues.iter().any(|i| i.title.contains("Uneven framerates")),
        "{issues:?}"
    );
    assert!(
        issues.iter().any(|i| i.title.contains("High GPU memory")),
        "{issues:?}"
    );
    assert!(
        issues.iter().any(|i| i.title.contains("GPU bottleneck")),
        "{issues:?}"
    );
    assert!(
        issues.iter().any(|i| i.title.contains("High CPU load")),
        "{issues:?}"
    );
    assert!(
        issues
            .iter()
            .any(|i| i.title.contains("Frame pacing stutter")),
        "{issues:?}"
    );
    assert!(
        issues.iter().any(|i| i.title.contains("Window fallback")),
        "{issues:?}"
    );
}

#[test]
fn healthy_copies_report_zero_issues() {
    let copies = vec![
        mk_copy(0, 60.0, 22.0, CaptureKind::GpuShared),
        mk_copy(1, 59.0, 24.0, CaptureKind::GpuShared),
    ];
    let sys = SystemPerf {
        logical_cores: 16,
        cpu_pct: 48.0,
        gpu_pct: Some(68.0),
        gpu_name: "Test GPU".into(),
        gpu_temp_c: Some(60.0),
        gpu_power_w: None,
        ram_used_mib: 6000,
        ram_total_mib: 32768,
        vram_used_mib: 4200,
        vram_budget_mib: 12000,
        target_hz: 60,
        cpu_history: Vec::new(),
        gpu_history: Vec::new(),
    };
    assert!(diagnose_issues(&copies, &sys, DiagContext::default()).is_empty());
}

#[test]
fn parses_linux_proc_and_drm_fdinfo_metrics() {
    assert_eq!(
        linux::parse_proc_meminfo("MemTotal:       16384000 kB\nMemAvailable:    8192000 kB\n"),
        (8000, 16000)
    );
    assert_eq!(
        linux::parse_proc_stat_system(
            "cpu  100 20 80 800 50 10 5 0 0 0\ncpu0 50 10 40 400 25 5 2 0\n"
        ),
        Some((850, 1065))
    );
    assert_eq!(
        linux::parse_proc_stat_pgid_and_ticks("123 (My Game) R 1 99 3 4 5 6 7 8 9 10 250 150 0 0"),
        Some((99, 400))
    );
    assert_eq!(
        linux::parse_proc_status_rss_mib("Name:\tgame\nThreads:\t32\nVmRSS:\t  524288 kB\n"),
        (512, 32)
    );

    let amd = "pos:\t0\ndrm-driver:\tamdgpu\ndrm-client-id:\t42\ndrm-memory-vram:\t1536 MiB\ndrm-engine-gfx:\t987654321 ns\n";
    let parsed = linux::parse_drm_fdinfo(amd).expect("amdgpu fdinfo parsed");
    assert_eq!(parsed.client_id, Some(42));
    assert_eq!(parsed.vram_bytes, 1536 * 1024 * 1024);
    assert_eq!(parsed.engine_ns, 987_654_321);

    let xe = "drm-driver:\txe\ndrm-client-id:\t7\ndrm-resident-local0:\t204800 KiB\ndrm-engine-render:\t50000 us\n";
    let parsed_xe = linux::parse_drm_fdinfo(xe).expect("intel xe fdinfo parsed");
    assert_eq!(parsed_xe.vram_bytes, 204800 * 1024);
    assert_eq!(parsed_xe.engine_ns, 50_000_000);

    // Steam Deck APU (1 GiB carve-out + 7 GiB GTT) reports unified GPU memory.
    let mib = 1024 * 1024u64;
    assert_eq!(
        linux::effective_amdgpu_vram_mib(978 * mib, 1024 * mib, Some(1800 * mib), Some(7168 * mib)),
        (2778, 8192, true)
    );
    // Discrete GPU (8 GiB VRAM + 16 GiB GTT) keeps dedicated VRAM only.
    assert_eq!(
        linux::effective_amdgpu_vram_mib(
            6000 * mib,
            8192 * mib,
            Some(2000 * mib),
            Some(16384 * mib)
        ),
        (6000, 8192, false)
    );

    // Topology-aware physical-core partitioning keeps SMT siblings together per player.
    assert_eq!(linux::parse_cpu_list("0,4"), vec![0, 4]);
    assert_eq!(linux::parse_cpu_list("0-1, 4-5"), vec![0, 1, 4, 5]);
    let strided_4c8t = vec![vec![0, 4], vec![1, 5], vec![2, 6], vec![3, 7]];
    assert_eq!(
        linux::partition_physical_cores(&strided_4c8t, 2),
        vec![vec![0, 1, 4, 5], vec![2, 3, 6, 7]]
    );
    assert_eq!(
        linux::partition_physical_cores(&strided_4c8t, 4),
        vec![vec![0, 4], vec![1, 5], vec![2, 6], vec![3, 7]]
    );
    let adjacent_4c8t = vec![vec![0, 1], vec![2, 3], vec![4, 5], vec![6, 7]];
    assert_eq!(
        linux::partition_physical_cores(&adjacent_4c8t, 2),
        vec![vec![0, 1, 2, 3], vec![4, 5, 6, 7]]
    );

    // GPU % smoothing ignores 0% inter-frame idle gaps when DRM fdinfo shows active load,
    // and dampens 0% <-> 100% instantaneous sysfs spikes.
    let mut ema = None;
    for sys in [100.0, 0.0, 100.0, 0.0, 100.0] {
        ema = linux::smooth_linux_gpu_pct(ema, Some(sys), Some(60.0));
        let v = ema.expect("smoothed value");
        assert!(
            (60.0..=70.0).contains(&v),
            "expected steady ~60-68% GPU, got {v}"
        );
    }
    let s1 = linux::smooth_linux_gpu_pct(Some(80.0), Some(0.0), None).unwrap();
    assert!(
        (50.0..=55.0).contains(&s1),
        "sysfs-only EMA should damp 80->0 jump, got {s1}"
    );
}

#[test]
fn capture_classification_keeps_loading_panes_starting_and_flags_real_dwm_fallback() {
    assert_eq!(
        classify_capture(false, false, false, false, false),
        CaptureKind::Starting
    );
    assert_eq!(
        classify_capture(false, false, false, true, false),
        CaptureKind::GpuShared
    );
    assert_eq!(
        classify_capture(false, false, true, false, false),
        CaptureKind::DwmFallback
    );
    assert_eq!(
        classify_capture(false, false, true, true, false),
        CaptureKind::DwmFallback
    );
    assert_eq!(
        classify_capture(false, true, true, true, false),
        CaptureKind::GpuShared
    );
    assert_eq!(
        classify_capture(false, true, false, true, true),
        CaptureKind::PixelCopy
    );
    assert_eq!(
        classify_capture(true, true, true, true, false),
        CaptureKind::Starting
    );
}

#[test]
fn mixed_refresh_monitors_suppress_false_positive_uneven_fps_but_flag_real_drops() {
    let sys = SystemPerf {
        logical_cores: 16,
        cpu_pct: 40.0,
        gpu_pct: Some(60.0),
        gpu_name: String::new(),
        gpu_temp_c: None,
        gpu_power_w: None,
        ram_used_mib: 6000,
        ram_total_mib: 32768,
        vram_used_mib: 4200,
        vram_budget_mib: 12000,
        target_hz: 90,
        cpu_history: Vec::new(),
        gpu_history: Vec::new(),
    };
    let mut p1 = mk_copy(0, 90.0, 22.0, CaptureKind::GpuShared);
    p1.monitor = 0;
    p1.monitor_hz = 90;
    let mut p2 = mk_copy(1, 60.0, 24.0, CaptureKind::GpuShared);
    p2.monitor = 1;
    p2.monitor_hz = 60;
    assert!(diagnose_issues(&[p1.clone(), p2.clone()], &sys, DiagContext::default()).is_empty());

    let mut p1_half = p1.clone();
    p1_half.fps = 45.0;
    p1_half.fps_1pct_low = 42.0;
    let mut p2_half = p2.clone();
    p2_half.fps = 30.0;
    p2_half.fps_1pct_low = 28.0;
    assert!(diagnose_issues(&[p1_half, p2_half], &sys, DiagContext::default()).is_empty());

    let mut p2_slow = p2;
    p2_slow.fps = 35.0;
    p2_slow.fps_1pct_low = 32.0;
    let issues = diagnose_issues(&[p1, p2_slow], &sys, DiagContext::default());
    assert!(
        issues.iter().any(|i| i.title.contains("Uneven framerates")),
        "{issues:?}"
    );
}

#[test]
fn gpu_bottleneck_on_4k_pane_suggests_33_percent_and_steps_down_cleanly() {
    let mut c0 = mk_copy(0, 28.0, 30.0, CaptureKind::PixelCopy);
    c0.viewport = (3840, 2160);
    c0.render_scale = 100;
    let c1 = mk_copy(1, 58.0, 25.0, CaptureKind::PixelCopy);
    let sys = SystemPerf {
        logical_cores: 8,
        cpu_pct: 50.0,
        gpu_pct: Some(99.0),
        gpu_name: "Test APU".into(),
        gpu_temp_c: None,
        gpu_power_w: None,
        ram_used_mib: 6000,
        ram_total_mib: 16384,
        vram_used_mib: 2000,
        vram_budget_mib: 8000,
        target_hz: 60,
        cpu_history: Vec::new(),
        gpu_history: Vec::new(),
    };
    let diag = DiagContext {
        vram_budget_on: true,
        cpu_balance_on: true,
        priority_boost_on: true,
        render_scale: 100,
    };
    let issues = diagnose_issues(&[c0.clone(), c1.clone()], &sys, diag);
    let gpu_issue = issues
        .iter()
        .find(|i| i.title.contains("GPU bottleneck"))
        .expect("gpu issue");
    assert_eq!(gpu_issue.fix, Some(PerfFix::SetRenderScale(33)));

    // Already at 33%: falls back to half-refresh rather than suggesting a lower scale.
    let diag33 = DiagContext {
        render_scale: 33,
        ..diag
    };
    let issues33 = diagnose_issues(&[c0, c1], &sys, diag33);
    let gpu_issue33 = issues33
        .iter()
        .find(|i| i.title.contains("GPU bottleneck"))
        .expect("gpu issue at 33%");
    assert_eq!(gpu_issue33.fix, Some(PerfFix::SetHalfRefresh));
}

#[test]
fn issue_tracker_debounces_spikes_and_holds_active_notices() {
    let mk = |kind: IssueKind, title: &str| PerfIssue {
        kind,
        severity: IssueSeverity::Warning,
        title: title.into(),
        detail: String::new(),
        fix: None,
    };
    let mut tracker = IssueTracker::default();

    // Single transient spike must not surface.
    assert!(
        tracker
            .update(vec![mk(IssueKind::GpuBottleneck, "GPU 96%")])
            .is_empty()
    );
    assert!(tracker.update(vec![]).is_empty());

    // Two consecutive samples surface the notice.
    assert!(
        tracker
            .update(vec![mk(IssueKind::GpuBottleneck, "GPU 96%")])
            .is_empty()
    );
    let active = tracker.update(vec![mk(IssueKind::GpuBottleneck, "GPU 98%")]);
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].kind, IssueKind::GpuBottleneck);
    assert_eq!(active[0].title, "GPU 98%");

    // Brief dips below threshold keep the notice steady until ISSUE_HIDE_STREAK clear samples.
    for _ in 0..(ISSUE_HIDE_STREAK - 1) {
        assert_eq!(tracker.update(vec![]).len(), 1);
    }
    // Re-occurring resets the clear streak.
    let renewed = tracker.update(vec![mk(IssueKind::GpuBottleneck, "GPU 99%")]);
    assert_eq!(renewed.len(), 1);
    assert_eq!(renewed[0].title, "GPU 99%");

    // Sustained clear removes it cleanly.
    for _ in 0..(ISSUE_HIDE_STREAK - 1) {
        assert_eq!(tracker.update(vec![]).len(), 1);
    }
    assert!(tracker.update(vec![]).is_empty());
}

#[test]
fn auto_fair_pacer_engages_on_sustained_gpu_starvation_and_steps_back_up() {
    let mut pacer = AutoFairPacer::default();
    let t0 = Instant::now();

    let mut p1 = mk_copy(0, 20.0, 25.0, CaptureKind::PixelCopy);
    p1.monitor_hz = 90;
    let mut p2 = mk_copy(1, 47.0, 25.0, CaptureKind::PixelCopy);
    p2.monitor_hz = 60;

    // Transient spikes (< 5 s) must not engage.
    assert_eq!(
        pacer.update(&[p1.clone(), p2.clone()], Some(100.0), t0),
        None
    );
    assert_eq!(
        pacer.update(
            &[p1.clone(), p2.clone()],
            Some(100.0),
            t0 + Duration::from_secs(4)
        ),
        None
    );
    // Sustained 5 s starvation engages 30 FPS fair-share lock.
    let ch = pacer
        .update(
            &[p1.clone(), p2.clone()],
            Some(100.0),
            t0 + Duration::from_secs(5),
        )
        .expect("engaged");
    assert_eq!(ch.cap, Some(30));
    assert_eq!(pacer.active_cap, Some(30));

    // Already at floor (30 FPS): continued pressure does not spam changes.
    assert_eq!(
        pacer.update(
            &[p1.clone(), p2.clone()],
            Some(96.0),
            t0 + Duration::from_secs(20)
        ),
        None
    );

    // Sustained GPU headroom at 30/30 FPS steps back up 30 -> 45 -> 60 -> None.
    let mut t = t0 + Duration::from_secs(21);
    let p1_30 = mk_copy(0, 30.0, 20.0, CaptureKind::PixelCopy);
    let p2_30 = mk_copy(1, 30.0, 20.0, CaptureKind::PixelCopy);
    assert_eq!(
        pacer.update(&[p1_30.clone(), p2_30.clone()], Some(65.0), t),
        None
    );
    assert_eq!(
        pacer.update(
            &[p1_30.clone(), p2_30.clone()],
            Some(65.0),
            t + Duration::from_secs(7)
        ),
        None
    );
    t += Duration::from_secs(8);
    assert_eq!(
        pacer.update(&[p1_30, p2_30], Some(65.0), t),
        Some(AutoPaceChange {
            cap: Some(45),
            reason: "headroom"
        })
    );

    // Cooldown holds steady for 8 s, then 8 s of headroom at 45/45 steps up to 60.
    let p1_45 = mk_copy(0, 45.0, 20.0, CaptureKind::PixelCopy);
    let p2_45 = mk_copy(1, 45.0, 20.0, CaptureKind::PixelCopy);
    assert_eq!(
        pacer.update(
            &[p1_45.clone(), p2_45.clone()],
            Some(60.0),
            t + Duration::from_secs(5)
        ),
        None
    );
    t += Duration::from_secs(9);
    assert_eq!(
        pacer.update(&[p1_45.clone(), p2_45.clone()], Some(60.0), t),
        None
    );
    t += Duration::from_secs(8);
    assert_eq!(
        pacer.update(&[p1_45, p2_45], Some(60.0), t),
        Some(AutoPaceChange {
            cap: Some(60),
            reason: "headroom"
        })
    );

    // Sustained headroom at 60/60 releases back to None (uncapped Display).
    let p1_60 = mk_copy(0, 60.0, 20.0, CaptureKind::PixelCopy);
    let p2_60 = mk_copy(1, 60.0, 20.0, CaptureKind::PixelCopy);
    t += Duration::from_secs(9);
    assert_eq!(
        pacer.update(&[p1_60.clone(), p2_60.clone()], Some(55.0), t),
        None
    );
    t += Duration::from_secs(8);
    assert_eq!(
        pacer.update(&[p1_60, p2_60], Some(55.0), t),
        Some(AutoPaceChange {
            cap: None,
            reason: "headroom"
        })
    );
    assert_eq!(pacer.active_cap, None);
}

#[test]
fn auto_fair_pacer_catches_mixed_refresh_gpu_stutter_and_ignores_healthy_refresh() {
    let mut pacer = AutoFairPacer::default();
    let t0 = Instant::now();

    // Healthy mixed-refresh (90 FPS on 90 Hz + 60 FPS on 60 Hz) never trips even at high GPU.
    let mut p1 = mk_copy(0, 89.0, 20.0, CaptureKind::PixelCopy);
    p1.monitor_hz = 90;
    let mut p2 = mk_copy(1, 60.0, 20.0, CaptureKind::PixelCopy);
    p2.monitor_hz = 60;
    assert_eq!(
        pacer.update(&[p1.clone(), p2.clone()], Some(96.0), t0),
        None
    );
    assert_eq!(
        pacer.update(&[p1, p2], Some(96.0), t0 + Duration::from_secs(6)),
        None
    );
    assert_eq!(pacer.active_cap, None);

    // Bottlenecked mixed-refresh with real 1%-low + MAD jitter stutter (44 FPS / 25 low /
    // 6.0 ms jitter @ 90 Hz vs 35 FPS @ 60 Hz, 99% GPU) locks 30 FPS after 5 s.
    let mut b1 = mk_copy(0, 44.0, 35.0, CaptureKind::PixelCopy);
    b1.monitor_hz = 90;
    b1.fps_1pct_low = 25.0;
    b1.pacing_jitter_ms = 6.0;
    let mut b2 = mk_copy(1, 35.0, 35.0, CaptureKind::PixelCopy);
    b2.monitor_hz = 60;
    assert_eq!(
        pacer.update(
            &[b1.clone(), b2.clone()],
            Some(99.0),
            t0 + Duration::from_secs(10)
        ),
        None
    );
    let ch = pacer
        .update(&[b1, b2], Some(99.0), t0 + Duration::from_secs(15))
        .expect("stutter engaged");
    assert_eq!(
        ch,
        AutoPaceChange {
            cap: Some(30),
            reason: "starvation+stutter"
        }
    );

    // Reset and test moderate bottleneck (58 vs 48 FPS -> locks 45 FPS), then solo release.
    pacer.reset();
    let mut s1 = mk_copy(0, 58.0, 25.0, CaptureKind::PixelCopy);
    s1.monitor_hz = 90;
    let mut s2 = mk_copy(1, 48.0, 25.0, CaptureKind::PixelCopy);
    s2.monitor_hz = 60;
    assert_eq!(
        pacer.update(
            &[s1.clone(), s2.clone()],
            Some(97.0),
            t0 + Duration::from_secs(20)
        ),
        None
    );
    assert_eq!(
        pacer.update(
            &[s1.clone(), s2.clone()],
            Some(97.0),
            t0 + Duration::from_secs(25)
        ),
        Some(AutoPaceChange {
            cap: Some(45),
            reason: "starvation"
        })
    );

    // Once locked at 45 FPS and both copies hold 45/45 FPS, isolated 1-2 frame GC hitches
    // (low 1% low = 28 FPS, low MAD jitter = 0.9 ms) and high GPU alone must NOT drop to 30 FPS.
    let mut h1 = mk_copy(0, 45.0, 25.0, CaptureKind::PixelCopy);
    h1.monitor_hz = 90;
    h1.fps_1pct_low = 28.0;
    h1.pacing_jitter_ms = 0.9;
    let mut h2 = mk_copy(1, 45.0, 25.0, CaptureKind::PixelCopy);
    h2.monitor_hz = 60;
    h2.fps_1pct_low = 30.0;
    h2.pacing_jitter_ms = 0.8;
    assert_eq!(
        pacer.update(
            &[h1.clone(), h2.clone()],
            Some(98.0),
            t0 + Duration::from_secs(34)
        ),
        None
    );
    assert_eq!(
        pacer.update(&[h1, h2], Some(98.0), t0 + Duration::from_secs(41)),
        None
    );
    assert_eq!(pacer.active_cap, Some(45));

    // P2 exits -> immediately releases back to uncapped solo play.
    s2.gone = true;
    assert_eq!(
        pacer.update(&[s1, s2], Some(97.0), t0 + Duration::from_secs(42)),
        Some(AutoPaceChange {
            cap: None,
            reason: "solo"
        })
    );
    assert_eq!(pacer.active_cap, None);
}

#[test]
fn auto_fair_pacer_settles_after_pause_and_tries_60_before_45() {
    let mut pacer = AutoFairPacer::default();
    let t0 = Instant::now();

    let mut c1 = mk_copy(0, 58.0, 30.0, CaptureKind::PixelCopy);
    c1.monitor_hz = 90;
    c1.fps_1pct_low = 28.0;
    c1.pacing_jitter_ms = 5.5;
    let mut c2 = mk_copy(1, 68.0, 30.0, CaptureKind::PixelCopy);
    c2.monitor_hz = 60;
    c2.fps_1pct_low = 35.0;
    c2.pacing_jitter_ms = 5.0;

    // Pause when closing menu holds off for AUTO_PACE_SETTLE (5 s) before counting.
    pacer.pause_until_settled(t0);
    assert_eq!(
        pacer.update(
            &[c1.clone(), c2.clone()],
            Some(99.0),
            t0 + Duration::from_secs(4)
        ),
        None
    );
    assert_eq!(
        pacer.update(
            &[c1.clone(), c2.clone()],
            Some(99.0),
            t0 + Duration::from_secs(5)
        ),
        None
    );
    assert_eq!(
        pacer.update(
            &[c1.clone(), c2.clone()],
            Some(99.0),
            t0 + Duration::from_secs(9)
        ),
        None
    );
    // After 5 s settle + 5 s hold, 58/68 FPS tries 60 FPS first (never skipping to 45 FPS).
    let ch = pacer
        .update(&[c1, c2], Some(99.0), t0 + Duration::from_secs(10))
        .expect("engaged at 60");
    assert_eq!(
        ch,
        AutoPaceChange {
            cap: Some(60),
            reason: "stutter"
        }
    );

    // Once settled at 60/60 FPS, isolated GC hitches with low MAD jitter hold steady at 60 FPS.
    let mut g1 = mk_copy(0, 60.0, 25.0, CaptureKind::PixelCopy);
    g1.monitor_hz = 90;
    g1.fps_1pct_low = 23.0;
    g1.pacing_jitter_ms = 0.9;
    let mut g2 = mk_copy(1, 60.0, 25.0, CaptureKind::PixelCopy);
    g2.monitor_hz = 60;
    g2.fps_1pct_low = 32.0;
    g2.pacing_jitter_ms = 0.8;
    assert_eq!(
        pacer.update(
            &[g1.clone(), g2.clone()],
            Some(98.0),
            t0 + Duration::from_secs(19)
        ),
        None
    );
    assert_eq!(
        pacer.update(&[g1, g2], Some(98.0), t0 + Duration::from_secs(26)),
        None
    );
    assert_eq!(pacer.active_cap, Some(60));
}

#[test]
fn perf_monitor_system_only_skips_per_process_stats_and_preserves_fps() {
    let mut mon = PerfMonitor::default();
    let pid = std::process::id();
    let mut inst = PerfInstanceInput {
        name: "Player 1".into(),
        pid,
        launch_pid: pid,
        generation: 1,
        seq: 100,
        ring_perf: Some(peerparty_protocol::frame_ring::RingPerfSummary {
            avg_ms: 16.6,
            p99_ms: 18.0,
            max_ms: 19.0,
            jitter_ms: 0.4,
        }),
        has_surface: true,
        api: "D3D11".into(),
        viewport: (1280, 720),
        gpu_live: true,
        monitor: 0,
        render_scale: 100,
        ..Default::default()
    };

    let t0 = Instant::now();
    let s1 = mon.sample_now(
        &[inst.clone()],
        60,
        &[60],
        DiagContext::default(),
        SampleMode::SystemOnly,
        t0,
    );
    assert_eq!(s1.copies.len(), 1);
    assert_eq!(s1.copies[0].ram_mib, 0);
    assert_eq!(s1.copies[0].threads, 0);
    assert_eq!(s1.copies[0].gpu_pct, None);
    assert_eq!(s1.copies[0].vram_mib, None);
    assert!(s1.issues.is_empty());

    let t1 = t0 + Duration::from_millis(60);
    inst.seq = 104;
    let s2 = mon.sample_now(
        &[inst.clone()],
        60,
        &[60],
        DiagContext::default(),
        SampleMode::SystemOnly,
        t1,
    );
    assert!(
        s2.copies[0].fps > 1.0,
        "SystemOnly still computes FPS from ring seq"
    );
    assert_eq!(s2.copies[0].cpu_pct, 0.0);
    assert_eq!(s2.copies[0].ram_mib, 0);
    assert_eq!(s2.copies[0].threads, 0);

    // Upgrading from SystemOnly to Full within SAMPLE_INTERVAL is not throttled
    // and preserves the prior FPS reading instead of dipping to 0.0 on short dt.
    let t2 = t1 + Duration::from_millis(10);
    let s3 = mon.sample_with_mode_at(
        &[inst],
        60,
        &[60],
        DiagContext::default(),
        SampleMode::Full,
        t2,
    );
    assert_eq!(s3.copies.len(), 1);
    assert!(
        s3.copies[0].fps > 1.0,
        "rapid SystemOnly -> Full upgrade must preserve FPS instead of dropping to 0"
    );
    // No bogus CPU spike from transitioning SystemOnly (None) -> Full (Some).
    assert_eq!(s3.copies[0].cpu_pct, 0.0);
    assert_eq!(mon.last_mode, SampleMode::Full);
}

#[test]
fn background_perf_monitor_offloads_samples_skips_redundant_builds_and_shuts_down() {
    let mut bg = BackgroundPerfMonitor::new();
    assert!(!bg.has_worker(), "worker thread is lazily spawned");
    assert_eq!(bg.snapshot_with_gen().0, 0);

    let t0 = Instant::now();
    let mut builds = 0usize;
    let pid = std::process::id();
    let make_req = |mode: SampleMode| PerfSampleRequest {
        instances: vec![PerfInstanceInput {
            name: "Player 1".into(),
            pid,
            launch_pid: pid,
            generation: 1,
            seq: 10,
            has_surface: true,
            api: "Vulkan".into(),
            viewport: (1280, 720),
            gpu_live: true,
            render_scale: 100,
            ..Default::default()
        }],
        target_hz: 60,
        monitor_hz: vec![60],
        diag: DiagContext::default(),
        mode,
    };

    let _ = bg.request_sample_if_due_at(1, SampleMode::SystemOnly, t0, || {
        builds += 1;
        make_req(SampleMode::SystemOnly)
    });
    assert_eq!(builds, 1);
    assert!(bg.has_worker());

    // Within SAMPLE_INTERVAL with same count & mode: build_request must NOT be called.
    let _ = bg.request_sample_if_due_at(
        1,
        SampleMode::SystemOnly,
        t0 + Duration::from_millis(100),
        || {
            builds += 1;
            make_req(SampleMode::SystemOnly)
        },
    );
    assert_eq!(
        builds, 1,
        "non-due tick must skip building PerfSampleRequest"
    );

    // Upgrading from SystemOnly -> Full within SAMPLE_INTERVAL triggers a fresh submission.
    let _ =
        bg.request_sample_if_due_at(1, SampleMode::Full, t0 + Duration::from_millis(150), || {
            builds += 1;
            make_req(SampleMode::Full)
        });
    assert_eq!(builds, 2, "upgrading to Full mode must trigger a sample");

    // Wait for background thread to publish at least one snapshot.
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut published = None;
    while Instant::now() < deadline {
        let (gen_id, snap) = bg.snapshot_with_gen();
        if gen_id >= 1 {
            published = Some(snap);
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let snap = published.expect("background worker should publish snapshot");
    assert_eq!(snap.copies.len(), 1);
    assert!(snap.system.logical_cores >= 1);

    // Drop must signal stop and join cleanly without hanging.
    let drop_start = Instant::now();
    drop(bg);
    assert!(
        drop_start.elapsed() < Duration::from_secs(2),
        "BackgroundPerfMonitor::drop should join promptly"
    );
}

#[test]
fn suggested_lower_scale_handles_unset_zero_and_monitor_prunes_shrunk_instances() {
    let mut c0 = mk_copy(0, 30.0, 20.0, CaptureKind::GpuShared);
    c0.render_scale = 0;
    assert_eq!(suggested_lower_scale(&[c0], 0, 85), Some(85));

    let mut mon = PerfMonitor::default();
    let pid = std::process::id();
    let mk_inst = |name: &str| PerfInstanceInput {
        name: name.into(),
        pid,
        launch_pid: pid,
        generation: 1,
        seq: 10,
        has_surface: true,
        api: "Vulkan".into(),
        viewport: (1280, 720),
        gpu_live: true,
        render_scale: 100,
        ..Default::default()
    };
    let _ = mon.sample_unthrottled(
        &[mk_inst("P1"), mk_inst("P2")],
        60,
        &[60],
        DiagContext::default(),
        SampleMode::SystemOnly,
    );
    assert!(mon.prev.contains_key(&0) && mon.prev.contains_key(&1));

    let _ = mon.sample_unthrottled(
        &[mk_inst("P1")],
        60,
        &[60],
        DiagContext::default(),
        SampleMode::SystemOnly,
    );
    assert!(mon.prev.contains_key(&0));
    assert!(!mon.prev.contains_key(&1));
    assert!(!mon.fps_history.contains_key(&1));
    assert!(!mon.ft_history.contains_key(&1));
}
