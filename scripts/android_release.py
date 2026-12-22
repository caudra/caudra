import argparse
import hashlib
import json
import os
import re
import shutil
import subprocess
import tempfile
import tomllib
import zipfile
from pathlib import Path

from release import (
    REPOSITORY,
    ROOT,
    android_asset,
    android_channel,
    digest,
    gh,
    precedence,
    previous_apk,
    releases,
    require,
)

ANDROID = ROOT / "caudra-android"
ABIS = "arm64-v8a,x86_64"
BUILD_TOOLS = "37.0.0"
STAMP = "android-inputs.sha256"
MAX_CODE = 2_100_000_000
CANDIDATE = ROOT / "android-candidate/app.apk"
OUTPUT = ROOT / "android-signed"


def fingerprint(tag: str) -> str:
    variant = "preview" if android_channel(tag) == "preview" else "release"
    files = (
        subprocess.check_output(
            ["git", "ls-files", "-z", "--", "caudra-android", ".cargo/config.toml"],
            cwd=ROOT,
        )
        .decode()
        .split("\0")
    )
    paths = {"THIRD_PARTY_LICENSES/JNA.txt", "caudra-serve/web/src/lib/file-icons.ts"}
    for path in files:
        if (
            not path
            or path.endswith(".gitignore")
            or path == "caudra-android/terminal-core/src/tests.rs"
        ):
            continue
        if path.startswith("caudra-android/app/src/") and path.split("/")[3] not in {
            "main",
            "embedded",
            variant,
        }:
            continue
        paths.add(path)
    packages = tomllib.loads((ANDROID / "terminal-core/Cargo.lock").read_text())[
        "package"
    ]
    checksums = {p.get("checksum") for p in packages}
    provenance = ROOT / "THIRD_PARTY_LICENSES/dependencies/provenance.json"
    for entry in json.loads(provenance.read_text())["packages"]:
        if entry["checksum"] in checksums:
            paths.update(entry["license_files"] + entry["notice_files"])
    inputs = hashlib.sha256(f"v1:{variant}:{ABIS}:{BUILD_TOOLS}:google-push=1".encode())
    web = json.loads((ROOT / "caudra-serve/web/package.json").read_text())
    inputs.update(web["devDependencies"]["material-icon-theme"].encode())
    for path in sorted(paths):
        inputs.update(f"\0{path}\0{digest(ROOT / path)}".encode())
    return inputs.hexdigest()


def tool(name: str) -> Path:
    return Path(os.environ["ANDROID_HOME"]) / "build-tools" / BUILD_TOOLS / name


def identity(apk: Path, tag: str) -> tuple[str, int, str]:
    info = subprocess.check_output([tool("aapt"), "dump", "badging", apk], text=True)
    match = re.match(
        r"package: name='([^']+)' versionCode='(\d+)' versionName='([^']+)'", info
    )
    if not match:
        raise ValueError("Missing Android package or version")
    package, code, name = match.groups()
    expected = (
        "ai.caudra.android.preview"
        if android_channel(tag) == "preview"
        else "ai.caudra.android"
    )
    require(
        package == expected and "application-debuggable" not in info,
        "Wrong Android package or debuggable APK",
    )
    require(
        android_channel(f"v{name}") == android_channel(tag)
        and precedence(f"v{name}") <= precedence(tag),
        "Wrong Android version",
    )
    require(0 < int(code) <= MAX_CODE, "Invalid Android version code")
    with zipfile.ZipFile(apk) as archive:
        stamp = archive.read(f"assets/{STAMP}").decode("ascii")
        abis = {
            path.split("/")[1]
            for path in archive.namelist()
            if path.startswith("lib/") and path.endswith(".so")
        }
        require(abis == set(ABIS.split(",")), "Unexpected APK architectures")
    require(
        re.fullmatch("[0-9a-f]{64}", stamp) is not None,
        "Missing Android input fingerprint",
    )
    return name, int(code), stamp


def verify_signature(apk: Path) -> None:
    info = subprocess.check_output(
        [tool("apksigner"), "verify", "--min-sdk-version", "24", "--print-certs", apk],
        text=True,
    )
    signers = re.findall(
        r"^(?:V[\d.]+ Signer:|Signer #\d+) certificate SHA-256 digest: ([0-9a-f]{64})$",
        info,
        re.MULTILINE,
    )
    require(
        signers == [os.environ["ANDROID_CERT_SHA256"].lower()],
        "Unexpected Android signing certificate",
    )


def output(**values) -> None:
    with open(os.environ["GITHUB_OUTPUT"], "a") as stream:
        for key, value in values.items():
            print(f"{key}={value}", file=stream)


def plan(tag: str) -> None:
    require(
        re.fullmatch(r"[0-9a-fA-F]{64}", os.environ["ANDROID_CERT_SHA256"]) is not None,
        "Set the channel's Android certificate SHA-256 fingerprint",
    )
    previous, checksum = previous_apk(tag, releases())
    stamp = fingerprint(tag)
    name, code, reuse = tag[1:], 1, False
    if previous:
        with tempfile.TemporaryDirectory() as tmp:
            apk = Path(tmp) / android_asset(tag)
            gh(
                "release",
                "download",
                previous,
                "--repo",
                REPOSITORY,
                "--pattern",
                apk.name,
                "--dir",
                tmp,
            )
            require(digest(apk) == checksum, "Previous APK digest mismatch")
            verify_signature(apk)
            old_name, old_code, old_stamp = identity(apk, previous)
            reuse = old_stamp == stamp
            if reuse:
                CANDIDATE.parent.mkdir(exist_ok=True)
                shutil.copyfile(apk, CANDIDATE)
                name, code = old_name, old_code
            else:
                code = old_code + 1
    require(code <= MAX_CODE, "Android version code exhausted")
    print(f"{'Reuse' if reuse else 'Build'} {android_asset(tag)} {name} ({code})")
    output(previous=checksum, name=name, code=code, reuse=str(reuse).lower())


def build(tag: str) -> None:
    variant = "preview" if android_channel(tag) == "preview" else "release"
    assets = ANDROID / "app/build/generated/shipping"
    assets.mkdir(parents=True, exist_ok=True)
    (assets / STAMP).write_text(fingerprint(tag))
    subprocess.run(
        [
            "python3",
            "terminal-core/build.py",
            *[opt for abi in ABIS.split(",") for opt in ("--abi", abi)],
        ],
        cwd=ANDROID,
        check=True,
    )
    subprocess.run(
        [
            "./gradlew",
            f":app:assemble{variant.capitalize()}",
            f"-Pabis={ABIS}",
            f"-PbuildNumber={os.environ['ANDROID_CODE']}",
            f"-PshippingVersion={tag[1:]}",
            f"-PreleaseAssets={assets}",
        ],
        cwd=ANDROID,
        env={**os.environ, "MOBILE_GOOGLE_PUSH": "1"},
        check=True,
    )
    CANDIDATE.parent.mkdir(exist_ok=True)
    shutil.copyfile(
        ANDROID / f"app/build/outputs/apk/{variant}/app-{variant}-unsigned.apk",
        CANDIDATE,
    )


def verify(tag: str) -> None:
    apk = OUTPUT / android_asset(tag)
    verify_signature(apk)
    name, code, stamp = identity(apk, tag)
    require(
        (name, code, stamp)
        == (
            os.environ["ANDROID_VERSION"],
            int(os.environ["ANDROID_CODE"]),
            fingerprint(tag),
        ),
        "Signed APK does not match the release plan",
    )
    checksum = digest(apk)
    if name != tag[1:]:
        require(checksum == os.environ["ANDROID_PREVIOUS"], "Reused APK changed")
    subprocess.run([tool("zipalign"), "-c", "-P", "16", "4", apk], check=True)
    subprocess.run(
        [
            "make",
            "mobile-apk-check",
            "mobile-google-push-apk-check",
            "mobile-page-size-check",
            "mobile-release-permissions-check",
            "MOBILE_GOOGLE_PUSH=1",
            f"MOBILE_APK={apk}",
        ],
        cwd=ROOT,
        check=True,
    )
    output(sha256=checksum)


if __name__ == "__main__":
    commands = {"plan": plan, "build": build, "verify": verify}
    parser = argparse.ArgumentParser()
    parser.add_argument("command", choices=commands)
    commands[parser.parse_args().command](os.environ["GITHUB_REF_NAME"])
