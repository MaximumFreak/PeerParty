# `steamos` Subsystem Guide

SteamOS / Linux Gaming Mode self-installation, binary `shortcuts.vdf` parsing and updates, user-local atomic binary/artwork installation, and Desktop/Gamescope session handoff (`peerparty_steamos`).

## Key Modules
- `crates/app/steamos/src/lib.rs`: SteamOS detection re-exports, Steam root/user discovery, atomic binary/AppImage/artwork install and version-stamp sync (`install_to`, `install_self`, `sync_installed_self_if_needed`).
- `crates/app/steamos/src/vdf.rs`: binary `userdata/*/config/shortcuts.vdf` parser, serializer, shortcut ID hashing (`crc32_ieee`), and non-destructive upsert.
- `crates/app/steamos/src/handoff/`: `.desktop` `Exec` escaping and Desktop/Gamescope session handoff helpers.
- `crates/app/steamos/src/tests.rs`: cross-platform unit tests for VDF round-tripping, semver downgrade guards, and temp-dir installs.

## Invariants
- **Strict safety & docs policy:** `#![deny(unsafe_code)]`, `#![deny(clippy::undocumented_unsafe_blocks)]`, `#![deny(clippy::missing_safety_doc)]`, and `#![deny(missing_docs)]` apply to the entire crate.
- **No root/sudo & no downgrades:** Install strictly under user-local XDG dirs (`~/.local/share/peerparty`, `~/.local/bin/peerparty`), back up `shortcuts.vdf` before modifying it, and never overwrite a newer stable semver with an older AppImage.
- **Generated artwork only:** Render PNG icons and Steam grid posters in code via `icon_art` and `steamos_art`; never commit PNGs.
- **Recursive parser bounds:** Enforce `MAX_VDF_DEPTH` on `parse_vdf_map`.

## Verification
- `PEERPARTY_HOOKS=none cargo clippy --locked --no-deps --all-targets -p peerparty_steamos -- -D warnings`
- `PEERPARTY_HOOKS=none cargo nextest run --locked -p peerparty_steamos`
