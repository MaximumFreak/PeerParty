"""Workspace structure, script paths, catalog, parity, and Python file-size hygiene checks."""

from __future__ import annotations

import json
import pathlib
import re
import sys
import tomllib

_TOOLS_DIR = str(pathlib.Path(__file__).resolve().parent.parent)
if _TOOLS_DIR not in sys.path:
    sys.path.insert(0, _TOOLS_DIR)

import workspace_graph as wg  # noqa: E402

from .ci_checks import (  # noqa: E402, F401
    NIGHTLY_PIN_RE,
    NIGHTLY_PIN_WORKFLOWS,
    check_ci_image_tags,
    check_nightly_pins,
)
from .common import (  # noqa: E402
    MODULE_CYCLES_BASELINE_REL,
    STALE_SCRIPT_PATH_RE,
    _extract_rust_block,
    _scan_rust_line,
    _strip_rust_line_comments,
)

DEFAULT_MAX_PY_FILE_LINES = 1000


def check_workspace_lints(root: pathlib.Path, members: list[str]) -> list[str]:
    """Verify every workspace member Cargo.toml inherits `[lints] workspace = true`."""
    errors: list[str] = []
    for member in sorted(members):
        manifest = root / member / "Cargo.toml"
        if not manifest.is_file():
            continue
        try:
            data = tomllib.loads(manifest.read_text(encoding="utf-8"))
        except tomllib.TOMLDecodeError as exc:
            errors.append(f"{member}/Cargo.toml: failed to parse TOML ({exc})")
            continue
        lints_tbl = data.get("lints")
        if not isinstance(lints_tbl, dict) or lints_tbl.get("workspace") is not True:
            errors.append(f"{member}/Cargo.toml: missing `[lints] workspace = true`")
    return errors


def check_py_file_sizes(
    root: pathlib.Path,
    *,
    max_lines: int = DEFAULT_MAX_PY_FILE_LINES,
) -> list[str]:
    """Enforce max line count on all Python files under `tools/` and `tests/` (excluding `__pycache__`)."""
    errors: list[str] = []
    for dir_name in ("tools", "tests"):
        scan_dir = root / dir_name
        if not scan_dir.is_dir():
            continue
        for path in sorted(scan_dir.rglob("*.py")):
            if "__pycache__" in path.parts or not path.is_file():
                continue
            rel = path.relative_to(root).as_posix()
            line_count = len(path.read_text(encoding="utf-8").splitlines())
            if line_count > max_lines:
                errors.append(
                    f"{rel}: {line_count} lines exceeds limit of {max_lines} "
                    f"(split module under {dir_name}/)"
                )
    return errors


def check_script_paths(root: pathlib.Path) -> list[str]:
    """Flag stale `launcher/` path references in `tools/`, `tests/`, `.github/`, `justfile`, and `.githooks/`."""
    scripts: list[pathlib.Path] = []
    tools_dir = root / "tools"
    if tools_dir.is_dir():
        sub_scripts: list[pathlib.Path] = []
        for subdir_name in ("hygiene", "verify", "workspace_graph"):
            subdir = tools_dir / subdir_name
            if subdir.is_dir():
                sub_scripts.extend(
                    sorted(
                        f
                        for f in subdir.glob("*.py")
                        if f.is_file() and not f.name.startswith("test_")
                    )
                )
        scripts.extend(
            f
            for pattern in ("*.ps1", "*.py")
            for f in tools_dir.glob(pattern)
            if f.is_file() and not f.name.startswith("test_")
        )
        scripts.extend(sub_scripts)
    tests_dir = root / "tests"
    if tests_dir.is_dir():
        scripts.extend(
            f
            for pattern in ("*.ps1", "*.py", "*.sh")
            for f in tests_dir.rglob(pattern)
            if f.is_file() and "__pycache__" not in f.parts
        )
    github_dir = root / ".github"
    if github_dir.is_dir():
        scripts.extend(
            f
            for pattern in ("*.yml", "*.yaml", "*.ps1", "*.sh", "*.py")
            for f in github_dir.rglob(pattern)
            if f.is_file() and "__pycache__" not in f.parts
        )
    justfile = root / "justfile"
    if justfile.is_file():
        scripts.append(justfile)
    githooks_dir = root / ".githooks"
    if githooks_dir.is_dir():
        scripts.extend(f for f in githooks_dir.iterdir() if f.is_file())
    scripts = sorted(set(scripts))
    errors: list[str] = []
    for f in scripts:
        rel = f.relative_to(root).as_posix()
        for ln, line in enumerate(f.read_text(encoding="utf-8").splitlines(), 1):
            if STALE_SCRIPT_PATH_RE.search(line):
                errors.append(f"{rel}:{ln}: stale launcher/ path reference ({line.strip()})")
    return errors


def check_empty_src_dirs(root: pathlib.Path, members: list[str]) -> list[str]:
    """Report empty subdirectories left inside any workspace member's src/ tree."""
    empties: list[str] = []
    for member in sorted(members):
        src = root / member / "src"
        if not src.is_dir():
            continue
        for d in sorted(p for p in src.rglob("*") if p.is_dir()):
            if not any(d.iterdir()):
                empties.append(d.relative_to(root).as_posix())
    return empties


def _parse_hub_modules(hub_text: str, table_name: str) -> list[str]:
    """Extract top-level module names from `pub[(...)] static <table_name>: ... = &[ [&]crate::<mod>::... ];`."""
    m = re.search(
        rf"pub(?:\([^)]*\))?\s+static\s+{re.escape(table_name)}\s*:[^=]+=\s*&\[", hub_text
    )
    if not m:
        return []
    body = _extract_rust_block(hub_text[m.end() - 1 :], "[")
    if body is None:
        return []
    block_depth = 0
    raw_hashes: int | None = None
    code_lines: list[str] = []
    for line in body.splitlines():
        code, _, _, _, block_depth, raw_hashes = _scan_rust_line(line, block_depth, raw_hashes)
        code_lines.append(code)
    return re.findall(r"\bcrate::([a-z_][a-z0-9_]*)::", "\n".join(code_lines))


def check_catalog_sync(root: pathlib.Path) -> list[str]:
    """Verify protocol/src/catalog.rs stays in sync with hub, watch, and detect/compat."""
    errors: list[str] = []
    catalog_path = root / "crates" / "core" / "protocol" / "src" / "catalog.rs"
    hub_path = root / "crates" / "hooks" / "hook" / "src" / "hub" / "mod.rs"
    detect_path = root / "crates" / "core" / "protocol" / "src" / "detect.rs"
    watch_sdk_path = root / "crates" / "hooks" / "hook" / "src" / "watch" / "sdk.rs"

    for p in (catalog_path, hub_path, detect_path, watch_sdk_path):
        if not p.is_file():
            errors.append(f"catalog sync: missing required file {p.relative_to(root).as_posix()}")
    if errors:
        return errors

    cat_text = _strip_rust_line_comments(catalog_path.read_text(encoding="utf-8"))
    layers_body = _extract_rust_block(cat_text, "pub const LAYERS: &[LayerEntry] = &[")
    sdks_body = _extract_rust_block(cat_text, "pub const SDKS: &[SdkEntry] = &[")
    if layers_body is None:
        return ["catalog sync: could not parse LAYERS in protocol/src/catalog.rs"]
    if sdks_body is None:
        return ["catalog sync: could not parse SDKS in protocol/src/catalog.rs"]

    layer_ids: list[str] = []
    for m in re.finditer(r'(?:service|general)\s*\(\s*"([^"]+)"|\bid:\s*"([^"]+)"', layers_body):
        layer_ids.append(m.group(1) or m.group(2))
    layer_set = set(layer_ids)
    if len(layer_ids) != len(layer_set):
        dups = sorted({x for x in layer_ids if layer_ids.count(x) > 1})
        errors.append(f"protocol/src/catalog.rs: duplicate LAYERS ids: {', '.join(dups)}")

    # Parse SDKS entries.
    https_expected: set[str] = set()
    invites_expected: set[str] = set()
    sdk_layers: set[str] = set()
    sdk_ids: list[str] = []
    for entry in sdks_body.split("SdkEntry {")[1:]:
        id_m = re.search(r'\bsdk\(\s*"([^"]+)"', entry)
        if not id_m:
            continue
        sid = id_m.group(1)
        sdk_ids.append(sid)
        layer_m = re.search(r'\blayer:\s*Some\("([^"]+)"\)', entry)
        slayer = layer_m.group(1) if layer_m else None
        if slayer is not None:
            sdk_layers.add(slayer)
            if slayer not in layer_set:
                errors.append(
                    f"protocol/src/catalog.rs: SDK `{sid}` references unknown layer `{slayer}`"
                )
        if re.search(r"\buses_https:\s*true\b", entry) and slayer is not None:
            https_expected.add(slayer)
        if re.search(r"\bis_lobby_carrier:\s*true\b", entry) and slayer is not None:
            invites_expected.add(slayer)

    if len(sdk_ids) != len(set(sdk_ids)):
        dups = sorted({x for x in sdk_ids if sdk_ids.count(x) > 1})
        errors.append(f"protocol/src/catalog.rs: duplicate SDKS ids: {', '.join(dups)}")

    # Verify hook/src/hub/mod.rs tables against catalog.rs.
    hub_text = hub_path.read_text(encoding="utf-8")
    hub_https = set(_parse_hub_modules(hub_text, "HTTPS"))
    hub_dns = set(_parse_hub_modules(hub_text, "DNS"))
    hub_schannel = set(_parse_hub_modules(hub_text, "SCHANNEL"))
    hub_invites = set(_parse_hub_modules(hub_text, "INVITES"))
    hub_other_lobbies = set(_parse_hub_modules(hub_text, "OTHER_LOBBIES"))
    hub_overlay = set(_parse_hub_modules(hub_text, "OVERLAY"))

    for missing in sorted(https_expected - hub_https):
        errors.append(f"hook/src/hub/mod.rs: HTTPS missing catalog uses_https layer `{missing}`")
    for extra in sorted(hub_https - https_expected):
        errors.append(
            f"hook/src/hub/mod.rs: HTTPS has layer `{extra}` not marked uses_https in catalog.rs"
        )
    for missing in sorted(https_expected - hub_dns):
        errors.append(f"hook/src/hub/mod.rs: DNS missing HTTPS service `{missing}`")
    for extra in sorted(hub_dns - layer_set):
        errors.append(f"hook/src/hub/mod.rs: DNS has unknown catalog layer `{extra}`")
    for extra in sorted(hub_schannel - hub_https):
        errors.append(f"hook/src/hub/mod.rs: SCHANNEL has `{extra}` missing from HTTPS")
    for missing in sorted(invites_expected - hub_invites):
        errors.append(
            f"hook/src/hub/mod.rs: INVITES missing catalog is_lobby_carrier layer `{missing}`"
        )
    for extra in sorted(hub_invites - layer_set):
        errors.append(f"hook/src/hub/mod.rs: INVITES has unknown catalog layer `{extra}`")
    for extra in sorted(hub_other_lobbies - layer_set):
        errors.append(f"hook/src/hub/mod.rs: OTHER_LOBBIES has unknown catalog layer `{extra}`")
    for extra in sorted(hub_overlay - layer_set):
        errors.append(f"hook/src/hub/mod.rs: OVERLAY has unknown catalog layer `{extra}`")
    for extra in sorted(hub_overlay - hub_invites):
        errors.append(f"hook/src/hub/mod.rs: OVERLAY has `{extra}` missing from INVITES")

    # Verify protocol/src/detect.rs (re-exported by scan/src/compat.rs).
    detect_text = _strip_rust_line_comments(detect_path.read_text(encoding="utf-8"))
    enum_body = _extract_rust_block(detect_text, "pub enum DetectedSdk {")
    all_body = _extract_rust_block(detect_text, "pub const ALL: &[DetectedSdk] = &[")
    layer_fn_m = re.search(
        r"pub\s+fn\s+layer\s*\(\s*self\s*\)\s*->\s*&'static\s+str\s*\{", detect_text
    )
    if enum_body is None or all_body is None or not layer_fn_m:
        errors.append("protocol/src/detect.rs: could not parse DetectedSdk enum/ALL/layer()")
    else:
        variants = re.findall(r"(?m)^\s*([A-Z][A-Za-z0-9_]*)\s*,", enum_body)
        all_variants = re.findall(r"DetectedSdk::([A-Z][A-Za-z0-9_]*)", all_body)
        if set(variants) != set(all_variants):
            missing_vars = sorted(set(variants) - set(all_variants))
            extra_vars = sorted(set(all_variants) - set(variants))
            if missing_vars:
                errors.append(
                    f"protocol/src/detect.rs: DetectedSdk::ALL missing {', '.join(missing_vars)}"
                )
            if extra_vars:
                errors.append(
                    f"protocol/src/detect.rs: DetectedSdk::ALL has unknown {', '.join(extra_vars)}"
                )
        layer_block = _extract_rust_block(detect_text[layer_fn_m.start() :], "{") or ""
        for var, lid in re.findall(
            r'DetectedSdk::([A-Z][A-Za-z0-9_]*)\s*=>\s*"([^"]+)"', layer_block
        ):
            if lid not in layer_set:
                errors.append(
                    f"protocol/src/detect.rs: DetectedSdk::{var} maps to unknown layer `{lid}`"
                )

    # Verify hook/src/watch/sdk.rs shares catalog anti-cheat list and labels every Sdk variant.
    watch_text = _strip_rust_line_comments(watch_sdk_path.read_text(encoding="utf-8"))
    if "catalog::is_anticheat_name" not in watch_text:
        errors.append(
            "hook/src/watch/sdk.rs: must delegate is_anticheat() to catalog::is_anticheat_name"
        )
    wsdk_body = _extract_rust_block(watch_text, "pub enum Sdk {")
    wlabel_m = re.search(
        r"pub\s+fn\s+label\s*\(\s*sdk:\s*Sdk\s*\)\s*->\s*&'static\s+str\s*\{", watch_text
    )
    if wsdk_body is None or not wlabel_m:
        errors.append("hook/src/watch/sdk.rs: could not parse Sdk enum or label()")
    else:
        wvariants = re.findall(r"(?m)^\s*([A-Z][A-Za-z0-9_]*)\s*,", wsdk_body)
        wlabel_block = _extract_rust_block(watch_text[wlabel_m.start() :], "{") or ""
        wlabeled = re.findall(r"Sdk::([A-Z][A-Za-z0-9_]*)\s*=>", wlabel_block)
        missing_labels = sorted(set(wvariants) - set(wlabeled))
        if missing_labels:
            errors.append(f"hook/src/watch/sdk.rs: label() missing {', '.join(missing_labels)}")

    # Verify every SDK layer in protocol/src/catalog.rs — and any LAYERS entry backed by
    # a dedicated `crates/hooks/hook_<id>/` crate (e.g. `hook_gfwl`) — has a heading in
    # docs/design.md or its split docs/design/front-ends/*.md files.
    design_path = root / "docs" / "design.md"
    front_ends_dir = root / "docs" / "design" / "front-ends"
    front_end_files = (
        sorted(p for p in front_ends_dir.glob("*.md") if p.is_file())
        if front_ends_dir.is_dir()
        else []
    )
    hook_crate_layers = {
        lid for lid in layer_set if (root / "crates" / "hooks" / f"hook_{lid}").is_dir()
    }
    if not design_path.is_file():
        errors.append("catalog sync: missing required file docs/design.md")
    else:
        design_text = design_path.read_text(encoding="utf-8")
        front_ends_m = re.search(r"(?ms)^## Front ends\b(.*?)(?=^## |\Z)", design_text)
        section_parts = [front_ends_m.group(1) if front_ends_m else design_text]
        for fe_file in front_end_files:
            section_parts.append(fe_file.read_text(encoding="utf-8"))
        headings = re.findall(r"(?m)^###\s+(.+)$", "\n".join(section_parts))
        headings_lower = "\n".join(headings).lower()
        target_desc = "docs/design/front-ends/" if front_end_files else "docs/design.md"
        for slayer in sorted(sdk_layers | hook_crate_layers):
            if not re.search(
                rf"\b{re.escape(slayer)}\b|hook_{re.escape(slayer)}\b", headings_lower
            ):
                errors.append(
                    f"{target_desc}: Front ends section missing documentation heading for SDK layer `{slayer}`"
                )

    return errors


def check_architecture_map(root: pathlib.Path) -> list[str]:
    """Verify docs/architecture-map.md matches workspace_graph.render_architecture_map()."""
    map_path = root / wg.ARCHITECTURE_MAP_REL
    if not map_path.is_file():
        return [
            f"Missing {wg.ARCHITECTURE_MAP_REL}; run `python3 tools/workspace_graph.py map --write`"
        ]
    expected = wg.render_architecture_map(wg.load_workspace(root))
    actual = map_path.read_text(encoding="utf-8").replace("\r\n", "\n")
    if actual != expected:
        return [
            f"Stale {wg.ARCHITECTURE_MAP_REL}; run `python3 tools/workspace_graph.py map --write`"
        ]
    return []


def check_agents_guide_sync(root: pathlib.Path) -> list[str]:
    """Verify docs/architecture-map.md Local Guide links stay 100% in sync with crates/*/*/AGENTS.md."""
    arch_map = root / wg.ARCHITECTURE_MAP_REL
    if not arch_map.is_file():
        return [
            f"Missing {wg.ARCHITECTURE_MAP_REL}; run `python3 tools/workspace_graph.py map --write`"
        ]
    on_disk = sorted(
        p.relative_to(root).as_posix() for p in root.glob("crates/*/*/AGENTS.md") if p.is_file()
    )
    text = arch_map.read_text(encoding="utf-8")
    listed = sorted(set(re.findall(r"`(crates/[^/]+/[^/]+/AGENTS\.md)`", text)))
    on_disk_set = set(on_disk)
    listed_set = set(listed)
    errors: list[str] = []
    for missing in sorted(on_disk_set - listed_set):
        errors.append(
            f"{wg.ARCHITECTURE_MAP_REL}: missing scoped guide `{missing}` (run `python3 tools/workspace_graph.py map --write`)"
        )
    for extra in sorted(listed_set - on_disk_set):
        errors.append(
            f"{wg.ARCHITECTURE_MAP_REL}: stale scoped guide `{extra}` (file missing on disk)"
        )
    return errors


def check_workspace_parity(root: pathlib.Path, members: list[str]) -> list[str]:
    """Verify workspace_graph classification sets and build_support/workspace.rs stay in sync."""
    errors: list[str] = []
    member_names = {m.rsplit("/", 1)[-1] for m in members}
    stale_app = sorted(wg.APP_MEMBERS - member_names)
    if stale_app:
        errors.append(
            f"tools/workspace_graph.py: stale APP_MEMBERS entries not in Cargo.toml: {', '.join(stale_app)}"
        )
    stale_linux = sorted(wg.LINUX_ONLY_MEMBERS - member_names)
    if stale_linux:
        errors.append(
            f"tools/workspace_graph.py: stale LINUX_ONLY_MEMBERS entries not in Cargo.toml: {', '.join(stale_linux)}"
        )
    overlap = sorted(wg.APP_MEMBERS & wg.LINUX_ONLY_MEMBERS)
    if overlap:
        errors.append(
            f"tools/workspace_graph.py: overlap between APP_MEMBERS and LINUX_ONLY_MEMBERS: {', '.join(overlap)}"
        )
    hook_member_names = {
        name for name in member_names if name == "hook" or name.startswith("hook_")
    }
    stale_linux_hook = sorted(wg.LINUX_HOOK_TEST_MEMBERS - hook_member_names)
    if stale_linux_hook:
        errors.append(
            "tools/workspace_graph.py: stale or non-hook LINUX_HOOK_TEST_MEMBERS entries "
            f"not matching hook members in Cargo.toml: {', '.join(stale_linux_hook)}"
        )

    member_paths = set(members)
    stale_san_cov: list[str] = []
    non_app_san_cov: list[str] = []
    for prefix in wg.SANITIZER_COV_APP_PREFIXES:
        rel = prefix.rstrip("/")
        leaf = rel.rsplit("/", 1)[-1]
        if rel not in member_paths:
            stale_san_cov.append(rel)
        elif leaf not in wg.APP_MEMBERS:
            non_app_san_cov.append(rel)
    if stale_san_cov:
        errors.append(
            "tools/workspace_graph/ci_plan.py: stale SANITIZER_COV_APP_PREFIXES entries "
            f"not in Cargo.toml: {', '.join(sorted(stale_san_cov))}"
        )
    if non_app_san_cov:
        errors.append(
            "tools/workspace_graph/ci_plan.py: SANITIZER_COV_APP_PREFIXES entries "
            f"not in APP_MEMBERS: {', '.join(sorted(non_app_san_cov))}"
        )
    expected_san_cov_leaves = set(wg.APP_MEMBERS) - set(wg.TIER3_MEMBERS)
    actual_san_cov_leaves = {
        p.rstrip("/").rsplit("/", 1)[-1] for p in wg.SANITIZER_COV_APP_PREFIXES
    }
    missing_san_cov = sorted(expected_san_cov_leaves - actual_san_cov_leaves)
    if missing_san_cov:
        errors.append(
            "tools/workspace_graph/ci_plan.py: SANITIZER_COV_APP_PREFIXES missing "
            f"APP_MEMBERS - TIER3_MEMBERS entries: {', '.join(missing_san_cov)}"
        )

    expected_san_core_leaves = set(wg.TIER0_MEMBERS) | {"core"}
    stale_san_core: list[str] = []
    unexpected_san_core: list[str] = []
    for rel in wg.SANITIZER_CORE_MEMBERS:
        leaf = rel.rsplit("/", 1)[-1]
        if rel not in member_paths:
            stale_san_core.append(rel)
        elif leaf not in expected_san_core_leaves:
            unexpected_san_core.append(rel)
    if stale_san_core:
        errors.append(
            "tools/workspace_graph/ci_plan.py: stale SANITIZER_CORE_MEMBERS entries "
            f"not in Cargo.toml: {', '.join(sorted(stale_san_core))}"
        )
    if unexpected_san_core:
        errors.append(
            "tools/workspace_graph/ci_plan.py: SANITIZER_CORE_MEMBERS entries "
            f"outside TIER0_MEMBERS + core: {', '.join(sorted(unexpected_san_core))}"
        )
    actual_san_core_leaves = {rel.rsplit("/", 1)[-1] for rel in wg.SANITIZER_CORE_MEMBERS}
    missing_san_core = sorted(expected_san_core_leaves - actual_san_core_leaves)
    if missing_san_core:
        errors.append(
            "tools/workspace_graph/ci_plan.py: SANITIZER_CORE_MEMBERS missing "
            f"TIER0_MEMBERS + core entries: {', '.join(missing_san_core)}"
        )

    ws_rs_path = root / "crates" / "app" / "app" / "build_support" / "workspace.rs"
    if ws_rs_path.is_file():
        ws_rs = ws_rs_path.read_text(encoding="utf-8")
        m = re.search(r"const ROOT_WATCH_FILES: &\[&str\] = &\[(.*?)\];", ws_rs, re.S)
        if not m:
            errors.append(
                "crates/app/app/build_support/workspace.rs: missing ROOT_WATCH_FILES constant"
            )
        else:
            rs_watch = set(re.findall(r'"([^"]+)"', m.group(1)))
            expected_watch = set(wg.HOOK_ROOT_FILES) | {"vendor"}
            if rs_watch != expected_watch:
                missing = sorted(expected_watch - rs_watch)
                extra = sorted(rs_watch - expected_watch)
                parts = []
                if missing:
                    parts.append(f"missing {missing}")
                if extra:
                    parts.append(f"extra {extra}")
                errors.append(
                    "crates/app/app/build_support/workspace.rs: ROOT_WATCH_FILES out of sync with "
                    f"tools/workspace_graph.py HOOK_ROOT_FILES ({'; '.join(parts)})"
                )
    return errors


def check_crate_cycles(root: pathlib.Path, graph: wg.WorkspaceGraph | None = None) -> list[str]:
    """Fail if any non-dev crate-level dependency cycle exists in the workspace."""
    if graph is None:
        graph = wg.load_workspace(root)
    cycles = wg.find_crate_cycles(graph)
    return [f"Crate dependency cycle: {' <-> '.join(scc)}" for scc in cycles]


PARENT_CHILD_CYCLES_BASELINE_REL = "tools/parent_child_cycles_baseline.json"


def _ratchet_module_cycles(
    root: pathlib.Path,
    members: list[str],
    *,
    baseline_path: pathlib.Path,
    baseline_rel: str,
    include_parent_child: bool,
    require_empty_baseline: bool,
    label: str,
) -> list[str]:
    if not baseline_path.is_file():
        flag = " --include-parent-child" if include_parent_child else ""
        return [
            f"{baseline_rel}: baseline file missing "
            f"(generate from `python3 tools/workspace_graph.py cycles{flag}`)"
        ]
    try:
        raw = json.loads(baseline_path.read_text(encoding="utf-8"))
    except json.JSONDecodeError as exc:
        return [f"{baseline_rel}: invalid JSON ({exc})"]
    if not isinstance(raw, dict):
        return [f"{baseline_rel}: expected JSON object mapping crate -> list of cycles"]

    baseline: dict[str, set[tuple[str, ...]]] = {}
    for crate, sccs in raw.items():
        if not isinstance(sccs, list):
            return [f"{baseline_rel}: expected list of cycles for `{crate}`"]
        baseline[str(crate)] = {tuple(sorted(str(m) for m in scc)) for scc in sccs}

    actual_raw = wg.find_module_cycles(
        root,
        members,
        include_inline_relative=True,
        include_parent_child=include_parent_child,
    )
    actual: dict[str, set[tuple[str, ...]]] = {
        crate: {tuple(sorted(scc)) for scc in sccs} for crate, sccs in actual_raw.items()
    }

    errors: list[str] = []
    if require_empty_baseline and baseline:
        entries = ", ".join(sorted(baseline.keys()))
        errors.append(
            f"{baseline_rel}: baseline must remain empty "
            f"(0 entries; found {len(baseline)}: {entries})"
        )
    for crate, sccs in sorted(actual.items()):
        allowed = baseline.get(crate, set())
        allowed_sets = [(base_scc, frozenset(base_scc)) for base_scc in sorted(allowed)]
        count_note = (
            f" (count grew from {len(allowed)} to {len(sccs)})"
            if allowed and len(sccs) > len(allowed)
            else ""
        )
        max_allowed_size = max((len(s) for s in allowed), default=0)
        max_actual_size = max((len(s) for s in sccs), default=0)
        if allowed and max_actual_size > max_allowed_size:
            largest = next(s for s in sorted(sccs) if len(s) == max_actual_size)
            tangle_note = "; multi-module tangle" if max_actual_size >= 3 else ""
            errors.append(
                f"{crate}: max {label} SCC size grew from {max_allowed_size} to "
                f"{max_actual_size} ({' <-> '.join(largest)}{tangle_note}; baseline {baseline_rel})"
            )
        for scc in sorted(sccs - allowed):
            scc_set = frozenset(scc)
            grown_from = [base_scc for base_scc, base_set in allowed_sets if base_set < scc_set]
            scc_kind = f"multi-module tangle ({len(scc)} members)" if len(scc) >= 3 else label
            if grown_from:
                base_scc = grown_from[0]
                max_note = (
                    f"; max SCC size {max_allowed_size} -> {len(scc)}"
                    if allowed and len(scc) > max_allowed_size
                    else ""
                )
                errors.append(
                    f"{crate}: baselined {label} grew from {len(base_scc)} to {len(scc)} members "
                    f"({scc_kind}: {' <-> '.join(scc)}; baseline {' <-> '.join(base_scc)} in "
                    f"{baseline_rel}{max_note})"
                )
            else:
                errors.append(
                    f"{crate}: new {scc_kind} {' <-> '.join(scc)}{count_note} (not in {baseline_rel})"
                )
    for crate, allowed in sorted(baseline.items()):
        found = actual.get(crate, set())
        for scc in sorted(allowed - found):
            errors.append(
                f"{baseline_rel}: stale cycle entry in {crate}: {' <-> '.join(scc)} (remove it)"
            )
    return errors


def check_parent_child_cycles(
    root: pathlib.Path,
    members: list[str],
    *,
    baseline_path: pathlib.Path | None = None,
) -> list[str]:
    """Ratchet parent<->child module import cycles against `tools/parent_child_cycles_baseline.json`."""
    bp = baseline_path if baseline_path is not None else (root / PARENT_CHILD_CYCLES_BASELINE_REL)
    return _ratchet_module_cycles(
        root,
        members,
        baseline_path=bp,
        baseline_rel=PARENT_CHILD_CYCLES_BASELINE_REL,
        include_parent_child=True,
        require_empty_baseline=False,
        label="parent-child module cycle",
    )


def check_module_cycles(
    root: pathlib.Path,
    members: list[str],
    *,
    baseline_path: pathlib.Path | None = None,
    parent_child_baseline_path: pathlib.Path | None = None,
    require_empty_baseline: bool = True,
) -> list[str]:
    """Ratchet intra-crate module import cycles against baseline JSON files."""
    bp = baseline_path if baseline_path is not None else (root / MODULE_CYCLES_BASELINE_REL)
    errors = _ratchet_module_cycles(
        root,
        members,
        baseline_path=bp,
        baseline_rel=MODULE_CYCLES_BASELINE_REL,
        include_parent_child=False,
        require_empty_baseline=require_empty_baseline,
        label="intra-crate module cycle",
    )
    if parent_child_baseline_path is not None or baseline_path is None:
        errors.extend(
            check_parent_child_cycles(
                root,
                members,
                baseline_path=parent_child_baseline_path,
            )
        )
    return errors
