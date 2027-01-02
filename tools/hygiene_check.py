#!/usr/bin/env python3
"""Repository hygiene checks for PeerParty (run in CI and locally).

Implementation is modularized under `tools/hygiene/`. This module serves as
the backwards-compatible CLI entrypoint and re-exports all check helpers and
constants for tests and tooling.
"""

from __future__ import annotations

import argparse
import json
import pathlib
import re
import subprocess
import sys

if sys.version_info < (3, 11):
    raise SystemExit(
        f"tools/hygiene_check.py requires Python 3.11+ (stdlib tomllib); "
        f"found {sys.version_info.major}.{sys.version_info.minor}.{sys.version_info.micro}. "
        f"Install Python 3.11+ or run inside the dev container."
    )

import tomllib  # noqa: E402

_TOOLS_DIR = pathlib.Path(__file__).resolve().parent
if str(_TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(_TOOLS_DIR))

import workspace_graph as _wg  # noqa: E402
from hygiene import (  # noqa: E402, F401
    ARG_RAW_ADDR_RE,
    BANNED_EXTENSIONS,
    BLOCK_KW_RE,
    BRITTLE_UNWRAP_RE,
    CFG_TEST_RE,
    CI_IMAGE_TAG_RE,
    CROSS_CRATE_REACH_RE,
    DEFAULT_MAX_FILE_LINES,
    DEFAULT_MAX_FN_LINES,
    DEFAULT_MAX_PY_FILE_LINES,
    DOC_PATH_EXT_RE,
    ENV_ALLOWLIST,
    ENV_LIT_RE,
    FFI_ALLOWLIST,
    FFI_FN_PREFIX_RE,
    FILE_SIZE_BASELINE_REL,
    FN_SIZE_BASELINE_REL,
    FN_START_RE,
    GLOB_REEXPORTS_BASELINE_REL,
    GLOB_REEXPORT_RE,
    HEADROOM_SLACK,
    INLINE_RAW_ADDR_FMT_RE,
    LOG_OR_NOTE_RE,
    MODULE_CYCLES_BASELINE_REL,
    NIGHTLY_PIN_RE,
    NIGHTLY_PIN_WORKFLOWS,
    OR_ELSE_FALLBACK_RE,
    OWN_REG_TCP_RE,
    OWN_REG_UDP_RE,
    OWN_SOCKET_ALLOWLIST,
    RAW_BIND_RE,
    RAW_COM_REFCOUNT_ALLOWLIST,
    RAW_COM_REFCOUNT_RE,
    RAW_DETOUR_RE,
    REDACT_ALLOWLIST,
    REQUIRED_FILES,
    ROOT_DEFAULT,
    ROOT_DOC_FILES,
    SENSITIVE_ADDR_VAR_NAMES,
    STALE_SCRIPT_PATH_RE,
    TEST_ENV_MUTATION_ALLOWLIST,
    TEST_ENV_MUTATION_RE,
    TEST_MOD_RE,
    TRACED_GROUP_RE,
    TRANSMUTE_BASELINE_REL,
    TRANSMUTE_RE,
    UNSAFE_BLOCK_RE,
    UNSAFE_SAFETY_BASELINE_REL,
    UNTRACED_MUTEX_RE,
    _make_violation,
    _scan_code_line,
    _scan_fn_delims,
    check_agents_guide_sync,
    check_agents_symbols,
    check_architecture_map,
    check_bare_ffi,
    check_brittle_unwraps,
    check_catalog_sync,
    check_ci_image_tags,
    check_cli_doc_parity,
    check_crate_cycles,
    check_cross_crate_reaches,
    check_doc_index_completeness,
    check_doc_links,
    check_doc_paths,
    check_empty_src_dirs,
    check_env_vars_doc,
    check_file_sizes,
    check_fn_sizes,
    check_fuzz_deny_parity,
    check_glob_reexports,
    check_hardening_rustflags_parity,
    check_indexing_slicing_policy,
    check_ip_redaction,
    check_last_error_guard,
    check_locale_sync,
    check_module_cycles,
    check_nightly_pins,
    check_own_socket_registration,
    check_py_file_sizes,
    check_raw_com_refcount,
    check_raw_detours,
    check_raw_env_literals,
    check_script_paths,
    check_stale_doc_comments,
    check_stale_doc_launcher_paths,
    check_test_env_mutations,
    check_transmutes,
    check_unsafe_policy,
    check_unsafe_safety,
    check_untraced_mutexes,
    check_workspace_lints,
    check_workspace_parity,
    count_glob_reexports,
    count_transmutes,
    count_undocumented_unsafe,
    file_cache,
    is_test_file,
    iter_prod_lines,
    read_cached_lines,
    read_cached_text,
    scan_long_fns,
    tighten_file_size_baseline,
    tighten_fn_size_baseline,
    tighten_glob_reexports_baseline,
    tighten_transmute_baseline,
    tighten_unsafe_safety_baseline,
)


def check_repo(
    root: pathlib.Path = ROOT_DEFAULT,
    *,
    check_git_tracked: bool = True,
    as_json: bool = False,
) -> list[dict[str, object]]:
    violations: list[dict[str, object]] = []
    messages: list[tuple[str, list[str]]] = []

    def record(rule: str, header: str, items: list[str], fix_cmd: str = "") -> None:
        if not items:
            return
        messages.append((header, items))
        for item in items:
            violations.append(_make_violation(rule, item, fix_cmd))

    missing = [f for f in REQUIRED_FILES if not (root / f).is_file()]
    if missing:
        record(
            "required-files",
            "Missing required files",
            missing,
            "Restore the missing required repository file(s)",
        )

    if check_git_tracked:
        try:
            tracked = subprocess.check_output(
                ["git", "-C", str(root), "ls-files"], text=True, timeout=30
            ).splitlines()
        except subprocess.TimeoutExpired:
            record(
                "banned-extensions",
                "Timed out listing tracked files with git ls-files",
                ["git ls-files timed out after 30s"],
                "Retry hygiene check or inspect git repository health",
            )
            tracked = []
        bad = [p for p in tracked if pathlib.Path(p).suffix.lower() in BANNED_EXTENSIONS]
        if bad:
            record(
                "banned-extensions",
                "Banned binary or archive files tracked in git",
                bad,
                "Remove tracked binary/archive files (git rm --cached <path>)",
            )

    cargo_toml = root / "Cargo.toml"
    members: list[str] = []
    ws: dict[str, object] = {}
    if not cargo_toml.is_file():
        record(
            "workspace-members",
            "Cargo.toml missing",
            ["Cargo.toml"],
            "Restore root Cargo.toml with [workspace].members",
        )
    else:
        ws = tomllib.loads(cargo_toml.read_text(encoding="utf-8"))
        ws_tbl = ws.get("workspace", {})
        if isinstance(ws_tbl, dict):
            raw_members = ws_tbl.get("members", [])
            if isinstance(raw_members, list):
                members = [str(m) for m in raw_members]
        if not members:
            record(
                "workspace-members",
                "Cargo.toml: empty [workspace].members",
                ["Cargo.toml: empty [workspace].members"],
                "Populate [workspace].members in Cargo.toml",
            )

    if members:
        with file_cache():
            if len(members) != len(set(members)):
                dups = sorted({m for m in members if members.count(m) > 1})
                record(
                    "workspace-members",
                    "Cargo.toml: duplicate workspace members",
                    [f"Cargo.toml: duplicate member `{m}`" for m in dups],
                    "Remove duplicate entries from Cargo.toml [workspace].members",
                )

            member_errors: list[str] = []
            for member in members:
                member_dir = root / member
                if not member_dir.is_dir():
                    member_errors.append(f"{member}: workspace member directory missing on disk")
                    continue
                manifest = member_dir / "Cargo.toml"
                if not manifest.is_file():
                    member_errors.append(f"{member}/Cargo.toml: missing manifest on disk")
                    continue
                if not (member_dir / "src").is_dir():
                    member_errors.append(f"{member}/src: missing src/ directory on disk")
                text = manifest.read_text(encoding="utf-8")
                if not re.search(r"(?m)^license(\.workspace)?\s*=", text):
                    member_errors.append(f"{member}/Cargo.toml: missing license field")
            record(
                "workspace-members",
                "Workspace member errors",
                member_errors,
                "Ensure each workspace member has Cargo.toml (with license.workspace = true) and src/",
            )

            disk_crates = sorted(
                {
                    *(p.parent.relative_to(root).as_posix() for p in root.glob("*/Cargo.toml")),
                    *(
                        p.parent.relative_to(root).as_posix()
                        for p in root.glob("crates/*/*/Cargo.toml")
                    ),
                }
            )
            ws_tbl = ws.get("workspace", {})
            excludes = set(ws_tbl.get("exclude", [])) if isinstance(ws_tbl, dict) else set()
            orphan_crates = sorted(set(disk_crates) - set(members) - excludes)
            record(
                "orphan-crates",
                "Workspace crate directories missing from Cargo.toml [workspace].members",
                orphan_crates,
                "Add crate path to Cargo.toml [workspace].members or [workspace].exclude",
            )

            def _mname(m: str) -> str:
                return m.rsplit("/", 1)[-1]

            hook_members = sorted(
                m for m in members if _mname(m) == "hook" or _mname(m).startswith("hook_")
            )
            hook_src_dirs = [f"{m}/src" for m in hook_members]
            all_src_dirs = sorted(f"{m}/src" for m in members)

            core_member = next((m for m in members if _mname(m) == "core"), "crates/core/core")
            hook_rt_src = next((f"{m}/src" for m in hook_members if _mname(m) == "hook_rt"), None)

            expected_scan_names = {"base", "core", "protocol", "vk_proto"}
            expected_scan_crates = {
                *(m for m in members if _mname(m) in expected_scan_names),
                *hook_members,
            }
            missing_unwrap_coverage = sorted(
                m for m in expected_scan_crates if f"{m}/src" not in all_src_dirs
            )
            record(
                "unwrap-coverage",
                "Workspace crates missing from brittle .unwrap() hygiene scan",
                missing_unwrap_coverage,
                "Ensure crate src/ directory is registered in Cargo.toml [workspace].members",
            )
            if hook_rt_src is None or hook_rt_src not in hook_src_dirs:
                record(
                    "unwrap-coverage",
                    "hook_rt/src missing from hook_src_dirs hygiene scan list",
                    ["hook_rt/src missing from hook_src_dirs hygiene scan list"],
                    "Ensure crates/hooks/hook_rt is in Cargo.toml [workspace].members",
                )

            stale_ffi: list[str] = []
            for rel, fn_name in sorted(FFI_ALLOWLIST):
                p = root / rel
                if not p.is_file():
                    stale_ffi.append(f"{rel}: stale ffi_allowlist path (file missing)")
                elif not re.search(
                    rf"\bfn\s+{re.escape(fn_name)}\b", p.read_text(encoding="utf-8")
                ):
                    stale_ffi.append(f"{rel}: stale ffi_allowlist symbol `{fn_name}` not found")
            record(
                "ffi-allowlist",
                "Stale FFI allowlist entries",
                stale_ffi,
                "Remove stale entry from FFI_ALLOWLIST in tools/hygiene/common.py",
            )

            record(
                "bare-ffi",
                "Bare extern FFI entry points in workspace crate src/ (wrap in ffi_fn!)",
                check_bare_ffi(root, all_src_dirs),
                "Wrap extern fn in ffi_fn! { ... } (hook_rt::sys::ffi / vk_layer::ffi)",
            )

            # Reject brittle map/option/collection `.unwrap()` calls in production code.
            record(
                "brittle-unwrap",
                "Brittle map/option .unwrap() in workspace production code",
                check_brittle_unwraps(root, all_src_dirs),
                "Replace .unwrap() on fallible lookup with if let Some(...), ?, or unwrap_or_else",
            )

            # Ban raw detour types in production hook*/src/ outside hook_rt/src/.
            record(
                "raw-detour",
                "Raw detour types outside hook_rt/src (use DetourSlot)",
                check_raw_detours(root, hook_src_dirs, hook_rt_src=hook_rt_src),
                "Use DetourSlot (hook_rt::sys::detour) instead of raw detour types",
            )

            # Ban raw std::sync::Mutex and untraced peerparty_{core,base}::sync::Mutex outside hook_rt/src/.
            record(
                "untraced-mutex",
                "Untraced Mutex in hook*/src/ outside hook_rt/src (use traced::Mutex)",
                check_untraced_mutexes(root, hook_src_dirs, hook_rt_src=hook_rt_src),
                "Use peerparty_base::sync::traced::Mutex with lock_ordered()",
            )

            # Ban manual COM .AddRef() / .Release() calls outside crates/core/base/src/com.rs.
            record(
                "raw-com-refcount",
                "Manual COM .AddRef()/.Release() outside crates/core/base/src/com.rs (use ComPtr)",
                check_raw_com_refcount(root, all_src_dirs),
                "Use ComPtr<T> / ComRef<'a, T> (peerparty_base::com) instead of manual AddRef/Release",
            )

            # Ban immediately dropped LastErrorGuard temporaries (`let _ = ...;` or bare statement).
            record(
                "last-error-guard",
                "Immediately dropped LastErrorGuard in hook*/src/ (bind to a named guard)",
                check_last_error_guard(root, hook_src_dirs),
                "Bind LastErrorGuard::new() to a named variable (e.g. `let _g = LastErrorGuard::new();`)",
            )

            # Enforce centralized PEERPARTY_* environment variable constants.
            missing_env_allowlist = [
                rel for rel in sorted(ENV_ALLOWLIST) if not (root / rel).is_file()
            ]
            record(
                "env-allowlist",
                "Stale env_allowlist paths (missing on disk)",
                missing_env_allowlist,
                "Remove stale path from ENV_ALLOWLIST in tools/hygiene/common.py",
            )
            record(
                "raw-env-literal",
                "Raw PEERPARTY_* string literals outside protocol/src/env.rs (use peerparty_protocol::env::*)",
                check_raw_env_literals(root, members),
                'Use peerparty_protocol::env::* constant instead of raw "PEERPARTY_*" literal',
            )
            record(
                "test-env-mutation",
                "std::env::set_var/remove_var in unit tests (avoid process-global mutation)",
                check_test_env_mutations(root, members),
                "Avoid std::env::set_var/remove_var in unit tests (pass config/env values explicitly)",
            )
            record(
                "workspace-lints",
                "Workspace members missing [lints] workspace = true",
                check_workspace_lints(root, members),
                "Add `[lints]\nworkspace = true` to the member Cargo.toml",
            )

            record(
                "ci-image-tag",
                "CI Linux image tag drift",
                check_ci_image_tags(root),
                "Update peerparty-ci-linux:<tag> in .github/workflows/*.yml to match rust-toolchain.toml",
            )
            record(
                "fuzz-deny-parity",
                "fuzz/deny.toml policy drift relative to root deny.toml",
                check_fuzz_deny_parity(root),
                "Keep fuzz/deny.toml aligned with deny.toml (only NCSA allowed as extra license)",
            )
            record(
                "hardening-rustflags-parity",
                "Build action hardening RUSTFLAGS drift relative to .cargo/config.toml",
                check_hardening_rustflags_parity(root),
                "Keep build-win-app and build-linux-app RUSTFLAGS in sync with .cargo/config.toml",
            )
            record(
                "nightly-pins",
                "Pinned nightly toolchain drift across fuzz/miri/sanitizers workflows",
                check_nightly_pins(root),
                "Keep nightly-YYYY-MM-DD identical across .github/workflows/{fuzz,miri,sanitizers}.yml",
            )
            record(
                "doc-paths",
                "Broken file paths in Markdown docs",
                check_doc_paths(root, members),
                "Fix or remove broken path reference in Markdown documentation",
            )
            record(
                "doc-links",
                "Broken relative links or heading anchors in Markdown docs",
                check_doc_links(root, members),
                "Fix or remove broken relative link or #heading anchor in Markdown documentation",
            )
            record(
                "doc-index",
                "Unindexed schemas or ADRs in docs/README.md / docs/adr/README.md",
                check_doc_index_completeness(root),
                "Link every docs/schemas/*.json in docs/README.md and every docs/adr/*.md in docs/adr/README.md",
            )
            record(
                "env-vars-doc",
                "Missing or stale PEERPARTY_* constants in docs/env-vars.md",
                check_env_vars_doc(root),
                "Sync docs/env-vars.md with crates/core/protocol/src/env.rs",
            )
            record(
                "cli-doc-parity",
                "CLI documentation drift in docs/usage/cli.md",
                check_cli_doc_parity(root),
                "Sync docs/usage/cli.md with env.rs PEERPARTY_MODE_*, catalog.rs::LAYERS, and cli.rs::KNOWN_FLAGS",
            )
            record(
                "script-paths",
                "Stale retired launcher path references in tools scripts",
                check_script_paths(root),
                "Update stale launcher/ path reference to crates/app/app/",
            )
            record(
                "py-file-size",
                f"Python tool files exceeding {DEFAULT_MAX_PY_FILE_LINES} lines",
                check_py_file_sizes(root),
                "Split oversized Python module under tools/ into smaller submodules",
            )
            record(
                "stale-doc-comments",
                "Stale retired launcher path references in //! doc comments under crates/",
                check_stale_doc_comments(root),
                "Update stale launcher/ path reference in //! doc comment to its crates/ path",
            )
            record(
                "locale-sync",
                "Locale key drift across crates/app/rt/locales/*.txt",
                check_locale_sync(root),
                "Sync missing/extra/duplicate keys in crates/app/rt/locales/*.txt against en.txt",
            )
            record(
                "empty-src-dirs",
                "Empty directories under workspace src/ trees",
                check_empty_src_dirs(root, members),
                "Remove empty directory under src/",
            )
            record(
                "cross-crate-reach",
                "Cross-crate filesystem reaches detected",
                check_cross_crate_reaches(root, members),
                "Depend on the owning crate instead of using ../ in #[path]/include_str!/include_bytes!",
            )
            record(
                "file-size",
                "File size ratchet violations",
                check_file_sizes(root, members, require_empty_baseline=True),
                "python3 tools/hygiene_check.py --tighten-baseline",
            )
            record(
                "unsafe-safety",
                "Undocumented unsafe block ratchet violations",
                check_unsafe_safety(root, members, require_empty_baseline=True),
                "python3 tools/hygiene_check.py --tighten-baseline",
            )
            record(
                "glob-reexports",
                "Wildcard glob re-export ratchet violations",
                check_glob_reexports(root, members),
                "python3 tools/hygiene_check.py --tighten-baseline",
            )
            record(
                "transmute",
                "Raw mem::transmute ratchet violations",
                check_transmutes(root, members),
                "python3 tools/hygiene_check.py --tighten-baseline",
            )
            record(
                "unsafe-policy",
                "Unsafe-code policy violations",
                check_unsafe_policy(root, members),
                "Add crate-root #![forbid(unsafe_code)], #![deny(unsafe_code)], or #![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]",
            )
            record(
                "indexing-slicing-policy",
                "Workspace crate roots missing #![cfg_attr(not(test), deny(clippy::indexing_slicing))]",
                check_indexing_slicing_policy(root, members),
                "Add `#![cfg_attr(not(test), deny(clippy::indexing_slicing))]` to crate root src/{lib,main}.rs",
            )
            record(
                "fn-size",
                "Function size ratchet violations",
                check_fn_sizes(root, members, require_empty_baseline=True),
                "python3 tools/hygiene_check.py --tighten-baseline",
            )
            record(
                "own-socket",
                "Unregistered sockets in hook*/src/ or core/src/ (register with own::tcp/udp)",
                check_own_socket_registration(root, [*hook_src_dirs, f"{core_member}/src"]),
                "Register socket with peerparty_base::own::tcp() / own::udp() and hold guard for its lifetime",
            )
            app_src_dirs = sorted(f"{m}/src" for m in members if m.startswith("crates/app/"))
            core_extra_src_dirs = [
                f"{m}/src"
                for m in (
                    "crates/core/base",
                    "crates/core/protocol",
                    "crates/core/vk_proto",
                )
            ]
            record(
                "ip-redaction",
                "Unredacted peer address/IP in log!/note()/eprintln!/tracing::* (use redact::*)",
                check_ip_redaction(
                    root,
                    [f"{core_member}/src", *core_extra_src_dirs, *hook_src_dirs, *app_src_dirs],
                ),
                "Redact peer address/IP with peerparty_base::redact::* before logging",
            )
            record(
                "catalog-sync",
                "Catalog sync violations",
                check_catalog_sync(root),
                "Keep protocol/src/{catalog,detect}.rs, hook/src/{hub/mod,watch/sdk}.rs, and docs/design/front-ends/*.md in sync",
            )
            record(
                "workspace-parity",
                "Workspace membership / watch-list parity violations",
                check_workspace_parity(root, members),
                "Sync tools/workspace_graph.py and crates/app/app/build_support/workspace.rs with Cargo.toml",
            )
            record(
                "agents-sync",
                "Scoped AGENTS.md guide / docs/architecture-map.md drift",
                check_agents_guide_sync(root),
                "Add missing crates/*/*/AGENTS.md files and regenerate docs/architecture-map.md (`python3 tools/workspace_graph.py map --write`)",
            )
            record(
                "agents-symbols",
                "Stale or unknown Rust symbol paths in AGENTS.md files",
                check_agents_symbols(root, members),
                "Update or remove renamed/deleted Rust symbol path in AGENTS.md",
            )
            record(
                "stale-doc-launcher-paths",
                "Stale retired launcher/ path references in live Markdown docs",
                check_stale_doc_launcher_paths(root, members),
                "Update stale launcher/ path reference in Markdown docs to its crates/ path",
            )
            try:
                _graph = _wg.load_workspace(root)
                _tier_errors = _wg.check_tier_direction(_graph) + _wg.check_dev_tier_direction(
                    _graph
                )
                _crate_cycle_errors = check_crate_cycles(root, graph=_graph)
            except (AssertionError, FileNotFoundError, KeyError, ValueError) as exc:
                _tier_errors = [
                    f"workspace_graph tier-direction check failed: {type(exc).__name__}: {exc}"
                ]
                _crate_cycle_errors = []
            record(
                "tier-direction",
                "Workspace architecture tier-direction violations",
                _tier_errors,
                "Move shared dependency to a lower tier or invert dependency (0 -> 1 -> 2a/2b -> 2c -> 3)",
            )
            record(
                "crate-cycles",
                "Workspace crate dependency cycles",
                _crate_cycle_errors,
                "Break the crate dependency cycle (run `python3 tools/workspace_graph.py cycles`)",
            )
            record(
                "module-cycles",
                "Intra-crate module import cycle ratchet violations",
                check_module_cycles(root, members, require_empty_baseline=True),
                f"Break the new module cycle or update {MODULE_CYCLES_BASELINE_REL} when removing a cycle",
            )
            record(
                "architecture-map",
                "Architecture map drift",
                check_architecture_map(root),
                "python3 tools/workspace_graph.py map --write",
            )

    if as_json:
        print(
            json.dumps(
                {
                    "ok": not violations,
                    "violations": violations,
                },
                indent=2,
            )
        )
        return violations

    if violations:
        for header, items in messages:
            print(f"{header}:\n" + "\n".join(items), file=sys.stderr)
        return violations

    print("Hygiene checks passed.")
    return []


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Repository hygiene checks for PeerParty")
    parser.add_argument("root", nargs="?", type=pathlib.Path, default=ROOT_DEFAULT)
    parser.add_argument(
        "--json",
        action="store_true",
        dest="as_json",
        help="Emit structured JSON {ok, violations} and collect all violations",
    )
    parser.add_argument(
        "--tighten-baseline",
        action="store_true",
        help=(
            "Rewrite tools/file_size_baseline.json, tools/fn_size_baseline.json, "
            "tools/unsafe_safety_baseline.json, tools/glob_reexports_baseline.json, "
            "and tools/transmute_baseline.json to exact current counts"
        ),
    )
    args = parser.parse_args(argv)
    root = args.root.resolve()
    if args.tighten_baseline:
        ws = _wg.load_toml(root / "Cargo.toml")
        ws_tbl = ws.get("workspace", {})
        members = ws_tbl.get("members", []) if isinstance(ws_tbl, dict) else []
        if not members:
            raise SystemExit("Cargo.toml: empty [workspace].members")
        size_count = tighten_file_size_baseline(root, members)
        safety_count = tighten_unsafe_safety_baseline(root, members)
        fn_count = tighten_fn_size_baseline(root, members)
        glob_count = tighten_glob_reexports_baseline(root, members)
        transmute_count = tighten_transmute_baseline(root, members)
        print(f"Tightened {FILE_SIZE_BASELINE_REL} ({size_count} entries).")
        print(f"Tightened {UNSAFE_SAFETY_BASELINE_REL} ({safety_count} entries).")
        print(f"Tightened {FN_SIZE_BASELINE_REL} ({fn_count} entries).")
        print(f"Tightened {GLOB_REEXPORTS_BASELINE_REL} ({glob_count} entries).")
        print(f"Tightened {TRANSMUTE_BASELINE_REL} ({transmute_count} entries).")
        return 0
    violations = check_repo(root, as_json=args.as_json)
    return 1 if violations else 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
