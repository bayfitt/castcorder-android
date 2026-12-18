import gzip
import hashlib
import io
import json
import os
import subprocess
import tarfile
from pathlib import Path

import modal


SDK = "/opt/android-sdk"
NDK = "27.1.12297006"
ANDROID = "android-36"
BUILD_TOOLS = "36.0.0"
RUST = "1.99.1"
RUSTUP_URL = "https://static.rust-lang.org/rustup/archive/1.29.2/x86_64-unknown-linux-gnu/rustup-init"
RUSTUP_SHA = "5be191e8c70a5007074254cb74d78dbfdd25cd5a61c27de7b8e5410122ec24f4"
ANDROID_REPOSITORY = "https://dl.google.com/android/repository"
SDK_ARCHIVES = (
    ("platform-36_r02.zip", "2c1a80dd4d9f7d0e6dd336ec603d9b5c55a6f576", f"platforms/{ANDROID}"),
    ("build-tools_r36_linux.zip", "b0b6376977657e8ad9b969bacf4093601da2c6fb", f"build-tools/{BUILD_TOOLS}"),
    ("android-ndk-r27b-linux.zip", "6fc476b2e57d7c01ac0c95817746b927035b9749", f"ndk/{NDK}"),
)


def sdk_commands(name, checksum, path):
    unpacked = f"/tmp/ccsdk-{name.removesuffix('.zip')}"
    destination = f"{SDK}/{path}"
    return (
        f"curl -fLS --retry 2 --max-time 300 -o /tmp/{name} {ANDROID_REPOSITORY}/{name}",
        f"echo '{checksum}  /tmp/{name}' | sha1sum -c -",
        f"mkdir -p {unpacked} {Path(destination).parent}",
        f"unzip -q /tmp/{name} -d {unpacked}",
        f"set -- {unpacked}/*; test \"$#\" = 1; test -d \"$1\"; mv \"$1\" {destination}",
        f"rm -rf /tmp/{name} {unpacked}",
    )


image = (
    modal.Image.debian_slim(python_version="3.12")
    .apt_install("build-essential", "ca-certificates", "curl", "openjdk-21-jdk-headless", "pkg-config", "unzip", "zip")
    .run_commands(
        f"curl -fLS --retry 2 --max-time 180 -o /tmp/rustup-init {RUSTUP_URL}",
        f"echo '{RUSTUP_SHA}  /tmp/rustup-init' | sha256sum -c -",
        "chmod 0755 /tmp/rustup-init",
        f"/tmp/rustup-init -y --no-modify-path --profile minimal --default-toolchain {RUST} "
        "--target aarch64-linux-android,x86_64-linux-android",
        "rm /tmp/rustup-init",
        *[command for args in SDK_ARCHIVES for command in sdk_commands(*args)],
        f"test -f {SDK}/platforms/{ANDROID}/android.jar",
        f"test -x {SDK}/build-tools/{BUILD_TOOLS}/aapt2",
        f"test -x {SDK}/ndk/{NDK}/toolchains/llvm/prebuilt/linux-x86_64/bin/llvm-readelf",
    )
    .apt_install("cmake")
    .env(
        {
            "PATH": "/root/.cargo/bin:/usr/local/bin:/usr/bin:/bin",
            "RUSTUP_TOOLCHAIN": RUST,
            "ANDROID_SDK_ROOT": SDK,
            "ANDROID_HOME": SDK,
            "ANDROID_NDK_HOME": f"{SDK}/ndk/{NDK}",
            "ANDROID_NDK_ROOT": f"{SDK}/ndk/{NDK}",
            "CARGO_BUILD_JOBS": "6",
            "CARGO_INCREMENTAL": "0",
        }
    )
)
app = modal.App("castcorder-android-lab")


@app.function(image=image, cpu=0.5, memory=1024, timeout=120, max_containers=1)
def prepare():
    subprocess.run(["rustc", "--version"], check=True)
    subprocess.run(["rustup", "target", "list", "--installed"], check=True)
    subprocess.run(["java", "-version"], check=True)
    subprocess.run([f"{SDK}/build-tools/{BUILD_TOOLS}/aapt2", "version"], check=True)
    print(f"Android SDK {ANDROID}, Build Tools {BUILD_TOOLS}, NDK {NDK}")


@app.function(image=image, cpu=6, memory=12288, timeout=1500, max_containers=1)
def assemble(source: bytes):
    import tempfile
    import zipfile

    ndk_properties = Path(os.environ["ANDROID_NDK_HOME"]) / "source.properties"
    for line in ndk_properties.read_text().splitlines():
        key, separator, value = line.partition("=")
        if separator and key.strip() == "Pkg.Revision":
            print(f"NDK package revision: {value.strip()}")
            if value.strip() != NDK:
                raise RuntimeError("Unexpected Android NDK package revision")
            break
    else:
        raise RuntimeError("Android NDK package lacks its revision metadata")

    with tempfile.TemporaryDirectory(prefix="castcorder-android-") as staging:
        root = Path(staging)
        with tarfile.open(fileobj=io.BytesIO(source), mode="r:gz") as bundle:
            bundle.extractall(root, filter="data")
        android = root / "castcorder" / "android"
        out = root / "out"
        out.mkdir()
        manifest_path = str(android / "native" / "Cargo.toml")
        host_target = root / "host-target"
        host_env = os.environ | {"CARGO_PROFILE_DEV_DEBUG": "0"}
        subprocess.run(
            [
                "cargo", "test", "--locked", "--manifest-path", manifest_path,
                "--target-dir", str(host_target),
            ],
            cwd=android,
            env=host_env,
            check=True,
        )
        subprocess.run(
            [
                "cargo", "build", "--locked", "--manifest-path", manifest_path,
                "--target-dir", str(host_target), "--features", "stdio-runner",
                "--bin", "castcorder-control-stdio",
            ],
            cwd=android,
            env=host_env,
            check=True,
        )
        env = os.environ | {
            "CASTCORDER_UNSIGNED": "1",
            "CASTCORDER_OUT_DIR": str(out),
            "CASTCORDER_ABIS": "arm64-v8a,x86_64",
        }
        subprocess.run(["bash", "build.sh"], cwd=android, env=env, check=True)
        apk = out / "castcorder-unsigned.apk"
        with zipfile.ZipFile(apk) as package:
            if package.testzip() is not None:
                raise ValueError("invalid ZIP data in APK")
            entries = package.namelist()
            if not all(any(f.startswith(f"lib/{abi}/") and f.endswith(".so") for f in entries)
                       for abi in ("arm64-v8a", "x86_64")):
                raise ValueError("expected the native engine for each selected Android ABI")
        aapt = f"{SDK}/build-tools/{BUILD_TOOLS}/aapt"
        manifest = subprocess.check_output([aapt, "dump", "badging", str(apk)], text=True)
        package_line = manifest.splitlines()[0]
        if "name='com.bayfitt.castcorder'" not in package_line:
            raise ValueError("unexpected Android package")
        print(package_line)
        data = apk.read_bytes()
        controller = (host_target / "debug" / "castcorder-control-stdio").read_bytes()
        return data, controller, {
            "package": package_line,
            "host_platform": "Modal Debian, linux/x86_64",
            "source_sha256": hashlib.sha256(source).hexdigest(),
            "unsigned_apk_sha256": hashlib.sha256(data).hexdigest(),
            "test_controller_sha256": hashlib.sha256(controller).hexdigest(),
            "native_abis": ["arm64-v8a", "x86_64"],
            "ndk": NDK,
            "rust": RUST,
            "rust_tests": "passed",
        }


def snapshot(android):
    files = [android / "build.sh"]
    tree_roots = [android / "app/src/main", android / "native"]
    for tree in tree_roots:
        files.extend(
            path
            for path in sorted(tree.rglob("*"))
            if path.is_file()
            and not path.is_symlink()
            and not {"target", ".cache", ".git", "out", "build", "node_modules"}.intersection(path.relative_to(tree).parts)
            and (
                path.suffix.lower() in {
                    ".rs", ".toml", ".lock", ".java", ".js", ".mjs", ".html", ".css",
                    ".json", ".xml", ".svg", ".png", ".webp", ".txt", ".md",
                }
                or path.name in {"LICENSE", "NOTICE"}
            )
        )
    payload = io.BytesIO()
    with gzip.GzipFile(fileobj=payload, mode="wb", mtime=0) as compressed:
        with tarfile.open(fileobj=compressed, mode="w") as archive:
            for path in sorted(files):
                relative = Path("castcorder/android") / path.relative_to(android)
                if not path.is_file() or path.is_symlink():
                    raise ValueError(f"expected source file {relative}")
                data = path.read_bytes()
                entry = tarfile.TarInfo(str(relative))
                entry.size = len(data)
                entry.mode = 0o644
                archive.addfile(entry, io.BytesIO(data))
    return payload.getvalue()


@app.local_entrypoint()
def main(phase: str = "prepare"):
    if phase == "prepare":
        prepare.remote()
        return
    if phase != "assemble":
        raise ValueError("phase must be prepare or assemble")
    workspace = Path(os.environ.get("CASTCORDER_WORKSPACE", Path(__file__).resolve().parents[2]))
    output = workspace / ".cache" / "castcorder" / "android-modal"
    output.mkdir(parents=True, exist_ok=True)
    source = snapshot(Path(__file__).resolve().parent)
    print(f"Submitting {len(source):,} bytes of selected source to Modal")
    apk, controller, proof = assemble.remote(source)
    if hashlib.sha256(apk).hexdigest() != proof["unsigned_apk_sha256"]:
        raise ValueError("APK digest changed during download")
    temporary = output / "castcorder-unsigned.partial"
    temporary.write_bytes(apk)
    temporary.replace(output / "castcorder-unsigned.apk")
    if hashlib.sha256(controller).hexdigest() != proof["test_controller_sha256"]:
        raise ValueError("Test runner digest changed during download")
    runner = output / "castcorder-control-stdio"
    runner.write_bytes(controller)
    runner.chmod(0o755)
    (output / "build-evidence.json").write_text(json.dumps(proof, indent=2) + "\n")
    print(json.dumps(proof, indent=2))
    print(output / "castcorder-unsigned.apk")
