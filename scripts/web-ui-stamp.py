#!/usr/bin/env python3
"""Stamp a built web UI with the digest of the sources it was built from.

`caudra-serve/build.rs` embeds the web UI that `CAUDRA_WEB_UI_DIST` names only
when its stamp matches the checked-out sources and the workspace version. The
input list and the stamp's file name are read from `caudra-serve/src/stamp.rs`,
which computes the same digest in Rust, so the two cannot drift apart.
"""

import argparse
import hashlib
import re
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
STAMP_SOURCE = ROOT / "caudra-serve" / "src" / "stamp.rs"
WEB = ROOT / "caudra-serve" / "web"
MANIFEST = ROOT / "Cargo.toml"
INPUTS = re.compile(r"FRONTEND_INPUTS: \[&str; \d+\] = \[(.*?)\];", re.DOTALL)
STAMP_FILE = re.compile(r'STAMP_FILE: &str = "([^"]+)";')
INDEX = "index.html"
QUOTED = re.compile(r'"([^"]+)"')


def stamp_consts(source: str) -> tuple[list[str], str]:
    inputs = INPUTS.search(source)
    stamp = STAMP_FILE.search(source)
    if inputs is None or stamp is None:
        raise SystemExit(
            f"{STAMP_SOURCE} no longer defines FRONTEND_INPUTS and STAMP_FILE"
        )
    return QUOTED.findall(inputs.group(1)), stamp.group(1)


def workspace_version(manifest: Path) -> str:
    with manifest.open("rb") as file:
        return tomllib.load(file)["workspace"]["package"]["version"]


def sources_digest(web: Path, inputs: list[str], version: str) -> str:
    files = []
    for name in inputs:
        path = web / name
        if path.is_dir():
            files += [
                found.relative_to(web).as_posix()
                for found in path.rglob("*")
                if not found.is_dir()
            ]
        else:
            files.append(name)
    listing = "".join(
        f"{hashlib.sha256((web / file).read_bytes()).hexdigest()}  {file}\n"
        for file in sorted(files)
    )
    listing += f"version  {version}\n"
    return hashlib.sha256(listing.encode()).hexdigest()


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("dist", type=Path, help="the directory `bun run build` wrote")
    parser.add_argument("--web", type=Path, default=WEB, help="the web UI sources")
    parser.add_argument(
        "--manifest",
        type=Path,
        default=MANIFEST,
        help="the workspace Cargo.toml that names the version",
    )
    args = parser.parse_args()
    inputs, stamp_file = stamp_consts(STAMP_SOURCE.read_text())
    if not (args.dist / INDEX).is_file():
        raise SystemExit(f"{args.dist} holds no built web UI")
    digest = sources_digest(args.web, inputs, workspace_version(args.manifest))
    (args.dist / stamp_file).write_text(f"{digest}\n")
    print(digest)


if __name__ == "__main__":
    main()
