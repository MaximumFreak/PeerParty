# `app` Subsystem Guide

Top-level `peerparty` / `peerparty.exe` binary composition root: CLI dispatch, game launch/injection, updater, log uploader, desktop shell window, and embedded hook builds.

## Key Modules
- `crates/app/app/build.rs` & `crates/app/app/build_support/`: builds and embeds x64/x86 hook DLLs (`hooks.rs`), workspace rerun tracking (`workspace.rs`), icon generation (`icon.rs`), version/SHA metadata (`version.rs`), and MSVC delay-load flags (`MSVC_DELAY_LOAD_DLLS`).
- `crates/app/app/src/main.rs` & `cli.rs`: entry point, CLI flags, `only_system_dlls` hardening on Windows.
- `crates/app/app/src/launch/`: game startup and child environment wiring (`mod.rs`, `child_env.rs`, `tests.rs`).
- `crates/app/app/src/backend/`: OS-specific process spawning and injection (`windows/` with `launch.rs` + `launch/{env_spec,inject,session,solo,spawn}.rs`, `packaged.rs`, `tree.rs`, `wow64.rs`, `wrapper.rs`, `invite.rs`; `linux/` with `handoff.rs` + `launch/`).
- `crates/app/app/src/platform/`: OS windowing/system bridge (`windows.rs`, `linux.rs`).
- `crates/app/app/src/ui/`: host window wiring (`backend_impl.rs` & `backend_impl/`, `covers.rs`, `shell_chrome.rs`, `shell_win/`).
- `crates/app/app/src/update.rs` & `update/install.rs`: HTTPS update verification and atomic self-replace.
- `crates/app/app/src/hooks.rs`, `log_upload.rs`: embedded hook extraction, redacted Gist log upload (icon art lives in `crates/core/protocol/src/icon_art.rs` and generation in `crates/app/app/build_support/icon.rs`).

## Invariants
- **No app-folder DLL hijacking:** `peerparty.exe` must load system DLLs only (`only_system_dlls` in `main.rs`, `/DEPENDENTLOADFLAG:0x800` and `MSVC_DELAY_LOAD_DLLS` in `build.rs`). Re-run `tools/dll-search-check.ps1` after changing dependencies.
- **Crate boundary discipline:** Keep reusable UI, telemetry, compositor, scanning, and OS helpers in Tier 2a/3 crates (`rt`, `input`, `gfx`, `sys`, `ui_kit`, `display`, `layout`, `scan`, `perf`, `overlay`, `steamos`, `shell_ui`, `host`); keep `app` a thin binary root.
- **Hook rerun wiring:** Keep `build_support/workspace.rs` aligned with `tools/workspace_graph.py` when adding or moving workspace crates.
- **Skip nested hook builds for unit tests:** Use `PEERPARTY_HOOKS=none` (or `tests\unit.ps1`) when running unit tests.

## Verification
- `PEERPARTY_HOOKS=none cargo clippy --locked --no-deps --all-targets -p peerparty -- -D warnings -D dead_code -D unused_imports`
- `PEERPARTY_HOOKS=none cargo nextest run --profile ci --locked -p peerparty`
- Windows binary check (with hooks): `cargo rustc --profile testexe --locked -p peerparty --bin peerparty -- -D dead_code -D unused_imports`
