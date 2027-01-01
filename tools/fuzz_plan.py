#!/usr/bin/env python3
"""PR change planner for `.github/workflows/fuzz.yml`.

Maps changed repository files to the minimal affected subset of
`fuzz/fuzz_targets/*.rs` using the live workspace dependency graph, and picks a
1/2/4 shard count so single-crate PRs only fuzz the target(s) they can affect
while pushes to `main`, scheduled runs, and root/config edits keep all 4 shards.
"""

from __future__ import annotations

import argparse
import json
import os
import pathlib
import re
import sys
from typing import Any

_TOOLS_DIR = str(pathlib.Path(__file__).resolve().parent)
if _TOOLS_DIR not in sys.path:
    sys.path.insert(0, _TOOLS_DIR)

from workspace_graph import (  # noqa: E402
    NON_CODE_RE,
    ROOT_DEFAULT,
    WorkspaceGraph,
    load_workspace,
    normalize_path,
)
from workspace_graph.cli import fetch_pr_files, write_github_outputs  # noqa: E402

_CRATE_REF_RE = re.compile(r"\b(peerparty_[a-z0-9_]+)\b")
_PATH_MOD_RE = re.compile(r'#\[path\s*=\s*"([^"]+)"\]')
_FULL_TRIGGER_RE = re.compile(
    r"^(?:Cargo\.(?:toml|lock)|\.cargo/|rust-toolchain\.toml|"
    r"vendor/|fuzz/Cargo\.(?:toml|lock)|\.github/actions/install-rustup-nightly/|"
    r"\.github/workflows/fuzz\.yml|"
    r"tools/fuzz_plan\.py|tools/workspace_graph(?:\.py|/))"
)


def _read_target_source_map(target_file: pathlib.Path) -> dict[pathlib.Path, str]:
    """Read a fuzz target and any local modules referenced via `#[path = "..."]`."""
    sources: dict[pathlib.Path, str] = {}
    stack = [target_file.resolve()]
    while stack:
        current = stack.pop()
        if current in sources or not current.is_file():
            continue
        text = current.read_text(encoding="utf-8")
        sources[current] = text
        for rel in _PATH_MOD_RE.findall(text):
            mod_path = (current.parent / rel).resolve()
            if mod_path.is_file() and mod_path not in sources:
                stack.append(mod_path)
    return sources


def _read_target_sources(target_file: pathlib.Path) -> list[str]:
    """Read a fuzz target and any local modules referenced via `#[path = "..."]`."""
    return list(_read_target_source_map(target_file).values())


def discover_fuzz_target_helpers(graph: WorkspaceGraph) -> dict[str, tuple[str, ...]]:
    """Return `{repo_rel_helper_path: sorted_target_stems}` for `#[path = "..."]` helpers."""
    root_resolved = graph.root.resolve()
    targets_dir = root_resolved / "fuzz" / "fuzz_targets"
    helpers: dict[str, set[str]] = {}
    for target_file in sorted(targets_dir.glob("*.rs")):
        target_resolved = target_file.resolve()
        for src_path in _read_target_source_map(target_resolved):
            if src_path == target_resolved:
                continue
            try:
                rel = src_path.relative_to(root_resolved).as_posix()
            except ValueError:
                continue
            helpers.setdefault(rel, set()).add(target_file.stem)
    return {rel: tuple(sorted(stems)) for rel, stems in helpers.items()}


def discover_fuzz_target_closures(
    graph: WorkspaceGraph,
) -> dict[str, tuple[str, ...]]:
    """Return `{target_stem: transitive_workspace_members}` for every fuzz target."""
    targets_dir = graph.root / "fuzz" / "fuzz_targets"
    pkg_to_member = {pkg: member for member, pkg in graph.pkg_name.items()}
    closures: dict[str, tuple[str, ...]] = {}
    for target_file in sorted(targets_dir.glob("*.rs")):
        pkgs: set[str] = set()
        for text in _read_target_sources(target_file):
            pkgs.update(_CRATE_REF_RE.findall(text))
        direct_members = [pkg_to_member[pkg] for pkg in sorted(pkgs) if pkg in pkg_to_member]
        closures[target_file.stem] = graph.transitive_deps(direct_members, include_dev=False)
    return closures


def choose_shard_count(target_count: int) -> int:
    """Choose 0, 1, 2, or 4 shards based on how many fuzz targets need to run."""
    if target_count <= 0:
        return 0
    if target_count <= 7:
        return 1
    if target_count <= 14:
        return 2
    return 4


def compute_fuzz_plan(
    graph: WorkspaceGraph,
    *,
    event_name: str,
    changed_files: list[str] | None,
) -> dict[str, Any]:
    """Compute affected fuzz targets and dynamic shard list for `fuzz.yml`."""
    closures = discover_fuzz_target_closures(graph)
    helpers = discover_fuzz_target_helpers(graph)
    all_targets = sorted(closures)
    if not all_targets:
        raise RuntimeError("No fuzz targets found in fuzz/fuzz_targets/*.rs")

    run_all = event_name not in ("pull_request", "push") or changed_files is None
    selected: set[str] = set()
    members_by_len = sorted(graph.members, key=len, reverse=True)

    if not run_all:
        changed_members: set[str] = set()
        for raw in changed_files or []:
            f = normalize_path(raw)
            if _FULL_TRIGGER_RE.match(f):
                run_all = True
                break
            if f in helpers:
                selected.update(helpers[f])
                continue
            if f.startswith("fuzz/fuzz_targets/") and f.endswith(".rs"):
                stem = pathlib.Path(f).stem
                if stem in closures:
                    selected.add(stem)
                else:
                    run_all = True
                    break
                continue
            if f.startswith("fuzz/seed_corpus/"):
                parts = f.split("/")
                if len(parts) >= 3 and parts[2] in closures:
                    selected.add(parts[2])
                else:
                    run_all = True
                    break
                continue
            if NON_CODE_RE.match(f) or f.startswith(("tools/", "tests/")):
                continue
            owner = next((m for m in members_by_len if f == m or f.startswith(m + "/")), None)
            if owner is not None:
                changed_members.add(owner)
            else:
                run_all = True
                break

        if not run_all and changed_members:
            for target, closure in closures.items():
                if changed_members.intersection(closure):
                    selected.add(target)

    targets = all_targets if run_all else sorted(selected)
    shard_count = choose_shard_count(len(targets))
    shards = list(range(shard_count))
    return {
        "run_all": run_all,
        "run_fuzz": bool(targets),
        "targets": targets,
        "target_count": len(targets),
        "total_targets": len(all_targets),
        "shard_count": shard_count,
        "shards": shards,
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Compute affected fuzz targets and shard matrix")
    parser.add_argument("--root", type=pathlib.Path, default=ROOT_DEFAULT)
    parser.add_argument("--event", default=None, help="GitHub event name (defaults to $EVENT_NAME)")
    parser.add_argument(
        "--file", action="append", dest="files", help="Simulate a changed file (repeatable)"
    )
    parser.add_argument(
        "--github-output", action="store_true", help="Write outputs to $GITHUB_OUTPUT"
    )
    parser.add_argument("--dry-run", action="store_true", help="Print plan as JSON")
    args = parser.parse_args(argv)

    graph = load_workspace(args.root)
    event = args.event if args.event is not None else os.environ.get("EVENT_NAME", "push")

    changed_files: list[str] | None
    if args.files is not None:
        changed_files = list(args.files)
    elif event == "pull_request":
        pr_num = os.environ.get("PR_NUMBER", "")
        repo = os.environ.get("REPO", "")
        changed_files = fetch_pr_files(repo, pr_num) if (pr_num and repo) else None
    elif event == "push" and "CHANGED" in os.environ:
        raw_changed = os.environ.get("CHANGED", "")
        lines = [line.strip() for line in raw_changed.splitlines() if line.strip()]
        changed_files = lines or None
    else:
        changed_files = None

    plan = compute_fuzz_plan(graph, event_name=event, changed_files=changed_files)
    if args.dry_run:
        print(json.dumps(plan, indent=2))
        return 0

    if args.github_output:
        write_github_outputs(
            {
                "run_all": "true" if plan["run_all"] else "false",
                "run_fuzz": "true" if plan["run_fuzz"] else "false",
                "targets": " ".join(plan["targets"]),
                "shard_count": str(plan["shard_count"]),
                "shards": json.dumps(plan["shards"]),
            }
        )

    print(
        f"Fuzz plan: run_all={plan['run_all']} run_fuzz={plan['run_fuzz']} "
        f"targets={plan['target_count']}/{plan['total_targets']} "
        f"shards={plan['shards']} selected={plan['targets']}"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
