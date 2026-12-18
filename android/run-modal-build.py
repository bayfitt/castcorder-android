#!/usr/bin/env python3
"""Check the Modal credential before assembling an Android APK."""

import argparse
from datetime import UTC, datetime
import os
from pathlib import Path
import re
import subprocess
from time import monotonic

ASSEMBLY_SECONDS = 1500
STATUS_SECONDS = 600
BUILD_ENTRY = Path(__file__).resolve().with_name("modal_build.py")


def token_expiry(cli):
    env = os.environ | {"TZ": "UTC", "NO_COLOR": "1"}
    try:
        result = subprocess.run(
            [*cli, "token", "info"], env=env, capture_output=True, text=True, timeout=20,
        )
    except (OSError, subprocess.TimeoutExpired) as error:
        raise SystemExit("Could not check the Modal build credential.") from error
    if result.returncode or not re.search(r"^Workspace:", result.stdout, re.MULTILINE):
        raise SystemExit("Modal authentication failed before submission. Sign in with a fresh build token.")
    matches = re.findall(r"^Expires at:\s+(.+)$", result.stdout, re.MULTILINE)
    if not matches:
        return None
    try:
        expiry = datetime.strptime(matches[0], "%Y-%m-%d %H:%M:%S %Z").replace(tzinfo=UTC)
    except ValueError as error:
        raise SystemExit("Could not read the Modal credential's expiry time.") from error
    return expiry


def minutes_left(expiry):
    return int((expiry - datetime.now(UTC)).total_seconds() // 60)


def assemble(cli, status_seconds):
    expiry = token_expiry(cli)
    minimum_seconds = ASSEMBLY_SECONDS + STATUS_SECONDS
    if expiry is not None and (expiry - datetime.now(UTC)).total_seconds() < minimum_seconds:
        raise SystemExit(
            f"Modal credential has {max(0, minutes_left(expiry))} minutes left. "
            "This build needs at least 35 minutes of remaining lifetime before submission."
        )
    print("Modal credential verified. Starting Android assembly.", flush=True)
    start = monotonic()
    process = subprocess.Popen([*cli, "run", str(BUILD_ENTRY), "--phase", "assemble"])
    while True:
        try:
            return process.wait(timeout=status_seconds)
        except subprocess.TimeoutExpired:
            elapsed = int((monotonic() - start) // 60)
            remaining = f" The starting credential has {max(0, minutes_left(expiry))} minutes left." if expiry else ""
            print(f"Modal build still running after {elapsed} minutes.{remaining}", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--profile")
    args = parser.parse_args()
    cli = ["modal"]
    if args.profile:
        cli += ["--profile", args.profile]
    return assemble(cli, STATUS_SECONDS)


if __name__ == "__main__":
    raise SystemExit(main())
