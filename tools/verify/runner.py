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

from collections.abc import Callable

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


_DiagParser = Callable[[str, pathlib.Path], list[dict[str, object]]]
_DIAG_PARSERS: dict[str, tuple[_DiagParser, Callable[[str], bool] | None]] = {
    "tools-tests": (lambda out, root: parse_unittest_diagnostics(out, root=root), None),
    "ruff": (lambda out, root: parse_ruff_diagnostics(out, root=root), None),
    "ruff-format": (lambda out, root: parse_ruff_format_diagnostics(out, root=root), None),
    "mypy": (lambda out, root: parse_mypy_diagnostics(out, root=root), None),
    "typos": (lambda out, root: parse_typos_diagnostics(out, root=root), None),
    "shellcheck": (lambda out, root: parse_shellcheck_diagnostics(out, root=root), None),
    "actionlint": (lambda out, root: parse_actionlint_diagnostics(out, root=root), None),
    "cargo-deny": (
        lambda out, root: parse_cargo_deny_diagnostics(out, root=root),
        _has_cargo_deny_error_diagnostic,
    ),
    "cargo-deny-fuzz": (
        lambda out, root: parse_cargo_deny_diagnostics(out, root=root),
        _has_cargo_deny_error_diagnostic,
    ),
    "cargo-machete": (lambda out, root: parse_cargo_machete_diagnostics(out, root=root), None),
    "rustfmt": (lambda out, root: parse_rustfmt_diagnostics(out, root=root, is_fuzz=False), None),
    "rustfmt-fuzz": (
        lambda out, root: parse_rustfmt_diagnostics(out, root=root, is_fuzz=True),
        None,
    ),
    "check-notices": (lambda out, root: parse_notices_diagnostics(out, root=root), None),
    "check-vendor-retour": (
        lambda out, root: parse_vendor_retour_diagnostics(out, root=root),
        None,
    ),
    "tests": (lambda out, root: parse_test_diagnostics(out, root=root), None),
    "tests-core": (lambda out, root: parse_test_diagnostics(out, root=root), None),
    "tests-x86": (lambda out, root: parse_test_diagnostics(out, root=root), None),
    "doctests": (lambda out, root: parse_test_diagnostics(out, root=root), None),
    "vk-layer-probe": (lambda out, root: parse_vk_layer_probe_diagnostics(out, root=root), None),
    "shaders-check": (lambda out, root: parse_shader_diagnostics(out, root=root), None),
}

# Steps whose diagnostic parser expects pure JSON on stdout (so stray stderr
# warnings must not be mixed in before parsing). Text-based and stderr-emitting
# tools (e.g. unittest, cargo test/nextest, cargo-deny, rustfmt, naga) receive
# combined stdout+stderr instead.
_STDOUT_ONLY_DIAG_STEPS = frozenset(
    {
        "actionlint",
        "check-notices",
        "check-vendor-retour",
        "ruff",
        "shellcheck",
        "typos",
    }
)


DEFAULT_STEP_TIMEOUT_S = 900.0
_STEP_TIMEOUTS_S: dict[str, float] = {
    "hygiene": 120.0,
    "tools-tests": 180.0,
    "rustfmt": 120.0,
    "rustfmt-fuzz": 120.0,
    "check-notices": 180.0,
    "check-vendor-retour": 60.0,
    "shaders-check": 60.0,
    "cargo-machete": 180.0,
    "cargo-deny": 300.0,
    "cargo-deny-fuzz": 300.0,
    "actionlint": 60.0,
    "shellcheck": 60.0,
    "ruff": 60.0,
    "ruff-format": 60.0,
    "mypy": 180.0,
    "typos": 60.0,
}


def step_timeout_s(step_name: str, default: float = DEFAULT_STEP_TIMEOUT_S) -> float:
    """Return the configured timeout (in seconds) for a verification step."""
    return _STEP_TIMEOUTS_S.get(step_name, default)


def _execute_step(
    s: Step,
    *,
    root: pathlib.Path,
    as_json: bool,
    capture: bool,
    timeout_s: float | None = None,
) -> tuple[dict[str, object], str]:
    """Execute a single step and return its result entry plus captured output (if any)."""
    env = os.environ.copy()
    env.update(s.env)
    effective_timeout = step_timeout_s(s.name) if timeout_s is None else timeout_s
    t0 = time.monotonic()
    diagnostics: list[dict[str, object]] | None = None
    captured_out = ""
    captured_stdout = ""
    captured_stderr = ""
    res: subprocess.CompletedProcess[str] | subprocess.CompletedProcess[bytes]
    try:
        if as_json:
            res = subprocess.run(
                s.cmd,
                cwd=root,
                env=env,
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=effective_timeout,
            )
            captured_stdout = res.stdout or ""
            captured_stderr = res.stderr or ""
            if captured_stdout and captured_stderr:
                sep = "" if captured_stdout.endswith("\n") else "\n"
                captured_out = f"{captured_stdout}{sep}{captured_stderr}"
            else:
                captured_out = captured_stdout or captured_stderr
        elif capture:
            res = subprocess.run(
                s.cmd,
                cwd=root,
                env=env,
                stdout=subprocess.PIPE,
                stderr=subprocess.STDOUT,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=effective_timeout,
            )
            captured_out = res.stdout or ""
        else:
            res = subprocess.run(s.cmd, cwd=root, env=env, timeout=effective_timeout)
    except subprocess.TimeoutExpired as exc:
        dt = time.monotonic() - t0
        err_msg = f"step `{s.name}` timed out after {effective_timeout:g}s: `{_format_cmd(s.cmd)}`"

        def _decode_partial(value: str | bytes | None) -> str:
            if isinstance(value, bytes):
                return value.decode("utf-8", errors="replace")
            if isinstance(value, str):
                return value
            return ""

        partial_stdout = _decode_partial(exc.stdout)
        partial_stderr = _decode_partial(exc.stderr)
        if partial_stdout and partial_stderr:
            sep = "" if partial_stdout.endswith("\n") else "\n"
            prior_text = f"{partial_stdout}{sep}{partial_stderr}"
        else:
            prior_text = partial_stdout or partial_stderr
        tail_snippet = "\n".join(prior_text.splitlines()[-30:])
        if len(tail_snippet) > 2000:
            tail_snippet = "..." + tail_snippet[-1997:]
        tail = f"{err_msg}\n{tail_snippet}" if tail_snippet else err_msg
        timeout_entry: dict[str, object] = {
            "name": s.name,
            "ok": False,
            "rc": 124,
            "duration_s": round(dt, 2),
            "tail": tail,
            "diagnostics": [
                {
                    "file": "",
                    "line": None,
                    "code": "timeout",
                    "message": err_msg,
                    "suggestion": "Re-run with --step-timeout <seconds> if the step is legitimately slow.",
                    "severity": "error",
                }
            ],
        }
        if prior_text:
            sep = "" if prior_text.endswith("\n") else "\n"
            combined = f"{prior_text}{sep}{err_msg}".strip()
        else:
            combined = err_msg
        return timeout_entry, combined
    except OSError as exc:
        dt = time.monotonic() - t0
        err_msg = f"failed to execute `{_format_cmd(s.cmd)}`: {exc}"
        is_missing = isinstance(exc, FileNotFoundError)
        err_entry: dict[str, object] = {
            "name": s.name,
            "ok": False,
            "rc": 127 if is_missing else 1,
            "duration_s": round(dt, 2),
            "tail": err_msg,
            "diagnostics": [
                {
                    "file": "",
                    "line": None,
                    "code": "missing-executable" if is_missing else "exec-error",
                    "message": err_msg,
                    "suggestion": (
                        "Verify the executable is installed and available on PATH "
                        "(or pass --no-linters / --skip-*)."
                        if is_missing
                        else (
                            "Verify the executable has execute permissions and can run "
                            "in this environment."
                        )
                    ),
                    "severity": "error",
                }
            ],
        }
        return err_entry, err_msg
    if as_json:
        violations = _extract_hygiene_violations(captured_stdout) if s.name == "hygiene" else None
        has_error_diag = False
        if "--message-format=json" in s.cmd:
            parsed = parse_cargo_diagnostics(captured_stdout)
            if parsed:
                diagnostics = parsed
                has_error_diag = _has_error_diagnostic(captured_stdout)
        elif (spec := _DIAG_PARSERS.get(s.name)) is not None:
            parser_fn, err_check = spec
            diag_out = captured_stdout if s.name in _STDOUT_ONLY_DIAG_STEPS else captured_out
            parsed = parser_fn(diag_out, root)
            if res.returncode == 0:
                parsed = [d for d in parsed if d.get("severity") == "warning"]
            if parsed:
                diagnostics = parsed
                if res.returncode != 0:
                    has_error_diag = err_check(diag_out) if err_check is not None else True
        stderr_note = ""
        if res.returncode != 0 and captured_stderr.strip():
            stderr_lines = captured_stderr.strip().splitlines()[-10:]
            stderr_note = "\n".join(stderr_lines)
            if len(stderr_note) > 1000:
                stderr_note = stderr_note[:1000] + "..."
        if res.returncode == 0 or violations is not None or has_error_diag:
            tail = stderr_note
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
    step_timeout: float | None = None,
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
                batch_outcomes: list[tuple[dict[str, object], str] | None] = [None] * len(batch)
                with concurrent.futures.ThreadPoolExecutor(max_workers=max_workers) as pool:
                    future_to_idx = {
                        pool.submit(
                            _execute_step,
                            s,
                            root=root,
                            as_json=as_json,
                            capture=True,
                            timeout_s=step_timeout,
                        ): idx
                        for idx, s in enumerate(batch)
                    }
                    for fut in concurrent.futures.as_completed(future_to_idx):
                        idx = future_to_idx[fut]
                        outcome = fut.result()
                        batch_outcomes[idx] = outcome
                        if not as_json:
                            s = batch[idx]
                            entry, captured_out = outcome
                            ok = bool(entry["ok"])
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
                                print(f"Rerun: {_format_cmd(s.cmd)}", flush=True)
                failed_in_batch = False
                for batch_outcome in batch_outcomes:
                    assert batch_outcome is not None
                    entry, _ = batch_outcome
                    step_results.append(entry)
                    if not bool(entry["ok"]):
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
        entry, _ = _execute_step(
            s,
            root=root,
            as_json=as_json,
            capture=False,
            timeout_s=step_timeout,
        )
        ok = bool(entry["ok"])
        step_results.append(entry)
        if not as_json:
            status = "PASS" if ok else f"FAIL (rc={entry['rc']})"
            print(f"<== [{s.name}] {status} in {float(str(entry['duration_s'])):.1f}s", flush=True)
            if not ok:
                print(f"Rerun: {_format_cmd(s.cmd)}", flush=True)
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
    try:
        res = subprocess.run(
            [wsl_exe, "--", "wslpath", "-a", "-u", str(path)],
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=30.0,
        )
    except subprocess.TimeoutExpired:
        return None
    if res.returncode != 0:
        return None
    mapped = res.stdout.strip()
    return mapped or None


def detect_wsl_python(wsl_exe: str) -> str | None:
    """Find a Python 3.11+ interpreter inside WSL, or return None if unavailable."""
    probe = (
        "for p in python3 python3.12 python3.11; do "
        'if command -v "$p" >/dev/null 2>&1 && '
        '"$p" -c "import sys; sys.exit(0 if sys.version_info >= (3, 11) else 1)" >/dev/null 2>&1; '
        'then printf "%s\\n" "$p"; exit 0; fi; '
        "done; exit 1"
    )
    try:
        res = subprocess.run(
            [wsl_exe, "--", "sh", "-c", probe],
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=30.0,
        )
    except (OSError, subprocess.TimeoutExpired):
        return None
    if res.returncode != 0:
        return None
    candidate = (res.stdout or "").strip().splitlines()
    return candidate[0].strip() if candidate and candidate[0].strip() else None


def build_wsl_command(
    args: argparse.Namespace,
    *,
    wsl_exe: str,
    wsl_root: str,
    python_exe: str = "python3",
) -> list[str]:
    """Construct the `wsl` command that runs `tools/verify.py` inside WSL."""
    cmd = [
        wsl_exe,
        "--",
        python_exe,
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
    if getattr(args, "allow_network", False):
        cmd.append("--allow-network")
    if args.fix:
        cmd.append("--fix")
    if args.keep_going:
        cmd.append("--keep-going")
    step_timeout = getattr(args, "step_timeout", None)
    if step_timeout is not None:
        cmd.extend(["--step-timeout", str(step_timeout)])
    if args.as_json:
        cmd.append("--json")
    return cmd


DEFAULT_WSL_TIMEOUT_S = 1800.0


def dispatch_to_wsl(
    root: pathlib.Path,
    args: argparse.Namespace,
    *,
    as_json: bool,
    timeout_s: float = DEFAULT_WSL_TIMEOUT_S,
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
    wsl_python = detect_wsl_python(wsl_exe)
    if not wsl_python:
        return _emit_error(
            "Python 3.11+ is required inside WSL to run `tools/verify.py`, but none of "
            "`python3`, `python3.12`, or `python3.11` met >= 3.11. Install Python 3.11+ in WSL "
            "(e.g. `sudo apt install python3.11` or `python3.12`) and retry.",
            platform_name="linux",
            as_json=as_json,
        )
    cmd = build_wsl_command(args, wsl_exe=wsl_exe, wsl_root=wsl_root, python_exe=wsl_python)
    if not as_json:
        print(f"==> [wsl] {_format_cmd(tuple(cmd))}", flush=True)
        try:
            res = subprocess.run(cmd, timeout=timeout_s)
        except subprocess.TimeoutExpired:
            return _emit_error(
                f"WSL verification timed out after {timeout_s:g}s: `{_format_cmd(tuple(cmd))}`",
                platform_name="linux",
                as_json=False,
            )
        except OSError as exc:
            return _emit_error(
                f"Failed to execute WSL verification `{_format_cmd(tuple(cmd))}`: {exc}",
                platform_name="linux",
                as_json=False,
            )
        return res.returncode

    try:
        res_json = subprocess.run(
            cmd,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=timeout_s,
        )
    except subprocess.TimeoutExpired:
        return _emit_error(
            f"WSL verification timed out after {timeout_s:g}s: `{_format_cmd(tuple(cmd))}`",
            platform_name="linux",
            as_json=True,
        )
    except OSError as exc:
        return _emit_error(
            f"Failed to execute WSL verification `{_format_cmd(tuple(cmd))}`: {exc}",
            platform_name="linux",
            as_json=True,
        )

    stdout = (res_json.stdout or "").strip()
    if stdout:
        try:
            parsed = json.loads(stdout)
        except json.JSONDecodeError:
            pass
        else:
            if isinstance(parsed, dict):
                print(stdout)
                return res_json.returncode

    stderr = (res_json.stderr or "").strip()
    detail_parts = [p for p in (stdout, stderr) if p]
    detail = "\n".join(detail_parts)
    tail = "\n".join(detail.splitlines()[-20:]) if detail else "no output"
    return _emit_error(
        f"WSL verification failed (rc={res_json.returncode}) without valid JSON output: {tail}",
        platform_name="linux",
        as_json=True,
    )
