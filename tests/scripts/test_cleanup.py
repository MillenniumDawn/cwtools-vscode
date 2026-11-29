from __future__ import annotations

import os
import shutil
from collections.abc import Callable
from pathlib import Path

import pytest

import cleanup  # pyright: ignore[reportMissingImports]
from paths import REPO_ROOT  # pyright: ignore[reportMissingImports]

OLD = 1_000_000.0
DAY = cleanup.SECONDS_PER_DAY
NOW = OLD + 90 * DAY
RECENT = OLD + DAY
ABSENT = Path("absent")


def make_download(root: Path, name: str, *, modified: float) -> Path:
    path = root / name
    (path / "bin").mkdir(parents=True)
    (path / "bin" / "code").write_bytes(b"x" * 10)
    os.utime(path, (modified, modified))
    return path


@pytest.fixture(name="vscode_test_dir")
def vscode_test_dir_fixture(tmp_path: Path) -> Path:
    root = tmp_path / ".vscode-test"
    root.mkdir()
    (root / "user-data").mkdir()
    (root / "profiles").mkdir()
    return root


@pytest.fixture(name="repo_tree")
def repo_tree_fixture(
    monkeypatch: pytest.MonkeyPatch, vscode_test_dir: Path, tmp_path: Path
) -> list[Path]:
    engine = tmp_path / "engine"
    (engine / "target" / "debug").mkdir(parents=True)
    (engine / "target" / "debug" / "cwtools-server").write_bytes(b"x" * 4)
    (engine / "fuzz" / "target" / "debug").mkdir(parents=True)
    stale = make_download(vscode_test_dir, "vscode-linux-x64-1.91.0", modified=OLD)
    make_download(vscode_test_dir, "vscode-linux-x64-1.145.2", modified=RECENT)
    monkeypatch.setenv("CWTOOLS_RUST_WORKSPACE", str(engine))
    monkeypatch.setattr(cleanup, "REPO_ROOT", tmp_path)
    monkeypatch.setattr(cleanup, "VSCODE_TEST_DIR", vscode_test_dir)
    return [engine / "target", engine / "fuzz" / "target", stale]


def test_human_reports_binary_units() -> None:
    assert cleanup.human(512) == "512.0 B"
    assert cleanup.human(1024) == "1.0 KiB"
    assert cleanup.human(1024**3) == "1.0 GiB"
    assert cleanup.human(1024**4) == "1.0 TiB"


def test_dir_size_counts_nested_files_only(tmp_path: Path) -> None:
    (tmp_path / "nested").mkdir()
    (tmp_path / "nested" / "a").write_bytes(b"12345")
    (tmp_path / "b").write_bytes(b"123")

    assert cleanup.dir_size(tmp_path) == 8


def test_engine_root_resolves_an_override_before_the_in_repo_workspace(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    monkeypatch.delenv("CWTOOLS_RUST_WORKSPACE", raising=False)
    assert cleanup.engine_root() == REPO_ROOT / "engine"

    monkeypatch.setenv("CWTOOLS_RUST_WORKSPACE", "elsewhere/engine")
    assert cleanup.engine_root() == REPO_ROOT / "elsewhere" / "engine"

    monkeypatch.setenv("CWTOOLS_RUST_WORKSPACE", str(tmp_path))
    assert cleanup.engine_root() == tmp_path


def test_target_dirs_include_the_separate_fuzz_workspace(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    monkeypatch.setenv("CWTOOLS_RUST_WORKSPACE", str(tmp_path))

    assert cleanup.target_dirs() == [tmp_path / "target", tmp_path / "fuzz" / "target"]


@pytest.mark.parametrize(
    "call",
    [
        pytest.param(cleanup.stale_downloads, id="stale_downloads"),
        pytest.param(cleanup.prune_stale_downloads, id="prune_stale_downloads"),
        pytest.param(cleanup.remove, id="remove"),
    ],
)
def test_a_missing_directory_is_a_no_op(
    tmp_path: Path, call: Callable[[Path], list[object]]
) -> None:
    assert not call(tmp_path / ABSENT)


def test_label_is_repository_relative(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    root = tmp_path / "checkout"
    target = Path("engine") / "target"
    monkeypatch.setattr(cleanup, "REPO_ROOT", root)

    assert cleanup.label(root / target) == str(target)
    assert cleanup.label(tmp_path / "target") == str(tmp_path / "target")


def test_stale_downloads_keeps_the_newest_whatever_its_age(
    vscode_test_dir: Path,
) -> None:
    old = make_download(vscode_test_dir, "vscode-linux-x64-1.91.0", modified=OLD)
    newest = make_download(vscode_test_dir, "vscode-linux-x64-1.145.2", modified=RECENT)

    assert cleanup.stale_downloads(vscode_test_dir, now=NOW) == [old]
    assert newest.is_dir()


def test_stale_downloads_returns_only_builds_older_than_the_cutoff(
    vscode_test_dir: Path,
) -> None:
    old = make_download(vscode_test_dir, "vscode-linux-x64-1.91.0", modified=OLD)
    make_download(vscode_test_dir, "vscode-linux-x64-1.140.0", modified=NOW - 5 * DAY)
    make_download(vscode_test_dir, "vscode-linux-x64-1.145.2", modified=NOW - DAY)

    assert cleanup.stale_downloads(vscode_test_dir, now=NOW) == [old]


def test_stale_downloads_ignores_anything_that_is_not_a_version_directory(
    vscode_test_dir: Path,
) -> None:
    make_download(vscode_test_dir, "vscode-linux-x64-nightly", modified=OLD)
    make_download(vscode_test_dir, "vscode-insiders", modified=OLD)

    assert cleanup.stale_downloads(vscode_test_dir, now=NOW) == []


def test_prune_stale_downloads_removes_only_what_it_reports(
    vscode_test_dir: Path,
) -> None:
    old = make_download(vscode_test_dir, "vscode-linux-x64-1.91.0", modified=OLD)
    newest = make_download(vscode_test_dir, "vscode-linux-x64-1.145.2", modified=RECENT)

    removals = cleanup.prune_stale_downloads(vscode_test_dir, now=NOW)

    assert [(removal.path, removal.size) for removal in removals] == [(old, 10)]
    assert not old.exists()
    assert newest.is_dir()


def test_remove_reports_a_directory_it_could_not_delete(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    (tmp_path / "target").mkdir()
    (tmp_path / "target" / "held").write_bytes(b"x")

    def refuse(*_args: object, **_kwargs: object) -> None:
        raise OSError("held open")

    monkeypatch.setattr(shutil, "rmtree", refuse)

    assert not cleanup.remove(tmp_path / "target")
    assert "Could not remove" in capsys.readouterr().err


def test_remove_keeps_the_tree_on_a_dry_run(tmp_path: Path) -> None:
    (tmp_path / "target").mkdir()
    (tmp_path / "target" / "artifact").write_bytes(b"x")

    removals = cleanup.remove(tmp_path / "target", dry_run=True)

    assert [removal.size for removal in removals] == [1]
    assert (tmp_path / "target" / "artifact").is_file()


def test_reclaim_reports_every_removal_without_deleting_on_a_dry_run(
    repo_tree: list[Path],
) -> None:
    removals = cleanup.reclaim(dry_run=True)

    assert sorted(removal.path for removal in removals) == sorted(repo_tree)
    assert all(path.exists() for path in repo_tree)


def test_reclaim_deletes_targets_and_stale_downloads(repo_tree: list[Path]) -> None:
    removals = cleanup.reclaim()

    assert sorted(removal.path for removal in removals) == sorted(repo_tree)
    assert not any(path.exists() for path in repo_tree)


def test_main_reports_nothing_to_reclaim(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
) -> None:
    monkeypatch.setenv("CWTOOLS_RUST_WORKSPACE", str(tmp_path))
    monkeypatch.setattr(cleanup, "VSCODE_TEST_DIR", tmp_path / "no-such-cache")

    assert cleanup.main([]) == 0
    assert capsys.readouterr().out == "Nothing to reclaim.\n"


def test_main_reports_a_dry_run(
    repo_tree: list[Path], capsys: pytest.CaptureFixture[str]
) -> None:
    assert cleanup.main(["--dry-run"]) == 0

    out = capsys.readouterr().out
    assert "Would reclaim" in out
    assert out.startswith(f"{Path('engine') / 'target'} ")
    assert repo_tree[0].is_dir()


def test_main_deletes_and_reports_a_reclaim(
    repo_tree: list[Path], capsys: pytest.CaptureFixture[str]
) -> None:
    assert cleanup.main([]) == 0

    out = capsys.readouterr().out
    assert "Reclaimed" in out
    assert "Would reclaim" not in out
    assert not any(path.exists() for path in repo_tree)
