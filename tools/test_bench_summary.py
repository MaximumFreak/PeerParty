#!/usr/bin/env python3
"""Unit tests for tools/bench_summary.py."""

from __future__ import annotations

import contextlib
import io
import json
import pathlib
import sys
import tempfile
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import bench_summary as bs  # noqa: E402


def _write_estimate(root: pathlib.Path, bench: str, mean_ns: float) -> None:
    est = root / bench / "main" / "estimates.json"
    est.parent.mkdir(parents=True, exist_ok=True)
    payload = {
        "mean": {"point_estimate": mean_ns},
        "median": {"point_estimate": mean_ns * 0.95},
        "std_dev": {"point_estimate": mean_ns * 0.05},
    }
    est.write_text(json.dumps(payload), encoding="utf-8")


class BenchSummaryTests(unittest.TestCase):
    def test_fmt_ns_units(self) -> None:
        self.assertEqual(bs.fmt_ns(12.34), "12.3 ns")
        self.assertEqual(bs.fmt_ns(1_500.0), "1.50 us")
        self.assertEqual(bs.fmt_ns(2_500_000.0), "2.50 ms")
        self.assertEqual(bs.fmt_ns(3_250_000_000.0), "3.25 s")

    def test_snapshot_and_summarize_thresholds(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            base = pathlib.Path(tmp)
            root = base / "criterion"
            snap = base / "snap"

            _write_estimate(root, "group/bench_a", 1_000.0)
            bs.snapshot_baselines(root, snap)
            self.assertTrue((snap / "group/bench_a/main/estimates.json").is_file())

            # Same value -> 0.0% delta, exit 0.
            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                rc = bs.summarize_and_check(
                    root,
                    snap,
                    title="Bench",
                    warn_threshold=15.0,
                    regression_threshold=30.0,
                )
            self.assertEqual(rc, 0)
            self.assertIn("+0.0%", out.getvalue())

            # +20% -> warning, exit 0.
            _write_estimate(root, "group/bench_a", 1_200.0)
            out = io.StringIO()
            err = io.StringIO()
            with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
                rc = bs.summarize_and_check(
                    root,
                    snap,
                    title="Bench",
                    warn_threshold=15.0,
                    regression_threshold=30.0,
                )
            self.assertEqual(rc, 0)
            self.assertIn("WARNING", out.getvalue())
            self.assertIn("::warning::", err.getvalue())

            # +50% -> regression, exit 1.
            _write_estimate(root, "group/bench_a", 1_500.0)
            out = io.StringIO()
            err = io.StringIO()
            with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
                rc = bs.summarize_and_check(
                    root,
                    snap,
                    title="Bench",
                    warn_threshold=15.0,
                    regression_threshold=30.0,
                )
            self.assertEqual(rc, 1)
            self.assertIn("REGRESSION", out.getvalue())
            self.assertIn("::error::", err.getvalue())

    def test_summarize_empty_dir(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp) / "empty"
            snap = pathlib.Path(tmp) / "snap"
            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                rc = bs.summarize_and_check(
                    root,
                    snap,
                    title="Empty",
                    warn_threshold=15.0,
                    regression_threshold=30.0,
                )
            self.assertEqual(rc, 0)
            self.assertIn("No Criterion estimates found", out.getvalue())


if __name__ == "__main__":
    unittest.main()
