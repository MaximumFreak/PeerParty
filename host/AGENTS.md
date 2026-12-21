# `host` Subsystem Guide

Split-screen session host, per-monitor compositor coordination, IPC pipe handling, and unified overlay bridge.

## Key Modules
- `host/src/lib.rs`: `SessionHost` state and lifecycle.
- `host/src/compositor/`: per-monitor rendering threads, layer stacking, DWM fallback, and `input_sync.rs`.
- `host/src/session_loop/`: focus tracking, pacing, stagger launches, and session ticks.
- `host/src/session_overlay/`: overlay lifecycle, input routing, toasts, render hooks, and hot-reloaded preferences.
- `host/src/session_ipc.rs`, `host/src/pipe.rs`, `host/src/session_input.rs`, `host/src/session_launch.rs`, `host/src/session_shell.rs`: IPC dispatch, input hub coordination, launch sequencing, and shell actions.
- `host/src/platform/`: OS boundary (`win.rs`, `unix.rs`).

## Invariants
- **No game resizing for zoom:** Zoom-out shell transitions use GPU `StageTransform`; never send spurious `WM_SIZE` to game windows during overlay open/close.
- **IPC sync:** Every new pipe message requires matching updates in `protocol/src/ipc.rs`, `hook/src/ipc.rs`, and `host/src/session_ipc.rs`.
- **Preference hot-reload:** Any preference editable while running must wire through `rt/src/store.rs`, `shell_ui/src/desktop/settings.rs`, and `host/src/session_overlay/mod.rs`.
- **Cross-OS compilation:** Guard Windows/Unix helpers cleanly under `host/src/platform/`; keep `#[cfg(unix)]` paths warning-free for Linux CI (`-D dead_code -D unused_imports`).
- **Compositor fallback:** Keep DWM / CPU SHM fallbacks working when GPU frame capture or DMA-BUF import fails.

## Verification
- `cargo clippy --locked --no-deps --all-targets -p peerparty_host -- -D warnings -D dead_code -D unused_imports`
- `cargo nextest run --locked -p peerparty_host`
