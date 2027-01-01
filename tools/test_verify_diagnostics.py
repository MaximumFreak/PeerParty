#!/usr/bin/env python3
"""Unit tests for structured diagnostic parsers in tools/verify/diagnostics.py."""

from __future__ import annotations

import contextlib
import io
import json
import pathlib
import sys
import unittest
from unittest import mock

_TOOLS_DIR = str(pathlib.Path(__file__).resolve().parent)
if _TOOLS_DIR not in sys.path:
    sys.path.insert(0, _TOOLS_DIR)

import verify.diagnostics as vd  # noqa: E402
import verify.plan as vp  # noqa: E402
import verify.runner as vr  # noqa: E402


class LinterDiagnosticsTests(unittest.TestCase):
    def test_parse_ruff_diagnostics(self) -> None:
        root = pathlib.Path(__file__).resolve().parent.parent
        item = {
            "code": "F401",
            "filename": str(root / "tools" / "demo.py"),
            "location": {"row": 5, "column": 8},
            "message": "`os` imported but unused",
            "fix": {"message": "Remove unused import: `os`"},
        }
        syntax_item = {
            "code": None,
            "filename": "tools/bad.py",
            "location": {"row": 1, "column": 1},
            "message": "SyntaxError: invalid syntax",
            "fix": None,
        }
        raw = json.dumps([item, item, syntax_item])
        diags = vd.parse_ruff_diagnostics(raw, root=root)
        self.assertEqual(len(diags), 2)
        self.assertEqual(
            diags[0],
            {
                "file": "tools/demo.py",
                "line": 5,
                "code": "F401",
                "message": "`os` imported but unused",
                "suggestion": "Remove unused import: `os`",
                "severity": "error",
            },
        )
        self.assertEqual(diags[1]["code"], "")
        self.assertEqual(diags[1]["suggestion"], "")

    def test_parse_typos_diagnostics(self) -> None:
        sample = "t" + "eh"
        raw = "\n".join(
            [
                json.dumps(
                    {
                        "type": "typo",
                        "path": "./docs/guide.md",
                        "line_num": 12,
                        "typo": sample,
                        "corrections": ["the"],
                    }
                ),
                json.dumps(
                    {
                        "type": "typo",
                        "path": "README.md",
                        "line_num": 3,
                        "typo": "fo",
                        "corrections": ["for", "of"],
                    }
                ),
                json.dumps({"type": "other", "path": "README.md", "line_num": 1}),
            ]
        )
        diags = vd.parse_typos_diagnostics(raw)
        self.assertEqual(len(diags), 2)
        self.assertEqual(
            diags[0],
            {
                "file": "docs/guide.md",
                "line": 12,
                "code": "typo",
                "message": f"`{sample}` should be `the`",
                "suggestion": "the",
                "severity": "error",
            },
        )
        self.assertEqual(diags[1]["suggestion"], "for, of")

    def test_parse_shellcheck_diagnostics(self) -> None:
        raw = json.dumps(
            [
                {
                    "file": ".githooks/pre-push",
                    "line": 15,
                    "code": 2086,
                    "level": "warning",
                    "message": "Double quote to prevent globbing and word splitting.",
                    "fix": {"replacements": [{"replacement": '"$var"'}]},
                },
                {
                    "file": ".githooks/pre-push",
                    "line": 22,
                    "code": 2034,
                    "level": "error",
                    "message": "foo appears unused.",
                    "fix": None,
                },
            ]
        )
        diags = vd.parse_shellcheck_diagnostics(raw)
        self.assertEqual(len(diags), 2)
        self.assertEqual(diags[0]["code"], "SC2086")
        self.assertEqual(diags[0]["suggestion"], '"$var"')
        self.assertEqual(diags[0]["severity"], "warning")
        self.assertEqual(diags[1]["code"], "SC2034")
        self.assertEqual(diags[1]["suggestion"], "")
        self.assertEqual(diags[1]["severity"], "error")

    def test_parse_actionlint_diagnostics(self) -> None:
        self.assertEqual(vd.parse_actionlint_diagnostics("null"), [])
        self.assertEqual(vd.parse_actionlint_diagnostics(""), [])
        raw = json.dumps(
            [
                {
                    "message": "shellcheck reported issue in this script",
                    "filepath": ".github/workflows/ci.yml",
                    "line": 42,
                    "kind": "shellcheck",
                },
                {
                    "message": "unexpected key",
                    "filepath": ".github/workflows/ci.yml",
                    "line": 7,
                    "kind": "",
                },
            ]
        )
        diags = vd.parse_actionlint_diagnostics(raw)
        self.assertEqual(len(diags), 2)
        self.assertEqual(
            diags[0],
            {
                "file": ".github/workflows/ci.yml",
                "line": 42,
                "code": "shellcheck",
                "message": "shellcheck reported issue in this script",
                "suggestion": "",
                "severity": "error",
            },
        )
        self.assertEqual(diags[1]["code"], "actionlint")

    def test_parse_cargo_deny_diagnostics(self) -> None:
        err_line = json.dumps(
            {
                "type": "diagnostic",
                "fields": {
                    "severity": "error",
                    "code": "B0001",
                    "message": "found 1 duplicate entry",
                    "filename": "Cargo.lock",
                    "labels": [{"line": 99, "message": "duplicate crate"}],
                    "notes": ["upgrade crate to unify versions"],
                },
            }
        )
        warn_line = json.dumps(
            {
                "type": "diagnostic",
                "fields": {
                    "severity": "warning",
                    "code": "L0002",
                    "message": "unused allow rule",
                },
            }
        )
        summary_line = json.dumps({"type": "summary", "fields": {"errors": 1}})
        raw = f"{err_line}\n{err_line}\n{summary_line}\n"
        diags = vd.parse_cargo_deny_diagnostics(raw)
        self.assertEqual(len(diags), 1)
        self.assertEqual(
            diags[0],
            {
                "file": "Cargo.lock",
                "line": 99,
                "code": "B0001",
                "message": "found 1 duplicate entry",
                "suggestion": "upgrade crate to unify versions",
                "severity": "error",
            },
        )
        self.assertTrue(vd._has_cargo_deny_error_diagnostic(raw))
        self.assertFalse(vd._has_cargo_deny_error_diagnostic(warn_line))
        self.assertEqual(vd.parse_cargo_deny_diagnostics(warn_line)[0]["severity"], "warning")

    def test_parse_cargo_machete_diagnostics(self) -> None:
        raw = (
            "cargo-machete found the following unused dependencies in this directory:\n"
            "peerparty_core -- ./crates/core/core/Cargo.toml:\n"
            "\tserde_json\n"
            "\trand\n"
            "\n"
            "peerparty_base -- ./crates/core/base/Cargo.toml:\n"
            "\tthiserror\n"
            "\n"
            "If you believe cargo-machete has made a mistake, please ignore it.\n"
        )
        diags = vd.parse_cargo_machete_diagnostics(raw)
        self.assertEqual(len(diags), 3)
        self.assertEqual(diags[0]["file"], "crates/core/core/Cargo.toml")
        self.assertIsNone(diags[0]["line"])
        self.assertEqual(diags[0]["code"], "unused-dependency")
        self.assertIn("serde_json", str(diags[0]["message"]))
        self.assertEqual(diags[2]["file"], "crates/core/base/Cargo.toml")
        self.assertIn("thiserror", str(diags[2]["message"]))

    def test_run_steps_dispatches_linter_diagnostics_and_warning_tail(self) -> None:
        root = pathlib.Path(__file__).resolve().parent.parent
        ruff_payload = json.dumps(
            [
                {
                    "code": "F401",
                    "filename": "tools/a.py",
                    "location": {"row": 1, "column": 1},
                    "message": "unused import",
                    "fix": {"message": "Remove import"},
                }
            ]
        )
        deny_warn = json.dumps(
            {
                "type": "diagnostic",
                "fields": {"severity": "warning", "code": "L0002", "message": "warn only"},
            }
        )
        steps = [
            vp.Step(
                "ruff",
                (sys.executable, "-c", f"import sys; print({ruff_payload!r}); sys.exit(1)"),
            ),
            vp.Step(
                "cargo-deny",
                (
                    sys.executable,
                    "-c",
                    f"import sys; print({deny_warn!r}); print('fatal config error'); sys.exit(1)",
                ),
            ),
            vp.Step(
                "typos",
                (sys.executable, "-c", "import sys; print('not json failure'); sys.exit(2)"),
            ),
        ]
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            rc = vr.run_steps(
                steps,
                root=root,
                warnings=[],
                platform_name="linux",
                as_json=True,
                keep_going=True,
            )
        self.assertEqual(rc, 1)
        data = json.loads(buf.getvalue())
        by_name = {s["name"]: s for s in data["steps"]}
        self.assertEqual(by_name["ruff"]["tail"], "")
        self.assertEqual(len(by_name["ruff"]["diagnostics"]), 1)
        self.assertEqual(len(by_name["cargo-deny"]["diagnostics"]), 1)
        self.assertIn("fatal config error", by_name["cargo-deny"]["tail"])
        self.assertNotIn("diagnostics", by_name["typos"])
        self.assertIn("not json failure", by_name["typos"]["tail"])

    def test_parse_mypy_diagnostics(self) -> None:
        root = pathlib.Path(__file__).resolve().parent.parent
        raw = (
            f"{root / 'tools' / 'demo.py'}:12: error: Incompatible return value type "
            "[return-value]\n"
            "tools/warn.py:8: warning: Unused ignore comment [unused-ignore]\n"
            "tools/other.py:5:8: note: Revealed type is 'builtins.int'\n"
            "Found 1 error in 1 file (checked 10 source files)\n"
        )
        diags = vd.parse_mypy_diagnostics(raw, root=root)
        self.assertEqual(len(diags), 2)
        self.assertEqual(
            diags[0],
            {
                "file": "tools/demo.py",
                "line": 12,
                "code": "return-value",
                "message": "Incompatible return value type",
                "suggestion": "",
                "severity": "error",
            },
        )
        self.assertEqual(diags[1]["severity"], "warning")

    def test_parse_ruff_format_diagnostics(self) -> None:
        root = pathlib.Path(__file__).resolve().parent.parent
        raw = (
            f"Would reformat: {root / 'tools' / 'a.py'}\n"
            "Would reformat: tests/b.py\n"
            "2 files would be reformatted, 10 files already formatted\n"
        )
        diags = vd.parse_ruff_format_diagnostics(raw, root=root)
        self.assertEqual(
            diags,
            [
                {
                    "file": "tools/a.py",
                    "line": None,
                    "code": "format",
                    "message": "Would reformat: tools/a.py",
                    "suggestion": "Run: ruff format tools tests",
                    "severity": "error",
                },
                {
                    "file": "tests/b.py",
                    "line": None,
                    "code": "format",
                    "message": "Would reformat: tests/b.py",
                    "suggestion": "Run: ruff format tools tests",
                    "severity": "error",
                },
            ],
        )

    def test_run_steps_dispatches_mypy_and_ruff_format_diagnostics(self) -> None:
        root = pathlib.Path(__file__).resolve().parent.parent
        steps = [
            vp.Step(
                "mypy",
                (
                    sys.executable,
                    "-c",
                    "import sys; print('tools/a.py:3: error: bad type [assignment]'); sys.exit(1)",
                ),
            ),
            vp.Step(
                "ruff-format",
                (
                    sys.executable,
                    "-c",
                    "import sys; print('Would reformat: tools/b.py'); sys.exit(1)",
                ),
            ),
        ]
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            rc = vr.run_steps(
                steps,
                root=root,
                warnings=[],
                platform_name="linux",
                as_json=True,
                keep_going=True,
            )
        self.assertEqual(rc, 1)
        data = json.loads(buf.getvalue())
        by_name = {s["name"]: s for s in data["steps"]}
        self.assertEqual(len(by_name["mypy"]["diagnostics"]), 1)
        self.assertEqual(by_name["mypy"]["diagnostics"][0]["code"], "assignment")
        self.assertEqual(len(by_name["ruff-format"]["diagnostics"]), 1)
        self.assertEqual(by_name["ruff-format"]["diagnostics"][0]["file"], "tools/b.py")

    def test_parse_rustfmt_diagnostics(self) -> None:
        root = pathlib.Path(__file__).resolve().parent.parent
        raw = (
            f"Diff in {root / 'crates' / 'core' / 'base' / 'src' / 'lib.rs'} at line 42:\n"
            "-let x=1;\n"
            "+let x = 1;\n"
            "Diff in fuzz/fuzz_targets/decode.rs:7:\n"
        )
        diags = vd.parse_rustfmt_diagnostics(raw, root=root)
        self.assertEqual(len(diags), 2)
        self.assertEqual(diags[0]["file"], "crates/core/base/src/lib.rs")
        self.assertEqual(diags[0]["line"], 42)
        self.assertEqual(diags[0]["code"], "format")
        self.assertEqual(diags[0]["suggestion"], "Run: cargo fmt --all")
        self.assertEqual(diags[1]["file"], "fuzz/fuzz_targets/decode.rs")
        self.assertEqual(diags[1]["line"], 7)

        fuzz_diags = vd.parse_rustfmt_diagnostics(
            "Diff in fuzz/fuzz_targets/decode.rs at line 3:\n", is_fuzz=True
        )
        self.assertEqual(
            fuzz_diags[0]["suggestion"], "Run: cargo fmt --manifest-path fuzz/Cargo.toml"
        )

    def test_parse_notices_and_vendor_retour_diagnostics(self) -> None:
        notices_raw = (
            "THIRD-PARTY-NOTICES.md: header declares 10 crates but 9 crate bullets were found\n"
            "THIRD-PARTY-NOTICES.md: crate 'foo 1.0.0' is not present in Cargo.lock\n"
            "THIRD-PARTY-NOTICES.md: direct runtime dependency 'bar' is missing from notices\n"
        )
        ndiags = vd.parse_notices_diagnostics(notices_raw)
        self.assertEqual(len(ndiags), 3)
        self.assertEqual(
            [d["code"] for d in ndiags],
            ["count-mismatch", "stale-notice", "missing-notice"],
        )
        self.assertEqual(ndiags[0]["file"], "THIRD-PARTY-NOTICES.md")

        notices_json = json.dumps(
            {
                "ok": False,
                "count": 9,
                "errors": [
                    "THIRD-PARTY-NOTICES.md: header declares 10 crates but 9 crate bullets were found",
                    "THIRD-PARTY-NOTICES.md: direct runtime dependency 'bar' is missing from notices",
                ],
            }
        )
        njdiags = vd.parse_notices_diagnostics(notices_json)
        self.assertEqual(len(njdiags), 2)
        self.assertEqual([d["code"] for d in njdiags], ["count-mismatch", "missing-notice"])

        retour_raw = (
            "vendor/retour/src/error.rs: SHA-256 mismatch (expected aaa, actual bbb)\n"
            "vendor/retour/PATCHES.md: missing documentation entry for `src/error.rs`\n"
        )
        vdiags = vd.parse_vendor_retour_diagnostics(retour_raw)
        self.assertEqual(len(vdiags), 2)
        self.assertEqual(vdiags[0]["file"], "vendor/retour/src/error.rs")
        self.assertEqual(vdiags[0]["code"], "sha256-mismatch")
        self.assertEqual(vdiags[1]["file"], "vendor/retour/PATCHES.md")
        self.assertEqual(vdiags[1]["code"], "missing-file")

        retour_json = json.dumps(
            {
                "ok": False,
                "version": "0.3.1",
                "count": 41,
                "errors": [
                    "vendor/retour/src/error.rs: SHA-256 mismatch (expected aaa, actual bbb)",
                    "vendor/retour/PATCHES.md: missing documentation entry for `src/error.rs`",
                ],
            }
        )
        vjdiags = vd.parse_vendor_retour_diagnostics(retour_json)
        self.assertEqual(len(vjdiags), 2)
        self.assertEqual([d["code"] for d in vjdiags], ["sha256-mismatch", "missing-file"])

    def test_run_steps_dispatches_rustfmt_notices_vendor_retour_diagnostics(self) -> None:
        root = pathlib.Path(__file__).resolve().parent.parent
        steps = [
            vp.Step(
                "rustfmt",
                (
                    sys.executable,
                    "-c",
                    "import sys; print('Diff in crates/core/base/src/lib.rs at line 5:'); sys.exit(1)",
                ),
            ),
            vp.Step(
                "rustfmt-fuzz",
                (
                    sys.executable,
                    "-c",
                    "import sys; print('Diff in fuzz/fuzz_targets/a.rs at line 2:'); sys.exit(1)",
                ),
            ),
            vp.Step(
                "check-notices",
                (
                    sys.executable,
                    "-c",
                    "import sys; print(\"THIRD-PARTY-NOTICES.md: direct runtime dependency 'x' is missing from notices\"); sys.exit(1)",
                ),
            ),
            vp.Step(
                "check-vendor-retour",
                (
                    sys.executable,
                    "-c",
                    "import sys; print('vendor/retour/src/util.rs: SHA-256 mismatch (expected a, actual b)'); sys.exit(1)",
                ),
            ),
        ]
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            rc = vr.run_steps(
                steps,
                root=root,
                warnings=[],
                platform_name="linux",
                as_json=True,
                keep_going=True,
            )
        self.assertEqual(rc, 1)
        data = json.loads(buf.getvalue())
        by_name = {s["name"]: s for s in data["steps"]}
        self.assertEqual(by_name["rustfmt"]["tail"], "")
        self.assertEqual(by_name["rustfmt"]["diagnostics"][0]["line"], 5)
        self.assertEqual(
            by_name["rustfmt-fuzz"]["diagnostics"][0]["suggestion"],
            "Run: cargo fmt --manifest-path fuzz/Cargo.toml",
        )
        self.assertEqual(by_name["check-notices"]["tail"], "")
        self.assertEqual(by_name["check-notices"]["diagnostics"][0]["code"], "missing-notice")
        self.assertEqual(by_name["check-vendor-retour"]["tail"], "")
        self.assertEqual(
            by_name["check-vendor-retour"]["diagnostics"][0]["code"], "sha256-mismatch"
        )

    def test_parse_test_diagnostics_nextest_and_cargo_test(self) -> None:
        nextest_out = (
            "    FAIL [   0.012s] (1/2) peerparty_base foo::bar\n"
            "--- STDERR: peerparty_base foo::bar ---\n"
            "thread 'foo::bar' panicked at crates/core/base/src/foo.rs:42:9:\n"
            "assertion failed: x == y\n"
            "    TIMEOUT [  60.000s] (2/2) peerparty_core baz::qux\n"
        )
        ndiags = vd.parse_test_diagnostics(nextest_out)
        prefix = "$env:PEERPARTY_HOOKS='none';" if vd.os.name == "nt" else "PEERPARTY_HOOKS=none"
        self.assertEqual(len(ndiags), 2)
        self.assertEqual(ndiags[0]["code"], "fail")
        self.assertEqual(ndiags[0]["file"], "crates/core/base/src/foo.rs")
        self.assertEqual(ndiags[0]["line"], 42)
        self.assertIn("assertion failed: x == y", str(ndiags[0]["message"]))
        self.assertEqual(
            ndiags[0]["suggestion"],
            f"Re-run: {prefix} cargo nextest run --profile ci --locked "
            "-p peerparty_base -E 'test(=foo::bar)'",
        )
        self.assertEqual(ndiags[1]["code"], "timeout")
        self.assertEqual(ndiags[1]["file"], "")
        self.assertIsNone(ndiags[1]["line"])
        self.assertEqual(
            ndiags[1]["suggestion"],
            f"Re-run: {prefix} cargo nextest run --profile ci --locked "
            "-p peerparty_core --test-threads 6 -E 'test(=baz::qux)'",
        )

        cargo_test_out = (
            "running 2 tests\n"
            "test alpha::ok ... ok\n"
            "test beta::boom ... FAILED\n"
            "\n"
            "failures:\n"
            "\n"
            "---- beta::boom stdout ----\n"
            "thread 'beta::boom' panicked at 'boom detail', crates/core/base/src/beta.rs:17:5\n"
            "\n"
            "failures:\n"
            "    beta::boom\n"
        )
        cdiags = vd.parse_test_diagnostics(cargo_test_out)
        self.assertEqual(len(cdiags), 1)
        self.assertEqual(cdiags[0]["code"], "test-failed")
        self.assertEqual(cdiags[0]["severity"], "error")
        self.assertEqual(cdiags[0]["file"], "crates/core/base/src/beta.rs")
        self.assertEqual(cdiags[0]["line"], 17)
        self.assertIn("boom detail", str(cdiags[0]["message"]))
        self.assertEqual(
            cdiags[0]["suggestion"],
            f"Re-run: {prefix} cargo test --locked -- --exact beta::boom",
        )

        assert_eq_out = (
            "test eq::mismatch ... FAILED\n"
            "\n"
            "failures:\n"
            "\n"
            "---- eq::mismatch stdout ----\n"
            "thread 'eq::mismatch' panicked at crates/core/base/src/eq.rs:10:5:\n"
            "assertion `left == right` failed\n"
            "  left: 1\n"
            " right: 2\n"
            "note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace\n"
            "\n"
            "failures:\n"
            "    eq::mismatch\n"
        )
        eq_diags = vd.parse_test_diagnostics(assert_eq_out)
        self.assertEqual(len(eq_diags), 1)
        self.assertEqual(eq_diags[0]["severity"], "error")
        msg = str(eq_diags[0]["message"])
        self.assertIn("assertion `left == right` failed", msg)
        self.assertIn("left: 1", msg)
        self.assertIn("right: 2", msg)
        self.assertNotIn("RUST_BACKTRACE", msg)

    def test_parse_test_diagnostics_cargo_test_tracks_active_crate(self) -> None:
        cargo_out = (
            "     Running unittests src/lib.rs (target/debug/deps/peerparty_core-0123456789abcdef)\n"
            "\n"
            "running 2 tests\n"
            "test core::ok ... ok\n"
            "test core::boom ... FAILED\n"
            "\n"
            "failures:\n"
            "\n"
            "---- core::boom stdout ----\n"
            "thread 'core::boom' panicked at crates/core/core/src/core.rs:11:5:\n"
            "core failure\n"
            "\n"
            "failures:\n"
            "    core::boom\n"
            "\n"
            "     Running unittests src\\lib.rs (target\\debug\\deps\\peerparty_base-fedcba9876543210.exe)\n"
            "\n"
            "running 1 test\n"
            "test base::fail ... FAILED\n"
            "\n"
            "failures:\n"
            "\n"
            "---- base::fail stdout ----\n"
            "thread 'base::fail' panicked at crates/core/base/src/base.rs:22:3:\n"
            "base failure\n"
        )
        diags = vd.parse_test_diagnostics(cargo_out)
        prefix = "$env:PEERPARTY_HOOKS='none';" if vd.os.name == "nt" else "PEERPARTY_HOOKS=none"
        self.assertEqual(len(diags), 2)
        self.assertEqual(
            diags[0]["suggestion"],
            f"Re-run: {prefix} cargo test --locked -p peerparty_core "
            "-- --test-threads 6 --exact core::boom",
        )
        self.assertEqual(diags[0]["file"], "crates/core/core/src/core.rs")
        self.assertEqual(diags[0]["line"], 11)
        self.assertEqual(
            diags[1]["suggestion"],
            f"Re-run: {prefix} cargo test --locked -p peerparty_base -- --exact base::fail",
        )
        self.assertEqual(diags[1]["file"], "crates/core/base/src/base.rs")
        self.assertEqual(diags[1]["line"], 22)

    def test_parse_test_diagnostics_cargo_test_does_not_pass_integ_target_as_pkg(self) -> None:
        cargo_out = (
            "     Running unittests src/lib.rs (target/debug/deps/peerparty_base-0123456789abcdef)\n"
            "running 1 test\n"
            "test base::ok ... ok\n"
            "     Running tests/my_integ.rs (target/debug/deps/my_integ-abcdef0123456789)\n"
            "running 1 test\n"
            "test integ::crash ... FAILED\n"
        )
        diags = vd.parse_test_diagnostics(cargo_out)
        prefix = "$env:PEERPARTY_HOOKS='none';" if vd.os.name == "nt" else "PEERPARTY_HOOKS=none"
        self.assertEqual(len(diags), 1)
        self.assertEqual(
            diags[0]["suggestion"],
            f"Re-run: {prefix} cargo test --locked -- --exact integ::crash",
        )

    def test_format_test_rerun_suggestion_windows_and_posix(self) -> None:
        self.assertEqual(
            vd._format_test_rerun_suggestion(
                "nextest", "foo::bar", "peerparty_core::bin", is_windows=True
            ),
            "Re-run: $env:PEERPARTY_HOOKS='none'; cargo nextest run --profile ci --locked "
            "-p peerparty_core --test-threads 6 -E 'test(=foo::bar)'",
        )
        self.assertEqual(
            vd._format_test_rerun_suggestion(
                "nextest", "foo::bar", "peerparty_core::bin", is_windows=False
            ),
            "Re-run: PEERPARTY_HOOKS=none cargo nextest run --profile ci --locked "
            "-p peerparty_core --test-threads 6 -E 'test(=foo::bar)'",
        )
        self.assertEqual(
            vd._format_test_rerun_suggestion(
                "cargo-test", "alpha::beta", "peerparty_base", is_windows=True
            ),
            "Re-run: $env:PEERPARTY_HOOKS='none'; cargo test --locked "
            "-p peerparty_base -- --exact alpha::beta",
        )
        self.assertEqual(
            vd._format_test_rerun_suggestion(
                "cargo-test", "alpha::beta", "peerparty_base", is_windows=False
            ),
            "Re-run: PEERPARTY_HOOKS=none cargo test --locked "
            "-p peerparty_base -- --exact alpha::beta",
        )

    def test_run_steps_dispatches_test_diagnostics(self) -> None:
        root = pathlib.Path(__file__).resolve().parent.parent
        steps = [
            vp.Step(
                "tests",
                (
                    sys.executable,
                    "-c",
                    "import sys; print('test gamma::bad ... FAILED'); sys.exit(1)",
                ),
            )
        ]
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            rc = vr.run_steps(
                steps,
                root=root,
                warnings=[],
                platform_name="linux",
                as_json=True,
                keep_going=True,
            )
        self.assertEqual(rc, 1)
        data = json.loads(buf.getvalue())
        step = data["steps"][0]
        self.assertEqual(step["tail"], "")
        self.assertEqual(step["diagnostics"][0]["code"], "test-failed")
        self.assertIn("gamma::bad", step["diagnostics"][0]["message"])

    def test_parse_test_diagnostics_rustc_error_spans(self) -> None:
        rustc_out = (
            "   Compiling peerparty_base v0.1.0\n"
            "error[E0425]: cannot find value `missing` in this scope\n"
            "  --> crates/core/base/src/lib.rs:19:9\n"
            "   |\n"
            "19 |     let x = missing;\n"
            "   |             ^^^^^^^ not found in this scope\n"
            "\n"
            "error: aborting due to 1 previous error\n"
            "error: could not compile `peerparty_base` (lib test) due to 1 previous error\n"
        )
        diags = vd.parse_test_diagnostics(rustc_out)
        self.assertEqual(len(diags), 1)
        self.assertEqual(diags[0]["file"], "crates/core/base/src/lib.rs")
        self.assertEqual(diags[0]["line"], 19)
        self.assertEqual(diags[0]["code"], "E0425")
        self.assertIn("cannot find value `missing`", str(diags[0]["message"]))

    def test_parse_vk_layer_probe_diagnostics_and_runner_dispatch(self) -> None:
        root = pathlib.Path(__file__).resolve().parent.parent
        probe_out = (
            "PASS: libpeerparty_vk_layer.so loads via dlopen\n"
            "FAIL: dlopen(RTLD_NOW) failed for target/debug/libpeerparty_vk_layer.so: undefined symbol: foo\n"
            "FAIL: libpeerparty_vk_layer.so missing required exported symbols: glXSwapBuffers\n"
        )
        diags = vd.parse_vk_layer_probe_diagnostics(probe_out, root=root)
        self.assertEqual(len(diags), 2)
        self.assertEqual(diags[0]["code"], "dlopen-failed")
        self.assertEqual(diags[0]["file"], "target/debug/libpeerparty_vk_layer.so")
        self.assertIsNone(diags[0]["line"])
        self.assertEqual(diags[1]["code"], "missing-symbols")

        alt_probe_out = (
            "FAIL: dlopen(RTLD_NOW) failed for /alt/target/debug/libpeerparty_vk_layer.so: "
            "undefined symbol: foo\n"
        )
        alt_diags = vd.parse_vk_layer_probe_diagnostics(alt_probe_out, root=root)
        self.assertEqual(
            alt_diags[0]["suggestion"],
            "Re-run: python3 tests/linux_runtime_probe.py "
            "--vk-layer /alt/target/debug/libpeerparty_vk_layer.so",
        )

        steps = [
            vp.Step(
                "vk-layer-probe",
                (
                    sys.executable,
                    "-c",
                    "import sys; print('FAIL: vulkaninfo not found in PATH'); sys.exit(1)",
                ),
            )
        ]
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            rc = vr.run_steps(
                steps,
                root=root,
                warnings=[],
                platform_name="linux",
                as_json=True,
            )
        self.assertEqual(rc, 1)
        step = json.loads(buf.getvalue())["steps"][0]
        self.assertEqual(step["tail"], "")
        self.assertEqual(step["diagnostics"][0]["code"], "missing-tool")
        self.assertEqual(step["diagnostics"][0]["file"], "tests/linux_runtime_probe.py")

    def test_parse_shader_diagnostics_and_runner_dispatch(self) -> None:
        root = pathlib.Path(__file__).resolve().parent.parent
        drift_out = (
            "ok: crates/hooks/hook_video/src/video/vkshaders.rs\n"
            "DRIFT: crates/app/gfx/src/vkblit_shaders.rs is out of date; run `python3 tools/vk_shaders.py`\n"
        )
        drift_diags = vd.parse_shader_diagnostics(drift_out, root=root)
        self.assertEqual(len(drift_diags), 1)
        self.assertEqual(drift_diags[0]["code"], "shader-drift")
        self.assertEqual(drift_diags[0]["file"], "crates/app/gfx/src/vkblit_shaders.rs")
        self.assertIsNone(drift_diags[0]["line"])

        compile_out = (
            "naga failed on compositor.frag:\n"
            "error: expected `;` at compositor.frag:42:9\n"
            "  42 | float x = 1.0\n"
        )
        compile_diags = vd.parse_shader_diagnostics(compile_out, root=root)
        self.assertEqual(len(compile_diags), 1)
        self.assertEqual(compile_diags[0]["code"], "naga-compile-error")
        self.assertEqual(compile_diags[0]["file"], "compositor.frag")
        self.assertEqual(compile_diags[0]["line"], 42)
        self.assertIn("expected `;`", str(compile_diags[0]["message"]))

        missing_diags = vd.parse_shader_diagnostics("naga isn't on PATH: cargo install naga-cli\n")
        self.assertEqual(len(missing_diags), 1)
        self.assertEqual(missing_diags[0]["code"], "missing-tool")
        self.assertEqual(missing_diags[0]["file"], "tools/vk_shaders.py")

        steps = [
            vp.Step(
                "shaders-check",
                (
                    sys.executable,
                    "-c",
                    "import sys; print('DRIFT: crates/app/gfx/src/vkblit_shaders.rs is out of date; run `python3 tools/vk_shaders.py`'); sys.exit(1)",
                ),
            )
        ]
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            rc = vr.run_steps(
                steps,
                root=root,
                warnings=[],
                platform_name="linux",
                as_json=True,
            )
        self.assertEqual(rc, 1)
        step = json.loads(buf.getvalue())["steps"][0]
        self.assertEqual(step["tail"], "")
        self.assertEqual(step["diagnostics"][0]["code"], "shader-drift")
        self.assertEqual(step["diagnostics"][0]["file"], "crates/app/gfx/src/vkblit_shaders.rs")

    def test_format_unittest_rerun_suggestion_is_platform_aware(self) -> None:
        with mock.patch.object(vd.os, "name", "nt"):
            self.assertEqual(
                vd._format_unittest_rerun_suggestion("test_foo (test_mod.Mod.test_foo)"),
                'Re-run: python -m unittest discover -s tools -p "test_mod.py" -k test_foo',
            )
        with mock.patch.object(vd.os, "name", "posix"):
            self.assertEqual(
                vd._format_unittest_rerun_suggestion("test_foo (test_mod.Mod.test_foo)"),
                'Re-run: python3 -m unittest discover -s tools -p "test_mod.py" -k test_foo',
            )


if __name__ == "__main__":
    unittest.main()
