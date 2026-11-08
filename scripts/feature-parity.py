"""Keep every build of a workspace crate in one feature configuration.

Cargo only turns on the features a dev-dependency asks for when the build includes test targets.
A dev-dependency that enables features on a workspace member therefore gives that member, and every
crate that depends on it, a second configuration: `cargo nextest run --workspace` compiles one,
`cargo run -p caudra-docgen` or `cargo nextest run -p <crate>` another. Test hooks that other crates'
tests need go behind `#[cfg(debug_assertions)]` instead.
"""

import json
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DEV = "dev"
BANNED_FEATURE = "test-support"
DEFAULT_FEATURE = "default"
FIX = "gate the test hooks on #[cfg(debug_assertions)] instead"


def metadata(root: Path) -> dict:
    return json.loads(
        subprocess.run(
            ["cargo", "metadata", "--no-deps", "--format-version", "1", "--offline"],
            cwd=root,
            stdout=subprocess.PIPE,
            text=True,
            check=True,
        ).stdout
    )


def problems(packages: list[dict], root: Path) -> list[str]:
    members = {package["name"]: package for package in packages}
    found = []
    for package in packages:
        manifest = Path(package["manifest_path"]).relative_to(root)
        if BANNED_FEATURE in package["features"]:
            found.append(f"{manifest}: declares the `{BANNED_FEATURE}` feature; {FIX}")
        normal_defaults = {
            dependency["name"]: dependency["uses_default_features"]
            for dependency in package["dependencies"]
            if dependency["kind"] != DEV
        }
        for dependency in package["dependencies"]:
            name = dependency["name"]
            if dependency["kind"] != DEV or name not in members:
                continue
            if dependency["features"]:
                features = ", ".join(dependency["features"])
                found.append(
                    f"{manifest}: dev-dependency {name} turns on {features}, so {name} and "
                    f"every crate above it build twice; {FIX}"
                )
            has_defaults = bool(members[name]["features"].get(DEFAULT_FEATURE))
            if (
                has_defaults
                and dependency["uses_default_features"]
                and normal_defaults.get(name, True) is False
            ):
                found.append(
                    f"{manifest}: dev-dependency {name} turns on its default features, which "
                    f"the normal dependency leaves off; {FIX}"
                )
    return found


def main() -> int:
    found = problems(metadata(ROOT)["packages"], ROOT)
    for problem in found:
        print(problem, file=sys.stderr)
    return 1 if found else 0


if __name__ == "__main__":
    sys.exit(main())
