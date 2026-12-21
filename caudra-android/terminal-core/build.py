#!/usr/bin/env python3
"""Build the terminal core for the Android app into generated/.

kotlin    UniFFI Kotlin bindings, from a host build, into generated/kotlin, and the host library, without
          debug info, into generated/host/<jna-platform>/ for JVM unit tests. Needs no NDK.
android   The release library for each ABI into generated/jniLibs/<abi>, checked for 16 KB pages, and
          the notices of every package it is built from into generated/resources/licenses/terminal-core.
all       Both (default).
"""

import argparse
import gzip
import hashlib
import io
import json
import os
import platform
import re
import shutil
import struct
import subprocess
import sys
import tarfile
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parent
REPOSITORY = ROOT.parent.parent
GENERATED = ROOT / "generated"
TOOLCHAIN = "+1.100.1"
NDK_VERSION = "27.1.12297006"
MIN_SDK = 24
PACKAGE = "caudra-terminal-core"
LIBRARY = "caudra_terminal_core"
ABIS = {"arm64-v8a": "aarch64-linux-android", "x86_64": "x86_64-linux-android"}
ELF_MACHINES = {"arm64-v8a": 183, "x86_64": 62}
PAGE_SIZE = 16384
PT_LOAD = 1
ALLOWED_NEEDED = {"libc.so", "libdl.so", "libm.so"}
EXPORTED_SYMBOL = f"uniffi_{LIBRARY}_fn_constructor_terminalemulator_new"
LICENSES_DIR = GENERATED / "resources" / "licenses" / "terminal-core"
JNA_LICENSE = REPOSITORY / "THIRD_PARTY_LICENSES" / "JNA.txt"
SUPPLEMENTS = REPOSITORY / "THIRD_PARTY_LICENSES" / "dependencies" / "provenance.json"
RUST_RUNTIME_FILES = (
    "COPYRIGHT-library.html",
    "licenses/Apache-2.0.txt",
    "licenses/MIT.txt",
    "licenses/BSD-2-Clause.txt",
    "licenses/LLVM-exception.txt",
    "licenses/Unicode-3.0.txt",
)
PERMISSIVE = {
    "MIT",
    "Apache-2.0",
    "BSD-2-Clause",
    "BSD-3-Clause",
    "ISC",
    "Zlib",
    "Unlicense",
    "Unicode-3.0",
    "Unicode-DFS-2016",
    "BSL-1.0",
    "CC0-1.0",
}
# UniFFI's license: file-level copyleft, shipped with its complete source.
SOURCE_SHIPPED = {"MPL-2.0"}
LICENSE_EXCEPTIONS = {"LLVM-exception"}
NOTICE_NAME = re.compile(r"licen[cs]e|copying|copyright|notice|authors|patents", re.IGNORECASE)
HOST_STRIP = 'profile.dev.strip="debuginfo"'
CLEARED_ENV = ("RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS", "CARGO_BUILD_RUSTFLAGS", "CARGO_BUILD_TARGET")


class BuildError(Exception):
    pass


def cargo_env():
    env = {key: value for key, value in os.environ.items() if key not in CLEARED_ENV}
    # The repository's dev-dylib wrapper is for its own workspace, not this one.
    env["CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER"] = ""
    return env


def cargo(arguments, offline, env=None, capture=False, config=()):
    command = ["cargo", TOOLCHAIN, *(option for value in config for option in ("--config", value)), *arguments, "--locked", *(["--offline"] if offline else [])]
    print("+", " ".join(command), flush=True)
    result = subprocess.run(
        command, cwd=ROOT, env=env or cargo_env(), check=True, text=True, stdout=subprocess.PIPE if capture else None
    )
    return result.stdout


def host_library():
    system = platform.system()
    machine = platform.machine().lower()
    arch = {"x86_64": "x86-64", "amd64": "x86-64", "arm64": "aarch64", "aarch64": "aarch64"}.get(machine, machine)
    if system == "Darwin":
        return f"lib{LIBRARY}.dylib", f"darwin-{arch}"
    if system == "Linux":
        return f"lib{LIBRARY}.so", f"linux-{arch}"
    raise BuildError(f"host {system} is not supported for binding generation")


def kotlin(offline):
    cargo(["build", "--features", "bindgen", "--lib", "--bin", "uniffi-bindgen"], offline, config=[HOST_STRIP])
    library_name, jna_platform = host_library()
    library = ROOT / "target" / "debug" / library_name
    output = GENERATED / "kotlin"
    shutil.rmtree(output, ignore_errors=True)
    subprocess.run(
        [ROOT / "target" / "debug" / "uniffi-bindgen", "generate", library, "--language", "kotlin",
         "--out-dir", output, "--no-format"],
        cwd=ROOT, check=True,
    )
    host = GENERATED / "host"
    shutil.rmtree(host, ignore_errors=True)
    (host / jna_platform).mkdir(parents=True)
    shutil.copy2(library, host / jna_platform / library_name)
    print(f"Kotlin bindings in {output}, host library in {host / jna_platform}")


def ndk_bin(ndk):
    hosts = sorted((ndk / "toolchains" / "llvm" / "prebuilt").glob("*"))
    if not hosts:
        raise BuildError(f"{ndk} holds no LLVM toolchain; install it with sdkmanager \"ndk;{NDK_VERSION}\"")
    return hosts[0] / "bin"


def android_env(triple, tools):
    key = triple.replace("-", "_")
    clang = tools / f"{triple}{MIN_SDK}-clang"
    if not clang.exists():
        raise BuildError(f"{clang} is missing")
    env = cargo_env()
    env[f"CC_{key}"] = str(clang)
    env[f"AR_{key}"] = str(tools / "llvm-ar")
    env[f"CARGO_TARGET_{key.upper()}_LINKER"] = str(clang)
    env[f"CARGO_TARGET_{key.upper()}_RUSTFLAGS"] = f"-C link-arg=-Wl,-z,max-page-size={PAGE_SIZE}"
    return env


def check_elf(path, abi, tools):
    data = path.read_bytes()
    if data[:4] != b"\x7fELF" or data[4] != 2 or data[5] != 1:
        raise BuildError(f"{path}: not a 64-bit little-endian ELF")
    machine = struct.unpack_from("<H", data, 18)[0]
    if machine != ELF_MACHINES[abi]:
        raise BuildError(f"{path}: ELF machine {machine}, expected {ELF_MACHINES[abi]} for {abi}")
    header_offset = struct.unpack_from("<Q", data, 32)[0]
    header_size, header_count = struct.unpack_from("<HH", data, 54)
    alignments = []
    for index in range(header_count):
        header = header_offset + index * header_size
        if struct.unpack_from("<I", data, header)[0] == PT_LOAD:
            alignments.append(struct.unpack_from("<Q", data, header + 48)[0])
    if not alignments or min(alignments) < PAGE_SIZE:
        raise BuildError(f"{path}: LOAD alignments {alignments} are below {PAGE_SIZE}")
    report = subprocess.run([tools / "llvm-readelf", "--needed-libs", path], check=True, text=True,
                            stdout=subprocess.PIPE).stdout
    needed = set(re.findall(r"^\s+(\S+\.so\S*)$", report, re.MULTILINE))
    if not needed <= ALLOWED_NEEDED:
        raise BuildError(f"{path}: links {sorted(needed - ALLOWED_NEEDED)} beyond {sorted(ALLOWED_NEEDED)}")
    symbols = subprocess.run([tools / "llvm-nm", "-D", "--defined-only", path], check=True, text=True,
                             stdout=subprocess.PIPE).stdout
    if EXPORTED_SYMBOL not in symbols:
        raise BuildError(f"{path}: does not export {EXPORTED_SYMBOL}")
    print(f"{path.relative_to(ROOT)}: {len(data)} bytes, LOAD aligned to {min(alignments)}, needs {sorted(needed)}")


def android(offline, ndk, abis):
    tools = ndk_bin(ndk)
    jni_libs = GENERATED / "jniLibs"
    shutil.rmtree(jni_libs, ignore_errors=True)
    for abi in abis:
        triple = ABIS[abi]
        cargo(["build", "--release", "--lib", "--target", triple], offline, android_env(triple, tools))
        destination = jni_libs / abi / f"lib{LIBRARY}.so"
        destination.parent.mkdir(parents=True)
        shutil.copy2(ROOT / "target" / triple / "release" / f"lib{LIBRARY}.so", destination)
        check_elf(destination, abi, tools)
    notices(offline, [ABIS[abi] for abi in abis])


def license_tokens(expression):
    return re.findall(r"\(|\)|[A-Za-z0-9.+-]+", expression.replace("/", " OR "))


def satisfiable(expression, accepted):
    """Whether the SPDX expression can be met using only the accepted licenses."""
    tokens = license_tokens(expression)
    position = 0

    def peek():
        return tokens[position] if position < len(tokens) else None

    def take():
        nonlocal position
        position += 1
        return tokens[position - 1]

    def primary():
        token = take()
        if token == "(":
            value = disjunction()
            if take() != ")":
                raise BuildError(f"unbalanced license expression {expression!r}")
            return value
        if peek() == "WITH":
            take()
            return token in accepted and take() in LICENSE_EXCEPTIONS
        return token in accepted

    def conjunction():
        value = primary()
        while peek() == "AND":
            take()
            value = primary() and value
        return value

    def disjunction():
        value = conjunction()
        while peek() == "OR":
            take()
            value = conjunction() or value
        return value

    allowed = disjunction()
    if position != len(tokens):
        raise BuildError(f"unparsed license expression {expression!r}")
    return allowed


def distributed_packages(offline, triple):
    metadata = json.loads(
        cargo(["metadata", "--format-version", "1", "--filter-platform", triple], offline, capture=True)
    )
    packages = {package["id"]: package for package in metadata["packages"]}
    nodes = {node["id"]: node for node in metadata["resolve"]["nodes"]}
    root = metadata["resolve"]["root"]
    seen, pending = set(), [root]
    while pending:
        current = pending.pop()
        if current in seen:
            continue
        seen.add(current)
        pending += [
            dependency["pkg"]
            for dependency in nodes[current]["deps"]
            if any(kind["kind"] is None for kind in dependency["dep_kinds"])
        ]
    return [packages[identifier] for identifier in seen - {root}]


def lock_checksums():
    lock = tomllib.loads((ROOT / "Cargo.lock").read_text())
    return {(package["name"], package["version"]): package.get("checksum") for package in lock["package"]}


def supplemental_licenses():
    provenance = json.loads(SUPPLEMENTS.read_text())
    return {
        (entry["name"], entry["version"], entry["checksum"]): entry["license_files"] + entry["notice_files"]
        for entry in provenance["packages"]
    }


def legal_files(package, checksum, supplements):
    directory = Path(package["manifest_path"]).parent
    files = sorted(path for path in directory.iterdir() if path.is_file() and NOTICE_NAME.search(path.name))
    if package.get("license_file"):
        files.append(directory / package["license_file"])
    if not files:
        files = [REPOSITORY / path for path in supplements.get((package["name"], package["version"], checksum), [])]
    if not files:
        raise BuildError(f"{package['name']} {package['version']} ships no license text and has no reviewed supplement")
    return files


def source_archive(directory, destination):
    buffer = io.BytesIO()
    with tarfile.open(fileobj=buffer, mode="w") as archive:
        for path in sorted(directory.rglob("*")):
            if not path.is_file() or path.name == ".cargo-ok":
                continue
            info = tarfile.TarInfo(f"{directory.name}/{path.relative_to(directory).as_posix()}")
            info.size = path.stat().st_size
            info.mode = 0o644
            with path.open("rb") as source:
                archive.addfile(info, source)
    destination.write_bytes(gzip.compress(buffer.getvalue(), mtime=0))


def digest(data):
    return hashlib.sha256(data).hexdigest()


def notices(offline, triples):
    checksums = lock_checksums()
    supplements = supplemental_licenses()
    packages = {}
    for triple in triples:
        for package in distributed_packages(offline, triple):
            packages.setdefault(package["id"], package)
    shutil.rmtree(LICENSES_DIR, ignore_errors=True)
    (LICENSES_DIR / "sources").mkdir(parents=True)
    texts = {}
    records = []
    errors = []
    for package in sorted(packages.values(), key=lambda package: (package["name"], package["version"])):
        label = f"{package['name']} {package['version']}"
        expression = package.get("license")
        try:
            if not expression or not satisfiable(expression, PERMISSIVE | SOURCE_SHIPPED):
                raise BuildError(f"{label}: license {expression!r} is neither permissive nor source-shipped")
            checksum = checksums.get((package["name"], package["version"]))
            record = {"name": package["name"], "version": package["version"], "license": expression,
                      "source": package["source"], "checksum": checksum, "notices": []}
            for path in legal_files(package, checksum, supplements):
                data = path.read_bytes()
                texts.setdefault(digest(data), (data, []))[1].append(f"{label} ({path.name})")
                record["notices"].append(digest(data))
            if not satisfiable(expression, PERMISSIVE):
                archive = LICENSES_DIR / "sources" / f"{package['name']}-{package['version']}.tar.gz"
                source_archive(Path(package["manifest_path"]).parent, archive)
                record["source_archive"] = f"sources/{archive.name}"
            records.append(record)
        except BuildError as error:
            errors.append(str(error))
    if errors:
        shutil.rmtree(LICENSES_DIR)
        raise BuildError("Notices not written:\n" + "\n".join(errors))

    sysroot = Path(subprocess.run(["rustc", TOOLCHAIN, "--print", "sysroot"], check=True, text=True,
                                  stdout=subprocess.PIPE).stdout.strip()) / "share" / "doc" / "rust"
    for name in RUST_RUNTIME_FILES:
        if not (sysroot / name).is_file():
            raise BuildError(f"{sysroot / name} is missing")
        destination = LICENSES_DIR / "rust" / name
        destination.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(sysroot / name, destination)
    if not JNA_LICENSE.is_file():
        raise BuildError(f"{JNA_LICENSE} is missing")
    data = JNA_LICENSE.read_bytes()
    texts.setdefault(digest(data), (data, []))[1].append("JNA, which loads this library")

    lines = [
        "THIRD-PARTY NOTICES for libcaudra_terminal_core.so",
        "",
        f"Targets: {', '.join(triples)}",
        "Packages compiled into the library, the Rust standard library, and JNA.",
        "MPL-2.0 packages: their complete source is in sources/ beside this file.",
        "Rust standard library: its notices are in rust/ beside this file.",
        "",
        "PACKAGES",
        "",
    ]
    lines += [f"{record['name']} {record['version']}: {record['license']}" for record in records]
    for key, (data, users) in sorted(texts.items(), key=lambda item: item[1][1][0]):
        lines += ["", "=" * 78, *users, "-" * 78, data.decode("utf-8", errors="replace")]
    notices_text = "\n".join(lines).encode()
    (LICENSES_DIR / "THIRD_PARTY_NOTICES.txt").write_bytes(notices_text)
    manifest = {
        "library": f"lib{LIBRARY}.so",
        "targets": triples,
        "packages": records,
        "files": {
            path.relative_to(LICENSES_DIR).as_posix(): digest(path.read_bytes())
            for path in sorted(LICENSES_DIR.rglob("*")) if path.is_file()
        },
    }
    (LICENSES_DIR / "manifest.json").write_text(json.dumps(manifest, indent=1) + "\n")
    print(f"Notices for {len(records)} packages in {LICENSES_DIR.relative_to(ROOT)}")


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("step", nargs="?", choices=("all", "kotlin", "android"), default="all")
    parser.add_argument("--abi", action="append", choices=sorted(ABIS), help="ABI to build, repeatable (default: all)")
    parser.add_argument("--offline", action="store_true", help="pass --offline to Cargo")
    default_ndk = Path(os.environ.get("ANDROID_HOME", Path.home() / "Android" / "sdk")) / "ndk" / NDK_VERSION
    parser.add_argument("--ndk", type=Path, default=default_ndk, help=f"NDK directory (default: {default_ndk})")
    arguments = parser.parse_args()
    try:
        if arguments.step in ("all", "kotlin"):
            kotlin(arguments.offline)
        if arguments.step in ("all", "android"):
            android(arguments.offline, arguments.ndk, arguments.abi or sorted(ABIS))
    except (BuildError, subprocess.CalledProcessError) as error:
        sys.exit(str(error))


if __name__ == "__main__":
    main()
