#!/usr/bin/env python3
"""Zero-dependency freshness check for THIRD-PARTY-NOTICES.md against Cargo.lock.

Verifies:
1. Every `(name, version)` entry listed under `## Rust crates linked into the program`
   in `THIRD-PARTY-NOTICES.md` still exists in `Cargo.lock` (catches stale/removed
   crates or version bumps where notices were not regenerated).
2. If the section header states `<N> crates:`, `N` matches the number of listed crate
   bullets.
3. Every direct runtime external dependency declared in workspace member `Cargo.toml`
   files (excluding `[build-dependencies]`, `[dev-dependencies]`, local workspace path
   dependencies, and non-Windows/Linux target blocks) appears in `THIRD-PARTY-NOTICES.md`.
"""

from __future__ import annotations

import argparse
import pathlib
import re
import sys
import tomllib

ROOT_DEFAULT = pathlib.Path(__file__).resolve().parent.parent

SECTION_HEADER = "## Rust crates linked into the program"
COUNT_LINE_RE = re.compile(r"^(\d+)\s+crates:\s")
NOTICE_BULLET_RE = re.compile(r"^-\s+([A-Za-z0-9_-]+)\s+(\d[^\s(]*)\s+\(")

# Target cfg strings that never apply to Windows x64/x86 or Linux x86_64 builds.
_EXCLUDED_TARGET_TOKENS = (
    "android",
    "apple",
    "darwin",
    "emscripten",
    "freebsd",
    "fuchsia",
    "ios",
    "macos",
    "netbsd",
    "openbsd",
    "redox",
    "solaris",
    "wasi",
    "wasm",
)


def parse_lock_packages(lock_path: pathlib.Path) -> dict[str, set[str]]:
    """Return `{name: {version, ...}}` for all packages in `Cargo.lock`."""
    data = tomllib.loads(lock_path.read_text(encoding="utf-8"))
    packages: dict[str, set[str]] = {}
    for pkg in data.get("package", []):
        name = pkg.get("name")
        version = pkg.get("version")
        if isinstance(name, str) and isinstance(version, str):
            packages.setdefault(name, set()).add(version)
    return packages


def parse_notices(notices_path: pathlib.Path) -> tuple[int | None, list[tuple[str, str]]]:
    """Return `(declared_count, [(name, version), ...])` from `THIRD-PARTY-NOTICES.md`.

    Dual-licensed crates can appear once under each reproduced licence text group, so
    returned `(name, version)` pairs are deduplicated in first-seen order.
    """
    text = notices_path.read_text(encoding="utf-8")
    in_section = False
    declared_count: int | None = None
    seen: dict[tuple[str, str], None] = {}
    for raw_line in text.splitlines():
        line = raw_line.strip()
        if not in_section:
            if line == SECTION_HEADER:
                in_section = True
            continue
        if line.startswith("## "):
            break
        if declared_count is None:
            m_count = COUNT_LINE_RE.match(line)
            if m_count:
                declared_count = int(m_count.group(1))
                continue
        m_bullet = NOTICE_BULLET_RE.match(line)
        if m_bullet:
            seen[(m_bullet.group(1), m_bullet.group(2))] = None
    return declared_count, list(seen)


def _target_applies_to_shipped_builds(target_spec: str) -> bool:
    low = target_spec.lower()
    if any(tok in low for tok in _EXCLUDED_TARGET_TOKENS):
        return False
    return True


def _is_workspace_or_path_dep(dep_spec: object, workspace_names: set[str], dep_name: str) -> bool:
    if dep_name in workspace_names:
        return True
    if isinstance(dep_spec, dict) and "path" in dep_spec:
        return True
    return False


def parse_direct_runtime_deps(root: pathlib.Path) -> set[str]:
    """Return names of direct runtime external deps across workspace member crates."""
    root_cargo = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8"))
    members = root_cargo.get("workspace", {}).get("members", [])
    workspace_deps = root_cargo.get("workspace", {}).get("dependencies", {})

    manifests: list[dict] = []
    workspace_names: set[str] = set()
    for rel in members:
        manifest_path = root / rel / "Cargo.toml"
        if not manifest_path.is_file():
            continue
        data = tomllib.loads(manifest_path.read_text(encoding="utf-8"))
        manifests.append(data)
        pkg_name = data.get("package", {}).get("name")
        if isinstance(pkg_name, str):
            workspace_names.add(pkg_name)

    def _pkg_name_for_dep(dep_key: str, dep_spec: object) -> str:
        if isinstance(dep_spec, dict):
            if isinstance(dep_spec.get("package"), str):
                return dep_spec["package"]
            if dep_spec.get("workspace") is True:
                ws_spec = workspace_deps.get(dep_key)
                if isinstance(ws_spec, dict) and isinstance(ws_spec.get("package"), str):
                    return ws_spec["package"]
        return dep_key

    external_deps: set[str] = set()
    for data in manifests:
        dep_tables: list[dict] = []
        if isinstance(data.get("dependencies"), dict):
            dep_tables.append(data["dependencies"])
        targets = data.get("target", {})
        if isinstance(targets, dict):
            for target_spec, target_cfg in targets.items():
                if not _target_applies_to_shipped_builds(str(target_spec)):
                    continue
                if isinstance(target_cfg, dict) and isinstance(target_cfg.get("dependencies"), dict):
                    dep_tables.append(target_cfg["dependencies"])
        for table in dep_tables:
            for dep_key, dep_spec in table.items():
                pkg_name = _pkg_name_for_dep(dep_key, dep_spec)
                if _is_workspace_or_path_dep(dep_spec, workspace_names, pkg_name):
                    continue
                external_deps.add(pkg_name)
    return external_deps


def check_notices(root: pathlib.Path = ROOT_DEFAULT) -> list[str]:
    """Return a list of violation strings (empty when THIRD-PARTY-NOTICES.md is fresh)."""
    lock_path = root / "Cargo.lock"
    notices_path = root / "THIRD-PARTY-NOTICES.md"
    if not lock_path.is_file():
        return [f"Missing {lock_path}"]
    if not notices_path.is_file():
        return [f"Missing {notices_path}"]

    lock_pkgs = parse_lock_packages(lock_path)
    declared_count, entries = parse_notices(notices_path)
    if not entries:
        return [
            f"THIRD-PARTY-NOTICES.md: no crate bullets found under '{SECTION_HEADER}'"
        ]

    errors: list[str] = []
    if declared_count is not None and declared_count != len(entries):
        errors.append(
            f"THIRD-PARTY-NOTICES.md: header declares {declared_count} crates "
            f"but {len(entries)} crate bullets were found"
        )

    notice_names: set[str] = set()
    for name, version in entries:
        notice_names.add(name)
        lock_versions = lock_pkgs.get(name)
        if not lock_versions:
            errors.append(
                f"THIRD-PARTY-NOTICES.md: crate '{name} {version}' is not present in Cargo.lock"
            )
        elif version not in lock_versions:
            known = ", ".join(sorted(lock_versions))
            errors.append(
                f"THIRD-PARTY-NOTICES.md: crate '{name} {version}' does not match "
                f"Cargo.lock version(s) [{known}]"
            )

    if (root / "Cargo.toml").is_file():
        for dep in sorted(parse_direct_runtime_deps(root)):
            if dep not in notice_names:
                errors.append(
                    f"THIRD-PARTY-NOTICES.md: direct runtime dependency '{dep}' "
                    "is missing from notices"
                )
    return errors


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--root",
        type=pathlib.Path,
        default=ROOT_DEFAULT,
        help="Repository root directory (default: parent of tools/)",
    )
    args = parser.parse_args(argv)
    errors = check_notices(args.root)
    if errors:
        for err in errors:
            print(err, file=sys.stderr)
        return 1
    _, entries = parse_notices(args.root / "THIRD-PARTY-NOTICES.md")
    print(f"THIRD-PARTY-NOTICES.md OK ({len(entries)} crates verified against Cargo.lock)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
