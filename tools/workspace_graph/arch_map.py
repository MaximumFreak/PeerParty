"""Architecture tier checks, unsafe-policy detection, and map generation."""

from __future__ import annotations

import pathlib
import re

from .graph import WorkspaceGraph

ARCHITECTURE_MAP_REL = "docs/architecture-map.md"
TIER0_MEMBERS = ("base", "protocol", "vk_proto")
TIER1_MEMBERS = ("core", "rt", "hook_rt", "vk_layer")
TIER1_CORE_MEMBERS = ("core",)
TIER1_RT_MEMBERS = ("rt",)
TIER1_HOOK_RT_MEMBERS = ("hook_rt",)
TIER1_ISOLATED_MEMBERS = ("vk_layer",)
TIER2A_CORE_MEMBERS = ("input", "sys", "gfx")
TIER2A_UI_KIT_MEMBERS = ("ui_kit",)
TIER2A_PLATFORM_MEMBERS = ("display", "scan", "companion")
TIER2A_STEAMOS_MEMBERS = ("steamos",)
TIER2A_FEATURE_MEMBERS = ("layout", "perf", "overlay")
TIER2A_SHELL_MEMBERS = ("shell_ui",)
TIER2B_BASE_MEMBERS = ("hook_input", "hook_video")
TIER2B_WINDOW_MEMBERS = ("hook_window",)
TIER2B_TOP_MEMBERS = ("hook_voice", "hook_saves")
TIER2B_MEMBERS = ("hook_input", "hook_video", "hook_window", "hook_voice", "hook_saves")
TIER3_LIB_MEMBERS = ("host",)
TIER3_BIN_MEMBERS = ("hook", "app")
TIER3_MEMBERS = (*TIER3_LIB_MEMBERS, *TIER3_BIN_MEMBERS)
# Explicit allowlist for lateral dependencies between crates in the same sub-rank.
ALLOWED_SAME_SUBRANK_EDGES: frozenset[tuple[str, str]] = frozenset()


def _workspace_denies_undocumented_unsafe(root: pathlib.Path) -> bool:
    """Return True if root `Cargo.toml` denies `clippy::undocumented_unsafe_blocks`."""
    ws_cargo = root / "Cargo.toml"
    if not ws_cargo.is_file():
        return False
    text = ws_cargo.read_text(encoding="utf-8")
    m = re.search(r"(?ms)^\[workspace\.lints\.clippy\]\s*(.*?)(?=^\[|\Z)", text)
    if m is None:
        return False
    return bool(re.search(r'(?m)^\s*undocumented_unsafe_blocks\s*=\s*"deny"', m.group(1)))


def _member_inherits_workspace_lints(root: pathlib.Path, member: str) -> bool:
    """Return True if `<member>/Cargo.toml` declares `[lints] workspace = true`."""
    cargo = root / member / "Cargo.toml"
    if not cargo.is_file():
        return False
    text = cargo.read_text(encoding="utf-8")
    m = re.search(r"(?ms)^\[lints\]\s*(.*?)(?=^\[|\Z)", text)
    if m is None:
        return False
    return bool(re.search(r"(?m)^\s*workspace\s*=\s*true\b", m.group(1)))


def detect_unsafe_policy(root: pathlib.Path, member: str) -> str:
    """Classify a workspace crate's root unsafe-code policy from src/{lib,main}.rs
    and inherited workspace lints."""
    for name in ("lib.rs", "main.rs"):
        entry = root / member / "src" / name
        if not entry.is_file():
            continue
        text = entry.read_text(encoding="utf-8")
        if re.search(r"(?m)^#!\[forbid\(unsafe_code\)\]", text):
            return "forbid"
        if re.search(r"(?m)^#!\[cfg_attr\(not\(test\),\s*forbid\(unsafe_code\)\)\]", text):
            return "forbid (prod)"
        if re.search(r"(?m)^#!\[deny\(unsafe_code\b", text):
            return "deny"
        if re.search(r"(?m)^#!\[deny\([^)]*clippy::undocumented_unsafe_blocks\b", text):
            return "documented"
        if _member_inherits_workspace_lints(root, member) and _workspace_denies_undocumented_unsafe(
            root
        ):
            return "documented"
        return "confined"
    return "confined"


def _classify_tiers(
    graph: WorkspaceGraph,
) -> tuple[list[str], list[str], list[str], list[str], list[str], list[str]]:
    t0 = [m for name in TIER0_MEMBERS if (m := graph.find_member(name))]
    t1 = [m for name in TIER1_MEMBERS if (m := graph.find_member(name))]
    t3 = [m for name in TIER3_MEMBERS if (m := graph.find_member(name))]
    t2a = [m for m in graph.app_members if m not in t1 and m not in t3]
    t2b = [m for name in TIER2B_MEMBERS if (m := graph.find_member(name))]
    t2b_set = set(t2b)
    t2c = [m for m in graph.hook_members if m not in t1 and m not in t3 and m not in t2b_set]
    return t0, t1, t2a, t2b, t2c, t3


def _tier1_subranks(graph: WorkspaceGraph, t1: list[str]) -> dict[str, tuple[int, str]]:
    """Classify Tier 1 crates into ordered sub-ranks (`core -> rt -> hook_rt`) with
    `vk_layer` isolated (rank -1)."""
    t1_set = set(t1)
    result: dict[str, tuple[int, str]] = {}
    for sub_rank, sub_label, names in (
        (0, "1-core", TIER1_CORE_MEMBERS),
        (1, "1-rt", TIER1_RT_MEMBERS),
        (2, "1-hook-rt", TIER1_HOOK_RT_MEMBERS),
        (-1, "1-isolated", TIER1_ISOLATED_MEMBERS),
    ):
        for name in names:
            if (m := graph.find_member(name)) and m in t1_set:
                result[m] = (sub_rank, sub_label)
    return result


def _tier2a_subranks(graph: WorkspaceGraph, t2a: list[str]) -> dict[str, tuple[int, str]]:
    """Classify Tier 2a crates into ordered sub-ranks:
    2a-core -> 2a-ui-kit -> 2a-platform -> 2a-steamos -> 2a-feature -> 2a-shell."""
    t2a_set = set(t2a)
    result: dict[str, tuple[int, str]] = {}
    for sub_rank, sub_label, names in (
        (0, "2a-core", TIER2A_CORE_MEMBERS),
        (1, "2a-ui-kit", TIER2A_UI_KIT_MEMBERS),
        (2, "2a-platform", TIER2A_PLATFORM_MEMBERS),
        (3, "2a-steamos", TIER2A_STEAMOS_MEMBERS),
        (4, "2a-feature", TIER2A_FEATURE_MEMBERS),
        (5, "2a-shell", TIER2A_SHELL_MEMBERS),
    ):
        for name in names:
            if (m := graph.find_member(name)) and m in t2a_set:
                result[m] = (sub_rank, sub_label)
    return result


def _tier2b_subranks(graph: WorkspaceGraph, t2b: list[str]) -> dict[str, tuple[int, str]]:
    """Classify Tier 2b crates into ordered sub-ranks:
    `{hook_input, hook_video} -> hook_window -> {hook_voice, hook_saves}`."""
    t2b_set = set(t2b)
    result: dict[str, tuple[int, str]] = {}
    for sub_rank, sub_label, names in (
        (0, "2b-base", TIER2B_BASE_MEMBERS),
        (1, "2b-window", TIER2B_WINDOW_MEMBERS),
        (2, "2b-top", TIER2B_TOP_MEMBERS),
    ):
        for name in names:
            if (m := graph.find_member(name)) and m in t2b_set:
                result[m] = (sub_rank, sub_label)
    return result


def _tier3_subranks(graph: WorkspaceGraph, t3: list[str]) -> dict[str, tuple[int, str]]:
    """Classify Tier 3 crates into ordered sub-ranks:
    `host` (`3-lib`) <- `{hook, app}` (`3-bin`)."""
    t3_set = set(t3)
    result: dict[str, tuple[int, str]] = {}
    for sub_rank, sub_label, names in (
        (0, "3-lib", TIER3_LIB_MEMBERS),
        (1, "3-bin", TIER3_BIN_MEMBERS),
    ):
        for name in names:
            if (m := graph.find_member(name)) and m in t3_set:
                result[m] = (sub_rank, sub_label)
    return result


def _check_edges_tier_direction(
    graph: WorkspaceGraph,
    edge_map: dict[str, frozenset[str]],
    *,
    edge_label: str = "depends on",
) -> list[str]:
    """Verify no edge in `edge_map` points to a strictly higher tier
    (0 -> 1 -> 2a/2b -> 2c -> 3), across Tier 1 sub-ranks (`core` rank 0 < `rt` rank 1
    < `hook_rt` rank 2, `vk_layer` isolated at rank -1), Tier 2a sub-ranks (`2a-core` ->
    `2a-ui-kit` -> `2a-platform` -> `2a-steamos` -> `2a-feature` -> `2a-shell`), Tier 2b
    sub-ranks (`{hook_input, hook_video} -> hook_window -> {hook_voice, hook_saves}`),
    across app/hook sibling tracks (2a <-> 2b/2c), or between Tier 2c SDK stand-ins
    (2c -> 2c)."""
    t0, t1, t2a, t2b, t2c, t3 = _classify_tiers(graph)
    t1_sub = _tier1_subranks(graph, t1)
    t2a_sub = _tier2a_subranks(graph, t2a)
    t2b_sub = _tier2b_subranks(graph, t2b)
    t3_sub = _tier3_subranks(graph, t3)
    protocol = graph.find_member("protocol")
    base = graph.find_member("base")
    vk_proto = graph.find_member("vk_proto")

    tier_rank: dict[str, int] = {}
    tier_label: dict[str, str] = {}
    for rank, label, members in (
        (0, "0", t0),
        (1, "1", t1),
        (2, "2a", t2a),
        (2, "2b", t2b),
        (3, "2c", t2c),
        (4, "3", t3),
    ):
        for m in members:
            tier_rank[m] = rank
            tier_label[m] = label

    errors: list[str] = []
    if protocol is not None:
        for dep in sorted(edge_map.get(protocol, ())):
            errors.append(
                f"{protocol} (tier 0 foundation) must have zero workspace deps, found {dep}"
            )
    for t0_m in (base, vk_proto):
        if t0_m is None:
            continue
        for dep in sorted(edge_map.get(t0_m, ())):
            if dep != protocol and tier_rank.get(dep) == 0:
                errors.append(
                    f"{t0_m} (tier 0) may only depend on {protocol or 'protocol'}, found {dep}"
                )
    for m in sorted(graph.members):
        if m not in tier_rank:
            errors.append(f"{m}: missing from architecture tier classification")
            continue
        if tier_label[m] == "1" and m not in t1_sub:
            errors.append(f"{m}: missing from Tier 1 sub-rank classification")
            continue
        if tier_label[m] == "2a" and m not in t2a_sub:
            errors.append(f"{m}: missing from Tier 2a sub-rank classification")
            continue
        if tier_label[m] == "2b" and m not in t2b_sub:
            errors.append(f"{m}: missing from Tier 2b sub-rank classification")
            continue
        if tier_label[m] == "3" and m not in t3_sub:
            errors.append(f"{m}: missing from Tier 3 sub-rank classification")
            continue
        for dep in sorted(edge_map.get(m, ())):
            if dep not in tier_rank:
                continue
            if tier_rank[dep] > tier_rank[m]:
                errors.append(
                    f"{m} (tier {tier_label[m]}) {edge_label} higher-tier"
                    f" {dep} (tier {tier_label[dep]})"
                )
            elif (tier_label[m], tier_label[dep]) in (
                ("2a", "2b"),
                ("2b", "2a"),
                ("2a", "2c"),
                ("2c", "2a"),
            ):
                errors.append(
                    f"{m} (tier {tier_label[m]}) {edge_label} sibling tier"
                    f" {dep} (tier {tier_label[dep]})"
                )
            elif tier_label[m] == "1" and tier_label[dep] == "1" and dep in t1_sub:
                src_rank, src_sub = t1_sub[m]
                dst_rank, dst_sub = t1_sub[dep]
                if src_rank == -1 or dst_rank == -1:
                    errors.append(
                        f"{m} (tier {src_sub}) {edge_label} isolated/sibling Tier 1"
                        f" {dep} (tier {dst_sub})"
                    )
                elif dst_rank > src_rank:
                    errors.append(
                        f"{m} (tier {src_sub}) {edge_label} higher Tier 1 sub-rank"
                        f" {dep} (tier {dst_sub})"
                    )
            elif tier_label[m] == "2a" and tier_label[dep] == "2a":
                if dep in t2a_sub:
                    src_rank, src_sub = t2a_sub[m]
                    dst_rank, dst_sub = t2a_sub[dep]
                    if dst_rank > src_rank:
                        errors.append(
                            f"{m} (tier {src_sub}) {edge_label} higher Tier 2a sub-rank"
                            f" {dep} (tier {dst_sub})"
                        )
                    elif (
                        dst_rank == src_rank
                        and dep != m
                        and (m, dep) not in ALLOWED_SAME_SUBRANK_EDGES
                    ):
                        errors.append(
                            f"{m} (tier {src_sub}) {edge_label} unapproved same-subrank"
                            f" {dep} (tier {dst_sub})"
                        )
            elif tier_label[m] == "2b" and tier_label[dep] == "2b":
                if dep in t2b_sub:
                    src_rank, src_sub = t2b_sub[m]
                    dst_rank, dst_sub = t2b_sub[dep]
                    if dst_rank > src_rank:
                        errors.append(
                            f"{m} (tier {src_sub}) {edge_label} higher Tier 2b sub-rank"
                            f" {dep} (tier {dst_sub})"
                        )
                    elif (
                        dst_rank == src_rank
                        and dep != m
                        and (m, dep) not in ALLOWED_SAME_SUBRANK_EDGES
                    ):
                        errors.append(
                            f"{m} (tier {src_sub}) {edge_label} unapproved same-subrank"
                            f" {dep} (tier {dst_sub})"
                        )
            elif tier_label[m] == "2c" and tier_label[dep] == "2c":
                errors.append(f"{m} (tier 2c) {edge_label} sibling SDK stand-in {dep} (tier 2c)")
            elif tier_label[m] == "3" and tier_label[dep] == "3":
                if dep in t3_sub:
                    src_rank, src_sub = t3_sub[m]
                    dst_rank, dst_sub = t3_sub[dep]
                    if dst_rank > src_rank:
                        errors.append(
                            f"{m} (tier {src_sub}) {edge_label} higher Tier 3 sub-rank"
                            f" {dep} (tier {dst_sub})"
                        )
                    elif (
                        dst_rank == src_rank
                        and dep != m
                        and (m, dep) not in ALLOWED_SAME_SUBRANK_EDGES
                    ):
                        errors.append(
                            f"{m} (tier {src_sub}) {edge_label} lateral Tier 3"
                            f" {dep} (tier {dst_sub})"
                        )
    return errors


def check_tier_direction(graph: WorkspaceGraph) -> list[str]:
    """Verify no workspace crate depends on a crate in a strictly higher tier
    (0 -> 1 -> 2a/2b -> 2c -> 3), across Tier 1 sub-ranks (`core` rank 0 < `rt` rank 1
    < `hook_rt` rank 2, `vk_layer` isolated at rank -1), Tier 2a sub-ranks (`2a-core` ->
    `2a-ui-kit` -> `2a-platform` -> `2a-steamos` -> `2a-feature` -> `2a-shell`), across
    app/hook sibling tracks (2a <-> 2b/2c), or between Tier 2c SDK stand-ins
    (2c -> 2c)."""
    return _check_edges_tier_direction(graph, graph.deps)


def check_dev_tier_direction(graph: WorkspaceGraph) -> list[str]:
    """Check `dev-dependencies` edges against the same tier-direction invariants
    as runtime deps."""
    return _check_edges_tier_direction(graph, graph.dev_deps, edge_label="dev-depends on")


def _format_dep_cell(graph: WorkspaceGraph, member: str, dep: str) -> str:
    targets = graph.dep_targets.get((member, dep))
    if not targets or "always" in targets:
        return f"`{dep}`"
    if targets == frozenset({"windows"}):
        return f"`{dep}` [win]"
    if targets == frozenset({"unix"}):
        return f"`{dep}` [unix]"
    return f"`{dep}`"


def render_architecture_map(graph: WorkspaceGraph) -> str:
    """Render the deterministic tiered workspace architecture & dependency map."""
    t0, t1, t2a, t2b, t2c, t3 = _classify_tiers(graph)

    tiers = [
        ("Tier 0 — Foundations", "Zero-layer wire types, primitives, and shared constants.", t0),
        (
            "Tier 1 — Shared Core & Runtime",
            "Engine, app runtime, hook runtime, and Linux capture layer.",
            t1,
        ),
        (
            "Tier 2a — App Subsystems",
            "Modularized desktop, compositor, scan, input, layout, and UI crates.",
            t2a,
        ),
        (
            "Tier 2b — Hook Primitives",
            "Shared input, video, window, voice, and save hook crates used by SDK stand-ins.",
            t2b,
        ),
        (
            "Tier 2c — SDK Stand-Ins",
            "Service and platform SDK hook crates (may depend on Tier 2b primitives).",
            t2c,
        ),
        ("Tier 3 — Composition Roots", "Top-level session host, injected DLL, and binary.", t3),
    ]

    seen: set[str] = set()
    for title, _, members in tiers:
        for m in members:
            assert m not in seen, f"Duplicate member {m} in {title}"
            seen.add(m)
    missing = sorted(graph.member_set - seen)
    assert not missing, f"Workspace members missing from architecture tiers: {missing}"

    lines = [
        "# Workspace Architecture Map",
        "",
        "Generated by `python3 tools/workspace_graph.py map --write` and verified in CI by",
        "`tools/hygiene_check.py`. Do not edit by hand.",
        "",
        f"Total crates: **{len(graph.members)}**",
        "",
    ]

    for title, desc, members in tiers:
        lines.extend(
            [
                f"## {title}",
                "",
                desc,
                "",
                "| Crate | Package | Unsafe | Direct Workspace Deps | Rev Deps | Local Guide |",
                "| --- | --- | --- | --- | ---: | --- |",
            ]
        )
        for m in members:
            pkg = graph.pkg_name[m]
            policy = detect_unsafe_policy(graph.root, m)
            deps = sorted(graph.deps.get(m, ()))
            deps_cell = ", ".join(_format_dep_cell(graph, m, d) for d in deps) if deps else "—"
            rev_count = len(graph.rev_deps.get(m, ()))
            guide_path = graph.root / m / "AGENTS.md"
            guide_cell = f"`{m}/AGENTS.md`" if guide_path.is_file() else "—"
            lines.append(
                f"| `{m}` | `{pkg}` | `{policy}` | {deps_cell} | {rev_count} | {guide_cell} |"
            )
        lines.append("")

    return "\n".join(lines)
