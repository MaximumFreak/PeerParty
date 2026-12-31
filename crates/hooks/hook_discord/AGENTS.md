# `hook_discord` Subsystem Guide

Discord Game SDK (`discord_game_sdk.dll` v2/v3) and Discord Social SDK (`discord_partner_sdk.dll`) interception layer: current user, provisional accounts, relationships, rich presence, activity invites/joins, lobbies, P2P and chat messaging, local storage, achievements, and voice call stubs.

## Key Modules
- `crates/hooks/hook_discord/src/lib.rs`: crate root exposing both `discord` (Game SDK) and `social` (Social SDK) modules.
- `crates/hooks/hook_discord/src/discord/mod.rs` & `abi.rs`, `abi/managers.rs`: `DiscordCreate` entry point, v2/v3 C struct layout helpers, and `IDiscordCore` manager tables.
- `crates/hooks/hook_discord/src/discord/state.rs` & `state/lobby.rs`: traced session state, lobby metadata/members, and queued callbacks.
- `crates/hooks/hook_discord/src/discord/managers/`: `lobby.rs`, `lobby_ops.rs`, `network_overlay.rs`, `social.rs`, `storage_voice.rs`, `voice_ach.rs` (store manager stays offline).
- `crates/hooks/hook_discord/src/social/mod.rs` & `abi.rs`: Social SDK export-name swap wiring reusing the DLL's own `Discord_Alloc` / `Discord_Free`.
- `crates/hooks/hook_discord/src/social/client/` & `handles/`: `lifecycle.rs`, `lobbies.rs`, `messaging.rs`, `social.rs`, `voice.rs`, and handle wrappers (`activity.rs`, `auth_voice.rs`, `call.rs`, `channels_users.rs`, `lobby_msg.rs`).
- `crates/hooks/hook_discord/src/social/state.rs` & `state/data.rs`: traced Social SDK state and channel/lobby backing.

## Invariants
- See root `AGENTS.md` § Architecture & Hook Invariants.
- **No unowned grants:** `IDiscordStoreManager` and any commerce/SKU/entitlement calls must answer as offline with nothing owned (`LEGAL.md`).
- **FFI & allocation safety:** Wrap every top-level `extern` entry point in `ffi_fn!`. In the Social SDK, allocate strings and spans passed back to the game through the DLL's own `Discord_Alloc` / `Discord_Free`.
- **Lock ordering:** Use `peerparty_base::sync::traced::Mutex` with `LockLevel::SdkState` and never hold locks across game callbacks.

## Verification
- `cargo clippy --locked --no-deps --all-targets -p peerparty_hook_discord -- -D warnings -D dead_code -D unused_imports`
- `cargo nextest run --profile ci --locked -p peerparty_hook_discord`
