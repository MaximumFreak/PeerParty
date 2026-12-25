"""Security and privacy hygiene checks (own-socket registration and IP redaction)."""

from __future__ import annotations

import pathlib
import re

from .common import (
    ARG_RAW_ADDR_RE,
    INLINE_RAW_ADDR_FMT_RE,
    LOG_OR_NOTE_RE,
    OR_ELSE_FALLBACK_RE,
    OWN_REG_TCP_RE,
    OWN_REG_UDP_RE,
    OWN_SOCKET_ALLOWLIST,
    RAW_BIND_RE,
    REDACT_ALLOWLIST,
    SENSITIVE_ADDR_VAR_NAMES,
    _extract_balanced_call,
    _is_bare_string_literal,
    _iter_prod_lines_with_delims,
    _mask_rust_literals,
    _split_top_level_args,
    FN_START_RE,
    is_test_file,
    iter_prod_lines,
    read_cached_lines,
    read_cached_text,
)


def _scan_own_socket_scopes(
    path: pathlib.Path,
) -> list[tuple[str, list[int], list[int], int, int]]:
    """Return per-function `(fn_name, tcp_binds, udp_binds, own_tcp, own_udp)` for prod lines.

    Fallback chains like `TcpListener::bind(a).or_else(|_| TcpListener::bind(b))` create at most
    one socket and count as a single bind site. Binds outside any detected `fn` body are grouped
    under `"<module>"`.
    """
    depth = 0
    pending: list[object] | None = None  # [name, paren_depth]
    active: list[list[object]] = []  # [name, outer_depth, lines_list]
    scopes: list[tuple[str, list[tuple[int, str]]]] = []
    module_lines: list[tuple[int, str]] = []

    for line_no, _raw, code, delims in _iter_prod_lines_with_delims(path):
        masked = _mask_rust_literals(code)
        if pending is None:
            m = FN_START_RE.match(code)
            if m:
                pending = [m.group(1), 0]
        target_lines = active[-1][2] if active else module_lines  # type: ignore[assignment]
        opened_fn_lines: list[tuple[int, str]] | None = None
        for ch in delims:
            if pending is not None:
                pdepth = int(pending[1])  # type: ignore[arg-type]
                if ch in "([":
                    pending[1] = pdepth + 1
                elif ch in ")]":
                    pending[1] = max(0, pdepth - 1)
                elif pdepth == 0 and ch == "{":
                    fn_lines_new: list[tuple[int, str]] = []
                    active.append([pending[0], depth, fn_lines_new])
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
                while active and depth <= int(active[-1][1]):  # type: ignore[arg-type]
                    name, _, fn_lines = active.pop()
                    scopes.append((str(name), fn_lines))  # type: ignore[arg-type]
        if opened_fn_lines is not None:
            opened_fn_lines.append((line_no, masked))
        else:
            target_lines.append((line_no, masked))

    while active:
        name, _, fn_lines = active.pop()
        scopes.append((str(name), fn_lines))  # type: ignore[arg-type]
    if module_lines:
        scopes.append(("<module>", module_lines))

    results: list[tuple[str, list[int], list[int], int, int]] = []
    for name, fn_lines in scopes:
        if not fn_lines:
            continue
        masked_joined = "\n".join(text for _, text in fn_lines)
        line_nos = [ln for ln, _ in fn_lines]
        tcp_binds: list[int] = []
        udp_binds: list[int] = []
        for m in RAW_BIND_RE.finditer(masked_joined):
            prefix = masked_joined[max(0, m.start() - 64):m.start()]
            if OR_ELSE_FALLBACK_RE.search(prefix):
                continue
            idx = masked_joined.count("\n", 0, m.start())
            ln = line_nos[idx]
            if m.group(1) == "TcpListener":
                tcp_binds.append(ln)
            elif m.group(1) == "UdpSocket":
                udp_binds.append(ln)
        own_tcp = len(OWN_REG_TCP_RE.findall(masked_joined))
        own_udp = len(OWN_REG_UDP_RE.findall(masked_joined))
        if tcp_binds or udp_binds or own_tcp or own_udp:
            results.append((name, tcp_binds, udp_binds, own_tcp, own_udp))
    return results


def _scan_own_socket_counts(path: pathlib.Path) -> tuple[list[int], list[int], int, int]:
    """Return (tcp_bind_lines, udp_bind_lines, own_tcp_count, own_udp_count) for prod lines.

    Fallback chains like `TcpListener::bind(a).or_else(|_| TcpListener::bind(b))` create at most
    one socket and count as a single bind site.
    """
    tcp_binds: list[int] = []
    udp_binds: list[int] = []
    own_tcp_count = 0
    own_udp_count = 0
    for _, t_b, u_b, o_t, o_u in _scan_own_socket_scopes(path):
        tcp_binds.extend(t_b)
        udp_binds.extend(u_b)
        own_tcp_count += o_t
        own_udp_count += o_u
    tcp_binds.sort()
    udp_binds.sort()
    return tcp_binds, udp_binds, own_tcp_count, own_udp_count


def _find_unregistered_own_sockets_from_scopes(
    scopes: list[tuple[str, list[int], list[int], int, int]], rel: str
) -> tuple[list[str], list[str]]:
    """Return `(tcp_errors, udp_errors)` checking each pre-scanned function scope."""
    tcp_errors: list[str] = []
    udp_errors: list[str] = []
    for fn_name, tcp_binds, udp_binds, own_tcp, own_udp in scopes:
        scope_label = "" if fn_name == "<module>" else f" in `{fn_name}()`"
        if len(tcp_binds) > own_tcp:
            if own_tcp == 0:
                tcp_errors.append(
                    f"{rel}:{tcp_binds[0]}: TcpListener::bind without own::tcp() registration{scope_label}"
                )
            else:
                tcp_errors.append(
                    f"{rel}:{tcp_binds[own_tcp]}: {len(tcp_binds)} TcpListener::bind call(s) "
                    f"but only {own_tcp} own::tcp() registration(s){scope_label}"
                )
        if len(udp_binds) > own_udp:
            if own_udp == 0:
                udp_errors.append(
                    f"{rel}:{udp_binds[0]}: UdpSocket::bind without own::udp() registration{scope_label}"
                )
            else:
                udp_errors.append(
                    f"{rel}:{udp_binds[own_udp]}: {len(udp_binds)} UdpSocket::bind call(s) "
                    f"but only {own_udp} own::udp() registration(s){scope_label}"
                )
    return tcp_errors, udp_errors


def _find_unregistered_own_sockets(
    path: pathlib.Path, rel: str
) -> tuple[list[str], list[str]]:
    """Return `(tcp_errors, udp_errors)` checking each function scope independently."""
    return _find_unregistered_own_sockets_from_scopes(_scan_own_socket_scopes(path), rel)


def check_own_socket_registration(
    root: pathlib.Path,
    hook_src_dirs: list[str],
    *,
    allowlist: frozenset[tuple[str, str]] = OWN_SOCKET_ALLOWLIST,
) -> list[str]:
    """Flag raw TcpListener::bind / UdpSocket::bind in prod hook*/src/ without own::tcp/udp.

    Checked per function scope so an `own::tcp()`/`own::udp()` call in one function cannot mask
    an unregistered bind in another.
    """
    errors: list[str] = []
    scope_cache: dict[str, list[tuple[str, list[int], list[int], int, int]]] = {}
    for rel, proto in sorted(allowlist):
        if proto not in ("tcp", "udp"):
            errors.append(f"Invalid own_socket_allowlist proto `{proto}` for {rel}")
            continue
        p = root / rel
        if not p.is_file():
            errors.append(f"Stale own_socket_allowlist path (file missing): {rel}")
            continue
        expected_cls = "TcpListener" if proto == "tcp" else "UdpSocket"
        expected_bind = f"{expected_cls}::bind"
        if rel not in scope_cache:
            scope_cache[rel] = _scan_own_socket_scopes(p)
        scopes = scope_cache[rel]
        bind_count = sum(len(t_b if proto == "tcp" else u_b) for _, t_b, u_b, _, _ in scopes)
        tcp_errs, udp_errs = _find_unregistered_own_sockets_from_scopes(scopes, rel)
        unreg = tcp_errs if proto == "tcp" else udp_errs
        if bind_count == 0:
            errors.append(f"Stale own_socket_allowlist entry ({expected_bind} not found): {rel}")
        elif not unreg:
            errors.append(f"Stale own_socket_allowlist entry (own::{proto}() now called): {rel}")

    for src_rel in hook_src_dirs:
        src_dir = root / src_rel
        if not src_dir.is_dir():
            continue
        for f in sorted(src_dir.rglob("*.rs")):
            rel = f.relative_to(root).as_posix()
            if is_test_file(f, rel):
                continue
            if rel in scope_cache:
                tcp_errs, udp_errs = _find_unregistered_own_sockets_from_scopes(
                    scope_cache[rel], rel
                )
            else:
                raw_text = read_cached_text(f)
                if "bind" not in raw_text and "own::" not in raw_text:
                    continue
                tcp_errs, udp_errs = _find_unregistered_own_sockets(f, rel)
            if tcp_errs and (rel, "tcp") not in allowlist:
                errors.extend(tcp_errs)
            if udp_errs and (rel, "udp") not in allowlist:
                errors.extend(udp_errs)
    return errors


def _strip_redact_and_safe_addr_calls(text: str) -> str:
    """Remove redact::*(...) calls and safe .port()/.is_*() accesses on address variables."""
    out = text
    # Strip balanced redact::fn(...) invocations.
    while True:
        m = re.search(r"\bredact::[A-Za-z_][A-Za-z0-9_]*\s*\(", out)
        if not m:
            break
        start = m.start()
        depth = 0
        end = len(out)
        for idx in range(m.end() - 1, len(out)):
            if out[idx] == "(":
                depth += 1
            elif out[idx] == ")":
                depth -= 1
                if depth == 0:
                    end = idx + 1
                    break
        out = out[:start] + out[end:]
    # Strip safe non-address accessors like peer_addr.port(), peer_addr.is_ipv4().
    out = re.sub(
        rf"\b{SENSITIVE_ADDR_VAR_NAMES}\.(?:port|is_ipv4|is_ipv6|is_loopback|is_unspecified)\s*\(\)",
        "",
        out,
    )
    return out


def check_ip_redaction(
    root: pathlib.Path,
    src_dirs: list[str],
    *,
    allowlist: frozenset[tuple[str, str]] = REDACT_ALLOWLIST,
) -> list[str]:
    """Flag log!/note()/eprintln!/tracing::* calls formatting raw peer addr/ip vars.

    Heuristic scope: matches variable names listed in `SENSITIVE_ADDR_VAR_NAMES` (e.g.
    `peer_addr`, `remote_ip`, `client_addr`) rather than performing full type or dataflow
    analysis, so renamed locals or struct fields are not tracked automatically.
    """
    errors: list[str] = []
    for src_rel in src_dirs:
        src_dir = root / src_rel
        if not src_dir.is_dir():
            continue
        for f in sorted(src_dir.rglob("*.rs")):
            rel = f.relative_to(root).as_posix()
            if is_test_file(f, rel):
                continue
            raw_lines = read_cached_lines(f)
            prod_lines = [""] * len(raw_lines)
            for line_no, _, code in iter_prod_lines(f):
                prod_lines[line_no - 1] = code
            prod = "\n".join(prod_lines)
            masked_prod = _mask_rust_literals(prod)
            pos = 0
            while True:
                m = LOG_OR_NOTE_RE.search(masked_prod, pos)
                if not m:
                    break
                ln = prod[:m.start()].count("\n") + 1
                open_idx = m.end() - 1
                is_note = m.group(0).lstrip().startswith("note")
                args_str, end_pos = _extract_balanced_call(prod, open_idx)
                pos = end_pos
                top_args = _split_top_level_args(args_str)
                # 1. Direct inline format interpolation `{peer_addr}` etc. inside string literals.
                flagged_var: str | None = None
                for sm in re.finditer(r'"((?:\\.|[^"\\])*)"', args_str):
                    for fm in INLINE_RAW_ADDR_FMT_RE.finditer(sm.group(1)):
                        var = fm.group(1)
                        # Skip `{var}` only when a top-level argument binds it to `redact::...`.
                        if any(
                            re.match(rf"^\s*{re.escape(var)}\s*=\s*redact::", arg)
                            for arg in top_args[1:]
                        ):
                            continue
                        flagged_var = var
                        break
                    if flagged_var is not None:
                        break
                # 2. Bare variable arguments outside string literals and outside redact::*(...).
                if flagged_var is None:
                    if len(top_args) == 1 and is_note and not _is_bare_string_literal(top_args[0]):
                        sanitized = _strip_redact_and_safe_addr_calls(_mask_rust_literals(top_args[0]))
                        am = ARG_RAW_ADDR_RE.search(sanitized)
                        if am:
                            flagged_var = am.group(1)
                    elif len(top_args) > 1:
                        rest_parts = []
                        for arg in top_args[1:]:
                            masked_arg = _mask_rust_literals(arg)
                            sanitized_arg = _strip_redact_and_safe_addr_calls(masked_arg)
                            sanitized_arg = re.sub(r"^\s*[A-Za-z_][A-Za-z0-9_]*\s*=", "", sanitized_arg)
                            rest_parts.append(sanitized_arg)
                        am = ARG_RAW_ADDR_RE.search(", ".join(rest_parts))
                        if am:
                            flagged_var = am.group(1)
                if flagged_var is not None and (rel, flagged_var) not in allowlist:
                    errors.append(
                        f"{rel}:{ln}: unredacted `{flagged_var}` in log!/note() (use redact::*)"
                    )
    return errors
