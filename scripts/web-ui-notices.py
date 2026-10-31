#!/usr/bin/env python3
"""Copy what attribution reads from the web UI's node_modules, and nothing else.

Release jobs embed a web UI that one CI job built, so they have no
node_modules of their own. `build-attribution.py --features web-ui` reads
every package's `package.json` and its license files there; this copies
exactly those, keeping their paths, so a release job can unpack them under
`caudra-serve/web/node_modules` and write the notices without bun.
"""

import argparse
import runpy
import shutil
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
LICENSE_NAME = runpy.run_path(str(ROOT / "scripts" / "build-attribution.py"))[
    "LICENSE_NAME"
]
NODE_MODULES = "node_modules"
MANIFEST = "package.json"


def notice_paths(node_modules: Path) -> list[Path]:
    found = []
    for manifest in node_modules.rglob(MANIFEST):
        if manifest.is_symlink():
            continue
        package = manifest.parent
        found.append(manifest)
        for entry in package.iterdir():
            if entry.is_symlink() or not LICENSE_NAME.search(entry.name):
                continue
            found += sorted(entry.rglob("*")) if entry.is_dir() else [entry]
    return sorted({path for path in found if path.is_file()})


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument(
        "web", type=Path, help="the web UI directory bun installed into"
    )
    parser.add_argument("output", type=Path, help="where the copied node_modules goes")
    args = parser.parse_args()
    node_modules = args.web / NODE_MODULES
    if not node_modules.is_dir():
        raise SystemExit(f"{node_modules} is missing: run make web first")
    copied = notice_paths(node_modules)
    for path in copied:
        target = args.output / path.relative_to(node_modules)
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(path, target)
    print(f"copied {len(copied)} files")


if __name__ == "__main__":
    main()
