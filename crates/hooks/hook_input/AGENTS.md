# `hook_input` Subsystem Guide

Virtual and blocked input layer inside the game process (XInput, DirectInput, Raw Input, Win32 KBM, Windows.Gaming.Input, GameInput, direct HID, cursor, and audio filtering).

## Key Modules
- `crates/hooks/hook_input/src/lib.rs`: enforces `#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]`; re-exports host facades from `peerparty_hook_rt::host`.
- `crates/hooks/hook_input/src/input/`: `xinput.rs`, `xinput_prime.rs`, `dinput/`, `gameinput/`, `wgi/`, `hid/`, `joy.rs`, `kbm.rs`, `raw.rs`, `cursor/`, `audio.rs`.
- `crates/hooks/hook_input/src/input/`: `device/`, `events.rs`, `seat.rs`, `shm.rs`, `shm_open.rs`, `shm_tests.rs` (reads host SHM input ring), `state.rs`.

## Invariants
- See root `AGENTS.md` § Architecture & Hook Invariants.
- **Lock ordering:** Stay at `LockLevel::Input` (`5`); never hold internal locks across game callbacks or Win32/COM callouts.
- **Cross-crate callbacks:** Use the typed capability facades under `peerparty_hook_rt::host` (`ipc`, `overlapped`, `overlay`, `watch`, `window`) instead of depending directly on `peerparty_hook`.
- **x64 & x86 parity:** Keep changes clean on both `x86_64-pc-windows-msvc` and `i686-pc-windows-msvc`.

## Verification
- `cargo clippy --locked --no-deps --all-targets -p peerparty_hook_input -- -D warnings -D dead_code -D unused_imports`
- `cargo clippy --locked --no-deps --all-targets -p peerparty_hook_input --target i686-pc-windows-msvc -- -D warnings -D dead_code -D unused_imports`
- `cargo nextest run --profile ci --locked -p peerparty_hook_input`
