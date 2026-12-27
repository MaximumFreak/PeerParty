"""Documentation, Markdown link, env-vars doc, locale, and doc-comment hygiene checks."""

from __future__ import annotations

import pathlib
import re
from urllib.parse import unquote

from .common import (
    DOC_PATH_EXT_RE,
    ROOT_DOC_FILES,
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
