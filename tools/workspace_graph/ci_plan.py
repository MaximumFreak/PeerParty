"""CI change planning and path-filter rules for PeerParty."""

from __future__ import annotations

import re

from .graph import LINUX_HOOK_TEST_MEMBERS, WorkspaceGraph, compute_hook_hash

# Static repo-relative paths watched by NON_CODE_RE, FULL_TRIGGER_RE, and cross-crate
# rules in `compute_ci_plan`. Verified on disk by `tools/test_workspace_graph.py`.
NON_CODE_FILES = (
    ".github/PULL_REQUEST_TEMPLATE.md",
    ".github/CODEOWNERS",
    ".github/dependabot.yml",
    ".github/workflows/nightly.yml",
    ".github/workflows/release.yml",
    ".github/workflows/auto-merge.yml",
    ".github/workflows/ci-image.yml",
    ".github/workflows/miri.yml",
    ".github/workflows/fuzz.yml",
    ".github/workflows/sanitizers.yml",
    ".github/workflows/bench.yml",
    ".github/workflows/mutants.yml",
    "deny.toml",
    "rustfmt.toml",
    "ruff.toml",
    "pyproject.toml",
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
    "tools/workspace_graph.py",
    "tools/workspace_graph/__init__.py",
    "tools/workspace_graph/arch_map.py",
    "tools/workspace_graph/ci_plan.py",
    "tools/workspace_graph/cli.py",
    "tools/workspace_graph/cycles.py",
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
TOOLS_TEST_PREFIXES = ("tools/", ".github/", "docs/", "crates/core/protocol/src/ipc/")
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
        "fuzz/deny.toml",
        "THIRD-PARTY-NOTICES.md",
        "tools/check_notices.py",
        "rust-toolchain.toml",
    }
)
RUSTFMT_WORKSPACE_FILES = frozenset({"rustfmt.toml", "rust-toolchain.toml", "Cargo.toml"})
RUFF_FILES = frozenset({".github/workflows/ci.yml", "ruff.toml", "pyproject.toml"})


def is_ruff_path(path: str) -> bool:
    """Return True if a normalized POSIX path can affect `ruff` or `mypy tools`."""
    return path.endswith(".py") or path.startswith(("tools/", "tests/")) or path in RUFF_FILES


def is_tools_test_path(path: str) -> bool:
    """Return True if a normalized POSIX path can affect `tools/` unit tests."""
    return path.startswith(TOOLS_TEST_PREFIXES) or path in TOOLS_TEST_FILES


def is_rustfmt_fuzz_path(path: str) -> bool:
    """Return True if a normalized POSIX path can affect `fuzz/` formatting."""
    return path.startswith("fuzz/") or path in RUSTFMT_FUZZ_FILES


def is_supply_chain_path(path: str) -> bool:
    """Return True if a normalized POSIX path can affect `cargo-deny` or `cargo-machete`."""
    return path.endswith(("/Cargo.toml", "/Cargo.lock")) or path in SUPPLY_CHAIN_FILES


def is_rustfmt_workspace_path(path: str) -> bool:
    """Return True if a normalized POSIX path can affect workspace `cargo fmt --check`."""
    return path.endswith(".rs") or path in RUSTFMT_WORKSPACE_FILES


def normalize_path(path: str) -> str:
    """Normalize a repository-relative path to POSIX form without leading `./`."""
    norm = path.replace("\\", "/")
    while norm.startswith("./"):
        norm = norm[2:]
    return norm


# PR path filters matching `.github/workflows/ci.yml` behavior.
NON_CODE_RE = re.compile(
    r"^(docs/|fuzz/|\.githooks/|\.github/(ISSUE_TEMPLATE/|PULL_REQUEST_TEMPLATE\.md$|CODEOWNERS$|dependabot\.yml$|ci/|"
    r"workflows/(nightly|release|auto-merge|ci-image|miri|fuzz|sanitizers|bench|mutants)\.yml$)|"
    r"(?:deny|rustfmt|ruff|pyproject)\.toml$|"
    r"[^/]+\.md$|(?:crates/[^/]+/)?[^/]+/AGENTS\.md$|LICENSE$|\.gitignore$|\.git-blame-ignore-revs$|"
    r"\.editorconfig$|\.gitattributes$|\.typos\.toml$|justfile$)"
)
FULL_TRIGGER_RE = re.compile(
    r"^(Cargo\.toml$|Cargo\.lock$|rust-toolchain\.toml$|clippy\.toml$|\.config/nextest\.toml$|\.cargo/|"
    r"crates/(?:app/app|hooks/hook)/build\.rs$|crates/app/app/build_support/|"
    r"\.github/(actions/|workflows/ci\.yml$)|"
    r"tools/workspace_graph(?:\.py$|/(?:__init__|arch_map|ci_plan|cli|cycles|graph|toml_fallback)\.py$)|vendor/)"
)
# High-risk runtime paths that trigger full builds and headless runtime probes on PRs
# without forcing `run_all` across unrelated workspace crates.
WIN_FULL_BUILD_RE = re.compile(
    r"^(?:crates/hooks/hook_(?:video|window|saves)/|"
    r"crates/app/app/src/backend/(?:windows/|mod\.rs$))"
)
LINUX_FULL_BUILD_RE = re.compile(
    r"^(?:crates/app/app/src/backend/(?:linux/|mod\.rs$)|"
    r"crates/core/vk_layer/)"
)


def choose_hook_shard_count(pkg_count: int) -> int:
    """Choose 0, 1, 2, or 3 Windows hook test shards based on affected crate count.

    Small PRs (<=8 crates) stay on a single runner to avoid runner allocation overhead,
    while large or full runs fan out across up to 3 balanced parallel shards.
    """
    if pkg_count <= 0:
        return 0
    if pkg_count <= 8:
        return 1
    if pkg_count <= 18:
        return 2
    return 3


def _crate_weight(graph: WorkspaceGraph, pkg: str) -> int:
    """Estimate compile+test weight for a workspace package from its Rust source bytes."""
    rev = {name: member for member, name in graph.pkg_name.items()}
    member = rev.get(pkg)
    total = 0
    if member is not None:
        src_dir = graph.root / member / "src"
        if src_dir.is_dir():
            for p in src_dir.rglob("*.rs"):
                try:
                    total += p.stat().st_size
                except OSError:
                    continue
    weight = max(total, 1)
    # `peerparty_hook` transitively compiles all 33 hook library crates before linking
    # its own test binary, so weight it heavier so LPT isolates it from other big crates.
    if pkg == "peerparty_hook":
        weight = int(weight * 4.5)
    elif pkg == "peerparty_core":
        weight = int(weight * 1.5)
    return weight


def shard_packages(graph: WorkspaceGraph, pkgs: list[str], total_shards: int) -> list[list[str]]:
    """Partition `pkgs` into `total_shards` weight-balanced, deterministic shards (LPT)."""
    if total_shards <= 0:
        raise ValueError(f"total_shards must be >= 1, got {total_shards}")
    unique = sorted(dict.fromkeys(pkgs))
    if not unique:
        return [[] for _ in range(total_shards)]
    if total_shards == 1:
        return [unique]

    weighted = sorted(
        ((_crate_weight(graph, pkg), pkg) for pkg in unique),
        key=lambda item: (-item[0], item[1]),
    )
    bins: list[list[str]] = [[] for _ in range(total_shards)]
    loads = [0] * total_shards
    for weight, pkg in weighted:
        idx = min(range(total_shards), key=lambda i: (loads[i], len(bins[i]), i))
        bins[idx].append(pkg)
        loads[idx] += weight
    return [sorted(b) for b in bins]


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

    run_all = event_name not in ("pull_request", "push") or changed_files is None
    files = changed_files or []
    norm_files = [normalize_path(f) for f in files]
    changed_members: set[str] = set()
    core_tests_only = False
    win_dll_check = False
    win_probe_tests = False
    linux_probe_tests = False

    if not run_all:
        for f in norm_files:
            if FULL_TRIGGER_RE.match(f):
                run_all = True
                break
            elif f == "tools/dll-search-check.ps1":
                win_dll_check = True
                continue
            elif f == "tests/run_all.ps1" or f.startswith("tests/sdk/"):
                # Windows headless runtime probes execute in `win-build` only.
                win_probe_tests = True
                continue
            elif f == "tests/linux_runtime_probe.py":
                # Linux runtime probe executes in `linux-app` (vk_layer) and `linux-build`.
                linux_probe_tests = True
                continue
            elif f.startswith("crates/core/core/tests/"):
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
            elif NON_CODE_RE.match(f) or f.startswith(("tools/", "tests/")):
                # Standalone tools/ and other tests/ scripts are gated via lint/tools tests.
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
        run_ruff = True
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
        linux_app_members_sel = app_members_sel + [
            m for m in graph.linux_only_members if m in affected
        ]
        linux_hook_members_sel = [m for m in graph.linux_hook_test_members if m in affected]
        linux_other_members_sel = linux_app_members_sel + linux_hook_members_sel
        if event_name == "push":
            # On pushes to main, still build both shippable binaries whenever any
            # workspace crate changed so publish-nightly stays up to date, while
            # skipping full builds and nightly publishes for docs/tools-only merges.
            has_shippable = bool(affected) or win_dll_check
            win_full_build = has_shippable
            linux_full_build = bool(affected)
        else:
            win_full_build = (
                ("build-exe" in pr_labels)
                or win_dll_check
                or win_probe_tests
                or any(WIN_FULL_BUILD_RE.match(f) for f in norm_files)
            )
            linux_full_build = (
                ("build-exe" in pr_labels)
                or linux_probe_tests
                or any(LINUX_FULL_BUILD_RE.match(f) for f in norm_files)
            )

        has_rs = any(p.endswith(".rs") for p in norm_files)
        run_fmt = any(is_rustfmt_workspace_path(p) for p in norm_files)
        run_fmt_fuzz = any(is_rustfmt_fuzz_path(p) for p in norm_files)
        run_deny = any(is_supply_chain_path(p) for p in norm_files)
        run_machete = run_deny or has_rs
        run_tools_tests = any(is_tools_test_path(p) for p in norm_files)
        run_ruff = any(is_ruff_path(p) for p in norm_files)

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
    linux_ci = bool(core_pkgs or linux_pkgs or linux_full_build)
    hook_x64_shards = list(range(choose_hook_shard_count(len(hook_pkgs))))
    hook_x86_shards = list(range(choose_hook_shard_count(len(hook_x86_pkgs))))

    return {
        "run_all": run_all,
        "changed_members": sorted(changed_members),
        "hook_hash": hook_hash,
        "hook_file_count": len(hook_files),
        "core_pkgs": core_pkgs,
        "hook_pkgs": hook_pkgs,
        "hook_x86_pkgs": hook_x86_pkgs,
        "hook_x64_shards": hook_x64_shards,
        "hook_x86_shards": hook_x86_shards,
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
        "run_ruff": run_ruff,
    }


SANITIZER_CORE_MEMBERS = (
    "crates/core/base",
    "crates/core/protocol",
    "crates/core/vk_proto",
    "crates/core/core",
)
SANITIZER_FULL_RE = re.compile(
    r"^(?:vendor/|tools/workspace_graph(?:\.py|/)|\.cargo/|\.github/actions/install-rustup-nightly/|"
    r"(?:Cargo\.(?:toml|lock)|rust-toolchain\.toml|\.github/workflows/sanitizers\.yml)$)"
)
SANITIZER_COV_APP_PREFIXES = (
    "crates/app/companion/",
    "crates/app/display/",
    "crates/app/gfx/",
    "crates/app/input/",
    "crates/app/layout/",
    "crates/app/overlay/",
    "crates/app/perf/",
    "crates/app/rt/",
    "crates/app/scan/",
    "crates/app/shell_ui/",
    "crates/app/steamos/",
    "crates/app/sys/",
    "crates/app/ui_kit/",
)
MIRI_ALL_SHARDS = (
    "base",
    "protocol",
    "vk_proto",
    "hook_rt",
    "core-wire",
    "core-crypto",
    "core-mesh",
    "core-inbox",
    "core-lobby",
)
MIRI_FULL_RE = re.compile(
    r"^(?:vendor/|tools/workspace_graph(?:\.py|/)|\.cargo/|\.github/actions/install-rustup-nightly/|"
    r"(?:Cargo\.(?:toml|lock)|rust-toolchain\.toml|"
    r"\.github/workflows/miri\.yml)$)"
)


def sanitizer_core_pkgs(graph: WorkspaceGraph) -> list[str]:
    """Return canonical Cargo package names for Tier 0/1 core crates in `SANITIZER_CORE_MEMBERS`."""
    missing = [m for m in SANITIZER_CORE_MEMBERS if m not in graph.pkg_name]
    if missing:
        raise ValueError(
            f"SANITIZER_CORE_MEMBERS contains unknown workspace member(s): {', '.join(missing)}"
        )
    return [graph.pkg_name[m] for m in SANITIZER_CORE_MEMBERS]


def sanitizer_cov_app_pkgs(graph: WorkspaceGraph) -> list[str]:
    """Return sorted Cargo package names covered by Tier 1/2a app coverage in `sanitizers.yml`."""
    missing = [
        p.rstrip("/") for p in SANITIZER_COV_APP_PREFIXES if p.rstrip("/") not in graph.pkg_name
    ]
    if missing:
        raise ValueError(
            f"SANITIZER_COV_APP_PREFIXES contains unknown workspace member(s): {', '.join(missing)}"
        )
    return sorted(graph.pkg_name[p.rstrip("/")] for p in SANITIZER_COV_APP_PREFIXES)


def sanitizer_cov_hook_pkgs(graph: WorkspaceGraph) -> list[str]:
    """Return sorted Cargo package names for Linux-tested hook crates excluding `hook_rt`."""
    pkgs: list[str] = []
    missing: list[str] = []
    for name in sorted(LINUX_HOOK_TEST_MEMBERS):
        if name == "hook_rt":
            continue
        member = graph.find_member(name)
        if member is None or member not in graph.pkg_name:
            missing.append(name)
            continue
        pkgs.append(graph.pkg_name[member])
    if missing:
        raise ValueError(
            f"LINUX_HOOK_TEST_MEMBERS contains unknown workspace member(s): {', '.join(missing)}"
        )
    return sorted(pkgs)


def _is_coverage_relevant_file(graph: WorkspaceGraph, path: str) -> bool:
    """Return True if `path` can affect the Linux coverage suite in `sanitizers.yml`."""
    if SANITIZER_FULL_RE.match(path):
        return True
    if path.startswith(SANITIZER_COV_APP_PREFIXES):
        return True
    if any(path.startswith(m + "/") for m in SANITIZER_CORE_MEMBERS):
        return True
    return any(path.startswith(m + "/") for m in graph.linux_hook_test_members)


def compute_sanitizer_plan(
    graph: WorkspaceGraph,
    *,
    event_name: str,
    changed_files: list[str] | None,
    pr_labels: set[str] | None = None,
) -> dict[str, object]:
    """Compute affected ASan/TSan/coverage targets for `.github/workflows/sanitizers.yml`."""
    all_core = sanitizer_core_pkgs(graph)
    labels = pr_labels or set()
    if event_name != "pull_request":
        if changed_files is None:
            return {
                "sanitizers": True,
                "sanitizer_core_pkgs": all_core,
                "sanitizer_hook_rt": True,
                "coverage": True,
            }
        norm_files = [normalize_path(f) for f in changed_files if f.strip()]
        coverage = any(_is_coverage_relevant_file(graph, f) for f in norm_files)
        full = any(SANITIZER_FULL_RE.match(f) for f in norm_files)
    elif changed_files is None:
        return {
            "sanitizers": True,
            "sanitizer_core_pkgs": all_core,
            "sanitizer_hook_rt": True,
            "coverage": "coverage" in labels,
        }
    else:
        norm_files = [normalize_path(f) for f in changed_files if f.strip()]
        # Auto-enable coverage on PRs touching `crates/core/*` or `crates/hooks/hook_rt/`
        # while keeping the `coverage` label opt-in for other PRs so unrelated PRs don't
        # saturate runners.
        coverage = ("coverage" in labels) or any(
            f.startswith(("crates/core/", "crates/hooks/hook_rt/")) for f in norm_files
        )
        full = any(SANITIZER_FULL_RE.match(f) for f in norm_files)

    changed_members: set[str] = set()
    if not full:
        members_by_len = sorted(graph.members, key=len, reverse=True)
        for f in norm_files:
            if NON_CODE_RE.match(f) or f.startswith(("tools/", "tests/")):
                continue
            owner = next((m for m in members_by_len if f == m or f.startswith(m + "/")), None)
            if owner is not None:
                changed_members.add(owner)
            else:
                # Fail open on unrecognized paths outside NON_CODE_RE and workspace members.
                full = True
                break
    if full:
        core_pkgs = list(all_core)
        hook_rt = True
        if event_name != "pull_request":
            coverage = True
    else:
        affected = graph.affected_members(changed_members)
        core_pkgs = [graph.pkg_name[m] for m in SANITIZER_CORE_MEMBERS if m in affected]
        hook_rt = "crates/hooks/hook_rt" in affected

    return {
        "sanitizers": bool(core_pkgs or hook_rt),
        "sanitizer_core_pkgs": core_pkgs,
        "sanitizer_hook_rt": hook_rt,
        "coverage": coverage,
    }


def compute_miri_plan(
    graph: WorkspaceGraph,
    *,
    event_name: str,
    changed_files: list[str] | None,
) -> dict[str, object]:
    """Compute affected Miri matrix shards for `.github/workflows/miri.yml`."""
    run_all = event_name not in ("pull_request", "push") or changed_files is None
    if not run_all and changed_files is not None:
        norm_files = [normalize_path(f) for f in changed_files if f.strip()]
        members_by_len = sorted(graph.members, key=len, reverse=True)
        changed_members: set[str] = set()
        for f in norm_files:
            if MIRI_FULL_RE.match(f):
                run_all = True
                break
            if NON_CODE_RE.match(f) or f.startswith(("tools/", "tests/")):
                continue
            owner = next((m for m in members_by_len if f == m or f.startswith(m + "/")), None)
            if owner is not None:
                changed_members.add(owner)
            else:
                run_all = True
                break

    if run_all:
        shards = list(MIRI_ALL_SHARDS)
    else:
        affected = graph.affected_members(changed_members)
        shards = []
        if "crates/core/base" in affected:
            shards.append("base")
        if "crates/core/protocol" in affected:
            shards.append("protocol")
        if "crates/core/vk_proto" in affected:
            shards.append("vk_proto")
        if "crates/hooks/hook_rt" in affected:
            shards.append("hook_rt")
        if "crates/core/core" in affected:
            shards.extend(["core-wire", "core-crypto", "core-mesh", "core-inbox", "core-lobby"])

    return {
        "run_all": run_all,
        "run_miri": bool(shards),
        "shards": shards,
        "first_shard": shards[0] if shards else "",
    }
