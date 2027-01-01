#!/usr/bin/env python3
"""Unit tests for Rust source hygiene checks in tools/hygiene/."""

from __future__ import annotations

import json
import pathlib
import sys
import tempfile
import unittest
from unittest import mock

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import hygiene_check as hc  # noqa: E402


class HygieneRustTests(unittest.TestCase):
    def test_iter_prod_lines_skips_cfg_test_module(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            p = pathlib.Path(tmp) / "lib.rs"
            p.write_text(
                "fn prod() { let _ = map.get(&k); }\n"
                "#[cfg(test)]\n"
                "mod tests {\n"
                "    fn t() { let _ = map.get(&k).unwrap(); }\n"
                "}\n"
                "fn after() {}\n",
                encoding="utf-8",
            )
            lines = [code.strip() for _, _, code in hc.iter_prod_lines(p)]
            self.assertIn("fn prod() { let _ = map.get(&k); }", lines)
            self.assertIn("fn after() {}", lines)
            self.assertFalse(any("unwrap" in line for line in lines))

    def test_iter_prod_lines_skips_whole_test_file(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            p = pathlib.Path(tmp) / "test_only.rs"
            p.write_text("#![cfg(test)]\nfn f() { map.get(&1).unwrap(); }\n", encoding="utf-8")
            self.assertEqual(list(hc.iter_prod_lines(p)), [])

    def test_regex_rules(self) -> None:
        self.assertIsNotNone(hc.BRITTLE_UNWRAP_RE.search("map.get(&k).unwrap()"))
        self.assertIsNone(hc.BRITTLE_UNWRAP_RE.search("ONCE.get().unwrap()"))
        self.assertIsNotNone(
            hc.RAW_DETOUR_RE.search("static HOOK: OnceLock<GenericDetour<Fn>> = ...")
        )
        self.assertIsNotNone(hc.UNTRACED_MUTEX_RE.search("use std::sync::Mutex;"))
        self.assertIsNone(
            hc.UNTRACED_MUTEX_RE.search(
                hc.TRACED_GROUP_RE.sub("", "use peerparty_core::sync::traced::{Mutex, RwLock};")
            )
        )
        self.assertIsNotNone(hc.ENV_LIT_RE.search('std::env::var("PEERPARTY_FOO")'))
        self.assertIsNone(hc.ENV_LIT_RE.search('option_env!("PEERPARTY_FOO")'))

    def test_iter_prod_lines_ignores_braces_in_literals(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            p = pathlib.Path(tmp) / "lib.rs"
            p.write_text(
                "fn before() {}\n"
                "#[cfg(test)]\n"
                "mod tests {\n"
                '    fn t() { let _ = "}}}"; let _ = \'}\'; let _ = r#"}}"#; }\n'
                "}\n"
                "fn after() {}\n",
                encoding="utf-8",
            )
            lines = [code.strip() for _, _, code in hc.iter_prod_lines(p)]
            self.assertEqual(lines, ["fn before() {}", "fn after() {}"])

    def test_bare_ffi_catches_extern_after_inline_cfg_test(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "hook" / "src"
            src.mkdir(parents=True)
            (src / "lib.rs").write_text(
                '#[cfg(test)]\nmod tests {\n    fn helper() {}\n}\npub extern "C" fn sneaky() {}\n',
                encoding="utf-8",
            )
            hits = hc.check_bare_ffi(root, ["hook/src"], ffi_allowlist=frozenset())
            self.assertEqual(hits, ["hook/src/lib.rs:5 sneaky"])

    def test_bare_ffi_catches_indented_and_skips_ffi_fn_and_tests_dir(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "hook" / "src"
            (src / "tests").mkdir(parents=True)
            (src / "nested.rs").write_text(
                "mod inner {\n"
                "    crate::sys::ffi::ffi_fn! {\n"
                '        unsafe extern "C" fn wrapped() -> i32 { 0 }\n'
                "    }\n"
                '    unsafe extern "system" fn bare_nested() -> i32 { 1 }\n'
                "}\n",
                encoding="utf-8",
            )
            (src / "tests" / "helper.rs").write_text(
                '    unsafe extern "system" fn test_cb() -> i32 { 0 }\n',
                encoding="utf-8",
            )
            hits = hc.check_bare_ffi(root, ["hook/src"], ffi_allowlist=frozenset())
            self.assertEqual(hits, ["hook/src/nested.rs:5 bare_nested"])

    def test_bare_ffi_requires_catch_ffi_on_hook_allowlist_detours(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "crates" / "hooks" / "hook" / "src" / "curl"
            src.mkdir(parents=True)
            mod_rs = src / "mod.rs"
            mod_rs.write_text(
                'unsafe extern "C" fn setopt<const I: usize>(h: usize) -> u32 {\n'
                "    crate::sys::ffi::catch_ffi(0, || h as u32)\n"
                "}\n"
                'unsafe extern "C" fn reset<const I: usize>(_h: usize) {\n'
                "    // catch_ffi mentioned only in a comment\n"
                '    let _ = "catch_ffi()";\n'
                "}\n",
                encoding="utf-8",
            )
            lib_rs = root / "crates" / "hooks" / "hook" / "src" / "lib.rs"
            lib_rs.write_text(
                'pub extern "system" fn DllMain() -> i32 { 1 }\n',
                encoding="utf-8",
            )
            allow = frozenset(
                {
                    ("crates/hooks/hook/src/lib.rs", "DllMain"),
                    ("crates/hooks/hook/src/curl/mod.rs", "setopt"),
                    ("crates/hooks/hook/src/curl/mod.rs", "reset"),
                }
            )
            hits = hc.check_bare_ffi(root, ["crates/hooks/hook/src"], ffi_allowlist=allow)
            self.assertEqual(len(hits), 1, hits)
            self.assertIn("crates/hooks/hook/src/curl/mod.rs:4 reset", hits[0])
            self.assertIn("missing catch_ffi", hits[0])

    def test_check_empty_src_dirs(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "core" / "src" / "ghost").mkdir(parents=True)
            (root / "core" / "src" / "real").mkdir(parents=True)
            (root / "core" / "src" / "real" / "mod.rs").write_text("// ok\n", encoding="utf-8")
            self.assertEqual(hc.check_empty_src_dirs(root, ["core"]), ["core/src/ghost"])

    def test_check_cross_crate_reaches(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "alpha" / "src" / "sub").mkdir(parents=True)
            (root / "beta" / "src").mkdir(parents=True)
            (root / "docs" / "examples").mkdir(parents=True)
            (root / "beta" / "src" / "shared.rs").write_text("// beta\n", encoding="utf-8")
            (root / "alpha" / "src" / "sibling.rs").write_text("// alpha\n", encoding="utf-8")
            (root / "docs" / "examples" / "sample.json").write_text("{}\n", encoding="utf-8")
            (root / "alpha" / "build.rs").write_text(
                '#[path = "../beta/src/shared.rs"]\nmod shared;\n',
                encoding="utf-8",
            )
            (root / "alpha" / "src" / "sub" / "mod.rs").write_text(
                '#[path = "../sibling.rs"]\n'
                "mod sibling;\n"
                'const OK: &str = include_str!("../../../docs/examples/sample.json");\n'
                'const BAD: &str = include_str!("../../../beta/src/shared.rs");\n'
                'const COMMENTED: &str = "http://example.com"; // include_str!("../../../beta/src/shared.rs")\n'
                'const RAW_DOC: &str = r#"\n'
                'include_str!("../../../beta/src/shared.rs")\n'
                '"#;\n'
                'const RAW_CLOSE: &str = r#"\n'
                "safe text\n"
                '"#; const TRAILING_BAD: &str = include_str!("../../../beta/src/shared.rs");\n',
                encoding="utf-8",
            )
            errs = hc.check_cross_crate_reaches(root, ["alpha", "beta"])
            self.assertEqual(len(errs), 3, errs)
            self.assertTrue(any("alpha/build.rs:1" in e and "`beta`" in e for e in errs), errs)
            self.assertTrue(
                any("alpha/src/sub/mod.rs:4" in e and "`beta`" in e for e in errs), errs
            )
            self.assertTrue(
                any("alpha/src/sub/mod.rs:11" in e and "`beta`" in e for e in errs), errs
            )
            self.assertIn("CONTRIBUTING.md", hc.REQUIRED_FILES)

    def test_check_file_sizes_ratchet(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "core" / "src"
            src.mkdir(parents=True)
            (src / "big.rs").write_text("fn a() {}\n" * 12, encoding="utf-8")
            (src / "shrunk.rs").write_text("fn b() {}\n" * 8, encoding="utf-8")
            (src / "new_big.rs").write_text("fn c() {}\n" * 11, encoding="utf-8")
            bp = root / "tools" / "file_size_baseline.json"
            bp.parent.mkdir(parents=True)
            bp.write_text(
                json.dumps(
                    {
                        "core/src/big.rs": 11,
                        "core/src/deleted.rs": 15,
                        "core/src/shrunk.rs": 12,
                    }
                ),
                encoding="utf-8",
            )
            errs = hc.check_file_sizes(root, ["core"], max_lines=10, baseline_path=bp)
            self.assertTrue(any("big.rs" in e and "grew past" in e for e in errs), errs)
            self.assertTrue(any("new_big.rs" in e and "not in" in e for e in errs), errs)
            self.assertTrue(any("deleted.rs" in e and "file missing" in e for e in errs), errs)
            self.assertTrue(any("shrunk.rs" in e and "remove it" in e for e in errs), errs)

    def test_check_file_sizes_headroom_and_tighten(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "core" / "src"
            src.mkdir(parents=True)
            (src / "big.rs").write_text("fn a() {}\n" * 15, encoding="utf-8")
            (src / "small.rs").write_text("fn b() {}\n" * 8, encoding="utf-8")
            bp = root / "tools" / "file_size_baseline.json"
            bp.parent.mkdir(parents=True)
            bp.write_text(
                json.dumps({"core/src/big.rs": 45, "core/src/small.rs": 12}),
                encoding="utf-8",
            )
            errs = hc.check_file_sizes(
                root, ["core"], max_lines=10, headroom_slack=25, baseline_path=bp
            )
            self.assertTrue(any("stale headroom" in e and "big.rs" in e for e in errs), errs)
            written = hc.tighten_file_size_baseline(root, ["core"], max_lines=10, baseline_path=bp)
            self.assertEqual(written, 1)
            self.assertEqual(json.loads(bp.read_text(encoding="utf-8")), {"core/src/big.rs": 15})
            self.assertEqual(
                hc.check_file_sizes(
                    root, ["core"], max_lines=10, headroom_slack=25, baseline_path=bp
                ),
                [],
            )

    def test_check_file_sizes_require_empty_baseline(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "core" / "src"
            src.mkdir(parents=True)
            (src / "big.rs").write_text("fn a() {}\n" * 12, encoding="utf-8")
            bp = root / "tools" / "file_size_baseline.json"
            bp.parent.mkdir(parents=True)
            bp.write_text(json.dumps({"core/src/big.rs": 12}), encoding="utf-8")
            errs = hc.check_file_sizes(
                root, ["core"], max_lines=10, baseline_path=bp, require_empty_baseline=True
            )
            self.assertTrue(
                any("must remain empty" in e and "core/src/big.rs" in e for e in errs),
                errs,
            )

            (src / "big.rs").write_text("fn a() {}\n" * 8, encoding="utf-8")
            bp.write_text("{}\n", encoding="utf-8")
            self.assertEqual(
                hc.check_file_sizes(
                    root, ["core"], max_lines=10, baseline_path=bp, require_empty_baseline=True
                ),
                [],
            )

            bp.unlink()
            (src / "big.rs").write_text("fn a() {}\n" * 12, encoding="utf-8")
            missing_errs = hc.check_file_sizes(
                root, ["core"], max_lines=10, baseline_path=bp, require_empty_baseline=True
            )
            self.assertTrue(
                any("big.rs" in e and "exceeds 10" in e for e in missing_errs),
                missing_errs,
            )

    def test_count_undocumented_unsafe(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "base" / "src"
            src.mkdir(parents=True)
            f = src / "mem.rs"
            f.write_text(
                "// SAFETY: four lines above\n"
                "fn a() {\n"
                "    let x = 1;\n"
                "    let y = 2;\n"
                "    unsafe { let _ = (x, y); }\n"
                "}\n"
                "// SAFETY: five lines above is too far\n"
                "fn b() {\n"
                "    let x = 1;\n"
                "    let y = 2;\n"
                "    let z = 3;\n"
                "    unsafe { let _ = (x, y, z); }\n"
                "}\n"
                "fn c() {\n"
                "    unsafe { /* SAFETY: inline */ }\n"
                "}\n"
                "#[cfg(test)]\n"
                "mod tests {\n"
                "    fn t() { unsafe {} }\n"
                "}\n",
                encoding="utf-8",
            )
            self.assertEqual(hc.count_undocumented_unsafe(f, rel="base/src/mem.rs"), 1)
            self.assertEqual(hc.count_undocumented_unsafe(f, rel="base/src/tests/mem.rs"), 0)

    def test_count_undocumented_unsafe_rejects_trailing_and_string_safety(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "base" / "src"
            src.mkdir(parents=True)
            f = src / "strict.rs"
            f.write_text(
                "fn after_line() {\n"
                "    unsafe {}\n"
                "    // SAFETY: on the line after unsafe must not count\n"
                "}\n"
                "\n"
                "\n"
                "\n"
                "\n"
                "fn string_literal() {\n"
                '    let _ = "SAFETY: not a comment";\n'
                "    unsafe {}\n"
                "}\n"
                "fn block_comment_ok() {\n"
                "    /*\n"
                "     * SAFETY: multiline block comment\n"
                "     */\n"
                "    unsafe {}\n"
                "}\n"
                "fn same_line_comment_before_unsafe() {\n"
                "    /* SAFETY: before */ unsafe {}\n"
                "}\n",
                encoding="utf-8",
            )
            self.assertEqual(hc.count_undocumented_unsafe(f, rel="base/src/strict.rs"), 2)

    def test_check_unsafe_safety_ratchet_and_tighten(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "base" / "src"
            src.mkdir(parents=True)
            (src / "bad.rs").write_text(
                "fn a() { unsafe {} }\nfn b() { unsafe {} }\n", encoding="utf-8"
            )
            (src / "clean.rs").write_text(
                "fn c() { // SAFETY: ok\n unsafe {} }\n", encoding="utf-8"
            )
            (src / "new_bad.rs").write_text("fn d() { unsafe {} }\n", encoding="utf-8")
            bp = root / "tools" / "unsafe_safety_baseline.json"
            bp.parent.mkdir(parents=True)
            bp.write_text(
                json.dumps(
                    {
                        "base/src/bad.rs": 1,
                        "base/src/clean.rs": 2,
                        "base/src/missing.rs": 3,
                    }
                ),
                encoding="utf-8",
            )
            errs = hc.check_unsafe_safety(root, ["base"], headroom_slack=25, baseline_path=bp)
            self.assertTrue(any("bad.rs" in e and "grew past" in e for e in errs), errs)
            self.assertTrue(any("new_bad.rs" in e and "not in" in e for e in errs), errs)
            self.assertTrue(any("clean.rs" in e and "remove it" in e for e in errs), errs)
            self.assertTrue(any("missing.rs" in e and "file missing" in e for e in errs), errs)

            written = hc.tighten_unsafe_safety_baseline(root, ["base"], baseline_path=bp)
            self.assertEqual(written, 2)
            self.assertEqual(
                json.loads(bp.read_text(encoding="utf-8")),
                {"base/src/bad.rs": 2, "base/src/new_bad.rs": 1},
            )
            self.assertEqual(hc.check_unsafe_safety(root, ["base"], baseline_path=bp), [])

    def test_check_unsafe_safety_require_empty_baseline(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "base" / "src"
            src.mkdir(parents=True)
            (src / "bad.rs").write_text("fn a() { unsafe {} }\n", encoding="utf-8")
            bp = root / "tools" / "unsafe_safety_baseline.json"
            bp.parent.mkdir(parents=True)
            bp.write_text(json.dumps({"base/src/bad.rs": 1}), encoding="utf-8")
            errs = hc.check_unsafe_safety(
                root, ["base"], baseline_path=bp, require_empty_baseline=True
            )
            self.assertTrue(
                any("must remain empty" in e and "base/src/bad.rs" in e for e in errs),
                errs,
            )

            (src / "bad.rs").write_text("fn a() { // SAFETY: ok\n unsafe {} }\n", encoding="utf-8")
            bp.write_text("{}\n", encoding="utf-8")
            self.assertEqual(
                hc.check_unsafe_safety(
                    root, ["base"], baseline_path=bp, require_empty_baseline=True
                ),
                [],
            )

            bp.unlink()
            (src / "bad.rs").write_text("fn a() { unsafe {} }\n", encoding="utf-8")
            missing_errs = hc.check_unsafe_safety(
                root, ["base"], baseline_path=bp, require_empty_baseline=True
            )
            self.assertTrue(
                any("bad.rs" in e and "undocumented unsafe" in e for e in missing_errs),
                missing_errs,
            )

    def test_check_unsafe_policy_rejects_confined_crates(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            policies = {
                "c_forbid": "#![forbid(unsafe_code)]\n",
                "c_forbid_prod": "#![cfg_attr(not(test), forbid(unsafe_code))]\n",
                "c_deny": "#![deny(unsafe_code)]\n",
                "c_doc": "#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]\n",
                "c_confined": "pub fn f() {}\n",
            }
            for name, content in policies.items():
                src = root / name / "src"
                src.mkdir(parents=True)
                (src / "lib.rs").write_text(content, encoding="utf-8")
            errs = hc.check_unsafe_policy(root, list(policies.keys()))
            self.assertEqual(len(errs), 1, errs)
            self.assertIn("c_confined", errs[0])

    def test_check_indexing_slicing_policy(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            cases = {
                "c_single": (
                    "#![cfg_attr(not(test), deny(clippy::indexing_slicing, "
                    "clippy::panic, clippy::unreachable))]\n"
                ),
                "c_multi": (
                    "#![cfg_attr(\n"
                    "    not(test),\n"
                    "    deny(\n"
                    "        clippy::panic,\n"
                    "        clippy::unreachable,\n"
                    "        clippy::indexing_slicing,\n"
                    "    )\n"
                    ")]\n"
                ),
                "c_split": (
                    "#![cfg_attr(not(test), deny(clippy::indexing_slicing))]\n"
                    "#![cfg_attr(not(test), deny(clippy::panic, clippy::unreachable))]\n"
                ),
                "c_missing_unreachable": (
                    "#![cfg_attr(not(test), deny(clippy::indexing_slicing, clippy::panic))]\n"
                ),
                "c_only_indexing": "#![cfg_attr(not(test), deny(clippy::indexing_slicing))]\n",
                "c_commented": (
                    "// #![cfg_attr(not(test), deny(clippy::indexing_slicing, "
                    "clippy::panic, clippy::unreachable))]\n"
                ),
                "c_missing": "pub fn f() {}\n",
            }
            for name, content in cases.items():
                src = root / name / "src"
                src.mkdir(parents=True)
                (src / "lib.rs").write_text(content, encoding="utf-8")
            errs = hc.check_indexing_slicing_policy(root, list(cases.keys()))
            self.assertEqual(len(errs), 4, errs)
            self.assertTrue(
                any("c_missing_unreachable" in e and "clippy::unreachable" in e for e in errs),
                errs,
            )
            self.assertTrue(
                any(
                    "c_only_indexing" in e and "clippy::panic" in e and "clippy::unreachable" in e
                    for e in errs
                ),
                errs,
            )
            self.assertTrue(any("c_commented" in e for e in errs), errs)
            self.assertTrue(any("c_missing:" in e for e in errs), errs)

    def test_scan_long_fns_handles_multiline_arrays_and_decls(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "core" / "src"
            src.mkdir(parents=True)
            f = src / "sample.rs"
            body_lines = "".join("    let _ = 1;\n" for _ in range(10))
            f.write_text(
                "trait T {\n"
                "    fn decl(\n"
                "        buf: [u8; 4],\n"
                "    );\n"
                "}\n"
                "pub fn big(\n"
                "    buf: [u8; 4],\n"
                ") -> usize {\n" + body_lines + "    0\n"
                "}\n"
                "#[cfg(test)]\n"
                "mod tests {\n"
                "    fn huge_test() {\n" + ("        let _ = 1;\n" * 20) + "    }\n"
                "}\n",
                encoding="utf-8",
            )
            hits = hc.scan_long_fns(f, rel="core/src/sample.rs", max_lines=10)
            self.assertEqual(hits, {"core/src/sample.rs::big": 15})

    def test_check_fn_sizes_ratchet_and_tighten(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "core" / "src"
            src.mkdir(parents=True)
            (src / "a.rs").write_text(
                "fn grew() {\n" + ("    let _ = 1;\n" * 11) + "}\n"
                "fn new_big() {\n" + ("    let _ = 1;\n" * 10) + "}\n"
                "fn shrunk() {\n    let _ = 1;\n}\n",
                encoding="utf-8",
            )
            bp = root / "tools" / "fn_size_baseline.json"
            bp.parent.mkdir(parents=True)
            bp.write_text(
                json.dumps(
                    {
                        "core/src/a.rs::grew": 12,
                        "core/src/a.rs::shrunk": 15,
                        "core/src/gone.rs::old": 20,
                    }
                ),
                encoding="utf-8",
            )
            errs = hc.check_fn_sizes(
                root, ["core"], max_lines=10, headroom_slack=25, baseline_path=bp
            )
            self.assertTrue(any("grew" in e and "grew past" in e for e in errs), errs)
            self.assertTrue(any("new_big" in e and "not in" in e for e in errs), errs)
            self.assertTrue(any("shrunk" in e and "remove it" in e for e in errs), errs)
            self.assertTrue(any("gone.rs::old" in e and "remove it" in e for e in errs), errs)

            written = hc.tighten_fn_size_baseline(root, ["core"], max_lines=10, baseline_path=bp)
            self.assertEqual(written, 2)
            self.assertEqual(
                json.loads(bp.read_text(encoding="utf-8")),
                {"core/src/a.rs::grew": 13, "core/src/a.rs::new_big": 12},
            )
            self.assertEqual(hc.check_fn_sizes(root, ["core"], max_lines=10, baseline_path=bp), [])

    def test_check_fn_sizes_require_empty_baseline(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "core" / "src"
            src.mkdir(parents=True)
            (src / "a.rs").write_text(
                "fn big() {\n" + ("    let _ = 1;\n" * 10) + "}\n",
                encoding="utf-8",
            )
            bp = root / "tools" / "fn_size_baseline.json"
            bp.parent.mkdir(parents=True)
            bp.write_text(json.dumps({"core/src/a.rs::big": 12}), encoding="utf-8")
            errs = hc.check_fn_sizes(
                root, ["core"], max_lines=10, baseline_path=bp, require_empty_baseline=True
            )
            self.assertTrue(
                any("must remain empty" in e and "core/src/a.rs::big" in e for e in errs),
                errs,
            )

            (src / "a.rs").write_text("fn big() {\n    let _ = 1;\n}\n", encoding="utf-8")
            bp.write_text("{}\n", encoding="utf-8")
            self.assertEqual(
                hc.check_fn_sizes(
                    root, ["core"], max_lines=10, baseline_path=bp, require_empty_baseline=True
                ),
                [],
            )

            bp.unlink()
            (src / "a.rs").write_text(
                "fn big() {\n" + ("    let _ = 1;\n" * 10) + "}\n",
                encoding="utf-8",
            )
            missing_errs = hc.check_fn_sizes(
                root, ["core"], max_lines=10, baseline_path=bp, require_empty_baseline=True
            )
            self.assertTrue(
                any("big" in e and "exceeds 10" in e for e in missing_errs),
                missing_errs,
            )

    def test_iter_prod_lines_handles_cfg_test_struct_field(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            p = pathlib.Path(tmp) / "lib.rs"
            p.write_text(
                "fn make() -> S {\n"
                "    S {\n"
                "        #[cfg(test)]\n"
                "        field: AtomicU64::new(0),\n"
                "        real: 1,\n"
                "    }\n"
                "}\n"
                "fn after() {}\n",
                encoding="utf-8",
            )
            lines = [code.strip() for _, _, code in hc.iter_prod_lines(p)]
            self.assertIn("real: 1,", lines)
            self.assertIn("fn after() {}", lines)
            self.assertFalse(any("field:" in line for line in lines))

    def test_check_raw_com_refcount(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            com_rs = root / "crates" / "core" / "base" / "src" / "com.rs"
            com_rs.parent.mkdir(parents=True)
            com_rs.write_text("fn ok(p: &Obj) { p.AddRef(); p.Release(); }\n", encoding="utf-8")

            other_rs = root / "crates" / "hooks" / "hook_demo" / "src" / "bad.rs"
            other_rs.parent.mkdir(parents=True)
            other_rs.write_text(
                "fn prod(p: &Obj) {\n"
                "    p.AddRef();\n"
                "    p.Release();\n"
                "    p.release();\n"
                '    let _ = "p.AddRef()";\n'
                "}\n"
                "#[cfg(test)]\n"
                "mod tests {\n"
                "    fn t(p: &Obj) { p.Release(); }\n"
                "}\n",
                encoding="utf-8",
            )
            hits = hc.check_raw_com_refcount(
                root,
                ["crates/core/base/src", "crates/hooks/hook_demo/src"],
            )
            self.assertEqual(
                hits,
                [
                    "crates/hooks/hook_demo/src/bad.rs:2 p.AddRef();",
                    "crates/hooks/hook_demo/src/bad.rs:3 p.Release();",
                ],
            )

    def test_is_test_file_does_not_skip_substring_matches(self) -> None:
        self.assertTrue(hc.is_test_file(pathlib.Path("tests.rs"), "crates/core/base/src/tests.rs"))
        self.assertTrue(
            hc.is_test_file(pathlib.Path("foo_tests.rs"), "crates/core/base/src/foo_tests.rs")
        )
        self.assertTrue(
            hc.is_test_file(pathlib.Path("tests_helper.rs"), "crates/core/base/src/tests_helper.rs")
        )
        self.assertTrue(
            hc.is_test_file(
                pathlib.Path("foo_tests_extra.rs"), "crates/core/base/src/foo_tests_extra.rs"
            )
        )
        self.assertTrue(
            hc.is_test_file(pathlib.Path("helper.rs"), "crates/core/base/src/tests/helper.rs")
        )
        self.assertFalse(
            hc.is_test_file(pathlib.Path("attest.rs"), "crates/core/base/src/attest.rs")
        )
        self.assertFalse(
            hc.is_test_file(pathlib.Path("latest.rs"), "crates/core/base/src/latest.rs")
        )

        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "crates" / "hooks" / "hook_demo" / "src"
            src.mkdir(parents=True)
            attest = src / "attest.rs"
            attest.write_text("fn a() { unsafe {} }\n", encoding="utf-8")
            latest = src / "latest.rs"
            latest.write_text(
                'fn f(peer_addr: SocketAddr) { log!("got {peer_addr}"); }\n'
                'fn g() { let _ = TcpListener::bind("127.0.0.1:0"); }\n',
                encoding="utf-8",
            )
            self.assertEqual(
                hc.count_undocumented_unsafe(attest, rel="crates/hooks/hook_demo/src/attest.rs"),
                1,
            )
            self.assertEqual(
                hc.check_ip_redaction(root, ["crates/hooks/hook_demo/src"], allowlist=frozenset()),
                [
                    "crates/hooks/hook_demo/src/latest.rs:1: unredacted `peer_addr` in log!/note() (use redact::*)"
                ],
            )
            self.assertEqual(
                hc.check_own_socket_registration(
                    root, ["crates/hooks/hook_demo/src"], allowlist=frozenset()
                ),
                [
                    "crates/hooks/hook_demo/src/latest.rs:2: TcpListener::bind without own::tcp() registration in `g()`"
                ],
            )

    def test_scan_code_line_and_fn_delims_strip_block_comments_and_multiline_raw(self) -> None:
        code, opens, closes = hc._scan_code_line(
            "let x = 1; /* { ignored } /* nested { */ */ let y = { 2 };"
        )
        self.assertEqual((opens, closes), (1, 1))
        self.assertNotIn("ignored", code)
        self.assertNotIn("nested", code)
        self.assertEqual(hc._scan_fn_delims("fn f(/* ( */ a: i32) { /* } */ }"), "(){}")

        with tempfile.TemporaryDirectory() as tmp:
            p = pathlib.Path(tmp) / "block.rs"
            p.write_text(
                "fn before() {}\n"
                "/*\n"
                "#[cfg(test)]\n"
                "mod fake { }\n"
                "*/\n"
                "#[cfg(test)]\n"
                "mod tests {\n"
                '    let s = r#"\n'
                "    }}}\n"
                '    "#;\n'
                "    fn hidden() {}\n"
                "}\n"
                "fn after() {}\n",
                encoding="utf-8",
            )
            lines = [code.strip() for _, _, code in hc.iter_prod_lines(p)]
            self.assertIn("fn before() {}", lines)
            self.assertIn("fn after() {}", lines)
            self.assertFalse(any("hidden" in line for line in lines))

    def test_scan_rust_line_handles_raw_c_strings_and_max_unicode_escape(self) -> None:
        code, opens, closes = hc._scan_code_line('let s = cr#"{"}"#; let c = \'\\u{10FFFF}\'; { }')
        self.assertEqual((opens, closes), (1, 1))
        self.assertIn('cr#"{"}"#', code)
        self.assertEqual(
            hc._scan_fn_delims("let s = cr#\"()[]\"#; let c = '\\u{10FFFF}'; fn f() {}"),
            ";;(){}",
        )

    def test_iter_prod_lines_ignores_cfg_test_inside_multiline_raw_string(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            p = pathlib.Path(tmp) / "raw_cfg.rs"
            p.write_text(
                "fn template() -> &'static str {\n"
                '    r#"\n'
                "#[cfg(test)]\n"
                "mod fake {\n"
                "}\n"
                '"#\n'
                "}\n"
                "fn after_template() {}\n",
                encoding="utf-8",
            )
            prod = list(hc.iter_prod_lines(p))
            lines = [code.strip() for _, _, code in prod]
            self.assertIn("fn after_template() {}", lines)
            by_lineno = {lineno: code for lineno, _, code in prod}
            self.assertEqual(by_lineno[3], " " * len("#[cfg(test)]"))
            self.assertEqual(by_lineno[4], " " * len("mod fake {"))
            self.assertEqual(by_lineno[5], " " * len("}"))

        import hygiene.common as _hc_common

        masked_nl, opens, closes, delims, depth, rh = _hc_common._scan_rust_line(
            "secret.unwrap()\n", block_depth=0, raw_hashes=1
        )
        self.assertEqual(masked_nl, " " * len("secret.unwrap()") + "\n")
        self.assertEqual((opens, closes, delims, depth, rh), (0, 0, "", 0, 1))

    def test_scan_long_fns_stays_synced_after_cfg_test_opening_block_comment(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            p = pathlib.Path(tmp) / "comment_sync.rs"
            p.write_text(
                "#[cfg(test)] fn t() {} /*\n"
                "{\n"
                "*/\n"
                "fn prod() {\n"
                "    let x = 1;\n"
                "    let y = 2;\n"
                "}\n",
                encoding="utf-8",
            )
            long_fns = hc.scan_long_fns(p, rel="demo/src/lib.rs", max_lines=3)
            self.assertEqual(long_fns, {"demo/src/lib.rs::prod": 4})

    def test_check_last_error_guard_flags_immediate_drops(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "crates" / "hooks" / "hook_demo" / "src"
            src.mkdir(parents=True)
            (src / "lib.rs").write_text(
                "fn bad_wildcard() {\n"
                "    let _ = LastErrorGuard::new();\n"
                "}\n"
                "fn bad_bare() {\n"
                "    crate::sys::win::LastErrorGuard::default();\n"
                "}\n"
                "fn bad_drop() {\n"
                "    drop(LastErrorGuard::new());\n"
                "    std::mem::drop(crate::sys::win::LastErrorGuard::default());\n"
                "}\n"
                "fn good() {\n"
                "    let _g = LastErrorGuard::new();\n"
                '    let _ = "let _ = LastErrorGuard::new();";\n'
                '    let _ = "drop(LastErrorGuard::new());";\n'
                "}\n"
                "#[cfg(test)]\n"
                "mod tests {\n"
                "    fn t() { let _ = LastErrorGuard::new(); drop(LastErrorGuard::new()); }\n"
                "}\n",
                encoding="utf-8",
            )
            hits = hc.check_last_error_guard(root, ["crates/hooks/hook_demo/src"])
            self.assertEqual(len(hits), 4, hits)
            self.assertTrue(any("lib.rs:2" in h for h in hits), hits)
            self.assertTrue(any("lib.rs:5" in h for h in hits), hits)
            self.assertTrue(any("lib.rs:8" in h for h in hits), hits)
            self.assertTrue(any("lib.rs:9" in h for h in hits), hits)

    def test_file_cache_single_pass_and_reset(self) -> None:
        import hygiene.common as _hc_common

        with tempfile.TemporaryDirectory() as tmp:
            p = pathlib.Path(tmp) / "sample.rs"
            p.write_text(
                "fn alpha() { let x = 1; }\n#[cfg(test)]\nmod t { fn b() {} }\n", encoding="utf-8"
            )
            with mock.patch.object(
                _hc_common, "_scan_rust_line", wraps=_hc_common._scan_rust_line
            ) as mock_scan:
                with hc.file_cache() as cache:
                    first = list(hc.iter_prod_lines(p))
                    second = list(hc.iter_prod_lines(p))
                    lines = hc.read_cached_lines(p)
                    text = hc.read_cached_text(p)
                    self.assertEqual(first, second)
                    self.assertEqual(len(cache), 1)
                    self.assertEqual(len(lines), 3)
                    self.assertIn("fn alpha()", text)
                    scan_calls_cached = mock_scan.call_count
                    self.assertGreater(scan_calls_cached, 0)
                    _ = list(hc.iter_prod_lines(p))
                    self.assertEqual(mock_scan.call_count, scan_calls_cached)

            p.write_text("fn beta() {}\n", encoding="utf-8")
            fresh_lines = [code.strip() for _, _, code in hc.iter_prod_lines(p)]
            self.assertEqual(fresh_lines, ["fn beta() {}"])

    def test_skip_rust_literal_handles_c_raw_strings_and_max_unicode_char(self) -> None:
        import hygiene.common as _hc_common

        sample = 'let a = cr"hello // not a comment"; let b = cr#"x // y"#; let c = \'\\u{10FFFF}\'; // real'
        stripped = _hc_common._strip_rust_line_comments(sample)
        self.assertIn('cr"hello // not a comment"', stripped)
        self.assertIn('cr#"x // y"#', stripped)
        self.assertIn("'\\u{10FFFF}'", stripped)
        self.assertNotIn("// real", stripped)

    def test_extracted_rust_checks(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            hook_src = root / "crates/hooks/hook_foo/src"
            hook_rt_src = root / "crates/hooks/hook_rt/src"
            hook_src.mkdir(parents=True)
            hook_rt_src.mkdir(parents=True)
            (hook_src / "lib.rs").write_text(
                "use std::sync::Mutex;\n"
                "static D: OnceLock<GenericDetour<fn()>> = OnceLock::new();\n"
                "fn f(m: &std::collections::HashMap<u8, u8>) {\n"
                '    let _ = std::env::var("PEERPARTY_RAW");\n'
                "    let _ = m.get(&1).unwrap();\n"
                "}\n",
                encoding="utf-8",
            )
            (hook_rt_src / "lib.rs").write_text(
                "use std::sync::Mutex;\n"
                "static D: OnceLock<GenericDetour<fn()>> = OnceLock::new();\n",
                encoding="utf-8",
            )
            hook_dirs = ["crates/hooks/hook_foo/src", "crates/hooks/hook_rt/src"]
            self.assertEqual(len(hc.check_brittle_unwraps(root, hook_dirs)), 1)
            self.assertEqual(
                len(hc.check_raw_detours(root, hook_dirs, hook_rt_src="crates/hooks/hook_rt/src")),
                1,
            )
            self.assertEqual(
                len(
                    hc.check_untraced_mutexes(
                        root, hook_dirs, hook_rt_src="crates/hooks/hook_rt/src"
                    )
                ),
                1,
            )
            self.assertEqual(
                len(hc.check_raw_env_literals(root, ["crates/hooks/hook_foo"])),
                1,
            )

    def test_hardened_unwrap_detour_mutex_and_unsafe_impl_checks(self) -> None:
        self.assertIsNotNone(hc.RAW_DETOUR_RE.search("static H: Option<GenericDetour<Fn>> = None;"))
        self.assertIsNotNone(
            hc.RAW_DETOUR_RE.search("static H: OnceCell<GenericDetour<Fn>> = OnceCell::new();")
        )
        self.assertIsNotNone(
            hc.RAW_DETOUR_RE.search("let h: Arc<Mutex<GenericDetour<Fn>>> = todo!();")
        )
        self.assertIsNotNone(hc.UNTRACED_MUTEX_RE.search("use parking_lot::Mutex;"))
        self.assertIsNotNone(hc.UNTRACED_MUTEX_RE.search("let m: parking_lot::Mutex<()> = ...;"))

        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "crates/hooks/hook_bar/src"
            src.mkdir(parents=True)
            (src / "lib.rs").write_text(
                "fn nested_unwrap(m: &HashMap<u32, u32>) {\n"
                "    let _ = m.get(foo()).unwrap();\n"
                "    let _ = ONCE.get().unwrap();\n"
                "    let _ = m.get(a(b())).unwrap();\n"
                "}\n"
                "unsafe impl Send for Foo {}\n"
                "// SAFETY: Foo is exclusively owned.\n"
                "unsafe impl Sync for Foo {}\n",
                encoding="utf-8",
            )
            unwrap_hits = hc.check_brittle_unwraps(root, ["crates/hooks/hook_bar/src"])
            self.assertEqual(len(unwrap_hits), 2, unwrap_hits)
            self.assertTrue(any("lib.rs:2" in h for h in unwrap_hits), unwrap_hits)
            self.assertTrue(any("lib.rs:4" in h for h in unwrap_hits), unwrap_hits)
            self.assertEqual(
                hc.count_undocumented_unsafe(
                    src / "lib.rs", rel="crates/hooks/hook_bar/src/lib.rs"
                ),
                1,
            )

    def test_build_rs_and_build_support_covered_by_ratchets(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            member = root / "crates" / "app" / "demo"
            (member / "src").mkdir(parents=True)
            (member / "build_support").mkdir(parents=True)
            (member / "src" / "lib.rs").write_text("pub fn ok() {}\n", encoding="utf-8")
            (member / "build.rs").write_text(
                "fn main() {\n" + ("    let _ = 1;\n" * 11) + "}\n",
                encoding="utf-8",
            )
            (member / "build_support" / "gen.rs").write_text(
                "pub fn helper() { unsafe {} }\n",
                encoding="utf-8",
            )
            bp_file = root / "tools" / "file_size_baseline.json"
            bp_fn = root / "tools" / "fn_size_baseline.json"
            bp_unsafe = root / "tools" / "unsafe_safety_baseline.json"
            bp_file.parent.mkdir(parents=True)
            bp_file.write_text("{}\n", encoding="utf-8")
            bp_fn.write_text("{}\n", encoding="utf-8")
            bp_unsafe.write_text("{}\n", encoding="utf-8")

            file_errs = hc.check_file_sizes(
                root, ["crates/app/demo"], max_lines=10, baseline_path=bp_file
            )
            fn_errs = hc.check_fn_sizes(
                root, ["crates/app/demo"], max_lines=10, baseline_path=bp_fn
            )
            unsafe_errs = hc.check_unsafe_safety(root, ["crates/app/demo"], baseline_path=bp_unsafe)
            self.assertTrue(any("crates/app/demo/build.rs" in e for e in file_errs), file_errs)
            self.assertTrue(any("crates/app/demo/build.rs::main" in e for e in fn_errs), fn_errs)
            self.assertTrue(
                any("crates/app/demo/build_support/gen.rs" in e for e in unsafe_errs),
                unsafe_errs,
            )

    def test_bare_ffi_long_signature_and_stale_allowlist(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "hook" / "src"
            src.mkdir(parents=True)
            padding = ", ".join(f"arg_{i}: [u8; 4]" for i in range(25))
            (src / "lib.rs").write_text(
                f'pub extern "C" fn long_sig({padding}) {{\n}}\n',
                encoding="utf-8",
            )
            allow = frozenset({("hook/src/lib.rs", "vanished_fn")})
            hits = hc.check_bare_ffi(root, ["hook/src"], ffi_allowlist=allow)
            self.assertIn("hook/src/lib.rs:1 long_sig", hits)
            self.assertTrue(
                any("stale FFI_ALLOWLIST entry" in h and "vanished_fn" in h for h in hits),
                hits,
            )


if __name__ == "__main__":
    unittest.main()
