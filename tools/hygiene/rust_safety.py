"""Rust unsafe-safety, lint policy, unwrap, detour, mutex, and env hygiene checks."""

from __future__ import annotations

import pathlib
import re
import sys

_TOOLS_DIR = str(pathlib.Path(__file__).resolve().parent.parent)
if _TOOLS_DIR not in sys.path:
    sys.path.insert(0, _TOOLS_DIR)

import workspace_graph as wg  # noqa: E402

from .common import (  # noqa: E402
    BRITTLE_UNWRAP_METHOD_RE,
    ENV_ALLOWLIST,
    ENV_LIT_RE,
    HEADROOM_SLACK,
    RAW_DETOUR_RE,
    TEST_ENV_MUTATION_ALLOWLIST,
    TEST_ENV_MUTATION_RE,
    TRACED_GROUP_RE,
    UNSAFE_BLOCK_RE,
    UNSAFE_IMPL_RE,
    UNSAFE_SAFETY_BASELINE_REL,
    UNTRACED_MUTEX_RE,
    _extract_balanced_call,
    _mask_rust_literals,
    _scan_rust_line,
    _skip_rust_literal,
    is_test_file,
    iter_prod_lines,
    read_cached_lines,
    read_cached_text,
)
from .rust_sizes import (  # noqa: E402
    _check_ratchet_baseline,
    _iter_member_rs_files,
    _iter_src_rs_files,
    _tighten_ratchet_baseline,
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
            if ".unwrap" in code and _has_brittle_unwrap(code):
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


GLOB_REEXPORTS_BASELINE_REL = "tools/glob_reexports_baseline.json"
_PUB_USE_START_RE = re.compile(r"^\s*pub(?:\([^)]*\))?\s+use\b")
GLOB_REEXPORT_RE = re.compile(r"^\s*pub(?:\([^)]*\))?\s+use\b.*(?:(?:::|[{,])\s*\*)")


def count_glob_reexports(path: pathlib.Path, *, rel: str | None = None) -> int:
    """Count production `pub* use ...*;` wildcard re-exports (single-line, multi-line, or braced)."""
    rel_posix = rel if rel is not None else path.as_posix()
    if is_test_file(path, rel_posix):
        return 0
    if "*" not in read_cached_text(path):
        return 0
    count = 0
    buf_parts: list[str] | None = None
    for _line_no, _raw, code in iter_prod_lines(path):
        if buf_parts is not None:
            buf_parts.append(code.strip())
            if ";" in code:
                joined = " ".join(buf_parts)
                for stmt in joined.split(";"):
                    s = stmt.strip()
                    if s and "*" in s and GLOB_REEXPORT_RE.search(s):
                        count += 1
                buf_parts = None
            continue
        if _PUB_USE_START_RE.search(code):
            if ";" in code:
                for stmt in code.split(";"):
                    s = stmt.strip()
                    if s and "*" in s and GLOB_REEXPORT_RE.search(s):
                        count += 1
            else:
                buf_parts = [code.strip()]
    return count


def _collect_glob_reexports(root: pathlib.Path, members: list[str]) -> dict[str, int]:
    return {
        rel: count_glob_reexports(f, rel=rel)
        for f, rel in _iter_member_rs_files(root, members, include_build=True)
    }


def check_glob_reexports(
    root: pathlib.Path,
    members: list[str],
    *,
    headroom_slack: int = 0,
    baseline_path: pathlib.Path | None = None,
    require_empty_baseline: bool = False,
) -> list[str]:
    """Ratchet production `pub* use ...::*;` wildcard re-exports against `glob_reexports_baseline.json`."""
    actual = _collect_glob_reexports(root, members)
    return _check_ratchet_baseline(
        root,
        GLOB_REEXPORTS_BASELINE_REL,
        actual,
        max_allowed=0,
        headroom_slack=headroom_slack,
        baseline_path=baseline_path,
        require_empty_baseline=require_empty_baseline,
        value_label="glob re-export(s)",
        expected_map_desc="path -> max_glob_reexports",
        stale_reason="file missing",
    )


def tighten_glob_reexports_baseline(
    root: pathlib.Path,
    members: list[str],
    *,
    baseline_path: pathlib.Path | None = None,
) -> int:
    """Rewrite `glob_reexports_baseline.json` with exact production glob re-export counts."""
    tightened = {
        rel: count for rel, count in _collect_glob_reexports(root, members).items() if count > 0
    }
    return _tighten_ratchet_baseline(
        root, GLOB_REEXPORTS_BASELINE_REL, tightened, baseline_path=baseline_path
    )


TRANSMUTE_BASELINE_REL = "tools/transmute_baseline.json"
TRANSMUTE_RE = re.compile(
    r"\bmem::transmute(?:_copy)?\b|(?<!::)(?<!\.)\btransmute(?:_copy)?(?=\s*(?:::<[^>]*>)?\s*\()"
)


def count_transmutes(path: pathlib.Path, *, rel: str | None = None) -> int:
    """Count production `mem::transmute`/`mem::transmute_copy` and bare `transmute`/`transmute_copy` calls."""
    rel_posix = rel if rel is not None else path.as_posix()
    if is_test_file(path, rel_posix):
        return 0
    if "transmute" not in read_cached_text(path):
        return 0
    count = 0
    for _line_no, _raw, code in iter_prod_lines(path):
        if "transmute" in code:
            count += len(TRANSMUTE_RE.findall(code))
    return count


def _collect_transmutes(root: pathlib.Path, members: list[str]) -> dict[str, int]:
    return {
        rel: count_transmutes(f, rel=rel)
        for f, rel in _iter_member_rs_files(root, members, include_build=True)
    }


def check_transmutes(
    root: pathlib.Path,
    members: list[str],
    *,
    headroom_slack: int = 0,
    baseline_path: pathlib.Path | None = None,
    require_empty_baseline: bool = False,
) -> list[str]:
    """Ratchet production `mem::transmute` occurrences against `transmute_baseline.json`."""
    actual = _collect_transmutes(root, members)
    return _check_ratchet_baseline(
        root,
        TRANSMUTE_BASELINE_REL,
        actual,
        max_allowed=0,
        headroom_slack=headroom_slack,
        baseline_path=baseline_path,
        require_empty_baseline=require_empty_baseline,
        value_label="mem::transmute call(s)",
        expected_map_desc="path -> max_transmutes",
        stale_reason="file missing",
    )


def tighten_transmute_baseline(
    root: pathlib.Path,
    members: list[str],
    *,
    baseline_path: pathlib.Path | None = None,
) -> int:
    """Rewrite `transmute_baseline.json` with exact production `mem::transmute` counts."""
    tightened = {
        rel: count for rel, count in _collect_transmutes(root, members).items() if count > 0
    }
    return _tighten_ratchet_baseline(
        root, TRANSMUTE_BASELINE_REL, tightened, baseline_path=baseline_path
    )
