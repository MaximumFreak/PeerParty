# SDK layers and offline play

Back to [Using PeerParty](../usage.md).

## EOS

In a game started through PeerParty, the EOS layer (`crates/hooks/hook_eos/src/eos`) works for any EOS game, x64 or x86, any SDK
version that keeps Epic's append-only struct rule:

- The game's own EOS SDK stays loaded. Lookups of EOS functions in it
  (`GetProcAddress`, `GetProcAddressForCaller`, delay-load) return PeerParty's
  functions, and static imports of it are patched. Game files don't change.
- Connect, Auth, UserInfo, ProductUserId / EpicAccountId, Lobby (+ Search, Details,
  Modification) and P2P are PeerParty's, on the shared LAN core (`crates/core/core/`). Every other
  function that could see a PeerParty id fails fast with the SDK's own result
  (`tools/eos_table.py` classifies all 635 functions in the 1.19 headers); the first call
  of each logs a `gap: eos <function>` line, so a game's log names what it uses outside
  the LAN layer. Platform,
  logging and string helpers stay with Epic's SDK.
- Copies of the same game (same EOS product id) find each other by UDP broadcast on
  port 47590 and connect over TCP. Each copy takes its own identity slot in
  `%LOCALAPPDATA%\peerparty\identity`: a signing key, whose hash is the player's id.
  A connection counts as a player's once that key has signed for it.
- Sessions (modification, search, details, active sessions, registered players,
  invites) and Presence (status, rich text, data, join info) are PeerParty's too. A
  session whose host set no address reads as the host's LAN IP on the other copies.
- Custom invites (`EOS_CustomInvites_*`): the payload a game sets with
  `SetCustomInvite` goes to the players it names in `SendCustomInvite` as a LAN invite;
  the receiver gets `CustomInviteReceived` and, once the player accepts it in the overlay
  (at once with auto-accept on), `CustomInviteAccepted` (what Epic's overlay sends).
  Request to join (send, accept, reject, the response) works the same way.
- Voice (`EOS_RTC_*`, `EOS_RTCAudio_*`, `EOS_RTCData_*`, the lobby's RTC room):
  rooms are LAN rooms (`crates/hooks/hook/src/voice.rs`, `crates/hooks/hook_eos/src/eos/rtc.rs`). Every LAN lobby has a
  room once the game uses lobby voice; participants, speaking, audio frames
  (`SendAudio` / `AudioBeforeRender`) and room data travel between the copies in it.
  Unless the game feeds and renders audio itself ("manual audio"), PeerParty records
  the microphone (only while a room is sending, and only frames with voice in them)
  through Windows' echo cancellation and noise suppression (the Voice Capture DSP;
  `PEERPARTY_VOICE_AEC=0` skips it) and plays the room's voices on the speakers. Voice
  travels as Opus (about 3 KB/s per speaker; a frame Opus can't take as it is goes as
  raw PCM). The device lists are Windows' own microphones and speakers;
  EOS's default is Sound settings' default device, and the game's device settings move
  PeerParty's microphone and speakers (AudioDevicesChanged fires when Windows' list
  changes).

## Steam

In a game started through PeerParty, the Steam layer (`crates/hooks/hook_steam/src/steam/obj.rs`,
`crates/hooks/hook_steam/src/steam/mm.rs`, `crates/hooks/hook_steam/src/steam/p2p.rs`,
`crates/hooks/hook_steam/src/steam/lan/mod.rs`) works for native C++ games and for wrappers (Steamworks.NET, Facepunch):

- steam_api hands out Steam's interfaces as objects with a vtable. PeerParty hands out
  stand-ins: PeerParty answers the lobby (ISteamMatchmaking), P2P (ISteamNetworking),
  friends and local SteamID methods, and every other method jumps straight to the real
  object, so Steam keeps doing the rest. Slot layouts for every interface version
  come from the Steamworks interface headers (`tools/steam_vtables.py`).
- Steam lobbies are LAN lobbies: create, search with Steam's filters, join, data,
  member data, chat, game server, owner changes, invites. P2P packets ride LAN
  channels, with `P2PSessionRequest_t` until the game accepts.
- The newer networking too (`crates/hooks/hook_steam/src/steam/gns.rs`): ISteamNetworkingSockets
  connections to a player's virtual port or to an IP:port (found among LAN players
  listening on that port), listen sockets, poll groups and socket pairs;
  ISteamNetworkingMessages; and ISteamNetworkingUtils reporting the relay network and
  ping data as available. Status changes go to the game's own callback function if it
  set one, else as Steam callbacks.
- Nothing is detected up front: whatever the game fetches gets PeerParty's stand-in,
  and the log says what PeerParty answers (`SteamNetworkingSockets012: PeerParty answers N
  of its M methods`). What PeerParty doesn't implement stays Steam's. Callbacks and call
  results reach the game through its own dispatch (registered `CCallback`/
  `CCallResult` objects, or ManualDispatch).
- The first copy of a game on a PC is shown a SteamID of its own for this PC (unless
  Valve's Steam client runs the game, or `STEAMID` mode is `official`), so players
  never share one; its saves keyed by SteamID start from a copy of the old ones. A
  second copy on the same PC gets a LAN one and a numbered name. Auth tickets between
  LAN players are accepted locally (LEGAL.md): a copy without Valve's Steam client puts
  a signed proof of its player on the end of its tickets, and a ticket for a player that
  isn't theirs is refused.
- Unreliable P2P (Steam and EOS) goes over UDP once a peer has answered a UDP ping;
  until then, or behind a firewall that blocks UDP, it stays on the TCP connection.

## PlayFab

In a game started through PeerParty, PlayFab (`crates/hooks/hook_playfab/src/playfab/party/mod.rs`, `crates/hooks/hook_playfab/src/playfab/mp/mod.rs`, `crates/hooks/hook_playfab/src/playfab/`):

- PlayFab Party: every `Party*` export of the game's Party DLL is PeerParty's; the real
  library never starts. A Party network is a LAN lobby, its descriptor serializes to
  `PP1-<guid>`, endpoints are its members, and endpoint messages ride LAN channels
  (`party:<guid>`), reliable or not as the game asks. State changes arrive through
  `PartyStartProcessingStateChanges` in the SDK's documented order. A user gets in
  with one of the network's invitations, checked by the copy that owns the network (a
  wrong one gets `UserNotAuthorized`, as from Party's service). Invitations can be
  revoked by their creator (or by anyone, when made that way). Layouts follow
  Party.h as mirrored by PlayFab's open-source Unity plugin
  (github.com/PlayFab/PlayFabPartyUnity) and Party_c.h from the C++ SDK
  (nuget.org/packages/Microsoft.PlayFab.PlayFabParty.Cpp.Windows).
- PlayFab Party chat (`crates/hooks/hook_playfab/src/playfab/party/chat.rs`): chat controls, text chat and voice chat.
  A chat control the game connects to a network is announced as a member attribute,
  so the other copies see it created and joined, the way endpoints appear. Text
  (`PartyChatControlSendText`, with its attached data) and voice ride the network's
  voice room (voice.rs, `rtc:party:<guid>`). Chat permissions work as Party.h says:
  none by default, both sides must allow audio, text needs the receiver's
  `ReceiveText`, and incoming audio and text can be muted per chat control. Audio
  input and output selections pick the microphone and speakers: the system default,
  the platform user's default (Windows' default communications device) or a device by
  its endpoint id (opened only while a connected chat control has them selected and
  isn't muted; "not found" when Windows has no such device); the capture,
  render and remote voice streams of Party's audio manipulation work without them.
  Talking indicators, render volume, language and options are kept. Transcription and
  text-to-speech report unsupported, translation and text filtering do nothing. A game
  that never makes a chat control sees Party exactly as before.
- PlayFab's web API: lookups of `<title>.playfabapi.com` resolve to a loopback address
  of the game's own process, where PeerParty answers HTTPS with PlayFab's JSON
  (models from github.com/PlayFab/CSharpSDK). The certificate is self-signed, made with
  Windows' own crypto; only the game's own check of that one certificate is told to
  trust it (crypt32's `CertGetCertificateChain` is hooked in the game). Nothing goes
  into a certificate store, and no other program is affected. The key lives in the
  user key container `peerparty-playfab`.
- PlayFab's newer C SDK (`PlayFabCore.*.dll`, github.com/PlayFab/PlayFabCSdk) uses
  the same service: its HTTP stack (libHttpClient, WinHTTP on Windows) sends the same
  REST calls, so the SDK's own code runs and only the host and certificate check are
  PeerParty's. Loading PlayFabCore turns the service on. The GDK (Xbox PC) build, which
  uses its own curl, is untried.
- Sign-in always succeeds, with PlayFab and entity ids from the player's LAN identity.
  Title data, profiles, CloudScript, catalogs, inventory, groups and telemetry succeed
  with nothing in them, as for a title with nothing configured. A CloudScript function
  that deletes the player's account (its name has "delete" and "account") deletes
  nothing and returns "Not needed while using PeerParty", which the game shows as the
  reason. Purchases, receipts,
  refunds, coupons, virtual currency, item grants, trades, consuming, moving or revoking
  items, opening containers and Economy v2's inventory changes fail as unavailable
  (`ServiceUnavailable`) in the Client and Server APIs, as they would offline, and so
  does the whole Admin API. The player's statistics
  and user data are kept on disk (`%LOCALAPPDATA%\peerparty\playfab\<game>\`),
  leaderboards list the player's own score, and LAN players are the friends list.
- Lobbies through the web API (`CreateLobby`, `JoinLobby`, `JoinArrangedLobby`,
  `FindLobbies`, `GetLobby`, `UpdateLobby`, `LeaveLobby`, `RemoveMember`,
  `DeleteLobby`, `InviteToLobby`) are the PlayFab Multiplayer library's LAN lobbies, so
  a game can mix the two (`tests/sdk/pf_rest_test.py`).
- Matchmaking tickets are LAN lobbies. Two tickets in one queue match when each is the
  other's oldest compatible ticket: a host pairs with a joiner whose role it has open,
  platform lists overlap, and text attributes both have (a password or co-op word, a
  mode) are equal. Numbers such as levels aren't compared. PlayFab's real rules live
  on its servers, per title, so this is an approximation.
- No open-source PlayFab server implementation exists to follow (PlayFab's open-source
  LocalMultiplayerAgent only hosts game servers), so this part is PeerParty's own.
- PlayFab Lobby & Matchmaking (`crates/hooks/hook_playfab/src/playfab/mp/mod.rs`): every `PF*` export of the game's
  `PlayFabMultiplayerWin.dll` is PeerParty's. A lobby is a LAN lobby whose connection
  string is `LBL-<id>`; search properties, lobby properties and each member's
  properties are its attributes. `PFMultiplayerFindLobbies` searches the LAN and
  applies PlayFab's filter and sort strings itself (`string_key1 eq 'x' and
  lobby/memberCount lt 4`, `distance{number_key1=5} asc`); the web API's
  `/Lobby/FindLobbies` searches the same lobbies, for games that search over REST and
  join through the library. Owners hand over when they
  leave. Matchmaking tickets go through the same matchmaker as the web API's; a match's
  arrangement string names the member who creates the lobby, and the others join it.
  Lobby invites go to the LAN player with that entity id. Game-server lobbies and
  tickets for several local players aren't carried. Layouts follow PFLobby.h and
  PFMatchmaking.h (github.com/PlayFab/PlayFabMultiplayerUnreal), checked against
  PlayFab's 1.7.2 Unity interop.

## Photon

In a game started through PeerParty, Photon (`crates/hooks/hook_photon/src/photon/`):

- Lookups of Photon Cloud's hosts (`ns.photonengine.io`, `ns.exitgames.com`,
  `*.exitgames.com`, `*.exitgamescloud.com`, `*.photonengine.io`, `*.photonengine.cn`)
  resolve to one copy of PeerParty on the LAN, which runs Photon's name, master and game
  servers inside the game's process on Photon's UDP ports (5058, 5055, 5056 and the
  27000-27002 alternatives). The first copy to look Photon up waits up to 3 s for a LAN
  peer that already hosts (lowest peer id wins), else hosts itself. Windows Firewall may
  ask to let the game accept connections the first time it hosts.
- Photon has no invites, so rooms go by code. The overlay's Players page shows the room
  you're in (code, who is there; the host publishes the member list in LAN presence so a
  joined player sees it too) with **Copy code**. **Invite** sends the code to the player;
  they get a row in their overlay and **Type it** closes the overlay and types the code
  into the game (it also goes on the clipboard). **Type a copied room code** does the
  same for a code copied from elsewhere. Typing is key presses by scan code
  (`crates/hooks/hook/src/invite/typing.rs`), so the game's code box must be focused first.
- Ported to Rust from Luxon Server (github.com/niansa/LuxonServer and
  gitlab.com/luxon_project/Luxon, BSD-3-Clause; `crates/hooks/hook_photon/src/photon/LICENSE-Luxon`): ENet,
  GpBinary 1.6 and 1.8, encryption (DH, and AuthOnce's secret), any app id signs in,
  regions, lobbies and room lists, create / join / join-random rooms, room and player
  properties, events (interest groups, the event cache), master client switch, leave.
  Photon Voice uses the same rooms. Bolt's Photon transport (udpkit.platform.photon:
  event 150 to one actor, punch info in events 80-82) needs nothing more. Fusion rooms
  that ask for "FusionPlugin" get PeerParty's (`crates/hooks/hook_photon/src/photon/fusion.rs`): Join / Start
  / ReflexiveInfo for Host, Server and Client mode, host-migration snapshots confirmed
  (Fusion 2.1's protocol 12 too: each peer's player in its Join, the host told which
  player each client is, and a Shared peer's master client request applied to the room);
  Shared mode is served by PeerParty's own Shared server (`crates/hooks/hook_photon/src/photon/shared.rs`;
  Fusion 2.1's V2 transport and simulation layout in `crates/hooks/hook_photon/src/photon/shared/v21/`):
  every player connects to actor 0 through the room
  (event 101), and the server keeps every networked object, takes updates only from an
  object's state authority, forwards RPCs, grants authority requests, follows the master
  client's scene and tells everyone who joined and left. No interest management (every
  player gets every object); Fusion 2 reliable data (`SendReliableDataToPlayer` /
  `SendReliableDataToServer`) is relayed (Fusion 1's isn't). Photon Chat is served by the master server (chat.rs) and TCP connections by
  host.rs (each becomes an ENet peer of the server's own), and so are WebSocket (`ws://`)
  connections (ws.rs). SQL lobby filters (WHERE and ORDER BY) are evaluated (sql.rs), and
  rooms with a PlayerTTL keep a dropped player inactive until it rejoins. Secure
  WebSockets (`wss://`, where Realtime v5 / PhotonClient 5.x signs in by default) end
  their TLS on PeerParty's local HTTPS server and go on to the plain WebSocket server
  (`crates/hooks/hook_photon/src/photon/wss.rs`); the name server then sends the client on over the protocol
  it asked for (UDP for Fusion 2.1). Datagram encryption isn't carried.
- Checked with Photon's own .NET client library (`tests/photon/run.ps1`). In a game's
  log look for
  `photon ns.photonengine.io -> ...`, `photon: serving on`, `a wss:// connection`, `signed in as`,
  `created room` / `joined room ... as actor N`.

## Unity Gaming Services

In a game started through PeerParty, Unity Gaming Services (`crates/hooks/hook_ugs/src/ugs/`), for games that ship Unity's Lobby,
Relay or Multiplayer SDK:

- Lookups of `player-auth.`, `lobby.`, `relay-allocations.` and
  `social.services.api.unity.com` and `wire.unity3d.com` go to PeerParty's local HTTPS
  service (the PlayFab one). Sign-in always succeeds as this copy's LAN player; lobbies
  are LAN lobbies (create, query, quick join, join by code, data and player data with
  their visibility, Wire events over a WebSocket); a relay allocation makes the host's
  copy the relay, and a join code finds it on the LAN. Unity Transport's own relay
  protocol (com.unity.transport, Runtime/Relay) is spoken, unencrypted, or inside DTLS
  (pre-shared key, as Unity's relays) for a game that forces a secure relay. Every
  allocation has its own random key, made by the host's copy and given only to the
  player it's for; the relay checks each Bind's HMAC with it.
- Vivox voice chat (Unity's Vivox package) goes over the LAN: players in the same
  channel hear each other, and in a proximity (positional) channel a player fades with
  distance as the game set the channel up and sounds from their side (left or right of
  where you face; in the middle if the game turns panning off). Mute, which channels
  the microphone goes to, channel volume and blocking work. The game's device lists are
  Windows' microphones and speakers (with Vivox's "Default System Device" and "Default
  Communication Device"); voice starts on the system defaults, follows the game's
  choice, and a device plugged in or out shows in the game's lists.
- Trust stays inside the game: Unity's TLS reads the Windows ROOT store itself, so the
  ROOT store the game opens lists PeerParty's certificate too (crypt32's `CertOpenStore`
  hooked in the game only). Nothing is installed in Windows' certificate stores.
- Cloud Save (player, public, protected and custom items, with write locks) and Remote
  Config are answered from disk (`%LOCALAPPDATA%\peerparty\ugs\<game>\`; put a
  `remote-config.json` there to give a game its settings), since the real ones would
  refuse PeerParty's sign-in. QoS and Matchmaker are left alone; WebSocket
  relays (WebGL only) aren't carried. References are in [docs/design.md](../design.md#sources).
- In a game's log look for `ugs: the game ships ...`, `tls: the game read the ROOT certificate
  store`, `ugs POST lobby.services.api.unity.com/v1/create`, `ugs relay: allocation`,
  `join code`, `Bind HMAC checks out`, `connected to host` (and `DTLS session with
  ... open` when the game forces DTLS); for voice, `vivox: PeerParty answers`, `vivox:
  joined channel`, `vivox: ... is in channel` and, in a proximity channel, `vivox: ... is
  N away ...: volume N%, pan P` (-1 left to +1 right); `voice: microphone '...'` and
  `voice: speakers '...' open` name the devices in use.

## RallyHere

In a game started through PeerParty, RallyHere (`crates/hooks/hook_rallyhere/src/rallyhere/`), for games whose sign-in,
sessions and notifications use RallyHere's web API over HTTPS. Every title has its own API
host, so nothing is answered until the game's hosts are known:

- Give the hosts in `PEERPARTY_RALLYHERE_HOSTS=api.example-game.invalid` or in the game's
  config file (`"hosts"`). Lookups of those hosts go to PeerParty's local HTTPS service, and
  its requests are answered there. A game whose libcurl is linked into its exe needs a
  patterns file for it, see [A game's own libcurl](libcurl.md). The mode `auto`
  is LAN for this layer (it doesn't probe the service); `official` leaves the layer out, so
  the game uses the real service.
- The game's files are in `%LOCALAPPDATA%\peerparty\rallyhere\<exe stem, lowercase>\` (the
  folder is named after the game's exe without `.exe`, in lowercase):

  ```
  config.json                  the title's hosts
  config\session\template.json GET /session/v1/template: the session templates
  config\session\regions.json  GET /session/v1/regions: the regions
  config\session\instance.json a session's instance: its settings' defaults
  config\config\kv.json        GET /config/v2/kv: the key-value settings
  harvested\...                what official mode kept, in the same layout (below)
  ```

  Each file is read once per run, as UTF-8 text of at most 256 KiB. A wrong type or a bound
  exceeded refuses the whole file, with one log line saying why. Keys starting with `_` and
  unknown keys are ignored, so a `_note` can say where the values came from. Strings are at
  most 1024 characters.
- `config.json` holds `hosts`, a list of host names, at most 16 (a port and a trailing dot
  are ignored). A refused config.json keeps the layer off for the run, even with
  `PEERPARTY_RALLYHERE_HOSTS` set: fix the file, or remove it to use those. Its `templates`, `kv` and `instance` keys, which held the
  title data before, are no longer read: the log says where each goes
  (`rallyhere: config.json's "templates" is no longer read: it goes in config\session\template.json`).
- The title data, one file per resource in a folder named after the API that answers it:
  - `config\session\template.json`: an object keyed by session type, at most 64 entries. Each
    is a session template with RallyHere's field names (the fields the web API documents;
    unknown fields are dropped). Templates are per game and nothing works without them: a
    session type with no template fails with RallyHere's error, and a `gap:` line in the log.
  - `config\config\kv.json`: an object of strings, at most 256 entries: the key-value
    settings the config service answers.
  - `config\session\regions.json`: a list of regions, at most 64, each with a `region_id` and
    optional `sort_order`, `custom_only` and `description`: what the regions route serves, in
    place of the one local region.
  - `config\session\instance.json`: `instance_startup_params`, an object whose values are
    strings or objects of strings, and `join_params`, with `public_conn_str` and
    `private_conn_str` as strings and `custom_data` an object of strings. Every hosted
    instance is rendered with these keys: the game's own values win, and a default fills in a
    key the game did not send. A default connection string is rewritten for a joiner only
    when it holds an address. With public sessions on, an instance the game hosts may hold at
    most 10,000 bytes (RallyHere's sessions; other lobbies stay at 1,000); a longer one is refused with
    RallyHere's error (413) and the log line `rallyhere: instance of session <id> refused (413)`.
- The examples, with made-up values, are in [docs/examples/rallyhere](../examples/rallyhere):
  `config.json` and the `config` folder.
- Official mode harvests the title's data. With `PEERPARTY_MODE_RALLYHERE=official` the game
  talks to the real service, and PeerParty copies what it sees of the title's data (session
  templates, key-value settings, regions and the shape of a hosted instance's settings, with
  every value left blank) into the `harvested\` folder beside config.json, in the layout of the
  `config\` folder: `harvested\session\template.json`, and so on. Nothing about you or other
  players is kept: no sign-in, tokens, inventory, friends, presence, ids or addresses. Files
  are written only in official mode, atomically, each validated and at most 256 KiB, and an
  identical file is not rewritten. Its curl calls are seen through the game's libcurl, so
  that needs its patterns file too.
- Precedence, per resource (the templates, the key-value settings, the regions, the instance's
  settings): your `config\` file, then your `harvested\` one, then nothing. A file that is
  refused (too big, not valid) counts as absent. The log says which was used:
  `rallyhere: templates from config\session\template.json` or
  `rallyhere: templates from harvested\session\template.json`.
- Troubleshooting. In `%TEMP%\peerparty\logs\` look for `rallyhere: config.json read: N hosts`
  (or `config.json refused: ...`), `rallyhere: PEERPARTY_RALLYHERE
  is on but no hosts are known`, `rallyhere <method> <host><path> n=` for each answered request
  (throttled), and `gap: rallyhere ...` for a route or a template that isn't answered. With
  `PEERPARTY_HTTP_TRACE=1` the calls to the title's hosts are logged with their bodies (up to
  4 KB each), which shows what the game sent and what came back. The game's own log shows what
  it did with those answers; compare the two.
- Voice through Epic works: a member of a session that asks for its Epic voice join gets a room
  named after the session (the same for every member) and its own EOS user id, then the game joins
  that room through the EOS layer, which puts the members in one LAN voice room (the same voice
  settings and `PEERPARTY_VOICE=0` apply). Voice through Vivox, and a team's voice room, aren't
  answered (the `voip` routes answer the unknown-route error, with a `gap:` line).
- Not supported: matchmaking tickets, voice other than through Epic (see above),
  inventory and DLC data (inventory reads empty, entitlements grant nothing, store writes are
  refused).

## Offline

(No internet at all, or the online services shut down):

- Steam: lobbies, P2P, NetworkingSockets, friends and invites are all LAN. Steam in
  offline mode is enough: `BLoggedOn` reports signed in in a game started through
  PeerParty, and in Unity games the Web API's "is Steam up" question
  (`api.steampowered.com/ISteamWebAPIUtil/GetServerInfo`) is answered by PeerParty, so
  a game that asks it every few seconds doesn't drop out of a LAN match when Steam is
  slow or the PC is offline. Other Web API requests still go to Steam.
- EOS: sign-in, lobbies, sessions, presence and P2P are PeerParty's; Epic's servers are
  never needed.
- PlayFab: answered locally as above, also for games that only use PlayFab's web API
  once `playfabapi.com` stops resolving.
- Photon: rooms are hosted by a copy on the LAN; Photon Cloud is never contacted.
- Unity Gaming Services: sign-in, lobbies, relays and Vivox voice are PeerParty's (QoS
  and other Unity services are not).
- RallyHere: sign-in, sessions, notifications and hosted instances are PeerParty's once
  the title's hosts are in its config (or `PEERPARTY_RALLYHERE_HOSTS`); no internet is needed.
- Finding each other: by UDP broadcast on the LAN, and copies on one PC also through a
  peer board (`%LOCALAPPDATA%\peerparty\peers`), which needs no network adapter at
  all.

When a player drops out of a match, the game's logs say whose side gave up:

- `lan traffic over the last 30.0 s with <peer> (...)`: every 30 s while the copies
  talk, what went each way on each channel (sent, got, read by the game, and when last),
  what waits unread, and the connection itself (UDP or TCP only, bytes queued to send,
  stale datagrams dropped).
- `lan: the game leaves lobby ... their links as it did:` and `steam-lan
  CloseSessionWithUser ...: the link as it did`: the same, at the moment the game itself
  leaves. A link still carrying packets a few milliseconds before means the game chose
  to leave (a check of its own failed); one that had gone quiet means the other copy
  stopped sending.
- `lan peer ... lost its connection` / `didn't come back within 10s`: PeerParty's own
  connection to that player dropped.
- `steam-web ...`: what PeerParty answered on Steam's Web API host, what it passed on to
  Steam and how long Steam took, and `steam-web: the game looks up api.steampowered.com,
  which goes to Steam as it is` when it isn't answered here.
