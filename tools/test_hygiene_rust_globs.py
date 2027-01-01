"""Unit tests for the glob re-export ratchet hygiene check."""

import json
import pathlib
import sys
import tempfile
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import hygiene_check as hc  # noqa: E402


class GlobReexportsHygieneTests(unittest.TestCase):
    """Tests for `check_glob_reexports` and `tighten_glob_reexports_baseline`."""

    def test_check_glob_reexports_ratchet_and_tighten(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "core" / "src"
            src.mkdir(parents=True)
            (src / "a.rs").write_text(
                "pub use inner::*;\n"
                "pub(crate) use other::*;\n"
                "use private_glob::*;\n"
                "#[cfg(test)]\n"
                "mod tests {\n"
                "    pub use test_glob::*;\n"
                "}\n",
                encoding="utf-8",
            )
            (src / "b.rs").write_text("pub use foo::*;\n", encoding="utf-8")
            (src / "clean.rs").write_text("pub use bar::{A, B};\n", encoding="utf-8")
            bp = root / "tools" / "glob_reexports_baseline.json"
            bp.parent.mkdir(parents=True)
            bp.write_text(
                json.dumps(
                    {
                        "core/src/a.rs": 1,
                        "core/src/clean.rs": 1,
                        "core/src/gone.rs": 2,
                    }
                ),
                encoding="utf-8",
            )
            self.assertEqual(hc.count_glob_reexports(src / "a.rs", rel="core/src/a.rs"), 2)
            self.assertEqual(hc.count_glob_reexports(src / "clean.rs", rel="core/src/clean.rs"), 0)

            errs = hc.check_glob_reexports(root, ["core"], baseline_path=bp)
            self.assertTrue(any("a.rs" in e and "grew past" in e for e in errs), errs)
            self.assertTrue(any("b.rs" in e and "not in" in e for e in errs), errs)
            self.assertTrue(any("clean.rs" in e and "remove it" in e for e in errs), errs)
            self.assertTrue(any("gone.rs" in e and "file missing" in e for e in errs), errs)

            written = hc.tighten_glob_reexports_baseline(root, ["core"], baseline_path=bp)
            self.assertEqual(written, 2)
            self.assertEqual(
                json.loads(bp.read_text(encoding="utf-8")),
                {"core/src/a.rs": 2, "core/src/b.rs": 1},
            )
            self.assertEqual(hc.check_glob_reexports(root, ["core"], baseline_path=bp), [])

    def test_count_glob_reexports_multiline_and_braced(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "core" / "src"
            src.mkdir(parents=True)
            rs = src / "multi.rs"
            rs.write_text(
                "pub use foo::{a, *};\n"
                "pub use bar::{\n"
                "    baz::*,\n"
                "};\n"
                "pub(crate) use qux::{\n"
                "    *,\n"
                "};\n"
                "pub use clean::{\n"
                "    Alpha,\n"
                "    Beta,\n"
                "};\n"
                "use private::{\n"
                "    *,\n"
                "};\n",
                encoding="utf-8",
            )
            self.assertEqual(hc.count_glob_reexports(rs, rel="core/src/multi.rs"), 3)


if __name__ == "__main__":
    unittest.main()
