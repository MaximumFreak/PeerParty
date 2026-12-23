# Contributing to PeerParty

Thanks for contributing to PeerParty. Start with [AGENTS.md](AGENTS.md) for the
workspace layout, hook invariants, and full contributor rules.

## Key Documentation

- [AGENTS.md](AGENTS.md): crate layout, build/check commands, architecture and hook
  invariants, and PR conventions.
- [docs/architecture-map.md](docs/architecture-map.md): generated 4-tier crate
  dependency matrix.
- [docs/testing.md](docs/testing.md): automated unit, loopback, split-screen, and
  two-copy SDK test suites (including `PPTEST_*` variables).
- [LEGAL.md](LEGAL.md): legal boundaries, third-party code, and what PeerParty writes
  on disk.
- [SECURITY.md](SECURITY.md): private reporting for security vulnerabilities and
  rights-holder concerns.

## Development & Verification

The pinned Rust toolchain is specified in `rust-toolchain.toml`.

Run the CI-parity verifier before opening a PR:

```sh
python tools/verify.py
```

Useful flags:

- `--all`: verify the entire workspace instead of only affected crates.
- `--dry-run`: preview the planned steps without running them.
- `--linux` (or `--platform {auto,win32,linux}`): run the Linux CI-parity plan.
- `--fix`: format code, regenerate `docs/architecture-map.md`, and update baselines.

For faster Windows unit tests without rebuilding embedded x64/x86 hook DLLs, run
`tests\unit.ps1` (or set `PEERPARTY_HOOKS=none` with `cargo test --workspace --locked`).
See [README.md](README.md#build-from-source) for Windows and Linux / SteamOS build
commands, and [docs/testing.md](docs/testing.md) for full test instructions.

## Pull Request Conventions

- Keep each PR focused on a single change without unrelated edits or whole-file
  reformatting.
- Match surrounding naming and style; format edited code with `cargo fmt --all`.
- Describe what you tested: automated checks run, plus the SDK version and setup
  (two PCs, two copies on one PC, or internet) for changes tests cannot cover.
- Follow the hook and safety invariants in [AGENTS.md](AGENTS.md) (including
  `ffi_fn!`, `DetourSlot`, `LastErrorGuard`, `traced::Mutex` with ascending
  `LockLevel`, `ComPtr`/`ComRef`, centralized `peerparty_protocol::env::*` constants,
  and avoiding brittle `.unwrap()` in production code).

## Strict Rules

See [AGENTS.md](AGENTS.md#rules) and [LEGAL.md](LEGAL.md) for the full list. In short:

- **No game names** in code, comments, tests, fixtures, or docs. Describe SDK
  behavior instead.
- **No store, licence, DLC, or entitlement bypasses.** Those queries stay with the
  store SDK or return empty/offline.
- **No anti-cheat bypasses.** PeerParty stops games where EasyAntiCheat or BattlEye
  loads, or that start an EOS Anti-Cheat session while the EOS layer is on.
- **Permissive licenses only** (MIT, Apache-2.0, BSD, ISC, Zlib, and similar). Do not
  copy code without a compatible license or commit game/SDK files, headers, or DLLs.
- **No unapproved links or private references.** Keep third-party licenses beside
  ported code and never commit local or private configuration/notes.
- **Keep addresses hidden** by routing peer addresses through `crates/core/base/src/redact.rs`.
- **Treat public-session input as untrusted**: bound sizes, rates, and counts, and
  keep PeerParty's own sockets registered with `crates/core/base/src/own.rs`.
