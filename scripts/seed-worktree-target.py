# Run by githooks/post-checkout <prev> <new> <branch-flag>: seed a fresh linked worktree's target/ from the
# main checkout. The QuickJS guest and TypeScript bundle are copied whole: their stamps hold no paths, so
# `make js-guest` keeps them until the guest sources differ.
# Registry crates' artifacts are relocatable, so the new checkout reuses them; path crates (workspace
# members, vendor/) are skipped because checkout gives their sources new mtimes and Cargo rebuilds them.
# rustc replaces outputs by rename, so hard links are safe; dep-info (*.d) is rewritten in place and copied.
import errno
import json
import os
import re
import shutil
import subprocess
import sys
from pathlib import Path

NULL_SHA = "0" * 40
JS_GUEST_DIR = "js-guest"
PROFILES = ("debug",)
HASH_SUFFIX = re.compile(r"-[0-9a-f]{16}(?:\..*)?$")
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
    names = set()
    for package in metadata["packages"]:
        if package["source"] is None:
            names.add(package["name"])
            names.update(target["name"] for target in package["targets"])
    return {name.replace("-", "_") for name in names}


def crate_of(entry: str) -> str:
    return HASH_SUFFIX.sub("", entry).removeprefix("lib").replace("-", "_")


def registry_entries(directory: Path, local: set[str]) -> list[str]:
    return [entry for entry in os.listdir(directory) if crate_of(entry) not in local]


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


def seed_profile(source: Path, destination: Path, local: set[str]) -> int | None:
    deps = registry_entries(source / "deps", local)
    (destination / "deps").mkdir(parents=True)
    if not deps or not can_hard_link(source / "deps" / deps[0], destination / "deps"):
        return None
    for kind in (".fingerprint", "build"):
        for entry in registry_entries(source / kind, local):
            shutil.copytree(
                source / kind / entry, destination / kind / entry, symlinks=True
            )
    for entry in deps:
        artifact = source / "deps" / entry
        if not artifact.is_file():
            continue
        if entry.endswith(REWRITTEN_IN_PLACE):
            shutil.copy2(artifact, destination / "deps" / entry)
        else:
            os.link(artifact, destination / "deps" / entry)
    return len(deps)


def main() -> None:
    if sys.argv[1] != NULL_SHA:
        return
    main_root = git("rev-parse", "--git-common-dir").parent
    here = git("rev-parse", "--show-toplevel")
    if main_root == here:
        return
    source, destination = main_root / "target", here / "target"
    if (source / JS_GUEST_DIR).is_dir() and not (destination / JS_GUEST_DIR).exists():
        shutil.copytree(
            source / JS_GUEST_DIR, destination / JS_GUEST_DIR, symlinks=True
        )
        print(f"post-checkout: seeded target/{JS_GUEST_DIR} from {main_root}")
    local = path_crates(here)
    for profile in PROFILES:
        if not (source / profile / "deps").is_dir() or (destination / profile).exists():
            continue
        seeded = seed_profile(source / profile, destination / profile, local)
        if seeded is None:
            print(
                f"post-checkout: {here} is on another mount, target/{profile} not seeded"
            )
        else:
            print(
                f"post-checkout: hard-linked {seeded} registry artifacts into target/{profile}"
            )


if __name__ == "__main__":
    try:
        main()
    except (OSError, subprocess.CalledProcessError, ValueError) as error:
        print(f"post-checkout: target seeding skipped: {error}", file=sys.stderr)
