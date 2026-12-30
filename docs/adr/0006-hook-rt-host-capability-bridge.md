# ADR 0006: `hook_rt::host` Capability Bridge and Thread-Local Test Isolation

- **Status:** Accepted
- **Date:** 2026-12

## Context

Extracting dozens of SDK stand-ins into independent Tier 2b crates (`crates/hooks/hook_*`) keeps compilation fast and isolates `unsafe` auditing, but those crates still need runtime services owned by the Tier 3 composition root `peerparty_hook` (networking, HTTPS/TLS accept loops, hub IDs, invites, IPC, overlay dialogs, saves, import swaps, and cross-SDK bridges). Allowing Tier 2b crates to depend on `hook` would create a dependency cycle, while storing mutable global test hooks in a process-wide `OnceLock` makes parallel `cargo nextest` / `cargo test` runs interfere with one another.

## Decision

1. **Trait-based capability bridge (`crates/hooks/hook_rt/src/host/mod.rs`):** Define narrow capability traits (`ConfigHost`, `HttpsHost`, `HubHost`, `InviteHost`, `IpcHost`, `NetHost`, `NetIpfwdHost`, `NetVlanHost`, `OverlayHost`, `SavesHost`, `ProcessHost`, `BridgeHost`) combined into `Host`, registered once by `peerparty_hook` via `set_host`. Expose a flat free-function facade (`net`, `https`, `hub`, `invite`, `ipc`, `overlay`, `saves`, `swap`, `watch`, `child`, `modes`, `screen_prefs`) and typed `TypeId`-keyed `bridge<T>()` lookups so `hook_rt` stays free of individual SDK types.
2. **Thread-local test overrides & `NoopHost` (`crates/hooks/hook_rt/src/host/noop.rs`):** Gate `TEST_HOST` behind `#[cfg(any(test, feature = "test-util"))]`. Tests install scoped overrides via `with_test_host` or `without_test_host`, both returning a `!Send` RAII `TestHostGuard` that restores the previous override on drop (including across panics), with `NoopHost` providing a zero-boilerplate default implementation.

## Consequences

- Tier 2b SDK crates depend only on Tier 0/1 crates (`base`, `protocol`, `core`, `hook_rt`), preserving strict four-tier acyclicity (`0 -> 1 -> 2a/2b -> 3`).
- Unit tests across hook crates run safely in parallel without mutating process-wide `OnceLock` state.
- Adding a new host capability requires updating the trait in `hook_rt::host`, `NoopHost`, the facade, and the zero-sized adapter in `peerparty_hook`.

## Evolution / Amendment

The original `TypeId`/`dyn Any` `BridgeHost` lookup has since been replaced with explicit compile-time capability traits (`CrossSdkHost`, `WindowStateHost`, `InputStateHost`) alongside `host::has_host()`, eliminating runtime type-erased downcasting in `crates/hooks/hook_rt/src/host/mod.rs` and its `facade`/`traits`/`noop` modules. In addition, the hook layer terminology originally grouped under Tier 2b was split into two ordered sub-tiers matching [ADR 0001](0001-four-tier-workspace.md):

- **Tier 2b — Hook Primitives:** shared interception crates (`hook_input`, `hook_video`, `hook_window`, `hook_voice`, `hook_saves`).
- **Tier 2c — SDK Stand-Ins:** per-SDK/service BaaS and platform hook crates (which depend on Tier 0/1 and may depend on Tier 2b primitives, never vice versa).

The original ADR text above is preserved as historical context.
