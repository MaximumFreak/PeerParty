# PeerParty task runner (wraps tools/verify.py and codegen helpers)

python := if os_family() == "windows" { "python" } else { "python3" }

# Default: CI-parity check on affected crates only
verify:
    {{python}} tools/verify.py

# Full workspace CI-parity check
verify-all:
    {{python}} tools/verify.py --all

# Agent-oriented check on changed crates with strict optional tools and JSON output
verify-agent:
    {{python}} tools/verify.py --changed --json --strict

# Format, regenerate docs/architecture-map.md, then verify
fix:
    {{python}} tools/verify.py --fix

# Run Linux CI-parity plan (dispatches via WSL on Windows)
verify-linux:
    {{python}} tools/verify.py --linux

# Emit structured JSON step results
verify-json *args:
    {{python}} tools/verify.py --json {{args}}

# Scaffold a new BaaS hook crate (usage: just new-sdk my_sdk "My SDK" --wire; supports --dry-run)
new-sdk name display *args:
    {{python}} tools/new_sdk.py --name {{name}} --display "{{display}}" {{args}}

# Recompile Vulkan GLSL shaders to SPIR-V Rust modules
shaders:
    {{python}} tools/vk_shaders.py

# Verify checked-in Vulkan SPIR-V shader words match GLSL sources
shaders-check:
    {{python}} tools/vk_shaders.py --check

# Run non-Cargo hygiene and Python unit tests (fast pre-push check)
hygiene:
    {{python}} tools/verify.py --no-cargo

# Regenerate docs/architecture-map.md from workspace dependency graph
map:
    {{python}} tools/workspace_graph.py map --write

# Check workspace crate DAG and intra-crate module import cycles
check-cycles:
    {{python}} tools/workspace_graph.py cycles

# Install opt-in git hooks from .githooks/ (runs hygiene + tools tests on push)
install-hooks:
    git config core.hooksPath .githooks

# Fast workspace unit and loopback tests without building/embedding hook DLLs
[unix]
unit *args:
    PEERPARTY_HOOKS=none PEERPARTY_LOOPBACK=1 PEERPARTY_TEST_TURNS=10 sh -c 'set -eu; pkgs=$(python3 tools/workspace_graph.py linux-test-pkgs --cargo-args); if command -v cargo-nextest >/dev/null 2>&1; then has_core=0; other=""; prev=""; for tok in $pkgs; do if [ "$prev" = "-p" ]; then if [ "$tok" = "peerparty_core" ]; then has_core=1; else other="$other -p $tok"; fi; prev=""; elif [ "$tok" = "-p" ]; then prev="-p"; else other="$other $tok"; fi; done; if [ "$has_core" = "1" ] && [ -n "$other" ]; then set +e; cargo nextest run --profile ci --test-threads 6 --locked -p peerparty_core "$@"; rc_core=$?; set -e; if [ "$rc_core" -ne 0 ] && [ "$rc_core" -ne 4 ]; then exit "$rc_core"; fi; set +e; cargo nextest run --profile ci --locked $other "$@"; rc_other=$?; set -e; if [ "$rc_other" -ne 0 ] && [ "$rc_other" -ne 4 ]; then exit "$rc_other"; fi; if [ "$rc_core" -eq 4 ] && [ "$rc_other" -eq 4 ]; then exit 4; fi; elif [ "$has_core" = "1" ]; then exec cargo nextest run --profile ci --test-threads 6 --locked -p peerparty_core "$@"; else exec cargo nextest run --profile ci --locked $pkgs "$@"; fi; else exec cargo test --locked $pkgs "$@"; fi' -- {{args}}

[windows]
unit *args:
    @if command -v pwsh >/dev/null 2>&1; then ps=pwsh; else ps=powershell.exe; fi; exec "$ps" -NoProfile -ExecutionPolicy Bypass -File tests/unit.ps1 {{args}}
