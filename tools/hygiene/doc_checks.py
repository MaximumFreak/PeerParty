"""Documentation, Markdown link, env-vars doc, locale, and doc-comment hygiene checks."""

from __future__ import annotations

import pathlib
import re
import tomllib
from urllib.parse import unquote

from .common import (
    DOC_PATH_EXT_RE,
    ROOT_DOC_FILES,
    read_cached_lines,
    read_cached_text,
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
    bare_rs_re = re.compile(r"`([A-Za-z0-9_]+\.rs)`")
    member_set = set(members)
    src_rs_cache: dict[str, set[str]] = {}

    def _crate_src_rs(member: str) -> set[str]:
        cached = src_rs_cache.get(member)
        if cached is not None:
            return cached
        src_dir = root / member / "src"
        names = (
            {p.name for p in src_dir.rglob("*.rs") if p.is_file()} if src_dir.is_dir() else set()
        )
        src_rs_cache[member] = names
        return names

    def _resolve_target(target: str) -> pathlib.Path | None:
        p = root / target
        if p.exists():
            return p
        if target in leaf_to_member and (root / leaf_to_member[target]).exists():
            return root / leaf_to_member[target]
        if "/" in target:
            top, rest = target.split("/", 1)
            mapped = leaf_to_member.get(top)
            if mapped and (root / mapped / rest).exists():
                return root / mapped / rest
        return None

    def _path_exists(target: str) -> bool:
        return _resolve_target(target) is not None

    def _owner_member(rel_doc: str) -> str | None:
        if not rel_doc.endswith("/AGENTS.md"):
            return None
        parent = rel_doc.rsplit("/", 1)[0]
        return parent if parent in member_set else None

    doc_files = _collect_doc_files(root, members)

    def _scan_lines(
        rel_doc: str,
        lines: list[tuple[int, str]],
        errors: list[str],
        owner_member: str | None = None,
    ) -> None:
        for ln, line in lines:
            seen: set[str] = set()
            src_prefix_dirs: list[pathlib.Path] = []
            for m in path_re.finditer(line):
                target = m.group(0).replace("\\", "/")
                if target in seen:
                    continue
                seen.add(target)
                resolved = _resolve_target(target)
                if resolved is None:
                    errors.append(f"{rel_doc}:{ln}: broken path `{target}`")
                elif owner_member is not None and "/src/" in target:
                    base_dir = resolved if resolved.is_dir() else resolved.parent
                    if base_dir not in src_prefix_dirs:
                        src_prefix_dirs.append(base_dir)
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
                resolved = _resolve_target(target)
                if resolved is None:
                    errors.append(f"{rel_doc}:{ln}: broken path `{raw}`")
                elif owner_member is not None and ("/src/" in target or target.endswith("/src")):
                    base_dir = resolved if resolved.is_dir() else resolved.parent
                    if base_dir not in src_prefix_dirs:
                        src_prefix_dirs.append(base_dir)
            if owner_member is not None and src_prefix_dirs:
                owner_rs = _crate_src_rs(owner_member)
                for m in bare_rs_re.finditer(line):
                    fname = m.group(1)
                    if fname in seen or fname == "build.rs":
                        continue
                    seen.add(fname)
                    if any((d / fname).is_file() for d in src_prefix_dirs):
                        continue
                    if fname in owner_rs:
                        continue
                    errors.append(f"{rel_doc}:{ln}: broken path `{fname}`")

    errors: list[str] = []
    for doc in doc_files:
        rel_doc = doc.relative_to(root).as_posix()
        _scan_lines(
            rel_doc,
            list(enumerate(doc.read_text(encoding="utf-8").splitlines(), 1)),
            errors,
            owner_member=_owner_member(rel_doc),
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


_AGENTS_SYMBOL_RE = re.compile(
    r"`([A-Za-z_][A-Za-z0-9_]*(?:::[A-Za-z_][A-Za-z0-9_]*)+)(?:\([^)]*\))?`"
)
_RUST_PUB_ITEM_RE = re.compile(
    r"(?m)^\s*(?:pub(?:\s*\([^)]*\))?\s+)?"
    r"(?:async\s+|const\s+|unsafe\s+)*"
    r"(?:fn|struct|enum|trait|type|const|static|mod)\s+([A-Za-z_][A-Za-z0-9_]*)\b"
)
_RUST_MACRO_RULES_RE = re.compile(r"(?m)^\s*macro_rules!\s+([A-Za-z_][A-Za-z0-9_]*)\b")
_RUST_PUB_USE_RE = re.compile(r"(?m)^\s*pub(?:\s*\([^)]*\))?\s+use\s+([^;]+);")
_IGNORED_SYMBOL_ROOTS = frozenset(
    {
        "std",
        "core",
        "alloc",
        "clippy",
        "rustc",
        "rustdoc",
        "tokio",
        "windows",
        "winapi",
        "serde",
        "tracing",
        "log",
        "self",
        "super",
        "env",
        "fs",
        "io",
        "net",
        "path",
        "sync",
        "thread",
        "time",
        "mem",
        "ptr",
        "fmt",
        "ops",
        "cmp",
        "str",
        "vec",
        "collections",
        "ffi",
        "os",
    }
)


def _extract_pub_use_names(use_expr: str) -> set[str]:
    """Extract exported symbol names from a `pub use ...;` path expression."""
    names: set[str] = set()
    cleaned = re.sub(r"//.*", "", use_expr).strip()
    if "{" in cleaned and "}" in cleaned:
        inner = cleaned[cleaned.find("{") + 1 : cleaned.rfind("}")]
        for part in inner.split(","):
            tok = part.strip()
            if not tok or tok in ("self", "*"):
                continue
            if " as " in tok:
                alias = tok.rsplit(" as ", 1)[1].strip()
                if alias and alias != "_":
                    names.add(alias)
            else:
                last = tok.rsplit("::", 1)[-1].strip()
                if last and last != "*" and last != "self":
                    names.add(last)
    elif " as " in cleaned:
        alias = cleaned.rsplit(" as ", 1)[1].strip()
        if alias and alias != "_":
            names.add(alias)
    else:
        last = cleaned.rsplit("::", 1)[-1].strip()
        if last and last != "*" and last != "self":
            names.add(last)
    return names


def _build_workspace_symbol_index(
    root: pathlib.Path, members: list[str]
) -> tuple[
    dict[str, str],
    dict[str, set[str]],
    dict[str, set[str]],
    dict[str, set[str]],
    dict[str, set[str]],
    dict[str, dict[str, set[str]]],
]:
    """Build cached regex symbol/module index across workspace crates."""
    crate_to_member: dict[str, str] = {}
    crate_modules: dict[str, set[str]] = {}
    crate_symbols: dict[str, set[str]] = {}
    global_mod_symbols: dict[str, set[str]] = {}
    mod_children: dict[str, set[str]] = {}
    crate_mod_children: dict[str, dict[str, set[str]]] = {}

    for member in members:
        member_dir = root / member
        leaf = member.rsplit("/", 1)[-1]
        crate_to_member[leaf] = member
        manifest = member_dir / "Cargo.toml"
        if manifest.is_file():
            try:
                data = tomllib.loads(read_cached_text(manifest))
                pkg_name = data.get("package", {}).get("name")
                if isinstance(pkg_name, str) and pkg_name:
                    crate_to_member[pkg_name] = member
            except tomllib.TOMLDecodeError:
                pass

        src_dir = member_dir / "src"
        mods: set[str] = set()
        syms: set[str] = set()
        c_mod_children: dict[str, set[str]] = {}
        if src_dir.is_dir():
            for rs_file in sorted(src_dir.rglob("*.rs")):
                if not rs_file.is_file():
                    continue
                rel_src = rs_file.relative_to(src_dir)
                dir_mods = [part for part in rel_src.parts[:-1] if part != "tests"]
                file_mods: set[str] = set(dir_mods)
                mods.update(dir_mods)
                stem = rs_file.stem
                if stem not in ("lib", "main", "mod", "tests"):
                    mods.add(stem)
                    file_mods.add(stem)
                    mod_chain = [*dir_mods, stem]
                else:
                    mod_chain = list(dir_mods)
                if mod_chain:
                    c_mod_children.setdefault("", set()).add(mod_chain[0])
                for parent_mod, child_mod in zip(mod_chain, mod_chain[1:], strict=False):
                    mod_children.setdefault(parent_mod, set()).add(child_mod)
                    c_mod_children.setdefault(parent_mod, set()).add(child_mod)
                text = read_cached_text(rs_file)
                file_syms: set[str] = set()
                for m in _RUST_PUB_ITEM_RE.finditer(text):
                    name = m.group(1)
                    syms.add(name)
                    file_syms.add(name)
                for m in _RUST_MACRO_RULES_RE.finditer(text):
                    name = m.group(1)
                    syms.add(name)
                    file_syms.add(name)
                for m in _RUST_PUB_USE_RE.finditer(text):
                    for name in _extract_pub_use_names(m.group(1)):
                        syms.add(name)
                        file_syms.add(name)
                if mod_chain:
                    mod_children.setdefault(mod_chain[-1], set()).update(file_syms)
                    c_mod_children.setdefault(mod_chain[-1], set()).update(file_syms)
                else:
                    c_mod_children.setdefault("", set()).update(file_syms)
                if stem not in ("lib", "main", "mod", "tests"):
                    global_mod_symbols.setdefault(stem, set()).update(file_syms)
                elif len(rel_src.parts) >= 2 and rel_src.parts[-2] != "tests":
                    parent_mod = rel_src.parts[-2]
                    global_mod_symbols.setdefault(parent_mod, set()).update(file_syms)
                for m_name in file_mods:
                    global_mod_symbols.setdefault(m_name, set()).update(file_syms)
        crate_modules[member] = mods
        crate_symbols[member] = syms
        crate_mod_children[member] = c_mod_children

    return (
        crate_to_member,
        crate_modules,
        crate_symbols,
        global_mod_symbols,
        mod_children,
        crate_mod_children,
    )


def _crate_path_exists(
    rest: list[str],
    mods: set[str],
    syms: set[str],
    c_mod_children: dict[str, set[str]],
) -> bool:
    """Validate a crate-qualified path `rest` using per-crate parent->child `mod_children`."""
    if not rest:
        return True
    inter_ok = all(s in mods for s in rest[:-1])
    leaf_ok = rest[-1] in syms or rest[-1] in mods
    if not (inter_ok and leaf_ok):
        return False
    # Check parent->child chain inside this crate when children are indexed for the parent.
    parent = ""
    for i, seg in enumerate(rest):
        children = c_mod_children.get(parent)
        if children is not None and seg not in children:
            return False
        if i < len(rest) - 1:
            parent = seg
    return True


def check_agents_symbols(root: pathlib.Path, members: list[str]) -> list[str]:
    """Verify backticked qualified Rust symbol paths in `AGENTS.md` files exist."""
    agents_files: list[tuple[pathlib.Path, str | None]] = []
    root_agents = root / "AGENTS.md"
    if root_agents.is_file():
        agents_files.append((root_agents, None))
    for member in sorted(members):
        p = root / member / "AGENTS.md"
        if p.is_file():
            agents_files.append((p, member))
    if not agents_files:
        return []

    (
        crate_to_member,
        crate_modules,
        crate_symbols,
        global_mod_symbols,
        mod_children,
        crate_mod_children,
    ) = _build_workspace_symbol_index(root, members)
    errors: list[str] = []

    for doc_path, owner_member in agents_files:
        rel_doc = doc_path.relative_to(root).as_posix()
        fence_char: str | None = None
        fence_len = 0
        for ln, line in enumerate(doc_path.read_text(encoding="utf-8").splitlines(), 1):
            fence_char, fence_len, skip = _step_md_fence(line, fence_char, fence_len)
            if skip:
                continue
            seen: set[str] = set()
            for m in _AGENTS_SYMBOL_RE.finditer(line):
                raw = m.group(1)
                if raw in seen:
                    continue
                seen.add(raw)
                segs = raw.split("::")
                head = segs[0]
                if head in _IGNORED_SYMBOL_ROOTS:
                    continue
                if head == "crate":
                    if owner_member is None:
                        continue
                    target_member = owner_member
                    mods = crate_modules.get(target_member, set())
                    syms = crate_symbols.get(target_member, set())
                    c_children = crate_mod_children.get(target_member, {})
                    rest = segs[1:]
                    if not _crate_path_exists(rest, mods, syms, c_children):
                        errors.append(f"{rel_doc}:{ln}: stale or unknown symbol `{raw}`")
                    continue
                if head in crate_to_member:
                    target_member = crate_to_member[head]
                    mods = crate_modules.get(target_member, set())
                    syms = crate_symbols.get(target_member, set())
                    c_children = crate_mod_children.get(target_member, {})
                    rest = segs[1:]
                    if not _crate_path_exists(rest, mods, syms, c_children):
                        errors.append(f"{rel_doc}:{ln}: stale or unknown symbol `{raw}`")
                    continue
                if head.islower() and head in global_mod_symbols:
                    inter_ok = all(
                        segs[i + 1] in mod_children.get(segs[i], set())
                        for i in range(len(segs) - 2)
                    )
                    parent = segs[-2]
                    leaf_ok = segs[-1] in global_mod_symbols.get(parent, set()) or (
                        parent in mod_children.get(head, set())
                        and segs[-1] in global_mod_symbols[head]
                    )
                    if not (inter_ok and leaf_ok):
                        errors.append(f"{rel_doc}:{ln}: stale or unknown symbol `{raw}`")

    return errors


def _collect_linked_paths(md_path: pathlib.Path) -> set[pathlib.Path]:
    """Return resolved file paths linked from non-fenced, non-inline-code Markdown links."""
    linked: set[pathlib.Path] = set()
    fence_char: str | None = None
    fence_len = 0
    for line in md_path.read_text(encoding="utf-8").splitlines():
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
            path_part, _, _ = raw_target.partition("#")
            path_part = unquote(path_part.split("?", 1)[0])
            if not path_part:
                continue
            linked.add((md_path.parent / path_part).resolve())
    return linked


def check_doc_index_completeness(root: pathlib.Path) -> list[str]:
    """Verify schemas, top-level docs, design docs, and usage guides are linked in `docs/README.md` and ADRs in `docs/adr/README.md`."""
    errors: list[str] = []
    docs_dir = root / "docs"
    docs_readme = docs_dir / "README.md"
    docs_linked: set[pathlib.Path] | None = None

    def _get_docs_linked() -> set[pathlib.Path]:
        nonlocal docs_linked
        if docs_linked is None:
            docs_linked = _collect_linked_paths(docs_readme)
        return docs_linked

    if docs_dir.is_dir():
        top_md_files = sorted(
            p for p in docs_dir.glob("*.md") if p.is_file() and p.name.lower() != "readme.md"
        )
        if top_md_files and not docs_readme.is_file():
            errors.append("docs/README.md: missing docs index for docs/*.md")
        elif top_md_files:
            linked = _get_docs_linked()
            for doc_file in top_md_files:
                if doc_file.resolve() not in linked:
                    rel = doc_file.relative_to(root).as_posix()
                    errors.append(f"docs/README.md: unindexed doc `{rel}`")

    schemas_dir = docs_dir / "schemas"
    if schemas_dir.is_dir():
        schema_files = sorted(p for p in schemas_dir.glob("*.json") if p.is_file())
        if schema_files and not docs_readme.is_file():
            errors.append("docs/README.md: missing docs index for docs/schemas/*.json")
        elif schema_files:
            linked = _get_docs_linked()
            for schema in schema_files:
                if schema.resolve() not in linked:
                    rel = schema.relative_to(root).as_posix()
                    errors.append(f"docs/README.md: unindexed schema `{rel}`")

    for subdir, label in (("design", "design doc"), ("usage", "usage guide")):
        sub_dir = docs_dir / subdir
        if not sub_dir.is_dir():
            continue
        md_files = sorted(
            p for p in sub_dir.rglob("*.md") if p.is_file() and p.name.lower() != "readme.md"
        )
        if md_files and not docs_readme.is_file():
            errors.append(f"docs/README.md: missing docs index for docs/{subdir}/**/*.md")
        elif md_files:
            linked = _get_docs_linked()
            for doc_file in md_files:
                if doc_file.resolve() not in linked:
                    rel = doc_file.relative_to(root).as_posix()
                    errors.append(f"docs/README.md: unindexed {label} `{rel}`")

    adr_dir = docs_dir / "adr"
    if adr_dir.is_dir():
        adr_files = sorted(
            p for p in adr_dir.glob("*.md") if p.is_file() and p.name.lower() != "readme.md"
        )
        adr_readme = adr_dir / "README.md"
        if adr_files and not adr_readme.is_file():
            errors.append("docs/adr/README.md: missing ADR index for docs/adr/*.md")
        elif adr_files:
            linked = _collect_linked_paths(adr_readme)
            for adr in adr_files:
                if adr.resolve() not in linked:
                    rel = adr.relative_to(root).as_posix()
                    errors.append(f"docs/adr/README.md: unindexed ADR `{rel}`")

    return errors


_DESIGN_TIER2C_COUNT_RE = re.compile(r"\b(\d+)\s+Tier\s+2c\s+crates\b")


def check_design_tier2c_count(root: pathlib.Path) -> list[str]:
    """Verify Tier 2c crate count prose in `docs/design.md` matches the live workspace graph."""
    design_md = root / "docs" / "design.md"
    if not design_md.is_file() or not (root / "Cargo.toml").is_file():
        return []
    import workspace_graph as wg
    from workspace_graph.arch_map import _classify_tiers

    graph = wg.load_workspace(root)
    _, _, _, _, t2c, _ = _classify_tiers(graph)
    expected = len(t2c)
    errors: list[str] = []
    for ln, line in enumerate(read_cached_lines(design_md), 1):
        for m in _DESIGN_TIER2C_COUNT_RE.finditer(line):
            found = int(m.group(1))
            if found != expected:
                errors.append(
                    f"docs/design.md:{ln}: prose claims `{m.group(0)}` "
                    f"but workspace has {expected} Tier 2c crates"
                )
    return errors


def check_stale_doc_launcher_paths(
    root: pathlib.Path, members: list[str] | None = None
) -> list[str]:
    """Flag retired `launcher` or `app/src` path references in live Markdown docs.

    Historical documents (`CHANGELOG.md` and `docs/adr/*.md`) are excluded so
    past design records are not rewritten.
    """
    errors: list[str] = []
    for doc in _collect_doc_files(root, members):
        rel = doc.relative_to(root).as_posix()
        if rel == "CHANGELOG.md" or rel.startswith("docs/adr/"):
            continue
        for ln, line in enumerate(read_cached_lines(doc), 1):
            if _STALE_DOC_LAUNCHER_SRC_RE.search(line):
                errors.append(
                    f"{rel}:{ln}: stale retired launcher/ path reference ({line.strip()})"
                )
    return errors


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


def check_cli_doc_parity(root: pathlib.Path) -> list[str]:
    """Verify `docs/usage/cli.md` covers `env.rs` `PEERPARTY_MODE_*`, `catalog.rs::LAYERS`, `cli.rs::KNOWN_FLAGS`, and `child_env.rs::apply_set`."""
    cli_doc = root / "docs" / "usage" / "cli.md"
    if not cli_doc.is_file():
        return []
    doc_text = cli_doc.read_text(encoding="utf-8")
    errors: list[str] = []

    env_rs = root / "crates" / "core" / "protocol" / "src" / "env.rs"
    if env_rs.is_file():
        mode_services = _MODE_CONST_RE.findall(env_rs.read_text(encoding="utf-8"))
        mode_section = _extract_bullet_section(doc_text, "- `PEERPARTY_MODE_<SERVICE>")
        doc_modes = set(re.findall(r"`([A-Z0-9_]+)`", mode_section))
        missing_modes = sorted(s for s in mode_services if s not in doc_modes)
        if missing_modes:
            errors.append(
                "docs/usage/cli.md: missing PEERPARTY_MODE_<SERVICE> entries vs env.rs: "
                + ", ".join(missing_modes)
            )

    catalog_rs = root / "crates" / "core" / "protocol" / "src" / "catalog.rs"
    if catalog_rs.is_file():
        lm = _LAYERS_BLOCK_RE.search(catalog_rs.read_text(encoding="utf-8"))
        if lm:
            layer_ids = _LAYER_ID_RE.findall(lm.group(1))
            skip_section = _extract_bullet_section(doc_text, "- `PEERPARTY_SKIP=")
            doc_layers = set(re.findall(r"`([a-z0-9_]+)`", skip_section))
            missing_layers = sorted(lid for lid in layer_ids if lid not in doc_layers)
            if missing_layers:
                errors.append(
                    "docs/usage/cli.md: missing PEERPARTY_SKIP layer IDs vs catalog.rs::LAYERS: "
                    + ", ".join(missing_layers)
                )

    cli_rs = root / "crates" / "app" / "app" / "src" / "cli.rs"
    if cli_rs.is_file():
        km = _KNOWN_FLAGS_BLOCK_RE.search(cli_rs.read_text(encoding="utf-8"))
        if km:
            missing_flags = []
            for flag, documented in _KNOWN_FLAG_ENTRY_RE.findall(km.group(1)):
                if documented != "true":
                    continue
                if not re.search(
                    rf"(?<![A-Za-z0-9_-]){re.escape(flag)}(?![A-Za-z0-9_-])", doc_text
                ):
                    missing_flags.append(flag)
            if missing_flags:
                errors.append(
                    "docs/usage/cli.md: missing CLI flags vs cli.rs::KNOWN_FLAGS: "
                    + ", ".join(sorted(missing_flags))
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
