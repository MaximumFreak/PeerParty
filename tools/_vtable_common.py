"""Shared C++ vtable header parsing helpers for galaxy_vtables.py and steam_vtables.py."""

import re
from typing import Any


def strip_comments(text):
    """Strip C block comments and C++ line comments."""
    text = re.sub(r"/\*.*?\*/", " ", text, flags=re.S)
    return re.sub(r"//[^\n]*", "", text)


def class_body(text, name, extra_qual=None):
    """Return the brace-delimited body of `class [extra_qual] <name>`, or None."""
    qual = f"(?:{extra_qual}\\s+)?" if extra_qual else ""
    m = re.search(rf"\bclass\s+{qual}{re.escape(name)}\b[^;{{]*\{{", text)
    if not m:
        return None
    depth, i = 1, m.end()
    while depth and i < len(text):
        c = text[i]
        depth += c == "{"
        depth -= c == "}"
        i += 1
    if depth:
        return None
    return text[m.end() : i - 1]


def flatten_body(body):
    """Replace nested brace blocks (inline helpers) with ';' so only declarations remain."""
    flat, depth = [], 0
    for c in body:
        if c == "{":
            depth += 1
            continue
        if c == "}":
            depth -= 1
            flat.append(";")
            continue
        if depth == 0:
            flat.append(c)
    return "".join(flat)


def norm_params(params, strip_prefix=None):
    """Normalize a C++ parameter list into a tuple of canonical type strings."""
    if strip_prefix:
        params = re.sub(strip_prefix, "", params)
    parts, depth, cur = [], 0, ""
    for c in params:
        if c == "(":
            depth += 1
        elif c == ")":
            depth -= 1
        if c == "," and depth == 0:
            parts.append(cur)
            cur = ""
        else:
            cur += c
    parts.append(cur)
    types = []
    for p in parts:
        p = re.sub(r"=.*", "", p, flags=re.S).strip()
        if not p or p == "void":
            continue
        p = re.sub(r"\s*\b\w+$", "", p) if re.search(r"[\w\*&\]]\s+\w+$", p) else p
        types.append(re.sub(r"\s+", " ", p.replace("*", " * ").replace("&", " & ")).strip())
    return tuple(types)


def group_overloads(found):
    """Group overloads at the first declaration's slot in reverse declaration order (MSVC)."""
    order: list[Any] = []
    seen: dict[Any, list[Any]] = {}
    placed: set[Any] = set()
    for item in found:
        seen.setdefault(item[0], []).append(item)
    for item in found:
        name = item[0]
        if name in placed:
            continue
        placed.add(name)
        order.extend(reversed(seen[name]))
    return order


def intern_names(sequences):
    """Intern method names across sequences into a deduplicated pool and index dict."""
    pool: list[str] = []
    index: dict[str, int] = {}
    for names in sequences:
        for n in names:
            if n not in index:
                index[n] = len(pool)
                pool.append(n)
    assert len(pool) < 1 << 16
    return pool, index
