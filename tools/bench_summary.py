"""Snapshot and summarize Criterion benchmark baselines with regression checks."""

from __future__ import annotations

import argparse
import json
import os
import pathlib
import shutil
import sys
import tempfile


def fmt_ns(ns: float) -> str:
    """Format nanoseconds using a readable time unit."""
    if ns >= 1_000_000_000:
        return f"{ns / 1_000_000_000:.2f} s"
    if ns >= 1_000_000:
        return f"{ns / 1_000_000:.2f} ms"
    if ns >= 1_000:
        return f"{ns / 1_000:.2f} us"
    return f"{ns:.1f} ns"


def _default_snapshot_dir() -> pathlib.Path:
    return pathlib.Path(os.environ.get("RUNNER_TEMP", tempfile.gettempdir())) / "criterion-prev"


def _iter_estimates(root: pathlib.Path) -> list[pathlib.Path]:
    if not root.is_dir():
        return []
    result: list[pathlib.Path] = []
    for est_path in sorted(root.rglob("main/estimates.json")):
        rel = est_path.relative_to(root)
        if rel.parts and rel.parts[0] == "report":
            continue
        result.append(est_path)
    return result


def snapshot_baselines(root: pathlib.Path, snap: pathlib.Path) -> None:
    """Copy existing `main/estimates.json` files from `root` into `snap`."""
    if snap.exists():
        shutil.rmtree(snap)
    for est_path in _iter_estimates(root):
        rel = est_path.relative_to(root)
        dst = snap / rel
        dst.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(est_path, dst)


def _point_estimate(data: object, key: str) -> float | None:
    if not isinstance(data, dict):
        return None
    section = data.get(key)
    if not isinstance(section, dict):
        return None
    value = section.get("point_estimate")
    if isinstance(value, int | float) and not isinstance(value, bool):
        return float(value)
    return None


def summarize_and_check(
    root: pathlib.Path,
    snap: pathlib.Path,
    *,
    title: str,
    warn_threshold: float,
    regression_threshold: float,
) -> int:
    """Print Markdown summary, append to `GITHUB_STEP_SUMMARY`, and fail on regressions."""
    rows: list[tuple[str, str, str, str, str]] = []
    warnings: list[tuple[str, float, float, float]] = []
    regressions: list[tuple[str, float, float, float]] = []

    for est_path in _iter_estimates(root):
        bench_name = est_path.parent.parent.relative_to(root).as_posix()
        data = json.loads(est_path.read_text(encoding="utf-8"))
        mean = _point_estimate(data, "mean")
        median = _point_estimate(data, "median")
        std_dev = _point_estimate(data, "std_dev")
        if mean is None:
            continue
        delta = "new"
        prev_path = snap / est_path.relative_to(root)
        if prev_path.is_file():
            prev_data = json.loads(prev_path.read_text(encoding="utf-8"))
            prev_mean = _point_estimate(prev_data, "mean")
            if prev_mean is not None and prev_mean > 0:
                pct = (mean - prev_mean) / prev_mean * 100.0
                if pct > regression_threshold:
                    delta = f"{pct:+.1f}% (REGRESSION)"
                    regressions.append((bench_name, pct, prev_mean, mean))
                elif pct > warn_threshold:
                    delta = f"{pct:+.1f}% (WARNING)"
                    warnings.append((bench_name, pct, prev_mean, mean))
                else:
                    delta = f"{pct:+.1f}%"
        rows.append(
            (
                bench_name,
                fmt_ns(mean),
                fmt_ns(median) if median is not None else "-",
                fmt_ns(std_dev) if std_dev is not None else "-",
                delta,
            )
        )

    lines = [
        f"## {title}",
        "",
        (
            "_Settings: `--warm-up-time 2 --measurement-time 2 --sample-size 40 "
            f"--save-baseline main` (warning: `>{warn_threshold:.1f}%`, "
            f"failure: `>{regression_threshold:.1f}%`)_"
        ),
        "",
    ]
    if rows:
        lines.append("| Benchmark | Mean | Median | Std Dev | Delta vs Previous |")
        lines.append("| --- | ---: | ---: | ---: | ---: |")
        for name, mean_s, median_s, std_dev_s, delta in rows:
            lines.append(f"| `{name}` | {mean_s} | {median_s} | {std_dev_s} | {delta} |")
    else:
        lines.append(
            "_No Criterion estimates found under `target/criterion/**/main/estimates.json`._"
        )

    output = "\n".join(lines) + "\n"
    print(output)
    summary = os.environ.get("GITHUB_STEP_SUMMARY")
    if summary:
        with open(summary, "a", encoding="utf-8") as fh:
            fh.write(output)

    for name, pct, prev_mean, cur_mean in warnings:
        print(
            f"::warning::Benchmark slowdown on {name}: {pct:+.1f}% "
            f"({fmt_ns(prev_mean)} -> {fmt_ns(cur_mean)}, "
            f"warning +{warn_threshold:.1f}%, limit +{regression_threshold:.1f}%)",
            file=sys.stderr,
        )
    if regressions:
        for name, pct, prev_mean, cur_mean in regressions:
            print(
                f"::error::Benchmark regression on {name}: {pct:+.1f}% "
                f"({fmt_ns(prev_mean)} -> {fmt_ns(cur_mean)}, limit +{regression_threshold:.1f}%)",
                file=sys.stderr,
            )
        return 1
    return 0


def _env_float(name: str, default: float) -> float:
    raw = os.environ.get(name)
    if not raw:
        return default
    try:
        return float(raw)
    except ValueError:
        return default


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Snapshot or summarize Criterion benchmark baselines."
    )
    parser.add_argument(
        "--root",
        type=pathlib.Path,
        default=pathlib.Path("target/criterion"),
        help="Criterion output directory (default: target/criterion).",
    )
    parser.add_argument(
        "--snapshot-dir",
        type=pathlib.Path,
        default=_default_snapshot_dir(),
        help="Directory holding the previous baseline snapshot.",
    )
    parser.add_argument(
        "--snapshot",
        action="store_true",
        help="Snapshot existing main/estimates.json files and exit.",
    )
    parser.add_argument(
        "--title",
        default="Criterion Benchmark Baseline (`main`)",
        help="Markdown heading for the benchmark summary.",
    )
    parser.add_argument(
        "--warning-threshold",
        type=float,
        default=_env_float("WARNING_THRESHOLD_PCT", 15.0),
        help="Slowdown percentage threshold for warnings.",
    )
    parser.add_argument(
        "--regression-threshold",
        type=float,
        default=_env_float("REGRESSION_THRESHOLD_PCT", 30.0),
        help="Slowdown percentage threshold for failure.",
    )
    args = parser.parse_args(argv)
    if args.snapshot:
        snapshot_baselines(args.root, args.snapshot_dir)
        return 0
    return summarize_and_check(
        args.root,
        args.snapshot_dir,
        title=args.title,
        warn_threshold=args.warning_threshold,
        regression_threshold=args.regression_threshold,
    )


if __name__ == "__main__":
    raise SystemExit(main())
