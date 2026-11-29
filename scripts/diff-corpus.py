#!/usr/bin/env python3
"""Mine before/after file pairs from a git repository's history.

The pairs feed the syntax-aware diff engine's evaluation. History is walked
along first parents from `--rev`, newest first, and every file a commit
modified is read on both sides through one `git cat-file --batch` process.
The output is a function of the repository and the arguments alone, so a
re-run produces byte-identical files.
"""

import argparse
import json
import re
import subprocess
from collections import Counter
from collections.abc import Iterator
from dataclasses import dataclass
from enum import StrEnum
from pathlib import Path
from typing import IO, Self
from urllib.parse import urlsplit, urlunsplit

LANGUAGES = {
    "rs": "rust",
    "ts": "typescript",
    "tsx": "tsx",
    "js": "javascript",
    "jsx": "jsx",
    "mjs": "javascript",
    "cjs": "javascript",
    "py": "python",
    "go": "go",
    "java": "java",
    "c": "c",
    "h": "cpp",
    "cpp": "cpp",
    "cc": "cpp",
    "hpp": "cpp",
    "cs": "csharp",
    "rb": "ruby",
    "php": "php",
    "kt": "kotlin",
    "scala": "scala",
    "swift": "swift",
    "lua": "lua",
    "sh": "bash",
    "bash": "bash",
    "css": "css",
    "html": "html",
    "json": "json",
    "yaml": "yaml",
    "yml": "yaml",
    "toml": "toml",
    "md": "markdown",
    "ex": "elixir",
    "exs": "elixir",
    "dart": "dart",
    "zig": "zig",
    "nix": "nix",
    "sql": "sql",
    "tf": "hcl",
    "hcl": "hcl",
    "proto": "proto",
    "xml": "xml",
    "csproj": "xml",
    "cmake": "cmake",
    "mk": "make",
    "dockerfile": "containerfile",
    "gleam": "gleam",
    "bzl": "starlark",
    "cu": "cuda",
    "cuh": "cuda",
    "m": "objc",
    "mm": "objc",
    "kts": "kotlin",
    "tla": "tlaplus",
    "typ": "typst",
    "astro": "astro",
}
FILENAMES = {
    "BUILD": "bzl",
    "BUILD.bazel": "bzl",
    "MODULE.bazel": "bzl",
    "CMakeLists.txt": "cmake",
    "Containerfile": "dockerfile",
    "Dockerfile": "dockerfile",
    "GNUmakefile": "mk",
    "Makefile": "mk",
    "makefile": "mk",
}
LICENSE_FILES = ("LICENSE", "LICENSE.md", "LICENSE.txt", "COPYING")
PREFERRED_REMOTE = "origin"
COMMIT_MARKER = "\x01"
SHORT_SHA_LEN = 12
MANIFEST = "manifest.jsonl"
OWNED_FILE = re.compile(rf"[0-9a-f]{{{SHORT_SHA_LEN}}}-\d+\.(before|after)\.[a-z]+")
CHUNK_BYTES = 1 << 16
DEFAULT_OUT = "target/diff-corpus"
DEFAULT_PER_LANGUAGE = 200
DEFAULT_MAX_BYTES = 1 << 20
DEFAULT_REV = "HEAD"


class Skip(StrEnum):
    MISSING = "missing"
    TOO_LARGE = "too-large"
    BINARY = "binary"
    NOT_UTF8 = "not-utf8"
    IDENTICAL = "identical"
    UNSAFE_PATH = "unsafe-path"


@dataclass(frozen=True)
class Candidate:
    commit: str
    parent: str
    path: str
    ext: str

    @property
    def lang(self) -> str:
        return LANGUAGES[self.ext]


@dataclass(frozen=True)
class Pair:
    candidate: Candidate
    stem: str
    before: bytes
    after: bytes


def git(repo: Path, *args: str) -> str:
    return subprocess.run(
        ["git", "-C", str(repo), *args], check=True, capture_output=True, text=True
    ).stdout.strip()


def language_ext(path: str) -> str | None:
    if ext := FILENAMES.get(path.rpartition("/")[2]):
        return ext
    _, dot, ext = path.rpartition(".")
    ext = ext.lower()
    return ext if dot and "/" not in ext and ext in LANGUAGES else None


def nul_tokens(stream: IO[bytes]) -> Iterator[str]:
    pending = b""
    while chunk := stream.read(CHUNK_BYTES):
        *tokens, pending = (pending + chunk).split(b"\0")
        for token in tokens:
            yield token.decode("utf-8", "surrogateescape")
    if pending:
        yield pending.decode("utf-8", "surrogateescape")


def candidates(repo: Path, rev: str) -> Iterator[Candidate]:
    log = subprocess.Popen(
        [
            "git",
            "-C",
            str(repo),
            "log",
            "--first-parent",
            "--no-merges",
            "--diff-filter=M",
            "--name-only",
            "--no-renames",
            "-z",
            f"--format={COMMIT_MARKER}%H %P",
            rev,
            "--",
        ],
        stdout=subprocess.PIPE,
    )
    assert log.stdout is not None
    try:
        commit = parent = None
        paths: list[str] = []
        for token in nul_tokens(log.stdout):
            if token.startswith(COMMIT_MARKER):
                yield from commit_candidates(commit, parent, paths)
                commit, *parents = token.removeprefix(COMMIT_MARKER).split()
                parent = parents[0] if parents else None
                paths = []
            elif token := token.removeprefix("\n"):
                paths.append(token)
        yield from commit_candidates(commit, parent, paths)
    finally:
        log.kill()
        log.wait()


def commit_candidates(
    commit: str | None, parent: str | None, paths: list[str]
) -> Iterator[Candidate]:
    if commit is None or parent is None:
        return
    for path in sorted(paths):
        if ext := language_ext(path):
            yield Candidate(commit, parent, path, ext)


class BlobReader:
    def __init__(self, repo: Path, max_bytes: int):
        self.max_bytes = max_bytes
        self.process = subprocess.Popen(
            ["git", "-C", str(repo), "cat-file", "--batch"],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
        )

    def __enter__(self) -> Self:
        return self

    def __exit__(self, *_: object) -> None:
        assert self.process.stdin is not None
        self.process.stdin.close()
        self.process.wait()

    def read(self, rev: str, path: str) -> bytes | Skip:
        stdin, stdout = self.process.stdin, self.process.stdout
        assert stdin is not None and stdout is not None
        stdin.write(f"{rev}:{path}\n".encode("utf-8", "surrogateescape"))
        stdin.flush()
        fields = stdout.readline().rstrip(b"\n").rsplit(b" ", 2)
        if len(fields) != 3 or not fields[2].isdigit():
            return Skip.MISSING
        size = int(fields[2])
        if size > self.max_bytes:
            while size:
                size -= len(stdout.read(min(size, CHUNK_BYTES)))
            stdout.read(1)
            return Skip.TOO_LARGE
        body = stdout.read(size)
        stdout.read(1)
        return body if fields[1] == b"blob" else Skip.MISSING


def classify(before: bytes | Skip, after: bytes | Skip) -> Skip | None:
    for side in (before, after):
        if isinstance(side, Skip):
            return side
    assert isinstance(before, bytes) and isinstance(after, bytes)
    if b"\0" in before or b"\0" in after:
        return Skip.BINARY
    try:
        before.decode()
        after.decode()
    except UnicodeDecodeError:
        return Skip.NOT_UTF8
    return Skip.IDENTICAL if before == after else None


def mine(
    repo: Path, rev: str, per_language: int, max_bytes: int
) -> Iterator[Pair | Skip]:
    kept: Counter[str] = Counter()
    per_commit: Counter[str] = Counter()
    open_languages = set(LANGUAGES.values())
    with BlobReader(repo, max_bytes) as blobs:
        for candidate in candidates(repo, rev):
            if not open_languages:
                return
            if candidate.lang not in open_languages:
                continue
            if "\n" in candidate.path:
                yield Skip.UNSAFE_PATH
                continue
            before = blobs.read(candidate.parent, candidate.path)
            after = blobs.read(candidate.commit, candidate.path)
            if skip := classify(before, after):
                yield skip
                continue
            assert isinstance(before, bytes) and isinstance(after, bytes)
            index = per_commit[candidate.commit]
            per_commit[candidate.commit] += 1
            stem = f"{candidate.commit[:SHORT_SHA_LEN]}-{index}"
            yield Pair(candidate, stem, before, after)
            kept[candidate.lang] += 1
            if kept[candidate.lang] == per_language:
                open_languages.discard(candidate.lang)


def remote_url(repo: Path) -> str | None:
    remotes = git(repo, "remote").split()
    if not remotes:
        return None
    name = PREFERRED_REMOTE if PREFERRED_REMOTE in remotes else min(remotes)
    url = git(repo, "remote", "get-url", name)
    parts = urlsplit(url)
    if parts.scheme and parts.hostname and (parts.username or parts.password):
        host = parts.hostname + (f":{parts.port}" if parts.port else "")
        url = urlunsplit(parts._replace(netloc=host))
    return url


def repo_name(repo: Path, remote: str | None) -> str:
    if remote:
        return re.split(r"[/:]", remote.rstrip("/"))[-1].removesuffix(".git")
    return Path(git(repo, "rev-parse", "--show-toplevel")).name


def license_line(blobs: BlobReader, rev: str) -> str | None:
    for name in LICENSE_FILES:
        text = blobs.read(rev, name)
        if isinstance(text, bytes):
            for line in text.decode("utf-8", "replace").splitlines():
                if line.strip():
                    return line.strip()
    return None


def clear_owned(out: Path) -> None:
    (out / MANIFEST).unlink(missing_ok=True)
    for lang in set(LANGUAGES.values()):
        directory = out / lang
        if not directory.is_dir():
            continue
        for file in directory.iterdir():
            if file.is_file() and OWNED_FILE.fullmatch(file.name):
                file.unlink()
        if not any(directory.iterdir()):
            directory.rmdir()


def write_pair(out: Path, pair: Pair, source: dict[str, str | None]) -> str:
    candidate = pair.candidate
    (out / candidate.lang).mkdir(exist_ok=True)
    before = f"{candidate.lang}/{pair.stem}.before.{candidate.ext}"
    after = f"{candidate.lang}/{pair.stem}.after.{candidate.ext}"
    (out / before).write_bytes(pair.before)
    (out / after).write_bytes(pair.after)
    row = {
        **source,
        "commit": candidate.commit,
        "parent": candidate.parent,
        "path": candidate.path,
        "lang": candidate.lang,
        "before": before,
        "after": after,
        "before_bytes": len(pair.before),
        "after_bytes": len(pair.after),
    }
    return json.dumps(row, sort_keys=True)


def summary(pairs: Counter[str], skips: Counter[Skip]) -> str:
    lines = [f"pairs: {pairs.total()}"]
    lines += [f"  {lang}: {count}" for lang, count in sorted(pairs.items())]
    lines.append(f"skipped: {skips.total()}")
    lines += [f"  {reason}: {count}" for reason, count in sorted(skips.items())]
    return "\n".join(lines)


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--repo", type=Path, required=True)
    parser.add_argument("--out", type=Path, default=Path(DEFAULT_OUT))
    parser.add_argument("--per-language", type=int, default=DEFAULT_PER_LANGUAGE)
    parser.add_argument("--max-bytes", type=int, default=DEFAULT_MAX_BYTES)
    parser.add_argument(
        "--license", help="SPDX id; defaults to the LICENSE file's first line"
    )
    parser.add_argument("--rev", default=DEFAULT_REV)
    return parser.parse_args()


def main() -> None:
    args = parse_args()
    rev = git(args.repo, "rev-parse", "--verify", f"{args.rev}^{{commit}}")
    remote = remote_url(args.repo)
    with BlobReader(args.repo, args.max_bytes) as blobs:
        license_id = args.license or license_line(blobs, rev)
    source = {
        "repo": repo_name(args.repo, remote),
        "remote": remote,
        "license": license_id,
    }
    clear_owned(args.out)
    args.out.mkdir(parents=True, exist_ok=True)
    rows: list[tuple[str, str, str]] = []
    skips: Counter[Skip] = Counter()
    for found in mine(args.repo, rev, args.per_language, args.max_bytes):
        if isinstance(found, Skip):
            skips[found] += 1
            continue
        rows.append(
            (found.candidate.lang, found.stem, write_pair(args.out, found, source))
        )
    manifest = "".join(f"{row}\n" for *_, row in sorted(rows))
    (args.out / MANIFEST).write_text(manifest, encoding="utf-8")
    print(summary(Counter(lang for lang, *_ in rows), skips))


if __name__ == "__main__":
    main()
