"""Crate-level DAG acyclicity and intra-crate module import cycle detection."""

from __future__ import annotations

import pathlib
import re
from collections.abc import Iterable

from .graph import WorkspaceGraph

_LINE_COMMENT_RE = re.compile(r"//[^\n]*")
_USE_STMT_RE = re.compile(r"\b(?:pub(?:\([^)]*\))?\s+)?use\s+(crate|super)::([^;]+);")
_TEST_FILE_NAMES = frozenset({"tests.rs"})


def _tarjan_cycles(nodes: Iterable[str], adj: dict[str, set[str]]) -> list[list[str]]:
    """Return sorted strongly connected components with >= 2 nodes (cycles)."""
    index_counter = 0
    indices: dict[str, int] = {}
    lowlinks: dict[str, int] = {}
    stack: list[str] = []
    on_stack: set[str] = set()
    cycles: list[list[str]] = []

    def strongconnect(v: str) -> None:
        nonlocal index_counter
        indices[v] = index_counter
        lowlinks[v] = index_counter
        index_counter += 1
        stack.append(v)
        on_stack.add(v)

        for w in sorted(adj.get(v, ())):
            if w not in indices:
                strongconnect(w)
                lowlinks[v] = min(lowlinks[v], lowlinks[w])
            elif w in on_stack:
                lowlinks[v] = min(lowlinks[v], indices[w])

        if lowlinks[v] == indices[v]:
            scc: list[str] = []
            while True:
                w = stack.pop()
                on_stack.remove(w)
                scc.append(w)
                if w == v:
                    break
            if len(scc) >= 2:
                cycles.append(sorted(scc))

    for node in sorted(nodes):
        if node not in indices:
            strongconnect(node)

    cycles.sort()
    return cycles


def find_crate_cycles(graph: WorkspaceGraph) -> list[list[str]]:
    """Return sorted non-dev crate-level dependency cycles (empty when DAG is acyclic)."""
    adj: dict[str, set[str]] = {m: set(graph.deps.get(m, ())) for m in graph.members}
    return _tarjan_cycles(graph.members, adj)


def _strip_comments_and_cfg_test(text: str) -> str:
    """Strip line comments, block comments, and simple inline `#[cfg(test)]` blocks."""
    # Remove block comments (non-nested) to avoid false matches in comments.
    cleaned = re.sub(r"/\*.*?\*/", " ", text, flags=re.S)
    out_lines: list[str] = []
    skip_cfg_test = False
    pending_cfg_test = False
    brace_depth = 0
    for raw_line in cleaned.splitlines():
        line = _LINE_COMMENT_RE.sub("", raw_line)
        stripped = line.strip()
        if skip_cfg_test:
            brace_depth += line.count("{") - line.count("}")
            if brace_depth <= 0:
                skip_cfg_test = False
                brace_depth = 0
            continue
        if stripped.startswith("#[cfg(test)]") or stripped.startswith("#[cfg(all(test,"):
            if "{" in line:
                brace_depth = line.count("{") - line.count("}")
                if brace_depth > 0:
                    skip_cfg_test = True
            elif not stripped.endswith(";"):
                pending_cfg_test = True
            continue
        if pending_cfg_test:
            if "{" in line:
                brace_depth = line.count("{") - line.count("}")
                if brace_depth > 0:
                    skip_cfg_test = True
                pending_cfg_test = False
                continue
            if stripped.endswith(";") or (stripped and not stripped.startswith("#[")):
                pending_cfg_test = False
                continue
        out_lines.append(line)
    return "\n".join(out_lines)


def _expand_use_paths(expr: str) -> list[str]:
    """Expand a Rust `use` path expression (including simple `{a, b::c}` groups)."""
    expr = expr.strip()
    if "{" not in expr:
        return [expr.split(" as ", 1)[0].strip()]
    brace_start = expr.find("{")
    brace_end = expr.rfind("}")
    if brace_end <= brace_start:
        return []
    prefix = expr[:brace_start].strip().rstrip(":")
    inner = expr[brace_start + 1 : brace_end]
    results: list[str] = []
    depth = 0
    start = 0
    for i, ch in enumerate(inner):
        if ch == "{":
            depth += 1
        elif ch == "}":
            depth -= 1
        elif ch == "," and depth == 0:
            part = inner[start:i].strip()
            if part:
                results.extend(_expand_subpath(prefix, part))
            start = i + 1
    tail = inner[start:].strip()
    if tail:
        results.extend(_expand_subpath(prefix, tail))
    return results


def _expand_subpath(prefix: str, item: str) -> list[str]:
    item = item.split(" as ", 1)[0].strip()
    if not item:
        return []
    if item == "self":
        return [prefix] if prefix else []
    full = f"{prefix}::{item}" if prefix else item
    if "{" in item:
        return _expand_use_paths(full)
    return [full]


def _module_name_for_file(src_dir: pathlib.Path, rs_path: pathlib.Path) -> str | None:
    rel = rs_path.relative_to(src_dir)
    parts = list(rel.parts)
    if any(p == "tests" for p in parts[:-1]):
        return None
    if rs_path.name in _TEST_FILE_NAMES or rs_path.stem.endswith("_tests"):
        return None
    if len(parts) == 1 and parts[0] in ("lib.rs", "main.rs"):
        return ""
    if parts[-1] == "mod.rs":
        mod_parts = parts[:-1]
    else:
        mod_parts = [*parts[:-1], rs_path.stem]
    return "::".join(mod_parts)


def _resolve_target_module(
    src_mod: str,
    anchor: str,
    use_path: str,
    known_mods: set[str],
) -> str | None:
    """Resolve a `crate::...` or `super::...` import to the longest matching intra-crate module."""
    segs = [s.strip() for s in use_path.split("::") if s.strip()]
    if not segs:
        return None
    if anchor == "crate":
        base: list[str] = []
    else:
        if not src_mod:
            return None
        base = src_mod.split("::")[:-1]
    for seg in segs:
        if seg == "super":
            if not base:
                return None
            base.pop()
            continue
        if seg == "self" or seg == "*":
            continue
        base.append(seg)
    # Match longest prefix that corresponds to a real module file in this crate.
    for end in range(len(base), 0, -1):
        candidate = "::".join(base[:end])
        if candidate in known_mods:
            return candidate
    return None


def find_module_cycles(
    root: pathlib.Path,
    members: Iterable[str],
) -> dict[str, list[list[str]]]:
    """Find intra-crate module-level import cycles without cross-crate false positives."""
    results: dict[str, list[list[str]]] = {}
    for member in sorted(members):
        src_dir = root / member / "src"
        if not src_dir.is_dir():
            continue
        mod_files: dict[str, pathlib.Path] = {}
        for rs_path in sorted(src_dir.rglob("*.rs")):
            mod_name = _module_name_for_file(src_dir, rs_path)
            if mod_name is None:
                continue
            mod_files[mod_name] = rs_path

        known_mods = {m for m in mod_files if m}
        adj: dict[str, set[str]] = {m: set() for m in known_mods}
        for mod_name, rs_path in mod_files.items():
            if not mod_name:
                continue
            text = _strip_comments_and_cfg_test(rs_path.read_text(encoding="utf-8", errors="ignore"))
            for match in _USE_STMT_RE.finditer(text):
                anchor = match.group(1)
                raw_expr = match.group(2)
                for expanded in _expand_use_paths(raw_expr):
                    target = _resolve_target_module(mod_name, anchor, expanded, known_mods)
                    if target and target != mod_name:
                        adj[mod_name].add(target)

        cycles = _tarjan_cycles(known_mods, adj)
        if cycles:
            results[member] = cycles
    return results
