"""Crate-level DAG acyclicity and intra-crate module import cycle detection."""

from __future__ import annotations

import pathlib
import re
from collections.abc import Iterable

from .graph import WorkspaceGraph

_USE_STMT_RE = re.compile(r"\b(?:(?P<vis>pub(?:\([^)]*\))?)\s+)?use\s+(?P<path>[^;]+);")
_INLINE_CRATE_PATH_RE = re.compile(
    r"\b(crate)::([A-Za-z_][A-Za-z0-9_]*(?:::[A-Za-z_][A-Za-z0-9_]*)*)::"
)
_INLINE_REL_PATH_RE = re.compile(
    r"\b(super|self)::([A-Za-z_][A-Za-z0-9_]*(?:::[A-Za-z_][A-Za-z0-9_]*)*)::"
)
_PATH_ATTR_MOD_RE = re.compile(
    r"#\[\s*path\s*=(?P<lit>[^\]\n]+)\]"
    r"(?:\s*#\[[^\]]*\])*"
    r"\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+(?P<name>[A-Za-z_][A-Za-z0-9_]*)\s*;"
)
_RAW_STR_RE = re.compile(r'r(#*)"(.*)"\1', re.S)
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


def _skip_block_comment(line: str, i: int, block_depth: int) -> tuple[int, int]:
    """Advance `i` through a nested `/* ... */` block comment."""
    n = len(line)
    while i < n and block_depth > 0:
        c = line[i]
        if c == "/" and i + 1 < n and line[i + 1] == "*":
            block_depth += 1
            i += 2
        elif c == "*" and i + 1 < n and line[i + 1] == "/":
            block_depth -= 1
            i += 2
        else:
            i += 1
    return i, block_depth


def _raw_string_hashes(text: str, i: int) -> tuple[int, int] | None:
    """If a Rust raw string (`r`, `br`, `cr`) starts at `i`, return `(open_end, hashes)`."""
    n = len(text)
    ch = text[i]
    if i > 0 and (text[i - 1].isalnum() or text[i - 1] == "_"):
        return None
    if ch == "r":
        prefix_len = 1
    elif ch in ("b", "c") and i + 1 < n and text[i + 1] == "r":
        prefix_len = 2
    else:
        return None
    j = i + prefix_len
    while j < n and text[j] == "#":
        j += 1
    if j < n and text[j] == '"':
        return j + 1, j - (i + prefix_len)
    return None


def _skip_normal_string(line: str, j: int) -> tuple[int, bool]:
    """Advance through a Rust normal string body starting at `j`; return `(next_i, closed)`."""
    n = len(line)
    while j < n:
        c = line[j]
        if c == "\\":
            j += 2
            continue
        if c == '"':
            return j + 1, True
        j += 1
    return n, False


def _skip_rust_char_literal(line: str, i: int) -> int | None:
    """Skip a Rust char literal starting at `line[i]`, handling escapes like `'\\''`."""
    n = len(line)
    if i + 2 < n and line[i + 1] != "\\" and line[i + 2] == "'":
        return i + 3
    if i + 2 < n and line[i + 1] == "\\":
        # Advance past the escaped character so `'\''` does not close on the escaped quote.
        j = i + 3
        while j < n and j <= i + 12:
            if line[j] == "'":
                return j + 1
            j += 1
    return None


def _scan_rust_line_core(
    line: str,
    block_depth: int = 0,
    raw_hashes: int | None = None,
    in_string: bool = False,
    *,
    mask_literals: bool = True,
    collect_delims: bool = False,
) -> tuple[str, int, int, str, int, int | None, bool]:
    """Scan one Rust line, stripping comments and tracking block comments and raw strings.

    When ``mask_literals=True``, string/raw-string/char literals are replaced with spaces and
    unclosed normal strings carry ``in_string=True`` to the next line. When
    ``mask_literals=False``, literals are kept verbatim in the returned code string.
    """
    n = len(line)
    if (
        block_depth == 0
        and raw_hashes is None
        and not in_string
        and "/" not in line
        and '"' not in line
        and "'" not in line
    ):
        delims = "".join(ch for ch in line if ch in "()[]{};") if collect_delims else ""
        return line, line.count("{"), line.count("}"), delims, 0, None, False

    i = 0
    opens = 0
    closes = 0
    delim_chars: list[str] = []
    out: list[str] = []

    if mask_literals and in_string:
        end, closed = _skip_normal_string(line, 0)
        if not closed:
            return " " * n, 0, 0, "", 0, None, True
        out.append(" " * end)
        i = end
        in_string = False

    if raw_hashes is not None:
        end_tok = '"' + ("#" * raw_hashes)
        k = line.find(end_tok)
        if k == -1:
            if not mask_literals and line.endswith("\n"):
                return " " * (n - 1) + "\n", 0, 0, "", 0, raw_hashes, False
            return " " * n, 0, 0, "", 0, raw_hashes, False
        i = k + len(end_tok)
        out.append(" " * i)
        raw_hashes = None

    while i < n:
        ch = line[i]
        if block_depth > 0:
            start = i
            i, block_depth = _skip_block_comment(line, i, block_depth)
            out.append(" " * (i - start))
            continue
        if ch == "/" and i + 1 < n and line[i + 1] == "/":
            break
        if ch == "/" and i + 1 < n and line[i + 1] == "*":
            start = i
            i, block_depth = _skip_block_comment(line, i + 2, 1)
            out.append(" " * (i - start))
            continue
        raw = _raw_string_hashes(line, i)
        if raw is not None:
            content_start, hashes = raw
            end_tok = '"' + ("#" * hashes)
            k = line.find(end_tok, content_start)
            if k != -1:
                end = k + len(end_tok)
                out.append(" " * (end - i) if mask_literals else line[i:end])
                i = end
                continue
            out.append(" " * (n - i) if mask_literals else line[i:])
            raw_hashes = hashes
            break
        if ch == '"':
            end, closed = _skip_normal_string(line, i + 1)
            out.append(" " * (end - i) if mask_literals else line[i:end])
            if not closed and mask_literals:
                in_string = True
                break
            i = end
            continue
        if ch == "'":
            lit_end = _skip_rust_char_literal(line, i)
            if lit_end is not None:
                out.append(" " * (lit_end - i) if mask_literals else line[i:lit_end])
                i = lit_end
                continue
        if ch == "{":
            opens += 1
        elif ch == "}":
            closes += 1
        if collect_delims and ch in "()[]{};":
            delim_chars.append(ch)
        out.append(ch)
        i += 1
    return "".join(out), opens, closes, "".join(delim_chars), block_depth, raw_hashes, in_string


def _scan_rust_line_masked(
    line: str,
    block_depth: int = 0,
    raw_hashes: int | None = None,
    in_string: bool = False,
) -> tuple[str, int, int, int, int | None, bool]:
    """Strip comments and mask string/raw-string/char literal interiors with spaces."""
    code, opens, closes, _, block_depth, raw_hashes, in_string = _scan_rust_line_core(
        line,
        block_depth,
        raw_hashes,
        in_string,
        mask_literals=True,
        collect_delims=False,
    )
    return code, opens, closes, block_depth, raw_hashes, in_string


def _is_cfg_test_line(stripped: str) -> bool:
    """Return True when `stripped` starts with `#[cfg(...)]` gating on a standalone `test` predicate."""
    m = re.match(r"^#\[\s*cfg\s*\(", stripped)
    if m is None:
        return False
    depth = 1
    i = m.end()
    while i < len(stripped) and depth > 0:
        if stripped[i] == "(":
            depth += 1
        elif stripped[i] == ")":
            depth -= 1
        i += 1
    if depth != 0:
        return False
    inner = stripped[m.end() : i - 1].strip()
    if inner == "test":
        return True
    outer = re.fullmatch(r"(?:all|any)\s*\((.*)\)", inner, re.S)
    if outer is None:
        return False
    args = outer.group(1)
    # Split top-level comma-separated predicates so `not(test)` is never mistaken for `test`.
    d = 0
    start = 0
    for idx, ch in enumerate(args):
        if ch == "(":
            d += 1
        elif ch == ")":
            d -= 1
        elif ch == "," and d == 0:
            if args[start:idx].strip() == "test":
                return True
            start = idx + 1
    return args[start:].strip() == "test"


def _filter_non_test_lines(text: str) -> tuple[str, str]:
    """Strip comments, literals, and `#[cfg(test)]` blocks, returning `(masked, raw)`."""
    masked_lines: list[str] = []
    raw_lines: list[str] = []
    skip_cfg_test = False
    pending_cfg_test = False
    brace_depth = 0
    block_depth = 0
    raw_hashes: int | None = None
    in_string = False
    for raw_line in text.splitlines():
        line, opens, closes, block_depth, raw_hashes, in_string = _scan_rust_line_masked(
            raw_line, block_depth, raw_hashes, in_string
        )
        stripped = line.strip()
        if skip_cfg_test:
            brace_depth += opens - closes
            if brace_depth <= 0:
                skip_cfg_test = False
                brace_depth = 0
            continue
        if _is_cfg_test_line(stripped):
            if opens > 0 or closes > 0:
                brace_depth = opens - closes
                if brace_depth > 0:
                    skip_cfg_test = True
            elif not stripped.endswith(";"):
                pending_cfg_test = True
            continue
        if pending_cfg_test:
            if opens > 0 or closes > 0:
                brace_depth = opens - closes
                if brace_depth > 0:
                    skip_cfg_test = True
                pending_cfg_test = False
                continue
            if stripped.endswith(";") or (stripped and not stripped.startswith("#[")):
                pending_cfg_test = False
                continue
        if len(line) < len(raw_line):
            line += " " * (len(raw_line) - len(line))
        masked_lines.append(line)
        raw_lines.append(raw_line)
    return "\n".join(masked_lines), "\n".join(raw_lines)


def _strip_comments_and_cfg_test(text: str) -> str:
    """Strip line comments, nested block comments, literals, and inline `#[cfg(test)]` blocks."""
    return _filter_non_test_lines(text)[0]


def _unquote_rust_string(raw: str) -> str | None:
    """Extract the inner text of a normal or raw Rust string literal."""
    raw = raw.strip()
    if len(raw) >= 2 and raw[0] == '"' and raw[-1] == '"':
        return raw[1:-1]
    raw_match = _RAW_STR_RE.fullmatch(raw)
    if raw_match is not None:
        return raw_match.group(2)
    return None


def _extract_path_mod_decls_from_filtered(masked: str, raw: str) -> list[tuple[str, str]]:
    """Extract `(path_attr, mod_name)` pairs from pre-filtered `(masked, raw)` source text."""
    decls: list[tuple[str, str]] = []
    for match in _PATH_ATTR_MOD_RE.finditer(masked):
        raw_lit = raw[match.start("lit") : match.end("lit")]
        path_val = _unquote_rust_string(raw_lit)
        if path_val:
            decls.append((path_val, match.group("name")))
    return decls


def _extract_path_mod_decls(text: str) -> list[tuple[str, str]]:
    """Return `(path_attr, mod_name)` pairs for non-test `#[path = "..."] mod name;` items."""
    masked, raw = _filter_non_test_lines(text)
    return _extract_path_mod_decls_from_filtered(masked, raw)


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
    """Resolve a `crate::...`, `super::...`, or `self::...` import to the longest matching
    intra-crate module."""
    segs = [s.strip() for s in use_path.split("::") if s.strip()]
    if not segs:
        return None
    if anchor == "crate":
        base: list[str] = []
    elif anchor == "self":
        base = src_mod.split("::") if src_mod else []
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


def _resolve_module_map(
    default_file_mods: dict[pathlib.Path, str],
    raw_texts: dict[pathlib.Path, str],
    filtered_texts: dict[pathlib.Path, tuple[str, str]] | None = None,
) -> dict[pathlib.Path, str]:
    """Apply `#[path = "..."] mod name;` declarations to map files to true module paths."""
    file_to_mod = dict(default_file_mods)
    decls_cache: dict[pathlib.Path, list[tuple[str, str]]] = {}
    remapped: set[pathlib.Path] = set()
    queue: list[pathlib.Path] = [
        p for p, _ in sorted(file_to_mod.items(), key=lambda kv: (kv[1].count("::"), kv[1]))
    ]
    visited: set[tuple[pathlib.Path, str, str, str]] = set()
    idx = 0
    while idx < len(queue):
        decl_path = queue[idx]
        idx += 1
        decl_mod = file_to_mod.get(decl_path)
        if decl_mod is None:
            continue
        decls = decls_cache.get(decl_path)
        if decls is None:
            if filtered_texts is not None and decl_path in filtered_texts:
                masked, raw = filtered_texts[decl_path]
                decls = _extract_path_mod_decls_from_filtered(masked, raw)
            else:
                decls = _extract_path_mod_decls(raw_texts[decl_path])
            decls_cache[decl_path] = decls
        for path_attr, child_name in decls:
            if child_name == "tests" or child_name.endswith("_tests"):
                continue
            key = (decl_path, decl_mod, path_attr, child_name)
            if key in visited:
                continue
            visited.add(key)
            target = (decl_path.parent / path_attr).resolve()
            if target not in raw_texts or target == decl_path:
                continue
            child_mod = f"{decl_mod}::{child_name}" if decl_mod else child_name
            if child_mod.count("::") > 32:
                continue
            if target not in remapped or file_to_mod.get(target) != child_mod:
                file_to_mod[target] = child_mod
                remapped.add(target)
                queue.append(target)
    return file_to_mod


def find_module_cycles(
    root: pathlib.Path,
    members: Iterable[str],
    *,
    include_inline_relative: bool = True,
    include_parent_child: bool = False,
) -> dict[str, list[list[str]]]:
    """Find intra-crate module-level import cycles without cross-crate false positives.

    When ``include_inline_relative=True`` (the default, matching CI hygiene checks),
    inline ``super::...::`` and ``self::...::`` paths outside ``use`` statements are
    also scanned. Pass ``include_inline_relative=False`` to scan only ``use`` statements
    and inline ``crate::`` paths.

    When ``include_parent_child=True``, downward parent-to-child imports (including
    ``pub(crate) use`` / ``pub(super) use`` and private ``use child::`` / ``use self::child::``)
    are also included as edges; pure ``pub use`` facade re-exports remain skipped.
    """
    results: dict[str, list[list[str]]] = {}
    for member in sorted(members):
        src_dir = root / member / "src"
        if not src_dir.is_dir():
            continue
        default_file_mods: dict[pathlib.Path, str] = {}
        raw_texts: dict[pathlib.Path, str] = {}
        filtered_texts: dict[pathlib.Path, tuple[str, str]] = {}
        for rs_path in sorted(src_dir.rglob("*.rs")):
            mod_name = _module_name_for_file(src_dir, rs_path)
            if mod_name is None:
                continue
            resolved = rs_path.resolve()
            raw = rs_path.read_text(encoding="utf-8", errors="ignore")
            default_file_mods[resolved] = mod_name
            raw_texts[resolved] = raw
            filtered_texts[resolved] = _filter_non_test_lines(raw)

        file_to_mod = _resolve_module_map(default_file_mods, raw_texts, filtered_texts)
        mod_files: dict[str, pathlib.Path] = {m: p for p, m in file_to_mod.items()}

        known_mods = set(mod_files)
        adj: dict[str, set[str]] = {m: set() for m in known_mods}
        for mod_name, rs_path in mod_files.items():
            text = filtered_texts[rs_path][0]
            for match in _USE_STMT_RE.finditer(text):
                vis = match.group("vis")
                is_pub_facade = vis == "pub"
                is_any_reexport = vis is not None
                raw_expr = match.group("path").strip()
                if raw_expr.startswith("crate::"):
                    anchor = "crate"
                    rest = raw_expr[len("crate::") :]
                elif raw_expr.startswith("super::"):
                    anchor = "super"
                    rest = raw_expr[len("super::") :]
                elif raw_expr.startswith("self::"):
                    if include_parent_child:
                        if is_pub_facade:
                            continue
                    elif is_any_reexport:
                        continue
                    anchor = "self"
                    rest = raw_expr[len("self::") :]
                else:
                    if include_parent_child:
                        if is_pub_facade:
                            continue
                    elif is_any_reexport:
                        continue
                    anchor = "self"
                    rest = raw_expr
                for expanded in _expand_use_paths(rest):
                    if anchor == "self" and not raw_expr.startswith("self::"):
                        first_seg = expanded.split("::", 1)[0].strip()
                        child_mod = f"{mod_name}::{first_seg}" if mod_name else first_seg
                        if child_mod not in known_mods:
                            continue
                    target = _resolve_target_module(mod_name, anchor, expanded, known_mods)
                    if not target or target == mod_name:
                        continue
                    if not include_parent_child and mod_name and target.startswith(f"{mod_name}::"):
                        continue
                    adj[mod_name].add(target)
            inline_text = _USE_STMT_RE.sub(lambda m: " " * len(m.group(0)), text)
            inline_patterns = (
                (_INLINE_CRATE_PATH_RE, _INLINE_REL_PATH_RE)
                if include_inline_relative
                else (_INLINE_CRATE_PATH_RE,)
            )
            for pattern in inline_patterns:
                for match in pattern.finditer(inline_text):
                    anchor = match.group(1)
                    target = _resolve_target_module(mod_name, anchor, match.group(2), known_mods)
                    if not target or target == mod_name:
                        continue
                    if not include_parent_child and mod_name and target.startswith(f"{mod_name}::"):
                        continue
                    adj[mod_name].add(target)

        cycles = _tarjan_cycles(known_mods, adj)
        if cycles:
            results[member] = cycles
    return results
