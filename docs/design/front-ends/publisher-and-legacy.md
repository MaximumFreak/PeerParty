# Front ends: Publisher backends and legacy multiplayer

Back to [PeerParty design](../../design.md#front-ends).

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
- Those whose Secure server keeps their matches (`GameSession`, `0x2A`,
  `quazal_classic_matches.rs`) share them through LAN presence, without the host's addresses
  (`shared_matches.rs`). A player whom a host adds to its match is told by the server
  (`Notification`, `0x0E`), as the game waits for that instead of asking to join. Quazal's
  protocols are numbered below 100; from there on each game numbers its own, and one PeerParty
  does not know is refused.
- Their invites (`invites.rs`) are text messages to a friend that hold a match's number
  (`MessageDelivery`, `0x1B`). One goes to the friend's copy as a PeerParty invite with the match
  itself, and that copy's Secure server hands it to its game, which asks the player: the overlay
  does not offer it.
- Some of them ask `gconnect.ubi.com:3074` (GameConnect, `gameconnect.rs`) for their servers
  first, and find online matches with Agora, Ubisoft's layer over Demonware's lobby (`agora/`,
  no relation to the Agora RTC voice SDK): a sign-in on TCP 3081 and the lobby on TCP 3105, both
  on this copy's loopback address. Matches are shared through LAN presence, private ones
  only with the players their host invites, without the host's addresses. The game checks that
  Ubisoft signed the sign-in's certificate;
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

### Games for Windows Live / GFWL (`crates/hooks/hook_gfwl/src/gfwl/`)

- In-memory stand-in for `xlive.dll` when a 32-bit game statically imports `xlive.dll`
  and no real `xlive.dll` is present on disk. Allocates a synthetic module handle page
  (`0x5A4D`), patches `xlive.dll` IAT ordinal imports directly, and intercepts
  `GetModuleHandle*`, `LoadLibrary*`, and `GetProcAddress` for `xlive.dll` so nothing
  needs to be placed on disk.
- Dispatches ordinal-mapped Win32/XLive entry points for local identity, XNet session
  addressing (`XNADDR` / `XNKID`), session creation and enumeration, presence
  enumeration, listener-area notifications, QoS lookups, user contexts/properties, and
  protected buffers (`pbuffer`).
- Marketplace, purchase, DLC, and license checks (such as `XLiveVerifyArcadeLicense`)
  stay offline/denied (`LEGAL.md`).
- `PEERPARTY_SKIP=gfwl` turns it off.
