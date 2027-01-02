"""CI workflow, nightly toolchain, image tag, and tool-versions parity hygiene checks."""

from __future__ import annotations

import pathlib
import re
import tomllib

from .ci_policy_checks import (  # noqa: F401
    _ACTION_SHA_PIN_RE,
    _COSIGN_RE,
    _FUZZ_DENY_EXTRA_BAN_SKIPS,
    _FUZZ_DENY_EXTRA_LICENSES,
    _FUZZ_DENY_SECTIONS,
    _LOCAL_ACTION_USES_RE,
    _SIGN_WORD_RE,
    _STEP_NAME_RE,
    _STEP_USES_RE,
    _iter_yaml_steps,
    check_action_sha_pinning,
    check_fuzz_deny_parity,
    check_hardening_rustflags_parity,
    check_signing_steps,
)
from .common import CI_IMAGE_TAG_RE

_HOOK_CACHE_KEY_RE = re.compile(
    r"\bhooks-(?:testexe|nightly|\$\{\{[^}]+\}\})-(v\d+)-(?:x64|x86|\$\{\{\s*matrix\.arch\s*\}\})-"
)


def check_hook_cache_key_parity(root: pathlib.Path) -> list[str]:
    """Assert `ci.yml` and `nightly.yml` use the same `hooks-<profile>-vN-` cache key version."""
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


NIGHTLY_PIN_WORKFLOWS = (
    ".github/workflows/fuzz.yml",
    ".github/workflows/miri.yml",
    ".github/workflows/sanitizers.yml",
)
NIGHTLY_PIN_RE = re.compile(r"\bnightly-\d{4}-\d{2}-\d{2}\b")


def check_nightly_pins(root: pathlib.Path) -> list[str]:
    """Verify the pinned `nightly-YYYY-MM-DD` toolchain matches across fuzz, miri, and sanitizers workflows."""
    existing = [rel for rel in NIGHTLY_PIN_WORKFLOWS if (root / rel).is_file()]
    if not existing:
        return []
    pins_by_file: list[tuple[str, int, str]] = []
    errors: list[str] = []
    for rel in existing:
        text = (root / rel).read_text(encoding="utf-8")
        file_hits: list[tuple[int, str]] = []
        for ln, line in enumerate(text.splitlines(), 1):
            for m in NIGHTLY_PIN_RE.finditer(line):
                file_hits.append((ln, m.group(0)))
        if not file_hits:
            errors.append(f"{rel}: no pinned nightly-YYYY-MM-DD toolchain found")
            continue
        for ln, pin in file_hits:
            pins_by_file.append((rel, ln, pin))
    if not pins_by_file:
        return errors
    counts: dict[str, int] = {}
    for _, _, pin in pins_by_file:
        counts[pin] = counts.get(pin, 0) + 1
    expected = max(counts.items(), key=lambda item: (item[1], item[0]))[0]
    for rel, ln, pin in pins_by_file:
        if pin != expected:
            errors.append(f"{rel}:{ln} pins {pin}, expected {expected} (keep nightly pins in sync)")
    return errors


_NEXTEST_DOCKERFILE_RE = re.compile(r'NEXTEST_VERSION\s*=\s*"([^"]+)"')
_NEXTEST_SHA_DOCKERFILE_RE = re.compile(r'NEXTEST_SHA256\s*=\s*"([0-9a-fA-F]{64})"')
_NEXTEST_INSTALL_RE = re.compile(r"nextest@([0-9]+\.[0-9]+\.[0-9]+[^\s\"']*)")
_NEXTEST_CACHE_KEY_RE = re.compile(r"tool-cargo-nextest-([0-9]+\.[0-9]+\.[0-9]+[^-\s\"']*)")
_APPIMAGETOOL_URL_RE = re.compile(r"appimagetool/releases/download/([^/\s\"']+)/appimagetool")
_APPIMAGETOOL_SHA_RE = re.compile(r'APPIMAGETOOL_SHA256="([0-9a-fA-F]{64})"')
_APPIMAGETOOL_CACHE_KEY_RE = re.compile(r"key:\s*appimagetool-([^-\s]+)-([0-9a-fA-F]{64})")
_INSTALL_ACTION_CACHE_KEY_RE = re.compile(
    r"^\s*key:\s*tool-([a-z0-9-]+?)-([0-9]+\.[0-9]+\.[0-9]+[^-\s\"']*)(?:-|\s|$)"
)
_INSTALL_ACTION_TOOL_RE = re.compile(r"^\s*tool:\s*([a-z0-9-]+)@([0-9]+\.[0-9]+\.[0-9]+[^\s\"']*)")
_CACHE_RESTORE_USES_RE = re.compile(r"^\s*(?:-\s+)?uses:\s*actions/cache/restore@")
_CACHE_SAVE_USES_RE = re.compile(r"^\s*(?:-\s+)?uses:\s*actions/cache/save@")
_INSTALL_ACTION_USES_RE = re.compile(r"^\s*(?:-\s+)?uses:\s*taiki-e/install-action@")
_ACTIONLINT_URL_RE = re.compile(
    r"actionlint/releases/download/v([0-9]+\.[0-9]+\.[0-9]+[^/\s\"']*)/"
)
_ACTIONLINT_ARCHIVE_RE = re.compile(r"actionlint_([0-9]+\.[0-9]+\.[0-9]+[^_\s\"']*)_")
_ACTIONLINT_CACHE_KEY_RE = re.compile(
    r"^\s*key:\s*tool-actionlint-([0-9]+\.[0-9]+\.[0-9]+[^-\s\"']*)(?:-|\s|$)"
)
_ACTIONLINT_SHA_RE = re.compile(r'^\s*sha\s*=\s*"([0-9a-fA-F]{64})"')
_MYPY_PIP_RE = re.compile(r"\bmypy==([0-9]+\.[0-9]+\.[0-9]+(?:[A-Za-z0-9_+-]+|\.[A-Za-z0-9_+-]+)*)")
_RUFF_PIP_RE = re.compile(r"\bruff==([0-9]+\.[0-9]+\.[0-9]+(?:[A-Za-z0-9_+-]+|\.[A-Za-z0-9_+-]+)*)")
_RUSTUP_DOCKERFILE_RE = re.compile(r'RUSTUP_VERSION\s*=\s*"([^"]+)"')
_RUSTUP_SHA_DOCKERFILE_RE = re.compile(r'RUSTUP_SHA256\s*=\s*"([0-9a-fA-F]{64})"')
_COSIGN_INSTALLER_RE = re.compile(r"\bsigstore/cosign-installer@[0-9a-fA-F]{40}\b")
_COSIGN_RELEASE_RE = re.compile(r"^\s*cosign-release:\s*[\"']?([^\"'\s#]+)[\"']?")
_COSIGN_SHA_RE = re.compile(r'COSIGN_SHA256="([0-9a-fA-F]{64})"')
_DEVCONTAINER_ARG_MAP: tuple[tuple[re.Pattern[str], str], ...] = (
    (re.compile(r"^\s*ARG\s+ACTIONLINT_VERSION=([^\s#]+)"), "actionlint"),
    (re.compile(r"^\s*ARG\s+CARGO_DENY_VERSION=([^\s#]+)"), "cargo-deny"),
    (re.compile(r"^\s*ARG\s+CARGO_MACHETE_VERSION=([^\s#]+)"), "cargo-machete"),
    (re.compile(r"^\s*ARG\s+TYPOS_VERSION=([^\s#]+)"), "typos"),
    (re.compile(r"^\s*ARG\s+JUST_VERSION=([^\s#]+)"), "just"),
)
_DEVCONTAINER_ACTIONLINT_SHA_RE = re.compile(r"^\s*ARG\s+ACTIONLINT_SHA256=([0-9a-fA-F]{64})\b")
_CI_IMAGE_DIGEST_RE = re.compile(r"^sha256:[0-9a-fA-F]{64}$")


def _scan_appimagetool_line(line: str) -> tuple[list[str], list[str]]:
    """Return `(versions, lower_shas)` matched for appimagetool on a single line."""
    vers = [m.group(1) for m in _APPIMAGETOOL_URL_RE.finditer(line)]
    shas = [m.group(1).lower() for m in _APPIMAGETOOL_SHA_RE.finditer(line)]
    for m in _APPIMAGETOOL_CACHE_KEY_RE.finditer(line):
        vers.append(m.group(1))
        shas.append(m.group(2).lower())
    return vers, shas


def _scan_actionlint_line(line: str) -> tuple[list[str], str | None]:
    """Return `(download_versions, cache_key_version)` matched for actionlint on a line."""
    vers = [
        m.group(1)
        for pat in (_ACTIONLINT_URL_RE, _ACTIONLINT_ARCHIVE_RE)
        for m in pat.finditer(line)
    ]
    cm = _ACTIONLINT_CACHE_KEY_RE.match(line)
    return vers, cm.group(1) if cm else None


def _check_tool_versions_toml(
    root: pathlib.Path,
    df_text: str,
    scan_files: list[pathlib.Path],
) -> list[str]:
    """Verify `.github/tool-versions.toml` pins match Dockerfile, workflows, and actions."""
    tv_path = root / ".github" / "tool-versions.toml"
    if not tv_path.is_file():
        return []
    try:
        tv_data = tomllib.loads(tv_path.read_text(encoding="utf-8"))
    except tomllib.TOMLDecodeError as exc:
        return [f".github/tool-versions.toml: failed to parse TOML ({exc})"]
    tools_tbl = tv_data.get("tools")
    if not isinstance(tools_tbl, dict):
        return [".github/tool-versions.toml: missing [tools] table"]

    errors: list[str] = []
    alias_to_tool: dict[str, str] = {}
    expected_versions: dict[str, str] = {}
    expected_shas: dict[str, str] = {}
    seen_in_file: set[tuple[str, str]] = set()

    for tool_name, entry in tools_tbl.items():
        if not isinstance(entry, dict):
            errors.append(f".github/tool-versions.toml: [tools.{tool_name}] must be a table")
            continue
        ver = entry.get("version")
        if isinstance(ver, str) and ver:
            expected_versions[tool_name] = ver
            alias_to_tool[tool_name] = tool_name
            if tool_name.startswith("cargo-"):
                alias_to_tool.setdefault(tool_name.removeprefix("cargo-"), tool_name)
        else:
            errors.append(f".github/tool-versions.toml: [tools.{tool_name}] missing version")
        sha = entry.get("sha256_linux_x86_64")
        if isinstance(sha, str) and sha:
            expected_shas[tool_name] = sha.lower()
        url = entry.get("url_linux_x86_64")
        if isinstance(url, str) and url:
            if not (isinstance(sha, str) and re.fullmatch(r"[0-9a-fA-F]{64}", sha)):
                errors.append(
                    f".github/tool-versions.toml: [tools.{tool_name}] defines url_linux_x86_64 "
                    "without a valid 64-hex sha256_linux_x86_64"
                )
            if isinstance(ver, str) and ver and ver not in url:
                errors.append(
                    f".github/tool-versions.toml: [tools.{tool_name}] url_linux_x86_64 "
                    f"does not contain pinned version '{ver}'"
                )

    def _record_ver(tool_key: str, rel: str, ln: int, actual: str) -> None:
        exp = expected_versions.get(tool_key)
        if exp is None:
            return
        seen_in_file.add((tool_key, rel))
        if actual != exp:
            errors.append(
                f"{rel}:{ln} pins {tool_key} {actual}, "
                f"expected {exp} (from .github/tool-versions.toml)"
            )

    def _record_sha(tool_key: str, rel: str, ln: int, actual: str) -> None:
        exp = expected_shas.get(tool_key)
        if exp is None:
            return
        seen_in_file.add((tool_key, rel))
        if actual.lower() != exp:
            errors.append(
                f"{rel}:{ln} pins {tool_key} SHA-256 {actual.lower()}, "
                f"expected {exp} (from .github/tool-versions.toml)"
            )

    if df_text:
        df_rel = ".github/ci/Dockerfile.linux"
        for ln, line in enumerate(df_text.splitlines(), 1):
            m = _NEXTEST_DOCKERFILE_RE.search(line)
            if m:
                _record_ver("cargo-nextest", df_rel, ln, m.group(1))
            m = _NEXTEST_SHA_DOCKERFILE_RE.search(line)
            if m:
                _record_sha("cargo-nextest", df_rel, ln, m.group(1))
            m = _RUSTUP_DOCKERFILE_RE.search(line)
            if m:
                _record_ver("rustup", df_rel, ln, m.group(1))
            m = _RUSTUP_SHA_DOCKERFILE_RE.search(line)
            if m:
                _record_sha("rustup", df_rel, ln, m.group(1))
            for ver in _scan_appimagetool_line(line)[0]:
                _record_ver("appimagetool", df_rel, ln, ver)
            for sha in _scan_appimagetool_line(line)[1]:
                _record_sha("appimagetool", df_rel, ln, sha)

    dev_df = root / ".devcontainer" / "Dockerfile"
    if dev_df.is_file():
        dev_rel = ".devcontainer/Dockerfile"
        for ln, line in enumerate(dev_df.read_text(encoding="utf-8").splitlines(), 1):
            for pat, tool_key in _DEVCONTAINER_ARG_MAP:
                m = pat.match(line)
                if m:
                    _record_ver(tool_key, dev_rel, ln, m.group(1).strip("\"'"))
            m = _DEVCONTAINER_ACTIONLINT_SHA_RE.match(line)
            if m:
                _record_sha("actionlint", dev_rel, ln, m.group(1))
            if "requirements-mypy.txt" in line and "mypy" in expected_versions:
                seen_in_file.add(("mypy", dev_rel))
            if "requirements-ruff.txt" in line and "ruff" in expected_versions:
                seen_in_file.add(("ruff", dev_rel))

    for wf in scan_files:
        rel = wf.relative_to(root).as_posix()
        in_actionlint_step = False
        cosign_step_line: int | None = None
        cosign_step_indent: int | None = None
        cosign_step_found_release = False
        saw_cosign_installer_in_file = False
        saw_cosign_sha_in_file = False
        exp_cosign = expected_versions.get("cosign")
        exp_cosign_sha = expected_shas.get("cosign")
        for ln, line in enumerate(wf.read_text(encoding="utf-8").splitlines(), 1):
            stripped = line.lstrip()
            cur_indent = len(line) - len(stripped)
            if (
                cosign_step_line is not None
                and cosign_step_indent is not None
                and stripped
                and not stripped.startswith("#")
            ):
                if (stripped.startswith("- ") and cur_indent <= cosign_step_indent) or (
                    cur_indent < cosign_step_indent
                ):
                    if not cosign_step_found_release and exp_cosign is not None:
                        errors.append(
                            f"{rel}:{cosign_step_line} uses sigstore/cosign-installer "
                            f"without cosign-release: v{exp_cosign} "
                            "(from .github/tool-versions.toml)"
                        )
                    cosign_step_line = None
                    cosign_step_indent = None
                    cosign_step_found_release = False
                else:
                    cm = _COSIGN_RELEASE_RE.match(line)
                    if cm:
                        cosign_step_found_release = True
                        seen_in_file.add(("cosign", rel))
                        if exp_cosign is not None:
                            actual_rel = cm.group(1)
                            expected_rel = f"v{exp_cosign}"
                            if actual_rel != expected_rel:
                                errors.append(
                                    f"{rel}:{ln} pins cosign-release {actual_rel}, "
                                    f"expected {expected_rel} "
                                    "(from .github/tool-versions.toml)"
                                )
            tm = _INSTALL_ACTION_TOOL_RE.match(line)
            if tm:
                mapped_key = alias_to_tool.get(tm.group(1))
                if mapped_key is not None:
                    _record_ver(mapped_key, rel, ln, tm.group(2))
            km = _INSTALL_ACTION_CACHE_KEY_RE.match(line)
            if km:
                mapped_key = alias_to_tool.get(km.group(1))
                if mapped_key is not None:
                    _record_ver(mapped_key, rel, ln, km.group(2))
            app_vers, app_shas = _scan_appimagetool_line(line)
            for ver in app_vers:
                _record_ver("appimagetool", rel, ln, ver)
            for sha in app_shas:
                _record_sha("appimagetool", rel, ln, sha)
            al_vers, al_cache = _scan_actionlint_line(line)
            for ver in al_vers:
                _record_ver("actionlint", rel, ln, ver)
            al_hit = bool(al_vers)
            if al_cache is not None:
                _record_ver("actionlint", rel, ln, al_cache)
            for m in _MYPY_PIP_RE.finditer(line):
                _record_ver("mypy", rel, ln, m.group(1))
            for m in _RUFF_PIP_RE.finditer(line):
                _record_ver("ruff", rel, ln, m.group(1))
            if not stripped.startswith("#") and _COSIGN_INSTALLER_RE.search(line):
                seen_in_file.add(("cosign", rel))
                saw_cosign_installer_in_file = True
                if (
                    cosign_step_line is not None
                    and not cosign_step_found_release
                    and exp_cosign is not None
                ):
                    errors.append(
                        f"{rel}:{cosign_step_line} uses sigstore/cosign-installer "
                        f"without cosign-release: v{exp_cosign} "
                        "(from .github/tool-versions.toml)"
                    )
                cosign_step_line = ln
                cosign_step_indent = cur_indent
                cosign_step_found_release = False
            if not stripped.startswith("#"):
                csm = _COSIGN_SHA_RE.search(line)
                if csm:
                    saw_cosign_sha_in_file = True
                    _record_sha("cosign", rel, ln, csm.group(1))
            if al_hit:
                in_actionlint_step = True
            elif in_actionlint_step:
                sm = _ACTIONLINT_SHA_RE.match(line)
                if sm:
                    _record_sha("actionlint", rel, ln, sm.group(1))
                    in_actionlint_step = False
                elif re.match(r"^\s*-\s+(?:name|uses):", line):
                    in_actionlint_step = False
        if (
            cosign_step_line is not None
            and not cosign_step_found_release
            and exp_cosign is not None
        ):
            errors.append(
                f"{rel}:{cosign_step_line} uses sigstore/cosign-installer "
                f"without cosign-release: v{exp_cosign} "
                "(from .github/tool-versions.toml)"
            )
        if (
            saw_cosign_installer_in_file
            and not saw_cosign_sha_in_file
            and exp_cosign_sha is not None
        ):
            errors.append(
                f"{rel}: uses sigstore/cosign-installer without verifying "
                f'COSIGN_SHA256="{exp_cosign_sha}" (from .github/tool-versions.toml)'
            )

    for doc_rel in (
        ".github/requirements-mypy.txt",
        ".github/requirements-ruff.txt",
        "AGENTS.md",
        "CONTRIBUTING.md",
        "pyproject.toml",
    ):
        doc_path = root / doc_rel
        if not doc_path.is_file():
            continue
        for ln, line in enumerate(doc_path.read_text(encoding="utf-8").splitlines(), 1):
            for m in _MYPY_PIP_RE.finditer(line):
                _record_ver("mypy", doc_rel, ln, m.group(1))
            for m in _RUFF_PIP_RE.finditer(line):
                _record_ver("ruff", doc_rel, ln, m.group(1))

    for tool_name, entry in tools_tbl.items():
        if not isinstance(entry, dict):
            continue
        locations = entry.get("locations", [])
        if not isinstance(locations, list):
            continue
        for loc in locations:
            if not isinstance(loc, str) or not loc:
                continue
            if not (root / loc).is_file():
                errors.append(
                    f".github/tool-versions.toml: [tools.{tool_name}] lists missing location '{loc}'"
                )
            elif (tool_name, loc) not in seen_in_file:
                errors.append(
                    f".github/tool-versions.toml: [tools.{tool_name}] lists '{loc}', "
                    "but no matching pin was found there"
                )

    return errors


def check_typos_paths_parity(root: pathlib.Path) -> list[str]:
    """Verify `_TYPOS_PATHS` in `tools/verify/plan.py` matches the paths passed to `typos` in `.github/workflows/ci.yml`."""
    plan_path = root / "tools" / "verify" / "plan.py"
    ci_path = root / ".github" / "workflows" / "ci.yml"
    if not plan_path.is_file() or not ci_path.is_file():
        return []
    plan_text = plan_path.read_text(encoding="utf-8")
    m_plan = re.search(r"_TYPOS_PATHS\s*=\s*\((.*?)\)", plan_text, re.S)
    if not m_plan:
        return ["tools/verify/plan.py: could not locate _TYPOS_PATHS tuple"]
    plan_paths = re.findall(r'"([^"]+)"', m_plan.group(1))
    ci_text = ci_path.read_text(encoding="utf-8")
    m_ci = re.search(
        r'start\s+"Typo check \(typos\)"\s+typos\s+(.*?)(?=\n\s*(?:fi|start\b|\n))',
        ci_text,
        re.S,
    )
    if not m_ci:
        return [".github/workflows/ci.yml: could not locate `typos` invocation"]
    raw_block = m_ci.group(1).replace("\\", " ")
    ci_paths = [tok for tok in raw_block.split() if tok and not tok.startswith("-")]
    if set(plan_paths) != set(ci_paths):
        only_plan = sorted(set(plan_paths) - set(ci_paths))
        only_ci = sorted(set(ci_paths) - set(plan_paths))
        parts: list[str] = []
        if only_plan:
            parts.append(f"only in plan.py: {only_plan}")
        if only_ci:
            parts.append(f"only in ci.yml: {only_ci}")
        return [
            "tools/verify/plan.py: _TYPOS_PATHS drifts from .github/workflows/ci.yml "
            f"({'; '.join(parts)})"
        ]
    return []


def check_ci_image_tags(root: pathlib.Path) -> list[str]:
    """Verify CI image tags, rust-version, cargo-nextest, and appimagetool parity."""
    toolchain = root / "rust-toolchain.toml"
    if not toolchain.is_file():
        return ["Missing rust-toolchain.toml"]
    data = tomllib.loads(toolchain.read_text(encoding="utf-8"))
    channel = data.get("toolchain", {}).get("channel", "")
    if not channel:
        return ["rust-toolchain.toml: missing [toolchain].channel"]

    errors: list[str] = []
    scan_files: list[pathlib.Path] = []
    workflows_dir = root / ".github" / "workflows"
    if workflows_dir.is_dir():
        scan_files.extend(sorted(workflows_dir.glob("*.yml")))
    actions_dir = root / ".github" / "actions"
    if actions_dir.is_dir():
        scan_files.extend(sorted(actions_dir.glob("*/action.yml")))

    image_scan_files = list(scan_files)
    dev_dockerfile = root / ".devcontainer" / "Dockerfile"
    if dev_dockerfile.is_file():
        image_scan_files.append(dev_dockerfile)

    for wf in image_scan_files:
        rel = wf.relative_to(root).as_posix()
        for ln, line in enumerate(wf.read_text(encoding="utf-8").splitlines(), 1):
            for m in CI_IMAGE_TAG_RE.finditer(line):
                tag = m.group(1)
                digest = m.group(2)
                if tag == "latest" or "${{" in tag:
                    continue
                if tag != channel:
                    errors.append(
                        f"{rel}:{ln} pins peerparty-ci-linux:{tag}, expected {channel} (from rust-toolchain.toml)"
                    )
                if digest is None:
                    errors.append(
                        f"{rel}:{ln} pins peerparty-ci-linux:{tag} without a sha256 digest "
                        "(expected @sha256:<64 hex chars>)"
                    )
                elif not _CI_IMAGE_DIGEST_RE.match(digest):
                    errors.append(
                        f"{rel}:{ln} pins peerparty-ci-linux:{tag} with invalid digest @{digest} "
                        "(expected @sha256:<64 hex chars>)"
                    )

    dockerfile = root / ".github" / "ci" / "Dockerfile.linux"
    df_text = dockerfile.read_text(encoding="utf-8") if dockerfile.is_file() else ""
    if df_text:
        for ln, line in enumerate(df_text.splitlines(), 1):
            df_m = re.match(r"^\s*ARG\s+RUST_CHANNEL\s*=\s*([^\s#]+)", line)
            if df_m:
                ver = df_m.group(1).strip("\"'")
                if ver != channel:
                    errors.append(
                        f".github/ci/Dockerfile.linux:{ln} sets ARG RUST_CHANNEL={ver}, "
                        f"expected {channel} (from rust-toolchain.toml)"
                    )

    # Validate rust-version in Cargo.toml and fuzz/Cargo.toml against rust-toolchain.toml.
    for rel, section in (
        ("Cargo.toml", ("workspace", "package")),
        ("fuzz/Cargo.toml", ("package",)),
    ):
        manifest = root / rel
        if not manifest.is_file():
            continue
        mdata = tomllib.loads(manifest.read_text(encoding="utf-8"))
        tbl: object = mdata
        for key in section:
            tbl = tbl.get(key) if isinstance(tbl, dict) else None
        rust_ver = tbl.get("rust-version") if isinstance(tbl, dict) else None
        if rust_ver and rust_ver != channel:
            errors.append(
                f"{rel} sets rust-version = {rust_ver!r}, expected {channel!r} (from rust-toolchain.toml)"
            )

    # Validate cargo-nextest version parity across Dockerfile.linux, ci.yml, and release.yml.
    nextest_hits: list[tuple[str, int, str]] = []
    nextest_expected: str | None = None
    if df_text:
        for ln, line in enumerate(df_text.splitlines(), 1):
            nx_m = _NEXTEST_DOCKERFILE_RE.search(line)
            if nx_m:
                ver = nx_m.group(1)
                nextest_hits.append((".github/ci/Dockerfile.linux", ln, ver))
                if nextest_expected is None:
                    nextest_expected = ver
    for rel in (
        ".github/workflows/ci.yml",
        ".github/workflows/release.yml",
        ".github/actions/install-nextest/action.yml",
    ):
        wf_path = root / rel
        if not wf_path.is_file():
            continue
        for ln, line in enumerate(wf_path.read_text(encoding="utf-8").splitlines(), 1):
            for pat in (_NEXTEST_INSTALL_RE, _NEXTEST_CACHE_KEY_RE):
                for m in pat.finditer(line):
                    nextest_hits.append((rel, ln, m.group(1)))
    if nextest_hits:
        if nextest_expected is None:
            nextest_expected = nextest_hits[0][2]
        for rel, ln, ver in nextest_hits:
            if ver != nextest_expected:
                errors.append(f"{rel}:{ln} pins cargo-nextest {ver}, expected {nextest_expected}")

    # Validate appimagetool version and SHA-256 parity between Dockerfile.linux and package-appimage/action.yml.
    appimg_action = root / ".github" / "actions" / "package-appimage" / "action.yml"
    appimg_ver_hits: list[tuple[str, int, str]] = []
    appimg_sha_hits: list[tuple[str, int, str]] = []
    appimg_sources: list[tuple[str, str]] = []
    if df_text:
        appimg_sources.append((".github/ci/Dockerfile.linux", df_text))
    if appimg_action.is_file():
        appimg_sources.append(
            (
                ".github/actions/package-appimage/action.yml",
                appimg_action.read_text(encoding="utf-8"),
            )
        )
    for rel, text in appimg_sources:
        for ln, line in enumerate(text.splitlines(), 1):
            app_vers, app_shas = _scan_appimagetool_line(line)
            for ver in app_vers:
                appimg_ver_hits.append((rel, ln, ver))
            for sha in app_shas:
                appimg_sha_hits.append((rel, ln, sha))
    if appimg_ver_hits:
        expected_ver = appimg_ver_hits[0][2]
        for rel, ln, ver in appimg_ver_hits:
            if ver != expected_ver:
                errors.append(
                    f"{rel}:{ln} pins appimagetool version {ver}, expected {expected_ver}"
                )
    if appimg_sha_hits:
        expected_sha = appimg_sha_hits[0][2]
        for rel, ln, sha in appimg_sha_hits:
            if sha != expected_sha:
                errors.append(
                    f"{rel}:{ln} pins appimagetool SHA-256 {sha}, expected {expected_sha}"
                )

    # Cross-check taiki-e/install-action `tool: <name>@<ver>` pins against adjacent
    # `actions/cache/restore` and immediately-following `actions/cache/save`
    # `key: tool-<name>-<ver>-...` keys in both `.github/workflows/*.yml` and
    # `.github/actions/*/action.yml`, using YAML step boundaries rather than a fixed
    # line-distance cutoff.
    for wf in scan_files:
        rel = wf.relative_to(root).as_posix()
        step_indent: int | None = None
        step_is_restore = False
        step_is_save = False
        step_is_install = False
        step_restore_cache: tuple[int, str, str] | None = None
        prev_step_restore_cache: tuple[int, str, str] | None = None
        step_pin: tuple[int, str, str] | None = None
        prev_step_pin: tuple[int, str, str] | None = None
        for ln, line in enumerate(wf.read_text(encoding="utf-8").splitlines(), 1):
            stripped = line.lstrip()
            if not stripped or stripped.startswith("#"):
                continue
            indent = len(line) - len(stripped)
            if re.match(r"^-\s+", stripped) and (step_indent is None or indent <= step_indent):
                if step_indent is not None and indent < step_indent:
                    prev_step_pin = None
                    prev_step_restore_cache = None
                else:
                    prev_step_pin = step_pin
                    prev_step_restore_cache = step_restore_cache
                step_indent = indent
                step_is_restore = False
                step_is_save = False
                step_is_install = False
                step_restore_cache = None
                step_pin = None
            elif step_indent is not None and indent < step_indent:
                step_indent = None
                step_is_restore = False
                step_is_save = False
                step_is_install = False
                step_restore_cache = None
                prev_step_restore_cache = None
                step_pin = None
                prev_step_pin = None
                continue

            if _CACHE_RESTORE_USES_RE.match(line):
                step_is_restore = True
                prev_step_pin = None
                continue
            if _CACHE_SAVE_USES_RE.match(line):
                step_is_save = True
                continue
            km = _INSTALL_ACTION_CACHE_KEY_RE.match(line)
            if km:
                cache_name, cache_ver = km.group(1), km.group(2)
                if step_is_save and prev_step_pin is not None:
                    pin_ln, tool_name, tool_ver = prev_step_pin
                    if cache_name == tool_name or cache_name == f"cargo-{tool_name}":
                        if cache_ver != tool_ver:
                            errors.append(
                                f"{rel}:{pin_ln} installs {tool_name}@{tool_ver}, "
                                f"but trailing save cache key at line {ln} uses "
                                f"tool-{cache_name}-{cache_ver}"
                            )
                        prev_step_pin = None
                        continue
                    prev_step_pin = None
                elif step_is_restore:
                    step_restore_cache = (ln, cache_name, cache_ver)
                continue
            if _INSTALL_ACTION_USES_RE.match(line):
                step_is_install = True
                continue
            tm = _INSTALL_ACTION_TOOL_RE.match(line)
            if tm and step_is_install:
                tool_name, tool_ver = tm.group(1), tm.group(2)
                if prev_step_restore_cache is not None:
                    cache_ln, cache_name, cache_ver = prev_step_restore_cache
                    if cache_name == tool_name or cache_name == f"cargo-{tool_name}":
                        if cache_ver != tool_ver:
                            errors.append(
                                f"{rel}:{ln} installs {tool_name}@{tool_ver}, "
                                f"but adjacent cache key at line {cache_ln} uses "
                                f"tool-{cache_name}-{cache_ver}"
                            )
                        prev_step_restore_cache = None
                step_pin = (ln, tool_name, tool_ver)
                step_is_install = False

    # Cross-check actionlint curl download URL/archive versions against its restore/save
    # `key: tool-actionlint-<ver>-...` cache keys in both `.github/workflows/*.yml`
    # and `.github/actions/*/action.yml`.
    if scan_files:
        actionlint_url_hits: list[tuple[str, int, str]] = []
        actionlint_cache_hits: list[tuple[str, int, str]] = []
        for wf in scan_files:
            rel = wf.relative_to(root).as_posix()
            for ln, line in enumerate(wf.read_text(encoding="utf-8").splitlines(), 1):
                al_vers, al_cache = _scan_actionlint_line(line)
                for ver in al_vers:
                    actionlint_url_hits.append((rel, ln, ver))
                if al_cache is not None:
                    actionlint_cache_hits.append((rel, ln, al_cache))
        if actionlint_url_hits:
            expected_al = actionlint_url_hits[0][2]
            for rel, ln, ver in actionlint_url_hits:
                if ver != expected_al:
                    errors.append(f"{rel}:{ln} pins actionlint {ver}, expected {expected_al}")
            for rel, ln, ver in actionlint_cache_hits:
                if ver != expected_al:
                    errors.append(
                        f"{rel}:{ln} uses cache key tool-actionlint-{ver}, "
                        f"expected {expected_al} (from actionlint download URL)"
                    )

    errors.extend(_check_tool_versions_toml(root, df_text, scan_files))
    errors.extend(check_typos_paths_parity(root))
    errors.extend(check_signing_steps(root))
    errors.extend(check_hook_cache_key_parity(root))
    errors.extend(check_action_sha_pinning(root))

    return errors
