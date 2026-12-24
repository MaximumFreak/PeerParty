# ADR 0002: Vendored `retour` with Local Safety Fixes

- **Status:** Accepted
- **Date:** 2026-12

## Context

Inline API detouring inside arbitrary game processes relies on `retour = "0.3.1"`. Four upstream bugs caused real crashes, deadlocks, or leaked hooks in target games:

1. Relocated RIP-relative displacements were written over the last four bytes of the instruction, corrupting instructions with trailing immediates such as `cmp dword [rip+d], imm8`.
2. Upstream mutexes remained poisoned if the disassembler panicked on unrecognized bytes, causing every subsequent hook installation in that game process to fail.
3. Dropping a detour only disabled it inside a `debug_assert!`, leaving detours active in release builds.
4. Enabling or disabling a detour on Windows called `region::protect_with_handle`, which allocates a `Vec` on the process heap and can deadlock when invoked while other threads are suspended.

## Decision

Vendor `retour` in `vendor/retour` and patch crates.io resolution via `[patch.crates-io]` in `Cargo.toml` with four targeted fixes:

- Compute the true RIP-relative displacement offset instead of assuming the final four bytes.
- Recover from poisoned internal locks so an unexpected disassembler panic does not brick subsequent hooking.
- Always disable a dropped detour in release builds as well as debug builds.
- Call `VirtualProtect` directly with stack-only state on Windows so no heap allocation occurs while threads are frozen.

## Consequences

- Inline detours stay safe inside release builds and during thread-frozen patching windows.
- Upgrading `retour` requires diffing against `vendor/retour` (BSD-2-Clause license preserved alongside the vendored source) until upstream incorporates the fixes.
- All hook crates must still arm detours exclusively through `DetourSlot` (`hook_rt::sys::detour`), never raw `retour` globals.
