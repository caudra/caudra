#!/usr/bin/env python3
"""Mine localization instances from the recent history of shallow clones.

Each instance is one focused commit: its message is the task, the production code files it
modified are the gold files, and its old-side hunk ranges let the runner find the gold definitions
at the parent revision.
"""

import argparse
import hashlib
import json
import os
import re
import subprocess
import sys
from pathlib import Path

# name -> (clone url, branch or None for the default branch, languages)
REPOS = {
    "caudra": (Path(__file__).resolve().parents[2].as_uri(), "main", {"rust", "ts"}),
    "zed": ("https://github.com/zed-industries/zed", None, {"rust"}),
    "codex": ("https://github.com/openai/codex", None, {"rust", "ts"}),
    "opencode": ("https://github.com/anomalyco/opencode", None, {"ts"}),
    "hermes-agent": ("https://github.com/nousresearch/hermes-agent", None, {"python"}),
    "unsloth": ("https://github.com/unslothai/unsloth", None, {"python"}),
    "vscode": ("https://github.com/microsoft/vscode", None, {"ts"}),
}
SPLIT_SALT = "caudra-sce-v1:"
HELDOUT_BELOW = 0x60
REQUIRED_SPLIT_LANGUAGES = {"rust", "ts"}
# Used only when the salted hash yields a split that is empty or lacks Rust or TypeScript.
# The hash split is in force today (held-out: zed, codex), so this table is dormant.
FALLBACK_SPLIT = {
    "caudra": "dev",
    "opencode": "dev",
    "hermes-agent": "dev",
    "vscode": "dev",
    "zed": "heldout",
    "codex": "heldout",
    "unsloth": "heldout",
}

DEFAULT_DEPTH = 400
DEFAULT_PER_REPO = 60
MAX_PRODUCTION_FILES = 3
MAX_CHANGED_LINES = 200
MIN_SUBJECT_WORDS = 4
MAX_TASK_CHARS = 2000

CODE_EXTENSIONS = {
    ".rs",
    ".ts",
    ".tsx",
    ".js",
    ".jsx",
    ".mjs",
    ".cjs",
    ".py",
    ".go",
    ".java",
    ".kt",
    ".c",
    ".h",
    ".cc",
    ".cpp",
    ".hpp",
    ".rb",
    ".swift",
    ".cs",
    ".php",
    ".lua",
    ".zig",
    ".scala",
}
EXCLUDED_SEGMENTS = {
    "vendor",
    "third_party",
    "node_modules",
    "generated",
    "fixtures",
    "testdata",
}
TEST_SEGMENTS = {"test", "tests", "__tests__", "testing", "e2e"}
TEST_NAME = re.compile(r"(_tests?\.|\.tests?\.|\.spec\.|^tests?[_.]|^conftest\.py$)")
SKIPPED_PREFIXES = ("merge", "revert", "bump", "chore(deps)", "release")
VERSION_SUBJECT = re.compile(r"^v\d")
CHORE_SUBJECT = re.compile(
    r"\b(format|fmt|lint|clippy|typo|rename|bump|release|changelog)\b", re.IGNORECASE
)
TRAILER = re.compile(
    r"^\s*([A-Za-z][A-Za-z-]*-by|Change-Id|Co-authored-by|Signed-off-by):",
    re.IGNORECASE,
)
PULL_REF = re.compile(r"\s*\(#\d+\)")
HUNK = re.compile(r"^@@ -(\d+)(?:,(\d+))? \+\d+(?:,\d+)? @@")

RECORD = "\x1e"
FIELD = "\x1f"


def cache_dir() -> Path:
    default = Path.home() / ".cache" / "caudra-source-code-eval"
    return Path(os.environ.get("SOURCE_CODE_EVAL_CACHE", default))


def clone_dir(repo: str) -> Path:
    return cache_dir() / "repos" / repo


def git(repo_dir: Path, *args: str) -> str:
    return subprocess.run(
        ["git", "-C", str(repo_dir), *args],
        check=True,
        capture_output=True,
        text=True,
        errors="replace",
    ).stdout


def ensure_clone(repo: str, depth: int) -> Path:
    target = clone_dir(repo)
    if (target / ".git").exists():
        return target
    url, branch, _ = REPOS[repo]
    target.parent.mkdir(parents=True, exist_ok=True)
    command = ["git", "clone", "--quiet", "--depth", str(depth), "--single-branch"]
    if branch:
        command += ["--branch", branch]
    print(f"cloning {repo} (depth {depth})", file=sys.stderr)
    subprocess.run([*command, url, str(target)], check=True)
    return target


def frozen_splits() -> tuple[dict[str, str], str]:
    hashed = {
        repo: "heldout"
        if hashlib.sha256((SPLIT_SALT + repo).encode()).digest()[0] < HELDOUT_BELOW
        else "dev"
        for repo in REPOS
    }
    for split in ("dev", "heldout"):
        languages = set().union(*(REPOS[r][2] for r, s in hashed.items() if s == split))
        if not REQUIRED_SPLIT_LANGUAGES <= languages:
            return dict(FALLBACK_SPLIT), "fallback"
    return hashed, "hash"


def is_code(path: str) -> bool:
    parts = path.split("/")
    name = parts[-1]
    if Path(name).suffix not in CODE_EXTENSIONS or name.endswith(".min.js"):
        return False
    return not EXCLUDED_SEGMENTS.intersection(parts[:-1])


def is_test(path: str) -> bool:
    parts = path.split("/")
    return bool(TEST_SEGMENTS.intersection(parts[:-1])) or bool(
        TEST_NAME.search(parts[-1])
    )


def describes_change(subject: str) -> bool:
    lowered = subject.lower()
    return (
        len(subject.split()) >= MIN_SUBJECT_WORDS
        and not lowered.startswith(SKIPPED_PREFIXES)
        and not VERSION_SUBJECT.match(lowered)
        and not CHORE_SUBJECT.search(subject)
    )


def task_text(message: str) -> str:
    lines = [PULL_REF.sub("", line) for line in message.strip().splitlines()]
    kept = [line.rstrip() for line in lines if not TRAILER.match(line)]
    subject, body = kept[0].strip(), "\n".join(kept[1:]).strip()
    return (f"{subject}\n\n{body}" if body else subject)[:MAX_TASK_CHARS]


def old_side_ranges(diff: str) -> list[list[int]]:
    ranges = []
    for line in diff.splitlines():
        match = HUNK.match(line)
        if not match:
            continue
        start = int(match.group(1))
        count = 1 if match.group(2) is None else int(match.group(2))
        if count == 0:
            ranges.append([max(start, 1), max(start, 1)])
        else:
            ranges.append([start, start + count - 1])
    return ranges


def commits(repo_dir: Path):
    """Yields (sha, parents, message, {path: changed lines}) oldest first."""
    log = git(
        repo_dir,
        "log",
        "--no-merges",
        "--no-renames",
        "--numstat",
        f"--format={RECORD}%H{FIELD}%P{FIELD}%B{FIELD}",
    )
    entries = []
    for record in log.split(RECORD)[1:]:
        sha, parents, message, stats = record.split(FIELD, 3)
        changed = {}
        for line in stats.strip().splitlines():
            added, removed, path = line.split("\t", 2)
            changed[path] = (int(added) if added.isdigit() else 0) + (
                int(removed) if removed.isdigit() else 0
            )
        entries.append((sha, parents.split(), message, changed))
    return reversed(entries)


def mine_repo(repo: str, repo_dir: Path, split: str) -> tuple[list[dict], int]:
    present = set(git(repo_dir, "rev-list", "HEAD").split())
    candidates = []
    walked = 0
    for sha, parents, message, changed in commits(repo_dir):
        walked += 1
        if len(parents) != 1 or parents[0] not in present or not message.strip():
            continue
        if not describes_change(message.strip().splitlines()[0]):
            continue
        production = [path for path in changed if is_code(path) and not is_test(path)]
        if not 1 <= len(production) <= MAX_PRODUCTION_FILES:
            continue
        if sum(changed[path] for path in production) > MAX_CHANGED_LINES:
            continue
        parent = parents[0]
        statuses = git(
            repo_dir,
            "diff",
            "--no-renames",
            "--name-status",
            parent,
            sha,
            "--",
            *production,
        )
        gold = sorted(
            path
            for status, _, path in (
                line.partition("\t") for line in statuses.splitlines()
            )
            if status == "M"
        )
        if not gold:
            continue
        hunks = {
            path: old_side_ranges(
                git(repo_dir, "diff", "-U0", "--no-renames", parent, sha, "--", path)
            )
            for path in gold
        }
        candidates.append(
            {
                "id": f"{repo}@{sha[:12]}",
                "repo": repo,
                "split": split,
                "parent": parent,
                "commit": sha,
                "task": task_text(message),
                "gold_files": gold,
                "hunks": hunks,
            }
        )
    return candidates, walked


def pick(candidates: list[dict], per_repo: int) -> list[dict]:
    chosen = {
        instance["id"]
        for instance in sorted(
            candidates, key=lambda i: hashlib.sha256(i["id"].encode()).hexdigest()
        )[:per_repo]
    }
    return [instance for instance in candidates if instance["id"] in chosen]


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repos", help="comma-separated subset of: " + ",".join(REPOS))
    parser.add_argument(
        "--depth", type=int, default=DEFAULT_DEPTH, help="clone depth for new clones"
    )
    parser.add_argument("--per-repo", type=int, default=DEFAULT_PER_REPO)
    parser.add_argument(
        "--out", type=Path, help="default: <cache>/datasets/mined.jsonl"
    )
    args = parser.parse_args()

    selected = args.repos.split(",") if args.repos else list(REPOS)
    unknown = [repo for repo in selected if repo not in REPOS]
    if unknown:
        parser.error(f"unknown repos: {', '.join(unknown)}")
    splits, method = frozen_splits()

    out = args.out or cache_dir() / "datasets" / "mined.jsonl"
    out.parent.mkdir(parents=True, exist_ok=True)
    lock = {
        "salt": SPLIT_SALT,
        "split_method": method,
        "depth": args.depth,
        "per_repo": args.per_repo,
        "repos": {},
    }
    instances = []
    for repo in selected:
        repo_dir = ensure_clone(repo, args.depth)
        candidates, walked = mine_repo(repo, repo_dir, splits[repo])
        picked = pick(candidates, args.per_repo)
        instances += picked
        lock["repos"][repo] = {
            "url": REPOS[repo][0],
            "split": splits[repo],
            "head": git(repo_dir, "rev-parse", "HEAD").strip(),
            "commits_walked": walked,
            "candidates": len(candidates),
            "instances": len(picked),
        }
        print(
            f"{repo:<14} {splits[repo]:<8} walked {walked:>4}  candidates {len(candidates):>4}  "
            f"picked {len(picked):>3}",
            file=sys.stderr,
        )

    with out.open("w") as handle:
        for instance in instances:
            handle.write(json.dumps(instance) + "\n")
    out.with_suffix(".lock").write_text(json.dumps(lock, indent=2) + "\n")
    print(
        f"wrote {len(instances)} instances to {out} (split by {method})",
        file=sys.stderr,
    )


if __name__ == "__main__":
    main()
