#!/usr/bin/env python3
"""Audit the locked contributor Python tools; a failed lookup is never a pass."""

import subprocess
from datetime import UTC, datetime

# Use one runner to cover the project's supported CI environments. These are
# target markers, not a claim that every architecture was audited.
PLATFORMS = (
    "x86_64-unknown-linux-gnu",
    "x86_64-pc-windows-msvc",
    "aarch64-apple-darwin",
)


def main() -> int:
    print(
        f"Python contributor tooling; OSV; checked {datetime.now(UTC).isoformat()}",
        flush=True,
    )
    failed = False
    for platform in PLATFORMS:
        print(f"\nAuditing locked dev group for {platform}", flush=True)
        try:
            result = subprocess.run(
                [
                    "uv",
                    "audit",
                    "--locked",
                    "--only-group",
                    "dev",
                    "--python-version",
                    "3.12",
                    "--python-platform",
                    platform,
                    "--service-format",
                    "osv",
                ],
                check=False,
                timeout=240,
            )
        except (OSError, subprocess.TimeoutExpired) as exc:
            print(f"Audit could not complete for {platform}: {exc}", flush=True)
            failed = True
            continue
        if result.returncode:
            print(
                f"Audit for {platform} failed or reported findings "
                f"(exit {result.returncode}); see uv output above.",
                flush=True,
            )
            failed = True
        else:
            print(
                f"No known advisories or adverse statuses for {platform}.",
                flush=True,
            )
    return int(failed)


if __name__ == "__main__":
    raise SystemExit(main())
