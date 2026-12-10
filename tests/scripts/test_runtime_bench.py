"""Guards on the scheduled runtime bench's manifest and its workflow wiring."""

import hashlib
import json
import os
import re
import sys
from collections.abc import Mapping
from pathlib import Path
from typing import Any

import pytest

import runtime_bench

ROOT = Path(__file__).resolve().parents[2]
WORKFLOW = ROOT / ".github" / "workflows" / "runtime-bench.yml"
PROFILING = ROOT / "docs" / "engine" / "PROFILING.md"
REVISION = "9668bd6c" + "0" * 32
RUSTC = "\n".join(
    [
        "rustc 1.99.1 (5f94df478 2026-08-27)",
        "binary: rustc",
        "commit-hash: 5f94df478",
        "commit-date: 2026-08-27",
        "host: x86_64-unknown-linux-gnu",
        "release: 1.99.1",
        "LLVM version: 21.1.0",
    ]
)


def write_benchmark(criterion: Path, identifier: str, samples: int = 30) -> None:
    """One benchmark in the shape Criterion 0.8 leaves under CRITERION_HOME."""
    new = criterion / identifier / "new"
    new.mkdir(parents=True)
    (new / "benchmark.json").write_text(
        json.dumps({"full_id": identifier}), encoding="utf-8"
    )
    (new / "estimates.json").write_text(
        json.dumps({"mean": {"point_estimate": 1.0}}), encoding="utf-8"
    )
    (new / "sample.json").write_text(
        json.dumps({"iters": [1] * samples, "times": [1.0] * samples}),
        encoding="utf-8",
    )


def fake_metadata(command: list[str]) -> str:
    """Answer the metadata commands `run_workload` makes without running them."""
    if command[0] == "git":
        return f"{REVISION}\n" if "rev-parse" in command else ""
    if command[0] == "rustc":
        return RUSTC
    return "cargo 1.99.1 (5f94df478 2026-08-27)\n"


def workflow_environment(monkeypatch: pytest.MonkeyPatch) -> None:
    """The GitHub variables a scheduled run carries, held still for the manifest."""
    monkeypatch.setenv("GITHUB_REPOSITORY", "MillenniumDawn/cwtools-vscode")
    monkeypatch.setenv("GITHUB_REF_NAME", "main")
    monkeypatch.setenv("GITHUB_EVENT_NAME", "schedule")
    monkeypatch.setenv("GITHUB_RUN_ID", "1234")
    monkeypatch.setenv("GITHUB_RUN_ATTEMPT", "1")
    monkeypatch.setenv("RUNNER_ARCH", "X64")
    monkeypatch.setenv("GITHUB_ACTIONS", "true")
    monkeypatch.delenv("GITHUB_STEP_SUMMARY", raising=False)
    monkeypatch.delenv("CARGO_TARGET_DIR", raising=False)
    # A developer's shell may point the engine at a checkout; a scheduled run
    # starts without one.
    for name in [name for name in os.environ if name.startswith("CWTOOLS_")]:
        monkeypatch.delenv(name)


def recorded_manifest(output: Path) -> dict[str, Any]:
    """The manifest this run wrote, as JSON objects rather than checked fields."""
    manifest: dict[str, Any] = json.loads(
        (output / runtime_bench.MANIFEST_NAME).read_text("utf-8")
    )
    return manifest


def test_workload_command_bounds_the_group_and_keeps_the_lock() -> None:
    command = runtime_bench.benchmark_command()

    assert command[:2] == ["cargo", "bench"]
    assert "--locked" in command
    assert command[command.index("-p") + 1] == runtime_bench.PACKAGE
    assert command[command.index("--bench") + 1] == runtime_bench.BENCH_TARGET
    assert command[-1] == runtime_bench.GROUP
    assert command[command.index("--sample-size") + 1] == str(runtime_bench.SAMPLE_SIZE)


def test_workload_environment_cannot_inherit_a_checkout(tmp_path: Path) -> None:
    criterion = tmp_path / "criterion"
    environ = {
        "PATH": "/bin",
        "CWTOOLS_CORPUS": "/corpus",
        "CWTOOLS_PROFILE": "1",
    }

    environment = runtime_bench.bench_environment(environ, criterion)

    assert environment == {"PATH": "/bin", "CRITERION_HOME": str(criterion)}
    assert runtime_bench.cleared_environment(environ) == [
        "CWTOOLS_CORPUS",
        "CWTOOLS_PROFILE",
    ]


def test_existing_output_directory_is_refused_rather_than_reused(
    tmp_path: Path,
) -> None:
    output = tmp_path / "runtime-bench"
    output.mkdir()
    stale = output / runtime_bench.MANIFEST_NAME
    stale.write_text("an earlier run\n", encoding="utf-8")

    with pytest.raises(RuntimeError, match="already exists"):
        runtime_bench.run_workload(output, "local")

    assert stale.read_text(encoding="utf-8") == "an earlier run\n"


def test_main_reports_a_refused_output(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    output = tmp_path / "runtime-bench"
    output.mkdir()
    monkeypatch.setattr(
        sys,
        "argv",
        ["runtime_bench", "--output", str(output), "--runner-label", "local"],
    )

    assert runtime_bench.main() == 1

    assert "already exists" in capsys.readouterr().err


def test_manifest_names_what_the_numbers_were_measured_on(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    output = tmp_path / "runtime-bench"
    monkeypatch.setattr(runtime_bench, "run", fake_metadata)
    workflow_environment(monkeypatch)
    identifier = f"{runtime_bench.GROUP}/effect_key/no_token"

    def measure(_command: list[str], log: Path, environment: Mapping[str, str]) -> int:
        write_benchmark(Path(environment["CRITERION_HOME"]), identifier)
        log.write_text("cargo bench: measured\n", encoding="utf-8")
        return 0

    monkeypatch.setattr(runtime_bench, "run_benchmark", measure)

    assert runtime_bench.run_workload(output, "ubuntu-latest") == 0

    manifest = recorded_manifest(output)
    assert manifest["status"] == "complete"
    assert manifest["benchmarks"] == [{"id": identifier, "samples": 30}]
    assert manifest["source"] == {
        "revision": REVISION,
        "dirty": False,
        "repository": "MillenniumDawn/cwtools-vscode",
        "ref": "main",
        "event": "schedule",
        "run_id": "1234",
        "run_attempt": "1",
    }
    assert manifest["toolchain"]["rustc"] == RUSTC
    assert "host: x86_64-unknown-linux-gnu" in manifest["toolchain"]["rustc"]
    assert manifest["toolchain"]["profile"] == "bench"
    assert manifest["runner"]["label"] == "ubuntu-latest"
    assert manifest["runner"]["architecture"] == "X64"
    assert manifest["workload"]["definitions_file"] == runtime_bench.BENCH_SOURCE
    assert (
        manifest["workload"]["definitions_sha256"]
        == hashlib.sha256((ROOT / runtime_bench.BENCH_SOURCE).read_bytes()).hexdigest()
    )
    assert manifest["workload"]["external_inputs"] == []
    assert manifest["config"]["sample_size"] == runtime_bench.SAMPLE_SIZE
    assert manifest["config"]["warm_up_seconds"] == runtime_bench.WARM_UP_SECONDS
    assert manifest["config"]["measurement_seconds"] == (
        runtime_bench.MEASUREMENT_SECONDS
    )
    assert manifest["config"]["build_cache"] == "disabled"
    assert manifest["config"]["cargo_target_dir"] == "default"
    assert manifest["config"]["environment_cleared"] == []
    assert (output / runtime_bench.LOG_NAME).is_file()


def test_a_run_that_measures_nothing_is_not_complete(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    output = tmp_path / "runtime-bench"
    monkeypatch.setattr(runtime_bench, "run", fake_metadata)
    workflow_environment(monkeypatch)

    def nothing(
        _command: list[str], _log: Path, _environment: Mapping[str, str]
    ) -> int:
        return 0

    monkeypatch.setattr(runtime_bench, "run_benchmark", nothing)

    assert runtime_bench.run_workload(output, "local") == 1

    assert recorded_manifest(output)["status"] == "no results"


def break_native_record(new: Path, damage: str) -> None:
    """Damage one benchmark's retained Criterion data the run has to refuse."""
    if damage == "no-sample-file":
        (new / "sample.json").unlink()
    elif damage == "empty-samples":
        (new / "sample.json").write_text(
            json.dumps({"iters": [], "times": []}), encoding="utf-8"
        )
    elif damage == "unpaired-samples":
        (new / "sample.json").write_text(
            json.dumps(
                {
                    "iters": [1] * 30,
                    "times": [1.0] * 29,
                }
            ),
            encoding="utf-8",
        )
    elif damage == "fewer-samples-than-configured":
        (new / "sample.json").write_text(
            json.dumps(
                {
                    "iters": [1] * (runtime_bench.SAMPLE_SIZE - 1),
                    "times": [1.0] * (runtime_bench.SAMPLE_SIZE - 1),
                }
            ),
            encoding="utf-8",
        )
    elif damage == "no-estimates":
        (new / "estimates.json").unlink()
    elif damage == "malformed-samples":
        (new / "sample.json").write_text("{not json", encoding="utf-8")
    elif damage == "outside-the-group":
        return
    else:
        raise AssertionError(damage)


@pytest.mark.parametrize(
    "damage",
    [
        "outside-the-group",
        "no-sample-file",
        "empty-samples",
        "unpaired-samples",
        "fewer-samples-than-configured",
        "no-estimates",
        "malformed-samples",
    ],
)
def test_invalid_native_records_are_not_complete(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, damage: str
) -> None:
    output = tmp_path / "runtime-bench"
    monkeypatch.setattr(runtime_bench, "run", fake_metadata)
    workflow_environment(monkeypatch)
    identifier = (
        "completion_candidate_filtering/icon_token"
        if damage == "outside-the-group"
        else f"{runtime_bench.GROUP}/effect_key/no_token"
    )

    def measure(_command: list[str], _log: Path, environment: Mapping[str, str]) -> int:
        criterion = Path(environment["CRITERION_HOME"])
        write_benchmark(criterion, identifier)
        break_native_record(criterion / identifier / "new", damage)
        return 0

    monkeypatch.setattr(runtime_bench, "run_benchmark", measure)

    assert runtime_bench.run_workload(output, "local") == 1

    manifest = recorded_manifest(output)
    assert manifest["status"].startswith("incomplete:")
    assert manifest["benchmarks"] == []


def test_a_workload_that_cannot_start_is_not_left_starting(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    output = tmp_path / "runtime-bench"
    monkeypatch.setattr(runtime_bench, "run", fake_metadata)
    workflow_environment(monkeypatch)

    def broken(_command: list[str], _log: Path, _environment: Mapping[str, str]) -> int:
        raise OSError("cargo: not found")

    monkeypatch.setattr(runtime_bench, "run_benchmark", broken)

    assert runtime_bench.run_workload(output, "local") == 1

    manifest = recorded_manifest(output)
    assert manifest["status"].startswith("failed to start")


def test_build_cache_policy_is_only_known_for_the_workflow() -> None:
    assert runtime_bench.build_cache_state({"GITHUB_ACTIONS": "true"}) == "disabled"
    assert runtime_bench.build_cache_state({}) == "unknown"


def test_failed_workload_keeps_the_manifest_and_log(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    output = tmp_path / "runtime-bench"
    monkeypatch.setattr(runtime_bench, "run", fake_metadata)
    workflow_environment(monkeypatch)

    def fail(_command: list[str], log: Path, _environment: Mapping[str, str]) -> int:
        log.write_text("error[E0432]: unresolved import\n", encoding="utf-8")
        return 3

    monkeypatch.setattr(runtime_bench, "run_benchmark", fail)

    assert runtime_bench.run_workload(output, "local") == 3

    manifest = recorded_manifest(output)
    assert manifest["status"] == "exited 3"
    assert manifest["benchmarks"] == []
    assert "unresolved import" in capsys.readouterr().err


def test_workflow_is_scheduled_and_retains_the_record() -> None:
    workflow = WORKFLOW.read_text(encoding="utf-8")

    assert "schedule:" in workflow
    assert "workflow_dispatch:" in workflow
    assert "pull_request" not in workflow
    assert "runs-on: ubuntu-latest" in workflow
    assert re.search(r"uses: actions/checkout@[0-9a-f]{40}", workflow)
    assert re.search(r"uses: actions/upload-artifact@[0-9a-f]{40}", workflow)
    assert "uses: ./.github/actions/setup-rust" in workflow
    # The workload is timed, so no compiled artifact is restored for it.
    assert 'cache-target-path: ""' in workflow
    assert "cargo clean" not in workflow
    # The helper writes the record, so the label it stamps is the job's.
    assert "python3 ../scripts/build/runtime_bench.py" in workflow
    assert "--runner-label ubuntu-latest" in workflow
    assert "--output runtime-bench" in workflow
    assert "path: engine/runtime-bench" in workflow
    assert "if-no-files-found: error" in workflow
    assert "retention-days: 90" in workflow


def test_the_workload_constants_match_the_bench_source() -> None:
    bench = (ROOT / runtime_bench.BENCH_SOURCE).read_text(encoding="utf-8")

    assert f'benchmark_group("{runtime_bench.GROUP}")' in bench
    assert f"group.sample_size({runtime_bench.SAMPLE_SIZE})" in bench
    # The group must stay checkout-free: that is what lets the workflow read no
    # corpus, no rules and no base game.
    assert "CWTOOLS_" not in bench


def test_profiling_docs_describe_the_workflow_and_the_helper() -> None:
    docs = PROFILING.read_text(encoding="utf-8")

    assert ".github/workflows/runtime-bench.yml" in docs
    assert "scripts/build/runtime_bench.py" in docs
    assert runtime_bench.GROUP in docs
