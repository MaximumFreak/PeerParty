# Contributing to PeerParty

Thanks for contributing to PeerParty. Start with [AGENTS.md](AGENTS.md) for the
workspace layout, hook invariants, and full contributor rules.

## Key Documentation

- [AGENTS.md](AGENTS.md): crate layout, build/check commands, architecture and hook
  invariants, and PR conventions.
- [docs/architecture-map.md](docs/architecture-map.md): generated tiered crate
  dependency matrix (`0 -> 1 -> 2a/2b -> 2c -> 3`).
- [docs/testing.md](docs/testing.md): automated unit, loopback, split-screen, and
  two-copy SDK test suites (including `PPTEST_*` variables).
- [LEGAL.md](LEGAL.md): legal boundaries, third-party code, and what PeerParty writes
  on disk.
- [SECURITY.md](SECURITY.md): private reporting for security vulnerabilities and
  rights-holder concerns.

## Development & Verification

The pinned Rust toolchain is specified in `rust-toolchain.toml`. Full local Python
tooling (`tools/verify.py`, `tools/hygiene_check.py`, `tools/check_notices.py`)
requires **Python 3.11+** (stdlib `tomllib`). The `tools/workspace_graph.py` CI
planners (`ci-plan`, `sanitizer-plan`, `miri-plan`) keep a minimal stdlib-only
fallback for Python 3.10 runners (e.g., Ubuntu 22.04). To match CI type checking and linting locally, install the pinned `mypy` version
(e.g., into `~/.local/share/mypy-venv`, which `tools/verify.py` detects automatically:
`pip install --require-hashes -r .github/requirements-mypy.txt`) and `ruff` on `PATH`
(unlike `mypy`, `ruff` has no venv fallback:
`pip install --require-hashes -r .github/requirements-ruff.txt`).

Run the CI-parity verifier before opening a PR:

```sh
python3 tools/verify.py
```

Flags (run `python3 tools/verify.py --help` for argparse details):

- `--changed`: verify only affected crates (default).
- `--all`: verify the entire workspace instead of only affected crates.
- `--base <ref>`: git base ref for `--changed` (default: `origin/main`).
- `--linux`: target the Linux CI-parity plan (dispatches via WSL on Windows when not `--dry-run`).
- `--platform {auto,win32,linux}`: target platform for planning or verification (default: `auto`; mutually exclusive with `--linux`).
- `--no-x86`: skip `i686-pc-windows-msvc` clippy.
- `--no-cargo`: run only non-Cargo hygiene checks, Python tool unit tests, and fixes without invoking Cargo.
- `--skip-deny`: skip optional `cargo-deny` checks (workspace and fuzz).
- `--skip-machete`: skip the optional `cargo-machete` check.
- `--no-linters`: skip optional linters (`actionlint`, `shellcheck`, `ruff`, `mypy`, `typos`; enabled by default, including with `--no-cargo`).
- `--skip-tests`: skip Rust test execution.
- `--strict`: fail instead of warning if optional tools (`cargo-deny`, `cargo-machete`, `actionlint`, `shellcheck`, `ruff`, `mypy`, `typos`; `naga` is exempt to match CI) are missing.
- `--allow-network`: pass `--allow-network` to `tools/check_notices.py` so `cargo metadata` may fetch sparse-index metadata instead of running `--offline` (ignored with `--no-cargo`).
- `--fix`: auto-format code and regenerate `docs/architecture-map.md` before checks.
- `--keep-going`: run all remaining verification steps even after a failure.
- `--step-timeout <seconds>`: override the per-step timeout for verification commands (positive float).
- `--wsl-timeout <seconds>`: override the overall WSL dispatch timeout when running `--linux` from Windows (positive float).
- `--dry-run`: preview the planned steps without running them.
- `--json`: emit a machine-readable JSON summary for both `--dry-run` and real runs.
- `--root <path>`: workspace root directory to inspect (default: repository root).

If you use `just`, common task-runner shortcuts wrap these commands:

- `just verify`: run `python3 tools/verify.py` on affected crates (`just verify-all` for full workspace).
- `just verify-agent`: run `python3 tools/verify.py --changed --json --strict`.
- `just hygiene`: run non-Cargo hygiene checks and Python tool unit tests (`tools/verify.py --no-cargo`).
- `just install-hooks`: enable opt-in git hooks from `.githooks/` (runs hygiene and tool tests on push).
- `just new-sdk <slug> "<Name>"`: scaffold a new BaaS hook crate via `tools/new_sdk.py` (pass `--dry-run` to preview without writing, or `--wire` to apply deterministic workspace wiring).

If your environment has a local **CodeGraph** index (`.codegraph/` outside cloud-synced folders), use it for cross-crate symbol lookup, caller/callee tracing, and blast-radius impact checks before broad grep/read loops. To check crate-level DAG acyclicity and inspect intra-crate module import cycles, run `python3 tools/workspace_graph.py cycles`.

For faster unit tests without rebuilding embedded x64/x86 hook DLLs, run
`tests\unit.ps1` on Windows (pass `-NoNextest` to force `cargo test`) or
`tests/unit.sh` on Linux/Unix (pass `--no-nextest` to force `cargo test`), or set
`PEERPARTY_HOOKS=none` with `cargo test --workspace --locked`.
`cargo nextest` skips doctests; run `cargo test --doc --locked` (or `python3 tools/verify.py`)
to check them.
See [README.md](README.md#build-from-source) for Windows and Linux / SteamOS build
commands, and [docs/testing.md](docs/testing.md) for full test instructions.

## Pull Request Conventions

- Keep each PR focused on a single change without unrelated edits or whole-file
  reformatting.
- Match surrounding naming and style; format edited code with `cargo fmt --all`.
- Describe what you tested: automated checks run, plus the SDK version and setup
  (two PCs, two copies on one PC, or internet) for changes tests cannot cover.
- See root [AGENTS.md § Architecture & Hook Invariants](AGENTS.md#architecture--hook-invariants)
  for the canonical hook and safety invariants.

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
