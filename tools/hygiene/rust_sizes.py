"""Rust file/function size ratchet and source iteration helpers."""

from __future__ import annotations

import json
import pathlib
from collections.abc import Iterator

from .common import (
    DEFAULT_MAX_FILE_LINES,
    DEFAULT_MAX_FN_LINES,
    FILE_SIZE_BASELINE_REL,
    FN_SIZE_BASELINE_REL,
    FN_START_RE,
    HEADROOM_SLACK,
    _iter_prod_lines_with_delims,
    _mask_rust_literals,
    is_test_file,
    read_cached_lines,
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
