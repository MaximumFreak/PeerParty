"""Workspace dependency graph model, loader, and hook cache hashing."""

from __future__ import annotations

import dataclasses
import hashlib
import pathlib
import re
from collections.abc import Iterable

from .toml_fallback import load_toml

ROOT_DEFAULT = pathlib.Path(__file__).resolve().parent.parent.parent

# Workspace-level files that affect the Windows hook DLL build alongside the
# transitive hook crate closure (`*/src/**`, `*/build.rs`, `*/Cargo.toml`).
HOOK_ROOT_FILES = (
    "Cargo.toml",
    "Cargo.lock",
    ".cargo/config.toml",
    "rust-toolchain.toml",
)

# App/UI/host crates (not hooks, not shared core/protocol crates, not Linux-only).
APP_MEMBERS = frozenset(
    {
        "app",
        "companion",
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
    }
)

# Crates that only target Linux (not Windows-only hooks, and not part of Windows
# core/hook CI jobs, though still tested in Linux CI and `cargo test --workspace`).
LINUX_ONLY_MEMBERS = frozenset({"vk_layer"})

# Crates excluded from rustdoc/doctests (binary and cdylib DLL crates).
DOCTEST_EXCLUDE = frozenset(
    {
        "peerparty",
        "peerparty_hook",
    }
)

# Hook crates (plus `hook_rt`) whose unit tests compile and pass natively on Linux.
LINUX_HOOK_TEST_MEMBERS = frozenset(
    {
        "hook_rt",
        "hook_accelbyte",
        "hook_beamable",
        "hook_bethesda",
        "hook_blaze",
        "hook_braincloud",
        "hook_coherence",
        "hook_colyseus",
        "hook_demonware",
        "hook_discord",
        "hook_eos",
        "hook_galaxy",
        "hook_gamespy",
        "hook_hydra",
        "hook_lootlocker",
        "hook_nakama",
        "hook_normcore",
        "hook_photon",
        "hook_playfab",
        "hook_pragma",
        "hook_pros",
        "hook_rallyhere",
        "hook_shift",
        "hook_ubisoft",
        "hook_ugs",
        "hook_voice",
        "hook_xboxlive",
    }
)


def member_name(member: str) -> str:
    """Return the crate directory leaf name (e.g. `crates/core/base` -> `base`)."""
    return member.rsplit("/", 1)[-1]


@dataclasses.dataclass(frozen=True)
class WorkspaceGraph:
    root: pathlib.Path
    members: tuple[str, ...]
    pkg_name: dict[str, str]
    deps: dict[str, frozenset[str]]
    all_deps: dict[str, frozenset[str]]
    rev_deps: dict[str, frozenset[str]]
    dep_targets: dict[tuple[str, str], frozenset[str]] = dataclasses.field(default_factory=dict)
    dev_deps: dict[str, frozenset[str]] = dataclasses.field(default_factory=dict)
    dev_dep_targets: dict[tuple[str, str], frozenset[str]] = dataclasses.field(default_factory=dict)

    def dep_is_target_gated(self, member: str, dep: str) -> bool:
        """Return True if non-dev dependency `member -> dep` is only active on a target cfg."""
        targets = self.dep_targets.get((member, dep))
        return targets is not None and bool(targets) and "always" not in targets

    def deps_for_target(self, member: str, target: str) -> frozenset[str]:
        """Return non-dev dependencies of `member` active on `target` (`'windows'` or `'unix'`)."""
        return frozenset(
            dep
            for dep in self.deps.get(member, ())
            if not (targets := self.dep_targets.get((member, dep)))
            or "always" in targets
            or target in targets
        )

    def rev_deps_for_target(self, member: str, target: str) -> frozenset[str]:
        """Return reverse non-dev dependents of `member` active on `target`."""
        return frozenset(
            src
            for src in self.rev_deps.get(member, ())
            if member in self.deps_for_target(src, target)
        )

    def affected_members_for_target(self, changed: Iterable[str], target: str) -> set[str]:
        """Return the reverse non-dev dependency closure of `changed` active on `target`."""
        affected = {m for m in changed if m in self.member_set}
        queue = list(affected)
        while queue:
            cur = queue.pop()
            for dep_by in self.rev_deps_for_target(cur, target):
                if dep_by not in affected:
                    affected.add(dep_by)
                    queue.append(dep_by)
        return affected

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
        return tuple(
            m
            for m in self.members
            if member_name(m) == "hook" or member_name(m).startswith("hook_")
        )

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
    def linux_hook_test_members(self) -> tuple[str, ...]:
        return tuple(m for m in self.members if member_name(m) in LINUX_HOOK_TEST_MEMBERS)

    @property
    def linux_test_members(self) -> tuple[str, ...]:
        hooks = set(self.hook_members) - set(self.linux_hook_test_members)
        return tuple(m for m in self.members if m not in hooks)

    @property
    def windows_test_members(self) -> tuple[str, ...]:
        return self.members

    def transitive_deps(
        self, roots: Iterable[str], *, include_dev: bool = False
    ) -> tuple[str, ...]:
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


def _tokenize_cfg(expr: str) -> list[str]:
    return re.findall(r'\(|\)|,|!=|=|"[^"]*"|\'[^\']*\'|[A-Za-z0-9_.-]+', expr)


def _eval_cfg_expr(
    expr: str,
    *,
    is_unix: bool,
    target_arch: str | None = None,
    features: frozenset[str] | None = None,
) -> bool | None:
    """Evaluate a Rust `cfg(...)` predicate using tri-state logic (True/False/None)."""
    tokens = _tokenize_cfg(expr.strip())
    if not tokens:
        return None
    pos = 0
    arch_norm = target_arch.lower() if target_arch is not None else None
    feat_norm = frozenset(f.lower() for f in features) if features is not None else None

    def peek() -> str | None:
        return tokens[pos] if pos < len(tokens) else None

    def consume() -> str:
        nonlocal pos
        tok = tokens[pos]
        pos += 1
        return tok

    def parse_atom() -> bool | None:
        if peek() is None:
            return None
        tok = consume().lower()
        if tok in ("cfg", "all", "any", "not") and peek() == "(":
            consume()  # '('
            args: list[bool | None] = []
            while peek() is not None and peek() != ")":
                args.append(parse_atom())
                if peek() == ",":
                    consume()
            if peek() == ")":
                consume()
            if tok == "cfg":
                return args[0] if len(args) == 1 else None
            if tok == "not":
                if not args or args[0] is None:
                    return None
                return not args[0]
            if tok == "all":
                if any(a is False for a in args):
                    return False
                if all(a is True for a in args):
                    return True
                return None
            if tok == "any":
                if any(a is True for a in args):
                    return True
                if all(a is False for a in args):
                    return False
                return None
        if peek() in ("=", "!="):
            op = consume()
            rhs = consume().strip("\"'").lower() if peek() is not None else ""
            if tok == "target_os":
                if rhs == "windows":
                    val: bool | None = not is_unix
                elif rhs in ("linux", "macos", "freebsd", "openbsd", "netbsd", "android", "ios"):
                    val = is_unix
                else:
                    return None
                return val if op == "=" else not val
            if tok == "target_arch":
                if arch_norm is None:
                    return None
                val = rhs == arch_norm
                return val if op == "=" else not val
            if tok == "feature":
                if feat_norm is None:
                    return None
                val = rhs in feat_norm
                return val if op == "=" else not val
            return None
        if tok == "windows":
            return not is_unix
        if tok == "unix":
            return is_unix
        if tok == "linux":
            return True if is_unix else False
        return None

    return parse_atom()


def classify_target_cfg(cfg_expr: str) -> str:
    """Classify a Cargo `[target.'...']` key as `'windows'`, `'unix'`, or `'always'`."""
    s = cfg_expr.strip()
    if s.startswith("cfg(") and s.endswith(")"):
        unix_val = _eval_cfg_expr(s, is_unix=True)
        win_val = _eval_cfg_expr(s, is_unix=False)
        if unix_val is False and win_val is not False:
            return "windows"
        if win_val is False and unix_val is not False:
            return "unix"
        return "always"
    low = s.lower()
    if "windows" in low and "linux" not in low and "unix" not in low:
        return "windows"
    if any(k in low for k in ("linux", "unix", "darwin", "freebsd")):
        return "unix"
    return "always"


def load_workspace(
    root: pathlib.Path = ROOT_DEFAULT, *, force_fallback: bool = False
) -> WorkspaceGraph:
    root = root.resolve()
    ws = load_toml(root / "Cargo.toml", force_fallback=force_fallback)
    ws_table = ws.get("workspace", {})
    assert isinstance(ws_table, dict), f"{root / 'Cargo.toml'}: missing [workspace] table"
    raw_members = ws_table.get("members", [])
    assert isinstance(raw_members, list) and raw_members, (
        f"{root / 'Cargo.toml'}: empty workspace.members"
    )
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
    dev_deps: dict[str, set[str]] = {m: set() for m in members}
    all_deps: dict[str, set[str]] = {m: set() for m in members}
    rev_deps: dict[str, set[str]] = {m: set() for m in members}
    dep_targets: dict[tuple[str, str], set[str]] = {}
    dev_dep_targets: dict[tuple[str, str], set[str]] = {}

    def collect_table(
        member: str, tbl: object, *, is_dev: bool, target_tag: str = "always"
    ) -> None:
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
                if is_dev:
                    dev_deps[member].add(dep_member)
                    dev_dep_targets.setdefault((member, dep_member), set()).add(target_tag)
                else:
                    deps[member].add(dep_member)
                    dep_targets.setdefault((member, dep_member), set()).add(target_tag)

    for m in members:
        data = load_toml(root / m / "Cargo.toml", force_fallback=force_fallback)
        pkg = data.get("package", {})
        assert isinstance(pkg, dict) and isinstance(pkg.get("name"), str), (
            f"{m}/Cargo.toml: missing package.name"
        )
        pkg_name[m] = pkg["name"]

        collect_table(m, data.get("dependencies"), is_dev=False)
        collect_table(m, data.get("build-dependencies"), is_dev=False)
        collect_table(m, data.get("dev-dependencies"), is_dev=True)
        targets = data.get("target", {})
        if isinstance(targets, dict):
            for cfg_expr, tgt in targets.items():
                if isinstance(tgt, dict):
                    tag = classify_target_cfg(str(cfg_expr))
                    collect_table(m, tgt.get("dependencies"), is_dev=False, target_tag=tag)
                    collect_table(m, tgt.get("build-dependencies"), is_dev=False, target_tag=tag)
                    collect_table(m, tgt.get("dev-dependencies"), is_dev=True, target_tag=tag)

    return WorkspaceGraph(
        root=root,
        members=members,
        pkg_name=pkg_name,
        deps={m: frozenset(v) for m, v in deps.items()},
        all_deps={m: frozenset(v) for m, v in all_deps.items()},
        rev_deps={m: frozenset(v) for m, v in rev_deps.items()},
        dep_targets={k: frozenset(v) for k, v in dep_targets.items()},
        dev_deps={m: frozenset(v) for m, v in dev_deps.items()},
        dev_dep_targets={k: frozenset(v) for k, v in dev_dep_targets.items()},
    )


def _is_test_only_source(path: pathlib.Path) -> bool:
    """Return True for verified `#[cfg(test)]`-only source filenames.

    Only matches `tests.rs` and `*_tests.rs` so non-test-only helpers like
    `tests_support.rs` (`#[cfg(any(test, feature = "test-util"))]`) remain hashed.
    """
    return path.suffix == ".rs" and (path.stem == "tests" or path.stem.endswith("_tests"))


def hook_hash_files(graph: WorkspaceGraph) -> list[str]:
    """Return sorted POSIX-relative paths of all inputs feeding `peerparty_hook`.

    Skips verified `#[cfg(test)]`-only `tests.rs` and `*_tests.rs` files under
    `src/` so editing unit tests does not invalidate the cached hook DLL build.
    """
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
                if p.is_file() and not _is_test_only_source(p):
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


_DOCTEST_FENCE_RE = re.compile(r"(?m)^\s*(?:///|//!)\s*```")


def filter_doctest_crates(graph: WorkspaceGraph, pkgs: Iterable[str]) -> list[str]:
    """Filter candidate package names to those containing Rust doc-code blocks."""
    rev = {v: k for k, v in graph.pkg_name.items()}
    return [
        p
        for p in pkgs
        if p in rev
        and any(
            _DOCTEST_FENCE_RE.search(f.read_text(encoding="utf-8", errors="ignore"))
            for f in (graph.root / rev[p] / "src").rglob("*.rs")
        )
    ]


def linux_doc_crates(graph: WorkspaceGraph) -> frozenset[str]:
    """Derive Linux rustdoc/doctest package names dynamically from the workspace graph."""
    members: list[str] = [
        *graph.shared_members,
        *graph.linux_only_members,
        *graph.app_members,
    ]
    hook_rt = graph.find_member("hook_rt")
    if hook_rt is not None:
        members.append(hook_rt)
    return frozenset(p for p in graph.pkgs_for(members) if p not in DOCTEST_EXCLUDE)


_DOC_CRATES_LINUX_CACHE: frozenset[str] | None = None


def __getattr__(name: str) -> object:
    global _DOC_CRATES_LINUX_CACHE
    if name == "DOC_CRATES_LINUX":
        if _DOC_CRATES_LINUX_CACHE is None:
            _DOC_CRATES_LINUX_CACHE = linux_doc_crates(load_workspace(ROOT_DEFAULT))
        return _DOC_CRATES_LINUX_CACHE
    raise AttributeError(f"module {__name__!r} has no attribute {name!r}")
