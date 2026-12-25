# The PeerParty window and updates

Back to [Using PeerParty](../usage.md).

## The PeerParty window

Double-click `peerparty.exe` (no arguments) for a window to pick a game and start it
through PeerParty. It opens where it was last left, at the size it had (maximized if it
was), or centred the first time and when that place is on a monitor no longer
connected. It finds what's installed on any PC:

- **Steam**: every library in `libraryfolders.vdf`, with Steam's cached box art.
- **Epic**: PeerParty's install manifests (`Data\Manifests\*.item`).
- **GOG**: GOG Galaxy's registry entries.
- **Game folders**: every subfolder of the folders in the list, `C:\Games` to begin
  with. Add others, or remove `C:\Games`, in Settings > Library. Folders starting with
  `.` are skipped. A folder's program is picked by `crates/app/scan/src/mainexe/`:
  a Unity game's exe, else one named after the folder, else the largest, skipping
  redistributables and old-renderer builds beside a newer one and ranking tools (an
  editor, a packer, a server) last. If it picks the wrong one, Change… under the game's
  Advanced > Program lists the others in its folder.
- **Recent**: every game peerparty.exe starts (from the window, a .bat or a Steam
  launch option) is noted in `%LOCALAPPDATA%\peerparty\recent.tsv`, except a test run
  (`PEERPARTY_LOOPBACK=1`).
- **Add > Add a game…** picks any .exe.

The sidebar has three places:

- **Library**: the games, as covers or a list, with filters (All, Recent, each store,
  Games folder, Added, Hidden) and a search (Ctrl+F) that looks through All whichever
  filter is picked (from Hidden, through the hidden games). A game's panel has its
  poster, Play, the number of players on this PC (at 2–16 a card with **Split screen** to
  keep every player in one shared window or across multiple monitors, its layout, monitor
  preview and what each player plays with, or separate windows at 2 players with **Second
  instance starts after**, and the players' names), **Copy Player
  1's saves to Player N** (or to the other players in split screen; shown at 2–16 players, or at 1 once an instance runs and Play
  has become **Start another instance**, and not while an instance counts down; for
  the next instance only: it turns itself
  off once used, when no instance is left at 1 player, and every time PeerParty
  starts, and warns that a save the new instance already has is replaced, with a
  backup kept), and **Player 2's name** (shown at 2 players, or once an instance runs;
  the name the second instance on this PC goes by, `PEERPARTY_OTHER_NAME`; players 3
  to 16 in split screen). While the
  second instance waits, Play reads **Start instance 2 now** and the Now playing card has
  Start now and Cancel. The Now playing card's **Close all** (after a yes) closes every
  game the window started, each instance: their windows are asked to close, and what
  still runs a few seconds later is ended. Then **Who can join you** (people on your network, with a
  Windows Firewall check and Fix; your room; public sessions; one line when two or more
  play on this PC, unless the firewall blocks the game), **This game's own
  settings** (invites, overlay, voice and saves for this game alone) and **Advanced**
  (multiplayer through PeerParty on or off, online services, PeerParty layers to turn
  off, "Meet players of", the program, extra arguments, the exact
  `peerparty` command and a .bat shortcut). A dot on a folded section says something in
  it differs from the recommended. Double-click or Enter plays; right-click for Hide
  and the shortcut.
- **Play together**: player names (yours, and players 2–16 on this PC) and who can join
  you in every game. People on your network always can; **Friends online** makes or
  joins a room code (copy, show, leave); **Anyone online** turns on public sessions
  (with the name strangers see, voice with them, and the blocked players; what
  strangers learn shows while it's on, or being turned on). Invites and voice chat are
  here too, and, once there's a room or public sessions, the **Internet play** switch
  that pauses them.
- **Settings**: General (language, lighting and animations, what the window does when
  a game starts), Overlay (on or off, notifications, the keys and controller buttons
  that open it, with **Record** for a controller chord, its size, button pictures and
  how it's drawn), Library (game folders, hidden games), Advanced (online services,
  existing saves under a new Steam player ID, logs, the first-run setup, Reset to
  recommended) and About. A running game takes the overlay's settings and Accept
  invites automatically from here within a second.

The first time the window opens it asks three things (language and name; how you play:
split screen on this PC, at home, friends online, anyone online; and what that means:
Player 2's name for split screen, voice and invites when something online is picked)
and writes them only when you press Start. Its last step says how to start split
screen and shows a new room's code to copy. Skip leaves everything as it was. A
`ui.json` from an older PeerParty counts as set up. Settings > Advanced > Run setup
asks again.

Mouse, keyboard and controller work everywhere. The controller works while the window
is the foreground window: on the game grid the d-pad moves, A plays, X goes to the
game's panel, LB / RB change the filter; elsewhere the d-pad moves between controls and
A presses them. B goes back, Y goes to the next place (Library, Play together,
Settings), and LB / RB also switch Settings' sections. The bottom line shows the
buttons while a controller is in use. A button held or pressed as the window comes to
the front (or in its first 0.4 s there) needs a fresh press, and A doesn't start
another game for 5 s after the controller started one. Keyboard: Tab and the arrow keys
move, Enter presses, Esc goes back. On handhelds, Big Picture / Gamescope sessions,
narrow windows, or when `PEERPARTY_COUCH=1` is set, the window switches to a
controller-first Couch layout with a top `LB`/`RB` navigation bar (`PEERPARTY_COUCH=0`
keeps the desktop sidebar).

The window speaks the Windows display language (English, German, Spanish, French,
Italian, Dutch, Polish, Brazilian Portuguese, Russian, Ukrainian, Turkish, Japanese,
Korean, and Simplified and Traditional Chinese; English for anything else), or the one
picked in Settings > General (`language` in `ui.json`, `--set language=de`,
`PEERPARTY_LANG`). The overlay follows it from the next game start. Logs and the
command line stay in English. The translations are in `crates/app/rt/locales/`, one file
per language; a missing line shows in English.

The window stays out of a running game's way: it draws only when something changes
(no timers while idle; controllers are read on a thread of their own, only while the
window is in front), it minimizes when a game starts (Settings > General > When a game
starts), and while a game it started runs with the window behind, the process drops to
background priority. Lighting and animations can be turned off in Settings > General;
they're off when Windows' animation effects are.

Settings live in `%LOCALAPPDATA%\peerparty\ui.json` (one that can't be read as
settings is kept as `ui.json.bad` before defaults replace it). The window is egui (Rust,
`crates/app/app/src/ui/`); what it asks of the operating system goes through
`crates/app/app/src/platform/`, and nothing in it is specific to one PC.

**Portable.** A `peerparty-data` folder beside peerparty.exe holds everything that
would go in `%LOCALAPPDATA%\peerparty` (`~/.local/share/peerparty` on Linux): settings,
players' identities, the stand-ins' saves, the hook DLLs. Settings > About > Keep
PeerParty's files beside peerparty.exe moves them there (or back) and restarts the
window; it refuses while a game PeerParty started still runs. Making an empty
`peerparty-data` folder by hand works too: PeerParty then starts fresh there. Games
started by a portable PeerParty keep their saves there as well (under Proton too: the
hook is given the folder as Wine sees it). Logs stay in the temp folder.

peerparty.exe is a Windows (GUI) program, so double-clicking it opens no console. From
a prompt it prints to that console; .bat files and Steam wait for it and get the
game's exit code (all 32 bits of it, so a crash reads as `-1073741819`, 0xC0000005).
When the game exits, PeerParty adds a line with the exit code, how long the game ran
and what a crash code means to the end of that run's log (`[peerparty 17:32:07] game
exited after 0.3 s with exit code 3221225477 (0xC0000005), crash: access violation`),
starting a log for it if the game died before the hook could open one. A game that
didn't start at all gets a log of its own saying why (`<exe>-<date>-<time>-peerparty.log`,
for example when PeerParty couldn't attach to it). PowerShell doesn't wait for GUI programs: use
`Start-Process -Wait` there if a script needs to.

## Updates

On startup (and once a day while open) the window asks GitHub whether a newer PeerParty is
out (Settings > About > Updates, where "Check for updates" turns it off and "Check now"
asks at once). When a newer version is available, an update prompt appears in the
PeerParty. Nothing downloads or installs by itself. **Update and restart** downloads the
release's platform asset (`peerparty.exe` on Windows, `PeerParty-Linux-SteamOS.AppImage` on
Linux) directly inside PeerParty over HTTPS (without opening a web browser) and checks
that it matches the magic header, size, and SHA-256 GitHub publishes for it. For a
release GitHub has no SHA-256 for, a plain checksum file published beside the asset
(`peerparty.exe.sha256` / `PeerParty-Linux-SteamOS.AppImage.sha256`) is used instead; with
neither, the window says it can't check the download and offers only the release page.
Nothing is signed. Once verified, PeerParty swaps the new binary into place (renaming the
running one to `.old`) and restarts; any step that fails puts the old one back. It waits
until no game runs through PeerParty and runs no scripts to update. A copy that came with
another app's add-on only says that a newer version is out: update the add-on to get it.
