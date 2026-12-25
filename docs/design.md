# PeerParty design

How PeerParty works: one LAN layer under the multiplayer SDKs a game already ships.
docs/usage.md covers using it; this file covers the architecture, each SDK layer, and
what is and isn't carried.

## Contents

- [The idea](#the-idea)
- [Starting a game](#starting-a-game)
- [Hooking](#hooking)
- [The LAN core](#the-lan-core-cratescorecore)
- [Front ends](#front-ends)
- [Trust for the local HTTPS service](#trust-for-the-local-https-service)
- [Official servers per service](#official-servers-per-service-crateshookshooksrcconfigmodesrs)
- [Internet play](#internet-play-cratescorecoresrcinet)
- [The overlay](#the-overlay-cratesapphostsrc-crateshookshook_videosrcvideo-crateshookshook_inputsrcinput)
- [Split screen](#split-screen-cratesapphostsrc-crateshookshook_videosrcvideo-crateshookshook_inputsrcinput-crateshookshook_savessrcsaves)
- [The app UI](#the-app-ui-cratesappshell_uisrcdesktop-cratesappappsrcui)
- [Updates](#updates-cratesappappsrcupdaters-cratesappsyssrcreleasers)
- [Windows Firewall](#windows-firewall-cratesappsyssrcfirewallrs)
- [What isn't carried](#what-isnt-carried)
- [Safety rails](#safety-rails)
- [Sources](#sources)

## The idea

A game is built against the API of a middleware SDK: `steam_api64.dll`,
`EOSSDK-Win64-Shipping.dll`, PlayFab's Party and multiplayer DLLs, `Galaxy64.dll`,
Photon's or Unity's client libraries. PeerParty starts the game with a small hook inside
it, waits for each known SDK module to load, and takes over that SDK's **multiplayer
calls only**:

1. **Multiplayer primitives** (identity, lobbies and sessions, presence and invites,
   P2P and sockets, voice, sign-in tokens) are answered by PeerParty's shared LAN core,
   between the copies of the game on the network.
2. **Everything else** (licence and DLC checks, entitlements, Steam's stats and
   achievements, Steam Input, the store's overlay) is **passed through** to the SDK the
   game loaded, unchanged, or fails as offline where the SDK would need the store's
   servers (EOS Ecom, and PlayFab's purchase, receipt, currency, grant, trade and
   inventory-change calls, and its Admin API); PlayFab's web API answers the rest of what
   it doesn't implement with an empty success, shaped as that call's result (its lists
   and maps empty rather than missing).
   In the answers that do go to the store's SDK, the one thing PeerParty
   touches is a player's own SteamID:
   where the game is shown a SteamID of its own for this PC, results that carry the real
   one (such as `ISteamApps::GetAppOwner`) are translated to it, so the game sees one
   consistent player. What the call concludes isn't changed.
3. **Online-only calls that would hang offline** fail fast with the SDK's own
   "no connection" result. Games already have an offline path for that result, and an
   instant failure beats a 30-second timeout. The first such call of each kind is
   logged as a `gap:` line.

Licence, DLC, entitlement and purchase queries go to the store's SDK or come back empty
or offline,
and PeerParty never changes game files. Sign-in, including the sign-in players do with
each other (Steam's auth tickets, a game server approving a player), is answered between
the copies (LEGAL.md).

```
game.exe
 ├─ steam_api64.dll / EOSSDK / PlayFab Party, Multiplayer, Core / Galaxy64   ◄─┐ hooks installed
 ├─ Photon and Unity Gaming Services hosts (host lookups, HTTPS)              ◄─┤ as each module
 ├─ ws2_32 / dnsapi host lookups                                              ◄─┘ loads
 │
 └─ peerparty_hook.dll  (loaded first by peerparty.exe)
      ├─ front ends:  Steam · EOS · PlayFab · Galaxy · Photon · UGS · Xbox Live · Discord ·
      │               and 31 extracted hook crates (`crates/hooks/hook_*/`)
      └─ LAN core:    identity · discovery · mesh · lobbies · presence · invites · channels · voice
                         │
                         └── TCP + UDP on the LAN, or an encrypted tunnel over the internet
```

### End-to-end architecture & lifecycle

One-hop map tracing cross-cutting flows from launcher to network (`app -> host -> vk_layer / hook_video -> hook -> core`):

```
[app] crates/app/app/   (UI, CLI, launch/inject, anti-cheat check, game root, env setup)
  │  spawn suspended + inject DLL (Win32) or Proton + PEERPARTY_VK_LAYER=1 (Linux)
  ▼
[host] crates/app/host/ (SessionHost, per-monitor compositor, input routing, session IPC)
  │  ├── IPC: named pipe (Win32) / Unix socket (Linux), JSON lines
  │  │        (`protocol/src/ipc.rs` <-> `hook/src/ipc.rs` <-> `host/src/session_ipc.rs`)
  │  ├── Frames (Win32): `hook_video` copies backbuffer -> shared textures + GPU fences
  │  │        (`protocol/src/frame_ring.rs` -> `gfx/src/gpu/`)
  │  └── Frames (Linux): `vk_layer` (`libpeerparty_vk_layer.so`) sends DMA-BUF fds over
  │           0600 Unix socket (`vk_proto/src/dmabuf.rs` -> `gfx/src/dmabuf.rs` / `vkblit/`)
  ▼
[hook_video / hook_input / hook_saves / hook_*] crates/hooks/hook_*/
  │  ffi_fn! boundary · DetourSlot · LastErrorGuard · traced::Mutex (LockLevel 1..8)
  │  overlay draw-in-frame, virtual/per-player input gating, save redirection, SDK stand-ins
  ▼
[hook] crates/hooks/hook/  (composition root: DllMain -> watch -> hub/DNS/HTTPS -> SDKs)
  │  registers `HookHost` (`hook_rt::host`), routes multiplayer calls to the shared engine
  ▼
[core] crates/core/core/   (identity, discovery/peer board, mesh, lobbies, presence, voice)
     ├── LAN: TCP reliable (acked/resumed) + UDP unreliable + peer relay
     └── Internet (`core/src/inet/`): DHT, UDP hole punch, encrypted tunnel, `redact.rs`,
         typed-IP forwarder (`core/src/fwd/` <-> `hook/src/net/ipfwd/`, `own.rs` sockets)
```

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

## The LAN core (`crates/core/core/`)

Every front end maps onto the same primitives, so the networking is written once and
has no game or SDK code in it.

| Primitive | Steam | EOS | PlayFab | Galaxy | Photon / UGS |
|---|---|---|---|---|---|
| Identity (name, stable id → per-SDK ids) | SteamID | ProductUserId / EpicAccountId | entity key | GalaxyID | user id / player id |
| Lobby (owner-authoritative attributes, members, member data, search) | lobbies, game servers | lobbies, sessions | Party networks, lobbies, tickets | lobbies | rooms, UGS lobbies |
| Presence and invites | friends, rich presence | friends, presence, invites | invitations | friends, rich presence | — |
| Channels (reliable ordered, reliable unordered, unreliable) | P2P, networking sockets | P2P | endpoints | P2P | relay traffic |
| Voice rooms | — | RTC rooms | Party chat | — | — |

- **Identity.** Each copy takes an identity slot in `%LOCALAPPDATA%\peerparty\identity`,
  so two copies of one game on one PC are two players (slots are held per game: the
  player is the same player in two different games at once, and the overlay tells a
  copy on a later slot that it is another player). A slot is an Ed25519 key, and the player's id
  is 128 bits of its hash (`crates/core/core/src/id.rs`): every way of connecting (the mesh's hello
  on the LAN and inside a tunnel, a room's and a public session's handshake) has the key
  sign for the connection, so an id can't be used by anyone but its player. The first copy of a Steam game is shown a
  SteamID of its own for this PC unless Valve's Steam client runs it (saves keyed by
  SteamID start, when the new id has none, from a copy of the save of an earlier
  PeerParty id kept in `slot-N.previous`, else the newest neighbouring PeerParty save,
  else steam_api's; `crates/hooks/hook_saves/src/saves/mod.rs`); a later copy gets a LAN one. Its saves are
  its own (**Players' saves**, below).
- **Players' saves** (`crates/core/protocol/src/saves.rs`, `crates/hooks/hook_saves/src/saves/`, `crates/app/scan/src/saves/`).
  Player 1 keeps the real folders, registry and Steam Cloud. Players 2–16 each have a
  folder of their own, `%LOCALAPPDATA%\peerparty\saves\<game>-<hash>\player-N`, and the
  hook sends their game there from its first file call (PeerParty says which player a
  copy is: `PEERPARTY_PLAYER_SLOT`). A path falls in a zone (`classify`): Windows' data
  folders (`AppData\LocalLow`, `Local`, `Roaming`, Documents, Saved Games) below the
  folders every program shares (drivers' shader caches, Windows', stores', PeerParty's:
  `EXCLUDED`), Steam's `userdata\<account>\<app>`, folders named for the game
  (`PEERPARTY_SAVE_PATHS`), and the game's own folder. In the data folders the player's
  folder is all there is: nothing of player 1's is read, so two copies never open one
  file. The game's own folder is read through until written: a write copies the file
  in first, a delete is noted (`whiteouts.txt`), folders named for saves aren't read
  through, and the game's files are never written. kernelbase's file calls are hooked
  (`CreateFile*`, attributes, listings, directories, delete, move, replace, copy
  including `CopyFile2`, hard links, handle renames through `SetFileInformationByHandle`,
  and the profile `.ini` calls), and the registry's key calls: a game's
  `HKCU\Software\<vendor>` keys (Unity's PlayerPrefs) are under
  `HKCU\Software\PeerParty\Saves\<game>\pN`, except a key only read that player 1's game
  never writes (an installer's), which reads through. `ISteamRemoteStorage` is answered
  from the player's `steam-remote` folder (`crates/hooks/hook_steam/src/steam/remote.rs`). Player 1's copy
  notes where its game writes (`discovered.txt`); PeerParty's save manager uses that
  to copy, swap, reset and restore any player's saves (ids in names renamed to the other
  player's, the replaced saves backed up first, five backups kept), and copies player
  1's to a new player before the game starts when asked ("Start new players from Player
  1's saves", `--copy-saves`); a game folder it doesn't know yet the hook copies the
  first time the game uses it. `PEERPARTY_SEPARATE_SAVES=0` shares player 1's.
- **Discovery** (`crates/core/core/src/mesh/mod.rs`): UDP broadcast beacons carrying the game key (the
  exe's name, or `PEERPARTY_GAME`), plus a peer board under `%LOCALAPPDATA%\peerparty\
  peers` so copies on one PC find each other with no network at all. Extra beacon
  targets (`PEERPARTY_PEERS`) cover VPNs and networks broadcast doesn't cross.
- **Mesh.** One TCP connection per peer for reliable data, with keepalive and a capped
  send queue, plus a UDP socket for unreliable data once the peer answers a UDP probe.
- **Dropped connections** (`crates/core/core/src/link.rs`): a peer whose connection drops keeps its
  place for 10 s: it stays in its lobbies and channels, and what is sent to it is kept.
  Each reliable message of a peer's session carries its number, and each side keeps
  what the other hasn't acknowledged (up to 4 MiB). The receiver goes by the numbers: a
  message it already has is dropped, and messages lost on one connection while another
  carried later ones (a duplicate connection retired when both sides dialed at once,
  then cut) are asked for again, so nothing arrives twice or goes missing. When the peer
  is back, on any path, both sides exchange where they stand and make the same call:
  pick up where they left, each sending again what the other missed, so the game sees
  nothing; or, after a restart or a gap longer than what was kept, a leave and a fresh
  join. What came before that call waits and is delivered first, and anything another
  of the peer's connections brings meanwhile queues behind it. Not back in time, it
  leaves. A copy that quits, switches internet play off or
  blocks a player says goodbye and leaves at once. Before this, a break between a lobby
  member and the owner split the lobby: the member promoted a new owner, the owner
  dropped the member.
- **Connections through another player** (`crates/core/core/src/lan/relay.rs`): when only the link
  between two players breaks (a member and its lobby's owner) while both still reach a
  third in a lobby with them, their meshes connect again through that player. The two
  ends trade X25519 halves, each signed with its player's key, and seal every chunk with
  ChaCha20-Poly1305 under the key they agree on, numbered each way: the player carrying
  it sees only sizes, and can neither read the connection nor pass as either end. The
  hellos and proofs run end to end, and the session picks up where it left. Either end
  may start it (the higher id waits 1.5 s; when both start, the lower id's offer wins),
  and an offer names the connection its sender lost, so an end that hadn't noticed the
  break drops that connection then, and a replayed offer changes nothing. It ranks below
  every direct path, so the direct link takes over once it mends. When nobody can carry
  it, a member that lost the owner asks the members it still reaches, which pass the
  question on to the owner; if the owner answers, only that member's link broke and it
  is out of the lobby (the owner has dropped it), else the election goes ahead 3 s later
  than it used to.
- **Lobbies** (`crates/core/core/src/lobby.rs`, `crates/core/core/src/lan/mod.rs`): owned by their creator's copy,
  changes sent as snapshots, the owner handed over when it leaves. A join can carry a
  secret (a lobby's password) that the owner's front end checks, so what only the owner
  may decide isn't left to the joiner's copy. Searches run on every
  peer and complete when each has answered or after a timeout. Ownership is signed: the
  creator makes a key pair for the lobby, every snapshot, search result and join answer
  carries the owner's claim signed with it, and only members get the secret half, so
  whoever owns the lobby next can sign. A copy that has a lobby's key (from a search
  result, an invite, being in it) takes word of that lobby only under that key, so
  nobody outside it can answer for it or take it over. A join by bare id, with no key
  in hand yet, asks every player and every player answers (the owner signed, the rest
  "not mine"). It is settled once all have answered, or 3 s after the first signed
  answer: LAN and room players' answers count over public players', and if the answers
  that count name different lobby keys the join is refused, and every player that let
  us in is told we aren't coming. So a LAN player can stop a bare-id join, but not
  redirect it.
- **Presence and invites:** each copy publishes key/value presence. An invite is a
  connect string and an optional lobby; it waits for the player in the overlay unless
  auto-accept is on, or the overlay is off (nothing could answer it there; a public
  player's still waits), and is then delivered through whichever SDK event the game
  listens for.
- **Wire protocol** (`crates/core/core/src/wire.rs`): versioned messages; anything from an untrusted
  peer is size-, rate- and count-bounded before use.

## Front ends

### Steamworks (`crates/hooks/hook_steam/src/steam/`)

- In a game started through PeerParty, `SteamInternal_CreateInterface`, `SteamInternal_FindOrCreateUserInterface`,
  `SteamInternal_FindOrCreateGameServerInterface` and the old `SteamFriends()`-style
  accessors hand out stand-ins, as do the interfaces `ISteamClient` returns.
- The flat API (Steamworks.NET, Facepunch and other wrappers) is swapped by name. Its
  accessors (`SteamAPI_SteamUser_v023` and the rest) hand out the stand-ins too, and
  each flat `SteamAPI_ISteam*` function calls the stand-in's own method, as Valve's flat
  functions do (in 32-bit games through a trampoline from the flat function's cdecl to
  the method's thiscall); the few that return a SteamID get small adapters, since the C++
  method returns it through a hidden pointer and the flat function as a number, and so
  do ISteamNetworkingUtils's inline helpers (`SetGlobalCallback_*`,
  `SetGlobalConfigValue*`), which are one `SetConfigValue` call on the stand-in. A
  steam_api from before the flat API (it exports only the accessors) is reached through
  the real objects' own methods.
- Carried: ISteamMatchmaking (lobbies with every comparison Steam's filters have, data,
  member data, chat, owner changes), ISteamNetworking (legacy P2P), ISteamNetworkingSockets,
  ISteamNetworkingMessages and the relay / ping parts of ISteamNetworkingUtils, ISteamFriends
  (LAN players as friends, rich presence, invites and Join), ISteamUser's SteamID, logged-on
  state and auth tickets between LAN players, game servers (ISteamGameServer, its own
  networking and auth) and the server browser (ISteamMatchmakingServers; its secure
  (VAC), app id and white / black list filters don't apply to LAN servers and are
  ignored).
- Callbacks and call results reach the game through its own dispatch: registered
  `CCallbackBase` / `CCallResult` objects after `SteamAPI_RunCallbacks`, or the
  ManualDispatch queue. A steam_api that folded its `RunCallbacks` exports into one body
  gets that body hooked as the dispatch (it is one, whichever name is called); a dispatch
  export whose code has no hook is taken by name instead (`dispatch_swap`), so callbacks
  still go out after steam_api's own. PeerParty's `SteamAPICall_t` handles come from a reserved range;
  a game that polls them (ISteamUtils's `IsAPICallCompleted` / `GetAPICallResult`) gets
  them from ISteamUtils's stand-in.
- Not carried: anything that needs Valve's relay network (Valve-hosted dedicated
  servers, FakeIP).
- **A SteamID of its own for each PC** (`crates/hooks/hook_steam/src/steam/lan/mod.rs` `my_steam_id`, `crates/hooks/hook_steam/src/steam/own.rs`,
  `crates/hooks/hook_saves/src/saves/mod.rs`). A steam_api that gives every player the same SteamID (one account set up
  the same way on every PC) would have each game take the other player for itself (no
  lobby owner to join, packets looped back), and games also use their own SteamID or
  account id in ways PeerParty can't see (seating players by it). So the first copy's
  game is shown PeerParty's LAN SteamID for this PC (instance 1, account id above every real one, from its LAN
  identity with the top bit set, so never a real account's) through every way it can
  ask (`GetSteamID` on the C++ interface, the flat API and the old accessors, lobby
  members, P2P identities): every PC's game sees a different SteamID and
  account id. `PEERPARTY_MODE_STEAMID` (PeerParty's "Steam player ID", global or per
  game): `auto` (default) does this unless Valve's steamclient (one with a steam.exe
  beside it) is in the game, `lan` always, `official` never.
  - **One SteamID for the game** (`crates/hooks/hook_steam/src/steam/own.rs`). steam_api still knows the player by
    its own SteamID, so what crosses between them is mapped: SteamIDs PeerParty passes
    on (the friends functions) and the flat functions that take one (`ISteamUserStats`'
    per-user stats, achievements and leaderboard entries for users, `ISteamUGC`'s
    per-user query) get steam_api's for ours; every callback and call result steam_api
    delivers, through `ManualDispatch_GetNextCallback`, `GetAPICallResult` or classic
    dispatch, has steam_api's SteamID swapped for ours wherever its 8 bytes appear, as
    do `ISteamApps::GetAppOwner` and a downloaded leaderboard entry's user. Classic
    dispatch calls the game's `CCallbackBase` objects directly, so each registered one
    gets a copy of its class's vtable whose two `Run` slots swap first (the RTTI pointer
    and every other slot kept). A native game calling `ISteamUserStats`, `ISteamApps` or
    `ISteamUGC` through their C++ interfaces gets the same: those are stand-ins whose
    methods map the id and call the real object's (GetUserStat's two overloads, one slot
    each, are told apart as `GetUserStat~3@0` and `@1`). `PEERPARTY_SKIP=steamown` turns
    the mapping off.
  - **Saves** (`crates/hooks/hook_saves/src/saves/mod.rs`). Saves a game keys by SteamID are new ones under the new id.
    The first time the game touches a path holding the new SteamID, account id or hex
    SteamID as a path component or delimited file name token, the same path under
    steam_api's id is copied to it, once ever (only while nothing exists under the new
    name), through a temporary name so a copy cut short never passes for a finished one;
    over 1 GB it isn't copied. The original is only read: playing without PeerParty
    carries on from it, and a game that rejects the copy (a save naming its owner inside)
    can only lose the copy. The file hooks (kernelbase's `CreateFileW/A`, `CreateFile2`,
    `GetFileAttributes(Ex)W/A`, `FindFirstFileExW/A`, `CreateDirectoryW/A`) only look at
    the path, and are armed only once a game is shown a SteamID of its own.
    `PEERPARTY_STEAM_SAVES=0` (PeerParty's "Start from the game's existing saves" off)
    leaves the new saves empty. An id fused into a longer token (`save12345.dat`) or one
    in the registry isn't matched: that game starts afresh. Device paths (`\\.\...`, a
    named pipe), the temp folder and Steam's own folder for an account are never copied;
    under `userdata\<account>` only the game's own `<app id>` folder is.
- **Clashing SteamIDs** (`crates/hooks/hook_steam/src/steam/ids.rs`).
  With the game's SteamID kept (`official`, a game Steam runs, or a player on an older
  PeerParty), players who share one are told apart by how they see *each other*:
  - Each copy publishes the SteamID its game uses (`peerparty:steamid_game`) and the one
    it goes by on the network (`peerparty:steamid`). A copy that finds another player
    whose game uses its SteamID goes by its LAN SteamID (instance 1, account above every real one, from its LAN id,
    never a real account's) on the network from then on, logs a `SteamID clash` line and
    republishes. Both sides do this, so a third copy shows each of them under its own
    LAN SteamID; real, non-clashing SteamIDs pass through unchanged.
  - A player whose game uses our SteamID is shown to our game under an ordered SteamID:
    ours with an account id below ours if their LAN id sorts before ours, above it
    otherwise (account ids stay >= 0x100 where there's room). Every copy then has the
    players in one order of SteamID and account id (with LAN SteamIDs, accounts >=
    0x78000000, each game came first on its own screen). Each copy shows the others
    its own way, so packets carry network SteamIDs: what our game shows a player as goes
    out as the SteamID they go by, and a player's network SteamID comes in as what we
    show them as.
  - Players told under our SteamID, or two players told under one SteamID (copies from
    before this, which only publish `peerparty:steamid`), are shown here under their LAN
    SteamIDs. Shown SteamIDs are sticky, since the game may have kept them.
  - Games put SteamIDs in their own packets (host ids, player lists). While a clash is
    on, the 8-byte little-endian SteamID and its 17-digit decimal form are swapped in
    place, same size, in ISteamNetworking, ISteamNetworkingSockets/Messages and lobby
    chat messages, and in lobby data, member data and rich presence read from a player:
    a clashing sender's own SteamID becomes the one it's shown as, and our network
    SteamID becomes our game's own. Copies from before this get the reverse on the way
    out. Without a clash nothing is touched. SteamIDs are swapped as 8 bytes either way
    round (games with their own stream code often write big-endian) and as decimal text
    in UTF-8 or UTF-16LE (C# strings). In packets (not text) the 32-bit account id, a
    SteamID's low half, is swapped too as 4 bytes either way round: games with their own
    netcode may name players by it, but only with `PEERPARTY_STEAM_ACCOUNTS=1`: a
    shared account id is usually small and as 4 bytes turns up in ordinary game data,
    which swapping would corrupt (account ids under 0x100 are never swapped). Not swapped: account ids in text, SteamIDs in other encodings
    (varints, hex text), and lobby data an owner writes for older copies (it's shared,
    so it can't be swapped per reader). `PEERPARTY_STEAM_DUMP=1` logs game packets,
    lobby chat and lobby data in hex with every SteamID or account id found in them and
    its encoding, and what `GetLobbyMemberByIndex`/`GetLobbyOwner` answered (on change),
    to see how a game that still mixes players up names or orders them.
  - Steam's Web API (`crates/hooks/hook_steam/src/steam/web.rs`): `api.steampowered.com` resolves to the local
    HTTPS service in Unity games whose Steam is PeerParty's. `ISteamWebAPIUtil/GetServerInfo`,
    which some games poll every few seconds to see Steam is up (and leave the match on
    the first miss), is answered there with the server time as Steam writes it; any
    other request is passed on unchanged to the real host (`crates/hooks/hook/src/https/client.rs`
    `pass_on`), a 503 when it can't be reached. Not Unity: left alone, since a game
    with its own TLS roots wouldn't trust the certificate (`PEERPARTY_STEAM_WEB=1`
    overrides).
  - The other services mint per-player ids from the LAN id (EOS ProductUserIds, PlayFab
    entities, UGS player ids, Galaxy ids), so they can't clash unless a PeerParty
    identity folder is cloned between PCs. Xbox Live lists a player under a stand-in XUID
    when they publish ours or one another LAN player also publishes (two copies on one
    Xbox account), and logs an `XUID clash` line.

### Epic Online Services (`crates/hooks/hook_eos/src/eos/`)

- EOS is a flat C API with versioned option structs. Option structs are read field by
  field behind `ApiVersion` cutoffs, so any SDK version works; output structs are written
  at the newest layout and read as a prefix by older games. x86 works too.
- The game's EOS SDK stays loaded for the platform, logging and helpers; the multiplayer
  functions are swapped by name. Completions are queued and fired from the game's
  `EOS_Platform_Tick`.
- Carried: Connect and Auth sign-in with a LAN identity, UserInfo, Friends, Lobby (with
  search, details, modification and the lobby's RTC room), Sessions, Presence, P2P, UI join
  events, custom invites and request to join, RTC voice and data, Title and Player Data
  Storage on disk, Xbox Live external-account mapping for GDK games.
- Every other function that could see a PeerParty id fails fast by its shape (async:
  `EOS_NoConnection` on the next tick; notify: an id that never fires; copy:
  `EOS_NotFound`; counts: 0). `tools/eos_table.py` classifies every export from the SDK
  headers into `crates/hooks/hook_eos/src/eos/table.rs`. Ecom (ownership), Achievements, Stats and
  Leaderboards are deliberately left that way.

### PlayFab (`crates/hooks/hook_playfab/src/playfab/`)

- **Party:** every `Party*` export of the game's Party DLL is PeerParty's; the real
  library never starts. A network is a LAN lobby, endpoints are its members, messages
  ride LAN channels, and state changes are handed out through
  `PartyStartProcessingStateChanges` in the documented order. Chat controls, text chat
  and voice chat ride the network's voice room, with Party's permission rules. Who
  gets in is the network owner's copy's call: a user authenticates with one of the
  network's invitations (with their entity lists), checked there, and a member it
  hasn't let in is shown to nobody and dropped after a minute. An invitation's creator
  may revoke it (`PartyNetworkRevokeInvitation`), anyone in may revoke one made
  revocable by anyone, and every copy tells its game when an invitation it holds is
  gone (revoked, or its creator left).
  `PartyXboxLive.dll` (GDK builds) is answered on the LAN too; its chat permissions
  follow what the real Xbox Live privacy service said (below).
- **Lobby & Matchmaking:** every `PF*` export of `PlayFabMultiplayerWin.dll` /
  `PlayFabMultiplayer.dll` is PeerParty's. Lobbies are LAN lobbies with PlayFab's filter
  and sort strings evaluated locally; matchmaking tickets pair the mutually oldest
  compatible tickets.
- **Unified SDK (v2):** PeerParty detects Unified SDK v2 binaries (via `PlayFabCore.dll`
  imports and `*WithEntityHandle(s)` exports) alongside Standalone v1 binaries: v2's
  struct-based `PartyInitialize` and `PFMultiplayerInitialize`, 3-argument
  `PartyCreateLocalUser(handle, entityHandle, out)`, and all `*WithEntityHandle(s)` lobby
  and matchmaking entry points resolve `PFEntityHandle`s through `PlayFabCore.dll`'s
  `PFEntityGetEntityKeySize`/`PFEntityGetEntityKey` exports, and `PlayFabServices.dll` /
  `PlayFabGameSave.dll` are recognized alongside `PlayFabCore.dll`.
- **Web API:** lookups of `<title>.playfabapi.com` resolve to the game process's own
  loopback address, where PeerParty answers HTTPS with PlayFab's JSON shapes: sign-in,
  entity tokens, profiles, statistics and user data kept on disk, lobbies, matchmaking,
  and empty title data, CloudScript and catalog answers. A call with no stand-in answers
  with its result as a title with nothing set up has it: the lists and maps a game reads
  from it come back empty, not missing (a table of PlayFab's calls, else for a `Get`,
  `List`, `Find` or `Search` call the plural nouns in its name), since a game that loops
  over a missing list can crash. PlayFab's C SDK (PlayFabCore) uses the same service
  through its own HTTP stack.

### Discord Game SDK & Social SDK (`crates/hooks/hook/src/discord.rs`, `crates/hooks/hook_discord/`)

- **Discord Game SDK** (`discord_game_sdk.dll`): `DiscordCreate` (SDK v2 and v3) hands
  out a stand-in `IDiscordCore` whose managers back the current user, relationships, rich
  presence, activity invites and joins, lobbies (metadata, members, search, and lobby P2P
  messaging), direct peer networking, overlay toggle callbacks, local file storage, and
  achievements over PeerParty's LAN mesh. `IDiscordStoreManager` answers as offline (no
  SKUs or entitlements unlocked).
- **Discord Social SDK** (`discord_partner_sdk.dll`): detected by `Discord_RunCallbacks`
  and `Discord_Client_Init` / `Discord_Client_Connect`, and wired through export-name
  swap (`sys::swap`) while reusing the DLL's own `Discord_Alloc` / `Discord_Free` for
  allocated strings and spans. Backs `Discord_Client` auth/provisional accounts, LAN
  friends/relationships, rich presence and activity invites, secret-based lobbies with
  metadata, lobby and direct messaging over LAN channels, and local voice call state.

### GOG Galaxy (`crates/hooks/hook/src/galaxy.rs`, `crates/hooks/hook_galaxy/`)

- `galaxy::api::User()`, `Friends()`, `Matchmaking()`, `Networking()` and the listener
  registrar hand out stand-ins; `ProcessData()` runs PeerParty's listener calls after
  the real one. The DLL's file version picks the vtable layout (every SDK from 1.57 on),
  checked against the DLL's own vtables through MSVC RTTI. An older SDK's shape of a
  method (before per-call listeners, a user argument or a savegame type) is answered as
  the newest one, its results going to the global listeners; a listener whose callback
  had fewer arguments then is called with that many.
- Carried: sign-in, user data, friends, persona names, rich presence, invites, lobbies,
  P2P, chat, stats and achievements on disk, storage and cloud saves on disk, tokens.
  IApps (DLC) stays with Galaxy. Game servers aren't carried.

### Photon (`crates/hooks/hook_photon/src/photon/`)

- Photon Cloud's hosts resolve to one copy on the LAN, which runs Photon's name, master
  and game servers inside its game process (UDP, TCP and WebSocket). The first copy to
  look Photon up hosts unless a LAN peer already does.
- The other copies reach those servers at the host's stand-in address, through the
  typed-IP forwarder over their PeerParty connection, so the host's firewall never has
  to let them in (a network set to Public still works). A game's connected UDP socket
  is connected to the forwarder's local socket for that peer and port.
- The protocol layer (ENet, GpBinary 1.6 and 1.8, the key exchange and payload
  encryption, the server handlers) is ported from Luxon and Luxon Server (BSD-3-Clause,
  `crates/hooks/hook_photon/src/photon/LICENSE-Luxon`). On top: Photon Chat, SQL lobby filters, inactive
  players and rejoin, Bolt's relay events, and stand-ins for Fusion's room plugin in
  Host, Server, Client and Shared modes.
- Secure WebSockets (Realtime v5's default sign-in, `wss://ns.photonengine.io:443`, and
  the older 19093/19090/19091): a connection to the address a Photon lookup was given,
  on those ports, is sent to the local HTTPS server, whose certificate also names
  Photon's domains; the upgrade and the frames after it go on unchanged to the plain
  WebSocket server (`crates/hooks/hook_photon/src/photon/wss.rs`). AuthOnce's expected protocol then picks the master
  server address's protocol (UDP for Realtime v5's default settings).
- Not carried: datagram encryption, server plugins and webhooks.
  The local server issues its own session tokens; a title's custom-authentication
  webhook isn't called, and every client is accepted.

### Unity Gaming Services (`crates/hooks/hook_ugs/src/ugs/`)

- For games that ship Unity's Lobby, Relay or Multiplayer SDK: Authentication, Lobby
  (with Wire events over a WebSocket), Relay, Cloud Save and Remote Config are answered by
  the same local HTTPS service. A locked lobby and a lobby's password are checked by the
  host's copy; the password's hash is kept for members only. A private lobby is
  unlisted: the host's copy answers only a search for its id or its exact code, so no
  query (a modified copy's either) lists it, and anyone with the code still joins. A relay allocation makes
  the host's copy the relay, which
  speaks Unity Transport's relay protocol, plain or inside DTLS with a pre-shared key.
- Each allocation has a random key that only the relay and its player know: a joiner's
  copy asks the code's host for its allocation over the core's channel to that player.
  A Bind must carry Unity Transport's HMAC with the key, and a copied Bind moves
  nothing. DTLS asks for a cookie before keeping anything for an address, and drops
  replayed records.
- Vivox (`crates/hooks/hook_voice/src/voice/vivox/mod.rs`): a game whose Unity sign-in is PeerParty's hands Vivox a
  token its servers refuse, so the Vivox core SDK's C API (vivoxsdk.dll, under Unity's
  VivoxNative.dll) is answered instead, on the LAN voice rooms EOS and PlayFab Party use.
  The real SDK is never initialized. Players appear with the account URIs Unity's
  package builds, so the game's participant lists match its players; in positional
  channels each speaker is turned down by distance with the channel's fade model and
  placed left or right of where the listener faces (`crates/hooks/hook_voice/src/voice/mod.rs` mixes in stereo; the far
  side goes down to a quarter, never silent). Device lists and choices are Windows'
  own endpoints (`crates/hooks/hook_voice/src/voice/endpoints.rs`), shared with EOS and PlayFab Party: one choice
  each way per process, as the SDKs have, and a device that goes away falls back to
  the communications default until it's back.
- QoS and Matchmaker are left alone.

### RallyHere (`crates/hooks/hook_rallyhere/src/rallyhere/`)

- For games whose sign-in, sessions and notifications use RallyHere's web API over HTTPS.
  Each title's API host comes from its configuration (`PEERPARTY_RALLYHERE_HOSTS` or the
  game's config.json), never from code, and lookups of those hosts resolve to the local HTTPS
  service. The game's libcurl pins PeerParty's key for them (`crates/hooks/hook/src/curl/tls.rs`), so the certificate
  needs no names. The layer is on only when hosts are known.
- Identity: sign-in always succeeds, whatever grant the game asks for, as this copy's player.
  The player's uuid derives from the LAN PeerId, so every copy computes the same one. Tokens
  are unsigned JWT-like strings that PeerParty issued and remembers; a bearer token it didn't
  issue gets 401, and other authorization (a login's client credentials) passes.
- Services that stay local: server time, key-values (with ETags), events, friends (the LAN's
  players), presence, matches (the last 50, kept in `matches.json`), recently played,
  performance stats, and developer files (checked like the service, 1 MiB each, then
  dropped: a game sends a performance summary per match that nobody reads here).
- Inventory (`inventory.rs`, one entry point; every inventory route is answered there): reads empty,
  entitlement processing completes with nothing granted, orders are empty, and store writes
  are refused and logged.
- Sessions are LAN lobbies (the `rallyhere.session` namespace). Creating one takes a session
  type that the config's templates name; the session's JSON, players, browser, short codes,
  actions and regions follow the API, and ETags come from the lobby's state. Every member's
  copy hears each change as a notification. Everything a public-session player sends is
  bounded and covered by fuzz tests.
- Notifications: a queue of 50 per player (the oldest dropped), and the long-poll answers at
  once when newer ones exist, else waits on a condition variable until its deadline (30 s by
  default, 900 s at most). At most four polls wait per player; a fifth is answered at once.
- Player-hosted instances (`instance.rs`): the instance lives on the lobby, visible to its
  members. The host's `ip:port` connection strings are rewritten for each other copy to an
  address that reaches the host from there (its LAN address, or the typed-IP forwarder for
  internet play). Other strings, such as EOS's, pass unchanged. Addresses never reach a log
  unredacted. The config's instance defaults are applied when an instance is rendered, and
  nothing is stored. A public session's players take a RallyHere session's lobby values
  of 10,000 bytes at most (that layer's own cap, asked of core only while the layer is
  on; every other lobby stays at 1,000, core's cap on what strangers send), so while a
  copy plays public sessions an instance longer than that, counting the stand-ins written
  over its addresses, is refused (413 and
  a log line) rather than reaching them as none. It isn't split in parts: each part would
  be checked for addresses alone, and one cut in two would get through.
- Title data (templates, key-values, regions, instance defaults): one file per resource in
  the game's `config\` folder, in a folder named after the API that answers it
  (`config\session\template.json`, ...), else the same file under `harvested\`, which only
  official mode writes (see usage.md). Official mode runs no stand-in: the game talks to the
  real service and the curl hooks copy its title data (`harvest.rs`).
- Platform sessions (`platform.rs`): a RallyHere session can be linked to a platform session
  id, such as a Steam lobby id from PeerParty's Steam layer, so a lookup of that id finds it;
  linked sessions are listed among the other lobbies.
- Any other route gets RallyHere's error envelope (`not_implemented`, 404) and a `gap:` line.
  Session voice goes through Epic (`voip.rs`: a room name shared by the session's members and
  the caller's ProductUserId, served by the EOS layer's LAN voice rooms). Matchmaking tickets
  and other voice are not carried.

### Xbox Live (`crates/hooks/hook_xboxlive/`, `crates/hooks/hook/src/xboxlive.rs`)

- For Microsoft Store (GDK) games: social, profile, presence, privacy, Multiplayer Session
  Directory (`sessiondirectory.xboxlive.com`, MPSD Contract 107 sessions, handles and
  queries on LAN lobbies), Real-Time Activity (`wss://rta.xboxlive.com/connect`,
  `rta.xboxlive.com.V2` subscriptions and MPSD shoulder taps), and Multiplayer Activity
  (`multiplayeractivity.xboxlive.com` activities and invites on LAN presence) are answered
  from the LAN, and the Xbox invite screens open PeerParty's overlay. Everything else on
  Xbox Live (achievements, stats, title storage) resolves normally.
- Privacy requests also go on, unchanged and as the game signed them, to the real
  privacy service (`real.rs`, its own TLS client that checks the real certificate), and
  the stricter answer wins: the player's real block and mute lists and the account's
  limits (a child account's settings) apply to LAN players too, and to PlayFab Party
  chat through `PartyXboxLive.dll`. Offline or signed out, the LAN's answers stand
  alone. `PEERPARTY_XBL_REAL=0` turns it off.

### Demonware (`crates/hooks/hook_demonware/src/demonware/`)

- Activision's online service, statically linked into the game. Lookups of
  `*.demonware.net` resolve to PeerParty's own address in a game started through it.
- Sign-in (auth3, JSON over HTTPS) is answered by the local HTTPS service; the lobby
  service (TCP 3074) does Demonware's handshake and encrypted calls, answers server time
  and matchmaking, and logs every other call; Demonware's address check (UDP 3074)
  reports the LAN address. Sessions a copy hosts reach the other copies through LAN
  presence, so the game's matchmaking search and find-by-player see them.
- The game's Steam encrypted app ticket is PeerParty's while Demonware is answered
  locally, carrying the data the game put in it.
- libcurl over SChannel validates certificates automatically, outside the crypt32 hook;
  for Demonware's names only, such a client gets a manually validated twin of its
  credential, which then trusts PeerParty's certificate like every other client does.
- Players in one Demonware session count as together in the overlay even when the game
  put them in different Steam lobbies (it makes one per player who joins).
- `PEERPARTY_DEMONWARE=0` or `PEERPARTY_SKIP=demonware` turns it off. Written from the
  wire format only: an open-source community client was read for protocol facts, and
  none of its code is used.

### EA Blaze / DirtySDK (`crates/hooks/hook_blaze/src/blaze/`)

- EA's multiplayer backend and DirtySDK networking stack. Lookups of Blaze Redirector,
  GOS/Blaze game server, DirtySDK QoS, and Demangler hosts (`gosredirector.ea.com`,
  `*.gos.ea.com` excluding `reports.tools.gos.ea.com`, `*.blaze.ea.com`,
  `*.blazefire.ea.com`, `demangler.ea.com`, `*.qos.ea.com`) resolve to PeerParty's
  loopback address. Account, sign-in, and store hosts (`accounts.ea.com`, `signin.ea.com`,
  `gateway.ea.com`, `origin.com`) are never intercepted.
- Redirector (TCP 42127 TLS/cleartext and HTTPS 443 / 42230 / 44125) points clients to
  the local Fire2/TDF main server, which handles `Util`, `Authentication`, `UserSessions`,
  `GameManager` (backed by PeerParty's LAN engine in `blaze.game`), `Messaging` (`blaze:msg`),
  and `Association` friends. DirtySDK QoS HTTP XML endpoints and UDP latency/bandwidth
  probes report Open NAT on the LAN.
- Entitlement and unlock calls (`listUserEntitlements2`, ByteVault unlocks) strictly
  return empty lists (`LEGAL.md`).
- `PEERPARTY_BLAZE=0`, `PEERPARTY_MODE_BLAZE=official`, or `PEERPARTY_SKIP=blaze` turns it
  off; `PEERPARTY_BLAZE_TRACE=1` logs RPC traffic.

### Ubisoft Connect / Quazal / Storm (`crates/hooks/hook_ubisoft/src/ubisoft/`)

- Ubisoft multiplayer services, Quazal / Rendez-Vous (PRUDP V0/V1 + RMC + DDL), and Storm
  NAT/P2P helpers. Lookups of Ubisoft multiplayer, OnlineConfigService, Quazal, and Storm
  hosts (`public-ubiservices.ubi.com`, `*.ubiservices.ubi.com`, `onlineconfigservice.ubi.com`,
  `orbitservice.ubi.com`, `gconnect.ubi.com`, `gsconnect.ubisoft.com`, `*.quazal.net`,
  `*.quazal.ubi.com`, `*.rdv.ubi.com`, `*.storm.ubi.com`, `*.nat.ubi.com`,
  `*.matchmaking.ubi.com`) resolve to PeerParty's loopback address. Account, login,
  launcher, store, DRM, and telemetry hosts (`connect.ubisoft.com`, `account.ubisoft.com`,
  `accounts.ubisoft.com`, `store.ubisoft.com`, `store.ubi.com`, `uplay.ubi.com`,
  `dmx.upc.ubisoft.com`, `ubisoftconnect.com`, `telemetry.ubi.com`) are never intercepted.
- OnlineConfigService points clients to the local Quazal Auth UDP server (`21035`) and
  Secure UDP server (`21036`), which handle `TicketGranting`, `SecureConnection`,
  `NATTraversal`, `GameSession` / `MatchMaking` (backed by PeerParty's LAN engine in
  `ubisoft.session`), `Privileges` (basic online multiplayer only), and
  `UbiAccountManagement`. Storm REST and UDP NAT/Echo (`21037`) share the same LAN session
  store and report Open NAT.
- The first Quazal games on PC (PRUDP V0 on stream `OldRVSec`) are served apart, in
  `quazal_classic.rs`: a compression byte and per-packet RC4, packets signed for the side they
  go to, two users on one socket, and a login ticket sealed with the user's key. The one
  privilege they are given is to play online.
- Some of them ask `gconnect.ubi.com:3074` (GameConnect, `gameconnect.rs`) for their servers
  first, and find online matches with Agora, Ubisoft's layer over Demonware's lobby (`agora/`,
  no relation to the Agora RTC voice SDK): a sign-in on TCP 3081 and the lobby on TCP 3105, both
  on this copy's loopback address. Matches are shared through LAN presence, private ones never,
  without the host's addresses. The game checks that Ubisoft signed the sign-in's certificate;
  `crates/hooks/hook/src/ubisoft/agora_trust.rs` has that check, in memory, take PeerParty's certificate and
  no other. Leaderboards are empty.
- Store, purchase, checkout, wallet, and subscription routes strictly return `403 Forbidden`,
  and entitlement, inventory, ownership, reward, and unlock routes return empty lists
  (`LEGAL.md`).
- `PEERPARTY_UBISOFT=0`, `PEERPARTY_MODE_UBISOFT=official`, or `PEERPARTY_SKIP=ubisoft`
  turns it off; `PEERPARTY_UBISOFT_TRACE=1` logs HTTP and RMC traffic.

### GameSpy (`crates/hooks/hook_gamespy/src/gamespy/`)

- Classic GameSpy multiplayer services (QR2/QR1, Master Server Browser V2 `enctypex` and
  V1, GPCM presence & buddies, GPSP search, GameStats, NAT Negotiation, and MOTD/Sake
  HTTP). Lookups of GameSpy multiplayer hosts (`*.gamespy.com`, `*.gamespy.net`) resolve
  to PeerParty's loopback address while strictly excluding storefronts, account portals,
  CD-key validation, file distribution, DRM, and telemetry hosts (`gamespy.com`,
  `www.gamespy.com`, `gamespyid.com`, `fileplanet.com`, `key.gamespy.com`, `store.*`,
  `account.*`, `login.*`, `telemetry.*`, `drm.*`).
- Local UDP/TCP listeners answer QR2/QR1 availability and heartbeats (`UDP 27900`,
  bridged to PeerParty's LAN engine in `gamespy.server`), NAT Negotiation (`UDP 27901`),
  Master Server Browser V2 (`TCP 28910`) and V1 (`TCP 28900`), GPCM presence and buddy
  messaging (`TCP 29900`, relaying buddy messages over `gamespy:buddy`), GPSP profile
  search (`TCP 29901`), and GameStats (`TCP 29920`), alongside MOTD and Sake SOAP stubs
  on PeerParty's local HTTP/HTTPS server.
- Store, purchase, billing, and CD-key paths strictly return `403 Forbidden`, and
  entitlement, inventory, ownership, reward, and unlock paths return empty lists
  (`LEGAL.md`).
- `PEERPARTY_GAMESPY=0`, `PEERPARTY_MODE_GAMESPY=official`, or `PEERPARTY_SKIP=gamespy`
  turns it off; `PEERPARTY_GAMESPY_TRACE=1` enables verbose protocol tracing.

### Gearbox SHiFT (`crates/hooks/hook_shift/src/shift/`)

- Local stand-in for Gearbox Software's SHiFT / Spark online services
  (`*.services.gearboxsoftware.com`, `*.services.gearbox.com`). Lookups resolve to the
  local HTTPS server (`127.80.x.y:443`), whose certificate is exposed through the
  in-process ROOT store view so statically linked TLS stacks trust it without modifying
  the OS certificate store.
- Answers service discovery (`/v2/client/...`) pointing downstream services back at
  local hosts, local sign-in tokens with deterministic IDs derived from the LAN `PeerId`,
  friends from connected LAN peers, LAN-backed sessions/lobbies (`shift`), presence, and
  HTTP/WebSocket Whisper notifications (`whisper.rs`).
- Store, entitlement, DLC, purchase, and code-redemption routes return empty collections
  or fail fast as unavailable (`LEGAL.md`). Unrecognised routes log `gap: shift ...` and
  return `404`.
- `PEERPARTY_SHIFT=0`, `PEERPARTY_SKIP=shift`, or `PEERPARTY_MODE_SHIFT=official` leaves
  the game on official servers; `PEERPARTY_SHIFT_TRACE=1` logs redacted payloads.

### Nakama (`crates/hooks/hook_nakama/src/nakama/`)

- Local stand-in for Nakama (Heroic Labs) REST API (`/v2/...`, `/healthcheck`) and
  Realtime WebSocket (`/ws`) across `*.heroiclabs.com`, `*.nakamacloud.io`, and custom
  configured hosts over HTTPS/WSS (`443`), HTTP/WS (`80`), and Nakama's default port
  `7350` (auto-detecting TLS vs cleartext).
- Matches (`nakama.match`), parties (`nakama.party`), and matchmaker tickets
  (`nakama.mm`) run on PeerParty's LAN engine, with P2P data over `nakama:match`,
  `nakama:party`, and `nakama:chat`. Per-player storage persists on disk; IAP and receipt
  endpoints are strictly refused (`LEGAL.md`).
- `PEERPARTY_SKIP=nakama` or `PEERPARTY_MODE_NAKAMA=official` turns it off.

### AccelByte Gaming Services (`crates/hooks/hook_accelbyte/src/accelbyte/`)

- Local stand-in for AccelByte Gaming Services (AGS) REST APIs and Lobby WebSocket
  (`/lobby/`) across `*.accelbyte.io` (including prod/dev/stage `gamingservices`
  subdomains) and custom configured hosts on the local HTTPS/WSS server.
- Covers IAM v3/v4 OAuth, Basic time/profile, Legal compliance, Session v1 game sessions
  (`accelbyte.session`) and parties (`accelbyte.party`), Match2 v1 tickets
  (`accelbyte.mm`), Friends/Presence, Social stats, and P2P signaling/chat/notifications
  (`accelbyte:chat`, `accelbyte:sig`, `accelbyte:notif`). CloudSave v1 persists per-player
  on disk.
- Store, IAP, entitlement, wallet, order, payment, inventory, and season-pass endpoints
  are strictly refused (`LEGAL.md`).
- `PEERPARTY_SKIP=accelbyte` or `PEERPARTY_MODE_ACCELBYTE=official` turns it off.

### Prism Ray Online Services / PROS (`crates/hooks/hook_pros/src/pros/`)

- Local stand-in for PROS / Hydra 5 gRPC-over-HTTP/TLS services across `*.prismray.io`,
  `*.hydrapi.net`, and custom configured hosts on the local HTTPS/WSS server plus the
  Global Endpoint Dispatcher port (`11702`, auto-detecting TLS vs cleartext).
- Answers `GlobalEndpointDispatcherApi`, `AuthorizationApi`, SDK configuration,
  `PresenceApi`, `FriendServiceApi`, `AsyncMessagingApi`, `AbstractDataApi` (persisted
  per-player on disk), `ProsLeaderboardsApi`, and `RatingApi`, plus the binary Protobuf
  Push WebSocket (`push_ws.rs`). Parties (`pros.party`), game sessions (`pros.session`),
  join codes, chat, and P2P signaling run over `pros:sig`, `pros:chat`, and `pros:invite`.
- Entitlement and economy endpoints are strictly refused (`LEGAL.md`).
- `PEERPARTY_SKIP=pros` or `PEERPARTY_MODE_PROS=official` turns it off.

### coherence (`crates/hooks/hook_coherence/src/coherence/`)

- Local stand-in for coherence 2.x Cloud REST + WebSocket (`/.well-known/coherence`,
  `/v1/play/...`, `wss://.../v1/play/ws`) across `coherence.io`, `*.coherence.io`, and
  custom configured hosts.
- Covers Authentication & Player Accounts, Regions & Ping, Worlds (`coherence.world`),
  Cloud Rooms (`coherence.room`), Lobbies (`coherence.lobby`) & Matchmaking, Friends &
  Presence, Cloud Storage & KV, GameServers, and Reports. Includes an embedded LAN
  Replication Server (`rs.rs`) relaying game packets over PeerParty's LAN engine
  (`coherence:rs`, `coherence:sig`, `coherence:chat`, `coherence:invite`).
- Billing, store, and entitlement endpoints are refused (`LEGAL.md`).
- `PEERPARTY_SKIP=coherence` or `PEERPARTY_MODE_COHERENCE=official` turns it off.

### LootLocker (`crates/hooks/hook_lootlocker/src/lootlocker/`)

- Local stand-in for the LootLocker Game API across `lootlocker.io`, `*.lootlocker.io`,
  `lootlocker.com`, `*.lootlocker.com`, and custom configured hosts on the local HTTPS
  server.
- Covers Guest/Platform/White-Label/Remote sessions, connected accounts, player names,
  profiles and lookup, friends/blocks backed by LAN peers, persistent per-player KV
  storage, player files, leaderboards, progressions, metadata, and benign triggers.
- Store, catalog, currency, wallet, purchase, grant, loot-box, receipt verification, and
  server/admin endpoints are strictly refused with `403` (`LEGAL.md`).
- `PEERPARTY_SKIP=lootlocker` or `PEERPARTY_MODE_LOOTLOCKER=official` turns it off.

### Beamable (`crates/hooks/hook_beamable/src/beamable/`)

- Local stand-in for Beamable Cloud REST + Notifications WebSocket (`wss://<host>/connect`)
  across `beamable.com`, `*.beamable.com`, and custom configured hosts on the local
  HTTPS/WSS server.
- Covers Authentication & Accounts, Sessions, Realm Defaults, Lobbies (`beamable.lobby`),
  Matchmaking (`beamable.match`), Parties (`beamable.party`), Presence, Social/Friends,
  ChatV2, Player Stats, and Cloud Saving over PeerParty's LAN engine (`beamable:invite`,
  `beamable:chat`, `beamable:sig`).
- Commerce, payment, store, purchase, and entitlement endpoints are refused (`LEGAL.md`).
- `PEERPARTY_SKIP=beamable` or `PEERPARTY_MODE_BEAMABLE=official` turns it off.

### Normcore (`crates/hooks/hook_normcore/src/normcore/`)

- Local stand-in for Normcore Matcher traffic across `normcore.io`, `*.normcore.io`,
  and custom configured hosts on the local HTTPS/WSS server and Normcore's default
  Matcher port (`3000`, auto-detecting TLS vs cleartext).
- Covers region lists, room creation/join (`normcore.room`), Quickmatch room
  groups/codes, webhook stubs, and WebSocket signaling (`ws.rs`). Native `RealtimeClient`
  `Client*` entry points are hooked in `native.rs` and backed by `client.rs` over
  `normcore:data` (persistence echo, reliable history replay for late joiners, and RPC
  relay), alongside `normcore:sig` and `normcore:audio`.
- Commerce, billing, store, payment, and entitlement endpoints are refused with `403`
  (`LEGAL.md`).
- `PEERPARTY_SKIP=normcore` or `PEERPARTY_MODE_NORMCORE=official` turns it off.

### Colyseus (`crates/hooks/hook_colyseus/src/colyseus/`)

- Local stand-in for Colyseus Cloud/Tunnel HTTP matchmaking (`/matchmake/*`) and
  upgraded TLS WebSocket room connections
  (`wss://<host>/<processId>/<roomId>?sessionId=...`) across `colyseus.cloud`,
  `*.colyseus.cloud`, `colyseus.dev`, `*.colyseus.dev`, and custom configured hosts.
- Publishes rooms via PeerParty's LAN lobby layer (`colyseus.room`) and relays
  `ROOM_DATA`, `ROOM_DATA_BYTES`, and state frames between local and LAN peers over
  `colyseus:room`.
- Billing, store, purchase, entitlement, and admin endpoints are strictly refused with
  `403` (`LEGAL.md`).
- `PEERPARTY_SKIP=colyseus` or `PEERPARTY_MODE_COLYSEUS=official` turns it off.

### Pragma Engine (`crates/hooks/hook_pragma/src/pragma/`)

- Local stand-in for Pragma Engine HTTP JSON-RPC (`POST /v1/rpc`), WebSocket JSON-RPC
  (`GET /v1/ws`, `GET /v1/rpc`), backend bootstrap (`GET /v1/info`), login queue
  (`/v1/loginqueue/*`), and account auth (`/v1/account/*`) across `pragma.gg`,
  `*.pragma.gg`, `pragmaplatform.com`, `*.pragmaplatform.com`, and custom configured
  hosts on the local HTTPS/WSS server plus Pragma's default player (`10000`) and partner
  (`10100`) gateway ports.
- Parties (`pragma.party`), matchmaking, game instances (`pragma.game`), party invites
  (`pragma:invite`), friends, presence, and player data run over PeerParty's LAN engine
  and local disk.
- Order, payment, store, entitlement, and inventory-grant endpoints are refused
  (`LEGAL.md`).
- `PEERPARTY_SKIP=pragma` or `PEERPARTY_MODE_PRAGMA=official` turns it off.

### brainCloud (`crates/hooks/hook_braincloud/src/braincloud/`)

- Local stand-in for brainCloud batched JSON dispatch (`/dispatcherv2`) and RTT WebSocket
  connections across `braincloudservers.com`, `*.braincloudservers.com`, and custom
  configured hosts on the local HTTPS/WSS server.
- Covers authentication, player state, friends, presence, lobbies/matchmaking
  (`braincloud.lobby`), chat (`braincloud:chat`), lobby signals (`braincloud:signal`),
  groups, entities, global entities, leaderboards, and statistics over PeerParty's LAN
  engine and local disk.
- Commerce, IAP, virtual currency, store, catalog, redemption, promotion, S2S, and
  entitlement-grant services and paths are refused (`LEGAL.md`).
- `PEERPARTY_SKIP=braincloud` or `PEERPARTY_MODE_BRAINCLOUD=official` turns it off.

### WB Games Hydra (`crates/hooks/hook_hydra/src/hydra/`)

- Local stand-in for WB Games Hydra HTTPS/HTTP REST endpoints (`POST /access`,
  `/sessions/auth/*`, `/accounts/*`, `/profiles/*`, `/objects/*`, `/friends/*`,
  `/matches/*`, `/ssc/invoke/*`, `PUT /batch`) and Realtime WebSocket
  (`wss://*/realtime`) across `wbgames.com`, `*.wbgames.com`, `wbagora.com`,
  `*.wbagora.com`, and custom configured hosts.
- Supports transparent `application/x-ag-binary` big-endian codec framing and
  `x-hydra-http-method` overrides, LAN-backed parties (`hydra.party`), matches
  (`hydra.match`), invites (`hydra:invite`), and an embedded local UDP rollback match
  server (`rollback.rs`).
- Commerce and store endpoints return `503` (`LEGAL.md`).
- `PEERPARTY_SKIP=hydra` or `PEERPARTY_MODE_HYDRA=official` turns it off.

### Bethesda.net (`crates/hooks/hook_bethesda/`)

- Local stand-in for Bethesda.net HTTPS/HTTP REST endpoints and notification WebSocket
  upgrades across `bethesda.net` and `*.bethesda.net` (`api.bethesda.net`,
  `cert-api.bethesda.net`, `titlestorage.bethesda.net`,
  `prod-notification-websocket.bethesda.net`, `cert-notification-websocket.bethesda.net`).
- Covers local identity and account routes (`/login/*`, `/cdp-user/auth`, `/accounts/*`,
  `/game-account/*`, `/legal_documents/*`), LAN-backed presence and friends
  (`/presence/v1/*`, `/social/v3/friends/*`), auxiliary non-commerce endpoints, and
  RFC 6455 notification WebSockets (`/notification/v1/system`).
- Commerce, entitlement, fulfillment, and wallet endpoints return `503` (`LEGAL.md`).
- `PEERPARTY_SKIP=bethesda` or `PEERPARTY_MODE_BETHESDA=official` turns it off.

## Trust for the local HTTPS service

The local service (`crates/hooks/hook_playfab/src/playfab/api.rs`, `tls.rs`) uses a self-signed certificate
made with Windows' own crypto. It is trusted **inside the game process only**:

- crypt32's `CertGetCertificateChain` is hooked in the game, and only for that
  certificate's exact bytes returns a chain whose root is the certificate;
- for clients that read the ROOT store and verify themselves (UnityTls on MbedTLS), the
  ROOT store the game opens comes back as a collection with PeerParty's certificate
  added in memory;
- GDK games' own pin check (`XNetworkingVerifyServerCertificate`, `crates/hooks/hook_xboxlive/src/xboxlive/ui.rs`)
  passes for that certificate only;
- a libcurl with its own TLS (a libcurl DLL, or one linked into the game and found by
  the patterns in the player's per-module hooks files, `crates/hooks/hook/src/curl/`) is told, for a request to a host whose
  lookup comes to the local server only, to pin that certificate's public key
  (`CURLOPT_PINNEDPUBLICKEY`) with its chain and name checks off: curl aborts before
  sending anything when the key differs. Its other requests keep the game's settings,
  and a curl that can't pin is left as it is.

Every other certificate chain, and every other server's pin check, goes to Windows and
the runtime unchanged. Nothing is written to any Windows certificate store, and no other
process is affected.

## Official servers per service (`crates/hooks/hook/src/config/modes.rs`)

`PEERPARTY_MODE_<SDK>` = `lan`, `official` or `auto` for Photon, UGS, EOS, PlayFab, RallyHere,
Steam and Galaxy. Official leaves that layer out entirely, so the game reaches the real service.
Auto checks once per run whether the service answers (or, for Steam and Galaxy, whether
the client runs) and picks official if so, else LAN. Every service is LAN until the player
changes it (PeerParty's defaults, `crates/app/rt/src/store/options.rs` `sdk_modes`): with auto,
the same game could end up on either side from one run to the next, and its rooms on
official servers are out of the overlay's invites. RallyHere's `auto` is LAN (it doesn't
probe the service, which has a host per title).

## Internet play (`crates/core/core/src/inet/`)

Room codes and public sessions carry the same mesh over the internet: discovery on the
public BitTorrent DHT, UDP hole punching, router port mapping, and an encrypted tunnel.
An internet peer is one more peer in the mesh, so every front end works unchanged.
Internet peers' addresses never reach the game, the overlay, names or logs; games see
stand-in addresses in 198.18.0.0/15, and typed-IP traffic to those is forwarded through
the tunnel (`crates/core/core/src/fwd/mod.rs`, `crates/hooks/hook/src/net/ipfwd/mod.rs`). docs/internet-dht.md and
docs/public-sessions.md have the details.

When a peer is reachable more than one way, the best path wins (LAN, then room, then
public). A peer that appears on the LAN mid-game moves to it without leaving: the old
connection is drained before the new one delivers, so nothing is lost or reordered.

## The overlay (`crates/app/host/src/`, `crates/hooks/hook_video/src/video/`, `crates/hooks/hook_input/src/input/`)

- peerparty.exe draws the overlay: egui rendered by a small software rasterizer into a
  canvas, shown in a layered topmost window that never takes focus, or handed to the
  game through shared memory and drawn inside its frames (Direct3D 9, 10/11, 12 through
  D3D11On12, OpenGL, Vulkan) for exclusive fullscreen. The game process does no UI work.
- The hook and app talk over a pipe, one JSON line per message (state, open / close,
  invite, accept, join, settings).
- While it shows, keyboard and mouse are taken by low-level hooks in peerparty.exe, and
  controllers are held still inside the game (XInput, DirectInput, raw-input HID,
  Windows.Gaming.Input, GameInput, direct HID reads). peerparty.exe reads the
  controllers itself. Closed with a button down, it says so (`pads_held`), and the
  game's controllers stay held until peerparty.exe reads the buttons up (at most 1 s;
  the hook lets go after 2 s by itself).
- The game's own overlay calls (Steam's `ActivateGameOverlay*`, `EOS_UI_*`, Galaxy's
  invite dialog, the Xbox invite screens) open the matching overlay page, and games hear
  it open and close as their store's overlay.
- Its pages (`crates/app/overlay/src/lib.rs`) are for what can be done in the game now: Players (each
  player once, invites on the sender's row, the same A / X / Y buttons on every row),
  Network, and in a split-screen session Split screen first. How it looks and what
  opens it are PeerParty's settings: the session host looks at ui.json about once a
  second and takes the overlay's settings and auto-accept that changed there
  (`reload_prefs`), so a `--set` for the run stays until that setting is changed.

## Split screen (`crates/app/host/src/`, `crates/hooks/hook_video/src/video/`, `crates/hooks/hook_input/src/input/`, `crates/hooks/hook_saves/src/saves/`)

A split-screen session is one peerparty.exe (the session host, `crates/app/host/src/lib.rs`) running two
to sixteen copies of the game, each a normal PeerParty copy with its own identity, that
meet over the LAN core as copies on separate PCs would. The host owns the session's
output windows (one per active monitor), the controllers, the keyboard and mouse, and the
layout. Both Windows (Direct3D 11 GPU compositor) and Linux / SteamOS (X11 + Vulkan
compositor with automatic Proton/SLR launch) share the same session host and protocol.

- **Unified GPU shell & per-monitor compositor** (`crates/app/app/src/ui/shell_win/`, `crates/app/shell_ui/src/lib.rs`,
  `crates/app/perf/src/lib.rs`, `crates/app/gfx/src/gpu/mod.rs`, `crates/app/gfx/src/gpu_egui.rs`,
  `crates/app/display/src/x11/mod.rs`, `crates/app/gfx/src/vkblit/mod.rs`). On
  Windows, PeerParty's own window runs natively on Win32 + Direct3D 11 (`crates/app/gfx/src/gpu_egui.rs`)
  with a single top-tab shell out-of-game and in-game; launching split screen evicts
  decoded library cover art (`forget_all_images`) and runs `SessionHost` in-process. Each
  active monitor gets its own borderless output window and independent GPU thread so
  monitors with mixed resolutions, DPI scaling, refresh rates and SDR/HDR modes never
  throttle one another. Each output renders four layers in one pass: Layer 0 `egui`
  underlay, Layer 1 game panes (with UV crop, Z-order, clockwise `0°/90°/180°/270°`
  shader UV rotation + swapped virtual render resolution + inverse mouse rotation, HDR
  scRGB vs SDR tone mapping, and a GPU `StageTransform` that smoothly zooms the live
  stage out into a framed viewport without ever resizing the games), Layer 2 Unified
  Zoom-Out Shell (`Session`, `Layout` with single-screen `M1`/`M2` multi-monitor stage
  mirroring, `Inputs`, `Performance` with ~2 Hz CPU/RAM/VRAM/threads/FPS telemetry and
  mismatch diagnostics, `Library`, `Play Together`, `Settings`), and Layer 3 virtual
  cursors. DWM thumbnails are only used when GPU frame capture fails for a pane (another
  graphics adapter, handle duplication, or device failure) or when the user explicitly
  picks `PEERPARTY_COMPOSITOR=dwm`; panes waiting for their first GPU frame stay in the
  starting state instead of registering temporary thumbnails. On Linux / SteamOS, each output
  opens a Wayland or X11 borderless window placed via `libXrandr` (`crates/app/display/src/x11/mod.rs`)
  and presents zero-copy DMA-BUF frames (or shared CPU pixel frames as fallback) through
  Vulkan (`crates/app/gfx/src/vkblit/mod.rs`) with UV cropping, rotation, stage zoom, Z-order sorting, and
  alpha-composited Unified Shell overlays.
- **Frames** (`crates/core/protocol/src/frame_ring.rs`, `crates/core/vk_proto/src/dmabuf.rs`, `crates/hooks/hook_video/src/video/capture/mod.rs`,
  `crates/core/vk_layer/`, `crates/app/gfx/src/dmabuf.rs`, `crates/app/sys/src/linux_vk_layer.rs`). At each
  present, after the overlay is drawn, the hook copies the back buffer on the GPU into
  one of three shared textures and publishes the slot in a small shared-memory ring.
  Two shared fences do the waiting, both on the GPU: the window waits on the hook's
  content fence before sampling a slot, and the hook writes only a slot whose release
  fence the window has passed (it skips that frame's copy otherwise). Neither process
  ever waits for the other on the CPU. Direct3D 11 and 12 copy on the game's own device;
  Vulkan and OpenGL go through a Direct3D 11 device of PeerParty's own on the same
  adapter; Direct3D 9Ex opens a texture shared by that device, and plain Direct3D 9 reads
  its frames back (or, with `PEERPARTY_DXVK`, is drawn through Vulkan and shares them as
  a Vulkan game does).
  - **Linux / SteamOS zero-copy DMA-BUF sharing**: For Vulkan and DXVK/VKD3D-Proton games
    on Linux / SteamOS, PeerParty bundles a native Vulkan implicit capture layer
    (`libpeerparty_vk_layer.so`, built from `crates/core/vk_layer/` into `PeerParty.AppDir/usr/lib/`).
    Before launching split-screen slots, `crates/app/sys/src/linux_vk_layer.rs` atomically stages the
    `.so` (`0o755`) and a generated `VkLayer_peerparty_capture.json` manifest into
    `<data_dir>/vk_layer/` (`~/.local/share/peerparty/vk_layer/`), outside the AppImage
    `/tmp/.mount_*` FUSE mount that SteamOS's `pressure-vessel` container hides, and also
    writes the manifest atomically (best-effort) into
    `${XDG_DATA_HOME:-$HOME/.local/share}/vulkan/implicit_layer.d/` so Vulkan Loader
    >= 1.0.30 and `pressure-vessel` discover the implicit layer automatically (gated by
    `enable_environment: PEERPARTY_VK_LAYER=1`). Each slot binds a per-slot `0600` Unix
    domain socket (`DmabufReceiver` in `shared_frame_dir()`) and passes
    `PEERPARTY_DMABUF_SOCK`, `PEERPARTY_VK_LAYER=1`, and `VK_ADD_IMPLICIT_LAYER_PATH` to
    the child process (scrubbing `PEERPARTY_VK_LAYER` and `PEERPARTY_DMABUF_SOCK` whenever
    DMA-BUF is disabled). On swapchain present, the layer copies into a 3-slot ring of linear
    DMA-BUF-exported `VkImage`s and sends their fds (`DmabufSurface`) plus per-frame
    `sync_fd` (`DmabufFrame`) over `PEERPARTY_DMABUF_SOCK` via `SCM_RIGHTS` (receiving
    `DmabufRelease` replies once the compositor finishes sampling). `VkBlit` imports the
    DMA-BUF images directly into the host Vulkan device and synchronizes on `sync_fd`,
    toggling `RingHeader::FLAG_DMABUF_ACTIVE` only after import succeeds so the Windows
    hook inside Proton bypasses CPU readback while preserving ring-based frame pacing.
    If the layer `.so` is absent, staging fails, the game does not use Vulkan, or DMA-BUF
    import fails, every stage fails open to the CPU SHM `PixelFrames` path; setting
    `PEERPARTY_COMPOSITOR=pixels` forces the CPU SHM path explicitly on either OS.
- **Frame pacing** (`crates/core/protocol/src/frame_ring.rs`, `crates/app/gfx/src/gpu/mod.rs`, `crates/hooks/hook_video/src/video/capture/mod.rs`).
  With **Sync games to screen** on (the default; `--no-sync` or Layout Studio turns it off),
  each copy's ring header carries `FLAG_SYNC_WANTED` and `FLAG_COMPOSITOR_LIVE` alongside a
  per-copy auto-reset pace event. On DXGI, the hook passes sync interval 0 to the hidden
  swap chain so it never double-vsyncs against DWM, then after present calls
  `capture::pace()`. If the compositor's `presents` counter already advanced since the last
  frame (a copy running below the monitor's refresh rate), it returns at once with no stall;
  otherwise it waits for the pace event signalled right after the compositor's `Present`,
  capped at 35 ms per VSync interval (`RingHeader::sync_divisor`). Fractional refresh caps
  (`--fps 1/2` or `1/3`) set the compositor's DXGI sync interval to 2 or 3 so every copy
  locks in phase to hardware VBlanks with no pulldown judder or timer drift on fixed-refresh
  displays; fixed FPS caps (`--fps 15..240`, `RingHeader::pace_us`) pace copies to a
  drift-free interval snapped to compositor VBlanks, and panes hidden while another pane
  is zoomed (`FLAG_HIDDEN`) throttle to 20 FPS so LAN simulation stays alive while freeing
  the GPU for the zoomed player. The compositor clears `FLAG_COMPOSITOR_LIVE` and wakes
  waiting copies whenever a pane is hidden, minimized, occluded or stopping, so a copy never stalls.
- **Performance & resource sharing** (`crates/hooks/hook_video/src/video/vram.rs`, `crates/hooks/hook/src/cpu.rs`,
  `crates/app/sys/src/win_cpu.rs`, `crates/app/gfx/src/gpu/mod.rs`).
  - **VRAM budget fair-share** (`PEERPARTY_VRAM_SHARE`, on by default; `--no-vram-budget`
    turns it off): clamps `IDXGIAdapter3::QueryVideoMemoryInfo` (D3D11/12) and Vulkan's
    `VK_EXT_memory_budget` device-local heaps to `min(real_budget, 85% * physical / N)`
    (floored at 512 MiB) so engines size their own texture streaming pools for sharing one
    GPU instead of thrashing over PCIe.
  - **Render scale & sharp upscaling** (`--render-scale 50..=100`, `--no-upscale`): scales
    each copy's virtual viewport down below its pane size and scales it back up in the
    D3D11 compositor with an optional single-pass Contrast Adaptive Sharpening (CAS) shader
    (active only when upscaling and toggleable off for plain bilinear sampling).
  - **CPU balancing** (`PEERPARTY_CPU_CORES`, on by default; `--no-cpu-balance` turns it
    off): assigns topology-aware soft Windows CPU Sets (`SetProcessDefaultCpuSets`, keeping
    L3 cache domains separate on multi-CCD CPUs and balancing P/E cores fairly on hybrid
    CPUs) or Linux `sched_setaffinity` masks and scales reported logical core counts
    (`GetSystemInfo`, `GetNativeSystemInfo`, `GetActiveProcessorCount`) so N copies don't
    oversubscribe worker threads.
- **The pane is the game's screen** (`crates/hooks/hook/src/window.rs`). Each copy is told its pane:
  its window, display modes and screen size read as the pane's (or the aspect Layout
  Studio set), so the game renders at the pane's own size. A zoomed pane is told the
  whole window. DXGI's display mode list holds only the pane's size (at each refresh
  rate), and its closest mode to any asked for is the pane's, so a game in exclusive
  fullscreen whose saved resolution is another layout's, or a low one it fell back to,
  still takes the pane's (`crates/hooks/hook_video/src/video/fullscreen/mod.rs`). Such a game sizes its frames
  from the mode it set, not its window: when its pane is resized it's sent
  `WM_DISPLAYCHANGE` at the new size, as a real mode change would. A game's saved resolution reads as the pane's too: Unity's registry
  values (`crates/hooks/hook/src/screen_prefs.rs`), and Unreal's `GameUserSettings.ini`, read as a
  fullscreen window at the pane's size, since in exclusive fullscreen Unreal doesn't
  follow its window when the pane is resized (`crates/hooks/hook_saves/src/saves/screen_ini.rs`; what the
  game saves goes back to its file with the single-window values kept), and an
  engine's `Settings\options.txt`, whose `resolution` reads as
  the pane's with the window mode left as the player set it. Any other game is learned
  from (`crates/hooks/hook_saves/src/saves/screen_learn.rs`): in a pane, each time its frames come out at a
  new size (640x480 or more), the text settings files it read in its first 3 minutes and the
  size-named DWORDs it read from the registry are searched for exactly that width and
  height, as a width/height pair of keys or a resolution-like key holding the two
  (`W H`, `WxH`, `W,H`, `[W, H]`); keys about anything but the screen (min/max, UI,
  textures, shadows, captures, …) and files with more than 3 matches are left alone.
  Where it's found is kept per game (`screen-learned\`), and from then on those values
  read as the pane's, with what the game saves going back with them as they were.
  Before anything is learned, a settings file the game opens whose name says settings
  (`*.ini`, `*.cfg`, a `config`, `settings`, `video` or `display` json, xml or txt) is
  read once and its saved resolution recognised on sight, so the first run starts at the
  pane's size too: a width/height pair within 3 lines whose names or section say screen
  (`ResolutionWidth`, `Width=` under `[Display]`), or a resolution key holding the two,
  with values that are a display mode (640x480 to 7680x4320, 5:4 to 32:9), at most 2
  places a file; registry DWORDs of the game's own key named that way read as the pane's
  too. A guess is kept once the game's frames come at the pane's size, and dropped after
  3 runs without. The numbered display modes `EnumDisplaySettings` lists are the pane's
  size too, as DXGI's and Direct3D 9's are, so an engine that checks its saved resolution
  against them or picks the largest takes the pane's. Whatever size a game draws
  at, its window is kept that size (and the frames scaled into the pane), so the mouse,
  `GetClientRect` and `ClipCursor` are in the frames' pixels: at once for exclusive
  fullscreen, at once too when a game makes or resizes a swap chain or Direct3D 9 device
  at a size of its own (neither its window's nor the pane's), and for a borderless or
  fullscreen window drawn at another resolution than its window (any graphics API) once
  that has lasted 2.5 s, so a game that follows its window's size isn't held to its old
  one (`crates/hooks/hook_video/src/video/fullscreen/mod.rs`). The size a game asks for is never changed under
  it (its depth buffers, viewports and interface are made at that size); it's scaled
  into the pane. Each of these ways can be turned off on its own to find which a game
  needs: `PEERPARTY_SCREEN_OFF` (`crates/core/protocol/src/catalog.rs` `SCREEN_METHODS`). A graphics
  driver in the game (a module from Windows' driver store) is told the real screen: told
  the pane's, an OpenGL driver finds the borderless window covering "the monitor" and
  takes the display for it as fullscreen. Minimizing the session's window leaves every
  pane as it was (its windows are hidden meanwhile), and a copy among several never
  changes the display mode, pane or not. The copy keeps
  reading as the window in front (`GetForegroundWindow`,
  `GetFocus` and focus-loss messages) while another pane has the keyboard and mouse.
- **Input** (`crates/core/protocol/src/input_shm/mod.rs`, `crates/app/input/src/input_hub/mod.rs`, `crates/hooks/hook_input/src/input/`). The
  host reads every controller, the keyboard and the mouse, and writes each copy's share
  into that copy's 256-byte shared-memory block. The hook answers XInput, DirectInput,
  HID, Raw Input, Windows.Gaming.Input and GameInput from it, so a pane sees its own
  player's controller only; where that controller can be reached as it is (its XInput
  slot, its HID device) the game's reads go to it untouched, and the other players'
  devices read as unplugged or at rest. Devices are told apart by which one's buttons
  moved, so two identical controllers stay two seats. Before its block comes (the
  PeerParty sends it once the copy connects) a copy has no controllers, rather than the
  PC's every one: a game that looks once at start-up would keep one that isn't its own.
  When a controller takes a seat, the copy's windows are told devices changed and a HID
  device arrived (some engines look again only on an arrival). The mouse is held inside
  the focused pane while its game holds its cursor, and the pointer hides then, while the
  game hid it (`ShowCursor`, or `SetCursor` with none), and when the mouse sits still
  while players are on controllers. A cursor the focused pane's game sets is the
  session's real pointer over the window, so a hardware cursor stays one.
  A game that reads the keyboard and mouse in hooks of its own (`WH_KEYBOARD`,
  `WH_MOUSE`), which Windows runs only for the devices' own input and never for the
  messages the session posts, has them called with each key and mouse message its pane is
  forwarded (`crates/hooks/hook_window/src/msghook.rs`).
- **Players' saves** (`crates/hooks/hook_saves/src/saves/`, `crates/app/scan/src/saves/`). Player 1's copy uses
  the game's own saves, untouched and the same ones it has when played alone. In players
  2–16's copies, the file calls for a save folder (Windows' data folders, Documents,
  Saved Games, Steam's userdata, or Proton/Wine `drive_c/users/` folders on Linux) go to
  the player's own folder under `<data>\saves\<game>\player-N`; the game's own folder is
  read through, and a file the game writes there is copied into the player's folder first,
  so the game's files are never written. Keys under `HKCU\Software\<vendor>` go to
  `HKCU\Software\PeerParty\Saves\<game>\p<N>`, and Steam Cloud files to the player's
  folder.
- **Sound** (`crates/app/sys/src/audio.rs`). Muting a pane mutes every WASAPI audio session of that
  copy's process (`IAudioSessionManager2`) on Windows, or every PipeWire/PulseAudio sink
  input belonging to that copy's process tree via `pactl` on Linux, again when a game
  opens its audio late, and everything muted is unmuted when the host exits.
- **Per-copy virtual LAN** (`crates/hooks/hook/src/net/vlan/mod.rs`, `crates/core/core/src/fwd/mod.rs`). When several
  copies run on one PC (`PEERPARTY_MULTI_INSTANCE`, including in Official Servers mode;
  `PEERPARTY_SKIP=vlan` turns it off), each copy gets its own synthetic RFC1918 address in
  `10.240.0.0/12` (mask `255.240.0.0`, derived from its `PeerId`) and unique synthetic MAC
  from `GetAdaptersAddresses`/`GetAdaptersInfo`/`GetIpAddrTable`/`SIO_GET_INTERFACE_LIST`
  and local hostname lookups, backed 1:1 in the kernel by `127.100.0.<slot+1>`. Fixed-port
  binds never collide, games that key peers by IP see every local player as a separate
  machine, UDP broadcasts and multicast (`IP_ADD_MEMBERSHIP`) fan out via a shared-memory
  board, and hardcoded loopback bridges (`127.0..15.x.y`) are namespaced per slot
  (`127.0..63.x.y`, keeping `127.80..95` for PeerParty's HTTPS server and `127.100` for
  virtual LAN backing). Unbound external sockets and deferred TCP `bind(0.0.0.0:0)`
  (`ConnectEx`) reach external servers natively; bound UDP sockets reaching external hosts
  use a lazy companion socket. With PeerParty networking on, remote LAN, room and public
  peers appear on the same `10.240.0.0/12` subnet through `crates/core/core/src/fwd/mod.rs` (with genuine
  loopback binds staying private to this PC and unsolicited public UDP rate-limited).
- **A game played alone** (`GameOptions::solo_compositor`, `crates/app/app/src/launch/mod.rs`).
  A game that insists on exclusive fullscreen can run as a session of one copy, so it gets
  the borderless window, scaling and mouse mapping split screen already has, with no
  second path in the hook. The launcher alone decides, from the saved options, so it holds
  however the game is started. `PEERPARTY_MULTI_INSTANCE` is not set for it: the copy is the
  player's normal one (saves, ports, identity, play with other PCs), not one of several
  needing a virtual LAN, renamed single-instance objects or its own Steam storage. Nobody
  assigns devices to a lone copy, so unless `--inputs` says otherwise it holds four
  controller ports open with the shared keyboard and mouse, and the controllers are
  scanned and seated before the game starts. One more copy (`--multi-instance`, which sets
  the variable as ever) has a session and a window of its own. As every copy is told it has
  the focus, a session of one rests its controllers while its window isn't in front.
- **Starting** (`crates/app/host/src/lib.rs`). Copy 1 starts first; with the smart stagger (the
  default) each next copy starts once the one before has a window or a viewport (plus
  half a second) or its first frame, 8 s at most, so copies don't compile shaders and
  load from disk at the same moment. `--stagger N` waits N seconds instead.
- **Layout Studio** (`crates/app/layout/src/lib.rs`) edits the panes as slots in ten-thousandths
  of the window (`crates/core/protocol/src/session.rs` `PaneSlot`: rectangle, fit, aspect, Z), drawn
  in egui over the live frames. A drag previews without telling the copies; letting go
  commits, and each copy is told its new pane. **Done** keeps the slots in ui.json as the
  game's layout (`slots:...`, the same text `--layout` takes).

## The app UI (`crates/app/shell_ui/src/desktop/`, `crates/app/app/src/ui/`)

An egui window shown when peerparty.exe starts with no arguments. It lists Steam, Epic,
GOG and Xbox app installs and the player's own game folders, and starts games through
peerparty.exe with per-game options. Settings live in `%LOCALAPPDATA%\peerparty\ui.json`
and apply however a game is started.

- Three places: the library (`crates/app/shell_ui/src/desktop/library/`, a game's panel in
  `crates/app/shell_ui/src/desktop/game/`), Play together (`crates/app/shell_ui/src/desktop/together.rs`:
  player names and who can join, for every game) and Settings (`crates/app/shell_ui/src/desktop/settings.rs`,
  the overlay's look and keys, its controller chord recorded with the window's own controller
  reader); a first-run setup over the library (`crates/app/shell_ui/src/desktop/welcome.rs`:
  split screen, home, friends online, anyone online) writes its answers only at the end.
- The README's screenshots are made by two ignored tests (`readme_app_screenshot`,
  `readme_overlay_screenshot`) from made-up players and games with covers drawn in code.
- The look (`crates/app/ui_kit/src/theme.rs`, `widgets.rs`, `fx.rs`, `icons.rs`) is shared with the overlay.
  Light is plain coloured meshes, so it costs the same on the GPU window and in the
  overlay's software canvas: a two-Gaussian bloom round shapes, radial lights, a
  spotlight that follows the pointer inside a card (a fan from the pointer to the card's
  outline, so it keeps the rounded shape), a rim that catches it, exact gradients on
  rounded rectangles, and an electric arc when Play is pressed. Nothing animates on its
  own: transitions run only while they move, and effects are off with Windows'
  animation effects.
- Fonts are the system's (Segoe UI, its semibold, Segoe Fluent Icons or MDL2 Assets);
  another script's font (CJK, Thai, Indic, emoji) is read the first time a character
  needs it, through egui's font provider. egui's own fonts stay in the program behind
  those, for glyphs the system fonts lack (THIRD-PARTY-NOTICES.md).
- Keyboard and controller reach every control: egui's focus moves with the arrow keys
  and Tab and presses with Enter, and the controller is turned into those keys
  (`raw_input_hook`), except on the game grid, which moves its selection itself.
- Cost while a game runs: no frame unless something changed (the controller thread in
  `crates/app/ui_kit/src/pads.rs` wakes the window only on a change, a thread per game waits for it to end),
  the window minimizes when a game starts, and with a game running and the window
  behind it the process is in background mode (`PROCESS_MODE_BACKGROUND_BEGIN`; games
  start at normal priority regardless).
- Words come from `crates/app/rt/locales/*.txt` (`i18n.rs`, the `t!` macro): the system's
  display language unless one is chosen, English for any missing line, CLDR plural
  forms. A test checks every key the code uses is in English and every translation's
  `{values}` match.
- What the window asks of the operating system (the registry, icons, Explorer, the
  foreground window, languages, fonts, the animation setting, process priority) goes
  through `crates/app/app/src/platform/`: `windows.rs` and `linux.rs`. The game side
  (injection, the hook, the firewall, the overlay's windows) is Windows-only.

## Updates (`crates/app/app/src/update.rs`, `crates/app/sys/src/release.rs`)

Needs no signing key and never opens a web browser (essential on SteamOS Game Mode and
cleaner on Windows). On startup (and once a day while open) the window asks GitHub's API
for the latest release on the selected channel over WinHTTP on Windows or `curl` on Linux
(using the system's proxy settings and certificate checks); the setting is `check_updates`
in ui.json. What a download must be comes from that HTTPS answer: the `digest`
(`sha256:...`) and `size` GitHub gives for the platform asset (`peerparty.exe` on Windows,
`PeerParty-Linux-SteamOS.AppImage` on Linux). A release without a digest falls back to a plain
checksum file among its assets (`peerparty.exe.sha256`, `PeerParty-Linux-SteamOS.AppImage.sha256`,
`peerparty-release.txt` or `SHA256SUMS`; sha256sum's form or `sha256 <hex>` lines, read by
`crates/app/sys/src/release.rs`), fetched from github.com over HTTPS. With neither, the new version
is announced, the window says it can't check a download, and only the release page is
offered. Asset addresses must be on github.com. Nothing is signed: the check is that the
file is the one published in the project's GitHub release, as GitHub reports it.

- When a newer installable version is found on startup (and no game or other modal is
  open), a centered update modal prompts the player right away.
- Direct in-app download: clicking **Update and restart** streams the asset over HTTPS
  directly into a temporary staging file via WinHTTP (Windows, HTTPS→HTTPS redirects only)
  or `curl` (Linux, `--proto =https`), showing live progress and supporting cancellation,
  and accepts it only if it has the right magic header (`MZ` / `\x7fELF`), size, and
  SHA-256.
- Install: only with no other copy running from the same binary (no game), automatically
  after a user-initiated download verifies (or on the player's click if games were
  running). Rename the running binary to `.old`, copy/stage the new one in, check it
  again, start it with `--updated`; any failure renames the old one back. The new process
  deletes `.old` (retrying while the old window closes; a later start retries).
- In another app's add-on folder (an `extension.yaml` beside the binary) the window only
  says to update the add-on, which ships its own copy.
- No scripts, PowerShell or installers run, and the exe isn't code-signed (an
  Authenticode certificate would be a later option against SmartScreen).

Publishing a release: the release script builds `peerparty.exe`,
writes `peerparty.exe.sha256` beside it and publishes both in a GitHub release tagged
`v<version>`. Set the workspace `version` in `Cargo.toml` to that version before
building: a copy updates when the tag is higher than the version built into it. GitHub
adds its own SHA-256 to each asset; the `.sha256` file is the fallback. Published by
hand, attaching `peerparty.exe` (that exact name) is enough.

## Windows Firewall (`crates/app/sys/src/firewall.rs`)

- The check reads the rules from the registry (the firewall service's store, then Group
  Policy's) and the network profile in use from `INetFwPolicy2`; it takes about 10 ms.
  A game is blocked when an enabled inbound Block rule for its exe (TCP, UDP or any
  protocol, not narrowed to ports, addresses or a service) covers the profile in use, or
  that profile blocks all incoming connections. Block beats Allow, as in Windows. With
  no Allow rule for TCP and UDP and inbound blocked by default, a gentler note shows.
- The exe checked is the game process's own image (a starter program hands over), not
  peerparty.exe, whose sockets carry none of the game's traffic. Xbox app games are
  skipped: their rules belong to the package.
- The fix runs `peerparty --fix-firewall` elevated (`runas`): PowerShell's NetSecurity
  disables the game's local Block rules on the chosen profiles, replaces PeerParty's own
  earlier rules, and adds `peerparty: game.exe` for TCP and for UDP (group `peerparty`;
  `--remove-firewall` deletes the group). Block rules are
  turned off, not deleted. Declined or failed (an administrator account can't see a
  mapped drive peerparty.exe runs from): the "Allowed apps" control panel opens, or
  `wf.msc`. The overlay rechecks every 20 s and right after a fix.
- LAN dial timeouts (`crates/core/core/src/mesh/`): three timed-out connects to a peer within a minute,
  with none succeeding, mark it unreachable; the state's `lan_unreachable` counts them.
  Since we hear that peer's beacons, the block is on their side.

## What isn't carried

- Anything that runs on the publisher's or platform's servers: server-side game logic
  (CloudScript and similar), hosted dedicated servers, Valve's relay network, Azure
  speech and translation behind Party's transcription and text-to-speech.
- Ownership, entitlements, DLC and licence checks, by design.
- Anti-cheat games, by design.
- RallyHere's matchmaking tickets, its voice other than through Epic, and its inventory and DLC data.
- Interfaces listed as gaps above, and anything a game's log names in a `gap:` line.

## Safety rails

- A game in which EasyAntiCheat or BattlEye loads, or that starts an EOS Anti-Cheat
  session with the EOS layer on, is stopped.
- Licence, DLC, entitlement and purchase queries go to the SDK the game loaded, or come
  back empty or offline; sign-in is answered locally (LEGAL.md).
- Game files are never changed; PeerParty's own files live under
  `%LOCALAPPDATA%\peerparty`, or a `peerparty-data` folder beside peerparty.exe when it is
  portable (`crates/app/rt/src/portable.rs`; logs under `%TEMP%\peerparty\logs`). Players 2–16's
  saves are in its `saves` folder and their registry under `HKCU\Software\PeerParty\Saves`.
  Elsewhere it writes only save copies under a PeerParty identity (originals only read),
  player 1's saves when the player copies, swaps, resets or restores them (backed up
  first), firewall rules when the player asks for the fix, its local certificate's key
  in the user's key store, and an Xbox app package's debug setting while it starts that
  game (cleared at once).
- Certificates are trusted inside the game only; nothing system-wide is installed.
- Untrusted peers (public sessions) are bounded and blockable; PeerParty never shows
  addresses (they are still visible at the network level and on the DHT; see
  public-sessions.md).

## Sources

SDK behaviour and layouts come from the vendors' documentation and SDK headers, the
vendors' open-source SDKs and samples, other public projects (whose code isn't
copied), and what PeerParty observes of a game's own calls and its SDK's
traffic at run time. No code from closed-source SDKs or games is included, and no
header text: the generated tables carry names and order only. Code that is ported keeps
its licence beside it (LEGAL.md).

- Steamworks: Valve's Steamworks documentation and SDK headers (every historical interface
  version, for vtable layouts).
- EOS: Epic's developer documentation and SDK headers.
- PlayFab: Microsoft's API reference, the open-source PlayFab SDKs
  (github.com/PlayFab/CSharpSDK, PlayFabCSdk, PlayFabPartyUnity,
  PlayFabMultiplayerUnreal) and libHttpClient, the Party C++ SDK's public headers.
- GOG Galaxy: GOG's SDK documentation and SDK headers (every version's layout).
- Discord Game SDK & Social SDK: Discord's public Game SDK C header (`discord_game_sdk.h`, v2 and v3) and Social SDK C header (`cdiscord.h`).
- Photon: Luxon and Luxon Server (github.com/niansa/LuxonServer,
  gitlab.com/luxon_project/Luxon, BSD-3-Clause), ported; the behaviour of Photon's own
  .NET client.
- Unity Gaming Services: Unity's REST API references (services.docs.unity.com), Unity
  Transport's package sources (its wire format and the Bind HMAC), Centrifuge's protocol
  (MIT), RFC 6455, 6902, 6347, 5246, 4279 and 7627.
- Vivox: Unity's Vivox core reference (docs.unity.com/vivox-core: the request, response
  and event structs), the order Unity's Vivox package (com.unity.services.vivox) expects
  them in, and the field offsets VivoxNative.dll's own accessors use; OpenAL's distance
  models for the fade.
- Xbox (GDK): Microsoft's documentation for the calls; the interface ids the runtime is
  queried with and the slot numbers of its objects, with every hooked slot checked to
  point inside the loaded xgameruntime.dll before it is hooked.
- Windows: Microsoft's documentation for every API used, and the Detours technique for
  loading a DLL into a suspended process.
