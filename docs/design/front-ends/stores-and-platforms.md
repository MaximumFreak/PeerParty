# Front ends: Stores and platform SDKs

Back to [PeerParty design](../../design.md#front-ends).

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

### Discord Game SDK & Social SDK (`crates/hooks/hook_discord/`, `crates/hooks/hook/src/discord.rs`)

- **Discord Game SDK** (`discord_game_sdk.dll`): `DiscordCreate` (SDK v2 and v3) hands
  out a stand-in `IDiscordCore` whose managers back the current user, relationships, rich
  presence, activity invites and joins, lobbies (metadata, members, search, and lobby P2P
  messaging), direct peer networking, overlay toggle callbacks, local file storage, and
  achievements over PeerParty's LAN mesh. `IDiscordStoreManager` answers as offline (no
  SKUs or entitlements unlocked).
- **Discord Social SDK** (`discord_partner_sdk.dll`): detected by `Discord_RunCallbacks`
  and `Discord_Client_Init` / `Discord_Client_Connect`, and wired through export-name
  swap (`crates/hooks/hook/src/sys/swap.rs`) while reusing the DLL's own `Discord_Alloc` / `Discord_Free` for
  allocated strings and spans. Backs `Discord_Client` auth/provisional accounts, LAN
  friends/relationships, rich presence and activity invites, secret-based lobbies with
  metadata, lobby and direct messaging over LAN channels, and local voice call state.

### GOG Galaxy (`crates/hooks/hook_galaxy/`, `crates/hooks/hook/src/galaxy.rs`)

- C++ SDK exports `User()`, `Friends()`, `Matchmaking()`, `Networking()` (in the galaxy::api namespace) and the listener
  registrar hand out stand-ins; `ProcessData()` runs PeerParty's listener calls after
  the real one. The DLL's file version picks the vtable layout (every SDK from 1.57 on),
  checked against the DLL's own vtables through MSVC RTTI. An older SDK's shape of a
  method (before per-call listeners, a user argument or a savegame type) is answered as
  the newest one, its results going to the global listeners; a listener whose callback
  had fewer arguments then is called with that many.
- Carried: sign-in, user data, friends, persona names, rich presence, invites, lobbies,
  P2P, chat, stats and achievements on disk, storage and cloud saves on disk, tokens.
  IApps (DLC) stays with Galaxy. Game servers aren't carried.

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
