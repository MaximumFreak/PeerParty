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
    {{python}} tools/new_sdk.py --name {{quote(name)}} --display {{quote(display)}} {{args}}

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
    exec bash tests/unit.sh {{args}}

[windows]
unit *args:
    {{python}} -c "import shutil, subprocess, sys; ps = shutil.which('pwsh') or 'powershell.exe'; raise SystemExit(subprocess.call([ps, '-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', 'tests/unit.ps1', *sys.argv[1:]]))" {{args}}
