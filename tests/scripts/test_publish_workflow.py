"""Guards on the publish and release-PR workflows, one per bug each was
written to fix.

Text assertions rather than a YAML parse: PyYAML is not a dev dependency.
"""

import hashlib
import os
import subprocess
import sys
import textwrap
from pathlib import Path
from types import ModuleType

import pytest

from workflow_helpers import job_scope, workflow_step

REPO_ROOT = Path(__file__).resolve().parents[2]
WORKFLOWS = REPO_ROOT / ".github" / "workflows"
PUBLISH = WORKFLOWS / "publish.yml"
RELEASE_PR = WORKFLOWS / "release-pr.yml"
RETRY = WORKFLOWS / "retry-publish.yml"

# The jobs that talk to a registry or create the tag. Each serializes on its
# own per-channel group; nothing above them does.
PUBLISH_JOBS = ("marketplace", "open-vsx", "github")

# The jobs release-failed guards on. Each must appear in both its `needs:` and
# its `if:`, or a failure in that job silently opens no fix pull request.
RELEASE_PATH_JOBS = (
    "verify",
    "build-server",
    "package",
    "attest",
    "marketplace",
    "open-vsx",
    "github",
)


def run_with_fake_gh(
    tmp_path: Path, step: str, api_answer: str, env: dict[str, str]
) -> list[str]:
    """Run a step where `gh api` prints `api_answer`; return the calls of `gh`."""
    log = tmp_path / "log"
    fake = tmp_path / "gh"
    fake.write_text(
        f'#!/bin/sh\necho "$@" >> "{log}"\n[ "$1" != api ] || echo "{api_answer}"\n',
        encoding="utf-8",
    )
    fake.chmod(0o755)
    script = textwrap.dedent(step.split("run: |\n")[1])
    subprocess.run(
        ["bash", "-e", "-o", "pipefail", "-c", script],
        check=True,
        env={
            **os.environ,
            "PATH": f"{tmp_path}{os.pathsep}{os.environ['PATH']}",
            "GH_REPO": "o/r",
            **env,
        },
    )
    return log.read_text(encoding="utf-8").splitlines()


def test_publish_replaced_the_workflows_it_merged() -> None:
    assert PUBLISH.is_file()
    # publish-marketplace.yml was the hand-dispatched fallback: it published
    # without --pre-release, so a pre-release tag would have gone out on the
    # stable channel. Dispatching publish.yml against the tag replaces it.
    for name in (
        "pre-release.yml",
        "release.yml",
        "tag-release.yml",
        "publish-marketplace.yml",
    ):
        assert not (WORKFLOWS / name).exists(), f"{name} was merged into publish.yml"
    for workflow in WORKFLOWS.glob("*.yml"):
        text = workflow.read_text(encoding="utf-8")
        assert "publish-marketplace.yml" not in text, workflow.name


def test_publish_serializes_per_channel_not_per_workflow() -> None:
    # A workflow-level group keeps one pending run and cancels the older one,
    # so a release queued behind a pre-release build was cancelled by the next
    # push to main. Only the publish jobs serialize, each on a group keyed on
    # the channel, so a release never shares a queue with a pre-release.
    workflow = PUBLISH.read_text(encoding="utf-8")
    before_jobs = workflow.split("\njobs:", maxsplit=1)[0]
    assert "concurrency:" not in before_jobs

    channel = "needs.check.outputs.release == 'true' && 'release' || 'pre-release'"
    for job in PUBLISH_JOBS:
        block = job_scope(workflow, job)
        header = block.split("    steps:", maxsplit=1)[0]
        assert f"publish-{job}-${{{{\n        {channel} }}}}" in header, job
        assert "cancel-in-progress: false" in header, job
    assert workflow.count("cancel-in-progress: false") == len(PUBLISH_JOBS)


def test_github_publish_reruns_skip_an_existing_release() -> None:
    # The GitHub job used to delete and recreate a release that already
    # existed whenever TAG_RELEASE was set -- which it was, on every release,
    # so a re-run after a partial failure destroyed the first attempt's
    # release. The job no longer passes the flag and build.py no longer reads
    # it there (see test_publish_prebuilt.py).
    workflow = PUBLISH.read_text(encoding="utf-8")
    github_job = workflow.split('name: "Publish: GitHub"', maxsplit=1)[1]
    github_job = github_job.split("release-failed:", maxsplit=1)[0]
    assert "TAG_RELEASE" not in github_job


def test_release_pr_yields_when_main_moved_and_closes_a_stale_pr() -> None:
    # The run for the push before a release merge checks out a main that still
    # has the Unreleased bullets and, by the time it looks for an open PR, the
    # release PR has merged -- so it opened a second "Release x.y.z". The push
    # step re-checks origin/main against the checkout and yields, and the
    # "nothing to release" path closes whatever PR the race left behind.
    workflow = RELEASE_PR.read_text(encoding="utf-8")
    assert 'echo "base=$(git rev-parse origin/main)"' in workflow
    assert 'if [ "$(git rev-parse origin/main)" != "$BASE" ]; then' in workflow
    assert "steps.push.outputs.pushed == 'true'" in workflow

    close = workflow.split("Close a stale release pull request", maxsplit=1)[1]
    assert "steps.prepare.outputs.release != 'true'" in close
    assert "gh pr close" in close
    assert "--delete-branch" in close
    assert "tag-release.yml" not in workflow


def test_release_pr_body_lists_the_merged_pull_requests() -> None:
    # The body used to be inline boilerplate that named no PR (#794).
    workflow = RELEASE_PR.read_text(encoding="utf-8")
    step = workflow.split("Open or update the release pull request", maxsplit=1)[1]
    step = step.split("Close a stale release pull request", maxsplit=1)[0]
    assert "scripts/build/release_pr_body.py" in step
    assert "GH_TOKEN:" in step
    assert "echo" not in step


def test_no_workflow_calls_another_workflow() -> None:
    # tag-release.yml called release.yml, which asked for contents: write from
    # a caller capped at contents: read -- every run died at startup. Nothing
    # here may reintroduce a caller/callee permission ceiling.
    for workflow in WORKFLOWS.glob("*.yml"):
        text = workflow.read_text(encoding="utf-8")
        assert "uses: ./.github/workflows/" not in text, workflow.name


def test_only_the_github_job_writes() -> None:
    workflow = PUBLISH.read_text(encoding="utf-8")

    assert workflow.splitlines().count("      contents: write") == 1
    github_job = workflow.split('name: "Publish: GitHub"', maxsplit=1)[1]
    assert "contents: write" in github_job.split("release-failed:", maxsplit=1)[0]


def test_nothing_publishes_before_its_files_are_attested() -> None:
    workflow = PUBLISH.read_text(encoding="utf-8")
    attest = job_scope(workflow, "attest")
    assert "needs: package\n" in attest
    for subject in ("*.vsix", "*.tar.gz", "*.zip"):
        assert f"release/{subject}\n" in attest
    for job in PUBLISH_JOBS:
        header = job_scope(workflow, job).split("    steps:", maxsplit=1)[0]
        assert "package, attest]" in header, job

    # Anything that can mint the signing token can sign as this workflow, so
    # the job runs no checkout, install or script.
    assert workflow.count("id-token: write") == 1
    assert "id-token: write" in attest
    assert "checkout" not in attest and "run:" not in attest


def test_each_registry_publishes_independently() -> None:
    workflow = PUBLISH.read_text(encoding="utf-8")

    # Both registries hang off `package`, not off each other: a Marketplace
    # timeout used to abort the job before Open VSX was ever reached.
    assert workflow.count("needs: [check, verify, package, attest]") == 2
    # And re-running one of them must not trip over its own earlier upload.
    # The publish commands live in build.py, so the contract lives there too:
    # one --skip-duplicate per registry.
    assert "publish-marketplace" in workflow
    assert "publish-open-vsx" in workflow
    build = (REPO_ROOT / "scripts" / "build" / "build.py").read_text(encoding="utf-8")
    assert build.count('"--skip-duplicate"') == 2
    assert "publish-prebuilt" not in workflow


def test_each_publish_job_gets_the_build_identity() -> None:
    # Without these, resolve_version falls back to the top changelog heading,
    # which never matches a pre-release vsix. The Open VSX job shipped without
    # them once, and every pre-release publish failed the version check.
    workflow = PUBLISH.read_text(encoding="utf-8")
    for job in PUBLISH_JOBS:
        block = job_scope(workflow, job)
        assert "CWTOOLS_BUILD_VERSION: ${{ needs.check.outputs.version }}" in block, job
        assert "CWTOOLS_RELEASE_TAG: ${{ needs.check.outputs.tag }}" in block, job


def test_registry_tokens_reach_only_the_publish_step() -> None:
    # A job-level token is in the env of every step, including the install
    # scripts `npm ci` runs.
    workflow = PUBLISH.read_text(encoding="utf-8")
    for job, secret in (("marketplace", "VSCE_TOKEN"), ("open-vsx", "OPEN_VSX_TOKEN")):
        block = job_scope(workflow, job)
        assert block.count(f"secrets.{secret}") == 1, job
        last_step = block.rsplit("      - name:", maxsplit=1)[1]
        assert f"{secret}: ${{{{ secrets.{secret} }}}}" in last_step, job


def test_registry_publishers_skip_dependency_scripts_but_keep_optional_clis() -> None:
    workflow = PUBLISH.read_text(encoding="utf-8")
    for job in ("marketplace", "open-vsx"):
        block = job_scope(workflow, job)
        assert "ignore-scripts: true" in block, job
        assert "npx --no-install vsce --version" in block
        assert "npx --no-install ovsx --version" in block

    # The shared install action remains full-featured for packaging, where
    # platform-specific optional dependencies such as esbuild are required.
    package_job = job_scope(workflow, "package")
    assert "ignore-scripts" not in package_job
    assert "npm run build -- package-prebuilt" in package_job
    assert "python3 scripts/smoke_test_vsix.py artifacts/vsix --execute" in package_job
    assert "--tested artifacts/tested" in package_job


def test_build_jobs_execute_their_binaries_and_record_the_hash(
    smoke_test_vsix: ModuleType,
) -> None:
    # The package job requires a record from every platform not in CROSS_BUILT,
    # so the matrix flag has to agree with the script.
    workflow = PUBLISH.read_text(encoding="utf-8")
    build_job = job_scope(workflow, "build-server")
    entries = build_job.split("          - os: ")[1:]
    assert len(entries) == len(smoke_test_vsix.EXPECTED_HEADERS)
    for entry in entries:
        platform = entry.split("platform: ", maxsplit=1)[1].split()[0]
        flag = (
            "execute: false"
            if platform in smoke_test_vsix.CROSS_BUILT
            else "execute: true"
        )
        assert flag in entry, platform
    assert "--binary" in build_job
    assert "--execute --record tested/sha256" in build_job
    upload = workflow_step(build_job, "Upload tested hash")
    assert "if: matrix.execute" in upload
    assert "name: tested-${{ matrix.platform }}" in upload
    # The record must not travel inside the server artifact, which is staged
    # into the VSIX wholesale.
    assert "tested/sha256" not in workflow_step(build_job, "Upload binary")


def test_every_publisher_verifies_its_download_before_publishing() -> None:
    workflow = PUBLISH.read_text(encoding="utf-8")
    package_job = job_scope(workflow, "package")
    assert '--expected-version "$CWTOOLS_BUILD_VERSION"' in package_job
    assert "sha256sum -- *.vsix > SHA256SUMS" in package_job

    marketplace = job_scope(workflow, "marketplace")
    before, verify_and_publish = marketplace.split(
        "- &verify-downloaded-vsix", maxsplit=1
    )
    verify, publish = verify_and_publish.split("- name:", maxsplit=1)
    assert "Download the packaged VSIX files" in before
    assert "sha256sum -- *.vsix | cmp -s -- SHA256SUMS -" in verify
    assert "python3 scripts/smoke_test_vsix.py artifacts/vsix" in verify
    assert '--expected-version "$CWTOOLS_BUILD_VERSION"' in verify
    assert "publish-marketplace" in publish

    for job in ("open-vsx", "github"):
        block = job_scope(workflow, job)
        before, after = block.split("- *verify-downloaded-vsix", maxsplit=1)
        assert "Download the packaged VSIX files" in before, job
        assert f"publish-{job}" in after, job

    # The shared verify step reads the version from each job's own env.
    version = "CWTOOLS_BUILD_VERSION: ${{ needs.check.outputs.version }}"
    for job in ("marketplace", "open-vsx", "github"):
        job_env = job_scope(workflow, job).split("\n    steps:\n", maxsplit=1)[0]
        assert version in job_env, job


@pytest.mark.skipif(
    sys.platform != "linux", reason="the release digest step uses GNU tools on Ubuntu"
)
def test_download_verifier_rejects_changed_or_incomplete_sets(tmp_path: Path) -> None:
    workflow = PUBLISH.read_text(encoding="utf-8")
    step = workflow.split("- &verify-downloaded-vsix", maxsplit=1)[1]
    run_block = step.split("        run: |\n", maxsplit=1)[1]
    script = textwrap.dedent(run_block.split("\n      # --pre-release", maxsplit=1)[0])
    artifact = tmp_path / "artifacts" / "vsix"
    artifact.mkdir(parents=True)
    a, b = artifact / "a.vsix", artifact / "b.vsix"
    a.write_bytes(b"first archive")
    b.write_bytes(b"second archive")
    manifest = artifact / "SHA256SUMS"
    lines = []
    for path in (a, b):
        digest = hashlib.sha256(path.read_bytes()).hexdigest()
        lines.append(f"{digest}  {path.name}\n")
    manifest.write_bytes("".join(lines).encode("utf-8"))
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    python = bin_dir / "python3"
    python.write_text("#!/bin/sh\ntouch smoke-called\n", encoding="utf-8")
    python.chmod(0o755)
    env = {
        **os.environ,
        "PATH": f"{bin_dir}{os.pathsep}{os.environ['PATH']}",
        "CWTOOLS_BUILD_VERSION": "1.2.3",
    }

    def check(expected: bool) -> None:
        marker = tmp_path / "smoke-called"
        marker.unlink(missing_ok=True)
        result = subprocess.run(
            ["bash", "-e", "-o", "pipefail", "-c", script],
            cwd=tmp_path,
            env=env,
            capture_output=True,
            check=False,
        )
        assert (result.returncode == 0) is expected, result.stderr.decode()
        assert marker.exists() is expected

    check(True)
    a.write_bytes(b"modified archive")
    check(False)
    a.write_bytes(b"first archive")
    b.unlink()
    check(False)
    b.write_bytes(b"second archive")
    extra = artifact / "extra.vsix"
    extra.touch()
    check(False)
    extra.unlink()
    manifest.write_text(lines[0], encoding="utf-8")
    check(False)
    manifest.unlink()
    check(False)


def test_release_failed_guards_every_job_it_waits_on() -> None:
    workflow = PUBLISH.read_text(encoding="utf-8")
    block = workflow.split("release-failed:", maxsplit=1)[1]
    guard = block.split("runs-on:", maxsplit=1)[0]

    assert "needs.check.outputs.release == 'true'" in guard
    assert "always()" in guard
    for job in RELEASE_PATH_JOBS:
        assert f"- {job}\n" in guard, f"{job} missing from needs"
        assert f"needs.{job}.result == 'failure'" in guard, f"{job} missing from if"
    # A run someone cancelled by hand is not a release that broke.
    assert "cancelled" not in guard


@pytest.mark.skipif(sys.platform != "linux", reason="the step runs in bash on Ubuntu")
@pytest.mark.parametrize(
    ("builds", "retries"),
    [
        # Run 52097728625, which was not retried.
        (("success", "cancelled", "cancelled"), True),
        (("success", "cancelled"), True),
        (("success", "failure"), False),
        (("failure", "cancelled"), False),
        (("success", "timed_out"), False),
    ],
)
def test_only_a_build_without_a_runner_is_retried(
    tmp_path: Path, builds: tuple[str, ...], retries: bool
) -> None:
    job = job_scope(PUBLISH.read_text(encoding="utf-8"), "retry")
    listing = "\n".join(f"Build server and CLI (x): {build}" for build in builds)
    calls = run_with_fake_gh(
        tmp_path,
        workflow_step(job, "Start the retry"),
        listing,
        {"GITHUB_RUN_ID": "7", "GITHUB_RUN_ATTEMPT": "2"},
    )
    assert "repos/o/r/actions/runs/7/attempts/2/jobs" in " ".join(calls)
    dispatch = "workflow run retry-publish.yml --ref main -f run_id=7 -f attempt=2"
    assert (dispatch in calls) == retries


def test_the_retry_does_not_trust_the_result_of_the_builds() -> None:
    job = job_scope(PUBLISH.read_text(encoding="utf-8"), "retry")
    guard = " ".join(job.split("    runs-on:", maxsplit=1)[0].split())
    # The result in `needs` of a build without a runner matched neither
    # 'cancelled' nor 'failure', so the guard only asks for one that did not succeed.
    # cancelled() is true when someone stopped the whole run.
    assert "!cancelled() && needs.verify.result == 'success'" in guard
    assert "needs.build-server.result != 'success'" in guard
    assert "build-server.result ==" not in guard
    assert "fromJSON(github.run_attempt) < 8" in guard
    # The inputs it sends are the ones retry-publish.yml takes.
    inputs = RETRY.read_text(encoding="utf-8").split("\nname:", maxsplit=1)[0]
    for name in ("run_id", "attempt"):
        assert f"-f {name}=" in job
        assert f"      {name}:\n" in inputs


@pytest.mark.skipif(sys.platform != "linux", reason="the step runs in bash on Ubuntu")
@pytest.mark.parametrize(
    ("state", "reruns"),
    [
        ("completed 2", True),
        # Someone re-ran it by hand first.
        ("in_progress 3", False),
        ("completed 3", False),
    ],
)
def test_retry_leaves_a_run_alone_that_someone_already_re_ran(
    tmp_path: Path, state: str, reruns: bool
) -> None:
    step = workflow_step(
        RETRY.read_text(encoding="utf-8"),
        "Re-run the failed jobs once the run has ended",
    )
    calls = run_with_fake_gh(tmp_path, step, state, {"RUN": "7", "ATTEMPT": "2"})
    assert calls[0].startswith("run watch 7")
    assert ("run rerun 7 --failed" in calls) == reruns


def test_pre_releases_publish_from_the_daily_schedule() -> None:
    # CI dispatches Publish after every push to main, which put seven
    # pre-releases out in half an hour. `check` now decides whether the run
    # publishes at all; test_release_decisions.py runs its three trigger rules
    # (CI dispatch: release only, schedule: untagged pre-release only, tag push
    # and manual dispatch: as before).
    workflow = PUBLISH.read_text(encoding="utf-8")
    triggers = workflow.split("\njobs:", maxsplit=1)[0]
    assert '  schedule:\n    - cron: "0 4 * * *"\n' in triggers

    check = job_scope(workflow, "check")
    assert "publish: ${{ steps.check.outputs.publish }}" in check
    source = workflow_step(check, "Resolve the source commit before checkout")
    assert "--branch main --event push --status success" in source
    decide = workflow_step(check, "Decide the publish channel")
    assert "git tag --list 'v*' --points-at \"$SOURCE_SHA\"" in decide
    assert 'echo "Nothing published: $1" >> "$GITHUB_STEP_SUMMARY"' in decide

    # Everything that builds or publishes hangs off `verify`, so one gate skips
    # the whole run, and a skip never reads as a release that failed.
    verify = job_scope(workflow, "verify")
    header = verify.split("    steps:", maxsplit=1)[0]
    assert "needs: check\n    if: needs.check.outputs.publish == 'true'\n" in header
    for job in ("build-server", "package", *PUBLISH_JOBS):
        header = job_scope(workflow, job).split("    steps:", maxsplit=1)[0]
        assert "verify" in header or "package" in header, job
    assert workflow.count("always()") == 1
    guard = workflow.split("release-failed:", maxsplit=1)[1].split("runs-on:")[0]
    assert guard.count("result ==") == guard.count("result == 'failure'")

    # Releases still start from the CI dispatch on the push that merged them.
    ci = (WORKFLOWS / "ci.yml").read_text(encoding="utf-8")
    assert "gh workflow run publish.yml --ref main" in job_scope(ci, "notify-publish")


def test_published_binary_identity_is_checked_before_compilation() -> None:
    workflow = PUBLISH.read_text(encoding="utf-8")
    step = workflow_step(workflow, "Build server")
    assert "sha: ${{ steps.source.outputs.sha }}" in job_scope(workflow, "check")
    assert "CWTOOLS_BUILD_COMMIT: ${{ needs.check.outputs.sha }}" in step
    assert 'test "$(git rev-parse HEAD)" = "$CWTOOLS_BUILD_COMMIT"' in step
    assert "cargo build --locked --release -p cwtools_lsp" in step
    assert step.index("git rev-parse HEAD") < step.index("cargo build")


def test_publish_requires_exact_source_ci_before_any_registry() -> None:
    workflow = PUBLISH.read_text(encoding="utf-8")
    verify = job_scope(workflow, "verify")
    # The publish gate is the only condition on the job that checks CI.
    verify_header = verify.split("    steps:", maxsplit=1)[0]
    assert verify_header.count("    if:") == 1
    assert "    if: needs.check.outputs.publish == 'true'\n" in verify_header
    assert "actions: read" in verify
    assert "actions/workflows/ci.yml/runs" in verify
    assert "head_sha=$SOURCE_SHA&event=push&branch=main" in verify
    assert 'GITHUB_SHA="$SOURCE_SHA" python3' in verify
    check = job_scope(workflow, "check")
    assert check.index("Resolve the source commit") < check.index("actions/checkout")
    assert 'gh run watch "$CI_RUN" --exit-status' in verify
    assert 'GITHUB_SHA="$SOURCE_SHA"' in job_scope(workflow, "github")
    assert "ref: main" in check
    assert check.index('git merge-base --is-ancestor "$SOURCE_SHA"') < check.index(
        'git switch --detach "$SOURCE_SHA"'
    )
    assert "refs/remotes/origin/main" in check
    for job in ("build-server", "package", *PUBLISH_JOBS, "release-failed"):
        body = job_scope(workflow, job)
        assert body.index("*checkout-main") < body.index("*checkout-source")
    assert "run: *select-source" in verify
    assert "SOURCE_SHA: ${{ needs.check.outputs.sha }}" in verify
    assert "gh api --paginate --slurp" in verify
    assert "scripts/build/release_decisions.py" in verify
    assert verify.index("Check the publish tokens") < verify.index(
        "Require successful CI"
    )
    assert "needs: [check, verify]" in job_scope(workflow, "build-server")
    assert "needs: [check, verify, build-server]" in job_scope(workflow, "package")
    for job in PUBLISH_JOBS:
        assert "package" in job_scope(workflow, job).split("    steps:", maxsplit=1)[0]
    # A cancelled CI run on main would fail the gate for that commit.
    ci = (PUBLISH.parent / "ci.yml").read_text(encoding="utf-8")
    assert "github.event_name == 'push' && github.sha" in ci
    dispatch = job_scope(ci, "notify-publish")
    assert "needs: *ci-jobs" in dispatch
    assert "github.event_name == 'push'" in dispatch and "refs/heads/main" in dispatch
    assert 'ci_run_id="$GITHUB_RUN_ID"' in dispatch
    assert "checkout" not in dispatch


@pytest.mark.skipif(
    sys.platform != "linux", reason="the macOS gate runs in bash on Ubuntu"
)
@pytest.mark.parametrize(
    ("jobs", "code", "message"),
    [
        (["success", "success"], 0, ""),
        (["success", "failure"], 1, "::error::"),
        (["timed_out", "success"], 1, "::error::"),
        # No runner was free, or a newer push took over.
        (["success", "cancelled"], 0, "::warning::"),
        (["queued", "in_progress"], 0, "::warning::"),
        (None, 0, "::warning::"),
    ],
)
def test_only_failed_macos_tests_block_a_publish(
    tmp_path: Path, jobs: list[str] | None, code: int, message: str
) -> None:
    step = workflow_step(
        job_scope(PUBLISH.read_text(encoding="utf-8"), "verify"),
        "Refuse a commit whose macOS tests failed",
    )
    script = textwrap.dedent(step.split("run: |\n", 1)[1])
    lines = "\n".join(f"job {i}: {state}" for i, state in enumerate(jobs or []))
    fake = tmp_path / "gh"
    fake.write_text(
        "#!/bin/sh\n"
        'case "$2" in\n'
        f"*/workflows/macos.yml/runs*) echo '{'7' if jobs else ''}' ;;\n"
        f"*/runs/7/jobs) echo '{lines}' ;;\n"
        "*) exit 9 ;;\n"
        "esac\n",
        encoding="utf-8",
    )
    fake.chmod(0o755)
    result = subprocess.run(
        ["bash", "-e", "-o", "pipefail", "-c", script],
        capture_output=True,
        check=False,
        encoding="utf-8",
        env={
            **os.environ,
            "PATH": f"{tmp_path}{os.pathsep}{os.environ['PATH']}",
            "GITHUB_REPOSITORY": "o/r",
            "SOURCE_SHA": "a" * 40,
        },
    )
    assert result.returncode == code, result.stderr
    if message:
        assert message in result.stdout
    else:
        assert "::" not in result.stdout
