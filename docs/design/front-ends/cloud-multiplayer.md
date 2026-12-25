# Front ends: Cloud multiplayer and voice SDKs

Back to [PeerParty design](../../design.md#front-ends).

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
