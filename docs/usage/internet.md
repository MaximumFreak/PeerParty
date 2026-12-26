# Internet play and public sessions

Back to [Using PeerParty](../usage.md).

## Internet play

Friends in other homes play as if they were on the LAN, with no server of ours: copies
that share a **room code** find each other through the public BitTorrent DHT, punch
through both routers with UDP, and carry PeerParty's LAN connection through an encrypted
tunnel. Off unless a code is set. How it works and its limits: [docs/internet-dht.md](../internet-dht.md).

1. One player makes a code: PeerParty's Play together > Friends online > **Make a room**, or
   `peerparty --new-room`. It looks like `PP1-XXXX-XXXX-XXXX-XXXX-XXXX-XXXX-CC`.
2. Send it to your friends privately (anyone with it can join), and everyone pastes it
   into Play together > Friends online > **Join with a code**. Check that the room's name
   ("Room 1a2b3c4d") matches.
3. Start the game through PeerParty as usual (the PeerParty window does). Within about a minute
   the other players show up like LAN players: lobbies, invites, P2P and voice. The log
   says `inet connected to NAME (...) at peer-xxxxxx` and `... now runs through the
   tunnel` (addresses are logged as short tags; `PEERPARTY_INET_DEBUG=1` shows them).

- `peerparty --net-test`: checks this PC's path to the internet (STUN, the router's NAT
  type, the DHT) and says whether hole punching should work. No friend needed.
- `--room CODE` (or `PEERPARTY_ROOM=CODE`): the code for one run; `--room off` turns it
  off.
- The **Internet play** switch (the overlay's Network page, PeerParty's Play together,
  `--set internet=on|off`, or `PEERPARTY_INTERNET=0` for one run; the environment wins)
  turns internet play off and on without clearing the code. It takes effect at once in a
  running game: off ends the room and public sessions and disconnects their players,
  players on your local network stay connected; on brings the sessions back and the
  others reconnect within about a minute.
- Windows Firewall may ask to let **the game** use the network (the tunnel runs in the
  game's process). Allow it. Most home routers need nothing else. If both homes' routers
  are strict ("symmetric" in `--net-test`, common on mobile and CGNAT connections), one
  player forwards a UDP port on their router and sets `PEERPARTY_INET_PORT` to it.
  PeerParty asks the router to forward its port itself (UPnP, NAT-PMP or PCP; off with
  `PEERPARTY_INET_PORTMAP=0`), and uses IPv6 directly when both PCs have it (off with
  `PEERPARTY_IPV6=0`).
- **Firewall warnings.** Cancelling Windows' firewall prompt leaves rules that block the
  game. For games played through PeerParty, PeerParty's game panel (Who can join you) and
  sidebar, and the overlay (Players, Network, and a notification), say when Windows Firewall
  blocks the game on the network in use, or hasn't been told to let it in yet. **Fix**
  (or the overlay row's button) asks Windows for permission, turns off the Block rules
  for the game and adds an Allow rule (private and domain networks; public ones only when
  you choose so). If the prompt is declined or the change fails, the firewall's
  "Allowed apps" settings open instead. Over an exclusive-fullscreen game the overlay
  asks you to Alt+Tab to PeerParty, since the prompt would hide behind it. When
  players on your network are heard but can't be reached, the overlay says so: their
  PC's firewall is the likely cause, and they fix it on their PC.
  `peerparty --firewall game.exe` prints the same check; `peerparty --fix-firewall
  game.exe [--public]` (as administrator) does the fix: two Allow rules for the game,
  TCP and UDP, in the group `peerparty`. They stay after PeerParty is gone, as the
  game's own rules would; `peerparty --remove-firewall` (as administrator) removes every
  rule PeerParty added. Rules set by an organisation's policy are reported, not changed.
- `PEERPARTY_INET_PORT=N`: a fixed UDP port; `PEERPARTY_INET_PEERS=host:port,...`: also
  punch these addresses (a forwarded port, a VPN; IPv6 as `[addr]:port`); `PEERPARTY_INET_DHT=0`: those
  addresses only; `PEERPARTY_INET_BOOTSTRAP`, `PEERPARTY_INET_STUN`: other DHT routers or
  STUN servers (`0`: none); `PEERPARTY_LAN_DISCOVERY=0`: no LAN beacons (to test the
  internet path on one LAN).
- Limits: anyone with the code is trusted like a LAN player. PeerParty never shows a
  room member's public IP (the game sees a stand-in address in 198.18.0.0/15, the overlay
  says "your room"), but their PCs still see it at the network level. Games that connect
  by typed IP address use the stand-in shown on the overlay's Network > Connection details, and the hook
  carries that traffic through the tunnel. Each member's player id is its key's hash,
  so one member can't pass as another. Direct P2P is used by default; when both sides
  are behind strict symmetric NATs, either forward a UDP port or use the opt-in
  zero-knowledge UDP relay (`--relay` / `--relay-server`).

## Public sessions

Opt-in: find **anyone** online who is playing the same game through PeerParty, no code
needed. Their lobbies show up in the game's own session browser like LAN lobbies. Turn it
on in Play together > Anyone online > **Public sessions** (pick the name others see there), or
for one run with `--public` or `PEERPARTY_PUBLIC=1`. Room codes and LAN play are
unchanged and work at the same time. Details: [docs/public-sessions.md](../public-sessions.md).

- Every player has a signing key, and a player's id is that key's hash. Adverts that are
  forged, altered or replayed are refused, and nobody can use another player's id.
- Lobbies the game made friends-only or invite-only stay closed to public players until
  you invite them or they are in a lobby with you.
- Public players get lobbies, invites, game traffic (all of it, PlayFab Party's
  included) and, if you turn it on, voice. Voice and party chat with them is off by
  default; turn it on in Play together > Anyone online > **Voice chat with strangers**,
  with `--set public_voice=on`, or with `PEERPARTY_PUBLIC_VOICE=1` (the environment wins).
  "Invite everyone on your network" never reaches them, and their invites always wait
  for you to accept.
- Block a player from the overlay (Players > their Details > **Block this player**,
  pressed twice; **Undo** on Players for 30 s after) or
  with `peerparty --block FINGERPRINT`. `--blocked` lists them and `--unblock FP|all`
  removes them (also Settings > Unblock all).
- Public IPs are **never shown**: not in the overlay, Settings, names, logs (short tags
  unless `PEERPARTY_INET_DEBUG=1`) or anything the game sees. **But** players you connect
  to can still see your IP at the network level, as with any peer-to-peer game. Use room
  codes, or a VPN, if that matters.
- Limits: caps of 16 public sessions, 4 per player key and 32 per address (so a house
  full of players behind one router works), and handshake rate limits. Checked on the
  real DHT with two copies on one PC, and between two homes (the PCs found and reached
  each other).

## LAN first

When a friend is reachable both on your LAN and through a room code or public session,
PeerParty uses the LAN. If they show up on the LAN mid-game, they move to it **without
leaving** (same player, same lobby, nothing lost or reordered), and the internet tunnel is
closed. If the LAN goes, the tunnel takes them back in about 5 s (they leave and rejoin). A
public player who turns out to be in your room or on your LAN is moved there and trusted
like any room or LAN player. On guest Wi-Fi or a router with client isolation, LAN
discovery can't work: use the main network, or add the other PC's address as an extra
peer (`PEERPARTY_PEERS`).
