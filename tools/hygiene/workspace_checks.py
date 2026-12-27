"""Workspace structure, docs, script paths, CI, catalog, and parity hygiene checks."""

from __future__ import annotations

import pathlib
import re
import sys
import tomllib
from urllib.parse import unquote

_TOOLS_DIR = str(pathlib.Path(__file__).resolve().parent.parent)
if _TOOLS_DIR not in sys.path:
    sys.path.insert(0, _TOOLS_DIR)

import workspace_graph as wg  # noqa: E402

from .common import (  # noqa: E402
    CI_IMAGE_TAG_RE,
    DOC_PATH_EXT_RE,
    ROOT_DOC_FILES,
    STALE_SCRIPT_PATH_RE,
    _extract_rust_block,
    _scan_rust_line,
    _strip_rust_line_comments,
    read_cached_lines,
)


def _collect_doc_files(root: pathlib.Path, members: list[str] | None = None) -> list[pathlib.Path]:
    """Return all repo Markdown docs scanned by `check_doc_paths` and `check_doc_links`."""
    doc_files: list[pathlib.Path] = []
    for name in ROOT_DOC_FILES:
        p = root / name
        if p.is_file():
            doc_files.append(p)
    if members is not None:
        for member in sorted(members):
            p = root / member / "AGENTS.md"
            if p.is_file():
                doc_files.append(p)
    else:
        doc_files.extend(sorted(p for p in root.glob("crates/*/*/AGENTS.md") if p.is_file()))
    docs_dir = root / "docs"
    if docs_dir.is_dir():
        doc_files.extend(sorted(p for p in docs_dir.rglob("*.md") if p.is_file()))
    github_dir = root / ".github"
    if github_dir.is_dir():
        doc_files.extend(sorted(p for p in github_dir.rglob("*.md") if p.is_file()))
    return doc_files


def check_doc_paths(root: pathlib.Path, members: list[str]) -> list[str]:
    """Verify repo-relative and shorthand crate paths in Markdown docs exist."""
    leaf_to_member: dict[str, str] = {}
    for m in members:
        leaf = m.rsplit("/", 1)[-1]
        if leaf != m:
            leaf_to_member[leaf] = m
    known_prefixes = (
        set(members)
        | set(leaf_to_member.keys())
        | {"crates", "tools", "tests", "vendor", "docs", ".github"}
    )
    prefixes = sorted(known_prefixes, key=len, reverse=True)
    alt = "|".join(re.escape(p) for p in prefixes)
    path_re = re.compile(
        rf"(?<![A-Za-z0-9_./\\-])(?:{alt})[\\/][A-Za-z0-9_./\\-]+{DOC_PATH_EXT_RE}"
    )
    backtick_re = re.compile(r"`([A-Za-z0-9_./\\-]+/[A-Za-z0-9_./\\-]*)`")

    def _path_exists(target: str) -> bool:
        if (root / target).exists():
            return True
        if target in leaf_to_member and (root / leaf_to_member[target]).exists():
            return True
        if "/" in target:
            top, rest = target.split("/", 1)
            mapped = leaf_to_member.get(top)
            if mapped and (root / mapped / rest).exists():
                return True
        return False

    doc_files = _collect_doc_files(root, members)

    def _scan_lines(rel_doc: str, lines: list[tuple[int, str]], errors: list[str]) -> None:
        for ln, line in lines:
            seen: set[str] = set()
            for m in path_re.finditer(line):
                target = m.group(0).replace("\\", "/")
                if target in seen:
                    continue
                seen.add(target)
                if not _path_exists(target):
                    errors.append(f"{rel_doc}:{ln}: broken path `{target}`")
            for m in backtick_re.finditer(line):
                raw = m.group(1).replace("\\", "/")
                if any(tok in raw for tok in ("*", "<", ">", "...")) or raw.startswith("/"):
                    continue
                target = raw.rstrip("/")
                if not target or target in seen or ".." in target.split("/"):
                    continue
                top = target.split("/", 1)[0]
                if top not in known_prefixes:
                    continue
                seen.add(target)
                if not _path_exists(target):
                    errors.append(f"{rel_doc}:{ln}: broken path `{raw}`")

    errors: list[str] = []
    for doc in doc_files:
        rel_doc = doc.relative_to(root).as_posix()
        _scan_lines(
            rel_doc,
            list(enumerate(doc.read_text(encoding="utf-8").splitlines(), 1)),
            errors,
        )

    env_rs = root / "crates" / "core" / "protocol" / "src" / "env.rs"
    if env_rs.is_file():
        doc_lines = [
            (ln, line)
            for ln, line in enumerate(env_rs.read_text(encoding="utf-8").splitlines(), 1)
            if line.lstrip().startswith(("///", "//!"))
        ]
        _scan_lines("crates/core/protocol/src/env.rs", doc_lines, errors)

    for member in sorted(members):
        for fname in ("lib.rs", "main.rs"):
            crate_root = root / member / "src" / fname
            if not crate_root.is_file():
                continue
            rel = crate_root.relative_to(root).as_posix()
            if rel == "crates/core/protocol/src/env.rs":
                continue
            doc_lines = [
                (ln, line)
                for ln, line in enumerate(crate_root.read_text(encoding="utf-8").splitlines(), 1)
                if line.lstrip().startswith("//!")
            ]
            if doc_lines:
                _scan_lines(rel, doc_lines, errors)

    return errors


_MD_FENCE_RE = re.compile(r"^\s{0,3}(`{3,}|~{3,})")
_MD_INLINE_CODE_RE = re.compile(r"`+[^`]*`+")
_MD_HEADING_RE = re.compile(r"^\s{0,3}#{1,6}\s+(.+?)\s*#*\s*$")
_MD_LINK_RE = re.compile(r"\[[^\]]*\]\((<[^>]+>|[^)\s]+)(?:\s+[\"'][^\"']*[\"'])?\)")
_EXTERNAL_URL_RE = re.compile(r"^(?:https?|mailto|ftp|data|tel):", re.IGNORECASE)
_GITHUB_TAB_REL_RE = re.compile(
    r"^(?:\.\./){2,}(?:issues|releases|pulls|actions|discussions|wiki)(?:[/?#].*)?$"
)


def _github_heading_slug(text: str) -> str:
    """Convert a Markdown heading string to a GitHub-style anchor slug."""
    cleaned = _MD_LINK_RE.sub(lambda m: m.group(0)[1 : m.group(0).find("]")], text)
    cleaned = cleaned.replace("`", "").strip().lower()
    cleaned = re.sub(r"[^\w\s-]", "", cleaned)
    return cleaned.replace(" ", "-")


def _step_md_fence(
    line: str, fence_char: str | None, fence_len: int
) -> tuple[str | None, int, bool]:
    """Advance Markdown fenced code-block state; return `(char, len, skip_line)`."""
    fm = _MD_FENCE_RE.match(line)
    if fm:
        marker = fm.group(1)
        if fence_char is None:
            return marker[0], len(marker), True
        if marker[0] == fence_char and len(marker) >= fence_len:
            return None, 0, True
        return fence_char, fence_len, True
    return fence_char, fence_len, fence_char is not None


def _extract_heading_slugs(md_path: pathlib.Path) -> set[str]:
    """Return all deduplicated GitHub-style heading anchor slugs in a Markdown file."""
    slugs: set[str] = set()
    counts: dict[str, int] = {}
    fence_char: str | None = None
    fence_len = 0
    for line in md_path.read_text(encoding="utf-8").splitlines():
        fence_char, fence_len, skip = _step_md_fence(line, fence_char, fence_len)
        if skip:
            continue
        hm = _MD_HEADING_RE.match(line)
        if not hm:
            continue
        base = _github_heading_slug(hm.group(1))
        if not base:
            continue
        idx = counts.get(base, 0)
        counts[base] = idx + 1
        slug = base if idx == 0 else f"{base}-{idx}"
        slugs.add(slug)
    return slugs


def check_doc_links(root: pathlib.Path, members: list[str] | None = None) -> list[str]:
    """Verify relative Markdown links and `#heading` anchors across repo docs."""
    doc_files = _collect_doc_files(root, members)

    slug_cache: dict[pathlib.Path, set[str]] = {}
    errors: list[str] = []
    for doc in doc_files:
        rel_doc = doc.relative_to(root).as_posix()
        fence_char: str | None = None
        fence_len = 0
        for ln, line in enumerate(doc.read_text(encoding="utf-8").splitlines(), 1):
            fence_char, fence_len, skip = _step_md_fence(line, fence_char, fence_len)
            if skip:
                continue
            scrubbed = _MD_INLINE_CODE_RE.sub("", line)
            for lm in _MD_LINK_RE.finditer(scrubbed):
                raw_target = lm.group(1).strip()
                if raw_target.startswith("<") and raw_target.endswith(">"):
                    raw_target = raw_target[1:-1].strip()
                if not raw_target or _EXTERNAL_URL_RE.match(raw_target):
                    continue
                # Skip fork-safe GitHub repo-tab links (e.g. `../../issues` from README.md).
                if _GITHUB_TAB_REL_RE.match(raw_target):
                    continue
                path_part, _, anchor = raw_target.partition("#")
                path_part = unquote(path_part.split("?", 1)[0])
                anchor = unquote(anchor)
                if not path_part:
                    if not anchor:
                        continue
                    target_path = doc.resolve()
                else:
                    target_path = (doc.parent / path_part).resolve()
                    if not target_path.exists():
                        errors.append(f"{rel_doc}:{ln}: broken link `{raw_target}`")
                        continue
                if anchor and target_path.is_file() and target_path.suffix.lower() == ".md":
                    if target_path not in slug_cache:
                        slug_cache[target_path] = _extract_heading_slugs(target_path)
                    if anchor.lower() not in slug_cache[target_path]:
                        errors.append(f"{rel_doc}:{ln}: broken anchor `{raw_target}`")
    return errors


def check_script_paths(root: pathlib.Path) -> list[str]:
    """Flag stale `launcher/` path references in `tools/*.ps1`, `tools/*.py`, `tools/hygiene/*.py`, `tools/verify/*.py`, and `tools/workspace_graph/*.py`."""
    tools_dir = root / "tools"
    if not tools_dir.is_dir():
        return []
    sub_scripts: list[pathlib.Path] = []
    for subdir_name in ("hygiene", "verify", "workspace_graph"):
        subdir = tools_dir / subdir_name
        if subdir.is_dir():
            sub_scripts.extend(
                sorted(
                    f for f in subdir.glob("*.py") if f.is_file() and not f.name.startswith("test_")
                )
            )
    scripts = sorted(
        [
            *(
                f
                for pattern in ("*.ps1", "*.py")
                for f in tools_dir.glob(pattern)
                if f.is_file() and not f.name.startswith("test_")
            ),
            *sub_scripts,
        ]
    )
    errors: list[str] = []
    for f in scripts:
        rel = f.relative_to(root).as_posix()
        for ln, line in enumerate(f.read_text(encoding="utf-8").splitlines(), 1):
            if STALE_SCRIPT_PATH_RE.search(line):
                errors.append(f"{rel}:{ln}: stale launcher/ path reference ({line.strip()})")
    return errors


_ENV_CONST_RE = re.compile(
    r'(?m)^\s*pub\s+const\s+([A-Z][A-Z0-9_]*)\s*:\s*&str\s*=\s*"(PEERPARTY_[A-Z0-9_]*)"\s*;'
)


_ENV_DOC_CONST_RE = re.compile(r"`([A-Z][A-Z0-9_]*)`")
_ENV_DOC_VAR_RE = re.compile(r"`(PEERPARTY_[A-Z0-9_]+)`")


def check_env_vars_doc(root: pathlib.Path) -> list[str]:
    """Verify `docs/env-vars.md` and `protocol/src/env.rs` stay bidirectionally in sync."""
    env_rs = root / "crates" / "core" / "protocol" / "src" / "env.rs"
    env_doc = root / "docs" / "env-vars.md"
    if not env_rs.is_file():
        return []
    if not env_doc.is_file():
        return ["Missing docs/env-vars.md (expected reference for crates/core/protocol/src/env.rs)"]
    doc_text = env_doc.read_text(encoding="utf-8")
    code_consts: dict[str, str] = {}
    for m in _ENV_CONST_RE.finditer(env_rs.read_text(encoding="utf-8")):
        code_consts[m.group(1)] = m.group(2)
    code_vars = set(code_consts.values())

    errors: list[str] = []
    doc_consts: set[str] = set()
    seen_stale_consts: set[str] = set()
    seen_stale_vars: set[str] = set()
    for ln, line in enumerate(doc_text.splitlines(), 1):
        stripped = line.strip()
        if stripped.startswith("|") and not stripped.startswith("| ---"):
            cells = [c.strip() for c in stripped.strip("|").split("|")]
            if cells and cells[0] not in ("Constant", "Variable"):
                for m in _ENV_DOC_CONST_RE.finditer(cells[0]):
                    const_name = m.group(1)
                    doc_consts.add(const_name)
                    if const_name not in code_consts and const_name not in seen_stale_consts:
                        seen_stale_consts.add(const_name)
                        errors.append(
                            f"docs/env-vars.md:{ln}: stale constant `{const_name}` not found in crates/core/protocol/src/env.rs"
                        )
        for m in _ENV_DOC_VAR_RE.finditer(line):
            var_name = m.group(1)
            # Skip wildcard/prefix mentions (e.g. `PEERPARTY_MODE_` or `PEERPARTY_NAKAMA*`).
            after = line[m.end() :]
            if after.startswith("*") or var_name.endswith("_"):
                continue
            if var_name not in code_vars and var_name not in seen_stale_vars:
                seen_stale_vars.add(var_name)
                errors.append(
                    f"docs/env-vars.md:{ln}: stale variable `{var_name}` not found in crates/core/protocol/src/env.rs"
                )
    for const_name, var_name in code_consts.items():
        if const_name not in doc_consts:
            errors.append(
                f"docs/env-vars.md: missing constant `{const_name}` ({var_name}) from table rows"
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


_NEXTEST_DOCKERFILE_RE = re.compile(r'NEXTEST_VERSION\s*=\s*"([^"]+)"')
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

    for wf in scan_files:
        rel = wf.relative_to(root).as_posix()
        for ln, line in enumerate(wf.read_text(encoding="utf-8").splitlines(), 1):
            for m in CI_IMAGE_TAG_RE.finditer(line):
                tag = m.group(1)
                if tag == "latest" or "${{" in tag:
                    continue
                if tag != channel:
                    errors.append(
                        f"{rel}:{ln} pins peerparty-ci-linux:{tag}, expected {channel} (from rust-toolchain.toml)"
                    )

    dockerfile = root / ".github" / "ci" / "Dockerfile.linux"
    df_text = dockerfile.read_text(encoding="utf-8") if dockerfile.is_file() else ""
    if df_text:
        for ln, line in enumerate(df_text.splitlines(), 1):
            m = re.match(r"^\s*ARG\s+RUST_CHANNEL\s*=\s*([^\s#]+)", line)
            if m:
                ver = m.group(1).strip("\"'")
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
            m = _NEXTEST_DOCKERFILE_RE.search(line)
            if m:
                ver = m.group(1)
                nextest_hits.append((".github/ci/Dockerfile.linux", ln, ver))
                if nextest_expected is None:
                    nextest_expected = ver
    for rel in (".github/workflows/ci.yml", ".github/workflows/release.yml"):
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
            for m in _APPIMAGETOOL_URL_RE.finditer(line):
                appimg_ver_hits.append((rel, ln, m.group(1)))
            for m in _APPIMAGETOOL_SHA_RE.finditer(line):
                appimg_sha_hits.append((rel, ln, m.group(1).lower()))
            for m in _APPIMAGETOOL_CACHE_KEY_RE.finditer(line):
                appimg_ver_hits.append((rel, ln, m.group(1)))
                appimg_sha_hits.append((rel, ln, m.group(2).lower()))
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
                for pat in (_ACTIONLINT_URL_RE, _ACTIONLINT_ARCHIVE_RE):
                    for m in pat.finditer(line):
                        actionlint_url_hits.append((rel, ln, m.group(1)))
                cm = _ACTIONLINT_CACHE_KEY_RE.match(line)
                if cm:
                    actionlint_cache_hits.append((rel, ln, cm.group(1)))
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

    return errors


def _parse_hub_modules(hub_text: str, table_name: str) -> list[str]:
    """Extract top-level module names from `pub static <table_name>: ... = &[ &crate::<mod>::... ];`."""
    m = re.search(rf"pub\s+static\s+{re.escape(table_name)}\s*:[^=]+=\s*&\[", hub_text)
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
    return re.findall(r"&crate::([a-z_][a-z0-9_]*)::", "\n".join(code_lines))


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

    for missing in sorted(https_expected - hub_https):
        errors.append(f"hook/src/hub/mod.rs: HTTPS missing catalog uses_https layer `{missing}`")
    for extra in sorted(hub_https - https_expected):
        errors.append(
            f"hook/src/hub/mod.rs: HTTPS has layer `{extra}` not marked uses_https in catalog.rs"
        )
    for missing in sorted(hub_https - hub_dns):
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
            missing = sorted(set(variants) - set(all_variants))
            extra = sorted(set(all_variants) - set(variants))
            if missing:
                errors.append(
                    f"protocol/src/detect.rs: DetectedSdk::ALL missing {', '.join(missing)}"
                )
            if extra:
                errors.append(
                    f"protocol/src/detect.rs: DetectedSdk::ALL has unknown {', '.join(extra)}"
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


_LOCALE_PLURAL_SUFFIX_RE = re.compile(r"\.(?:zero|one|two|few|many|other)$")
_STALE_DOC_LAUNCHER_SRC_RE = re.compile(
    r"(?<![A-Za-z0-9_./\\-])(?:launcher(?:_[a-z]+)?|app)[\\/]src[\\/]"
)


def _parse_locale_keys(path: pathlib.Path) -> tuple[set[str], list[str]]:
    """Parse base message keys from a locale `.txt` file, ignoring blank lines and `#` comments.

    CLDR plural suffixes (`.zero`, `.one`, `.two`, `.few`, `.many`, `.other`) are stripped so
    CJK (`.other`-only) and Slavic (`.one`/`.few`/`.many`) locales compare cleanly against `en.txt`.
    Exact duplicate keys are reported separately.
    """
    raw_keys: set[str] = set()
    base_keys: set[str] = set()
    dups: list[str] = []
    for raw_line in path.read_text(encoding="utf-8").splitlines():
        line = raw_line.strip()
        if not line or line.startswith("#") or "=" not in line:
            continue
        key = line.split("=", 1)[0].strip()
        if not key:
            continue
        if key in raw_keys:
            dups.append(key)
        raw_keys.add(key)
        base_keys.add(_LOCALE_PLURAL_SUFFIX_RE.sub("", key))
    return base_keys, dups


def check_locale_sync(root: pathlib.Path) -> list[str]:
    """Verify all locale files under `crates/app/rt/locales/*.txt` cover identical base message keys."""
    locales_dir = root / "crates" / "app" / "rt" / "locales"
    if not locales_dir.is_dir():
        return []
    files = sorted(p for p in locales_dir.glob("*.txt") if p.is_file())
    if not files:
        return []
    ref_path = locales_dir / "en.txt"
    if not ref_path.is_file():
        return ["crates/app/rt/locales/en.txt: missing reference locale file"]
    ref_keys, ref_dups = _parse_locale_keys(ref_path)
    errors: list[str] = []
    if ref_dups:
        errors.append(
            f"crates/app/rt/locales/en.txt: duplicate keys: {', '.join(sorted(set(ref_dups)))}"
        )
    for f in files:
        if f == ref_path:
            continue
        rel = f.relative_to(root).as_posix()
        keys, dups = _parse_locale_keys(f)
        if dups:
            errors.append(f"{rel}: duplicate keys: {', '.join(sorted(set(dups)))}")
        missing = sorted(ref_keys - keys)
        extra = sorted(keys - ref_keys)
        if missing:
            errors.append(f"{rel}: missing keys vs en.txt: {', '.join(missing)}")
        if extra:
            errors.append(f"{rel}: extra keys vs en.txt: {', '.join(extra)}")
    return errors


def check_stale_doc_comments(root: pathlib.Path) -> list[str]:
    """Flag retired launcher or app source path references in doc comments and GLSL comments under `crates/`."""
    crates_dir = root / "crates"
    if not crates_dir.is_dir():
        return []
    errors: list[str] = []
    for f in sorted(crates_dir.rglob("*.rs")):
        rel = f.relative_to(root).as_posix()
        for ln, line in enumerate(read_cached_lines(f), 1):
            stripped = line.lstrip()
            if stripped.startswith(("///", "//!")) and _STALE_DOC_LAUNCHER_SRC_RE.search(stripped):
                errors.append(
                    f"{rel}:{ln}: stale retired launcher or app path in doc comment ({stripped})"
                )
    shader_files = sorted(
        p
        for pattern in ("*.glsl", "*.vert", "*.frag")
        for p in crates_dir.rglob(pattern)
        if p.is_file()
    )
    for f in shader_files:
        rel = f.relative_to(root).as_posix()
        for ln, line in enumerate(f.read_text(encoding="utf-8").splitlines(), 1):
            stripped = line.lstrip()
            if stripped.startswith("//") and _STALE_DOC_LAUNCHER_SRC_RE.search(stripped):
                errors.append(
                    f"{rel}:{ln}: stale retired launcher or app path in shader comment ({stripped})"
                )
    return errors
