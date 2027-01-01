# `hook_playfab` Subsystem Guide

PlayFab web API, Multiplayer (Lobby & Matchmaking), and Party (networks, voice chat, Xbox Live chat permissions) interception layer (`peerparty_hook_playfab`).

## Key Modules
- `crates/hooks/hook_playfab/src/lib.rs`: public API re-exports and `XboxLiveBridge` (with thread-local test fallback XUID storage).
- `crates/hooks/hook_playfab/src/playfab/mod.rs`: `HOST_SUFFIX`, request redirection, entity IDs, and layer gating (`wanted`, `game_wants`, `redirect`).
- `crates/hooks/hook_playfab/src/playfab/api.rs` & `crates/hooks/hook_playfab/src/playfab/api/`: REST handlers (`account.rs`, `empty.rs`, `lobby.rs`, `matchmaking.rs`, `tests.rs`).
- `crates/hooks/hook_playfab/src/playfab/mp/`: Multiplayer Lobby & Matchmaking hooks (`mod.rs`, `exports.rs`, `events.rs`, `lobby.rs`, `search.rs`, `types.rs`, `tests.rs`).
- `crates/hooks/hook_playfab/src/playfab/party/`: Party networking, chat, and voice bridge (`mod.rs`, `auth.rs`, `chat.rs`, `endpoints.rs`, `exports.rs`, `state.rs`, `xbl.rs`, `tests.rs`).

## Invariants
- **Store & entitlement safety:** Web API gaps return an empty success (granting nothing), and store/entitlement/DLC calls fail rather than unlocking content. Log unhandled calls with `gap:` rather than hanging.
- **FFI & lock discipline:** `#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]`. Wrap every `extern` entry point in `ffi_fn!`, arm detours via `DetourSlot`, preserve `LastErrorGuard`, and use `traced::Mutex` in ascending `LockLevel` order.
- **Test isolation:** Keep fallback XUID state thread-local under `#[cfg(test)]` and scope tests with `hook_rt::host::without_test_host()` / `with_test_host`.
- **No game names:** Describe PlayFab API behavior, never specific game titles.

## Verification
- `cargo clippy --locked --no-deps --all-targets -p peerparty_hook_playfab -- -D warnings -D dead_code -D unused_imports`
- `cargo nextest run --profile ci --locked -p peerparty_hook_playfab`
