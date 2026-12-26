"""CI change planning and path-filter rules for PeerParty."""

from __future__ import annotations

import re

from .graph import WorkspaceGraph, compute_hook_hash

# Static repo-relative paths watched by NON_CODE_RE, FULL_TRIGGER_RE, and cross-crate
# rules in `compute_ci_plan`. Verified on disk by `tools/test_workspace_graph.py`.
NON_CODE_FILES = (
    ".github/PULL_REQUEST_TEMPLATE.md",
    ".github/workflows/nightly.yml",
    ".github/workflows/release.yml",
    ".github/workflows/auto-merge.yml",
    ".github/workflows/ci-image.yml",
    ".github/workflows/miri.yml",
    ".github/workflows/fuzz.yml",
    ".github/workflows/sanitizers.yml",
    ".github/workflows/bench.yml",
    "deny.toml",
    "rustfmt.toml",
    "LICENSE",
    ".gitignore",
    ".git-blame-ignore-revs",
    ".editorconfig",
    ".gitattributes",
    ".typos.toml",
    "justfile",
)
NON_CODE_DIRS = (
    "docs",
    ".github/ISSUE_TEMPLATE",
    ".github/ci",
    ".githooks",
    "fuzz",
)
FULL_TRIGGER_FILES = (
    "Cargo.toml",
    "Cargo.lock",
    "rust-toolchain.toml",
    "clippy.toml",
    ".config/nextest.toml",
    "crates/app/app/build.rs",
    "crates/hooks/hook/build.rs",
    ".github/workflows/ci.yml",
    "tools/workspace_graph/ci_plan.py",
    "tools/workspace_graph/graph.py",
    "tools/workspace_graph/toml_fallback.py",
)
FULL_TRIGGER_DIRS = (
    ".cargo",
    "crates/app/app/build_support",
    ".github/actions",
    "vendor",
)
CROSS_CRATE_WATCH_DIRS = (
    "crates/core/core/tests",
    "docs/examples/patterns",
    "docs/examples/rallyhere",
)

# Predicates shared with `tools/verify/plan.py` via `workspace_graph`.
TOOLS_TEST_PREFIXES = ("tools/", ".github/", "docs/")
TOOLS_TEST_FILES = frozenset(
    {
        "Cargo.toml",
        "AGENTS.md",
        "rust-toolchain.toml",
        "THIRD-PARTY-NOTICES.md",
    }
)
RUSTFMT_FUZZ_FILES = frozenset({"rustfmt.toml", "rust-toolchain.toml"})
SUPPLY_CHAIN_FILES = frozenset(
    {
        "Cargo.toml",
        "Cargo.lock",
        "deny.toml",
        "THIRD-PARTY-NOTICES.md",
        "tools/check_notices.py",
        "rust-toolchain.toml",
    }
)
RUSTFMT_WORKSPACE_FILES = frozenset({"rustfmt.toml", "rust-toolchain.toml", "Cargo.toml"})


def normalize_path(path: str) -> str:
    """Normalize a repository-relative path to POSIX form without leading `./`."""
    norm = path.replace("\\", "/")
    while norm.startswith("./"):
        norm = norm[2:]
    return norm


# PR path filters matching `.github/workflows/ci.yml` behavior.
NON_CODE_RE = re.compile(
    r"^(docs/|fuzz/|\.githooks/|\.github/(ISSUE_TEMPLATE/|PULL_REQUEST_TEMPLATE\.md$|ci/|"
    r"workflows/(nightly|release|auto-merge|ci-image|miri|fuzz|sanitizers|bench)\.yml$)|"
    r"(?:deny|rustfmt)\.toml$|"
    r"[^/]+\.md$|(?:crates/[^/]+/)?[^/]+/AGENTS\.md$|LICENSE$|\.gitignore$|\.git-blame-ignore-revs$|"
    r"\.editorconfig$|\.gitattributes$|\.typos\.toml$|justfile$)"
)
FULL_TRIGGER_RE = re.compile(
    r"^(Cargo\.toml$|Cargo\.lock$|rust-toolchain\.toml$|clippy\.toml$|\.config/nextest\.toml$|\.cargo/|"
    r"crates/(?:app/app|hooks/hook)/build\.rs$|crates/app/app/build_support/|"
    r"\.github/(actions/|workflows/ci\.yml$)|"
    r"tools/workspace_graph/(?:ci_plan|graph|toml_fallback)\.py$|vendor/)"
)


def compute_ci_plan(
    graph: WorkspaceGraph,
    *,
    event_name: str,
    changed_files: list[str] | None,
    pr_labels: set[str],
) -> dict[str, object]:
    """Compute affected package lists, job flags, and hook_hash for CI."""
    hook_hash, hook_files = compute_hook_hash(graph)
    members_by_len = sorted(graph.members, key=len, reverse=True)
    hook_closure_set = set(graph.hook_closure)

    run_all = event_name != "pull_request" or changed_files is None
    files = changed_files or []
    norm_files = [normalize_path(f) for f in files]
    changed_members: set[str] = set()
    core_tests_only = False
    win_dll_check = False

    if not run_all:
        for f in norm_files:
            if FULL_TRIGGER_RE.match(f):
                run_all = True
                break
            elif f == "tools/dll-search-check.ps1":
                win_dll_check = True
                continue
            elif f.startswith("crates/core/core/tests/") or f.startswith("core/tests/"):
                core_tests_only = True
            elif f.startswith("docs/examples/patterns/"):
                # hook_rt unit tests include_str! docs/examples/patterns/*.json.
                hook_rt = graph.find_member("hook_rt")
                if hook_rt:
                    changed_members.add(hook_rt)
            elif f.startswith("docs/examples/rallyhere/"):
                # hook_rallyhere unit tests include_str! docs/examples/rallyhere/*.json.
                hook_rh = graph.find_member("hook_rallyhere")
                if hook_rh:
                    changed_members.add(hook_rh)
            elif NON_CODE_RE.match(f) or f.startswith("tools/"):
                # Standalone tools/ scripts are gated via run_tools_tests; hygiene runs unconditionally.
                continue
            else:
                owner = next((m for m in members_by_len if f == m or f.startswith(m + "/")), None)
                if owner is not None:
                    changed_members.add(owner)
                else:
                    # Conservatively run the full suite on unrecognized paths.
                    run_all = True
                    break

    if run_all:
        affected = set(graph.members)
        core_members_sel = list(graph.shared_members)
        hook_members_sel = list(graph.hook_members)
        hook_x86_members_sel = [m for m in graph.members if m in hook_closure_set]
        app_members_sel = list(graph.app_members)
        linux_app_members_sel = list(graph.app_members) + list(graph.linux_only_members)
        linux_hook_members_sel = list(graph.linux_hook_test_members)
        linux_other_members_sel = linux_app_members_sel + linux_hook_members_sel
        win_full_build = True
        linux_full_build = True
        run_fmt = True
        run_fmt_fuzz = True
        run_deny = True
        run_machete = True
        run_tools_tests = True
    else:
        affected = graph.affected_members(changed_members)
        core_member = graph.find_member("core")
        if core_tests_only and core_member:
            affected.add(core_member)

        core_members_sel = [m for m in graph.shared_members if m in affected]
        hook_members_sel = [m for m in graph.hook_members if m in affected]
        hook_x86_members_sel = [m for m in graph.members if m in affected and m in hook_closure_set]

        app_affected = {m for m in graph.app_members if m in affected}
        # rt's i18n test scans all app crate src/ dirs for t!("...") keys.
        rt_member = graph.find_member("rt")
        app_members_set = set(graph.app_members)
        app_src_changed = any(
            (owner := next((m for m in members_by_len if f == m or f.startswith(m + "/")), None))
            in app_members_set
            and owner is not None
            and f.startswith(owner + "/src/")
            for f in norm_files
        )
        if app_affected and rt_member and app_src_changed:
            app_affected.add(rt_member)
        app_members_sel = [m for m in graph.app_members if m in app_affected]
        linux_app_members_sel = app_members_sel + [m for m in graph.linux_only_members if m in affected]
        linux_hook_members_sel = [m for m in graph.linux_hook_test_members if m in affected]
        linux_other_members_sel = linux_app_members_sel + linux_hook_members_sel
        win_full_build = ("build-exe" in pr_labels) or win_dll_check
        linux_full_build = "build-exe" in pr_labels

        has_rs = any(p.endswith(".rs") for p in norm_files)
        run_fmt = has_rs or any(p in RUSTFMT_WORKSPACE_FILES for p in norm_files)
        run_fmt_fuzz = any(p.startswith("fuzz/") or p in RUSTFMT_FUZZ_FILES for p in norm_files)
        run_deny = any(
            p.endswith(("/Cargo.toml", "/Cargo.lock")) or p in SUPPLY_CHAIN_FILES
            for p in norm_files
        )
        run_machete = run_deny or has_rs
        run_tools_tests = any(
            p.startswith(TOOLS_TEST_PREFIXES) or p in TOOLS_TEST_FILES
            for p in norm_files
        )

    core_pkgs = graph.pkgs_for(core_members_sel)
    hook_pkgs = graph.pkgs_for(hook_members_sel)
    hook_x86_pkgs = graph.pkgs_for(hook_x86_members_sel)
    app_pkgs = graph.pkgs_for(app_members_sel)
    linux_app_pkgs = graph.pkgs_for(linux_app_members_sel)
    linux_hook_pkgs = graph.pkgs_for(linux_hook_members_sel)
    linux_pkgs = graph.pkgs_for(linux_other_members_sel)

    test_core = bool(core_pkgs)
    test_hook = bool(hook_pkgs)
    test_app = bool(app_pkgs)
    linux_ci = bool(core_pkgs or linux_pkgs)

    return {
        "run_all": run_all,
        "changed_members": sorted(changed_members),
        "hook_hash": hook_hash,
        "hook_file_count": len(hook_files),
        "core_pkgs": core_pkgs,
        "hook_pkgs": hook_pkgs,
        "hook_x86_pkgs": hook_x86_pkgs,
        "app_pkgs": app_pkgs,
        "linux_app_pkgs": linux_app_pkgs,
        "linux_hook_pkgs": linux_hook_pkgs,
        "linux_pkgs": linux_pkgs,
        "test_core": test_core,
        "test_hook": test_hook,
        "test_app": test_app,
        "linux_ci": linux_ci,
        "win_full_build": win_full_build,
        "linux_full_build": linux_full_build,
        "run_fmt": run_fmt,
        "run_fmt_fuzz": run_fmt_fuzz,
        "run_deny": run_deny,
        "run_machete": run_machete,
        "run_tools_tests": run_tools_tests,
    }
