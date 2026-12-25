# The LAN core (`crates/core/core/`)

Back to [PeerParty design](../design.md).

Every front end maps onto the same primitives, so the networking is written once and
has no game or SDK code in it.

| Primitive | Steam | EOS | PlayFab | Galaxy | Photon / UGS |
|---|---|---|---|---|---|
| Identity (name, stable id → per-SDK ids) | SteamID | ProductUserId / EpicAccountId | entity key | GalaxyID | user id / player id |
| Lobby (owner-authoritative attributes, members, member data, search) | lobbies, game servers | lobbies, sessions | Party networks, lobbies, tickets | lobbies | rooms, UGS lobbies |
| Presence and invites | friends, rich presence | friends, presence, invites | invitations | friends, rich presence | — |
| Channels (reliable ordered, reliable unordered, unreliable) | P2P, networking sockets | P2P | endpoints | P2P | relay traffic |
| Voice rooms | — | RTC rooms | Party chat | — | — |

- **Identity.** Each copy takes an identity slot in `%LOCALAPPDATA%\peerparty\identity`,
  so two copies of one game on one PC are two players (slots are held per game: the
  player is the same player in two different games at once, and the overlay tells a
  copy on a later slot that it is another player). A slot is an Ed25519 key, and the player's id
  is 128 bits of its hash (`crates/core/core/src/id.rs`): every way of connecting (the mesh's hello
  on the LAN and inside a tunnel, a room's and a public session's handshake) has the key
  sign for the connection, so an id can't be used by anyone but its player. The first copy of a Steam game is shown a
  SteamID of its own for this PC unless Valve's Steam client runs it (saves keyed by
  SteamID start, when the new id has none, from a copy of the save of an earlier
  PeerParty id kept in `slot-N.previous`, else the newest neighbouring PeerParty save,
  else steam_api's; `crates/hooks/hook_saves/src/saves/mod.rs`); a later copy gets a LAN one. Its saves are
  its own (**Players' saves**, below).
- **Players' saves** (`crates/core/protocol/src/saves.rs`, `crates/hooks/hook_saves/src/saves/`, `crates/app/scan/src/saves/`).
  Player 1 keeps the real folders, registry and Steam Cloud. Players 2–16 each have a
  folder of their own, `%LOCALAPPDATA%\peerparty\saves\<game>-<hash>\player-N`, and the
  hook sends their game there from its first file call (PeerParty says which player a
  copy is: `PEERPARTY_PLAYER_SLOT`). A path falls in a zone (`classify`): Windows' data
  folders (`AppData\LocalLow`, `Local`, `Roaming`, Documents, Saved Games) below the
  folders every program shares (drivers' shader caches, Windows', stores', PeerParty's:
  `EXCLUDED`), Steam's `userdata\<account>\<app>`, folders named for the game
  (`PEERPARTY_SAVE_PATHS`), and the game's own folder. In the data folders the player's
  folder is all there is: nothing of player 1's is read, so two copies never open one
  file. The game's own folder is read through until written: a write copies the file
  in first, a delete is noted (`whiteouts.txt`), folders named for saves aren't read
  through, and the game's files are never written. kernelbase's file calls are hooked
  (`CreateFile*`, attributes, listings, directories, delete, move, replace, copy
  including `CopyFile2`, hard links, handle renames through `SetFileInformationByHandle`,
  and the profile `.ini` calls), and the registry's key calls: a game's
  `HKCU\Software\<vendor>` keys (Unity's PlayerPrefs) are under
  `HKCU\Software\PeerParty\Saves\<game>\pN`, except a key only read that player 1's game
  never writes (an installer's), which reads through. `ISteamRemoteStorage` is answered
  from the player's `steam-remote` folder (`crates/hooks/hook_steam/src/steam/remote.rs`). Player 1's copy
  notes where its game writes (`discovered.txt`); PeerParty's save manager uses that
  to copy, swap, reset and restore any player's saves (ids in names renamed to the other
  player's, the replaced saves backed up first, five backups kept), and copies player
  1's to a new player before the game starts when asked ("Start new players from Player
  1's saves", `--copy-saves`); a game folder it doesn't know yet the hook copies the
  first time the game uses it. `PEERPARTY_SEPARATE_SAVES=0` shares player 1's.
- **Discovery** (`crates/core/core/src/mesh/mod.rs`): UDP broadcast beacons carrying the game key (the
  exe's name, or `PEERPARTY_GAME`), plus a peer board under `%LOCALAPPDATA%\peerparty\
  peers` so copies on one PC find each other with no network at all. Extra beacon
  targets (`PEERPARTY_PEERS`) cover VPNs and networks broadcast doesn't cross.
- **Mesh.** One TCP connection per peer for reliable data, with keepalive and a capped
  send queue, plus a UDP socket for unreliable data once the peer answers a UDP probe.
- **Dropped connections** (`crates/core/core/src/link.rs`): a peer whose connection drops keeps its
  place for 10 s: it stays in its lobbies and channels, and what is sent to it is kept.
  Each reliable message of a peer's session carries its number, and each side keeps
  what the other hasn't acknowledged (up to 4 MiB). The receiver goes by the numbers: a
  message it already has is dropped, and messages lost on one connection while another
  carried later ones (a duplicate connection retired when both sides dialed at once,
  then cut) are asked for again, so nothing arrives twice or goes missing. When the peer
  is back, on any path, both sides exchange where they stand and make the same call:
  pick up where they left, each sending again what the other missed, so the game sees
  nothing; or, after a restart or a gap longer than what was kept, a leave and a fresh
  join. What came before that call waits and is delivered first, and anything another
  of the peer's connections brings meanwhile queues behind it. Not back in time, it
  leaves. A copy that quits, switches internet play off or
  blocks a player says goodbye and leaves at once. Before this, a break between a lobby
  member and the owner split the lobby: the member promoted a new owner, the owner
  dropped the member.
- **Connections through another player** (`crates/core/core/src/lan/relay.rs`): when only the link
  between two players breaks (a member and its lobby's owner) while both still reach a
  third in a lobby with them, their meshes connect again through that player. The two
  ends trade X25519 halves, each signed with its player's key, and seal every chunk with
  ChaCha20-Poly1305 under the key they agree on, numbered each way: the player carrying
  it sees only sizes, and can neither read the connection nor pass as either end. The
  hellos and proofs run end to end, and the session picks up where it left. Either end
  may start it (the higher id waits 1.5 s; when both start, the lower id's offer wins),
  and an offer names the connection its sender lost, so an end that hadn't noticed the
  break drops that connection then, and a replayed offer changes nothing. It ranks below
  every direct path, so the direct link takes over once it mends. When nobody can carry
  it, a member that lost the owner asks the members it still reaches, which pass the
  question on to the owner; if the owner answers, only that member's link broke and it
  is out of the lobby (the owner has dropped it), else the election goes ahead 3 s later
  than it used to.
- **Lobbies** (`crates/core/core/src/lobby.rs`, `crates/core/core/src/lan/mod.rs`): owned by their creator's copy,
  changes sent as snapshots, the owner handed over when it leaves. A join can carry a
  secret (a lobby's password) that the owner's front end checks, so what only the owner
  may decide isn't left to the joiner's copy. Searches run on every
  peer and complete when each has answered or after a timeout. Ownership is signed: the
  creator makes a key pair for the lobby, every snapshot, search result and join answer
  carries the owner's claim signed with it, and only members get the secret half, so
  whoever owns the lobby next can sign. A copy that has a lobby's key (from a search
  result, an invite, being in it) takes word of that lobby only under that key, so
  nobody outside it can answer for it or take it over. A join by bare id, with no key
  in hand yet, asks every player and every player answers (the owner signed, the rest
  "not mine"). It is settled once all have answered, or 3 s after the first signed
  answer: LAN and room players' answers count over public players', and if the answers
  that count name different lobby keys the join is refused, and every player that let
  us in is told we aren't coming. So a LAN player can stop a bare-id join, but not
  redirect it.
- **Presence and invites:** each copy publishes key/value presence. An invite is a
  connect string and an optional lobby; it waits for the player in the overlay unless
  auto-accept is on, or the overlay is off (nothing could answer it there; a public
  player's still waits), and is then delivered through whichever SDK event the game
  listens for.
- **Wire protocol** (`crates/core/core/src/wire.rs`): versioned messages; anything from an untrusted
  peer is size-, rate- and count-bounded before use.
