# Testing PeerParty

## Automated

`tests\run_all.ps1` (Windows-only) runs everything that doesn't need a person at the keyboard.
On Linux, the equivalent automated sequence is:
`tests/unit.sh`,
`PEERPARTY_HOOKS=none cargo test --doc --locked $(python3 tools/workspace_graph.py linux-doc-crates --cargo-args)` (or `python3 tools/verify.py --linux`),
`PEERPARTY_HOOKS=none cargo build --release --locked -p peerparty && cargo build --release --locked -p peerparty_vk_layer`,
and `python3 tests/linux_runtime_probe.py --peerparty target/release/peerparty --vk-layer target/release/libpeerparty_vk_layer.so`:

- `cargo test --workspace`: unit and loopback tests (hook, core, app), through
  `cargo nextest run --profile ci` when cargo-nextest is installed (see below). Some use the PC's own
  devices and skip themselves without them: GameInput, the Vulkan overlay pipeline (GPU),
  Windows' Voice Capture DSP (microphone).
- A testexe build: the same optimizations as a release build, without link-time
  optimization, so the suite's exe builds faster. The shipping exe is still the release
  build. `-SkipBuild` reuses the last testexe build.
- Photon's own .NET client (`tests/photon`): rooms over UDP, TCP and WebSocket, an SQL
  lobby, rejoin after a dropped connection, and two Photon Chat clients.
- The two-copy SDK tests (`tests/sdk`): two Python processes under `peerparty`
  load a real SDK DLL with ctypes and talk to each other through PeerParty, as two copies
  of a game would. EOS RTC voice, EOS lobby voice and EOS custom invites; PlayFab Party
  chat and PlayFabCore sign-in; PlayFab's web API (lobbies, statistics, user data,
  friends; no DLL needed); Unity Gaming Services (no DLL needed); Vivox (a game's
  VivoxNative.dll driven as Unity's package does: login, a positional channel, each
  other's participants, positions, Windows' devices listed and one chosen, leaving); GOG Galaxy (stats,
  storage, cloud saves, telemetry, tokens, chat); Steam licence checks, which must reach
  Steam itself and read "can't verify" for a LAN player (needs the Steam client running,
  and shows the account as playing the app used); and a game from before the flat API
  (`steam_legacy`): `SteamMatchmaking()`'s object wrapped whatever the DLL names (its
  class's RTTI says the version), a lobby created through it, and LobbyCreated_t and
  LobbyEnter_t reaching the game through classic `SteamAPI_RunCallbacks` dispatch.
- RallyHere (`crates/hooks/hook_rallyhere/src/rallyhere/`, no DLL, no game): its unit tests
  (`cargo test -p peerparty_hook_rallyhere rallyhere`), the hostile-answer test of its harvest in
  `crates/hooks/hook/src/untrusted_tests.rs`, and `two_copies_sign_in_create_join_and_notify` in
  `crates/hooks/hook_rallyhere/src/rallyhere/session/mod.rs`: two `Lan`s on loopback in one process, each signing in,
  creating a session from a test template, posting an instance, joining, and each copy's
  long-poll answering the other's changes. `tests\run_all.ps1` runs these with the rest of
  the workspace.
- Split screen (`tests/sdk/split_screen_test.py`, no DLL): one hidden two-player
  session (`peerparty --split-screen --instances 2`, `PEERPARTY_SESSION_HIDDEN=1`).
  Each copy is a starter that hands over to its game. The test checks both games
  start and outlive their starters, that their saves are apart (both open the same
  save in `AppData\LocalLow` without sharing at the same moment, copy it with
  `CopyFile2` and write the same `HKCU\Software` key; player 2 writes in the game's
  folder too: player 1's are the real ones, player 2's in its own folder and key, the
  game's folder unchanged), then that Close all ends them and the session, and that
  `--player 2` alone reads player 2's save while a second `--player 2` is turned away.
- Typed-IP games on async sockets (`tests/sdk/ipfwd_test.py`, no DLL): two copies in a
  fresh room over loopback, with LAN discovery off so each sees the other only at its
  stand-in address. Each answer's overlapped receive is collected seven ways (completion
  routine, `GetQueuedCompletionStatus(Ex)`, `WSAGetOverlappedResult`,
  `GetOverlappedResult`, a thread-pool IO object, `BindIoCompletionCallback`) and must
  come from the other's stand-in.
- Internet play (`crates/core/core/tests/integration/internet.rs`, `crates/core/core/tests/integration/public.rs`, no internet needed):
  room-code peers through a tunnel; three public-session players finding each other and
  each other's lobbies through a local test DHT, with no address in names, lobbies,
  status or logs; a blocked player dropped and kept out; forged, altered and replayed
  adverts refused; thousands of junk packets survived. Tests marked "needs the
  internet" use the real DHT (`cargo test -p peerparty_core -- --ignored` with
  `PEERPARTY_LOOPBACK=0`).
- Linux runtime & Vulkan layer probe (`tests/linux_runtime_probe.py`): headless Linux
  verification under `xvfb-run` with a Vulkan ICD (such as Lavapipe), checking the built
  `peerparty` binary and `libpeerparty_vk_layer.so` implicit capture layer. Run with
  `python3 tests/linux_runtime_probe.py --peerparty target/release/peerparty --vk-layer target/release/libpeerparty_vk_layer.so`.

### Faster builds and test runs (optional)

- **CI-parity verifier (`tools/verify.py` / `just verify-agent`)**: for fast affected-crate
  verification (hygiene, Python tool tests, `rustfmt`, `clippy`, doctests, and unit tests),
  run `python3 tools/verify.py` or `just verify-agent` (`--changed --json --strict`). See
  [CONTRIBUTING.md](../CONTRIBUTING.md#development--verification) for all flags.
- **Skip embedded hook builds during unit tests**: `crates/app/app/build.rs` spawns a nested
  build of both x64 and x86 `peerparty_hook` DLLs whenever `crates/core/core/`, `crates/core/protocol/`, or
  `crates/hooks/hook/` changes. App unit tests never inject, so run `just unit`,
  `tests\unit.ps1` (Windows), or `tests/unit.sh` (Linux/Unix) (which set
  `PEERPARTY_HOOKS=none` and use `cargo-nextest` if installed, forwarding any extra
  arguments like `tests\unit.ps1 -p peerparty_hook log::` or `tests/unit.sh -p peerparty_core -- --nocapture`)
  or set `PEERPARTY_HOOKS=none` before `cargo test --workspace --locked`. `tests\run_all.ps1 -Only cargo` also sets
  `PEERPARTY_HOOKS=none` and includes the 32-bit `core`/`hook` test pass.
- **cargo-nextest** (`cargo install cargo-nextest`, or the binary from
  https://get.nexte.st): `cargo nextest run --profile ci --workspace` runs every test in a process of
  its own, as many at once as there are cores, and stops one that hangs after five
  minutes in the default profile (60 s x 5) or two minutes in the CI profile (30 s x 4)
  (`.config/nextest.toml`). CI and `tools/verify.py` cap `peerparty_core` concurrency with
  `--test-threads 6` to avoid loopback/socket contention. `run_all.ps1` uses it when it's installed. Because
  `nextest` does not run doctests, CI (`.github/workflows/ci.yml`) and `tests/run_all.ps1`
  run `cargo test --doc --locked` separately for library crates.
- **sccache** (`winget install Mozilla.sccache`, then `RUSTC_WRAPPER=sccache`): compiled
  dependencies are kept across `cargo clean` and between target folders. A cold
  `cargo test --workspace --no-run` took 51 s without it and 32 s with its cache filled.
  Our own crates build incrementally, which sccache passes through, so an edit-and-test
  cycle is no faster.
- **rust-lld** comes with the toolchain, but linking isn't where the time goes here: on
  the PC these were measured on, a hook edit's testexe rebuild took 7.8 s with
  `link.exe` and 8.1 s with `rust-lld`, and a relink 1.6 s and 1.5 s. To try it:
  `$env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER = 'rust-lld'` (and the `I686` one;
  the environment reaches the hook's nested build, a `--config` flag doesn't).
- core's integration tests are one binary (`crates/core/core/tests/integration`), so they run side
  by side: `cargo test -p peerparty_core --test integration public::` runs one file's.
- **Property-based codec tests (`proptest`)**: run as part of normal workspace tests in
  `crates/core/protocol/tests/proptest_codecs.rs` and `crates/core/core/src/proptest_wire.rs`
  (`cargo test --locked -p peerparty_protocol --test proptest_codecs` and
  `cargo test --locked -p peerparty_core --lib proptest_wire`).
- **Deterministic concurrency verification (`loom`)**:
  - Frame-ring atomic handshake:
    `RUSTFLAGS="--cfg loom" cargo test --locked -p peerparty_protocol --test loom_frame_ring`
  - `traced::Mutex` `HAS_SLEEPERS` wakeup protocol:
    `RUSTFLAGS="--cfg loom" cargo test --locked -p peerparty_base --test loom_traced_mutex`
- **Hook hot-path benchmarks (`criterion`)**:
  `cargo bench --locked -p peerparty_hook --bench hook_hot_paths` (Windows).

### SDK DLLs for the tests

The SDK tests need SDK DLLs copied from games you have installed. They are never committed: they
are the vendors' files. Each test reads an `PPTEST_*` variable naming the DLL (or the
folder holding several):

| Variable | What |
|---|---|
| `PPTEST_EOS_DLL` | A 64-bit `EOSSDK-Win64-Shipping.dll` |
| `PPTEST_PARTY_DLL` | `PartyWin.dll` or `PartyWin7.dll` |
| `PPTEST_PFCORE_DIR` | A folder with `PlayFabCore.Win32.dll` and `libHttpClient.Win32.dll` |
| `PPTEST_GALAXY_DLL` | A 64-bit `Galaxy64.dll` (SDK 1.144 or newer; the cargo test wants 1.152.11) |
| `PPTEST_GALAXY_1152_6_DLL` | A 64-bit `Galaxy64.dll`, SDK 1.152.6 (cargo test only) |
| `PPTEST_PHOTON_DIR` | A folder with `Photon3Unity3D.dll`, `PhotonRealtime.dll` and, if the game has it, `PhotonChat.dll` |
| `PPTEST_PHOTON_V5_DIR` | A folder with `PhotonClient.dll` and `Photon.Realtime.dll` (Photon Realtime v5 test) |
| `PPTEST_VIVOX_DIR` | A folder with a Unity game's 64-bit `VivoxNative.dll` and `vivoxsdk.dll` (its `Plugins\x86_64`) |
| `PPTEST_STEAM_DLL`, `PPTEST_STEAM_APPID` | A `steam_api64.dll` or 32-bit `steam_api.dll` (any SDK with the flat API), and the app id of a game the signed-in Steam account owns |
| `PPTEST_STEAM_OWN_DLL` | A `steam_api64.dll` (or 32-bit `steam_api.dll`) for `steam_own_id` and `steam_own_id_classic` tests (requires `PPTEST_STEAM_APPID` and the Steam client running) |
| `PPTEST_STARTER_DLL` | A `steam_api64.dll` (or 32-bit `steam_api.dll`) for the `starter` and `starter_menu` handover tests (optional; defaults to copies in `%LOCALAPPDATA%\peerparty\test-dlls\steam_own_id`) |
| `PPTEST_STEAM_LEGACY_DLL` | A `steam_api64.dll` from an older SDK, one that exports `SteamMatchmaking()` (with any files it reads kept beside it) |
| `PPTEST_PYTHON32` | Path to a 32-bit Python executable for 32-bit SDK DLL tests (defaults to `py -3-32` or `uv python find cpython-windows-x86-none`) |
| `PPTEST_LIBCURL` | A 64-bit libcurl DLL (Git for Windows has `mingw64\bin\libcurl-4.dll`; cargo test only) |
| `PPTEST_SDK_DLLS`, `PPTEST_SDK_DLLS_X86` | `;`-separated SDK DLLs the cargo test maps and hooks without running (64-bit, 32-bit) |

Without the variable, `run_all.ps1` uses copies kept in
`%LOCALAPPDATA%\peerparty\test-dlls\<test>\`. A `sources.ps1` in that folder can set
`$Sources = @{ <test> = @(<paths>) }` to the DLLs in your installed games (and any
`PPTEST_*` variable, such as `$env:PPTEST_STEAM_APPID`); while those
exist, the kept copies are refreshed from them, so the tests keep working after a game
is uninstalled. A test with no DLL is skipped and named in the summary. `-Only
photon,ugs` runs some; `-SkipBuild` reuses the last testexe build. The two-copy tests
run half as many at a time as the PC has logical processors (4 to 8; `-Jobs <n>` sets
it), each with its own game key so they don't meet on the peer board.
The Steam licence test runs by itself afterwards, because it uses the real Steam client.
Photon shares that pool: each run gets a dynamic `127.81.x.y` loopback IP via
`PEERPARTY_PHOTON_IP`, so parallel runs do not collide on fixed ports.

`-AllBuilds` runs each test once per SDK build you have: `sources.ps1` can also set
`$Matrix = @{ <PPTEST_* variable> = [ordered]@{ <label> = @(<the DLL>, <files kept beside
it>) } }`, one entry per version or build (`-Label '*pattern*'` picks some). Each build
is copied to its own folder with the settings files beside it. The Steam and EOS tests
first start the SDK once without PeerParty, once per DLL rather than once per test: a
build that can't start on this PC at all
(too old for today's Steam client, or one that restarts the process with its own
arguments) is skipped with the reason, rather than counted as PeerParty's failure.
Parts an older SDK doesn't have (Galaxy's cloud storage before 1.148.6, EOS RTC and
custom invites in early SDKs, Photon's WebSocket client and Chat) are left out and
logged. A 32-bit DLL is run under a 32-bit Python: `PPTEST_PYTHON32`, else the one
`py -3-32` or `uv python find cpython-windows-x86-none` finds (`uv python install
cpython-3.12-windows-x86-none` gets one).

## In games

PeerParty has been played with two copies on one PC on Steam, EOS, PlayFab Party, GOG
Galaxy, Photon Fusion, Unity Gaming Services (Lobby and Relay) and RallyHere games (sign-in,
creating a session, and joining it by short code, from the session browser and through a
platform invite), and started as a package for Microsoft Store games. Many parts are covered
by the automated tests above but haven't been played in a game yet, among them: RallyHere's
official-mode harvest and RallyHere play between two PCs, drawing the overlay inside a game's
frames, voice through the default microphone and speakers (Vivox included), and play
between two PCs over the internet.

When you try a game, the log in `%TEMP%\peerparty\logs\` says what each layer did. Lines
worth looking for:

| Layer | Log lines |
|---|---|
| Steam | `steam-lan`, `SteamNetworkingSockets...: peerparty answers N of its M methods` |
| EOS | `eos-lan`, `gap: eos <function>` |
| PlayFab | `party-lan`, `pfmp-lan`, `playfab POST ...` |
| GOG Galaxy | `galaxy signed in on the LAN`, `galaxy lobby` |
| Photon | `photon ns.photonengine.io -> ...`, `signed in as`, `joined room ... as actor N` |
| Unity Gaming Services | `ugs: the game ships ...`, `ugs relay: allocation`, `Bind HMAC checks out`, `connected to host` |
| Vivox | `vivox: PeerParty answers`, `vivox: joined channel`, `vivox: ... is in channel`, `vivox: ... volume N%` |
| Overlay | `overlay: opened by ...`, `present: drawing the overlay inside the game's ... frames` |
| Internet play | `inet connected to NAME`, `... now runs through the tunnel` |
| RallyHere | `rallyhere: config.json read: ...`, `rallyhere <METHOD> <host><path> n=`, `gap: rallyhere ...`, `rallyhere: <resource> from config\<api>\<file>.json` |

Please report what worked and what didn't, with the log. PeerParty stops a game in which
EasyAntiCheat or BattlEye loads, or that starts an EOS Anti-Cheat session with the EOS
layer on; don't run it in
a game whose online play is protected by anti-cheat.

### RallyHere by hand

The automated tests above don't run a game. To try a RallyHere title, use one PC with two copies:

1. Give the game's libcurl a patterns file if it is linked into the exe (or into a DLL that
   doesn't export it), as described in [A game's own libcurl](usage/libcurl.md).
2. Write the title's config in `%LOCALAPPDATA%\peerparty\rallyhere\<exe stem, lowercase>\config.json`,
   starting from [docs/examples/rallyhere](examples/rallyhere). Put in config.json the API host
   the game calls (the host of its RallyHere requests), and in `config` beside it, the session
   templates for the session types the game creates (`config` then `session`, `template.json`).
   The example's values are made up; use the title's own. Optionally add the instance defaults
   for the keys the game expects (`instance.json` beside `template.json`).
3. Set `PEERPARTY_HTTP_TRACE=1` in the environment of the launch (`set PEERPARTY_HTTP_TRACE=1`
   in cmd, `$env:PEERPARTY_HTTP_TRACE = "1"` in PowerShell).
4. Start the first copy with `peerparty --multi-instance --player 1 <game.exe>`, then a second
   with `peerparty --multi-instance --player 2 <game.exe>` (each in its own window).
5. Play the steps below in the game, then read the PeerParty log in `%TEMP%\peerparty\logs\`.

What to check, in each copy's log and in the game:

- Sign-in: `rallyhere <POST> <host>/users/v1/login n=` lines, and no `gap: rallyhere` line for
  it. The game shows the player signed in.
- Session created: the host's log has `rallyhere: created session <id>`, and the game shows the
  session with its players.
- Join by short code: the second copy enters the code the host shows; its log has
  `rallyhere: joined session <id>`, and the host's log has `rallyhere: <player uuid> joined session <id>`.
- Join from the session browser: the browser route is answered (`rallyhere <GET> <host>/...browser`
  lines), and the session lists in the second copy.
- Platform invite: when the title's platform session is linked (the Steam lobby id of the
  platform invite), the log has `rallyhere: session <id> linked to a Steam session`; the invite
  opens the session in the second copy.
- The host's instance is reached: the host's log has `rallyhere: instance set for session <id>`.
  The joiner's view of the instance shows the host's connection string as an address that
  reaches the host from its copy (not the host's own address), and the game connects to the
  host. Its log shows the connection.

Where to look when a step fails:

- PeerParty's log: `gap: rallyhere ...` lines name a route the stand-in doesn't answer (404
  `not_implemented`) or a session type with no template in the title's data (`session template
  "<type>" isn't in the title's data`: not in `config\session\template.json` nor in its
  harvested copy). `rallyhere: config.json refused: ...` says why the file
  was not read (a wrong type, a bound exceeded); the layer then stays off. When no hosts are
  known from anywhere, `rallyhere: PEERPARTY_RALLYHERE is on but no hosts are known` says so
  for `=1`.
- PEERPARTY_HTTP_TRACE=1 logs each call to the title's host with its body (up to 4 KB). If
  no call to the host appears, the game's libcurl isn't hooked: check the patterns file and
  the `curl` log lines of the usage section.
- The game's own log: `failed to ingest` means the game's SDK refused an answer it was given
  (for an instance, its shape: compare the keys with `instance_startup_params` in `config\session\instance.json`);
  `Denied Login` means the sign-in answer was refused by the game (look at the login request
  and its authorization in the trace).
- Report the failing step with both logs.
