#!/usr/bin/env python3
"""Golden BaaS SDK hook crate scaffolder for PeerParty.

Generates a `#![forbid(unsafe_code)]` workspace crate (`hook_<slug>/`) following
the modern extracted BaaS hook layout (`hook_colyseus`, `hook_accelbyte`) with
the shared `peerparty_hook_rt::conformance` HTTP test harness, and prints the
exact wiring checklist for the rest of the workspace.

Usage:
    python3 tools/new_sdk.py --name example --display "Example SDK" --dry-run
    python3 tools/new_sdk.py --name example --display "Example SDK"
    python3 tools/new_sdk.py --name example --display "Example SDK" --wire
"""

from __future__ import annotations

import argparse
import contextvars
import json
import pathlib
import re
import sys
from typing import NoReturn

_TOOLS_DIR = str(pathlib.Path(__file__).resolve().parent)
if _TOOLS_DIR not in sys.path:
    sys.path.insert(0, _TOOLS_DIR)

import workspace_graph as wg  # noqa: E402
from new_sdk_templates import (  # noqa: E402, F401
    format_checklist,
    format_remaining_checklist,
    render_files,
    to_pascal_case,
)
from workspace_graph import ROOT_DEFAULT  # noqa: E402

SLUG_RE = re.compile(r"^[a-z][a-z0-9_]*$")
RUST_KEYWORDS = frozenset(
    {
        # Strict keywords
        "as",
        "async",
        "await",
        "break",
        "const",
        "continue",
        "crate",
        "dyn",
        "else",
        "enum",
        "extern",
        "false",
        "fn",
        "for",
        "gen",
        "if",
        "impl",
        "in",
        "let",
        "loop",
        "match",
        "mod",
        "move",
        "mut",
        "pub",
        "ref",
        "return",
        "self",
        "static",
        "struct",
        "super",
        "trait",
        "true",
        "type",
        "unsafe",
        "use",
        "where",
        "while",
        # Reserved keywords
        "abstract",
        "become",
        "box",
        "do",
        "final",
        "macro",
        "override",
        "priv",
        "try",
        "typeof",
        "unsized",
        "virtual",
        "yield",
    }
)


def validate_slug(slug: str) -> str:
    """Validate that `slug` is a safe lowercase Rust identifier."""
    norm = slug.strip()
    if not SLUG_RE.fullmatch(norm):
        raise ValueError(f"invalid SDK slug {slug!r}: must match ^[a-z][a-z0-9_]*$")
    if norm.startswith("hook_"):
        raise ValueError(f"invalid SDK slug {slug!r}: omit the 'hook_' prefix (e.g. 'example')")
    if norm in RUST_KEYWORDS:
        raise ValueError(f"invalid SDK slug {slug!r}: {norm!r} is a Rust reserved keyword")
    return norm


def validate_display(display: str) -> str:
    """Validate that `display` is not empty or whitespace-only."""
    label = display.strip()
    if not label:
        raise ValueError(f"invalid display name {display!r}: must not be empty or whitespace-only")
    return label


_WARN_COLLECTOR: contextvars.ContextVar[list[str] | None] = contextvars.ContextVar(
    "new_sdk_warn_collector", default=None
)


def _warn_missing_anchor(rel: str, description: str) -> None:
    msg = f"WARN: --wire skipped {rel}: anchor not found ({description})"
    collector = _WARN_COLLECTOR.get()
    if collector is not None:
        collector.append(msg)
        return
    print(msg, file=sys.stderr)


def _insert_sorted_hook_member(text: str, member: str) -> str | None:
    if f'"{member}"' in text:
        return None
    m = re.search(r"(members\s*=\s*\[)([^\]]*)(\])", text)
    if not m:
        _warn_missing_anchor("Cargo.toml", "members = [...]")
        return None
    items = re.findall(r'"([^"]+)"', m.group(2))
    hook_indices = [i for i, item in enumerate(items) if item.startswith("crates/hooks/hook_")]
    if hook_indices:
        # Insert in sorted position among crates/hooks/hook_* entries.
        insert_at = hook_indices[-1] + 1
        for i in hook_indices:
            if items[i] > member:
                insert_at = i
                break
        items.insert(insert_at, member)
    else:
        items.append(member)
    joined = ", ".join(f'"{item}"' for item in items)
    return text[: m.start()] + f"{m.group(1)}{joined}{m.group(3)}" + text[m.end() :]


def _insert_hook_cargo_dep(text: str, slug: str) -> str | None:
    dep_line = f'peerparty_hook_{slug} = {{ path = "../hook_{slug}" }}'
    if f"peerparty_hook_{slug} =" in text:
        return None
    lines = text.splitlines(keepends=True)
    hook_indices = [
        i for i, line in enumerate(lines) if line.startswith("peerparty_hook_") and "=" in line
    ]
    if not hook_indices:
        _warn_missing_anchor("crates/hooks/hook/Cargo.toml", "peerparty_hook_* dependency entries")
        return None
    insert_at = hook_indices[-1] + 1
    for i in hook_indices:
        if lines[i] > dep_line:
            insert_at = i
            break
    lines.insert(insert_at, dep_line + "\n")
    return "".join(lines)


def _insert_hook_lib_mod(text: str, slug: str) -> str | None:
    mod_line = f"mod {slug};"
    if re.search(rf"(?m)^mod\s+{re.escape(slug)}\s*;", text):
        return None
    lines = text.splitlines(keepends=True)
    marker = next(
        (i for i, line in enumerate(lines) if line.strip() == "// new_sdk:hook-mod-end"), None
    )
    if marker is None:
        _warn_missing_anchor("crates/hooks/hook/src/lib.rs", "// new_sdk:hook-mod-end")
        return None
    sdk_indices: list[int] = []
    for i in range(marker - 1, -1, -1):
        s = lines[i].strip()
        if not s or s.startswith("//"):
            break
        if s.startswith("mod ") and s.endswith(";"):
            sdk_indices.insert(0, i)
    if not sdk_indices:
        lines.insert(marker, mod_line + "\n")
        return "".join(lines)
    insert_at = marker
    for i in sdk_indices:
        if lines[i].strip() > mod_line:
            insert_at = i
            break
    lines.insert(insert_at, mod_line + "\n")
    return "".join(lines)


def _insert_env_mode_const(text: str, slug: str, display: str) -> str | None:
    upper = slug.upper()
    const_name = f"MODE_{upper}"
    if re.search(rf"(?m)^pub\s+const\s+{re.escape(const_name)}\s*:", text):
        return None
    lines = text.splitlines(keepends=True)
    mode_consts: list[tuple[int, str]] = []
    for i, line in enumerate(lines):
        m = re.match(r"^pub\s+const\s+(MODE_[A-Z0-9_]+)\s*:", line)
        if not m:
            continue
        name = m.group(1)
        if name in ("MODE_STEAMID", "MODE_PREFIX"):
            continue
        mode_consts.append((i, name))
    if not mode_consts:
        _warn_missing_anchor("crates/core/protocol/src/env.rs", "pub const MODE_* constants")
        return None
    insert_at = mode_consts[-1][0] + 1
    for idx, name in mode_consts:
        if name > const_name:
            insert_at = idx
            while insert_at > 0 and lines[insert_at - 1].lstrip().startswith("///"):
                insert_at -= 1
            break
    entry = f'/// Mode override for {display}.\npub const {const_name}: &str = "PEERPARTY_{const_name}";\n'
    lines.insert(insert_at, entry)
    return "".join(lines)


def _insert_catalog_entries(text: str, slug: str, display: str) -> str | None:
    upper = slug.upper()
    changed = False
    new_text = text
    if f'layer: Some("{slug}")' not in new_text:
        anchor = "    // new_sdk:sdk-entry-end"
        sdk_block = (
            f"    SdkEntry {{\n"
            f'        layer: Some("{slug}"),\n'
            f"        uses_https: true,\n"
            f'        ..sdk("{slug}", "{display}", env::MODE_{upper}, AutoProbe::None)\n'
            f"    }},\n"
        )
        if anchor in new_text:
            new_text = new_text.replace(anchor, sdk_block + anchor, 1)
            changed = True
        else:
            _warn_missing_anchor(
                "crates/core/protocol/src/catalog.rs",
                "// new_sdk:sdk-entry-end",
            )
    if f'service("{slug}",' not in new_text:
        layer_anchor = "    // new_sdk:layer-entry-end"
        layer_block = (
            f"    LayerEntry {{\n"
            f"        on_game_page: false,\n"
            f'        ..service("{slug}", false)\n'
            f"    }},\n"
        )
        if layer_anchor in new_text:
            new_text = new_text.replace(layer_anchor, layer_block + layer_anchor, 1)
            changed = True
        else:
            _warn_missing_anchor(
                "crates/core/protocol/src/catalog.rs",
                "// new_sdk:layer-entry-end",
            )
    return new_text if changed else None


_AGENTS_CRATE_COUNT_PATTERNS = (
    r"(The workspace has )(\d+)( crates\b)",
    r"(Scoped subsystem guides \()(\d+)( crates\b)",
)


def _sync_agents_crate_count(text: str, crate_count: int | None) -> str:
    """Update workspace crate counts in root `AGENTS.md` to `crate_count` (or `+1` if None)."""
    updated = text
    for pattern in _AGENTS_CRATE_COUNT_PATTERNS:
        updated = re.sub(
            pattern,
            lambda cm: (
                f"{cm.group(1)}{crate_count if crate_count is not None else int(cm.group(2)) + 1}{cm.group(3)}"
            ),
            updated,
            count=1,
        )
    return updated


def _insert_agents_guide(
    text: str,
    slug: str,
    *,
    crate_count: int | None = None,
) -> str | None:
    """Update workspace crate counts in root `AGENTS.md`.

    `docs/architecture-map.md` owns the per-crate Local Guide index, so root
    `AGENTS.md` only tracks aggregate crate counts.
    """
    del slug
    if not any(re.search(pattern, text) for pattern in _AGENTS_CRATE_COUNT_PATTERNS):
        _warn_missing_anchor(
            "AGENTS.md",
            "The workspace has N crates / Scoped subsystem guides (N crates)",
        )
        return None
    updated = _sync_agents_crate_count(text, crate_count)
    return updated if updated != text else None


def _insert_linux_hook_test_member(text: str, slug: str) -> str | None:
    """Insert `"hook_<slug>",` into `LINUX_HOOK_TEST_MEMBERS` in `tools/workspace_graph/graph.py`."""
    entry = f"hook_{slug}"
    if f'"{entry}"' in text:
        return None
    m = re.search(
        r"(LINUX_HOOK_TEST_MEMBERS\s*=\s*frozenset\s*\(\s*\{)([^}]*)(\}\s*\))",
        text,
        re.S,
    )
    if not m:
        _warn_missing_anchor(
            "tools/workspace_graph/graph.py",
            "LINUX_HOOK_TEST_MEMBERS = frozenset({...})",
        )
        return None
    body = m.group(2)
    lines = body.splitlines(keepends=True)
    entry_indices = [i for i, line in enumerate(lines) if re.match(r'^\s*"hook_[^"]+",\s*$', line)]
    if not entry_indices:
        _warn_missing_anchor(
            "tools/workspace_graph/graph.py",
            'LINUX_HOOK_TEST_MEMBERS "hook_*", entries',
        )
        return None
    indent = re.match(r"^(\s*)", lines[entry_indices[0]]).group(1)  # type: ignore[union-attr]
    new_line = f'{indent}"{entry}",\n'
    insert_at = entry_indices[-1] + 1
    for i in entry_indices:
        cur = re.search(r'"(hook_[^"]+)"', lines[i])
        if cur and cur.group(1) != "hook_rt" and cur.group(1) > entry:
            insert_at = i
            break
    lines.insert(insert_at, new_line)
    return text[: m.start(2)] + "".join(lines) + text[m.end(2) :]


def _insert_env_vars_doc(text: str, slug: str, display: str) -> str | None:
    """Insert `MODE_<UPPER>` (`PEERPARTY_MODE_<UPPER>`) alphabetically among `MODE_*` rows."""
    upper = slug.upper()
    const_name = f"MODE_{upper}"
    var_name = f"PEERPARTY_{const_name}"
    if f"`{const_name}`" in text:
        return None
    row = f"| `{const_name}` | `{var_name}` | Mode override for {display}. |\n"
    lines = text.splitlines(keepends=True)
    mode_rows: list[tuple[int, str]] = []
    for i, line in enumerate(lines):
        m = re.match(r"^\|\s*`(MODE_[A-Z0-9_]+)`\s*\|", line)
        if not m:
            continue
        name = m.group(1)
        if name in ("MODE_PREFIX", "MODE_STEAMID"):
            continue
        mode_rows.append((i, name))
    if not mode_rows:
        _warn_missing_anchor("docs/env-vars.md", "| `MODE_*` | rows")
        return None
    # Insert at first row whose constant name sorts after `const_name`, else after the last one.
    insert_at = mode_rows[-1][0] + 1
    for idx, name in mode_rows:
        if name > const_name:
            insert_at = idx
            break
    lines.insert(insert_at, row)
    return "".join(lines)


def _update_architecture_map(
    root: pathlib.Path,
    *,
    dry_run: bool,
    cargo_would_change: bool = False,
) -> bool:
    """Regenerate `docs/architecture-map.md` using `tools/workspace_graph` if valid."""
    map_path = root / wg.ARCHITECTURE_MAP_REL
    if dry_run and cargo_would_change and map_path.is_file():
        return True
    if not (root / "Cargo.toml").is_file():
        return False
    try:
        graph = wg.load_workspace(root)
        expected = wg.render_architecture_map(graph)
    except (AssertionError, FileNotFoundError, KeyError, ValueError):
        return False
    actual = (
        map_path.read_text(encoding="utf-8").replace("\r\n", "\n") if map_path.is_file() else None
    )
    if actual == expected:
        return False
    if not dry_run:
        map_path.parent.mkdir(parents=True, exist_ok=True)
        map_path.write_text(expected, encoding="utf-8", newline="\n")
    return True


def _count_workspace_crates(cargo_toml_text: str) -> int | None:
    """Count total workspace crates listed in `Cargo.toml`."""
    m = re.search(r"members\s*=\s*\[([^\]]*)\]", cargo_toml_text)
    if not m:
        return None
    return len(re.findall(r'"([^"]+)"', m.group(1)))


def _count_tier2c_crates(cargo_toml_text: str) -> int | None:
    """Count Tier 2c SDK stand-in crates (`crates/hooks/hook_*`, excluding `hook_rt` and Tier 2b primitives) in `Cargo.toml`."""
    m = re.search(r"members\s*=\s*\[([^\]]*)\]", cargo_toml_text)
    if not m:
        return None
    items = re.findall(r'"([^"]+)"', m.group(1))
    tier2b_set = set(wg.TIER2B_MEMBERS)
    return sum(
        1
        for item in items
        if item.startswith("crates/hooks/hook_")
        and item != "crates/hooks/hook_rt"
        and item.rsplit("/", 1)[-1] not in tier2b_set
    )


def _sync_design_tier2c_count(text: str, actual_count: int) -> str | None:
    """Set `N Tier 2c crates total` in `docs/design.md` to `actual_count` if different."""
    m = re.search(r"(\()(\d+)( Tier 2c crates total\b)", text)
    if not m:
        _warn_missing_anchor("docs/design.md", "(N Tier 2c crates total)")
        return None
    if int(m.group(2)) == actual_count:
        return None
    return text[: m.start()] + f"{m.group(1)}{actual_count}{m.group(3)}" + text[m.end() :]


def _record_backup(
    backups: dict[pathlib.Path, bytes | None],
    path: pathlib.Path,
) -> None:
    if path not in backups:
        backups[path] = path.read_bytes() if path.is_file() else None


def _rollback_changes(
    backups: dict[pathlib.Path, bytes | None],
    created_dirs: list[pathlib.Path],
) -> None:
    for path, content in reversed(list(backups.items())):
        if content is None:
            path.unlink(missing_ok=True)
        else:
            path.write_bytes(content)
    for d in reversed(created_dirs):
        try:
            d.rmdir()
        except OSError:
            pass


def _mkdir_tracked(directory: pathlib.Path, created_dirs: list[pathlib.Path]) -> None:
    missing: list[pathlib.Path] = []
    cur = directory
    while not cur.exists():
        missing.append(cur)
        parent = cur.parent
        if parent == cur:
            break
        cur = parent
    for d in reversed(missing):
        d.mkdir(exist_ok=True)
        created_dirs.append(d)


def wire_workspace(
    root: pathlib.Path,
    slug: str,
    display: str,
    *,
    dry_run: bool = False,
    no_linux_test: bool = False,
    warnings: list[str] | None = None,
    backups: dict[pathlib.Path, bytes | None] | None = None,
    created_dirs: list[pathlib.Path] | None = None,
) -> list[str]:
    """Apply deterministic, idempotent mechanical wiring edits for `hook_<slug>`.

    Transactional: snapshots original contents of modified files and tracks newly
    created files/directories, rolling back on any exception (unless the caller
    passes a shared `backups`/`created_dirs` transaction context).

    Returns the list of repo-relative files updated (or that would be updated with `dry_run`).
    """
    valid_slug = validate_slug(slug)
    label = validate_display(display)
    member = f"crates/hooks/hook_{valid_slug}"
    token = _WARN_COLLECTOR.set(warnings) if warnings is not None else None
    owns_tx = backups is None and created_dirs is None
    tx_backups: dict[pathlib.Path, bytes | None] = {} if backups is None else backups
    tx_dirs: list[pathlib.Path] = [] if created_dirs is None else created_dirs
    try:
        cargo_path = root / "Cargo.toml"
        projected_cargo_text: str | None = None
        if cargo_path.is_file():
            projected_cargo_text = cargo_path.read_text(encoding="utf-8")
            projected = _insert_sorted_hook_member(projected_cargo_text, member)
            if projected is not None:
                projected_cargo_text = projected
        workspace_crate_count = (
            _count_workspace_crates(projected_cargo_text)
            if projected_cargo_text is not None
            else None
        )
        shim_exists = (root / "crates" / "hooks" / "hook" / "src" / f"{valid_slug}.rs").is_file()
        plan: list[tuple[str, object]] = [
            ("Cargo.toml", lambda t: _insert_sorted_hook_member(t, member)),
            ("crates/hooks/hook/Cargo.toml", lambda t: _insert_hook_cargo_dep(t, valid_slug)),
        ]
        if shim_exists:
            plan.append(
                ("crates/hooks/hook/src/lib.rs", lambda t: _insert_hook_lib_mod(t, valid_slug))
            )
        plan.extend(
            [
                (
                    "crates/core/protocol/src/env.rs",
                    lambda t: _insert_env_mode_const(t, valid_slug, label),
                ),
                (
                    "crates/core/protocol/src/catalog.rs",
                    lambda t: _insert_catalog_entries(t, valid_slug, label),
                ),
            ]
        )
        if not no_linux_test:
            plan.append(
                (
                    "tools/workspace_graph/graph.py",
                    lambda t: _insert_linux_hook_test_member(t, valid_slug),
                )
            )
        plan.extend(
            [
                ("docs/env-vars.md", lambda t: _insert_env_vars_doc(t, valid_slug, label)),
                (
                    "AGENTS.md",
                    lambda t: _insert_agents_guide(
                        t, valid_slug, crate_count=workspace_crate_count
                    ),
                ),
            ]
        )
        wired: list[str] = []
        for rel, transform in plan:
            path = root / rel
            if not path.is_file():
                _warn_missing_anchor(rel, "target file missing")
                continue
            orig = path.read_text(encoding="utf-8")
            updated = transform(orig)  # type: ignore[operator]
            if updated is not None and updated != orig:
                if not dry_run:
                    _record_backup(tx_backups, path)
                    path.write_text(updated, encoding="utf-8", newline="\n")
                wired.append(rel)
        design_path = root / "docs" / "design.md"
        if projected_cargo_text is not None and design_path.is_file():
            actual_count = _count_tier2c_crates(projected_cargo_text)
            if actual_count is not None:
                orig = design_path.read_text(encoding="utf-8")
                updated = _sync_design_tier2c_count(orig, actual_count)
                if updated is not None and updated != orig:
                    if not dry_run:
                        _record_backup(tx_backups, design_path)
                        design_path.write_text(updated, encoding="utf-8", newline="\n")
                    wired.append("docs/design.md")
        map_path = root / wg.ARCHITECTURE_MAP_REL
        map_had_backup = map_path in tx_backups
        if not dry_run:
            _record_backup(tx_backups, map_path)
            if not map_path.parent.exists():
                _mkdir_tracked(map_path.parent, tx_dirs)
        if _update_architecture_map(
            root,
            dry_run=dry_run,
            cargo_would_change="Cargo.toml" in wired,
        ):
            wired.append("docs/architecture-map.md")
        elif not dry_run and not map_had_backup:
            # Drop unused backup entry if architecture map was untouched.
            tx_backups.pop(map_path, None)
        return wired
    except BaseException:
        if not dry_run and owns_tx:
            _rollback_changes(tx_backups, tx_dirs)
        raise
    finally:
        if token is not None:
            _WARN_COLLECTOR.reset(token)


def scaffold(
    root: pathlib.Path,
    slug: str,
    display: str,
    *,
    dry_run: bool = False,
    force: bool = False,
    backups: dict[pathlib.Path, bytes | None] | None = None,
    created_dirs: list[pathlib.Path] | None = None,
) -> list[pathlib.Path]:
    """Generate the crate files under `root` (or preview them if `dry_run`).

    Transactional: snapshots original contents of overwritten files and tracks newly
    created files/directories, rolling back on any exception (unless the caller
    passes a shared `backups`/`created_dirs` transaction context).
    """
    valid_slug = validate_slug(slug)
    label = validate_display(display)
    files = render_files(valid_slug, label)
    targets = [root / rel for rel in files]

    if not force:
        existing = [p for p in targets if p.exists()]
        if existing:
            joined = ", ".join(p.relative_to(root).as_posix() for p in existing)
            raise FileExistsError(
                f"refusing to overwrite existing files (pass --force to override): {joined}"
            )

    if not dry_run:
        owns_tx = backups is None and created_dirs is None
        tx_backups: dict[pathlib.Path, bytes | None] = {} if backups is None else backups
        tx_dirs: list[pathlib.Path] = [] if created_dirs is None else created_dirs
        try:
            for rel, content in files.items():
                path = root / rel
                _record_backup(tx_backups, path)
                _mkdir_tracked(path.parent, tx_dirs)
                path.write_text(content, encoding="utf-8", newline="\n")
        except BaseException:
            if owns_tx:
                _rollback_changes(tx_backups, tx_dirs)
            raise

    return targets


class _JsonAwareArgumentParser(argparse.ArgumentParser):
    """ArgumentParser that emits `ErrorResult` JSON to stdout when `--json` is set."""

    def __init__(self, *args: object, as_json: bool = False, **kwargs: object) -> None:
        super().__init__(*args, **kwargs)  # type: ignore[arg-type]
        self._as_json = as_json

    def error(self, message: str) -> NoReturn:
        if self._as_json:
            print(json.dumps({"error": message}))
            raise SystemExit(2)
        super().error(message)


def build_parser(*, as_json: bool = False) -> argparse.ArgumentParser:
    parser = _JsonAwareArgumentParser(
        description="Scaffold a new #![forbid(unsafe_code)] BaaS hook crate in PeerParty.",
        as_json=as_json,
    )
    parser.add_argument(
        "--name",
        required=True,
        help="Lowercase SDK slug without 'hook_' prefix (e.g. 'colyseus').",
    )
    parser.add_argument(
        "--display",
        required=True,
        help='Human-readable SDK display name (e.g. "Colyseus").',
    )
    parser.add_argument(
        "--root",
        type=pathlib.Path,
        default=ROOT_DEFAULT,
        help="Repository root directory (defaults to parent of tools/).",
    )
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="Print files that would be created and the wiring checklist without writing.",
    )
    parser.add_argument(
        "--force",
        action="store_true",
        help="Allow overwriting existing files in hook_<slug>/.",
    )
    parser.add_argument(
        "--json",
        action="store_true",
        dest="as_json",
        help="Emit JSON output with created_files and checklist.",
    )
    parser.add_argument(
        "--wire",
        action="store_true",
        help=(
            "Apply deterministic mechanical wiring edits (Cargo.toml, hook/Cargo.toml, "
            "hook/src/lib.rs, protocol/src/env.rs, protocol/src/catalog.rs, "
            "tools/workspace_graph/graph.py, docs/env-vars.md, AGENTS.md, docs/design.md, "
            "and docs/architecture-map.md) "
            "and print only the remaining domain-specific steps."
        ),
    )
    parser.add_argument(
        "--no-linux-test",
        action="store_true",
        help=(
            "Skip adding hook_<slug> to LINUX_HOOK_TEST_MEMBERS in "
            "tools/workspace_graph/graph.py (for Windows-only or unsafe crates)."
        ),
    )
    return parser


def _docs_already_in_sync(root: pathlib.Path, slug: str, *, dry_run: bool) -> set[str]:
    """Return doc/graph paths managed by `--wire` that already match the workspace state."""
    in_sync: set[str] = set()
    graph_path = root / "tools" / "workspace_graph" / "graph.py"
    if graph_path.is_file() and f'"hook_{slug}"' in graph_path.read_text(encoding="utf-8"):
        in_sync.add("tools/workspace_graph/graph.py")
    env_doc_path = root / "docs" / "env-vars.md"
    if env_doc_path.is_file() and f"`MODE_{slug.upper()}`" in env_doc_path.read_text(
        encoding="utf-8"
    ):
        in_sync.add("docs/env-vars.md")
    cargo_path = root / "Cargo.toml"
    cargo_text = cargo_path.read_text(encoding="utf-8") if cargo_path.is_file() else None
    if cargo_text is not None and dry_run:
        projected = _insert_sorted_hook_member(cargo_text, f"crates/hooks/hook_{slug}")
        if projected is not None:
            cargo_text = projected
    agents_path = root / "AGENTS.md"
    if agents_path.is_file():
        agents_text = agents_path.read_text(encoding="utf-8")
        ws_count = _count_workspace_crates(cargo_text) if cargo_text is not None else None
        if ws_count is not None:
            m_ws = re.search(r"The workspace has (\d+) crates\b", agents_text)
            m_sc = re.search(r"Scoped subsystem guides \((\d+) crates\b", agents_text)
            if (m_ws or m_sc) and (
                (m_ws is None or int(m_ws.group(1)) == ws_count)
                and (m_sc is None or int(m_sc.group(1)) == ws_count)
            ):
                in_sync.add("AGENTS.md")
    design_path = root / "docs" / "design.md"
    if cargo_text is not None and design_path.is_file():
        actual_count = _count_tier2c_crates(cargo_text)
        if actual_count is not None:
            design_text = design_path.read_text(encoding="utf-8")
            m = re.search(r"\((\d+) Tier 2c crates total\b", design_text)
            if m and int(m.group(1)) == actual_count:
                in_sync.add("docs/design.md")
    if not dry_run:
        map_path = root / wg.ARCHITECTURE_MAP_REL
        if cargo_path.is_file() and map_path.is_file():
            try:
                expected = wg.render_architecture_map(wg.load_workspace(root))
            except (AssertionError, FileNotFoundError, KeyError, ValueError):
                expected = None
            if expected is not None:
                actual = map_path.read_text(encoding="utf-8").replace("\r\n", "\n")
                if actual == expected:
                    in_sync.add("docs/architecture-map.md")
    return in_sync


def _argv_requests_json(raw_argv: list[str]) -> bool:
    """Detect `--json` before `--` while skipping values consumed by known options."""
    value_flags = frozenset({"--name", "--display", "--root"})
    skip_next = False
    for tok in raw_argv:
        if skip_next:
            skip_next = False
            continue
        if tok == "--":
            return False
        if tok in value_flags:
            skip_next = True
            continue
        if tok == "--json":
            return True
    return False


def main(argv: list[str] | None = None) -> int:
    raw_argv = sys.argv[1:] if argv is None else argv
    args = build_parser(as_json=_argv_requests_json(raw_argv)).parse_args(argv)
    warnings: list[str] = []
    backups: dict[pathlib.Path, bytes | None] = {}
    created_dirs: list[pathlib.Path] = []
    try:
        slug = validate_slug(args.name)
        display = validate_display(args.display)
        root = args.root.resolve()
        targets = scaffold(
            root,
            slug,
            display,
            dry_run=args.dry_run,
            force=args.force,
            backups=backups,
            created_dirs=created_dirs,
        )
        wired = (
            wire_workspace(
                root,
                slug,
                display,
                dry_run=args.dry_run,
                no_linux_test=args.no_linux_test,
                warnings=warnings if args.as_json else None,
                backups=backups,
                created_dirs=created_dirs,
            )
            if args.wire
            else []
        )
    except (ValueError, FileExistsError, OSError) as exc:
        if not args.dry_run:
            _rollback_changes(backups, created_dirs)
        if args.as_json:
            print(json.dumps({"error": str(exc)}))
        else:
            print(f"error: {exc}", file=sys.stderr)
        return 2
    except BaseException:
        if not args.dry_run:
            _rollback_changes(backups, created_dirs)
        raise

    in_sync = _docs_already_in_sync(root, slug, dry_run=args.dry_run) if args.wire else None
    checklist = (
        format_remaining_checklist(
            slug, display, wired, in_sync=in_sync, no_linux_test=args.no_linux_test
        )
        if args.wire
        else format_checklist(slug, display)
    )
    if args.as_json:
        payload: dict[str, object] = {
            "created_files": [path.relative_to(root).as_posix() for path in targets],
            "checklist": checklist.strip(),
        }
        if args.wire:
            payload["wired_files"] = wired
            payload["requires_manual_steps"] = True
        if warnings:
            payload["warnings"] = warnings
        print(json.dumps(payload, indent=2))
        return 0

    verb = "Would create" if args.dry_run else "Created"
    for path in targets:
        print(f"{verb}: {path.relative_to(root).as_posix()}")
    if args.wire:
        wire_verb = "Would wire" if args.dry_run else "Wired"
        for rel in wired:
            print(f"{wire_verb}: {rel}")
    print(checklist)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
