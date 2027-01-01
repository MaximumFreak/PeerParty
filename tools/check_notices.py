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
import json
import pathlib
import re
import shutil
import subprocess
import sys

if sys.version_info < (3, 11):
    raise SystemExit("check_notices.py requires Python 3.11+ (stdlib tomllib)")

import tomllib  # noqa: E402

_TOOLS_DIR = str(pathlib.Path(__file__).resolve().parent)
if _TOOLS_DIR not in sys.path:
    sys.path.insert(0, _TOOLS_DIR)

from workspace_graph import ROOT_DEFAULT  # noqa: E402

SECTION_HEADER = "## Rust crates linked into the program"
COUNT_LINE_RE = re.compile(r"^(\d+)\s+crates:\s")
NOTICE_BULLET_RE = re.compile(r"^-\s+([A-Za-z0-9_-]+)\s+(\d[^\s(]*)\s+\(")

# Target triple components that never apply to Windows x64/x86 or Linux x86_64 builds.
_EXCLUDED_TRIPLE_TOKENS = frozenset(
    {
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
        "wasm32",
        "wasm64",
    }
)

# Shipped build targets used to evaluate `[target.'cfg(...)'.dependencies]` gates.
_SHIPPED_TARGETS: tuple[dict[str, str], ...] = (
    {
        "target_os": "windows",
        "target_family": "windows",
        "target_arch": "x86_64",
        "target_env": "msvc",
        "target_vendor": "pc",
        "target_pointer_width": "64",
        "target_endian": "little",
    },
    {
        "target_os": "windows",
        "target_family": "windows",
        "target_arch": "x86",
        "target_env": "msvc",
        "target_vendor": "pc",
        "target_pointer_width": "32",
        "target_endian": "little",
    },
    {
        "target_os": "linux",
        "target_family": "unix",
        "target_arch": "x86_64",
        "target_env": "gnu",
        "target_vendor": "unknown",
        "target_pointer_width": "64",
        "target_endian": "little",
    },
)

_CFG_TOKEN_RE = re.compile(r'\s*(?:([A-Za-z_][A-Za-z0-9_]*)|"([^"]*)"|([(),=]))')
_LOCK_DEP_RE = re.compile(r"^([A-Za-z0-9_-]+)(?:\s+(\d[^\s(]*))?(?:\s+\([^)]*\))?$")


def _parse_lock_dep(entry: str) -> tuple[str, str | None] | None:
    """Parse a `Cargo.lock` dependency string into `(name, optional_version)`."""
    m = _LOCK_DEP_RE.match(entry.strip())
    if not m:
        return None
    return m.group(1), m.group(2)


def _parse_lock_data(
    lock_path: pathlib.Path,
) -> tuple[dict[str, set[str]], dict[tuple[str, str], list[tuple[str, str | None]]]]:
    """Parse `Cargo.lock` into package versions and `(name, version) -> deps` edges."""
    data = tomllib.loads(lock_path.read_text(encoding="utf-8"))
    packages: dict[str, set[str]] = {}
    graph: dict[tuple[str, str], list[tuple[str, str | None]]] = {}
    for pkg in data.get("package", []):
        name = pkg.get("name")
        version = pkg.get("version")
        if not (isinstance(name, str) and isinstance(version, str)):
            continue
        packages.setdefault(name, set()).add(version)
        raw_deps = pkg.get("dependencies", [])
        if isinstance(raw_deps, list):
            parsed: list[tuple[str, str | None]] = []
            for dep in raw_deps:
                if isinstance(dep, str):
                    item = _parse_lock_dep(dep)
                    if item is not None:
                        parsed.append(item)
            graph[(name, version)] = parsed
        else:
            graph[(name, version)] = []
    return packages, graph


def parse_lock_packages(lock_path: pathlib.Path) -> dict[str, set[str]]:
    """Return `{name: {version, ...}}` for all packages in `Cargo.lock`."""
    return _parse_lock_data(lock_path)[0]


def _transitive_runtime_deps(
    direct_deps: set[str],
    lock_pkgs: dict[str, set[str]],
    lock_graph: dict[tuple[str, str], list[tuple[str, str | None]]],
    *,
    excluded_names: frozenset[str] = frozenset(),
) -> dict[str, list[str]]:
    """Traverse `Cargo.lock` from `direct_deps` and return `{crate_name: chain}` for each reachable crate.

    Because `Cargo.lock` does not encode `dep_kinds` or `cfg(...)` gates on external crates'
    edges, callers can supply `excluded_names` (e.g., workspace member names or known
    build-only / non-shipped-target crates) to avoid false positives.
    """
    queue: list[tuple[str, str, list[str]]] = []
    visited: set[tuple[str, str]] = set()
    for name in sorted(direct_deps):
        if name in excluded_names:
            continue
        for ver in sorted(lock_pkgs.get(name, ())):
            node = (name, ver)
            if node not in visited:
                visited.add(node)
                queue.append((name, ver, [name]))

    reachable: dict[str, list[str]] = {}
    idx = 0
    while idx < len(queue):
        name, ver, chain = queue[idx]
        idx += 1
        if name not in reachable:
            reachable[name] = chain
        for dep_name, dep_ver in lock_graph.get((name, ver), ()):
            if dep_name in excluded_names:
                continue
            cand_versions = (
                [dep_ver]
                if dep_ver is not None and dep_ver in lock_pkgs.get(dep_name, set())
                else sorted(lock_pkgs.get(dep_name, ()))
            )
            for cv in cand_versions:
                next_node = (dep_name, cv)
                if next_node not in visited:
                    visited.add(next_node)
                    queue.append((dep_name, cv, [*chain, dep_name]))
    return reachable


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


def _tokenize_cfg(expr: str) -> list[tuple[str, str]] | None:
    tokens: list[tuple[str, str]] = []
    pos = 0
    n = len(expr)
    while pos < n:
        if expr[pos].isspace():
            pos += 1
            continue
        m = _CFG_TOKEN_RE.match(expr, pos)
        if not m:
            return None
        ident, string, punct = m.groups()
        if ident is not None:
            tokens.append(("IDENT", ident))
        elif string is not None:
            tokens.append(("STR", string))
        else:
            tokens.append(("PUNCT", punct))
        pos = m.end()
    return tokens


def _eval_cfg_for_target(tokens: list[tuple[str, str]], target: dict[str, str]) -> bool | None:
    """Evaluate tokenized `cfg(...)` body with 3-valued logic (`True`, `False`, `None`)."""
    idx = 0

    def parse_expr() -> bool | None:
        nonlocal idx
        if idx >= len(tokens) or tokens[idx][0] != "IDENT":
            raise ValueError("expected identifier")
        ident = tokens[idx][1]
        idx += 1

        if idx < len(tokens) and tokens[idx] == ("PUNCT", "("):
            idx += 1
            args: list[bool | None] = []
            if idx < len(tokens) and tokens[idx] != ("PUNCT", ")"):
                while True:
                    args.append(parse_expr())
                    if idx < len(tokens) and tokens[idx] == ("PUNCT", ","):
                        idx += 1
                        if idx < len(tokens) and tokens[idx] == ("PUNCT", ")"):
                            break
                        continue
                    break
            if idx >= len(tokens) or tokens[idx] != ("PUNCT", ")"):
                raise ValueError("expected ')'")
            idx += 1
            if ident == "not":
                if len(args) != 1:
                    raise ValueError("not() takes 1 argument")
                return None if args[0] is None else (not args[0])
            if ident == "all":
                if any(a is False for a in args):
                    return False
                if all(a is True for a in args):
                    return True
                return None
            if ident == "any":
                if any(a is True for a in args):
                    return True
                if all(a is False for a in args):
                    return False
                return None
            return None

        if idx < len(tokens) and tokens[idx] == ("PUNCT", "="):
            idx += 1
            if idx >= len(tokens) or tokens[idx][0] != "STR":
                raise ValueError("expected string literal")
            val = tokens[idx][1]
            idx += 1
            if ident in target:
                return target[ident] == val
            return None

        if ident == "windows":
            return target["target_family"] == "windows"
        if ident == "unix":
            return target["target_family"] == "unix"
        if ident in ("loom", "miri", "fuzzing", "kani"):
            return False
        return None

    try:
        result = parse_expr()
    except ValueError:
        return None
    if idx != len(tokens):
        return None
    return result


def _target_applies_to_shipped_builds(target_spec: str) -> bool:
    """Return False only when `target_spec` is provably excluded from all shipped builds."""
    spec = target_spec.strip()
    if spec.startswith("cfg(") and spec.endswith(")"):
        tokens = _tokenize_cfg(spec[4:-1])
        if not tokens:
            return True
        # Fail safe: include the dependency unless it evaluates to False on every shipped target.
        return any(_eval_cfg_for_target(tokens, target) is not False for target in _SHIPPED_TARGETS)

    # Plain target triple (e.g. `x86_64-apple-darwin`, `wasm32-unknown-unknown`).
    if "(" in spec or ")" in spec:
        return True
    parts = set(spec.lower().split("-"))
    if parts & _EXCLUDED_TRIPLE_TOKENS:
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
                if isinstance(target_cfg, dict) and isinstance(
                    target_cfg.get("dependencies"), dict
                ):
                    dep_tables.append(target_cfg["dependencies"])
        for table in dep_tables:
            for dep_key, dep_spec in table.items():
                pkg_name = _pkg_name_for_dep(dep_key, dep_spec)
                if _is_workspace_or_path_dep(dep_spec, workspace_names, pkg_name):
                    continue
                external_deps.add(pkg_name)
    return external_deps


# Shipped target triples used to generate THIRD-PARTY-NOTICES.md.
_SHIPPED_TARGET_TRIPLES: tuple[str, ...] = (
    "x86_64-pc-windows-msvc",
    "i686-pc-windows-msvc",
    "x86_64-unknown-linux-gnu",
)


_CARGO_METADATA_TIMEOUT_SECONDS = 120


def _cargo_metadata_runtime_deps(
    root: pathlib.Path,
    *,
    timeout_s: float = _CARGO_METADATA_TIMEOUT_SECONDS,
    allow_network: bool = False,
    error_out: list[str] | None = None,
) -> dict[str, list[str]] | None:
    """Resolve shipped transitive normal/runtime dependencies via `cargo metadata`.

    Returns `{crate_name: chain}` using the exact target triples and normal-dep-only
    filter used when generating `THIRD-PARTY-NOTICES.md`, or `None` if `cargo` is
    unavailable or the workspace cannot be resolved (e.g., synthetic fixtures).
    """

    def _fail(msg: str) -> None:
        if error_out is not None:
            error_out.append(msg)
        else:
            print(
                f"warning: check_notices.py: {msg}; falling back to Cargo.lock BFS", file=sys.stderr
            )

    if shutil.which("cargo") is None:
        _fail("cargo not found")
        return None

    reachable: dict[str, list[str]] = {}
    for target in _SHIPPED_TARGET_TRIPLES:
        cmd = [
            "cargo",
            "metadata",
            "--format-version",
            "1",
            "--locked",
        ]
        if not allow_network:
            cmd.append("--offline")
        cmd.extend(["--filter-platform", target])
        try:
            proc = subprocess.run(
                cmd,
                cwd=root,
                capture_output=True,
                text=True,
                check=False,
                timeout=timeout_s,
            )
        except subprocess.TimeoutExpired:
            _fail(f"cargo metadata timed out after {timeout_s:g}s for {target}")
            return None
        except OSError as exc:
            _fail(f"cargo metadata failed to execute for {target} ({exc})")
            return None
        if proc.returncode != 0:
            _fail(f"cargo metadata exited {proc.returncode} for {target}")
            return None
        try:
            md = json.loads(proc.stdout)
        except json.JSONDecodeError:
            _fail(f"cargo metadata returned invalid JSON for {target}")
            return None

        pkgs = {p["id"]: p["name"] for p in md.get("packages", []) if "id" in p and "name" in p}
        nodes = {n["id"]: n for n in md.get("resolve", {}).get("nodes", []) if "id" in n}
        members = set(md.get("workspace_members", []))
        if not members:
            _fail(f"cargo metadata returned no workspace members for {target}")
            return None

        queue: list[tuple[str, list[str]]] = [
            (mid, [pkgs.get(mid, mid)]) for mid in sorted(members)
        ]
        seen = set(members)
        idx = 0
        while idx < len(queue):
            pkg_id, chain = queue[idx]
            idx += 1
            node = nodes.get(pkg_id)
            if node is None:
                continue
            for dep in node.get("deps", []):
                dep_kinds = dep.get("dep_kinds", [])
                if not any(k.get("kind") is None for k in dep_kinds):
                    continue
                dep_id = dep.get("pkg")
                if not isinstance(dep_id, str) or dep_id in seen:
                    continue
                seen.add(dep_id)
                dep_name = pkgs.get(dep_id)
                if not isinstance(dep_name, str):
                    continue
                new_chain = [*chain, dep_name]
                if dep_id not in members and dep_name not in reachable:
                    reachable[dep_name] = new_chain
                queue.append((dep_id, new_chain))
    return reachable


def _check_notices_details(
    root: pathlib.Path = ROOT_DEFAULT,
    *,
    strict_metadata: bool = False,
    allow_network: bool = False,
    lockfile_only: bool = False,
) -> tuple[int, list[str], str]:
    """Return `(entry_count, errors, resolution_mode)` while reading notices once."""
    lock_path = root / "Cargo.lock"
    notices_path = root / "THIRD-PARTY-NOTICES.md"
    resolution_mode = "lockfile-bfs"
    if not lock_path.is_file():
        return 0, [f"Missing {lock_path}"], resolution_mode
    if not notices_path.is_file():
        return 0, [f"Missing {notices_path}"], resolution_mode

    lock_pkgs, lock_graph = _parse_lock_data(lock_path)
    declared_count, entries = parse_notices(notices_path)
    if not entries:
        return (
            0,
            [f"THIRD-PARTY-NOTICES.md: no crate bullets found under '{SECTION_HEADER}'"],
            resolution_mode,
        )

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
        direct_deps = parse_direct_runtime_deps(root)
        for dep in sorted(direct_deps):
            if dep not in notice_names:
                errors.append(
                    f"THIRD-PARTY-NOTICES.md: direct runtime dependency '{dep}' "
                    "is missing from notices"
                )
        # Prefer exact target- and dep-kind-filtered resolution via `cargo metadata`
        # (matching how THIRD-PARTY-NOTICES.md is generated) so build-only and
        # non-shipped-target crates do not produce false positives. When
        # `strict_metadata` is set, fail closed instead of falling back to Cargo.lock BFS.
        md_errors: list[str] | None = [] if strict_metadata else None
        if lockfile_only:
            reachable = None
        elif strict_metadata or allow_network:
            reachable = _cargo_metadata_runtime_deps(
                root,
                allow_network=allow_network,
                error_out=md_errors,
            )
        else:
            reachable = _cargo_metadata_runtime_deps(root)
        if reachable is not None:
            resolution_mode = "cargo-metadata"
        elif strict_metadata and not lockfile_only:
            resolution_mode = "cargo-metadata-failed"
            detail = "; ".join(md_errors) if md_errors else "unknown cargo metadata error"
            errors.append(f"check_notices.py: --strict-metadata failed: {detail}")
            return len(entries), errors, resolution_mode
        else:
            root_cargo = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8"))
            ws_names: set[str] = set()
            for rel in root_cargo.get("workspace", {}).get("members", []):
                mp = root / rel / "Cargo.toml"
                if mp.is_file():
                    pkg_name = (
                        tomllib.loads(mp.read_text(encoding="utf-8")).get("package", {}).get("name")
                    )
                    if isinstance(pkg_name, str):
                        ws_names.add(pkg_name)
            reachable = _transitive_runtime_deps(
                direct_deps,
                lock_pkgs,
                lock_graph,
                excluded_names=frozenset(ws_names),
            )
        for dep in sorted(reachable):
            if dep in direct_deps or dep in notice_names:
                continue
            chain = " -> ".join(reachable[dep])
            errors.append(
                f"THIRD-PARTY-NOTICES.md: transitive runtime dependency '{dep}' "
                f"is missing from notices ({chain})"
            )
    return len(entries), errors, resolution_mode


def _check_notices_with_count(root: pathlib.Path = ROOT_DEFAULT) -> tuple[int, list[str]]:
    """Return `(entry_count, errors)` while reading `THIRD-PARTY-NOTICES.md` only once."""
    count, errors, _mode = _check_notices_details(root)
    return count, errors


def check_notices(
    root: pathlib.Path = ROOT_DEFAULT,
    *,
    strict_metadata: bool = False,
    allow_network: bool = False,
    lockfile_only: bool = False,
) -> list[str]:
    """Return a list of violation strings (empty when THIRD-PARTY-NOTICES.md is fresh)."""
    return _check_notices_details(
        root,
        strict_metadata=strict_metadata,
        allow_network=allow_network,
        lockfile_only=lockfile_only,
    )[1]


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--root",
        type=pathlib.Path,
        default=ROOT_DEFAULT,
        help="Repository root directory (default: parent of tools/)",
    )
    parser.add_argument(
        "--json",
        action="store_true",
        dest="as_json",
        help="Emit structured {ok, count, resolution_mode, errors} JSON output to stdout",
    )
    mode_group = parser.add_mutually_exclusive_group()
    mode_group.add_argument(
        "--strict-metadata",
        action="store_true",
        help="Fail closed if `cargo metadata` cannot resolve runtime dependencies instead of falling back to Cargo.lock BFS",
    )
    mode_group.add_argument(
        "--lockfile-only",
        action="store_true",
        help="Skip `cargo metadata` completely and resolve strictly via Cargo.lock BFS (for --no-cargo runs)",
    )
    parser.add_argument(
        "--allow-network",
        action="store_true",
        help="Allow `cargo metadata` to fetch sparse-index metadata instead of passing --offline",
    )
    args = parser.parse_args(argv)
    count, errors, resolution_mode = _check_notices_details(
        args.root.resolve(),
        strict_metadata=args.strict_metadata,
        allow_network=args.allow_network,
        lockfile_only=args.lockfile_only,
    )
    if args.as_json:
        print(
            json.dumps(
                {
                    "ok": not errors,
                    "count": count,
                    "resolution_mode": resolution_mode,
                    "errors": errors,
                },
                indent=2,
            )
        )
        return 1 if errors else 0
    if errors:
        for err in errors:
            print(err, file=sys.stderr)
        return 1
    print(f"THIRD-PARTY-NOTICES.md OK ({count} crates verified against Cargo.lock)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
