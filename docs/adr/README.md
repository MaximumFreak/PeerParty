# Architecture Decision Records (ADRs)

Short records of the structural decisions that shape PeerParty's workspace, safety boundaries, and release builds.

| ADR | Title | Status |
| --- | --- | --- |
| [0001](0001-four-tier-workspace.md) | Four-Tier Workspace Dependency Architecture | Accepted (amended: 5-rank DAG) |
| [0002](0002-vendored-retour.md) | Vendored `retour` with Local Safety Fixes | Accepted |
| [0003](0003-lock-ordering-and-ffi-safety.md) | Strict Lock Ordering and FFI Panic Boundaries | Accepted |
| [0004](0004-release-profile-mixed-opt.md) | Mixed Optimization Release Profile (`opt-level = "s"` + Hot `3`) | Accepted |
| [0005](0005-typed-ip-forwarder-and-own-sockets.md) | Typed-IP Forwarder (`198.18.0.0/15`) and `own` Socket Registry | Accepted |
| [0006](0006-hook-rt-host-capability-bridge.md) | `hook_rt::host` Capability Bridge and Thread-Local Test Isolation | Accepted |
| [0007](0007-linux-dmabuf-ppdb-and-vulkan-layer.md) | Linux DMA-BUF `PPDB` Protocol and Implicit Vulkan Capture Layer | Accepted |
| [0008](0008-internet-address-redaction.md) | Internet Address Redaction and Log PII Scrubbing | Accepted |
| [0009](0009-minimalist-release-assets-and-attestations.md) | Minimalist Release Assets and `release-attestations` Archive | Accepted |
