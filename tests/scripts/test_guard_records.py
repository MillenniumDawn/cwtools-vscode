"""The guard keeps one CSV record together when a quoted field spans lines."""

from __future__ import annotations

import subprocess
from pathlib import Path
from types import ModuleType

import pytest

REVISION = "abc1234"
HEADER = "file,line,severity,code,message,hash\n"
HASH = "0123456789abcdef"


def _raw(*rows: str) -> str:
    return HEADER + "".join(f"{row},{HASH}\r\n" for row in rows)


def _run_guard(
    guard: ModuleType,
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    raw: str,
    *extra: str,
) -> Path:
    corpus = tmp_path / "mod"
    rules = tmp_path / "config" / "Config"
    binary = tmp_path / "cwtools"
    for directory in (corpus, rules):
        directory.mkdir(parents=True, exist_ok=True)
    binary.write_text("stub", encoding="utf-8")
    work = tmp_path / "work"
    work.mkdir(exist_ok=True)
    monkeypatch.setattr(guard.tempfile, "mkdtemp", lambda **_kwargs: str(work))
    monkeypatch.setattr(guard, "revision", lambda _directory, **_kwargs: REVISION)

    def run(command: list[str], **_kwargs: object) -> subprocess.CompletedProcess[str]:
        if command[0] == "git":
            return subprocess.CompletedProcess(command, 0, stdout=f"{REVISION}\n")
        output = Path(command[command.index("--output-file") + 1])
        output.write_bytes(raw.replace("@", str(corpus)).encode("utf-8"))
        return subprocess.CompletedProcess(command, 1)

    monkeypatch.setattr(guard.subprocess, "run", run)
    args = ["md", "--corpus", str(corpus), "--rules", str(rules)]
    args += ["--baseline", str(tmp_path / "baseline.csv"), "--bin", str(binary)]
    config = guard.build_config([*args, "--no-build", *extra], {})
    status: int = guard.run_guard(config)
    assert status == (1 if (work / "drift.diff").exists() else 0)
    return work


def test_normalize_keeps_a_multiline_message_in_one_row(guard: ModuleType) -> None:
    raw = _raw(
        '/ws/mod/a.txt,1,Error,CW100,"first\r\nsecond, with ""quotes"""',
        '/ws/mod/b.txt,2,Error,CW100,"lone\rcarriage\nand feed"',
        "/ws/mod/c.txt,3,Warning,CW222,plain",
    )
    assert guard.normalize_rows(raw, Path("/ws/mod")) == [
        'a.txt,1,Error,CW100,"first\nsecond, with ""quotes"""',
        'b.txt,2,Error,CW100,"lone\ncarriage\nand feed"',
        "c.txt,3,Warning,CW222,plain",
    ]


def test_normalize_keeps_unicode_line_separators_inside_a_field(
    guard: ModuleType,
) -> None:
    raw = _raw("/ws/mod/a.txt,1,Error,CW100,split\u2028here\x85too")
    assert guard.normalize_rows(raw, Path("/ws/mod")) == [
        "a.txt,1,Error,CW100,split\u2028here\x85too"
    ]


def test_report_body_returns_one_entry_per_record(guard: ModuleType) -> None:
    text = (
        "# baseline\n"
        "file,line,severity,code,message\n"
        'a.txt,1,Error,CW100,"one\ntwo ""q""\nthree"\n'
        'a.txt,1,Error,CW100,"one\ntwo ""q""\nthree"\n'
        "b.txt,2,Warning,CW222,plain\n"
    )
    assert guard.report_body(text) == [
        "file,line,severity,code,message",
        'a.txt,1,Error,CW100,"one\ntwo ""q""\nthree"',
        'a.txt,1,Error,CW100,"one\ntwo ""q""\nthree"',
        "b.txt,2,Warning,CW222,plain",
    ]


def test_report_body_matches_splitlines_for_single_line_records(
    guard: ModuleType,
) -> None:
    text = '# h\nfile,line\n"a, b",1\n\nc,2\n'
    assert guard.report_body(text) == ["file,line", '"a, b",1', "", "c,2"]


def test_diff_counts_ignores_file_headers(guard: ModuleType) -> None:
    lines = ["--- baseline", "+++ current", "@@ -1 +1 @@", "-a", "+b", "+c"]
    assert guard.diff_counts(lines) == (1, 2)


def test_multiline_report_blesses_and_compares_by_record(
    guard: ModuleType,
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
) -> None:
    rows = (
        '@/a.txt,1,Error,CW100,"first\r\nsecond, with ""quotes"""',
        '@/a.txt,1,Error,CW100,"first\r\nsecond, with ""quotes"""',
        "@/b.txt,2,Warning,CW222,plain",
    )
    _run_guard(guard, monkeypatch, tmp_path, _raw(*rows), "--bless")
    assert "(0 -> 3 diagnostics)" in capsys.readouterr().out

    _run_guard(guard, monkeypatch, tmp_path, _raw(*rows))
    assert "guard: OK, 3 diagnostics match the baseline" in capsys.readouterr().out

    changed = (rows[0], '@/a.txt,1,Error,CW100,"first\nchanged"', rows[2])
    work = _run_guard(guard, monkeypatch, tmp_path, _raw(*changed))
    output = capsys.readouterr().out
    assert "baseline 3 diagnostics" in output
    assert "current    3 diagnostics" in output
    assert "-1 +1 rows" in output
    assert "CW100" in output
    diff = (work / "drift.diff").read_text(encoding="utf-8")
    assert '+a.txt,1,Error,CW100,"first\nchanged"' in diff


def test_single_line_baseline_compares_unchanged(
    guard: ModuleType,
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
) -> None:
    (tmp_path / "baseline.csv").write_text(
        "# cwtools guard baseline\n"
        "file,line,severity,code,message\n"
        '"x, y.txt",1,Error,CW100,"a ""quoted"", message"\n'
        "z.txt,2,Warning,CW222,plain\n",
        encoding="utf-8",
    )
    raw = _raw(
        '"@/x, y.txt",1,Error,CW100,"a ""quoted"", message"',
        "@/z.txt,2,Warning,CW222,plain",
    )
    _run_guard(guard, monkeypatch, tmp_path, raw)
    assert "guard: OK, 2 diagnostics match the baseline" in capsys.readouterr().out


def test_filename_prefixes_are_kept_in_drift_counts(
    guard: ModuleType,
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
) -> None:
    _run_guard(
        guard, monkeypatch, tmp_path, _raw("@/--old.txt,1,Error,CW100,old"), "--bless"
    )
    capsys.readouterr()

    _run_guard(guard, monkeypatch, tmp_path, _raw("@/++new.txt,1,Error,CW222,new"))
    output = capsys.readouterr().out
    assert "-1 +1 rows" in output
    assert "CW100      -1 +0" in output
    assert "CW222      -0 +1" in output
