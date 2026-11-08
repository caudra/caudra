"""Run Clippy on the packages a change touches, for `make lint`.

Takes the changed files the way `changed-tests.py` does and lints only the packages that own them,
not their dependents: a dependent's own code did not change, and a broken call into a changed API
fails the `make test` build. A change that can reach every package, or a file no package owns, lints
the whole workspace, as `make lint-all` and CI always do. Arguments go to Cargo before `--`, and
`CARGO` names the Cargo command.
"""

import json
import os
import runpy
import shlex
import subprocess
import sys
from pathlib import Path

CHANGED = runpy.run_path(str(Path(__file__).with_name("changed-tests.py")))
FullRun = CHANGED["FullRun"]
CLIPPY = ("clippy", "--tests")
WHOLE_WORKSPACE = ("--workspace",)
DENY_WARNINGS = ("--", "-D", "warnings")
FEATURES_FLAG = "--features"
PREFIX = "make lint:"


def direct_dependencies(cargo: list[str], root: Path) -> dict[str, set[str]]:
    metadata = subprocess.run(
        [*cargo, "metadata", "--no-deps", "--format-version", "1"],
        cwd=root,
        stdout=subprocess.PIPE,
        text=True,
        check=True,
    ).stdout
    return {
        package["name"]: {dependency["name"] for dependency in package["dependencies"]}
        for package in json.loads(metadata)["packages"]
    }


def reachable_features(
    arguments: list[str], selected: set[str], dependencies: dict[str, set[str]]
) -> list[str]:
    """`arguments` without the `--features package/feature` entries no selected package can take.

    Cargo refuses `package/feature` unless a selected package is `package` or depends on it."""
    kept = []
    remaining = iter(arguments)
    for argument in remaining:
        if argument != FEATURES_FLAG:
            kept.append(argument)
            continue
        features = [
            feature
            for feature in next(remaining, "").split(",")
            if "/" not in feature
            or any(
                feature.split("/")[0] == name
                or feature.split("/")[0] in dependencies[name]
                for name in selected
            )
        ]
        if features:
            kept += [FEATURES_FLAG, ",".join(features)]
    return kept


def selection(
    cargo: list[str], root: Path, base: str | None, arguments: list[str]
) -> list[str]:
    """The package and feature arguments for Clippy over the change."""
    try:
        top, paths = CHANGED["changed_files"](
            root, base or CHANGED["default_base"](root)
        )
        CHANGED["check_partial_run"](paths)
        owners = CHANGED["owners"](
            top, paths, CHANGED["workspace_packages"](cargo, root)
        )
    except FullRun as reason:
        print(f"{PREFIX} {reason}, linting the whole workspace", file=sys.stderr)
        return [*WHOLE_WORKSPACE, *arguments]
    print(f"{PREFIX} linting {', '.join(sorted(owners))}", file=sys.stderr)
    packages = [argument for name in sorted(owners) for argument in ("-p", name)]
    return [
        *packages,
        *reachable_features(arguments, owners, direct_dependencies(cargo, root)),
    ]


def main() -> int:
    cargo = shlex.split(os.environ.get("CARGO", "cargo"))
    arguments = selection(cargo, Path.cwd(), os.environ.get("TEST_BASE"), sys.argv[1:])
    command = [*cargo, *CLIPPY, *arguments, *DENY_WARNINGS]
    return subprocess.run(command, check=False).returncode


if __name__ == "__main__":
    sys.exit(main())
