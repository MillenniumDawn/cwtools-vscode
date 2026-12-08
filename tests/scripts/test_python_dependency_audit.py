"""The tooling audit covers its targets and never turns a failure into clean."""

import subprocess
from typing import Any

import audit_python_dependencies as audit


def test_audit_targets_locked_dev_group_and_labels_source(
    monkeypatch: Any, capsys: Any
) -> None:
    calls: list[list[str]] = []

    def run(args: list[str], *, check: bool, timeout: int) -> Any:
        calls.append(args)
        assert check is False
        assert timeout == 240
        return subprocess.CompletedProcess(args, 0)

    monkeypatch.setattr(audit.subprocess, "run", run)
    assert audit.main() == 0
    assert len(calls) == len(audit.PLATFORMS)
    for command, target in zip(calls, audit.PLATFORMS, strict=True):
        assert command == [
            "uv",
            "audit",
            "--locked",
            "--only-group",
            "dev",
            "--python-version",
            "3.12",
            "--python-platform",
            target,
            "--service-format",
            "osv",
        ]
    output = capsys.readouterr().out
    assert "contributor tooling; OSV; checked" in output
    assert output.count("No known advisories or adverse statuses") == len(
        audit.PLATFORMS
    )


def test_findings_error_timeout_and_unavailable_uv_fail_closed(
    monkeypatch: Any, capsys: Any
) -> None:
    outcomes = iter(
        [
            subprocess.CompletedProcess([], 1),
            subprocess.TimeoutExpired(["uv"], 240),
            FileNotFoundError("uv is not installed"),
        ]
    )
    calls: list[list[str]] = []

    def run(args: list[str], *, check: bool, timeout: int) -> Any:
        assert check is False
        assert timeout == 240
        calls.append(args)
        result = next(outcomes)
        if isinstance(result, Exception):
            raise result
        return result

    monkeypatch.setattr(audit.subprocess, "run", run)
    assert audit.main() == 1
    assert len(calls) == len(audit.PLATFORMS)
    output = capsys.readouterr().out
    assert "failed or reported findings" in output
    assert output.count("could not complete") == 2
    assert "No known advisories or adverse statuses" not in output


def test_workflow_schedules_and_runs_the_audit() -> None:
    from pathlib import Path

    root = Path(__file__).resolve().parents[2]
    workflow = (
        root / ".github" / "workflows" / "python-dependency-audit.yml"
    ).read_text(encoding="utf-8")
    assert 'cron: "30 6 * * 1"' in workflow
    assert 'version: "0.13.9"' in workflow
    assert "python scripts/build/audit_python_dependencies.py" in workflow
    assert "contents: read" in workflow
    assert "continue-on-error" not in workflow
    assert "workflow_dispatch" not in workflow
