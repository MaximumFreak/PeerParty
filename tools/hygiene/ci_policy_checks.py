"""CI policy checks: hook cache parity, action SHA pinning, signing steps, and fuzz/deny parity."""

from __future__ import annotations

import pathlib
import re
import tomllib

_HOOK_CACHE_KEY_RE = re.compile(r"\bhooks-testexe-(v\d+)-(?:x64|x86|\$\{\{\s*matrix\.arch\s*\}\})-")
_ACTION_SHA_PIN_RE = re.compile(r"^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+(?:/[^\s@]+)?@[0-9a-fA-F]{40}$")
_STEP_NAME_RE = re.compile(r"^(\s*)-\s+name:\s*(.+)$")
_STEP_USES_RE = re.compile(r"^\s*(?:-\s+)?uses:\s*([^\s#]+)")
_SIGN_WORD_RE = re.compile(r"\bsign\b", re.IGNORECASE)
_COSIGN_RE = re.compile(r"\bcosign\b", re.IGNORECASE)
_LOCAL_ACTION_USES_RE = re.compile(r"^\./\.github/actions/([^/\s@]+)")

_FUZZ_DENY_SECTIONS = ("graph", "advisories", "sources")
_FUZZ_DENY_EXTRA_LICENSES = frozenset({"NCSA"})
_FUZZ_DENY_EXTRA_BAN_SKIPS = frozenset(
    {
        "windows-link@0.2.1",
        "windows-sys@0.61.2",
    }
)


def check_hook_cache_key_parity(root: pathlib.Path) -> list[str]:
    """Assert `ci.yml` and `nightly.yml` use the same `hooks-testexe-vN-` cache key version."""
    files = (".github/workflows/ci.yml", ".github/workflows/nightly.yml")
    existing = [rel for rel in files if (root / rel).is_file()]
    if not existing:
        return []
    hits: list[tuple[str, int, str]] = []
    errors: list[str] = []
    for rel in existing:
        text = (root / rel).read_text(encoding="utf-8")
        file_hits: list[tuple[int, str]] = []
        for ln, line in enumerate(text.splitlines(), 1):
            for m in _HOOK_CACHE_KEY_RE.finditer(line):
                file_hits.append((ln, m.group(1)))
        if not file_hits:
            errors.append(f"{rel}: no hooks-testexe-vN- cache key found")
            continue
        for ln, ver in file_hits:
            hits.append((rel, ln, ver))
    if not hits:
        return errors
    versions = sorted({ver for _, _, ver in hits})
    if len(versions) > 1:
        counts: dict[str, int] = {}
        for _, _, ver in hits:
            counts[ver] = counts.get(ver, 0) + 1
        expected = max(counts.items(), key=lambda item: (item[1], item[0]))[0]
        for rel, ln, ver in hits:
            if ver != expected:
                errors.append(
                    f"{rel}:{ln} uses hooks-testexe-{ver}-, expected hooks-testexe-{expected}- "
                    "(keep ci.yml and nightly.yml hook cache keys in sync)"
                )
    return errors


def check_action_sha_pinning(root: pathlib.Path) -> list[str]:
    """Assert every `uses:` in workflows/actions is a local path or pinned to a 40-hex commit SHA."""
    scan_files: list[pathlib.Path] = []
    workflows_dir = root / ".github" / "workflows"
    if workflows_dir.is_dir():
        scan_files.extend(sorted(workflows_dir.glob("*.yml")))
    actions_dir = root / ".github" / "actions"
    if actions_dir.is_dir():
        scan_files.extend(sorted(actions_dir.glob("*/action.yml")))
    if not scan_files:
        return []

    errors: list[str] = []
    for path in scan_files:
        rel = path.relative_to(root).as_posix()
        for ln, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
            if line.lstrip().startswith("#"):
                continue
            m = _STEP_USES_RE.match(line)
            if not m:
                continue
            target = m.group(1).strip("\"'")
            if target.startswith("./.github/actions/"):
                continue
            if not _ACTION_SHA_PIN_RE.match(target):
                errors.append(
                    f"{rel}:{ln} uses unpinned action `{target}` "
                    "(expected ./.github/actions/... or <owner>/<repo>@<40-hex-sha>)"
                )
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
    """Assert any workflow/action step claiming signing actually invokes Cosign or a signing action."""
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

    # Compute transitive closure of composite actions that invoke cosign or sign-release-assets.
    changed = True
    while changed:
        changed = False
        for act_name, text in action_texts.items():
            if act_name in signing_actions:
                continue
            invokes_cosign = any(
                _COSIGN_RE.search(line)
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
            if invokes_cosign or calls_signing_action:
                signing_actions.add(act_name)
                changed = True

    errors: list[str] = []
    for path in scan_files:
        rel = path.relative_to(root).as_posix()
        text = path.read_text(encoding="utf-8")
        for ln, name, block in _iter_yaml_steps(text):
            if not _SIGN_WORD_RE.search(name):
                continue
            has_cosign = any(
                _COSIGN_RE.search(line)
                for line in block.splitlines()[1:]
                if not line.lstrip().startswith("#") and "cosign-installer" not in line
            )
            has_signing_action = False
            for line in block.splitlines()[1:]:
                um = _STEP_USES_RE.match(line)
                if not um:
                    continue
                lm = _LOCAL_ACTION_USES_RE.match(um.group(1))
                if lm and lm.group(1) in signing_actions:
                    has_signing_action = True
                    break
            if not (has_cosign or has_signing_action):
                errors.append(
                    f"{rel}:{ln} step '{name}' claims signing but does not invoke "
                    "cosign or a signing composite action (e.g. ./.github/actions/sign-release-assets)"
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
