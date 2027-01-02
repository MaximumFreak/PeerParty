"""CI policy checks: action SHA pinning, signing steps, and fuzz/deny parity."""

from __future__ import annotations

import pathlib
import re
import shlex
import tomllib

_ACTION_SHA_PIN_RE = re.compile(r"^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+(?:/[^\s@]+)?@[0-9a-fA-F]{40}$")
_DOCKERFILE_FROM_RE = re.compile(
    r"^\s*FROM\s+(?:--[^\s]+\s+)*(\S+)(?:\s+AS\s+(\S+))?",
    re.IGNORECASE,
)
_IMAGE_SHA256_PIN_RE = re.compile(r"@sha256:[0-9a-f]{64}$")
_APPROVED_IMAGE_EXPR_RE = re.compile(
    r"^\$\{\{\s*(?:matrix|env|inputs|needs|vars)\.[A-Za-z0-9_.-]+\s*\}\}$"
)
_YAML_KEY_VAL_RE = re.compile(r"^([A-Za-z0-9_.-]+):(?:\s+(.*))?$")
_YAML_BLOCK_SCALAR_RE = re.compile(r"^[|>][+-]?\d*(?:\s+#.*)?$")
_YAML_ANCHOR_RE = re.compile(r"^&([A-Za-z0-9_.-]+)\s*(.*)$")
_YAML_ALIAS_RE = re.compile(r"^\*([A-Za-z0-9_.-]+)$")
_STEP_NAME_RE = re.compile(r"^(\s*)-\s+name:\s*(.+)$")
_STEP_USES_RE = re.compile(r"^\s*(?:-\s+)?uses:\s*([^\s#]+)")
_SIGN_WORD_RE = re.compile(r"\bsign\b", re.IGNORECASE)
_COSIGN_RE = re.compile(r"\bcosign\b", re.IGNORECASE)
_SIGNING_TOOL_RE = re.compile(
    r"\b(?:cosign\s+sign(?:-blob)?|signtool|attest-build-provenance)\b",
    re.IGNORECASE,
)
_CONTINUE_ON_ERROR_TRUE_RE = re.compile(r"^\s*continue-on-error:\s*true\b", re.IGNORECASE)
_LOCAL_ACTION_USES_RE = re.compile(r"^\./\.github/actions/([^/\s@]+)")


def _strip_yaml_comment(raw: str) -> str:
    """Strip an unquoted trailing `# comment` from a YAML line fragment."""
    in_single = False
    in_double = False
    escaped = False
    for idx, ch in enumerate(raw):
        if escaped:
            escaped = False
            continue
        if in_double and ch == "\\":
            escaped = True
            continue
        if ch == "'" and not in_double:
            in_single = not in_single
        elif ch == '"' and not in_single:
            in_double = not in_double
        elif ch == "#" and not in_single and not in_double:
            if idx == 0 or raw[idx - 1].isspace():
                return raw[:idx].rstrip()
    return raw.rstrip()


def _unquote_yaml_scalar(val: str) -> str:
    """Remove matching surrounding single or double YAML quotes from a scalar."""
    s = val.strip()
    if len(s) >= 2 and ((s[0] == '"' and s[-1] == '"') or (s[0] == "'" and s[-1] == "'")):
        return s[1:-1]
    return s


def _iter_yaml_nodes(text: str) -> list[tuple[int, int, str]]:
    """Yield `(line_no, indent, content)` skipping comments, blanks, and block scalar bodies."""
    nodes: list[tuple[int, int, str]] = []
    block_indent: int | None = None
    for ln, raw in enumerate(text.splitlines(), 1):
        if block_indent is not None:
            stripped = raw.lstrip()
            if not stripped:
                continue
            indent = len(raw) - len(stripped)
            if indent > block_indent:
                continue
            block_indent = None
        stripped = raw.lstrip()
        if not stripped or stripped.startswith("#"):
            continue
        indent = len(raw) - len(stripped)
        content = _strip_yaml_comment(stripped)
        if not content:
            continue
        nodes.append((ln, indent, content))
        # Detect block scalar starters (`key: |`, `key: >-`, `- |`, etc.).
        if content in ("|", "|-", "|+", ">", ">-", ">+"):
            block_indent = indent
            continue
        after_colon = content.split(":", 1)[1].strip() if ":" in content else ""
        if after_colon and _YAML_BLOCK_SCALAR_RE.match(after_colon):
            block_indent = indent
    return nodes


def _resolve_yaml_scalar(
    val: str,
    nodes: list[tuple[int, int, str]],
    idx: int,
    indent: int,
    anchors: dict[str, str],
) -> tuple[str, int]:
    """Resolve a scalar value, handling anchors, aliases, and indented multiline continuations."""
    raw = val.strip()
    anchor_name: str | None = None
    am = _YAML_ANCHOR_RE.match(raw)
    if am:
        anchor_name = am.group(1)
        raw = am.group(2).strip()
    if not raw and idx + 1 < len(nodes) and nodes[idx + 1][1] > indent:
        nxt_content = nodes[idx + 1][2]
        if not _YAML_KEY_VAL_RE.match(nxt_content) and not nxt_content.startswith("- "):
            raw = nxt_content.strip()
            idx += 1
    scalar = _unquote_yaml_scalar(raw)
    alm = _YAML_ALIAS_RE.match(scalar)
    if alm and alm.group(1) in anchors:
        scalar = anchors[alm.group(1)]
    if anchor_name is not None:
        anchors[anchor_name] = scalar
    return scalar, idx


_FUZZ_DENY_SECTIONS = ("graph", "advisories", "sources")
_FUZZ_DENY_EXTRA_LICENSES = frozenset({"NCSA"})
_FUZZ_DENY_EXTRA_BAN_SKIPS = frozenset(
    {
        "windows-link@0.2.1",
        "windows-sys@0.61.2",
    }
)


def _check_dockerfile_from_pinning(root: pathlib.Path) -> list[str]:
    """Assert every Dockerfile `FROM` base image is pinned to a `@sha256:<64-hex>` digest."""
    dockerfiles: list[pathlib.Path] = []
    ci_dir = root / ".github" / "ci"
    if ci_dir.is_dir():
        dockerfiles.extend(sorted(p for p in ci_dir.glob("Dockerfile*") if p.is_file()))
    devcontainer_df = root / ".devcontainer" / "Dockerfile"
    if devcontainer_df.is_file():
        dockerfiles.append(devcontainer_df)

    errors: list[str] = []
    for path in dockerfiles:
        rel = path.relative_to(root).as_posix()
        stage_aliases: set[str] = set()
        for ln, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
            if line.lstrip().startswith("#"):
                continue
            m = _DOCKERFILE_FROM_RE.match(line)
            if not m:
                continue
            image = m.group(1)
            alias = m.group(2)
            if image.lower() != "scratch" and image.lower() not in stage_aliases:
                if not _IMAGE_SHA256_PIN_RE.search(image):
                    errors.append(
                        f"{rel}:{ln} FROM image `{image}` is missing a pinned "
                        "@sha256:<64-hex> digest"
                    )
            if alias:
                stage_aliases.add(alias.lower())
    return errors


def _is_approved_image_ref(image: str) -> bool:
    """Return True when `image` pins `@sha256:<64-hex>` or uses an approved expression."""
    if _APPROVED_IMAGE_EXPR_RE.match(image):
        return True
    return bool(_IMAGE_SHA256_PIN_RE.search(image))


def _check_workflow_container_pinning(root: pathlib.Path) -> list[str]:
    """Assert workflow `container:` and `services:` images pin `@sha256:<64-hex>`."""
    workflows_dir = root / ".github" / "workflows"
    if not workflows_dir.is_dir():
        return []

    errors: list[str] = []
    for path in sorted(workflows_dir.glob("*.yml")):
        rel = path.relative_to(root).as_posix()
        nodes = _iter_yaml_nodes(path.read_text(encoding="utf-8"))
        anchors: dict[str, str] = {}
        section_indent: int | None = None
        section_kind: str | None = None
        idx = 0
        while idx < len(nodes):
            ln, indent, content = nodes[idx]
            if section_indent is not None and indent <= section_indent:
                section_indent = None
                section_kind = None
            kv = _YAML_KEY_VAL_RE.match(content)
            if kv:
                key, rest = kv.group(1), kv.group(2) or ""
                if key in ("container", "services"):
                    if key == "container" and rest:
                        image, idx = _resolve_yaml_scalar(rest, nodes, idx, indent, anchors)
                        if not _is_approved_image_ref(image):
                            errors.append(
                                f"{rel}:{ln} container image `{image}` is missing a pinned "
                                "@sha256:<64-hex> digest"
                            )
                    elif key == "container" and not rest:
                        if idx + 1 < len(nodes) and nodes[idx + 1][1] > indent:
                            nxt = nodes[idx + 1][2]
                            if not _YAML_KEY_VAL_RE.match(nxt) and not nxt.startswith("- "):
                                image, idx = _resolve_yaml_scalar("", nodes, idx, indent, anchors)
                                if not _is_approved_image_ref(image):
                                    errors.append(
                                        f"{rel}:{ln} container image `{image}` is missing a "
                                        "pinned @sha256:<64-hex> digest"
                                    )
                            else:
                                section_indent = indent
                                section_kind = key
                        else:
                            section_indent = indent
                            section_kind = key
                    elif key == "services" and not rest:
                        section_indent = indent
                        section_kind = key
                    idx += 1
                    continue
                if section_indent is not None and section_kind is not None and key == "image":
                    image, idx = _resolve_yaml_scalar(rest, nodes, idx, indent, anchors)
                    if not _is_approved_image_ref(image):
                        errors.append(
                            f"{rel}:{ln} {section_kind} image `{image}` is missing a pinned "
                            "@sha256:<64-hex> digest"
                        )
                    idx += 1
                    continue
                if rest and _YAML_ANCHOR_RE.match(rest):
                    _, idx = _resolve_yaml_scalar(rest, nodes, idx, indent, anchors)
            idx += 1
    return errors


def check_action_sha_pinning(root: pathlib.Path) -> list[str]:
    """Assert every `uses:` is pinned to a 40-hex SHA and images pin `@sha256:`."""
    scan_files: list[pathlib.Path] = []
    workflows_dir = root / ".github" / "workflows"
    if workflows_dir.is_dir():
        scan_files.extend(sorted(workflows_dir.glob("*.yml")))
    actions_dir = root / ".github" / "actions"
    if actions_dir.is_dir():
        scan_files.extend(sorted(actions_dir.glob("*/action.yml")))

    errors: list[str] = []
    for path in scan_files:
        rel = path.relative_to(root).as_posix()
        nodes = _iter_yaml_nodes(path.read_text(encoding="utf-8"))
        anchors: dict[str, str] = {}
        idx = 0
        while idx < len(nodes):
            ln, indent, content = nodes[idx]
            target_part = content[2:].lstrip() if content.startswith("- ") else content
            effective_indent = indent + 2 if content.startswith("- ") else indent
            kv = _YAML_KEY_VAL_RE.match(target_part)
            if kv:
                key, rest = kv.group(1), kv.group(2) or ""
                if key == "uses":
                    target, idx = _resolve_yaml_scalar(rest, nodes, idx, effective_indent, anchors)
                    if not target.startswith("./.github/actions/") and not _ACTION_SHA_PIN_RE.match(
                        target
                    ):
                        errors.append(
                            f"{rel}:{ln} uses unpinned action `{target}` "
                            "(expected ./.github/actions/... or <owner>/<repo>@<40-hex-sha>)"
                        )
                    idx += 1
                    continue
                if rest and _YAML_ANCHOR_RE.match(rest):
                    _, idx = _resolve_yaml_scalar(rest, nodes, idx, effective_indent, anchors)
            idx += 1
    errors.extend(_check_dockerfile_from_pinning(root))
    errors.extend(_check_workflow_container_pinning(root))
    return errors


def _iter_yaml_steps(text: str) -> list[tuple[int, str, str]]:
    """Parse YAML step blocks into `(line_number, step_name, block_text)` tuples."""
    lines = text.splitlines()
    steps: list[tuple[int, str, str]] = []
    idx = 0
    while idx < len(lines):
        m = _STEP_NAME_RE.match(lines[idx])
        if not m:
            idx += 1
            continue
        indent = len(m.group(1))
        name = m.group(2).strip().strip("\"'")
        start_ln = idx + 1
        end = idx + 1
        while end < len(lines):
            raw = lines[end]
            stripped = raw.lstrip()
            if not stripped or stripped.startswith("#"):
                end += 1
                continue
            cur_indent = len(raw) - len(stripped)
            if cur_indent <= indent and re.match(r"^-\s+", stripped):
                break
            if cur_indent < indent:
                break
            end += 1
        steps.append((start_ln, name, "\n".join(lines[idx:end])))
        idx = end
    return steps


def check_signing_steps(root: pathlib.Path) -> list[str]:
    """Assert signing/attestation steps invoke valid tooling and never continue-on-error."""
    actions_dir = root / ".github" / "actions"
    workflows_dir = root / ".github" / "workflows"
    scan_files: list[pathlib.Path] = []
    if workflows_dir.is_dir():
        scan_files.extend(sorted(workflows_dir.glob("*.yml")))
    if actions_dir.is_dir():
        scan_files.extend(sorted(actions_dir.glob("*/action.yml")))
    if not scan_files:
        return []

    signing_actions: set[str] = {"sign-release-assets"}
    action_texts: dict[str, str] = {}
    if actions_dir.is_dir():
        for act_file in sorted(actions_dir.glob("*/action.yml")):
            action_texts[act_file.parent.name] = act_file.read_text(encoding="utf-8")

    # Compute transitive closure of composite actions that invoke signing/attestation tools.
    changed = True
    while changed:
        changed = False
        for act_name, text in action_texts.items():
            if act_name in signing_actions:
                continue
            invokes_signing_tool = any(
                (_COSIGN_RE.search(line) or _SIGNING_TOOL_RE.search(line))
                for line in text.splitlines()
                if not line.lstrip().startswith("#")
                and "cosign-installer" not in line
                and not _STEP_NAME_RE.match(line)
            )
            calls_signing_action = False
            for line in text.splitlines():
                um = _STEP_USES_RE.match(line)
                if not um:
                    continue
                lm = _LOCAL_ACTION_USES_RE.match(um.group(1))
                if lm and lm.group(1) in signing_actions:
                    calls_signing_action = True
                    break
            if invokes_signing_tool or calls_signing_action:
                signing_actions.add(act_name)
                changed = True

    errors: list[str] = []
    for path in scan_files:
        rel = path.relative_to(root).as_posix()
        text = path.read_text(encoding="utf-8")
        for ln, name, block in _iter_yaml_steps(text):
            body_lines = [
                line for line in block.splitlines()[1:] if not line.lstrip().startswith("#")
            ]
            has_cosign = any(
                _COSIGN_RE.search(line) for line in body_lines if "cosign-installer" not in line
            )
            has_signing_tool = any(_SIGNING_TOOL_RE.search(line) for line in body_lines)
            has_signing_action = False
            for line in body_lines:
                um = _STEP_USES_RE.match(line)
                if not um:
                    continue
                lm = _LOCAL_ACTION_USES_RE.match(um.group(1))
                if lm and lm.group(1) in signing_actions:
                    has_signing_action = True
                    break
            if _SIGN_WORD_RE.search(name) and not (
                has_cosign or has_signing_tool or has_signing_action
            ):
                errors.append(
                    f"{rel}:{ln} step '{name}' claims signing but does not invoke "
                    "cosign, signtool, attest-build-provenance, or a signing composite action "
                    "(e.g. ./.github/actions/sign-release-assets)"
                )
            if (has_signing_tool or has_signing_action) and any(
                _CONTINUE_ON_ERROR_TRUE_RE.search(line) for line in body_lines
            ):
                errors.append(
                    f"{rel}:{ln} step '{name}' invokes signing/attestation tooling "
                    "with continue-on-error: true"
                )
    return errors


def check_fuzz_deny_parity(root: pathlib.Path) -> list[str]:
    """Verify `fuzz/deny.toml` matches root `deny.toml` across all policy sections.

    Only `"NCSA"` (for `libfuzzer-sys`) may appear in `fuzz/deny.toml`'s
    `[licenses].allow` without also appearing in root `deny.toml`, and only the
    documented fuzz-only duplicate crate skips in `_FUZZ_DENY_EXTRA_BAN_SKIPS`
    (with non-empty reasons) may appear in `fuzz/deny.toml`'s `[bans].skip`.
    """
    root_path = root / "deny.toml"
    fuzz_path = root / "fuzz" / "deny.toml"
    if not root_path.is_file() or not fuzz_path.is_file():
        return []
    try:
        root_cfg = tomllib.loads(root_path.read_text(encoding="utf-8"))
    except tomllib.TOMLDecodeError as exc:
        return [f"deny.toml: failed to parse TOML ({exc})"]
    try:
        fuzz_cfg = tomllib.loads(fuzz_path.read_text(encoding="utf-8"))
    except tomllib.TOMLDecodeError as exc:
        return [f"fuzz/deny.toml: failed to parse TOML ({exc})"]

    errors: list[str] = []
    for section in _FUZZ_DENY_SECTIONS:
        if root_cfg.get(section) != fuzz_cfg.get(section):
            errors.append(
                f"fuzz/deny.toml [{section}] differs from deny.toml [{section}] "
                "(keep deny policies in sync)"
            )

    root_bans = root_cfg.get("bans")
    fuzz_bans = fuzz_cfg.get("bans")
    if isinstance(root_bans, dict) and isinstance(fuzz_bans, dict):
        root_bans_other = {k: v for k, v in root_bans.items() if k != "skip"}
        fuzz_bans_other = {k: v for k, v in fuzz_bans.items() if k != "skip"}
        if root_bans_other != fuzz_bans_other:
            errors.append(
                "fuzz/deny.toml [bans] settings (outside skip) differ from deny.toml [bans]"
            )
        root_skip = root_bans.get("skip", [])
        fuzz_skip = fuzz_bans.get("skip", [])
        if not isinstance(root_skip, list) or not isinstance(fuzz_skip, list):
            errors.append("deny.toml / fuzz/deny.toml [bans].skip must be arrays")
        else:
            root_skip_map: dict[str, object] = {}
            root_skip_other: list[object] = []
            for entry in root_skip:
                if isinstance(entry, dict) and isinstance(entry.get("crate"), str):
                    crate = entry["crate"]
                    if crate in root_skip_map:
                        errors.append(f"deny.toml [bans].skip has duplicate entry for {crate}")
                    root_skip_map[crate] = entry
                else:
                    root_skip_other.append(entry)
            fuzz_skip_map: dict[str, object] = {}
            fuzz_skip_other: list[object] = []
            for entry in fuzz_skip:
                if isinstance(entry, dict) and isinstance(entry.get("crate"), str):
                    crate = entry["crate"]
                    if crate in fuzz_skip_map:
                        errors.append(f"fuzz/deny.toml [bans].skip has duplicate entry for {crate}")
                    fuzz_skip_map[crate] = entry
                else:
                    fuzz_skip_other.append(entry)
            if root_skip_other != fuzz_skip_other:
                errors.append(
                    "fuzz/deny.toml [bans].skip has unmatched non-crate skip entry(ies) "
                    "compared to deny.toml"
                )
            missing_skips = [c for c in root_skip_map if c not in fuzz_skip_map]
            if missing_skips:
                errors.append(
                    f"fuzz/deny.toml [bans].skip is missing root skip(s): {missing_skips}"
                )
            for c, root_entry in root_skip_map.items():
                if c in fuzz_skip_map and fuzz_skip_map[c] != root_entry:
                    errors.append(
                        f"fuzz/deny.toml [bans].skip entry for {c} differs from deny.toml"
                    )
            extra_skips = [
                c
                for c in fuzz_skip_map
                if c not in root_skip_map and c not in _FUZZ_DENY_EXTRA_BAN_SKIPS
            ]
            if extra_skips:
                errors.append(
                    f"fuzz/deny.toml [bans].skip has unauthorized extra skip(s): {extra_skips} "
                    f"(only {sorted(_FUZZ_DENY_EXTRA_BAN_SKIPS)} allowed)"
                )
            for c in sorted(_FUZZ_DENY_EXTRA_BAN_SKIPS):
                entry = fuzz_skip_map.get(c)
                if c not in root_skip_map and isinstance(entry, dict):
                    reason = entry.get("reason")
                    if not isinstance(reason, str) or not reason.strip():
                        errors.append(
                            f"fuzz/deny.toml [bans].skip entry for {c} is missing a non-empty reason"
                        )
    elif root_bans != fuzz_bans:
        errors.append("fuzz/deny.toml [bans] differs from deny.toml [bans]")

    root_lic = root_cfg.get("licenses")
    fuzz_lic = fuzz_cfg.get("licenses")
    if isinstance(root_lic, dict) and isinstance(fuzz_lic, dict):
        root_other = {k: v for k, v in root_lic.items() if k != "allow"}
        fuzz_other = {k: v for k, v in fuzz_lic.items() if k != "allow"}
        if root_other != fuzz_other:
            errors.append(
                "fuzz/deny.toml [licenses] settings (outside allow) differ from deny.toml [licenses]"
            )
        root_allow = root_lic.get("allow", [])
        fuzz_allow = fuzz_lic.get("allow", [])
        if not isinstance(root_allow, list) or not isinstance(fuzz_allow, list):
            errors.append("deny.toml / fuzz/deny.toml [licenses].allow must be arrays")
        else:
            missing = [lic for lic in root_allow if lic not in fuzz_allow]
            extra = [
                lic
                for lic in fuzz_allow
                if lic not in root_allow and lic not in _FUZZ_DENY_EXTRA_LICENSES
            ]
            if missing:
                errors.append(
                    f"fuzz/deny.toml [licenses].allow is missing root license(s): {missing}"
                )
            if extra:
                errors.append(
                    f"fuzz/deny.toml [licenses].allow has unauthorized extra license(s): {extra} "
                    f"(only {sorted(_FUZZ_DENY_EXTRA_LICENSES)} allowed)"
                )
    elif root_lic != fuzz_lic:
        errors.append("fuzz/deny.toml [licenses] differs from deny.toml [licenses]")

    return errors


def _extract_c_flags(tokens: list[str]) -> set[str]:
    """Normalize rustc `-C <opt>` and `-C<opt>` tokens to canonical `<opt>` strings."""
    flags: set[str] = set()
    idx = 0
    while idx < len(tokens):
        tok = tokens[idx]
        if tok == "-C" and idx + 1 < len(tokens):
            flags.add(tokens[idx + 1])
            idx += 2
            continue
        if tok.startswith("-C") and len(tok) > 2:
            flags.add(tok[2:])
        idx += 1
    return flags


def _parse_pwsh_string_array(text: str, var_name: str) -> list[str] | None:
    """Extract double-quoted string elements from a PowerShell `$var = @(...)` expression."""
    m = re.search(
        rf"\${re.escape(var_name)}\s*=\s*(?:\$[A-Za-z_]\w*\s*\+\s*)?@\((.*?)\)", text, re.S
    )
    if not m:
        return None
    return re.findall(r'"([^"]+)"', m.group(1))


def check_hardening_rustflags_parity(root: pathlib.Path) -> list[str]:
    """Assert build-win-app, build-win-hook, and build-linux-app actions match .cargo/config.toml."""
    cargo_cfg_path = root / ".cargo" / "config.toml"
    win_action_path = root / ".github" / "actions" / "build-win-app" / "action.yml"
    hook_action_path = root / ".github" / "actions" / "build-win-hook" / "action.yml"
    linux_action_path = root / ".github" / "actions" / "build-linux-app" / "action.yml"
    if (
        not cargo_cfg_path.is_file()
        or not win_action_path.is_file()
        or not linux_action_path.is_file()
    ):
        return []
    try:
        cargo_cfg = tomllib.loads(cargo_cfg_path.read_text(encoding="utf-8"))
    except tomllib.TOMLDecodeError as exc:
        return [f".cargo/config.toml: failed to parse TOML ({exc})"]

    targets = cargo_cfg.get("target", {})
    if not isinstance(targets, dict):
        return [".cargo/config.toml: [target] must be a table"]

    def _target_c_flags(triple: str) -> set[str]:
        tbl = targets.get(triple)
        if not isinstance(tbl, dict):
            return set()
        raw = tbl.get("rustflags", [])
        if isinstance(raw, list):
            return _extract_c_flags([str(item) for item in raw])
        return set()

    expected_x64 = _target_c_flags("x86_64-pc-windows-msvc")
    expected_x86 = _target_c_flags("i686-pc-windows-msvc")
    errors: list[str] = []

    win_text = win_action_path.read_text(encoding="utf-8")
    common_tokens = _parse_pwsh_string_array(win_text, "commonFlags")
    app_extra_tokens = _parse_pwsh_string_array(win_text, "flags")
    hook_extra_tokens = _parse_pwsh_string_array(win_text, "hookFlags")
    if common_tokens is None:
        errors.append(
            ".github/actions/build-win-app/action.yml: could not locate $commonFlags array"
        )
    else:
        win_x64_flags = _extract_c_flags(common_tokens + (app_extra_tokens or []))
        win_x86_flags = _extract_c_flags(common_tokens + (hook_extra_tokens or []))
        for flag in sorted(expected_x64 - win_x64_flags):
            errors.append(
                f".github/actions/build-win-app/action.yml: missing x86_64-pc-windows-msvc "
                f"hardening flag '-C {flag}' from .cargo/config.toml"
            )
        for flag in sorted(expected_x86 - win_x86_flags):
            errors.append(
                f".github/actions/build-win-app/action.yml: missing i686-pc-windows-msvc "
                f"hook fallback hardening flag '-C {flag}' from .cargo/config.toml"
            )

    if hook_action_path.is_file():
        hook_text = hook_action_path.read_text(encoding="utf-8")
        hook_base_tokens = _parse_pwsh_string_array(hook_text, "flags")
        if hook_base_tokens is None:
            errors.append(
                ".github/actions/build-win-hook/action.yml: could not locate $flags array"
            )
        else:
            hook_append_tokens = [
                tok
                for line in hook_text.splitlines()
                if not line.lstrip().startswith("#")
                for tok in re.findall(r'\$flags\s*\+=\s*"([^"]+)"', line)
            ]
            hook_x64_flags = _extract_c_flags(hook_base_tokens + hook_append_tokens)
            hook_x86_flags = _extract_c_flags(hook_base_tokens)
            for flag in sorted(expected_x64 - hook_x64_flags):
                errors.append(
                    f".github/actions/build-win-hook/action.yml: missing x86_64-pc-windows-msvc "
                    f"hardening flag '-C {flag}' from .cargo/config.toml"
                )
            for flag in sorted(expected_x86 - hook_x86_flags):
                errors.append(
                    f".github/actions/build-win-hook/action.yml: missing i686-pc-windows-msvc "
                    f"hardening flag '-C {flag}' from .cargo/config.toml"
                )

    linux_text = linux_action_path.read_text(encoding="utf-8")
    linux_flags_matches = [
        m.group(1)
        for line in linux_text.splitlines()
        if not line.lstrip().startswith("#")
        for m in [re.search(r'\bexport\s+RUSTFLAGS="([^"]*)"', line)]
        if m
    ]
    if not linux_flags_matches:
        errors.append(
            '.github/actions/build-linux-app/action.yml: could not locate export RUSTFLAGS="..."'
        )
    else:
        linux_flags = _extract_c_flags(shlex.split(linux_flags_matches[0]))
        expected_linux = _target_c_flags("x86_64-unknown-linux-gnu") | _target_c_flags(
            "i686-unknown-linux-gnu"
        )
        for flag in sorted(expected_linux - linux_flags):
            errors.append(
                f".github/actions/build-linux-app/action.yml: missing Linux "
                f"hardening flag '-C {flag}' from .cargo/config.toml"
            )

    return errors
