#!/usr/bin/env bash
set -euo pipefail

ANDROID_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)"
TEST_DIR="$ANDROID_DIR/tests/updater"
JSON_JAR="${ORG_JSON_JAR:-/usr/share/java/com.android.json.jar}"
if [[ ! -f "$JSON_JAR" ]]; then
    echo "Set ORG_JSON_JAR to a host-side org.json runtime JAR." >&2
    exit 2
fi

BUILD_DIR="$(mktemp -d)"
trap 'rm -rf -- "$BUILD_DIR"' EXIT
javac -source 8 -target 8 -cp "$JSON_JAR" -d "$BUILD_DIR" \
    "$ANDROID_DIR/app/src/main/java/com/bayfitt/castcorder/GithubReleaseParser.java" \
    "$TEST_DIR/GithubReleaseParserTest.java"
java -ea -cp "$BUILD_DIR:$JSON_JAR" com.bayfitt.castcorder.GithubReleaseParserTest
