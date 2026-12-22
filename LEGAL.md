# Legal notes

This isn't legal advice, and it doesn't change the licence ([LICENSE](LICENSE)), which
comes with no warranty.

## What PeerParty is

PeerParty is an independent, open-source interoperability tool. It gives a game's
multiplayer calls (lobbies, presence, invites, sign-in, connections, voice) a backend
that runs between the players' own PCs, so a game can be played over a LAN, by several
players on one PC, directly with friends, and after its online services have closed.

## What PeerParty doesn't do

- **No game or SDK files.** The repository and the releases contain no game files and
  no vendor SDK binaries, headers or libraries. Game files are never modified: PeerParty
  works in the game's memory, for that run.
- **Store checks stay with the store.** A game's licence, DLC, entitlement and purchase
  queries (Steam's licence and DLC calls, Epic's Ecom, Galaxy's DLC calls, store
  inventories) go to the store's own software, or come back empty or offline. PlayFab's
  purchase, receipt, coupon, currency, grant, trade and inventory-change calls, and its
  whole admin API, fail as unavailable;
  its other web API calls that PeerParty doesn't implement get an empty success, which
  grants nothing. PeerParty doesn't unlock
  content. It uses the SDK the game loaded, and doesn't provide a replacement SDK or
  change SDK files on disk.
- **Sign-in is answered locally.** To play without the vendors' servers, PeerParty
  answers sign-in itself and doesn't contact the services it replaces:
  - a game's sign-in to Epic Online Services, GOG Galaxy, PlayFab, Unity and Photon
    succeeds as the PeerParty player, and the tokens handed back (EOS's auth and Connect
    tokens, PlayFab's session and entity tokens, Galaxy's tokens and encrypted app
    ticket) are PeerParty's own strings; PlayFab's entity-token check succeeds for that
    player, Galaxy reports its services connected, and Photon accepts every client;
  - Steam reports signed in; a Steam game server's logon succeeds at once and reports
    the server as not VAC-secure; and when no Steam client is in the game, PeerParty
    completes the game's own auth-ticket requests;
  - the sign-in between players (Steam's auth tickets, a game server approving a player)
    accepts every player PeerParty connects you to, as the owner of their copy, without
    asking Steam;
  - Xbox Live friends, profile, presence, privacy, Multiplayer Session Directory (MPSD)
    sessions and handles, Real-Time Activity (RTA) notifications, and Multiplayer Activity
    (MPA) queries are answered locally for the players PeerParty connects you to, with
    real privacy block/mute lists merged when reachable;
  - EOS sessions report sanctions as disabled, with no sanctioned players (Epic's
    sanctions query itself still fails as offline);
  - Demonware sign-in, lobby authentication and token requests succeed locally with
    PeerParty's own session tickets and tokens, and `bdDDL` checksum verification reports
    matching checksums; publisher files aren't bundled with PeerParty and are served only
    when already cached on the player's own PC;
  - Ubisoft's online services sign in locally as this copy's player: Quazal logins, and the
    sign-in and Demonware lobby of its Agora layer, with PeerParty's own tickets. In the game's
    memory, its check of the sign-in server's certificate takes PeerParty's too. The one
    privilege given is to play online; rewards and leaderboards come back empty;
  - RallyHere sign-in succeeds as this copy's player, and the tokens handed back are
    PeerParty's own; inventory reads come back empty, an entitlement check grants
    nothing, and store writes are refused;
  - Nakama sign-in succeeds as this copy's player with PeerParty's own session tokens,
    and friends, status, matches, parties, matchmaker, and local storage are answered
    locally for PeerParty's LAN players; in-app purchase, receipt validation, and
    subscription calls are refused and never grant entitlements;
  - AccelByte Gaming Services sign-in (IAM OAuth) succeeds locally as this copy's player
    with PeerParty's own JWTs, while sessions, parties, matchmaking, cloud saves, friends,
    and Lobby WebSocket notifications run over the local LAN; store, entitlement, wallet,
    order, payment, and e-commerce endpoints are refused.
  - Prism Ray Online Services (PROS / Hydra) endpoint discovery and sign-in succeed locally
    as this copy's player with PeerParty's own session tokens, while parties, sessions,
    join codes, friends, presence, cloud storage, async messaging, and Push WebSocket
    signaling run over the local LAN; entitlement and economy/offer endpoints are refused
    with `403` / `PERMISSION_DENIED` and never grant entitlements;
  - coherence 2.0 Cloud sign-in (`*.coherence.io` or configured self-hosted endpoints)
    succeeds locally as this copy's player with PeerParty's own session tokens, while
    rooms, worlds, lobbies, friends, presence, cloud storage, WebSocket push, and local
    Replication Server connections run over the local LAN; billing, store, and
    entitlement endpoints are refused with `403` / `ERR_CLIENT_PERMISSION` and never
    grant entitlements;
  - LootLocker Game API sign-in (`api.lootlocker.io`, `<domain_key>.api.lootlocker.io`,
    `*.lootlocker.io`, or configured custom hosts) succeeds locally as this copy's player
    with PeerParty's own session tokens, while player profile/lookup, friends, KV storage,
    player files, leaderboards, and progressions run locally; store, catalog, currency,
    wallet, purchase, grant, loot-box, receipt verification, and server/admin endpoints
    are refused with `403` and never grant entitlements;
  - Beamable Cloud sign-in (`*.beamable.com` or configured custom endpoints) succeeds
    locally as this copy's player with PeerParty's own session tokens, while lobbies,
    matchmaking, parties, friends, presence, chat, player stats, cloud saving, and
    WebSocket notifications run over the local LAN; commerce, payment, store, purchase,
    and entitlement endpoints are refused with `403` / `ERR_COMMERCE_REFUSED` and never
    grant entitlements;
  - Normcore Matcher traffic (`*.normcore.io` or configured custom endpoints) is
    answered locally for region discovery, room creation/join, Quickmatch room
    groups/codes, webhook stubs, and WebSocket signaling over the local LAN; billing,
    commerce, store, payment, and entitlement endpoints are refused with `403` /
    `ERR_COMMERCE_REFUSED` and never grant entitlements;
  - Colyseus matchmaking and WebSocket rooms (`*.colyseus.cloud`, `*.colyseus.dev`, or
    configured custom hosts) run locally over PeerParty LAN for relay and self-hosted
    room games with PeerParty's own room IDs, seat reservations, and reconnection tokens;
    billing, store, purchase, currency, wallet, entitlement, and admin endpoints are
    refused with `403` and never grant entitlements;
  - Pragma Engine (`*.pragma.gg`, `*.pragmaplatform.com`, or configured custom
    endpoints) backend info, login queue, account sign-in/session, parties,
    matchmaking, game instances, friends, presence, player data, telemetry, and
    WebSocket notifications run over the local LAN; order, payment, store, and
    entitlement endpoints or inventory grant/purchase mutations are refused with
    `403` / `ERROR_FORBIDDEN` and never grant entitlements;
  - WB Games Hydra (`*.wbgames.com`, or configured custom hosts) access, sessions,
    accounts, profiles, friends, parties, custom lobbies, matchmaking, `/batch`,
    Realtime WebSocket notifications, and local UDP rollback matches run over the
    local LAN; commerce, store, purchase, entitlement, transaction, billing, order,
    and payment endpoints and SSC verbs are refused with `503` and never grant
    entitlements;
  - brainCloud (`*.braincloudservers.com` or configured custom endpoints) `/dispatcherv2`
    authentication, player state, friends, presence, lobbies, chat, groups, entities,
    global entities, leaderboards, statistics, and RTT WebSocket notifications run over
    the local LAN; commerce, IAP, virtual currency, store, catalog, redemption,
    promotion, S2S, and entitlement-grant services and paths are refused with `403` and
    never grant entitlements;
  - Gearbox SHiFT (`*.services.gearboxsoftware.com`, `*.services.gearbox.com`) discovery,
    sign-in, profile, friends, presence, sessions, XMPP messaging/rooms and real-time
    notifications are answered locally with PeerParty's own tokens and LAN peers; store,
    entitlement, DLC and code-redemption queries come back empty or are refused as
    unavailable;
  - Games for Windows Live (`xlive.dll`) sign-in reports signed in locally as the
    PeerParty player with multiplayer privileges enabled, friends and sessions reflect
    PeerParty's LAN players, and content and marketplace queries come back empty or
    unavailable.
  - ODIN Voice (`odin.dll`, v1.x and v2.x C APIs) rooms, proximity audio, peer/room user
    data, peer messages, and sockets run locally over PeerParty's LAN voice rooms using
    PeerParty's own local tokens; no 4Players gateway or server is contacted.
  - Agora RTC (`AgoraRtcWrapper.dll`, Iris C API) channels, voice streams, local spatial
    audio, user accounts, audio device enumeration, and data stream messages run locally
    over PeerParty's LAN voice rooms without contacting Agora cloud servers.
- **No piracy.** PeerParty is for games you're licensed to run. Issues and pull requests
  about running unlicensed copies are closed.
- **No cheating.** PeerParty stops a game in which EasyAntiCheat or BattlEye loads, or
  that starts an EOS Anti-Cheat session while PeerParty's EOS layer is on. Don't use it in games whose online play is
  protected by anti-cheat.

## What it changes on your PC

PeerParty's own files live under `%LOCALAPPDATA%\peerparty` (or in a `peerparty-data`
folder beside `peerparty.exe` when portable mode is on), and its logs under
`%TEMP%\peerparty\logs`. Players 2–4's saves on this PC are in `saves\` there, and their
registry settings under `HKCU\Software\PeerParty\Saves`; nothing of theirs is written
beside player 1's saves. Outside those it writes only: copies of a game's saves under a
PeerParty player's identity, next to the originals, which are only read; player 1's
saves when you copy, swap, reset or restore them in PeerParty's Saves card or with
`--copy-save` and the like (what was there is backed up first, in `saves\`); the
settings file of an Unreal game played in split screen, with what the game saved there
but your own window mode and resolution kept; Windows
Firewall rules for a game, when you press **Fix** and approve Windows' prompt; the key
of its local certificate, in your Windows user's key store; and, while it starts an
Xbox app game, Windows' debug setting for that package, which it clears at once.
On Linux and SteamOS, PeerParty's logs live under `~/.local/share/peerparty/logs` (so
they survive reboots); when you choose **Add to Gaming Mode**, PeerParty copies itself
to `~/.local/share/peerparty` and writes a symlink at `~/.local/bin/peerparty`, a
desktop entry at `~/.local/share/applications/peerparty.desktop`, an icon at
`~/.local/share/icons/hicolor/256x256/apps/peerparty.png`, and a Non-Steam shortcut
with grid artwork in Steam's `userdata/<id>/config/shortcuts.vdf` (backing up the
existing file first as `shortcuts.vdf.peerparty.bak`) and `userdata/<id>/config/grid/`.
When you launch a multi-monitor split-screen session from SteamOS Gaming Mode, PeerParty
also updates `AllowDesktopConfig` to `0` on its existing shortcut in `shortcuts.vdf`
(creating `shortcuts.vdf.peerparty.bak` first if not already present), writes a temporary
one-shot handoff ticket (and a short-lived launch payload when starting a Steam game
through Steam's shortcut) under `~/.local/share/peerparty`, a transient autostart entry at
`~/.config/autostart/peerparty-handoff.desktop`, and in-memory runtime systemd user
drop-ins and a transient unit under `/run/user/<uid>/systemd/user/` (with short-lived
tmpfs coordination files `/run/user/<uid>/peerparty-handoff.active`,
`peerparty-curtain-dismiss`, and `peerparty-steam-session.pid`) so Plasma's desktop chrome
(and Steam's desktop autostart for non-Steam standalone games) stays out of the way during
the split-screen session; all of them are deleted automatically as the session starts or
exits, and the `/run/user` files also vanish on reboot.

The services PeerParty stands in for run inside the game's process, with a certificate
trusted by that process alone; nothing is installed in Windows' certificate stores.
PeerParty doesn't collect or forward account credentials, and its logs don't include
them unless you turn on a debug trace. Public sessions connect you directly to other
players, who can see your IP address, as in any peer-to-peer game; while they are on,
your address is also listed on the public BitTorrent DHT under the game's public topic.

## Your responsibility

Use PeerParty with copies of games you're licensed to run. Games' licence agreements and
platforms' terms may forbid running a game with third-party software, and a publisher or
platform may respond, for example by restricting an account. Use it at your own risk,
and not with accounts you can't afford to lose. Where PeerParty stands in for a service,
the vendor doesn't support it: don't contact them about problems it causes.

## Third-party code

Code taken from other projects keeps its licence beside it:

| Code | From | Licence |
|---|---|---|
| `vendor/retour` | retour (crates.io), with local fixes | BSD-2-Clause |
| `hook_photon/src/photon` (protocol layer) | Luxon and Luxon Server | BSD-3-Clause (`hook_photon/src/photon/LICENSE-Luxon`) |
| `hook_video/src/video/vkshaders.rs` (`VERT`, `FRAG`) | Dear ImGui's precompiled Vulkan shaders | MIT |

Every dependency's licence, and the notices those licences require, are in
[THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md), which also ships with each release.

## Trademarks

PeerParty is not affiliated with, endorsed by or sponsored by any of the companies
below, or by any game publisher. Their names are used only to describe what PeerParty is
compatible with.

- Steam and Steamworks are trademarks of Valve Corporation.
- Epic Games, Epic Online Services, Easy Anti-Cheat and Unreal are trademarks of Epic
  Games, Inc.
- Microsoft, Windows, Xbox, PlayFab and DirectX are trademarks of the Microsoft group of
  companies.
- GOG and GOG Galaxy are trademarks of GOG sp. z o.o.
- Discord is a trademark of Discord Inc.
- Photon, PUN, Bolt and Fusion are trademarks of Exit Games GmbH.
- Unity and Vivox are trademarks of Unity Technologies.
- EA is a trademark of Electronic Arts Inc.
- Ubisoft is a trademark of Ubisoft Entertainment.
- BitTorrent is a trademark of BitTorrent, Inc.
- PlayStation, DualShock and DualSense are trademarks of Sony Interactive
  Entertainment Inc.
- Nintendo and Nintendo Switch are trademarks of Nintendo.
- BattlEye is a trademark of BattlEye Innovations e.K.
- Gearbox and SHiFT are trademarks of Gearbox Software, LLC.
- Heroic Labs and Nakama are trademarks of Heroic Labs Ltd.
- AccelByte and AccelByte Gaming Services are trademarks of AccelByte Inc.
- Prism Ray Online Services (PROS) and Saber Interactive are trademarks of Saber Interactive Inc.
- coherence is a trademark of coherence ApS.
- LootLocker is a trademark of LootLocker AB.
- Beamable is a trademark of Beamable, Inc.
- Normcore is a trademark of Normal VR, Inc.
- Colyseus is a trademark of its respective owner.
- Pragma and Pragma Engine are trademarks of Pragma Platform, Inc.
- WB Games and Hydra are trademarks of Warner Bros. Entertainment Inc.
- brainCloud is a trademark of bitHeads Inc.
- ODIN and 4Players are trademarks of 4Players GmbH.
- Agora is a trademark of Agora, Inc.
- All other trademarks, game names and game artwork are the property of their owners.
  Screenshots and the trailer show games running through PeerParty only to show what it
  does.

## Contact

If you represent a rights holder and have a concern about anything in this project,
please open an issue on the repository, or report it privately as described in
[SECURITY.md](SECURITY.md) if it shouldn't be public. Concerns are answered promptly, and
material shown to infringe is removed.
