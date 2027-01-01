# `host` Subsystem Guide

Split-screen session host, per-monitor compositor coordination, IPC pipe handling, and unified overlay bridge.

## Key Modules
- `crates/app/host/src/lib.rs`: `SessionHost` state, lifecycle, and module wiring (`session_host.rs`, `session_host_ui.rs`, `session_util.rs`); enforces `#![cfg_attr(not(test), deny(clippy::indexing_slicing))]`.
- `crates/app/host/src/compositor/`: per-monitor rendering threads, layer stacking, DWM fallback, shared state (`types.rs`), pane/monitor layout (`layout.rs`), quality/scaling/companion (`quality.rs`), monitor reconciliation (`monitors.rs`), overlay/stage bridge (`overlay.rs`), and input/instance sync (`input_sync.rs` with `input_sync/{pointer,instances,windows,unix}.rs`).
- `crates/app/host/src/session_loop/`: focus tracking, pacing, stagger launches, and session ticks (`tick_helpers.rs`).
- `crates/app/host/src/session_overlay/`: overlay lifecycle, input routing, toasts, render hooks, and hot-reloaded preferences.
- `crates/app/host/src/session_ipc.rs`, `crates/app/host/src/pipe.rs`, `crates/app/host/src/session_input.rs` (`session_input_seats.rs`), `crates/app/host/src/session_launch.rs`, `crates/app/host/src/session_shell.rs` (`session_shell_frame.rs`): IPC dispatch, input hub coordination, launch sequencing, and shell actions.
- `crates/app/host/src/platform/`: OS boundary (`win.rs`, `unix.rs`).

## Invariants
- **No game resizing for zoom:** Zoom-out shell transitions use GPU `StageTransform`; never send spurious `WM_SIZE` to game windows during overlay open/close.
- **IPC sync:** Every new pipe message requires matching updates in `crates/core/protocol/src/ipc.rs`, `crates/hooks/hook/src/ipc.rs`, and `crates/app/host/src/session_ipc.rs`.
- **Preference hot-reload:** Any preference editable while running must wire through `crates/app/rt/src/store/`, `crates/app/shell_ui/src/desktop/settings.rs`, and `crates/app/host/src/session_overlay/mod.rs`.
- **Cross-OS compilation:** Guard Windows/Unix helpers cleanly under `crates/app/host/src/platform/`; keep `#[cfg(unix)]` paths warning-free for Linux CI (`-D dead_code -D unused_imports`).
- **Compositor fallback:** Keep DWM / CPU SHM fallbacks working when GPU frame capture or DMA-BUF import fails.

## Verification
- `cargo clippy --locked --no-deps --all-targets -p peerparty_host -- -D warnings -D dead_code -D unused_imports`
- `cargo nextest run --profile ci --locked -p peerparty_host`
