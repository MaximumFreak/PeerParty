# SteamOS and Linux

Back to [Using PeerParty](../usage.md).

On Linux and SteamOS, the native `peerparty` binary runs Windows games automatically
through Proton (or Wine) alongside the Windows `peerparty.exe` and hook DLLs inside the
prefix:

- **Automatic Proton & container discovery**: for Steam library games, PeerParty reads
  `libraryfolders.vdf`, `appmanifest_*.acf`, `config/config.vdf` (`CompatToolMapping`),
  installed Proton / `compatibilitytools.d` runtimes, `SteamLinuxRuntime_sniper` /
  `soldier`, and `compatdata/<appid>`. For non-Steam games it also checks Heroic
  (`GamesConfig/*.json`) and Lutris (`games/*.yml`) before falling back to a persistent
  per-game prefix under `$XDG_DATA_HOME/peerparty/prefixes/<game>`. Override manually with
  `PEERPARTY_PROTON`, `PEERPARTY_WINE`, `STEAM_COMPAT_DATA_PATH`, or `WINEPREFIX`.
- **Container-safe shared files**: shared frame rings, input blocks and overlay buffers
  live under `/tmp/peerparty-<uid>` (or `PEERPARTY_RUNTIME_DIR`) so Proton's
  `pressure-vessel` sandbox always reaches them.
- **Multi-monitor & Gamescope**: on X11 / Desktop Mode, `libXrandr` discovers every
  connected display and opens one borderless Vulkan compositor window per active monitor
  with UV-cropped `Fit`/`Crop`/`Stretch`, PiP Z-order, X11 keyboard/mouse routing and
  live Layout Studio compositing. In SteamOS Game Mode, Gamescope exposes a single virtual
  display to the session; switch to Desktop Mode to span split-screen panes across
  multiple physical monitors.
- **Input, audio & saves**: `evdev` controllers are pinned by hardware serial (`EVIOCGUNIQ`)
  or physical topology (`EVIOCGPHYS`) with Steam Input virtual-pad deduplication; per-copy
  muting uses PipeWire/PulseAudio (`pactl`) across each copy's process tree; and
  Players 2–16 save isolation resolves Proton/Wine `drive_c/users/` folders automatically.
