# Front ends: Extracted BaaS services

Back to [PeerParty design](../../design.md#front-ends).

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
