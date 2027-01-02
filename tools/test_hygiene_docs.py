#!/usr/bin/env python3
"""Unit tests for documentation, link, env-var, locale, and AGENTS symbol hygiene checks."""

from __future__ import annotations

import pathlib
import sys
import tempfile
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import hygiene_check as hc  # noqa: E402


class HygieneDocsTests(unittest.TestCase):
    def test_check_doc_paths(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "base" / "src").mkdir(parents=True)
            (root / "base" / "src" / "own.rs").write_text("// ok\n", encoding="utf-8")
            (root / "docs").mkdir()
            (root / "AGENTS.md").write_text("See `base/src/own.rs`.\n", encoding="utf-8")
            (root / "docs" / "arch.md").write_text("Old `base/src/missing.rs`.\n", encoding="utf-8")
            errs = hc.check_doc_paths(root, ["base"])
            self.assertEqual(errs, ["docs/arch.md:1: broken path `base/src/missing.rs`"])

    def test_check_doc_paths_catches_docs_and_github_prefixes(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "docs").mkdir()
            (root / "docs" / "real.md").write_text("# real\n", encoding="utf-8")
            (root / ".github").mkdir()
            (root / ".github" / "ci.yml").write_text("name: ci\n", encoding="utf-8")
            (root / "AGENTS.md").write_text(
                "Valid `docs/real.md` and `.github/ci.yml`.\n"
                "Broken `docs/missing.md` and `.github/workflows/nope.yml`.\n",
                encoding="utf-8",
            )
            errs = hc.check_doc_paths(root, [])
            self.assertEqual(
                errs,
                [
                    "AGENTS.md:2: broken path `docs/missing.md`",
                    "AGENTS.md:2: broken path `.github/workflows/nope.yml`",
                ],
            )

    def test_check_doc_paths_catches_dirs_extensionless_and_scoped_agents(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "base" / "src").mkdir(parents=True)
            (root / "base" / "src" / "LICENSE-Sample").write_text("MIT\n", encoding="utf-8")
            (root / "base" / "AGENTS.md").write_text(
                "Good dir `base/src/` and file `base/src/LICENSE-Sample`.\n"
                "Skip placeholder `base/src/<mod>/` and `base/src/*.rs`.\n"
                "Bad dir `base/ghost/`.\n",
                encoding="utf-8",
            )
            (root / "AGENTS.md").write_text(
                "Bad extless `base/src/LICENSE-Missing` and retired `launcher/src/`.\n",
                encoding="utf-8",
            )
            errs = hc.check_doc_paths(root, ["base"])
            self.assertEqual(
                errs,
                [
                    "AGENTS.md:1: broken path `base/src/LICENSE-Missing`",
                    "base/AGENTS.md:3: broken path `base/ghost/`",
                ],
            )

    def test_check_doc_paths_contributing_and_shorthand(self) -> None:
        self.assertIn("CONTRIBUTING.md", hc.ROOT_DOC_FILES)
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "crates" / "hooks" / "hook_steam" / "src").mkdir(parents=True)
            (root / "crates" / "hooks" / "hook_steam" / "src" / "ok.rs").write_text(
                "// ok\n", encoding="utf-8"
            )
            (root / "crates" / "app" / "rt" / "locales").mkdir(parents=True)
            (root / "crates" / "app" / "rt" / "locales" / "en.json").write_text(
                "{}\n", encoding="utf-8"
            )
            (root / "CONTRIBUTING.md").write_text(
                "Valid `hook_steam/`, `hook_steam/src/ok.rs`, and `rt/locales/en.json`.\n"
                "Broken `hook_steam/src/nope.rs` and `rt/locales/missing.json`.\n",
                encoding="utf-8",
            )
            members = ["crates/hooks/hook_steam", "crates/app/rt"]
            errs = hc.check_doc_paths(root, members)
            self.assertEqual(
                errs,
                [
                    "CONTRIBUTING.md:2: broken path `hook_steam/src/nope.rs`",
                    "CONTRIBUTING.md:2: broken path `rt/locales/missing.json`",
                ],
            )

    def test_check_doc_paths_validates_toml_yml_and_md(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "crates" / "core" / "demo" / "src").mkdir(parents=True)
            (root / "crates" / "core" / "demo" / "Cargo.toml").write_text("", encoding="utf-8")
            (root / "docs").mkdir()
            (root / "docs" / "guide.md").write_text(
                "See crates/core/demo/Cargo.toml, crates/core/demo/missing.yml, and docs/missing.md.\n"
                "Also tools/missing.toml.\n",
                encoding="utf-8",
            )
            errs = hc.check_doc_paths(root, ["crates/core/demo"])
            self.assertTrue(any("crates/core/demo/missing.yml" in e for e in errs), errs)
            self.assertTrue(any("tools/missing.toml" in e for e in errs), errs)
            self.assertFalse(any("Cargo.toml" in e for e in errs), errs)

    def test_check_doc_paths_scans_github_md_and_env_rs(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / ".github").mkdir()
            (root / ".github" / "PULL_REQUEST_TEMPLATE.md").write_text(
                "Check `tools/missing_pr_helper.py`.\n", encoding="utf-8"
            )
            env_rs = root / "crates" / "core" / "protocol" / "src" / "env.rs"
            env_rs.parent.mkdir(parents=True)
            env_rs.write_text(
                '/// See `tools/missing_env_ref.py`.\nlet _ = "tools/ignored_code_ref.py";\n',
                encoding="utf-8",
            )
            errs = hc.check_doc_paths(root, ["crates/core/protocol"])
            self.assertEqual(
                errs,
                [
                    ".github/PULL_REQUEST_TEMPLATE.md:1: broken path `tools/missing_pr_helper.py`",
                    "crates/core/protocol/src/env.rs:1: broken path `tools/missing_env_ref.py`",
                ],
            )

    def test_check_doc_paths_scans_crate_root_inner_docs(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "crates" / "app" / "demo" / "src"
            src.mkdir(parents=True)
            (src / "real.rs").write_text("// ok\n", encoding="utf-8")
            (src / "lib.rs").write_text(
                "//! Good `crates/app/demo/src/real.rs`.\n"
                "//! Bad `crates/app/demo/src/ghost.rs`.\n",
                encoding="utf-8",
            )
            (src / "main.rs").write_text(
                "//! Also bad `demo/src/missing.rs`.\n"
                "// Not a doc comment: `demo/src/ignored.rs`.\n",
                encoding="utf-8",
            )
            errs = hc.check_doc_paths(root, ["crates/app/demo"])
            self.assertEqual(
                errs,
                [
                    "crates/app/demo/src/lib.rs:2: broken path `crates/app/demo/src/ghost.rs`",
                    "crates/app/demo/src/main.rs:1: broken path `demo/src/missing.rs`",
                ],
            )

    def test_check_doc_paths_scans_nested_github_markdown(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            tpl_dir = root / ".github" / "ISSUE_TEMPLATE"
            tpl_dir.mkdir(parents=True)
            (root / "docs").mkdir()
            (root / "docs" / "real.md").write_text("# real\n", encoding="utf-8")
            (tpl_dir / "bug.md").write_text(
                "Valid `docs/real.md`.\nBroken `docs/missing.md`.\n",
                encoding="utf-8",
            )
            errs = hc.check_doc_paths(root, [])
            self.assertEqual(
                errs,
                [".github/ISSUE_TEMPLATE/bug.md:2: broken path `docs/missing.md`"],
            )

    def test_root_doc_files_includes_agents_changelog_and_notices(self) -> None:
        self.assertIn("AGENTS.md", hc.ROOT_DOC_FILES)
        self.assertNotIn("CLAUDE.md", hc.ROOT_DOC_FILES)
        self.assertIn("CHANGELOG.md", hc.ROOT_DOC_FILES)
        self.assertIn("THIRD-PARTY-NOTICES.md", hc.ROOT_DOC_FILES)

    def test_check_locale_sync_detects_missing_extra_and_duplicates(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            loc = root / "crates" / "app" / "rt" / "locales"
            loc.mkdir(parents=True)
            (loc / "en.txt").write_text(
                "# Comment\n"
                "common.ok = OK\n"
                "common.cancel = Cancel\n"
                "nav.games.one = {n} game\n"
                "nav.games.other = {n} games\n",
                encoding="utf-8",
            )
            (loc / "de.txt").write_text(
                "# Comment\n"
                "common.ok = OK\n"
                "common.cancel = Abbrechen\n"
                "nav.games.one = {n} Spiel\n"
                "nav.games.other = {n} Spiele\n",
                encoding="utf-8",
            )
            (loc / "ja.txt").write_text(
                "common.ok = OK\ncommon.cancel = キャンセル\nnav.games.other = {n} 本\n",
                encoding="utf-8",
            )
            self.assertEqual(hc.check_locale_sync(root), [])

            (loc / "fr.txt").write_text(
                "common.ok = OK\n"
                "common.ok = OK\n"
                "nav.games.other = {n} jeux\n"
                "common.extra = Extra\n",
                encoding="utf-8",
            )
            errs = hc.check_locale_sync(root)
            self.assertTrue(
                any("fr.txt" in e and "duplicate keys: common.ok" in e for e in errs), errs
            )
            self.assertTrue(
                any("fr.txt" in e and "missing keys vs en.txt: common.cancel" in e for e in errs),
                errs,
            )
            self.assertTrue(
                any("fr.txt" in e and "extra keys vs en.txt: common.extra" in e for e in errs), errs
            )

    def test_check_stale_doc_comments_flags_doc_and_glsl_comments(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "crates" / "app" / "host" / "src"
            src.mkdir(parents=True)
            (src / "mod.rs").write_text(
                "//! Backend for `launcher/src/host`.\n"
                "//! Unified launcher/session shell.\n"
                "/// Valid `crates/app/app/src/main.rs`.\n"
                "/// Stale `app/src/main.rs`.\n"
                "// Regular comment mentioning launcher/src/host\n"
                "pub fn ok() {}\n",
                encoding="utf-8",
            )
            glsl = root / "crates" / "app" / "gfx" / "src" / "glsl"
            glsl.mkdir(parents=True)
            (glsl / "demo.frag").write_text(
                "// Compiles into launcher_gfx/src/vkblit_shaders.rs.\n"
                "// Compiles into crates/app/gfx/src/vkblit_shaders.rs.\n"
                "void main() {}\n",
                encoding="utf-8",
            )
            errs = hc.check_stale_doc_comments(root)
            self.assertEqual(len(errs), 3, errs)
            self.assertTrue(any("crates/app/host/src/mod.rs:1" in e for e in errs), errs)
            self.assertTrue(any("crates/app/host/src/mod.rs:4" in e for e in errs), errs)
            self.assertTrue(any("crates/app/gfx/src/glsl/demo.frag:1" in e for e in errs), errs)

    def test_check_env_vars_doc(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            env_rs = root / "crates" / "core" / "protocol" / "src" / "env.rs"
            env_rs.parent.mkdir(parents=True)
            env_rs.write_text(
                'pub const ALPHA: &str = "PEERPARTY_ALPHA";\n'
                'pub const BETA: &str = "PEERPARTY_BETA";\n'
                'pub const PROSE_ONLY: &str = "PEERPARTY_PROSE_ONLY";\n',
                encoding="utf-8",
            )
            env_doc = root / "docs" / "env-vars.md"
            env_doc.parent.mkdir(parents=True)
            env_doc.write_text(
                "Note: `PROSE_ONLY` is mentioned in prose only.\n\n"
                "| `ALPHA` | `PEERPARTY_ALPHA` | desc |\n"
                "| `STALE_CONST` | `PEERPARTY_STALE_VAR` | removed |\n"
                "| `ALPHA` | `PEERPARTY_MODE_` | prefix allowed |\n"
                "| `ALPHA` | `PEERPARTY_ALPHA*` | wildcard allowed |\n",
                encoding="utf-8",
            )
            errs = hc.check_env_vars_doc(root)
            self.assertEqual(len(errs), 4, errs)
            self.assertTrue(
                any("missing constant `BETA`" in e and "PEERPARTY_BETA" in e for e in errs), errs
            )
            self.assertTrue(
                any(
                    "missing constant `PROSE_ONLY`" in e and "PEERPARTY_PROSE_ONLY" in e
                    for e in errs
                ),
                errs,
            )
            self.assertTrue(any("stale constant `STALE_CONST`" in e for e in errs), errs)
            self.assertTrue(any("stale variable `PEERPARTY_STALE_VAR`" in e for e in errs), errs)

    def test_check_doc_links_valid_missing_anchor_and_fences(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "docs" / "sub").mkdir(parents=True)
            (root / "docs" / "guide.md").write_text(
                "# Title\n\n"
                "## Repeated\n\n"
                "## Repeated\n\n"
                "## Code `fn` & Stuff!\n\n"
                "```\n"
                "## Not A Heading\n"
                "```\n",
                encoding="utf-8",
            )
            (root / "README.md").write_text(
                "Valid [guide](docs/guide.md#repeated-1).\n"
                "Valid [code](docs/guide.md#code-fn--stuff).\n"
                "Valid [ext](https://example.com/nope#bad).\n"
                "Valid [same](#local-section).\n"
                "Inline `[ignored](docs/missing.md)`.\n"
                "Missing [file](docs/missing.md).\n"
                "Broken [anchor](docs/guide.md#not-a-heading).\n"
                "Broken [same](#does-not-exist).\n"
                "```\n"
                "[fenced](docs/missing.md#bad)\n"
                "```\n\n"
                "## Local Section\n",
                encoding="utf-8",
            )
            errs = hc.check_doc_links(root)
            self.assertEqual(
                errs,
                [
                    "README.md:6: broken link `docs/missing.md`",
                    "README.md:7: broken anchor `docs/guide.md#not-a-heading`",
                    "README.md:8: broken anchor `#does-not-exist`",
                ],
            )

    def test_check_doc_links_scans_all_doc_sets_and_angle_bracket_spaces(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "docs").mkdir()
            (root / "docs" / "my file.md").write_text("# My File\n", encoding="utf-8")
            (root / "SECURITY.md").write_text(
                "Valid [space](<docs/my file.md#my-file>).\nBroken [sec](docs/no_sec.md).\n",
                encoding="utf-8",
            )
            crate_dir = root / "crates" / "core" / "demo"
            crate_dir.mkdir(parents=True)
            (crate_dir / "AGENTS.md").write_text(
                "Valid [space](<../../../docs/my file.md>).\n"
                "Broken [missing](<../../../docs/no file.md>).\n",
                encoding="utf-8",
            )
            gh_dir = root / ".github"
            gh_dir.mkdir()
            (gh_dir / "PULL_REQUEST_TEMPLATE.md").write_text(
                "Broken [gh](../docs/no_gh.md).\n",
                encoding="utf-8",
            )
            errs = hc.check_doc_links(root)
            self.assertEqual(
                errs,
                [
                    "SECURITY.md:2: broken link `docs/no_sec.md`",
                    "crates/core/demo/AGENTS.md:2: broken link `../../../docs/no file.md`",
                    ".github/PULL_REQUEST_TEMPLATE.md:1: broken link `../docs/no_gh.md`",
                ],
            )

    def test_check_agents_symbols_valid_and_ignores_external_and_fences(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            base_src = root / "crates" / "core" / "base" / "src" / "sync"
            base_src.mkdir(parents=True)
            (root / "crates" / "core" / "base" / "Cargo.toml").write_text(
                '[package]\nname = "peerparty_base"\n', encoding="utf-8"
            )
            (base_src / "traced.rs").write_text("pub struct Mutex<T>(T);\n", encoding="utf-8")
            (root / "crates" / "core" / "base" / "src" / "own.rs").write_text(
                "pub fn tcp(port: u16) {}\n", encoding="utf-8"
            )
            (root / "AGENTS.md").write_text(
                "Use `peerparty_base::sync::traced::Mutex`, `base::own::tcp`, and `traced::Mutex`.\n"
                "Ignore `std::sync::Mutex`, `clippy::unwrap_used`, `Front::Bethesda`.\n"
                "```\n"
                "Ignore fenced `peerparty_base::sync::Missing`\n"
                "```\n",
                encoding="utf-8",
            )
            (root / "crates" / "core" / "base" / "AGENTS.md").write_text(
                "Local `crate::sync::traced::Mutex` and `crate::own::tcp`.\n",
                encoding="utf-8",
            )
            errs = hc.check_agents_symbols(root, ["crates/core/base"])
            self.assertEqual(errs, [])

    def test_check_agents_symbols_flags_renamed_or_deleted_symbols(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            base_src = root / "crates" / "core" / "base" / "src" / "sync"
            base_src.mkdir(parents=True)
            (root / "crates" / "core" / "base" / "Cargo.toml").write_text(
                '[package]\nname = "peerparty_base"\n', encoding="utf-8"
            )
            (base_src / "traced.rs").write_text("pub struct Mutex<T>(T);\n", encoding="utf-8")
            (root / "AGENTS.md").write_text(
                "Deleted `peerparty_base::sync::traced::DeletedLock`.\n"
                "Renamed mod `base::old_mod::Item`.\n"
                "Missing bare mod sym `traced::GhostLock`.\n",
                encoding="utf-8",
            )
            (root / "crates" / "core" / "base" / "AGENTS.md").write_text(
                "Missing local `crate::sync::nope::Thing`.\n",
                encoding="utf-8",
            )
            errs = hc.check_agents_symbols(root, ["crates/core/base"])
            self.assertEqual(
                errs,
                [
                    "AGENTS.md:1: stale or unknown symbol `peerparty_base::sync::traced::DeletedLock`",
                    "AGENTS.md:2: stale or unknown symbol `base::old_mod::Item`",
                    "AGENTS.md:3: stale or unknown symbol `traced::GhostLock`",
                    "crates/core/base/AGENTS.md:1: stale or unknown symbol `crate::sync::nope::Thing`",
                ],
            )

    def test_check_agents_symbols_validates_nested_intermediate_segments(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            sub_dir = root / "crates" / "core" / "base" / "src" / "transport" / "detail"
            sub_dir.mkdir(parents=True)
            (root / "crates" / "core" / "base" / "Cargo.toml").write_text(
                '[package]\nname = "peerparty_base"\n', encoding="utf-8"
            )
            (sub_dir / "wire.rs").write_text(
                "pub struct Packet;\npub enum Kind { Ping }\n", encoding="utf-8"
            )
            (root / "AGENTS.md").write_text(
                "Valid nested `transport::detail::wire::Packet` and enum `transport::detail::Kind`.\n"
                "Stale intermediate `transport::removed_sub::wire::Packet`.\n",
                encoding="utf-8",
            )
            errs = hc.check_agents_symbols(root, ["crates/core/base"])
            self.assertEqual(
                errs,
                [
                    "AGENTS.md:2: stale or unknown symbol `transport::removed_sub::wire::Packet`",
                ],
            )

    def test_check_agents_symbols_rejects_non_adjacent_cross_crate_module(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            transport_dir = root / "crates" / "core" / "base" / "src" / "transport" / "detail"
            transport_dir.mkdir(parents=True)
            (root / "crates" / "core" / "base" / "Cargo.toml").write_text(
                '[package]\nname = "peerparty_base"\n', encoding="utf-8"
            )
            (transport_dir / "wire.rs").write_text(
                "pub struct Packet;\npub enum Kind { Ping }\n", encoding="utf-8"
            )
            other_dir = root / "crates" / "core" / "other" / "src"
            other_dir.mkdir(parents=True)
            (root / "crates" / "core" / "other" / "Cargo.toml").write_text(
                '[package]\nname = "peerparty_other"\n', encoding="utf-8"
            )
            (other_dir / "unrelated_mod.rs").write_text("pub struct Kind;\n", encoding="utf-8")
            (root / "AGENTS.md").write_text(
                "Valid `transport::detail::wire::Packet` and `transport::detail::Kind`.\n"
                "Bogus `transport::unrelated_mod::Kind`.\n",
                encoding="utf-8",
            )
            errs = hc.check_agents_symbols(root, ["crates/core/base", "crates/core/other"])
            self.assertEqual(
                errs,
                [
                    "AGENTS.md:2: stale or unknown symbol `transport::unrelated_mod::Kind`",
                ],
            )

    def test_check_agents_symbols_rejects_mismatched_crate_parent_child(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            a_dir = root / "crates" / "core" / "base" / "src" / "alpha"
            b_dir = root / "crates" / "core" / "base" / "src" / "beta"
            a_dir.mkdir(parents=True)
            b_dir.mkdir(parents=True)
            (root / "crates" / "core" / "base" / "Cargo.toml").write_text(
                '[package]\nname = "peerparty_base"\n', encoding="utf-8"
            )
            (a_dir / "mod.rs").write_text("pub struct AlphaItem;\n", encoding="utf-8")
            (b_dir / "mod.rs").write_text("pub struct BetaItem;\n", encoding="utf-8")
            (root / "AGENTS.md").write_text(
                "Valid `peerparty_base::alpha::AlphaItem`.\n"
                "Crossed `peerparty_base::alpha::BetaItem`.\n"
                "Inverted `peerparty_base::beta::alpha::AlphaItem`.\n",
                encoding="utf-8",
            )
            (root / "crates" / "core" / "base" / "AGENTS.md").write_text(
                "Valid `crate::beta::BetaItem`.\nCrossed `crate::beta::AlphaItem`.\n",
                encoding="utf-8",
            )
            errs = hc.check_agents_symbols(root, ["crates/core/base"])
            self.assertEqual(
                errs,
                [
                    "AGENTS.md:2: stale or unknown symbol `peerparty_base::alpha::BetaItem`",
                    "AGENTS.md:3: stale or unknown symbol `peerparty_base::beta::alpha::AlphaItem`",
                    "crates/core/base/AGENTS.md:2: stale or unknown symbol `crate::beta::AlphaItem`",
                ],
            )

    def test_check_doc_index_completeness_passes_when_all_indexed(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            schemas = root / "docs" / "schemas"
            schemas.mkdir(parents=True)
            (schemas / "a.schema.json").write_text("{}\n", encoding="utf-8")
            (root / "docs" / "README.md").write_text(
                "- [a.schema.json](schemas/a.schema.json)\n", encoding="utf-8"
            )
            adrs = root / "docs" / "adr"
            adrs.mkdir(parents=True)
            (adrs / "0001-first.md").write_text("# First\n", encoding="utf-8")
            (adrs / "README.md").write_text(
                "| [0001](0001-first.md) | First | Accepted |\n", encoding="utf-8"
            )
            self.assertEqual(hc.check_doc_index_completeness(root), [])

    def test_check_doc_index_completeness_flags_unindexed_and_missing_readmes(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            schemas = root / "docs" / "schemas"
            schemas.mkdir(parents=True)
            (schemas / "a.schema.json").write_text("{}\n", encoding="utf-8")
            (schemas / "b.schema.json").write_text("{}\n", encoding="utf-8")
            (root / "docs" / "README.md").write_text(
                "- [a.schema.json](schemas/a.schema.json)\n"
                "`[b.schema.json](schemas/b.schema.json)`\n",
                encoding="utf-8",
            )
            adrs = root / "docs" / "adr"
            adrs.mkdir(parents=True)
            (adrs / "0001-first.md").write_text("# First\n", encoding="utf-8")
            (adrs / "0002-second.md").write_text("# Second\n", encoding="utf-8")
            (adrs / "README.md").write_text(
                "| [0001](0001-first.md) | First | Accepted |\n", encoding="utf-8"
            )
            errs = hc.check_doc_index_completeness(root)
            self.assertEqual(
                errs,
                [
                    "docs/README.md: unindexed schema `docs/schemas/b.schema.json`",
                    "docs/adr/README.md: unindexed ADR `docs/adr/0002-second.md`",
                ],
            )

        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            schemas = root / "docs" / "schemas"
            schemas.mkdir(parents=True)
            (schemas / "only.schema.json").write_text("{}\n", encoding="utf-8")
            adrs = root / "docs" / "adr"
            adrs.mkdir(parents=True)
            (adrs / "0001-only.md").write_text("# Only\n", encoding="utf-8")
            errs = hc.check_doc_index_completeness(root)
            self.assertEqual(
                errs,
                [
                    "docs/README.md: missing docs index for docs/schemas/*.json",
                    "docs/adr/README.md: missing ADR index for docs/adr/*.md",
                ],
            )

    def test_check_stale_doc_launcher_paths(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "docs" / "adr").mkdir(parents=True)
            (root / "README.md").write_text(
                "See `launcher/src/main.rs` for the entry point.\n", encoding="utf-8"
            )
            (root / "docs" / "guide.md").write_text(
                "Edit launcher_core/src/lib.rs instead of launcher/shell prose.\n",
                encoding="utf-8",
            )
            (root / "CHANGELOG.md").write_text(
                "Moved launcher/src/main.rs to crates/app/app/src/main.rs.\n", encoding="utf-8"
            )
            (root / "docs" / "adr" / "0001-test.md").write_text(
                "Historically lived in launcher/src/.\n", encoding="utf-8"
            )
            errs = hc.check_stale_doc_launcher_paths(root, members=[])
            self.assertEqual(len(errs), 2)
            self.assertTrue(any("README.md:1:" in e and "launcher/src/" in e for e in errs))
            self.assertTrue(
                any("docs/guide.md:1:" in e and "launcher_core/src/" in e for e in errs)
            )

    def test_check_agents_crate_count_skips_fenced_code_blocks(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "Cargo.toml").write_text(
                '[workspace]\nmembers = ["crates/a"]\n', encoding="utf-8"
            )
            (root / "crates" / "a" / "src").mkdir(parents=True)
            (root / "crates" / "a" / "Cargo.toml").write_text(
                '[package]\nname = "a"\nversion = "0.1.0"\n', encoding="utf-8"
            )
            (root / "AGENTS.md").write_text(
                "Workspace has 1 crates.\n```text\nExample output: 99 crates\n```\n",
                encoding="utf-8",
            )
            from hygiene.agents_checks import check_agents_crate_count

            self.assertEqual(check_agents_crate_count(root), [])

    def test_check_agents_crate_count_ignores_tier_subset_prose(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "Cargo.toml").write_text(
                '[workspace]\nmembers = ["crates/a"]\n', encoding="utf-8"
            )
            (root / "crates" / "a" / "src").mkdir(parents=True)
            (root / "crates" / "a" / "Cargo.toml").write_text(
                '[package]\nname = "a"\nversion = "0.1.0"\n', encoding="utf-8"
            )
            (root / "AGENTS.md").write_text(
                "The workspace has 1 crates.\nIncludes 3 Tier 3 crates and 2 Tier 2b crates.\n",
                encoding="utf-8",
            )
            from hygiene.agents_checks import check_agents_crate_count

            self.assertEqual(check_agents_crate_count(root), [])

    def test_check_agents_verify_flags(self) -> None:
        from hygiene.agents_checks import check_agents_verify_flags

        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "tools" / "verify").mkdir(parents=True)
            (root / "tools" / "verify" / "__init__.py").write_text(
                'parser.add_argument("--all", action="store_true")\n'
                'parser.add_argument("--dry-run", action="store_true")\n',
                encoding="utf-8",
            )
            (root / "CONTRIBUTING.md").write_text(
                "## Development & Verification\n\n"
                "- `--all`: full workspace.\n"
                "- `--stale`: removed flag.\n\n"
                "## Next\n",
                encoding="utf-8",
            )
            errs = check_agents_verify_flags(root)
            self.assertEqual(
                errs,
                [
                    "CONTRIBUTING.md: missing verify.py flag(s): --dry-run",
                    "CONTRIBUTING.md: stale/unknown verify.py flag(s): --stale",
                ],
            )

    def test_iter_doc_commands_joins_multiline_fenced_continuations(self) -> None:
        from hygiene.agents_checks import _iter_doc_commands

        text = (
            "Run `inline cmd` here.\n"
            "```sh\n"
            "cargo clippy \\\n"
            "  --all-targets \\\n"
            "  -- -D warnings -D dead_code -D unused_imports\n"
            "single line\n"
            "trailing \\\n"
            "```\n"
            "```sh\n"
            "eof \\\n"
        )
        self.assertEqual(
            _iter_doc_commands(text),
            [
                (1, "inline cmd"),
                (3, "cargo clippy --all-targets -- -D warnings -D dead_code -D unused_imports"),
                (6, "single line"),
                (7, "trailing"),
                (10, "eof"),
            ],
        )

    def test_check_cli_doc_parity_passes_and_flags_drift(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "docs" / "usage").mkdir(parents=True)
            (root / "crates" / "core" / "protocol" / "src").mkdir(parents=True)
            (root / "crates" / "app" / "app" / "src").mkdir(parents=True)

            (root / "crates" / "core" / "protocol" / "src" / "env.rs").write_text(
                'pub const MODE_ALPHA: &str = "PEERPARTY_MODE_ALPHA";\n'
                'pub const MODE_BETA: &str = "PEERPARTY_MODE_BETA";\n',
                encoding="utf-8",
            )
            (root / "crates" / "core" / "protocol" / "src" / "catalog.rs").write_text(
                "pub const LAYERS: &[LayerEntry] = &[\n"
                '    service("alpha"),\n'
                '    service("beta"),\n'
                "];\n",
                encoding="utf-8",
            )
            (root / "crates" / "app" / "app" / "src" / "cli.rs").write_text(
                "pub(crate) const KNOWN_FLAGS: &[(&str, bool)] = &[\n"
                '    ("--public-flag", true),\n'
                '    ("--hidden-flag", false),\n'
                "];\n",
                encoding="utf-8",
            )
            cli_md = root / "docs" / "usage" / "cli.md"
            cli_md.write_text(
                "Use `--public-flag` to launch.\n\n"
                "- `PEERPARTY_MODE_<SERVICE>` — `ALPHA`, `BETA`.\n"
                "- `PEERPARTY_SKIP=` — `alpha`, `beta`.\n",
                encoding="utf-8",
            )
            self.assertEqual(hc.check_cli_doc_parity(root), [])

            # Now drop BETA, beta, and --public-flag and verify each drift is reported.
            cli_md.write_text(
                "No documented public flag here.\n\n"
                "- `PEERPARTY_MODE_<SERVICE>` — `ALPHA`.\n"
                "- `PEERPARTY_SKIP=` — `alpha`.\n",
                encoding="utf-8",
            )
            errs = hc.check_cli_doc_parity(root)
            self.assertEqual(len(errs), 3, errs)
            self.assertTrue(
                any("PEERPARTY_MODE_<SERVICE>" in e and "BETA" in e for e in errs), errs
            )
            self.assertTrue(any("beta" in e and "PEERPARTY_SKIP" in e for e in errs), errs)
            self.assertTrue(any("--public-flag" in e for e in errs), errs)
            self.assertFalse(any("--hidden-flag" in e for e in errs), errs)

    def test_check_cli_doc_parity_checks_apply_set_keys_and_mode_values(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "docs" / "usage").mkdir(parents=True)
            child_env_rs = root / "crates" / "app" / "app" / "src" / "launch" / "child_env.rs"
            child_env_rs.parent.mkdir(parents=True)
            child_env_rs.write_text(
                "pub fn apply_set(p: &mut Prefs, k: &str, v: &str) -> Result<(), String> {\n"
                "    match k {\n"
                '        "name" => p.name = v.to_string(),\n'
                '        "auto_accept" | "invites" => p.auto_accept = true,\n'
                "        _ => {\n"
                '            if let Some(sdk) = k.strip_prefix("mode.") {\n'
                '                let _ = (sdk, "lan, official, online, or auto");\n'
                "            }\n"
                "        }\n"
                "    }\n"
                "    Ok(())\n"
                "}\n",
                encoding="utf-8",
            )
            cli_md = root / "docs" / "usage" / "cli.md"
            cli_md.write_text(
                "| `--set` key | Values & effect |\n"
                "|---|---|\n"
                "| `name` | Player name |\n"
                "| `auto_accept`, `invites` | `on\\|off` |\n"
                "| `mode.<service>` | `lan\\|official\\|online\\|auto` |\n",
                encoding="utf-8",
            )
            self.assertEqual(hc.check_cli_doc_parity(root), [])

            cli_md.write_text(
                "| `--set` key | Values & effect |\n"
                "|---|---|\n"
                "| `name` | Player name |\n"
                "| `mode.<service>` | `lan\\|official\\|auto` |\n",
                encoding="utf-8",
            )
            errs = hc.check_cli_doc_parity(root)
            self.assertEqual(len(errs), 2, errs)
            self.assertTrue(
                any("auto_accept" in e and "invites" in e for e in errs),
                errs,
            )
            self.assertTrue(
                any("mode.<service>" in e and "online" in e for e in errs),
                errs,
            )

    def test_check_cli_doc_parity_bidirectional_stale_and_draw(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "docs" / "usage").mkdir(parents=True)
            (root / "crates" / "core" / "protocol" / "src").mkdir(parents=True)
            child_env_rs = root / "crates" / "app" / "app" / "src" / "launch" / "child_env.rs"
            child_env_rs.parent.mkdir(parents=True)
            (root / "crates" / "core" / "protocol" / "src" / "env.rs").write_text(
                'pub const MODE_ALPHA: &str = "PEERPARTY_MODE_ALPHA";\n',
                encoding="utf-8",
            )
            (root / "crates" / "core" / "protocol" / "src" / "catalog.rs").write_text(
                'pub const LAYERS: &[LayerEntry] = &[\n    service("alpha"),\n];\n',
                encoding="utf-8",
            )
            (root / "crates" / "app" / "app" / "src" / "cli.rs").write_text(
                "pub(crate) const KNOWN_FLAGS: &[(&str, bool)] = &[\n"
                '    ("-h", true),\n'
                '    ("--help", true),\n'
                "];\n",
                encoding="utf-8",
            )
            child_env_rs.write_text(
                "pub fn apply_set(p: &mut Prefs, k: &str, v: &str) -> Result<(), String> {\n"
                "    match k {\n"
                '        "name" => p.name = v.to_string(),\n'
                '        "draw" => {\n'
                "            let mode = v.trim().to_ascii_lowercase();\n"
                "            match mode.as_str() {\n"
                '                "auto" | "window" | "ingame" => p.draw = mode,\n'
                "                _ => return Err(String::new()),\n"
                "            }\n"
                "        }\n"
                "        _ => {}\n"
                "    }\n"
                "    Ok(())\n"
                "}\n",
                encoding="utf-8",
            )
            cli_md = root / "docs" / "usage" / "cli.md"
            cli_md.write_text(
                "```\n"
                "peerparty [-h|--help] [--stale-flag]\n"
                "```\n\n"
                "| `--set` key | Values & effect |\n"
                "|---|---|\n"
                "| `name` | Player name |\n"
                "| `old_key` | removed |\n"
                "| `draw` | `window\\|ingame\\|bogus` |\n\n"
                "- `PEERPARTY_MODE_<SERVICE>` — `ALPHA`, `OLDMODE`.\n"
                "- `PEERPARTY_SKIP=` — `alpha`, `oldlayer`.\n",
                encoding="utf-8",
            )
            errs = hc.check_cli_doc_parity(root)
            self.assertTrue(any("stale" in e and "OLDMODE" in e for e in errs), errs)
            self.assertTrue(any("stale" in e and "oldlayer" in e for e in errs), errs)
            self.assertTrue(any("stale" in e and "--stale-flag" in e for e in errs), errs)
            self.assertTrue(any("stale" in e and "old_key" in e for e in errs), errs)
            self.assertTrue(
                any("`draw`" in e and "missing" in e and "auto" in e for e in errs), errs
            )
            self.assertTrue(
                any("`draw`" in e and "stale" in e and "bogus" in e for e in errs), errs
            )

    def test_check_agents_symbols_scans_ipc_and_design_docs(self) -> None:
        from hygiene.doc_checks import check_agents_symbols

        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "crates" / "hooks" / "hook_rt" / "src"
            src.mkdir(parents=True)
            (root / "crates" / "hooks" / "hook_rt" / "Cargo.toml").write_text(
                '[package]\nname = "peerparty_hook_rt"\nversion = "0.1.0"\n', encoding="utf-8"
            )
            (src / "log.rs").write_text("pub fn write_entry_into() {}\n", encoding="utf-8")
            (root / "docs" / "design").mkdir(parents=True)
            (root / "docs" / "ipc-and-logging.md").write_text(
                "Good `hook_rt::log::write_entry_into`.\nStale `hook_rt::log::format_entry`.\n",
                encoding="utf-8",
            )
            (root / "docs" / "design" / "notes.md").write_text(
                "Stale `hook_rt::log::missing_fn`.\n",
                encoding="utf-8",
            )
            errs = check_agents_symbols(root, ["crates/hooks/hook_rt"])
            self.assertEqual(
                errs,
                [
                    "docs/ipc-and-logging.md:2: stale or unknown symbol `hook_rt::log::format_entry`",
                    "docs/design/notes.md:1: stale or unknown symbol `hook_rt::log::missing_fn`",
                ],
            )


if __name__ == "__main__":
    unittest.main()
