from __future__ import annotations

import os
import shutil
from collections.abc import Callable
from pathlib import Path
from typing import cast

import pytest

import build

PackageOne = Callable[[str | None], list[str]]
RunPlatformPackaging = Callable[[Path, Path, list[str], PackageOne], list[str]]
package_vsix = cast(Callable[[str | None], list[str]], vars(build)["package_vsix"])
staged_platforms = cast(Callable[[], list[str]], vars(build)["staged_platforms"])
run_platform_packaging = cast(
    RunPlatformPackaging, vars(build)["run_platform_packaging"]
)
package_all_vsixes = cast(Callable[[], list[str]], vars(build)["package_all_vsixes"])

PLATFORMS = ["linux-x64", "osx-arm64", "win32-x64"]


def stage(server_bin_dir: Path, platforms: list[str]) -> None:
    for platform in platforms:
        directory = server_bin_dir / platform
        directory.mkdir(parents=True, exist_ok=True)
        (directory / "cwtools-server").write_text(
            f"binary-{platform}", encoding="utf-8"
        )


def dirs_present(directory: Path) -> list[str]:
    if not directory.is_dir():
        return []
    return sorted(entry.name for entry in directory.iterdir() if entry.is_dir())


def has_binary(directory: Path, platform: str) -> bool:
    return (directory / platform / "cwtools-server").is_file()


def test_rejects_unknown_staged_platform(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    server_bin_dir = tmp_path / "server" / "cwtools-server"
    stage(server_bin_dir, ["linux-x64", "future-z", "future-a"])
    monkeypatch.setattr(build, "SERVER_BIN_DIR", server_bin_dir)

    with pytest.raises(
        RuntimeError,
        match=r"unknown staged server platform\(s\): future-a, future-z",
    ):
        staged_platforms()


def test_staged_platforms_returns_empty_for_flat_binary_layout(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    server_bin_dir = tmp_path / "server" / "cwtools-server"
    server_bin_dir.mkdir(parents=True)
    (server_bin_dir / "cwtools-server").write_text("flat", encoding="utf-8")
    monkeypatch.setattr(build, "SERVER_BIN_DIR", server_bin_dir)

    assert staged_platforms() == []


def test_staged_platforms_returns_sorted_recognized_platform_layout(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    server_bin_dir = tmp_path / "server" / "cwtools-server"
    stage(server_bin_dir, ["win-x64", "osx-arm64", "linux-x64"])
    monkeypatch.setattr(build, "SERVER_BIN_DIR", server_bin_dir)

    assert staged_platforms() == ["linux-x64", "osx-arm64", "win-x64"]


def test_package_all_vsixes_uses_single_package_for_flat_layout(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    server_bin_dir = tmp_path / "server" / "cwtools-server"
    server_bin_dir.mkdir(parents=True)
    flat = server_bin_dir / "cwtools-server"
    flat.write_text("flat", encoding="utf-8")
    calls: list[str | None] = []

    def package_one(target: str | None = None) -> list[str]:
        calls.append(target)
        return ["universal.vsix"]

    monkeypatch.setattr(build, "SERVER_BIN_DIR", server_bin_dir)
    monkeypatch.setattr(build, "package_vsix", package_one)

    assert package_all_vsixes() == ["universal.vsix"]
    assert calls == [None]
    assert flat.read_text(encoding="utf-8") == "flat"


def test_package_all_vsixes_selects_each_platform_and_universal_package(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    server_bin_dir = tmp_path / "server" / "cwtools-server"
    platforms = ["win-x64", "osx-arm64", "linux-x64"]
    stage(server_bin_dir, platforms)
    monkeypatch.setattr(build, "SERVER_BIN_DIR", server_bin_dir)
    monkeypatch.setattr(build, "ARTIFACTS_ROOT", tmp_path / "artifacts")
    calls: list[str | None] = []

    def package_one(target: str | None = None) -> list[str]:
        calls.append(target)
        return [target or "universal"]

    monkeypatch.setattr(build, "package_vsix", package_one)

    assert package_all_vsixes() == [
        "linux-x64",
        "darwin-arm64",
        "win32-x64",
        "universal",
    ]
    assert calls == ["linux-x64", "darwin-arm64", "win32-x64", None]
    assert dirs_present(server_bin_dir) == ["linux-x64", "osx-arm64", "win-x64"]


def test_rejects_flat_binary_without_changing_staged_tree(
    staged: tuple[Path, Path],
) -> None:
    server_bin_dir, holding = staged
    flat = server_bin_dir / "cwtools-server"
    flat.write_text("quick-build", encoding="utf-8")
    seen: list[str | None] = []

    def package_one(platform: str | None) -> list[str]:
        seen.append(platform)
        return [platform or "universal"]

    with pytest.raises(RuntimeError, match="flat server binaries: cwtools-server"):
        run_platform_packaging(server_bin_dir, holding, PLATFORMS, package_one)

    assert dirs_present(server_bin_dir) == PLATFORMS
    assert all(has_binary(server_bin_dir, platform) for platform in PLATFORMS)
    assert flat.read_text(encoding="utf-8") == "quick-build"
    assert not holding.exists()
    assert not seen


@pytest.fixture(name="staged")
def staged_fixture(tmp_path: Path) -> tuple[Path, Path]:
    server_bin_dir = tmp_path / "server" / "cwtools-server"
    stage(server_bin_dir, PLATFORMS)
    return server_bin_dir, tmp_path / "temp" / "server-staging"


@pytest.mark.parametrize("pre_release", [False, True])
def test_package_marks_prerelease_vsixes(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pre_release: bool
) -> None:
    commands: list[tuple[str, list[str], Path | None]] = []

    def run(
        cmd: str, args: list[str], *, cwd: Path | None = None, **_kwargs: object
    ) -> None:
        assert cwd is not None
        (cwd / "extension.vsix").write_text("vsix", encoding="utf-8")
        commands.append((cmd, args, cwd))

    extension_root = tmp_path / "extension"
    monkeypatch.setattr(build, "EXTENSION_DIST_ROOT", extension_root)
    monkeypatch.setattr(build, "VSIX_ROOT", tmp_path / "vsix")
    monkeypatch.setattr(build, "resolve_version", lambda: {"preRelease": pre_release})
    monkeypatch.setattr(build, "run", run)
    extension_root.mkdir()

    assert package_vsix("linux-x64") == [str(tmp_path / "vsix" / "extension.vsix")]
    args = ["--no-install", "vsce", "package", "--no-dependencies"]
    if pre_release:
        args.append("--pre-release")
    args.extend(["--target", "linux-x64"])
    assert commands == [("npx", args, extension_root)]


def test_package_raises_when_vsce_produces_no_output(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    extension_root = tmp_path / "extension"
    monkeypatch.setattr(build, "EXTENSION_DIST_ROOT", extension_root)
    monkeypatch.setattr(build, "VSIX_ROOT", tmp_path / "vsix")
    monkeypatch.setattr(build, "resolve_version", lambda: {"preRelease": False})
    monkeypatch.setattr(build, "run", lambda *_args, **_kwargs: None)
    extension_root.mkdir()

    with pytest.raises(RuntimeError, match=r"vsce produced no \.vsix file"):
        package_vsix(None)


def test_each_per_platform_pass_sees_only_its_own_dir(
    staged: tuple[Path, Path],
) -> None:
    server_bin_dir, holding = staged
    seen: list[tuple[str | None, list[str]]] = []

    def package_one(platform: str | None) -> list[str]:
        seen.append((platform, dirs_present(server_bin_dir)))
        return [platform or "universal"]

    run_platform_packaging(server_bin_dir, holding, PLATFORMS, package_one)

    per_platform = [item for item in seen if item[0] is not None]
    assert len(per_platform) == len(PLATFORMS)
    for platform, present in per_platform:
        assert present == [platform]


def test_restores_the_full_set_when_a_mid_platform_pass_throws(
    staged: tuple[Path, Path],
) -> None:
    server_bin_dir, holding = staged

    def package_one(platform: str | None) -> list[str]:
        if platform == "osx-arm64":
            raise RuntimeError("vsce boom")
        return [platform or "universal"]

    with pytest.raises(RuntimeError, match="vsce boom"):
        run_platform_packaging(server_bin_dir, holding, PLATFORMS, package_one)

    assert dirs_present(server_bin_dir) == PLATFORMS
    assert all(has_binary(server_bin_dir, platform) for platform in PLATFORMS)
    assert not holding.exists()


def test_leaves_the_full_set_when_the_universal_pass_throws(
    staged: tuple[Path, Path],
) -> None:
    server_bin_dir, holding = staged

    def package_one(platform: str | None) -> list[str]:
        if platform is None:
            raise RuntimeError("universal boom")
        return [platform]

    with pytest.raises(RuntimeError, match="universal boom"):
        run_platform_packaging(server_bin_dir, holding, PLATFORMS, package_one)

    assert dirs_present(server_bin_dir) == PLATFORMS
    assert all(has_binary(server_bin_dir, platform) for platform in PLATFORMS)
    assert not holding.exists()


@pytest.mark.parametrize("failing", [*PLATFORMS, None])
def test_restores_every_platform_when_any_stage_throws(
    staged: tuple[Path, Path], failing: str | None
) -> None:
    server_bin_dir, holding = staged

    def package_one(platform: str | None) -> list[str]:
        if platform == failing:
            raise RuntimeError("stage boom")
        return [platform or "universal"]

    with pytest.raises(RuntimeError, match="stage boom"):
        run_platform_packaging(server_bin_dir, holding, PLATFORMS, package_one)

    assert dirs_present(server_bin_dir) == PLATFORMS
    assert [
        (server_bin_dir / platform / "cwtools-server").read_text(encoding="utf-8")
        for platform in PLATFORMS
    ] == [f"binary-{platform}" for platform in PLATFORMS]
    assert not holding.exists()


def test_universal_pass_sees_every_platform(staged: tuple[Path, Path]) -> None:
    server_bin_dir, holding = staged
    seen: list[str] = []

    def package_one(platform: str | None) -> list[str]:
        if platform is None:
            seen.extend(dirs_present(server_bin_dir))
        return []

    run_platform_packaging(server_bin_dir, holding, PLATFORMS, package_one)

    assert seen == PLATFORMS


@pytest.mark.skipif(os.name == "nt", reason="POSIX permission bits")
def test_keeps_executable_bits_and_copies_no_bytes(
    staged: tuple[Path, Path], monkeypatch: pytest.MonkeyPatch
) -> None:
    server_bin_dir, holding = staged
    for platform in PLATFORMS:
        (server_bin_dir / platform / "cwtools-server").chmod(0o755)
    modes: list[int] = []

    def package_one(platform: str | None) -> list[str]:
        if platform is not None:
            binary = server_bin_dir / platform / "cwtools-server"
            modes.append(binary.stat().st_mode & 0o777)
        return []

    def no_copy(*_args: object, **_kwargs: object) -> None:
        raise AssertionError("packaging must move directories, not copy files")

    monkeypatch.setattr(shutil, "copy2", no_copy)

    run_platform_packaging(server_bin_dir, holding, PLATFORMS, package_one)

    assert modes == [0o755] * len(PLATFORMS)
    for platform in PLATFORMS:
        mode = (server_bin_dir / platform / "cwtools-server").stat().st_mode
        assert mode & 0o777 == 0o755


def test_deletes_the_holding_dir_on_full_success(staged: tuple[Path, Path]) -> None:
    server_bin_dir, holding = staged

    vsixes = run_platform_packaging(
        server_bin_dir, holding, PLATFORMS, lambda platform: [platform or "universal"]
    )

    assert vsixes == ["linux-x64", "osx-arm64", "win32-x64", "universal"]
    assert dirs_present(server_bin_dir) == PLATFORMS
    assert not holding.exists()


def test_restores_a_single_staged_set_on_mid_failure(tmp_path: Path) -> None:
    server_bin_dir = tmp_path / "server" / "cwtools-server"
    holding = tmp_path / "temp" / "server-staging"
    stage(server_bin_dir, ["linux-x64"])

    def package_one(_platform: str | None) -> list[str]:
        raise RuntimeError("vsce boom")

    with pytest.raises(RuntimeError, match="vsce boom"):
        run_platform_packaging(server_bin_dir, holding, ["linux-x64"], package_one)

    assert dirs_present(server_bin_dir) == ["linux-x64"]
    assert has_binary(server_bin_dir, "linux-x64")
    assert not holding.exists()
