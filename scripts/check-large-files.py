import argparse
import fnmatch
import subprocess
import sys
from dataclasses import dataclass

KIB = 1 << 10
MIB = 1 << 20
BINARY_LIMIT = 256 * KIB
SIZE_LIMIT = 8 * MIB
NUL_SCAN_BYTES = 8000
ALLOWLIST = "scripts/large-files-allowlist.txt"
COMMENT = "#"
PROGRAM = "check-large-files"


@dataclass(frozen=True)
class Blob:
    sha: str
    path: str
    size: int


def git(*args: str, stdin: str | None = None) -> str:
    return subprocess.run(
        ["git", *args], input=stdin, capture_output=True, text=True, check=True
    ).stdout


def is_null(sha: str) -> bool:
    return not sha.strip("0")


def exists(sha: str) -> bool:
    probe = subprocess.run(
        ["git", "cat-file", "-e", sha], capture_output=True, check=False
    )
    return probe.returncode == 0


def new_blobs(tip: str, exclude: list[str]) -> list[Blob]:
    paths: dict[str, str] = {}
    for line in git("rev-list", "--objects", tip, "--not", *exclude).splitlines():
        sha, _, path = line.partition(" ")
        if path:
            paths.setdefault(sha, path)
    if not paths:
        return []
    checked = git(
        "cat-file",
        "--batch-check=%(objectname) %(objecttype) %(objectsize)",
        stdin="\n".join(paths) + "\n",
    )
    blobs = []
    for line in checked.splitlines():
        sha, kind, size = line.split()
        if kind == "blob":
            blobs.append(Blob(sha, paths[sha], int(size)))
    return blobs


def is_binary(sha: str) -> bool:
    with subprocess.Popen(
        ["git", "cat-file", "blob", sha], stdout=subprocess.PIPE
    ) as process:
        head = process.stdout.read(NUL_SCAN_BYTES) if process.stdout else b""
        process.kill()
    return b"\0" in head


def allowlist(tip: str) -> list[str]:
    shown = subprocess.run(
        ["git", "show", f"{tip}:{ALLOWLIST}"],
        capture_output=True,
        text=True,
        check=False,
    )
    if shown.returncode:
        return []
    lines = (line.strip() for line in shown.stdout.splitlines())
    return [line for line in lines if line and not line.startswith(COMMENT)]


def human(size: int) -> str:
    return f"{size / MIB:.1f} MiB" if size >= MIB else f"{size // KIB} KiB"


def problem(blob: Blob) -> str | None:
    if blob.size > SIZE_LIMIT:
        return f"{human(blob.size)}, over the {human(SIZE_LIMIT)} limit for any file"
    if blob.size > BINARY_LIMIT and is_binary(blob.sha):
        return f"{human(blob.size)} binary, over the {human(BINARY_LIMIT)} limit for binary files"
    return None


def oversized(tip: str, exclude: list[str]) -> dict[Blob, str]:
    allowed = allowlist(tip)
    found = {}
    for blob in new_blobs(tip, exclude):
        if any(fnmatch.fnmatch(blob.path, pattern) for pattern in allowed):
            continue
        if reason := problem(blob):
            found[blob] = reason
    return found


def pre_push() -> dict[Blob, str]:
    found = {}
    for line in sys.stdin:
        _, local_sha, _, remote_sha = line.split()
        if is_null(local_sha):
            continue
        exclude = ["--remotes"]
        if not is_null(remote_sha) and exists(remote_sha):
            exclude.append(remote_sha)
        found |= oversized(local_sha, exclude)
    return found


def report(found: dict[Blob, str]) -> None:
    print(f"{PROGRAM}: {len(found)} file(s) over the size limits:", file=sys.stderr)
    for blob, reason in sorted(found.items(), key=lambda item: item[0].path):
        print(f"  {blob.path} (blob {blob.sha[:12]}): {reason}", file=sys.stderr)
    print(
        "Remove them from the commits, or list their paths in "
        f"{ALLOWLIST} if they belong in the repository. "
        "`git log --all --find-object=<blob>` shows the commits that add a blob.",
        file=sys.stderr,
    )


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Refuse new blobs over the repository's size limits."
    )
    modes = parser.add_subparsers(dest="mode", required=True)
    hook = modes.add_parser(
        "pre-push", help="Run as git's pre-push hook, reading refs on stdin."
    )
    hook.add_argument("destination", nargs="*", help="The remote and URL git passes.")
    span = modes.add_parser(
        "range", help="Check the objects HEAD adds over BASE (all zeros: everything)."
    )
    span.add_argument("base")
    span.add_argument("head")
    arguments = parser.parse_args()
    try:
        if arguments.mode == "pre-push":
            found = pre_push()
        else:
            base = arguments.base
            found = oversized(arguments.head, [] if is_null(base) else [base])
    except subprocess.CalledProcessError as error:
        print(f"{PROGRAM}: git failed: {error.stderr.strip()}", file=sys.stderr)
        return 1
    if found:
        report(found)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
