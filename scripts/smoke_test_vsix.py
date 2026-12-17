#!/usr/bin/env python3

from __future__ import annotations

import argparse
import hashlib
import json
import platform as host_platform
import queue
import re
import struct
import subprocess
import sys
import tempfile
import threading
import time
import zipfile
from fnmatch import fnmatch
from pathlib import Path
from typing import BinaryIO

TARGET_TO_PLATFORM = {
    "win32-x64": "win-x64",
    "linux-x64": "linux-x64",
    "linux-arm64": "linux-arm64",
    "darwin-x64": "osx-x64",
    "darwin-arm64": "osx-arm64",
}
TARGET_RE = re.compile(r"^.*-((win32|linux|darwin|alpine)-[a-z0-9]+)-[0-9].*\.vsix$")
# Executable header (kind, machine type) each platform directory must carry.
EXPECTED_HEADERS = {
    "linux-x64": ("ELF", 0x3E),
    "linux-arm64": ("ELF", 0xB7),
    "osx-x64": ("Mach-O", 0x01000007),
    "osx-arm64": ("Mach-O", 0x0100000C),
    "win-x64": ("PE", 0x8664),
}
# (sys.platform, machine) pairs a runner can execute natively, lowercased.
NATIVE_PLATFORMS = {
    ("linux", "x86_64"): "linux-x64",
    ("linux", "aarch64"): "linux-arm64",
    ("darwin", "arm64"): "osx-arm64",
    ("win32", "amd64"): "win-x64",
}
# Built on the macOS arm64 runner for Intel, so no build job can execute them.
CROSS_BUILT = frozenset({"osx-x64"})
HANDSHAKE_TIMEOUT = 60.0
FORBIDDEN_GLOBS = (
    "extension/bin/client/test/**",
    "extension/out/**",
    "*.map",
)


def gh_error(message: str) -> None:
    print(f"::error::{message}")


def server_exe(platform: str) -> str:
    # Mirrors serverExe in extension/src/host/engine.ts.
    return "cwtools-server.exe" if platform == "win-x64" else "cwtools-server"


def server_binaries(root: Path) -> tuple[dict[str, list[Path]], list[str]]:
    server = root / "bin" / "server"
    flat_names = (server_exe("linux-x64"), server_exe("win-x64"))
    present: dict[str, list[Path]] = {}
    unexpected: list[str] = []
    # Sorted, so a platform directory is seen before the files inside it.
    for path in sorted(server.rglob("*")):
        match path.relative_to(server).parts:
            case ("cwtools-server", platform) if path.is_dir():
                present[platform] = [path / server_exe(platform)]
            case ("cwtools-server", name) if name in flat_names:
                present.setdefault("flat", []).append(path)
            case ("cwtools-server", platform, name) if name == server_exe(platform):
                pass
            case _ if path.is_file():
                unexpected.append(path.relative_to(root).as_posix())
    return present, unexpected


def read_header(stream: BinaryIO) -> tuple[str, int] | None:
    """Return (kind, machine type) of an ELF, Mach-O or PE file, else None."""
    head = stream.read(64)
    if head.startswith(b"\x7fELF\x02\x01") and len(head) == 64:
        kind, machine = struct.unpack_from("<HH", head, 16)
        if kind in (2, 3):  # ET_EXEC or ET_DYN (PIE)
            return "ELF", machine
    if head.startswith(b"\xcf\xfa\xed\xfe") and len(head) >= 32:
        cpu, _, kind = struct.unpack_from("<III", head, 4)
        if kind == 2:  # MH_EXECUTE
            return "Mach-O", cpu
    if head.startswith(b"MZ") and len(head) == 64:
        stream.seek(struct.unpack_from("<I", head, 0x3C)[0])
        pe = stream.read(24)
        if pe.startswith(b"PE\0\0") and len(pe) == 24:
            flags = struct.unpack_from("<H", pe, 22)[0]
            if flags & 0x0002 and not flags & 0x2000:  # executable, not a DLL
                return "PE", struct.unpack_from("<H", pe, 4)[0]
    return None


def checked_platform(binary: Path, platform: str) -> str:
    with binary.open("rb") as stream:
        found = read_header(stream)
    if platform == "flat":
        for name, header in EXPECTED_HEADERS.items():
            if header == found and binary.name == server_exe(name):
                return name
        raise ValueError(f"no supported executable header for {binary.name}")
    expected = EXPECTED_HEADERS.get(platform)
    if expected is None:
        raise ValueError(f"unknown server platform {platform}")
    if found != expected:
        seen = (
            "no known executable header"
            if found is None
            else f"{found[0]} {found[1]:#x}"
        )
        raise ValueError(
            f"{platform} needs {expected[0]} {expected[1]:#x}, found {seen}"
        )
    return platform


class LspError(RuntimeError):
    pass


def read_messages(stream: BinaryIO, messages: queue.Queue[object]) -> None:
    """Feed framed JSON-RPC messages to the queue; None marks the end."""
    try:
        while True:
            length = 0
            while (line := stream.readline()).strip():
                name, _, value = line.partition(b":")
                if name.lower() == b"content-length":
                    length = int(value)
            if not line or not length:
                break
            messages.put(json.loads(stream.read(length)))
    except ValueError:
        pass
    messages.put(None)


def lsp_handshake(binary: Path, timeout: float = HANDSHAKE_TIMEOUT) -> str | None:
    """Run initialize, shutdown and exit over stdio; return an error or None."""
    deadline = time.monotonic() + timeout
    messages: queue.Queue[object] = queue.Queue()

    def send(proc: subprocess.Popen[bytes], **message: object) -> None:
        body = json.dumps({"jsonrpc": "2.0", **message}).encode()
        assert proc.stdin is not None
        proc.stdin.write(b"Content-Length: %d\r\n\r\n%s" % (len(body), body))
        proc.stdin.flush()

    def response(method: str, request_id: int) -> dict[str, object]:
        while True:
            try:
                message = messages.get(timeout=max(deadline - time.monotonic(), 0))
            except queue.Empty:
                raise LspError(f"no {method} response within {timeout:g}s") from None
            if message is None:
                raise LspError(f"server closed stdout before the {method} response")
            if (
                isinstance(message, dict)
                and message.get("id") == request_id
                and "method" not in message
            ):
                if "result" not in message:
                    raise LspError(f"{method} failed: {message.get('error')}")
                return message

    with tempfile.TemporaryFile() as stderr:
        try:
            with subprocess.Popen(
                [binary.resolve()],
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=stderr,
                cwd=binary.parent,
            ) as proc:
                try:
                    assert proc.stdout is not None
                    threading.Thread(
                        target=read_messages, args=(proc.stdout, messages), daemon=True
                    ).start()
                    send(
                        proc,
                        id=1,
                        method="initialize",
                        params={"processId": None, "rootUri": None, "capabilities": {}},
                    )
                    result = response("initialize", 1)["result"]
                    if not isinstance(result, dict) or "capabilities" not in result:
                        raise LspError("initialize result has no capabilities")
                    send(proc, method="initialized", params={})
                    send(proc, id=2, method="shutdown")
                    response("shutdown", 2)
                    send(proc, method="exit")
                    # tokio's stdin reader holds the runtime open until EOF.
                    assert proc.stdin is not None
                    proc.stdin.close()
                    code = proc.wait(timeout=max(deadline - time.monotonic(), 0))
                    if code != 0:
                        raise LspError(f"exited with code {code} after exit")
                finally:
                    proc.kill()
        except (LspError, OSError, subprocess.TimeoutExpired) as error:
            stderr.seek(0)
            tail = stderr.read()[-500:].decode(errors="replace").strip()
            return f"LSP handshake failed: {error}" + (
                f" (stderr: {tail})" if tail else ""
            )
    return None


def native_platform() -> str | None:
    return NATIVE_PLATFORMS.get((sys.platform, host_platform.machine().lower()))


def require_file(root: Path, relative: object, vsix: Path) -> None:
    if not isinstance(relative, str) or not relative:
        gh_error(f"{vsix.name}: manifest contains an invalid package path")
        raise SystemExit(1)
    path = root / relative.removeprefix("./")
    if not path.is_file():
        gh_error(f"{vsix.name}: missing packaged file {relative}")
        raise SystemExit(1)


def check_forbidden_content(names: list[str], vsix: Path) -> None:
    forbidden = sorted(
        name
        for name in names
        if any(fnmatch(name, pattern) for pattern in FORBIDDEN_GLOBS)
    )
    if forbidden:
        carried = " ".join(forbidden)
        gh_error(f"{vsix.name}: forbidden package content [{carried}]")
        raise SystemExit(1)


def check_package(root: Path, vsix: Path, expected_version: str | None) -> None:
    package_json = root / "package.json"
    try:
        package = json.loads(package_json.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError):
        gh_error(f"{vsix.name}: extension package.json is not valid JSON")
        raise SystemExit(1) from None
    if not isinstance(package, dict):
        gh_error(f"{vsix.name}: extension package.json is not an object")
        raise SystemExit(1)
    if expected_version is not None and package.get("version") != expected_version:
        gh_error(
            f"{vsix.name}: manifest version {package.get('version')!r} "
            f"does not match expected {expected_version!r}"
        )
        raise SystemExit(1)

    require_file(root, package.get("main"), vsix)
    require_file(root, package.get("icon"), vsix)
    # vsce normalizes the root README and changelog names in the archive.
    for relative in [
        "bin/client/webview/graph.js",
        "bin/client/webview/graph.css",
        "bin/client/webview/site.css",
        "readme.md",
        "changelog.md",
        "LICENSE.md",
    ]:
        require_file(root, relative, vsix)

    l10n = package.get("l10n")
    l10n_dir = root / l10n.removeprefix("./") if isinstance(l10n, str) else None
    if l10n_dir is None or not any(l10n_dir.glob("bundle.l10n.*.json")):
        gh_error(f"{vsix.name}: missing l10n bundles")
        raise SystemExit(1)

    contributes = package.get("contributes")
    if not isinstance(contributes, dict):
        gh_error(f"{vsix.name}: manifest has no contributes object")
        raise SystemExit(1)
    for language in contributes.get("languages", []):
        if isinstance(language, dict) and "configuration" in language:
            require_file(root, language["configuration"], vsix)
    for key in ["grammars", "themes", "snippets"]:
        for entry in contributes.get(key, []):
            if isinstance(entry, dict):
                require_file(root, entry.get("path"), vsix)


def sha256(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def check_built_binary(
    binary: Path, platform: str, *, execute: bool, record: Path | None
) -> list[str]:
    """Check one built binary; on success write its sha256 to record."""
    try:
        checked_platform(binary, platform)
    except ValueError as error:
        return [str(error)]
    if execute:
        if platform != native_platform():
            return [f"cannot execute {platform} on this runner"]
        if problem := lsp_handshake(binary):
            return [problem]
    if record is not None:
        record.write_text(sha256(binary) + "\n", encoding="utf-8")
    return []


def load_tested(directory: Path) -> dict[str, str]:
    """Read the tested-<platform>/sha256 records the build jobs uploaded."""
    return {
        path.parent.name.removeprefix("tested-"): path.read_text(
            encoding="utf-8"
        ).strip()
        for path in directory.glob("tested-*/sha256")
    }


def hash_error(binary: Path, recorded: str | None) -> str | None:
    if recorded is None:
        return "no tested sha256 was recorded for its build job"
    if (actual := sha256(binary)) != recorded:
        return f"sha256 {actual} is not the tested {recorded}"
    return None


def check_binaries(
    present: dict[str, list[Path]],
    root: Path,
    *,
    execute: bool,
    tested: dict[str, str] | None = None,
) -> list[str]:
    """Check headers, tested hashes and, if asked, a native LSP handshake."""
    errors = []
    native = native_platform() if execute else None
    for key, binaries in present.items():
        for binary in binaries:
            relative = binary.relative_to(root).as_posix()
            if not binary.is_file():
                errors.append(f"missing server executable {relative}")
                continue
            if binary.stat().st_size == 0:
                errors.append(f"server executable {relative} is empty")
                continue
            try:
                platform = checked_platform(binary, key)
            except ValueError as error:
                errors.append(f"server executable {relative}: {error}")
                continue
            if (
                tested is not None
                and platform not in CROSS_BUILT
                and (problem := hash_error(binary, tested.get(platform)))
            ):
                errors.append(f"server executable {relative}: {problem}")
                continue
            if platform == native:
                # Extracted from this archive, so these are the packaged bytes.
                binary.chmod(0o755)
                if problem := lsp_handshake(binary):
                    errors.append(f"server executable {relative}: {problem}")
                else:
                    print(f"  {relative}: LSP handshake OK")
            else:
                print(f"  {relative}: format only ({platform} header OK)")
    return errors


def check_vsix(
    vsix: Path,
    expected_version: str | None,
    *,
    execute: bool = False,
    tested: dict[str, str] | None = None,
) -> tuple[str | None, set[str]]:
    print(f"Checking {vsix.name} ...")
    with tempfile.TemporaryDirectory() as tmp:
        workdir = Path(tmp)
        with zipfile.ZipFile(vsix) as zf:
            check_forbidden_content(zf.namelist(), vsix)
            zf.extractall(workdir)
        root = workdir / "extension"
        check_package(root, vsix, expected_version)

        present, unexpected = server_binaries(root)
        errors = []
        if not present:
            errors.append("no server binaries at all")
        if unexpected:
            errors.append(f"unexpected server files [{' '.join(unexpected)}]")
        errors.extend(check_binaries(present, root, execute=execute, tested=tested))
        for error in errors:
            gh_error(f"{vsix.name}: {error}")
        if errors:
            raise SystemExit(1)

        match = TARGET_RE.match(vsix.name)
        target = match.group(1) if match else ""
        platform = TARGET_TO_PLATFORM.get(target, "")
        names = set(present)
        if platform:
            if names != {platform}:
                carried = " ".join(sorted(names))
                gh_error(
                    f"{vsix.name}: targets {target} but carries [{carried}] "
                    f"instead of just {platform}"
                )
                raise SystemExit(1)
            print(f"  {target}: {platform} only, OK")
            return platform, names
        # engine.ts resolves the flat layout first for single-platform builds.
        if "flat" in names and names != {"flat"}:
            gh_error(f"{vsix.name}: universal vsix carries a flat server binary")
            raise SystemExit(1)
        carried = " ".join(sorted(names))
        print(f"  universal: [{carried}] OK")
        return None, names


def main(argv: list[str] | None = None) -> int:
    argv = sys.argv[1:] if argv is None else argv
    parser = argparse.ArgumentParser(
        description="Smoke-test VSIX archives and their packaged extension files"
    )
    parser.add_argument("vsix_dir", type=Path, nargs="?")
    parser.add_argument("expected_platforms", nargs="*")
    parser.add_argument("--expected-version")
    parser.add_argument(
        "--execute",
        action="store_true",
        help="run an LSP handshake on binaries this runner can execute",
    )
    parser.add_argument(
        "--tested",
        type=Path,
        metavar="DIR",
        help="require each natively built binary to match its build job's record",
    )
    parser.add_argument(
        "--binary", type=Path, help="test one built binary instead of VSIX files"
    )
    parser.add_argument("--platform", choices=sorted(EXPECTED_HEADERS))
    parser.add_argument("--record", type=Path, help="write the tested sha256 here")
    # Python 3.12.3's parse_args rejects platforms that follow an option.
    args = parser.parse_intermixed_args(argv)

    if args.binary is not None:
        if args.platform is None:
            parser.error("--binary needs --platform")
        if args.record is not None and not args.execute:
            parser.error("--record needs --execute")
        errors = check_built_binary(
            args.binary, args.platform, execute=args.execute, record=args.record
        )
        for error in errors:
            gh_error(f"{args.binary}: {error}")
        return 1 if errors else 0
    if args.vsix_dir is None:
        parser.error("vsix_dir is required without --binary")
    vsix_dir = args.vsix_dir
    tested = None if args.tested is None else load_tested(args.tested)
    expected = args.expected_platforms
    vsixes = sorted(vsix_dir.glob("*.vsix"))
    if not vsixes:
        gh_error(f"No .vsix file found in {vsix_dir}")
        return 1

    universal: set[str] | None = None
    targeted: set[str] = set()
    for vsix in vsixes:
        platform, names = check_vsix(
            vsix, args.expected_version, execute=args.execute, tested=tested
        )
        if platform is None:
            universal = names
        else:
            targeted.add(platform)

    if universal is None:
        gh_error("no universal fallback vsix was packaged")
        return 1

    missing = targeted - universal
    for platform in sorted(missing):
        gh_error(f"universal vsix is missing {platform}, which has its own package")
        return 1

    packaged = universal | targeted
    missing_expected = [platform for platform in expected if platform not in packaged]
    for platform in missing_expected:
        gh_error(f"expected platform {platform} was not packaged")
    if missing_expected:
        return 1

    print(f"Smoke test passed ({len(vsixes)} vsix)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
