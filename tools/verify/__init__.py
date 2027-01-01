"""Single-command local CI-parity verifier for PeerParty.

Mirrors `.github/workflows/ci.yml` for the changed crates (default) or the full
workspace (`--all`), using `tools/workspace_graph.py` as the single source of truth.
"""

from __future__ import annotations

import argparse
import json
import os
import pathlib
import shutil
import subprocess
import sys

_TOOLS_DIR = str(pathlib.Path(__file__).resolve().parent.parent)
if _TOOLS_DIR not in sys.path:
    sys.path.insert(0, _TOOLS_DIR)

import workspace_graph as wg  # noqa: E402

from .common import (  # noqa: E402, F401
    DOCTEST_EXCLUDE,
    ROOT_DEFAULT,
    Step,
    _cargo_env,
    _emit_error,
    _format_cmd,
    _git_lines,
    _pkg_args,
    detect_actionlint,
    detect_cargo_deny,
    detect_cargo_machete,
    detect_changed_files,
    detect_i686_target,
    detect_mypy,
    detect_nextest,
    detect_ruff,
    detect_shellcheck,
    detect_typos,
    linux_doc_crates,
    resolve_mypy,
    resolve_target_platform,
)
from .diagnostics import (  # noqa: E402, F401
    _UNITTEST_EXC_RE,
    _UNITTEST_FRAME_RE,
    _UNITTEST_HEADER_RE,
    _extract_hygiene_violations,
    _has_error_diagnostic,
    parse_cargo_diagnostics,
    parse_mypy_diagnostics,
    parse_notices_diagnostics,
    parse_ruff_format_diagnostics,
    parse_rustfmt_diagnostics,
    parse_shader_diagnostics,
    parse_test_diagnostics,
    parse_unittest_diagnostics,
    parse_vendor_retour_diagnostics,
    parse_vk_layer_probe_diagnostics,
)
from .plan import PlanResult, build_fix_steps, build_plan  # noqa: E402, F401
from .runner import (  # noqa: E402, F401
    DEFAULT_WSL_TIMEOUT_S,
    build_wsl_command,
    detect_wsl_python,
    dispatch_to_wsl,
    map_path_to_wsl,
    run_steps,
)


def _positive_float(raw: str) -> float:
    try:
        value = float(raw)
    except ValueError as exc:
        raise argparse.ArgumentTypeError(f"must be a positive number (got {raw!r})") from exc
    if value <= 0 or value != value or value == float("inf"):
        raise argparse.ArgumentTypeError(f"must be a finite positive number (got {raw!r})")
    return value


def _list_shellcheck_files(root: pathlib.Path) -> tuple[str, ...]:
    """Return sorted deduplicated existing tracked and untracked (non-ignored) shellcheck targets."""
    tracked = _git_lines(root, ["ls-files", "--", ".githooks/*", "*.sh"])[1]
    untracked = _git_lines(
        root, ["ls-files", "--others", "--exclude-standard", "--", ".githooks/*", "*.sh"]
    )[1]
    return tuple(sorted(p for p in (set(tracked) | set(untracked)) if (root / p).is_file()))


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
    parser.add_argument(
        "--base", default="origin/main", help="Git base ref for --changed (default: origin/main)"
    )
    parser.add_argument("--no-x86", action="store_true", help="Skip i686-pc-windows-msvc clippy")
    parser.add_argument(
        "--no-cargo",
        action="store_true",
        help="Run only non-Cargo hygiene, tools tests, and fixes without invoking Cargo",
    )
    parser.add_argument(
        "--skip-deny",
        action="store_true",
        help="Skip optional cargo-deny checks (workspace and fuzz)",
    )
    parser.add_argument(
        "--skip-machete", action="store_true", help="Skip optional cargo-machete check"
    )
    parser.add_argument(
        "--no-linters",
        action="store_true",
        help="Skip optional linters (actionlint, shellcheck, ruff, mypy, typos)",
    )
    parser.add_argument("--skip-tests", action="store_true", help="Skip Rust test execution")
    parser.add_argument(
        "--allow-network",
        action="store_true",
        help="Pass --allow-network to check_notices.py so cargo metadata may fetch sparse-index metadata",
    )
    parser.add_argument(
        "--strict",
        action="store_true",
        help=(
            "Fail instead of warning when optional tools "
            "(cargo-deny, cargo-machete, actionlint, shellcheck, ruff, mypy, typos; "
            "naga is exempt to match CI) are missing"
        ),
    )
    parser.add_argument(
        "--fix",
        action="store_true",
        help="Auto-format and regenerate architecture map before checks",
    )
    parser.add_argument(
        "--keep-going",
        action="store_true",
        help="Run all remaining verification steps even after a failure",
    )
    parser.add_argument(
        "--step-timeout",
        type=_positive_float,
        default=None,
        help="Override per-step timeout in seconds (positive float)",
    )
    parser.add_argument(
        "--wsl-timeout",
        type=_positive_float,
        default=None,
        help="Override overall WSL dispatch timeout in seconds (positive float)",
    )
    parser.add_argument(
        "--dry-run", action="store_true", help="Print planned steps without running them"
    )
    parser.add_argument(
        "--json",
        action="store_true",
        dest="as_json",
        help="Emit JSON output (for both --dry-run and real runs)",
    )
    args = parser.parse_args(argv)

    root = args.root.resolve()
    host_platform = "win32" if os.name == "nt" else sys.platform
    target_platform = resolve_target_platform(
        host_platform,
        platform_arg=args.platform,
        force_linux=args.linux,
    )

    if (
        not args.no_cargo
        and not args.dry_run
        and target_platform == "linux"
        and host_platform.startswith("win")
    ):
        return dispatch_to_wsl(
            root,
            args,
            as_json=args.as_json,
            timeout_s=DEFAULT_WSL_TIMEOUT_S if args.wsl_timeout is None else args.wsl_timeout,
        )
    if (
        not args.no_cargo
        and not args.dry_run
        and target_platform.startswith("win")
        and not host_platform.startswith("win")
    ):
        return _emit_error(
            f"Cannot execute --platform {target_platform} verification on host platform "
            f"`{host_platform}`. Run on Windows or pass `--platform {target_platform} --dry-run` "
            "to preview the plan.",
            platform_name=target_platform,
            as_json=args.as_json,
        )

    graph = wg.load_workspace(root)
    run_all = bool(args.all)
    detect_warnings: list[str] = []
    detect_strict_errors: list[str] = []
    changed_files = (
        None
        if run_all
        else detect_changed_files(
            root,
            args.base,
            warnings=detect_warnings,
            strict=args.strict,
            strict_errors=detect_strict_errors,
        )
    )
    if args.no_cargo:
        has_nextest = False
        has_i686 = False
        has_cargo_deny = False
        has_cargo_machete = False
    else:
        has_nextest = detect_nextest()
        has_i686 = (
            not args.no_x86
            and target_platform.startswith("win")
            and host_platform.startswith("win")
        ) and detect_i686_target()
        has_cargo_deny = False if args.skip_deny else detect_cargo_deny()
        has_cargo_machete = False if args.skip_machete else detect_cargo_machete()

    has_actionlint = False if args.no_linters else detect_actionlint()
    has_shellcheck = False if args.no_linters else detect_shellcheck()
    has_ruff = False if args.no_linters else detect_ruff()
    has_mypy = False if args.no_linters else detect_mypy()
    mypy_exe = (resolve_mypy() or "mypy") if has_mypy else "mypy"
    has_typos = False if args.no_linters else detect_typos()
    shellcheck_files = _list_shellcheck_files(root) if has_shellcheck else ()

    plan_result = build_plan(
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
        strict=args.strict,
        allow_network=args.allow_network,
        as_json=args.as_json,
        has_actionlint=has_actionlint,
        has_shellcheck=has_shellcheck,
        has_ruff=has_ruff,
        has_mypy=has_mypy,
        has_typos=has_typos,
        shellcheck_files=shellcheck_files,
        check_linters=not args.no_linters,
        mypy_exe=mypy_exe,
        dry_run=args.dry_run,
    )
    plan = plan_result.plan
    steps = plan_result.steps
    warnings = (
        [*detect_warnings, *plan_result.warnings] if detect_warnings else plan_result.warnings
    )
    strict_errors: list[str] = (
        [*detect_strict_errors, *plan_result.strict_errors] if args.strict else []
    )
    if strict_errors and not args.dry_run:
        return _emit_error(
            " ".join(strict_errors),
            platform_name=target_platform,
            as_json=args.as_json,
            warnings=warnings,
        )
    if args.fix:
        steps = [
            *build_fix_steps(
                no_cargo=args.no_cargo,
                has_ruff=has_ruff,
                changed_files=changed_files,
            ),
            *steps,
        ]

    if args.dry_run:
        if args.as_json:
            print(
                json.dumps(
                    {
                        "platform": target_platform,
                        "run_all": run_all,
                        "base": args.base,
                        "no_cargo": bool(args.no_cargo),
                        "no_x86": bool(args.no_x86),
                        "skip_deny": bool(args.skip_deny),
                        "skip_machete": bool(args.skip_machete),
                        "no_linters": bool(args.no_linters),
                        "allow_network": bool(args.allow_network),
                        "skip_tests": bool(args.skip_tests),
                        "strict": bool(args.strict),
                        "fix": bool(args.fix),
                        "keep_going": bool(args.keep_going),
                        "changed_files": changed_files,
                        "warnings": warnings,
                        "plan": plan,
                        "steps": [s.to_dict() for s in steps],
                    },
                    indent=2,
                )
            )
        else:
            scope = (
                "all workspace crates" if run_all else f"{len(changed_files or [])} changed file(s)"
            )
            print(f"verify plan ({target_platform}, {scope}):")
            for w in warnings:
                print(f"  WARN: {w}")
            for i, s in enumerate(steps, 1):
                print(f"  {i}. [{s.name}] {_format_cmd(s.cmd)}")
        return 1 if strict_errors else 0

    return run_steps(
        steps,
        root=root,
        warnings=warnings,
        platform_name=target_platform,
        as_json=args.as_json,
        keep_going=args.keep_going,
        step_timeout=args.step_timeout,
    )


def __getattr__(name: str) -> object:
    if name == "DOC_CRATES_LINUX":
        return wg.DOC_CRATES_LINUX
    raise AttributeError(f"module {__name__!r} has no attribute {name!r}")


__all__ = [
    "DOCTEST_EXCLUDE",
    "DOC_CRATES_LINUX",
    "ROOT_DEFAULT",
    "Step",
    "build_fix_steps",
    "build_plan",
    "build_wsl_command",
    "detect_actionlint",
    "detect_cargo_deny",
    "detect_cargo_machete",
    "detect_changed_files",
    "detect_i686_target",
    "detect_mypy",
    "detect_nextest",
    "detect_ruff",
    "detect_shellcheck",
    "detect_typos",
    "dispatch_to_wsl",
    "linux_doc_crates",
    "main",
    "map_path_to_wsl",
    "os",
    "parse_cargo_diagnostics",
    "parse_mypy_diagnostics",
    "parse_notices_diagnostics",
    "parse_ruff_format_diagnostics",
    "parse_rustfmt_diagnostics",
    "parse_shader_diagnostics",
    "parse_test_diagnostics",
    "parse_unittest_diagnostics",
    "parse_vendor_retour_diagnostics",
    "parse_vk_layer_probe_diagnostics",
    "resolve_mypy",
    "resolve_target_platform",
    "run_steps",
    "shutil",
    "subprocess",
    "sys",
]
