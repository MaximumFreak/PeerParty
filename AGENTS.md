# Working on PeerParty

Notes for anyone changing PeerParty, people and coding agents alike. README.md says what
it does and docs/usage.md how to use it; this file is about how changes get in.

## Layout

The workspace has 52 crates grouped under `crates/{core,app,hooks}/` (see `Cargo.toml` and
the generated 4-tier matrix in `docs/architecture-map.md`). Scoped subsystem guides live in:
`crates/core/core/AGENTS.md`, `crates/core/protocol/AGENTS.md`,
`crates/core/vk_layer/AGENTS.md`, `crates/hooks/hook/AGENTS.md`,
`crates/hooks/hook_rt/AGENTS.md`, `crates/hooks/hook_video/AGENTS.md`,
`crates/hooks/hook_steam/AGENTS.md`, `crates/hooks/hook_eos/AGENTS.md`,
`crates/hooks/hook_photon/AGENTS.md`, `crates/hooks/hook_input/AGENTS.md`,
`crates/hooks/hook_saves/AGENTS.md`, `crates/app/app/AGENTS.md`,
`crates/app/rt/AGENTS.md`, `crates/app/input/AGENTS.md`, `crates/app/scan/AGENTS.md`,
`crates/app/gfx/AGENTS.md`, `crates/app/host/AGENTS.md`, and
`crates/app/shell_ui/AGENTS.md`:

- `base`: low-level primitives shared across hooks, app, and LAN core (`sync` including
  non-poisoning locks and `traced::Mutex`, `seqlock`, `com` RAII `ComPtr<T>`/`ComRef<'a, T>`,
  `hash`, `hex`, `own`, `redact`, CSPRNG/HMAC helpers).
- `core`: the LAN engine, with no game or SDK code. `mesh/` finds peers (UDP beacons,
  the same-PC peer board) and keeps one TCP connection per peer, with UDP for unreliable
  data; `lan/` is the engine games talk to (lobbies, presence, invites, channels);
  `wire.rs` the messages between copies; `fwd/` the typed-IP forwarder; `inet/` internet
  play (room codes, STUN, the BitTorrent DHT, hole punching, the encrypted tunnel, public
  sessions, port mapping).
- `protocol`: the IPC messages, centralized `PEERPARTY_*` environment constants (`env.rs`),
  shared-memory input and frame rings, and SDK catalog shared between `app` and `hook`.
- `vk_proto`: dependency-free Vulkan and Linux DMA-BUF wire types, frame pacing (`pace`),
  lock-free dispatch tables (`vk_dispatch`), virtual swapchain lifecycle/helpers, and VRAM
  budgeting shared by `vk_layer`, `hook_video`, and `gfx`.
- `vk_layer`: native Linux Vulkan implicit capture layer (`libpeerparty_vk_layer.so`) for
  zero-copy DMA-BUF (`SCM_RIGHTS`) split-screen frame handoff to the host compositor.
- `hook_rt`: shared hook runtime infrastructure (`config`, `host` capability bridge, `log`,
  `sys` including `DetourSlot`, `LastErrorGuard`, `ffi_fn!`, and `LockLevel` checking,
  `util`) used by `hook` and all extracted `hook_*` crates.
- `hook_input`: input interception and per-copy routing layer (XInput, DirectInput, HID, Raw Input, keyboard/mouse, cursor containment, audio filtering) extracted from `hook`.
- `hook_photon`: Photon Realtime, PUN, Chat, Voice, Bolt, and Fusion LAN server layer (ENet, GpBinary v1.6/v1.8, WebSocket/WSS, SQL lobbies) extracted from `hook`.
- `hook_rallyhere`: RallyHere HTTP, session, matchmaking, and config-harvest layer extracted from `hook`.
- `hook_saves`: save-file isolation, VFS, registry, and screen-preference redirection layer extracted from `hook`.
- `hook_shift`: Gearbox SHiFT / Spark HTTP, discovery, session, and XMPP stand-in layer extracted from `hook`.
- `hook_video`: graphics interception layer (`DXGI`, `D3D9`/`11`/`12`, `OpenGL`, `Vulkan`, overlay blitting, split-screen frame capture, fullscreen containment) extracted from `hook`.
- `hook_voice`: shared voice chat engine (WASAPI capture/playback, AEC, Opus codec, device watcher) and Vivox interception layer extracted from `hook`.
- `hook_window`: per-instance window containment, virtual viewport/display spoofing, focus spoofing, message hooks (`msghook`), and mouse-in-pointer translation (`pointer`) extracted from `hook`.
- `hook_eos`: Epic Online Services (EOS) SDK interception layer (auth/connect, lobbies, sessions, P2P, presence, custom invites, storage, UI, RTC voice bridge) extracted from `hook`.
- `hook_playfab`: PlayFab web API, Multiplayer (Lobby & Matchmaking), and Party (networks, voice chat, Xbox Live chat permissions) interception layer extracted from `hook`.
- `hook_steam`: Steamworks SDK interception, LAN stand-in, lobbies/matchmaking, P2P/GNS networking, game servers, remote storage, and Web API layer extracted from `hook`.
- `hook_galaxy`: GOG Galaxy SDK interception, matchmaking, friends, P2P networking, and storage layer extracted from `hook`.
- `hook_ugs`: Unity Gaming Services (UGS) auth, lobby, relay, Wire, and cloud-save layer extracted from `hook`.
- `hook_gfwl`: In-memory Games for Windows Live (`xlive.dll`) stand-in and ordinal dispatch layer extracted from `hook`.
- `hook_demonware`: Demonware auth, lobby, matchmaking, STUN, storage, and SChannel layer extracted from `hook`.
- `hook_discord`: Discord Game SDK (v2/v3) and Social SDK interception layer extracted from `hook`.
- `hook_xboxlive`: Xbox Live friends, profile, presence, privacy, GDK UI, and WinHTTP trace layer extracted from `hook`.
- `hook_accelbyte`: AccelByte Gaming Services REST, session, party, matchmaking, CloudSave, and Lobby WebSocket stand-in layer extracted from `hook`.
- `hook_beamable`: Beamable Cloud REST, lobby, matchmaking, party, social, CloudSave, and notification WebSocket stand-in layer extracted from `hook`.
- `hook_braincloud`: brainCloud `/dispatcherv2` JSON batch, lobby, social, storage, and RTT WebSocket stand-in layer extracted from `hook`.
- `hook_coherence`: coherence 2.0 Cloud REST, room/world/lobby, storage, local Replication Server, and WebSocket stand-in layer extracted from `hook`.
- `hook_colyseus`: Colyseus HTTP matchmaking and WebSocket room relay stand-in layer extracted from `hook`.
- `hook_lootlocker`: LootLocker Game API session, player, social, storage, and leaderboard stand-in layer extracted from `hook`.
- `hook_nakama`: Nakama REST (`/v2/...`) and Realtime WebSocket (`/ws`) match, party, matchmaker, and storage stand-in layer extracted from `hook`.
- `hook_blaze`: EA Blaze and DirtySDK Redirector, Fire2/TDF RPC, QoS, and Demangler stand-in layer extracted from `hook`.
- `hook_gamespy`: GameSpy QR2/QR1, Master Server V2/V1, GPCM, GPSP, GameStats, NatNeg, and Sake HTTP stand-in layer extracted from `hook`.
- `hook_hydra`: WB Games Hydra REST, `application/x-ag-binary` codec, Realtime WebSocket, and rollback match stand-in layer extracted from `hook`.
- `hook_normcore`: Normcore Matcher HTTP/WebSocket, LAN room coordination, and native `RealtimeClient` hook layer extracted from `hook`.
- `hook_pragma`: Pragma Engine HTTP/WebSocket JSON-RPC, gateway ports, party/game instance, and storage stand-in layer extracted from `hook`.
- `hook_pros`: PROS / Hydra gRPC, EDS port, Push WebSocket, party/session, and storage stand-in layer extracted from `hook`.
- `hook_ubisoft`: Ubisoft Connect Services REST, Quazal (PRUDP/RMC), and Storm NAT/Echo/WebSocket stand-in layer extracted from `hook`.
- `hook`: the DLL injected into the game. Pure composition root wiring all extracted
  `hook_*` SDK and subsystem crates together via `host.rs` (implementing
  `hook_rt::host::Host`), `watch/` (detecting SDK module loads), and thin per-layer
  adapters alongside `curl/` (the game's own libcurl hooks, exported or pattern-matched
  via `hook_rt::config::hooks`), `https/` (local HTTPS server), `net/` (shared LAN, DNS,
  and the typed-IP forwarder), `ipc.rs`, `hub/`, `invite/`, `overlay.rs`, `child/`,
  `instance.rs`, `cpu.rs`, `screen_prefs.rs`, `vr.rs`, and `sys/` (import-swap and exit
  logging).
- `rt`: shared app runtime (`os`, `portable`, `i18n`, `launch_types`, `logging`, `store`, `display`, `linux_display`, `mmap`, `pin`, `shell_state`, `steamos`, `icon_art`) modularized from `app` so app subsystems can compile as separate workspace crates.
- `input`: controller, HID, WGI, Linux evdev, Steam Deck hidraw, Raw Input, and per-copy virtual input hub (`pad`, `input_hub`, `input`, `wgi_pads`, `linux_pads`, `steamdeck_hid`, `wake`) modularized from `app`.
- `gfx`: D3D11/Vulkan split-screen compositing, DMA-BUF and shared-memory frame rings, HDR tone mapping, pane geometry, and GPU/software egui rendering (`gpu`, `gpu_egui`, `vkblit`, `vkblit_shaders`, `dmabuf`, `tonemap`, `ring`, `frame`, `raster`, `geometry`) modularized from `app`.
- `sys`: OS/system services, split-screen audio routing, Windows Firewall policy checks, diagnostics, QR encoding, PE icon extraction, SteamOS artwork, native HTTP clients, Proton/Vulkan layer helpers, and release verification modularized from `app`.
- `ui_kit`: shared egui theme tokens and system font loading, vector icons, reusable widgets, animation helpers, shared dialogs/headers, gamepad navigation and debounce gating, and lightweight pattern matching modularized from `app`.
- `display`: X11/Gamescope compositor and focus management, native Wayland surface and curtain windows, Linux Vulkan presentation, Win32 layered overlay window, desktop geometry, and Unix overlay input/window shims modularized from `app`.
- `layout`: split-screen Layout Studio editor, pane geometry, pad navigation, and live drawing modularized from `app`.
- `scan`: game library discovery, shortcut/LNK parsing, main executable detection, Steam AppID lookup, compatibility inspection, and per-slot save isolation modularized from `app`.
- `perf`: live performance telemetry (CPU/GPU/VRAM/RAM/FPS/frametime), bottleneck diagnostics, live CPU affinity/priority controls, and in-game HUD rendering modularized from `app`.
- `overlay`: in-game overlay state machine, navigation rows, and egui rendering modularized from `app`.
- `steamos`: SteamOS Gaming Mode shortcut registration, AppImage installation, and Desktop/Gamescope session handoff modularized from `app`.
- `shell_ui`: unified in-game zoom-out top-tab shell UI (Players, Inputs, Layout, Performance, embedded Library/Settings) modularized from `app`.
- `host`: session host, split-screen compositor (`compositor/`), overlay renderer, unified shell bridge (`app_bridge.rs`, `shell_bridge.rs`), IPC pipe, and OS platform boundary (`platform/win.rs`, `platform/unix.rs`) modularized from `app`.
- `app`: `peerparty.exe`. `main.rs` and `launch/` start a game (or a split-screen
  session) with the hook; `ui/` is the PeerParty window and Win32 persistent shell
  (`ui/shell_win/`); `backend/` handles OS-specific process spawning and injection.
  `build.rs` builds the hook for x64 and x86 and embeds both.
- `tools`: workspace dependency graph and CI planner (`workspace_graph.py`, tested by
  `test_workspace_graph.py`), generators for the vtable and EOS tables (`*_vtables.py`,
  `eos_table.py`), the Vulkan shader compiler (`tools/vk_shaders.py`: GLSL in
  `crates/hooks/hook_video/src/video/glsl` and `crates/app/gfx/src/glsl` to SPIR-V in
  `crates/hooks/hook_video/src/video/vkshaders.rs` and `crates/app/gfx/src/vkblit_shaders.rs`, with `naga`;
  run it after changing a shader), and `dll-search-check.ps1`. The table generators read an
  SDK's headers from a folder you point them at; never commit those.
- `docs`: how it works (`design.md`), architecture matrix (`architecture-map.md`), IPC and logging reference (`ipc-and-logging.md`), how to use it (`usage.md`), internet play
  (`internet-dht.md`, `public-sessions.md`), testing (`testing.md`).

## Build and check

- Fast local CI-parity check: `python tools/verify.py` checks only affected crates (hygiene,
  `tools` unit tests, `rustfmt`, `clippy`, non-test `peerparty` binary check, and tests);
  pass `--all` for the full workspace, `--dry-run` to preview the plan, `--linux` (or
  `--platform {auto,win32,linux}`) to target the Linux CI-parity plan (dispatches via WSL
  on Windows when not `--dry-run`), `--fix` to format, regenerate
  `docs/architecture-map.md`, and tighten baselines first, or `--json` for structured step
  results.
- Windows with the MSVC Rust toolchain and `rustup target add i686-pc-windows-msvc`.
  `tests\unit.ps1` (or `PEERPARTY_HOOKS=none` with `cargo test --workspace --locked`) must
  pass with no new compiler warnings. Setting `PEERPARTY_HOOKS=none` avoids `crates/app/app/build.rs`
  rebuilding the x64 and x86 hook DLLs during unit tests (app tests never inject).
  `tests\run_all.ps1` also runs the two-copy SDK tests; those need SDK DLLs copied from
  games you have installed, named by `PPTEST_*` variables (docs/testing.md), and skip themselves
  without them. Never commit a game's or SDK's files, or paths to them.
- Building `peerparty.exe` for local use: copy the built binary from Cargo's target
  directory (find it with `cargo metadata --format-version 1 --no-deps`, as a parent
  `.cargo/config.toml` may redirect `target-dir` outside the repo) to `peerparty.exe`
  in the repo root (gitignored).
- The repo is formatted with `cargo fmt --all` (default `rustfmt` with `edition = "2024"`,
  enforced in CI).
- Socket tests bind 127.0.0.1 (`PEERPARTY_LOOPBACK=1`, set by .cargo/config.toml) and use
  a local test DHT. A test that needs the internet is `#[ignore]`d.

## Architecture & Hook Invariants

- **Detours & Win32 error preservation.** Arm all detours through `DetourSlot`
  (`hook_rt::sys::detour`) so patching serializes under `hook_lock` and calling the
  original never panics; raw `OnceLock<GenericDetour>`, `RawDetour`, and `static_detour`
  outside `crates/hooks/hook_rt/src/` fail CI. Preserve the game thread's `GetLastError()` across
  internal hook work (logging, probes, COM/registry helpers) with `LastErrorGuard`
  (`hook_rt::sys::win`).
- **FFI panic boundaries & no brittle `.unwrap()`.** Wrap every production `extern` FFI
  entry point in `crates/hooks/hook*/src/` and `crates/core/vk_layer/src/` with `ffi_fn!` (`hook_rt::sys::ffi` /
  `vk_layer::ffi`)—Rust 2024's `nounwind` extern ABI aborts the game on an uncaught panic.
  Avoid `.unwrap()` on fallible map/option/collection lookups (`.get(...)`, `.get_mut()`,
  `.remove()`, `.take()`, `.pop()`, `.as_ref()`, `.as_mut()`, `.first()`, `.last()`, etc.)
  in production code; CI rejects them.
- **Lock ordering & traced mutexes.** Use `traced::Mutex` (`base::sync::traced`) in
  production `crates/hooks/hook*/src/` outside `crates/hooks/hook_rt/src/`; raw `std::sync::Mutex` and untraced
  `peerparty_{core,base}::sync::Mutex` are rejected by CI. Acquire hook locks in strictly
  ascending `LockLevel` order (`hook_rt::sys::lock_order::LockLevel`: `DetourRegistry = 1`,
  `HookArena = 2`, `SwappedTable = 3`, `Video = 4`, `Input = 5`, `Window = 6`,
  `SdkState = 7`, `Net = 8`) via `lock_ordered`. Never acquire a same-or-lower level while
  holding a lock, and never hold an internal lock across a reentrant hook callback, detour
  arming, or OS/COM callout (`assert_no_locks_held`).
- **COM RAII.** Manage COM interfaces with `ComPtr<T>` and borrowed `ComRef<'a, T>`
  (`base::com`) instead of manual `AddRef`/`Release` calls.
- **Centralized env constants.** Reference `peerparty_protocol::env::*` constants instead
  of raw `"PEERPARTY_..."` string literals in production code outside `crates/core/protocol/src/env.rs`
  (enforced in CI).
- **Test isolation.** Keep unit tests safe under parallel `cargo nextest` / `cargo test`.
  Use thread-local scoped host overrides (`hook_rt::host::with_test_host` /
  `without_test_host` returning `TestHostGuard`, plus `NoopHost`), local mocks, or serial
  guards instead of mutating shared global static state or counters across tests.
- **Workspace & build wiring.** Adding or moving workspace crates, shaders, or
  build-support files requires keeping `tools/workspace_graph.py` (tested by
  `tools/test_workspace_graph.py` and mirrored by `crates/app/app/build.rs`),
  `tools/vk_shaders.py`, `.github/workflows/ci.yml`, and `.github/workflows/release.yml`
  in sync.

## Rules

- **Store checks stay with the store.** PeerParty replaces multiplayer services
  (identity, sign-in, lobbies, presence, invites, P2P) and passes licence, DLC,
  entitlement and purchase queries to the SDK the game loaded, or answers them empty or
  offline. A change that makes such a
  query report something as owned, or unlocks content, won't be taken. LEGAL.md lists
  what sign-in answers locally; keep it complete.
- **No anti-cheat games.** PeerParty stops a game in which EasyAntiCheat or BattlEye
  loads, or that starts an EOS Anti-Cheat session with the EOS layer on; keep it that way.
- **No piracy.** Nothing helps anyone obtain, unlock or run a copy they have no licence
  for, and issues and PRs asking for that are closed.
- **Don't name or recommend SDK replacements.** PeerParty doesn't provide one, and
  code, comments and docs don't name, link or recommend other implementations of an
  SDK. Describe the SDK's API and its documented behaviour.
- **Don't copy code you can't license.** Code taken from another project must be under a
  licence that allows it (MIT, BSD, Apache-2.0 and the like), keep that licence beside
  it, and be credited as the licence asks. Write PeerParty's own code yourself. Links to
  other projects are limited to ones checked in advance, and the release check refuses
  any other.
- **New dependencies need a permissive licence** (MIT, Apache-2.0, BSD, ISC, Zlib and the
  like). Anything copyleft, or with no licence, isn't taken; the release check refuses it.
- **No game names.** Code, comments, tests and docs describe SDK behaviour, not which
  game showed it ("a game that ...", not the title). Test fixtures use made-up names.
  The README's pictures (`docs/images`) may show real games, taken from recordings of
  them running through PeerParty; the text and alt text around them still don't name
  the game, and players' names are made up.
- **Addresses stay hidden.** Internet peers' addresses never reach the game, the overlay,
  names or logs (`crates/core/base/src/redact.rs`; short tags unless `PEERPARTY_INET_DEBUG=1`).
  New code that logs or shows an address goes through `redact`.
- **Strangers are hostile.** Anything from a public-session player is untrusted until
  checked: bound its size, rate and count, and add it to the fuzz tests
  (`crates/core/core/src/fuzz_tests.rs`, `crates/core/core/tests/integration/public.rs`). A parser that calls itself needs a
  depth limit (a stack overflow ends the game), and a test on a small stack. What isn't
  open to everyone (a lobby that isn't public, a voice room) asks `Lan::knows` first.
- **PeerParty's own sockets register with `crates/core/base/src/own.rs`.** The typed-IP forwarder
  delivers to ports the game process has open, and ours are open in it too: a new
  listener or UDP socket of ours holds an `own::tcp` / `own::udp` for as long as it lives.
- **peerparty.exe takes no DLL from its own folder** (`only_system_dlls` in
  `crates/app/app/src/main.rs`, the delay-load list in `crates/app/app/build.rs`). After adding a
  dependency, `tools\dll-search-check.ps1` says whether that still holds.
- **Game files are never changed.** Hooks live in memory; PeerParty's settings and data
  go under `%LOCALAPPDATA%\peerparty`. Anything written elsewhere (save copies, firewall
  rules, the local certificate's key) must be listed under "What it changes on your PC"
  in LEGAL.md.
- A gap in an SDK layer fails fast with the SDK's own "no connection" result (PlayFab's
  web API: an empty success, which grants nothing; its store calls fail) and logs a `gap:` line, rather than
  hanging.

## Sources

Keep third-party licences next to ported code (`crates/hooks/hook_photon/src/photon/LICENSE-Luxon`). Never
contribute:

- code copied from closed-source SDKs or games, or from projects whose licence doesn't
  allow it;
- leaked or confidential material.

LEGAL.md says the same to users; keep the two in step. THIRD-PARTY-NOTICES.md, SECURITY.md
and LEGAL.md are part of what a release must carry.

## Where to edit (Quick Routing Table)

| Task | Touchpoints |
| --- | --- |
| Add/update an SDK mode or layer | `crates/core/protocol/src/catalog.rs`, `crates/core/protocol/src/env.rs`, `crates/core/protocol/src/detect.rs`, `crates/hooks/hook/src/watch/`, `crates/hooks/hook/src/hub/`, `crates/app/scan/src/compat.rs`, `docs/design.md` |
| Static SDK filename detection | `crates/core/protocol/src/detect.rs`, `docs/architecture-map.md` |
| Add a user preference | `crates/app/rt/src/store/` (`options.rs` / `mod.rs`, including `take_resettable`), `crates/app/shell_ui/src/desktop/settings.rs`, `crates/app/host/src/session_overlay/mod.rs` (hot-reload / `apply_sync`), `crates/app/rt/locales/*.txt` (all 15 locales) |
| Add an IPC message | `crates/core/protocol/src/ipc.rs`, `crates/hooks/hook/src/ipc.rs`, `crates/app/host/src/session_ipc.rs` |
| Edit a Vulkan GLSL shader | `crates/hooks/hook_video/src/video/glsl/` or `crates/app/gfx/src/glsl/`, then run `python tools/vk_shaders.py` |
| Add a Win32/SDK detour | Wrap FFI entry in `ffi_fn!`, arm via `DetourSlot`, preserve `LastErrorGuard`, use `traced::Mutex` in ascending `LockLevel` order |

## Pull requests

- One change per PR, without unrelated edits or reformatting.
- Comments explain why, not what. Match the naming and style of the surrounding code.
- Say what you tested: the automated tests, and for anything a test can't reach, the
  SDK and its version and the setup (two PCs, one PC with two copies, internet). Name
  the game in the PR if it helps review; it stays out of the code.
