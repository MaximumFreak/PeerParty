# Using PeerParty

The PeerParty window, the command line and its settings, what each SDK layer does, the
overlay, and internet play. [README.md](../README.md) has the overview.

A note on words: "LAN" in the SDK guides ("a LAN lobby", "LAN players") means
PeerParty's own lobbies and players in place of the online service's. They run on your
local network and, with a room code or public sessions, over the internet too. "Local
network" always means only the PCs on your own network.

## Guides

| Topic | Contents |
| --- | --- |
| [The PeerParty window and updates](usage/window.md) | Library, Play together, Settings, first-run setup, keyboard/controller navigation, languages, portable mode, and in-app updates. |
| [Command line and settings](usage/cli.md) | CLI flags, `--set`, `PEERPARTY_*` environment variables, `.bat`/`.cmd` wrappers, player saves, anti-cheat checks, and hook behavior. |
| [SDK layers and offline play](usage/layers.md) | Per-SDK usage and log diagnostics for EOS, Steam, PlayFab, Photon, Unity Gaming Services, RallyHere, offline mode, and drop diagnostics. |
| [Split screen and borderless window](usage/splitscreen.md) | Solo borderless window mode, 2–16 player split screen, layouts, multi-monitor placement, frame pacing, Unified Zoom-Out Shell, and compositor options. |
| [SteamOS and Linux](usage/steam-deck.md) | Automatic Proton/container discovery, shared runtime directories, Gamescope vs. Desktop Mode multi-monitor, `evdev` input, and audio/save isolation. |
| [A game's own libcurl](usage/libcurl.md) | Pattern files for statically linked libcurl and certificate pinning for PeerParty's local HTTPS service. |
| [Internet play and public sessions](usage/internet.md) | Room codes, NAT traversal, Windows Firewall checks and fixes, opt-in public sessions, blocking players, and LAN-first path switching. |
| [The overlay and invites](usage/overlay.md) | Hotkeys, controller chords, Players/Network/Split screen pages, input blocking, Xbox Game Bar handling, rendering, and friends/invites. |

## Related docs

- [docs/env-vars.md](env-vars.md): complete `PEERPARTY_*` environment variable reference.
- [docs/internet-dht.md](internet-dht.md): how internet room codes work over the DHT.
- [docs/public-sessions.md](public-sessions.md): public sessions and how addresses stay hidden.
- [docs/testing.md](testing.md): automated tests and reporting game behavior.
- [docs/design.md](design.md): architecture, LAN core, SDK front ends, and safety rails.
