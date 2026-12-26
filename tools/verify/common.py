"""Shared constants, data types, and environment detectors for `tools/verify/`."""

from __future__ import annotations

import dataclasses
import json
import pathlib
import shutil
import subprocess
import sys

import workspace_graph as wg

ROOT_DEFAULT = wg.ROOT_DEFAULT

DOCTEST_EXCLUDE = frozenset({
    "peerparty",
})


def linux_doc_crates(graph: wg.WorkspaceGraph) -> frozenset[str]:
    """Derive Linux rustdoc/doctest package names dynamically from the workspace graph."""
    members: list[str] = [
        *graph.shared_members,
        *graph.linux_only_members,
        *graph.app_members,
    ]
    hook_rt = graph.find_member("hook_rt")
    if hook_rt is not None:
        members.append(hook_rt)
    return frozenset(p for p in graph.pkgs_for(members) if p not in DOCTEST_EXCLUDE)


DOC_CRATES_LINUX: frozenset[str] = linux_doc_crates(wg.load_workspace(ROOT_DEFAULT))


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


def _format_cmd(cmd: tuple[str, ...]) -> str:
    parts = []
    for tok in cmd:
        if " " in tok:
            parts.append(f'"{tok}"')
        else:
            parts.append(tok)
    return " ".join(parts)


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
