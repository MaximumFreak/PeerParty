"""Command-line interface for PeerParty workspace graph & CI helper."""

from __future__ import annotations

import argparse
import json
import os
import pathlib
import subprocess
import sys

from .arch_map import ARCHITECTURE_MAP_REL, render_architecture_map
from .ci_plan import (
    compute_ci_plan,
    compute_miri_plan,
    compute_sanitizer_plan,
    shard_packages,
)
from .cycles import find_crate_cycles, find_module_cycles
from .graph import (
    ROOT_DEFAULT,
    compute_hook_hash,
    filter_doctest_crates,
    linux_doc_crates,
    load_workspace,
)


def write_github_outputs(pairs: dict[str, str]) -> None:
    out_path = os.environ.get("GITHUB_OUTPUT")
    if not out_path:
        sys.exit("--github-output requires GITHUB_OUTPUT environment variable")
    with open(out_path, "a", encoding="utf-8") as fh:
        for k, v in pairs.items():
            fh.write(f"{k}={v}\n")


def fetch_pr_files(repo: str, pr_num: str) -> list[str] | None:
    try:
        res = subprocess.run(
            [
                "gh",
                "api",
                "--paginate",
                f"repos/{repo}/pulls/{pr_num}/files",
                "--jq",
                ".[] | {filename, previous_filename}",
            ],
            capture_output=True,
            text=True,
            timeout=60,
        )
    except subprocess.TimeoutExpired:
        print("Timed out listing PR files after 60s; running full suite.", file=sys.stderr)
        return None
    if res.returncode != 0 or not res.stdout.strip():
        print(
            f"Could not list PR files (rc={res.returncode}); running full suite.", file=sys.stderr
        )
        return None
    raw_lines = [line.strip() for line in res.stdout.splitlines() if line.strip()]
    if len(raw_lines) >= 3000:
        print("PR touches >=3000 files; running full suite.", file=sys.stderr)
        return None
    files: list[str] = []
    for line in raw_lines:
        try:
            entry = json.loads(line)
        except json.JSONDecodeError:
            print("Could not parse PR files response; running full suite.", file=sys.stderr)
            return None
        if not isinstance(entry, dict):
            continue
        filename = str(entry.get("filename") or "").strip()
        if filename:
            files.append(filename)
        previous = str(entry.get("previous_filename") or "").strip()
        if previous:
            files.append(previous)
    return files


def _format_pkgs(pkgs: list[str], cargo_args: bool) -> str:
    if cargo_args:
        return " ".join(f"-p {p}" for p in pkgs)
    return " ".join(pkgs)


def _resolve_event_and_labels(args: argparse.Namespace) -> tuple[str, set[str]]:
    event = args.event if args.event is not None else os.environ.get("EVENT_NAME", "push")
    if getattr(args, "labels", None) is not None:
        labels = set(args.labels)
    else:
        try:
            parsed = json.loads(os.environ.get("PR_LABELS") or "[]")
            if not isinstance(parsed, list) or not all(isinstance(item, str) for item in parsed):
                print(
                    "Warning: invalid PR_LABELS JSON (expected a JSON array of strings); ignoring labels.",
                    file=sys.stderr,
                )
                labels = set()
            else:
                labels = set(parsed)
        except (json.JSONDecodeError, TypeError) as exc:
            print(f"Warning: invalid PR_LABELS JSON ({exc}); ignoring labels.", file=sys.stderr)
            labels = set()
    return event, labels


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="PeerParty workspace graph & CI helper")
    parser.add_argument(
        "--root", type=pathlib.Path, default=ROOT_DEFAULT, help="Workspace root directory"
    )
    sub = parser.add_subparsers(dest="cmd", required=True)

    p_hash = sub.add_parser(
        "hook-hash", help="Compute deterministic SHA-256 over transitive hook inputs"
    )
    p_hash.add_argument(
        "--github-output", action="store_true", help="Write hook_hash to $GITHUB_OUTPUT"
    )
    p_hash.add_argument(
        "--list-files", action="store_true", help="Print the exact hashed file list to stderr"
    )

    p_linux = sub.add_parser("linux-test-pkgs", help="List Linux-testable workspace package names")
    p_linux.add_argument("--cargo-args", action="store_true", help="Format as `-p <pkg>` arguments")

    p_win = sub.add_parser(
        "windows-test-pkgs", help="List Windows-testable workspace package names"
    )
    p_win.add_argument("--cargo-args", action="store_true", help="Format as `-p <pkg>` arguments")

    sub.add_parser("doc-crates-linux", help="List Linux rustdoc/doctest workspace package names")

    p_doc = sub.add_parser(
        "doctest-crates",
        help="Filter candidate package names to those containing doc-code blocks",
    )
    p_doc.add_argument("pkgs", nargs="*", help="Candidate package names to scan")

    p_shard = sub.add_parser(
        "shard-pkgs",
        help="Return the space-separated workspace packages assigned to one LPT shard",
    )
    p_shard.add_argument("--shard", type=int, required=True, help="0-based shard index")
    p_shard.add_argument("--total", type=int, required=True, help="Total number of shards (>= 1)")
    p_shard.add_argument("pkgs", nargs="*", help="Candidate package names to partition")

    p_plan = sub.add_parser("ci-plan", help="Compute CI change plan and hook cache hash")
    p_plan.add_argument(
        "--github-output", action="store_true", help="Write outputs to $GITHUB_OUTPUT"
    )
    p_plan.add_argument(
        "--dry-run", action="store_true", help="Print plan as JSON without writing outputs"
    )
    p_plan.add_argument("--event", default=None, help="GitHub event name (defaults to $EVENT_NAME)")
    p_plan.add_argument(
        "--file", action="append", dest="files", help="Simulate a changed file (repeatable)"
    )
    p_plan.add_argument(
        "--label", action="append", dest="labels", help="Simulate a PR label (repeatable)"
    )

    p_san = sub.add_parser(
        "sanitizer-plan", help="Compute ASan/TSan/coverage plan for sanitizers.yml"
    )
    p_san.add_argument(
        "--github-output", action="store_true", help="Write outputs to $GITHUB_OUTPUT"
    )
    p_san.add_argument(
        "--dry-run", action="store_true", help="Print plan as JSON without writing outputs"
    )
    p_san.add_argument("--event", default=None, help="GitHub event name (defaults to $EVENT_NAME)")
    p_san.add_argument(
        "--file", action="append", dest="files", help="Simulate a changed file (repeatable)"
    )
    p_san.add_argument(
        "--label", action="append", dest="labels", help="Simulate a PR label (repeatable)"
    )

    p_miri = sub.add_parser("miri-plan", help="Compute Miri shard matrix for miri.yml")
    p_miri.add_argument(
        "--github-output", action="store_true", help="Write outputs to $GITHUB_OUTPUT"
    )
    p_miri.add_argument(
        "--dry-run", action="store_true", help="Print plan as JSON without writing outputs"
    )
    p_miri.add_argument("--event", default=None, help="GitHub event name (defaults to $EVENT_NAME)")
    p_miri.add_argument(
        "--file", action="append", dest="files", help="Simulate a changed file (repeatable)"
    )

    p_sum = sub.add_parser("summary", help="Print workspace graph summary")
    p_sum.add_argument("--json", action="store_true", dest="as_json", help="Emit JSON")

    p_map = sub.add_parser("map", help="Generate or check docs/architecture-map.md")
    map_mode = p_map.add_mutually_exclusive_group()
    map_mode.add_argument("--write", action="store_true", help="Write docs/architecture-map.md")
    map_mode.add_argument(
        "--check", action="store_true", help="Verify docs/architecture-map.md is up to date"
    )

    p_cycles = sub.add_parser(
        "cycles",
        help="Verify crate-level DAG acyclicity and report intra-crate module import cycles",
    )
    p_cycles.add_argument("--json", action="store_true", dest="as_json", help="Emit JSON")
    p_cycles.add_argument(
        "--include-parent-child",
        action="store_true",
        help="Include downward parent-to-child module imports in cycle detection",
    )
    p_cycles.add_argument(
        "--fail-on-module-cycles",
        action="store_true",
        help="Exit with code 1 when intra-crate module import cycles are found",
    )

    args = parser.parse_args(argv)
    graph = load_workspace(args.root)

    if args.cmd == "cycles":
        crate_cycles = find_crate_cycles(graph)
        module_cycles = find_module_cycles(
            graph.root,
            graph.members,
            include_parent_child=args.include_parent_child,
        )
        if args.as_json:
            print(
                json.dumps(
                    {
                        "crate_cycles": crate_cycles,
                        "module_cycles": module_cycles,
                    },
                    indent=2,
                )
            )
        else:
            if crate_cycles:
                print(f"Crate-level dependency cycles ({len(crate_cycles)}):", file=sys.stderr)
                for cyc in crate_cycles:
                    print(f"  - {' -> '.join(cyc)}", file=sys.stderr)
            else:
                print(f"Crate DAG: acyclic ({len(graph.members)} crates).")
            if module_cycles:
                total = sum(len(v) for v in module_cycles.values())
                print(
                    f"Intra-crate module import cycles ({total} across {len(module_cycles)} crate(s)):"
                )
                for crate, cycs in sorted(module_cycles.items()):
                    for cyc in cycs:
                        print(f"  - {crate}: {' <-> '.join(cyc)}")
            else:
                print("Intra-crate module import cycles: none.")
        failed = bool(crate_cycles) or (args.fail_on_module_cycles and bool(module_cycles))
        return 1 if failed else 0

    if args.cmd == "map":
        rendered = render_architecture_map(graph)
        out_path = graph.root / ARCHITECTURE_MAP_REL
        if args.write:
            out_path.parent.mkdir(parents=True, exist_ok=True)
            out_path.write_text(rendered, encoding="utf-8", newline="\n")
            print(f"Wrote {ARCHITECTURE_MAP_REL} ({len(graph.members)} crates).")
            return 0
        if args.check:
            if not out_path.is_file():
                print(
                    f"Missing {ARCHITECTURE_MAP_REL}; run `python3 tools/workspace_graph.py map --write`.",
                    file=sys.stderr,
                )
                return 1
            actual = out_path.read_text(encoding="utf-8").replace("\r\n", "\n")
            if actual != rendered:
                print(
                    f"Stale {ARCHITECTURE_MAP_REL}; run `python3 tools/workspace_graph.py map --write`.",
                    file=sys.stderr,
                )
                return 1
            print(f"{ARCHITECTURE_MAP_REL} is up to date.")
            return 0
        sys.stdout.write(rendered)
        return 0

    if args.cmd == "hook-hash":
        digest, files = compute_hook_hash(graph)
        if args.list_files:
            for rel in files:
                print(rel, file=sys.stderr)
        if args.github_output:
            write_github_outputs({"hook_hash": digest})
        print(digest)
        return 0

    if args.cmd == "linux-test-pkgs":
        print(_format_pkgs(graph.pkgs_for(graph.linux_test_members), args.cargo_args))
        return 0

    if args.cmd == "windows-test-pkgs":
        print(_format_pkgs(graph.pkgs_for(graph.windows_test_members), args.cargo_args))
        return 0

    if args.cmd == "doc-crates-linux":
        print(" ".join(sorted(linux_doc_crates(graph))))
        return 0

    if args.cmd == "doctest-crates":
        print(" ".join(filter_doctest_crates(graph, args.pkgs)))
        return 0

    if args.cmd == "shard-pkgs":
        if args.total < 1 or not (0 <= args.shard < args.total):
            print(
                f"Invalid shard index {args.shard} for total {args.total}",
                file=sys.stderr,
            )
            return 2
        bins = shard_packages(graph, list(args.pkgs), args.total)
        print(" ".join(bins[args.shard]))
        return 0

    if args.cmd == "summary":
        digest, files = compute_hook_hash(graph)
        info = {
            "members": list(graph.members),
            "hook_closure": list(graph.hook_closure),
            "vk_layer_closure": list(graph.vk_layer_closure),
            "hook_members": list(graph.hook_members),
            "app_members": list(graph.app_members),
            "shared_members": list(graph.shared_members),
            "linux_only_members": list(graph.linux_only_members),
            "linux_test_pkgs": graph.pkgs_for(graph.linux_test_members),
            "windows_test_pkgs": graph.pkgs_for(graph.windows_test_members),
            "hook_hash": digest,
            "hook_file_count": len(files),
        }
        if args.as_json:
            print(json.dumps(info, indent=2))
        else:
            print(f"Workspace members ({len(graph.members)}): {', '.join(graph.members)}")
            print(f"Hook closure ({len(graph.hook_closure)}): {', '.join(graph.hook_closure)}")
            print(
                f"VK layer closure ({len(graph.vk_layer_closure)}): {', '.join(graph.vk_layer_closure)}"
            )
            print(
                f"Linux-testable pkgs ({len(graph.pkgs_for(graph.linux_test_members))}): "
                f"{' '.join(graph.pkgs_for(graph.linux_test_members))}"
            )
            print(
                f"Windows-testable pkgs ({len(graph.pkgs_for(graph.windows_test_members))}): "
                f"{' '.join(graph.pkgs_for(graph.windows_test_members))}"
            )
            print(f"Hook hash ({len(files)} files): {digest}")
        return 0

    if args.cmd == "ci-plan":
        event, labels = _resolve_event_and_labels(args)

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

        plan = compute_ci_plan(
            graph,
            event_name=event,
            changed_files=changed_files,
            pr_labels=labels,
        )

        if args.dry_run:
            print(json.dumps(plan, indent=2))
            return 0

        def _pkgs(val: object) -> list[str]:
            return [str(x) for x in val] if isinstance(val, list) else []

        core_pkgs = _pkgs(plan["core_pkgs"])
        hook_pkgs = _pkgs(plan["hook_pkgs"])
        hook_x86_pkgs = _pkgs(plan["hook_x86_pkgs"])
        app_pkgs = _pkgs(plan["app_pkgs"])
        linux_app_pkgs = _pkgs(plan["linux_app_pkgs"])
        linux_hook_pkgs = _pkgs(plan["linux_hook_pkgs"])
        linux_pkgs = _pkgs(plan["linux_pkgs"])

        if args.github_output:
            write_github_outputs(
                {
                    "core_pkgs": " ".join(core_pkgs),
                    "hook_pkgs": " ".join(hook_pkgs),
                    "hook_x86_pkgs": " ".join(hook_x86_pkgs),
                    "hook_x64_shards": json.dumps(plan["hook_x64_shards"]),
                    "hook_x86_shards": json.dumps(plan["hook_x86_shards"]),
                    "app_pkgs": " ".join(app_pkgs),
                    "linux_app_pkgs": " ".join(linux_app_pkgs),
                    "linux_hook_pkgs": " ".join(linux_hook_pkgs),
                    "linux_pkgs": " ".join(linux_pkgs),
                    "hook_hash": str(plan["hook_hash"]),
                    "test_core": "true" if plan["test_core"] else "false",
                    "test_hook": "true" if plan["test_hook"] else "false",
                    "test_app": "true" if plan["test_app"] else "false",
                    "linux_ci": "true" if plan["linux_ci"] else "false",
                    "win_full_build": "true" if plan["win_full_build"] else "false",
                    "linux_full_build": "true" if plan["linux_full_build"] else "false",
                    "run_fmt": "true" if plan["run_fmt"] else "false",
                    "run_fmt_fuzz": "true" if plan["run_fmt_fuzz"] else "false",
                    "run_deny": "true" if plan["run_deny"] else "false",
                    "run_machete": "true" if plan["run_machete"] else "false",
                    "run_tools_tests": "true" if plan["run_tools_tests"] else "false",
                    "run_ruff": "true" if plan["run_ruff"] else "false",
                }
            )

        print(f"Changed files ({len(changed_files or [])}): {(changed_files or [])[:20]}")
        print(f"Changed members: {plan['changed_members']}, run_all={plan['run_all']}")
        print(f"core_pkgs ({len(core_pkgs)}): {core_pkgs}")
        print(f"hook_pkgs ({len(hook_pkgs)}): {hook_pkgs}")
        print(f"hook_x86_pkgs ({len(hook_x86_pkgs)}): {hook_x86_pkgs}")
        print(f"app_pkgs ({len(app_pkgs)}): {app_pkgs}")
        print(f"linux_app_pkgs ({len(linux_app_pkgs)}): {linux_app_pkgs}")
        print(f"linux_hook_pkgs ({len(linux_hook_pkgs)}): {linux_hook_pkgs}")
        print(f"linux_pkgs ({len(linux_pkgs)}): {linux_pkgs}")
        print(
            f"Flags: test_core={plan['test_core']} test_hook={plan['test_hook']} "
            f"test_app={plan['test_app']} linux_ci={plan['linux_ci']} "
            f"win_full_build={plan['win_full_build']} linux_full_build={plan['linux_full_build']} "
            f"run_fmt={plan['run_fmt']} run_fmt_fuzz={plan['run_fmt_fuzz']} "
            f"run_deny={plan['run_deny']} run_machete={plan['run_machete']} "
            f"run_tools_tests={plan['run_tools_tests']} run_ruff={plan['run_ruff']} "
            f"labels={sorted(labels)} hook_hash={str(plan['hook_hash'])[:12]} "
            f"({plan['hook_file_count']} files)"
        )
        return 0

    if args.cmd == "sanitizer-plan":
        event, labels = _resolve_event_and_labels(args)
        if args.files is not None:
            changed_files = list(args.files)
        elif "CHANGED" not in os.environ:
            changed_files = None
        else:
            raw_changed = os.environ.get("CHANGED", "")
            lines = [line.strip() for line in raw_changed.splitlines() if line.strip()]
            changed_files = lines or None
        plan = compute_sanitizer_plan(
            graph,
            event_name=event,
            changed_files=changed_files,
            pr_labels=labels,
        )
        if args.dry_run:
            print(json.dumps(plan, indent=2))
            return 0
        raw_san_core = plan["sanitizer_core_pkgs"]
        san_core_pkgs = [str(x) for x in raw_san_core] if isinstance(raw_san_core, list) else []
        if args.github_output:
            write_github_outputs(
                {
                    "sanitizers": "true" if plan["sanitizers"] else "false",
                    "sanitizer_core_pkgs": " ".join(san_core_pkgs),
                    "sanitizer_hook_rt": "true" if plan["sanitizer_hook_rt"] else "false",
                    "coverage": "true" if plan["coverage"] else "false",
                }
            )
        print(
            f"Sanitizers plan: sanitizers={plan['sanitizers']} "
            f"core={plan['sanitizer_core_pkgs']} hook_rt={plan['sanitizer_hook_rt']} "
            f"coverage={plan['coverage']}"
        )
        return 0

    if args.cmd == "miri-plan":
        event = args.event if args.event is not None else os.environ.get("EVENT_NAME", "push")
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
        plan = compute_miri_plan(
            graph,
            event_name=event,
            changed_files=changed_files,
        )
        if args.dry_run:
            print(json.dumps(plan, indent=2))
            return 0
        if args.github_output:
            write_github_outputs(
                {
                    "run_miri": "true" if plan["run_miri"] else "false",
                    "shards": json.dumps(plan["shards"]),
                    "first_shard": str(plan["first_shard"]),
                }
            )
        print(f"Miri plan: event={event} run_all={plan['run_all']} shards={plan['shards']}")
        return 0

    return 1
