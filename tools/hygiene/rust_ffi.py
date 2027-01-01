"""Rust FFI boundary, COM refcount, LastErrorGuard, and cross-crate reach checks."""

from __future__ import annotations

import pathlib
import re

from .common import (
    CROSS_CRATE_REACH_RE,
    FFI_ALLOWLIST,
    FFI_FN_PREFIX_RE,
    RAW_COM_REFCOUNT_ALLOWLIST,
    RAW_COM_REFCOUNT_RE,
    _mask_rust_literals,
    _scan_rust_line,
    _skip_rust_literal,
    is_test_file,
    iter_prod_lines,
    read_cached_lines,
    read_cached_text,
)
from .rust_sizes import _iter_src_rs_files, iter_fn_scopes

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

_LIVE_LAST_ERROR_GUARD_RE = re.compile(
    r"\blet\s+_[A-Za-z0-9_]+\s*(?::\s*[^=;]+)?\s*=\s*(?:[A-Za-z_][A-Za-z0-9_]*::)*LastErrorGuard::(?:new|default)\s*\(\s*\)\s*;"
)

_HOOK_ON_ENTER_REL = "crates/hooks/hook_rt/src/sys/hook/mod.rs"


def _check_on_enter_last_error_guard(root: pathlib.Path) -> list[str]:
    """Ensure `hook_rt::sys::hook::on_enter` retains a live `LastErrorGuard`."""
    p = root / _HOOK_ON_ENTER_REL
    if not p.is_file():
        return []
    fn_scopes, _ = iter_fn_scopes(p, mask_literals=True)
    for name, start_line, _, fn_lines in fn_scopes:
        if name != "on_enter":
            continue
        body = "\n".join(code for _, code in fn_lines)
        if not _LIVE_LAST_ERROR_GUARD_RE.search(body):
            return [
                f"{_HOOK_ON_ENTER_REL}:{start_line}: on_enter must bind a live `LastErrorGuard::new()` before logging/TLS"
            ]
        return []
    return [f"{_HOOK_ON_ENTER_REL}: missing `on_enter` function for LastErrorGuard check"]


def check_last_error_guard(
    root: pathlib.Path,
    hook_src_dirs: list[str],
) -> list[str]:
    """Flag `LastErrorGuard::new()`/`default()` dropped immediately (`let _ = ...;`, `let _: ... = ...;`, `drop(...)`, or bare statement), and ensure `hook_rt::sys::hook::on_enter` keeps one."""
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
    hits.extend(_check_on_enter_last_error_guard(root))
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
