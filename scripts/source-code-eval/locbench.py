#!/usr/bin/env python3
"""Convert a Loc-Bench slice (LocAgent, arXiv 2503.09089) into the mined dataset schema.

Rows come from the public HuggingFace datasets-server JSON API, as Ripwire's run_locbench.py loads
them. Each instance gets its own depth-1 checkout at base_commit, named by the instance's `root`.
Gold definitions are Loc-Bench's `edit_functions`; `added_functions` do not exist at base_commit
and are left out.
"""

import argparse
import hashlib
import json
import re
import subprocess
import sys
import time
import urllib.parse
import urllib.request
from pathlib import Path

from mine import MAX_TASK_CHARS, cache_dir, is_code, old_side_ranges

ROWS_API = "https://datasets-server.huggingface.co/rows"
DATASET = ("czlll/Loc-Bench_V1", "default", "test")
PAGE = 100
RETRIES = 5
TIMEOUT_SECONDS = 120
# Ripwire's frozen repository-disjoint split (dataset.lock): byte 0 below 128 is train.
SPLIT_SALT = "ripwire-a7-v2\0"
TRAIN_BELOW = 128
PATCH_FILE = re.compile(r"^diff --git a/(.+?) b/", re.MULTILINE)
ROWS_TOTAL = 560
# A quoted CPython frame or a `path.ext:line` location, the evidence the trace lift reads.
QUOTED_LOCATION = re.compile(r'File "[^"]+", line \d+|[\w.\\/-]+\.\w+:\d+')


def locbench_dir() -> Path:
    return cache_dir() / "locbench"


def fetch_rows(n: int, offset: int) -> list[dict]:
    name, config, split = DATASET
    cached = locbench_dir() / f"rows_{offset}_{n}.json"
    if cached.exists():
        return json.loads(cached.read_text())
    rows = []
    while len(rows) < n:
        query = urllib.parse.urlencode(
            {
                "dataset": name,
                "config": config,
                "split": split,
                "offset": offset + len(rows),
                "length": min(PAGE, n - len(rows)),
            }
        )
        for attempt in range(RETRIES):
            try:
                request = urllib.request.Request(
                    f"{ROWS_API}?{query}",
                    headers={"User-Agent": "caudra-source-code-eval"},
                )
                with urllib.request.urlopen(
                    request, timeout=TIMEOUT_SECONDS
                ) as response:
                    page = json.load(response)
                break
            except OSError as error:
                print(f"fetch retry {attempt + 1}/{RETRIES}: {error}", file=sys.stderr)
                time.sleep(3 * (attempt + 1))
        else:
            sys.exit(f"datasets-server fetch failed: {ROWS_API}?{query}")
        batch = [entry["row"] for entry in page.get("rows", [])]
        if not batch:
            break
        rows += batch
    cached.parent.mkdir(parents=True, exist_ok=True)
    cached.write_text(json.dumps(rows))
    return rows


def checkout(repo: str, base_commit: str) -> Path:
    target = locbench_dir() / "repos" / f"{repo.replace('/', '__')}@{base_commit[:12]}"
    if (target / ".git").exists():
        return target
    target.mkdir(parents=True, exist_ok=True)
    for command in (
        ["git", "init", "--quiet"],
        ["git", "remote", "add", "origin", f"https://github.com/{repo}.git"],
        ["git", "fetch", "--quiet", "--depth", "1", "origin", base_commit],
        ["git", "checkout", "--quiet", "--detach", "FETCH_HEAD"],
    ):
        subprocess.run(command, cwd=target, check=True)
    return target


def file_diffs(patch: str) -> dict[str, str]:
    starts = list(PATCH_FILE.finditer(patch))
    return {
        match.group(1): patch[
            match.start() : starts[i + 1].start() if i + 1 < len(starts) else len(patch)
        ]
        for i, match in enumerate(starts)
    }


def split_of(repo: str) -> str:
    digest = hashlib.sha256((SPLIT_SALT + repo.lower()).encode()).digest()
    return "dev" if digest[0] < TRAIN_BELOW else "heldout"


def convert(row: dict, root: Path) -> dict | None:
    diffs = {
        path: diff
        for path, diff in file_diffs(row["patch"]).items()
        if is_code(path) and f"--- a/{path}" in diff
    }
    if not diffs:
        return None
    gold_functions = sorted(
        {
            (path, function.split(".")[-1])
            for path, _, function in (
                entry.partition(":") for entry in row.get("edit_functions") or []
            )
            if function
        }
    )
    return {
        "id": row["instance_id"],
        "repo": row["repo"],
        "split": split_of(row["repo"]),
        "parent": row["base_commit"],
        "commit": None,
        "root": str(root),
        "task": row["problem_statement"][:MAX_TASK_CHARS],
        "gold_files": sorted(diffs),
        "hunks": {path: old_side_ranges(diff) for path, diff in sorted(diffs.items())},
        "gold_functions": [
            {"path": path, "name": name} for path, name in gold_functions
        ],
    }


def fetch(n: int, offset: int, out: Path, traces: bool) -> None:
    instances = []
    skipped = []
    rows = (
        [
            row
            for row in fetch_rows(ROWS_TOTAL, 0)
            if QUOTED_LOCATION.search(row["problem_statement"][:MAX_TASK_CHARS])
        ][offset : offset + n]
        if traces
        else fetch_rows(n, offset)
    )
    for index, row in enumerate(rows):
        print(f"[{index + 1}/{n}] {row['instance_id']}", file=sys.stderr)
        try:
            root = checkout(row["repo"], row["base_commit"])
        except subprocess.CalledProcessError as error:
            skipped.append(f"{row['instance_id']}: checkout failed ({error})")
            continue
        instance = convert(row, root)
        if instance is None:
            skipped.append(
                f"{row['instance_id']}: no code file that exists at base_commit"
            )
            continue
        instances.append(instance)
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text("".join(json.dumps(instance) + "\n" for instance in instances))
    for reason in skipped:
        print(f"skipped {reason}", file=sys.stderr)
    print(
        f"wrote {len(instances)} instances to {out}, skipped {len(skipped)}",
        file=sys.stderr,
    )


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    fetch_parser = commands.add_parser(
        "fetch", help="download rows, check out repos, write the dataset"
    )
    fetch_parser.add_argument("--n", type=int, default=20)
    fetch_parser.add_argument("--offset", type=int, default=0)
    fetch_parser.add_argument(
        "--out", type=Path, help="default: <cache>/datasets/locbench.jsonl"
    )
    fetch_parser.add_argument(
        "--traces",
        action="store_true",
        help="only rows whose task quotes a stack frame or path:line location;"
        " --n and --offset then count those rows",
    )
    args = parser.parse_args()
    fetch(
        args.n,
        args.offset,
        args.out or cache_dir() / "datasets" / "locbench.jsonl",
        args.traces,
    )


if __name__ == "__main__":
    main()
