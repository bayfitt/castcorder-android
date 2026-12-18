#!/usr/bin/env python3
# SPDX-License-Identifier: 0BSD
"""Generate the update asset from a signed Castcorder Android APK."""

import argparse
import hashlib
import json
from pathlib import Path
import re
import subprocess


PACKAGE = "com.bayfitt.castcorder"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("apk", type=Path)
    parser.add_argument("--tag", required=True)
    parser.add_argument("--build-tools", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()

    if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._-]{0,79}", args.tag):
        parser.error("Use a simple release tag")
    if not re.fullmatch(r"Castcorder-[A-Za-z0-9._-]+\.apk", args.apk.name):
        parser.error("Use a versioned Castcorder-*.apk filename")

    subprocess.run([args.build_tools / "apksigner", "verify", args.apk], check=True)
    badging = subprocess.check_output(
        [args.build_tools / "aapt", "dump", "badging", args.apk], text=True
    )
    package = re.search(
        r"^package: name='([^']+)' versionCode='(\d+)' versionName='([^']+)'",
        badging,
        re.MULTILINE,
    )
    if not package or package.group(1) != PACKAGE:
        parser.error("Expected a Castcorder APK")
    if "application-debuggable" in badging.splitlines():
        parser.error("Publish the signed release build with debugging disabled")

    _, version_code, version_name = package.groups()
    with args.apk.open("rb") as source:
        digest = hashlib.file_digest(source, "sha256").hexdigest()
    metadata = {
        "packageName": PACKAGE,
        "versionCode": int(version_code),
        "versionName": version_name,
        "apkFileName": args.apk.name,
        "sha256": digest,
        "tagName": args.tag,
    }
    args.output.write_text(json.dumps(metadata, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
