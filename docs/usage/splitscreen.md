# Split screen and borderless window

Back to [Using PeerParty](../usage.md).

## Borderless window for a game played alone

For a game that insists on exclusive fullscreen: on its page, under Advanced, "Window",
turn on **Show in a borderless window** (shown when the game isn't set to split screen), or use
`--set solo_compositor=on|off` for one run. It is off by default, Windows only, and works
however the game is started (the window, a shortcut, a `.bat`, Steam). The game is drawn
in PeerParty's own window on the main monitor, so Alt+Tab and the overlay work and a
lower resolution is scaled to the screen. The keyboard, the mouse and up to four
controllers reach it with nothing to assign. When controllers of different kinds are
connected together (one read through XInput and one that isn't, such as a PlayStation
one), each takes its place at its first press. Saves, name and online play are those of a
normal start, "play as" included. It takes the sync, FPS cap, render scale and upscaling
saved for the game's split screen (the in-game Performance tab saves there too).

- Only Direct3D 9 to 12, OpenGL and Vulkan games can be shown. A DirectDraw or Direct3D 8
  game stays black: turn the switch off.
- Each copy started outside split screen gets its own window: a second one opens in front of
  the first, and Alt+Tab goes from one to the other. The keyboard, the mouse and the
  controllers go to the copy in front only.
- The game is told it keeps the focus, so it goes on running after Alt+Tab.
- It adds up to a frame of latency.
- `--split-screen` ignores it. So do packaged Microsoft Store games, and a start while the
  same player is already playing the game.

## Split screen

Two to sixteen copies of a game on this PC share one borderless window, or spread across
multiple connected monitors, with one pane per player. Start them from a game's panel
(Players 2–16 with **Split screen** on, a layout, optional multi-monitor placement preview
where clicking a player tile moves them to the next monitor, and a primary monitor) or
from a prompt:

```
peerparty --split-screen [--instances 1..16] [--layout L] [--monitor N] [--inputs auto|kbm|pad|xinput:N|wgi:ID|hid:ID,...] [--no-kbm] [--stagger smart|0..60] [--no-sync] [--fps 0|display|1/2|half|1/3|third|15..240] [--render-scale auto|33..100] [--no-upscale] [--no-vram-budget] [--no-cpu-balance] [--audio-per-display] [--audio-outputs AUTO|SINK,...] [--companion] [--names A,B,...] <game.exe> [args...]
```

- `--instances N`: how many copies (1–16, default 2).
- `--layout horizontal|vertical|top2|bottom2|grid|monitors|slots:...`: side by side, top
  and bottom, two on top and one wide below (`top2`, the default at 3 players), one on top
  and two below (`bottom2`), a grid (`grid`, 2×2 at 4 and adaptive rows/columns up to 16),
  or `monitors` (**Across monitors**, which deals players evenly across all connected
  monitors and tiles each monitor on its own). `slots:x,y,w,h,fit,ratio,z[,p][,mM][,rDEG];...`
  is a layout of your own, one pane per player, in ten-thousandths of its monitor
  (`slots:0,0,5000,10000,fit,match,0;5000,0,5000,10000,fit,match,0` is side by side on
  monitor 0, `,m1` places a pane on the second monitor, and `,r90` / `,r180` / `,r270`
  rotates a pane clockwise without rotating the OS display): Layout Studio and the game
  panel's visual preview write one when you keep a layout, and the game's panel then shows
  it as Custom.
- `--monitor N`: the primary monitor the session opens on (1 the main one, 2.. the others,
  left to right). When a layout puts panes on more than one monitor (`--layout monitors`,
  or panes moved in the preview or Layout Studio), each used monitor gets its own
  borderless output window and independent GPU compositor thread matching that monitor's
  resolution, DPI, refresh rate and HDR mode.
- `--inputs auto|kbm|pad|xinput:N|wgi:ID|hid:ID,...`: what each player plays with, in
  player order. `kbm` the keyboard and mouse and never a controller (the session starts
  with that pane focused), `pad` a controller, `auto` (the default) a controller, passing
  over a player who has already been playing with the keyboard and mouse while another
  player has none, or a specific device pin (`xinput:N`, `wgi:ID`, or `hid:ID`).
- `--no-kbm`: controllers only (the panel's "Keyboard and mouse in games" off). The
  keyboard and mouse never reach the games; the overlay and the keys below still work.
- `--stagger smart|0..60`: how the copies after player 1 start. `smart` (the default,
  the panel's Advanced > Launch order "Smart (wait until ready)") starts each one once
  the one before has opened its window or drawn its first frame, 8 s at most, so heavy
  games don't fight over the CPU and disk at startup; a number waits that many seconds
  between copies, `0` starts them all at once.
- `--no-sync`: turns off **Sync games to screen** (the panel's Advanced > Split screen),
  which is on by default and keeps each copy from drawing frames faster than the
  session's window shows them.
- `--fps 0|display|1/2|1/3|15..240 (or half|third)`: caps each copy's frame rate (`0` /
  `display` matches the display refresh; `1/2` / `half` and `1/3` / `third` use hardware
  fractional VSync on the compositor for judder-free pacing on fixed-refresh displays;
  `15..240` sets a fixed FPS cap). Useful on high-refresh or non-VRR monitors so multiple
  copies pace evenly instead of fighting for full refresh rate.
- `--render-scale auto|33..100`: renders each copy below its pane's pixel size (`100`,
  the default, renders native; `auto` picks a balanced scale; `33%` gives exact 1/3
  scaling, e.g. 4K → 720p) to cut GPU load and render-target VRAM, then scales it up in
  the compositor.
- `--no-upscale`: turns off **Sharp upscaling** (single-pass contrast-adaptive
  sharpening when a pane is scaled up), using plain bilinear scaling instead.
- `--no-vram-budget`: turns off **Share GPU memory budget** (`PEERPARTY_VRAM_SHARE`),
  which by default reports each copy's fair share of VRAM so engines size their texture
  streaming pools without stuttering.
- `--no-cpu-balance`: turns off **Balance CPU cores** (`PEERPARTY_CPU_CORES` and
  Windows CPU Sets), which by default assigns preferred CPU cores per copy and trims
  reported worker core counts to reduce thread contention.
- `--audio-per-display`: routes each player's audio to the output associated with the
  monitor their pane sits on (Linux / PipeWire).
- `--audio-outputs AUTO|SINK,...`: sets per-player audio output sinks, in player order
  (`AUTO` keeps the default output for that player).
- `--companion`: starts the companion experience alongside the split-screen session.
- `--names A,B,...`: names of their own, in player order (a blank one keeps the usual:
  player 1 `PEERPARTY_NAME`, player 2 `PEERPARTY_OTHER_NAME`, then "name (3)").
- `--player N` is for one copy: it plays alone as player N (1–16), with that player's
  saves and name (**Players' saves**, in [cli.md](cli.md)). It can't be given with `--split-screen`,
  which gives each copy its player.

Each pane gets its own controller (assigned when a controller is first used, and kept
across unplugging), its own in-game overlay when that player presses the overlay
button, and its own audio and rumble. One controller read twice (a remapper's virtual
pad beside the real one) takes one seat. A game sees only its own player's controller,
whichever way it reads controllers, and keeps acting as the window in front while
another pane has the keyboard and mouse. While the focused pane's game holds its
cursor (an aiming game), the mouse stays inside that pane and its pointer hides; the
pointer also hides once the mouse has sat still for a moment while players are on
controllers. The overlay's **Split screen** tab (first, and where it opens unless an
invite waits) lists this PC's players: swap two players' controllers, free one for the
next controller pressed, or hand the keyboard and mouse to another player.

A player who presses a key in their pane (or clicks in it a few times) before using a
controller plays with the keyboard and mouse: the next controller used goes to another
player first, and to them only once the others have one.

The keyboard and mouse start with player 1 (or the player given them with `--inputs`)
and move when a player clicks a pane, presses `Ctrl+Alt+1`–`9` / `0` or `Ctrl+Alt+[`/`]`,
uses the overlay, or switches to a copy's window: not when a copy's window comes to the
front by itself as it opens. A pane whose copy hasn't started yet (copies start one after
another) says it's starting soon; once its copy runs and until its picture shows, that it's
starting.

Keys, with the session's window or a copy in front:

- `Ctrl+Alt+E`: opens or closes Layout Studio.
- `Ctrl+Alt+L`: the next layout.
- `Ctrl+Alt+Z`: the focused pane on the whole monitor, and back. Its game is told the
  monitor's size, as a layout change does, and goes back to its pane after.
- `Ctrl+Alt+1`–`9` and `Ctrl+Alt+0` (player 10), or `Ctrl+Alt+[` / `Ctrl+Alt+]` (previous
  / next player across all 1–16 panes): moves the keyboard and mouse to that player's
  pane, which says so.

**Unified Zoom-Out Shell** (`Shift+Tab`, controller Guide/chord, or `Ctrl+Alt+E` directly
into **Layout**): summoning the UI during a split-screen session smoothly zooms the live
games out into a framed **Live Stage** without resizing the running games, revealing one
top tab bar shared with the main window (`LB` / `RB` or click):

- **Session**: local players (mute, zoom), pending invites, LAN / online peers, and
  **Close Session**. Click the Live Stage (or press `Esc` / `B` / **▶ Resume**)
  to zoom smoothly back into fullscreen.
- **Layout** (live Layout Studio inside the hero stage): drag dividers/corners to resize,
  drag panes to swap, **Scale** (`Fit`/`Crop`/`Stretch`), **Ratio** (`Auto`/`16:9`/`16:10`/
  `4:3`/`21:9`), **↻ 0°/90°/180°/270°** (or `R`) to rotate a game inside its pane
  (swapping virtual render width/height on 90°/270° and rotating mouse coordinates, ideal
  for sideways laptops, tablets, or face-to-face tabletop play without rotating the OS
  display), **Trim bars** / **Fit pictures**, **Sound / Muted**, **Full Screen**, and
  single-screen multi-monitor editing (**`M1`** / **`M2`** previews and edits every monitor
  right on Monitor 1, plus **`→ M2`** / `M` to move a player across monitors).
- **Inputs**: live controller seats (`P1–P16`) that highlight in real time as buttons are
  pressed beside the running screens, seat swap/free, KB+M hand-off, and controllers-only
  toggle.
- **Performance**: real-time per-copy FPS & frame time, CPU %, OS threads, RAM working
  set, GPU VRAM vs. OS budget, capture path (`GPU Shared` / `DWM Window` / `Pixel Copy`),
  automatic diagnostic callouts (such as mismatched framerates across players, high VRAM
  usage, CPU load, or window fallback), and live VSync (`Full`/`1/2`/`1/3`/`Off`), FPS
  cap, Render Scale, and Sharp CAS upscaling controls.
- **Library**, **Play Together**, and **Settings**: live room code creation/copy/leave,
  public sessions, internet pause, and instant settings. Decoded library cover art is
  evicted automatically whenever you leave the Library tab or play so game RAM/VRAM stays
  free.

A game with a starter program (one that starts the real game and ends) stays in its
pane: each copy is all the programs it started from the game's folder. Players 2 to 16
have saves of their own from the game's first look at them (**Players' saves**,
in [cli.md](cli.md)). Voice chat uses the PC's microphone and speakers once, through player 1's copy:
the other copies send and play no voice. Closing the session's window (or Close all)
asks every copy to close and save; what still runs 6 seconds later is ended, at once if
asked again. PeerParty's exit code is player 1's, or another player's when theirs
crashed.

How the window shows the copies (the game panel's Advanced > Split screen):

- `PEERPARTY_COMPOSITOR`: unset (**Frames**, recommended) draws each copy's frames on
  the graphics card, from textures the copy shares with the window, and only falls back
  to a DWM thumbnail for a pane if GPU frame capture fails (another graphics adapter or
  device failure); loading panes stay on the starting placeholder until their first GPU
  frame arrives. `dwm` (**Game windows**) always shows the copies' own windows through
  DWM thumbnails, for a game whose pane stays black. `pixels` (**Pixels**) copies the
  frames through memory instead: slower, for trying that path.
- `PEERPARTY_DXVK=<folder>` (environment only): the folder of a DXVK release you
  downloaded (`1`: `%LOCALAPPDATA%\peerparty\dxvk`). A Direct3D 9 game's split-screen
  copies load its `d3d9.dll` and draw through Vulkan, so their frames reach the window as
  other games' do; for an older Direct3D 9 game whose panes stay black, without changing
  the game's folder. A `d3d9.dll` from DXVK already in the game's folder works the same
  with nothing set.

Split screen runs on both Windows and Linux / SteamOS (including Steam Deck and
Gamescope) for up to 16 local players, with per-player controllers (plus wheels/flightsticks
and multiple keyboards/mice on Windows, or `evdev` controllers plus shared keyboard/mouse
on Linux).
