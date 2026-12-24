# PeerParty

See [`AGENTS.md`](AGENTS.md) for contributor workflow, build/test commands, workspace invariants, security/privacy rules, and the quick routing table.

See [`docs/architecture-map.md`](docs/architecture-map.md) for the generated crate map (tiers `0 -> 1 -> 2a/2b -> 3`, unsafe policies, dependency edges, and scoped `AGENTS.md` guides).

## Fast Checks

- Non-Cargo hygiene & Python tool tests: `python3 tools/verify.py --no-cargo` (or `just hygiene`)
- Local CI-parity check on changed crates: `python3 tools/verify.py` (or `just verify`)
- Full workspace verification: `python3 tools/verify.py --all` (or `just verify-all`)
- Auto-format, regenerate architecture map, tighten baselines: `python3 tools/verify.py --fix` (or `just fix`)
