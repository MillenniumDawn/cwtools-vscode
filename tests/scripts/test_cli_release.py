import hashlib
import tarfile
from pathlib import Path
from types import ModuleType
from zipfile import ZipFile

import pytest

import cli_release
from workflow_helpers import job_scope, workflow_step


def test_cli_archives_contain_the_tested_binary_and_license(
    tmp_path: Path, smoke_test_vsix: ModuleType
) -> None:
    assert cli_release.ARCHIVES.keys() == smoke_test_vsix.EXPECTED_HEADERS.keys()
    binary = tmp_path / "cwtools"
    expected = []
    for platform, name in cli_release.ARCHIVES.items():
        content = platform.encode()
        binary.write_bytes(content)
        binary.chmod(0o755)
        cli_release.package(platform, binary, tmp_path)
        archive = tmp_path / name
        if platform == "win-x64":
            with ZipFile(archive) as zipped:
                assert zipped.namelist() == ["cwtools.exe", "LICENSE.md"]
                assert zipped.read("cwtools.exe") == content
        else:
            with tarfile.open(archive, "r:gz") as tar:
                assert tar.getnames() == ["cwtools", "LICENSE.md"]
                assert tar.getmember("cwtools").mode & 0o100
                stream = tar.extractfile("cwtools")
                assert stream is not None and stream.read() == content
        digest = hashlib.sha256(archive.read_bytes()).hexdigest()
        expected.append(f"{digest}  {name}")

    assets = cli_release.verified_assets(tmp_path)
    manifest = tmp_path / "SHA256SUMS"
    assert set(assets) == {
        str(manifest),
        *(str(tmp_path / name) for name in cli_release.ARCHIVES.values()),
    }
    assert sorted(manifest.read_text(encoding="utf-8").splitlines()) == sorted(expected)


def test_publisher_refuses_missing_or_changed_archives(tmp_path: Path) -> None:
    binary = tmp_path / "cwtools"
    binary.write_bytes(b"cli")
    with pytest.raises(FileNotFoundError):
        cli_release.verified_assets(tmp_path)
    for platform in cli_release.ARCHIVES:
        cli_release.package(platform, binary, tmp_path)
    (tmp_path / "cwtools-linux-x64.tar.gz").write_bytes(b"wrong archive")
    with pytest.raises(RuntimeError, match="CLI checksum mismatch: cwtools-linux-x64"):
        cli_release.verified_assets(tmp_path)
    assert not (tmp_path / "SHA256SUMS").exists()


def test_only_github_publishes_cli_archives() -> None:
    workflow = (
        Path(__file__).resolve().parents[2] / ".github/workflows/publish.yml"
    ).read_text(encoding="utf-8")
    build = job_scope(workflow, "build-server")
    assert "-p cwtools_lsp -p cwtools_cli" in workflow_step(build, "Build server")
    smoke = workflow_step(build, "Smoke test and package the CLI")
    assert (
        smoke.index("--binary")
        < smoke.index("validate --help")
        < smoke.index("cli_release.py")
    )
    assert "name: cli-${{ matrix.platform }}" in build
    github = job_scope(workflow, "github")
    assert github.index("pattern: cli-*") < github.index("build.py publish-github")
    assert "merge-multiple: true" in github
    for registry in ("marketplace", "open-vsx"):
        assert "artifacts/cli" not in job_scope(workflow, registry)
