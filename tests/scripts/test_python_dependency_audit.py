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
    assert output.count("No known advisories or adverse statuses") == len(audit.PLATFORMS)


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
