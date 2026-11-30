from __future__ import annotations

import io
import json
import os
import shutil
import subprocess
import textwrap
from pathlib import Path
from typing import Any

import pytest

import release_decisions
from workflow_helpers import job_scope, workflow_step

SHA = "a" * 40
OTHER = "b" * 40


def _run(**changes: Any) -> dict[str, Any]:
    return {
        "id": 1,
        "created_at": "2026-01-01T00:00:00Z",
        "head_sha": SHA,
        "event": "push",
        "head_branch": "main",
        "status": "completed",
        "conclusion": "success",
        **changes,
    }


def _pages(*runs: dict[str, Any]) -> list[dict[str, Any]]:
    return [{"total_count": len(runs), "workflow_runs": list(runs)}]


@pytest.mark.parametrize(
    "changes",
    [
        {"head_sha": OTHER},
        {"event": "pull_request"},
        {"head_branch": "feature"},
        {"status": "queued", "conclusion": None},
        {"status": "in_progress", "conclusion": None},
        {"conclusion": "failure"},
        {"conclusion": "cancelled"},
    ],
)
def test_ci_rejects_nonmatching_or_unsuccessful_runs(changes: dict[str, Any]) -> None:
    assert release_decisions.ci_status(_pages(_run(**changes)), SHA) != "success"


def test_ci_accepts_exact_main_push_and_rejects_absent_or_invalid_sha() -> None:
    assert release_decisions.ci_status(_pages(_run()), SHA) == "success"
    assert release_decisions.ci_status(_pages(), SHA) != "success"
    assert release_decisions.ci_status(_pages(_run()), "bad") != "success"


@pytest.mark.parametrize("status", ["failure", "queued"])
def test_newer_unsuccessful_run_overrides_success_regardless_of_id(status: str) -> None:
    older = _run(id=900, created_at="2026-01-01T00:00:00Z")
    newer = _run(
        id=2,
        created_at="2026-01-02T00:00:00Z",
        status="queued" if status == "queued" else "completed",
        conclusion=None if status == "queued" else status,
    )
    assert release_decisions.ci_status(_pages(older, newer), SHA) != "success"
    assert (
        release_decisions.ci_status(
            _pages(
                {**older, "conclusion": "failure"},
                {**newer, "status": "completed", "conclusion": "success"},
            ),
            SHA,
        )
        == "success"
    )


def test_complete_pagination_and_truncation() -> None:
    first = _run(id=1)
    second = _run(id=2, created_at="2026-01-02T00:00:00Z")
    pages = [
        {"total_count": 2, "workflow_runs": [first]},
        {"total_count": 2, "workflow_runs": [second]},
    ]
    assert release_decisions.ci_status(pages, SHA) == "success"
    assert release_decisions.ci_status(pages[:1], SHA) != "success"
    assert release_decisions.ci_status(pages + pages[:1], SHA) != "success"
    pages[1]["total_count"] = 3
    assert release_decisions.ci_status(pages, SHA) != "success"


@pytest.mark.parametrize(
    "payload",
    [
        [],
        {},
        [{"message": "API error"}],
        [{"total_count": 1, "workflow_runs": [{}]}],
        [{"total_count": 1, "workflow_runs": [_run(created_at="bad")]}],
        [{"total_count": 1, "workflow_runs": [_run(head_sha=None)]}],
    ],
)
def test_malformed_api_payloads_fail_closed(payload: Any) -> None:
    assert release_decisions.ci_status(payload, SHA) == "failure"


def test_cli_rejects_malformed_json_and_error_payload(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("GITHUB_SHA", SHA)
    for payload in ("{", json.dumps([{"message": "API error"}])):
        monkeypatch.setattr("sys.stdin", io.StringIO(payload))
        with pytest.raises(SystemExit):
            release_decisions.main()
    monkeypatch.setattr("sys.stdin", io.StringIO(json.dumps(_pages(_run()))))
    release_decisions.main()


@pytest.mark.skipif(
    os.name == "nt",
    reason="the Linux-only publish step's stubbed commands hang under Windows bash",
)
@pytest.mark.parametrize(
    ("payload", "api_code", "success"),
    [
        (_pages(_run()), 0, True),
        (_pages(_run(head_sha=OTHER)), 0, False),
        (_pages(_run(status="queued", conclusion=None)), 0, False),
        (_pages(_run(conclusion="failure")), 0, False),
        (_pages(_run()), 1, False),
    ],
)
def test_publish_checks_ci_once_for_the_tested_sha(
    tmp_path: Path, payload: object, api_code: int, success: bool
) -> None:
    """Run the workflow step and real decision helper against one API response."""
    bash = shutil.which("bash")
    if bash is None:
        pytest.skip("bash is not available")
    workflow = (
        Path(__file__).resolve().parents[2] / ".github/workflows/publish.yml"
    ).read_text(encoding="utf-8")
    step = workflow_step(
        job_scope(workflow, "verify"), "Require successful CI for the source commit"
    )
    script = textwrap.dedent(step.split("        run: |\n", 1)[1])
    bindir = tmp_path / "bin"
    bindir.mkdir()
    calls = tmp_path / "calls"
    gh = bindir / "gh"
    gh.write_text(
        '#!/bin/sh\necho "$*" >> "$CALLS"\necho "$PAYLOAD"\nexit "$API_CODE"\n',
        encoding="utf-8",
    )
    gh.chmod(0o755)
    env = {
        **os.environ,
        "PATH": f"{bindir}{os.pathsep}{os.environ['PATH']}",
        "CALLS": str(calls),
        "PAYLOAD": json.dumps(payload),
        "API_CODE": str(api_code),
        "RUNNER_TEMP": str(tmp_path),
        "GITHUB_REPOSITORY": "test/repo",
        "GITHUB_SHA": OTHER,  # main can advance before dispatch
        "SOURCE_SHA": SHA,
    }
    result = subprocess.run(
        [bash, "-eo", "pipefail", "-c", script], env=env, check=False
    )
    assert (result.returncode == 0) is success
    assert calls.read_text(encoding="utf-8").splitlines() == [
        "api --paginate --slurp repos/test/repo/actions/workflows/ci.yml/runs"
        f"?head_sha={SHA}&event=push&branch=main&per_page=100"
    ]


@pytest.mark.skipif(os.name == "nt", reason="publish uses a Linux shell")
@pytest.mark.parametrize(
    ("ref_type", "ref", "tagged", "expected"),
    [
        ("branch", "main", "", ("true", "stable")),
        ("branch", "main", SHA, ("true", "stable")),
        ("branch", "main", OTHER, ("false", "pre")),
        ("tag", "stable", SHA, ("true", "stable")),
        ("tag", "pre", SHA, ("false", "pre")),
        ("tag", "v1.2", SHA, None),
        ("tag", "v2.0.0-pre.1", SHA, None),
    ],
)
def test_channel_for_tag_recovery_and_main_retries(
    tmp_path: Path,
    ref_type: str,
    ref: str,
    tagged: str,
    expected: tuple[str, str] | None,
) -> None:
    root = Path(__file__).resolve().parents[2]
    workflow = (root / ".github/workflows/publish.yml").read_text(encoding="utf-8")
    step = workflow_step(job_scope(workflow, "check"), "Decide the publish channel")
    script = textwrap.dedent(step.split("        run: |\n", 1)[1])
    # The checkout and its tags are fixture inputs, not the developer's HEAD.
    package = tmp_path / "extension/package"
    package.mkdir(parents=True)
    (package / "package.json").write_text('{"version":"2.0.0"}', encoding="utf-8")
    (tmp_path / "CHANGELOG.md").write_text("### 2.0.0\n", encoding="utf-8")
    scripts = tmp_path / "scripts/build"
    scripts.mkdir(parents=True)
    for name in ("build.py", "changelog.py", "paths.py"):
        shutil.copyfile(root / "scripts/build" / name, scripts / name)
    git = tmp_path / "git"
    git.write_text('#!/bin/sh\nprintf "%s" "$TAGGED"\n', encoding="utf-8")
    git.chmod(0o755)
    tags = {"stable": "v2.0.0", "pre": "v2.1.42-pre.1"}
    out = tmp_path / "out"
    env = {
        **os.environ,
        "PATH": f"{tmp_path}{os.pathsep}{os.environ['PATH']}",
        "SOURCE_SHA": SHA,
        "TAGGED": tagged,
        "GITHUB_REF_TYPE": ref_type,
        "GITHUB_REF_NAME": tags.get(ref, ref),
        "GITHUB_EVENT_NAME": "workflow_dispatch",
        "CI_NUMBER": "42",
        "GITHUB_RUN_NUMBER": "57",  # Publish and CI number different runs
        "GITHUB_RUN_ATTEMPT": "1",
        "GITHUB_OUTPUT": str(out),
    }
    result = subprocess.run(["bash", "-ec", script], cwd=tmp_path, env=env, check=False)
    if expected is None:
        assert result.returncode != 0
        assert not out.exists()
        return
    assert result.returncode == 0
    release, channel = expected
    tag = tags[channel]
    assert set(out.read_text(encoding="utf-8").splitlines()) == {
        f"release={release}",
        f"tag={tag}",
        f"version={tag[1:].split('-')[0]}",
    }


@pytest.mark.skipif(os.name == "nt", reason="publish uses a Linux shell")
@pytest.mark.parametrize(
    "changes",
    [
        {},
        {"path": ".github/workflows/publish.yml"},
        {"event": "pull_request"},
        {"head_branch": "topic"},
        {"head_repository": {"full_name": "fork/repo"}},
        {"head_sha": "bad"},
    ],
)
def test_dispatch_source_accepts_only_this_repos_main_push_before_checkout(
    tmp_path: Path, changes: dict[str, object]
) -> None:
    workflow = (
        Path(__file__).resolve().parents[2] / ".github/workflows/publish.yml"
    ).read_text(encoding="utf-8")
    step = workflow_step(
        job_scope(workflow, "check"), "Resolve the source commit before checkout"
    )
    script = textwrap.dedent(step.split("        run: |\n", 1)[1])
    gh = tmp_path / "gh"
    gh.write_text('#!/bin/sh\nprintf "%s" "$PAYLOAD"\n', encoding="utf-8")
    gh.chmod(0o755)
    payload = (
        _run(
            path=".github/workflows/ci.yml",
            head_repository={"full_name": "test/repo"},
            run_number=42,
        )
        | changes
    )
    output = tmp_path / "out"
    env = {
        **os.environ,
        "CI_RUN": "12345",
        "GITHUB_REF": "refs/heads/main",
        "GITHUB_REPOSITORY": "test/repo",
        "GITHUB_SHA": OTHER,
        "GITHUB_OUTPUT": str(output),
        "PAYLOAD": json.dumps(payload),
        "PATH": f"{tmp_path}{os.pathsep}{os.environ['PATH']}",
    }
    result = subprocess.run(
        ["bash", "-eo", "pipefail", "-c", script], env=env, check=False
    )
    assert (result.returncode == 0) is (not changes)
    assert output.read_text(encoding="utf-8") == (
        "" if changes else f"sha={SHA}\nnumber=42\n"
    )


def test_ci_status_distinguishes_pending_from_terminal_and_invalid() -> None:
    assert release_decisions.ci_status(_pages(), SHA) == "pending"
    assert (
        release_decisions.ci_status(
            _pages(_run(status="in_progress", conclusion=None)), SHA
        )
        == "pending"
    )
    assert (
        release_decisions.ci_status(_pages(_run(conclusion="failure")), SHA)
        == "failure"
    )
    assert release_decisions.ci_status([{"message": "API error"}], SHA) == "failure"
    assert release_decisions.ci_status(_pages(_run()), SHA) == "success"
