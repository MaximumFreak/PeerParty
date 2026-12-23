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
    _mask_rust_literals,
    _split_top_level_args,
    iter_prod_lines,
)


def _scan_own_socket_counts(path: pathlib.Path) -> tuple[list[int], list[int], int, int]:
    """Return (tcp_bind_lines, udp_bind_lines, own_tcp_count, own_udp_count) for prod lines.

    Fallback chains like `TcpListener::bind(a).or_else(|_| TcpListener::bind(b))` create at most
    one socket and count as a single bind site.
    """
    prod_lines = [(line_no, _mask_rust_literals(code)) for line_no, _, code in iter_prod_lines(path)]
    masked_joined = "\n".join(text for _, text in prod_lines)
    line_nos = [line_no for line_no, _ in prod_lines]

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

    own_tcp_count = len(OWN_REG_TCP_RE.findall(masked_joined))
    own_udp_count = len(OWN_REG_UDP_RE.findall(masked_joined))
    return tcp_binds, udp_binds, own_tcp_count, own_udp_count


def check_own_socket_registration(
    root: pathlib.Path,
    hook_src_dirs: list[str],
    *,
    allowlist: frozenset[tuple[str, str]] = OWN_SOCKET_ALLOWLIST,
) -> list[str]:
    """Flag raw TcpListener::bind / UdpSocket::bind in prod hook*/src/ without own::tcp/udp."""
    errors: list[str] = []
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
        tcp_binds, udp_binds, own_tcp, own_udp = _scan_own_socket_counts(p)
        bind_count = len(tcp_binds) if proto == "tcp" else len(udp_binds)
        own_count = own_tcp if proto == "tcp" else own_udp
        if bind_count == 0:
            errors.append(f"Stale own_socket_allowlist entry ({expected_bind} not found): {rel}")
        elif own_count >= bind_count:
            errors.append(f"Stale own_socket_allowlist entry (own::{proto}() now called): {rel}")

    for src_rel in hook_src_dirs:
        src_dir = root / src_rel
        if not src_dir.is_dir():
            continue
        for f in sorted(src_dir.rglob("*.rs")):
            rel = f.relative_to(root).as_posix()
            if "test" in f.name or "/tests/" in rel:
                continue
            tcp_binds, udp_binds, own_tcp, own_udp = _scan_own_socket_counts(f)
            if len(tcp_binds) > own_tcp and (rel, "tcp") not in allowlist:
                if own_tcp == 0:
                    errors.append(
                        f"{rel}:{tcp_binds[0]}: TcpListener::bind without own::tcp() registration"
                    )
                else:
                    errors.append(
                        f"{rel}:{tcp_binds[own_tcp]}: {len(tcp_binds)} TcpListener::bind call(s) "
                        f"but only {own_tcp} own::tcp() registration(s)"
                    )
            if len(udp_binds) > own_udp and (rel, "udp") not in allowlist:
                if own_udp == 0:
                    errors.append(
                        f"{rel}:{udp_binds[0]}: UdpSocket::bind without own::udp() registration"
                    )
                else:
                    errors.append(
                        f"{rel}:{udp_binds[own_udp]}: {len(udp_binds)} UdpSocket::bind call(s) "
                        f"but only {own_udp} own::udp() registration(s)"
                    )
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
    """Flag log!/note() calls in prod core/src and hook*/src formatting raw peer addr/ip vars."""
    errors: list[str] = []
    for src_rel in src_dirs:
        src_dir = root / src_rel
        if not src_dir.is_dir():
            continue
        for f in sorted(src_dir.rglob("*.rs")):
            rel = f.relative_to(root).as_posix()
            if "test" in f.name or "/tests/" in rel:
                continue
            raw_lines = f.read_text(encoding="utf-8").splitlines()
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
