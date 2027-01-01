# Changelog

All notable changes to PeerParty are documented in this file.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project uses [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [2.0.0-beta.2] - 2026-12-30

### Added

- **Companion Screen (Virtual Display 2 Streaming)**: Stream a split-screen pane to a
  second device in a browser over TLS 1.3 with low-latency encoding (Media Foundation on
  Windows, DMA-BUF on Linux), virtual cursor and direct KB/M forwarding, remote gamepad
  input with rumble, and automatic Layout Studio sync on attach/detach.
- **Optional Companion Dedicated Server Slot**: Per-game option to run a local dedicated
  server alongside player copies with isolated virtual LAN networking and clean teardown.
- **Expanded SDK & Voice Stand-Ins**: Added local LAN stand-in support for Discord
  (Game SDK & Social SDK), Ubisoft Connect (Quazal / Storm & Agora matchmaking), EA Blaze /
  DirtySDK, AccelByte, Nakama, GameSpy, PROS, coherence 2.0, LootLocker, Beamable,
  Normcore, Colyseus, Pragma Engine, brainCloud, WB Games Hydra, ODIN Voice (v1 & v2), and
  Agora RTC.
- **Major Existing SDK Upgrades**: Added Photon Quantum 1.2.x/3.x deterministic server
  support, Fusion host migration and ENet encryption, EOS 1.16-1.19 & UE5 OSSv2 APIs,
  Xbox Live / GDK MPSD sessions & RTA WebSocket, PlayFab Unified SDK v2, and Steamworks /
  GNS connection lanes and flat C API wrappers.
- **Solo Borderless Compositor Window (Windows)**: Per-game option (off by default) to
  show a single-player copy in PeerParty's own borderless window for games that insist on
  exclusive fullscreen.
- **Linux Launcher Discovery**: Added Flatpak and XDG Lutris discovery and config parsing,
  Heroic Games Launcher prefix/runner fixes, and `SteamLinuxRuntime_4` fallback.
- **Overlay & Direct Connect**: Added one-click `CopyPeerIp` (`IP:port`) in the overlay,
  cross-executable private room pairing (including across relay hops), and localized
  overlay menus.

### Changed

- Replaced polling loops across voice and SDK hooks with event-driven wakeups for lower
  CPU usage, accelerated software compositor blitting, and sped up Steam library scanning.
- Updated `.github/ISSUE_TEMPLATE/game_report.yml` version placeholder to `2.0.0-beta.2`.

### Fixed

- **Split-Screen & Graphics**: Direct3D 12 games that only create composition swap chains
  now render instead of staying stuck on "starting"; added OBS Game Capture coexistence,
  Vulkan `VK_EXT_swapchain_maintenance1` support, vkd3d-proton virtual swapchain parity,
  and device-lost recovery across D3D9, D3D11, D3D12, OpenGL, and Vulkan.
- **Linux & SteamOS**: Hardened PipeWire hotplug and per-display audio routing, Gamescope
  and Wayland focus/hotplug handling, DMA-BUF frame pacing, and Wine/Proton pointer,
  window, and slot-aware hook log handling.
- **Controls, Saves & Reliability**: Fixed mixed XInput/non-XInput Steam Input ownership,
  Steam Deck rumble/disconnect cleanup, split-screen desktop rect and `QueryDisplayConfig`
  spoofing, read-only multi-instance file sharing, atomic save copy-up, 32-bit (WOW64)
  injection reliability, game scanner launcher-helper filtering, and in-app updater
  staging/rollback safety.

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
