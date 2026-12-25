# Starting a game and hooking

Back to [PeerParty design](../design.md).

## Starting a game

- `peerparty.exe <game.exe> [args]`, a Steam launch option (`"…\peerparty.exe"
  %command%`) or the PeerParty window. peerparty.exe carries the x64 and x86 hook DLLs and
  writes the one a game needs under `%LOCALAPPDATA%\peerparty\hooks\` on first use.
- The game is created suspended. A 64-bit game gets the hook through an early APC; a
  32-bit (WOW64) game is held at its entry point (a .NET one where its first thread
  starts, once the loader is done, since the loader starts it in the .NET runtime
  instead) and the hook loaded there. Either way
  the hook loads before the game's own code runs, and nothing on disk or in the registry
  changes.
- **Microsoft Store (GDK) games** are packages Windows starts itself. PeerParty turns on
  package debugging for one launch (`IPackageDebugSettings::EnableDebugging` with
  `peerparty.exe --attach`), activates the app, and turns it off again; Windows hands
  PeerParty the suspended process, which it injects and resumes. Children a packaged game
  starts from its own package are followed the same way (`crates/hooks/hook/src/child/mod.rs`), never
  crash reporters.
- **Programs a game starts** (`crates/hooks/hook/src/child/mod.rs`, `crates/app/sys/src/gameroot.rs`,
  `crates/app/app/src/backend/windows/tree.rs`): PeerParty works out the game's install folder (Steam
  library, Epic's manifests, the window's game folders, Unreal's layout, or the
  program's folder climbing out of build-named folders; never a drive's root, Windows,
  Program Files, the user's folder or a library's root) and passes it as
  `PEERPARTY_GAME_ROOT`. The hook's `CreateProcessInternalW` detour follows a child
  started from inside it, unless it is an anti-cheat starter, an installer of
  redistributables, a crash reporter, or the parent has loaded a game SDK (then the
  parent is the game). A followed child connects to the overlay's pipe only once it
  turns out to be the game (a game SDK loads, a window of 640x360 or more, or its
  parent ends): it signals `Local\peerparty-follow-<pid>`, which the parent made, and
  the parent lets the pipe go. A starter never starts the LAN for itself: with internet
  play set up (a room code, public sessions), a process without a game SDK waits until a
  program it started has said whether it is the game (3 s with none pending, 30 s at
  most) and starts none once the pipe has gone to it, so the game, not the starter, is
  this PC's first player (its name, its saves). PeerParty puts the game in a job object (breakaway
  allowed, nothing killed on close) and waits for the last of its programs inside the
  folder, reporting that one's exit code.
- **.bat / .cmd wrappers** (`crates/app/app/src/backend/windows/wrapper.rs`): read, not run; the one program
  line they start is the game, with the script's folder, variables and arguments.
- **Epic's restart check**: `EOS_Platform_CheckForLauncherAndRestart` answers
  `EOS_NoChange` in a game PeerParty started, in every mode, so the game doesn't quit
  to restart through Epic's launcher.
- peerparty.exe stays running beside the game: it hands back the game's exit code and
  hosts the overlay.
- A game whose program is an anti-cheat starter, or has an anti-cheat module beside
  it, isn't started (PeerParty looks first: `crates/app/sys/src/anticheat.rs`). A game in
  which EasyAntiCheat or BattlEye loads anyway is stopped as soon as that module
  loads, and, with the EOS layer on, one that starts an EOS Anti-Cheat session is stopped
  then.

## Hooking

- **Module watch** (`crates/hooks/hook/src/watch/mod.rs`): modules already mapped are walked from the
  PEB; later loads arrive through `LdrRegisterDllNotification`, before `LoadLibrary`
  returns to the game. A module is identified by its export names, not its file name
  (`crates/hooks/hook/src/watch/sdk.rs`).
- **Swapping by name** (`crates/hooks/hook/src/sys/swap.rs`): for each SDK, `GetProcAddress` on its
  module returns PeerParty's function (this covers .NET and IL2CPP P/Invoke, Mono and
  manual lookups), and the game modules' static imports of it are rewritten. By default
  the `GetProcAddress` slots of the game's own modules' import tables are pointed at
  PeerParty, so Windows' own code is never patched (`PEERPARTY_SWAP=inline` hooks
  kernelbase instead). A slot that another module already redirected keeps that
  redirect behind PeerParty's: mod loaders built on Unity Doorstop (BepInEx,
  MelonLoader) point UnityPlayer.dll's slot at themselves from their `DllMain`, before
  the hook loads, to catch the runtime's start-up lookups, and still get every lookup
  PeerParty doesn't answer, so the game's mods load.
- **Inline detours** (the vendored `retour` crate) for the few entry points that have to
  run PeerParty's code around the SDK's own: platform creation and ticks, callback
  dispatch, host lookups.
- **Packed modules** (an SDK DLL mapped with its code still compressed, its exports'
  first bytes all zero) unpack themselves in their `DllMain`. PeerParty doesn't unpack
  or decrypt anything: it waits until the module's own start-up has run, then hooks it
  like any other.
- **C++ interfaces** (Steam's, Galaxy's) are objects with vtables. PeerParty hands the
  game stand-in objects whose vtable runs PeerParty's code for the multiplayer methods
  and, for every other slot, a short stub that swaps in the real object and jumps to the
  real method, so the store's own code keeps answering everything else whatever the
  signature. Slot layouts per interface version are generated from the SDKs'
  interface headers (`tools/steam_vtables.py`, `tools/galaxy_vtables.py`) and carry
  method names and slot order only, no header text; a version without a known layout is
  handed out unwrapped.
- **Host lookups** (`crates/hooks/hook/src/net/dns.rs`): `getaddrinfo`, `GetAddrInfoW/ExA/ExW`,
  `gethostbyname`, `DnsQuery_A/W` and `DnsQueryEx` are hooked in the game. Hosts
  PeerParty stands in for resolve to a loopback address of the game's own process
  (127.80.x.y, the next free one if another process has it) or to the LAN copy that
  hosts a service; a DnsQuery gets an A record dnsapi itself made (no AAAA). Everything
  else resolves normally.
