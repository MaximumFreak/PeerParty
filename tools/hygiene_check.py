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
ROOT_DOC_FILES = ("AGENTS.md", "README.md", "LEGAL.md", "SECURITY.md", "CONTRIBUTING.md")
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
    "crates/hooks/hook_photon/src/photon/LICENSE-Luxon",
    "vendor/retour/LICENSE",
)

BANNED_EXTENSIONS = frozenset({
    ".exe", ".dll", ".pdb", ".lib", ".exp", ".sys", ".bin", ".dat", ".pak",
    ".zip", ".7z", ".rar", ".tar", ".gz", ".cab", ".msi", ".so", ".dylib",
    ".obj", ".o", ".a",
})

FFI_ALLOWLIST = frozenset({
    ("crates/hooks/hook/src/lib.rs", "DllMain"),
    ("crates/hooks/hook/src/curl/mod.rs", "setopt"),
    ("crates/hooks/hook/src/curl/mod.rs", "read_wrap"),
    ("crates/hooks/hook/src/curl/mod.rs", "write_wrap"),
    ("crates/hooks/hook/src/curl/mod.rs", "reset"),
    ("crates/hooks/hook/src/curl/mod.rs", "cleanup"),
    ("crates/hooks/hook/src/sys/swap.rs", "chained_get_proc"),
    ("crates/hooks/hook_rt/src/sys/hook/mod.rs", "on_enter"),
})

ENV_ALLOWLIST = frozenset({"crates/core/protocol/src/env.rs"})

OWN_SOCKET_ALLOWLIST = frozenset({
    # Photon's game-facing server sockets intentionally accept peer traffic via the forwarder.
    ("crates/hooks/hook_photon/src/photon/host.rs", "tcp"),
    ("crates/hooks/hook_photon/src/photon/host.rs", "udp"),
    # Ephemeral port-free check and route/source-IP probe (sockets dropped immediately).
    ("crates/hooks/hook_photon/src/photon/mod.rs", "udp"),
    # Ephemeral 0.0.0.0:0 route/source-IP probe (socket dropped immediately).
    ("crates/hooks/hook_demonware/src/demonware/mod.rs", "udp"),
    # Ephemeral 0.0.0.0:0 route/source-IP probe (socket dropped immediately).
    ("crates/hooks/hook_steam/src/steam/gs/mod.rs", "udp"),
    # Ephemeral 0.0.0.0:0 route/source-IP probe (socket dropped immediately).
    ("crates/hooks/hook_ubisoft/src/ubisoft/mod.rs", "udp"),
    # UGS relay UDP socket explicitly omits own::udp so remote peers can reach it via forwarder.
    ("crates/hooks/hook_ugs/src/ugs/relay.rs", "udp"),
})

REDACT_ALLOWLIST: frozenset[tuple[str, str]] = frozenset()

RAW_BIND_RE = re.compile(r"\b(TcpListener|UdpSocket)::bind\s*\(")
OWN_REG_TCP_RE = re.compile(r"\bown::tcp\s*\(")
OWN_REG_UDP_RE = re.compile(r"\bown::udp\s*\(")
LOG_OR_NOTE_RE = re.compile(r"(?:\blog!\s*[\(\[\{]|\bnote\s*\()")
SENSITIVE_ADDR_VAR_NAMES = (
    r"(?:peer_addr|remote_addr|src_addr|dst_addr|from_addr|client_addr|socket_addr|"
    r"peer_ip|remote_ip|src_ip|dst_ip|from_ip|client_ip|public_ip|public_addr|"
    r"external_addr|external_ip|wan_ip|wan_addr)"
)
INLINE_RAW_ADDR_FMT_RE = re.compile(rf"\{{\s*({SENSITIVE_ADDR_VAR_NAMES})(?::[^}}]*)?\}}")
ARG_RAW_ADDR_RE = re.compile(rf"(?<![A-Za-z0-9_.:])({SENSITIVE_ADDR_VAR_NAMES})(?![A-Za-z0-9_])")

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
    pat = r'(?m)^[ \t]*(?:pub(?:\([^)]*\))?\s+)?(?:unsafe\s+)?extern\s+"[^"]+"\s+fn\s+(\w+)'
    for src_rel in [*hook_src_dirs, *vk_src_dirs]:
        src_dir = root / src_rel
        if not src_dir.is_dir():
            continue
        for f in sorted(src_dir.rglob("*.rs")):
            rel = f.relative_to(root).as_posix()
            if "test" in f.name or "/tests/" in rel:
                continue
            raw_lines = f.read_text(encoding="utf-8").splitlines()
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


def check_doc_paths(root: pathlib.Path, members: list[str]) -> list[str]:
    """Verify repo-relative and shorthand crate paths in Markdown docs exist."""
    leaf_to_member: dict[str, str] = {}
    for m in members:
        leaf = m.rsplit("/", 1)[-1]
        if leaf != m:
            leaf_to_member[leaf] = m
    known_prefixes = set(members) | set(leaf_to_member.keys()) | {"crates", "tools", "tests", "vendor"}
    prefixes = sorted(known_prefixes, key=len, reverse=True)
    alt = "|".join(re.escape(p) for p in prefixes)
    path_re = re.compile(rf"(?<![A-Za-z0-9_./\\-])(?:{alt})[\\/][A-Za-z0-9_./\\-]+{DOC_PATH_EXT_RE}")
    backtick_re = re.compile(r"`([A-Za-z0-9_./\\-]+/[A-Za-z0-9_./\\-]*)`")

    def _path_exists(target: str) -> bool:
        if (root / target).exists():
            return True
        if target in leaf_to_member and (root / leaf_to_member[target]).exists():
            return True
        if "/" in target:
            top, rest = target.split("/", 1)
            mapped = leaf_to_member.get(top)
            if mapped and (root / mapped / rest).exists():
                return True
        return False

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
                if not _path_exists(target):
                    errors.append(f"{rel_doc}:{ln}: broken path `{target}`")
            for m in backtick_re.finditer(line):
                raw = m.group(1).replace("\\", "/")
                if any(tok in raw for tok in ("*", "<", ">", "...")) or raw.startswith("/"):
                    continue
                target = raw.rstrip("/")
                if not target or target in seen or ".." in target.split("/"):
                    continue
                top = target.split("/", 1)[0]
                if top not in known_prefixes:
                    continue
                seen.add(target)
                if not _path_exists(target):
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
    if "test" in path.name or "/tests/" in rel_posix:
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
    if "test" in path.name or "/tests/" in rel_posix:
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


def _skip_rust_literal(text: str, i: int) -> int | None:
    """If a Rust raw/normal string or char literal starts at `i`, return index right after it."""
    n = len(text)
    ch = text[i]
    # Raw string literal: r"...", r#"..."#, br"...", br#"..."#.
    if ch == "r" and (i == 0 or not (text[i - 1].isalnum() or text[i - 1] == "_")):
        j = i + 1
        while j < n and text[j] == "#":
            j += 1
        if j < n and text[j] == '"':
            hashes = j - (i + 1)
            end_tok = '"' + ("#" * hashes)
            k = text.find(end_tok, j + 1)
            return n if k == -1 else k + len(end_tok)
    if (
        ch == "b"
        and i + 1 < n
        and text[i + 1] == "r"
        and (i == 0 or not (text[i - 1].isalnum() or text[i - 1] == "_"))
    ):
        j = i + 2
        while j < n and text[j] == "#":
            j += 1
        if j < n and text[j] == '"':
            hashes = j - (i + 2)
            end_tok = '"' + ("#" * hashes)
            k = text.find(end_tok, j + 1)
            return n if k == -1 else k + len(end_tok)
    # Normal/byte string literal.
    if ch == '"':
        j = i + 1
        while j < n:
            if text[j] == "\\" and j + 1 < n:
                j += 2
                continue
            if text[j] == '"':
                return j + 1
            j += 1
        return n
    # Char literal (avoid swallowing Rust lifetimes like `'a` or `'static`).
    if ch == "'":
        if i + 2 < n and text[i + 1] == "\\":
            end_q = text.find("'", i + 3)
            if end_q != -1 and end_q - i <= 10:
                return end_q + 1
        elif i + 2 < n and text[i + 2] == "'":
            return i + 3
    return None


def _mask_rust_literals(text: str) -> str:
    """Replace Rust string/raw-string/char literals with spaces, preserving newlines and length."""
    n = len(text)
    out: list[str] = []
    i = 0
    while i < n:
        end = _skip_rust_literal(text, i)
        if end is not None:
            seg = text[i:end]
            out.append("".join("\n" if c == "\n" else " " for c in seg))
            i = end
            continue
        out.append(text[i])
        i += 1
    return "".join(out)


def _strip_rust_line_comments(text: str) -> str:
    """Strip `//` line comments outside Rust string/raw-string/char literals."""
    n = len(text)
    out: list[str] = []
    i = 0
    while i < n:
        ch = text[i]
        if ch == "/" and i + 1 < n and text[i + 1] == "/":
            nl = text.find("\n", i + 2)
            if nl == -1:
                break
            out.append("\n")
            i = nl + 1
            continue
        end = _skip_rust_literal(text, i)
        if end is not None:
            out.append(text[i:end])
            i = end
            continue
        out.append(ch)
        i += 1
    return "".join(out)


def _split_top_level_args(args_str: str) -> list[str]:
    """Split call arguments on top-level commas (outside nested `()`, `[]`, `{}`, and literals)."""
    args: list[str] = []
    start = 0
    depth = 0
    i = 0
    n = len(args_str)
    while i < n:
        end = _skip_rust_literal(args_str, i)
        if end is not None:
            i = end
            continue
        ch = args_str[i]
        if ch in "([{":
            depth += 1
        elif ch in ")]}":
            depth = max(0, depth - 1)
        elif ch == "," and depth == 0:
            args.append(args_str[start:i])
            start = i + 1
        i += 1
    tail = args_str[start:]
    if tail.strip() or args:
        args.append(tail)
    return args


def _is_bare_string_literal(expr: str) -> bool:
    """Return True if `expr` (stripped) is a single Rust string/raw-string literal."""
    s = expr.strip()
    if not s:
        return False
    end = _skip_rust_literal(s, 0)
    return end == len(s) and s[0] in ('"', 'r', 'b')


OR_ELSE_FALLBACK_RE = re.compile(r"\.or_else\s*\(\s*\|[^|]*\|\s*\Z")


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


def _extract_balanced_call(text: str, open_idx: int) -> tuple[str, int]:
    """Extract call arguments from `(`, `[`, or `{` at `open_idx` to matching close delimiter."""
    open_ch = text[open_idx]
    close_ch = {"(": ")", "[": "]", "{": "}"}[open_ch]
    depth = 0
    i = open_idx
    n = len(text)
    while i < n:
        end = _skip_rust_literal(text, i)
        if end is not None:
            i = end
            continue
        ch = text[i]
        if ch == open_ch:
            depth += 1
        elif ch == close_ch:
            depth -= 1
            if depth == 0:
                return text[open_idx + 1:i], i + 1
        i += 1
    return text[open_idx + 1:], n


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


def _extract_rust_block(text: str, marker: str) -> str | None:
    """Return contents inside the first `[...]` or `{...}` block after `marker`."""
    idx = text.find(marker)
    if idx == -1:
        return None
    open_ch = "[" if marker.rstrip().endswith("[") else "{"
    close_ch = "]" if open_ch == "[" else "}"
    start = text.find(open_ch, idx + len(marker) - 1)
    if start == -1:
        return None
    depth = 0
    i = start
    n = len(text)
    while i < n:
        ch = text[i]
        if ch == "/" and i + 1 < n and text[i + 1] == "/":
            nl = text.find("\n", i + 2)
            i = n if nl == -1 else nl + 1
            continue
        if ch == "/" and i + 1 < n and text[i + 1] == "*":
            end_c = text.find("*/", i + 2)
            i = n if end_c == -1 else end_c + 2
            continue
        end = _skip_rust_literal(text, i)
        if end is not None:
            i = end
            continue
        if ch == open_ch:
            depth += 1
        elif ch == close_ch:
            depth -= 1
            if depth == 0:
                return text[start + 1:i]
        i += 1
    return None


def _parse_hub_modules(hub_text: str, table_name: str) -> list[str]:
    """Extract top-level module names from `pub static <table_name>: ... = &[ &crate::<mod>::... ];`."""
    m = re.search(rf"pub\s+static\s+{re.escape(table_name)}\s*:[^=]+=\s*&\[", hub_text)
    if not m:
        return []
    body = _extract_rust_block(hub_text[m.end() - 1:], "[")
    if body is None:
        return []
    code = re.sub(r"//[^\n]*", "", body)
    return re.findall(r"&crate::([a-z_][a-z0-9_]*)::", code)


def check_catalog_sync(root: pathlib.Path) -> list[str]:
    """Verify protocol/src/catalog.rs stays in sync with hub, watch, and detect/compat."""
    errors: list[str] = []
    catalog_path = root / "crates" / "core" / "protocol" / "src" / "catalog.rs"
    hub_path = root / "crates" / "hooks" / "hook" / "src" / "hub" / "mod.rs"
    detect_path = root / "crates" / "core" / "protocol" / "src" / "detect.rs"
    watch_sdk_path = root / "crates" / "hooks" / "hook" / "src" / "watch" / "sdk.rs"

    for p in (catalog_path, hub_path, detect_path, watch_sdk_path):
        if not p.is_file():
            errors.append(f"catalog sync: missing required file {p.relative_to(root).as_posix()}")
    if errors:
        return errors

    cat_text = _strip_rust_line_comments(catalog_path.read_text(encoding="utf-8"))
    layers_body = _extract_rust_block(cat_text, "pub const LAYERS: &[LayerEntry] = &[")
    sdks_body = _extract_rust_block(cat_text, "pub const SDKS: &[SdkEntry] = &[")
    if layers_body is None:
        return ["catalog sync: could not parse LAYERS in protocol/src/catalog.rs"]
    if sdks_body is None:
        return ["catalog sync: could not parse SDKS in protocol/src/catalog.rs"]

    layer_ids: list[str] = []
    for m in re.finditer(r'(?:service|general)\s*\(\s*"([^"]+)"|\bid:\s*"([^"]+)"', layers_body):
        layer_ids.append(m.group(1) or m.group(2))
    layer_set = set(layer_ids)
    if len(layer_ids) != len(layer_set):
        dups = sorted({x for x in layer_ids if layer_ids.count(x) > 1})
        errors.append(f"protocol/src/catalog.rs: duplicate LAYERS ids: {', '.join(dups)}")

    # Parse SDKS entries.
    https_expected: set[str] = set()
    invites_expected: set[str] = set()
    sdk_layers: set[str] = set()
    sdk_ids: list[str] = []
    for entry in sdks_body.split("SdkEntry {")[1:]:
        id_m = re.search(r'\bsdk\(\s*"([^"]+)"', entry)
        if not id_m:
            continue
        sid = id_m.group(1)
        sdk_ids.append(sid)
        layer_m = re.search(r'\blayer:\s*Some\("([^"]+)"\)', entry)
        slayer = layer_m.group(1) if layer_m else None
        if slayer is not None:
            sdk_layers.add(slayer)
            if slayer not in layer_set:
                errors.append(f"protocol/src/catalog.rs: SDK `{sid}` references unknown layer `{slayer}`")
        if re.search(r"\buses_https:\s*true\b", entry) and slayer is not None:
            https_expected.add(slayer)
        if re.search(r"\bis_lobby_carrier:\s*true\b", entry) and slayer is not None:
            invites_expected.add(slayer)

    if len(sdk_ids) != len(set(sdk_ids)):
        dups = sorted({x for x in sdk_ids if sdk_ids.count(x) > 1})
        errors.append(f"protocol/src/catalog.rs: duplicate SDKS ids: {', '.join(dups)}")

    # Verify hook/src/hub/mod.rs tables against catalog.rs.
    hub_text = _strip_rust_line_comments(hub_path.read_text(encoding="utf-8"))
    hub_https = set(_parse_hub_modules(hub_text, "HTTPS"))
    hub_dns = set(_parse_hub_modules(hub_text, "DNS"))
    hub_schannel = set(_parse_hub_modules(hub_text, "SCHANNEL"))
    hub_invites = set(_parse_hub_modules(hub_text, "INVITES"))

    for missing in sorted(https_expected - hub_https):
        errors.append(f"hook/src/hub/mod.rs: HTTPS missing catalog uses_https layer `{missing}`")
    for extra in sorted(hub_https - https_expected):
        errors.append(f"hook/src/hub/mod.rs: HTTPS has layer `{extra}` not marked uses_https in catalog.rs")
    for missing in sorted(hub_https - hub_dns):
        errors.append(f"hook/src/hub/mod.rs: DNS missing HTTPS service `{missing}`")
    for extra in sorted(hub_dns - layer_set):
        errors.append(f"hook/src/hub/mod.rs: DNS has unknown catalog layer `{extra}`")
    for extra in sorted(hub_schannel - hub_https):
        errors.append(f"hook/src/hub/mod.rs: SCHANNEL has `{extra}` missing from HTTPS")
    for missing in sorted(invites_expected - hub_invites):
        errors.append(f"hook/src/hub/mod.rs: INVITES missing catalog is_lobby_carrier layer `{missing}`")
    for extra in sorted(hub_invites - layer_set):
        errors.append(f"hook/src/hub/mod.rs: INVITES has unknown catalog layer `{extra}`")

    # Verify protocol/src/detect.rs (re-exported by scan/src/compat.rs).
    detect_text = _strip_rust_line_comments(detect_path.read_text(encoding="utf-8"))
    enum_body = _extract_rust_block(detect_text, "pub enum DetectedSdk {")
    all_body = _extract_rust_block(detect_text, "pub const ALL: &[DetectedSdk] = &[")
    layer_fn_m = re.search(r"pub\s+fn\s+layer\s*\(\s*self\s*\)\s*->\s*&'static\s+str\s*\{", detect_text)
    if enum_body is None or all_body is None or not layer_fn_m:
        errors.append("protocol/src/detect.rs: could not parse DetectedSdk enum/ALL/layer()")
    else:
        variants = re.findall(r"(?m)^\s*([A-Z][A-Za-z0-9_]*)\s*,", enum_body)
        all_variants = re.findall(r"DetectedSdk::([A-Z][A-Za-z0-9_]*)", all_body)
        if set(variants) != set(all_variants):
            missing = sorted(set(variants) - set(all_variants))
            extra = sorted(set(all_variants) - set(variants))
            if missing:
                errors.append(f"protocol/src/detect.rs: DetectedSdk::ALL missing {', '.join(missing)}")
            if extra:
                errors.append(f"protocol/src/detect.rs: DetectedSdk::ALL has unknown {', '.join(extra)}")
        layer_block = _extract_rust_block(detect_text[layer_fn_m.start():], "{") or ""
        for var, lid in re.findall(r'DetectedSdk::([A-Z][A-Za-z0-9_]*)\s*=>\s*"([^"]+)"', layer_block):
            if lid not in layer_set:
                errors.append(f"protocol/src/detect.rs: DetectedSdk::{var} maps to unknown layer `{lid}`")

    # Verify hook/src/watch/sdk.rs shares catalog anti-cheat list and labels every Sdk variant.
    watch_text = _strip_rust_line_comments(watch_sdk_path.read_text(encoding="utf-8"))
    if "catalog::is_anticheat_name" not in watch_text:
        errors.append("hook/src/watch/sdk.rs: must delegate is_anticheat() to catalog::is_anticheat_name")
    wsdk_body = _extract_rust_block(watch_text, "pub enum Sdk {")
    wlabel_m = re.search(r"pub\s+fn\s+label\s*\(\s*sdk:\s*Sdk\s*\)\s*->\s*&'static\s+str\s*\{", watch_text)
    if wsdk_body is None or not wlabel_m:
        errors.append("hook/src/watch/sdk.rs: could not parse Sdk enum or label()")
    else:
        wvariants = re.findall(r"(?m)^\s*([A-Z][A-Za-z0-9_]*)\s*,", wsdk_body)
        wlabel_block = _extract_rust_block(watch_text[wlabel_m.start():], "{") or ""
        wlabeled = re.findall(r"Sdk::([A-Z][A-Za-z0-9_]*)\s*=>", wlabel_block)
        missing_labels = sorted(set(wvariants) - set(wlabeled))
        if missing_labels:
            errors.append(f"hook/src/watch/sdk.rs: label() missing {', '.join(missing_labels)}")

    # Verify every SDK layer in protocol/src/catalog.rs has a heading in docs/design.md.
    design_path = root / "docs" / "design.md"
    if not design_path.is_file():
        errors.append("catalog sync: missing required file docs/design.md")
    else:
        design_text = design_path.read_text(encoding="utf-8")
        front_ends_m = re.search(r"(?ms)^## Front ends\b(.*?)(?=^## |\Z)", design_text)
        section_text = front_ends_m.group(1) if front_ends_m else design_text
        headings = re.findall(r"(?m)^###\s+(.+)$", section_text)
        headings_lower = "\n".join(headings).lower()
        for slayer in sorted(sdk_layers):
            if not re.search(rf"\b{re.escape(slayer)}\b|hook_{re.escape(slayer)}\b", headings_lower):
                errors.append(
                    f"docs/design.md: Front ends section missing documentation heading for SDK layer `{slayer}`"
                )

    return errors


def check_unsafe_policy(root: pathlib.Path, members: list[str]) -> list[str]:
    """Verify every workspace crate root declares an explicit unsafe-code policy (no `confined`)."""
    tools_dir = str(pathlib.Path(__file__).resolve().parent)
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


def check_workspace_parity(root: pathlib.Path, members: list[str]) -> list[str]:
    """Verify workspace_graph classification sets and build_support/workspace.rs stay in sync."""
    tools_dir = str(pathlib.Path(__file__).resolve().parent)
    if tools_dir not in sys.path:
        sys.path.insert(0, tools_dir)
    import workspace_graph as wg

    errors: list[str] = []
    member_names = {m.rsplit("/", 1)[-1] for m in members}
    stale_app = sorted(wg.APP_MEMBERS - member_names)
    if stale_app:
        errors.append(
            f"tools/workspace_graph.py: stale APP_MEMBERS entries not in Cargo.toml: {', '.join(stale_app)}"
        )
    stale_linux = sorted(wg.LINUX_ONLY_MEMBERS - member_names)
    if stale_linux:
        errors.append(
            f"tools/workspace_graph.py: stale LINUX_ONLY_MEMBERS entries not in Cargo.toml: {', '.join(stale_linux)}"
        )
    overlap = sorted(wg.APP_MEMBERS & wg.LINUX_ONLY_MEMBERS)
    if overlap:
        errors.append(
            f"tools/workspace_graph.py: overlap between APP_MEMBERS and LINUX_ONLY_MEMBERS: {', '.join(overlap)}"
        )

    ws_rs_path = root / "crates" / "app" / "app" / "build_support" / "workspace.rs"
    if ws_rs_path.is_file():
        ws_rs = ws_rs_path.read_text(encoding="utf-8")
        m = re.search(r"const ROOT_WATCH_FILES: &\[&str\] = &\[(.*?)\];", ws_rs, re.S)
        if not m:
            errors.append(
                "crates/app/app/build_support/workspace.rs: missing ROOT_WATCH_FILES constant"
            )
        else:
            rs_watch = set(re.findall(r'"([^"]+)"', m.group(1)))
            expected_watch = set(wg.HOOK_ROOT_FILES) | {"vendor"}
            if rs_watch != expected_watch:
                missing = sorted(expected_watch - rs_watch)
                extra = sorted(rs_watch - expected_watch)
                parts = []
                if missing:
                    parts.append(f"missing {missing}")
                if extra:
                    parts.append(f"extra {extra}")
                errors.append(
                    "crates/app/app/build_support/workspace.rs: ROOT_WATCH_FILES out of sync with "
                    f"tools/workspace_graph.py HOOK_ROOT_FILES ({'; '.join(parts)})"
                )
    return errors


_VIOLATION_LOC_RE = re.compile(r"^([A-Za-z0-9_./\\-]+):(\d+)(?::|\s)\s*(.*)$")


def _make_violation(rule: str, raw: str, fix_cmd: str = "") -> dict[str, object]:
    m = _VIOLATION_LOC_RE.match(raw)
    if m:
        return {
            "rule": rule,
            "file": m.group(1).replace("\\", "/"),
            "line": int(m.group(2)),
            "message": m.group(3) or raw,
            "fix_cmd": fix_cmd,
        }
    return {
        "rule": rule,
        "file": "",
        "line": None,
        "message": raw,
        "fix_cmd": fix_cmd,
    }


def check_repo(
    root: pathlib.Path = ROOT_DEFAULT,
    *,
    check_git_tracked: bool = True,
    as_json: bool = False,
) -> list[dict[str, object]]:
    violations: list[dict[str, object]] = []
    messages: list[tuple[str, list[str]]] = []

    def record(rule: str, header: str, items: list[str], fix_cmd: str = "") -> None:
        if not items:
            return
        messages.append((header, items))
        for item in items:
            violations.append(_make_violation(rule, item, fix_cmd))

    missing = [f for f in REQUIRED_FILES if not (root / f).is_file()]
    if missing:
        record("required-files", "Missing required files", missing)

    if check_git_tracked:
        tracked = subprocess.check_output(["git", "-C", str(root), "ls-files"], text=True).splitlines()
        bad = [p for p in tracked if pathlib.Path(p).suffix.lower() in BANNED_EXTENSIONS]
        if bad:
            record("banned-extensions", "Banned binary or archive files tracked in git", bad)

    cargo_toml = root / "Cargo.toml"
    members: list[str] = []
    ws: dict[str, object] = {}
    if not cargo_toml.is_file():
        record("workspace-members", "Cargo.toml missing", ["Cargo.toml"])
    else:
        ws = tomllib.loads(cargo_toml.read_text(encoding="utf-8"))
        ws_tbl = ws.get("workspace", {})
        if isinstance(ws_tbl, dict):
            raw_members = ws_tbl.get("members", [])
            if isinstance(raw_members, list):
                members = [str(m) for m in raw_members]
        if not members:
            record("workspace-members", "Cargo.toml: empty [workspace].members", ["Cargo.toml: empty [workspace].members"])

    if members:
        if len(members) != len(set(members)):
            dups = sorted({m for m in members if members.count(m) > 1})
            record(
                "workspace-members",
                "Cargo.toml: duplicate workspace members",
                [f"Cargo.toml: duplicate member `{m}`" for m in dups],
            )

        member_errors: list[str] = []
        for member in members:
            member_dir = root / member
            if not member_dir.is_dir():
                member_errors.append(f"{member}: workspace member directory missing on disk")
                continue
            manifest = member_dir / "Cargo.toml"
            if not manifest.is_file():
                member_errors.append(f"{member}/Cargo.toml: missing manifest on disk")
                continue
            if not (member_dir / "src").is_dir():
                member_errors.append(f"{member}/src: missing src/ directory on disk")
            text = manifest.read_text(encoding="utf-8")
            if not re.search(r"(?m)^license(\.workspace)?\s*=", text):
                member_errors.append(f"{member}/Cargo.toml: missing license field")
        record("workspace-members", "Workspace member errors", member_errors)

        disk_crates = sorted(
            {
                *(p.parent.relative_to(root).as_posix() for p in root.glob("*/Cargo.toml")),
                *(p.parent.relative_to(root).as_posix() for p in root.glob("crates/*/*/Cargo.toml")),
            }
        )
        ws_tbl = ws.get("workspace", {})
        excludes = set(ws_tbl.get("exclude", [])) if isinstance(ws_tbl, dict) else set()
        orphan_crates = sorted(set(disk_crates) - set(members) - excludes)
        record(
            "orphan-crates",
            "Workspace crate directories missing from Cargo.toml [workspace].members",
            orphan_crates,
        )

        def _mname(m: str) -> str:
            return m.rsplit("/", 1)[-1]

        hook_members = sorted(m for m in members if _mname(m) == "hook" or _mname(m).startswith("hook_"))
        hook_src_dirs = [f"{m}/src" for m in hook_members]
        vk_members = [m for m in members if _mname(m) == "vk_layer"]
        vk_src_dirs = [f"{m}/src" for m in vk_members]
        all_src_dirs = sorted(f"{m}/src" for m in members)

        core_member = next((m for m in members if _mname(m) == "core"), "crates/core/core")
        hook_rt_src = next((f"{m}/src" for m in hook_members if _mname(m) == "hook_rt"), None)

        expected_scan_names = {"base", "core", "protocol", "vk_proto"}
        expected_scan_crates = {
            *(m for m in members if _mname(m) in expected_scan_names),
            *hook_members,
        }
        missing_unwrap_coverage = sorted(
            m for m in expected_scan_crates if f"{m}/src" not in all_src_dirs
        )
        record(
            "unwrap-coverage",
            "Workspace crates missing from brittle .unwrap() hygiene scan",
            missing_unwrap_coverage,
        )
        if hook_rt_src is None or hook_rt_src not in hook_src_dirs:
            record(
                "unwrap-coverage",
                "hook_rt/src missing from hook_src_dirs hygiene scan list",
                ["hook_rt/src missing from hook_src_dirs hygiene scan list"],
            )

        stale_ffi: list[str] = []
        for rel, fn_name in sorted(FFI_ALLOWLIST):
            p = root / rel
            if not p.is_file():
                stale_ffi.append(f"{rel}: stale ffi_allowlist path (file missing)")
            elif not re.search(rf"\bfn\s+{re.escape(fn_name)}\b", p.read_text(encoding="utf-8")):
                stale_ffi.append(f"{rel}: stale ffi_allowlist symbol `{fn_name}` not found")
        record("ffi-allowlist", "Stale FFI allowlist entries", stale_ffi)

        record(
            "bare-ffi",
            "Bare extern FFI entry points in hook/src or vk_layer/src (wrap in ffi_fn!)",
            check_bare_ffi(root, hook_src_dirs, vk_src_dirs),
        )

        # Reject brittle map/option/collection `.unwrap()` calls in production code.
        brittle_unwraps = []
        for src_rel in all_src_dirs:
            src_dir = root / src_rel
            if not src_dir.is_dir():
                continue
            for f in sorted(src_dir.rglob("*.rs")):
                rel = f.relative_to(root).as_posix()
                if "test" in f.name or "/tests/" in rel:
                    continue
                for i, line, code in iter_prod_lines(f):
                    if BRITTLE_UNWRAP_RE.search(code):
                        brittle_unwraps.append(f"{rel}:{i} {line.strip()}")
        record(
            "brittle-unwrap",
            "Brittle map/option .unwrap() in workspace production code",
            brittle_unwraps,
        )

        # Ban raw detour types in production hook*/src/ outside hook_rt/src/.
        raw_detours = []
        for src_rel in hook_src_dirs:
            if src_rel == hook_rt_src:
                continue
            src_dir = root / src_rel
            if not src_dir.is_dir():
                continue
            for f in sorted(src_dir.rglob("*.rs")):
                rel = f.relative_to(root).as_posix()
                if "test" in f.name or "/tests/" in rel:
                    continue
                for i, line, code in iter_prod_lines(f):
                    if RAW_DETOUR_RE.search(code):
                        raw_detours.append(f"{rel}:{i} {line.strip()}")
        record(
            "raw-detour",
            "Raw detour types outside hook_rt/src (use DetourSlot)",
            raw_detours,
        )

        # Ban raw std::sync::Mutex and untraced peerparty_{core,base}::sync::Mutex outside hook_rt/src/.
        untraced_mutexes = []
        for src_rel in hook_src_dirs:
            if src_rel == hook_rt_src:
                continue
            src_dir = root / src_rel
            if not src_dir.is_dir():
                continue
            for f in sorted(src_dir.rglob("*.rs")):
                rel = f.relative_to(root).as_posix()
                if "test" in f.name or "/tests/" in rel:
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
        record(
            "untraced-mutex",
            "Untraced Mutex in hook*/src/ outside hook_rt/src (use traced::Mutex)",
            untraced_mutexes,
        )

        # Enforce centralized PEERPARTY_* environment variable constants.
        missing_env_allowlist = [rel for rel in sorted(ENV_ALLOWLIST) if not (root / rel).is_file()]
        record(
            "env-allowlist",
            "Stale env_allowlist paths (missing on disk)",
            missing_env_allowlist,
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
        record(
            "raw-env-literal",
            "Raw PEERPARTY_* string literals outside protocol/src/env.rs (use peerparty_protocol::env::*)",
            raw_env_lits,
        )

        record("ci-image-tag", "CI Linux image tag drift", check_ci_image_tags(root))
        record("doc-paths", "Broken file paths in Markdown docs", check_doc_paths(root, members))
        record(
            "empty-src-dirs",
            "Empty directories under workspace src/ trees",
            check_empty_src_dirs(root, members),
        )
        record(
            "cross-crate-reach",
            "Cross-crate filesystem reaches detected",
            check_cross_crate_reaches(root, members),
        )
        record(
            "file-size",
            "File size ratchet violations",
            check_file_sizes(root, members, require_empty_baseline=True),
            "python tools/hygiene_check.py --tighten-baseline",
        )
        record(
            "unsafe-safety",
            "Undocumented unsafe block ratchet violations",
            check_unsafe_safety(root, members, require_empty_baseline=True),
            "python tools/hygiene_check.py --tighten-baseline",
        )
        record(
            "unsafe-policy",
            "Unsafe-code policy violations",
            check_unsafe_policy(root, members),
        )
        record(
            "fn-size",
            "Function size ratchet violations",
            check_fn_sizes(root, members, require_empty_baseline=True),
            "python tools/hygiene_check.py --tighten-baseline",
        )
        record(
            "own-socket",
            "Unregistered sockets in hook*/src/ (register with own::tcp/udp)",
            check_own_socket_registration(root, hook_src_dirs),
        )
        record(
            "ip-redaction",
            "Unredacted peer address/IP in log!/note() (use redact::*)",
            check_ip_redaction(root, [f"{core_member}/src", *hook_src_dirs]),
        )
        record("catalog-sync", "Catalog sync violations", check_catalog_sync(root))
        record(
            "workspace-parity",
            "Workspace membership / watch-list parity violations",
            check_workspace_parity(root, members),
        )
        record(
            "architecture-map",
            "Architecture map drift",
            check_architecture_map(root),
            "python tools/workspace_graph.py map --write",
        )

    if as_json:
        print(
            json.dumps(
                {
                    "ok": not violations,
                    "violations": violations,
                },
                indent=2,
            )
        )
        return violations

    if violations:
        for header, items in messages:
            print(f"{header}:\n" + "\n".join(items), file=sys.stderr)
        return violations

    print("Hygiene checks passed.")
    return []


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Repository hygiene checks for PeerParty")
    parser.add_argument("root", nargs="?", type=pathlib.Path, default=ROOT_DEFAULT)
    parser.add_argument(
        "--json",
        action="store_true",
        dest="as_json",
        help="Emit structured JSON {ok, violations} and collect all violations",
    )
    parser.add_argument(
        "--tighten-baseline",
        action="store_true",
        help=(
            "Rewrite tools/file_size_baseline.json, tools/fn_size_baseline.json, "
            "and tools/unsafe_safety_baseline.json to exact current counts"
        ),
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
    violations = check_repo(root, as_json=args.as_json)
    return 1 if violations else 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
