"""Regression guards for the client workflow's host-test gates."""

import re
from pathlib import Path

from workflow_helpers import job_scope, workflow_step

REPO_ROOT = Path(__file__).resolve().parents[2]
CI = REPO_ROOT / ".github" / "workflows" / "ci.yml"
MACOS = REPO_ROOT / ".github" / "workflows" / "macos.yml"
LIVE_SETTINGS = REPO_ROOT / "extension" / "test" / "host" / "liveSettings.test.ts"


def test_stellaris_guard_uses_resolved_pins_and_retains_failures() -> None:
    workflow = CI.read_text(encoding="utf-8")
    job = workflow.split("  stellaris:\n", 1)[1].split("  # One PR comment", 1)[0]
    assert "needs: [pins, guard-cli]" in job
    assert "needs.pins.outputs.stellaris_corpus_rev" in job
    assert "needs.pins.outputs.stellaris_rules_rev" in job
    # Empty pins fail the tier before any checkout can fall back to a default
    # branch.
    assert job.index("Require resolved Stellaris pins") < job.index("actions/checkout")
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
    assert "always() && github.event_name == 'pull_request'" in gate
    assert 'all(.[]; .result == "success" or .result == "skipped")' in gate


def test_scope_keeps_every_event_but_pull_requests_on_the_full_suite() -> None:
    workflow = CI.read_text(encoding="utf-8")
    scope = job_scope(workflow, "scope")
    assert "full=true\n          build=true\n" in scope
    assert 'if [ "$EVENT" = pull_request ]; then' in scope
    assert '[ "$SAME_REPO" = true ]' in scope
    for job in (
        "non-ui-native",
        "lint-rs",
        "test-rs",
        "msrv-rs",
        "fuzz-smoke",
        "coverage-rs",
        "vanilla",
        "guard-cli",
        "pins",
    ):
        assert "needs.scope.outputs.full == 'true'" in job_scope(workflow, job), job
    assert "needs.scope.outputs.build == 'true'" in job_scope(workflow, "build")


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


def test_linux_guards_consume_one_cli_without_a_cross_run_cache() -> None:
    workflow = CI.read_text(encoding="utf-8")
    producer = job_scope(workflow, "guard-cli")
    build = producer.index("cargo build --locked --release -p cwtools_cli")
    upload = producer.index("path: engine/target/release/cwtools")
    vanilla = producer.index("run: python3 scripts/guard.py vanilla --no-build")
    assert build < upload < vanilla
    assert "name: linux-guard-cli" in producer
    assert "artifact: ${{ steps.upload.outputs.artifact-id }}" in producer
    assert "actions/download-artifact" not in producer
    md = job_scope(workflow, "millennium-dawn")
    stellaris = job_scope(workflow, "stellaris")
    assert "if: &corpus-ready" in md and "if: *corpus-ready" in stellaris
    assert "!cancelled() && needs.pins.result == 'success'" in md
    assert "needs.guard-cli.outputs.artifact != ''" in md
    assert "&download-guard-cli" in md and "name: linux-guard-cli" in md
    assert "&chmod-guard-cli" in md and "chmod +x engine/target/release/cwtools" in md
    assert "*download-guard-cli" in stellaris and "*chmod-guard-cli" in stellaris
    for consumer in (md, stellaris):
        assert "needs: [pins, guard-cli]" in consumer
        assert "setup-rust" not in consumer and "actions/cache" not in consumer


def test_rust_coverage_cleans_stale_instrumented_binaries_before_reporting() -> None:
    workflow = CI.read_text(encoding="utf-8")
    job = job_scope(workflow, "coverage-rs")
    install = workflow_step(job, "Install cargo-llvm-cov")
    cleanup = workflow_step(job, "Clean instrumented coverage artifacts")
    report = workflow_step(job, "Run coverage (94.4% line floor)")
    assert "working-directory: engine" in job.split("    steps:", 1)[0]
    assert "run: cargo llvm-cov clean" in cleanup
    assert "COVERAGE_THRESHOLD: 94.4" in report
    assert job.index(install) < job.index(cleanup) < job.index(report)
