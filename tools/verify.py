#!/usr/bin/env python3
"""Single-command local CI-parity verifier for PeerParty.

Mirrors `.github/workflows/ci.yml` for the changed crates (default) or the full
workspace (`--all`), using `tools/workspace_graph.py` as the single source of truth.
"""

from __future__ import annotations

import argparse
import dataclasses
import json
import os
import pathlib
import re
import shutil
import subprocess
import sys
import time

_TOOLS_DIR = pathlib.Path(__file__).resolve().parent
if str(_TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(_TOOLS_DIR))

import workspace_graph as wg  # noqa: E402

ROOT_DEFAULT = wg.ROOT_DEFAULT

DOC_CRATES_LINUX = frozenset({
    "peerparty_base",
    "peerparty_core",
    "peerparty_protocol",
    "peerparty_vk_proto",
    "peerparty_vk_layer",
    "peerparty_rt",
    "peerparty_input",
    "peerparty_gfx",
    "peerparty_sys",
    "peerparty_ui_kit",
    "peerparty_display",
    "peerparty_layout",
    "peerparty_scan",
    "peerparty_perf",
    "peerparty_overlay",
    "peerparty_steamos",
    "peerparty_shell_ui",
    "peerparty_host",
    "peerparty_hook_rt",
})
DOCTEST_EXCLUDE = frozenset({
    "peerparty",
})


@dataclasses.dataclass(frozen=True)
class Step:
    name: str
    cmd: tuple[str, ...]
    env: dict[str, str] = dataclasses.field(default_factory=dict)

    def to_dict(self) -> dict[str, object]:
        return {"name": self.name, "cmd": list(self.cmd), "env": dict(self.env)}


def _pkg_args(pkgs: list[str]) -> list[str]:
    out: list[str] = []
    for p in pkgs:
        out.extend(["-p", p])
    return out


def _cargo_env() -> dict[str, str]:
    return {
        "PEERPARTY_HOOKS": "none",
        "PEERPARTY_LOOPBACK": "1",
        "PEERPARTY_NO_BUILD_SHA": "1",
    }


def _git_lines(root: pathlib.Path, args: list[str]) -> tuple[int, list[str]]:
    res = subprocess.run(
        ["git", "-C", str(root), *args],
        capture_output=True,
        text=True,
    )
    if res.returncode != 0:
        return res.returncode, []
    return 0, [line.strip() for line in res.stdout.splitlines() if line.strip()]


def detect_changed_files(root: pathlib.Path, base: str) -> list[str]:
    """Collect committed, staged, unstaged, and untracked paths relative to `base`."""
    changed: set[str] = set()
    rc, lines = _git_lines(root, ["diff", "--name-only", f"{base}...HEAD"])
    if rc != 0 and base != "HEAD":
        _, lines = _git_lines(root, ["diff", "--name-only", "HEAD"])
    changed.update(lines)
    for extra in (
        ["diff", "--name-only"],
        ["diff", "--cached", "--name-only"],
        ["ls-files", "--others", "--exclude-standard"],
    ):
        _, lines = _git_lines(root, extra)
        changed.update(lines)
    return sorted(changed)


def detect_i686_target() -> bool:
    rustup = shutil.which("rustup")
    if not rustup:
        return False
    res = subprocess.run(
        [rustup, "target", "list", "--installed"],
        capture_output=True,
        text=True,
    )
    if res.returncode != 0:
        return False
    return "i686-pc-windows-msvc" in res.stdout.splitlines()


def detect_nextest() -> bool:
    return shutil.which("cargo-nextest") is not None


def detect_cargo_deny() -> bool:
    return shutil.which("cargo-deny") is not None


def detect_cargo_machete() -> bool:
    return shutil.which("cargo-machete") is not None


def build_plan(
    graph: wg.WorkspaceGraph,
    *,
    platform_name: str,
    changed_files: list[str] | None,
    run_all: bool,
    include_x86: bool,
    skip_tests: bool,
    has_nextest: bool,
    has_i686_target: bool,
    no_cargo: bool = False,
    has_cargo_deny: bool = False,
    has_cargo_machete: bool = False,
    skip_deny: bool = False,
    skip_machete: bool = False,
    as_json: bool = False,
    python_exe: str = sys.executable,
) -> tuple[dict[str, object], list[Step], list[str]]:
    """Build the ordered CI-parity verification step list without executing anything."""
    event_name = "push" if run_all else "pull_request"
    plan = wg.compute_ci_plan(
        graph,
        event_name=event_name,
        changed_files=None if run_all else (changed_files or []),
        pr_labels=set(),
    )
    core_pkgs: list[str] = list(plan["core_pkgs"])  # type: ignore[arg-type]
    hook_pkgs: list[str] = list(plan["hook_pkgs"])  # type: ignore[arg-type]
    hook_x86_pkgs: list[str] = list(plan["hook_x86_pkgs"])  # type: ignore[arg-type]
    app_pkgs: list[str] = list(plan["app_pkgs"])  # type: ignore[arg-type]
    linux_pkgs: list[str] = list(plan["linux_pkgs"])  # type: ignore[arg-type]

    cargo_env = _cargo_env()
    hygiene_cmd = (
        (python_exe, "tools/hygiene_check.py", "--json")
        if as_json
        else (python_exe, "tools/hygiene_check.py")
    )
    steps: list[Step] = [
        Step("hygiene", hygiene_cmd),
        Step(
            "tools-tests",
            (python_exe, "-m", "unittest", "discover", "-s", "tools", "-p", "test_*.py", "-v"),
        ),
    ]
    warnings: list[str] = []

    if no_cargo:
        return plan, steps, warnings

    steps.append(Step("rustfmt", ("cargo", "fmt", "--all", "--", "--check")))
    steps.append(
        Step(
            "rustfmt-fuzz",
            ("cargo", "fmt", "--manifest-path", "fuzz/Cargo.toml", "--", "--check"),
        )
    )

    if not skip_deny:
        if has_cargo_deny:
            steps.append(
                Step(
                    "cargo-deny",
                    (
                        "cargo",
                        "deny",
                        "check",
                        "licenses",
                        "bans",
                        "sources",
                        "advisories",
                        "--locked",
                    ),
                )
            )
        else:
            warnings.append(
                "Skipping cargo-deny: `cargo-deny` is not installed on PATH."
            )

    if not skip_machete:
        if has_cargo_machete:
            steps.append(Step("cargo-machete", ("cargo", "machete")))
        else:
            warnings.append(
                "Skipping cargo-machete: `cargo-machete` is not installed on PATH."
            )

    is_windows = platform_name.startswith("win")
    is_linux = platform_name.startswith("linux")
    test_runner = (
        ("cargo", "nextest", "run", "--profile", "ci", "--locked")
        if has_nextest
        else ("cargo", "test", "--locked")
    )

    if is_windows:
        core_hook = [*core_pkgs, *hook_pkgs]
        doc_pkgs = [*core_pkgs, *hook_pkgs, *app_pkgs]
        msg_fmt = ("--message-format=json",) if as_json else ()
        if core_hook:
            steps.append(
                Step(
                    "clippy-x64",
                    (
                        "cargo",
                        "clippy",
                        "--locked",
                        "--no-deps",
                        "--all-targets",
                        *msg_fmt,
                        *_pkg_args(core_hook),
                        "--",
                        "-D",
                        "warnings",
                    ),
                    cargo_env,
                )
            )
            steps.append(
                Step(
                    "clippy-lib",
                    (
                        "cargo",
                        "clippy",
                        "--locked",
                        "--no-deps",
                        "--lib",
                        *msg_fmt,
                        *_pkg_args(core_hook),
                        "--",
                        "-D",
                        "warnings",
                        "-D",
                        "dead_code",
                        "-D",
                        "unused_imports",
                    ),
                    cargo_env,
                )
            )
            if doc_pkgs:
                steps.append(
                    Step(
                        "doc-check",
                        ("cargo", "doc", "--locked", "--no-deps", *msg_fmt, *_pkg_args(doc_pkgs)),
                        {**cargo_env, "RUSTDOCFLAGS": "-D warnings"},
                    )
                )
        if hook_x86_pkgs and include_x86:
            if has_i686_target:
                steps.append(
                    Step(
                        "clippy-x86",
                        (
                            "cargo",
                            "clippy",
                            "--locked",
                            "--no-deps",
                            "--all-targets",
                            *msg_fmt,
                            *_pkg_args(hook_x86_pkgs),
                            "--target",
                            "i686-pc-windows-msvc",
                            "--",
                            "-D",
                            "warnings",
                        ),
                        cargo_env,
                    )
                )
            else:
                warnings.append(
                    "Skipping clippy-x86: rustup target `i686-pc-windows-msvc` is not installed "
                    "(run `rustup target add i686-pc-windows-msvc`)."
                )
        if app_pkgs:
            steps.append(
                Step(
                    "clippy-app",
                    (
                        "cargo",
                        "clippy",
                        "--locked",
                        "--no-deps",
                        "--all-targets",
                        *msg_fmt,
                        *_pkg_args(app_pkgs),
                        "--",
                        "-D",
                        "warnings",
                        "-D",
                        "dead_code",
                        "-D",
                        "unused_imports",
                    ),
                    cargo_env,
                )
            )
            if not core_hook and doc_pkgs:
                steps.append(
                    Step(
                        "doc-check",
                        ("cargo", "doc", "--locked", "--no-deps", *msg_fmt, *_pkg_args(doc_pkgs)),
                        {**cargo_env, "RUSTDOCFLAGS": "-D warnings"},
                    )
                )
            steps.append(
                Step(
                    "bin-check",
                    (
                        "cargo",
                        "rustc",
                        "--locked",
                        "-p",
                        "peerparty",
                        "--bin",
                        "peerparty",
                        *msg_fmt,
                        "--",
                        "-D",
                        "dead_code",
                        "-D",
                        "unused_imports",
                    ),
                    cargo_env,
                )
            )
        if not skip_tests:
            test_pkgs = [*core_pkgs, *hook_pkgs, *app_pkgs]
            if test_pkgs:
                steps.append(
                    Step(
                        "tests",
                        (*test_runner, *_pkg_args(test_pkgs)),
                        cargo_env,
                    )
                )
            if hook_x86_pkgs and include_x86 and has_i686_target:
                steps.append(
                    Step(
                        "tests-x86",
                        (
                            *test_runner,
                            "--lib",
                            *_pkg_args(hook_x86_pkgs),
                            "--target",
                            "i686-pc-windows-msvc",
                        ),
                        cargo_env,
                    )
                )
            doctest_pkgs = [p for p in test_pkgs if p not in DOCTEST_EXCLUDE]
            if doctest_pkgs:
                steps.append(
                    Step(
                        "doctests",
                        ("cargo", "test", "--doc", "--locked", *_pkg_args(doctest_pkgs)),
                        cargo_env,
                    )
                )
    elif is_linux:
        pkgs = [*core_pkgs, *linux_pkgs]
        msg_fmt = ("--message-format=json",) if as_json else ()
        if pkgs:
            steps.append(
                Step(
                    "clippy-linux",
                    (
                        "cargo",
                        "clippy",
                        "--locked",
                        "--no-deps",
                        "--all-targets",
                        *msg_fmt,
                        *_pkg_args(pkgs),
                        "--",
                        "-D",
                        "warnings",
                        "-D",
                        "dead_code",
                        "-D",
                        "unused_imports",
                    ),
                    cargo_env,
                )
            )
            doc_pkgs = [p for p in pkgs if p in DOC_CRATES_LINUX]
            if doc_pkgs:
                steps.append(
                    Step(
                        "doc-check",
                        ("cargo", "doc", "--locked", "--no-deps", *msg_fmt, *_pkg_args(doc_pkgs)),
                        {**cargo_env, "RUSTDOCFLAGS": "-D warnings"},
                    )
                )
        if "peerparty" in linux_pkgs:
            steps.append(
                Step(
                    "bin-check",
                    (
                        "cargo",
                        "rustc",
                        "--locked",
                        "-p",
                        "peerparty",
                        "--bin",
                        "peerparty",
                        *msg_fmt,
                        "--",
                        "-D",
                        "dead_code",
                        "-D",
                        "unused_imports",
                    ),
                    cargo_env,
                )
            )
        if not skip_tests and pkgs:
            steps.append(
                Step(
                    "tests",
                    (*test_runner, *_pkg_args(pkgs)),
                    cargo_env,
                )
            )
            doctest_pkgs = [p for p in pkgs if p in DOC_CRATES_LINUX]
            if doctest_pkgs:
                steps.append(
                    Step(
                        "doctests",
                        ("cargo", "test", "--doc", "--locked", *_pkg_args(doctest_pkgs)),
                        cargo_env,
                    )
                )
    else:
        warnings.append(f"Unsupported platform `{platform_name}`: ran hygiene, tools-tests, and rustfmt only.")

    return plan, steps, warnings


def build_fix_steps(
    python_exe: str = sys.executable,
    *,
    no_cargo: bool = False,
) -> list[Step]:
    """Return auto-fix steps executed before verification when `--fix` is supplied."""
    steps: list[Step] = []
    if not no_cargo:
        steps.append(Step("fix-fmt", ("cargo", "fmt", "--all")))
    steps.extend(
        [
            Step("fix-map", (python_exe, "tools/workspace_graph.py", "map", "--write")),
            Step("fix-baseline", (python_exe, "tools/hygiene_check.py", "--tighten-baseline")),
        ]
    )
    return steps


def _format_cmd(cmd: tuple[str, ...]) -> str:
    parts = []
    for tok in cmd:
        if " " in tok:
            parts.append(f'"{tok}"')
        else:
            parts.append(tok)
    return " ".join(parts)


def _extract_hygiene_violations(stdout: str) -> list[dict[str, object]] | None:
    """Parse structured `{ok, violations}` JSON emitted by `hygiene_check.py --json`."""
    raw = (stdout or "").strip()
    if not raw:
        return None
    try:
        data = json.loads(raw)
    except json.JSONDecodeError:
        return None
    if isinstance(data, dict) and isinstance(data.get("violations"), list):
        return data["violations"]
    return None


def parse_cargo_diagnostics(stdout: str) -> list[dict[str, object]]:
    """Parse Cargo `--message-format=json` lines into structured diagnostics.

    Returns a deduplicated list of `{file, line, code, message, suggestion}` dicts
    for compiler warnings and errors.
    """
    diags: list[dict[str, object]] = []
    seen: set[tuple[str, int | None, str, str]] = set()
    for raw_line in (stdout or "").splitlines():
        line = raw_line.strip()
        if not line.startswith("{"):
            continue
        try:
            obj = json.loads(line)
        except json.JSONDecodeError:
            continue
        if not isinstance(obj, dict) or obj.get("reason") != "compiler-message":
            continue
        msg = obj.get("message")
        if not isinstance(msg, dict):
            continue
        level = str(msg.get("level") or "")
        if level not in ("error", "warning") and not level.startswith("error"):
            continue
        code_obj = msg.get("code")
        code = str(code_obj.get("code") or "") if isinstance(code_obj, dict) else ""
        text = str(msg.get("message") or "")
        spans = msg.get("spans")
        primary: dict[str, object] | None = None
        if isinstance(spans, list) and spans:
            primary = next(
                (s for s in spans if isinstance(s, dict) and s.get("is_primary")),
                spans[0] if isinstance(spans[0], dict) else None,
            )
        file_name = (
            str(primary.get("file_name") or "").replace("\\", "/") if primary else ""
        )
        line_no = primary.get("line_start") if primary else None
        if not isinstance(line_no, int):
            line_no = None

        suggestion = ""
        if isinstance(spans, list):
            for sp in spans:
                if isinstance(sp, dict) and sp.get("suggested_replacement"):
                    suggestion = str(sp["suggested_replacement"])
                    break
        if not suggestion:
            children = msg.get("children")
            if isinstance(children, list):
                for child in children:
                    if not isinstance(child, dict):
                        continue
                    if child.get("level") != "help":
                        continue
                    child_spans = child.get("spans")
                    if isinstance(child_spans, list):
                        for sp in child_spans:
                            if isinstance(sp, dict) and sp.get("suggested_replacement"):
                                suggestion = str(sp["suggested_replacement"])
                                break
                    if not suggestion and child.get("message"):
                        suggestion = str(child["message"])
                    if suggestion:
                        break

        key = (file_name, line_no, code, text)
        if key in seen:
            continue
        seen.add(key)
        diags.append(
            {
                "file": file_name,
                "line": line_no,
                "code": code,
                "message": text,
                "suggestion": suggestion,
            }
        )
    return diags


_UNITTEST_HEADER_RE = re.compile(r"^(FAIL|ERROR):\s+(.+)$")
_UNITTEST_FRAME_RE = re.compile(r'^\s*File\s+"([^"]+)",\s+line\s+(\d+),\s+in\s+(.+)$')
_UNITTEST_EXC_RE = re.compile(r"^([A-Za-z_][A-Za-z0-9_.]*(?:Error|Exception|Warning)?):\s*(.*)$")


def parse_unittest_diagnostics(output: str, root: pathlib.Path | None = None) -> list[dict[str, object]]:
    """Parse Python `unittest` FAIL/ERROR blocks into structured diagnostics.

    Returns a deduplicated list of `{file, line, code, message, suggestion}` dicts.
    """
    lines = (output or "").splitlines()
    root_resolved = root.resolve() if root is not None else None
    diags: list[dict[str, object]] = []
    seen: set[tuple[str, int | None, str, str]] = set()

    i = 0
    n = len(lines)
    while i < n:
        line = lines[i]
        if not line.startswith("=" * 20):
            i += 1
            continue
        if i + 1 >= n:
            break
        hm = _UNITTEST_HEADER_RE.match(lines[i + 1].strip())
        if not hm:
            i += 1
            continue
        kind, test_label = hm.group(1), hm.group(2).strip()
        j = i + 2
        if j < n and lines[j].startswith("-" * 20):
            j += 1
        block_lines: list[str] = []
        while j < n and not lines[j].startswith("=" * 20) and not lines[j].startswith("-" * 20):
            block_lines.append(lines[j])
            j += 1

        frames: list[tuple[str, int]] = []
        for bl in block_lines:
            fm = _UNITTEST_FRAME_RE.match(bl)
            if fm:
                raw_path = fm.group(1)
                line_no = int(fm.group(2))
                norm_path = raw_path.replace("\\", "/")
                if root_resolved is not None:
                    try:
                        norm_path = pathlib.Path(raw_path).resolve().relative_to(root_resolved).as_posix()
                    except (OSError, ValueError):
                        pass
                frames.append((norm_path, line_no))

        # Prefer the last frame under the repo (or `tools/`), else the last frame overall.
        chosen_file = ""
        chosen_line: int | None = None
        if frames:
            repo_frames = [
                (fp, ln)
                for fp, ln in frames
                if not fp.startswith("/") and not (len(fp) >= 2 and fp[1] == ":")
            ]
            chosen_file, chosen_line = repo_frames[-1] if repo_frames else frames[-1]

        detail_line = ""
        for bl in reversed(block_lines):
            stripped = bl.strip()
            if stripped:
                detail_line = stripped
                break
        code = kind
        if detail_line:
            em = _UNITTEST_EXC_RE.match(detail_line)
            if em:
                code = em.group(1)
        message = f"{test_label}: {detail_line}" if detail_line else f"{kind}: {test_label}"
        test_target = test_label
        if "(" in test_label and test_label.endswith(")"):
            test_target = test_label[test_label.find("(") + 1 : -1].strip()
        suggestion = f"Re-run: python3 -m unittest {test_target}" if test_target else ""

        key = (chosen_file, chosen_line, code, message)
        if key not in seen:
            seen.add(key)
            diags.append(
                {
                    "file": chosen_file,
                    "line": chosen_line,
                    "code": code,
                    "message": message,
                    "suggestion": suggestion,
                }
            )
        i = j

    return diags


def _has_error_diagnostic(stdout: str) -> bool:
    """Return True if Cargo JSON output contains at least one error-level compiler message."""
    for raw_line in (stdout or "").splitlines():
        line = raw_line.strip()
        if not line.startswith("{"):
            continue
        try:
            obj = json.loads(line)
        except json.JSONDecodeError:
            continue
        if not isinstance(obj, dict) or obj.get("reason") != "compiler-message":
            continue
        msg = obj.get("message")
        if isinstance(msg, dict) and str(msg.get("level") or "").startswith("error"):
            return True
    return False


def run_steps(
    steps: list[Step],
    *,
    root: pathlib.Path,
    warnings: list[str],
    platform_name: str,
    as_json: bool,
    keep_going: bool = False,
) -> int:
    """Execute verification steps, emitting structured JSON when `as_json` is True."""
    if not as_json:
        for w in warnings:
            print(f"WARN: {w}", file=sys.stderr)

    step_results: list[dict[str, object]] = []
    t_all = time.monotonic()
    exit_code = 0
    for s in steps:
        env = os.environ.copy()
        env.update(s.env)
        if not as_json:
            print(f"\n==> [{s.name}] {_format_cmd(s.cmd)}", flush=True)
        t0 = time.monotonic()
        diagnostics: list[dict[str, object]] | None = None
        if as_json:
            res = subprocess.run(
                s.cmd,
                cwd=root,
                env=env,
                stdout=subprocess.PIPE,
                stderr=subprocess.STDOUT,
                text=True,
                errors="replace",
            )
            violations = _extract_hygiene_violations(res.stdout or "") if s.name == "hygiene" else None
            has_error_diag = False
            if "--message-format=json" in s.cmd:
                parsed = parse_cargo_diagnostics(res.stdout or "")
                if parsed:
                    diagnostics = parsed
                    has_error_diag = _has_error_diagnostic(res.stdout or "")
            elif s.name == "tools-tests" and res.returncode != 0:
                parsed = parse_unittest_diagnostics(res.stdout or "", root=root)
                if parsed:
                    diagnostics = parsed
                    has_error_diag = True
            if res.returncode == 0 or violations is not None or has_error_diag:
                tail = ""
            else:
                tail = "\n".join((res.stdout or "").splitlines()[-40:])
        else:
            res = subprocess.run(s.cmd, cwd=root, env=env)
            tail = ""
            violations = None
        dt = time.monotonic() - t0
        ok = res.returncode == 0
        entry: dict[str, object] = {
            "name": s.name,
            "ok": ok,
            "rc": res.returncode,
            "duration_s": round(dt, 2),
            "tail": tail,
        }
        if violations is not None:
            entry["violations"] = violations
        if diagnostics is not None:
            entry["diagnostics"] = diagnostics
        step_results.append(entry)
        if not as_json:
            status = "PASS" if ok else f"FAIL (rc={res.returncode})"
            print(f"<== [{s.name}] {status} in {dt:.1f}s", flush=True)
        if not ok:
            if exit_code == 0:
                exit_code = res.returncode or 1
            if not keep_going:
                break

    total = time.monotonic() - t_all
    if as_json:
        print(
            json.dumps(
                {
                    "ok": exit_code == 0,
                    "platform": platform_name,
                    "total_s": round(total, 2),
                    "warnings": warnings,
                    "steps": step_results,
                },
                indent=2,
            )
        )
        return exit_code

    if exit_code != 0:
        failed_names = [str(r["name"]) for r in step_results if not r["ok"]]
        if len(failed_names) == 1:
            print(f"\nverify FAILED at `{failed_names[0]}` after {total:.1f}s")
        else:
            print(
                f"\nverify FAILED ({len(failed_names)} step(s): {', '.join(failed_names)}) "
                f"after {total:.1f}s"
            )
        return exit_code

    summary = ", ".join(f"{r['name']}={r['duration_s']:.1f}s" for r in step_results)
    print(f"\nverify PASS ({len(step_results)} steps in {total:.1f}s): {summary}")
    return 0


def resolve_target_platform(
    host_platform: str,
    *,
    platform_arg: str = "auto",
    force_linux: bool = False,
) -> str:
    """Resolve the target platform name from host OS and CLI flags."""
    if force_linux:
        return "linux"
    if platform_arg != "auto":
        return platform_arg
    return host_platform


def map_path_to_wsl(path: pathlib.Path, wsl_exe: str) -> str | None:
    """Translate a host path into a WSL POSIX path using `wslpath`."""
    res = subprocess.run(
        [wsl_exe, "--", "wslpath", "-a", "-u", str(path)],
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
    )
    if res.returncode != 0:
        return None
    mapped = res.stdout.strip()
    return mapped or None


def build_wsl_command(
    args: argparse.Namespace,
    *,
    wsl_exe: str,
    wsl_root: str,
) -> list[str]:
    """Construct the `wsl` command that runs `tools/verify.py` inside WSL."""
    cmd = [
        wsl_exe,
        "--",
        "python3",
        f"{wsl_root}/tools/verify.py",
        "--root",
        wsl_root,
    ]
    if args.all:
        cmd.append("--all")
    elif args.changed:
        cmd.append("--changed")
    if not args.all and args.base != "origin/main":
        cmd.extend(["--base", args.base])
    if args.no_x86:
        cmd.append("--no-x86")
    if args.no_cargo:
        cmd.append("--no-cargo")
    if args.skip_deny:
        cmd.append("--skip-deny")
    if args.skip_machete:
        cmd.append("--skip-machete")
    if args.skip_tests:
        cmd.append("--skip-tests")
    if args.fix:
        cmd.append("--fix")
    if args.keep_going:
        cmd.append("--keep-going")
    if args.as_json:
        cmd.append("--json")
    return cmd


def _emit_error(msg: str, *, platform_name: str, as_json: bool) -> int:
    if as_json:
        print(
            json.dumps(
                {
                    "ok": False,
                    "platform": platform_name,
                    "total_s": 0.0,
                    "warnings": [],
                    "steps": [],
                    "error": msg,
                },
                indent=2,
            )
        )
    else:
        print(f"ERROR: {msg}", file=sys.stderr)
    return 1


def dispatch_to_wsl(
    root: pathlib.Path,
    args: argparse.Namespace,
    *,
    as_json: bool,
) -> int:
    """Run Linux verification inside WSL when invoked on Windows."""
    wsl_exe = shutil.which("wsl")
    if not wsl_exe:
        return _emit_error(
            "WSL is required to run --linux verification from Windows, but `wsl` was not found "
            "on PATH. Install WSL (`wsl --install`) or pass `--linux --dry-run` to preview the "
            "Linux plan.",
            platform_name="linux",
            as_json=as_json,
        )
    wsl_root = map_path_to_wsl(root, wsl_exe)
    if not wsl_root:
        return _emit_error(
            f"Failed to map repository path `{root}` into WSL via `wslpath`. Verify that a WSL "
            "distribution is installed and available (`wsl -l -v`).",
            platform_name="linux",
            as_json=as_json,
        )
    cmd = build_wsl_command(args, wsl_exe=wsl_exe, wsl_root=wsl_root)
    if not as_json:
        print(f"==> [wsl] {_format_cmd(tuple(cmd))}", flush=True)
    res = subprocess.run(cmd)
    return res.returncode


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Run local CI-parity checks for PeerParty")
    parser.add_argument("--root", type=pathlib.Path, default=ROOT_DEFAULT, help="Workspace root")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--changed", action="store_true", help="Check only affected crates (default)")
    mode.add_argument("--all", action="store_true", help="Check all workspace crates")
    plat = parser.add_mutually_exclusive_group()
    plat.add_argument(
        "--linux",
        action="store_true",
        help="Target Linux CI-parity plan (dispatches via WSL on Windows when not --dry-run)",
    )
    plat.add_argument(
        "--platform",
        choices=("auto", "win32", "linux"),
        default="auto",
        help="Target platform for planning/verification (default: auto)",
    )
    parser.add_argument("--base", default="origin/main", help="Git base ref for --changed (default: origin/main)")
    parser.add_argument("--no-x86", action="store_true", help="Skip i686-pc-windows-msvc clippy")
    parser.add_argument(
        "--no-cargo",
        action="store_true",
        help="Run only non-Cargo hygiene, tools tests, and fixes without invoking Cargo",
    )
    parser.add_argument("--skip-deny", action="store_true", help="Skip optional cargo-deny check")
    parser.add_argument("--skip-machete", action="store_true", help="Skip optional cargo-machete check")
    parser.add_argument("--skip-tests", action="store_true", help="Skip Rust test execution")
    parser.add_argument("--fix", action="store_true", help="Auto-format, regenerate architecture map, and tighten baselines before checks")
    parser.add_argument("--keep-going", action="store_true", help="Run all remaining verification steps even after a failure")
    parser.add_argument("--dry-run", action="store_true", help="Print planned steps without running them")
    parser.add_argument("--json", action="store_true", dest="as_json", help="Emit JSON output (for both --dry-run and real runs)")
    args = parser.parse_args(argv)

    root = args.root.resolve()
    host_platform = "win32" if os.name == "nt" else sys.platform
    target_platform = resolve_target_platform(
        host_platform,
        platform_arg=args.platform,
        force_linux=args.linux,
    )

    if not args.no_cargo and not args.dry_run and target_platform == "linux" and host_platform.startswith("win"):
        return dispatch_to_wsl(root, args, as_json=args.as_json)
    if not args.no_cargo and not args.dry_run and target_platform.startswith("win") and not host_platform.startswith("win"):
        return _emit_error(
            f"Cannot execute --platform {target_platform} verification on host platform "
            f"`{host_platform}`. Run on Windows or pass `--platform {target_platform} --dry-run` "
            "to preview the plan.",
            platform_name=target_platform,
            as_json=args.as_json,
        )

    graph = wg.load_workspace(root)
    run_all = bool(args.all)
    changed_files = None if run_all else detect_changed_files(root, args.base)
    if args.no_cargo:
        has_nextest = False
        has_i686 = False
        has_cargo_deny = False
        has_cargo_machete = False
    else:
        has_nextest = detect_nextest()
        has_i686 = (
            not args.no_x86 and target_platform.startswith("win") and host_platform.startswith("win")
        ) and detect_i686_target()
        has_cargo_deny = False if args.skip_deny else detect_cargo_deny()
        has_cargo_machete = False if args.skip_machete else detect_cargo_machete()

    plan, steps, warnings = build_plan(
        graph,
        platform_name=target_platform,
        changed_files=changed_files,
        run_all=run_all,
        include_x86=not args.no_x86,
        skip_tests=args.skip_tests,
        has_nextest=has_nextest,
        has_i686_target=has_i686,
        no_cargo=args.no_cargo,
        has_cargo_deny=has_cargo_deny,
        has_cargo_machete=has_cargo_machete,
        skip_deny=args.skip_deny,
        skip_machete=args.skip_machete,
        as_json=args.as_json,
    )
    if args.fix:
        steps = [*build_fix_steps(no_cargo=args.no_cargo), *steps]

    if args.dry_run:
        if args.as_json:
            print(
                json.dumps(
                    {
                        "platform": target_platform,
                        "run_all": run_all,
                        "changed_files": changed_files,
                        "warnings": warnings,
                        "plan": plan,
                        "steps": [s.to_dict() for s in steps],
                    },
                    indent=2,
                )
            )
        else:
            scope = "all workspace crates" if run_all else f"{len(changed_files or [])} changed file(s)"
            print(f"verify plan ({target_platform}, {scope}):")
            for w in warnings:
                print(f"  WARN: {w}")
            for i, s in enumerate(steps, 1):
                print(f"  {i}. [{s.name}] {_format_cmd(s.cmd)}")
        return 0

    return run_steps(
        steps,
        root=root,
        warnings=warnings,
        platform_name=target_platform,
        as_json=args.as_json,
        keep_going=args.keep_going,
    )


if __name__ == "__main__":
    raise SystemExit(main())
