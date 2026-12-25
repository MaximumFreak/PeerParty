# Changelog

All notable changes to PeerParty are documented in this file.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project uses [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- `CONTRIBUTING.md` contributor guide referencing `AGENTS.md`,
  `docs/architecture-map.md`, `docs/testing.md`, and `tools/verify.py`.
- `CHANGELOG.md` tracking notable repository changes.
- `vendor/retour/PATCHES.md` documenting local patches carried on top of upstream
  `retour` 0.3.1.
- Linux / SteamOS build commands in `README.md` alongside Windows build instructions.
- Per-game option (Windows, off by default) that shows a game played alone in
  PeerParty's own borderless window, for games that insist on exclusive fullscreen.

### Changed

- Updated `.github/ISSUE_TEMPLATE/game_report.yml` version placeholder from `0.5.2`
  to `2.0.0-beta.1`.
- Ignored local agent override files (`AGENTS.override.md`, `CLAUDE.local.md`) in
  `.gitignore`.

### Fixed

- Split screen: a Direct3D 12 game that only makes composition swap chains no longer stays
  on "starting"; its pane shows it.

## [2.0.0-beta.1] - 2026-12-15

### Added

- Modular 53-crate Cargo workspace architecture (see `Cargo.toml` and
  `docs/architecture-map.md`), with extracted `hook_*`, `rt`, `input`, `gfx`, `sys`,
  `ui_kit`, `display`, `layout`, `scan`, `perf`, `overlay`, `steamos`, `shell_ui`,
  `host`, `vk_proto`, and `vk_layer` crates.
- Linux / SteamOS support via Proton and Gamescope, including the native Vulkan
  implicit capture layer (`libpeerparty_vk_layer.so`) for zero-copy DMA-BUF
  split-screen compositing, `evdev` input routing, and Gaming Mode shortcut
  integration.
- Split-screen Layout Studio, Input Stage with per-player virtual cursors and device
  assignment, multi-monitor layouts, and per-display PipeWire audio routing on Linux.
- Built-in redacted log uploader (`peerparty --upload-logs`) to share recent session
  logs as a secret GitHub Gist.
- Expanded LAN multiplayer and voice stand-in layers documented in `README.md` and
  `LEGAL.md`, including Steamworks, Epic Online Services, PlayFab, GOG Galaxy,
  Discord Game SDK & Social SDK, Photon, Unity Gaming Services / Vivox, Demonware,
  EA Blaze / DirtySDK, Ubisoft Connect / Quazal / Storm, GameSpy, RallyHere,
  Xbox Live / GDK, Nakama, AccelByte, PROS, coherence, LootLocker, Beamable,
  Normcore, Colyseus, Pragma Engine, WB Games Hydra, brainCloud, Gearbox SHiFT,
  Games for Windows Live, ODIN Voice, and Agora RTC.
- Local CI-parity verifier (`python tools/verify.py`), supply-chain checks
  (`cargo-deny`, `cargo-machete`), and typed `thiserror` error enums across workspace
  crates.

### Fixed

- Vendored `retour` 0.3.1 fixes (see `vendor/retour/PATCHES.md`) for RIP-relative
  displacement relocation, non-poisoning mutex locks, unconditional drop-time disable
  in release builds, and stack-only Windows `VirtualProtect` page guards.
