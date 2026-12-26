"""Regression guards for the client workflow's host-test gates."""

import itertools
import json
import os
import re
import subprocess
import sys
import textwrap
from pathlib import Path

import pytest

from workflow_helpers import job_scope, workflow_step

REPO_ROOT = Path(__file__).resolve().parents[2]
CI = REPO_ROOT / ".github" / "workflows" / "ci.yml"
MACOS = REPO_ROOT / ".github" / "workflows" / "macos.yml"
LIVE_SETTINGS = REPO_ROOT / "extension" / "test" / "host" / "liveSettings.test.ts"


def test_stellaris_guard_uses_resolved_pins_and_retains_failures() -> None:
    job = job_scope(CI.read_text(encoding="utf-8"), "guards")
    assert "steps.pins.outputs.stellaris_corpus_rev" in job
    assert "steps.pins.outputs.stellaris_rules_rev" in job
    # Empty pins fail the tier before any checkout can fall back to a default
    # branch.
    assert "id: stellaris-pins" in workflow_step(job, "Require resolved Stellaris pins")
    for step in (
        "Check out the Stellaris corpus at the pinned revision",
        "Check out the Stellaris rules at the pinned revision",
        "Run Stellaris guard",
    ):
        assert "steps.stellaris-pins.outcome == 'success'" in workflow_step(job, step)
    assert "scripts/guard.py stellaris --no-build" in job
    assert "ui-prescripted-countries/ui-prescripted-countries" in job
    assert "cwtools-stellaris-config/config" in job
    assert "if: failure()" in job
    assert "drift.diff" in job and "validate.log" in job


def test_package_steps_do_not_run_after_cancellation() -> None:
    workflow = CI.read_text(encoding="utf-8")
    test_build = workflow_step(workflow, "Test build")
    smoke_test = workflow_step(workflow, "Smoke test VSIX")

    assert "!cancelled()" in test_build
    assert "steps.build-engine.outcome == 'success'" in test_build
    assert "steps.host-rules-sync.outcome == 'success'" in test_build
    assert "steps.host-configurations.outcome == 'success'" in test_build
    assert "steps.host-coverage.outcome == 'success'" in test_build
    assert "always()" not in test_build
    assert "!cancelled()" in smoke_test
    assert "steps.test-build.outcome == 'success'" in smoke_test
    assert "always()" not in smoke_test


def test_live_settings_timeout_covers_two_hover_waits_with_overhead() -> None:
    source = LIVE_SETTINGS.read_text(encoding="utf-8")
    hover_match = re.search(r"hoverTimeoutMs = ([\d_]+)", source)
    suite_match = re.search(r"this\.timeout\(([\d_]+)\)", source)
    assert hover_match is not None
    assert suite_match is not None
    hover_timeout = int(hover_match.group(1).replace("_", ""))
    suite_timeout = int(suite_match.group(1).replace("_", ""))

    assert suite_timeout >= 2 * hover_timeout + 15_000


def test_ci_keeps_distinct_host_suites_and_reuses_build_for_coverage() -> None:
    workflow = CI.read_text(encoding="utf-8")
    configurations = workflow_step(
        workflow, "Host tests (watched files and activation gate)"
    )
    assert "--label watched" in configurations
    assert "--label multi-root" not in configurations
    assert "--label parent-language" in configurations
    assert "--label gate-descriptor --label gate-disabled" in configurations
    assert "--label live" not in configurations
    rules_sync = workflow_step(workflow, "Host tests (rules sync)")
    assert "--label rules-sync" in rules_sync
    coverage = workflow_step(workflow, "Host coverage")
    assert (
        "if: ${{ !cancelled() && steps.build-engine.outcome == 'success' }}" in coverage
    )
    assert "always()" not in coverage
    assert "scripts/build/host_coverage.py" in coverage
    assert "--skip-compile" in coverage


def test_pr_gate_requires_all_pr_jobs_including_aggregate_producers() -> None:
    workflow = CI.read_text(encoding="utf-8")
    jobs = set(re.findall(r"^  ([\w-]+):$", workflow.split("\njobs:\n")[1], re.M))
    gate = job_scope(workflow, "pr-gate")
    assert set(re.findall(r"^      - ([\w-]+)$", gate, re.M)) == jobs - {
        "pr-gate",
        "notify-publish",  # main pushes only
        "npm-audit",  # schedule and manual dispatch only
    }
    assert "    if: always() && github.event_name != 'schedule'\n" in gate


@pytest.mark.skipif(sys.platform != "linux", reason="Ubuntu workflow uses bash and jq")
@pytest.mark.parametrize("flags", list(itertools.product(("true", "false"), repeat=3)))
def test_pr_gate_accepts_a_skip_only_when_the_scope_ruled_the_job_out(
    flags: tuple[str, ...],
) -> None:
    scope = dict(zip(("engine", "client", "build"), flags, strict=True))
    workflow = CI.read_text(encoding="utf-8")
    gate = job_scope(workflow, "pr-gate")
    step = workflow_step(gate, "Require every PR job to succeed or be scoped out")
    script = textwrap.dedent(step.split("        run: |\n", 1)[1])

    def passes(results: dict[str, str], outputs: dict[str, str]) -> bool:
        needs = {
            job: {"result": result, "outputs": outputs if job == "scope" else {}}
            for job, result in results.items()
        }
        gate_run = subprocess.run(
            ["bash", "-eo", "pipefail", "-c", script],
            check=False,
            stdout=subprocess.DEVNULL,
            env={**os.environ, "RESULTS": json.dumps(needs)},
        )
        return gate_run.returncode == 0

    # What each job reports when nothing goes wrong, read from its own `if`.
    results = {}
    for job in re.findall(r"^      - ([\w-]+)$", gate, re.M):
        flag = re.search(
            r"^    if: .*needs\.scope\.outputs\.(\w+) == 'true'",
            job_scope(workflow, job),
            re.M,
        )
        wanted = flag is None or scope[flag.group(1)] == "true"
        results[job] = "success" if wanted else "skipped"
    assert passes(results, scope)
    for job, result in results.items():
        for other in {"success", "skipped", "failure", "cancelled"} - {result}:
            assert not passes({**results, job: other}, scope), (job, other)
    # A scope job that reports nothing must not turn the gate green.
    assert not passes({**results, "guards": "skipped"}, {})


def test_scope_keeps_every_event_but_pull_requests_on_the_full_suite() -> None:
    workflow = CI.read_text(encoding="utf-8")
    scope = job_scope(workflow, "scope")
    defaults = "engine=true\n          client=true\n          build=true\n"
    assert defaults in scope
    assert 'if [ "$EVENT" = pull_request ]; then' in scope
    assert '[ "$SAME_REPO" = true ]' in scope
    for job in ("lint-rs", "test-rs", "rust-tests", "guards"):
        assert "needs.scope.outputs.engine == 'true'" in job_scope(workflow, job), job
    assert "needs.scope.outputs.client == 'true'" in job_scope(
        workflow, "non-ui-native"
    )
    assert "needs.scope.outputs.build == 'true'" in job_scope(workflow, "build")


@pytest.mark.skipif(sys.platform != "linux", reason="the step runs in bash on Ubuntu")
@pytest.mark.parametrize(
    ("files", "expected"),
    [
        (["engine/crates/lsp/src/lib.rs", "CHANGELOG.md"], (True, False, True)),
        (["extension/src/host/engine.ts", "package.json"], (False, True, True)),
        (["scripts/build/build.py", "tests/scripts/test_x.py"], (False, True, True)),
        (["scripts/guard.py"], (True, True, True)),
        ([".github/workflows/ci.yml"], (True, True, True)),
        (["engine/Cargo.toml", "extension/src/host/a.ts"], (True, True, True)),
        # An engine test reads this one.
        (["extension/test/fixtures/file-list-entry.json"], (True, True, True)),
        (["docs/CONTRIBUTING.md", "CLAUDE.md"], (False, False, False)),
        # The CLI embeds this page.
        (["docs/engine/ERROR_CODES.md"], (True, False, True)),
        ([], (True, True, True)),
    ],
)
def test_scope_picks_the_jobs_a_change_needs(
    tmp_path: Path, files: list[str], expected: tuple[bool, bool, bool]
) -> None:
    scope = job_scope(CI.read_text(encoding="utf-8"), "scope")
    script = textwrap.dedent(scope.split("        run: |\n", 1)[1])
    listing = tmp_path / "files"
    listing.write_text("".join(f"{name}\n" for name in files), encoding="utf-8")
    output = tmp_path / "output"
    subprocess.run(
        ["bash", "-eo", "pipefail", "-c", f'gh() {{ cat "{listing}"; }}\n{script}'],
        check=True,
        env={
            **os.environ,
            "EVENT": "pull_request",
            "HEAD_REF": "fix/something",
            "SAME_REPO": "true",
            "PR": "1",
            "GITHUB_REPOSITORY": "owner/repo",
            "GITHUB_OUTPUT": str(output),
            "GITHUB_STEP_SUMMARY": os.devnull,
        },
    )
    names = ("engine", "client", "build")
    assert output.read_text(encoding="utf-8").splitlines() == [
        f"{name}={str(value).lower()}"
        for name, value in zip(names, expected, strict=True)
    ]


def test_docs_the_engine_embeds_are_not_docs_only() -> None:
    embedded = {
        match
        for source in (REPO_ROOT / "engine" / "crates").rglob("*.rs")
        for match in re.findall(
            r'include_str!\("(?:\.\./)+(docs/[^"]+)"\)',
            source.read_text(encoding="utf-8"),
        )
    }
    assert embedded
    scope = job_scope(CI.read_text(encoding="utf-8"), "scope")
    for page in embedded:
        assert f"! grep -qxF '{page}'" in scope, page
    assert ".previous_filename" in scope


def test_macos_runs_outside_the_ci_run_that_gates_a_release() -> None:
    assert "macos-latest" not in CI.read_text(encoding="utf-8")
    macos = MACOS.read_text(encoding="utf-8")
    triggers = macos.split("\nname:", 1)[0]
    assert "branches:\n      - main\n" in triggers
    assert "pull_request" not in triggers
    assert "cancel-in-progress: true" in macos
    # The same commands as the Linux and Windows jobs.
    ci = CI.read_text(encoding="utf-8")
    for job in ("test-rs", "non-ui-native"):
        mac_job = job_scope(macos, job)
        assert "runs-on: macos-latest" in mac_job
        commands = set(re.findall(r"run: (.+)", mac_job))
        assert commands
        assert commands <= set(re.findall(r"run: (.+)", job_scope(ci, job)))


def test_guards_share_one_cli_and_do_not_hide_each_other() -> None:
    guards = job_scope(CI.read_text(encoding="utf-8"), "guards")
    assert guards.count("run: cargo build") == 1
    assert "id: build\n" in workflow_step(guards, "Build the CLI")
    for tier in ("vanilla", "stellaris", "md"):
        assert f"scripts/guard.py {tier} --no-build" in guards
    # Drift in an earlier tier must not skip a later one.
    for step in ("Read and resolve baseline pins", "Run Millennium Dawn guard"):
        assert "!cancelled() && steps.build.outcome == 'success'" in workflow_step(
            guards, step
        )
    # Each tier starts from its own empty parse cache.
    caches = re.findall(r"XDG_CACHE_HOME: (.+)", guards)
    assert len(caches) == len(set(caches)) == 3


def test_rust_coverage_cleans_stale_instrumented_binaries_before_reporting() -> None:
    workflow = CI.read_text(encoding="utf-8")
    job = job_scope(workflow, "rust-tests")
    install = workflow_step(job, "Install cargo-llvm-cov")
    cleanup = workflow_step(job, "Clean instrumented coverage artifacts")
    report = workflow_step(job, "Run coverage (94.4% line floor)")
    assert "working-directory: engine" in job.split("    steps:", 1)[0]
    assert "run: cargo llvm-cov clean" in cleanup
    assert "COVERAGE_THRESHOLD: 94.4" in report
    assert job.index(install) < job.index(cleanup) < job.index(report)
