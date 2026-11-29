from __future__ import annotations

import os
import re
import shutil
import sys
import time
from argparse import ArgumentParser
from dataclasses import dataclass
from pathlib import Path

from paths import ENGINE_ROOT, REPO_ROOT

# @vscode/test-electron downloads one build per VS Code version into
# .vscode-test/ and never removes an old one, so the host tests are the only
# thing here that grows on its own. Cargo's target directories grow the same
# way (it keeps every hash variant of every artifact), but deleting those
# costs a full rebuild, so they are only reclaimed on an explicit run.
VSCODE_TEST_DIR = REPO_ROOT / ".vscode-test"
VSCODE_DOWNLOAD = re.compile(r"vscode-.+-\d+\.\d+\.\d+$")
DEFAULT_KEEP_DAYS = 30
SECONDS_PER_DAY = 86_400
UNITS = ("B", "KiB", "MiB", "GiB")


@dataclass(frozen=True)
class Removal:
    path: Path
    size: int


def human(size: int) -> str:
    value = float(size)
    for unit in UNITS:
        if value < 1024:
            return f"{value:.1f} {unit}"
        value /= 1024
    return f"{value:.1f} TiB"


def dir_size(path: Path) -> int:
    return sum(entry.stat().st_size for entry in path.rglob("*") if entry.is_file())


def label(path: Path) -> str:
    try:
        return str(path.relative_to(REPO_ROOT))
    except ValueError:
        # CWTOOLS_RUST_WORKSPACE can point outside the checkout.
        return str(path)


def engine_root() -> Path:
    from_env = os.environ.get("CWTOOLS_RUST_WORKSPACE", "").strip()
    if from_env:
        root = Path(from_env)
        return root.resolve() if root.is_absolute() else REPO_ROOT / root
    return ENGINE_ROOT


def target_dirs() -> list[Path]:
    root = engine_root()
    # engine/fuzz is its own workspace, so it has a target of its own that a
    # clean of the main one leaves behind.
    return [root / "target", root / "fuzz" / "target"]


def stale_downloads(
    vscode_test_dir: Path,
    *,
    keep_days: float = DEFAULT_KEEP_DAYS,
    now: float | None = None,
) -> list[Path]:
    if not vscode_test_dir.is_dir():
        return []
    downloads = sorted(
        (
            entry
            for entry in vscode_test_dir.iterdir()
            if entry.is_dir() and VSCODE_DOWNLOAD.match(entry.name)
        ),
        # The newest download is kept whatever its age, so a machine that runs
        # host tests rarely never pays for a re-download before every run.
        key=lambda entry: entry.stat().st_mtime,
    )
    cutoff = (time.time() if now is None else now) - keep_days * SECONDS_PER_DAY
    return [entry for entry in downloads[:-1] if entry.stat().st_mtime < cutoff]


def remove(path: Path, *, dry_run: bool = False) -> list[Removal]:
    if not path.is_dir():
        return []
    size = dir_size(path)
    if not dry_run:
        try:
            shutil.rmtree(path)
        except OSError as error:
            # A file held open on Windows is the usual cause. Nothing was
            # reclaimed, so say so instead of counting the size.
            sys.stderr.write(f"Could not remove {path}: {error}\n")
            return []
    return [Removal(path, size)]


def reclaim(
    *, dry_run: bool = False, keep_days: float = DEFAULT_KEEP_DAYS
) -> list[Removal]:
    removals: list[Removal] = []
    for path in target_dirs():
        removals += remove(path, dry_run=dry_run)
    for path in stale_downloads(VSCODE_TEST_DIR, keep_days=keep_days):
        removals += remove(path, dry_run=dry_run)
    return removals


def prune_stale_downloads(
    vscode_test_dir: Path = VSCODE_TEST_DIR,
    *,
    keep_days: float = DEFAULT_KEEP_DAYS,
    now: float | None = None,
) -> list[Removal]:
    removals: list[Removal] = []
    for path in stale_downloads(vscode_test_dir, keep_days=keep_days, now=now):
        removals += remove(path)
    return removals


def main(argv: list[str] | None = None) -> int:
    parser = ArgumentParser(
        prog="cleanup.py",
        description=(
            "Reclaim disk space from Rust target directories and VS Code test "
            "downloads. Safe to run at any time; the next build and the next "
            "host test rebuild what they need."
        ),
    )
    parser.add_argument(
        "--dry-run", action="store_true", help="report sizes without deleting"
    )
    parser.add_argument(
        "--keep-days",
        type=float,
        default=DEFAULT_KEEP_DAYS,
        help=(
            "keep VS Code downloads used within this many days "
            f"(default {DEFAULT_KEEP_DAYS})"
        ),
    )
    args = parser.parse_args(argv)

    removals = reclaim(dry_run=args.dry_run, keep_days=args.keep_days)
    if not removals:
        print("Nothing to reclaim.")
        return 0
    labels = [label(removal.path) for removal in removals]
    width = max(len(text) for text in labels)
    total = 0
    for text, removal in zip(labels, removals, strict=True):
        print(f"{text:<{width}}  {human(removal.size):>10}")
        total += removal.size
    print(f"{'Would reclaim' if args.dry_run else 'Reclaimed'} {human(total)}")
    return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except (RuntimeError, OSError) as error:
        sys.stderr.write(f"{error}\n")
        raise SystemExit(1) from error
