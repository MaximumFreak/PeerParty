# PeerParty task runner (wraps tools/verify.py and codegen helpers)

# Default: CI-parity check on affected crates only
verify:
    python tools/verify.py

# Full workspace CI-parity check
verify-all:
    python tools/verify.py --all

# Format, regenerate docs/architecture-map.md, tighten baselines, then verify
fix:
    python tools/verify.py --fix

# Run Linux CI-parity plan (dispatches via WSL on Windows)
verify-linux:
    python tools/verify.py --linux

# Emit structured JSON step results
verify-json:
    python tools/verify.py --json

# Scaffold a new BaaS hook crate (usage: just new-sdk my_sdk "My SDK")
new-sdk name display:
    python tools/new_sdk.py --name {{name}} --display "{{display}}"

# Recompile Vulkan GLSL shaders to SPIR-V Rust modules
shaders:
    python tools/vk_shaders.py
