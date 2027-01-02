# Command line and settings

Back to [Using PeerParty](../usage.md).

```
peerparty [-h|--help] [-V|--version]
peerparty [--room CODE] [--public] [--relay HOST:PORT] [--set key=value]... [--log-dir DIR] [--multi-instance] [--copy-saves] [--player N] [--why] [--hosted] [--split-screen [--instances N] [--layout horizontal|vertical|top2|bottom2|grid|monitors|slots:...] [--inputs auto|kbm|pad|xinput:N|wgi:ID|hid:ID,...] [--no-kbm] [--stagger smart|0..60] [--no-sync] [--fps 0|display|1/2|half|1/3|third|15..240] [--render-scale auto|33..100] [--no-upscale] [--no-vram-budget] [--no-cpu-balance] [--audio-per-display] [--audio-outputs AUTO|SINK,...] [--companion] [--names A,B,...] [--monitor N]] [--] <game.exe> [args...]
peerparty --saves <game.exe>
peerparty --copy-save FROM TO <game.exe>
peerparty --swap-saves A B <game.exe>
peerparty --reset-save N <game.exe>
peerparty --restore-save N BACKUP <game.exe>
peerparty --invite
peerparty --new-room
peerparty --net-test
peerparty --relay-server [BIND_ADDR]
peerparty --upload-logs
peerparty --pads
peerparty --firewall <game.exe>
peerparty --fix-firewall <game.exe> [--public]
peerparty --remove-firewall
peerparty --blocked | --block FINGERPRINT | --unblock FINGERPRINT|all
peerparty --friends | --friend FINGERPRINT | --unfriend FINGERPRINT|all
```

The PeerParty window's settings (`%LOCALAPPDATA%\peerparty\ui.json`: global ones and
each game's own) apply however the game is started: from the window, a shortcut or
Steam. `--set key=value` overrides one setting for a single run. A variable already set
in the environment wins over both.

| `--set` key | Values & effect |
|---|---|
| `name` | Player 1 display name (`PEERPARTY_NAME`). |
| `other_name` | Player 2 display name on this PC (`PEERPARTY_OTHER_NAME`). |
| `third_name`, `fourth_name` | Player 3 / Player 4 display names on this PC. |
| `player_name.<N>`, `name.<N>` | Display name for player `N` (`1`–`16`). |
| `auto_accept`, `invites` | `on\|off` — auto-accept invites (`PEERPARTY_INVITES=auto`). |
| `overlay` | `on\|off` — enable the in-game overlay. |
| `toasts` | `on\|off` — show notification toasts. |
| `effects` | `on\|off` — enable visual UI effects. |
| `voice` | `on\|off` — enable voice chat microphone/speakers (`PEERPARTY_VOICE`). |
| `steam_saves` | `on\|off` — seed SteamID-keyed saves from existing saves (`PEERPARTY_STEAM_SAVES`). |
| `draw` | `auto\|window\|ingame` — where to draw the overlay. |
| `mode.<service>` | `lan\|official\|online\|auto` (`online` is an alias for `official`) — per-service mode (`PEERPARTY_MODE_<SERVICE>`). |
| `network` | `peerparty\|official` — use PeerParty Network or Official Servers (`PEERPARTY_NETWORK`). |
| `room` | `CODE` (empty: off) — room code for internet play. |
| `relay` | `HOST:PORT` — zero-knowledge UDP relay server address. |
| `public` | `on\|off` — join/host as a public session. |
| `public_name` | Name shown in public sessions. |
| `public_voice` | `on\|off` — enable voice chat in public sessions. |
| `internet` | `on\|off` — allow internet play. |
| `language` | Locale code such as `de` (empty: system default). |
| `solo_compositor` | `on\|off` — [borderless window](splitscreen.md#borderless-window-for-a-game-played-alone) for solo play. |
| `screen.<method>` | `on\|off` — toggle a split-screen fitting method (see `PEERPARTY_SCREEN_OFF` below). |

Boolean `--set` keys accept `1`/`0`, `on`/`off`, `true`/`false`, and `yes`/`no` (case-insensitive).
Keys handled by `apply_set` (`auto_accept`, `invites`, `overlay`, `voice`, `steam_saves`, `toasts`,
`public`, `public_voice`, `internet`, and `effects`) also accept `auto` (treated as `on`);
`solo_compositor` and `screen.<method>` accept only `on`/`off` forms (no `auto`).

- Every game started through PeerParty plays on PeerParty's own multiplayer layers
  (EOS; Steam lobbies, P2P, friends and invites; PlayFab Party, Lobby & Matchmaking, and
  PlayFab's web API; Photon rooms; Unity's Authentication, Lobby and Relay), unless a
  service is set to the official servers. Everything works with no internet: see
  [Offline](layers.md#offline).
- `peerparty -h`, `peerparty --help` (or `/?` on Windows): print usage and command-line options and exit.
- `peerparty -V`, `peerparty --version`: print `peerparty <version> (<sha>)` and exit.
- Long options that take a value also accept `--flag=value` (for example `--room=CODE`, `--player=2`, or `--instances=2`).
- `--` ends option parsing before a `<game.exe>` path starting with `-`.
- `--instances N` accepts `1` to `16`: `--instances 1` is allowed for solo/testing (split-screen uses `2` to `16`), and passing `--layout` with `--instances 1` prints a note and has no effect.
- `peerparty --invite`: the game in front invites every other player to where it is.
  It says so, or fails (exit code 1) when no game took it. The window's "Invite local
  players" asks the game that was last in front.
  Bind it to a hotkey for games without an invite button.
- `--room CODE`, `--public`, `--relay HOST:PORT`: play over the internet with a room
  code, as a public session, or via a specific zero-knowledge UDP relay server.
- `--log-dir DIR`: write this run's logs to `DIR` instead of the default logs directory
  (creating `DIR` if needed, and skipping automatic old-log pruning).
- `--why`: print structured exit reason lines to `stderr` when the game exits or fails
  to start.
- `--hosted`: mark a split-screen launch as hosted inside the unified shell.
- `peerparty --new-room`: generate a room code for internet play.
- `peerparty --net-test`: check this PC's internet path (STUN, NAT type, and the DHT).
- `peerparty --relay-server [BIND_ADDR]`: run a zero-knowledge UDP relay for symmetric
  NAT / CGNAT peers (default `0.0.0.0:3479`).
- `peerparty --upload-logs`: upload recent redacted logs as a secret GitHub Gist via
  Device Flow.
- `peerparty --pads`: list the controllers the overlay reads and their buttons.
- `peerparty --firewall <game.exe>`, `peerparty --fix-firewall <game.exe> [--public]`,
  `peerparty --remove-firewall`: check (exits `0` if allowed, `1` if blocked), allow
  (private/domain, or public too with `--public`, as administrator), or remove Windows
  Firewall rules added by PeerParty.
- `peerparty --blocked | --block FINGERPRINT | --unblock FINGERPRINT|all`: manage
  public players you have blocked.
- `peerparty --friends | --friend FINGERPRINT | --unfriend FINGERPRINT|all`: manage
  friends allowed when `PEERPARTY_PUBLIC_FRIENDS_ONLY=1`.
- `PEERPARTY_INVITES=auto`: invites from other players are accepted at once. The
  default is `ask`: the game hears an invite arrived (where its SDK has
  that event), a notification appears, and the player accepts or declines in the
  overlay.
- `PEERPARTY_MODE_<SERVICE>=lan|official|auto` (`PHOTON`, `EOS`, `UGS`, `PLAYFAB`,
  `RALLYHERE`, `NAKAMA`, `ACCELBYTE`, `PROS`, `COHERENCE`, `LOOTLOCKER`, `BEAMABLE`,
  `NORMCORE`, `COLYSEUS`, `PRAGMA`, `BRAINCLOUD`, `HYDRA`, `BETHESDA`, `DEMONWARE`,
  `SHIFT`, `BLAZE`, `UBISOFT`, `GAMESPY`, `STEAM`, `GALAXY`, `DISCORD`, `XBOXLIVE`; and
  `STEAMID`, default `auto`: `lan` shows the game a SteamID of its own for
  this PC so players never share one, `official` keeps the one its steam_api gives, `auto` is
  `lan` unless the Steam client runs the game): PeerParty's own stand-in (your local network, room and public players), the service's official servers (the
  game meets real online players), or official when they answer and PeerParty's otherwise. Set by PeerParty from its settings,
  where every service is PeerParty's (`lan`) until changed; without the variable a service
  is PeerParty's too. `auto` and `official` leave the game's rooms on the service's servers,
  where PeerParty's overlay can't invite to them.
- `PEERPARTY_NETWORK=official` (the game page's switch, under the game's name: PeerParty
  Network or Official Servers; `--set network=official` for one run): the game talks to its
  own online services untouched. Every networking layer is off (each service's stand-in,
  host name redirection, the typed-IP forwarder, the HTTPS stand-ins, the game's curl,
  function swapping, invites, the call log, the SteamID of its own), every service's mode is
  `official`, and there is no LAN engine, room, public sessions or voice. Split screen,
  more than one copy, controllers, keyboard and mouse, windows, saves and the overlay still
  work. With it on, the game's Advanced services and networking parts don't apply; they
  do again with PeerParty Network (the default).
- `PEERPARTY_NAME`: the name other players see, in every service (Steam's persona name,
  EOS and GOG display names, PlayFab, Unity). Set from PeerParty's Settings ("Your
  name"); empty means the Windows user name, and a second copy on one PC adds " (2)".
- `PEERPARTY_OTHER_NAME`: the name a second copy of a game on this PC goes by instead
  of "name (2)" (the third and fourth stay "name (3)", "name (4)": other players again).
  Set from a game's page ("Player 2's name", shown only at two players or with an
  instance running); the first copy keeps `PEERPARTY_NAME`.
- Programs the game starts: PeerParty works out the game's install folder (its Steam
  library folder, Epic's install list, the folder under one of the window's game folders,
  Unreal's layout, or the program's own folder above ones named like `bin` or `Win64`;
  `PEERPARTY_GAME_ROOT` sets it) and goes into programs started from inside it, so a
  launcher or starter program in the game's folder passes PeerParty on to the game. The
  overlay goes to the program that loads a game SDK or opens a window of a game's size,
  and so does your player name: a starter never takes it, so the game isn't "Name (2)".
  Never followed: anything outside that folder, anti-cheat starters, installers of
  what the game needs (`_CommonRedist`, `vcredist`, ...), crash reporters, and anything
  the game starts once it has loaded a game SDK itself. PeerParty runs until the last of
  the game's programs in that folder ends, and hands back its exit code.
- `PEERPARTY_FOLLOW=1`: PeerParty goes into every program the game starts (on by itself
  in packaged games, for the programs of their own package) and keeps waiting until
  surviving followed child processes exit, even if they live outside the starter's folder.
- A `.bat` or `.cmd` in place of the exe (including via **Add game** in PeerParty):
  PeerParty reads it and starts the program it runs, with its arguments, folder and
  variables (`@echo off`, comments, `cd`, `pushd`, `set`, `start ""`, `%~dp0`, `%*` and
  `%1`..`%9`; one program line). Per-player placeholders (`%PEERPARTY_NAME%`,
  `%PEERPARTY_PLAYER%` 1-based, and `%PEERPARTY_PLAYER_SLOT%` 0-based) are expanded per
  launched copy in split-screen and `--player N` (unless overridden by `set` in the
  script). Java runtimes (`javaw.exe`, `java.exe`) spawned by a launcher before a game
  SDK loads are followed and waited on automatically even outside the starter's folder. A
  script that does more (`if`, `goto`, `call`, a second program) is refused with a
  message to start the game's .exe instead.
- A game that asks Epic's SDK whether Epic's launcher started it, and would restart
  itself through the launcher, is told to carry on when PeerParty started it.
- When a game exits with a non-zero code, its log says so with the modules on the
  caller's stack (`exit: ...`), which explains an `abort()` that leaves no crash dump.
- A Steam game started outside the Steam client needs its app id. PeerParty finds it in
  order: the `SteamAppId` variable (Steam sets it), the app manifest of the Steam library
  the game is in, a `steam_appid.txt` next to any program in the game's folder (the one
  PeerParty starts first), any Steam library's manifest whose install folder has the name
  of one of the exe's folders. Programs the game starts inherit the id, so next to a
  starter or next to the program it starts both work. When none has it and the game uses
  Steam (a `steam_api` in its folder; not Epic's or GOG's copies), the game's panel and
  the log say so: put a `steam_appid.txt` holding the id (the number in the address of
  its Steam store page) next to the game's program. The Steam client still has to be running, and stays in charge of the
  game's licence.
- `--multi-instance`: let a second copy start on the same PC: a named mutex that reads
  as a single-instance check (Unity's, or one whose name says "instance" or holds the
  game's program name; stores' and Windows' own are left alone) is made per copy, and
  FindWindow doesn't find the other copy's windows.
- `--split-screen`: start up to 16 copies on this PC in one shared split-screen
  window or spread across multiple monitors. Its options, keys and Layout Studio are under
  [Split screen](splitscreen.md).
- **Players' saves.** Player 1 plays with the game's saves where the game keeps them,
  as it does alone. Players 2 to 16 each have their own, in PeerParty's folder
  (`%LOCALAPPDATA%\peerparty\saves\<game>\player-N` on Windows, or under the Proton/Wine
  prefix's `drive_c/users/` folders on Linux): files the game keeps in
  `AppData\LocalLow`, `AppData\Local`, `AppData\Roaming`, Documents, Saved Games and
  Steam's `userdata`, its registry settings under `HKCU\Software\<company>` (Unity's
  PlayerPrefs), and its Steam Cloud files. A new player starts with none (the game
  starts fresh), unless "Start new players from Player 1's saves" is on. In the game's
  own folder a player reads the game's files and writes its own copies; the game's
  files are never changed. Nothing is written beside player 1's saves, so Steam Cloud
  and the game never see the other players' files. The game page's **Saves** card (shown
  with two players or more, or once a later player has saves) lists each player's saves
  and backups, copies or swaps them between any two players (`Copy`, `Swap`), resets a
  player (`Reset`: a fresh start, kept as a backup) and restores a backup; whatever is
  replaced is backed up first, the five newest backups per player are kept, and nothing
  changes while the game runs. Saves named by a player's id (its SteamID, PeerParty id
  or PlayFab id) are renamed to the other player's on the way. `Play solo` (or `Play as`
  on the game page, `--player N` on the command line) starts the game alone as that
  player, with its saves and name, in a normal window with voice chat; a player can only
  be playing once at a time. When where player 1's saves are isn't known yet (the game
  hasn't run with two players), **Pick save folder…** says so. The same on the command
  line: `--saves`, `--copy-save FROM TO`, `--swap-saves A B`, `--reset-save N` and
  `--restore-save N BACKUP`, players numbered 1 to 16. Saves made by an older PeerParty
  beside player 1's (`<save>.peerparty-2`) are taken over the first time the game uses
  that folder.
- `--copy-saves`: later players start from a copy of player 1's saves, for games that
  don't offer multiplayer from a fresh save: PeerParty copies them before the game
  starts (what the player had is backed up), and the game copies a folder it doesn't
  know yet the first time it uses it; saves under player 1's id (SteamID, EOS id,
  PlayFab id) become the player's own ids'. A save over 1 GB isn't copied. Without the
  flag nothing is copied, and `PEERPARTY_COPY_SAVES` is cleared, so a game library,
  shortcut or command-line start never copies unless asked.
- Player 1's own Steam saves: when the first copy is shown a SteamID of its own and
  that SteamID has no save folder yet (or only an empty one), it starts from a copy of
  the save of the id this PC used before: first one recorded in
  `identity\slot-0.previous` (an old identity is recorded there before it is retired),
  then, with no record, the newest-modified sibling save folder of a PeerParty SteamID
  that isn't another copy's (every candidate and the choice are logged), then
  steam_api's own. A save for the new id that already has files is never touched.
- `PEERPARTY_PLAYFAB=0` / `=1`: never / always answer PlayFab's web API locally
  (default: for games that ship or load PlayFab Party, Lobby & Matchmaking or the C SDK,
  decided at the first lookup since games sign in before loading them, and for any game
  when PlayFab can't be reached).
- `PEERPARTY_PHOTON=0`: leave Photon alone (by default, in a game started through PeerParty, Photon Cloud's hosts
  resolve to the LAN's Photon servers).
- `PEERPARTY_UGS=0` / `=1`: never / always answer Unity Gaming Services' Authentication,
  Lobby and Relay locally (default: for games that ship Unity's Lobby, Relay or
  Multiplayer SDK).
- `PEERPARTY_RALLYHERE=0` / `=1`: never / always answer RallyHere's web API locally, for the
  title's hosts (default: on once hosts are known, in [layers.md](layers.md)). `=1` without any host logs that
  they are missing and stays off. `PEERPARTY_RALLYHERE_HOSTS=host,host` names the hosts in
  place of the config file's, and `PEERPARTY_RALLYHERE_DIR=folder` reads the config and keeps
  its data in that folder instead of `%LOCALAPPDATA%\peerparty\rallyhere\<exe stem, lowercase>`.
- `PEERPARTY_VIVOX=0` / `=1`: never / always answer Vivox voice chat on the LAN
  (default: whenever Unity Gaming Services are answered locally, since Vivox would
  refuse that sign-in).
- `PEERPARTY_SEPARATE_SAVES=0` (the Saves card's "Shared with Player 1"): players 2 to 16
  play with player 1's saves, as one player would.
- `PEERPARTY_SAVE_PATHS=dir;dir`: more folders that are the game's saves (each player
  gets its own copy of them); `PEERPARTY_SHARED_SAVE_PATHS=dir;dir`: folders every
  player shares even where they'd be a player's own (a large mods folder in Documents).
- `PEERPARTY_PLAYER_SLOT=N` (0 is player 1), `PEERPARTY_SAVE_GAME`, `PEERPARTY_SAVE_SEED`,
  `PEERPARTY_SAVE_WATCH`: set by PeerParty for each copy (which player it is, the
  game's saves folder, "Start new players from Player 1's saves", player 1's copy noting
  where its saves are).
- `PEERPARTY_DEMONWARE=0`: PeerParty doesn't answer Demonware (Activision's online
  service), and the game reaches the real servers.
- `PEERPARTY_SHIFT=0`: PeerParty doesn't answer Gearbox SHiFT
  (`*.services.gearboxsoftware.com`, `*.services.gearbox.com`, and its local XMPP
  messaging channel), and the game reaches the real servers. `PEERPARTY_SHIFT_TRACE=1`
  logs redacted request and response payloads for SHiFT HTTP and XMPP calls (including
  through libcurl and WinHTTP).
- `PEERPARTY_LOOPBACK=1`: every socket binds to 127.0.0.1 and no beacons are broadcast,
  so copies on one PC meet only through the peer board and Windows Firewall never asks.
  The tests set it (and `cargo` sets it for what it runs, .cargo/config.toml).
- `PEERPARTY_PEERS=host[:port],...`: extra beacon targets for networks that broadcast
  doesn't cross (VPNs, other subnets).
- `PEERPARTY_SCREEN_OFF=method,...` (or `all`): turns off split screen's ways of fitting
  a game's resolution, window and mouse to its pane, to find which a game needs (the
  game page's Advanced, "Fitting to the pane", or `--set screen.<method>=off` for one
  run): `guess` (a saved resolution recognised in a settings file or registry value on
  the first run), `learned` (one learned in an earlier run), `unity` (Unity's saved
  screen values), `unity_setres` (Unity's `Screen.SetResolution`), `unreal`
  (`GameUserSettings.ini`), `options_txt` (a `Settings\options.txt` resolution), `modes`
  (display mode lists hold only the pane's size), `screen_size` (the screen's size reads
  as the pane's), `windowed` (exclusive fullscreen and display mode changes kept
  windowed), `swapchain_fit` (the window takes the size of the swap chain or device the
  game makes), `exclusive_fit` (the window takes an exclusive-fullscreen resolution),
  `frame_fit` (the window takes the size of frames stretched into it for 2.5 s),
  `display_change` (`WM_DISPLAYCHANGE` when the pane is resized) and `dpi` (DPI
  awareness). All are on by default.
- `PEERPARTY_SKIP=layer,...`: turns PeerParty layers off for a game that objects to
  one: `steam`, `eos`, `party`, `pfmp`, `playfab`, `galaxy`, `discord`, `photon`, `ugs`,
  `rallyhere`, `vivox`, `xboxlive` (the Xbox Live friends list), `xgameui` (Xbox invite
  screens in Microsoft Store games), `invite`, `padblock` (holding controllers back while
  the overlay shows), `present` (drawing the overlay inside the game), `ipfwd` (typed-IP
  forwarding to internet players, and the path to another PC's Photon servers; without it
  they're reached directly, which that PC's firewall must allow), `vlan`, `swap`, `dns`,
  `demonware`, `shift`, `blaze`, `ubisoft`, `gamespy`, `nakama`, `accelbyte`, `pros`,
  `coherence`, `lootlocker`, `beamable`, `normcore`, `colyseus`, `pragma`, `braincloud`,
  `odin`, `agora`, `hydra`, `bethesda`, `gfwl`, `steamown`, `curl` (the hooks on the
  game's own libcurl, in [libcurl.md](libcurl.md)), and `calls` (the call logging in SDK
  modules). PeerParty's game panel lists the layers marked for the game page under Advanced,
  Parts of PeerParty, each switched on unless turned off for that game. When a turned-off
  layer is one the game needs (it loaded that service's SDK or looked up its servers; the
  general layers always), the overlay's Network page says so (and Players, at its top),
  with what it costs and where to turn it back on, and Invite names it instead of asking
  to host first.
- `PEERPARTY_GAME=name`: the game key players meet under, normally the exe's name
  less a dedicated server's "server" word, with any build tail kept
  (`mygame_server` meets `mygame`, `MyGameServer-Win64-Shipping` meets
  `MyGame-Win64-Shipping`, `MyGameServer_x64` meets `MyGame_x64`); for a dedicated
  server whose exe differs from its client's in some other way (Valve's `srcds`, or a
  server named apart from its game).
- `PEERPARTY_DEDICATED=1` (or `0`): this program is (or isn't) a dedicated server.
  Normally PeerParty tells by itself: a program that starts a Steam game server and
  never Steam's client API is one, whatever its exe is called (some games run their
  own exe as a server, with a switch); otherwise its exe's name says so (a "server" or
  "dedicated" word before any build tail like `-Win64-Shipping-Cmd` or `_x64`, or
  `srcds` / `hlds`). A dedicated server takes
  an identity slot of its own (`server-N` in `%LOCALAPPDATA%\peerparty\identity`,
  named "<your name>'s server"), never a player's, so a server started before the game
  doesn't leave the player with a numbered name and a second copy's ids. Other copies
  list it in the overlay as a server.
- `PEERPARTY_VOICE=0`: PeerParty never opens the microphone or speakers for voice
  chat (EOS voice rooms and PlayFab Party chat, their data and text, and game-fed
  audio still work; Party reports the input and output as "not found").
- `PEERPARTY_STEAM_SAVES=0`: a game shown a SteamID of its own for this PC starts its
  saves keyed by SteamID afresh, instead of from a copy of the ones under its old
  SteamID (PeerParty's "Start from the game's existing saves", on by default). The
  copy is made once, the first time the game looks; the originals are only read.
- `PEERPARTY_STEAM_ACCOUNTS=1`: when players keep one shared SteamID (`STEAMID` mode
  `official`), also swap 32-bit account ids in game packets, not only whole SteamIDs.
  Off by default: a shared account id is usually a small number, and swapping it can
  mangle ordinary game data.
- `PEERPARTY_STEAM_WEB=0`: Steam's Web API host (`api.steampowered.com`) goes to Steam
  as it is, instead of PeerParty answering whether Steam is up; `=1` answers it in games
  that aren't Unity games too (only if the game's TLS trusts the system's roots).
- `PEERPARTY_STEAM_DUMP=1` (or a number of packets, default 400): log Steam game
  packets, lobby chat and lobby data each way in hex (the first 160 bytes), naming every
  SteamID or account id found in them and how it's encoded (`u64le`, `u64be`, `dec`,
  `dec16`, `acc u32le`, ...), and what the game is told for lobby members in order and
  the lobby owner. The first 60 each way are logged regardless, after that only ones
  holding an id. A diagnostic for games that still mix players up when players keep
  one shared SteamID; logs get big, so leave it off otherwise.
- `PEERPARTY_SWAP=inline`: swap SDK functions by hooking kernelbase's `GetProcAddress`
  instead of pointing the game modules' `GetProcAddress` imports at PeerParty (the
  default, which leaves Windows' own code untouched, for compatibility).
- `PEERPARTY_LIBRARY=<folder>` (the window only): the library shows only the Steam games
  in a folder laid out like Steam's (`steamapps\appmanifest_<id>.acf`, each with its
  `steamapps\common\<installdir>` holding an .exe, and covers in
  `appcache\librarycache\<id>_library_600x900.jpg`), and none of the PC's stores or game
  folders: for a recording or screenshot that mustn't show your own games. An
  `installdir` that is a full path lists a game installed elsewhere, so a real one can be
  started from among them.
- `PEERPARTY_HTTP_TRACE=1`: log the HTTP calls the game makes, through its curl or
  WinHTTP, to the services PeerParty stands in for (PlayFab, Unity Gaming Services,
  RallyHere, Xbox Live, Demonware, Gearbox SHiFT, Steam's Web API), with their URLs and
  bodies (up to 4 KB each; never their headers). Other hosts aren't logged.
  `PEERPARTY_XBL_TRACE=1` and `PEERPARTY_SHIFT_TRACE=1` do the same.
- `PEERPARTY_PATTERNS_DIR=folder`: the folder of pattern files to read instead of
  `%LOCALAPPDATA%\peerparty\patterns` (see [libcurl.md](libcurl.md)).

The same thing from a prompt (x64 or x86):

```
.\peerparty.exe "C:\Program Files (x86)\Steam\steamapps\common\Some Game\SomeGame.exe"
```

Or set that exe as a Steam launch option (`"…\peerparty.exe" %command%`). Logs go to
`%TEMP%\peerparty\logs\`. Grep for `module`, `call`, `callback`, and `dns`.

What the hook does:

- Walks modules already loaded at startup, then watches for later loads.
- Hooks Steamworks, PlayFab Party, PlayFab Lobby & Matchmaking, and
  PlayFab Core exports, and logs each call. Interface version strings and callback
  ids are included. Hot calls are throttled. For an SDK whose functions PeerParty
  already hands the game by name (steam_api, EOS, PlayFab Party and Multiplayer, Vivox), the game is handed
  each function's logging stub that way and the SDK's code isn't patched at all (some
  games check it); the `module` line says which (`calls_logged=`).
  `PEERPARTY_CALLS_SKIP=prefix,...` leaves exports whose names start with one of the
  prefixes (`*` for all) out of the logging, to find one a game objects to.
- Hooks `getaddrinfo`, `GetAddrInfoW`, `GetAddrInfoExA/W`, `gethostbyname`,
  `DnsQuery_A/W` and `DnsQueryEx`, and logs the hostname.
- EOS exports are logged the same way.
- Doesn't start a game at all when its program is an anti-cheat starter or has an
  anti-cheat module (.dll) beside it (`crates/app/sys/src/anticheat.rs`); an installer in a
  subfolder alone isn't enough.
- Stops the game if an EasyAntiCheat or BattlEye module loads, or, with the EOS layer
  on, when the game starts an EOS Anti-Cheat session (`EOS_AntiCheatClient_BeginSession`
  or `EOS_AntiCheatServer_BeginSession`). The SDK's other anti-cheat exports aren't a
  reason to stop (the shipping SDK has them even when the game never calls them); they
  fail as offline, like other calls the layer doesn't carry.
