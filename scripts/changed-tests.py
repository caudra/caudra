"""Run the tests that a change can reach, for `make test`.

Lists the files changed since the merge base with `TEST_BASE`, else the branch's upstream, else
`main`, plus uncommitted and untracked files. Each file maps to the workspace package whose manifest
directory holds it, the deepest one winning, or to the package whose tests read it at run time
when `RUNTIME_READERS` lists its directory. Then nextest runs the tests of those packages and of
every package that depends on them. A change that can reach every package, or a file no package
owns, runs the full suite. Arguments go to nextest, and `CARGO` names the Cargo command.
"""

import json
import os
import shlex
import subprocess
import sys
from pathlib import Path, PurePosixPath

DEFAULT_BASE = "main"
UPSTREAM = "@{upstream}"
FULL_RUN_NAMES = (
    "Cargo.lock",
    "Cargo.toml",
    "build.rs",
    "clippy.toml",
    "rust-toolchain.toml",
)
FULL_RUN_DIRS = (
    ".cargo/",
    ".config/",
    "scripts/",
    "workcell/crates/js-guest/",
    "workcell/crates/syntax-guest/",
)
RUNTIME_READERS = {
    ".caudra/hooks/": "caudra-agent",
}
NEXTEST_RUN = ("nextest", "run", "--workspace")
PREFIX = "make test:"


class FullRun(Exception):
    """Why the change needs the full suite."""


def git(root: Path, *args: str) -> str:
    try:
        result = subprocess.run(
            ["git", *args], cwd=root, capture_output=True, text=True, check=False
        )
    except OSError as error:
        raise FullRun(f"git is unavailable ({error})") from error
    if result.returncode != 0:
        raise FullRun(f"git {' '.join(args)} failed ({result.stderr.strip()})")
    return result.stdout


def null_separated(output: str) -> list[str]:
    return [path for path in output.split("\0") if path]


def default_base(root: Path) -> str:
    try:
        return git(root, "rev-parse", "--abbrev-ref", UPSTREAM).strip()
    except FullRun:
        return DEFAULT_BASE


def changed_files(root: Path, base: str) -> tuple[Path, list[str]]:
    """The git top level, and the paths under it that differ from the merge base with `base`."""
    top = Path(git(root, "rev-parse", "--show-toplevel").strip())
    merge_base = git(top, "merge-base", "HEAD", base).strip()
    tracked = git(top, "diff", "--name-only", "--no-renames", "-z", merge_base)
    untracked = git(top, "ls-files", "--others", "--exclude-standard", "-z")
    return top, sorted({*null_separated(tracked), *null_separated(untracked)})


def check_partial_run(paths: list[str]) -> None:
    if not paths:
        raise FullRun("no changes since the merge base")
    for path in paths:
        if PurePosixPath(path).name in FULL_RUN_NAMES or path.startswith(FULL_RUN_DIRS):
            raise FullRun(f"{path} can affect every package")


def workspace_packages(cargo: list[str], root: Path) -> dict[str, Path]:
    metadata = subprocess.run(
        [*cargo, "metadata", "--no-deps", "--format-version", "1"],
        cwd=root,
        stdout=subprocess.PIPE,
        text=True,
        check=True,
    ).stdout
    return {
        package["name"]: Path(package["manifest_path"]).resolve().parent
        for package in json.loads(metadata)["packages"]
    }


def owning_package(path: Path, packages: dict[str, Path]) -> str | None:
    owners = [
        (len(directory.parts), name)
        for name, directory in packages.items()
        if path.is_relative_to(directory)
    ]
    return max(owners)[1] if owners else None


def runtime_reader(path: str) -> str | None:
    """The package whose tests read `path` at run time, which no manifest directory shows."""
    return next(
        (name for prefix, name in RUNTIME_READERS.items() if path.startswith(prefix)),
        None,
    )


def owners(top: Path, paths: list[str], packages: dict[str, Path]) -> set[str]:
    """The packages owning `paths`."""
    found = set()
    for path in paths:
        owner = runtime_reader(path) or owning_package(top / path, packages)
        if owner is None:
            raise FullRun(f"{path} belongs to no workspace package")
        found.add(owner)
    return found


def nextest_filter(top: Path, paths: list[str], packages: dict[str, Path]) -> str:
    """The filterset over the packages owning `paths` and their reverse dependencies."""
    return " | ".join(f"rdeps({name})" for name in sorted(owners(top, paths, packages)))


def selection(cargo: list[str], root: Path, base: str | None) -> list[str]:
    """The nextest filter arguments for the change, empty for the full suite."""
    try:
        top, paths = changed_files(root, base or default_base(root))
        check_partial_run(paths)
        expression = nextest_filter(top, paths, workspace_packages(cargo, root))
    except FullRun as reason:
        print(f"{PREFIX} {reason}, running the full suite", file=sys.stderr)
        return []
    print(f"{PREFIX} running {expression}", file=sys.stderr)
    return ["-E", expression]


def main() -> int:
    cargo = shlex.split(os.environ.get("CARGO", "cargo"))
    filter_args = selection(cargo, Path.cwd(), os.environ.get("TEST_BASE"))
    command = [*cargo, *NEXTEST_RUN, *filter_args, *sys.argv[1:]]
    return subprocess.run(command, check=False).returncode


if __name__ == "__main__":
    sys.exit(main())
