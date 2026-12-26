"""CI-parity verification and auto-fix plan builders."""

from __future__ import annotations

import sys

import workspace_graph as wg

from .common import (
    DOCTEST_EXCLUDE,
    Step,
    _cargo_env,
    _pkg_args,
    linux_doc_crates,
)


def _needs_tools_tests(changed_files: list[str]) -> bool:
    """Return True if any changed file can affect `tools/` unit tests."""
    for raw in changed_files:
        p = wg.normalize_path(raw)
        if p.startswith(wg.TOOLS_TEST_PREFIXES) or p in wg.TOOLS_TEST_FILES:
            return True
    return False


def _needs_rustfmt_fuzz(changed_files: list[str]) -> bool:
    """Return True if any changed file can affect `fuzz/` formatting."""
    for raw in changed_files:
        p = wg.normalize_path(raw)
        if p.startswith("fuzz/") or p in wg.RUSTFMT_FUZZ_FILES:
            return True
    return False


def _needs_supply_chain(changed_files: list[str]) -> bool:
    """Return True if any changed file can affect `cargo-deny` or `cargo-machete`."""
    for raw in changed_files:
        p = wg.normalize_path(raw)
        if p.endswith(("/Cargo.toml", "/Cargo.lock")) or p in wg.SUPPLY_CHAIN_FILES:
            return True
    return False


def _needs_rustfmt_workspace(changed_files: list[str]) -> bool:
    """Return True if any changed file can affect workspace `cargo fmt --check`."""
    for raw in changed_files:
        p = wg.normalize_path(raw)
        if p.endswith(".rs") or p in wg.RUSTFMT_WORKSPACE_FILES:
            return True
    return False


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
    as_json: bool = False,
    python_exe: str = sys.executable,
    gate_by_paths: bool = True,
) -> tuple[dict[str, object], list[Step], list[str]]:
    """Build the ordered CI-parity verification step list without executing anything.

    When ``gate_by_paths=True`` (default) and ``run_all=False`` with a non-empty
    ``changed_files`` list, unrelated checks (``tools-tests``, ``rustfmt``,
    ``rustfmt-fuzz``, ``cargo-deny``, ``cargo-machete``) are skipped based on
    normalized POSIX paths. Pass ``run_all=True`` or ``gate_by_paths=False`` to
    run all checks regardless of changed paths.
    """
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

    gate_steps = gate_by_paths and not run_all and bool(changed_files)
    norm_changed = [wg.normalize_path(p) for p in changed_files] if gate_steps and changed_files else []
    run_tools_tests = True if not gate_steps else _needs_tools_tests(norm_changed)
    run_rustfmt = True if not gate_steps else _needs_rustfmt_workspace(norm_changed)
    run_rustfmt_fuzz = True if not gate_steps else _needs_rustfmt_fuzz(norm_changed)
    run_supply_chain = True if not gate_steps else _needs_supply_chain(norm_changed)
    has_rs = True if not gate_steps else any(p.endswith(".rs") for p in norm_changed)
    run_machete = True if not gate_steps else (run_supply_chain or has_rs)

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
    warnings: list[str] = []

    if no_cargo:
        return plan, steps, warnings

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
            steps.append(
                Step(
                    "cargo-deny-fuzz",
                    (
                        "cargo",
                        "deny",
                        "check",
                        "advisories",
                        "sources",
                        "--config",
                        "deny.toml",
                        "--locked",
                        "--manifest-path",
                        "fuzz/Cargo.toml",
                    ),
                )
            )
        else:
            msg = (
                "Missing required optional tool `cargo-deny` (--strict)."
                if strict
                else "Skipping cargo-deny: `cargo-deny` is not installed on PATH."
            )
            warnings.append(msg)
        steps.append(Step("check-notices", (python_exe, "tools/check_notices.py")))

    if run_machete and not skip_machete:
        if has_cargo_machete:
            steps.append(Step("cargo-machete", ("cargo", "machete")))
        else:
            msg = (
                "Missing required optional tool `cargo-machete` (--strict)."
                if strict
                else "Skipping cargo-machete: `cargo-machete` is not installed on PATH."
            )
            warnings.append(msg)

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
                        "-D",
                        "dead_code",
                        "-D",
                        "unused_imports",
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
                            "-D",
                            "dead_code",
                            "-D",
                            "unused_imports",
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
            if "peerparty" in app_pkgs:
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
        doc_crates_linux = linux_doc_crates(graph)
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
            doc_pkgs = [p for p in pkgs if p in doc_crates_linux]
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
        for crate in ("peerparty_base", "peerparty_protocol", "peerparty_vk_proto", "peerparty_core"):
            if crate in core_pkgs:
                steps.append(
                    Step(
                        f"feature-check-no-default-{crate}",
                        ("cargo", "check", "--locked", "-p", crate, "--no-default-features", *msg_fmt),
                        cargo_env,
                    )
                )
                steps.append(
                    Step(
                        f"feature-check-all-{crate}",
                        ("cargo", "check", "--locked", "-p", crate, "--all-features", *msg_fmt),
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
            doctest_pkgs = [p for p in pkgs if p in doc_crates_linux]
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
    steps.append(Step("fix-map", (python_exe, "tools/workspace_graph.py", "map", "--write")))
    return steps
