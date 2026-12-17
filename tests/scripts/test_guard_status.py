"""How the guard treats a validate run that did not finish normally."""

from __future__ import annotations

import signal
import subprocess
from pathlib import Path
from types import ModuleType
from typing import TextIO, cast

import pytest

REVISION = "abc1234"


def _config_args(tmp_path: Path, *extra: str) -> list[str]:
    corpus = tmp_path / "mod"
    rules = tmp_path / "config" / "Config"
    binary = tmp_path / "cwtools"
    corpus.mkdir()
    rules.mkdir(parents=True)
    binary.write_text("stub", encoding="utf-8")
    (tmp_path / "baseline.csv").write_text(
        "file,line,severity,code,message\n", encoding="utf-8"
    )
    return [
        "md",
        "--corpus",
        str(corpus),
        "--rules",
        str(rules),
        "--baseline",
        str(tmp_path / "baseline.csv"),
        "--bin",
        str(binary),
        "--no-build",
        *extra,
    ]


def _fixed_work_dir(
    monkeypatch: pytest.MonkeyPatch, guard: ModuleType, tmp_path: Path
) -> Path:
    work = tmp_path / "work"
    work.mkdir()
    monkeypatch.setattr(guard.tempfile, "mkdtemp", lambda **_kwargs: str(work))
    monkeypatch.setattr(guard, "revision", lambda _directory, **_kwargs: REVISION)
    return work


def _killed_by(number: int) -> str:
    # Windows defines only a few POSIX signals; the rest are reported by number.
    name = next((s.name for s in signal.Signals if s == number), f"signal {number}")
    return f"was killed by {name}"


@pytest.mark.parametrize(
    ("status", "problem"),
    [
        (0, None),
        (1, None),
        (2, "exited 2"),
        (137, "exited 137"),
        (-9, _killed_by(9)),
        (-15, _killed_by(15)),
        (-200, "was killed by signal 200"),
    ],
)
def test_validate_status_problem(
    guard: ModuleType, status: int, problem: str | None
) -> None:
    assert guard.validate_status_problem(status) == problem


@pytest.mark.skipif(not hasattr(signal, "SIGKILL"), reason="POSIX signal names")
def test_validate_status_problem_names_posix_signals(guard: ModuleType) -> None:
    assert guard.validate_status_problem(-9) == "was killed by SIGKILL"
    assert guard.validate_status_problem(-15) == "was killed by SIGTERM"


def _stub_validate_status(
    monkeypatch: pytest.MonkeyPatch,
    guard: ModuleType,
    work: Path,
    statuses: dict[str, int | None],
    *,
    write_report: bool = True,
) -> None:
    """Each validate writes a plausible report, then returns its status by binary.

    A status of None times out instead, after writing 60 log lines.
    """

    def run(command: list[str], **kwargs: object) -> subprocess.CompletedProcess[str]:
        if command[0] == "git":
            if "add" in command:
                binary = work / "comparison-worktree/engine/target/release/cwtools"
                binary.parent.mkdir(parents=True)
                binary.write_text("comparison", encoding="utf-8")
            return subprocess.CompletedProcess(command, 0, stdout=f"{REVISION}\n")
        if command[0] == "cargo":
            return subprocess.CompletedProcess(command, 0)
        assert command[1] == "validate"
        log = cast(TextIO, kwargs["stdout"])
        log.write(f"validating with {command[0]}\n")
        if write_report:
            output = Path(command[command.index("--output-file") + 1])
            output.write_text(
                "file,line,severity,code,message,hash\n"
                f"{REVISION}/common/a.txt,1,error,CW100,partial,abc\n",
                encoding="utf-8",
            )
        kind = "comparison" if "comparison-worktree" in command[0] else "current"
        status = statuses[kind]
        if status is None:
            log.write("".join(f"{kind} line {n}\n" for n in range(60)))
            raise subprocess.TimeoutExpired(command, guard.VALIDATE_TIMEOUT_SECONDS)
        return subprocess.CompletedProcess(command, status)

    monkeypatch.setattr(guard.subprocess, "run", run)


@pytest.mark.parametrize("status", [-9, -15, 2, 137])
@pytest.mark.parametrize("bless", [False, True])
def test_run_guard_abnormal_validate_exit_keeps_log_and_never_compares(
    guard: ModuleType,
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
    *,
    status: int,
    bless: bool,
) -> None:
    config = guard.build_config(
        _config_args(tmp_path, *(["--bless"] if bless else [])), {}
    )
    baseline = tmp_path / "baseline.csv"
    work = _fixed_work_dir(monkeypatch, guard, tmp_path)
    _stub_validate_status(monkeypatch, guard, work, {"current": status})

    with pytest.raises(SystemExit, match="2"):
        guard.run_guard(config)

    captured = capsys.readouterr()
    assert "no report to compare" in captured.err
    assert "validating with" in captured.err
    assert "PASS" not in captured.out and "drift" not in captured.out.lower()
    assert f"guard: artifacts in {work}" in captured.out
    assert (work / "validate.log").is_file()
    assert not (work / "current.csv").exists()
    assert baseline.read_text(encoding="utf-8") == "file,line,severity,code,message\n"


@pytest.mark.parametrize("status", [-9, 2])
def test_run_guard_abnormal_comparison_exit_keeps_log_and_never_compares(
    guard: ModuleType,
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
    status: int,
) -> None:
    config = guard.build_config(_config_args(tmp_path, "--compare", REVISION), {})
    work = _fixed_work_dir(monkeypatch, guard, tmp_path)
    _stub_validate_status(
        monkeypatch, guard, work, {"current": 1, "comparison": status}
    )

    with pytest.raises(SystemExit, match="2"):
        guard.run_guard(config)

    captured = capsys.readouterr()
    assert "comparison validate" in captured.err
    assert "no report to compare" in captured.err
    assert f"guard: artifacts in {work}" in captured.out
    assert (work / "comparison-validate.log").is_file()


@pytest.mark.parametrize(
    ("statuses", "log_name", "message"),
    [
        ({"current": None}, "validate.log", "guard: validate timed out"),
        (
            {"current": 1, "comparison": None},
            "comparison-validate.log",
            "guard: comparison validate timed out",
        ),
    ],
    ids=["current", "comparison"],
)
def test_run_guard_timeout_prints_the_log_tail(
    guard: ModuleType,
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
    *,
    statuses: dict[str, int | None],
    log_name: str,
    message: str,
) -> None:
    config = guard.build_config(_config_args(tmp_path, "--compare", REVISION), {})
    work = _fixed_work_dir(monkeypatch, guard, tmp_path)
    _stub_validate_status(monkeypatch, guard, work, statuses)

    with pytest.raises(SystemExit, match="2"):
        guard.run_guard(config)

    err = capsys.readouterr().err
    kind = "comparison" if "comparison" in statuses else "current"
    assert f"last {guard.VALIDATE_LOG_TAIL_LINES} lines of {log_name}:" in err
    assert f"{kind} line 59" in err and f"{kind} line 20" in err
    assert f"{kind} line 19\n" not in err
    assert message in err
    assert (work / log_name).is_file()


@pytest.mark.parametrize("status", [0, 1])
def test_run_guard_normal_exit_without_report_is_rejected(
    guard: ModuleType,
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
    status: int,
) -> None:
    config = guard.build_config(_config_args(tmp_path), {})
    work = _fixed_work_dir(monkeypatch, guard, tmp_path)
    _stub_validate_status(
        monkeypatch, guard, work, {"current": status}, write_report=False
    )

    with pytest.raises(SystemExit, match="2"):
        guard.run_guard(config)

    assert "wrote no report" in capsys.readouterr().err
    assert (work / "validate.log").is_file()
