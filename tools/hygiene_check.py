#!/usr/bin/env python3
"""Repository hygiene checks for PeerParty (run in CI and locally)."""

from __future__ import annotations

import argparse
import json
import pathlib
import re
import subprocess
import sys
import tomllib
from typing import Iterator

ROOT_DEFAULT = pathlib.Path(__file__).resolve().parent.parent
FILE_SIZE_BASELINE_REL = "tools/file_size_baseline.json"
UNSAFE_SAFETY_BASELINE_REL = "tools/unsafe_safety_baseline.json"
FN_SIZE_BASELINE_REL = "tools/fn_size_baseline.json"
DEFAULT_MAX_FILE_LINES = 1000
DEFAULT_MAX_FN_LINES = 250
HEADROOM_SLACK = 25
ROOT_DOC_FILES = ("AGENTS.md", "README.md", "LEGAL.md", "SECURITY.md")
DOC_PATH_EXT_RE = r"\.(?:rs|py|ps1|json|txt|glsl|vert|frag)"
UNSAFE_BLOCK_RE = re.compile(r"\bunsafe\s*\{")
FN_START_RE = re.compile(
    r'^\s*(?:pub(?:\([^)]*\))?\s+)?(?:default\s+)?(?:const\s+)?(?:async\s+)?(?:unsafe\s+)?(?:extern\s+"[^"]+"\s+)?fn\s+([A-Za-z_][A-Za-z0-9_]*)\b'
)

REQUIRED_FILES = (
    "LICENSE",
    "LEGAL.md",
    "README.md",
    "SECURITY.md",
    "AGENTS.md",
    "THIRD-PARTY-NOTICES.md",
    "hook_photon/src/photon/LICENSE-Luxon",
    "vendor/retour/LICENSE",
)

BANNED_EXTENSIONS = frozenset({
    ".exe", ".dll", ".pdb", ".lib", ".exp", ".sys", ".bin", ".dat", ".pak",
    ".zip", ".7z", ".rar", ".tar", ".gz", ".cab", ".msi", ".so", ".dylib",
    ".obj", ".o", ".a",
})

FFI_ALLOWLIST = frozenset({
    ("hook/src/lib.rs", "DllMain"),
    ("hook/src/curl/mod.rs", "setopt"),
    ("hook/src/curl/mod.rs", "read_wrap"),
    ("hook/src/curl/mod.rs", "write_wrap"),
    ("hook/src/curl/mod.rs", "reset"),
    ("hook/src/curl/mod.rs", "cleanup"),
    ("hook/src/sys/swap.rs", "chained_get_proc"),
    ("hook_rt/src/sys/hook/mod.rs", "on_enter"),
})

ENV_ALLOWLIST = frozenset({"protocol/src/env.rs"})

TEST_MOD_RE = re.compile(r"(?m)^\s*#\[cfg\(test\)\]\s*(?:#\[[^\]]*\]\s*)*mod\s+\w+")
FFI_FN_PREFIX_RE = re.compile(
    r"ffi_fn!\s*\{\s*(?:on_panic\s*=\s*[^;]+;\s*)?(?://[^\n]*\n\s*|#\[[^\]]*\]\s*)*\Z"
)
CFG_TEST_RE = re.compile(r"^\s*#\[cfg\((?:test|all\(test\b[^)]*\))\)\]")
BLOCK_KW_RE = re.compile(r"\b(?:mod|fn|struct|enum|trait|impl|if|match|for|while|loop)\b")
BRITTLE_UNWRAP_RE = re.compile(
    r"\.(?:get\s*\([^)\s][^)]*\)|(?:get_mut|remove|take|pop|as_mut|as_ref|min|max|first|last|get_key_value)\s*\([^)]*\))\s*\.unwrap\s*\("
)
RAW_DETOUR_RE = re.compile(r"OnceLock\s*<\s*GenericDetour|\b(?:RawDetour|static_detour)\b")
TRACED_GROUP_RE = re.compile(r"\btraced::\{[^{}]*\}")
UNTRACED_MUTEX_RE = re.compile(
    r"(?:\bstd::sync|peerparty_(?:core|base)::sync|\bsync)::(?:Mutex\b|\{[^{}]*(?<!traced::)\bMutex\b)"
)
ENV_LIT_RE = re.compile(r'(?<!\benv!\()(?<!\boption_env!\()"PEERPARTY_[A-Z0-9_]+"')
CI_IMAGE_TAG_RE = re.compile(r'ghcr\.io/maximumfreak/peerparty-ci-linux:([^\s"\']+)')


def _scan_code_line(line: str) -> tuple[str, int, int]:
    """Strip line comments outside literals and count `{`/`}` outside string/char literals."""
    n = len(line)
    i = 0
    opens = 0
    closes = 0
    code_end = n
    while i < n:
        ch = line[i]
        # Line comment outside literals.
        if ch == "/" and i + 1 < n and line[i + 1] == "/":
            code_end = i
            break
        # Raw string literal: r"..." or r#"..."# (single-line handling).
        if ch == "r" and (i == 0 or not (line[i - 1].isalnum() or line[i - 1] == "_")):
            j = i + 1
            while j < n and line[j] == "#":
                j += 1
            if j < n and line[j] == '"':
                hashes = j - (i + 1)
                end_tok = '"' + ("#" * hashes)
                k = line.find(end_tok, j + 1)
                if k != -1:
                    i = k + len(end_tok)
                    continue
                # Unclosed raw string runs to end of line.
                break
        # Byte/normal string literal.
        if ch == '"':
            i += 1
            while i < n:
                if line[i] == "\\" and i + 1 < n:
                    i += 2
                    continue
                if line[i] == '"':
                    i += 1
                    break
                i += 1
            continue
        # Char literal (avoid swallowing Rust lifetimes like `'a` or `'static`).
        if ch == "'":
            if i + 2 < n and line[i + 1] == "\\":
                end_q = line.find("'", i + 3)
                if end_q != -1 and end_q - i <= 10:
                    i = end_q + 1
                    continue
            elif i + 2 < n and line[i + 2] == "'":
                i += 3
                continue
        if ch == "{":
            opens += 1
        elif ch == "}":
            closes += 1
        i += 1
    return line[:code_end], opens, closes


def iter_prod_lines(path: pathlib.Path) -> Iterator[tuple[int, str, str]]:
    """Yield (line_no, raw_line, code_without_line_comment) outside #[cfg(test)] items."""
    lines = path.read_text(encoding="utf-8").splitlines()
    if any(l.strip().startswith("#![cfg(test)]") for l in lines[:20]):
        return
    in_test_item = False
    test_brace_depth = 0
    test_paren_depth = 0
    seen_test_brace = False
    has_block_kw = False
    for i, line in enumerate(lines, 1):
        code, line_opens, line_closes = _scan_code_line(line)
        delims = _scan_fn_delims(line)
        if not in_test_item:
            m = CFG_TEST_RE.match(code)
            if m:
                in_test_item = True
                test_brace_depth = 0
                test_paren_depth = 0
                seen_test_brace = False
                has_block_kw = False
                after = code[m.end():]
                after_delims = _scan_fn_delims(after)
                if BLOCK_KW_RE.search(after):
                    has_block_kw = True
                for ch in after_delims:
                    if ch in "([":
                        test_paren_depth += 1
                    elif ch in ")]":
                        test_paren_depth = max(0, test_paren_depth - 1)
                _, opens, closes = _scan_code_line(after)
                if opens > 0:
                    seen_test_brace = True
                    test_brace_depth += opens - closes
                    if test_brace_depth <= 0:
                        in_test_item = False
                elif ";" in after_delims and test_paren_depth == 0:
                    in_test_item = False
                elif (
                    not has_block_kw
                    and test_paren_depth == 0
                    and after.rstrip().endswith(",")
                ):
                    in_test_item = False
                continue
        else:
            if not seen_test_brace and BLOCK_KW_RE.search(code):
                has_block_kw = True
            for ch in delims:
                if ch in "([":
                    test_paren_depth += 1
                elif ch in ")]":
                    test_paren_depth = max(0, test_paren_depth - 1)
            if line_opens > 0:
                seen_test_brace = True
            test_brace_depth += line_opens - line_closes
            if seen_test_brace and test_brace_depth <= 0:
                in_test_item = False
            elif not seen_test_brace and test_paren_depth == 0 and ";" in delims:
                in_test_item = False
            elif (
                not seen_test_brace
                and not has_block_kw
                and test_paren_depth == 0
                and code.rstrip().endswith(",")
            ):
                in_test_item = False
            continue
        yield i, line, code


def check_bare_ffi(
    root: pathlib.Path,
    hook_src_dirs: list[str],
    vk_src_dirs: list[str],
    *,
    ffi_allowlist: frozenset[tuple[str, str]] = FFI_ALLOWLIST,
) -> list[str]:
    """Find production extern FFI entry points outside ffi_fn! (including below #[cfg(test)])."""
    bare_ffi: list[str] = []
    for src_rel in [*hook_src_dirs, *vk_src_dirs]:
        is_vk = src_rel == "vk_layer/src"
        pat = (
            r'(?m)^[ \t]*(?:pub(?:\([^)]*\))?\s+)?(?:unsafe\s+)?extern\s+"[^"]+"\s+fn\s+(\w+)'
            if is_vk
            else r'(?m)^(?:pub(?:\([^)]*\))?\s+)?(?:unsafe\s+)?extern\s+"[^"]+"\s+fn\s+(\w+)'
        )
        src_dir = root / src_rel
        if not src_dir.is_dir():
            continue
        for f in sorted(src_dir.rglob("*.rs")):
            if "test" in f.name:
                continue
            raw_lines = f.read_text(encoding="utf-8").splitlines()
            prod_lines = [""] * len(raw_lines)
            for line_no, raw_line, _ in iter_prod_lines(f):
                prod_lines[line_no - 1] = raw_line
            prod = "\n".join(prod_lines)
            rel = f.relative_to(root).as_posix()
            for m in re.finditer(pat, prod):
                if (rel, m.group(1)) in ffi_allowlist:
                    continue
                if is_vk and FFI_FN_PREFIX_RE.search(prod[:m.start()]):
                    continue
                snip = prod[m.end():m.end() + 300]
                semi, brace = snip.find(";"), snip.find("{")
                if brace != -1 and (semi == -1 or brace < semi):
                    ln = prod[:m.start()].count("\n") + 1
                    bare_ffi.append(f"{rel}:{ln} {m.group(1)}")
    return bare_ffi


def check_doc_paths(root: pathlib.Path, members: list[str]) -> list[str]:
    """Verify repo-relative file, directory, and extensionless paths in Markdown docs exist."""
    known_prefixes = set(members) | {"tools", "tests", "vendor"}
    prefixes = sorted(known_prefixes, key=len, reverse=True)
    alt = "|".join(re.escape(p) for p in prefixes)
    path_re = re.compile(rf"(?<![A-Za-z0-9_./\\-])(?:{alt})[\\/][A-Za-z0-9_./\\-]+{DOC_PATH_EXT_RE}")
    backtick_re = re.compile(r"`([A-Za-z0-9_./\\-]+/[A-Za-z0-9_./\\-]*)`")

    doc_files: list[pathlib.Path] = []
    for name in ROOT_DOC_FILES:
        p = root / name
        if p.is_file():
            doc_files.append(p)
    for member in sorted(members):
        p = root / member / "AGENTS.md"
        if p.is_file():
            doc_files.append(p)
    docs_dir = root / "docs"
    if docs_dir.is_dir():
        doc_files.extend(sorted(docs_dir.rglob("*.md")))

    errors: list[str] = []
    for doc in doc_files:
        rel_doc = doc.relative_to(root).as_posix()
        for ln, line in enumerate(doc.read_text(encoding="utf-8").splitlines(), 1):
            seen: set[str] = set()
            for m in path_re.finditer(line):
                target = m.group(0).replace("\\", "/")
                if target in seen:
                    continue
                seen.add(target)
                if not (root / target).exists():
                    errors.append(f"{rel_doc}:{ln}: broken path `{target}`")
            for m in backtick_re.finditer(line):
                raw = m.group(1).replace("\\", "/")
                if any(tok in raw for tok in ("*", "<", ">", "...")) or raw.startswith("/"):
                    continue
                target = raw.rstrip("/")
                if not target or target in seen or ".." in target.split("/"):
                    continue
                top = target.split("/", 1)[0]
                if top not in known_prefixes and top != "launcher" and not top.startswith("launcher_"):
                    continue
                seen.add(target)
                if not (root / target).exists():
                    errors.append(f"{rel_doc}:{ln}: broken path `{raw}`")
    return errors


CROSS_CRATE_REACH_RE = re.compile(r'(?:#\[path\s*=\s*"([^"]+)"\]|\binclude_(?:str|bytes)!\s*\(\s*"([^"]+)"\s*\))')


def check_cross_crate_reaches(root: pathlib.Path, members: list[str]) -> list[str]:
    """Reject `#[path = ...]` or `include_str!/include_bytes!` reaching into another crate."""
    root_resolved = root.resolve()
    member_dirs = {m: (root_resolved / m).resolve() for m in members}
    errors: list[str] = []
    for member in sorted(members):
        mdir = member_dirs[member]
        rs_files: list[pathlib.Path] = []
        build_rs = mdir / "build.rs"
        if build_rs.is_file():
            rs_files.append(build_rs)
        for sub in ("src", "build_support"):
            sub_dir = mdir / sub
            if sub_dir.is_dir():
                rs_files.extend(sorted(sub_dir.rglob("*.rs")))
        for f in rs_files:
            rel = f.relative_to(root_resolved).as_posix()
            for ln, line in enumerate(f.read_text(encoding="utf-8").splitlines(), 1):
                code = line.split("//", 1)[0]
                for m in CROSS_CRATE_REACH_RE.finditer(code):
                    target = m.group(1) or m.group(2)
                    if ".." not in target:
                        continue
                    try:
                        resolved = (f.parent / target).resolve()
                    except OSError:
                        continue
                    for other, odir in member_dirs.items():
                        if other == member:
                            continue
                        try:
                            resolved.relative_to(odir)
                        except ValueError:
                            continue
                        errors.append(
                            f"{rel}:{ln}: cross-crate path reach into `{other}` (`{target}`)"
                        )
                        break
    return errors


def check_empty_src_dirs(root: pathlib.Path, members: list[str]) -> list[str]:
    """Report empty subdirectories left inside any workspace member's src/ tree."""
    empties: list[str] = []
    for member in sorted(members):
        src = root / member / "src"
        if not src.is_dir():
            continue
        for d in sorted(p for p in src.rglob("*") if p.is_dir()):
            if not any(d.iterdir()):
                empties.append(d.relative_to(root).as_posix())
    return empties


def check_file_sizes(
    root: pathlib.Path,
    members: list[str],
    *,
    max_lines: int = DEFAULT_MAX_FILE_LINES,
    headroom_slack: int = HEADROOM_SLACK,
    baseline_path: pathlib.Path | None = None,
) -> list[str]:
    """Ratchet oversized `.rs` files under `<member>/src` against `file_size_baseline.json`."""
    bp = baseline_path if baseline_path is not None else (root / FILE_SIZE_BASELINE_REL)
    if not bp.is_file():
        return []
    baseline = json.loads(bp.read_text(encoding="utf-8"))
    if not isinstance(baseline, dict):
        return [f"{bp.as_posix()}: expected JSON object mapping path -> max_lines"]

    errors: list[str] = []
    actual: dict[str, int] = {}
    for member in sorted(members):
        src = root / member / "src"
        if not src.is_dir():
            continue
        for f in sorted(src.rglob("*.rs")):
            rel = f.relative_to(root).as_posix()
            count = len(f.read_text(encoding="utf-8").splitlines())
            actual[rel] = count
            if count > max_lines:
                if rel not in baseline:
                    errors.append(
                        f"{rel}: {count} lines exceeds {max_lines} (not in {FILE_SIZE_BASELINE_REL})"
                    )
                elif count > int(baseline[rel]):
                    errors.append(
                        f"{rel}: {count} lines grew past baseline ceiling {baseline[rel]}"
                    )

    for rel, limit in sorted(baseline.items()):
        if rel not in actual:
            errors.append(f"{FILE_SIZE_BASELINE_REL}: stale entry `{rel}` (file missing)")
        elif actual[rel] <= max_lines:
            errors.append(
                f"{FILE_SIZE_BASELINE_REL}: stale entry `{rel}` ({actual[rel]} <= {max_lines}; remove it)"
            )
        elif not isinstance(limit, int) or limit <= max_lines:
            errors.append(f"{FILE_SIZE_BASELINE_REL}: invalid ceiling for `{rel}`: {limit!r}")
        elif limit - actual[rel] > headroom_slack:
            errors.append(
                f"{FILE_SIZE_BASELINE_REL}: stale headroom for `{rel}` "
                f"(actual={actual[rel]}, ceiling={limit}; run `python tools/hygiene_check.py --tighten-baseline`)"
            )
    return errors


def tighten_file_size_baseline(
    root: pathlib.Path,
    members: list[str],
    *,
    max_lines: int = DEFAULT_MAX_FILE_LINES,
    baseline_path: pathlib.Path | None = None,
) -> int:
    """Rewrite `file_size_baseline.json` with exact current line counts for files > `max_lines`."""
    bp = baseline_path if baseline_path is not None else (root / FILE_SIZE_BASELINE_REL)
    tightened: dict[str, int] = {}
    for member in sorted(members):
        src = root / member / "src"
        if not src.is_dir():
            continue
        for f in sorted(src.rglob("*.rs")):
            rel = f.relative_to(root).as_posix()
            count = len(f.read_text(encoding="utf-8").splitlines())
            if count > max_lines:
                tightened[rel] = count
    bp.parent.mkdir(parents=True, exist_ok=True)
    bp.write_text(json.dumps(tightened, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    return len(tightened)


def count_undocumented_unsafe(path: pathlib.Path, *, rel: str | None = None) -> int:
    """Count production `unsafe {` blocks lacking a nearby `SAFETY:` comment."""
    rel_posix = rel if rel is not None else path.as_posix()
    if "test" in path.name or "/tests/" in rel_posix or path.name == "loopback.rs":
        return 0
    lines = path.read_text(encoding="utf-8").splitlines()
    count = 0
    for line_no, _raw, code in iter_prod_lines(path):
        if UNSAFE_BLOCK_RE.search(code):
            lo = max(0, line_no - 5)
            hi = min(len(lines), line_no + 1)
            if not any("SAFETY:" in lines[idx] for idx in range(lo, hi)):
                count += 1
    return count


def check_unsafe_safety(
    root: pathlib.Path,
    members: list[str],
    *,
    headroom_slack: int = HEADROOM_SLACK,
    baseline_path: pathlib.Path | None = None,
) -> list[str]:
    """Ratchet undocumented production `unsafe {` blocks against `unsafe_safety_baseline.json`."""
    bp = baseline_path if baseline_path is not None else (root / UNSAFE_SAFETY_BASELINE_REL)
    if not bp.is_file():
        return []
    baseline = json.loads(bp.read_text(encoding="utf-8"))
    if not isinstance(baseline, dict):
        return [f"{bp.as_posix()}: expected JSON object mapping path -> max_undocumented"]

    errors: list[str] = []
    actual: dict[str, int] = {}
    for member in sorted(members):
        src = root / member / "src"
        if not src.is_dir():
            continue
        for f in sorted(src.rglob("*.rs")):
            rel = f.relative_to(root).as_posix()
            count = count_undocumented_unsafe(f, rel=rel)
            actual[rel] = count
            if count > 0:
                if rel not in baseline:
                    errors.append(
                        f"{rel}: {count} undocumented unsafe block(s) "
                        f"(not in {UNSAFE_SAFETY_BASELINE_REL})"
                    )
                elif count > int(baseline[rel]):
                    errors.append(
                        f"{rel}: {count} undocumented unsafe block(s) grew past baseline ceiling "
                        f"{baseline[rel]}"
                    )

    for rel, limit in sorted(baseline.items()):
        if rel not in actual:
            errors.append(f"{UNSAFE_SAFETY_BASELINE_REL}: stale entry `{rel}` (file missing)")
        elif actual[rel] == 0:
            errors.append(
                f"{UNSAFE_SAFETY_BASELINE_REL}: stale entry `{rel}` (0 undocumented; remove it)"
            )
        elif not isinstance(limit, int) or limit <= 0:
            errors.append(
                f"{UNSAFE_SAFETY_BASELINE_REL}: invalid ceiling for `{rel}`: {limit!r}"
            )
        elif limit - actual[rel] > headroom_slack:
            errors.append(
                f"{UNSAFE_SAFETY_BASELINE_REL}: stale headroom for `{rel}` "
                f"(actual={actual[rel]}, ceiling={limit}; run `python tools/hygiene_check.py --tighten-baseline`)"
            )
    return errors


def tighten_unsafe_safety_baseline(
    root: pathlib.Path,
    members: list[str],
    *,
    baseline_path: pathlib.Path | None = None,
) -> int:
    """Rewrite `unsafe_safety_baseline.json` with exact undocumented `unsafe {` counts."""
    bp = baseline_path if baseline_path is not None else (root / UNSAFE_SAFETY_BASELINE_REL)
    tightened: dict[str, int] = {}
    for member in sorted(members):
        src = root / member / "src"
        if not src.is_dir():
            continue
        for f in sorted(src.rglob("*.rs")):
            rel = f.relative_to(root).as_posix()
            count = count_undocumented_unsafe(f, rel=rel)
            if count > 0:
                tightened[rel] = count
    bp.parent.mkdir(parents=True, exist_ok=True)
    bp.write_text(json.dumps(tightened, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    return len(tightened)


def _scan_fn_delims(line: str) -> str:
    """Return `()[]{};` tokens outside line comments and string/char/raw-string literals."""
    n = len(line)
    i = 0
    out: list[str] = []
    while i < n:
        ch = line[i]
        if ch == "/" and i + 1 < n and line[i + 1] == "/":
            break
        if ch == "r" and (i == 0 or not (line[i - 1].isalnum() or line[i - 1] == "_")):
            j = i + 1
            while j < n and line[j] == "#":
                j += 1
            if j < n and line[j] == '"':
                hashes = j - (i + 1)
                end_tok = '"' + ("#" * hashes)
                k = line.find(end_tok, j + 1)
                if k != -1:
                    i = k + len(end_tok)
                    continue
                break
        if ch == '"':
            i += 1
            while i < n:
                if line[i] == "\\" and i + 1 < n:
                    i += 2
                    continue
                if line[i] == '"':
                    i += 1
                    break
                i += 1
            continue
        if ch == "'":
            if i + 2 < n and line[i + 1] == "\\":
                end_q = line.find("'", i + 3)
                if end_q != -1 and end_q - i <= 10:
                    i = end_q + 1
                    continue
            elif i + 2 < n and line[i + 2] == "'":
                i += 3
                continue
        if ch in "()[]{};":
            out.append(ch)
        i += 1
    return "".join(out)


def scan_long_fns(
    path: pathlib.Path,
    *,
    rel: str | None = None,
    max_lines: int = DEFAULT_MAX_FN_LINES,
) -> dict[str, int]:
    """Return `{rel::fn_name: max_line_span}` for production functions exceeding `max_lines`."""
    rel_posix = rel if rel is not None else path.as_posix()
    if "test" in path.name or "/tests/" in rel_posix or path.name == "loopback.rs":
        return {}
    depth = 0
    pending: list[object] | None = None  # [name, start_line, paren_depth]
    active: list[list[object]] = []  # [name, start_line, outer_depth]
    results: dict[str, int] = {}
    for line_no, raw, code in iter_prod_lines(path):
        if pending is None:
            m = FN_START_RE.match(code)
            if m:
                pending = [m.group(1), line_no, 0]
        delims = _scan_fn_delims(raw)
        for ch in delims:
            if pending is not None:
                pdepth = int(pending[2])  # type: ignore[arg-type]
                if ch in "([":
                    pending[2] = pdepth + 1
                elif ch in ")]":
                    pending[2] = max(0, pdepth - 1)
                elif pdepth == 0 and ch == "{":
                    active.append([pending[0], pending[1], depth])
                    pending = None
                    depth += 1
                    continue
                elif pdepth == 0 and ch == ";":
                    pending = None
                    continue
            if ch == "{":
                depth += 1
            elif ch == "}":
                depth -= 1
                while active and depth <= int(active[-1][2]):  # type: ignore[arg-type]
                    name, start_line, _ = active.pop()
                    length = line_no - int(start_line) + 1  # type: ignore[arg-type]
                    if length > max_lines:
                        key = f"{rel_posix}::{name}"
                        if length > results.get(key, 0):
                            results[key] = length
    return results


def check_fn_sizes(
    root: pathlib.Path,
    members: list[str],
    *,
    max_lines: int = DEFAULT_MAX_FN_LINES,
    headroom_slack: int = HEADROOM_SLACK,
    baseline_path: pathlib.Path | None = None,
) -> list[str]:
    """Ratchet oversized production functions against `fn_size_baseline.json`."""
    bp = baseline_path if baseline_path is not None else (root / FN_SIZE_BASELINE_REL)
    if not bp.is_file():
        return []
    baseline = json.loads(bp.read_text(encoding="utf-8"))
    if not isinstance(baseline, dict):
        return [f"{bp.as_posix()}: expected JSON object mapping path::fn -> max_lines"]

    errors: list[str] = []
    actual: dict[str, int] = {}
    for member in sorted(members):
        src = root / member / "src"
        if not src.is_dir():
            continue
        for f in sorted(src.rglob("*.rs")):
            rel = f.relative_to(root).as_posix()
            for key, length in scan_long_fns(f, rel=rel, max_lines=max_lines).items():
                actual[key] = length
                if key not in baseline:
                    errors.append(
                        f"{key}: {length} lines exceeds {max_lines} "
                        f"(not in {FN_SIZE_BASELINE_REL})"
                    )
                elif length > int(baseline[key]):
                    errors.append(
                        f"{key}: {length} lines grew past baseline ceiling {baseline[key]}"
                    )

    for key, limit in sorted(baseline.items()):
        if key not in actual:
            errors.append(
                f"{FN_SIZE_BASELINE_REL}: stale entry `{key}` (missing or <= {max_lines}; remove it)"
            )
        elif not isinstance(limit, int) or limit <= max_lines:
            errors.append(f"{FN_SIZE_BASELINE_REL}: invalid ceiling for `{key}`: {limit!r}")
        elif limit - actual[key] > headroom_slack:
            errors.append(
                f"{FN_SIZE_BASELINE_REL}: stale headroom for `{key}` "
                f"(actual={actual[key]}, ceiling={limit}; run `python tools/hygiene_check.py --tighten-baseline`)"
            )
    return errors


def tighten_fn_size_baseline(
    root: pathlib.Path,
    members: list[str],
    *,
    max_lines: int = DEFAULT_MAX_FN_LINES,
    baseline_path: pathlib.Path | None = None,
) -> int:
    """Rewrite `fn_size_baseline.json` with exact spans for prod functions > `max_lines`."""
    bp = baseline_path if baseline_path is not None else (root / FN_SIZE_BASELINE_REL)
    tightened: dict[str, int] = {}
    for member in sorted(members):
        src = root / member / "src"
        if not src.is_dir():
            continue
        for f in sorted(src.rglob("*.rs")):
            rel = f.relative_to(root).as_posix()
            tightened.update(scan_long_fns(f, rel=rel, max_lines=max_lines))
    bp.parent.mkdir(parents=True, exist_ok=True)
    bp.write_text(json.dumps(tightened, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    return len(tightened)


def check_ci_image_tags(root: pathlib.Path) -> list[str]:
    """Verify hardcoded peerparty-ci-linux:<tag> references match rust-toolchain.toml."""
    toolchain = root / "rust-toolchain.toml"
    if not toolchain.is_file():
        return ["Missing rust-toolchain.toml"]
    data = tomllib.loads(toolchain.read_text(encoding="utf-8"))
    channel = data.get("toolchain", {}).get("channel", "")
    if not channel:
        return ["rust-toolchain.toml: missing [toolchain].channel"]

    workflows_dir = root / ".github" / "workflows"
    if not workflows_dir.is_dir():
        return []

    errors: list[str] = []
    for wf in sorted(workflows_dir.glob("*.yml")):
        rel = wf.relative_to(root).as_posix()
        for ln, line in enumerate(wf.read_text(encoding="utf-8").splitlines(), 1):
            for m in CI_IMAGE_TAG_RE.finditer(line):
                tag = m.group(1)
                if tag == "latest" or "${{" in tag:
                    continue
                if tag != channel:
                    errors.append(
                        f"{rel}:{ln} pins peerparty-ci-linux:{tag}, expected {channel} (from rust-toolchain.toml)"
                    )
    return errors


def check_architecture_map(root: pathlib.Path) -> list[str]:
    """Verify docs/architecture-map.md matches workspace_graph.render_architecture_map()."""
    tools_dir = str(pathlib.Path(__file__).resolve().parent)
    if tools_dir not in sys.path:
        sys.path.insert(0, tools_dir)
    import workspace_graph as wg

    map_path = root / wg.ARCHITECTURE_MAP_REL
    if not map_path.is_file():
        return [
            f"Missing {wg.ARCHITECTURE_MAP_REL}; run `python tools/workspace_graph.py map --write`"
        ]
    expected = wg.render_architecture_map(wg.load_workspace(root))
    actual = map_path.read_text(encoding="utf-8").replace("\r\n", "\n")
    if actual != expected:
        return [
            f"Stale {wg.ARCHITECTURE_MAP_REL}; run `python tools/workspace_graph.py map --write`"
        ]
    return []


def check_repo(root: pathlib.Path = ROOT_DEFAULT, *, check_git_tracked: bool = True) -> None:
    missing = [f for f in REQUIRED_FILES if not (root / f).is_file()]
    if missing:
        raise SystemExit(f"Missing required files: {', '.join(missing)}")

    if check_git_tracked:
        tracked = subprocess.check_output(["git", "-C", str(root), "ls-files"], text=True).splitlines()
        bad = [p for p in tracked if pathlib.Path(p).suffix.lower() in BANNED_EXTENSIONS]
        if bad:
            raise SystemExit("Banned binary or archive files tracked in git:\n" + "\n".join(bad))

    ws = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8"))
    members = ws.get("workspace", {}).get("members", [])
    if not members:
        raise SystemExit("Cargo.toml: empty [workspace].members")
    if len(members) != len(set(members)):
        dups = sorted({m for m in members if members.count(m) > 1})
        raise SystemExit(f"Cargo.toml: duplicate workspace members: {', '.join(dups)}")

    for member in members:
        member_dir = root / member
        if not member_dir.is_dir():
            raise SystemExit(f"Cargo.toml: workspace member directory missing on disk: {member}")
        manifest = member_dir / "Cargo.toml"
        if not manifest.is_file():
            raise SystemExit(f"Cargo.toml: workspace member manifest missing on disk: {member}/Cargo.toml")
        if not (member_dir / "src").is_dir():
            raise SystemExit(f"Cargo.toml: workspace member src/ directory missing on disk: {member}/src")
        text = manifest.read_text(encoding="utf-8")
        if not re.search(r"(?m)^license(\.workspace)?\s*=", text):
            raise SystemExit(f"{member}/Cargo.toml: missing license field")

    disk_crates = sorted(p.parent.relative_to(root).as_posix() for p in root.glob("*/Cargo.toml"))
    orphan_crates = sorted(set(disk_crates) - set(members))
    if orphan_crates:
        raise SystemExit(
            "Top-level crate directories missing from Cargo.toml [workspace].members:\n"
            + "\n".join(orphan_crates)
        )

    hook_members = sorted(m for m in members if m == "hook" or m.startswith("hook_"))
    hook_src_dirs = [f"{m}/src" for m in hook_members]
    vk_src_dirs = ["vk_layer/src"] if "vk_layer" in members else []
    all_src_dirs = sorted(f"{m}/src" for m in members)

    expected_scan_crates = {"base", "core", "protocol", "vk_proto", *hook_members}
    missing_unwrap_coverage = sorted(
        m for m in expected_scan_crates if f"{m}/src" not in all_src_dirs
    )
    if missing_unwrap_coverage:
        raise SystemExit(
            "Workspace crates missing from brittle .unwrap() hygiene scan: "
            + ", ".join(missing_unwrap_coverage)
        )
    if "hook_rt/src" not in hook_src_dirs:
        raise SystemExit("hook_rt/src missing from hook_src_dirs hygiene scan list")

    # Every production extern FFI entry point in hook*/src/ and vk_layer/src/ must be
    # wrapped in ffi_fn! (or explicitly allowlisted below with direct catch_unwind/catch_ffi)
    # so Rust 2024's nounwind extern ABI never aborts the game process on a panic.
    for rel, fn_name in sorted(FFI_ALLOWLIST):
        p = root / rel
        if not p.is_file():
            raise SystemExit(f"Stale ffi_allowlist path (file missing): {rel}")
        if not re.search(rf"\bfn\s+{re.escape(fn_name)}\b", p.read_text(encoding="utf-8")):
            raise SystemExit(f"Stale ffi_allowlist symbol `{fn_name}` not found in {rel}")

    bare_ffi = check_bare_ffi(root, hook_src_dirs, vk_src_dirs)
    if bare_ffi:
        raise SystemExit(
            "Bare extern FFI entry points in hook/src or vk_layer/src (wrap in ffi_fn!):\n"
            + "\n".join(bare_ffi)
        )

    # Reject brittle map/option/collection `.unwrap()` calls in production code.
    brittle_unwraps = []
    for src_rel in all_src_dirs:
        for f in sorted((root / src_rel).rglob("*.rs")):
            rel = f.relative_to(root).as_posix()
            if "test" in f.name or "/tests/" in rel or f.name == "loopback.rs":
                continue
            for i, line, code in iter_prod_lines(f):
                if BRITTLE_UNWRAP_RE.search(code):
                    brittle_unwraps.append(f"{rel}:{i} {line.strip()}")
    if brittle_unwraps:
        raise SystemExit(
            "Brittle map/option .unwrap() in workspace production code:\n"
            + "\n".join(brittle_unwraps)
        )

    # Ban raw detour types in production hook*/src/ outside hook_rt/src/.
    raw_detours = []
    for src_rel in hook_src_dirs:
        if src_rel == "hook_rt/src":
            continue
        for f in sorted((root / src_rel).rglob("*.rs")):
            rel = f.relative_to(root).as_posix()
            if "test" in f.name or "/tests/" in rel:
                continue
            for i, line, code in iter_prod_lines(f):
                if RAW_DETOUR_RE.search(code):
                    raw_detours.append(f"{rel}:{i} {line.strip()}")
    if raw_detours:
        raise SystemExit(
            "Raw detour types outside hook_rt/src (use DetourSlot):\n"
            + "\n".join(raw_detours)
        )

    # Ban raw std::sync::Mutex and untraced peerparty_{core,base}::sync::Mutex outside hook_rt/src/.
    untraced_mutexes = []
    for src_rel in hook_src_dirs:
        if src_rel == "hook_rt/src":
            continue
        for f in sorted((root / src_rel).rglob("*.rs")):
            rel = f.relative_to(root).as_posix()
            if "test" in f.name or "/tests/" in rel or f.name == "loopback.rs":
                continue
            buf_start = None
            buf_parts: list[str] = []
            for i, line, code in iter_prod_lines(f):
                if buf_start is not None:
                    buf_parts.append(code.strip())
                    if ";" in code:
                        joined = " ".join(buf_parts)
                        if UNTRACED_MUTEX_RE.search(TRACED_GROUP_RE.sub("", joined)):
                            untraced_mutexes.append(f"{rel}:{buf_start} {joined}")
                        buf_start = None
                        buf_parts = []
                    continue
                stripped = code.lstrip()
                if (
                    stripped.startswith(("use ", "pub use ", "pub(crate) use ", "pub(super) use "))
                    and ";" not in code
                ):
                    buf_start = i
                    buf_parts = [code.strip()]
                    continue
                if UNTRACED_MUTEX_RE.search(TRACED_GROUP_RE.sub("", code)):
                    untraced_mutexes.append(f"{rel}:{i} {line.strip()}")
    if untraced_mutexes:
        raise SystemExit(
            "Untraced Mutex in hook*/src/ outside hook_rt/src (use traced::Mutex):\n"
            + "\n".join(untraced_mutexes)
        )

    # Enforce centralized PEERPARTY_* environment variable constants.
    missing_env_allowlist = [rel for rel in sorted(ENV_ALLOWLIST) if not (root / rel).is_file()]
    if missing_env_allowlist:
        raise SystemExit(
            "Stale env_allowlist paths (missing on disk): " + ", ".join(missing_env_allowlist)
        )
    raw_env_lits = []
    for member in members:
        src_dir = root / member / "src"
        if not src_dir.is_dir():
            continue
        for f in sorted(src_dir.rglob("*.rs")):
            rel = f.relative_to(root).as_posix()
            if rel in ENV_ALLOWLIST or "test" in f.name or "/tests/" in rel:
                continue
            for i, line, code in iter_prod_lines(f):
                if ENV_LIT_RE.search(code):
                    raw_env_lits.append(f"{rel}:{i} {line.strip()}")
    if raw_env_lits:
        raise SystemExit(
            "Raw PEERPARTY_* string literals outside protocol/src/env.rs (use peerparty_protocol::env::*):\n"
            + "\n".join(raw_env_lits)
        )

    image_errors = check_ci_image_tags(root)
    if image_errors:
        raise SystemExit("CI Linux image tag drift:\n" + "\n".join(image_errors))

    doc_errors = check_doc_paths(root, members)
    if doc_errors:
        raise SystemExit("Broken file paths in Markdown docs:\n" + "\n".join(doc_errors))

    empty_dirs = check_empty_src_dirs(root, members)
    if empty_dirs:
        raise SystemExit("Empty directories under workspace src/ trees:\n" + "\n".join(empty_dirs))

    reach_errors = check_cross_crate_reaches(root, members)
    if reach_errors:
        raise SystemExit("Cross-crate filesystem reaches detected:\n" + "\n".join(reach_errors))

    size_errors = check_file_sizes(root, members)
    if size_errors:
        raise SystemExit("File size ratchet violations:\n" + "\n".join(size_errors))

    safety_errors = check_unsafe_safety(root, members)
    if safety_errors:
        raise SystemExit("Undocumented unsafe block ratchet violations:\n" + "\n".join(safety_errors))

    fn_errors = check_fn_sizes(root, members)
    if fn_errors:
        raise SystemExit("Function size ratchet violations:\n" + "\n".join(fn_errors))

    map_errors = check_architecture_map(root)
    if map_errors:
        raise SystemExit("Architecture map drift:\n" + "\n".join(map_errors))

    print("Hygiene checks passed.")


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Repository hygiene checks for PeerParty")
    parser.add_argument("root", nargs="?", type=pathlib.Path, default=ROOT_DEFAULT)
    parser.add_argument(
        "--tighten-baseline",
        action="store_true",
        help="Rewrite tools/file_size_baseline.json to exact current line counts",
    )
    args = parser.parse_args(argv)
    root = args.root.resolve()
    if args.tighten_baseline:
        ws = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8"))
        members = ws.get("workspace", {}).get("members", [])
        if not members:
            raise SystemExit("Cargo.toml: empty [workspace].members")
        size_count = tighten_file_size_baseline(root, members)
        safety_count = tighten_unsafe_safety_baseline(root, members)
        fn_count = tighten_fn_size_baseline(root, members)
        print(f"Tightened {FILE_SIZE_BASELINE_REL} ({size_count} entries).")
        print(f"Tightened {UNSAFE_SAFETY_BASELINE_REL} ({safety_count} entries).")
        print(f"Tightened {FN_SIZE_BASELINE_REL} ({fn_count} entries).")
        return 0
    check_repo(root)
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
