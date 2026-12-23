"""Builds the Caudra that runs inside a computer from this checkout, committed or not, and
installs it: a static Linux binary packed with its licenses, staged on this machine, and started
in one computer whose Sessions tab already has Caudra turned on. The computer keeps running."""

import argparse
import hashlib
import json
import os
import platform
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import time
import tomllib
import urllib.request
from pathlib import Path

from wasm_guest_build import sha256

ROOT = Path(__file__).resolve().parent.parent
PROFILE = "computer-node"
ZIG_VERSION = "0.14.1"
ZIG_URL = f"https://ziglang.org/download/{ZIG_VERSION}/zig-{{arch}}-linux-{ZIG_VERSION}.tar.xz"
# From https://ziglang.org/download/index.json.
ZIG_SHA256 = {
    "x86_64": "24aeeec8af16c381934a6cd7d95c807a8cb2cf7df9fa40d359aa884195c4716c",
    "aarch64": "f7a654acc967864f7a050ddacfaa778c7504a0eca8d2b678839c21eea47c992b",
}
FETCH_TIMEOUT_SECONDS = 120
# The same limit as MAX_BINARY in caudra-computer/src/microsandbox/node/artifact.rs.
MAX_BINARY = 640 << 20
COMPRESSION = 1
# Zig takes its own spelling of the target, so the one `cc` passes is dropped.
WRAPPER = """#!/bin/bash
args=()
for arg in "$@"; do
  case $arg in
    --target=*) ;;
    *) args+=("$arg") ;;
  esac
done
exec "{zig}" {tool} "${{args[@]}}"
"""
# Zig's musl has no renameat2, which SQLite and the Rust crates call.
RENAMEAT2 = """#include <sys/syscall.h>
#include <unistd.h>
int renameat2(int from, const char *old, int to, const char *new, unsigned flags) {
    return syscall(SYS_renameat2, from, old, to, new, flags);
}
"""
CXX_PROBE = "#include <string>\nint main(int n, char **v) { return std::string(v[0]).size() == n; }\n"
CXX_LIBRARIES = ("libc++abi.a", "libc++.a")


def run(*command, **options):
    return subprocess.run([str(part) for part in command], check=True, **options)


def fetch_zig(arch: str, root: Path) -> Path:
    directory = root / f"zig-{ZIG_VERSION}"
    if (directory / "zig").is_file():
        return directory / "zig"
    root.mkdir(parents=True, exist_ok=True)
    url = ZIG_URL.format(arch=arch)
    print(f"Fetching {url}", flush=True)
    with tempfile.TemporaryDirectory(dir=root) as staging:
        archive = Path(staging) / "zig.tar.xz"
        with (
            urllib.request.urlopen(url, timeout=FETCH_TIMEOUT_SECONDS) as response,
            archive.open("wb") as file,
        ):
            shutil.copyfileobj(response, file)
        actual = sha256(archive)
        if actual != ZIG_SHA256[arch]:
            raise SystemExit(f"{url} has sha256 {actual}, expected {ZIG_SHA256[arch]}")
        with tarfile.open(archive) as tar:
            tar.extractall(staging, filter="data")
        (Path(staging) / f"zig-{arch}-linux-{ZIG_VERSION}").replace(directory)
    return directory / "zig"


def toolchain(arch: str, root: Path) -> tuple[dict[str, str], list[str]]:
    """The C and C++ compilers of the musl target, and what its last link needs besides."""
    zig = fetch_zig(arch, root)
    tools = root / f"toolchain-{ZIG_VERSION}"
    target = f"{arch}-unknown-linux-musl"
    environment = {
        "ZIG_GLOBAL_CACHE_DIR": str(root / "zig-cache"),
        "ZIG_LOCAL_CACHE_DIR": str(root / "zig-cache"),
    }
    ready = tools / "ready"
    if not ready.is_file():
        shutil.rmtree(tools, ignore_errors=True)
        tools.mkdir()
        musl = f"-target {arch}-linux-musl"
        for name, tool in (("cc", f"cc {musl}"), ("c++", f"c++ {musl}"), ("ar", "ar")):
            wrapper = tools / name
            wrapper.write_text(WRAPPER.format(zig=zig, tool=tool))
            wrapper.chmod(0o755)
        (tools / "renameat2.c").write_text(RENAMEAT2)
        (tools / "probe.cc").write_text(CXX_PROBE)
        zig_environment = {**os.environ, **environment}
        run(
            tools / "cc",
            "-O2",
            "-fPIC",
            "-c",
            tools / "renameat2.c",
            "-o",
            tools / "renameat2.o",
            env=zig_environment,
        )
        link = run(
            tools / "c++",
            "-v",
            tools / "probe.cc",
            "-o",
            tools / "probe",
            env=zig_environment,
            capture_output=True,
            text=True,
        ).stderr
        libraries = [
            path
            for name in CXX_LIBRARIES
            for path in set(re.findall(rf"\S+/{re.escape(name)}", link))
        ]
        if len(libraries) != len(CXX_LIBRARIES):
            raise SystemExit(f"cannot find the C++ library in Zig's link:\n{link}")
        (tools / "libstdc++.a").write_text(f"GROUP ( {' '.join(libraries)} )\n")
        (tools / "libdl.a").write_bytes(b"!<arch>\n")
        ready.touch()
    variable = target.replace("-", "_")
    environment |= {
        f"CC_{variable}": str(tools / "cc"),
        f"CXX_{variable}": str(tools / "c++"),
        f"AR_{variable}": str(tools / "ar"),
        f"CFLAGS_{variable}": "-fPIC",
        f"CXXFLAGS_{variable}": "-fPIC",
        f"CARGO_TARGET_{variable.upper()}_LINKER": "rust-lld",
    }
    arguments = [
        "-L",
        f"native={tools}",
        "-C",
        f"link-arg={tools / 'renameat2.o'}",
        "-C",
        "link-arg=--icf=safe",
    ]
    return environment, arguments


def build(arch: str, root: Path) -> Path:
    environment, arguments = toolchain(arch, root)
    target = f"{arch}-unknown-linux-musl"
    cargo = os.environ.get("CARGO", "cargo").split()
    run(
        *cargo,
        "rustc",
        "--locked",
        "--profile",
        PROFILE,
        "--package",
        "caudra",
        "--bin",
        "caudra",
        "--target",
        target,
        "--",
        *arguments,
        cwd=ROOT,
        env={**os.environ, **environment},
    )
    output = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target"))
    binary = output / target / PROFILE / "caudra"
    size = binary.stat().st_size
    if size > MAX_BINARY:
        raise SystemExit(
            f"{binary} has {size >> 20} MiB, more than the {MAX_BINARY >> 20} MiB a computer takes"
        )
    return binary


def licenses(arch: str, directory: Path) -> Path:
    """The license bundle, written again only when what it describes changed."""
    inputs = [
        ROOT / "Cargo.lock",
        ROOT / "caudra-link/src/lib.rs",
        ROOT / "scripts/build-attribution.py",
        *sorted(ROOT.glob("workcell/crates/*-guest/Cargo.lock")),
        *(
            path
            for path in sorted((ROOT / "THIRD_PARTY_LICENSES").rglob("*"))
            if path.is_file()
        ),
        *(
            ROOT / path
            for path in subprocess.check_output(
                ["git", "ls-files", "Cargo.toml", "*/Cargo.toml"], cwd=ROOT, text=True
            ).splitlines()
        ),
    ]
    key = hashlib.sha256(arch.encode())
    for path in inputs:
        if path.is_file():
            key.update(sha256(path).encode())
    bundle = directory / f"licenses-{key.hexdigest()}"
    if not bundle.is_dir():
        for old in directory.glob("licenses-*"):
            shutil.rmtree(old)
        staged = directory / "staged-licenses"
        shutil.rmtree(staged, ignore_errors=True)
        run(
            sys.executable,
            "-B",
            ROOT / "scripts/build-attribution.py",
            "--manifest-path",
            "Cargo.toml",
            "--package",
            "caudra",
            "--target",
            f"{arch}-unknown-linux-musl",
            "--output-dir",
            staged,
            "--layout",
            "compact",
            cwd=ROOT,
        )
        staged.replace(bundle)
    return bundle


def pack(arch: str, binary: Path, bundle: Path, directory: Path) -> Path:
    version = tomllib.loads((ROOT / "Cargo.toml").read_text())["workspace"]["package"][
        "version"
    ]
    archive = directory / f"caudra-v{version}-{arch}-unknown-linux-musl.tar.gz"
    # Installing refuses the extended headers of tarfile's default format.
    with tarfile.open(
        archive, "w:gz", format=tarfile.USTAR_FORMAT, compresslevel=COMPRESSION
    ) as tar:
        tar.add(binary, "caudra")
        tar.add(bundle, "licenses")
    return archive


def find_computer(caudra: str, name: str) -> dict:
    listed = run(
        caudra, "computer", "list", "--json", stdout=subprocess.PIPE, text=True
    ).stdout
    for computer in map(json.loads, listed.splitlines()):
        if name in (computer["name"], computer["id"]):
            return computer
    raise SystemExit(f"This machine has no computer called {name}.")


def install(caudra: str, archive: Path, name: str | None) -> None:
    stage = [
        caudra,
        "computer",
        "update",
        "--stage-node",
        archive,
        "--sha256",
        sha256(archive),
    ]
    if name is not None:
        computer = find_computer(caudra, name)
        stage += ["--for-computer", computer["id"]]
        if computer["state"] == "running":
            stage += ["--restart-node", computer["lifecycle"]["revision"]]
    if subprocess.run([str(part) for part in stage], check=False).returncode != 0:
        raise SystemExit(
            f"{archive} was built but not installed. The first time, turn Caudra on in the computer's Sessions tab."
        )


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "computer",
        nargs="?",
        help="name or ID of the computer; without it the build is only staged",
    )
    parser.add_argument(
        "--caudra",
        default="caudra",
        help="the installed Caudra whose hub runs the computer",
    )
    arguments = parser.parse_args()
    arch = platform.machine()
    if sys.platform != "linux" or arch not in ZIG_SHA256:
        raise SystemExit(
            "Building Caudra for a computer needs an x86-64 or ARM64 Linux machine."
        )
    if arguments.computer:
        find_computer(arguments.caudra, arguments.computer)
    directory = ROOT / "target" / PROFILE
    directory.mkdir(parents=True, exist_ok=True)
    started = time.monotonic()

    def took(step: str) -> None:
        nonlocal started
        now = time.monotonic()
        print(f"{step} in {now - started:.0f}s", flush=True)
        started = now

    binary = build(arch, directory)
    took(f"Built {binary.stat().st_size >> 20} MiB")
    archive = pack(arch, binary, licenses(arch, directory), directory)
    took(f"Packed {archive.stat().st_size >> 20} MiB")
    install(arguments.caudra, archive, arguments.computer)
    took("Installed")


if __name__ == "__main__":
    main()
