"""Bidirectional CLI doc parity checks for `docs/usage/cli.md`."""

from __future__ import annotations

import pathlib
import re

_MODE_CONST_RE = re.compile(
    r'(?m)^\s*pub\s+const\s+MODE_[A-Z0-9_]+\s*:\s*&str\s*=\s*"PEERPARTY_MODE_([A-Z0-9_]+)"\s*;'
)
_LAYERS_BLOCK_RE = re.compile(
    r"pub\s+const\s+LAYERS\s*:\s*&\[LayerEntry\]\s*=\s*&\[(.*?)^\];", re.S | re.M
)
_LAYER_ID_RE = re.compile(r'(?:\b(?:service|general)\s*\(\s*|\bid\s*:\s*)"([a-z0-9_]+)"')
_KNOWN_FLAGS_BLOCK_RE = re.compile(
    r"pub\(crate\)\s+const\s+KNOWN_FLAGS\s*:\s*&\[\(&str,\s*bool\)\]\s*=\s*&\[(.*?)^\];",
    re.S | re.M,
)
_KNOWN_FLAG_ENTRY_RE = re.compile(r'\(\s*"(-+[^"]+)"\s*,\s*(true|false)\s*\)')
_APPLY_SET_FN_RE = re.compile(
    r"pub\s+fn\s+apply_set\s*\([^)]*\)\s*->\s*Result<\(\),\s*String>\s*\{(.*?)^\}",
    re.S | re.M,
)
_APPLY_SET_ARM_RE = re.compile(r'^ {8}((?:"[a-z0-9_]+"(?:\s*\|\s*"[a-z0-9_]+")*))\s*=>', re.M)
_APPLY_SET_KEY_RE = re.compile(r'"([a-z0-9_]+)"')
_SET_TABLE_KEY_RE = re.compile(r"`([a-z0-9_]+(?:\.<[^>]+>)?)`")
_SYNOPSIS_FLAG_RE = re.compile(r"(?<![A-Za-z0-9_-])(--[a-z][a-z0-9-]*|-[A-Za-z])(?![A-Za-z0-9_-])")
_DYNAMIC_SET_KEYS = frozenset(
    {
        "player_name.<N>",
        "name.<N>",
        "mode.<service>",
        "network",
        "solo_compositor",
        "screen.<method>",
    }
)


def _extract_set_table_keys(doc_text: str) -> tuple[set[str], dict[str, str]]:
    """Extract documented `--set` table keys and row texts from `docs/usage/cli.md`."""
    lines = doc_text.splitlines()
    hdr = "| `--set` key |"
    start = next((i + 1 for i, ln in enumerate(lines) if ln.strip().startswith(hdr)), None)
    if start is None:
        return set(), {}
    keys: set[str] = set()
    rows: dict[str, str] = {}
    for line in lines[start:]:
        s = line.strip()
        if not s.startswith("|"):
            break
        if s.startswith(("|---", "| ---")):
            continue
        cells = [c.strip() for c in re.split(r"(?<!\\)\|", s.strip("|"))]
        for key in _SET_TABLE_KEY_RE.findall(cells[0]):
            keys.add(key)
            rows[key] = cells[1] if len(cells) > 1 else ""
    return keys, rows


def _extract_bullet_section(doc_text: str, prefix: str) -> str:
    """Return the full text of the Markdown bullet item starting with `prefix`."""
    lines = doc_text.splitlines()
    start = next((i for i, ln in enumerate(lines) if ln.startswith(prefix)), None)
    if start is None:
        return ""
    collected = [lines[start]]
    for line in lines[start + 1 :]:
        if line.startswith(("- ", "#", "```")):
            break
        collected.append(line)
    return "\n".join(collected)


def _extract_first_fenced_block(doc_text: str) -> str:
    """Return the contents of the first fenced code block in a Markdown document."""
    from .doc_checks import _step_md_fence

    lines = doc_text.splitlines()
    start: int | None = None
    fence_char: str | None = None
    fence_len = 0
    collected: list[str] = []
    for i, line in enumerate(lines):
        new_char, new_len, skip = _step_md_fence(line, fence_char, fence_len)
        if skip and new_char is not None and fence_char is None:
            start = i
        elif skip and new_char is None and fence_char is not None:
            break
        elif start is not None and fence_char is not None:
            collected.append(line)
        fence_char, fence_len = new_char, new_len
    return "\n".join(collected)


def _extract_backtick_values(row_text: str) -> set[str]:
    """Extract lowercase pipe/code values such as `auto|window|ingame` from a table cell."""
    values: set[str] = set()
    for span in re.findall(r"`([^`]+)`", row_text):
        cleaned = span.replace("\\|", "|")
        for part in cleaned.split("|"):
            tok = part.strip().lower()
            if tok and re.fullmatch(r"[a-z0-9_]+", tok):
                values.add(tok)
    return values


def _extract_draw_modes_from_apply_set(body: str) -> set[str]:
    """Extract accepted `draw` values from the `"draw" =>` arm in `child_env.rs::apply_set`."""
    dm = re.search(r'"draw"\s*=>\s*\{(.*?)^ {8}\}', body, re.S | re.M)
    if not dm:
        return set()
    arm_text = dm.group(1)
    mm = re.search(r"match\s+\w+\.as_str\(\)\s*\{([^}]*)\}", arm_text, re.S)
    if not mm:
        return set()
    modes: set[str] = set()
    for pat in re.findall(
        r'^ {16}((?:"[a-z0-9_]+"(?:\s*\|\s*"[a-z0-9_]+")*))\s*=>', mm.group(1), re.M
    ):
        modes.update(_APPLY_SET_KEY_RE.findall(pat))
    return modes


def check_cli_doc_parity(root: pathlib.Path) -> list[str]:
    """Verify `docs/usage/cli.md` stays bidirectionally synced with `env.rs`, `catalog.rs`, `cli.rs`, and `child_env.rs`."""
    cli_doc = root / "docs" / "usage" / "cli.md"
    if not cli_doc.is_file():
        return []
    doc_text = cli_doc.read_text(encoding="utf-8")
    errors: list[str] = []

    env_rs = root / "crates" / "core" / "protocol" / "src" / "env.rs"
    if env_rs.is_file():
        mode_services = _MODE_CONST_RE.findall(env_rs.read_text(encoding="utf-8"))
        mode_set = set(mode_services)
        mode_section = _extract_bullet_section(doc_text, "- `PEERPARTY_MODE_<SERVICE>")
        doc_modes = {tok for tok in re.findall(r"`([A-Z0-9_]+)`", mode_section) if tok != "SERVICE"}
        missing_modes = sorted(s for s in mode_services if s not in doc_modes)
        if missing_modes:
            errors.append(
                "docs/usage/cli.md: missing PEERPARTY_MODE_<SERVICE> entries vs env.rs: "
                + ", ".join(missing_modes)
            )
        stale_modes = sorted(s for s in doc_modes if s not in mode_set)
        if stale_modes:
            errors.append(
                "docs/usage/cli.md: stale PEERPARTY_MODE_<SERVICE> entries not in env.rs: "
                + ", ".join(stale_modes)
            )

    catalog_rs = root / "crates" / "core" / "protocol" / "src" / "catalog.rs"
    if catalog_rs.is_file():
        lm = _LAYERS_BLOCK_RE.search(catalog_rs.read_text(encoding="utf-8"))
        if lm:
            layer_ids = _LAYER_ID_RE.findall(lm.group(1))
            layer_set = set(layer_ids)
            skip_section = _extract_bullet_section(doc_text, "- `PEERPARTY_SKIP=")
            doc_layers = {
                tok for tok in re.findall(r"`([a-z0-9_]+)`", skip_section) if tok != "layer"
            }
            missing_layers = sorted(lid for lid in layer_ids if lid not in doc_layers)
            if missing_layers:
                errors.append(
                    "docs/usage/cli.md: missing PEERPARTY_SKIP layer IDs vs catalog.rs::LAYERS: "
                    + ", ".join(missing_layers)
                )
            stale_layers = sorted(lid for lid in doc_layers if lid not in layer_set)
            if stale_layers:
                errors.append(
                    "docs/usage/cli.md: stale PEERPARTY_SKIP layer IDs not in catalog.rs::LAYERS: "
                    + ", ".join(stale_layers)
                )

    cli_rs = root / "crates" / "app" / "app" / "src" / "cli.rs"
    if cli_rs.is_file():
        km = _KNOWN_FLAGS_BLOCK_RE.search(cli_rs.read_text(encoding="utf-8"))
        if km:
            entries = _KNOWN_FLAG_ENTRY_RE.findall(km.group(1))
            known_documented = {flag for flag, documented in entries if documented == "true"}
            known_all = {flag for flag, _ in entries}
            missing_flags = [
                flag
                for flag in known_documented
                if not re.search(rf"(?<![A-Za-z0-9_-]){re.escape(flag)}(?![A-Za-z0-9_-])", doc_text)
            ]
            if missing_flags:
                errors.append(
                    "docs/usage/cli.md: missing CLI flags vs cli.rs::KNOWN_FLAGS: "
                    + ", ".join(sorted(missing_flags))
                )
            synopsis = _extract_first_fenced_block(doc_text)
            if synopsis:
                doc_synopsis_flags = set(_SYNOPSIS_FLAG_RE.findall(synopsis))
                stale_flags = sorted(f for f in doc_synopsis_flags if f not in known_all)
                if stale_flags:
                    errors.append(
                        "docs/usage/cli.md: stale CLI flags in synopsis not in cli.rs::KNOWN_FLAGS: "
                        + ", ".join(stale_flags)
                    )

    child_env_rs = root / "crates" / "app" / "app" / "src" / "launch" / "child_env.rs"
    if child_env_rs.is_file():
        child_text = child_env_rs.read_text(encoding="utf-8")
        am = _APPLY_SET_FN_RE.search(child_text)
        if am:
            body = am.group(1)
            code_set_keys: set[str] = set()
            for arm in _APPLY_SET_ARM_RE.findall(body):
                code_set_keys.update(_APPLY_SET_KEY_RE.findall(arm))
            doc_set_keys, doc_set_rows = _extract_set_table_keys(doc_text)
            missing_set_keys = sorted(k for k in code_set_keys if k not in doc_set_keys)
            if missing_set_keys:
                errors.append(
                    "docs/usage/cli.md: missing --set keys vs child_env.rs::apply_set: "
                    + ", ".join(missing_set_keys)
                )
            allowed_doc_keys = code_set_keys | _DYNAMIC_SET_KEYS
            stale_set_keys = sorted(k for k in doc_set_keys if k not in allowed_doc_keys)
            if stale_set_keys:
                errors.append(
                    "docs/usage/cli.md: stale --set keys not in child_env.rs::apply_set: "
                    + ", ".join(stale_set_keys)
                )
            code_draw_modes = _extract_draw_modes_from_apply_set(body)
            if code_draw_modes:
                draw_row = doc_set_rows.get("draw", "")
                if not draw_row:
                    errors.append(
                        "docs/usage/cli.md: missing --set `draw` row vs child_env.rs::apply_set"
                    )
                else:
                    doc_draw_modes = _extract_backtick_values(draw_row)
                    missing_draw = sorted(code_draw_modes - doc_draw_modes)
                    stale_draw = sorted(doc_draw_modes - code_draw_modes)
                    if missing_draw:
                        errors.append(
                            "docs/usage/cli.md: --set `draw` row missing values vs "
                            "child_env.rs::apply_set: " + ", ".join(missing_draw)
                        )
                    if stale_draw:
                        errors.append(
                            "docs/usage/cli.md: --set `draw` row has stale values not in "
                            "child_env.rs::apply_set: " + ", ".join(stale_draw)
                        )
            if 'strip_prefix("mode.")' in body:
                mode_row = doc_set_rows.get("mode.<service>", "")
                if not mode_row:
                    errors.append(
                        "docs/usage/cli.md: missing --set `mode.<service>` row vs child_env.rs::apply_set"
                    )
                else:
                    expected_modes = [m for m in ("lan", "official", "online", "auto") if m in body]
                    missing_mode_vals = [m for m in expected_modes if m not in mode_row]
                    if missing_mode_vals:
                        errors.append(
                            "docs/usage/cli.md: --set `mode.<service>` row missing values vs "
                            "child_env.rs::apply_set: " + ", ".join(missing_mode_vals)
                        )

    return errors
