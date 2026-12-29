# ADR 0001: Four-Tier Workspace Dependency Architecture

- **Status:** Accepted
- **Date:** 2026-12

## Context

PeerParty ships both a desktop/compositor binary (`peerparty`) and an injected hook DLL (`peerparty_hook`, compiled for x64 and x86 on Windows), plus a native Linux Vulkan capture layer (`peerparty_vk_layer`). As the repository grew to 54 crates covering dozens of multiplayer SDK stand-ins, ad-hoc dependencies threatened compile times, `unsafe` auditing, and platform isolation (e.g., pulling Windows hook code into Linux builds or UI code into the LAN core).

## Decision

Partition the workspace into four strict dependency tiers (`0 -> 1 -> 2a/2b -> 3`), enforced mechanically by `tools/hygiene_check.py` and documented in the generated `docs/architecture-map.md`:

- **Tier 0 — Foundations:** `crates/core/base`, `crates/core/protocol`, `crates/core/vk_proto`.
- **Tier 1 — Shared Core & Runtime:** `crates/core/core`, `crates/app/rt`, `crates/hooks/hook_rt`, `crates/core/vk_layer`.
- **Tier 2a — App Subsystems:** `companion`, `display`, `gfx`, `input`, `layout`, `overlay`, `perf`, `scan`, `shell_ui`, `steamos`, `sys`, `ui_kit`.
- **Tier 2b — Extracted Hook Layers:** per-SDK/service BaaS stand-ins (`hook_*`) and interception subsystems (`hook_input`, `hook_saves`, `hook_video`, `hook_voice`, `hook_window`).
- **Tier 3 — Composition Roots:** `crates/app/host`, `crates/hooks/hook`, `crates/app/app`.

## Consequences

- Changes to one SDK stand-in only recompile that Tier 2b crate and `peerparty_hook`, never unrelated app or core crates.
- Pure-HTTP BaaS stand-ins enforce `#![forbid(unsafe_code)]`, confining `unsafe` auditing to documented crates.
- Adding or moving a crate requires keeping `tools/workspace_graph.py`, `docs/architecture-map.md`, `AGENTS.md`, and CI workflows in sync (verified by hygiene checks).

## Evolution / Amendment

The hook layer originally grouped under Tier 2b has since been split into two strictly ordered sub-tiers (`0 -> 1 -> 2a/2b -> 2c -> 3`, enforced by `tools/workspace_graph/arch_map.py`):

- **Tier 2b — Hook Primitives:** shared interception crates (`hook_input`, `hook_video`, `hook_window`, `hook_voice`, `hook_saves`).
- **Tier 2c — SDK Stand-Ins:** per-SDK/service BaaS and platform hook crates (may depend on Tier 2b primitives, never vice versa).

The original ADR text above is preserved as historical context.
