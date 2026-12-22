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
import shutil
import subprocess
import sys
import time

_TOOLS_DIR = pathlib.Path(__file__).resolve().parent
if str(_TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(_TOOLS_DIR))

import workspace_graph as wg  # noqa: E402

ROOT_DEFAULT = wg.ROOT_DEFAULT

DOC_CRATES_WIN = frozenset({
    "peerparty_base",
    "peerparty_protocol",
    "peerparty_vk_proto",
    "peerparty_core",
    "peerparty_hook_rt",
    "peerparty_rt",
    "peerparty_scan",
    "peerparty_sys",
    "peerparty_ui_kit",
    "peerparty_display",
    "peerparty_layout",
    "peerparty_overlay",
    "peerparty_steamos",
    "peerparty_perf",
    "peerparty_input",
    "peerparty_gfx",
})
DOC_CRATES_LINUX = frozenset({
    "peerparty_base",
    "peerparty_protocol",
    "peerparty_vk_proto",
    "peerparty_core",
    "peerparty_rt",
    "peerparty_scan",
    "peerparty_sys",
    "peerparty_ui_kit",
    "peerparty_display",
    "peerparty_layout",
    "peerparty_overlay",
    "peerparty_steamos",
    "peerparty_perf",
    "peerparty_input",
    "peerparty_gfx",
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
    steps: list[Step] = [
        Step("hygiene", (python_exe, "tools/hygiene_check.py")),
        Step(
            "tools-tests",
            (python_exe, "-m", "unittest", "discover", "-s", "tools", "-p", "test_*.py", "-v"),
        ),
        Step("rustfmt", ("cargo", "fmt", "--all", "--", "--check")),
    ]
    warnings: list[str] = []

    is_windows = platform_name.startswith("win")
    is_linux = platform_name.startswith("linux")
    test_runner = (
        ("cargo", "nextest", "run", "--locked")
        if has_nextest
        else ("cargo", "test", "--locked")
    )

    if is_windows:
        core_hook = [*core_pkgs, *hook_pkgs]
        doc_pkgs = [p for p in [*core_pkgs, *hook_pkgs, *app_pkgs] if p in DOC_CRATES_WIN]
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
                        ("cargo", "doc", "--locked", "--no-deps", *_pkg_args(doc_pkgs)),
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
                        ("cargo", "doc", "--locked", "--no-deps", *_pkg_args(doc_pkgs)),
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
    elif is_linux:
        pkgs = [*core_pkgs, *linux_pkgs]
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
                        ("cargo", "doc", "--locked", "--no-deps", *_pkg_args(doc_pkgs)),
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
    else:
        warnings.append(f"Unsupported platform `{platform_name}`: ran hygiene, tools-tests, and rustfmt only.")

    return plan, steps, warnings


def build_fix_steps(python_exe: str = sys.executable) -> list[Step]:
    """Return auto-fix steps executed before verification when `--fix` is supplied."""
    return [
        Step("fix-fmt", ("cargo", "fmt", "--all")),
        Step("fix-map", (python_exe, "tools/workspace_graph.py", "map", "--write")),
        Step("fix-baseline", (python_exe, "tools/hygiene_check.py", "--tighten-baseline")),
    ]


def _format_cmd(cmd: tuple[str, ...]) -> str:
    parts = []
    for tok in cmd:
        if " " in tok:
            parts.append(f'"{tok}"')
        else:
            parts.append(tok)
    return " ".join(parts)


def run_steps(
    steps: list[Step],
    *,
    root: pathlib.Path,
    warnings: list[str],
    platform_name: str,
    as_json: bool,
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
            tail = "" if res.returncode == 0 else "\n".join((res.stdout or "").splitlines()[-40:])
        else:
            res = subprocess.run(s.cmd, cwd=root, env=env)
            tail = ""
        dt = time.monotonic() - t0
        ok = res.returncode == 0
        step_results.append(
            {
                "name": s.name,
                "ok": ok,
                "rc": res.returncode,
                "duration_s": round(dt, 2),
                "tail": tail,
            }
        )
        if not as_json:
            status = "PASS" if ok else f"FAIL (rc={res.returncode})"
            print(f"<== [{s.name}] {status} in {dt:.1f}s", flush=True)
        if not ok:
            exit_code = res.returncode or 1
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
        failed_name = step_results[-1]["name"]
        print(f"\nverify FAILED at `{failed_name}` after {total:.1f}s")
        return exit_code

    summary = ", ".join(f"{r['name']}={r['duration_s']:.1f}s" for r in step_results)
    print(f"\nverify PASS ({len(step_results)} steps in {total:.1f}s): {summary}")
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Run local CI-parity checks for PeerParty")
    parser.add_argument("--root", type=pathlib.Path, default=ROOT_DEFAULT, help="Workspace root")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--changed", action="store_true", help="Check only affected crates (default)")
    mode.add_argument("--all", action="store_true", help="Check all workspace crates")
    parser.add_argument("--base", default="origin/main", help="Git base ref for --changed (default: origin/main)")
    parser.add_argument("--no-x86", action="store_true", help="Skip i686-pc-windows-msvc clippy")
    parser.add_argument("--skip-tests", action="store_true", help="Skip Rust test execution")
    parser.add_argument("--fix", action="store_true", help="Auto-format, regenerate architecture map, and tighten baselines before checks")
    parser.add_argument("--dry-run", action="store_true", help="Print planned steps without running them")
    parser.add_argument("--json", action="store_true", dest="as_json", help="Emit JSON output (for both --dry-run and real runs)")
    args = parser.parse_args(argv)

    root = args.root.resolve()
    graph = wg.load_workspace(root)
    run_all = bool(args.all)
    changed_files = None if run_all else detect_changed_files(root, args.base)
    platform_name = "win32" if os.name == "nt" else sys.platform
    has_nextest = detect_nextest()
    has_i686 = (not args.no_x86 and platform_name.startswith("win")) and detect_i686_target()

    plan, steps, warnings = build_plan(
        graph,
        platform_name=platform_name,
        changed_files=changed_files,
        run_all=run_all,
        include_x86=not args.no_x86,
        skip_tests=args.skip_tests,
        has_nextest=has_nextest,
        has_i686_target=has_i686,
    )
    if args.fix:
        steps = [*build_fix_steps(), *steps]

    if args.dry_run:
        if args.as_json:
            print(
                json.dumps(
                    {
                        "platform": platform_name,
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
            print(f"verify plan ({platform_name}, {scope}):")
            for w in warnings:
                print(f"  WARN: {w}")
            for i, s in enumerate(steps, 1):
                print(f"  {i}. [{s.name}] {_format_cmd(s.cmd)}")
        return 0

    return run_steps(
        steps,
        root=root,
        warnings=warnings,
        platform_name=platform_name,
        as_json=args.as_json,
    )


if __name__ == "__main__":
    raise SystemExit(main())
