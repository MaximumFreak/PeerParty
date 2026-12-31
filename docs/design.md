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
      │               and other SDK layers (27 Tier 2c crates total in `crates/hooks/hook_*/`)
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
  │  │        (`crates/core/protocol/src/ipc.rs` <-> `crates/hooks/hook/src/ipc.rs` <-> `crates/app/host/src/session_ipc.rs`)
  │  ├── Frames (Win32): `hook_video` copies backbuffer -> shared textures + GPU fences
  │  │        (`crates/core/protocol/src/frame_ring.rs` -> `crates/app/gfx/src/gpu/`)
  │  └── Frames (Linux): `vk_layer` (`libpeerparty_vk_layer.so`) sends DMA-BUF fds over
  │           0600 Unix socket (`crates/core/vk_proto/src/dmabuf.rs` -> `crates/app/gfx/src/dmabuf.rs` / `crates/app/gfx/src/vkblit/`)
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
     └── Internet (`crates/core/core/src/inet/`): DHT, UDP hole punch, encrypted tunnel,
         typed-IP forwarder (`crates/core/core/src/fwd/` <-> `crates/hooks/hook/src/net/ipfwd/`)
         (uses `crates/core/base/src/redact.rs` and `crates/core/base/src/own.rs`)
```

## Starting a game and hooking

Moved to [docs/design/startup-and-hooking.md](design/startup-and-hooking.md).

## The LAN core (`crates/core/core/`)

Moved to [docs/design/lan-core.md](design/lan-core.md).

## Front ends

Per-SDK front-end design notes are split into focused files under
[`docs/design/front-ends/`](design/front-ends/):

| File | SDKs covered |
|---|---|
| [stores-and-platforms.md](design/front-ends/stores-and-platforms.md) | Steamworks (`hook_steam`), Epic Online Services (`hook_eos`), Discord Game SDK & Social SDK (`hook_discord`), GOG Galaxy (`hook_galaxy`), Xbox Live (`hook_xboxlive`) |
| [cloud-multiplayer.md](design/front-ends/cloud-multiplayer.md) | PlayFab (`hook_playfab`), Photon (`hook_photon`), Unity Gaming Services & Vivox (`hook_ugs`, `hook_voice`), RallyHere (`hook_rallyhere`) |
| [publisher-and-legacy.md](design/front-ends/publisher-and-legacy.md) | Demonware (`hook_demonware`), EA Blaze / DirtySDK (`hook_blaze`), Ubisoft Connect / Quazal / Storm (`hook_ubisoft`), GameSpy (`hook_gamespy`), Gearbox SHiFT (`hook_shift`), WB Games Hydra (`hook_hydra`), Bethesda.net (`hook_bethesda`), Games for Windows Live / GFWL (`hook_gfwl`) |
| [baas-services.md](design/front-ends/baas-services.md) | Nakama (`hook_nakama`), AccelByte Gaming Services (`hook_accelbyte`), Prism Ray Online Services / PROS (`hook_pros`), coherence (`hook_coherence`), LootLocker (`hook_lootlocker`), Beamable (`hook_beamable`), Normcore (`hook_normcore`), Colyseus (`hook_colyseus`), Pragma Engine (`hook_pragma`), brainCloud (`hook_braincloud`) |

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
- Interfaces listed as gaps in the per-SDK notes under [docs/design/front-ends/](design/front-ends/), and anything a game's log names in a `gap:` line.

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
