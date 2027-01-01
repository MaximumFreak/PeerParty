# `perf` Subsystem Guide

Live performance telemetry, bottleneck diagnostics, CPU affinity/priority controls, auto-pacing, and in-game HUD (`peerparty_perf`).

## Key Modules
- `crates/app/perf/src/lib.rs`: `PerfMonitor`, `SampleMode`, `PerfHudMode`, `PerfPreset`, `CopyPerf`, `SystemPerf`, `PerfSnapshot`.
- `crates/app/perf/src/worker.rs`: `BackgroundPerfMonitor` off-thread sampling so the host compositor never stalls on OS queries.
- `crates/app/perf/src/diag.rs` & `crates/app/perf/src/pacer.rs`: bottleneck detection (`diagnose_issues`) and closed-loop `AutoFairPacer`.
- `crates/app/perf/src/affinity.rs` & `crates/app/perf/src/hud.rs`: live CPU affinity/priority controls and egui in-game HUD rendering.
- `crates/app/perf/src/win.rs` & `crates/app/perf/src/win/`: Windows DXGI/GPU/VRAM/thread telemetry and tuning (`dxgi.rs`, `gpu.rs`, `tuning.rs`).
- `crates/app/perf/src/linux.rs` & `crates/app/perf/src/linux/`: Linux `/proc`, `/sys/class/drm`, `hwmon`, and optional NVML sampling (`live.rs`, `nvml.rs`).

## Invariants
- **Safety documentation:** `#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]`.
- **Zero idle game overhead:** Sample only when the Performance tab, Shell UI, HUD, or auto-pacer is active, throttled to `SAMPLE_INTERVAL` (500 ms / ~2 Hz). Use `SampleMode::SystemOnly` when only auto-pacing needs metrics.
- **System32-only DLL loading (Windows):** Dynamic Windows APIs must load strictly from System32 (`LOAD_LIBRARY_SEARCH_SYSTEM32`).
- **Localization:** User-facing labels use `peerparty_rt::t!` keys present in all locale files.

## Verification
- `cargo clippy --locked --no-deps --all-targets -p peerparty_perf -- -D warnings -D dead_code -D unused_imports`
- `cargo nextest run --profile ci --locked -p peerparty_perf`
