"""Shared workspace dependency graph, hook cache hashing, and CI package planning.

Single source of truth for `.github/workflows/ci.yml`, `.github/workflows/nightly.yml`,
and `.github/workflows/release.yml` (mirrored by `crates/app/app/build.rs` for cargo
`rerun-if-changed` tracking).

Works on Python 3.10+ using stdlib only (`tomllib` on 3.11+, minimal fallback on 3.10).
"""

from __future__ import annotations

from .arch_map import (
    ARCHITECTURE_MAP_REL,
    TIER0_MEMBERS,
    TIER1_MEMBERS,
    TIER2B_MEMBERS,
    TIER3_MEMBERS,
    check_dev_tier_direction,
    check_tier_direction,
    detect_unsafe_policy,
    render_architecture_map,
)
from .ci_plan import (
    CROSS_CRATE_WATCH_DIRS,
    FULL_TRIGGER_DIRS,
    FULL_TRIGGER_FILES,
    FULL_TRIGGER_RE,
    MIRI_ALL_SHARDS,
    MIRI_FULL_RE,
    NON_CODE_DIRS,
    NON_CODE_FILES,
    NON_CODE_RE,
    RUSTFMT_FUZZ_FILES,
    RUSTFMT_WORKSPACE_FILES,
    SANITIZER_CORE_MEMBERS,
    SANITIZER_COV_APP_PREFIXES,
    SANITIZER_FULL_RE,
    SUPPLY_CHAIN_FILES,
    TOOLS_TEST_FILES,
    TOOLS_TEST_PREFIXES,
    choose_hook_shard_count,
    compute_ci_plan,
    compute_miri_plan,
    compute_sanitizer_plan,
    normalize_path,
    sanitizer_core_pkgs,
    sanitizer_cov_app_pkgs,
    sanitizer_cov_hook_pkgs,
    shard_packages,
)
from .cli import fetch_pr_files, main, write_github_outputs
from .cycles import find_crate_cycles, find_module_cycles
from .graph import (
    APP_MEMBERS,
    DOCTEST_EXCLUDE,
    HOOK_ROOT_FILES,
    LINUX_HOOK_TEST_MEMBERS,
    LINUX_ONLY_MEMBERS,
    ROOT_DEFAULT,
    WorkspaceGraph,
    compute_hook_hash,
    filter_doctest_crates,
    hook_hash_files,
    linux_doc_crates,
    load_workspace,
    member_name,
)
from .toml_fallback import load_toml


def __getattr__(name: str) -> object:
    if name == "DOC_CRATES_LINUX":
        from . import graph as _graph

        return _graph.DOC_CRATES_LINUX
    raise AttributeError(f"module {__name__!r} has no attribute {name!r}")


__all__ = [
    "APP_MEMBERS",
    "ARCHITECTURE_MAP_REL",
    "CROSS_CRATE_WATCH_DIRS",
    "DOCTEST_EXCLUDE",
    "DOC_CRATES_LINUX",
    "FULL_TRIGGER_DIRS",
    "FULL_TRIGGER_FILES",
    "FULL_TRIGGER_RE",
    "HOOK_ROOT_FILES",
    "LINUX_HOOK_TEST_MEMBERS",
    "LINUX_ONLY_MEMBERS",
    "MIRI_ALL_SHARDS",
    "MIRI_FULL_RE",
    "NON_CODE_DIRS",
    "NON_CODE_FILES",
    "NON_CODE_RE",
    "ROOT_DEFAULT",
    "RUSTFMT_FUZZ_FILES",
    "RUSTFMT_WORKSPACE_FILES",
    "SANITIZER_CORE_MEMBERS",
    "SANITIZER_COV_APP_PREFIXES",
    "SANITIZER_FULL_RE",
    "SUPPLY_CHAIN_FILES",
    "TIER0_MEMBERS",
    "TIER1_MEMBERS",
    "TIER2B_MEMBERS",
    "TIER3_MEMBERS",
    "TOOLS_TEST_FILES",
    "TOOLS_TEST_PREFIXES",
    "WorkspaceGraph",
    "check_dev_tier_direction",
    "check_tier_direction",
    "choose_hook_shard_count",
    "compute_ci_plan",
    "compute_hook_hash",
    "compute_miri_plan",
    "compute_sanitizer_plan",
    "detect_unsafe_policy",
    "fetch_pr_files",
    "filter_doctest_crates",
    "find_crate_cycles",
    "find_module_cycles",
    "hook_hash_files",
    "linux_doc_crates",
    "load_toml",
    "load_workspace",
    "main",
    "member_name",
    "normalize_path",
    "render_architecture_map",
    "sanitizer_core_pkgs",
    "sanitizer_cov_app_pkgs",
    "sanitizer_cov_hook_pkgs",
    "shard_packages",
    "write_github_outputs",
]
