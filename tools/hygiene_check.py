#!/usr/bin/env python3
"""Repository hygiene checks for PeerParty (run in CI and locally)."""

from __future__ import annotations

import pathlib
import re
import subprocess
import sys
import tomllib
from typing import Iterator

ROOT_DEFAULT = pathlib.Path(__file__).resolve().parent.parent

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
    ("hook/src/sys/swap.rs", "chained_get_proc"),
})

ENV_ALLOWLIST = frozenset({"protocol/src/env.rs", "core/src/env.rs"})

TEST_MOD_RE = re.compile(r"(?m)^\s*#\[cfg\(test\)\]\s*(?:#\[[^\]]*\]\s*)*mod\s+\w+")
FFI_FN_PREFIX_RE = re.compile(
    r"ffi_fn!\s*\{\s*(?:on_panic\s*=\s*[^;]+;\s*)?(?://[^\n]*\n\s*|#\[[^\]]*\]\s*)*\Z"
)
CFG_TEST_RE = re.compile(r"^\s*#\[cfg\((?:test|all\(test\b[^)]*\))\)\]")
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


def iter_prod_lines(path: pathlib.Path) -> Iterator[tuple[int, str, str]]:
    """Yield (line_no, raw_line, code_without_line_comment) outside #[cfg(test)] items."""
    lines = path.read_text(encoding="utf-8").splitlines()
    if any(l.strip().startswith("#![cfg(test)]") for l in lines[:20]):
        return
    in_test_item = False
    test_brace_depth = 0
    seen_test_brace = False
    for i, line in enumerate(lines, 1):
        code = line.split("//", 1)[0]
        if not in_test_item:
            m = CFG_TEST_RE.match(code)
            if m:
                in_test_item = True
                test_brace_depth = 0
                seen_test_brace = False
                after = code[m.end():]
                opens = after.count("{")
                closes = after.count("}")
                if opens > 0:
                    seen_test_brace = True
                    test_brace_depth += opens - closes
                    if test_brace_depth <= 0:
                        in_test_item = False
                elif ";" in after:
                    in_test_item = False
                continue
        else:
            opens = code.count("{")
            closes = code.count("}")
            if opens > 0:
                seen_test_brace = True
            test_brace_depth += opens - closes
            if (seen_test_brace and test_brace_depth <= 0) or (not seen_test_brace and ";" in code):
                in_test_item = False
            continue
        yield i, line, code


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

    bare_ffi = []
    for src_rel in [*hook_src_dirs, *vk_src_dirs]:
        is_vk = src_rel == "vk_layer/src"
        pat = (
            r'(?m)^[ \t]*(?:pub(?:\([^)]*\))?\s+)?(?:unsafe\s+)?extern\s+"[^"]+"\s+fn\s+(\w+)'
            if is_vk
            else r'(?m)^(?:pub(?:\([^)]*\))?\s+)?(?:unsafe\s+)?extern\s+"[^"]+"\s+fn\s+(\w+)'
        )
        for f in sorted((root / src_rel).rglob("*.rs")):
            if "test" in f.name:
                continue
            text = f.read_text(encoding="utf-8")
            tm = TEST_MOD_RE.search(text) if is_vk else re.search(r"(?m)^\s*#\[cfg\(test\)\]", text)
            prod = text[:tm.start()] if tm else text
            rel = f.relative_to(root).as_posix()
            for m in re.finditer(pat, prod):
                if (rel, m.group(1)) in FFI_ALLOWLIST:
                    continue
                if is_vk and FFI_FN_PREFIX_RE.search(prod[:m.start()]):
                    continue
                snip = prod[m.end():m.end() + 300]
                semi, brace = snip.find(";"), snip.find("{")
                if brace != -1 and (semi == -1 or brace < semi):
                    ln = prod[:m.start()].count("\n") + 1
                    bare_ffi.append(f"{rel}:{ln} {m.group(1)}")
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

    print("Hygiene checks passed.")


def main(argv: list[str] | None = None) -> int:
    root = pathlib.Path(argv[0]) if argv else ROOT_DEFAULT
    check_repo(root)
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
