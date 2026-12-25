# PeerParty design

How PeerParty works: one LAN layer under the multiplayer SDKs a game already ships.
docs/usage.md covers using it; this file covers the architecture, each SDK layer, and
what is and isn't carried.

## Contents

- [The idea](#the-idea)
- [Starting a game and hooking](design/startup-and-hooking.md)
- [The LAN core](design/lan-core.md) (`crates/core/core/`)
- [Front ends](#front-ends)
- [Networking, HTTPS trust, and official servers](design/networking-and-trust.md)
- [The overlay and split screen](design/overlay-and-splitscreen.md)
- [The app UI, updates, and Windows Firewall](design/app-updates-and-firewall.md)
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
      │               and 32 extracted hook crates (`crates/hooks/hook_*/`)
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

## Starting a game and hooking

Moved to [docs/design/startup-and-hooking.md](design/startup-and-hooking.md).

## The LAN core (`crates/core/core/`)

Moved to [docs/design/lan-core.md](design/lan-core.md).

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

## Networking, HTTPS trust, and official servers

Moved to [docs/design/networking-and-trust.md](design/networking-and-trust.md).

## The overlay and split screen

Moved to [docs/design/overlay-and-splitscreen.md](design/overlay-and-splitscreen.md).

## The app UI, updates, and Windows Firewall

Moved to [docs/design/app-updates-and-firewall.md](design/app-updates-and-firewall.md).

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
