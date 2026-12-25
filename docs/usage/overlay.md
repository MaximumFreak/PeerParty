# The overlay and invites

Back to [Using PeerParty](../usage.md).

## The overlay

peerparty.exe already stays running beside the game it started (it hands the game's exit
code to a .bat or Steam), so it also draws an overlay for it. The game only ever sees
PeerParty's SDK answers and, while the overlay shows, its controllers held still.

- The opening hotkey is taken from the game (it doesn't reach the game's own menus).
  While a voice chat is on, Players has **Your microphone** (every voice chat of the
  game) and a player's page **Mute their voice**.
- Opens with **Shift+Tab** (Steam's and GOG's key) or **Shift+F3** (Epic's), optionally
  Shift+F1 (EA) and Shift+F2 (Ubisoft), any controller's **Home / Xbox Guide** button
  (it only opens the overlay; B or Start closes it), or a **controller chord** you record
  in PeerParty (Settings > Overlay > Controller chord > Record: hold two or more
  buttons for a second; then holding them a second opens it; none by default, since
  Windows takes View + Menu for its on-screen keyboard). Every key that's on works in every game: a game
  started through PeerParty isn't started through its store, so the store's own overlay
  doesn't come up on the same key. Windows may open Game Bar on the Home
  button too (Settings > Gaming > Game Bar turns that off; the overlay says so once).
  A key or Home button counts only once it has been seen up while the game is in front:
  a controller that appears with Home down (Steam Input swapping in its own pad as a
  Steam game starts) or Home still held from closing Game Bar opens nothing. The game's
  log names what opened it (`overlay: opened by Home / Guide on XInput slot 0`).
  A hotkey that can't open it says why (`overlay: Shift+Tab pressed but the overlay
  can't open: the game isn't the window in front (...)`), and `overlay: controllers
  read:` lists the controllers it reads each time they change: a Home button that does
  nothing on a controller missing there isn't reaching Windows (a remapper's virtual pad
  that failed, say).
- The game's own buttons open it: Steam's `ActivateGameOverlay("Friends" ...)`,
  `ActivateGameOverlayToUser`, the invite dialogs (`ActivateGameOverlayInviteDialog`,
  `...ConnectString`), EOS's `EOS_UI_ShowFriends` / `ShowNativeProfile` /
  `ShowBlockPlayer` / `ShowReportPlayer`, GOG's `ShowOverlayInviteDialog`. The invite
  dialogs open the Players page in invite mode (pick players, or everyone). A game's "Add
  friend" button (`ActivateGameOverlay("friendadd")` and the other friend-request dialogs)
  opens the Players page saying everyone on it is a friend already: PeerParty has no
  friend requests, its players show up by themselves. Games hear it
  open and close as their store's overlay (`GameOverlayActivated_t`, EOS's display
  settings), so they pause or free the cursor as they do for Steam's.
- Pages, for what can be done in the game now (how it looks and opens is set in the
  PeerParty): **Players** (a line under the tabs with the lobby you're in; at the top
  what keeps players out, with Fix; a Photon room's code; Invite everyone on your
  network, when someone there can be invited; then every player once: invites waiting,
  on the sender's row, then this PC's other copies, your network, the internet and
  dedicated servers, each under its heading. The same buttons on every row: A / Cross
  joins them (asks them to invite you), X / Square invites them (where the game has
  somewhere to invite to), Y / Triangle opens their page; an invite's row accepts with
  A and declines with X; someone in your lobby is muted with A while voice is on;
  opened from the game's invite button, A invites. Internet players' rows show their
  ping, and a different version of the game is flagged. A dedicated server is listed by
  the name it advertises, with Join only, which hands a Steam game Steam's own "join
  this server" request with its address: its LAN address when it is listed on Steam,
  else the address its PlayFab lobby advertises, as for a crossplay server. A game that
  doesn't listen for that request gets the address as a rich presence join
  (`+connect address`); one that listens for neither joins servers only from its own
  server list, and Join says to find the player's game there. A player hosting a game
  server (with no lobby or `connect` of their own) can Invite: the invited player's
  copy joins that server the same way. A player's
  page has how they're connected, the stand-in address to type for an internet player,
  Mute their voice, Invite and Join where they apply, and Block for public players),
  **Network** (this PC's Windows Firewall, which keeps out players at home as much as
  online, with Fix; players on your network and those that can't be reached; the
  internet play switch; your room and public sessions; **Connection details**: the
  router, port forwarding, finding players, and the services PeerParty answers for),
  and in a split-screen session **Split screen**, first (Layout Studio, each player's
  controller, the keyboard and mouse). B goes back from a player's page and the
  connection details (so does a click on the line naming them), and closes from a
  page. Players and Network show a badge when an invite waits or something keeps
  players out.
- Controllers first: d-pad / stick moves, A / Cross acts, X / Square is the second
  action, Y / Triangle opens a player's page, B / Circle goes back, LB / RB (or left /
  right on a row without a value) switch pages, Start closes (Home only opens), a click
  on the dimmed game closes. Xbox pads (and anything presented as XInput), DualShock 4,
  DualSense, Switch Pro and other HID gamepads are read by peerparty.exe itself; glyphs
  follow the pad in use. Keyboard (arrows, Enter, Esc, Q / E, Tab, X, Y) and mouse work
  too.
- Nothing reaches the game while it shows: keyboard and mouse are taken by low-level
  hooks in peerparty.exe (only while open), controllers are held still in the game
  (XInput, DirectInput and raw-input HID at rest, DirectInput's sticks at the middle of
  their range; Windows.Gaming.Input's Gamepad and RawGameController readings at rest;
  GameInput's controller readings standing still at the one from when it opened, and its
  reading callbacks not called, in every GameInput API version; HID devices read
  directly, SDL's HIDAPI, repeating their first report). A button still down when it
  closes (the Start or B that closed it) keeps controllers held until it's let go, at
  most a second, so the game doesn't read it as a new press.
- Xbox Game Bar opens over the game without taking the foreground, so PeerParty looks for
  it (a hit test of the game's area): while it shows, the overlay leaves the
  controller, keyboard and mouse to it and stays open underneath (also when one Guide
  press opened both); close Game Bar and the overlay takes input again. The VK_GAMEPAD keys Windows makes from
  controllers for apps like Game Bar always pass.
- Notifications (an invite, a player arriving) appear in the top-right corner while the
  overlay is closed.
- Drawing: the overlay is rendered by egui into a software canvas in peerparty.exe, then
  shown in a layered window over a windowed / borderless game, or, for exclusive
  fullscreen (or `draw=ingame`), drawn inside the game's frames by hooks on Direct3D 9,
  10/11, 12 (D3D11On12), OpenGL and Vulkan presents (crates/hooks/hook_video/src/video/). Those hooks go in
  only when first needed (Vulkan's at load, and only with `draw=ingame`: a hook at start-up
  is the one thing that touches a game that never opens the overlay), and while the overlay is
  closed a frame costs the game one flag check. Vulkan draws with a small pipeline of its
  own (Dear ImGui's precompiled shaders), blended like the other APIs; into an HDR swap
  chain (scRGB, or HDR10's PQ) with PeerParty's own shaders, which put the overlay at SDR
  white as the Direct3D hooks do (crates/hooks/hook_video/src/video/glsl, compiled ahead of time by
  tools/vk_shaders.py).

## Friends and invites

(`crates/hooks/hook_steam/src/steam/lan/mod.rs`, `crates/hooks/hook_eos/src/eos/`, `crates/hooks/hook/src/invite/mod.rs`)

- Every other copy of the game connected through PeerParty is a friend: in Steam's friend list (after
  your real friends, online and playing this game, with its rich presence and the
  lobby it's in) and in EOS Friends and Presence. A game's own "join friend" button
  then works through PeerParty.
- An invite is the game's Steam `connect` rich presence or EOS join info, and/or the
  lobby or session it's in. The game's own invite button (Steam's invite dialogs,
  `InviteUserToGame`, `InviteUserToLobby`, `EOS_Lobby_SendInvite`,
  `EOS_Sessions_SendInvite`) sends one. The receiving copy accepts it at once through
  the SDK it listens on: Steam's `GameLobbyJoinRequested_t` or
  `GameRichPresenceJoinRequested_t`, or EOS's invite accepted / join accepted / join
  game accepted.
- Arriving invites wait for the player: the game hears it arrived
  where its SDK can (EOS's and Steam's "invite received", GOG's invitation), a
  notification shows, and accepting in the overlay sends the SDK's "accepted" event.
  "Accept invites automatically" (PeerParty's Play together, or a game's own settings,
  `PEERPARTY_INVITES=auto`) accepts them at once.
- For games without an invite button, these invite every other player on your network
  to where you are, in the game whose window is in front: the overlay's "Invite everyone
  on your network", the window's "Invite local players", or `peerparty --invite`. Friends in your room and
  public players are never invited this way: invite them one at a time from the
  overlay's Players page. A chime confirms it; an error chime means you aren't in a
  lobby yet.
- A game that doesn't say where to join (no Steam rich presence `connect`, no lobby of an
  SDK PeerParty hands over, as with Unity's Lobby) but has invites of its own shows
  PeerParty how they look: invite someone once from the game's own friends list, and
  that invite, with its lobby id as a placeholder, is kept for the game
  (`%LOCALAPPDATA%\peerparty\invite-templates`). From then on the overlay's Invite and
  Join send it with the lobby you're in. Until then the overlay asks you to invite once
  from the game's friends list, instead of "Host or join a game first". The other details in it (player counts, password,
  private) are the ones from that first invite.
