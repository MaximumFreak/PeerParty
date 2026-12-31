# Documentation Index

Guide to PeerParty's user guides, architecture notes, reference specs, and schemas.

## User Guides

- [usage.md](usage.md) — Overview of using PeerParty, settings, and per-layer guides.
  - [usage/](usage/) — Focused usage guides:
    - [cli.md](usage/cli.md) — Command-line flags and standalone commands.
    - [internet.md](usage/internet.md) — Room codes and internet play configuration.
    - [layers.md](usage/layers.md) — Per-SDK layer controls and overrides.
    - [libcurl.md](usage/libcurl.md) — libcurl pattern configuration.
    - [overlay.md](usage/overlay.md) — In-game overlay controls and hotkeys.
    - [splitscreen.md](usage/splitscreen.md) — Split-screen window, layouts, inputs, and saves.
    - [steam-deck.md](usage/steam-deck.md) — Linux / SteamOS and Steam Deck setup.
    - [window.md](usage/window.md) — Launcher window navigation and settings.
- [internet-dht.md](internet-dht.md) — How room-code internet play works over the BitTorrent DHT.
- [public-sessions.md](public-sessions.md) — Public sessions, privacy, and address redaction.
- [testing.md](testing.md) — Automated tests, log checks, and how to report a game.

## Design & Architecture

- [design.md](design.md) — High-level architecture, safety rails, and sources.
  - [design/](design/) — Deep-dive design documents:
    - [startup-and-hooking.md](design/startup-and-hooking.md) — Game launch, injection, and hooking.
    - [lan-core.md](design/lan-core.md) — Shared LAN core (`crates/core/core/`).
    - [front-ends/](design/front-ends/) — Per-SDK front-end documentation split by family:
      - [stores-and-platforms.md](design/front-ends/stores-and-platforms.md) — Steamworks, EOS, GOG Galaxy, Discord, Xbox Live.
      - [cloud-multiplayer.md](design/front-ends/cloud-multiplayer.md) — PlayFab, Photon, Unity Gaming Services (Vivox), RallyHere.
      - [publisher-and-legacy.md](design/front-ends/publisher-and-legacy.md) — Demonware, EA Blaze / DirtySDK, Ubisoft Connect / Quazal / Storm, GameSpy, Gearbox SHiFT, WB Games Hydra, Bethesda.net, Games for Windows Live (GFWL).
      - [baas-services.md](design/front-ends/baas-services.md) — Nakama, AccelByte, PROS, coherence, LootLocker, Beamable, Normcore, Colyseus, Pragma Engine, brainCloud.
    - [networking-and-trust.md](design/networking-and-trust.md) — Networking, HTTPS trust, and official servers.
    - [overlay-and-splitscreen.md](design/overlay-and-splitscreen.md) — In-game overlay and split-screen compositor.
    - [app-updates-and-firewall.md](design/app-updates-and-firewall.md) — Launcher UI, in-app HTTPS updates, and Windows Firewall.
- [architecture-map.md](architecture-map.md) — Generated workspace crate dependency map.
- [adr/](adr/) — Architecture decision records ([adr/README.md](adr/README.md)).

## Reference & Schemas

- [env-vars.md](env-vars.md) — Environment variable reference (kept in sync with `crates/core/protocol/src/env.rs`).
- [glossary.md](glossary.md) — Project terminology and definitions.
- [ipc-and-logging.md](ipc-and-logging.md) — IPC transport and log file layout.
- [lan-wire-format.md](lan-wire-format.md) — LAN mesh, beacon, relay, and internet tunnel wire-format specification.
- [schemas/](schemas/) — JSON schemas:
  - [check-notices-json.schema.json](schemas/check-notices-json.schema.json) — Structured JSON output from `python3 tools/check_notices.py --json`.
  - [check-vendor-retour-json.schema.json](schemas/check-vendor-retour-json.schema.json) — Structured JSON output from `python3 tools/check_vendor_retour.py --json`.
  - [hygiene-json.schema.json](schemas/hygiene-json.schema.json) — Structured JSON output from `python3 tools/hygiene_check.py --json`.
  - [ipc.schema.json](schemas/ipc.schema.json) — Newline-delimited JSON messages between host/launcher and hook.
  - [libcurl-pattern.schema.json](schemas/libcurl-pattern.schema.json) — Pattern hooks file format.
  - [new-sdk-json.schema.json](schemas/new-sdk-json.schema.json) — Structured JSON output from `python3 tools/new_sdk.py --json`.
  - [rallyhere-config.schema.json](schemas/rallyhere-config.schema.json) — RallyHere `config.json` and optional title-data files.
  - [verify-json.schema.json](schemas/verify-json.schema.json) — Structured JSON output from `python3 tools/verify.py --json`.
- [examples/](examples/) — Example configuration files for patterns and RallyHere.
