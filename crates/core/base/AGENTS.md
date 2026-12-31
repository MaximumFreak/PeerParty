# `base` Subsystem Guide

Low-level primitives shared across hooks, app crates, and the LAN engine (`peerparty_base`).

## Key Modules
- `crates/core/base/src/sync.rs` & `crates/core/base/src/sync/traced/`: non-poisoning `Mutex`, `RwLock`, `Condvar`, and lock-order-checked `traced::Mutex` (thread registry & formatting in `registry.rs`).
- `crates/core/base/src/seqlock.rs`: lock-free-reader `SeqLock` over `AtomicU32` / `AtomicU64`.
- `crates/core/base/src/com.rs` & `crates/core/base/src/com/`: RAII `ComPtr<T>` / `ComRef<'a, T>` wrappers and D3D11/DXGI/DirectComposition helpers (`d3d11`, `dxgi.rs`, `dcomp.rs`).
- `crates/core/base/src/redact.rs` & `crates/core/base/src/redact/`: peer IP and personal path/PII redaction (`log_pii.rs`, `patterns.rs`), plus zero-cost `RedactedIp`, `RedactedAddr`, `RedactedOwnAddr`, and `RedactedLanAddr` newtypes whose `Display`/`Debug` always route through `redact::*`.
- `crates/core/base/src/own.rs`: registry of PeerParty's own listening TCP/UDP ports so the typed-IP forwarder skips them.
- `crates/core/base/src/md5.rs` & `crates/core/base/src/sha1.rs`: zero-allocation MD5 / HMAC-MD5 (RFC 1321 / RFC 2104) and SHA-1 (FIPS 180-4).
- `crates/core/base/src/peer_id.rs`: `PeerId` identifier type re-exported at the crate root.
- `crates/core/base/src/hash.rs`, `crates/core/base/src/hex.rs`, `crates/core/base/src/lib.rs`: FNV-1a hashing, hex codecs (`hex`/`unhex`), OS CSPRNG (`random`/`random_array`), HMAC-SHA256 (`hmac_sha256`/`mac16`/`mac16_ok`), `loopback_only`, `wide_str`.

## Invariants
- **Strict docs & unsafe policy:** `#![deny(clippy::undocumented_unsafe_blocks)]` and `#![cfg_attr(not(test), deny(clippy::indexing_slicing))]` apply at the crate root, with `missing_docs` and `missing_safety_doc` inherited via `[lints] workspace = true`.
- **Address & PII redaction:** Route all peer addresses and user paths destined for logs or game-visible output through `redact`.
- **Own-port tracking:** Every PeerParty-owned TCP listener or UDP socket must hold an `own` guard for its lifetime.
- **Test isolation:** Use feature `test-util` (`force_loopback_for_test`) instead of mutating process-wide env vars in parallel tests.

## Verification
- `cargo clippy --locked --no-deps --all-targets -p peerparty_base -- -D warnings -D dead_code -D unused_imports`
- `cargo nextest run --profile ci --locked -p peerparty_base`
