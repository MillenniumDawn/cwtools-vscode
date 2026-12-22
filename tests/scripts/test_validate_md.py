import json
import os
import subprocess
import sys
import textwrap
from pathlib import Path

import pytest

from workflow_helpers import workflow_step

WORKFLOW = Path(__file__).resolve().parents[2] / ".github/workflows/validate-md.yml"


def test_validation_is_manual_and_uses_pinned_rules() -> None:
    workflow = WORKFLOW.read_text(encoding="utf-8")
    triggers = workflow.split("permissions:", 1)[0]
    assert "on:\n  workflow_dispatch:" in triggers
    assert "default: none" in triggers
    assert "pull_request:" not in triggers and "push:" not in triggers
    assert "schedule:" not in triggers
    assert "contents: read" in workflow and "write" not in workflow
    assert "cargo build --locked --release -p cwtools_cli" in workflow
    assert "sha256sum --check cwtools-linux-x64.tar.gz.sha256" in workflow
    assert "tar -xzf cwtools-linux-x64.tar.gz" in workflow
    assert ".pins.hoi4" in workflow and "rules-pins-v2.json" in workflow
    assert "ref: ${{ steps.pin.outputs.sha }}" in workflow
    assert "ref: ${{ inputs.mod_ref }}" in workflow
    assert "!cancelled() && steps.validate.outputs.report == 'true'" in workflow
    assert "path: artifacts/report.json" in workflow


@pytest.mark.skipif(sys.platform != "linux", reason="Ubuntu workflow uses bash and jq")
@pytest.mark.parametrize(
    ("threshold", "cli_status", "report", "expected"),
    [
        ("none", 0, "findings", 0),
        ("none", 0, "empty", 0),
        ("error", 1, "findings", 1),
        ("none", 3, "findings", 3),
        ("none", 4, "missing", 4),
        ("none", 0, "missing", 2),
    ],
)
def test_manual_run_keeps_reports_only_for_complete_scans(
    tmp_path: Path, threshold: str, cli_status: int, report: str, expected: int
) -> None:
    step = workflow_step(WORKFLOW.read_text(encoding="utf-8"), "Validate the full mod")
    script = textwrap.dedent(step.split("        run: |\n", 1)[1])
    binary = tmp_path / "artifacts/cli/cwtools"
    binary.parent.mkdir(parents=True)
    binary.write_text(
        '#!/bin/sh\nprintf "%s\\n" "$@" > args\nexit "$CLI_STATUS"\n',
        encoding="utf-8",
    )
    binary.chmod(0o755)
    if report != "missing":
        rows = [] if report == "empty" else [{"severity": "Error", "code": "CW225"}]
        (tmp_path / "artifacts/report.json").write_text(
            json.dumps(
                {"schemaVersion": 1, "reported": len(rows), "diagnostics": rows}
            ),
            encoding="utf-8",
        )
    output = tmp_path / "output"
    summary = tmp_path / "summary"
    result = subprocess.run(
        ["bash", "-eo", "pipefail"],
        input=script,
        text=True,
        cwd=tmp_path,
        env={
            **os.environ,
            "RUNNER_TEMP": str(tmp_path),
            "GITHUB_OUTPUT": str(output),
            "GITHUB_STEP_SUMMARY": str(summary),
            "CLI_STATUS": str(cli_status),
            "FAIL_ON": threshold,
        },
        check=False,
    )
    assert result.returncode == expected
    args = (tmp_path / "args").read_text(encoding="utf-8").splitlines()
    assert args[args.index("--fail-on") + 1] == threshold
    assert args[args.index("--output-file") + 1] == "artifacts/report.json"
    if expected > 1:
        assert not output.exists()
    else:
        assert output.read_text(encoding="utf-8") == "report=true\n"
        message = summary.read_text(encoding="utf-8")
        if report == "empty":
            assert "Findings: 0" in message and "Most frequent errors" not in message
        else:
            assert "Error: 1" in message and "CW225: 1" in message
