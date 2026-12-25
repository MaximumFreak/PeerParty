# The app UI, updates, and Windows Firewall

Back to [PeerParty design](../design.md).

## The app UI (`crates/app/shell_ui/src/desktop/`, `crates/app/app/src/ui/`)

An egui window shown when peerparty.exe starts with no arguments. It lists Steam, Epic,
GOG and Xbox app installs and the player's own game folders, and starts games through
peerparty.exe with per-game options. Settings live in `%LOCALAPPDATA%\peerparty\ui.json`
and apply however a game is started.

- Three places: the library (`crates/app/shell_ui/src/desktop/library/`, a game's panel in
  `crates/app/shell_ui/src/desktop/game/`), Play together (`crates/app/shell_ui/src/desktop/together.rs`:
  player names and who can join, for every game) and Settings (`crates/app/shell_ui/src/desktop/settings.rs`,
  the overlay's look and keys, its controller chord recorded with the window's own controller
  reader); a first-run setup over the library (`crates/app/shell_ui/src/desktop/welcome.rs`:
  split screen, home, friends online, anyone online) writes its answers only at the end.
- The README's screenshots are made by two ignored tests (`readme_app_screenshot`,
  `readme_overlay_screenshot`) from made-up players and games with covers drawn in code.
- The look (`crates/app/ui_kit/src/theme.rs`, `widgets.rs`, `fx.rs`, `icons.rs`) is shared with the overlay.
  Light is plain coloured meshes, so it costs the same on the GPU window and in the
  overlay's software canvas: a two-Gaussian bloom round shapes, radial lights, a
  spotlight that follows the pointer inside a card (a fan from the pointer to the card's
  outline, so it keeps the rounded shape), a rim that catches it, exact gradients on
  rounded rectangles, and an electric arc when Play is pressed. Nothing animates on its
  own: transitions run only while they move, and effects are off with Windows'
  animation effects.
- Fonts are the system's (Segoe UI, its semibold, Segoe Fluent Icons or MDL2 Assets);
  another script's font (CJK, Thai, Indic, emoji) is read the first time a character
  needs it, through egui's font provider. egui's own fonts stay in the program behind
  those, for glyphs the system fonts lack (THIRD-PARTY-NOTICES.md).
- Keyboard and controller reach every control: egui's focus moves with the arrow keys
  and Tab and presses with Enter, and the controller is turned into those keys
  (`raw_input_hook`), except on the game grid, which moves its selection itself.
- Cost while a game runs: no frame unless something changed (the controller thread in
  `crates/app/ui_kit/src/pads.rs` wakes the window only on a change, a thread per game waits for it to end),
  the window minimizes when a game starts, and with a game running and the window
  behind it the process is in background mode (`PROCESS_MODE_BACKGROUND_BEGIN`; games
  start at normal priority regardless).
- Words come from `crates/app/rt/locales/*.txt` (`i18n.rs`, the `t!` macro): the system's
  display language unless one is chosen, English for any missing line, CLDR plural
  forms. A test checks every key the code uses is in English and every translation's
  `{values}` match.
- What the window asks of the operating system (the registry, icons, Explorer, the
  foreground window, languages, fonts, the animation setting, process priority) goes
  through `crates/app/app/src/platform/`: `windows.rs` and `linux.rs`. The game side
  (injection, the hook, the firewall, the overlay's windows) is Windows-only.

## Updates (`crates/app/app/src/update.rs`, `crates/app/sys/src/release.rs`)

Needs no signing key and never opens a web browser (essential on SteamOS Game Mode and
cleaner on Windows). On startup (and once a day while open) the window asks GitHub's API
for the latest release on the selected channel over WinHTTP on Windows or `curl` on Linux
(using the system's proxy settings and certificate checks); the setting is `check_updates`
in ui.json. What a download must be comes from that HTTPS answer: the `digest`
(`sha256:...`) and `size` GitHub gives for the platform asset (`peerparty.exe` on Windows,
`PeerParty-Linux-SteamOS.AppImage` on Linux). A release without a digest falls back to a plain
checksum file among its assets (`peerparty.exe.sha256`, `PeerParty-Linux-SteamOS.AppImage.sha256`,
`peerparty-release.txt` or `SHA256SUMS`; sha256sum's form or `sha256 <hex>` lines, read by
`crates/app/sys/src/release.rs`), fetched from github.com over HTTPS. With neither, the new version
is announced, the window says it can't check a download, and only the release page is
offered. Asset addresses must be on github.com. Nothing is signed: the check is that the
file is the one published in the project's GitHub release, as GitHub reports it.

- When a newer installable version is found on startup (and no game or other modal is
  open), a centered update modal prompts the player right away.
- Direct in-app download: clicking **Update and restart** streams the asset over HTTPS
  directly into a temporary staging file via WinHTTP (Windows, HTTPS→HTTPS redirects only)
  or `curl` (Linux, `--proto =https`), showing live progress and supporting cancellation,
  and accepts it only if it has the right magic header (`MZ` / `\x7fELF`), size, and
  SHA-256.
- Install: only with no other copy running from the same binary (no game), automatically
  after a user-initiated download verifies (or on the player's click if games were
  running). Rename the running binary to `.old`, copy/stage the new one in, check it
  again, start it with `--updated`; any failure renames the old one back. The new process
  deletes `.old` (retrying while the old window closes; a later start retries).
- In another app's add-on folder (an `extension.yaml` beside the binary) the window only
  says to update the add-on, which ships its own copy.
- No scripts, PowerShell or installers run, and the exe isn't code-signed (an
  Authenticode certificate would be a later option against SmartScreen).

Publishing a release: the release script builds `peerparty.exe`,
writes `peerparty.exe.sha256` beside it and publishes both in a GitHub release tagged
`v<version>`. Set the workspace `version` in `Cargo.toml` to that version before
building: a copy updates when the tag is higher than the version built into it. GitHub
adds its own SHA-256 to each asset; the `.sha256` file is the fallback. Published by
hand, attaching `peerparty.exe` (that exact name) is enough.

## Windows Firewall (`crates/app/sys/src/firewall.rs`)

- The check reads the rules from the registry (the firewall service's store, then Group
  Policy's) and the network profile in use from `INetFwPolicy2`; it takes about 10 ms.
  A game is blocked when an enabled inbound Block rule for its exe (TCP, UDP or any
  protocol, not narrowed to ports, addresses or a service) covers the profile in use, or
  that profile blocks all incoming connections. Block beats Allow, as in Windows. With
  no Allow rule for TCP and UDP and inbound blocked by default, a gentler note shows.
- The exe checked is the game process's own image (a starter program hands over), not
  peerparty.exe, whose sockets carry none of the game's traffic. Xbox app games are
  skipped: their rules belong to the package.
- The fix runs `peerparty --fix-firewall` elevated (`runas`): PowerShell's NetSecurity
  disables the game's local Block rules on the chosen profiles, replaces PeerParty's own
  earlier rules, and adds `peerparty: game.exe` for TCP and for UDP (group `peerparty`;
  `--remove-firewall` deletes the group). Block rules are
  turned off, not deleted. Declined or failed (an administrator account can't see a
  mapped drive peerparty.exe runs from): the "Allowed apps" control panel opens, or
  `wf.msc`. The overlay rechecks every 20 s and right after a fix.
- LAN dial timeouts (`crates/core/core/src/mesh/`): three timed-out connects to a peer within a minute,
  with none succeeding, mark it unreachable; the state's `lan_unreachable` counts them.
  Since we hear that peer's beacons, the block is on their side.
