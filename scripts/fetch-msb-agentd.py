"""Fetches the pinned microsandbox guest agent that caudra-computer embeds through
microsandbox-filesystem, checks its digest, and caches it as target/msb-agentd/agentd-<arch>."""

import argparse
import platform
import shutil
import tempfile
import urllib.request
from pathlib import Path

from wasm_guest_build import sha256

ROOT = Path(__file__).resolve().parent.parent
MICROSANDBOX_VERSION = "0.8.5"
URL = (
    "https://github.com/superradcompany/microsandbox/releases/download/"
    f"v{MICROSANDBOX_VERSION}/agentd-{{arch}}"
)
# From the release's checksums.sha256.
SHA256 = {
    "x86_64": "5e808aca14716a167337276f35a8b162fe583eccf96a08aad0e2d0907490c6a6",
    "aarch64": "fb5b4f29377935ab657135eabd08f8e89ca81f9755f142d874f5b1e9c9b356df",
}
# The guest agent runs inside the VM, so a host reports its CPU under other names.
ARCH_ALIASES = {"amd64": "x86_64", "arm64": "aarch64"}
FETCH_TIMEOUT_SECONDS = 120


def normalize_arch(arch: str) -> str:
    arch = arch.lower()
    arch = ARCH_ALIASES.get(arch, arch)
    if arch not in SHA256:
        known = ", ".join(sorted(SHA256))
        raise SystemExit(f"no microsandbox guest agent for {arch}; known: {known}")
    return arch


def fetch(arch: str, root: Path) -> Path:
    destination = root / f"agentd-{arch}"
    expected = SHA256[arch]
    if destination.is_file() and sha256(destination) == expected:
        return destination
    url = URL.format(arch=arch)
    root.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile(dir=root, delete=False) as staged:
        staged_path = Path(staged.name)
    try:
        with (
            urllib.request.urlopen(url, timeout=FETCH_TIMEOUT_SECONDS) as response,
            staged_path.open("wb") as file,
        ):
            shutil.copyfileobj(response, file)
        actual = sha256(staged_path)
        if actual != expected:
            raise RuntimeError(f"{url} has sha256 {actual}, expected {expected}")
        staged_path.chmod(0o755)
        staged_path.replace(destination)
    finally:
        staged_path.unlink(missing_ok=True)
    return destination


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--arch",
        default=platform.machine(),
        help="guest CPU: x86_64 or aarch64 (default: this machine's)",
    )
    parser.add_argument("--root", type=Path, default=ROOT / "target" / "msb-agentd")
    args = parser.parse_args()
    agentd = fetch(normalize_arch(args.arch), args.root.resolve())
    print(f"msb-agentd {MICROSANDBOX_VERSION}: {agentd}")


if __name__ == "__main__":
    main()
