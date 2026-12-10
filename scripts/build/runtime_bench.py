"""Run one bounded synthetic Criterion workload and retain what it measured.

The runtime bench workflow runs this on the schedule and on demand, never on
the PR path. It keeps Criterion's own JSON next to a small manifest saying what
the run measured and what it ran on: source revision, toolchain, runner,
workload definition, configuration and build-cache policy. It compares nothing
between runs and sets no threshold; the only thing it fails on is its own
record being empty or incomplete.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import platform
import subprocess
import sys
from collections.abc import Mapping, Sequence
from datetime import UTC, datetime
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
MANIFEST_NAME = "runtime-bench.json"
LOG_NAME = "bench.log"
SCHEMA_VERSION = 1
CWTOOLS_PREFIX = "CWTOOLS_"
LOG_TAIL_LINES = 40

# The workload. `completion_synthetic` builds its ruleset, type index and scope
# registry in the bench source, so it reads no checkout and no game install.
BENCH_SOURCE = "engine/crates/lsp/benches/completion.rs"
PACKAGE = "cwtools_lsp"
BENCH_TARGET = "completion"
GROUP = "completion_synthetic"
# Bounded so a scheduled run costs tens of seconds of measurement.
SAMPLE_SIZE = 30
WARM_UP_SECONDS = 1.0
MEASUREMENT_SECONDS = 3.0
# What the workflow does: it restores no target directory, because the compile
# is not what this measures. A local run reports the policy as unknown rather
# than claiming what the runner did.
BUILD_CACHE = "disabled"


def run(command: list[str]) -> str:
    """Run a metadata command and return its standard output."""
    return subprocess.run(
        command, cwd=ROOT, check=True, capture_output=True, text=True
    ).stdout


def git_state(root: Path) -> dict[str, object]:
    """The committed revision that was measured, and whether it was clean."""
    revision = run(["git", "-C", str(root), "rev-parse", "HEAD"]).strip()
    if not revision:
        raise RuntimeError("git reported no source revision")
    status = run(
        ["git", "-C", str(root), "status", "--porcelain", "--untracked-files=no"]
    )
    return {"revision": revision, "dirty": bool(status.strip())}


def workflow_state(environ: Mapping[str, str]) -> dict[str, str]:
    """Which run recorded this, from the variables GitHub sets."""
    return {
        "repository": environ.get("GITHUB_REPOSITORY", "local"),
        "ref": environ.get("GITHUB_REF_NAME", "local"),
        "event": environ.get("GITHUB_EVENT_NAME", "local"),
        "run_id": environ.get("GITHUB_RUN_ID", "local"),
        "run_attempt": environ.get("GITHUB_RUN_ATTEMPT", "local"),
    }


def toolchain_state() -> dict[str, object]:
    """The compiler and cargo that produced the bench binary, as each reports itself."""
    return {
        "rustc": run(["rustc", "-Vv"]).strip(),
        "cargo": run(["cargo", "-V"]).strip(),
        "profile": "bench",
    }


def cpu_model() -> str:
    """The processor model, where the platform reports one."""
    try:
        cpuinfo = Path("/proc/cpuinfo").read_text(encoding="utf-8", errors="replace")
    except OSError:
        return "unavailable"
    for line in cpuinfo.splitlines():
        if line.startswith("model name"):
            return line.partition(":")[2].strip()
    return "unavailable"


def runner_state(label: str, environ: Mapping[str, str]) -> dict[str, object]:
    """The machine the numbers came from, which they are meaningless without."""
    return {
        "label": label,
        "os": environ.get("RUNNER_OS", platform.system() or "unknown"),
        "architecture": environ.get("RUNNER_ARCH", platform.machine() or "unknown"),
        "name": environ.get("RUNNER_NAME", platform.node() or "unknown"),
        "cpu_count": os.cpu_count(),
        "cpu_model": cpu_model(),
    }


def workload_state() -> dict[str, object]:
    """The measurement itself, identified by the source-controlled definitions."""
    source = ROOT / BENCH_SOURCE
    return {
        "package": PACKAGE,
        "bench_target": BENCH_TARGET,
        "group": GROUP,
        "filter": GROUP,
        "definitions_file": BENCH_SOURCE,
        "definitions_sha256": hashlib.sha256(source.read_bytes()).hexdigest(),
        "fixture": "generated in the bench source",
        "external_inputs": [],
    }


def benchmark_command() -> list[str]:
    """The one command the manifest describes."""
    return [
        "cargo",
        "bench",
        "--manifest-path",
        "engine/Cargo.toml",
        "--locked",
        "-p",
        PACKAGE,
        "--bench",
        BENCH_TARGET,
        "--",
        "--noplot",
        "--warm-up-time",
        f"{WARM_UP_SECONDS}",
        "--measurement-time",
        f"{MEASUREMENT_SECONDS}",
        "--sample-size",
        str(SAMPLE_SIZE),
        GROUP,
    ]


def bench_environment(
    environ: Mapping[str, str], criterion_home: Path
) -> dict[str, str]:
    """The workload's environment: no checkout overrides, Criterion output here.

    `CWTOOLS_*` covers the corpus, rules and profiling variables. The workload
    needs none of them, and inheriting one would silently measure something
    else or profile the loop. `CRITERION_HOME` puts this run's raw Criterion
    tree in a directory the run creates, so nothing an earlier run or a
    restored cache left behind can be read as this run's output.
    """
    environment = {
        name: value
        for name, value in environ.items()
        if not name.startswith(CWTOOLS_PREFIX)
    }
    environment["CRITERION_HOME"] = str(criterion_home)
    return environment


def cleared_environment(environ: Mapping[str, str]) -> list[str]:
    """The overrides this run dropped, which should be empty in CI."""
    return sorted(name for name in environ if name.startswith(CWTOOLS_PREFIX))


def build_cache_state(environ: Mapping[str, str]) -> str:
    """The workflow's restore policy; unknown on any other machine."""
    return BUILD_CACHE if environ.get("GITHUB_ACTIONS") == "true" else "unknown"


def config_state(cleared: list[str], environ: Mapping[str, str]) -> dict[str, object]:
    """What was asked of Criterion, as opposed to what it measured."""
    return {
        "sample_size": SAMPLE_SIZE,
        "warm_up_seconds": WARM_UP_SECONDS,
        "measurement_seconds": MEASUREMENT_SECONDS,
        "locked": True,
        "plotting": "disabled",
        "build_cache": build_cache_state(environ),
        "cargo_target_dir": environ.get("CARGO_TARGET_DIR", "default"),
        "command": benchmark_command(),
        "environment_cleared": cleared,
    }


def benchmark_id(raw: object, metadata: Path) -> str:
    """The benchmark's name, from Criterion's own metadata for it."""
    if not isinstance(raw, dict) or not isinstance(raw.get("full_id"), str):
        raise RuntimeError(f"{metadata} has no benchmark id")
    return str(raw["full_id"])


def sample_count(samples: Path, identifier: str) -> int:
    """How many samples Criterion took, refusing unpaired, empty or short ones."""
    raw = json.loads(samples.read_text(encoding="utf-8"))
    if not isinstance(raw, dict):
        raise RuntimeError(f"Criterion samples for {identifier} are not an object")
    iterations = raw.get("iters")
    timings = raw.get("times")
    if not isinstance(iterations, list) or not iterations:
        raise RuntimeError(f"Criterion recorded no samples for {identifier}")
    if not isinstance(timings, list) or len(timings) != len(iterations):
        raise RuntimeError(
            f"Criterion samples for {identifier} do not pair iterations and timings"
        )
    if len(iterations) != SAMPLE_SIZE:
        raise RuntimeError(
            f"{identifier} took {len(iterations)} samples, not the configured"
            f" {SAMPLE_SIZE}"
        )
    return len(iterations)


def measured_benchmarks(criterion_home: Path) -> list[dict[str, object]]:
    """What Criterion recorded for this run, refusing anything incomplete."""
    benchmarks: list[dict[str, object]] = []
    for metadata in sorted(criterion_home.glob("**/new/benchmark.json")):
        new_directory = metadata.parent
        identifier = benchmark_id(
            json.loads(metadata.read_text(encoding="utf-8")), metadata
        )
        if not identifier.startswith(f"{GROUP}/"):
            raise RuntimeError(f"{identifier} is outside the measured group {GROUP}")
        if not (new_directory / "estimates.json").is_file():
            raise RuntimeError(f"{identifier} has no estimates")
        benchmarks.append(
            {
                "id": identifier,
                "samples": sample_count(new_directory / "sample.json", identifier),
            }
        )
    return benchmarks


def save(path: Path, manifest: Mapping[str, object]) -> None:
    path.write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")


def run_benchmark(
    command: Sequence[str], log: Path, environment: Mapping[str, str]
) -> int:
    """Run the workload once, keeping its console output in the record."""
    with log.open("w", encoding="utf-8") as handle:
        return subprocess.run(
            list(command),
            cwd=ROOT,
            env=dict(environment),
            stdout=handle,
            stderr=subprocess.STDOUT,
            check=False,
        ).returncode


def log_tail(log: Path) -> str:
    """The end of the workload's console output, if it left one."""
    if not log.is_file():
        return "(the workload left no log)"
    lines = log.read_text(encoding="utf-8", errors="replace").splitlines()
    return "\n".join(lines[-LOG_TAIL_LINES:])


def prepare_output(output: Path) -> Path:
    """A destination this run creates, so no stale file can pass as its output."""
    if output.exists():
        raise RuntimeError(
            f"{output} already exists; a run writes into a new directory so "
            "earlier Criterion output cannot be recorded as this run's"
        )
    output.mkdir(parents=True)
    return output


def run_workload(output: Path, label: str) -> int:
    output = prepare_output(output.resolve())
    criterion_home = output / "criterion"
    environment = bench_environment(os.environ, criterion_home)
    manifest: dict[str, object] = {
        "schema": SCHEMA_VERSION,
        "workflow": "runtime-bench",
        "recorded_at": datetime.now(UTC).isoformat(timespec="seconds"),
        "status": "starting",
        "source": git_state(ROOT) | workflow_state(os.environ),
        "toolchain": toolchain_state(),
        "runner": runner_state(label, os.environ),
        "workload": workload_state(),
        "config": config_state(cleared_environment(os.environ), os.environ),
        "benchmarks": [],
    }
    manifest_path = output / MANIFEST_NAME
    save(manifest_path, manifest)

    log = output / LOG_NAME
    benchmarks: list[dict[str, object]] = []
    try:
        code = run_benchmark(benchmark_command(), log, environment)
    except OSError as error:
        manifest["status"] = f"failed to start: {error}"
        save(manifest_path, manifest)
        sys.stderr.write(f"runtime bench: could not start the workload: {error}\n")
        return 1
    if code != 0:
        manifest["status"] = f"exited {code}"
    else:
        try:
            benchmarks = measured_benchmarks(criterion_home)
        except (OSError, RuntimeError, ValueError) as error:
            manifest["status"] = f"incomplete: {error}"
        else:
            manifest["status"] = "complete" if benchmarks else "no results"
    manifest["benchmarks"] = benchmarks
    save(manifest_path, manifest)

    print(f"Runtime bench {manifest['status']}: {manifest_path}")
    for benchmark in benchmarks:
        print(f"  {benchmark['id']}: {benchmark['samples']} samples")
    if manifest["status"] != "complete":
        sys.stderr.write(f"Runtime bench {manifest['status']}.\n{log_tail(log)}\n")
        return code or 1
    return 0


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--runner-label", required=True)
    args = parser.parse_args()
    try:
        return run_workload(args.output, args.runner_label)
    except (OSError, RuntimeError) as error:
        sys.stderr.write(f"runtime bench: {error}\n")
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
