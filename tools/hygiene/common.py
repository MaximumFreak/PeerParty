"""Shared constants, Rust literal/comment scanners, and violation helpers."""

from __future__ import annotations

import contextlib
import contextvars
import dataclasses
import pathlib
import re
import sys
from collections.abc import Iterator

_TOOLS_DIR = str(pathlib.Path(__file__).resolve().parent.parent)
if _TOOLS_DIR not in sys.path:
    sys.path.insert(0, _TOOLS_DIR)

from workspace_graph import ROOT_DEFAULT  # noqa: E402, F401

FILE_SIZE_BASELINE_REL = "tools/file_size_baseline.json"
UNSAFE_SAFETY_BASELINE_REL = "tools/unsafe_safety_baseline.json"
FN_SIZE_BASELINE_REL = "tools/fn_size_baseline.json"
DEFAULT_MAX_FILE_LINES = 1000
DEFAULT_MAX_FN_LINES = 250
HEADROOM_SLACK = 25
ROOT_DOC_FILES = (
    "AGENTS.md",
    "README.md",
    "LEGAL.md",
    "SECURITY.md",
    "CONTRIBUTING.md",
    "CHANGELOG.md",
    "THIRD-PARTY-NOTICES.md",
)
DOC_PATH_EXT_RE = r"\.(?:rs|py|ps1|sh|json|txt|glsl|vert|frag|toml|yml|yaml|lock|md)"
UNSAFE_BLOCK_RE = re.compile(r"\bunsafe\s*\{")
FN_START_RE = re.compile(
    r'^\s*(?:pub(?:\([^)]*\))?\s+)?(?:default\s+)?(?:const\s+)?(?:async\s+)?(?:unsafe\s+)?(?:extern\s+"[^"]+"\s+)?fn\s+([A-Za-z_][A-Za-z0-9_]*)\b'
)

REQUIRED_FILES = (
    "LICENSE",
    "LEGAL.md",
    "README.md",
    "SECURITY.md",
    "CONTRIBUTING.md",
    "AGENTS.md",
    "THIRD-PARTY-NOTICES.md",
    "crates/hooks/hook_photon/src/photon/LICENSE-Luxon",
    "vendor/retour/LICENSE",
)

BANNED_EXTENSIONS = frozenset(
    {
        ".exe",
        ".dll",
        ".pdb",
        ".lib",
        ".exp",
        ".sys",
        ".bin",
        ".dat",
        ".pak",
        ".zip",
        ".7z",
        ".rar",
        ".tar",
        ".gz",
        ".cab",
        ".msi",
        ".so",
        ".dylib",
        ".obj",
        ".o",
        ".a",
    }
)

FFI_ALLOWLIST = frozenset(
    {
        ("crates/hooks/hook/src/lib.rs", "DllMain"),
        ("crates/hooks/hook/src/curl/mod.rs", "setopt"),
        ("crates/hooks/hook/src/curl/mod.rs", "read_wrap"),
        ("crates/hooks/hook/src/curl/mod.rs", "write_wrap"),
        ("crates/hooks/hook/src/curl/mod.rs", "reset"),
        ("crates/hooks/hook/src/curl/mod.rs", "cleanup"),
        ("crates/hooks/hook/src/sys/swap.rs", "chained_get_proc"),
        ("crates/hooks/hook_rt/src/sys/hook/mod.rs", "on_enter"),
        # Non-hook/non-vk OS callbacks (Win32 wndprocs, EnumWindows, hooks, X11 error & signal handlers).
        ("crates/app/app/src/backend/windows/tree.rs", "each"),
        ("crates/app/app/src/platform/windows.rs", "each"),
        ("crates/app/app/src/ui/shell_win/wnd_proc.rs", "wnd_proc"),
        ("crates/app/display/src/desktop.rs", "each"),
        ("crates/app/display/src/window.rs", "proc"),
        ("crates/app/display/src/x11/ffi.rs", "ignore_x11_error"),
        ("crates/app/host/src/compositor/win/input.rs", "proc"),
        ("crates/app/input/src/input.rs", "keyboard"),
        ("crates/app/input/src/input.rs", "mouse_proc"),
        ("crates/app/input/src/input_hub/raw.rs", "proc"),
        ("crates/app/rt/src/display.rs", "each"),
        ("crates/app/rt/src/linux_display/xrandr.rs", "ignore_x11_error"),
        ("crates/app/rt/src/linux_display/xrandr.rs", "log_x11_io_error"),
        ("crates/app/rt/src/logging_crash.rs", "handle_fatal_signal"),
        ("crates/core/core/src/sys/windows.rs", "each"),
    }
)

ENV_ALLOWLIST = frozenset({"crates/core/protocol/src/env.rs"})

RAW_COM_REFCOUNT_ALLOWLIST = frozenset({"crates/core/base/src/com.rs"})

OWN_SOCKET_ALLOWLIST = frozenset(
    {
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
        # Test port-availability probe in core (sockets close immediately).
        ("crates/core/core/src/test_ports.rs", "tcp"),
        ("crates/core/core/src/test_ports.rs", "udp"),
        # Loopback relay listener registered via inner.register_tunnel instead of own::tcp().
        ("crates/core/core/src/lan/relay.rs", "tcp"),
        # Ephemeral IPv6 route/source-IP probe (socket dropped immediately).
        ("crates/core/core/src/inet/shared.rs", "udp"),
        # Ephemeral internet path probe sockets (dropped after probe finishes).
        ("crates/core/core/src/inet/probe.rs", "udp"),
        # Ephemeral UPnP/NAT-PMP/SSDP router probe sockets.
        ("crates/core/core/src/inet/portmap.rs", "udp"),
    }
)

TEST_ENV_MUTATION_ALLOWLIST = frozenset(
    {
        # Single unit test that saves and restores COUCH before returning.
        "crates/app/rt/src/shell_state.rs",
    }
)

TEST_ENV_MUTATION_RE = re.compile(r"\b(?:std::)?env::(?:set_var|remove_var)\s*\(")

REDACT_ALLOWLIST: frozenset[tuple[str, str]] = frozenset()

RAW_BIND_RE = re.compile(r"\b(TcpListener|UdpSocket)::bind\s*\(")
OWN_REG_TCP_RE = re.compile(r"\bown::tcp\s*\(")
OWN_REG_UDP_RE = re.compile(r"\bown::udp\s*\(")
LOG_OR_NOTE_RE = re.compile(
    r"(?:\b(?:log|print|eprint|println|eprintln|write|writeln|dbg|info|warn|error|debug|trace)!\s*[\(\[\{]|\btracing::[A-Za-z_][A-Za-z0-9_]*!\s*[\(\[\{]|\bnote\s*\()"
)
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
RAW_COM_REFCOUNT_RE = re.compile(r"\.(?:AddRef|Release)\s*\(")
STALE_SCRIPT_PATH_RE = re.compile(r"(?<![A-Za-z0-9_./\\-])launcher[\\/][A-Za-z0-9_.]")
CI_IMAGE_TAG_RE = re.compile(
    r'ghcr\.io/maximumfreak/peerparty-ci-linux:([^\s"\'@]+)(?:@([^\s"\']+))?'
)
CROSS_CRATE_REACH_RE = re.compile(
    r'(?:#\[path\s*=\s*"([^"]+)"\]|\binclude_(?:str|bytes)!\s*\(\s*"([^"]+)"\s*\))'
)
OR_ELSE_FALLBACK_RE = re.compile(r"\.or_else\s*\(\s*\|[^|]*\|\s*\Z")
_VIOLATION_LOC_RE = re.compile(r"^([A-Za-z0-9_./\\-]+):(\d+)(?::|\s)\s*(.*)$")


def _skip_block_comment(line: str, i: int, block_depth: int) -> tuple[int, int]:
    """Advance `i` through a nested `/* ... */` block comment."""
    n = len(line)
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
    return i, block_depth


def _scan_rust_line(
    line: str,
    block_depth: int = 0,
    raw_hashes: int | None = None,
) -> tuple[str, int, int, str, int, int | None]:
    """Strip line/block comments outside literals and collect `{`/`}` counts and `()[]{};` delims.

    Tracks nested `/* ... */` block comments (`block_depth`) and multi-line raw strings
    (`raw_hashes`) across lines. String/raw-string/char literals are preserved verbatim in the
    returned code string so downstream literal-matching regexes continue to work.
    """
    n = len(line)
    if (
        block_depth == 0
        and raw_hashes is None
        and "/" not in line
        and '"' not in line
        and "'" not in line
    ):
        opens = line.count("{")
        closes = line.count("}")
        fast_delims = "".join(ch for ch in line if ch in "()[]{};")
        return line, opens, closes, fast_delims, 0, None

    i = 0
    opens = 0
    closes = 0
    delims: list[str] = []
    code_parts: list[str] | None = None
    chunk_start = 0

    if raw_hashes is not None:
        end_tok = '"' + ("#" * raw_hashes)
        k = line.find(end_tok)
        if k == -1:
            masked = " " * (len(line) - 1) + "\n" if line.endswith("\n") else " " * len(line)
            return masked, 0, 0, "", 0, raw_hashes
        i = k + len(end_tok)
        code_parts = [" " * i]
        chunk_start = i
        raw_hashes = None

    while i < n:
        ch = line[i]
        # Inside a nested block comment.
        if block_depth > 0:
            if code_parts is None:
                code_parts = [line[:chunk_start]]
            comment_start = i
            i, block_depth = _skip_block_comment(line, i, block_depth)
            code_parts.append(" " * (i - comment_start))
            chunk_start = i
            continue
        # Line comment outside literals.
        if ch == "/" and i + 1 < n and line[i + 1] == "/":
            if code_parts is None:
                return line[:i], opens, closes, "".join(delims), 0, None
            code_parts.append(line[chunk_start:i])
            return "".join(code_parts), opens, closes, "".join(delims), 0, None
        # Block comment start outside literals.
        if ch == "/" and i + 1 < n and line[i + 1] == "*":
            if code_parts is None:
                code_parts = [line[:i]]
            else:
                code_parts.append(line[chunk_start:i])
            comment_start = i
            i, block_depth = _skip_block_comment(line, i + 2, 1)
            code_parts.append(" " * (i - comment_start))
            chunk_start = i
            continue
        # Raw string literal: track unclosed multi-line raw strings via `raw_hashes`.
        raw = _raw_string_hashes(line, i)
        if raw is not None:
            content_start, hashes = raw
            end_tok = '"' + ("#" * hashes)
            k = line.find(end_tok, content_start)
            if k != -1:
                i = k + len(end_tok)
                continue
            raw_hashes = hashes
            break
        # Normal/byte string or char literal.
        if ch in ('"', "'"):
            lit_end = _skip_rust_literal(line, i)
            if lit_end is not None:
                i = lit_end
                continue
        if ch == "{":
            opens += 1
        elif ch == "}":
            closes += 1
        if ch in "()[]{};":
            delims.append(ch)
        i += 1
    if code_parts is None:
        return line, opens, closes, "".join(delims), block_depth, raw_hashes
    code_parts.append(line[chunk_start:])
    return "".join(code_parts), opens, closes, "".join(delims), block_depth, raw_hashes


def _scan_code_line(line: str) -> tuple[str, int, int]:
    """Strip comments outside literals and count `{`/`}` outside string/char literals."""
    code, opens, closes, _, _, _ = _scan_rust_line(line)
    return code, opens, closes


def _scan_fn_delims(line: str) -> str:
    """Return `()[]{};` tokens outside comments and string/char/raw-string literals."""
    _, _, _, delims, _, _ = _scan_rust_line(line)
    return delims


def is_test_file(path: pathlib.Path, rel: str | None = None) -> bool:
    """Return True for dedicated Rust test files or files inside a `tests/` directory."""
    name = path.name
    rel_posix = (rel if rel is not None else path.as_posix()).replace("\\", "/")
    return (
        name == "tests.rs"
        or name.endswith("_tests.rs")
        or name.startswith("tests_")
        or "_tests_" in name
        or "/tests/" in rel_posix
    )


@dataclasses.dataclass
class _CachedFile:
    text: str
    lines: list[str] | None = None
    prod_lines_with_delims: tuple[tuple[int, str, str, str], ...] | None = None


_FILE_CACHE: contextvars.ContextVar[dict[pathlib.Path, _CachedFile] | None] = (
    contextvars.ContextVar("hygiene_file_cache", default=None)
)


@contextlib.contextmanager
def file_cache() -> Iterator[dict[pathlib.Path, _CachedFile]]:
    """Scope an in-memory file text and Rust lexer cache to a single hygiene run."""
    cache: dict[pathlib.Path, _CachedFile] = {}
    token = _FILE_CACHE.set(cache)
    try:
        yield cache
    finally:
        _FILE_CACHE.reset(token)


def _get_cached_entry(path: pathlib.Path) -> _CachedFile | None:
    cache = _FILE_CACHE.get()
    if cache is None:
        return None
    key = path.resolve()
    entry = cache.get(key)
    if entry is None:
        entry = _CachedFile(text=path.read_text(encoding="utf-8"))
        cache[key] = entry
    return entry


def read_cached_text(path: pathlib.Path) -> str:
    """Read UTF-8 file text, reusing the active `file_cache()` entry when enabled."""
    entry = _get_cached_entry(path)
    if entry is None:
        return path.read_text(encoding="utf-8")
    return entry.text


def read_cached_lines(path: pathlib.Path) -> list[str]:
    """Read UTF-8 lines via `str.splitlines()`, reusing `file_cache()` when enabled."""
    entry = _get_cached_entry(path)
    if entry is None:
        return path.read_text(encoding="utf-8").splitlines()
    if entry.lines is None:
        entry.lines = entry.text.splitlines()
    return entry.lines


def _scan_prod_lines_with_delims(lines: list[str]) -> Iterator[tuple[int, str, str, str]]:
    """Yield (line_no, raw_line, code_without_comments, delims) outside #[cfg(test)] items."""
    if any(l.strip().startswith("#![cfg(test)]") for l in lines[:20]):
        return
    in_test_item = False
    test_brace_depth = 0
    test_paren_depth = 0
    seen_test_brace = False
    has_block_kw = False
    block_depth = 0
    raw_hashes: int | None = None
    for i, line in enumerate(lines, 1):
        was_in_raw = raw_hashes is not None
        code, line_opens, line_closes, delims, block_depth, raw_hashes = _scan_rust_line(
            line, block_depth, raw_hashes
        )
        if not in_test_item:
            m = None if was_in_raw else CFG_TEST_RE.match(code)
            if m:
                in_test_item = True
                test_brace_depth = 0
                test_paren_depth = 0
                seen_test_brace = False
                has_block_kw = False
                after = code[m.end() :]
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
                elif not has_block_kw and test_paren_depth == 0 and after.rstrip().endswith(","):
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
        yield i, line, code, delims


def _iter_prod_lines_with_delims(path: pathlib.Path) -> Iterator[tuple[int, str, str, str]]:
    """Yield (line_no, raw_line, code_without_comments, delims) outside #[cfg(test)] items."""
    entry = _get_cached_entry(path)
    if entry is None:
        yield from _scan_prod_lines_with_delims(path.read_text(encoding="utf-8").splitlines())
        return
    if entry.prod_lines_with_delims is None:
        if entry.lines is None:
            entry.lines = entry.text.splitlines()
        entry.prod_lines_with_delims = tuple(_scan_prod_lines_with_delims(entry.lines))
    yield from entry.prod_lines_with_delims


def iter_prod_lines(path: pathlib.Path) -> Iterator[tuple[int, str, str]]:
    """Yield (line_no, raw_line, code_without_comments) outside #[cfg(test)] items."""
    for i, line, code, _ in _iter_prod_lines_with_delims(path):
        yield i, line, code


def _raw_string_hashes(text: str, i: int) -> tuple[int, int] | None:
    """If a Rust raw string (`r`, `br`, `cr`) starts at `i`, return `(open_end, hashes)`."""
    n = len(text)
    ch = text[i]
    if i > 0 and (text[i - 1].isalnum() or text[i - 1] == "_"):
        return None
    if ch == "r":
        prefix_len = 1
    elif ch in ("b", "c") and i + 1 < n and text[i + 1] == "r":
        prefix_len = 2
    else:
        return None
    j = i + prefix_len
    while j < n and text[j] == "#":
        j += 1
    if j < n and text[j] == '"':
        return j + 1, j - (i + prefix_len)
    return None


def _skip_rust_literal(text: str, i: int) -> int | None:
    """If a Rust raw/normal string or char literal starts at `i`, return index right after it."""
    n = len(text)
    ch = text[i]
    # Raw string literal: r"...", r#"..."#, br"...", br#"..."#, cr"...", cr#"..."#.
    raw = _raw_string_hashes(text, i)
    if raw is not None:
        content_start, hashes = raw
        end_tok = '"' + ("#" * hashes)
        k = text.find(end_tok, content_start)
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
            if end_q != -1 and end_q - i <= 11:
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
    return end == len(s) and s[0] in ('"', "r", "b")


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
                return text[open_idx + 1 : i], i + 1
        i += 1
    return text[open_idx + 1 :], n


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
                return text[start + 1 : i]
        i += 1
    return None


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
