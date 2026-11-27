"""Bound the build caches under a Cargo target directory.

Cargo keeps every unit it compiles in `<profile>/build/<package>/<unit hash>`, and rustc keeps an
incremental cache for each in `<profile>/incremental/<crate>-<hash>`. Neither ever removes an entry
that later builds stopped using. Entries idle past `IDLE_SECONDS` go, then the least recently used
until the total fits the limit. Anything used within `ACTIVE_SECONDS` stays, and a profile whose
build lock a running Cargo holds is skipped.

Nothing ranks a unit as replaced by a newer one of the same package: Cargo also builds parallel
units that only differ outside the fingerprint, such as a member checked by clippy, whose
`RUSTC_WORKSPACE_WRAPPER` goes into the unit hash. A replaced unit is never read again, so it ages
out first anyway.

A unit's last use is the latest change to it or read of its fingerprint files. Cargo reads those on
every fresh build, and even a `relatime` mount records a read once a day.
"""

import argparse
import os
import shutil
import sys
import time
from contextlib import ExitStack
from dataclasses import dataclass
from pathlib import Path

try:
    import fcntl
except ImportError:
    fcntl = None

ROOT = Path(__file__).resolve().parent.parent
LIMIT_VARIABLE = "TARGET_CACHE_SIZE"
DEFAULT_LIMIT = "40G"
SIZE_UNITS = {"K": 1 << 10, "M": 1 << 20, "G": 1 << 30, "T": 1 << 40}
GIB = SIZE_UNITS["G"]
IDLE_SECONDS = 2 * 24 * 60 * 60
ACTIVE_SECONDS = 60 * 60
PROFILE_PATTERNS = ("*", "*/*")
PROFILE_MARKER = ".cargo-lock"
BUILD_LOCK = ".cargo-build-lock"


@dataclass(frozen=True)
class Entry:
    path: Path
    used_at: float
    size: int


def parse_size(text: str) -> int:
    text = text.strip().upper()
    unit = SIZE_UNITS.get(text[-1:], 1)
    number = text[:-1] if text[-1:] in SIZE_UNITS else text
    try:
        return int(float(number) * unit)
    except ValueError:
        raise argparse.ArgumentTypeError(
            f"invalid size {text!r}; expected bytes or a K, M, G or T suffix"
        ) from None


def tree_size(path: Path) -> int:
    total = 0
    for directory, _, files in os.walk(path):
        for name in files:
            try:
                status = os.lstat(os.path.join(directory, name))
            except FileNotFoundError:
                continue
            total += status.st_size // status.st_nlink
    return total


def unit_used_at(unit: Path) -> float:
    times = [unit.stat().st_mtime]
    fingerprint = unit / "fingerprint"
    if fingerprint.is_dir():
        for path in fingerprint.iterdir():
            status = path.stat()
            times.append(status.st_mtime)
            if path.suffix != ".json":
                times.append(status.st_atime)
    return max(times)


def units(profile: Path) -> list[Entry]:
    found = []
    for unit in profile.glob("build/*/*"):
        if not unit.is_dir():
            continue
        try:
            used_at = unit_used_at(unit)
        except FileNotFoundError:
            continue
        found.append(Entry(unit, used_at, tree_size(unit)))
    return found


def incremental_caches(profile: Path) -> list[Entry]:
    found = []
    for path in profile.glob("incremental/*"):
        try:
            used_at = path.stat().st_mtime
        except FileNotFoundError:
            continue
        if path.is_dir():
            found.append(Entry(path, used_at, tree_size(path)))
    return found


def profiles(target: Path) -> list[Path]:
    return sorted(
        {
            marker.parent
            for pattern in PROFILE_PATTERNS
            for marker in target.glob(f"{pattern}/{PROFILE_MARKER}")
        }
    )


def locked(stack: ExitStack, profile: Path) -> bool:
    if fcntl is None:
        return True
    descriptor = os.open(profile / BUILD_LOCK, os.O_RDWR | os.O_CREAT, 0o644)
    stack.callback(os.close, descriptor)
    try:
        fcntl.flock(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except BlockingIOError:
        return False
    return True


def doomed(found: list[Entry], limit: int, now: float) -> list[Entry]:
    total = sum(entry.size for entry in found)
    chosen = []
    stale = [entry for entry in found if now - entry.used_at >= ACTIVE_SECONDS]
    for entry in sorted(stale, key=lambda entry: entry.used_at):
        if now - entry.used_at < IDLE_SECONDS and total <= limit:
            break
        chosen.append(entry)
        total -= entry.size
    return chosen


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument(
        "--target-dir",
        type=Path,
        default=Path(os.environ.get("CARGO_TARGET_DIR") or ROOT / "target"),
    )
    parser.add_argument(
        "--limit",
        type=parse_size,
        default=os.environ.get(LIMIT_VARIABLE) or DEFAULT_LIMIT,
        help=f"total size to keep (default ${LIMIT_VARIABLE} or {DEFAULT_LIMIT})",
    )
    arguments = parser.parse_args()
    if not arguments.target_dir.is_dir():
        return
    with ExitStack() as stack:
        found = []
        for profile in profiles(arguments.target_dir):
            if not locked(stack, profile):
                print(
                    f"Skipped {profile}: a running Cargo build holds its lock",
                    file=sys.stderr,
                )
                continue
            found += units(profile) + incremental_caches(profile)
        removed = doomed(found, arguments.limit, time.time())
        for entry in removed:
            shutil.rmtree(entry.path, ignore_errors=True)
    if removed:
        freed = sum(entry.size for entry in removed) / GIB
        print(f"Removed {len(removed)} cached build entries ({freed:.1f} GiB)")


if __name__ == "__main__":
    main()
