from __future__ import annotations

import hashlib
import json
import stat
import struct
import sys
import zipfile
from pathlib import Path
from types import ModuleType

import pytest

PACKAGE = {
    "main": "./bin/client/extension/extension.js",
    "icon": "media/icon.png",
    "l10n": "./l10n",
    "contributes": {
        "languages": [],
        "grammars": [],
        "themes": [],
        "snippets": [],
    },
}


def elf(machine: int) -> bytes:
    ident = b"\x7fELF\x02\x01\x01".ljust(16, b"\0")
    return (ident + struct.pack("<HH", 3, machine)).ljust(64, b"\0")


def macho(cpu: int, file_type: int = 2) -> bytes:
    return struct.pack("<8I", 0xFEEDFACF, cpu, 0, file_type, 0, 0, 0, 0)


def pe(machine: int) -> bytes:
    offset = struct.pack("<I", 0x40)
    coff = struct.pack("<HHIIIHH", machine, 1, 0, 0, 0, 0, 2)
    return b"MZ".ljust(0x3C, b"\0") + offset + b"PE\0\0" + coff


LINUX_X64 = elf(0x3E)
WIN_X64 = pe(0x8664)
FAKE_BINARIES = {
    "linux-x64": LINUX_X64,
    "linux-arm64": elf(0xB7),
    "osx-x64": macho(0x01000007),
    "osx-arm64": macho(0x0100000C),
    "win-x64": WIN_X64,
}

CONTENTS = [
    "bin/client/extension/extension.js",
    "bin/client/webview/graph.js",
    "bin/client/webview/graph.css",
    "bin/client/webview/site.css",
    "media/icon.png",
    "l10n/bundle.l10n.test.json",
    "readme.md",
    "changelog.md",
    "LICENSE.md",
]


def write_vsix(
    path: Path,
    platforms: list[str],
    *,
    include_entrypoint: bool = True,
    include_graph_css: bool = True,
    include_flat: bool = False,
    server_files: dict[str, str | bytes] | None = None,
    forbidden_paths: list[str] | None = None,
    version: str = "1.0.0",
) -> None:
    package = {**PACKAGE, "version": version}
    with zipfile.ZipFile(path, "w") as archive:
        archive.writestr("extension/package.json", json.dumps(package))
        if include_flat:
            archive.writestr(
                "extension/bin/server/cwtools-server/cwtools-server", LINUX_X64
            )
        for relative in CONTENTS:
            if relative.endswith("extension.js") and not include_entrypoint:
                continue
            if relative.endswith("graph.css") and not include_graph_css:
                continue
            archive.writestr(f"extension/{relative}", "x\n")
        for platform in platforms:
            exe = "cwtools-server.exe" if platform == "win-x64" else "cwtools-server"
            archive.writestr(
                f"extension/bin/server/cwtools-server/{platform}/{exe}",
                FAKE_BINARIES[platform],
            )
        for relative, content in (server_files or {}).items():
            archive.writestr(f"extension/bin/server/cwtools-server/{relative}", content)
        for relative in forbidden_paths or []:
            archive.writestr(f"extension/{relative}", "forbidden\n")


def test_accepts_targeted_and_universal_vsixes(
    smoke_test_vsix: ModuleType, tmp_path: Path
) -> None:
    targets = {
        "linux-x64": "linux-x64",
        "linux-arm64": "linux-arm64",
        "win32-x64": "win-x64",
        "darwin-x64": "osx-x64",
        "darwin-arm64": "osx-arm64",
    }
    for target, platform in targets.items():
        write_vsix(tmp_path / f"ext-{target}-1.0.0.vsix", [platform])
    write_vsix(tmp_path / "ext-1.0.0.vsix", list(targets.values()))

    assert smoke_test_vsix.main([str(tmp_path), *targets.values()]) == 0
    # The argument order publish.yml uses.
    assert (
        smoke_test_vsix.main(
            [str(tmp_path), "--expected-version", "1.0.0", *targets.values()]
        )
        == 0
    )


def test_checks_each_manifest_version_against_the_expected_version(
    smoke_test_vsix: ModuleType, tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    write_vsix(tmp_path / "ext-1.0.0.vsix", [], include_flat=True)

    assert smoke_test_vsix.main([str(tmp_path), "--expected-version", "1.0.0"]) == 0

    with pytest.raises(SystemExit) as caught:
        smoke_test_vsix.main([str(tmp_path), "--expected-version", "2.0.0"])
    assert caught.value.code == 1
    assert (
        "::error::ext-1.0.0.vsix: manifest version '1.0.0' does not match "
        "expected '2.0.0'\n"
    ) in capsys.readouterr().out


def test_accepts_a_lone_universal_vsix_with_only_a_flat_binary(
    smoke_test_vsix: ModuleType, tmp_path: Path
) -> None:
    write_vsix(tmp_path / "ext-1.0.0.vsix", [], include_flat=True)

    assert smoke_test_vsix.main([str(tmp_path)]) == 0


@pytest.mark.parametrize("platform", ["linux-arm64", "osx-x64", "osx-arm64"])
def test_flat_unix_platform_comes_from_the_header(
    smoke_test_vsix: ModuleType, tmp_path: Path, platform: str
) -> None:
    write_vsix(
        tmp_path / "ext-1.0.0.vsix",
        [],
        server_files={"cwtools-server": FAKE_BINARIES[platform]},
    )
    assert smoke_test_vsix.main([str(tmp_path)]) == 0


def test_accepts_a_flat_windows_binary(
    smoke_test_vsix: ModuleType, tmp_path: Path
) -> None:
    write_vsix(
        tmp_path / "ext-1.0.0.vsix",
        [],
        server_files={"cwtools-server.exe": WIN_X64},
    )

    assert smoke_test_vsix.main([str(tmp_path)]) == 0


@pytest.mark.parametrize(
    ("name", "platforms", "include_flat", "stray"),
    [
        pytest.param(
            "ext-1.0.0.vsix",
            [],
            True,
            "bin/server/cwtools-server/cwtools-server.pdb",
            id="flat-only-universal",
        ),
        pytest.param(
            "ext-linux-x64-1.0.0.vsix",
            ["linux-x64"],
            False,
            "bin/server/cwtools-server/cwtools-server.pdb",
            id="flat-file-in-a-targeted-vsix",
        ),
        pytest.param(
            "ext-win32-x64-1.0.0.vsix",
            ["win-x64"],
            False,
            "bin/server/cwtools-server/win-x64/cwtools_server.pdb",
            id="platform-directory",
        ),
        pytest.param(
            "ext-1.0.0.vsix",
            ["linux-x64"],
            False,
            "bin/server/cwtools-server/linux-x64/debug/cwtools-server",
            id="below-a-platform-directory",
        ),
        pytest.param(
            "ext-1.0.0.vsix",
            ["linux-x64"],
            False,
            "bin/server/notes.txt",
            id="beside-the-server-directory",
        ),
    ],
)
def test_rejects_an_unexpected_server_file(
    smoke_test_vsix: ModuleType,
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
    *,
    name: str,
    platforms: list[str],
    include_flat: bool,
    stray: str,
) -> None:
    write_vsix(
        tmp_path / name,
        platforms,
        include_flat=include_flat,
        forbidden_paths=[stray],
    )

    with pytest.raises(SystemExit) as caught:
        smoke_test_vsix.main([str(tmp_path)])
    assert caught.value.code == 1
    assert (
        f"::error::{name}: unexpected server files [{stray}]\n"
        in capsys.readouterr().out
    )


def test_reports_an_unexpected_file_and_an_empty_executable_together(
    smoke_test_vsix: ModuleType,
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
) -> None:
    write_vsix(
        tmp_path / "ext-1.0.0.vsix",
        [],
        server_files={"cwtools-server": "", "cwtools-server.pdb": "debug symbols\n"},
    )

    with pytest.raises(SystemExit) as caught:
        smoke_test_vsix.main([str(tmp_path)])
    assert caught.value.code == 1
    output = capsys.readouterr().out
    assert (
        "::error::ext-1.0.0.vsix: unexpected server files "
        "[bin/server/cwtools-server/cwtools-server.pdb]\n"
    ) in output
    assert (
        "::error::ext-1.0.0.vsix: server executable "
        "bin/server/cwtools-server/cwtools-server is empty\n"
    ) in output


@pytest.mark.parametrize("empty_name", [None, "cwtools-server", "cwtools-server.exe"])
def test_checks_both_flat_executables(
    smoke_test_vsix: ModuleType,
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
    empty_name: str | None,
) -> None:
    files: dict[str, str | bytes] = {
        "cwtools-server": LINUX_X64,
        "cwtools-server.exe": WIN_X64,
    }
    if empty_name is not None:
        files[empty_name] = ""
    write_vsix(tmp_path / "ext-1.0.0.vsix", [], server_files=files)

    if empty_name is None:
        assert smoke_test_vsix.main([str(tmp_path)]) == 0
    else:
        with pytest.raises(SystemExit) as caught:
            smoke_test_vsix.main([str(tmp_path)])
        assert caught.value.code == 1
        assert (
            "::error::ext-1.0.0.vsix: server executable "
            f"bin/server/cwtools-server/{empty_name} is empty\n"
        ) in capsys.readouterr().out


@pytest.mark.parametrize(
    ("server_files", "message"),
    [
        pytest.param(
            {"linux-x64/README.txt": "readme\n"},
            "missing server executable "
            "bin/server/cwtools-server/linux-x64/cwtools-server",
            id="readme-only-platform-directory",
        ),
        pytest.param(
            {"linux-x64/cwtools-server": ""},
            "server executable "
            "bin/server/cwtools-server/linux-x64/cwtools-server is empty",
            id="empty-executable",
        ),
        pytest.param(
            {"win-x64/cwtools-server.exe": ""},
            "server executable "
            "bin/server/cwtools-server/win-x64/cwtools-server.exe is empty",
            id="empty-windows-executable",
        ),
        pytest.param(
            {"linux-x64/cwtools-server": LINUX_X64, "win-x64/cwtools-server": WIN_X64},
            "missing server executable "
            "bin/server/cwtools-server/win-x64/cwtools-server.exe",
            id="windows-executable-without-exe-suffix",
        ),
        pytest.param(
            {"linux-x64/cwtools-server.exe": LINUX_X64},
            "missing server executable "
            "bin/server/cwtools-server/linux-x64/cwtools-server",
            id="posix-executable-with-exe-suffix",
        ),
        pytest.param(
            {"cwtools-server": ""},
            "server executable bin/server/cwtools-server/cwtools-server is empty",
            id="empty-flat-executable",
        ),
        pytest.param(
            {"cwtools-server.exe": ""},
            "server executable bin/server/cwtools-server/cwtools-server.exe is empty",
            id="empty-flat-windows-executable",
        ),
        pytest.param(
            {"README.txt": "readme\n"},
            "no server binaries at all",
            id="readme-only-flat-directory",
        ),
    ],
)
def test_rejects_a_server_directory_without_its_executable(
    smoke_test_vsix: ModuleType,
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
    server_files: dict[str, str | bytes],
    message: str,
) -> None:
    write_vsix(tmp_path / "ext-1.0.0.vsix", [], server_files=server_files)

    with pytest.raises(SystemExit) as caught:
        smoke_test_vsix.main([str(tmp_path)])
    assert caught.value.code == 1
    assert f"::error::ext-1.0.0.vsix: {message}\n" in capsys.readouterr().out


def test_rejects_a_flat_universal_alongside_targeted(
    smoke_test_vsix: ModuleType, tmp_path: Path
) -> None:
    write_vsix(tmp_path / "ext-1.0.0.vsix", [], include_flat=True)
    write_vsix(tmp_path / "ext-linux-x64-1.0.0.vsix", ["linux-x64"])

    assert smoke_test_vsix.main([str(tmp_path)]) == 1


def test_rejects_targeted_only_vsixes(
    smoke_test_vsix: ModuleType, tmp_path: Path
) -> None:
    write_vsix(tmp_path / "ext-linux-x64-1.0.0.vsix", ["linux-x64"])

    assert smoke_test_vsix.main([str(tmp_path), "linux-x64"]) == 1


def test_rejects_a_missing_generated_graph_stylesheet(
    smoke_test_vsix: ModuleType, tmp_path: Path
) -> None:
    write_vsix(tmp_path / "ext-1.0.0.vsix", ["linux-x64"], include_graph_css=False)

    with pytest.raises(SystemExit) as caught:
        smoke_test_vsix.main([str(tmp_path)])
    assert caught.value.code == 1


def test_rejects_a_flat_binary_in_a_universal_vsix(
    smoke_test_vsix: ModuleType, tmp_path: Path
) -> None:
    write_vsix(
        tmp_path / "ext-1.0.0.vsix",
        ["linux-x64", "win-x64"],
        include_flat=True,
    )

    with pytest.raises(SystemExit) as caught:
        smoke_test_vsix.main([str(tmp_path)])
    assert caught.value.code == 1


def test_rejects_a_missing_entrypoint(
    smoke_test_vsix: ModuleType, tmp_path: Path
) -> None:
    write_vsix(tmp_path / "ext-1.0.0.vsix", ["linux-x64"], include_entrypoint=False)

    with pytest.raises(SystemExit) as caught:
        smoke_test_vsix.main([str(tmp_path)])
    assert caught.value.code == 1


def test_rejects_a_binary_for_the_wrong_platform(
    smoke_test_vsix: ModuleType, tmp_path: Path
) -> None:
    write_vsix(tmp_path / "ext-linux-x64-1.0.0.vsix", ["win-x64"])

    with pytest.raises(SystemExit) as caught:
        smoke_test_vsix.main([str(tmp_path)])
    assert caught.value.code == 1


@pytest.mark.parametrize(
    "forbidden_path",
    [
        "bin/client/test/workspaces/stellaris/common/example.txt",
        "out/extension.js",
        "bin/client/extension/extension.js.map",
    ],
)
def test_rejects_forbidden_package_content(
    smoke_test_vsix: ModuleType, tmp_path: Path, forbidden_path: str
) -> None:
    write_vsix(
        tmp_path / "ext-1.0.0.vsix",
        ["linux-x64"],
        forbidden_paths=[forbidden_path],
    )

    with pytest.raises(SystemExit) as caught:
        smoke_test_vsix.main([str(tmp_path)])
    assert caught.value.code == 1


def test_reports_all_missing_expected_platforms(
    smoke_test_vsix: ModuleType, tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    write_vsix(tmp_path / "ext-1.0.0.vsix", ["linux-x64"])

    assert smoke_test_vsix.main([str(tmp_path), "win-x64", "osx-arm64"]) == 1

    output = capsys.readouterr().out
    assert "expected platform win-x64 was not packaged" in output
    assert "expected platform osx-arm64 was not packaged" in output


@pytest.mark.parametrize(
    ("server_file", "content", "message"),
    [
        pytest.param(
            "linux-x64/cwtools-server",
            FAKE_BINARIES["linux-arm64"],
            "linux-x64 needs ELF 0x3e, found ELF 0xb7",
            id="arm64-elf-in-the-x64-directory",
        ),
        pytest.param(
            "linux-arm64/cwtools-server",
            LINUX_X64,
            "linux-arm64 needs ELF 0xb7, found ELF 0x3e",
            id="x64-elf-in-the-arm64-directory",
        ),
        pytest.param(
            "linux-x64/cwtools-server",
            WIN_X64,
            "linux-x64 needs ELF 0x3e, found PE 0x8664",
            id="pe-in-a-linux-directory",
        ),
        pytest.param(
            "win-x64/cwtools-server.exe",
            LINUX_X64,
            "win-x64 needs PE 0x8664, found ELF 0x3e",
            id="elf-in-the-windows-directory",
        ),
        pytest.param(
            "osx-x64/cwtools-server",
            FAKE_BINARIES["osx-arm64"],
            "osx-x64 needs Mach-O 0x1000007, found Mach-O 0x100000c",
            id="arm64-in-the-intel-mac-directory",
        ),
        pytest.param(
            "osx-arm64/cwtools-server",
            LINUX_X64,
            "osx-arm64 needs Mach-O 0x100000c, found ELF 0x3e",
            id="elf-in-a-mac-directory",
        ),
        *[
            pytest.param(
                "osx-x64/cwtools-server",
                content,
                "osx-x64 needs Mach-O 0x1000007, found no known executable header",
                id=name,
            )
            for name, content in [
                ("magic-only", FAKE_BINARIES["osx-x64"][:4]),
                ("cpu-only", FAKE_BINARIES["osx-x64"][:8]),
                ("truncated-mach-header", FAKE_BINARIES["osx-x64"][:31]),
                ("mach-dylib", macho(0x01000007, 6)),
            ]
        ],
        pytest.param(
            "other/cwtools-server",
            LINUX_X64,
            "unknown server platform other",
            id="unknown-platform",
        ),
        pytest.param(
            "linux-x64/cwtools-server",
            b"#!/bin/sh\nexit 0\n",
            "linux-x64 needs ELF 0x3e, found no known executable header",
            id="shell-script",
        ),
        pytest.param(
            "linux-x64/cwtools-server",
            LINUX_X64[:10],
            "linux-x64 needs ELF 0x3e, found no known executable header",
            id="truncated-elf",
        ),
        pytest.param(
            "win-x64/cwtools-server.exe",
            b"MZ" + bytes(62),
            "win-x64 needs PE 0x8664, found no known executable header",
            id="pe-without-a-pe-signature",
        ),
        pytest.param(
            "win-x64/cwtools-server.exe",
            b"MZ".ljust(0x3C, b"\0") + struct.pack("<I", 0x7FFFFFFF),
            "win-x64 needs PE 0x8664, found no known executable header",
            id="pe-header-offset-past-the-end",
        ),
    ],
)
def test_rejects_a_binary_that_does_not_match_its_platform(
    smoke_test_vsix: ModuleType,
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
    *,
    server_file: str,
    content: bytes,
    message: str,
) -> None:
    write_vsix(tmp_path / "ext-1.0.0.vsix", [], server_files={server_file: content})

    with pytest.raises(SystemExit) as caught:
        smoke_test_vsix.main([str(tmp_path)])
    assert caught.value.code == 1
    assert (
        f"::error::ext-1.0.0.vsix: server executable "
        f"bin/server/cwtools-server/{server_file}: {message}\n"
    ) in capsys.readouterr().out


def test_rejects_a_flat_binary_of_the_wrong_kind(
    smoke_test_vsix: ModuleType, tmp_path: Path
) -> None:
    write_vsix(
        tmp_path / "ext-1.0.0.vsix", [], server_files={"cwtools-server.exe": LINUX_X64}
    )

    with pytest.raises(SystemExit) as caught:
        smoke_test_vsix.main([str(tmp_path)])
    assert caught.value.code == 1


def test_executes_only_the_native_platform_when_asked(
    smoke_test_vsix: ModuleType,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    platforms = list(FAKE_BINARIES)
    write_vsix(tmp_path / "ext-1.0.0.vsix", platforms)
    executed: list[str] = []

    def handshake(binary: Path) -> None:
        executed.append(binary.parent.name)
        # Windows has no execute bit for chmod to set.
        assert sys.platform == "win32" or binary.stat().st_mode & stat.S_IXUSR

    monkeypatch.setattr(smoke_test_vsix, "native_platform", lambda: "linux-x64")
    monkeypatch.setattr(smoke_test_vsix, "lsp_handshake", handshake)

    assert smoke_test_vsix.main([str(tmp_path), "--execute"]) == 0
    assert executed == ["linux-x64"]
    assert "linux-x64/cwtools-server: LSP handshake OK" in capsys.readouterr().out

    executed.clear()
    assert smoke_test_vsix.main([str(tmp_path)]) == 0
    assert not executed


def test_a_failed_handshake_fails_the_vsix(
    smoke_test_vsix: ModuleType,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    write_vsix(tmp_path / "ext-1.0.0.vsix", ["linux-x64"])
    monkeypatch.setattr(smoke_test_vsix, "native_platform", lambda: "linux-x64")
    monkeypatch.setattr(smoke_test_vsix, "lsp_handshake", lambda _binary: "boom")

    with pytest.raises(SystemExit) as caught:
        smoke_test_vsix.main([str(tmp_path), "--execute"])
    assert caught.value.code == 1
    assert (
        "::error::ext-1.0.0.vsix: server executable "
        "bin/server/cwtools-server/linux-x64/cwtools-server: boom\n"
    ) in capsys.readouterr().out


FAKE_SERVER = """\
#!{python}
import json, sys, time

def read():
    length = 0
    while (line := sys.stdin.buffer.readline()).strip():
        if line.lower().startswith(b"content-length:"):
            length = int(line.split(b":")[1])
    return json.loads(sys.stdin.buffer.read(length)) if length else None

def send(**message):
    body = json.dumps({{"jsonrpc": "2.0", **message}}).encode()
    sys.stdout.buffer.write(b"Content-Length: %d\\r\\n\\r\\n%s" % (len(body), body))
    sys.stdout.buffer.flush()

mode = {mode!r}
while (message := read()) is not None:
    method = message.get("method")
    if mode == "silent":
        time.sleep(30)
    if method == "initialize":
        caps = {{}} if mode == "bare" else {{"capabilities": {{}}}}
        send(id=message["id"], result=caps)
    elif method == "shutdown":
        send(id=message["id"], result=None)
    elif method == "exit":
        sys.exit(1 if mode == "bad-exit" else 0)
"""


@pytest.mark.skipif(sys.platform == "win32", reason="the fake server is a script")
@pytest.mark.parametrize(
    ("mode", "message"),
    [
        pytest.param("ok", None, id="clean-exchange"),
        pytest.param("silent", "no initialize response within 1s", id="timeout"),
        pytest.param("bare", "initialize result has no capabilities", id="bare-result"),
        pytest.param("bad-exit", "exited with code 1 after exit", id="bad-exit"),
        pytest.param("crash", "LSP handshake failed", id="crash"),
    ],
)
def test_lsp_handshake(
    smoke_test_vsix: ModuleType, tmp_path: Path, mode: str, message: str | None
) -> None:
    server = tmp_path / "server"
    server.write_text(FAKE_SERVER.format(python=sys.executable, mode=mode))
    if mode == "crash":
        server.write_text(f"#!{sys.executable}\nimport sys\nsys.exit(3)\n")
    server.chmod(0o755)

    error = smoke_test_vsix.lsp_handshake(server, timeout=1)

    if message is None:
        assert error is None
    else:
        assert error is not None
        assert message in error


@pytest.mark.skipif(sys.platform == "win32", reason="the fake server is a script")
def test_lsp_handshake_accepts_a_relative_path(
    smoke_test_vsix: ModuleType, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    server = tmp_path / "server"
    server.write_text(FAKE_SERVER.format(python=sys.executable, mode="ok"))
    server.chmod(0o755)
    monkeypatch.chdir(tmp_path)

    assert smoke_test_vsix.lsp_handshake(Path("server"), timeout=1) is None


def test_lsp_handshake_reports_a_binary_that_cannot_start(
    smoke_test_vsix: ModuleType, tmp_path: Path
) -> None:
    error = smoke_test_vsix.lsp_handshake(tmp_path / "missing", timeout=1)

    assert error is not None
    assert error.startswith("LSP handshake failed:")


def write_tested(
    directory: Path, platforms: list[str], *, digest: str | None = None
) -> None:
    for platform in platforms:
        record = directory / f"tested-{platform}" / "sha256"
        record.parent.mkdir(parents=True)
        record.write_text(
            (digest or hashlib.sha256(FAKE_BINARIES[platform]).hexdigest()) + "\n"
        )


def test_accepts_binaries_that_match_their_tested_hashes(
    smoke_test_vsix: ModuleType, tmp_path: Path
) -> None:
    vsixes, tested = tmp_path / "vsix", tmp_path / "tested"
    vsixes.mkdir()
    write_vsix(vsixes / "ext-1.0.0.vsix", list(FAKE_BINARIES))
    # osx-x64 is cross-built, so it has no record and needs none.
    write_tested(tested, [p for p in FAKE_BINARIES if p != "osx-x64"])

    assert smoke_test_vsix.main([str(vsixes), "--tested", str(tested)]) == 0


def test_rejects_a_binary_that_is_not_the_tested_one(
    smoke_test_vsix: ModuleType,
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
) -> None:
    vsixes, tested = tmp_path / "vsix", tmp_path / "tested"
    vsixes.mkdir()
    write_vsix(vsixes / "ext-1.0.0.vsix", ["linux-x64"])
    write_tested(tested, ["linux-x64"], digest="0" * 64)

    with pytest.raises(SystemExit) as caught:
        smoke_test_vsix.main([str(vsixes), "--tested", str(tested)])
    assert caught.value.code == 1
    actual = hashlib.sha256(LINUX_X64).hexdigest()
    assert (
        "::error::ext-1.0.0.vsix: server executable "
        "bin/server/cwtools-server/linux-x64/cwtools-server: "
        f"sha256 {actual} is not the tested {'0' * 64}\n"
    ) in capsys.readouterr().out


def test_rejects_a_native_platform_without_a_tested_record(
    smoke_test_vsix: ModuleType,
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
) -> None:
    vsixes, tested = tmp_path / "vsix", tmp_path / "tested"
    vsixes.mkdir()
    tested.mkdir()
    write_vsix(vsixes / "ext-1.0.0.vsix", ["win-x64"])

    with pytest.raises(SystemExit) as caught:
        smoke_test_vsix.main([str(vsixes), "--tested", str(tested)])
    assert caught.value.code == 1
    assert (
        "win-x64/cwtools-server.exe: no tested sha256 was recorded for its build job\n"
    ) in capsys.readouterr().out


def test_tested_records_are_optional(
    smoke_test_vsix: ModuleType, tmp_path: Path
) -> None:
    write_vsix(tmp_path / "ext-1.0.0.vsix", ["win-x64"])

    assert smoke_test_vsix.main([str(tmp_path)]) == 0


def test_binary_mode_records_the_hash_of_an_executed_binary(
    smoke_test_vsix: ModuleType,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    binary = tmp_path / "cwtools-server"
    binary.write_bytes(LINUX_X64)
    record = tmp_path / "sha256"
    monkeypatch.setattr(smoke_test_vsix, "native_platform", lambda: "linux-x64")
    monkeypatch.setattr(smoke_test_vsix, "lsp_handshake", lambda _binary: None)

    args = ["--binary", str(binary), "--platform", "linux-x64"]
    assert smoke_test_vsix.main([*args, "--execute", "--record", str(record)]) == 0
    assert record.read_text() == hashlib.sha256(LINUX_X64).hexdigest() + "\n"


@pytest.mark.parametrize(
    ("content", "native", "handshake", "message"),
    [
        pytest.param(
            FAKE_BINARIES["linux-arm64"],
            "linux-x64",
            None,
            "linux-x64 needs ELF 0x3e, found ELF 0xb7",
            id="wrong-architecture",
        ),
        pytest.param(
            LINUX_X64,
            "linux-arm64",
            None,
            "cannot execute linux-x64 on this runner",
            id="not-executable-here",
        ),
        pytest.param(LINUX_X64, "linux-x64", "boom", "boom", id="failed-handshake"),
    ],
)
def test_binary_mode_fails_without_recording(
    smoke_test_vsix: ModuleType,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
    *,
    content: bytes,
    native: str,
    handshake: str | None,
    message: str,
) -> None:
    binary = tmp_path / "cwtools-server"
    binary.write_bytes(content)
    record = tmp_path / "sha256"
    monkeypatch.setattr(smoke_test_vsix, "native_platform", lambda: native)
    monkeypatch.setattr(smoke_test_vsix, "lsp_handshake", lambda _binary: handshake)

    argv = ["--binary", str(binary), "--platform", "linux-x64", "--execute"]
    assert smoke_test_vsix.main([*argv, "--record", str(record)]) == 1
    assert f"::error::{binary}: {message}\n" in capsys.readouterr().out
    assert not record.exists()


def test_binary_mode_without_execute_checks_only_the_header(
    smoke_test_vsix: ModuleType, tmp_path: Path
) -> None:
    binary = tmp_path / "cwtools-server"
    binary.write_bytes(FAKE_BINARIES["osx-x64"])

    assert smoke_test_vsix.main(["--binary", str(binary), "--platform", "osx-x64"]) == 0


@pytest.mark.parametrize(
    "argv",
    [
        pytest.param(["--binary", "x"], id="binary-without-platform"),
        pytest.param(
            ["--binary", "x", "--platform", "linux-x64", "--record", "r"],
            id="record-without-execute",
        ),
        pytest.param([], id="nothing-to-check"),
    ],
)
def test_rejects_unusable_arguments(
    smoke_test_vsix: ModuleType, argv: list[str]
) -> None:
    with pytest.raises(SystemExit) as caught:
        smoke_test_vsix.main(argv)
    assert caught.value.code == 2
