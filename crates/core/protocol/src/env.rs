//! The `PEERPARTY_*` environment variables, and one way of reading each kind of value.
//!
//! The launcher sets most of these for the game it starts (`crates/app/app/src/launch/child_env.rs`); the
//! hook and the LAN core read them in the game's process. A player can set any of them
//! by hand too (docs/usage.md), so values are read forgivingly: case and surrounding
//! space don't matter.

// --- Set by the launcher for the game, read by the hook --------------------------------

/// Set (to anything) when a game runs under PeerParty: the LAN engine runs.
pub const ACTIVE: &str = "PEERPARTY_ACTIVE";
/// The overlay pipe's base name (`\\.\pipe\peerparty-<pid>-<digits>`), or an
/// `IpcEndpoint` string (transport.rs).
pub const PIPE: &str = "PEERPARTY_PIPE";
/// The launcher's version and git description, for the hook's version presence.
pub const VERSION: &str = "PEERPARTY_VERSION";
/// Where the hook writes its log.
pub const LOG_DIR: &str = "PEERPARTY_LOG_DIR";
/// `1` / `on`: emit redacted structured JSONL log lines instead of plain text.
pub const LOG_JSON: &str = "PEERPARTY_LOG_JSON";
/// The peerparty.exe that started the game (child processes start through it).
pub const EXE: &str = "PEERPARTY_EXE";
/// The folder the game was started from: child processes inside it are the game's.
pub const GAME_ROOT: &str = "PEERPARTY_GAME_ROOT";
/// `1`: every child process the game starts gets the hook too, not just its own.
pub const FOLLOW: &str = "PEERPARTY_FOLLOW";
/// `1`: this child process was spawned under `Follow::Share` by a wrapper/bridge
/// launcher that keeps networking active; run strictly in overlay-only mode without
/// starting a duplicate LAN/internet/ipfwd/SDK network stack.
pub const SHARE_OVERLAY: &str = "PEERPARTY_SHARE_OVERLAY";
/// Which players meet: copies with the same game key.
pub const GAME: &str = "PEERPARTY_GAME";
/// The first player's name.
pub const NAME: &str = "PEERPARTY_NAME";
/// The second copy's player name on the same PC.
pub const OTHER_NAME: &str = "PEERPARTY_OTHER_NAME";
/// Layers turned off for the game, a list (`parse_list`) of `catalog::LAYERS` ids.
pub const SKIP: &str = "PEERPARTY_SKIP";
/// Each service's mode: `PEERPARTY_MODE_<SDK>` (`mode_env_key`).
pub const MODE_PREFIX: &str = "PEERPARTY_MODE_";
/// Mode override for Photon.
pub const MODE_PHOTON: &str = "PEERPARTY_MODE_PHOTON";
/// Mode override for Epic Online Services.
pub const MODE_EOS: &str = "PEERPARTY_MODE_EOS";
/// Mode override for Unity Gaming Services.
pub const MODE_UGS: &str = "PEERPARTY_MODE_UGS";
/// Mode override for PlayFab.
pub const MODE_PLAYFAB: &str = "PEERPARTY_MODE_PLAYFAB";
/// Mode override for RallyHere.
pub const MODE_RALLYHERE: &str = "PEERPARTY_MODE_RALLYHERE";
/// Mode override for Nakama.
pub const MODE_NAKAMA: &str = "PEERPARTY_MODE_NAKAMA";
/// Mode override for AccelByte.
pub const MODE_ACCELBYTE: &str = "PEERPARTY_MODE_ACCELBYTE";
/// Mode override for PROS.
pub const MODE_PROS: &str = "PEERPARTY_MODE_PROS";
/// Mode override for coherence.
pub const MODE_COHERENCE: &str = "PEERPARTY_MODE_COHERENCE";
/// Mode override for LootLocker.
pub const MODE_LOOTLOCKER: &str = "PEERPARTY_MODE_LOOTLOCKER";
/// Mode override for Beamable.
pub const MODE_BEAMABLE: &str = "PEERPARTY_MODE_BEAMABLE";
/// Mode override for Normcore.
pub const MODE_NORMCORE: &str = "PEERPARTY_MODE_NORMCORE";
/// Mode override for Colyseus.
pub const MODE_COLYSEUS: &str = "PEERPARTY_MODE_COLYSEUS";
/// Mode override for Pragma Engine.
pub const MODE_PRAGMA: &str = "PEERPARTY_MODE_PRAGMA";
/// Mode override for brainCloud.
pub const MODE_BRAINCLOUD: &str = "PEERPARTY_MODE_BRAINCLOUD";
/// Mode override for WB Games Hydra.
pub const MODE_HYDRA: &str = "PEERPARTY_MODE_HYDRA";
/// Mode override for Bethesda.net.
pub const MODE_BETHESDA: &str = "PEERPARTY_MODE_BETHESDA";
/// Mode override for Demonware.
pub const MODE_DEMONWARE: &str = "PEERPARTY_MODE_DEMONWARE";
/// Mode override for SHiFT.
pub const MODE_SHIFT: &str = "PEERPARTY_MODE_SHIFT";
/// Mode override for EA Blaze.
pub const MODE_BLAZE: &str = "PEERPARTY_MODE_BLAZE";
/// Mode override for Ubisoft Connect.
pub const MODE_UBISOFT: &str = "PEERPARTY_MODE_UBISOFT";
/// Mode override for GameSpy.
pub const MODE_GAMESPY: &str = "PEERPARTY_MODE_GAMESPY";
/// Mode override for Steamworks.
pub const MODE_STEAM: &str = "PEERPARTY_MODE_STEAM";
/// Mode override for GOG Galaxy.
pub const MODE_GALAXY: &str = "PEERPARTY_MODE_GALAXY";
/// Mode override for Discord.
pub const MODE_DISCORD: &str = "PEERPARTY_MODE_DISCORD";
/// Mode override for Xbox Live.
pub const MODE_XBOXLIVE: &str = "PEERPARTY_MODE_XBOXLIVE";
/// Mode override for Steam player ID handling.
pub const MODE_STEAMID: &str = "PEERPARTY_MODE_STEAMID";
/// The game's network for the run: `official` (Official Servers: every networking layer
/// off and every service on its own servers, only PeerParty's local features left, such as
/// split screen) or `peerparty` (the default). `official_network` reads it.
pub const NETWORK: &str = "PEERPARTY_NETWORK";
/// Where the overlay is drawn: `ingame` inside the game's frames, else a window.
pub const DRAW: &str = "PEERPARTY_DRAW";
/// Whether invites are accepted without asking (`auto`) or asked about (`ask`).
pub const INVITES: &str = "PEERPARTY_INVITES";
/// Voice chat on or off (`parse_bool`).
pub const VOICE: &str = "PEERPARTY_VOICE";
/// Voice's echo cancellation on or off.
pub const VOICE_AEC: &str = "PEERPARTY_VOICE_AEC";
/// Steam cloud saves kept apart per copy on this PC (off: `0`).
pub const STEAM_SAVES: &str = "PEERPARTY_STEAM_SAVES";
/// A second copy's saves kept apart from the first's (off: `0`).
pub const SEPARATE_SAVES: &str = "PEERPARTY_SEPARATE_SAVES";
/// The second copy starts with a copy of the first's saves (`--copy-saves`).
pub const COPY_SAVES: &str = "PEERPARTY_COPY_SAVES";
/// The game's id for its players' saves (saves.rs `game_id`), so a game's starter and
/// the game it starts keep the same folder.
pub const SAVE_GAME: &str = "PEERPARTY_SAVE_GAME";
/// The player this copy plays as (0 is player 1), when the launcher chose one: its
/// saves, registry and Steam Remote Storage are that player's from the hook's start.
pub const PLAYER_SLOT: &str = "PEERPARTY_PLAYER_SLOT";
/// 1-based player number placeholder (`1`, `2`, ...) expanded per copy in `.bat` wrappers
/// and launch arguments alongside `PEERPARTY_NAME` and `PEERPARTY_PLAYER_SLOT`.
pub const PLAYER: &str = "PEERPARTY_PLAYER";
/// `1`: a later player with no saves of its own yet starts from a copy of player 1's
/// (the launcher's "Start new players from Player 1's saves", `--copy-saves`).
pub const SAVE_SEED: &str = "PEERPARTY_SAVE_SEED";
/// `1`: player 1's copy notes where its saves are (saves.rs `Discovered`), for copying
/// them to other players.
pub const SAVE_WATCH: &str = "PEERPARTY_SAVE_WATCH";
/// More folders that are the game's saves: full paths, separated by `;` (`path_list`).
pub const SAVE_PATHS: &str = "PEERPARTY_SAVE_PATHS";
/// Folders every player shares even when they look like saves (a big mods folder).
pub const SHARED_SAVE_PATHS: &str = "PEERPARTY_SHARED_SAVE_PATHS";
/// More than one copy of the game on this PC (`--multi-instance`).
pub const MULTI_INSTANCE: &str = "PEERPARTY_MULTI_INSTANCE";
/// How a split-screen session's window shows its copies: `gpu` (the default: it draws
/// their frames from shared textures, and shows a copy's window where it can't), `dwm`
/// (always their windows, through DWM thumbnails) or `pixels` (it draws frames the copies
/// read back into files, as a Linux session does; for trying that path on Windows).
pub const COMPOSITOR: &str = "PEERPARTY_COMPOSITOR";
/// Where DXVK's d3d9.dll is (a DXVK release's folder, or `1` for
/// `%LOCALAPPDATA%\peerparty\dxvk`): a split-screen copy of a Direct3D 9 game draws through
/// it, so its frames reach the session's window through Vulkan.
pub const DXVK: &str = "PEERPARTY_DXVK";
/// `0` / `off`: keep plain Direct3D 9 on the legacy driver + CPU readback instead of
/// Windows' built-in Direct3D 9On12 zero-copy GPU capture in split screen. Unset: on.
pub const D3D9ON12: &str = "PEERPARTY_D3D9ON12";
/// Unix domain socket path for zero-copy Linux DMA-BUF frame handoff between the native
/// Linux Vulkan capture layer and the Linux host compositor.
pub const DMABUF_SOCK: &str = "PEERPARTY_DMABUF_SOCK";
/// Set to `1` to enable PeerParty's native Linux Vulkan implicit capture layer.
pub const VK_LAYER: &str = "PEERPARTY_VK_LAYER";
/// `0` / `off` / `false` / `no`: disable zero-copy OpenGL DMA-BUF capture via
/// `LD_PRELOAD` of `libpeerparty_vk_layer.so` on Linux split-screen. Unset: on
/// whenever `PEERPARTY_DMABUF_SOCK` is set.
pub const GL_LAYER: &str = "PEERPARTY_GL_LAYER";
/// `0` / `off` / `false` / `no`: disable skipping hidden-window OpenGL `SwapBuffers`
/// (`wglSwapBuffers`/`wglSwapLayerBuffers`/`SwapBuffers` on Windows,
/// `glXSwapBuffers`/`eglSwapBuffers` on Linux) when split-screen GPU capture is live.
/// Unset: on.
pub const GL_SKIP_SWAP: &str = "PEERPARTY_GL_SKIP_SWAP";
/// `0` / `off` / `false` / `no`: disable zero-copy virtual Vulkan swapchains (Linux
/// DMA-BUF capture layer and Windows Vulkan split-screen) and fall back to real WSI
/// swapchains + `vkCmdCopyImage`. Unset: on.
pub const VK_VIRTUAL_SWAPCHAIN: &str = "PEERPARTY_VK_VIRTUAL_SWAPCHAIN";
/// `0` / `off` / `false` / `no`: disable zero-copy virtual DXGI swapchains on Windows
/// split-screen and fall back to real DXGI swapchains + `CopyResource`. Unset: on.
pub const DXGI_VIRTUAL_SWAPCHAIN: &str = "PEERPARTY_DXGI_VIRTUAL_SWAPCHAIN";
/// Fair-share GPU memory budget divisor for split-screen copies (`2..=16`): clamps the
/// VRAM budget reported to each copy (`QueryVideoMemoryInfo` / `VK_EXT_memory_budget`) so
/// engines size their texture streaming pools for sharing one GPU instead of thrashing.
/// Unset or `0`/`1`: off.
pub const VRAM_SHARE: &str = "PEERPARTY_VRAM_SHARE";
/// Logical processor count cap reported to a split-screen copy (`GetSystemInfo` /
/// `GetNativeSystemInfo` / `GetActiveProcessorCount`) so N copies don't spawn N×all-cores
/// busy-spinning worker threads. Unset or `0`: off.
pub const CPU_CORES: &str = "PEERPARTY_CPU_CORES";

/// `1` or `0`: this copy is or isn't a dedicated server (else guessed from its exe).
pub const DEDICATED: &str = "PEERPARTY_DEDICATED";
/// The PeerId (hex) of the game process that spawned this companion server child:
/// published in LAN presence (`peerparty:host`) so the parent game can invite players
/// to lobbies or game servers its companion hosts.
pub const COMPANION_OF: &str = "PEERPARTY_COMPANION_OF";
/// Preferred server identity slot (`0`..`MAX_COMPANION_SERVERS - 1`) for a companion
/// process launched alongside a game, keeping sibling companions' `PeerId`s unique and
/// deterministic across launches.
pub const COMPANION_SLOT: &str = "PEERPARTY_COMPANION_SLOT";
/// `inline`: the `swap` layer hooks the loader's lookup inline.
pub const SWAP: &str = "PEERPARTY_SWAP";

/// Per-service switch for the Photon stand-in.
pub const PHOTON: &str = "PEERPARTY_PHOTON";
/// Enables Photon protocol trace logging.
pub const PHOTON_TRACE: &str = "PEERPARTY_PHOTON_TRACE";
/// The loopback address (127.x.y.z) this copy's Photon servers listen on and Photon's
/// names resolve to, instead of 127.0.0.1: tests give each run one of its own, so runs
/// side by side don't meet on Photon's fixed ports.
pub const PHOTON_IP: &str = "PEERPARTY_PHOTON_IP";
/// Per-service switch for the PlayFab stand-in.
pub const PLAYFAB: &str = "PEERPARTY_PLAYFAB";
/// Directory override for PlayFab stand-in storage.
pub const PLAYFAB_DIR: &str = "PEERPARTY_PLAYFAB_DIR";
/// Per-service switch for the Unity Gaming Services stand-in.
pub const UGS: &str = "PEERPARTY_UGS";
/// Directory override for UGS stand-in storage.
pub const UGS_DIR: &str = "PEERPARTY_UGS_DIR";
/// Per-service switch for the RallyHere stand-in.
pub const RALLYHERE: &str = "PEERPARTY_RALLYHERE";
/// The hosts of the game's RallyHere API, comma separated: in place of the config file's.
pub const RALLYHERE_HOSTS: &str = "PEERPARTY_RALLYHERE_HOSTS";
/// Directory override for RallyHere stand-in storage.
pub const RALLYHERE_DIR: &str = "PEERPARTY_RALLYHERE_DIR";
/// Per-service switch for the Nakama stand-in.
pub const NAKAMA: &str = "PEERPARTY_NAKAMA";
/// Custom Nakama API/WebSocket hosts, comma separated, in addition to the config file's.
pub const NAKAMA_HOSTS: &str = "PEERPARTY_NAKAMA_HOSTS";
/// Directory override for Nakama stand-in storage.
pub const NAKAMA_DIR: &str = "PEERPARTY_NAKAMA_DIR";
/// Per-service switch for the AccelByte stand-in.
pub const ACCELBYTE: &str = "PEERPARTY_ACCELBYTE";
/// Custom AccelByte Gaming Services API/WebSocket hosts, comma separated, in addition to the config file's.
pub const ACCELBYTE_HOSTS: &str = "PEERPARTY_ACCELBYTE_HOSTS";
/// Directory override for AccelByte stand-in storage.
pub const ACCELBYTE_DIR: &str = "PEERPARTY_ACCELBYTE_DIR";
/// Per-service switch for the PROS stand-in.
pub const PROS: &str = "PEERPARTY_PROS";
/// Custom Prism Ray Online Services (PROS) hosts, comma separated, in addition to the config file's.
pub const PROS_HOSTS: &str = "PEERPARTY_PROS_HOSTS";
/// Directory override for PROS stand-in storage.
pub const PROS_DIR: &str = "PEERPARTY_PROS_DIR";
/// Per-service switch for the coherence stand-in.
pub const COHERENCE: &str = "PEERPARTY_COHERENCE";
/// Custom coherence Cloud hosts, comma separated, in addition to the config file's.
pub const COHERENCE_HOSTS: &str = "PEERPARTY_COHERENCE_HOSTS";
/// Directory override for coherence stand-in storage.
pub const COHERENCE_DIR: &str = "PEERPARTY_COHERENCE_DIR";
/// Per-service switch for the LootLocker stand-in.
pub const LOOTLOCKER: &str = "PEERPARTY_LOOTLOCKER";
/// Custom LootLocker Game API hosts, comma separated, in addition to the config file's.
pub const LOOTLOCKER_HOSTS: &str = "PEERPARTY_LOOTLOCKER_HOSTS";
/// Directory override for LootLocker stand-in storage.
pub const LOOTLOCKER_DIR: &str = "PEERPARTY_LOOTLOCKER_DIR";
/// Per-service switch for the Beamable stand-in.
pub const BEAMABLE: &str = "PEERPARTY_BEAMABLE";
/// Custom Beamable hosts, comma separated, in addition to the config file's.
pub const BEAMABLE_HOSTS: &str = "PEERPARTY_BEAMABLE_HOSTS";
/// Directory override for Beamable stand-in storage.
pub const BEAMABLE_DIR: &str = "PEERPARTY_BEAMABLE_DIR";
/// Per-service switch for the Normcore stand-in.
pub const NORMCORE: &str = "PEERPARTY_NORMCORE";
/// Custom Normcore matcher hosts, comma separated, in addition to the config file's.
pub const NORMCORE_HOSTS: &str = "PEERPARTY_NORMCORE_HOSTS";
/// Directory override for Normcore stand-in storage.
pub const NORMCORE_DIR: &str = "PEERPARTY_NORMCORE_DIR";
/// Per-service switch for the Colyseus stand-in.
pub const COLYSEUS: &str = "PEERPARTY_COLYSEUS";
/// Custom Colyseus matchmaking/WebSocket hosts, comma separated, in addition to the config file's.
pub const COLYSEUS_HOSTS: &str = "PEERPARTY_COLYSEUS_HOSTS";
/// Directory override for Colyseus stand-in storage.
pub const COLYSEUS_DIR: &str = "PEERPARTY_COLYSEUS_DIR";
/// Per-service switch for the Pragma Engine stand-in.
pub const PRAGMA: &str = "PEERPARTY_PRAGMA";
/// Custom Pragma Engine hosts, comma separated, in addition to the config file's.
pub const PRAGMA_HOSTS: &str = "PEERPARTY_PRAGMA_HOSTS";
/// Directory override for Pragma Engine stand-in storage.
pub const PRAGMA_DIR: &str = "PEERPARTY_PRAGMA_DIR";
/// Per-service switch for the brainCloud stand-in.
pub const BRAINCLOUD: &str = "PEERPARTY_BRAINCLOUD";
/// Custom brainCloud hosts, comma separated, in addition to the config file's.
pub const BRAINCLOUD_HOSTS: &str = "PEERPARTY_BRAINCLOUD_HOSTS";
/// Directory override for brainCloud stand-in storage.
pub const BRAINCLOUD_DIR: &str = "PEERPARTY_BRAINCLOUD_DIR";
/// Per-service switch for the WB Games Hydra stand-in.
pub const HYDRA: &str = "PEERPARTY_HYDRA";
/// Custom WB Games Hydra hosts, comma separated, in addition to the config file's.
pub const HYDRA_HOSTS: &str = "PEERPARTY_HYDRA_HOSTS";
/// Directory override for Hydra stand-in storage.
pub const HYDRA_DIR: &str = "PEERPARTY_HYDRA_DIR";
/// Directory override for GOG Galaxy stand-in storage.
pub const GALAXY_DIR: &str = "PEERPARTY_GALAXY_DIR";
/// Per-service switch for the Demonware stand-in.
pub const DEMONWARE: &str = "PEERPARTY_DEMONWARE";
/// Directory override for Demonware stand-in storage.
pub const DEMONWARE_DIR: &str = "PEERPARTY_DEMONWARE_DIR";
/// Per-service switch for the SHiFT stand-in.
pub const SHIFT: &str = "PEERPARTY_SHIFT";
/// Enables SHiFT trace logging.
pub const SHIFT_TRACE: &str = "PEERPARTY_SHIFT_TRACE";
/// Per-service switch for the EA Blaze stand-in.
pub const BLAZE: &str = "PEERPARTY_BLAZE";
/// Enables EA Blaze trace logging.
pub const BLAZE_TRACE: &str = "PEERPARTY_BLAZE_TRACE";
/// Per-service switch for the Ubisoft Connect stand-in.
pub const UBISOFT: &str = "PEERPARTY_UBISOFT";
/// Enables Ubisoft Connect trace logging.
pub const UBISOFT_TRACE: &str = "PEERPARTY_UBISOFT_TRACE";
/// Per-service switch for the GameSpy stand-in.
pub const GAMESPY: &str = "PEERPARTY_GAMESPY";
/// Enables GameSpy trace logging.
pub const GAMESPY_TRACE: &str = "PEERPARTY_GAMESPY_TRACE";
/// Per-service switch for the Vivox voice stand-in.
pub const VIVOX: &str = "PEERPARTY_VIVOX";
/// Per-service switch for the ODIN voice stand-in.
pub const ODIN: &str = "PEERPARTY_ODIN";
/// Per-service switch for the Agora voice stand-in.
pub const AGORA: &str = "PEERPARTY_AGORA";
/// Per-service switch for the Xbox Live stand-in.
pub const XBL: &str = "PEERPARTY_XBL";
/// Uses real Xbox Live instead of the stand-in when set.
pub const XBL_REAL: &str = "PEERPARTY_XBL_REAL";
/// Enables Xbox Live HTTP/API trace logging.
pub const XBL_TRACE: &str = "PEERPARTY_XBL_TRACE";
/// `1`: log the game's HTTP calls to the services PeerParty knows, with their bodies
/// (`crates/hooks/hook/src/curl/`), through any curl it uses, XCurl or WinHTTP.
/// `PEERPARTY_XBL_TRACE` still does the same.
pub const HTTP_TRACE: &str = "PEERPARTY_HTTP_TRACE";
/// The folder of hooks files (`<module>.json`, `crates/hooks/hook_rt/src/config/hooks.rs`)
/// instead of `%LOCALAPPDATA%\peerparty\patterns`.
pub const PATTERNS_DIR: &str = "PEERPARTY_PATTERNS_DIR";
/// Override for Steam account selection.
pub const STEAM_ACCOUNTS: &str = "PEERPARTY_STEAM_ACCOUNTS";
/// Enables dumping Steam API state/traffic for diagnostics.
pub const STEAM_DUMP: &str = "PEERPARTY_STEAM_DUMP";
/// `0`: Steam's Web API host goes to Steam as it is; `1`: PeerParty answers it in any
/// game (by default, in Unity games; crates/hooks/hook_steam/src/steam/web.rs).
pub const STEAM_WEB: &str = "PEERPARTY_STEAM_WEB";
/// Split screen's ways of fitting a game to its pane turned off, by id
/// (`catalog::SCREEN_METHODS`; `all` for every one), to try one on its own. Unset: all on.
pub const SCREEN_OFF: &str = "PEERPARTY_SCREEN_OFF";
/// `0` / `off`: disable the cloaked standby controller anchor for unseated split-screen
/// copies waiting on a physical controller. Unset: on.
pub const PAD_STANDBY: &str = "PEERPARTY_PAD_STANDBY";
/// Comma-separated export name prefixes (`*` for every export) left without call-logging
/// stubs (`hook_rt/src/sys/hook/mod.rs`), for isolating which hooked export a game objects to.
pub const CALLS_SKIP: &str = "PEERPARTY_CALLS_SKIP";

// --- Read by the LAN core ----------------------------------------------------------------

/// PeerParty's folder for its files (identity slots, the same-PC peer board, settings,
/// the stand-ins' stores), instead of `%LOCALAPPDATA%\peerparty` (`~/.local/share/peerparty`).
/// Tests give every run and job one of its own, so they never meet the player's files or
/// each other's. Read by core, the hook and the launcher alike (each checks the name).
pub const DATA_DIR: &str = "PEERPARTY_DATA_DIR";
/// The internet switch: off keeps a room code or public sessions from starting.
pub const INTERNET: &str = "PEERPARTY_INTERNET";
/// A room code for internet play.
pub const ROOM: &str = "PEERPARTY_ROOM";
/// Public sessions on (`parse_bool`), and their settings.
pub const PUBLIC: &str = "PEERPARTY_PUBLIC";
/// `1` / `on`: restrict a public session to friends only.
pub const PUBLIC_FRIENDS_ONLY: &str = "PEERPARTY_PUBLIC_FRIENDS_ONLY";
/// Display name for a public session.
pub const PUBLIC_NAME: &str = "PEERPARTY_PUBLIC_NAME";
/// UDP port override for public session hosting.
pub const PUBLIC_PORT: &str = "PEERPARTY_PUBLIC_PORT";
/// Enables voice chat in a public session.
pub const PUBLIC_VOICE: &str = "PEERPARTY_PUBLIC_VOICE";
/// `0`: disable the public DHT for internet play.
pub const INET_DHT: &str = "PEERPARTY_INET_DHT";
/// Custom DHT bootstrap nodes (comma/semicolon/space separated; `0` for none).
pub const INET_BOOTSTRAP: &str = "PEERPARTY_INET_BOOTSTRAP";
/// Custom STUN servers (comma/semicolon/space separated; `0` for none).
pub const INET_STUN: &str = "PEERPARTY_INET_STUN";
/// Internet play's relay setting.
pub const INET_RELAY: &str = "PEERPARTY_INET_RELAY";
/// `0`: disable UPnP/NAT-PMP port mapping for internet play.
pub const INET_PORTMAP: &str = "PEERPARTY_INET_PORTMAP";
/// UDP port override for internet play.
pub const INET_PORT: &str = "PEERPARTY_INET_PORT";
/// Static internet peer endpoints (`host:port`, comma/semicolon/space separated).
pub const INET_PEERS: &str = "PEERPARTY_INET_PEERS";
/// `1`: include unredacted internet peer addresses in diagnostic logs (`base/src/redact.rs`).
pub const INET_DEBUG: &str = "PEERPARTY_INET_DEBUG";
/// `0`: disable IPv6 for internet play.
pub const IPV6: &str = "PEERPARTY_IPV6";
/// `0`: disable UDP LAN discovery beacons.
pub const LAN_DISCOVERY: &str = "PEERPARTY_LAN_DISCOVERY";
/// Static LAN peer endpoints (`host:port`, comma/semicolon/space separated).
pub const PEERS: &str = "PEERPARTY_PEERS";
/// `1`: bind sockets to `127.0.0.1` and suppress broadcast beacons (tests).
pub const LOOPBACK: &str = "PEERPARTY_LOOPBACK";
/// Test-only turn count override for core's `test_ports`.
pub const TEST_TURNS: &str = "PEERPARTY_TEST_TURNS";

// --- The launcher's own --------------------------------------------------------------------

/// The window's language.
pub const LANG: &str = "PEERPARTY_LANG";
/// `1` / `0`: force SteamOS Game Mode / couch fullscreen UI on or off.
pub const COUCH: &str = "PEERPARTY_COUCH";
/// Explicit UI scale factor override for the launcher and split-screen session shell.
pub const UI_SCALE: &str = "PEERPARTY_UI_SCALE";
/// Linux display backend override (`wayland`, `x11`, or `xwayland`).
pub const BACKEND: &str = "PEERPARTY_BACKEND";
/// Linux monitor geometry override (`WxH@Hz`) for monitor enumeration.
pub const SCREEN: &str = "PEERPARTY_SCREEN";
/// Absolute directory override for shared Linux/Wine `FileMmap` runtime files.
pub const RUNTIME_DIR: &str = "PEERPARTY_RUNTIME_DIR";
/// PID of the parent PeerParty host process, passed to child Linux session hosts for Gamescope
/// focus handback (env name preserved for cross-version Proton handoff compatibility).
pub const LAUNCHER_PID: &str = "PEERPARTY_LAUNCHER_PID";
/// Path to Windows `peerparty.exe` when it isn't beside the Linux launcher.
pub const WINDOWS_EXE: &str = "PEERPARTY_WINDOWS_EXE";
/// Wine binary to run plain Windows executables under on Linux when not launched via Proton.
pub const WINE: &str = "PEERPARTY_WINE";
/// Custom GitHub OAuth client ID override for Device Flow log uploads.
pub const GITHUB_CLIENT_ID: &str = "PEERPARTY_GITHUB_CLIENT_ID";
/// A folder laid out like Steam's (`steamapps\appmanifest_*.acf`, `appcache\librarycache`):
/// the window's library is only the Steam games in it, none of the PC's own, for
/// recordings and screenshots that mustn't show them.
pub const LIBRARY: &str = "PEERPARTY_LIBRARY";
/// `1`: a split-screen session's window is made but never shown or put in front (the
/// split-screen smoke test, tests/sdk/split_screen_test.py, which mustn't cover the screen).
pub const SESSION_HIDDEN: &str = "PEERPARTY_SESSION_HIDDEN";
/// `1` / `0`: enable or disable Companion Screen virtual display streaming for split-screen sessions.
pub const COMPANION: &str = "PEERPARTY_COMPANION";
/// Optional TCP port override for the Companion Screen HTTP/HTTPS + WebSocket streaming server.
pub const COMPANION_PORT: &str = "PEERPARTY_COMPANION_PORT";

// --- Build time (crates/app/app/build.rs, tools/) ----------------------------------------

/// `x64`: only the 64-bit hook is built; `none`: no hook is built (empty stand-ins).
pub const HOOKS: &str = "PEERPARTY_HOOKS";
/// The embedded 64-bit hook's path, for `include_bytes!`.
pub const HOOK64: &str = "PEERPARTY_HOOK64";
/// The embedded 32-bit hook's path, for `include_bytes!`.
pub const HOOK32: &str = "PEERPARTY_HOOK32";

// --- Transports and instance layouts (read by hook_rt/src/config/mod.rs and host) --------

/// The control connection, as an `IpcEndpoint` string (transport.rs), where a named pipe
/// can't be used (a Linux launcher and a game under Wine).
pub const IPC: &str = "PEERPARTY_IPC";
/// The overlay frame's backing, as a `ShmBacking` string (transport.rs).
pub const FRAME: &str = "PEERPARTY_FRAME";
/// This copy's `session::InstanceSpec`, as JSON.
pub const INSTANCE: &str = "PEERPARTY_INSTANCE";
/// This copy's virtual input block (input_shm.rs), as a `ShmBacking` string.
pub const INPUT_SHM: &str = "PEERPARTY_INPUT_SHM";

/// A yes or no: `1`, `on`, `yes`, `true` or `0`, `off`, `no`, `false`, any case, spaces
/// around ignored. Anything else (empty included) is None: the caller's default.
pub fn parse_bool(v: &str) -> Option<bool> {
    let v = v.trim();
    if ["1", "on", "yes", "true"]
        .iter()
        .any(|t| v.eq_ignore_ascii_case(t))
    {
        Some(true)
    } else if ["0", "off", "no", "false"]
        .iter()
        .any(|f| v.eq_ignore_ascii_case(f))
    {
        Some(false)
    } else {
        None
    }
}

/// `parse_bool` of a variable: None when it's unset, not Unicode, or neither yes nor no.
pub fn env_bool(key: &str) -> Option<bool> {
    std::env::var(key).ok().as_deref().and_then(parse_bool)
}

/// Where a service's calls go.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SdkMode {
    /// PeerParty's own stand-in.
    Lan,
    /// The service's own servers: the game's SDK is left alone.
    Official,
    /// Official when the service answers, else LAN (checked once per run).
    Auto,
}

impl SdkMode {
    /// The value the launcher writes and the settings store.
    pub fn as_str(self) -> &'static str {
        match self {
            SdkMode::Lan => "lan",
            SdkMode::Official => "official",
            SdkMode::Auto => "auto",
        }
    }
}

/// A mode's value, when it names one: `lan`, `official` (or `online`), `auto`.
pub fn try_parse_mode(v: &str) -> Option<SdkMode> {
    let v = v.trim();
    if v.eq_ignore_ascii_case("lan") {
        Some(SdkMode::Lan)
    } else if v.eq_ignore_ascii_case("official") || v.eq_ignore_ascii_case("online") {
        Some(SdkMode::Official)
    } else if v.eq_ignore_ascii_case("auto") {
        Some(SdkMode::Auto)
    } else {
        None
    }
}

/// A mode's value: anything that isn't `official` or `auto` is LAN, as before modes
/// existed.
pub fn parse_mode(v: &str) -> SdkMode {
    try_parse_mode(v).unwrap_or(SdkMode::Lan)
}

/// The variable holding a service's mode: `PEERPARTY_MODE_PHOTON` for `photon`.
pub fn mode_env_key(sdk_id: &str) -> String {
    format!("{MODE_PREFIX}{}", sdk_id.to_ascii_uppercase())
}

/// A service's mode from the environment (LAN when unset).
pub fn env_mode(sdk_id: &str) -> SdkMode {
    parse_mode(&std::env::var(mode_env_key(sdk_id)).unwrap_or_default())
}

/// Whether a `NETWORK` value picks Official Servers: `official` (or `online`, `off`, `0`).
/// Anything else, unset included, is PeerParty's network.
pub fn official_network(v: &str) -> bool {
    let v = v.trim();
    ["official", "online", "off", "0"]
        .iter()
        .any(|w| v.eq_ignore_ascii_case(w))
}

/// A list's items: split at commas, semicolons and white space, each trimmed, empty
/// ones dropped. Case is kept (`list_contains_ci` compares without it).
pub fn parse_list(v: &str) -> Vec<&str> {
    v.split(|c: char| c == ',' || c == ';' || c.is_whitespace())
        .filter(|s| !s.is_empty())
        .collect()
}

/// A list of full paths, separated by `;` as `PATH` is (paths hold spaces and commas).
pub fn path_list(v: &str) -> Vec<&str> {
    v.split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect()
}

/// Whether a list (`parse_list`) holds `item`, ignoring ASCII case.
pub fn list_contains_ci(list: &str, item: &str) -> bool {
    let item = item.trim();
    list.split(|c: char| c == ',' || c == ';' || c.is_whitespace())
        .any(|s| !s.is_empty() && s.eq_ignore_ascii_case(item))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn yes_and_no_read_one_way() {
        for v in ["1", "on", "YES", " True "] {
            assert_eq!(parse_bool(v), Some(true), "{v:?}");
        }
        for v in ["0", "OFF", "no", "false\n"] {
            assert_eq!(parse_bool(v), Some(false), "{v:?}");
        }
        for v in ["", "  ", "auto", "2", "maybe"] {
            assert_eq!(parse_bool(v), None, "{v:?}");
        }
        assert_eq!(env_bool("PEERPARTY_NOT_SET_ANYWHERE_PROTOCOL"), None);
    }

    #[test]
    fn modes_and_their_variables() {
        assert_eq!(parse_mode("Official"), SdkMode::Official);
        assert_eq!(parse_mode(" online "), SdkMode::Official);
        assert_eq!(parse_mode("AUTO"), SdkMode::Auto);
        assert_eq!(parse_mode("lan"), SdkMode::Lan);
        assert_eq!(parse_mode(""), SdkMode::Lan);
        assert_eq!(parse_mode("something"), SdkMode::Lan);
        assert_eq!(try_parse_mode("something"), None);
        for m in [SdkMode::Lan, SdkMode::Official, SdkMode::Auto] {
            assert_eq!(try_parse_mode(m.as_str()), Some(m));
        }
        assert_eq!(mode_env_key("photon"), "PEERPARTY_MODE_PHOTON");
        assert_eq!(mode_env_key("steamid"), "PEERPARTY_MODE_STEAMID");
        assert_eq!(env_mode("protocoltestsdk-unset"), SdkMode::Lan);
    }

    #[test]
    fn the_network_switch_reads_forgivingly() {
        for v in ["official", " Official ", "ONLINE", "off", "0"] {
            assert!(official_network(v), "{v:?}");
        }
        for v in ["", "peerparty", "lan", "1", "on", "maybe"] {
            assert!(!official_network(v), "{v:?}");
        }
    }

    #[test]
    fn lists_split_on_any_separator() {
        assert_eq!(
            parse_list(" steam, eos;;padblock  present\tdns,"),
            ["steam", "eos", "padblock", "present", "dns"]
        );
        assert!(parse_list("").is_empty());
        assert!(parse_list(" , ; ").is_empty());
        assert!(list_contains_ci("Steam,EOS", "eos"));
        assert!(list_contains_ci("steam, eos", " STEAM "));
        assert!(!list_contains_ci("steamown", "steam"), "whole items only");
    }
}
