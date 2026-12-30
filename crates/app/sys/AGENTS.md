# `sys` Subsystem Guide

OS/system services, split-screen audio routing, Windows Firewall policy checks, diagnostics, QR encoding, PE icon extraction, SteamOS artwork, native HTTP clients, Proton/Vulkan layer helpers, and release verification (`peerparty_sys`).

## Key Modules
- `crates/app/sys/src/anticheat.rs`, `diagnostics.rs`, `firewall.rs`, `gameroot.rs`, `release.rs`: anti-cheat checks, post-run log diagnostics, firewall policy checks, game root discovery, and release verification.
- `crates/app/sys/src/audio.rs`, `linux_audio_map.rs`: split-screen audio routing and Linux PipeWire sink mapping.
- `crates/app/sys/src/desktop_os.rs`, `pe_icon.rs`, `qr.rs`, `steamos_art.rs`: OS helpers, PE icon extraction, QR code rendering, and procedural SteamOS grid artwork.
- `crates/app/sys/src/linux_console.rs`, `linux_control.rs`, `linux_fs.rs`, `linux_http.rs`, `linux_proton.rs`, `linux_vk_layer.rs`: Unix/Linux platform services and Proton/Vulkan layer discovery.
- `crates/app/sys/src/win_console.rs`, `win_cpu.rs`, `win_http.rs`, `win_reg.rs`, `win_shell.rs`: Windows platform services (`#[cfg(windows)]`).

## Invariants
- **Strict docs, unsafe & bounds checking policy:** `#![deny(clippy::undocumented_unsafe_blocks)]` (required by the workspace unsafe-policy check) and `#![cfg_attr(not(test), deny(clippy::indexing_slicing))]` are enforced in `src/lib.rs`; `clippy::missing_safety_doc` and `missing_docs` are inherited from `[workspace.lints]` in root `Cargo.toml`.
- **Platform gating:** Keep Windows modules behind `#[cfg(windows)]` and Linux/Unix modules behind `#[cfg(unix)]` so the crate builds cleanly on both targets.
- **Address & PII safety:** Route any user paths or peer addresses in diagnostics/logs through `peerparty_base::redact`.
- **HTTPS only:** `HttpError` and native HTTP clients (`win_http`, `linux_http`) accept only `https://` URLs with bounded body/download sizes.

## Verification
- `PEERPARTY_HOOKS=none cargo clippy --locked --no-deps --all-targets -p peerparty_sys -- -D warnings -D dead_code -D unused_imports`
- `PEERPARTY_HOOKS=none cargo nextest run --locked -p peerparty_sys`
