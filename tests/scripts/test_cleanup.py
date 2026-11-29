from __future__ import annotations

import os
import shutil
from pathlib import Path

import pytest

import cleanup  # pyright: ignore[reportMissingImports]
from paths import REPO_ROOT  # pyright: ignore[reportMissingImports]

OLD = 1_000_000.0
NOW = OLD + 90 * cleanup.SECONDS_PER_DAY
RECENT = OLD + cleanup.SECONDS_PER_DAY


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


def test_human_scales_to_binary_units() -> None:
    assert cleanup.human(512) == "512.0 B"
    assert cleanup.human(1024) == "1.0 KiB"
    assert cleanup.human(1024**3) == "1.0 GiB"


def test_human_falls_back_to_tebibytes_beyond_the_unit_table() -> None:
    assert cleanup.human(1024**5) == "1024.0 TiB"


def test_dir_size_counts_nested_files_only(tmp_path: Path) -> None:
    (tmp_path / "nested").mkdir()
    (tmp_path / "nested" / "a").write_bytes(b"12345")
    (tmp_path / "b").write_bytes(b"123")

    assert cleanup.dir_size(tmp_path) == 8


def test_engine_root_defaults_to_the_in_repo_workspace(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.delenv("CWTOOLS_RUST_WORKSPACE", raising=False)

    assert cleanup.engine_root() == REPO_ROOT / "engine"


def test_engine_root_honors_an_absolute_workspace_override(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    monkeypatch.setenv("CWTOOLS_RUST_WORKSPACE", str(tmp_path))

    assert cleanup.engine_root() == tmp_path


def test_engine_root_resolves_a_relative_workspace_override(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("CWTOOLS_RUST_WORKSPACE", "elsewhere/engine")

    assert cleanup.engine_root() == REPO_ROOT / "elsewhere" / "engine"


def test_target_dirs_include_the_separate_fuzz_workspace(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    monkeypatch.setenv("CWTOOLS_RUST_WORKSPACE", str(tmp_path))

    assert cleanup.target_dirs() == [tmp_path / "target", tmp_path / "fuzz" / "target"]


def test_stale_downloads_ignores_a_missing_directory(tmp_path: Path) -> None:
    assert cleanup.stale_downloads(tmp_path / "absent") == []


def test_label_prefers_a_repository_relative_path() -> None:
    assert cleanup.label(REPO_ROOT / "engine" / "target") == "engine/target"


def test_label_keeps_a_path_from_outside_the_repository(tmp_path: Path) -> None:
    assert cleanup.label(tmp_path / "target") == str(tmp_path / "target")


def test_stale_downloads_keeps_the_newest_build_whatever_its_age(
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
    make_download(
        vscode_test_dir,
        "vscode-linux-x64-1.140.0",
        modified=NOW - 5 * cleanup.SECONDS_PER_DAY,
    )
    make_download(
        vscode_test_dir,
        "vscode-linux-x64-1.145.2",
        modified=NOW - cleanup.SECONDS_PER_DAY,
    )

    assert cleanup.stale_downloads(vscode_test_dir, now=NOW) == [old]


def test_stale_downloads_ignores_anything_that_is_not_a_version_directory(
    vscode_test_dir: Path,
) -> None:
    make_download(vscode_test_dir, "vscode-linux-x64-nightly", modified=OLD)
    make_download(vscode_test_dir, "vscode-insiders", modified=OLD)

    assert cleanup.stale_downloads(vscode_test_dir, now=NOW) == []


def test_prune_stale_downloads_removes_them_and_reports_the_size(
    vscode_test_dir: Path,
) -> None:
    old = make_download(vscode_test_dir, "vscode-linux-x64-1.91.0", modified=OLD)
    newest = make_download(vscode_test_dir, "vscode-linux-x64-1.145.2", modified=RECENT)

    removals = cleanup.prune_stale_downloads(vscode_test_dir, now=NOW)

    assert [removal.path for removal in removals] == [old]
    assert removals[0].size == 10
    assert not old.exists()
    assert newest.is_dir()
    assert (vscode_test_dir / "profiles").is_dir()


def test_prune_stale_downloads_is_a_no_op_without_a_cache(tmp_path: Path) -> None:
    assert not cleanup.prune_stale_downloads(tmp_path / "absent")


def test_remove_skips_a_missing_path(tmp_path: Path) -> None:
    assert not cleanup.remove(tmp_path / "absent")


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


@pytest.fixture(name="repo_tree")
def repo_tree_fixture(
    monkeypatch: pytest.MonkeyPatch, vscode_test_dir: Path, tmp_path: Path
) -> list[Path]:
    engine = tmp_path / "engine"
    (engine / "target" / "debug").mkdir(parents=True)
    (engine / "target" / "debug" / "cwtools-server").write_bytes(b"x" * 4)
    (engine / "fuzz" / "target" / "debug").mkdir(parents=True)
    downloads = [
        make_download(vscode_test_dir, "vscode-linux-x64-1.91.0", modified=OLD),
        make_download(
            vscode_test_dir,
            "vscode-linux-x64-1.145.2",
            modified=OLD + cleanup.SECONDS_PER_DAY,
        ),
    ]
    monkeypatch.setenv("CWTOOLS_RUST_WORKSPACE", str(engine))
    monkeypatch.setattr(cleanup, "VSCODE_TEST_DIR", vscode_test_dir)
    return [engine / "target", engine / "fuzz" / "target", downloads[0]]


def test_reclaim_reports_every_removal_without_deleting_on_a_dry_run(
    repo_tree: list[Path],
) -> None:
    monkeypatch_now = NOW

    removals = cleanup.reclaim(dry_run=True, keep_days=cleanup.DEFAULT_KEEP_DAYS)

    assert sorted(removal.path for removal in removals) == sorted(repo_tree)
    assert all(path.exists() for path in repo_tree)
    assert monkeypatch_now == NOW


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
    repo_tree: list[Path],
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    monkeypatch.setattr(cleanup, "stale_downloads", lambda *_a, **_k: [repo_tree[2]])

    assert cleanup.main(["--dry-run", "--keep-days", "0"]) == 0
    out = capsys.readouterr().out
    assert "Would reclaim" in out
    assert "engine/target" in out
    assert repo_tree[0].is_dir()


def test_main_deletes_and_reports_a_reclaim(
    repo_tree: list[Path], capsys: pytest.CaptureFixture[str]
) -> None:
    assert cleanup.main([]) == 0

    out = capsys.readouterr().out
    assert "Reclaimed" in out
    assert "Would reclaim" not in out
    assert not any(path.exists() for path in repo_tree)


def test_main_rejects_a_non_numeric_keep_days(
    capsys: pytest.CaptureFixture[str],
) -> None:
    with pytest.raises(SystemExit):
        cleanup.main(["--keep-days", "soon"])

    assert "invalid float value" in capsys.readouterr().err
