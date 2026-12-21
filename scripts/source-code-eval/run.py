#!/usr/bin/env python3
"""Run the retrieval_eval example over a dataset, one runner per repository, and print the table."""

import argparse
import json
import os
import statistics
import subprocess
import sys
import time
from collections import defaultdict
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from mine import cache_dir, clone_dir

ROOT = Path(__file__).resolve().parents[2]
REQUIRED_ENV = (
    "WORKCELL_JS_GUEST_WASM",
    "WORKCELL_TYPESCRIPT_JS_GZ",
    "WORKCELL_SYNTAX_GUEST_WASM",
)
BUILD = [
    "cargo",
    "build",
    "--release",
    "--example",
    "retrieval_eval",
    "-p",
    "workcell-source-code-tools",
]
FILE_METRICS = ["file@1", "file@3", "file@5", "file@10", "file_all@10"]
FUNCTION_METRICS = ["fn@5", "fn@10"]
MRR = "file_mrr"
METRICS = FILE_METRICS + FUNCTION_METRICS + [MRR]
DEFAULT_LIMIT = 50
DEFAULT_JOBS = 2


def runner_binary() -> Path:
    target = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target"))
    return target / "release" / "examples" / "retrieval_eval"


def build() -> None:
    missing = [name for name in REQUIRED_ENV if not os.environ.get(name)]
    if missing:
        sys.exit(
            f"missing {', '.join(missing)}: run `make js-guest syntax-guest` once and export them as "
            "$PWD/target/js-guest/js-guest.wasm, $PWD/target/js-guest/typescript.js.gz and "
            "$PWD/target/syntax-guest/syntax-guest.wasm (see AGENTS.md), or pass --no-build"
        )
    subprocess.run(BUILD, cwd=ROOT, check=True)


def ensure_worktree(repo: str) -> Path:
    worktree = cache_dir() / "worktrees" / repo
    if not (worktree / ".git").exists():
        worktree.parent.mkdir(parents=True, exist_ok=True)
        subprocess.run(
            [
                "git",
                "-C",
                str(clone_dir(repo)),
                "worktree",
                "add",
                "--quiet",
                "--detach",
                str(worktree),
            ],
            check=True,
        )
    return worktree


def score(row: dict, metric: str) -> float | None:
    """A metric's value, with an errored instance counted as a miss on every file metric."""
    if metric in FUNCTION_METRICS:
        return row["metrics"].get(metric) if not row.get("error") else None
    return row["metrics"].get(metric, 0.0) if not row.get("error") else 0.0


def load(path: Path) -> list[dict]:
    with path.open() as handle:
        return [json.loads(line) for line in handle if line.strip()]


def mean(values: list[float]) -> str:
    return f"{statistics.fmean(values):.3f}" if values else "-"


def table(rows: list[dict], key) -> None:
    groups = defaultdict(list)
    for row in rows:
        groups[key(row)].append(row)
        groups["all"].append(row)
    header = ["group", "N", "err", *METRICS, "nfn", "med_bytes", "med_ms"]
    width = max(len(name) for name in groups) + 2
    print(f"{header[0]:<{width}}" + "".join(f"{name:>12}" for name in header[1:]))
    for name in sorted(groups, key=lambda group: (group == "all", group)):
        members = groups[name]
        ok = [row for row in members if not row.get("error")]
        cells = [name, len(members), len(members) - len(ok)]
        for metric in METRICS:
            values = [
                value for row in members if (value := score(row, metric)) is not None
            ]
            cells.append(mean(values))
        cells.append(sum(1 for row in ok if row["gold_functions"]))
        cells.append(int(statistics.median(row["bytes"] for row in ok)) if ok else "-")
        cells.append(int(statistics.median(row["ms"] for row in ok)) if ok else "-")
        print(f"{cells[0]:<{width}}" + "".join(f"{cell:>12}" for cell in cells[1:]))


def report(rows: list[dict]) -> None:
    print("by split")
    table(rows, lambda row: row.get("split") or "-")
    print("\nby repo")
    table(rows, lambda row: row["repo"])


def run_repo(
    runner: Path, repo: str, instances: list[dict], run_dir: Path, limit: int
) -> tuple[str, Path]:
    stem = repo.replace("/", "__")
    instances_path = run_dir / f"{stem}.instances.jsonl"
    results_path = run_dir / f"{stem}.results.jsonl"
    instances_path.write_text(
        "".join(json.dumps(instance) + "\n" for instance in instances)
    )
    root = instances[0].get("root") or ensure_worktree(repo)
    log = run_dir / f"{stem}.log"
    started = time.monotonic()
    with log.open("w") as stderr:
        completed = subprocess.run(
            [
                str(runner),
                "--root",
                str(root),
                "--instances",
                str(instances_path),
                "--out",
                str(results_path),
                "--limit",
                str(limit),
            ],
            stdout=subprocess.PIPE,
            stderr=stderr,
            text=True,
            check=False,
        )
    elapsed = time.monotonic() - started
    status = completed.stdout.strip()
    if completed.returncode != 0:
        status += f" (exit {completed.returncode}, see {log})"
    return f"{repo:<20} {elapsed:7.1f}s  {status}", results_path


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--dataset", type=Path, help="default: <cache>/datasets/mined.jsonl"
    )
    parser.add_argument("--label", help="results go to <cache>/results/<label>.jsonl")
    parser.add_argument("--split", choices=["dev", "heldout", "all"], default="all")
    parser.add_argument("--repos", help="comma-separated subset")
    parser.add_argument("--limit", type=int, default=DEFAULT_LIMIT)
    parser.add_argument("--jobs", type=int, default=DEFAULT_JOBS)
    parser.add_argument(
        "--no-build", action="store_true", help="use the runner already built"
    )
    parser.add_argument(
        "--runner", type=Path, help="a prebuilt retrieval_eval binary; skips the build"
    )
    parser.add_argument(
        "--report", type=Path, help="print the table for an existing results file"
    )
    args = parser.parse_args()

    if args.report:
        report(load(args.report))
        return
    if not args.label:
        parser.error("--label is required")

    dataset = load(args.dataset or cache_dir() / "datasets" / "mined.jsonl")
    wanted = set(args.repos.split(",")) if args.repos else None
    by_repo: dict[str, list[dict]] = {}
    for instance in dataset:
        if args.split != "all" and instance.get("split") != args.split:
            continue
        if wanted is None or instance["repo"] in wanted:
            by_repo.setdefault(instance["repo"], []).append(instance)
    if not by_repo:
        sys.exit("no instances selected")

    if not (args.no_build or args.runner):
        build()
    runner = args.runner or runner_binary()
    run_dir = cache_dir() / "runs" / args.label
    run_dir.mkdir(parents=True, exist_ok=True)
    started = time.monotonic()
    with ThreadPoolExecutor(max_workers=args.jobs) as pool:
        futures = [
            pool.submit(run_repo, runner, repo, instances, run_dir, args.limit)
            for repo, instances in by_repo.items()
        ]
        outcomes = [future.result() for future in futures]
    for line, _ in outcomes:
        print(line)
    print(f"total wall {time.monotonic() - started:.1f}s\n")

    out = cache_dir() / "results" / f"{args.label}.jsonl"
    out.parent.mkdir(parents=True, exist_ok=True)
    rows = []
    for _, results_path in outcomes:
        if results_path.exists():
            rows += load(results_path)
    expected = sum(len(instances) for instances in by_repo.values())
    if len(rows) != expected:
        print(
            f"WARNING: {expected - len(rows)} instances produced no result row",
            file=sys.stderr,
        )
    out.write_text("".join(json.dumps(row) + "\n" for row in rows))
    print(f"results: {out}\n")
    report(rows)


if __name__ == "__main__":
    main()
