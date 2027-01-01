"""Unit tests for the mem::transmute ratchet hygiene check."""

import json
import pathlib
import sys
import tempfile
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import hygiene_check as hc  # noqa: E402


class TransmuteHygieneTests(unittest.TestCase):
    """Tests for `check_transmutes` and `tighten_transmute_baseline`."""

    def test_check_transmutes_ratchet_and_tighten(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "core" / "src"
            src.mkdir(parents=True)
            (src / "a.rs").write_text(
                "fn f(x: u32) -> i32 {\n"
                "    unsafe { std::mem::transmute(x) }\n"
                "}\n"
                "fn g(x: u32) -> i32 {\n"
                "    unsafe { core::mem::transmute::<u32, i32>(x) }\n"
                "}\n"
                "#[cfg(test)]\n"
                "mod tests {\n"
                "    fn t(x: u32) -> i32 { unsafe { std::mem::transmute(x) } }\n"
                "}\n",
                encoding="utf-8",
            )
            (src / "b.rs").write_text(
                "fn h(x: u32) -> i32 { unsafe { mem::transmute(x) } }\n",
                encoding="utf-8",
            )
            (src / "clean.rs").write_text(
                "fn copy(x: &u32) -> i32 { unsafe { std::mem::transmute_copy(x) } }\n",
                encoding="utf-8",
            )
            bp = root / "tools" / "transmute_baseline.json"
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
            self.assertEqual(hc.count_transmutes(src / "a.rs", rel="core/src/a.rs"), 2)
            self.assertEqual(hc.count_transmutes(src / "b.rs", rel="core/src/b.rs"), 1)
            self.assertEqual(hc.count_transmutes(src / "clean.rs", rel="core/src/clean.rs"), 0)

            errs = hc.check_transmutes(root, ["core"], baseline_path=bp)
            self.assertTrue(any("a.rs" in e and "grew past" in e for e in errs), errs)
            self.assertTrue(any("b.rs" in e and "not in" in e for e in errs), errs)
            self.assertTrue(any("clean.rs" in e and "remove it" in e for e in errs), errs)
            self.assertTrue(any("gone.rs" in e and "file missing" in e for e in errs), errs)

            written = hc.tighten_transmute_baseline(root, ["core"], baseline_path=bp)
            self.assertEqual(written, 2)
            self.assertEqual(
                json.loads(bp.read_text(encoding="utf-8")),
                {"core/src/a.rs": 2, "core/src/b.rs": 1},
            )
            self.assertEqual(hc.check_transmutes(root, ["core"], baseline_path=bp), [])

    def test_check_transmutes_alerts_on_drop(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "core" / "src"
            src.mkdir(parents=True)
            (src / "a.rs").write_text(
                "fn f(x: u32) -> i32 { unsafe { std::mem::transmute(x) } }\n",
                encoding="utf-8",
            )
            bp = root / "tools" / "transmute_baseline.json"
            bp.parent.mkdir(parents=True)
            bp.write_text(json.dumps({"core/src/a.rs": 2}), encoding="utf-8")

            errs = hc.check_transmutes(root, ["core"], baseline_path=bp)
            self.assertEqual(len(errs), 1, errs)
            self.assertIn("stale headroom", errs[0])
            self.assertIn("actual=1, ceiling=2", errs[0])


if __name__ == "__main__":
    unittest.main()
