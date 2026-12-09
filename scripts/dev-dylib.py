"""Write or remove `.cargo/dev-dylib.toml`, which `.cargo/config.toml` includes when it exists.

On a `*-linux-gnu` host, test binaries above caudra-agent link it and its dependencies from one
shared library, `dev-dylib`, instead of each carrying a copy of several hundred megabytes. The
file names the rustc wrapper in `scripts/dev-dylib/`, which Cargo runs for workspace members
only. It sets the `caudra_dev_dylib` cfg that turns on that dev-dependency, and names the linker
wrapper beside it, which makes the library linkable. Release builds never link it.

Elsewhere, or with `DEV_DYLIB=0`, the file goes, and every binary links its dependencies
statically. Adding or removing the file rebuilds the workspace members once; dependencies build
the same either way.
"""

import os
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CONFIG = ROOT / ".cargo" / "dev-dylib.toml"
SWITCH_VARIABLE = "DEV_DYLIB"
SUPPORTED_HOST_SUFFIX = "-linux-gnu"
HOST_PREFIX = "host: "
TEMPLATE = """\
# Written by scripts/dev-dylib.py, which `make` runs. Remove it with DEV_DYLIB=0.
[build]
rustc-workspace-wrapper = "scripts/dev-dylib/rustc"
"""


def host_triple() -> str:
    version = subprocess.run(
        ["rustc", "-vV"], cwd=ROOT, check=True, capture_output=True, text=True
    ).stdout
    return next(
        line.removeprefix(HOST_PREFIX)
        for line in version.splitlines()
        if line.startswith(HOST_PREFIX)
    )


def wanted_config() -> str | None:
    if os.environ.get(SWITCH_VARIABLE, "1") == "0":
        return None
    if not host_triple().endswith(SUPPORTED_HOST_SUFFIX):
        return None
    return TEMPLATE


def main() -> None:
    wanted = wanted_config()
    current = CONFIG.read_text() if CONFIG.exists() else None
    if wanted == current:
        return
    if wanted is None:
        CONFIG.unlink()
        print(
            f"removed {CONFIG.relative_to(ROOT)}; the next build rebuilds workspace members once"
        )
    else:
        CONFIG.write_text(wanted)
        print(
            f"wrote {CONFIG.relative_to(ROOT)}: test binaries link dev-dylib; "
            "the next build rebuilds workspace members once"
        )


if __name__ == "__main__":
    main()
