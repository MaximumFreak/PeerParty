"""Shared workspace dependency graph, hook cache hashing, and CI package planning.

Single source of truth for `.github/workflows/ci.yml`, `.github/workflows/nightly.yml`,
and `.github/workflows/release.yml` (mirrored by `crates/app/app/build.rs` for cargo
`rerun-if-changed` tracking).

Works on Python 3.10+ using stdlib only (`tomllib` on 3.11+, minimal fallback on 3.10).
"""

from __future__ import annotations

import argparse
import dataclasses
import hashlib
import json
import os
import pathlib
import re
import subprocess
import sys
from typing import Iterable

try:
    import tomllib  # type: ignore[import-not-found]
except ModuleNotFoundError:  # Python 3.10 (e.g. Ubuntu 22.04)
    tomllib = None

ROOT_DEFAULT = pathlib.Path(__file__).resolve().parent.parent

# Workspace-level files that affect the Windows hook DLL build alongside the
# transitive hook crate closure (`*/src/**`, `*/build.rs`, `*/Cargo.toml`).
HOOK_ROOT_FILES = (
    "Cargo.toml",
    "Cargo.lock",
    ".cargo/config.toml",
    "rust-toolchain.toml",
)

# App/UI/host crates (not hooks, not shared core/protocol crates, not Linux-only).
APP_MEMBERS = frozenset({
    "app",
    "rt",
    "sys",
    "input",
    "gfx",
    "display",
    "ui_kit",
    "layout",
    "scan",
    "perf",
    "overlay",
    "steamos",
    "shell_ui",
    "host",
})

# Crates that only target Linux (not Windows-only hooks, and not part of Windows
# core/hook CI jobs, though still tested in Linux CI and `cargo test --workspace`).
LINUX_ONLY_MEMBERS = frozenset({"vk_layer"})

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
    "LICENSE",
    ".gitignore",
    ".git-blame-ignore-revs",
)
NON_CODE_DIRS = (
    "docs",
    ".github/ISSUE_TEMPLATE",
    ".github/ci",
    "fuzz",
)
FULL_TRIGGER_FILES = (
    "Cargo.toml",
    "Cargo.lock",
    "rust-toolchain.toml",
    "deny.toml",
    "crates/app/app/build.rs",
    "crates/hooks/hook/build.rs",
    ".github/workflows/ci.yml",
)
FULL_TRIGGER_DIRS = (
    ".cargo",
    "crates/app/app/build_support",
    ".github/actions",
    "tools",
    "vendor",
)
CROSS_CRATE_WATCH_DIRS = (
    "crates/core/core/tests",
    "docs/examples/patterns",
    "docs/examples/rallyhere",
)

# PR path filters matching `.github/workflows/ci.yml` behavior.
NON_CODE_RE = re.compile(
    r"^(docs/|fuzz/|\.github/(ISSUE_TEMPLATE/|PULL_REQUEST_TEMPLATE\.md$|ci/|"
    r"workflows/(nightly|release|auto-merge|ci-image|miri|fuzz)\.yml$)|"
    r"[^/]+\.md$|(?:crates/[^/]+/)?[^/]+/AGENTS\.md$|LICENSE$|\.gitignore$|\.git-blame-ignore-revs$)"
)
FULL_TRIGGER_RE = re.compile(
    r"^(Cargo\.toml$|Cargo\.lock$|rust-toolchain\.toml$|deny\.toml$|\.cargo/|"
    r"crates/(?:app/app|hooks/hook)/build\.rs$|crates/app/app/build_support/|"
    r"\.github/(actions/|workflows/ci\.yml$)|tools/|vendor/)"
)


def member_name(member: str) -> str:
    """Return the crate directory leaf name (e.g. `crates/core/base` -> `base`)."""
    return member.rsplit("/", 1)[-1]


def _strip_toml_comment(line: str) -> str:
    quote: str | None = None
    escaped = False
    for idx, ch in enumerate(line):
        if quote is not None:
            if escaped:
                escaped = False
            elif quote == '"' and ch == "\\":
                escaped = True
            elif ch == quote:
                quote = None
        elif ch in ('"', "'"):
            quote = ch
        elif ch == "#":
            return line[:idx]
    return line


def _extract_quoted_strings(text: str) -> list[str]:
    out: list[str] = []
    i = 0
    n = len(text)
    while i < n:
        ch = text[i]
        if ch in ('"', "'"):
            quote = ch
            i += 1
            buf: list[str] = []
            escaped = False
            while i < n:
                c = text[i]
                i += 1
                if escaped:
                    buf.append(c)
                    escaped = False
                elif quote == '"' and c == "\\":
                    escaped = True
                elif c == quote:
                    break
                else:
                    buf.append(c)
            out.append("".join(buf))
        else:
            i += 1
    return out


def _parse_inline_dep(rhs: str) -> dict[str, object]:
    spec: dict[str, object] = {}
    m_path = re.search(r"""\bpath\s*=\s*(?:"([^"]*)"|'([^']*)')""", rhs)
    if m_path:
        spec["path"] = m_path.group(1) if m_path.group(1) is not None else m_path.group(2)
    if re.search(r"\bworkspace\s*=\s*true\b", rhs):
        spec["workspace"] = True
    return spec


def _fallback_parse_manifest(text: str) -> dict[str, object]:
    """Minimal Cargo.toml parser for Python 3.10 (extracts package.name,
    workspace.members, workspace.dependencies, and dependency path/workspace entries)."""
    result: dict[str, object] = {}
    section = ""
    collecting_members = False
    members: list[str] = []

    def ensure_dict(parent: dict[str, object], key: str) -> dict[str, object]:
        cur = parent.get(key)
        if not isinstance(cur, dict):
            cur = {}
            parent[key] = cur
        return cur

    def dep_table_for(sec: str) -> tuple[dict[str, object] | None, str | None]:
        if sec == "workspace.dependencies":
            return ensure_dict(ensure_dict(result, "workspace"), "dependencies"), None
        if sec.startswith("workspace.dependencies."):
            return (
                ensure_dict(ensure_dict(result, "workspace"), "dependencies"),
                sec[len("workspace.dependencies.") :],
            )
        if sec in ("dependencies", "dev-dependencies", "build-dependencies"):
            return ensure_dict(result, sec), None
        for prefix in ("dependencies.", "dev-dependencies.", "build-dependencies."):
            if sec.startswith(prefix):
                tbl = ensure_dict(result, prefix[:-1])
                return tbl, sec[len(prefix) :]
        m = re.match(
            r"""^target\.(?:'([^']+)'|"((?:\\.|[^"\\])+)"|([^.]+))\.(dependencies|dev-dependencies|build-dependencies)(?:\.(.+))?$""",
            sec,
        )
        if m:
            tgt_key = m.group(1) or m.group(2) or m.group(3)
            kind = m.group(4)
            named = m.group(5)
            tgt = ensure_dict(ensure_dict(result, "target"), tgt_key)
            return ensure_dict(tgt, kind), named
        return None, None

    for raw in text.splitlines():
        line = _strip_toml_comment(raw).strip()
        if not line:
            continue
        if collecting_members:
            members.extend(_extract_quoted_strings(line))
            if "]" in line:
                collecting_members = False
                ensure_dict(result, "workspace")["members"] = members
            continue
        if line.startswith("[") and line.endswith("]") and not line.startswith("[["):
            section = line[1:-1].strip()
            continue
        if "=" not in line:
            continue
        key_raw, rhs = line.split("=", 1)
        key = key_raw.strip().strip('"').strip("'")
        rhs = rhs.strip()

        if section == "package" and key == "name":
            vals = _extract_quoted_strings(rhs)
            if vals:
                ensure_dict(result, "package")["name"] = vals[0]
            continue

        if section == "workspace" and key == "members":
            bracket = rhs.find("[")
            if bracket != -1:
                after = rhs[bracket + 1 :]
                members = _extract_quoted_strings(after)
                if "]" in after:
                    ensure_dict(result, "workspace")["members"] = members
                else:
                    collecting_members = True
            continue

        tbl, named = dep_table_for(section)
        if tbl is None:
            continue
        if named is not None:
            entry = ensure_dict(tbl, named.strip('"').strip("'"))
            if key == "path":
                vals = _extract_quoted_strings(rhs)
                if vals:
                    entry["path"] = vals[0]
            elif key == "workspace" and rhs == "true":
                entry["workspace"] = True
        elif rhs.startswith("{"):
            spec = _parse_inline_dep(rhs)
            if spec:
                tbl[key] = spec
        elif "." in key_raw:
            dep_part, field_part = key_raw.rsplit(".", 1)
            dep_key = dep_part.strip().strip('"').strip("'")
            field = field_part.strip().strip('"').strip("'")
            if dep_key and field == "path":
                vals = _extract_quoted_strings(rhs)
                if vals:
                    ensure_dict(tbl, dep_key)["path"] = vals[0]
            elif dep_key and field == "workspace" and rhs == "true":
                ensure_dict(tbl, dep_key)["workspace"] = True

    return result


def load_toml(path: pathlib.Path, *, force_fallback: bool = False) -> dict[str, object]:
    text = path.read_text(encoding="utf-8")
    if tomllib is not None and not force_fallback:
        return tomllib.loads(text)
    return _fallback_parse_manifest(text)


@dataclasses.dataclass(frozen=True)
class WorkspaceGraph:
    root: pathlib.Path
    members: tuple[str, ...]
    pkg_name: dict[str, str]
    deps: dict[str, frozenset[str]]
    all_deps: dict[str, frozenset[str]]
    rev_deps: dict[str, frozenset[str]]

    @property
    def member_set(self) -> frozenset[str]:
        return frozenset(self.members)

    def find_member(self, name: str) -> str | None:
        if name in self.member_set:
            return name
        for m in self.members:
            if member_name(m) == name:
                return m
        return None

    @property
    def hook_members(self) -> tuple[str, ...]:
        return tuple(m for m in self.members if member_name(m) == "hook" or member_name(m).startswith("hook_"))

    @property
    def app_members(self) -> tuple[str, ...]:
        return tuple(m for m in self.members if member_name(m) in APP_MEMBERS)

    @property
    def linux_only_members(self) -> tuple[str, ...]:
        return tuple(m for m in self.members if member_name(m) in LINUX_ONLY_MEMBERS)

    @property
    def shared_members(self) -> tuple[str, ...]:
        special = set(self.hook_members) | set(self.app_members) | set(self.linux_only_members)
        return tuple(m for m in self.members if m not in special)

    @property
    def linux_test_members(self) -> tuple[str, ...]:
        hooks = set(self.hook_members)
        return tuple(m for m in self.members if m not in hooks)

    @property
    def windows_test_members(self) -> tuple[str, ...]:
        return self.members

    def transitive_deps(self, roots: Iterable[str], *, include_dev: bool = False) -> tuple[str, ...]:
        edges = self.all_deps if include_dev else self.deps
        seen: set[str] = set()
        queue = [r for r in roots if r in self.member_set]
        while queue:
            cur = queue.pop()
            if cur in seen:
                continue
            seen.add(cur)
            for dep in edges.get(cur, ()):
                if dep not in seen:
                    queue.append(dep)
        return tuple(sorted(seen))

    @property
    def hook_closure(self) -> tuple[str, ...]:
        """All workspace crates transitively feeding `peerparty_hook` (Windows hook DLLs)."""
        hook = self.find_member("hook")
        return self.transitive_deps([hook] if hook else [], include_dev=False)

    @property
    def vk_layer_closure(self) -> tuple[str, ...]:
        """All workspace crates transitively feeding `peerparty_vk_layer`."""
        vk = self.find_member("vk_layer")
        return self.transitive_deps([vk] if vk else [], include_dev=False)

    def pkgs_for(self, members: Iterable[str]) -> list[str]:
        return [self.pkg_name[m] for m in members]

    def affected_members(self, changed: Iterable[str]) -> set[str]:
        affected = {m for m in changed if m in self.member_set}
        queue = list(affected)
        while queue:
            cur = queue.pop()
            for dep_by in self.rev_deps.get(cur, ()):
                if dep_by not in affected:
                    affected.add(dep_by)
                    queue.append(dep_by)
        return affected


def load_workspace(root: pathlib.Path = ROOT_DEFAULT, *, force_fallback: bool = False) -> WorkspaceGraph:
    root = root.resolve()
    ws = load_toml(root / "Cargo.toml", force_fallback=force_fallback)
    ws_table = ws.get("workspace", {})
    assert isinstance(ws_table, dict), f"{root / 'Cargo.toml'}: missing [workspace] table"
    raw_members = ws_table.get("members", [])
    assert isinstance(raw_members, list) and raw_members, f"{root / 'Cargo.toml'}: empty workspace.members"
    members = tuple(str(m) for m in raw_members)
    member_set = set(members)

    ws_path_deps: dict[str, str] = {}
    ws_deps = ws_table.get("dependencies", {})
    if isinstance(ws_deps, dict):
        for dep_name, spec in ws_deps.items():
            if isinstance(spec, dict) and isinstance(spec.get("path"), str):
                try:
                    rel = (root / spec["path"]).resolve().relative_to(root).as_posix()
                except ValueError:
                    rel = None
                if rel in member_set:
                    ws_path_deps[dep_name] = rel

    pkg_name: dict[str, str] = {}
    deps: dict[str, set[str]] = {m: set() for m in members}
    all_deps: dict[str, set[str]] = {m: set() for m in members}
    rev_deps: dict[str, set[str]] = {m: set() for m in members}

    def collect_table(member: str, tbl: object, *, is_dev: bool) -> None:
        if not isinstance(tbl, dict):
            return
        for dep_key, spec in tbl.items():
            if not isinstance(spec, dict):
                continue
            dep_member: str | None = None
            if isinstance(spec.get("path"), str):
                try:
                    rel = (root / member / spec["path"]).resolve().relative_to(root).as_posix()
                except ValueError:
                    rel = None
                if rel in member_set:
                    dep_member = rel
            elif spec.get("workspace") is True and dep_key in ws_path_deps:
                dep_member = ws_path_deps[dep_key]
            if dep_member and dep_member != member:
                all_deps[member].add(dep_member)
                rev_deps[dep_member].add(member)
                if not is_dev:
                    deps[member].add(dep_member)

    for m in members:
        data = load_toml(root / m / "Cargo.toml", force_fallback=force_fallback)
        pkg = data.get("package", {})
        assert isinstance(pkg, dict) and isinstance(pkg.get("name"), str), f"{m}/Cargo.toml: missing package.name"
        pkg_name[m] = pkg["name"]

        collect_table(m, data.get("dependencies"), is_dev=False)
        collect_table(m, data.get("build-dependencies"), is_dev=False)
        collect_table(m, data.get("dev-dependencies"), is_dev=True)
        targets = data.get("target", {})
        if isinstance(targets, dict):
            for tgt in targets.values():
                if isinstance(tgt, dict):
                    collect_table(m, tgt.get("dependencies"), is_dev=False)
                    collect_table(m, tgt.get("build-dependencies"), is_dev=False)
                    collect_table(m, tgt.get("dev-dependencies"), is_dev=True)

    return WorkspaceGraph(
        root=root,
        members=members,
        pkg_name=pkg_name,
        deps={m: frozenset(v) for m, v in deps.items()},
        all_deps={m: frozenset(v) for m, v in all_deps.items()},
        rev_deps={m: frozenset(v) for m, v in rev_deps.items()},
    )


def hook_hash_files(graph: WorkspaceGraph) -> list[str]:
    """Return sorted POSIX-relative paths of all inputs feeding `peerparty_hook`."""
    root = graph.root
    rel_paths: set[str] = set()

    for member in graph.hook_closure:
        mdir = root / member
        for single in ("Cargo.toml", "build.rs"):
            p = mdir / single
            if p.is_file():
                rel_paths.add(p.relative_to(root).as_posix())
        src = mdir / "src"
        if src.is_dir():
            for p in src.rglob("*"):
                if p.is_file():
                    rel_paths.add(p.relative_to(root).as_posix())

    vendor = root / "vendor"
    if vendor.is_dir():
        for p in vendor.rglob("*"):
            if p.is_file():
                rel_paths.add(p.relative_to(root).as_posix())

    for single in HOOK_ROOT_FILES:
        p = root / single
        if p.is_file():
            rel_paths.add(p.relative_to(root).as_posix())

    return sorted(rel_paths)


def compute_hook_hash(graph: WorkspaceGraph) -> tuple[str, list[str]]:
    """Compute a deterministic SHA-256 over all transitive `peerparty_hook` inputs."""
    files = hook_hash_files(graph)
    h = hashlib.sha256()
    for rel in files:
        data = (graph.root / rel).read_bytes()
        # Normalize CRLF -> LF on text files so Windows and Linux checkouts hash identically.
        if b"\0" not in data:
            data = data.replace(b"\r\n", b"\n")
        h.update(rel.encode("utf-8"))
        h.update(b"\0")
        h.update(f"{len(data)}\0".encode("ascii"))
        h.update(data)
    return h.hexdigest(), files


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
    member_set = graph.member_set
    hook_closure_set = set(graph.hook_closure)

    run_all = event_name != "pull_request" or changed_files is None
    files = changed_files or []
    changed_members: set[str] = set()
    core_tests_only = False

    if not run_all:
        for f in files:
            if FULL_TRIGGER_RE.match(f):
                run_all = True
                break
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
            elif NON_CODE_RE.match(f):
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
        linux_other_members_sel = list(graph.app_members) + list(graph.linux_only_members)
        win_full_build = True
        linux_full_build = True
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
        if app_affected and rt_member:
            app_affected.add(rt_member)
        app_members_sel = [m for m in graph.app_members if m in app_affected]
        linux_other_members_sel = app_members_sel + [
            m for m in graph.linux_only_members if m in affected
        ]
        win_full_build = "build-exe" in pr_labels
        linux_full_build = "build-exe" in pr_labels

    core_pkgs = graph.pkgs_for(core_members_sel)
    hook_pkgs = graph.pkgs_for(hook_members_sel)
    hook_x86_pkgs = graph.pkgs_for(hook_x86_members_sel)
    app_pkgs = graph.pkgs_for(app_members_sel)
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
        "linux_pkgs": linux_pkgs,
        "test_core": test_core,
        "test_hook": test_hook,
        "test_app": test_app,
        "linux_ci": linux_ci,
        "win_full_build": win_full_build,
        "linux_full_build": linux_full_build,
    }


def _write_github_outputs(pairs: dict[str, str]) -> None:
    out_path = os.environ.get("GITHUB_OUTPUT")
    if not out_path:
        sys.exit("--github-output requires GITHUB_OUTPUT environment variable")
    with open(out_path, "a", encoding="utf-8") as fh:
        for k, v in pairs.items():
            fh.write(f"{k}={v}\n")


def _fetch_pr_files(repo: str, pr_num: str) -> list[str] | None:
    res = subprocess.run(
        [
            "gh",
            "api",
            "--paginate",
            f"repos/{repo}/pulls/{pr_num}/files",
            "--jq",
            ".[] | .filename, (.previous_filename // empty)",
        ],
        capture_output=True,
        text=True,
    )
    if res.returncode != 0 or not res.stdout.strip():
        print(f"Could not list PR files (rc={res.returncode}); running full suite.", file=sys.stderr)
        return None
    files = [line.strip() for line in res.stdout.splitlines() if line.strip()]
    if len(files) >= 3000:
        print("PR touches >=3000 files; running full suite.", file=sys.stderr)
        return None
    return files


def _format_pkgs(pkgs: list[str], cargo_args: bool) -> str:
    if cargo_args:
        return " ".join(f"-p {p}" for p in pkgs)
    return " ".join(pkgs)


ARCHITECTURE_MAP_REL = "docs/architecture-map.md"
TIER0_MEMBERS = ("base", "protocol", "vk_proto")
TIER1_MEMBERS = ("core", "rt", "hook_rt", "vk_layer")
TIER3_MEMBERS = ("host", "hook", "app")


def detect_unsafe_policy(root: pathlib.Path, member: str) -> str:
    """Classify a workspace crate's root unsafe-code policy from src/{lib,main}.rs."""
    for name in ("lib.rs", "main.rs"):
        entry = root / member / "src" / name
        if not entry.is_file():
            continue
        text = entry.read_text(encoding="utf-8")
        if re.search(r"(?m)^#!\[forbid\(unsafe_code\)\]", text):
            return "forbid"
        if re.search(r"(?m)^#!\[cfg_attr\(not\(test\),\s*forbid\(unsafe_code\)\)\]", text):
            return "forbid (prod)"
        if re.search(r"(?m)^#!\[deny\(unsafe_code\b", text):
            return "deny"
        if re.search(r"(?m)^#!\[deny\([^)]*clippy::undocumented_unsafe_blocks\b", text):
            return "documented"
        return "confined"
    return "confined"


def check_tier_direction(graph: WorkspaceGraph) -> list[str]:
    """Verify no workspace crate depends on a crate in a strictly higher tier (0 -> 1 -> 2a/2b -> 3)
    or across sibling tiers (2a <-> 2b)."""
    t0 = [m for name in TIER0_MEMBERS if (m := graph.find_member(name))]
    t1 = [m for name in TIER1_MEMBERS if (m := graph.find_member(name))]
    t3 = [m for name in TIER3_MEMBERS if (m := graph.find_member(name))]
    t2a = [m for m in graph.app_members if m not in t1 and m not in t3]
    t2b = [m for m in graph.hook_members if m not in t1 and m not in t3]

    tier_rank: dict[str, int] = {}
    tier_label: dict[str, str] = {}
    for rank, label, members in (
        (0, "0", t0),
        (1, "1", t1),
        (2, "2a", t2a),
        (2, "2b", t2b),
        (3, "3", t3),
    ):
        for m in members:
            tier_rank[m] = rank
            tier_label[m] = label

    errors: list[str] = []
    for m in sorted(graph.members):
        if m not in tier_rank:
            errors.append(f"{m}: missing from architecture tier classification")
            continue
        for dep in sorted(graph.deps.get(m, ())):
            if dep not in tier_rank:
                continue
            if tier_rank[dep] > tier_rank[m]:
                errors.append(
                    f"{m} (tier {tier_label[m]}) depends on higher-tier {dep} (tier {tier_label[dep]})"
                )
            elif (tier_label[m], tier_label[dep]) in (("2a", "2b"), ("2b", "2a")):
                errors.append(
                    f"{m} (tier {tier_label[m]}) depends on sibling tier {dep} (tier {tier_label[dep]})"
                )
    return errors


def render_architecture_map(graph: WorkspaceGraph) -> str:
    """Render the deterministic 4-tier workspace architecture & dependency map."""
    t0 = [m for name in TIER0_MEMBERS if (m := graph.find_member(name))]
    t1 = [m for name in TIER1_MEMBERS if (m := graph.find_member(name))]
    t3 = [m for name in TIER3_MEMBERS if (m := graph.find_member(name))]
    t2a = [m for m in graph.app_members if m not in t1 and m not in t3]
    t2b = [m for m in graph.hook_members if m not in t1 and m not in t3]

    tiers = [
        ("Tier 0 — Foundations", "Zero-layer wire types, primitives, and shared constants.", t0),
        ("Tier 1 — Shared Core & Runtime", "Engine, app runtime, hook runtime, and Linux capture layer.", t1),
        ("Tier 2a — App Subsystems", "Modularized desktop, compositor, scan, input, layout, and UI crates.", t2a),
        ("Tier 2b — Extracted Hook Layers", "SDK, service, video, input, voice, window, and save hook crates.", t2b),
        ("Tier 3 — Composition Roots", "Top-level session host, unified shell, injected DLL, and binary.", t3),
    ]

    seen: set[str] = set()
    for title, _, members in tiers:
        for m in members:
            assert m not in seen, f"Duplicate member {m} in {title}"
            seen.add(m)
    missing = sorted(graph.member_set - seen)
    assert not missing, f"Workspace members missing from architecture tiers: {missing}"

    lines = [
        "# Workspace Architecture Map",
        "",
        "Generated by `python3 tools/workspace_graph.py map --write` and verified in CI by",
        "`tools/hygiene_check.py`. Do not edit by hand.",
        "",
        f"Total crates: **{len(graph.members)}**",
        "",
    ]

    for title, desc, members in tiers:
        lines.extend([
            f"## {title}",
            "",
            desc,
            "",
            "| Crate | Package | Unsafe | Direct Workspace Deps | Rev Deps | Local Guide |",
            "| --- | --- | --- | --- | ---: | --- |",
        ])
        for m in members:
            pkg = graph.pkg_name[m]
            policy = detect_unsafe_policy(graph.root, m)
            deps = sorted(graph.deps.get(m, ()))
            deps_cell = ", ".join(f"`{d}`" for d in deps) if deps else "—"
            rev_count = len(graph.rev_deps.get(m, ()))
            guide_path = graph.root / m / "AGENTS.md"
            guide_cell = f"`{m}/AGENTS.md`" if guide_path.is_file() else "—"
            lines.append(f"| `{m}` | `{pkg}` | `{policy}` | {deps_cell} | {rev_count} | {guide_cell} |")
        lines.append("")

    return "\n".join(lines)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="PeerParty workspace graph & CI helper")
    parser.add_argument("--root", type=pathlib.Path, default=ROOT_DEFAULT, help="Workspace root directory")
    sub = parser.add_subparsers(dest="cmd", required=True)

    p_hash = sub.add_parser("hook-hash", help="Compute deterministic SHA-256 over transitive hook inputs")
    p_hash.add_argument("--github-output", action="store_true", help="Write hook_hash to $GITHUB_OUTPUT")
    p_hash.add_argument("--list-files", action="store_true", help="Print the exact hashed file list to stderr")

    p_linux = sub.add_parser("linux-test-pkgs", help="List Linux-testable workspace package names")
    p_linux.add_argument("--cargo-args", action="store_true", help="Format as `-p <pkg>` arguments")

    p_win = sub.add_parser("windows-test-pkgs", help="List Windows-testable workspace package names")
    p_win.add_argument("--cargo-args", action="store_true", help="Format as `-p <pkg>` arguments")

    p_plan = sub.add_parser("ci-plan", help="Compute CI change plan and hook cache hash")
    p_plan.add_argument("--github-output", action="store_true", help="Write outputs to $GITHUB_OUTPUT")
    p_plan.add_argument("--dry-run", action="store_true", help="Print plan as JSON without writing outputs")
    p_plan.add_argument("--event", default=None, help="GitHub event name (defaults to $EVENT_NAME)")
    p_plan.add_argument("--file", action="append", dest="files", help="Simulate a changed file (repeatable)")
    p_plan.add_argument("--label", action="append", dest="labels", help="Simulate a PR label (repeatable)")

    p_sum = sub.add_parser("summary", help="Print workspace graph summary")
    p_sum.add_argument("--json", action="store_true", dest="as_json", help="Emit JSON")

    p_map = sub.add_parser("map", help="Generate or check docs/architecture-map.md")
    map_mode = p_map.add_mutually_exclusive_group()
    map_mode.add_argument("--write", action="store_true", help="Write docs/architecture-map.md")
    map_mode.add_argument("--check", action="store_true", help="Verify docs/architecture-map.md is up to date")

    args = parser.parse_args(argv)
    graph = load_workspace(args.root)

    if args.cmd == "map":
        rendered = render_architecture_map(graph)
        out_path = graph.root / ARCHITECTURE_MAP_REL
        if args.write:
            out_path.parent.mkdir(parents=True, exist_ok=True)
            out_path.write_text(rendered, encoding="utf-8", newline="\n")
            print(f"Wrote {ARCHITECTURE_MAP_REL} ({len(graph.members)} crates).")
            return 0
        if args.check:
            if not out_path.is_file():
                print(
                    f"Missing {ARCHITECTURE_MAP_REL}; run `python3 tools/workspace_graph.py map --write`.",
                    file=sys.stderr,
                )
                return 1
            actual = out_path.read_text(encoding="utf-8").replace("\r\n", "\n")
            if actual != rendered:
                print(
                    f"Stale {ARCHITECTURE_MAP_REL}; run `python3 tools/workspace_graph.py map --write`.",
                    file=sys.stderr,
                )
                return 1
            print(f"{ARCHITECTURE_MAP_REL} is up to date.")
            return 0
        sys.stdout.write(rendered)
        return 0

    if args.cmd == "hook-hash":
        digest, files = compute_hook_hash(graph)
        if args.list_files:
            for rel in files:
                print(rel, file=sys.stderr)
        if args.github_output:
            _write_github_outputs({"hook_hash": digest})
        print(digest)
        return 0

    if args.cmd == "linux-test-pkgs":
        print(_format_pkgs(graph.pkgs_for(graph.linux_test_members), args.cargo_args))
        return 0

    if args.cmd == "windows-test-pkgs":
        print(_format_pkgs(graph.pkgs_for(graph.windows_test_members), args.cargo_args))
        return 0

    if args.cmd == "summary":
        digest, files = compute_hook_hash(graph)
        info = {
            "members": list(graph.members),
            "hook_closure": list(graph.hook_closure),
            "vk_layer_closure": list(graph.vk_layer_closure),
            "hook_members": list(graph.hook_members),
            "app_members": list(graph.app_members),
            "shared_members": list(graph.shared_members),
            "linux_only_members": list(graph.linux_only_members),
            "linux_test_pkgs": graph.pkgs_for(graph.linux_test_members),
            "windows_test_pkgs": graph.pkgs_for(graph.windows_test_members),
            "hook_hash": digest,
            "hook_file_count": len(files),
        }
        if args.as_json:
            print(json.dumps(info, indent=2))
        else:
            print(f"Workspace members ({len(graph.members)}): {', '.join(graph.members)}")
            print(f"Hook closure ({len(graph.hook_closure)}): {', '.join(graph.hook_closure)}")
            print(f"VK layer closure ({len(graph.vk_layer_closure)}): {', '.join(graph.vk_layer_closure)}")
            print(f"Linux-testable pkgs ({len(info['linux_test_pkgs'])}): {' '.join(info['linux_test_pkgs'])}")
            print(f"Windows-testable pkgs ({len(info['windows_test_pkgs'])}): {' '.join(info['windows_test_pkgs'])}")
            print(f"Hook hash ({len(files)} files): {digest}")
        return 0

    if args.cmd == "ci-plan":
        event = args.event if args.event is not None else os.environ.get("EVENT_NAME", "push")
        if args.labels is not None:
            labels = set(args.labels)
        else:
            try:
                labels = set(json.loads(os.environ.get("PR_LABELS") or "[]"))
            except Exception:
                labels = set()

        changed_files: list[str] | None
        if args.files is not None:
            changed_files = list(args.files)
        elif event == "pull_request":
            pr_num = os.environ.get("PR_NUMBER", "")
            repo = os.environ.get("REPO", "")
            changed_files = _fetch_pr_files(repo, pr_num) if (pr_num and repo) else None
        else:
            changed_files = None

        plan = compute_ci_plan(
            graph,
            event_name=event,
            changed_files=changed_files,
            pr_labels=labels,
        )

        if args.dry_run:
            print(json.dumps(plan, indent=2))
            return 0

        if args.github_output:
            _write_github_outputs(
                {
                    "core_pkgs": " ".join(plan["core_pkgs"]),
                    "hook_pkgs": " ".join(plan["hook_pkgs"]),
                    "hook_x86_pkgs": " ".join(plan["hook_x86_pkgs"]),
                    "app_pkgs": " ".join(plan["app_pkgs"]),
                    "linux_pkgs": " ".join(plan["linux_pkgs"]),
                    "hook_hash": str(plan["hook_hash"]),
                    "test_core": "true" if plan["test_core"] else "false",
                    "test_hook": "true" if plan["test_hook"] else "false",
                    "test_app": "true" if plan["test_app"] else "false",
                    "linux_ci": "true" if plan["linux_ci"] else "false",
                    "win_full_build": "true" if plan["win_full_build"] else "false",
                    "linux_full_build": "true" if plan["linux_full_build"] else "false",
                }
            )

        print(f"Changed files ({len(changed_files or [])}): {(changed_files or [])[:20]}")
        print(f"Changed members: {plan['changed_members']}, run_all={plan['run_all']}")
        print(f"core_pkgs ({len(plan['core_pkgs'])}): {plan['core_pkgs']}")
        print(f"hook_pkgs ({len(plan['hook_pkgs'])}): {plan['hook_pkgs']}")
        print(f"hook_x86_pkgs ({len(plan['hook_x86_pkgs'])}): {plan['hook_x86_pkgs']}")
        print(f"app_pkgs ({len(plan['app_pkgs'])}): {plan['app_pkgs']}")
        print(f"linux_pkgs ({len(plan['linux_pkgs'])}): {plan['linux_pkgs']}")
        print(
            f"Flags: test_core={plan['test_core']} test_hook={plan['test_hook']} "
            f"test_app={plan['test_app']} linux_ci={plan['linux_ci']} "
            f"win_full_build={plan['win_full_build']} linux_full_build={plan['linux_full_build']} "
            f"labels={sorted(labels)} hook_hash={str(plan['hook_hash'])[:12]} "
            f"({plan['hook_file_count']} files)"
        )
        return 0

    return 1


if __name__ == "__main__":
    raise SystemExit(main())
