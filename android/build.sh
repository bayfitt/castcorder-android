#!/usr/bin/env bash
set -euo pipefail

# Reproducible Android package path for Castcorder's WebView + Rust JNI shell.
# Run from any directory; the Modal build can supply only the SDK paths and
# output directory through environment variables.

ANDROID_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
MANIFEST="$ANDROID_DIR/app/src/main/AndroidManifest.xml"
JAVA_DIR="$ANDROID_DIR/app/src/main/java"
RES_DIR="$ANDROID_DIR/app/src/main/res"
ASSETS_DIR="$ANDROID_DIR/app/src/main/assets"
NATIVE_MANIFEST="$ANDROID_DIR/native/Cargo.toml"

ANDROID_SDK_ROOT="${ANDROID_SDK_ROOT:-${ANDROID_HOME:-}}"
ANDROID_NDK_HOME="${ANDROID_NDK_HOME:-${ANDROID_SDK_ROOT:+$ANDROID_SDK_ROOT/ndk/27.1.12297006}}"
ANDROID_API="${ANDROID_API:-36}"
ANDROID_BUILD_TOOLS="${ANDROID_BUILD_TOOLS:-36.0.0}"
ANDROID_NDK_VERSION="27.1.12297006"
CASTCORDER_RUST_VERSION="${CASTCORDER_RUST_VERSION:-1.99.1}"
CASTCORDER_JAVA_MAJOR="${CASTCORDER_JAVA_MAJOR:-21}"
CASTCORDER_ABIS="${CASTCORDER_ABIS:-arm64-v8a}"
CASTCORDER_OUT_DIR="${CASTCORDER_OUT_DIR:-$ANDROID_DIR/build}"
CASTCORDER_UNSIGNED="${CASTCORDER_UNSIGNED:-0}"
CASTCORDER_DEBUGGABLE="${CASTCORDER_DEBUGGABLE:-1}"
CASTCORDER_VERSION_NAME="${CASTCORDER_VERSION_NAME:-0.1.5-phone-lab.21}"
CASTCORDER_VERSION_CODE="${CASTCORDER_VERSION_CODE:-10521}"
MIN_SDK="29"
TARGET_SDK="36"

if [[ "$CASTCORDER_UNSIGNED" != "1" ]]; then
    echo "This script emits an unsigned lab APK only. Set CASTCORDER_UNSIGNED=1; sign the artifact separately with an app-specific key." >&2
    exit 2
fi
if [[ -z "$ANDROID_SDK_ROOT" || ! -d "$ANDROID_SDK_ROOT" ]]; then
    echo "Set ANDROID_SDK_ROOT to an Android SDK installation." >&2
    exit 2
fi
if [[ ! -d "$ANDROID_NDK_HOME" ]]; then
    echo "Android NDK not found at $ANDROID_NDK_HOME (expected NDK $ANDROID_NDK_VERSION)." >&2
    exit 2
fi
ndk_revision="$(sed -n 's/^Pkg.Revision[[:space:]]*=[[:space:]]*//p' "$ANDROID_NDK_HOME/source.properties" 2>/dev/null | head -n 1)"
if [[ "$ndk_revision" != "$ANDROID_NDK_VERSION" ]]; then
    echo "Expected Android NDK $ANDROID_NDK_VERSION but found '${ndk_revision:-unknown}'." >&2
    exit 2
fi
if [[ ! -f "$ANDROID_SDK_ROOT/platforms/android-$ANDROID_API/android.jar" ]]; then
    echo "Android API $ANDROID_API android.jar is missing under $ANDROID_SDK_ROOT/platforms." >&2
    exit 2
fi

AAPT2="$ANDROID_SDK_ROOT/build-tools/$ANDROID_BUILD_TOOLS/aapt2"
AAPT="$ANDROID_SDK_ROOT/build-tools/$ANDROID_BUILD_TOOLS/aapt"
D8="$ANDROID_SDK_ROOT/build-tools/$ANDROID_BUILD_TOOLS/d8"
ZIPALIGN="$ANDROID_SDK_ROOT/build-tools/$ANDROID_BUILD_TOOLS/zipalign"
ANDROID_JAR="$ANDROID_SDK_ROOT/platforms/android-$ANDROID_API/android.jar"
CORE_LAMBDA_STUBS="$ANDROID_SDK_ROOT/build-tools/$ANDROID_BUILD_TOOLS/core-lambda-stubs.jar"
if [[ ! -x "$AAPT2" || ! -x "$AAPT" || ! -x "$D8" || ! -x "$ZIPALIGN" || ! -f "$CORE_LAMBDA_STUBS" ]]; then
    echo "Build Tools $ANDROID_BUILD_TOOLS is missing aapt2, aapt, d8, or zipalign." >&2
    exit 2
fi
if [[ ! -f "$MANIFEST" || ! -d "$JAVA_DIR" || ! -d "$RES_DIR" || ! -f "$ASSETS_DIR/index.html" ]]; then
    echo "Android manifest, Java sources, resources, or bundled app/index.html is missing." >&2
    exit 2
fi
if [[ ! -f "$NATIVE_MANIFEST" ]]; then
    echo "Rust JNI crate manifest not found at $NATIVE_MANIFEST." >&2
    exit 2
fi
command -v cargo >/dev/null || { echo "cargo is required to build the Rust JNI library." >&2; exit 2; }
command -v javac >/dev/null || { echo "javac is required to compile the Android shell." >&2; exit 2; }
command -v jar >/dev/null || { echo "jar is required to package compiled Android classes for D8." >&2; exit 2; }
command -v zip >/dev/null || { echo "zip is required to assemble DEX and Rust libraries." >&2; exit 2; }
rustc_version="$(rustc --version | awk '{print $2}')"
if [[ "$rustc_version" != "$CASTCORDER_RUST_VERSION" ]]; then
    echo "Expected Rust $CASTCORDER_RUST_VERSION but found ${rustc_version:-unknown}." >&2
    exit 2
fi
javac_version="$(javac -version 2>&1 | awk '{print $2}')"
if [[ "$javac_version" != "$CASTCORDER_JAVA_MAJOR"* ]]; then
    echo "Expected JDK $CASTCORDER_JAVA_MAJOR javac but found ${javac_version:-unknown}." >&2
    exit 2
fi

mkdir -p "$CASTCORDER_OUT_DIR"
CASTCORDER_OUT_DIR="$(cd -- "$CASTCORDER_OUT_DIR" && pwd)"
CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$CASTCORDER_OUT_DIR/cargo-target}"
export CARGO_TARGET_DIR

HOST_TAG="linux-x86_64"
case "$(uname -m)" in
    aarch64|arm64) HOST_TAG="linux-aarch64" ;;
esac
NDK_BIN="$ANDROID_NDK_HOME/toolchains/llvm/prebuilt/$HOST_TAG/bin"
if [[ ! -d "$NDK_BIN" ]]; then
    echo "NDK LLVM toolchain not found at $NDK_BIN." >&2
    exit 2
fi
LLVM_READELF="$NDK_BIN/llvm-readelf"
if [[ ! -x "$LLVM_READELF" ]]; then
    echo "NDK llvm-readelf is missing from $NDK_BIN." >&2
    exit 2
fi

BUILD_STAGE="$(mktemp -d "$CASTCORDER_OUT_DIR/.castcorder-build.XXXXXXXX")"
cleanup() { rm -rf -- "$BUILD_STAGE"; }
trap cleanup EXIT

declare -a ABI_NAMES=()
declare -a RUST_TARGETS=()
IFS=',' read -r -a REQUESTED_ABIS <<< "$CASTCORDER_ABIS"
for raw_abi in "${REQUESTED_ABIS[@]}"; do
    abi="${raw_abi//[[:space:]]/}"
    case "$abi" in
        arm64-v8a)
            ABI_NAMES+=("arm64-v8a")
            RUST_TARGETS+=("aarch64-linux-android")
            ;;
        x86_64)
            ABI_NAMES+=("x86_64")
            RUST_TARGETS+=("x86_64-linux-android")
            ;;
        *)
            echo "Unsupported ABI '$abi'. Supported values: arm64-v8a,x86_64." >&2
            exit 2
            ;;
    esac
done
if [[ "${#ABI_NAMES[@]}" -eq 0 ]]; then
    echo "CASTCORDER_ABIS must include arm64-v8a and/or x86_64." >&2
    exit 2
fi

if [[ "${#ABI_NAMES[@]}" -gt 0 ]]; then
    echo "Building Rust JNI library for ${ABI_NAMES[*]} with Rust $CASTCORDER_RUST_VERSION, JDK $CASTCORDER_JAVA_MAJOR and NDK $ANDROID_NDK_VERSION."
fi
for index in "${!ABI_NAMES[@]}"; do
    abi="${ABI_NAMES[$index]}"
    target="${RUST_TARGETS[$index]}"
    triple_env="${target^^}"
    triple_env="${triple_env//-/_}"
    compiler="$NDK_BIN/${target}${MIN_SDK}-clang"
    if [[ ! -x "$compiler" ]]; then
        echo "NDK compiler is missing: $compiler" >&2
        exit 2
    fi
    env "CC_${triple_env,,}=$compiler" \
        "AR_${triple_env,,}=$NDK_BIN/llvm-ar" \
        "CARGO_TARGET_${triple_env}_LINKER=$compiler" \
        cargo rustc \
            --manifest-path "$NATIVE_MANIFEST" \
            --lib \
            --release \
            --locked \
            --target "$target" \
            -- \
            -C link-arg=-Wl,-z,max-page-size=16384 \
            -C link-arg=-Wl,-z,common-page-size=16384

    native_so="$CARGO_TARGET_DIR/$target/release/libcastcorder_native.so"
    if [[ ! -s "$native_so" ]]; then
        echo "Rust build succeeded but did not produce $native_so." >&2
        exit 1
    fi
    elf_alignments="$("$LLVM_READELF" -lW "$native_so" | awk '$1 == "LOAD" { print $NF }')"
    if [[ -z "$elf_alignments" ]]; then
        echo "No ELF LOAD segments found in $native_so." >&2
        exit 1
    fi
    while IFS= read -r alignment; do
        alignment="${alignment#0x}"
        if (( 16#$alignment < 16384 )); then
            echo "$native_so has a LOAD segment aligned below 16 KiB (0x$alignment)." >&2
            exit 1
        fi
    done <<< "$elf_alignments"
    mkdir -p "$BUILD_STAGE/package/lib/$abi"
    cp -- "$native_so" "$BUILD_STAGE/package/lib/$abi/libcastcorder_native.so"
    touch --date='1980-01-01 00:00:00 UTC' "$BUILD_STAGE/package/lib/$abi/libcastcorder_native.so"
done

mkdir -p "$BUILD_STAGE/generated" "$BUILD_STAGE/classes" "$BUILD_STAGE/dex"
"$AAPT2" compile --dir "$RES_DIR" -o "$BUILD_STAGE/resources.zip"

declare -a LINK_FLAGS=(
    link
    --manifest "$MANIFEST"
    -I "$ANDROID_JAR"
    -R "$BUILD_STAGE/resources.zip"
    --java "$BUILD_STAGE/generated"
    --auto-add-overlay
    --min-sdk-version "$MIN_SDK"
    --target-sdk-version "$TARGET_SDK"
    --version-code "$CASTCORDER_VERSION_CODE"
    --version-name "$CASTCORDER_VERSION_NAME"
    -A "$ASSETS_DIR"
    -o "$BUILD_STAGE/package.apk"
)
if [[ "$CASTCORDER_DEBUGGABLE" == "1" ]]; then
    LINK_FLAGS+=(--debug-mode)
fi
"$AAPT2" "${LINK_FLAGS[@]}"

mapfile -d '' JAVA_SOURCES < <(find "$JAVA_DIR" -type f -name '*.java' -print0 | sort -z)
if [[ "${#JAVA_SOURCES[@]}" -eq 0 ]]; then
    echo "No Java sources found under $JAVA_DIR." >&2
    exit 1
fi
javac \
    -source 8 \
    -target 8 \
    -bootclasspath "$ANDROID_JAR:$CORE_LAMBDA_STUBS" \
    -classpath "$BUILD_STAGE/generated:$ANDROID_JAR" \
    -d "$BUILD_STAGE/classes" \
    "${JAVA_SOURCES[@]}"
jar --create --file "$BUILD_STAGE/classes.jar" -C "$BUILD_STAGE/classes" .
"$D8" --lib "$ANDROID_JAR" --min-api "$MIN_SDK" --output "$BUILD_STAGE/dex" "$BUILD_STAGE/classes.jar"
touch --date='1980-01-01 00:00:00 UTC' "$BUILD_STAGE/dex/classes.dex"

(cd "$BUILD_STAGE/package" && TZ=UTC zip -q -0 -X "$BUILD_STAGE/package.apk" "lib/${ABI_NAMES[0]}/libcastcorder_native.so")
for index in "${!ABI_NAMES[@]}"; do
    if [[ "$index" -gt 0 ]]; then
        (cd "$BUILD_STAGE/package" && TZ=UTC zip -q -0 -X "$BUILD_STAGE/package.apk" "lib/${ABI_NAMES[$index]}/libcastcorder_native.so")
    fi
done
(cd "$BUILD_STAGE/dex" && TZ=UTC zip -q -0 -X "$BUILD_STAGE/package.apk" classes.dex)

APK_PATH="$CASTCORDER_OUT_DIR/castcorder-unsigned.apk"
"$ZIPALIGN" -f -P 16 4 "$BUILD_STAGE/package.apk" "$APK_PATH"
"$ZIPALIGN" -c -P 16 4 "$APK_PATH" >/dev/null
unzip -tq "$APK_PATH" >/dev/null
APK_ENTRIES="$(unzip -Z -1 "$APK_PATH")"

BADGING="$("$AAPT" dump badging "$APK_PATH")"
if ! grep -Fq "package: name='com.bayfitt.castcorder' versionCode='$CASTCORDER_VERSION_CODE' versionName='$CASTCORDER_VERSION_NAME'" <<< "$BADGING"; then
    echo "APK package identity/version did not match com.bayfitt.castcorder $CASTCORDER_VERSION_NAME." >&2
    exit 1
fi
if ! grep -Fq "targetSdkVersion:'$TARGET_SDK'" <<< "$BADGING"; then
    echo "APK target SDK is not $TARGET_SDK." >&2
    exit 1
fi
if [[ "$CASTCORDER_DEBUGGABLE" == "1" ]] && ! grep -Fxq "application-debuggable" <<< "$BADGING"; then
    echo "Lab APK is not marked debuggable, so WebView remote debugging will not be available." >&2
    exit 1
fi
for abi in "${ABI_NAMES[@]}"; do
    if ! grep -Fxq "lib/$abi/libcastcorder_native.so" <<< "$APK_ENTRIES"; then
        echo "APK is missing JNI library for $abi." >&2
        exit 1
    fi
done

echo "Created aligned unsigned APK: $APK_PATH"
echo "Manifest version: $CASTCORDER_VERSION_NAME (versionCode $CASTCORDER_VERSION_CODE), target SDK $TARGET_SDK"
echo "ABIs: ${ABI_NAMES[*]}"
if [[ "$CASTCORDER_DEBUGGABLE" == "1" ]]; then
    echo "Debuggable lab build: WebView remote debugging is enabled only for this APK."
fi
