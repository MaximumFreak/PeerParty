# LAN and Internet Wire-Format Specification

Agent-friendly reference for PeerParty's binary LAN mesh protocol, UDP discovery beacons and datagrams, in-band peer relay, internet tunnel envelope (`inet/`), opt-in zero-knowledge UDP relay, redaction invariants, and fuzz/property test coverage.

- LAN wire codec & beacons: `crates/core/core/src/wire.rs`, `crates/core/core/src/wire/codec.rs`
- Hello rewriting & session resume: `crates/core/core/src/hello.rs`, `crates/core/core/src/link.rs`
- Mesh framing & UDP datagrams: `crates/core/core/src/mesh/framing.rs`, `crates/core/core/src/mesh/types.rs`, `crates/core/core/src/mesh/datagram.rs`
- In-band peer relay: `crates/core/core/src/lan/relay.rs`
- Lobby & identity primitives: `crates/core/core/src/lobby.rs`, `crates/core/core/src/id.rs`, `crates/core/core/src/identity_key.rs`, `crates/core/base/src/peer_id.rs`
- Internet tunnel & crypto: `crates/core/core/src/crypto.rs`, `crates/core/core/src/inet/mod.rs`, `crates/core/core/src/inet/code.rs`, `crates/core/core/src/inet/public.rs`, `crates/core/core/src/inet/guard.rs`, `crates/core/core/src/inet/stream.rs`, `crates/core/core/src/inet/bridge.rs`, `crates/core/core/src/inet/relay.rs`, `crates/core/core/src/inet/session/packet.rs`, `crates/core/core/src/inet/session/state_machine.rs`, `crates/core/core/src/inet/session/state_machine/frames.rs`
- Forwarder LAN beacon rewriting: `crates/core/core/src/fwd/lan_beacon.rs`
- Redaction & privacy: `crates/core/base/src/redact.rs`, `docs/adr/0008-internet-address-redaction.md`
- Fuzz & property tests: `crates/core/core/src/fuzz_tests.rs`, `crates/core/core/src/proptest_wire.rs`

## Binary Framing, Magic/Version Headers, Endianness & Length Caps

All PeerParty LAN and internet tunnel integer fields are **little-endian** (exceptions: STUN/RFC 5389 and forwarded Unreal-style `lan_beacon.rs` headers, which use network byte order / big-endian). Strings and byte slices use a `u32` LE byte-length prefix followed by raw UTF-8 / bytes; lists use a `u32` LE element count. Every peer-supplied frame is untrusted: decoding stops at the first malformed field, checks trailing bytes (`r.p == b.len()`), and drops invalid messages.

| Transport / Packet | Magic | Version | Framing & Endianness | Limits & Constants |
| --- | --- | --- | --- | --- |
| LAN TCP stream (`mesh/framing.rs`) | None (length-prefixed) | `wire::VERSION = 8` (in `Hello`) | `[len: u32 LE][body: len bytes]` | `MAX_FRAME = 1 << 24` (16 MiB); `FRAME_PREALLOC = 64 * 1024`; `WRITE_BATCH_MAX = 64 * 1024`; `HELLO_MAX = 64 * 1024` (`hello.rs`) |
| LAN discovery beacon (`wire.rs`) | `b"PPR1"` (4 B) | `wire::VERSION = 8` (`u16 LE`) | `[PPR1][version: u16 LE][game: str][id: PeerId(16)][port: u16 LE]` | Default UDP port `DISCOVERY_PORT = 47590` (`mesh/mod.rs`); `Beacon::peek` reads `(version, game, id)` across versions |
| LAN UDP datagram (`mesh/types.rs`) | `b"PP"` (2 B) | `wire::VERSION = 8` (`u16 LE`) | `[PP][version: u16 LE][kind: u8][sender: PeerId(16)][body...]` (`DGRAM_HEADER = 21`) | `MAX_DATAGRAM = 1200`; `SEQ_HEADER = 8` (`epoch: u32 LE`, `seq: u32 LE`); `SEQ_WINDOW = 64` |
| Internet tunnel UDP (`inet/session/packet.rs`) | `MAGIC = 0xC7` (1 B) | `PROTO = 1` (1 B) | `[0xC7][PROTO(1)][type: u8][body...]` (`HEAD = 3`) | `MAX_PLAIN = 1200` (stream packets); `MAX_SEG = 1100`; `MAX_SEG_IN = 2048` (`inet/stream.rs`) |
| Zero-knowledge UDP relay (`inet/relay.rs`) | `RELAY_MAGIC = *b"PR"` (2 B) | `RELAY_VER = 1` (1 B) | `[PR][ver: u8][op: u8][body...]` (`HEAD_LEN = 4`) | `DEFAULT_PORT = 3479`; `MAX_RELAY_PACKET = 1500`; `MAX_RELAY_PAYLOAD = MAX_RELAY_PACKET - FORWARD_HEAD_LEN` (1448 B) |
| Forwarder beacon rewrite (`fwd/lan_beacon.rs`) | `b"SR"` inside header | Engine `1..=32` | Standard 16 B or extended `20 + subsys_len` B header; NBO (`i32 BE`) strings and IPv4/port | `MAX_LAN_BEACON_BYTES = 2048`; `MAX_SUBSYS_LEN = 64`; `MAX_NBO_STR_LEN = 256`; `MAX_SESSION_ID_LEN = 128`; `MAX_OPEN_CONNECTIONS = 1024`; `MIN_GAME_PORT = 1024` |

### Decoder Memory & Nesting Bounds (`wire/codec.rs`)

- **`PREALLOC = 256`**: Maximum initial `Vec::with_capacity` reservation when decoding a list before its elements arrive.
- **`R::count`**: Rejects any list count exceeding remaining bytes (`n > self.b.len() - self.p`), then deducts `n.saturating_mul(ELEMENT_COST)` (`ELEMENT_COST = 64`) from the decode budget (`b.len().saturating_mul(DECODE_FACTOR) + 4096`, where `DECODE_FACTOR = 8`).
- **Frame allocation shrinking (`mesh/framing.rs`)**: `read_frame_into` rejects `len > max` before reserving, caps initial reservation at `FRAME_PREALLOC` (64 KiB), and shrinks oversized buffers back to `FRAME_PREALLOC` after large frames.
- **No nested `Msg::Numbered`**: Tag `25` rejects an inner byte of `25` before recursing, and rejects any uncounted inner message (`!msg.is_counted()`).

### LAN UDP Datagram Kinds (`mesh/types.rs`, `mesh/datagram.rs`)

| Constant | Value | Body Layout | Notes |
| --- | --- | --- | --- |
| `DGRAM_PING` | `0` | Empty (legacy) or `[caps: u8][epoch: u32 LE]` | `CAP_SEQ = 1` advertises sequenced datagrams |
| `DGRAM_PONG` | `1` | Empty (legacy) or `[caps: u8][epoch: u32 LE][echo_epoch: u32 LE]` | Must echo our `conn.epoch` to enable `DGRAM_SEQ` |
| `DGRAM_MSG` | `2` | Encoded `Msg::ChanData` (tag `13`) | Legacy unsequenced unreliable channel data |
| `DGRAM_SEQ` | `3` | `[epoch: u32 LE][seq: u32 LE][Msg::ChanData]` | Dedup/reorder window `SEQ_WINDOW = 64`; foreign-address packets require matching epoch (`foreign_ok`) |

## Core LAN Message Types (`wire::Msg`)

Encoded as `[tag: u8][fields...]`. Version history in `wire.rs` documents versions 3–8 (`VERSION = 8`).

| Tag | Variant | Fields (wire order) | Counted (`is_counted`) | Purpose |
| --- | --- | --- | --- | --- |
| `1` | `Hello` | `version: u16`, `game: String`, `id: PeerId`, `name: String`, `udp: u16`, `key: [u8; 32]`, `nonce: [u8; 16]` | No | First frame each way; `id` must equal `PeerId::of_key(&key)`. Carrier (`HelloRewriter`) may rewrite `name` and `udp` before `Proof`. |
| `2` | `Search` | `search: u64`, `query: Query` | Yes | Lobby search request. |
| `3` | `SearchReply` | `search: u64`, `lobbies: Vec<Lobby>` | Yes | Matching public-view lobbies for `search`. |
| `4` | `Join` | `lobby: String`, `secret: String` | Yes | Request to join `lobby` with optional password/invite secret. |
| `5` | `JoinReply` | `lobby: String`, `result: JoinResult`, `claim: Claim` | Yes | Owner's join decision and signed ownership claim. |
| `6` | `State` | `lobby: Lobby`, `secret: [u8; 32]` | Yes | Owner's full lobby snapshot sent to members, carrying the lobby's secret key (`encode_numbered_state_unnumbered` fast path). |
| `7` | `Leave` | `lobby: String` | Yes | Member leaving `lobby`. |
| `8` | `MemberAttrs` | `lobby: String`, `attrs: Vec<Attr>` | Yes | Member's own attributes sent to the owner. |
| `9` | `Closed` | `lobby: String` | Yes | Lobby closed by owner. |
| `10` | `Kicked` | `lobby: String` | Yes | Member removed from `lobby`. |
| `11` | `ChanRequest` | `socket: String` | Yes | Request to open a peer-to-peer channel socket. |
| `12` | `ChanAccept` | `socket: String` | Yes | Accept a peer-to-peer channel socket. |
| `13` | `ChanData` | `socket: String`, `channel: u8`, `reliable: bool`, `data: Vec<u8>` | Only if `reliable` | Channel payload. Zero-alloc helpers: `decode_chan_data_ref`, `encode_numbered_chan_data_unnumbered`, `stamp_numbered_frame`. |
| `14` | `ChanClose` | `socket: String` | Yes | Close a peer-to-peer channel socket. |
| `15` | `Presence` | `kv: Vec<(String, String)>` | Yes | Full rich-presence key-value snapshot. |
| `16` | `Invite` | `connect: String`, `lobby: Option<Lobby>` | Yes | "Join me" invite with SDK connect string and/or lobby snapshot. |
| `17` | `Moved` | (none) | No | Final message on a connection retiring to a better path (e.g., LAN over tunnel). |
| `18` | `Proof` | `sig: [u8; 64]` | No | Ed25519 signature (`IdentityKey::sign_hello`, context `b"peerparty mesh hello v3"`) binding `game`, both `PeerId`s, and both nonces. Nothing else is accepted before it. |
| `19` | `Session` | `mine: u64`, `yours: u64`, `sent: u64`, `recv: u64`, `first: u64` | No | Session resume handshake (`link::Standing`, `link::can_resume`). |
| `20` | `Ack` | `recv: u64` | No | Highest contiguous counted message number received. |
| `21` | `Bye` | (none) | No | Graceful departure (skip grace-period wait). |
| `22` | `JoinElsewhere` | `lobby: String`, `owner: PeerId` | Yes | Redirect when joining a peer that no longer owns `lobby`. |
| `23` | `OwnerCheck` | `lobby: String`, `owner: PeerId` | Yes | Member asks others whether `owner` is still reachable. |
| `24` | `OwnerHere` | `lobby: String` | Yes | Owner confirms liveness via an intermediary member. |
| `25` | `Numbered` | `n: u64`, `msg: Box<Msg>` | No | Sequence-numbered wrapper for counted messages; nested tag `25` forbidden. |
| `26` | `Resend` | `from: u64` | No | Request retransmission of kept messages past `from`. |
| `27` | `Relay` | `stream: u64`, `from: PeerId`, `to: PeerId`, `data: Vec<u8>` | Yes | Encrypted in-band relay byte stream forwarded via a shared lobby peer (`lan/relay.rs`). |
| `28` | `RelayEnd` | `stream: u64`, `from: PeerId`, `to: PeerId` | Yes | End or refuse a relayed stream. |

### Nested Codec Types (`wire/codec.rs`, `lobby.rs`)

- **`JoinResult`** (`u8`): `0 = Ok`, `1 = Full`, `2 = NotFound`, `3 = NotAllowed`, `4 = TimedOut`, `5 = WrongSecret`.
- **`Permission`** (`u8`): `0 = Public`, `1 = Presence`, `2 = InviteOnly`, `3 = Friends`, `4 = Unlisted` (unknown values return `None`, never defaulting to `Public`).
- **`Value`** (`u8` tag): `0 = Bool(u8)`, `1 = Int(i64 as u64 LE)`, `2 = Double(f64::to_bits LE)`, `3 = Str(String)`.
- **`Attr`**: `[key: String][value: Value][public: u8]`.
- **`Claim`**: `[key: [u8; 32]][term: u64 LE][sig: [u8; 64]]` — Ed25519 signature over `b"peerparty lobby owner\0" || key || id_len: u32 LE || id || owner: PeerId(16) || term: u64 LE`.
- **`Lobby`**: `[id: String][namespace: String][owner: PeerId(16)][bucket: String][max_members: u32 LE][permission: u8][flags: u8][attrs: Vec<Attr>][members: Vec<Member>][claim: Claim]`, where `flags` packs `allow_invites` (`bit 0`), `host_migration` (`bit 1`), and `join_by_id` (`bit 2`).
- **`Member`**: `[id: PeerId(16)][attrs: Vec<Attr>]`.
- **`Op`** (`u8`): `0 = Eq`, `1 = Ne`, `2 = Gt`, `3 = Ge`, `4 = Lt`, `5 = Le`, `6 = Distance`, `7 = AnyOf`, `8 = NotAnyOf`, `9 = Contains`.
- **`Filter`** (`u8` tag): `0 = Attr { key, op, value }`, `1 = Bucket { op, value }`, `2 = MinMembers(i64)`, `3 = MinSlots(i64)`.
- **`Query`**: `[namespace: String][lobby_id: String ("" = None)][has_member: u8][member: PeerId(16)][max_results: u32 LE][filters: Vec<Filter>]`.

### Session Resume (`link.rs`) & In-Band Peer Relay (`lan/relay.rs`)

- **Session replay bounds (`link.rs`)**: `KEEP_MAX = 4 << 20` (4 MiB unacknowledged buffer per peer), `ACK_EVERY = 200ms`, `GAP_WAIT = 2s`, `GAP_TRIES = 3`, `BEYOND_MAX = 1 << 16` (65,536 out-of-order entries), `RESEND_EVERY = 1s`.
- **In-band relay payloads (`Msg::Relay::data`, `lan/relay.rs`)**:
  - `OFFER = 1` (`OFFER_LEN = 145`): `[1][blob: 48][sender_nonce: 16][receiver_nonce: 16][sig: 64]` signed with `IdentityKey::sign_relay` (context `b"peerparty relay v1\0"`).
  - `ANSWER = 2` (`ANSWER_LEN = 113`): `[2][blob: 48][sig: 64]`.
  - `DATA = 3`: `[3][ChaCha20-Poly1305 ciphertext + 16-byte tag]` using `counter = sent` and AD `stream.to_le_bytes()`.
  - Relay PSK: `SHA-256(b"peerparty relay v1 psk" || starter_id || far_id || stream: u64 LE)`.
  - Bounds: `HOPS_MAX = 32`, `ENDS_MAX = 32`, `CHUNK = 32 * 1024`, `BACKLOG = 1 << 20`, `HOP_QUEUE_MAX = 8 << 20`, `END_QUEUE_OVERHEAD = 64`, `RELAY_AFTER = 500ms`, `RELAY_AFTER_HIGHER = 1500ms`, `RELAY_TRY = 3s`, `WAIT_AT_MOST = 10ms`.

### Identity Key Domain Separation (`identity_key.rs`)

All long-term signatures are Ed25519 (`KEY_LEN = 32`, `SIG_LEN = 64`) with strict verification (`verify_strict`):

- Mesh hello proof: `b"peerparty mesh hello v3"`
- Auth ticket proof: `b"peerparty auth ticket v1"`
- In-band relay offer/answer: `b"peerparty relay v1\0"`
- Generic app signature (`sign_bytes`): `b"peerparty app v1\0"`
- Public-session `CONFIRM` advert (`inet/public.rs`): `b"peerparty public v1 confirm"`
- Public key fingerprint (`fingerprint`): first 8 bytes of `SHA-256(b"peerparty public id" || pubkey)` formatted as `xxxx-xxxx-xxxx-xxxx`.

## Internet Tunnel Envelope (`inet/`)

One UDP socket demultiplexes three protocols by the first byte (`inet/mod.rs`):

- **STUN (`inet/stun.rs`)**: first byte top 2 bits `00` (`b & 0xC0 == 0`), length `>= 20`, RFC 5389 cookie `[0x21, 0x12, 0xA4, 0x42]` at bytes `4..8`.
- **DHT bencode (`inet/dht.rs`)**: starts with `'d'` (bencoded dictionary).
- **PeerParty tunnel (`inet/session/packet.rs`)**: starts with `MAGIC = 0xC7`, `PROTO = 1`.

### Room Code Key Derivation (`inet/code.rs`)

A `RoomCode` holds `SECRET_LEN = 15` random bytes (120 bits), encoded in Crockford base32 as `PP1-XXXX-XXXX-XXXX-XXXX-XXXX-XXXX-CC` (`DATA_CHARS = 24`, `CHECK_CHARS = 2` from the first 10 bits of `SHA-256(b"peerparty room code check" || secret)`). Legacy prefix `LB1` is still accepted. Keys are derived via `HKDF-SHA256(salt = b"peerparty/inet/v1", ikm = secret)`:

- `psk()` — info `b"psk"` (32 B): handshake X25519/HKDF salt.
- `init_key()` — info `b"init-mac"` (32 B): `mac16` key for `T_INIT`.
- `room_id()` — info `b"room-id"` (first 8 B): public room discriminator in handshake headers.
- `topic(game, slot)` — `SHA-1(b"peerparty/1/room/" || hkdf("topic") || 0 || game || 0 || slot: u64 BE)` (20 B DHT info-hash, rotating hourly).
- `RoomCode::public()` — deterministic secret from first 15 bytes of `SHA-256(b"peerparty public sessions v1")`; security comes from per-player Ed25519 signatures instead of secrecy.

### Tunnel Packet Types (`inet/session/packet.rs`)

Common header (`HEAD = 3`): `[MAGIC(0xC7)][PROTO(1)][type: u8]`.

| Constant | Value | Layout & Exact Size | Authentication / Protection |
| --- | --- | --- | --- |
| `T_INIT` | `1` | `[head(3)][room_id(8)][blob(48)][optional cookie(16)][mac16(16)]` (`INIT_LEN = 75`, `INIT_COOKIE_LEN = 91`) | `mac16` under `init_key` over everything preceding the tag; `blob` is `ephemeral_x25519_pub(32) \|\| nonce(16)`. |
| `T_COOKIE` | `4` | `[head(3)][room_id(8)][target_blob(48)][cookie(16)]` (`COOKIE_LEN = 75`) | Stateless rotating HMAC cookie (`CookieJar`, `COOKIE_FOR = 10s`); reply size never exceeds `T_INIT` (anti-amplification). |
| `T_CONFIRM` | `2` | `[head(3)][room_id(8)][sender_blob(48)][target_blob(48)][sealed_body + tag(16)]` (`CONFIRM_AD = 107`) | Sealed with ChaCha20-Poly1305 using `CONFIRM_COUNTER = u64::MAX` and AD = first 107 bytes. Room body is `PeerInfo::encode`; public body is `public::advert` (`[len: u16 LE][info][pubkey: 32][sig: 64]`). |
| `T_DATA` | `3` | `[head(3)][counter: u64 LE][ciphertext + tag(16)]` | Sealed with ChaCha20-Poly1305 using 12-byte nonce `[0,0,0,0, counter: u64 LE]`, AD = `[head(3)][counter(8)]`. `counter == CONFIRM_COUNTER` rejected on data path. |

### Handshake, Session Keys & Replay Protection (`crypto.rs`)

- **Key exchange**: Each side generates `Ephemeral` (`x25519_dalek::StaticSecret` + 16-byte OS CSPRNG nonce → 48-byte `blob`). `Keys::derive` rejects reflected blobs (`mine.blob == *peer`) and low-order points (`!dh.was_contributory()`).
- **KDF**: `HKDF-SHA256(salt = psk, ikm = dh)`, expanded with `expand_multi_info(&[b"peerparty inet v1 keys", lo, hi], &mut okm)` (sorted `(lo, hi)` blobs) to 64 bytes → two directional ChaCha20-Poly1305 keys. Both HKDF state and `okm` are wiped (`wipe` / `zeroize`).
- **Replay window**: `Replay` tracks `newest: Option<u64>` and a `u128` bitmask (128-packet sliding window). `fresh(c)` checks before AEAD open; `commit(c)` records only after authentication succeeds.
- **Public mode (`inet/public.rs`)**: `CONFIRM` wraps `PeerInfo` (max 1024 B per string) in `public::advert`, binding `room_id`, `sender_blob`, `receiver_blob`, and `info` with Ed25519 `verify_strict` (SIGMA-style).
- **In-process bridge (`inet/bridge.rs`)**: Confirmed sessions attach via synthetic loopback addresses in `127.128.0.0/9` with `PipeReader`/`DirectWriter` (`WRITE_CHUNK = 64 * 1024`) and direct `DgramTx` callbacks. `peer_hello` rewrites the remote `Hello` name (`public::sanitize_name` or signed public name) and UDP port marker.

### `T_DATA` Inner Frames (`inet/session/packet.rs`, `inet/session/state_machine/frames.rs`)

Plaintext of a `T_DATA` packet is a concatenation of typed frames; an unknown frame tag ends parsing of the remainder of that packet (forward compatibility).

| Constant | Tag | Layout | Notes / Bounds |
| --- | --- | --- | --- |
| `F_SEG` | `1` | `[1][seq: u32 LE][len: u16 LE][data: len]` | Rejects `len > stream::MAX_SEG_IN` (`2048`) with `FrameError::SegmentTooBig`. |
| `F_ACK` | `2` | `[2][next: u32 LE][sack: u64 LE]` | Cumulative `next` + 64-bit selective ACK bitmap starting at `next + 1`. |
| `F_DGRAM` | `3` | `[3][len: u16 LE][mesh_dgram: len]` | Verified via `mesh::datagram_is_from(data, peer_id)` before delivery. |
| `F_PING` | `4` | `[4][ts_us: u64 LE]` | Rate-limited to one `F_PONG` per received packet. |
| `F_PONG` | `5` | `[5][ts_us: u64 LE]` | Updates session RTT estimate. |
| `F_CLOSE` | `6` | `[6]` or `[6][CLOSE_LEAVING(1)]` | Ends session; `CLOSE_LEAVING` signals immediate departure (`LEAVING = "\0leaving"`). |
| `F_ADDRS6` | `7` | `[7][count: u8][count × (ipv6: 16, port: u16 LE)]` | Filtered by `usable_v6`, capped at `MAX_ALT = 4`. |

### Reliable Tunnel Stream Bounds (`inet/stream.rs`)

- `MAX_SEG = 1100` bytes (outbound segment size), `MAX_SEG_IN = 2048` bytes (inbound segment cap).
- `MAX_QUEUED = 4 << 20` (4 MiB send backlog), `MAX_IN_FLIGHT = 1024` segments, `RECV_WINDOW = 2048` out-of-order segments, `RX_POOL_CAP = 64`.
- RFC 6298 RTT/RTO: `INITIAL_RTO = 500ms`, `MIN_RTO = 150ms`, `MAX_RTO = 4s`, `INITIAL_CWND = 16.0`.
- Session timers (`inet/session/packet.rs`): `INIT_EVERY = 250ms`, `INIT_FAST_FOR = 5s`, `INIT_SLOW = 1s`, `PREDICT_AFTER = 3s`, `KEEPALIVE = 5s`, `DEAD_AFTER = 30s`, `FINISH_FOR = 10s`, `PROBE_FOR = 20s`, `PROBE_EVERY = 1s`, `PATH_QUIET = 12s`, `ADVERT_EVERY = 60s`.

### Zero-Knowledge UDP Relay (`inet/relay.rs`)

Header (`HEAD_LEN = 4`): `[0x50 ('P')][0x52 ('R')][RELAY_VER(1)][op: u8]`. Opaque 16-byte routing tokens: `room_tag = mac16(init_key, &[b"peerparty-relay-room", room_id])` and `peer_token = mac16(init_key, &[b"peerparty-relay-peer", &id.0])`. Synthetic session addresses use `240.a.b.c:port`.

| Constant | Op | Layout & Length | Bounds |
| --- | --- | --- | --- |
| `OP_CHALLENGE_REQ` | `1` | `[head(4)][nonce(8)][pad...]` (`>= CHALLENGE_REQ_LEN = 32`) | Padded larger than `ChallengeAck` (28 B) to prevent amplification. |
| `OP_CHALLENGE_ACK` | `2` | `[head(4)][nonce(8)][cookie(16)]` (`CHALLENGE_ACK_LEN = 28`) | Stateless cookie valid for `CHALLENGE_TTL = 10s`. |
| `OP_REGISTER` | `3` | `[head(4)][room_tag(16)][token(16)][nonce(8)][cookie(16)]` (`REGISTER_LEN = 60`) | Same-IP NAT rebind allowed; cross-IP takeover rejected. |
| `OP_REGISTERED` | `4` | `[head(4)][nonce(8)]` (`REGISTERED_LEN = 12`) | Confirms active registration (`REG_TTL = 120s`). |
| `OP_FORWARD` | `5` | `[head(4)][room_tag(16)][src(16)][dst(16)][payload...]` (`FORWARD_HEAD_LEN = 52`) | `1..=MAX_RELAY_PAYLOAD` (1448 B); requires active `src` matching sender addr and active `dst`. |
| `OP_LIST` | `6` | `[head(4)][room_tag(16)][token(16)]` (`LIST_LEN = 36`) | Requires active `token` matching sender addr. |
| `OP_PEERS` | `7` | `[head(4)][count: u8][count × token(16)]` | `count <= MAX_PEERS_LIST` (`32`). |

Server limits: `MAX_REGISTRATIONS = 1024`, `MAX_PER_IP = 16` (IPv6 grouped by `/64` via `public::limit_key`), `ctrl_limit = (burst 32, 8/s)`, `fwd_limit = (burst 512, 256/s)`.

### Untrusted-Input & Public-Session Abuse Bounds (`inet/mod.rs`, `inet/session/packet.rs`, `inet/guard.rs`, `inet/public.rs`)

| Constant | Value | Scope |
| --- | --- | --- |
| `MAX_SESSIONS` / `PUBLIC_MAX_SESSIONS` | `32` / `16` | Total concurrent tunnel sessions (room / public mode). |
| `PUBLIC_HALF_OPEN_TOTAL` | `PUBLIC_MAX_SESSIONS / 2` (`8`) | Max unverified inbound sessions globally. |
| `PUBLIC_HALF_OPEN_PER_IP` / `PUBLIC_HALF_OPEN` | `8` / `10s` | Max unverified handshakes per IP (or `/64`) and timeout. |
| `PUBLIC_PER_KEY` / `PUBLIC_PER_IP` | `4` / `32` | Max sessions per verified Ed25519 key / per IP. |
| `MAX_EARLY` / `PUBLIC_MAX_EARLY` | `8 MiB` / `1 MiB` | Stream bytes buffered before bridge attaches. |
| `PUBLIC_INIT_BURST` / `PUBLIC_INIT_RATE` | `32.0` / `8.0` req/s | Per-IP handshake token bucket (`RateLimit`, `MAX_TRACKED = 4096`). |
| `COOKIE_BURST` / `COOKIE_RATE` | `64.0` / `32.0` req/s | Global cookie-emission token bucket (`COOKIE_FOR = 10s`). |
| `BLOCKED_FOR` / `NEW_KEY_COOLDOWN` | `600s` / `1800s` | Temporary block duration and unknown-key cooldown on blocked IP (`/64`). |
| `RECENT_BLOCKS` / `MAX_ENDED` | `64` / `1024` | Bounded FIFO tracking tables in `AbuseGuard` / `ControlState`. |
| `MAX_NAME` / `MAX_BLOCKED` / `MAX_PINS` / `MAX_SESSION_PINS` | `32` chars / `10_000` / `4096` / `65536` | Public display name, blocklist, on-disk pins, and in-memory pin caps. |

## Redaction Invariants (`crates/core/base/src/redact.rs`)

See [ADR 0008](adr/0008-internet-address-redaction.md) for rationale.

- **Per-run keyed tags:** External peer addresses format as `peer-<6 hex>` via `mac16` with a random 32-byte key generated once per process run. Own public socket formats as `<hidden>:<port>`.
- **Type-safe wrappers (`#[repr(transparent)]`):** `RedactedIp`, `RedactedAddr`, `RedactedOwnAddr`, and `RedactedLanAddr` always redact in `Display` and `Debug` unless `PEERPARTY_INET_DEBUG=1` is set (`redact::debug()`). `RedactedLanAddr` prints `is_local` addresses (loopback, RFC1918, link-local, unspecified, `100.64.0.0/10` CGNAT, `198.18.0.0/15` stand-ins, IPv6 ULA/link-local) verbatim and tags everything else.
- **Deterministic non-identifying ranges:**
  - `stand_in(id)`: `198.18.0.0/15` (RFC 2544 benchmarking range) for internet tunnel peers.
  - `vlan_ip(id)`: `10.241.0.1`–`10.255.255.254` inside `10.240.0.0/12` (`is_vlan_ip`).
  - `vlan_mac(id)`: locally-administered unicast `02:50:50:xx:yy:zz`.
- **Game-data & name scrubbing:** `scrub` / `scrub_int` replace embedded IPv4/IPv6 addresses (including Unicode decimal digits in `DIGIT_ZEROS`, full-width dots/colons, and IPv4-mapped IPv6) with the peer's stand-in address while preserving version-like keys (`names_a_version`). `public::sanitize_name` strips control/invisible/bidi characters, caps at `MAX_NAME = 32`, and replaces empty strings or anything matching `has_address` with `"Player"`.
- **Unrewritten beacon diagnostics (`fwd/lan_beacon.rs`):** `describe_unrewritten_lan_beacon` emits only structural metadata (`len`, `header`, `ver`, `plat`, `subsys`, `stage`/`reason`) — never raw IPv4 addresses, hostnames, player names, or payload bytes.
- **Log-line PII scrubbing:** `redact::log_line` strips user paths, OS login names, hostnames, emails, and Windows SIDs before disk writes — always active even when `PEERPARTY_INET_DEBUG=1`.

## Fuzz & Property-Based Test Coverage

| Suite | File | Targets Covered |
| --- | --- | --- |
| Deterministic mutation & noise (`ROUNDS = 20_000`) | `crates/core/core/src/fuzz_tests.rs` | `wire_messages_survive_mutation_and_noise` (`Msg::decode`, `decode_chan_data_ref`, round-trip), `the_address_scrubber_survives_mutation_and_noise` (`redact::scrub`, `scrub_int`, `has_address`), `beacons_survive_mutation_and_noise` (`Beacon::decode`), `lan_beacon_rewriter_survives_mutation_and_noise` (`fwd::rewrite_lan_beacon_host_ip`), `bencode_and_dht_replies_survive_mutation_and_noise` (`dht::B::decode`, `Dht::handle`, `TestNode::answer`), `stun_responses_survive_mutation_and_noise` (`stun::parse_response`, `stun::is_stun`), `room_codes_and_adverts_survive_noise` (`RoomCode::parse`, `public::open_advert`, `public::sanitize_name`), `forwarder_udp_frames_and_vlan_addresses_survive_noise` (`fwd::parse_udp_frame`, `vlan_ip`, `vlan_mac`, `is_excluded_broadcast`), `relay_frames_survive_mutation_and_noise` (`relay::decode`, `RelayServer::handle_packet`). |
| Property-based (`proptest`, 256 cases; 16 under Miri) | `crates/core/core/src/proptest_wire.rs` | `wire_msg_round_trip`, `wire_msg_numbered_chan_data_parity` (`encode_numbered_chan_data_unnumbered` + `stamp_numbered_frame` + `decode_chan_data_ref`), `wire_msg_decode_never_panics_or_overflows_stack` (including nested tag `25` rejection), `beacon_round_trip_and_fuzz`, `crypto_seal_open_round_trip_and_tamper_rejection`, `replay_window_accepts_first_seen_and_rejects_duplicates`, `bencode_round_trip_and_panic_freedom`. |
