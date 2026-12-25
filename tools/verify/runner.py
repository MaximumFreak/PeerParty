"""Step execution and WSL dispatch helpers for `tools/verify/`."""

from __future__ import annotations

import argparse
import json
import os
import pathlib
import shutil
import subprocess
import sys
import time

from .common import Step, _emit_error, _format_cmd
from .diagnostics import (
    _extract_hygiene_violations,
    _has_error_diagnostic,
    parse_cargo_diagnostics,
    parse_unittest_diagnostics,
)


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
    if getattr(args, "strict", False):
        cmd.append("--strict")
    if args.fix:
        cmd.append("--fix")
    if args.keep_going:
        cmd.append("--keep-going")
    if args.as_json:
        cmd.append("--json")
    return cmd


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
