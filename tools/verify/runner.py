"""Step execution and WSL dispatch helpers for `tools/verify/`."""

from __future__ import annotations

import argparse
import concurrent.futures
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
    _has_cargo_deny_error_diagnostic,
    _has_error_diagnostic,
    parse_actionlint_diagnostics,
    parse_cargo_deny_diagnostics,
    parse_cargo_diagnostics,
    parse_cargo_machete_diagnostics,
    parse_mypy_diagnostics,
    parse_notices_diagnostics,
    parse_ruff_diagnostics,
    parse_ruff_format_diagnostics,
    parse_rustfmt_diagnostics,
    parse_shader_diagnostics,
    parse_shellcheck_diagnostics,
    parse_test_diagnostics,
    parse_typos_diagnostics,
    parse_unittest_diagnostics,
    parse_vendor_retour_diagnostics,
    parse_vk_layer_probe_diagnostics,
)

# Read-only pre-Cargo checks that do not mutate source files or share Cargo's
# target/ build lock, so they can safely run concurrently.
_PARALLEL_PRE_CARGO_STEPS = frozenset(
    {
        "hygiene",
        "tools-tests",
        "rustfmt",
        "rustfmt-fuzz",
        "cargo-deny",
        "cargo-deny-fuzz",
        "check-notices",
        "check-vendor-retour",
        "shaders-check",
        "cargo-machete",
        "actionlint",
        "shellcheck",
        "ruff",
        "ruff-format",
        "mypy",
        "typos",
    }
)


def _execute_step(
    s: Step,
    *,
    root: pathlib.Path,
    as_json: bool,
    capture: bool,
) -> tuple[dict[str, object], str]:
    """Execute a single step and return its result entry plus captured output (if any)."""
    env = os.environ.copy()
    env.update(s.env)
    t0 = time.monotonic()
    diagnostics: list[dict[str, object]] | None = None
    captured_out = ""
    res: subprocess.CompletedProcess[str] | subprocess.CompletedProcess[bytes]
    if capture or as_json:
        res = subprocess.run(
            s.cmd,
            cwd=root,
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            errors="replace",
        )
        captured_out = res.stdout or ""
    else:
        res = subprocess.run(s.cmd, cwd=root, env=env)
    if as_json:
        violations = _extract_hygiene_violations(captured_out) if s.name == "hygiene" else None
        has_error_diag = False
        if "--message-format=json" in s.cmd:
            parsed = parse_cargo_diagnostics(captured_out)
            if parsed:
                diagnostics = parsed
                has_error_diag = _has_error_diagnostic(captured_out)
        elif s.name == "tools-tests" and res.returncode != 0:
            parsed = parse_unittest_diagnostics(captured_out, root=root)
            if parsed:
                diagnostics = parsed
                has_error_diag = True
        elif s.name == "ruff" and res.returncode != 0:
            parsed = parse_ruff_diagnostics(captured_out, root=root)
            if parsed:
                diagnostics = parsed
                has_error_diag = True
        elif s.name == "ruff-format" and res.returncode != 0:
            parsed = parse_ruff_format_diagnostics(captured_out, root=root)
            if parsed:
                diagnostics = parsed
                has_error_diag = True
        elif s.name == "mypy" and res.returncode != 0:
            parsed = parse_mypy_diagnostics(captured_out, root=root)
            if parsed:
                diagnostics = parsed
                has_error_diag = True
        elif s.name == "typos" and res.returncode != 0:
            parsed = parse_typos_diagnostics(captured_out, root=root)
            if parsed:
                diagnostics = parsed
                has_error_diag = True
        elif s.name == "shellcheck" and res.returncode != 0:
            parsed = parse_shellcheck_diagnostics(captured_out, root=root)
            if parsed:
                diagnostics = parsed
                has_error_diag = True
        elif s.name == "actionlint" and res.returncode != 0:
            parsed = parse_actionlint_diagnostics(captured_out, root=root)
            if parsed:
                diagnostics = parsed
                has_error_diag = True
        elif s.name in ("cargo-deny", "cargo-deny-fuzz") and res.returncode != 0:
            parsed = parse_cargo_deny_diagnostics(captured_out, root=root)
            if parsed:
                diagnostics = parsed
                has_error_diag = _has_cargo_deny_error_diagnostic(captured_out)
        elif s.name == "cargo-machete" and res.returncode != 0:
            parsed = parse_cargo_machete_diagnostics(captured_out, root=root)
            if parsed:
                diagnostics = parsed
                has_error_diag = True
        elif s.name in ("rustfmt", "rustfmt-fuzz") and res.returncode != 0:
            parsed = parse_rustfmt_diagnostics(
                captured_out, root=root, is_fuzz=(s.name == "rustfmt-fuzz")
            )
            if parsed:
                diagnostics = parsed
                has_error_diag = True
        elif s.name == "check-notices" and res.returncode != 0:
            parsed = parse_notices_diagnostics(captured_out, root=root)
            if parsed:
                diagnostics = parsed
                has_error_diag = True
        elif s.name == "check-vendor-retour" and res.returncode != 0:
            parsed = parse_vendor_retour_diagnostics(captured_out, root=root)
            if parsed:
                diagnostics = parsed
                has_error_diag = True
        elif s.name in ("tests", "tests-x86", "doctests") and res.returncode != 0:
            parsed = parse_test_diagnostics(captured_out, root=root)
            if parsed:
                diagnostics = parsed
                has_error_diag = True
        elif s.name == "vk-layer-probe" and res.returncode != 0:
            parsed = parse_vk_layer_probe_diagnostics(captured_out, root=root)
            if parsed:
                diagnostics = parsed
                has_error_diag = True
        elif s.name == "shaders-check" and res.returncode != 0:
            parsed = parse_shader_diagnostics(captured_out, root=root)
            if parsed:
                diagnostics = parsed
                has_error_diag = True
        if res.returncode == 0 or violations is not None or has_error_diag:
            tail = ""
        else:
            tail = "\n".join(captured_out.splitlines()[-40:])
    else:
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
    return entry, captured_out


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
    i = 0
    n = len(steps)
    while i < n:
        if steps[i].name in _PARALLEL_PRE_CARGO_STEPS:
            j = i + 1
            while j < n and steps[j].name in _PARALLEL_PRE_CARGO_STEPS:
                j += 1
            batch = steps[i:j]
            i = j
            if len(batch) >= 2:
                if not as_json:
                    names = ", ".join(s.name for s in batch)
                    print(f"\n==> [parallel] {names}", flush=True)
                max_workers = min(len(batch), os.cpu_count() or 4)
                with concurrent.futures.ThreadPoolExecutor(max_workers=max_workers) as pool:
                    futures = [
                        pool.submit(_execute_step, s, root=root, as_json=as_json, capture=True)
                        for s in batch
                    ]
                    batch_outcomes = [f.result() for f in futures]
                failed_in_batch = False
                for s, (entry, captured_out) in zip(batch, batch_outcomes, strict=True):
                    step_results.append(entry)
                    ok = bool(entry["ok"])
                    if not as_json:
                        print(f"\n==> [{s.name}] {_format_cmd(s.cmd)}", flush=True)
                        if captured_out:
                            print(
                                captured_out,
                                end="" if captured_out.endswith("\n") else "\n",
                                flush=True,
                            )
                        status = "PASS" if ok else f"FAIL (rc={entry['rc']})"
                        print(
                            f"<== [{s.name}] {status} in {float(str(entry['duration_s'])):.1f}s",
                            flush=True,
                        )
                    if not ok:
                        failed_in_batch = True
                        if exit_code == 0:
                            exit_code = int(str(entry["rc"])) or 1
                if failed_in_batch and not keep_going:
                    break
                continue
            s = batch[0]
        else:
            s = steps[i]
            i += 1

        if not as_json:
            print(f"\n==> [{s.name}] {_format_cmd(s.cmd)}", flush=True)
        entry, _ = _execute_step(s, root=root, as_json=as_json, capture=False)
        ok = bool(entry["ok"])
        step_results.append(entry)
        if not as_json:
            status = "PASS" if ok else f"FAIL (rc={entry['rc']})"
            print(f"<== [{s.name}] {status} in {float(str(entry['duration_s'])):.1f}s", flush=True)
        if not ok:
            if exit_code == 0:
                exit_code = int(str(entry["rc"])) or 1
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
    if getattr(args, "no_linters", False):
        cmd.append("--no-linters")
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
