#!/usr/bin/env python3

from __future__ import annotations

import json
import os
import shutil
import subprocess
import sys
from collections.abc import Iterable
from pathlib import Path
from typing import Any

SCRIPT_DIR = Path(__file__).resolve().parent
REPO_ROOT = SCRIPT_DIR.parent

Metric = dict[str, float | int | None]
FileCoverage = dict[str, Metric]


def _pct(covered: int, total: int) -> float | None:
    if total == 0:
        return None
    return 100.0 * covered / total


def _int(value: str) -> int | None:
    try:
        return int(value)
    except ValueError:
        return None


def _count(metric: Metric, key: str) -> int:
    value = metric[key]
    return value if isinstance(value, int) else 0


def _metric(covered: int, total: int) -> Metric:
    return {
        "covered": covered,
        "total": total,
        "skipped": 0,
        "pct": _pct(covered, total),
    }


def _relpath(sf: str, resolved_root: Path, workspace: Path) -> str:
    raw = Path(sf)
    abs_path = raw if raw.is_absolute() else workspace / raw
    try:
        return abs_path.resolve().relative_to(resolved_root).as_posix()
    except ValueError:
        return raw.as_posix().replace("\\", "/")


# The explicit LF/LH, FNF/FNH and BRF/BRH summary tags, in that order.
SUMMARY_TAGS = ("LF", "LH", "FNF", "FNH", "BRF", "BRH")


def lcov_to_summary(text: str, repo_root: Path, workspace: Path) -> dict[str, Any]:
    return summarize_lcov_lines(text.splitlines(), repo_root, workspace)


def summarize_lcov_lines(
    lines: Iterable[str], repo_root: Path, workspace: Path
) -> dict[str, Any]:
    resolved_root = repo_root.resolve()
    files: dict[str, FileCoverage] = {}
    current: str | None = None
    # Counted from DA, FNDA and BRDA records as they arrive: total and hit,
    # for lines, functions and branches. Used only where the record has no
    # explicit summary tag for that value.
    counted = [0] * 6
    explicit: dict[str, int] = {}

    def flush() -> None:
        nonlocal current
        if current is not None:
            lines_total, lines_covered, fn_total, fn_covered, br_total, br_covered = (
                value if (value := explicit.get(tag, -1)) >= 0 else fallback
                for tag, fallback in zip(SUMMARY_TAGS, counted, strict=True)
            )
            if lines_total != 0:
                files[current] = {
                    "lines": _metric(lines_covered, lines_total),
                    "statements": _metric(lines_covered, lines_total),
                    "functions": _metric(fn_covered, fn_total),
                    "branches": _metric(br_covered, br_total),
                }
        current = None
        counted[:] = [0] * 6
        explicit.clear()

    for raw_line in lines:
        line = raw_line.strip()
        if line == "end_of_record":
            flush()
            continue
        tag, sep, value = line.partition(":")
        if not sep:
            continue
        if tag == "SF":
            flush()
            current = _relpath(value, resolved_root, workspace)
        elif tag == "DA":
            hits = _int(value.split(",")[1] if "," in value else "0")
            if hits is not None:
                counted[0] += 1
                counted[1] += hits > 0
        elif tag == "FNDA":
            hits = _int(value.split(",")[0] if "," in value else "0")
            if hits is not None:
                counted[2] += 1
                counted[3] += hits > 0
        elif tag == "BRDA":
            counted[4] += 1
            counted[5] += value.rsplit(",", 1)[-1] not in {"-", "0"}
        elif tag in SUMMARY_TAGS:
            parsed = _int(value)
            if parsed is not None:
                explicit[tag] = parsed
    flush()

    totals = {
        "lines": _metric(0, 0),
        "statements": _metric(0, 0),
        "functions": _metric(0, 0),
        "branches": _metric(0, 0),
    }
    if files:
        for name in ("lines", "statements", "functions", "branches"):
            covered = sum(_count(item[name], "covered") for item in files.values())
            total = sum(_count(item[name], "total") for item in files.values())
            totals[name] = _metric(covered, total)

    return {"total": totals, **files}


def write_summary(lcov: Path, dest: Path, repo_root: Path, workspace: Path) -> None:
    # Streamed, so a large report is never held whole or as a list of lines.
    with lcov.open(encoding="utf-8") as report:
        summary = summarize_lcov_lines(report, repo_root, workspace)
    dest.write_text(json.dumps(summary, indent=2) + "\n", encoding="utf-8")


def reset_coverage_outputs(coverage_dir: Path) -> tuple[Path, Path]:
    # Drop prior reports so a failure leaves no stale summary behind (#662).
    coverage_dir.mkdir(parents=True, exist_ok=True)
    lcov = coverage_dir / "lcov.info"
    summary = coverage_dir / "coverage-summary.json"
    lcov.unlink(missing_ok=True)
    summary.unlink(missing_ok=True)
    return lcov, summary


def main() -> int:
    workspace = Path(os.environ.get("CWTOOLS_RS") or (REPO_ROOT / "engine"))
    lcov, summary = reset_coverage_outputs(workspace / "target" / "coverage")
    if shutil.which("cargo-llvm-cov") is None:
        print(
            "cargo-llvm-cov is required. Install it with: cargo install cargo-llvm-cov",
            file=sys.stderr,
        )
        return 1

    # Floor sits just under the measured baseline; CI pins the same value.
    threshold = os.environ.get("COVERAGE_THRESHOLD", "94.4")
    # `crates/lsp/src/lib.rs` is the entrypoint's other half after the bin/lib
    # split (#471): module declarations, `run`, and the `#[cfg(test)] mod tests`
    # that used to sit in `main.rs`. Excluding it alongside `main.rs` keeps the
    # measured file set identical to before the split -- `server.rs` still
    # carries the `Backend`/`LanguageServer` dispatch the gate is for (#662).
    ignore = r"(crates/lsp/src/(main|lib)\.rs|crates/cli/src/main\.rs)"

    first = subprocess.run(
        [
            "cargo",
            "llvm-cov",
            "--locked",
            "--workspace",
            "--all-features",
            "--lcov",
            "--output-path",
            str(lcov),
            "--ignore-filename-regex",
            ignore,
            "--fail-under-lines",
            threshold,
        ],
        cwd=workspace,
        check=False,
    )
    if first.returncode != 0:
        return first.returncode
    if not lcov.is_file():
        print(
            f"cargo llvm-cov did not produce {lcov} despite exit 0",
            file=sys.stderr,
        )
        return 1
    write_summary(lcov, summary, REPO_ROOT, workspace)

    second = subprocess.run(
        [
            "cargo",
            "llvm-cov",
            "report",
            "--summary-only",
            "--ignore-filename-regex",
            ignore,
        ],
        cwd=workspace,
        check=False,
    )
    return second.returncode


if __name__ == "__main__":
    sys.exit(main())
