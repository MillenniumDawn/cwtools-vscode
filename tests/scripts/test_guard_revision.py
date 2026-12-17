"""How the guard names the corpus and rules revisions."""

from __future__ import annotations

import subprocess
from pathlib import Path
from types import ModuleType

import pytest


def _stub_git(
    guard: ModuleType,
    monkeypatch: pytest.MonkeyPatch,
    sha: str,
    status: str,
    returncode: int = 0,
) -> list[list[str]]:
    commands: list[list[str]] = []

    def run(command: list[str], **_kwargs: object) -> subprocess.CompletedProcess[str]:
        commands.append(command)
        if "rev-parse" in command:
            return subprocess.CompletedProcess(command, returncode, stdout=sha)
        return subprocess.CompletedProcess(command, 0, stdout=status)

    monkeypatch.setattr(guard.subprocess, "run", run)
    return commands


@pytest.mark.parametrize(
    ("short", "flags"), [(False, ["HEAD"]), (True, ["--short", "HEAD"])]
)
def test_revision_marks_a_dirty_checkout(
    guard: ModuleType,
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    short: bool,
    flags: list[str],
) -> None:
    commands = _stub_git(guard, monkeypatch, "a" * 40 + "\n", " M mod.txt\n")

    assert guard.revision(tmp_path, short=short) == f"{'a' * 40} (dirty)"
    assert commands == [
        ["git", "-C", str(tmp_path), "rev-parse", *flags],
        ["git", "-C", str(tmp_path), "status", "--porcelain"],
    ]


def test_revision_of_a_clean_checkout_is_the_bare_sha(
    guard: ModuleType, monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    _stub_git(guard, monkeypatch, "abc1234\n", "")

    assert guard.revision(tmp_path, short=True) == "abc1234"


@pytest.mark.parametrize(("sha", "returncode"), [("", 0), ("abc1234\n", 128)])
def test_revision_outside_a_checkout_says_so(
    guard: ModuleType,
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    sha: str,
    returncode: int,
) -> None:
    commands = _stub_git(guard, monkeypatch, sha, "", returncode)

    for short in (False, True):
        assert guard.revision(tmp_path, short=short) == "not a git checkout"
    assert all("status" not in command for command in commands)
