"""Sign the final Apple Silicon Caudra executable, or check a packaged copy."""

import argparse
import fcntl
import json
import os
import plistlib
import re
import subprocess
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CODESIGN = "/usr/bin/codesign"
ENTITLEMENTS = ROOT / "scripts/caudra.entitlements"
# Little-endian MH_MAGIC_64, CPU_TYPE_ARM64. Never sign a cross-build for another host.
ARM64_MACHO = bytes.fromhex("cf fa ed fe 0c 00 00 01")


def signed(binary: Path) -> bool:
    display = subprocess.run(
        [CODESIGN, "--display", "--entitlements", "-", "--xml", binary],
        capture_output=True,
        check=False,
    )
    return (
        display.returncode == 0
        and bool(display.stdout)
        and plistlib.loads(display.stdout) == {"com.apple.security.hypervisor": True}
        and subprocess.run(
            [CODESIGN, "--verify", "--strict", binary], check=False
        ).returncode
        == 0
    )


def sign(binary: Path) -> None:
    # Concurrent nextest workers share CARGO_BIN_EXE_caudra. codesign replaces the
    # inode, so serialize the check and signature on the stable parent directory.
    directory = os.open(binary.parent, os.O_RDONLY)
    try:
        fcntl.flock(directory, fcntl.LOCK_EX)
        if not signed(binary):
            subprocess.run(
                [
                    CODESIGN,
                    "--force",
                    "--sign",
                    "-",
                    "--entitlements",
                    ENTITLEMENTS,
                    binary,
                ],
                check=True,
            )
            if not signed(binary):
                sys.exit(f"{binary}: failed to sign with the hypervisor entitlement")
    finally:
        os.close(directory)


def verify(binary: Path) -> None:
    if not signed(binary):
        sys.exit(f"{binary}: missing hypervisor entitlement or invalid signature")
    packages = tomllib.loads((ROOT / "Cargo.lock").read_text())["package"]
    version = next(p["version"] for p in packages if p["name"] == "microsandbox")
    headers = subprocess.check_output(["otool", "-l", binary], text=True)
    section = re.search(
        r"sectname __msbver\s+segname __TEXT\s+addr \S+\s+size (\S+)\s+offset (\d+)",
        headers,
    )
    if not section:
        sys.exit(f"{binary}: missing __TEXT,__msbver section")
    with binary.open("rb") as file:
        file.seek(int(section[2]))
        if (
            int(section[1], 0) != len(version)
            or file.read(len(version)) != version.encode()
        ):
            sys.exit(f"{binary}: expected microsandbox {version}")
    capabilities = json.loads(subprocess.check_output([binary, "__launch-protocol"]))
    if 2 not in capabilities["protocols"]:
        sys.exit(f"{binary}: missing microsandbox launch protocol 2")


def apple_silicon(binary: Path) -> bool:
    with binary.open("rb") as file:
        return file.read(len(ARM64_MACHO)) == ARM64_MACHO


def cargo_build() -> None:
    for line in sys.stdin:
        message = json.loads(line)
        if message["reason"] == "build-finished" and message["success"]:
            return
        if message.get("executable") and message["target"]["kind"] == ["bin"]:
            binary = Path(message["executable"])
            if binary.name == "caudra" and apple_silicon(binary):
                sign(binary)
    # macOS ships GNU Make 3.81, which ignores .SHELLFLAGS and thus pipefail.
    sys.exit("Cargo build did not complete successfully")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--verify", action="store_true", help="check without signing")
    mode.add_argument("--cargo", action="store_true", help="read Cargo build messages")
    mode.add_argument("--run", nargs=argparse.REMAINDER, help="Cargo target runner")
    parser.add_argument("binary", type=Path, nargs="?")
    args = parser.parse_args()
    if args.cargo:
        return cargo_build()
    if args.run:
        binary = Path(args.run[0])
        if binary.name == "caudra":
            sign(binary)
        os.execv(binary, args.run)
    if args.binary is None:
        parser.error("expected a binary path")
    binary = args.binary.absolute()
    if not apple_silicon(binary):
        sys.exit(f"{binary}: expected an Apple Silicon executable")
    if args.verify:
        verify(binary)
    else:
        sign(binary)


if __name__ == "__main__":
    main()
