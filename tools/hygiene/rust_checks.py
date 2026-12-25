"""Rust source, safety, FFI, size ratchet, and COM refcount hygiene checks."""

from __future__ import annotations

import json
import pathlib
import re
import sys

from .common import (
    CROSS_CRATE_REACH_RE,
    DEFAULT_MAX_FILE_LINES,
    DEFAULT_MAX_FN_LINES,
    FFI_ALLOWLIST,
    FFI_FN_PREFIX_RE,
    FILE_SIZE_BASELINE_REL,
    FN_SIZE_BASELINE_REL,
    FN_START_RE,
    HEADROOM_SLACK,
    RAW_COM_REFCOUNT_ALLOWLIST,
    RAW_COM_REFCOUNT_RE,
    UNSAFE_BLOCK_RE,
    UNSAFE_SAFETY_BASELINE_REL,
    _iter_prod_lines_with_delims,
    _mask_rust_literals,
    is_test_file,
    iter_prod_lines,
)


def check_bare_ffi(
    root: pathlib.Path,
    hook_src_dirs: list[str],
    vk_src_dirs: list[str],
    *,
    ffi_allowlist: frozenset[tuple[str, str]] = FFI_ALLOWLIST,
) -> list[str]:
    """Find production extern FFI entry points outside ffi_fn! (including below #[cfg(test)])."""
    bare_ffi: list[str] = []
    pat = r'(?m)^[ \t]*(?:pub(?:\([^)]*\))?\s+)?(?:unsafe\s+)?extern\s+"[^"]+"\s+fn\s+(\w+)'
    for src_rel in [*hook_src_dirs, *vk_src_dirs]:
        src_dir = root / src_rel
        if not src_dir.is_dir():
            continue
        for f in sorted(src_dir.rglob("*.rs")):
            rel = f.relative_to(root).as_posix()
            if is_test_file(f, rel):
                continue
            raw_text = f.read_text(encoding="utf-8")
            if "extern" not in raw_text:
                continue
            raw_lines = raw_text.splitlines()
            prod_lines = [""] * len(raw_lines)
            for line_no, raw_line, _ in iter_prod_lines(f):
                prod_lines[line_no - 1] = raw_line
            prod = "\n".join(prod_lines)
            for m in re.finditer(pat, prod):
                if (rel, m.group(1)) in ffi_allowlist:
                    continue
                if FFI_FN_PREFIX_RE.search(prod[:m.start()]):
                    continue
                snip = prod[m.end():m.end() + 300]
                semi, brace = snip.find(";"), snip.find("{")
                if brace != -1 and (semi == -1 or brace < semi):
                    ln = prod[:m.start()].count("\n") + 1
                    bare_ffi.append(f"{rel}:{ln} {m.group(1)}")
    return bare_ffi


def check_raw_com_refcount(
    root: pathlib.Path,
    src_dirs: list[str],
    *,
    allowlist: frozenset[str] = RAW_COM_REFCOUNT_ALLOWLIST,
) -> list[str]:
    """Flag manual `.AddRef()` / `.Release()` calls outside `crates/core/base/src/com.rs`."""
    hits: list[str] = []
    for src_rel in src_dirs:
        src_dir = root / src_rel
        if not src_dir.is_dir():
            continue
        for f in sorted(src_dir.rglob("*.rs")):
            rel = f.relative_to(root).as_posix()
            if rel in allowlist or is_test_file(f, rel):
                continue
            for line_no, line, code in iter_prod_lines(f):
                if RAW_COM_REFCOUNT_RE.search(_mask_rust_literals(code)):
                    hits.append(f"{rel}:{line_no} {line.strip()}")
    return hits


_DROPPED_LAST_ERROR_GUARD_RE = re.compile(
    r"(?:"
    r"(?:^|\blet\s+_\s*=\s*)(?:[A-Za-z_][A-Za-z0-9_]*::)*LastErrorGuard::(?:new|default)\s*\(\s*\)\s*;"
    r"|"
    r"\bdrop\s*\(\s*(?:[A-Za-z_][A-Za-z0-9_]*::)*LastErrorGuard::(?:new|default)\s*\(\s*\)\s*\)"
    r")"
)


def check_last_error_guard(
    root: pathlib.Path,
    hook_src_dirs: list[str],
) -> list[str]:
    """Flag `LastErrorGuard::new()`/`default()` dropped immediately (`let _ = ...;`, `drop(...)`, or bare statement)."""
    hits: list[str] = []
    for src_rel in hook_src_dirs:
        src_dir = root / src_rel
        if not src_dir.is_dir():
            continue
        for f in sorted(src_dir.rglob("*.rs")):
            rel = f.relative_to(root).as_posix()
            if is_test_file(f, rel):
                continue
            for line_no, line, code in iter_prod_lines(f):
                masked = _mask_rust_literals(code).strip()
                if _DROPPED_LAST_ERROR_GUARD_RE.search(masked):
                    hits.append(
                        f"{rel}:{line_no}: LastErrorGuard dropped immediately (bind to a named guard like `let _g = LastErrorGuard::new();`): {line.strip()}"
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
    bp = baseline_path if baseline_path is not None else (root / FILE_SIZE_BASELINE_REL)
    if not bp.is_file():
        if not require_empty_baseline:
            return []
        baseline: dict[str, object] = {}
    else:
        baseline = json.loads(bp.read_text(encoding="utf-8"))
        if not isinstance(baseline, dict):
            return [f"{bp.as_posix()}: expected JSON object mapping path -> max_lines"]

    errors: list[str] = []
    if require_empty_baseline and baseline:
        entries = ", ".join(sorted(baseline.keys()))
        errors.append(
            f"{FILE_SIZE_BASELINE_REL}: baseline must remain empty (0 entries; found {len(baseline)}: {entries})"
        )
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
                f"(actual={actual[rel]}, ceiling={limit}; run `python3 tools/hygiene_check.py --tighten-baseline`)"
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
    if is_test_file(path, rel_posix):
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
    require_empty_baseline: bool = False,
) -> list[str]:
    """Ratchet undocumented production `unsafe {` blocks against `unsafe_safety_baseline.json`."""
    bp = baseline_path if baseline_path is not None else (root / UNSAFE_SAFETY_BASELINE_REL)
    if not bp.is_file():
        if not require_empty_baseline:
            return []
        baseline: dict[str, object] = {}
    else:
        baseline = json.loads(bp.read_text(encoding="utf-8"))
        if not isinstance(baseline, dict):
            return [f"{bp.as_posix()}: expected JSON object mapping path -> max_undocumented"]

    errors: list[str] = []
    if require_empty_baseline and baseline:
        entries = ", ".join(sorted(baseline.keys()))
        errors.append(
            f"{UNSAFE_SAFETY_BASELINE_REL}: baseline must remain empty (0 entries; found {len(baseline)}: {entries})"
        )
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
                f"(actual={actual[rel]}, ceiling={limit}; run `python3 tools/hygiene_check.py --tighten-baseline`)"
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
    depth = 0
    pending: list[object] | None = None  # [name, start_line, paren_depth]
    active: list[list[object]] = []  # [name, start_line, outer_depth]
    results: dict[str, int] = {}
    for line_no, _raw, code, delims in _iter_prod_lines_with_delims(path):
        if pending is None:
            m = FN_START_RE.match(code)
            if m:
                pending = [m.group(1), line_no, 0]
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
    require_empty_baseline: bool = False,
) -> list[str]:
    """Ratchet oversized production functions against `fn_size_baseline.json`."""
    bp = baseline_path if baseline_path is not None else (root / FN_SIZE_BASELINE_REL)
    if not bp.is_file():
        if not require_empty_baseline:
            return []
        baseline: dict[str, object] = {}
    else:
        baseline = json.loads(bp.read_text(encoding="utf-8"))
        if not isinstance(baseline, dict):
            return [f"{bp.as_posix()}: expected JSON object mapping path::fn -> max_lines"]

    errors: list[str] = []
    if require_empty_baseline and baseline:
        entries = ", ".join(sorted(baseline.keys()))
        errors.append(
            f"{FN_SIZE_BASELINE_REL}: baseline must remain empty (0 entries; found {len(baseline)}: {entries})"
        )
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
                f"(actual={actual[key]}, ceiling={limit}; run `python3 tools/hygiene_check.py --tighten-baseline`)"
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


def check_unsafe_policy(root: pathlib.Path, members: list[str]) -> list[str]:
    """Verify every workspace crate root declares an explicit unsafe-code policy (no `confined`)."""
    tools_dir = str(pathlib.Path(__file__).resolve().parent.parent)
    if tools_dir not in sys.path:
        sys.path.insert(0, tools_dir)
    import workspace_graph as wg

    errors: list[str] = []
    for member in sorted(members):
        if wg.detect_unsafe_policy(root, member) == "confined":
            errors.append(
                f"{member}: crate root lacks an explicit unsafe-code policy "
                "(expected forbid(unsafe_code), deny(unsafe_code), or "
                "deny(clippy::undocumented_unsafe_blocks, ...))"
            )
    return errors
