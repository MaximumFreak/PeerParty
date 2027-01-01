# `scan` Subsystem Guide

Game library discovery, shortcut/LNK parsing, main executable detection, Steam AppID lookup, compatibility inspection, and per-slot save isolation.

## Key Modules
- `crates/app/scan/src/lib.rs`: enforces `#![forbid(unsafe_code)]`; exposes `scan_installed_games` and `steam_dir`.
- `crates/app/scan/src/scan.rs`, `win_scan.rs`, `linux_scan.rs`, `heroic.rs`, `lnk.rs`, `xml_config.rs`: store and shortcut discovery (registry helpers live in `crates/app/sys/src/win_reg.rs`).
- `crates/app/scan/src/compat.rs`: SDK/layer compatibility inspection (keep in sync with `crates/core/protocol/src/catalog.rs`).
- `crates/app/scan/src/mainexe/`: main game executable heuristic (`mod.rs`, `tests.rs`).
- `crates/app/scan/src/saves/`: per-slot save isolation helpers (`mod.rs`, `fs_ops.rs`, `ops.rs`, `reg.rs`).
- `crates/app/scan/src/steamid.rs`: Steam AppID lookup helpers.

## Invariants
- **Pure safe Rust:** `#![forbid(unsafe_code)]` and `#![cfg_attr(not(test), deny(clippy::indexing_slicing))]` are enforced crate-wide; do not introduce `unsafe` or unchecked indexing/slicing in non-test code.
- **No game names:** Fixtures and heuristics describe generic patterns/SDK files, never real game titles.
- **No game-file mutation:** Discovery is strictly read-only; save isolation writes only to PeerParty-managed slot paths.

## Verification
- `cargo clippy --locked --no-deps --all-targets -p peerparty_scan -- -D warnings -D dead_code -D unused_imports`
- `cargo nextest run --profile ci --locked -p peerparty_scan`
