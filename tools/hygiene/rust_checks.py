"""Rust source, safety, FFI, size ratchet, and COM refcount hygiene checks."""

from __future__ import annotations

from collections.abc import Iterator
import json
import pathlib
import re
import sys

_TOOLS_DIR = str(pathlib.Path(__file__).resolve().parent.parent)
if _TOOLS_DIR not in sys.path:
    sys.path.insert(0, _TOOLS_DIR)

import workspace_graph as wg  # noqa: E402

from .common import (  # noqa: E402
    BRITTLE_UNWRAP_METHOD_RE,
    BRITTLE_UNWRAP_RE,
    CROSS_CRATE_REACH_RE,
    DEFAULT_MAX_FILE_LINES,
    DEFAULT_MAX_FN_LINES,
    ENV_ALLOWLIST,
    ENV_LIT_RE,
    FFI_ALLOWLIST,
    FFI_FN_PREFIX_RE,
    FILE_SIZE_BASELINE_REL,
    FN_SIZE_BASELINE_REL,
    FN_START_RE,
    HEADROOM_SLACK,
    RAW_COM_REFCOUNT_ALLOWLIST,
    RAW_COM_REFCOUNT_RE,
    RAW_DETOUR_RE,
    TEST_ENV_MUTATION_ALLOWLIST,
    TEST_ENV_MUTATION_RE,
    TRACED_GROUP_RE,
    UNSAFE_BLOCK_RE,
    UNSAFE_IMPL_RE,
    UNSAFE_SAFETY_BASELINE_REL,
    UNTRACED_MUTEX_RE,
    _extract_balanced_call,
    _iter_prod_lines_with_delims,
    _mask_rust_literals,
    _scan_rust_line,
    _skip_rust_literal,
    is_test_file,
    iter_prod_lines,
    read_cached_lines,
    read_cached_text,
)


def _iter_member_rs_files(
    root: pathlib.Path,
    members: list[str],
    *,
    sort_members: bool = True,
    include_tests: bool = False,
    include_build: bool = False,
) -> Iterator[tuple[pathlib.Path, str]]:
    """Yield `(path, repo_relative_posix)` for every `.rs` file under `<member>/src` (and optionally `<member>/tests`, `build.rs`, and `<member>/build_support`)."""
    iterable = sorted(members) if sort_members else members
    subdirs = ["src"]
    if include_tests:
        subdirs.append("tests")
    if include_build:
        subdirs.append("build_support")
    for member in iterable:
        if include_build:
            build_rs = root / member / "build.rs"
            if build_rs.is_file():
                yield build_rs, build_rs.relative_to(root).as_posix()
        for subdir in subdirs:
            sub = root / member / subdir
            if not sub.is_dir():
                continue
            for f in sorted(sub.rglob("*.rs")):
                yield f, f.relative_to(root).as_posix()


def _iter_src_rs_files(
    root: pathlib.Path,
    src_dirs: list[str],
    *,
    exclude_src: str | None = None,
) -> Iterator[tuple[pathlib.Path, str]]:
    """Yield `(path, repo_relative_posix)` for every `.rs` file under `src_dirs`."""
    for src_rel in src_dirs:
        if exclude_src is not None and src_rel == exclude_src:
            continue
        src_dir = root / src_rel
        if not src_dir.is_dir():
            continue
        for f in sorted(src_dir.rglob("*.rs")):
            yield f, f.relative_to(root).as_posix()


_CATCH_FFI_CALL_RE = re.compile(r"\bcatch_ffi\s*\(")


def _find_fn_body_or_semi(prod: str, start: int) -> str | None:
    """Scan forward from after a function name to the first top-level `{` or `;`."""
    paren_depth = 0
    bracket_depth = 0
    i = start
    n = len(prod)
    while i < n:
        end = _skip_rust_literal(prod, i)
        if end is not None:
            i = end
            continue
        ch = prod[i]
        if ch == "(":
            paren_depth += 1
        elif ch == ")":
            paren_depth = max(0, paren_depth - 1)
        elif ch == "[":
            bracket_depth += 1
        elif ch == "]":
            bracket_depth = max(0, bracket_depth - 1)
        elif paren_depth == 0 and bracket_depth == 0:
            if ch == "{":
                return "{"
            if ch == ";":
                return ";"
        i += 1
    return None


def check_bare_ffi(
    root: pathlib.Path,
    src_dirs: list[str],
    *,
    ffi_allowlist: frozenset[tuple[str, str]] = FFI_ALLOWLIST,
) -> list[str]:
    """Find production extern FFI entry points outside ffi_fn! (including below #[cfg(test)]).

    Also verifies that every const-generic hook detour in `ffi_allowlist` (entries under
    `crates/hooks/` other than `DllMain`) explicitly calls `catch_ffi(...)` in its body so
    a refactor cannot silently drop the panic boundary, and reports stale entries in
    `ffi_allowlist` that no longer match a production `extern` function.
    """
    bare_ffi: list[str] = []
    matched_allowlist: set[tuple[str, str]] = set()
    pat = r'(?m)^[ \t]*(?:pub(?:\([^)]*\))?\s+)?(?:unsafe\s+)?extern\s+"[^"]+"\s+fn\s+(\w+)'
    for f, rel in _iter_src_rs_files(root, src_dirs):
        if is_test_file(f, rel):
            continue
        raw_text = read_cached_text(f)
        if "extern" not in raw_text:
            continue
        raw_lines = read_cached_lines(f)
        prod_lines = [""] * len(raw_lines)
        for line_no, raw_line, _ in iter_prod_lines(f):
            prod_lines[line_no - 1] = raw_line
        prod = "\n".join(prod_lines)
        for m in re.finditer(pat, prod):
            key = (rel, m.group(1))
            if key in ffi_allowlist:
                matched_allowlist.add(key)
                continue
            if FFI_FN_PREFIX_RE.search(prod[: m.start()]):
                continue
            if _find_fn_body_or_semi(prod, m.end()) == "{":
                ln = prod[: m.start()].count("\n") + 1
                bare_ffi.append(f"{rel}:{ln} {m.group(1)}")

    for rel, fn_name in sorted(ffi_allowlist - matched_allowlist):
        bare_ffi.append(f"{rel} {fn_name} (stale FFI_ALLOWLIST entry: no matching extern fn found)")

    for rel, fn_name in sorted(ffi_allowlist):
        if not rel.startswith("crates/hooks/") or fn_name == "DllMain":
            continue
        p = root / rel
        if not p.is_file():
            continue
        fn_scopes, _ = iter_fn_scopes(p, mask_literals=True)
        matched = [scope for scope in fn_scopes if scope[0] == fn_name]
        if not matched:
            continue
        for _, start_line, _, fn_lines in matched:
            body = "\n".join(code for _, code in fn_lines)
            if not _CATCH_FFI_CALL_RE.search(body):
                bare_ffi.append(
                    f"{rel}:{start_line} {fn_name} "
                    "(FFI_ALLOWLIST hook detour missing catch_ffi call)"
                )

    return bare_ffi


def check_raw_com_refcount(
    root: pathlib.Path,
    src_dirs: list[str],
    *,
    allowlist: frozenset[str] = RAW_COM_REFCOUNT_ALLOWLIST,
) -> list[str]:
    """Flag manual `.AddRef()` / `.Release()` calls outside `crates/core/base/src/com.rs`."""
    hits: list[str] = []
    for f, rel in _iter_src_rs_files(root, src_dirs):
        if rel in allowlist or is_test_file(f, rel):
            continue
        raw_text = read_cached_text(f)
        if "AddRef" not in raw_text and "Release" not in raw_text:
            continue
        for line_no, line, code in iter_prod_lines(f):
            if "AddRef" not in code and "Release" not in code:
                continue
            if RAW_COM_REFCOUNT_RE.search(_mask_rust_literals(code)):
                hits.append(f"{rel}:{line_no} {line.strip()}")
    return hits


_DROPPED_LAST_ERROR_GUARD_RE = re.compile(
    r"(?:"
    r"\blet\s+_(?:\s*:\s*[^=;]+)?\s*=\s*(?P<guard_let>(?:[A-Za-z_][A-Za-z0-9_]*::)*LastErrorGuard::(?:new|default)\s*\(\s*\)\s*;)"
    r"|"
    r"(?:^|[;{}])\s*(?P<guard_bare>(?:[A-Za-z_][A-Za-z0-9_]*::)*LastErrorGuard::(?:new|default)\s*\(\s*\)\s*;)"
    r"|"
    r"(?P<guard_drop>\bdrop\s*\(\s*(?:[A-Za-z_][A-Za-z0-9_]*::)*LastErrorGuard::(?:new|default)\s*\(\s*\)\s*\))"
    r")"
)


def check_last_error_guard(
    root: pathlib.Path,
    hook_src_dirs: list[str],
) -> list[str]:
    """Flag `LastErrorGuard::new()`/`default()` dropped immediately (`let _ = ...;`, `let _: ... = ...;`, `drop(...)`, or bare statement)."""
    hits: list[str] = []
    for f, rel in _iter_src_rs_files(root, hook_src_dirs):
        if is_test_file(f, rel):
            continue
        if "LastErrorGuard" not in read_cached_text(f):
            continue
        raw_lines = read_cached_lines(f)
        prod_lines = [""] * len(raw_lines)
        for line_no, _, code in iter_prod_lines(f):
            prod_lines[line_no - 1] = code
        prod = "\n".join(prod_lines)
        masked = _mask_rust_literals(prod)
        for m in _DROPPED_LAST_ERROR_GUARD_RE.finditer(masked):
            guard_start = m.start("guard_let")
            if guard_start == -1:
                guard_start = m.start("guard_bare")
            if guard_start == -1:
                guard_start = m.start("guard_drop")
            line_no = prod[:guard_start].count("\n") + 1
            snippet = raw_lines[line_no - 1].strip()
            hits.append(
                f"{rel}:{line_no}: LastErrorGuard dropped immediately (bind to a named guard like `let _g = LastErrorGuard::new();`): {snippet}"
            )
    return hits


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
            if ".." not in read_cached_text(f):
                continue
            rel = f.relative_to(root_resolved).as_posix()
            block_depth = 0
            raw_hashes: int | None = None
            for ln, line in enumerate(read_cached_lines(f), 1):
                was_in_raw = raw_hashes is not None
                code, _, _, _, block_depth, raw_hashes = _scan_rust_line(
                    line, block_depth, raw_hashes
                )
                if was_in_raw and raw_hashes is not None:
                    continue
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


def _check_ratchet_baseline(
    root: pathlib.Path,
    baseline_rel: str,
    actual: dict[str, int],
    *,
    max_allowed: int,
    headroom_slack: int,
    baseline_path: pathlib.Path | None,
    require_empty_baseline: bool,
    value_label: str,
    expected_map_desc: str,
    stale_reason: str,
) -> list[str]:
    """Compare `actual` counts against a JSON ratchet baseline file."""
    bp = baseline_path if baseline_path is not None else (root / baseline_rel)
    if not bp.is_file():
        if not require_empty_baseline:
            return []
        baseline: dict[str, object] = {}
    else:
        baseline = json.loads(bp.read_text(encoding="utf-8"))
        if not isinstance(baseline, dict):
            return [f"{bp.as_posix()}: expected JSON object mapping {expected_map_desc}"]

    errors: list[str] = []
    if require_empty_baseline and baseline:
        entries = ", ".join(sorted(baseline.keys()))
        errors.append(
            f"{baseline_rel}: baseline must remain empty (0 entries; found {len(baseline)}: {entries})"
        )

    for key, count in sorted(actual.items()):
        if count > max_allowed:
            if key not in baseline:
                errors.append(f"{key}: {count} {value_label} (not in {baseline_rel})")
            else:
                ceiling = baseline[key]
                if isinstance(ceiling, int) and not isinstance(ceiling, bool) and count > ceiling:
                    errors.append(
                        f"{key}: {count} {value_label} grew past baseline ceiling {ceiling}"
                    )

    for key, limit in sorted(baseline.items()):
        if key not in actual:
            errors.append(f"{baseline_rel}: stale entry `{key}` ({stale_reason})")
        elif actual[key] <= max_allowed:
            errors.append(
                f"{baseline_rel}: stale entry `{key}` ({actual[key]} <= {max_allowed}; remove it)"
            )
        elif isinstance(limit, bool) or not isinstance(limit, int) or limit <= max_allowed:
            errors.append(f"{baseline_rel}: invalid ceiling for `{key}`: {limit!r}")
        elif limit - actual[key] > headroom_slack:
            errors.append(
                f"{baseline_rel}: stale headroom for `{key}` "
                f"(actual={actual[key]}, ceiling={limit}; run `python3 tools/hygiene_check.py --tighten-baseline`)"
            )
    return errors


def _tighten_ratchet_baseline(
    root: pathlib.Path,
    baseline_rel: str,
    values: dict[str, int],
    *,
    baseline_path: pathlib.Path | None = None,
) -> int:
    """Write a sorted JSON ratchet baseline file and return the entry count."""
    bp = baseline_path if baseline_path is not None else (root / baseline_rel)
    bp.parent.mkdir(parents=True, exist_ok=True)
    bp.write_text(json.dumps(values, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    return len(values)


def iter_fn_scopes(
    path: pathlib.Path,
    *,
    mask_literals: bool = False,
) -> tuple[list[tuple[str, int, int, list[tuple[int, str]]]], list[tuple[int, str]]]:
    """Scan production lines into per-function scopes and module-level lines.

    Returns `(fn_scopes, module_lines)` where each entry in `fn_scopes` is
    `(fn_name, start_line, end_line, [(line_no, code_or_masked), ...])`.
    """
    depth = 0
    pending: tuple[str, int, int] | None = None  # (name, start_line, paren_depth)
    active: list[tuple[str, int, int, list[tuple[int, str]]]] = []
    scopes: list[tuple[str, int, int, list[tuple[int, str]]]] = []
    module_lines: list[tuple[int, str]] = []

    for line_no, _raw, code, delims in _iter_prod_lines_with_delims(path):
        line_text = _mask_rust_literals(code) if mask_literals else code
        if pending is None:
            m = FN_START_RE.match(code)
            if m:
                pending = (m.group(1), line_no, 0)
        target_lines: list[tuple[int, str]] = active[-1][3] if active else module_lines
        opened_fn_lines: list[tuple[int, str]] | None = None
        for ch in delims:
            if pending is not None:
                pname, pstart, pdepth = pending
                if ch in "([":
                    pending = (pname, pstart, pdepth + 1)
                elif ch in ")]":
                    pending = (pname, pstart, max(0, pdepth - 1))
                elif pdepth == 0 and ch == "{":
                    fn_lines_new: list[tuple[int, str]] = []
                    active.append((pname, pstart, depth, fn_lines_new))
                    if opened_fn_lines is None:
                        opened_fn_lines = fn_lines_new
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
                while active and depth <= active[-1][2]:
                    name, start_line, _, fn_lines = active.pop()
                    scopes.append((name, start_line, line_no, fn_lines))
        if opened_fn_lines is not None:
            opened_fn_lines.append((line_no, line_text))
        else:
            target_lines.append((line_no, line_text))

    while active:
        name, start_line, _, fn_lines = active.pop()
        end_line = fn_lines[-1][0] if fn_lines else start_line
        scopes.append((name, start_line, end_line, fn_lines))
    return scopes, module_lines


def _collect_file_sizes(root: pathlib.Path, members: list[str]) -> dict[str, int]:
    return {
        rel: len(read_cached_lines(f))
        for f, rel in _iter_member_rs_files(root, members, include_build=True)
    }


def check_file_sizes(
    root: pathlib.Path,
    members: list[str],
    *,
    max_lines: int = DEFAULT_MAX_FILE_LINES,
    headroom_slack: int = HEADROOM_SLACK,
    baseline_path: pathlib.Path | None = None,
    require_empty_baseline: bool = False,
) -> list[str]:
    """Ratchet oversized `.rs` files under `<member>/src` against `file_size_baseline.json`."""
    actual = _collect_file_sizes(root, members)
    return _check_ratchet_baseline(
        root,
        FILE_SIZE_BASELINE_REL,
        actual,
        max_allowed=max_lines,
        headroom_slack=headroom_slack,
        baseline_path=baseline_path,
        require_empty_baseline=require_empty_baseline,
        value_label=f"lines exceeds {max_lines}",
        expected_map_desc="path -> max_lines",
        stale_reason="file missing",
    )


def tighten_file_size_baseline(
    root: pathlib.Path,
    members: list[str],
    *,
    max_lines: int = DEFAULT_MAX_FILE_LINES,
    baseline_path: pathlib.Path | None = None,
) -> int:
    """Rewrite `file_size_baseline.json` with exact current line counts for files > `max_lines`."""
    tightened = {
        rel: count for rel, count in _collect_file_sizes(root, members).items() if count > max_lines
    }
    return _tighten_ratchet_baseline(
        root, FILE_SIZE_BASELINE_REL, tightened, baseline_path=baseline_path
    )


def _has_safety_comment(lines: list[str], line_no: int) -> bool:
    """Return True if a Rust comment in the 4 preceding lines or `line_no` contains `SAFETY:`."""
    lo = max(0, line_no - 5)
    hi = min(len(lines), line_no)
    block_depth = 0
    for idx in range(lo, hi):
        line = lines[idx]
        i = 0
        n = len(line)
        while i < n:
            if block_depth > 0:
                start = i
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
                if "SAFETY:" in line[start:i]:
                    return True
                continue
            ch = line[i]
            if ch == "/" and i + 1 < n and line[i + 1] == "/":
                if "SAFETY:" in line[i + 2 :]:
                    return True
                break
            if ch == "/" and i + 1 < n and line[i + 1] == "*":
                block_depth = 1
                i += 2
                continue
            lit_end = _skip_rust_literal(line, i)
            if lit_end is not None:
                i = lit_end
                continue
            i += 1
    return False


def count_undocumented_unsafe(path: pathlib.Path, *, rel: str | None = None) -> int:
    """Count production `unsafe {` blocks and `unsafe impl` items lacking a preceding `SAFETY:` comment."""
    rel_posix = rel if rel is not None else path.as_posix()
    if is_test_file(path, rel_posix):
        return 0
    if "unsafe" not in read_cached_text(path):
        return 0
    lines = read_cached_lines(path)
    count = 0
    for line_no, _raw, code in iter_prod_lines(path):
        if UNSAFE_BLOCK_RE.search(code) or UNSAFE_IMPL_RE.search(code):
            if not _has_safety_comment(lines, line_no):
                count += 1
    return count


def _collect_undocumented_unsafe(root: pathlib.Path, members: list[str]) -> dict[str, int]:
    return {
        rel: count_undocumented_unsafe(f, rel=rel)
        for f, rel in _iter_member_rs_files(root, members, include_build=True)
    }


def check_unsafe_safety(
    root: pathlib.Path,
    members: list[str],
    *,
    headroom_slack: int = HEADROOM_SLACK,
    baseline_path: pathlib.Path | None = None,
    require_empty_baseline: bool = False,
) -> list[str]:
    """Ratchet undocumented production `unsafe {` blocks against `unsafe_safety_baseline.json`."""
    actual = _collect_undocumented_unsafe(root, members)
    return _check_ratchet_baseline(
        root,
        UNSAFE_SAFETY_BASELINE_REL,
        actual,
        max_allowed=0,
        headroom_slack=headroom_slack,
        baseline_path=baseline_path,
        require_empty_baseline=require_empty_baseline,
        value_label="undocumented unsafe block(s)",
        expected_map_desc="path -> max_undocumented",
        stale_reason="file missing",
    )


def tighten_unsafe_safety_baseline(
    root: pathlib.Path,
    members: list[str],
    *,
    baseline_path: pathlib.Path | None = None,
) -> int:
    """Rewrite `unsafe_safety_baseline.json` with exact undocumented `unsafe {` counts."""
    tightened = {
        rel: count
        for rel, count in _collect_undocumented_unsafe(root, members).items()
        if count > 0
    }
    return _tighten_ratchet_baseline(
        root, UNSAFE_SAFETY_BASELINE_REL, tightened, baseline_path=baseline_path
    )


def scan_long_fns(
    path: pathlib.Path,
    *,
    rel: str | None = None,
    max_lines: int = DEFAULT_MAX_FN_LINES,
) -> dict[str, int]:
    """Return `{rel::fn_name: max_line_span}` for production functions exceeding `max_lines`."""
    rel_posix = rel if rel is not None else path.as_posix()
    if is_test_file(path, rel_posix):
        return {}
    if len(read_cached_lines(path)) <= max_lines:
        return {}
    fn_scopes, _ = iter_fn_scopes(path)
    results: dict[str, int] = {}
    for name, start_line, end_line, _ in fn_scopes:
        length = end_line - start_line + 1
        if length > max_lines:
            key = f"{rel_posix}::{name}"
            if length > results.get(key, 0):
                results[key] = length
    return results


def _collect_long_fns(root: pathlib.Path, members: list[str], max_lines: int) -> dict[str, int]:
    actual: dict[str, int] = {}
    for f, rel in _iter_member_rs_files(root, members, include_build=True):
        actual.update(scan_long_fns(f, rel=rel, max_lines=max_lines))
    return actual


def check_fn_sizes(
    root: pathlib.Path,
    members: list[str],
    *,
    max_lines: int = DEFAULT_MAX_FN_LINES,
    headroom_slack: int = HEADROOM_SLACK,
    baseline_path: pathlib.Path | None = None,
    require_empty_baseline: bool = False,
) -> list[str]:
    """Ratchet oversized production functions against `fn_size_baseline.json`."""
    actual = _collect_long_fns(root, members, max_lines)
    return _check_ratchet_baseline(
        root,
        FN_SIZE_BASELINE_REL,
        actual,
        max_allowed=max_lines,
        headroom_slack=headroom_slack,
        baseline_path=baseline_path,
        require_empty_baseline=require_empty_baseline,
        value_label=f"lines exceeds {max_lines}",
        expected_map_desc="path::fn -> max_lines",
        stale_reason=f"missing or <= {max_lines}; remove it",
    )


def tighten_fn_size_baseline(
    root: pathlib.Path,
    members: list[str],
    *,
    max_lines: int = DEFAULT_MAX_FN_LINES,
    baseline_path: pathlib.Path | None = None,
) -> int:
    """Rewrite `fn_size_baseline.json` with exact spans for prod functions > `max_lines`."""
    tightened = _collect_long_fns(root, members, max_lines)
    return _tighten_ratchet_baseline(
        root, FN_SIZE_BASELINE_REL, tightened, baseline_path=baseline_path
    )


def check_unsafe_policy(root: pathlib.Path, members: list[str]) -> list[str]:
    """Verify every workspace crate root declares an explicit unsafe-code policy (no `confined`)."""
    errors: list[str] = []
    for member in sorted(members):
        if wg.detect_unsafe_policy(root, member) == "confined":
            errors.append(
                f"{member}: crate root lacks an explicit unsafe-code policy "
                "(expected forbid(unsafe_code), deny(unsafe_code), or "
                "deny(clippy::undocumented_unsafe_blocks, ...))"
            )
    return errors


_REQUIRED_NON_TEST_DENY_LINTS = (
    "clippy::indexing_slicing",
    "clippy::panic",
    "clippy::unreachable",
)
_CFG_ATTR_NOT_TEST_DENY_RE = re.compile(
    r"#!\[\s*cfg_attr\(\s*not\(\s*test\s*\)\s*,\s*deny\(([^)]*)\)\s*\)\s*\]",
    re.DOTALL,
)


def check_indexing_slicing_policy(root: pathlib.Path, members: list[str]) -> list[str]:
    """Verify every workspace crate root denies indexing_slicing, panic, and unreachable under `not(test)`."""
    errors: list[str] = []
    for member in sorted(members):
        found_root = False
        denied_lints: set[str] = set()
        for name in ("lib.rs", "main.rs"):
            entry = root / member / "src" / name
            if not entry.is_file():
                continue
            found_root = True
            code_lines: list[str] = []
            block_depth = 0
            raw_hashes: int | None = None
            for line in read_cached_lines(entry):
                code, _, _, _, block_depth, raw_hashes = _scan_rust_line(
                    line, block_depth, raw_hashes
                )
                code_lines.append(code)
            joined = "".join(code_lines)
            for m in _CFG_ATTR_NOT_TEST_DENY_RE.finditer(joined):
                for lint in m.group(1).split(","):
                    cleaned = lint.strip()
                    if cleaned:
                        denied_lints.add(cleaned)
        if found_root:
            missing = [lint for lint in _REQUIRED_NON_TEST_DENY_LINTS if lint not in denied_lints]
            if missing:
                errors.append(
                    f"{member}: crate root missing "
                    f"`#![cfg_attr(not(test), deny({', '.join(missing)}))]`"
                )
    return errors


_UNWRAP_AFTER_CALL_RE = re.compile(r"^\s*\.unwrap\s*\(")


def _has_brittle_unwrap(code: str) -> bool:
    """Return True if `code` calls `.unwrap()` directly on a brittle method result.

    Uses balanced parenthesis matching so nested calls like `map.get(foo()).unwrap()`
    are detected while zero-arg `ONCE.get().unwrap()` stays allowed.
    """
    for m in BRITTLE_UNWRAP_METHOD_RE.finditer(code):
        method = m.group(1)
        open_idx = m.end() - 1
        args, close_end = _extract_balanced_call(code, open_idx)
        if method == "get" and not args.strip():
            continue
        if _UNWRAP_AFTER_CALL_RE.match(code[close_end:]):
            return True
    return False


def check_brittle_unwraps(root: pathlib.Path, src_dirs: list[str]) -> list[str]:
    """Reject brittle map/option/collection `.unwrap()` calls in production code."""
    hits: list[str] = []
    for f, rel in _iter_src_rs_files(root, src_dirs):
        if is_test_file(f, rel):
            continue
        if ".unwrap" not in read_cached_text(f):
            continue
        for i, line, code in iter_prod_lines(f):
            if ".unwrap" in code and (_has_brittle_unwrap(code) or BRITTLE_UNWRAP_RE.search(code)):
                hits.append(f"{rel}:{i} {line.strip()}")
    return hits


def check_raw_detours(
    root: pathlib.Path,
    hook_src_dirs: list[str],
    *,
    hook_rt_src: str | None = None,
) -> list[str]:
    """Ban raw detour types in production hook*/src/ outside hook_rt/src/."""
    hits: list[str] = []
    for f, rel in _iter_src_rs_files(root, hook_src_dirs, exclude_src=hook_rt_src):
        if is_test_file(f, rel):
            continue
        raw_text = read_cached_text(f)
        if "Detour" not in raw_text and "static_detour" not in raw_text:
            continue
        for i, line, code in iter_prod_lines(f):
            if RAW_DETOUR_RE.search(code):
                hits.append(f"{rel}:{i} {line.strip()}")
    return hits


def check_untraced_mutexes(
    root: pathlib.Path,
    hook_src_dirs: list[str],
    *,
    hook_rt_src: str | None = None,
) -> list[str]:
    """Ban raw std::sync::Mutex and untraced peerparty_{core,base}::sync::Mutex outside hook_rt/src/."""
    hits: list[str] = []
    for f, rel in _iter_src_rs_files(root, hook_src_dirs, exclude_src=hook_rt_src):
        if is_test_file(f, rel):
            continue
        if "Mutex" not in read_cached_text(f):
            continue
        buf_start = None
        buf_parts: list[str] = []
        for i, line, code in iter_prod_lines(f):
            if buf_start is not None:
                buf_parts.append(code.strip())
                if ";" in code:
                    joined = " ".join(buf_parts)
                    if UNTRACED_MUTEX_RE.search(TRACED_GROUP_RE.sub("", joined)):
                        hits.append(f"{rel}:{buf_start} {joined}")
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
                hits.append(f"{rel}:{i} {line.strip()}")
    return hits


def check_raw_env_literals(
    root: pathlib.Path,
    members: list[str],
    *,
    allowlist: frozenset[str] = ENV_ALLOWLIST,
) -> list[str]:
    """Enforce centralized PEERPARTY_* environment variable constants outside protocol/src/env.rs."""
    hits: list[str] = []
    for f, rel in _iter_member_rs_files(root, members, sort_members=False):
        if rel in allowlist or is_test_file(f, rel):
            continue
        if "PEERPARTY_" not in read_cached_text(f):
            continue
        for i, line, code in iter_prod_lines(f):
            if "PEERPARTY_" in code and ENV_LIT_RE.search(code):
                hits.append(f"{rel}:{i} {line.strip()}")
    return hits


def check_test_env_mutations(
    root: pathlib.Path,
    members: list[str],
    *,
    allowlist: frozenset[str] = TEST_ENV_MUTATION_ALLOWLIST,
) -> list[str]:
    """Flag `std::env::set_var` / `std::env::remove_var` inside unit or integration tests unless allowlisted."""
    hits: list[str] = []
    for f, rel in _iter_member_rs_files(root, members, include_tests=True):
        if rel in allowlist:
            continue
        raw_text = read_cached_text(f)
        if "set_var" not in raw_text and "remove_var" not in raw_text:
            continue
        lines = read_cached_lines(f)
        if is_test_file(f, rel):
            prod_line_nos: set[int] = set()
        else:
            prod_line_nos = {line_no for line_no, _, _ in iter_prod_lines(f)}
        block_depth = 0
        raw_hashes: int | None = None
        for line_no, line in enumerate(lines, 1):
            code, _, _, _, block_depth, raw_hashes = _scan_rust_line(line, block_depth, raw_hashes)
            if line_no in prod_line_nos:
                continue
            if "set_var" not in code and "remove_var" not in code:
                continue
            if TEST_ENV_MUTATION_RE.search(_mask_rust_literals(code)):
                hits.append(
                    f"{rel}:{line_no}: std::env::set_var/remove_var in unit/integration test "
                    f"(avoid process-global env mutation in parallel tests): {line.strip()}"
                )
    return hits
