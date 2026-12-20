from __future__ import annotations

import json
from collections.abc import Callable
from pathlib import Path
from typing import cast
from zipfile import ZipFile

import pytest

import build
import cli_release

Command = list[str]
cmd_publish_marketplace = cast(
    Callable[[], None], vars(build)["cmd_publish_marketplace"]
)
cmd_publish_open_vsx = cast(Callable[[], None], vars(build)["cmd_publish_open_vsx"])
cmd_publish_github = cast(Callable[[], None], vars(build)["cmd_publish_github"])
find_vsixes = cast(Callable[[str], list[str]], vars(build)["find_vsixes"])
find_universal_vsix = cast(Callable[[str], str], vars(build)["find_universal_vsix"])
prerelease_notes = cast(Callable[[str], str], vars(build)["prerelease_notes"])
publish_github_release = cast(
    Callable[[str, str, bool, list[str]], None],
    vars(build)["publish_github_release"],
)
publish_to_marketplace = cast(
    Callable[[list[str], bool], None],
    vars(build)["publish_to_marketplace"],
)
publish_to_open_vsx = cast(
    Callable[[str], None],
    vars(build)["publish_to_open_vsx"],
)

CHANGELOG = """### Unreleased

* Work in progress.

### 2.5.0

* Added the widget.
"""


def _write_vsix(path: Path, version: str) -> str:
    with ZipFile(path, "w") as archive:
        archive.writestr("extension/package.json", json.dumps({"version": version}))
    return str(path)


@pytest.mark.parametrize("command", ["cmd_publish_prebuilt", "cmd_release_prebuilt"])
@pytest.mark.parametrize("target", [None, "a" * 40])
def test_local_prebuilt_rejects_unbound_artifacts_before_any_side_effect(
    monkeypatch: pytest.MonkeyPatch, command: str, target: str | None
) -> None:
    if target is None:
        monkeypatch.delenv("GITHUB_SHA", raising=False)
    else:
        monkeypatch.setenv("GITHUB_SHA", target)

    def fail(*_args: object, **_kwargs: object) -> None:
        raise AssertionError("local prebuilt publication did work before rejecting")

    for name in (
        "cmd_package_prebuilt",
        "publish_github_release",
        "publish_to_marketplace",
        "run",
        "run_or_null",
    ):
        monkeypatch.setattr(build, name, fail)
    with pytest.raises(RuntimeError, match="use the hosted Publish workflow"):
        cast(Callable[[], None], vars(build)[command])()


# A re-run of `Publish: GitHub` after a partial failure finds the release its
# first attempt created. It is skipped, never deleted and recreated: the same
# --skip-duplicate contract the registries have, whichever way the run was
# triggered.
@pytest.mark.parametrize("tag_release", [None, "true"])
def test_an_existing_release_is_skipped_never_deleted(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, tag_release: str | None
) -> None:
    vsix_root = tmp_path / "vsix"
    vsix_root.mkdir()
    vsix = str(vsix_root / "cwtools.vsix")
    commands: list[Command] = []
    marketplace_calls: list[list[str]] = []

    def run_or_null(cmd: str, args: list[str], **_kwargs: object) -> int:
        commands.append([cmd, *args])
        return 0

    def run(cmd: str, args: list[str], **_kwargs: object) -> None:
        commands.append([cmd, *args])

    def record_marketplace(vsixes: list[str], _pre_release: bool = False) -> None:
        marketplace_calls.append(vsixes)

    if tag_release is None:
        monkeypatch.delenv("TAG_RELEASE", raising=False)
    else:
        monkeypatch.setenv("TAG_RELEASE", tag_release)
    monkeypatch.delenv("CWTOOLS_BUILD_VERSION", raising=False)
    monkeypatch.delenv("CWTOOLS_RELEASE_TAG", raising=False)
    monkeypatch.delenv("GITHUB_REF_NAME", raising=False)
    monkeypatch.setattr(build, "VSIX_ROOT", vsix_root)
    monkeypatch.setattr(build, "read_changelog", lambda: CHANGELOG)
    monkeypatch.setattr(build, "release_notes", lambda _changelog, _version: "notes")
    monkeypatch.setattr(build, "find_vsixes", lambda _version: [vsix])
    monkeypatch.setattr(build, "publish_to_marketplace", record_marketplace)
    monkeypatch.setattr(build, "run_or_null", run_or_null)
    monkeypatch.setattr(build, "run", run)

    cmd_publish_github()

    assert commands == [["gh", "release", "view", "v2.5.0"]]
    assert not (vsix_root / "release-notes.md").exists()
    assert not marketplace_calls


@pytest.fixture(name="cli_assets")
def _cli_assets(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> list[str]:
    monkeypatch.setattr(build, "ARTIFACTS_ROOT", tmp_path)
    binary = tmp_path / "cwtools"
    binary.write_bytes(b"cli")
    directory = tmp_path / "cli"
    for platform in cli_release.ARCHIVES:
        cli_release.package(platform, binary, directory)
    names = [*sorted(cli_release.ARCHIVES.values()), "SHA256SUMS"]
    return [str(directory / name) for name in names]


def test_creates_release_when_non_tag_run_does_not_find_existing_release(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, cli_assets: list[str]
) -> None:
    vsix_root = tmp_path / "vsix"
    vsix_root.mkdir()
    vsix = str(vsix_root / "cwtools.vsix")
    commands: list[Command] = []
    marketplace_calls: list[list[str]] = []

    def run_or_null(cmd: str, args: list[str], **_kwargs: object) -> int:
        commands.append([cmd, *args])
        return 1

    def run(cmd: str, args: list[str], **_kwargs: object) -> None:
        commands.append([cmd, *args])

    def record_marketplace(vsixes: list[str], _pre_release: bool = False) -> None:
        marketplace_calls.append(vsixes)

    monkeypatch.delenv("TAG_RELEASE", raising=False)
    monkeypatch.delenv("CWTOOLS_BUILD_VERSION", raising=False)
    monkeypatch.delenv("CWTOOLS_RELEASE_TAG", raising=False)
    monkeypatch.delenv("GITHUB_REF_NAME", raising=False)
    monkeypatch.setenv("GITHUB_SHA", "a" * 40)
    monkeypatch.setattr(build, "VSIX_ROOT", vsix_root)
    monkeypatch.setattr(build, "read_changelog", lambda: CHANGELOG)
    monkeypatch.setattr(build, "release_notes", lambda _changelog, _version: "notes")
    monkeypatch.setattr(build, "find_vsixes", lambda _version: [vsix])
    monkeypatch.setattr(build, "publish_to_marketplace", record_marketplace)
    monkeypatch.setattr(build, "run_or_null", run_or_null)
    monkeypatch.setattr(build, "run", run)

    cmd_publish_github()

    notes_file = str(vsix_root / "release-notes.md")
    assert commands == [
        ["gh", "release", "view", "v2.5.0"],
        [
            "gh",
            "release",
            "create",
            "v2.5.0",
            vsix,
            *cli_assets,
            "--title",
            "v2.5.0",
            "--notes-file",
            notes_file,
            "--target",
            "a" * 40,
        ],
    ]
    assert ["release", "delete"] not in (command[1:3] for command in commands)
    assert (vsix_root / "release-notes.md").exists()
    assert not marketplace_calls


def _captured_publish(
    monkeypatch: pytest.MonkeyPatch, vsixes: list[str], pre_release: bool
) -> tuple[list[Command], list[dict[str, str]]]:
    commands: list[Command] = []
    environments: list[dict[str, str]] = []

    def capture_run(cmd: str, args: list[str], **kwargs: object) -> None:
        commands.append([cmd, *args])
        env = kwargs["env"]
        assert isinstance(env, dict)
        environments.append(env)

    monkeypatch.setenv("VSCE_TOKEN", "pat")
    monkeypatch.setenv("INHERITED_ENV", "inherited")
    monkeypatch.setattr(build, "run", capture_run)
    publish_to_marketplace(vsixes, pre_release)
    return commands, environments


def test_marketplace_publish_uploads_one_package_at_a_time(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    commands, environments = _captured_publish(
        monkeypatch, ["one.vsix", "two.vsix"], True
    )

    assert commands == [
        [
            "npx",
            "--no-install",
            "vsce",
            "publish",
            "--skip-duplicate",
            "--pre-release",
            "--packagePath",
            vsix,
        ]
        for vsix in ("one.vsix", "two.vsix")
    ]
    assert all("--pat" not in command for command in commands)
    assert all("pat" not in argument for command in commands for argument in command)
    assert all(environment["VSCE_PAT"] == "pat" for environment in environments)
    assert all("VSCE_TOKEN" not in environment for environment in environments)
    assert all(
        environment["INHERITED_ENV"] == "inherited" for environment in environments
    )


def test_marketplace_publish_leaves_a_stable_package_unflagged(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    commands, _environments = _captured_publish(monkeypatch, ["one.vsix"], False)

    assert len(commands) == 1
    assert "--pre-release" not in commands[0]
    assert "--skip-duplicate" in commands[0]
    assert commands[0][-2:] == ["--packagePath", "one.vsix"]


def _flaky_publish(
    monkeypatch: pytest.MonkeyPatch, failures: dict[str, int]
) -> tuple[list[str], list[float]]:
    """Fail each vsix `failures[vsix]` times before letting it through."""
    attempts: list[str] = []
    sleeps: list[float] = []
    seen: dict[str, int] = {}

    def run(_cmd: str, args: list[str], **_kwargs: object) -> None:
        vsix = args[-1]
        attempts.append(vsix)
        seen[vsix] = seen.get(vsix, 0) + 1
        if seen[vsix] <= failures.get(vsix, 0):
            raise RuntimeError("command failed (1): npx vsce publish")

    monkeypatch.setenv("VSCE_TOKEN", "pat")
    monkeypatch.setattr(build, "run", run)
    monkeypatch.setattr(build, "_sleep", sleeps.append)
    return attempts, sleeps


def test_marketplace_publish_retries_a_transient_failure(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    attempts, sleeps = _flaky_publish(monkeypatch, {"one.vsix": 1})

    publish_to_marketplace(["one.vsix"], False)

    assert attempts == ["one.vsix", "one.vsix"]
    assert sleeps == [15]


def test_marketplace_publish_reports_only_what_stayed_broken(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    attempts, sleeps = _flaky_publish(monkeypatch, {"one.vsix": 99})

    with pytest.raises(RuntimeError) as error:
        publish_to_marketplace(["one.vsix", "two.vsix"], False)

    assert str(error.value) == "Marketplace publish failed for: one.vsix"
    # One vsix exhausting its attempts must not strand the next one.
    assert attempts == ["one.vsix", "one.vsix", "one.vsix", "two.vsix"]
    assert sleeps == [15, 45]


def test_open_vsx_publish_uploads_the_universal_package_with_the_pat_in_env(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    commands: list[Command] = []
    environments: list[dict[str, str]] = []

    def capture_run(cmd: str, args: list[str], **kwargs: object) -> None:
        commands.append([cmd, *args])
        env = kwargs["env"]
        assert isinstance(env, dict)
        environments.append(env)

    monkeypatch.setenv("OPEN_VSX_TOKEN", "pat")
    monkeypatch.setenv("INHERITED_ENV", "inherited")
    monkeypatch.setattr(build, "run", capture_run)

    publish_to_open_vsx("cwtools-3.5.42.vsix")

    assert commands == [
        [
            "npx",
            "--no-install",
            "ovsx",
            "publish",
            "--skip-duplicate",
            "cwtools-3.5.42.vsix",
        ]
    ]
    assert all("pat" not in argument for command in commands for argument in command)
    assert all(environment["OVSX_PAT"] == "pat" for environment in environments)
    assert all("OPEN_VSX_TOKEN" not in environment for environment in environments)
    assert all(
        environment["INHERITED_ENV"] == "inherited" for environment in environments
    )


def test_open_vsx_publish_requires_a_token(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.delenv("OPEN_VSX_TOKEN", raising=False)

    with pytest.raises(RuntimeError) as error:
        publish_to_open_vsx("cwtools-3.5.42.vsix")

    assert str(error.value) == "OPEN_VSX_TOKEN is not set; cannot publish to Open VSX."


def test_publish_open_vsx_command_publishes_only_the_universal_package(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    vsix_root = tmp_path / "vsix"
    vsix_root.mkdir()
    _write_vsix(vsix_root / "cwtools-3.5.42-linux-x64.vsix", "3.5.42")
    universal = _write_vsix(vsix_root / "cwtools-3.5.42.vsix", "3.5.42")
    open_vsx_calls: list[str] = []

    def record_open_vsx(vsix: str) -> None:
        open_vsx_calls.append(vsix)

    def fail(*_args: object, **_kwargs: object) -> None:
        raise AssertionError("publish-open-vsx must not touch other targets")

    monkeypatch.setenv("CWTOOLS_BUILD_VERSION", "3.5.42")
    monkeypatch.setenv("CWTOOLS_RELEASE_TAG", "v3.5.42-pre.1")
    monkeypatch.setattr(build, "VSIX_ROOT", vsix_root)
    monkeypatch.setattr(build, "read_changelog", lambda: CHANGELOG)
    monkeypatch.setattr(build, "publish_to_open_vsx", record_open_vsx)
    monkeypatch.setattr(build, "publish_to_marketplace", fail)
    monkeypatch.setattr(build, "publish_github_release", fail)

    cmd_publish_open_vsx()

    assert open_vsx_calls == [universal]


def test_find_universal_vsix_picks_the_package_without_a_platform_segment(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    vsix_root = tmp_path / "vsix"
    vsix_root.mkdir()
    _write_vsix(vsix_root / "cwtools-3.5.42-linux-x64.vsix", "3.5.42")
    universal = _write_vsix(vsix_root / "cwtools-3.5.42.vsix", "3.5.42")
    monkeypatch.setattr(build, "VSIX_ROOT", vsix_root)

    assert find_universal_vsix("3.5.42") == universal


def test_find_universal_vsix_rejects_platform_only_packages(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    vsix_root = tmp_path / "vsix"
    vsix_root.mkdir()
    _write_vsix(vsix_root / "cwtools-3.5.42-linux-x64.vsix", "3.5.42")
    monkeypatch.setattr(build, "VSIX_ROOT", vsix_root)

    with pytest.raises(RuntimeError) as error:
        find_universal_vsix("3.5.42")

    assert str(error.value) == "no universal vsix in artifacts/vsix"


def test_publish_marketplace_command_skips_the_github_release(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    vsix = str(tmp_path / "cwtools.vsix")
    marketplace_calls: list[tuple[list[str], bool]] = []

    def publish_to_marketplace_stub(vsixes: list[str], pre_release: bool) -> None:
        marketplace_calls.append((vsixes, pre_release))

    def fail(*_args: object, **_kwargs: object) -> None:
        raise AssertionError("publish-marketplace must not touch GitHub releases")

    monkeypatch.setenv("CWTOOLS_BUILD_VERSION", "3.5.42")
    monkeypatch.setenv("CWTOOLS_RELEASE_TAG", "v3.5.42-pre.1")
    monkeypatch.setattr(build, "read_changelog", lambda: CHANGELOG)
    monkeypatch.setattr(build, "find_vsixes", lambda _version: [vsix])
    monkeypatch.setattr(build, "publish_to_marketplace", publish_to_marketplace_stub)
    monkeypatch.setattr(build, "publish_github_release", fail)

    cmd_publish_marketplace()

    assert marketplace_calls == [([vsix], True)]


def test_publish_github_command_skips_the_marketplace(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    vsix = str(tmp_path / "cwtools.vsix")
    release_calls: list[tuple[str, str, bool, list[str]]] = []

    def publish_github_release_stub(
        tag: str, version: str, pre_release: bool, vsixes: list[str]
    ) -> None:
        release_calls.append((tag, version, pre_release, vsixes))

    def fail(*_args: object, **_kwargs: object) -> None:
        raise AssertionError("publish-github must not touch the Marketplace")

    monkeypatch.setenv("CWTOOLS_BUILD_VERSION", "3.5.42")
    monkeypatch.setenv("CWTOOLS_RELEASE_TAG", "v3.5.42-pre.1")
    monkeypatch.setattr(build, "read_changelog", lambda: CHANGELOG)
    monkeypatch.setattr(build, "find_vsixes", lambda _version: [vsix])
    monkeypatch.setattr(build, "publish_github_release", publish_github_release_stub)
    monkeypatch.setattr(build, "publish_to_marketplace", fail)

    cmd_publish_github()

    assert release_calls == [("v3.5.42-pre.1", "3.5.42", True, [vsix])]


def test_find_vsixes_keeps_matching_platform_and_universal_packages(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    vsix_root = tmp_path / "vsix"
    vsix_root.mkdir()
    platform = _write_vsix(vsix_root / "cwtools-3.5.42-linux-x64.vsix", "3.5.42")
    universal = _write_vsix(vsix_root / "cwtools-3.5.42.vsix", "3.5.42")
    monkeypatch.setattr(build, "VSIX_ROOT", vsix_root)

    assert find_vsixes("3.5.42") == [platform, universal]


@pytest.mark.parametrize(
    "command",
    [
        cmd_publish_marketplace,
        cmd_publish_github,
        cmd_publish_open_vsx,
    ],
    ids=["marketplace", "github", "open-vsx"],
)
def test_standalone_publish_commands_reject_off_version_vsixes_before_publishing(
    command: Callable[[], None], tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    vsix_root = tmp_path / "vsix"
    vsix_root.mkdir()
    _write_vsix(vsix_root / "cwtools-3.5.42.vsix", "3.5.42")
    stale = _write_vsix(vsix_root / "cwtools-3.5.42-linux-x64.vsix", "3.4.99")
    publishers: list[str] = []

    def record_github(
        _tag: str, _version: str, _pre_release: bool, _vsixes: list[str]
    ) -> None:
        publishers.append("github")

    def record_marketplace(_vsixes: list[str], _pre_release: bool) -> None:
        publishers.append("marketplace")

    def record_open_vsx(_vsix: str) -> None:
        publishers.append("open-vsx")

    monkeypatch.setenv("CWTOOLS_BUILD_VERSION", "3.5.42")
    monkeypatch.setenv("CWTOOLS_RELEASE_TAG", "v3.5.42-pre.1")
    monkeypatch.setattr(build, "VSIX_ROOT", vsix_root)
    monkeypatch.setattr(build, "read_changelog", lambda: CHANGELOG)
    monkeypatch.setattr(build, "publish_github_release", record_github)
    monkeypatch.setattr(build, "publish_to_marketplace", record_marketplace)
    monkeypatch.setattr(build, "publish_to_open_vsx", record_open_vsx)

    with pytest.raises(RuntimeError) as error:
        command()

    assert str(error.value) == (
        f"VSIX manifest version mismatch: {stale} has '3.4.99'; expected '3.5.42'"
    )
    assert not publishers


@pytest.mark.parametrize(
    ("sha", "commit"),
    [
        (None, "this commit"),
        ("", "this commit"),
        (" \t ", "this commit"),
        (" cafef00d ", "cafef00d"),
    ],
)
def test_prerelease_notes_use_a_trimmed_sha_or_fallback(
    monkeypatch: pytest.MonkeyPatch, sha: str | None, commit: str
) -> None:
    if sha is None:
        monkeypatch.delenv("GITHUB_SHA", raising=False)
    else:
        monkeypatch.setenv("GITHUB_SHA", sha)

    notes = prerelease_notes("3.5.42")

    assert notes.startswith(
        f"Automated pre-release build 3.5.42 from commit {commit}.\n"
    )


def test_prerelease_notes_replace_the_missing_changelog_section(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, cli_assets: list[str]
) -> None:
    vsix_root = tmp_path / "vsix"
    vsix_root.mkdir()
    vsix = str(vsix_root / "cwtools.vsix")
    commands: list[Command] = []

    def refuse(_changelog: str, version: str) -> str:
        raise RuntimeError(f"no CHANGELOG section for version {version}")

    monkeypatch.setenv("GITHUB_SHA", "cafef00d")
    monkeypatch.delenv("TAG_RELEASE", raising=False)
    monkeypatch.setattr(build, "VSIX_ROOT", vsix_root)
    monkeypatch.setattr(build, "read_changelog", lambda: CHANGELOG)
    # A pre-release version has no section, so reaching for one is the bug.
    monkeypatch.setattr(build, "release_notes", refuse)
    monkeypatch.setattr(build, "run_or_null", lambda *_a, **_k: 1)
    monkeypatch.setattr(
        build, "run", lambda cmd, args, **_kwargs: commands.append([cmd, *args])
    )

    publish_github_release("v3.5.42-pre.1", "3.5.42", True, [vsix])

    notes = (vsix_root / "release-notes.md").read_text(encoding="utf-8")
    assert "3.5.42" in notes
    assert "cafef00d" in notes
    assert commands[-1][4 : 5 + len(cli_assets)] == [vsix, *cli_assets]
    assert commands[-1][-3:] == ["--target", "cafef00d", "--prerelease"]
