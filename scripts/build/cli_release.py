"""Package a tested CLI on its build runner and verify the set before release."""

from __future__ import annotations

import argparse
import hashlib
import tarfile
from pathlib import Path
from zipfile import ZIP_DEFLATED, ZipFile

from paths import ARTIFACTS_ROOT, REPO_ROOT

ARCHIVES = {
    "linux-x64": "cwtools-linux-x64.tar.gz",
    "linux-arm64": "cwtools-linux-arm64.tar.gz",
    "osx-x64": "cwtools-macos-x64.tar.gz",
    "osx-arm64": "cwtools-macos-arm64.tar.gz",
    "win-x64": "cwtools-windows-x64.zip",
}


def checksum(archive: Path) -> str:
    with archive.open("rb") as stream:
        digest = hashlib.file_digest(stream, "sha256").hexdigest()
    return f"{digest}  {archive.name}\n"


def package(platform: str, binary: Path, directory: Path) -> None:
    directory.mkdir(parents=True, exist_ok=True)
    archive = directory / ARCHIVES[platform]
    license_file = REPO_ROOT / "LICENSE.md"
    if platform == "win-x64":
        with ZipFile(archive, "w", compression=ZIP_DEFLATED) as zipped:
            zipped.write(binary, "cwtools.exe")
            zipped.write(license_file, license_file.name)
    else:
        with tarfile.open(archive, "w:gz") as tar:
            executable = tar.gettarinfo(str(binary), "cwtools")
            executable.mode = 0o755
            with binary.open("rb") as stream:
                tar.addfile(executable, stream)
            tar.add(license_file, license_file.name)
    (directory / f"{archive.name}.sha256").write_bytes(checksum(archive).encode())


def verified_assets(directory: Path) -> list[str]:
    archives = [directory / name for name in sorted(ARCHIVES.values())]
    lines = []
    for archive in archives:
        recorded = directory / f"{archive.name}.sha256"
        line = checksum(archive)
        if recorded.read_bytes() != line.encode():
            raise RuntimeError(f"CLI checksum mismatch: {archive.name}")
        lines.append(line)
    manifest = directory / "SHA256SUMS"
    manifest.write_bytes("".join(lines).encode())
    return [str(path) for path in (*archives, manifest)]


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("platform", choices=ARCHIVES)
    parser.add_argument("binary", type=Path)
    args = parser.parse_args()
    package(args.platform, args.binary, ARTIFACTS_ROOT / "cli")
