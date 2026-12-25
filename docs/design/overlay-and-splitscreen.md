# The overlay and split screen

Back to [PeerParty design](../design.md).

## The overlay (`crates/app/host/src/`, `crates/hooks/hook_video/src/video/`, `crates/hooks/hook_input/src/input/`)

- peerparty.exe draws the overlay: egui rendered by a small software rasterizer into a
  canvas, shown in a layered topmost window that never takes focus, or handed to the
  game through shared memory and drawn inside its frames (Direct3D 9, 10/11, 12 through
  D3D11On12, OpenGL, Vulkan) for exclusive fullscreen. The game process does no UI work.
- The hook and app talk over a pipe, one JSON line per message (state, open / close,
  invite, accept, join, settings).
- While it shows, keyboard and mouse are taken by low-level hooks in peerparty.exe, and
  controllers are held still inside the game (XInput, DirectInput, raw-input HID,
  Windows.Gaming.Input, GameInput, direct HID reads). peerparty.exe reads the
  controllers itself. Closed with a button down, it says so (`pads_held`), and the
  game's controllers stay held until peerparty.exe reads the buttons up (at most 1 s;
  the hook lets go after 2 s by itself).
- The game's own overlay calls (Steam's `ActivateGameOverlay*`, `EOS_UI_*`, Galaxy's
  invite dialog, the Xbox invite screens) open the matching overlay page, and games hear
  it open and close as their store's overlay.
- Its pages (`crates/app/overlay/src/lib.rs`) are for what can be done in the game now: Players (each
  player once, invites on the sender's row, the same A / X / Y buttons on every row),
  Network, and in a split-screen session Split screen first. How it looks and what
  opens it are PeerParty's settings: the session host looks at ui.json about once a
  second and takes the overlay's settings and auto-accept that changed there
  (`reload_prefs`), so a `--set` for the run stays until that setting is changed.

## Split screen (`crates/app/host/src/`, `crates/hooks/hook_video/src/video/`, `crates/hooks/hook_input/src/input/`, `crates/hooks/hook_saves/src/saves/`)

A split-screen session is one peerparty.exe (the session host, `crates/app/host/src/lib.rs`) running two
to sixteen copies of the game, each a normal PeerParty copy with its own identity, that
meet over the LAN core as copies on separate PCs would. The host owns the session's
output windows (one per active monitor), the controllers, the keyboard and mouse, and the
layout. Both Windows (Direct3D 11 GPU compositor) and Linux / SteamOS (X11 + Vulkan
compositor with automatic Proton/SLR launch) share the same session host and protocol.

- **Unified GPU shell & per-monitor compositor** (`crates/app/app/src/ui/shell_win/`, `crates/app/shell_ui/src/lib.rs`,
  `crates/app/perf/src/lib.rs`, `crates/app/gfx/src/gpu/mod.rs`, `crates/app/gfx/src/gpu_egui.rs`,
  `crates/app/display/src/x11/mod.rs`, `crates/app/gfx/src/vkblit/mod.rs`). On
  Windows, PeerParty's own window runs natively on Win32 + Direct3D 11 (`crates/app/gfx/src/gpu_egui.rs`)
  with a single top-tab shell out-of-game and in-game; launching split screen evicts
  decoded library cover art (`forget_all_images`) and runs `SessionHost` in-process. Each
  active monitor gets its own borderless output window and independent GPU thread so
  monitors with mixed resolutions, DPI scaling, refresh rates and SDR/HDR modes never
  throttle one another. Each output renders four layers in one pass: Layer 0 `egui`
  underlay, Layer 1 game panes (with UV crop, Z-order, clockwise `0°/90°/180°/270°`
  shader UV rotation + swapped virtual render resolution + inverse mouse rotation, HDR
  scRGB vs SDR tone mapping, and a GPU `StageTransform` that smoothly zooms the live
  stage out into a framed viewport without ever resizing the games), Layer 2 Unified
  Zoom-Out Shell (`Session`, `Layout` with single-screen `M1`/`M2` multi-monitor stage
  mirroring, `Inputs`, `Performance` with ~2 Hz CPU/RAM/VRAM/threads/FPS telemetry and
  mismatch diagnostics, `Library`, `Play Together`, `Settings`), and Layer 3 virtual
  cursors. DWM thumbnails are only used when GPU frame capture fails for a pane (another
  graphics adapter, handle duplication, or device failure) or when the user explicitly
  picks `PEERPARTY_COMPOSITOR=dwm`; panes waiting for their first GPU frame stay in the
  starting state instead of registering temporary thumbnails. On Linux / SteamOS, each output
  opens a Wayland or X11 borderless window placed via `libXrandr` (`crates/app/display/src/x11/mod.rs`)
  and presents zero-copy DMA-BUF frames (or shared CPU pixel frames as fallback) through
  Vulkan (`crates/app/gfx/src/vkblit/mod.rs`) with UV cropping, rotation, stage zoom, Z-order sorting, and
  alpha-composited Unified Shell overlays.
- **Frames** (`crates/core/protocol/src/frame_ring.rs`, `crates/core/vk_proto/src/dmabuf.rs`, `crates/hooks/hook_video/src/video/capture/mod.rs`,
  `crates/core/vk_layer/`, `crates/app/gfx/src/dmabuf.rs`, `crates/app/sys/src/linux_vk_layer.rs`). At each
  present, after the overlay is drawn, the hook copies the back buffer on the GPU into
  one of three shared textures and publishes the slot in a small shared-memory ring.
  Two shared fences do the waiting, both on the GPU: the window waits on the hook's
  content fence before sampling a slot, and the hook writes only a slot whose release
  fence the window has passed (it skips that frame's copy otherwise). Neither process
  ever waits for the other on the CPU. Direct3D 11 and 12 copy on the game's own device;
  Vulkan and OpenGL go through a Direct3D 11 device of PeerParty's own on the same
  adapter; Direct3D 9Ex opens a texture shared by that device, and plain Direct3D 9 reads
  its frames back (or, with `PEERPARTY_DXVK`, is drawn through Vulkan and shares them as
  a Vulkan game does).
  - **Linux / SteamOS zero-copy DMA-BUF sharing**: For Vulkan and DXVK/VKD3D-Proton games
    on Linux / SteamOS, PeerParty bundles a native Vulkan implicit capture layer
    (`libpeerparty_vk_layer.so`, built from `crates/core/vk_layer/` into `PeerParty.AppDir/usr/lib/`).
    Before launching split-screen slots, `crates/app/sys/src/linux_vk_layer.rs` atomically stages the
    `.so` (`0o755`) and a generated `VkLayer_peerparty_capture.json` manifest into
    `<data_dir>/vk_layer/` (`~/.local/share/peerparty/vk_layer/`), outside the AppImage
    `/tmp/.mount_*` FUSE mount that SteamOS's `pressure-vessel` container hides, and also
    writes the manifest atomically (best-effort) into
    `${XDG_DATA_HOME:-$HOME/.local/share}/vulkan/implicit_layer.d/` so Vulkan Loader
    >= 1.0.30 and `pressure-vessel` discover the implicit layer automatically (gated by
    `enable_environment: PEERPARTY_VK_LAYER=1`). Each slot binds a per-slot `0600` Unix
    domain socket (`DmabufReceiver` in `shared_frame_dir()`) and passes
    `PEERPARTY_DMABUF_SOCK`, `PEERPARTY_VK_LAYER=1`, and `VK_ADD_IMPLICIT_LAYER_PATH` to
    the child process (scrubbing `PEERPARTY_VK_LAYER` and `PEERPARTY_DMABUF_SOCK` whenever
    DMA-BUF is disabled). On swapchain present, the layer copies into a 3-slot ring of linear
    DMA-BUF-exported `VkImage`s and sends their fds (`DmabufSurface`) plus per-frame
    `sync_fd` (`DmabufFrame`) over `PEERPARTY_DMABUF_SOCK` via `SCM_RIGHTS` (receiving
    `DmabufRelease` replies once the compositor finishes sampling). `VkBlit` imports the
    DMA-BUF images directly into the host Vulkan device and synchronizes on `sync_fd`,
    toggling `RingHeader::FLAG_DMABUF_ACTIVE` only after import succeeds so the Windows
    hook inside Proton bypasses CPU readback while preserving ring-based frame pacing.
    If the layer `.so` is absent, staging fails, the game does not use Vulkan, or DMA-BUF
    import fails, every stage fails open to the CPU SHM `PixelFrames` path; setting
    `PEERPARTY_COMPOSITOR=pixels` forces the CPU SHM path explicitly on either OS.
- **Frame pacing** (`crates/core/protocol/src/frame_ring.rs`, `crates/app/gfx/src/gpu/mod.rs`, `crates/hooks/hook_video/src/video/capture/mod.rs`).
  With **Sync games to screen** on (the default; `--no-sync` or Layout Studio turns it off),
  each copy's ring header carries `FLAG_SYNC_WANTED` and `FLAG_COMPOSITOR_LIVE` alongside a
  per-copy auto-reset pace event. On DXGI, the hook passes sync interval 0 to the hidden
  swap chain so it never double-vsyncs against DWM, then after present calls
  `capture::pace()`. If the compositor's `presents` counter already advanced since the last
  frame (a copy running below the monitor's refresh rate), it returns at once with no stall;
  otherwise it waits for the pace event signalled right after the compositor's `Present`,
  capped at 35 ms per VSync interval (`RingHeader::sync_divisor`). Fractional refresh caps
  (`--fps 1/2` or `1/3`) set the compositor's DXGI sync interval to 2 or 3 so every copy
  locks in phase to hardware VBlanks with no pulldown judder or timer drift on fixed-refresh
  displays; fixed FPS caps (`--fps 15..240`, `RingHeader::pace_us`) pace copies to a
  drift-free interval snapped to compositor VBlanks, and panes hidden while another pane
  is zoomed (`FLAG_HIDDEN`) throttle to 20 FPS so LAN simulation stays alive while freeing
  the GPU for the zoomed player. The compositor clears `FLAG_COMPOSITOR_LIVE` and wakes
  waiting copies whenever a pane is hidden, minimized, occluded or stopping, so a copy never stalls.
- **Performance & resource sharing** (`crates/hooks/hook_video/src/video/vram.rs`, `crates/hooks/hook/src/cpu.rs`,
  `crates/app/sys/src/win_cpu.rs`, `crates/app/gfx/src/gpu/mod.rs`).
  - **VRAM budget fair-share** (`PEERPARTY_VRAM_SHARE`, on by default; `--no-vram-budget`
    turns it off): clamps `IDXGIAdapter3::QueryVideoMemoryInfo` (D3D11/12) and Vulkan's
    `VK_EXT_memory_budget` device-local heaps to `min(real_budget, 85% * physical / N)`
    (floored at 512 MiB) so engines size their own texture streaming pools for sharing one
    GPU instead of thrashing over PCIe.
  - **Render scale & sharp upscaling** (`--render-scale 50..=100`, `--no-upscale`): scales
    each copy's virtual viewport down below its pane size and scales it back up in the
    D3D11 compositor with an optional single-pass Contrast Adaptive Sharpening (CAS) shader
    (active only when upscaling and toggleable off for plain bilinear sampling).
  - **CPU balancing** (`PEERPARTY_CPU_CORES`, on by default; `--no-cpu-balance` turns it
    off): assigns topology-aware soft Windows CPU Sets (`SetProcessDefaultCpuSets`, keeping
    L3 cache domains separate on multi-CCD CPUs and balancing P/E cores fairly on hybrid
    CPUs) or Linux `sched_setaffinity` masks and scales reported logical core counts
    (`GetSystemInfo`, `GetNativeSystemInfo`, `GetActiveProcessorCount`) so N copies don't
    oversubscribe worker threads.
- **The pane is the game's screen** (`crates/hooks/hook/src/window.rs`). Each copy is told its pane:
  its window, display modes and screen size read as the pane's (or the aspect Layout
  Studio set), so the game renders at the pane's own size. A zoomed pane is told the
  whole window. DXGI's display mode list holds only the pane's size (at each refresh
  rate), and its closest mode to any asked for is the pane's, so a game in exclusive
  fullscreen whose saved resolution is another layout's, or a low one it fell back to,
  still takes the pane's (`crates/hooks/hook_video/src/video/fullscreen/mod.rs`). Such a game sizes its frames
  from the mode it set, not its window: when its pane is resized it's sent
  `WM_DISPLAYCHANGE` at the new size, as a real mode change would. A game's saved resolution reads as the pane's too: Unity's registry
  values (`crates/hooks/hook/src/screen_prefs.rs`), and Unreal's `GameUserSettings.ini`, read as a
  fullscreen window at the pane's size, since in exclusive fullscreen Unreal doesn't
  follow its window when the pane is resized (`crates/hooks/hook_saves/src/saves/screen_ini.rs`; what the
  game saves goes back to its file with the single-window values kept), and an
  engine's `Settings\options.txt`, whose `resolution` reads as
  the pane's with the window mode left as the player set it. Any other game is learned
  from (`crates/hooks/hook_saves/src/saves/screen_learn.rs`): in a pane, each time its frames come out at a
  new size (640x480 or more), the text settings files it read in its first 3 minutes and the
  size-named DWORDs it read from the registry are searched for exactly that width and
  height, as a width/height pair of keys or a resolution-like key holding the two
  (`W H`, `WxH`, `W,H`, `[W, H]`); keys about anything but the screen (min/max, UI,
  textures, shadows, captures, …) and files with more than 3 matches are left alone.
  Where it's found is kept per game (`screen-learned\`), and from then on those values
  read as the pane's, with what the game saves going back with them as they were.
  Before anything is learned, a settings file the game opens whose name says settings
  (`*.ini`, `*.cfg`, a `config`, `settings`, `video` or `display` json, xml or txt) is
  read once and its saved resolution recognised on sight, so the first run starts at the
  pane's size too: a width/height pair within 3 lines whose names or section say screen
  (`ResolutionWidth`, `Width=` under `[Display]`), or a resolution key holding the two,
  with values that are a display mode (640x480 to 7680x4320, 5:4 to 32:9), at most 2
  places a file; registry DWORDs of the game's own key named that way read as the pane's
  too. A guess is kept once the game's frames come at the pane's size, and dropped after
  3 runs without. The numbered display modes `EnumDisplaySettings` lists are the pane's
  size too, as DXGI's and Direct3D 9's are, so an engine that checks its saved resolution
  against them or picks the largest takes the pane's. Whatever size a game draws
  at, its window is kept that size (and the frames scaled into the pane), so the mouse,
  `GetClientRect` and `ClipCursor` are in the frames' pixels: at once for exclusive
  fullscreen, at once too when a game makes or resizes a swap chain or Direct3D 9 device
  at a size of its own (neither its window's nor the pane's), and for a borderless or
  fullscreen window drawn at another resolution than its window (any graphics API) once
  that has lasted 2.5 s, so a game that follows its window's size isn't held to its old
  one (`crates/hooks/hook_video/src/video/fullscreen/mod.rs`). The size a game asks for is never changed under
  it (its depth buffers, viewports and interface are made at that size); it's scaled
  into the pane. Each of these ways can be turned off on its own to find which a game
  needs: `PEERPARTY_SCREEN_OFF` (`crates/core/protocol/src/catalog.rs` `SCREEN_METHODS`). A graphics
  driver in the game (a module from Windows' driver store) is told the real screen: told
  the pane's, an OpenGL driver finds the borderless window covering "the monitor" and
  takes the display for it as fullscreen. Minimizing the session's window leaves every
  pane as it was (its windows are hidden meanwhile), and a copy among several never
  changes the display mode, pane or not. The copy keeps
  reading as the window in front (`GetForegroundWindow`,
  `GetFocus` and focus-loss messages) while another pane has the keyboard and mouse.
- **Input** (`crates/core/protocol/src/input_shm/mod.rs`, `crates/app/input/src/input_hub/mod.rs`, `crates/hooks/hook_input/src/input/`). The
  host reads every controller, the keyboard and the mouse, and writes each copy's share
  into that copy's 256-byte shared-memory block. The hook answers XInput, DirectInput,
  HID, Raw Input, Windows.Gaming.Input and GameInput from it, so a pane sees its own
  player's controller only; where that controller can be reached as it is (its XInput
  slot, its HID device) the game's reads go to it untouched, and the other players'
  devices read as unplugged or at rest. Devices are told apart by which one's buttons
  moved, so two identical controllers stay two seats. Before its block comes (the
  PeerParty sends it once the copy connects) a copy has no controllers, rather than the
  PC's every one: a game that looks once at start-up would keep one that isn't its own.
  When a controller takes a seat, the copy's windows are told devices changed and a HID
  device arrived (some engines look again only on an arrival). The mouse is held inside
  the focused pane while its game holds its cursor, and the pointer hides then, while the
  game hid it (`ShowCursor`, or `SetCursor` with none), and when the mouse sits still
  while players are on controllers. A cursor the focused pane's game sets is the
  session's real pointer over the window, so a hardware cursor stays one.
  A game that reads the keyboard and mouse in hooks of its own (`WH_KEYBOARD`,
  `WH_MOUSE`), which Windows runs only for the devices' own input and never for the
  messages the session posts, has them called with each key and mouse message its pane is
  forwarded (`crates/hooks/hook_window/src/msghook.rs`).
- **Players' saves** (`crates/hooks/hook_saves/src/saves/`, `crates/app/scan/src/saves/`). Player 1's copy uses
  the game's own saves, untouched and the same ones it has when played alone. In players
  2–16's copies, the file calls for a save folder (Windows' data folders, Documents,
  Saved Games, Steam's userdata, or Proton/Wine `drive_c/users/` folders on Linux) go to
  the player's own folder under `<data>\saves\<game>\player-N`; the game's own folder is
  read through, and a file the game writes there is copied into the player's folder first,
  so the game's files are never written. Keys under `HKCU\Software\<vendor>` go to
  `HKCU\Software\PeerParty\Saves\<game>\p<N>`, and Steam Cloud files to the player's
  folder.
- **Sound** (`crates/app/sys/src/audio.rs`). Muting a pane mutes every WASAPI audio session of that
  copy's process (`IAudioSessionManager2`) on Windows, or every PipeWire/PulseAudio sink
  input belonging to that copy's process tree via `pactl` on Linux, again when a game
  opens its audio late, and everything muted is unmuted when the host exits.
- **Per-copy virtual LAN** (`crates/hooks/hook/src/net/vlan/mod.rs`, `crates/core/core/src/fwd/mod.rs`). When several
  copies run on one PC (`PEERPARTY_MULTI_INSTANCE`, including in Official Servers mode;
  `PEERPARTY_SKIP=vlan` turns it off), each copy gets its own synthetic RFC1918 address in
  `10.240.0.0/12` (mask `255.240.0.0`, derived from its `PeerId`) and unique synthetic MAC
  from `GetAdaptersAddresses`/`GetAdaptersInfo`/`GetIpAddrTable`/`SIO_GET_INTERFACE_LIST`
  and local hostname lookups, backed 1:1 in the kernel by `127.100.0.<slot+1>`. Fixed-port
  binds never collide, games that key peers by IP see every local player as a separate
  machine, UDP broadcasts and multicast (`IP_ADD_MEMBERSHIP`) fan out via a shared-memory
  board, and hardcoded loopback bridges (`127.0..15.x.y`) are namespaced per slot
  (`127.0..63.x.y`, keeping `127.80..95` for PeerParty's HTTPS server and `127.100` for
  virtual LAN backing). Unbound external sockets and deferred TCP `bind(0.0.0.0:0)`
  (`ConnectEx`) reach external servers natively; bound UDP sockets reaching external hosts
  use a lazy companion socket. With PeerParty networking on, remote LAN, room and public
  peers appear on the same `10.240.0.0/12` subnet through `crates/core/core/src/fwd/mod.rs` (with genuine
  loopback binds staying private to this PC and unsolicited public UDP rate-limited).
- **A game played alone** (`GameOptions::solo_compositor`, `crates/app/app/src/launch/mod.rs`).
  A game that insists on exclusive fullscreen can run as a session of one copy, so it gets
  the borderless window, scaling and mouse mapping split screen already has, with no
  second path in the hook. The launcher alone decides, from the saved options, so it holds
  however the game is started. `PEERPARTY_MULTI_INSTANCE` is not set for it: the copy is the
  player's normal one (saves, ports, identity, play with other PCs), not one of several
  needing a virtual LAN, renamed single-instance objects or its own Steam storage. Nobody
  assigns devices to a lone copy, so unless `--inputs` says otherwise it holds four
  controller ports open with the shared keyboard and mouse, and the controllers are
  scanned and seated before the game starts. One more copy (`--multi-instance`, which sets
  the variable as ever) has a session and a window of its own. As every copy is told it has
  the focus, a session of one rests its controllers while its window isn't in front.
- **Starting** (`crates/app/host/src/lib.rs`). Copy 1 starts first; with the smart stagger (the
  default) each next copy starts once the one before has a window or a viewport (plus
  half a second) or its first frame, 8 s at most, so copies don't compile shaders and
  load from disk at the same moment. `--stagger N` waits N seconds instead.
- **Layout Studio** (`crates/app/layout/src/lib.rs`) edits the panes as slots in ten-thousandths
  of the window (`crates/core/protocol/src/session.rs` `PaneSlot`: rectangle, fit, aspect, Z), drawn
  in egui over the live frames. A drag previews without telling the copies; letting go
  commits, and each copy is told its new pane. **Done** keeps the slots in ui.json as the
  game's layout (`slots:...`, the same text `--layout` takes).
