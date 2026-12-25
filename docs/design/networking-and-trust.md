# Networking, HTTPS trust, and official servers

Back to [PeerParty design](../design.md).

## Trust for the local HTTPS service

The local service (`crates/hooks/hook_playfab/src/playfab/api.rs`, `tls.rs`) uses a self-signed certificate
made with Windows' own crypto. It is trusted **inside the game process only**:

- crypt32's `CertGetCertificateChain` is hooked in the game, and only for that
  certificate's exact bytes returns a chain whose root is the certificate;
- for clients that read the ROOT store and verify themselves (UnityTls on MbedTLS), the
  ROOT store the game opens comes back as a collection with PeerParty's certificate
  added in memory;
- GDK games' own pin check (`XNetworkingVerifyServerCertificate`, `crates/hooks/hook_xboxlive/src/xboxlive/ui.rs`)
  passes for that certificate only;
- a libcurl with its own TLS (a libcurl DLL, or one linked into the game and found by
  the patterns in the player's per-module hooks files, `crates/hooks/hook/src/curl/`) is told, for a request to a host whose
  lookup comes to the local server only, to pin that certificate's public key
  (`CURLOPT_PINNEDPUBLICKEY`) with its chain and name checks off: curl aborts before
  sending anything when the key differs. Its other requests keep the game's settings,
  and a curl that can't pin is left as it is.

Every other certificate chain, and every other server's pin check, goes to Windows and
the runtime unchanged. Nothing is written to any Windows certificate store, and no other
process is affected.

## Official servers per service (`crates/hooks/hook/src/config/modes.rs`)

`PEERPARTY_MODE_<SDK>` = `lan`, `official` or `auto` for Photon, UGS, EOS, PlayFab, RallyHere,
Steam and Galaxy. Official leaves that layer out entirely, so the game reaches the real service.
Auto checks once per run whether the service answers (or, for Steam and Galaxy, whether
the client runs) and picks official if so, else LAN. Every service is LAN until the player
changes it (PeerParty's defaults, `crates/app/rt/src/store/options.rs` `sdk_modes`): with auto,
the same game could end up on either side from one run to the next, and its rooms on
official servers are out of the overlay's invites. RallyHere's `auto` is LAN (it doesn't
probe the service, which has a host per title).

## Internet play (`crates/core/core/src/inet/`)

Room codes and public sessions carry the same mesh over the internet: discovery on the
public BitTorrent DHT, UDP hole punching, router port mapping, and an encrypted tunnel.
An internet peer is one more peer in the mesh, so every front end works unchanged.
Internet peers' addresses never reach the game, the overlay, names or logs; games see
stand-in addresses in 198.18.0.0/15, and typed-IP traffic to those is forwarded through
the tunnel (`crates/core/core/src/fwd/mod.rs`, `crates/hooks/hook/src/net/ipfwd/mod.rs`). [docs/internet-dht.md](../internet-dht.md) and
[docs/public-sessions.md](../public-sessions.md) have the details.

When a peer is reachable more than one way, the best path wins (LAN, then room, then
public). A peer that appears on the LAN mid-game moves to it without leaving: the old
connection is drained before the new one delivers, so nothing is lost or reordered.
