"""CI-parity verification and auto-fix plan builders."""

from __future__ import annotations

import json
import os
import pathlib
import re
import shutil
import subprocess
import sys

import workspace_graph as wg
from workspace_graph.ci_plan import (
    is_ruff_path,
    is_rustfmt_fuzz_path,
    is_rustfmt_workspace_path,
    is_supply_chain_path,
    is_tools_test_path,
)

from .common import (
    DOCTEST_EXCLUDE,
    Step,
    _cargo_env,
    _pkg_args,
    linux_doc_crates,
)

_LINUX_LVP_ICD_PATH = "/usr/share/vulkan/icd.d/lvp_icd.x86_64.json"


def resolve_target_dir(root: pathlib.Path | None = None, *, dry_run: bool = False) -> str:
    """Resolve Cargo's target directory: CARGO_TARGET_DIR, cargo metadata, or 'target'."""
    env_dir = os.environ.get("CARGO_TARGET_DIR", "").strip()
    if env_dir:
        return env_dir.rstrip("/\\") or env_dir
    if dry_run:
        return "target"
    cargo = shutil.which("cargo")
    if cargo:
        cmd = [cargo, "metadata", "--format-version", "1", "--no-deps", "--offline"]
        if root is not None:
            cmd.extend(["--manifest-path", str(root / "Cargo.toml")])
        try:
            res = subprocess.run(
                cmd,
                cwd=root,
                capture_output=True,
                text=True,
                timeout=30.0,
            )
            if res.returncode == 0:
                data = json.loads(res.stdout)
                target_dir = data.get("target_directory")
                if isinstance(target_dir, str) and target_dir.strip():
                    return target_dir.strip().rstrip("/\\") or target_dir.strip()
        except (OSError, subprocess.TimeoutExpired, json.JSONDecodeError, ValueError):
            pass
    return "target"


_TYPOS_PATHS = (
    ".github/",
    ".githooks/",
    "crates/",
    "docs/",
    "fuzz/",
    "tests/",
    "tools/",
    "README.md",
    "AGENTS.md",
    "CONTRIBUTING.md",
    "LEGAL.md",
    "SECURITY.md",
    "CHANGELOG.md",
)
_TYPOS_RE = re.compile(
    r"^(?:"
    + "|".join(re.escape(p) if p.endswith("/") else f"{re.escape(p)}$" for p in _TYPOS_PATHS)
    + r"|(?:\.|_)?typos\.toml$)"
)


_SHELLCHECK_RE = re.compile(
    r"(?:^\.githooks/|\.sh$|^\.github/workflows/[^/]+\.yml$|^\.github/actions/[^/]+/action\.yml$)"
)


def _needs_shellcheck(changed_files: list[str]) -> bool:
    """Return True if any changed file can affect `shellcheck` (matches `ci.yml`)."""
    return any(_SHELLCHECK_RE.search(wg.normalize_path(raw)) for raw in changed_files)


def _needs_ruff(changed_files: list[str]) -> bool:
    """Return True if any changed file can affect `ruff`."""
    return any(is_ruff_path(wg.normalize_path(raw)) for raw in changed_files)


def _needs_mypy(changed_files: list[str]) -> bool:
    """Return True if any changed file can affect `mypy tools tests` (matches `ci.yml` `run_ruff` gate)."""
    return _needs_ruff(changed_files)


def _needs_rustfmt_fuzz(changed_files: list[str]) -> bool:
    """Return True if any changed file can affect `fuzz/` formatting."""
    return any(is_rustfmt_fuzz_path(wg.normalize_path(raw)) for raw in changed_files)


_SHADER_PREFIXES = (
    "crates/hooks/hook_video/src/video/glsl/",
    "crates/app/gfx/src/glsl/",
)
_SHADER_FILES = frozenset(
    {
        "tools/vk_shaders.py",
        "crates/hooks/hook_video/src/video/vkshaders.rs",
        "crates/app/gfx/src/vkblit_shaders.rs",
    }
)


def _needs_shaders(changed_files: list[str]) -> bool:
    """Return True if any changed file can affect `tools/vk_shaders.py --check`."""
    for raw in changed_files:
        p = wg.normalize_path(raw)
        if p.startswith(_SHADER_PREFIXES) or p in _SHADER_FILES:
            return True
    return False


class PlanResult(tuple[dict[str, object], list[Step], list[str]]):
    """Verification plan result carrying typed `strict_errors`.

    Subclasses ``tuple[dict[str, object], list[Step], list[str]]`` so unpacking
    as ``plan, steps, warnings = result`` preserves exact static types.
    """

    strict_errors: list[str]

    def __new__(
        cls,
        plan: dict[str, object],
        steps: list[Step],
        warnings: list[str],
        strict_errors: list[str] | None = None,
    ) -> PlanResult:
        obj = super().__new__(cls, (plan, steps, warnings))
        obj.strict_errors = list(strict_errors) if strict_errors is not None else []
        return obj

    @property
    def plan(self) -> dict[str, object]:
        return self[0]

    @property
    def steps(self) -> list[Step]:
        return self[1]

    @property
    def warnings(self) -> list[str]:
        return self[2]


def _missing_tool_warning(tool: str, *, strict: bool) -> str:
    return (
        f"Missing required optional tool `{tool}` (--strict)."
        if strict
        else f"Skipping {tool}: `{tool}` is not installed on PATH."
    )


def _add_optional_tool(
    steps: list[Step],
    warnings: list[str],
    *,
    tool: str,
    available: bool,
    strict: bool,
    tool_steps: list[Step],
    strict_errors: list[str] | None = None,
) -> None:
    if available:
        steps.extend(tool_steps)
    else:
        msg = _missing_tool_warning(tool, strict=strict)
        warnings.append(msg)
        if strict and strict_errors is not None:
            strict_errors.append(msg)


def _clippy_step(
    name: str,
    pkgs: list[str],
    msg_fmt: tuple[str, ...],
    cargo_env: dict[str, str],
    *,
    lib_only: bool = False,
    target: str | None = None,
) -> Step:
    scope = "--lib" if lib_only else "--all-targets"
    target_args = ("--target", target) if target else ()
    return Step(
        name,
        (
            "cargo",
            "clippy",
            "--locked",
            "--no-deps",
            scope,
            *msg_fmt,
            *_pkg_args(pkgs),
            *target_args,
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


def _append_linter_steps(
    steps: list[Step],
    warnings: list[str],
    *,
    run_actionlint: bool,
    run_shellcheck: bool,
    run_ruff: bool,
    run_mypy: bool = False,
    run_typos: bool,
    has_actionlint: bool,
    has_shellcheck: bool,
    has_ruff: bool,
    has_mypy: bool = False,
    has_typos: bool,
    shellcheck_files: tuple[str, ...],
    strict: bool,
    as_json: bool = False,
    mypy_exe: str = "mypy",
    strict_errors: list[str] | None = None,
) -> None:
    if run_actionlint:
        actionlint_cmd = ("actionlint", "-format", "{{json .}}") if as_json else ("actionlint",)
        _add_optional_tool(
            steps,
            warnings,
            tool="actionlint",
            available=has_actionlint,
            strict=strict,
            tool_steps=[Step("actionlint", actionlint_cmd)],
            strict_errors=strict_errors,
        )
    if run_shellcheck:
        if not has_shellcheck:
            msg = _missing_tool_warning("shellcheck", strict=strict)
            warnings.append(msg)
            if strict and strict_errors is not None:
                strict_errors.append(msg)
        elif shellcheck_files:
            sc_fmt = ("-f", "json") if as_json else ()
            steps.append(Step("shellcheck", ("shellcheck", *sc_fmt, *shellcheck_files)))
        else:
            warnings.append("Skipping shellcheck: no shellcheck target files were provided.")
    if run_ruff:
        ruff_fmt = ("--output-format=json",) if as_json else ()
        _add_optional_tool(
            steps,
            warnings,
            tool="ruff",
            available=has_ruff,
            strict=strict,
            tool_steps=[
                Step("ruff", ("ruff", "check", *ruff_fmt, "tools", "tests")),
                Step("ruff-format", ("ruff", "format", "--check", "tools", "tests")),
            ],
            strict_errors=strict_errors,
        )
    if run_mypy:
        _add_optional_tool(
            steps,
            warnings,
            tool="mypy",
            available=has_mypy,
            strict=strict,
            tool_steps=[Step("mypy", (mypy_exe, "tools", "tests"))],
            strict_errors=strict_errors,
        )
    if run_typos:
        typos_fmt = ("--format", "json") if as_json else ()
        _add_optional_tool(
            steps,
            warnings,
            tool="typos",
            available=has_typos,
            strict=strict,
            tool_steps=[Step("typos", ("typos", *typos_fmt, *_TYPOS_PATHS))],
            strict_errors=strict_errors,
        )


def _append_test_steps(
    steps: list[Step],
    pkgs: list[str],
    *,
    has_nextest: bool,
    env: dict[str, str],
) -> None:
    if not pkgs:
        return
    if "peerparty_core" in pkgs:
        # Cap concurrency for peerparty_core only to avoid port/timing contention
        # in loopback and socket tests while letting other packages run at full parallelism.
        other_pkgs = [p for p in pkgs if p != "peerparty_core"]
        if has_nextest:
            core_cmd: tuple[str, ...] = (
                "cargo",
                "nextest",
                "run",
                "--profile",
                "ci",
                "--test-threads",
                "6",
                "--locked",
                "-p",
                "peerparty_core",
            )
            other_cmd: tuple[str, ...] = (
                "cargo",
                "nextest",
                "run",
                "--profile",
                "ci",
                "--locked",
                *_pkg_args(other_pkgs),
            )
        else:
            core_cmd = (
                "cargo",
                "test",
                "--locked",
                "-p",
                "peerparty_core",
                "--",
                "--test-threads",
                "6",
            )
            other_cmd = (
                "cargo",
                "test",
                "--locked",
                *_pkg_args(other_pkgs),
            )
        steps.append(Step("tests-core", core_cmd, env))
        if other_pkgs:
            steps.append(Step("tests", other_cmd, env))
        return
    runner = (
        ("cargo", "nextest", "run", "--profile", "ci", "--locked")
        if has_nextest
        else ("cargo", "test", "--locked")
    )
    steps.append(Step("tests", (*runner, *_pkg_args(pkgs)), env))


def _append_windows_steps(
    graph: wg.WorkspaceGraph,
    steps: list[Step],
    warnings: list[str],
    *,
    core_pkgs: list[str],
    hook_pkgs: list[str],
    hook_x86_pkgs: list[str],
    app_pkgs: list[str],
    include_x86: bool,
    skip_tests: bool,
    has_nextest: bool,
    has_i686_target: bool,
    as_json: bool,
    cargo_env: dict[str, str],
    test_runner: tuple[str, ...],
) -> None:
    core_hook = [*core_pkgs, *hook_pkgs]
    doc_pkgs = [p for p in (*core_pkgs, *hook_pkgs, *app_pkgs) if p not in DOCTEST_EXCLUDE]
    msg_fmt = ("--message-format=json",) if as_json else ()
    if core_hook:
        steps.append(_clippy_step("clippy-x64", core_hook, msg_fmt, cargo_env))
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
                _clippy_step(
                    "clippy-x86",
                    hook_x86_pkgs,
                    msg_fmt,
                    cargo_env,
                    target="i686-pc-windows-msvc",
                )
            )
        else:
            warnings.append(
                "Skipping clippy-x86: rustup target `i686-pc-windows-msvc` is not installed "
                "(run `rustup target add i686-pc-windows-msvc`)."
            )
    if app_pkgs:
        steps.append(_clippy_step("clippy-app", app_pkgs, msg_fmt, cargo_env))
        if not core_hook and doc_pkgs:
            steps.append(
                Step(
                    "doc-check",
                    ("cargo", "doc", "--locked", "--no-deps", *msg_fmt, *_pkg_args(doc_pkgs)),
                    {**cargo_env, "RUSTDOCFLAGS": "-D warnings"},
                )
            )
        if "peerparty" in app_pkgs:
            steps.append(
                Step(
                    "bin-check",
                    (
                        "cargo",
                        "rustc",
                        "--profile",
                        "testexe",
                        "--locked",
                        "-p",
                        "peerparty",
                        "--bin",
                        "peerparty",
                        *msg_fmt,
                        "--",
                        "-D",
                        "warnings",
                    ),
                    cargo_env,
                )
            )
    if not skip_tests:
        test_pkgs = [*core_pkgs, *hook_pkgs, *app_pkgs]
        _append_test_steps(steps, test_pkgs, has_nextest=has_nextest, env=cargo_env)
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
        doctest_pkgs = wg.filter_doctest_crates(
            graph,
            [p for p in test_pkgs if p not in DOCTEST_EXCLUDE],
        )
        if doctest_pkgs:
            steps.append(
                Step(
                    "doctests",
                    ("cargo", "test", "--doc", "--locked", *_pkg_args(doctest_pkgs)),
                    cargo_env,
                )
            )


def _append_linux_steps(
    graph: wg.WorkspaceGraph,
    steps: list[Step],
    *,
    core_pkgs: list[str],
    linux_pkgs: list[str],
    skip_tests: bool,
    has_nextest: bool,
    as_json: bool,
    cargo_env: dict[str, str],
    python_exe: str = sys.executable,
    dry_run: bool = False,
) -> None:
    pkgs = [*core_pkgs, *linux_pkgs]
    doc_crates_linux = linux_doc_crates(graph)
    msg_fmt = ("--message-format=json",) if as_json else ()
    linux_cargo_env = dict(cargo_env)
    if shutil.which("ld.lld"):
        existing_rustflags = (
            linux_cargo_env.get("RUSTFLAGS") or os.environ.get("RUSTFLAGS", "")
        ).strip()
        lld_flag = "-C link-arg=-fuse-ld=lld"
        if lld_flag not in existing_rustflags:
            linux_cargo_env["RUSTFLAGS"] = (
                f"{existing_rustflags} {lld_flag}" if existing_rustflags else lld_flag
            )
    if pkgs:
        steps.append(_clippy_step("clippy-linux", pkgs, msg_fmt, linux_cargo_env))
        doc_pkgs = [p for p in pkgs if p in doc_crates_linux]
        if doc_pkgs:
            steps.append(
                Step(
                    "doc-check",
                    ("cargo", "doc", "--locked", "--no-deps", *msg_fmt, *_pkg_args(doc_pkgs)),
                    {**linux_cargo_env, "RUSTDOCFLAGS": "-D warnings"},
                )
            )
    if "peerparty" in linux_pkgs:
        steps.append(
            Step(
                "bin-check",
                (
                    "cargo",
                    "rustc",
                    "--profile",
                    "testexe",
                    "--locked",
                    "-p",
                    "peerparty",
                    "--bin",
                    "peerparty",
                    *msg_fmt,
                    "--",
                    "-D",
                    "warnings",
                ),
                linux_cargo_env,
            )
        )
    if core_pkgs:
        for crate in wg.sanitizer_core_pkgs(graph):
            steps.append(
                Step(
                    f"feature-check-no-default-{crate}",
                    ("cargo", "check", "--locked", "-p", crate, "--no-default-features", *msg_fmt),
                    linux_cargo_env,
                )
            )
            steps.append(
                Step(
                    f"feature-check-all-{crate}",
                    ("cargo", "check", "--locked", "-p", crate, "--all-features", *msg_fmt),
                    linux_cargo_env,
                )
            )
    if not skip_tests and pkgs:
        test_env = dict(linux_cargo_env)
        has_lvp_icd = pathlib.Path(_LINUX_LVP_ICD_PATH).is_file()
        if has_lvp_icd:
            test_env["VK_ICD_FILENAMES"] = _LINUX_LVP_ICD_PATH
        _append_test_steps(steps, pkgs, has_nextest=has_nextest, env=test_env)
        doctest_pkgs = wg.filter_doctest_crates(
            graph,
            [p for p in pkgs if p in doc_crates_linux],
        )
        if doctest_pkgs:
            steps.append(
                Step(
                    "doctests",
                    ("cargo", "test", "--doc", "--locked", *_pkg_args(doctest_pkgs)),
                    test_env,
                )
            )
        if "peerparty_vk_layer" in linux_pkgs:
            steps.append(
                Step(
                    "vk-layer-build",
                    ("cargo", "build", "--locked", "-p", "peerparty_vk_layer", *msg_fmt),
                    linux_cargo_env,
                )
            )
            probe_env = {"VK_ICD_FILENAMES": _LINUX_LVP_ICD_PATH} if has_lvp_icd else {}
            vk_layer_path = (
                f"{resolve_target_dir(graph.root, dry_run=dry_run)}/debug/libpeerparty_vk_layer.so"
            )
            steps.append(
                Step(
                    "vk-layer-probe",
                    (
                        python_exe,
                        "tests/linux_runtime_probe.py",
                        "--vk-layer",
                        vk_layer_path,
                    ),
                    probe_env,
                )
            )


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
    strict: bool = False,
    allow_network: bool = False,
    as_json: bool = False,
    python_exe: str = sys.executable,
    gate_by_paths: bool = True,
    has_actionlint: bool = False,
    has_shellcheck: bool = False,
    has_ruff: bool = False,
    has_mypy: bool = False,
    has_typos: bool = False,
    shellcheck_files: tuple[str, ...] = (),
    check_linters: bool = True,
    mypy_exe: str = "mypy",
    dry_run: bool = False,
) -> PlanResult:
    """Build the ordered CI-parity verification step list without executing anything.

    When ``gate_by_paths=True`` (default) and ``run_all=False`` with a non-None
    ``changed_files`` list, unrelated checks (``tools-tests``, ``rustfmt``,
    ``rustfmt-fuzz``, ``cargo-deny``, ``cargo-machete``, ``actionlint``,
    ``shellcheck``, ``ruff``, ``mypy``, ``typos``) are skipped based on normalized
    POSIX paths (an empty list ``[]`` skips all path-gated checks). Pass
    ``run_all=True`` or ``gate_by_paths=False`` to run all checks regardless of
    changed paths.
    """
    event_name = "push" if run_all else "pull_request"
    plan = wg.compute_ci_plan(
        graph,
        event_name=event_name,
        changed_files=None if run_all else (changed_files or []),
        pr_labels=set(),
    )
    core_pkgs: list[str] = list(plan["core_pkgs"])  # type: ignore[call-overload]
    hook_pkgs: list[str] = list(plan["hook_pkgs"])  # type: ignore[call-overload]
    hook_x86_pkgs: list[str] = list(plan["hook_x86_pkgs"])  # type: ignore[call-overload]
    app_pkgs: list[str] = list(plan["app_pkgs"])  # type: ignore[call-overload]
    linux_pkgs: list[str] = list(plan["linux_pkgs"])  # type: ignore[call-overload]

    gate_steps = gate_by_paths and not run_all and changed_files is not None
    norm_changed = (
        [wg.normalize_path(p) for p in changed_files] if gate_steps and changed_files else []
    )
    # Gate checks by exact path rather than compute_ci_plan() flags, since FULL_TRIGGER_RE turns them all on for CI.
    run_tools_tests = True if not gate_steps else any(is_tools_test_path(p) for p in norm_changed)
    run_rustfmt = (
        True if not gate_steps else any(is_rustfmt_workspace_path(p) for p in norm_changed)
    )
    run_rustfmt_fuzz = True if not gate_steps else _needs_rustfmt_fuzz(norm_changed)
    run_supply_chain = (
        True if not gate_steps else any(is_supply_chain_path(p) for p in norm_changed)
    )
    run_shaders = True if not gate_steps else _needs_shaders(norm_changed)
    has_rs = True if not gate_steps else any(p.endswith(".rs") for p in norm_changed)
    run_machete = True if not gate_steps else (run_supply_chain or has_rs)
    run_actionlint = True if not gate_steps else any(p.startswith(".github/") for p in norm_changed)
    run_shellcheck = True if not gate_steps else _needs_shellcheck(norm_changed)
    run_ruff = True if not gate_steps else _needs_ruff(norm_changed)
    run_mypy = True if not gate_steps else _needs_mypy(norm_changed)
    run_typos = True if not gate_steps else any(_TYPOS_RE.match(p) for p in norm_changed)

    cargo_env = _cargo_env()
    hygiene_cmd = (
        (python_exe, "tools/hygiene_check.py", "--json")
        if as_json
        else (python_exe, "tools/hygiene_check.py")
    )
    steps: list[Step] = [Step("hygiene", hygiene_cmd)]
    if run_tools_tests:
        steps.append(
            Step(
                "tools-tests",
                (python_exe, "-m", "unittest", "discover", "-s", "tools", "-p", "test_*.py", "-v"),
            )
        )
    # Matches ci.yml, which always runs vendor/retour patch verification.
    vendor_retour_cmd = (
        (python_exe, "tools/check_vendor_retour.py", "--json")
        if as_json
        else (python_exe, "tools/check_vendor_retour.py")
    )
    steps.append(Step("check-vendor-retour", vendor_retour_cmd))
    warnings: list[str] = []
    strict_errors: list[str] = []
    if run_shaders:
        # CI does not run `naga`, so keep strict=False to match CI behavior.
        _add_optional_tool(
            steps,
            warnings,
            tool="naga",
            available=shutil.which("naga") is not None,
            strict=False,
            tool_steps=[Step("shaders-check", (python_exe, "tools/vk_shaders.py", "--check"))],
        )

    if run_supply_chain and no_cargo:
        notices_cmd = (
            (python_exe, "tools/check_notices.py", "--lockfile-only", "--json")
            if as_json
            else (python_exe, "tools/check_notices.py", "--lockfile-only")
        )
        steps.append(Step("check-notices", notices_cmd))

    if no_cargo:
        if check_linters:
            _append_linter_steps(
                steps,
                warnings,
                run_actionlint=run_actionlint,
                run_shellcheck=run_shellcheck,
                run_ruff=run_ruff,
                run_mypy=run_mypy,
                run_typos=run_typos,
                has_actionlint=has_actionlint,
                has_shellcheck=has_shellcheck,
                has_ruff=has_ruff,
                has_mypy=has_mypy,
                has_typos=has_typos,
                shellcheck_files=shellcheck_files,
                strict=strict,
                as_json=as_json,
                mypy_exe=mypy_exe,
                strict_errors=strict_errors,
            )
        return PlanResult(plan, steps, warnings, strict_errors)

    if run_rustfmt:
        steps.append(Step("rustfmt", ("cargo", "fmt", "--all", "--", "--check")))
    if run_rustfmt_fuzz:
        steps.append(
            Step(
                "rustfmt-fuzz",
                ("cargo", "fmt", "--manifest-path", "fuzz/Cargo.toml", "--", "--check"),
            )
        )

    if run_supply_chain and not skip_deny:
        deny_fmt = ("--format", "json") if as_json else ()
        _add_optional_tool(
            steps,
            warnings,
            tool="cargo-deny",
            available=has_cargo_deny,
            strict=strict,
            strict_errors=strict_errors,
            tool_steps=[
                Step(
                    "cargo-deny",
                    (
                        "cargo",
                        "deny",
                        *deny_fmt,
                        "--log-level",
                        "warn",
                        "--manifest-path",
                        "./Cargo.toml",
                        "--locked",
                        "check",
                        "licenses",
                        "bans",
                        "sources",
                        "advisories",
                    ),
                ),
                Step(
                    "cargo-deny-fuzz",
                    (
                        "cargo",
                        "deny",
                        *deny_fmt,
                        "--log-level",
                        "warn",
                        "--manifest-path",
                        "fuzz/Cargo.toml",
                        "--config",
                        "fuzz/deny.toml",
                        "--locked",
                        "check",
                        "advisories",
                        "bans",
                        "licenses",
                        "sources",
                    ),
                ),
            ],
        )
    if run_supply_chain:
        notices_args: list[str] = [python_exe, "tools/check_notices.py"]
        if strict:
            notices_args.append("--strict-metadata")
        if allow_network:
            notices_args.append("--allow-network")
        if as_json:
            notices_args.append("--json")
        steps.append(Step("check-notices", tuple(notices_args)))

    if run_machete and not skip_machete:
        _add_optional_tool(
            steps,
            warnings,
            tool="cargo-machete",
            available=has_cargo_machete,
            strict=strict,
            strict_errors=strict_errors,
            tool_steps=[Step("cargo-machete", ("cargo", "machete"))],
        )

    if check_linters:
        _append_linter_steps(
            steps,
            warnings,
            run_actionlint=run_actionlint,
            run_shellcheck=run_shellcheck,
            run_ruff=run_ruff,
            run_mypy=run_mypy,
            run_typos=run_typos,
            has_actionlint=has_actionlint,
            has_shellcheck=has_shellcheck,
            has_ruff=has_ruff,
            has_mypy=has_mypy,
            has_typos=has_typos,
            shellcheck_files=shellcheck_files,
            strict=strict,
            as_json=as_json,
            mypy_exe=mypy_exe,
            strict_errors=strict_errors,
        )

    is_windows = platform_name.startswith("win")
    is_linux = platform_name.startswith("linux")
    test_runner = (
        ("cargo", "nextest", "run", "--profile", "ci", "--locked")
        if has_nextest
        else ("cargo", "test", "--locked")
    )

    if is_windows:
        _append_windows_steps(
            graph,
            steps,
            warnings,
            core_pkgs=core_pkgs,
            hook_pkgs=hook_pkgs,
            hook_x86_pkgs=hook_x86_pkgs,
            app_pkgs=app_pkgs,
            include_x86=include_x86,
            skip_tests=skip_tests,
            has_nextest=has_nextest,
            has_i686_target=has_i686_target,
            as_json=as_json,
            cargo_env=cargo_env,
            test_runner=test_runner,
        )
    elif is_linux:
        _append_linux_steps(
            graph,
            steps,
            core_pkgs=core_pkgs,
            linux_pkgs=linux_pkgs,
            skip_tests=skip_tests,
            has_nextest=has_nextest,
            as_json=as_json,
            cargo_env=cargo_env,
            python_exe=python_exe,
            dry_run=dry_run,
        )
    else:
        warnings.append(
            f"Unsupported platform `{platform_name}`: skipped platform-specific Cargo "
            "clippy/doc/test steps; cross-platform hygiene, supply-chain, formatting, "
            "and linter checks still ran."
        )

    return PlanResult(plan, steps, warnings, strict_errors)


_MAP_REGEN_RE = re.compile(
    r"^(?:Cargo\.toml|crates/[^/]+/[^/]+/(?:Cargo\.toml|src/(?:lib|main)\.rs|AGENTS\.md)"
    r"|tools/workspace_graph/|tools/workspace_graph\.py$)"
)


def _needs_map_regen(changed_files: list[str]) -> bool:
    """Return True if any changed file can affect `docs/architecture-map.md`."""
    return any(_MAP_REGEN_RE.match(wg.normalize_path(raw)) for raw in changed_files)


def build_fix_steps(
    python_exe: str = sys.executable,
    *,
    no_cargo: bool = False,
    has_ruff: bool = False,
    changed_files: list[str] | None = None,
) -> list[Step]:
    """Return auto-fix steps executed before verification when `--fix` is supplied."""
    steps: list[Step] = []
    if not no_cargo:
        if changed_files is None or any(
            is_rustfmt_workspace_path(wg.normalize_path(p)) for p in changed_files
        ):
            steps.append(Step("fix-fmt", ("cargo", "fmt", "--all")))
        if changed_files is None or _needs_rustfmt_fuzz(changed_files):
            steps.append(
                Step("fix-fmt-fuzz", ("cargo", "fmt", "--manifest-path", "fuzz/Cargo.toml"))
            )
    if has_ruff and (changed_files is None or _needs_ruff(changed_files)):
        steps.append(Step("fix-ruff-check", ("ruff", "check", "--fix", "tools", "tests")))
        steps.append(Step("fix-ruff-fmt", ("ruff", "format", "tools", "tests")))
    if changed_files is None or _needs_map_regen(changed_files):
        steps.append(Step("fix-map", (python_exe, "tools/workspace_graph.py", "map", "--write")))
    return steps
