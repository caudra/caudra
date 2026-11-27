# Run by githooks/post-checkout <prev> <new> <branch-flag>: seed a fresh linked worktree's target/ from the
# main checkout. The QuickJS guest, TypeScript bundle and tree-sitter guest are copied whole: their stamps
# hold no paths, so `make js-guest syntax-guest` keeps them until the guest sources differ.
# Registry crates' artifacts are relocatable, so the new checkout reuses them; path crates (workspace
# members, vendor/) are skipped because checkout gives their sources new mtimes and Cargo rebuilds them.
# Cargo keeps each build unit in <profile>/build/<package>/<hash>/ with fingerprint/, out/, and, for a build
# script run, run/. Cargo rewrites fingerprint/ and run/ in place, and a build script run's out/ is its
# OUT_DIR, so those are copied. rustc replaces other outputs by rename, so hard links are safe; dep-info
# (*.d) is rewritten in place and copied.
import errno
import json
import os
import re
import shutil
import subprocess
import sys
from pathlib import Path

NULL_SHA = "0" * 40
GUEST_DIRS = ("js-guest", "syntax-guest")
PROFILES = ("debug",)
UNITS = "build"
OUTPUTS = "out"
BUILD_SCRIPT_RUN = "run"
OLD_LAYOUT_ENTRY = re.compile(r"-[0-9a-f]{16}$")
REWRITTEN_IN_PLACE = ".d"


def git(*args: str) -> Path:
    return Path(subprocess.check_output(["git", *args], text=True).strip()).resolve()


def path_crates(root: Path) -> set[str]:
    metadata = json.loads(
        subprocess.check_output(
            ["cargo", "metadata", "--offline", "--format-version", "1"],
            cwd=root,
            text=True,
            stderr=subprocess.DEVNULL,
        )
    )
    return {
        normalized(package["name"])
        for package in metadata["packages"]
        if package["source"] is None
    }


def normalized(name: str) -> str:
    return name.replace("-", "_")


def registry_units(units: Path, local: set[str]) -> list[Path]:
    return [
        unit
        for package in sorted(units.iterdir())
        if package.is_dir()
        and not OLD_LAYOUT_ENTRY.search(package.name)
        and normalized(package.name) not in local
        for unit in sorted(package.iterdir())
        if unit.is_dir()
    ]


def can_hard_link(source: Path, destination: Path) -> bool:
    probe = destination / ".post-checkout-probe"
    try:
        os.link(source, probe)
    except OSError as error:
        if error.errno == errno.EXDEV:
            return False
        raise
    probe.unlink()
    return True


def seed_unit(source: Path, destination: Path) -> None:
    if (source / BUILD_SCRIPT_RUN).is_dir():
        shutil.copytree(source, destination, symlinks=True)
        return
    destination.mkdir(parents=True)
    for entry in source.iterdir():
        if entry.name != OUTPUTS:
            copy(entry, destination / entry.name)
    if not (source / OUTPUTS).is_dir():
        return
    (destination / OUTPUTS).mkdir()
    for artifact in (source / OUTPUTS).iterdir():
        target = destination / OUTPUTS / artifact.name
        if artifact.is_file() and not artifact.name.endswith(REWRITTEN_IN_PLACE):
            os.link(artifact, target)
        else:
            copy(artifact, target)


def copy(source: Path, destination: Path) -> None:
    if source.is_dir():
        shutil.copytree(source, destination, symlinks=True)
    else:
        shutil.copy2(source, destination, follow_symlinks=False)


def seed_profile(source: Path, destination: Path, local: set[str]) -> int | None:
    units = registry_units(source / UNITS, local)
    (destination / UNITS).mkdir(parents=True)
    probe = next(
        (
            artifact
            for unit in units
            if (unit / OUTPUTS).is_dir()
            for artifact in (unit / OUTPUTS).iterdir()
            if artifact.is_file()
        ),
        None,
    )
    if probe is None or not can_hard_link(probe, destination / UNITS):
        return None
    for unit in units:
        seed_unit(unit, destination / UNITS / unit.parent.name / unit.name)
    return len(units)


def main() -> None:
    if sys.argv[1] != NULL_SHA:
        return
    main_root = git("rev-parse", "--git-common-dir").parent
    here = git("rev-parse", "--show-toplevel")
    if main_root == here:
        return
    source, destination = main_root / "target", here / "target"
    for guest in GUEST_DIRS:
        if (source / guest).is_dir() and not (destination / guest).exists():
            shutil.copytree(source / guest, destination / guest, symlinks=True)
            print(f"post-checkout: seeded target/{guest} from {main_root}")
    local = path_crates(here)
    for profile in PROFILES:
        if not (source / profile / UNITS).is_dir() or (destination / profile).exists():
            continue
        seeded = seed_profile(source / profile, destination / profile, local)
        if seeded is None:
            print(
                f"post-checkout: {here} is on another mount, target/{profile} not seeded"
            )
        else:
            print(
                f"post-checkout: hard-linked {seeded} registry build units into target/{profile}"
            )


if __name__ == "__main__":
    try:
        main()
    except (OSError, subprocess.CalledProcessError, ValueError) as error:
        print(f"post-checkout: target seeding skipped: {error}", file=sys.stderr)
