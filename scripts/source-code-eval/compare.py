#!/usr/bin/env python3
"""Paired comparison of two result files with repository-clustered bootstrap confidence intervals."""

import argparse
import random
from collections import defaultdict
from pathlib import Path

from run import METRICS, load

DRAWS = 10_000
SEED = 20261216
COSTS = ["bytes", "ms"]
LOWER_QUANTILE = 0.025
UPPER_QUANTILE = 0.975


def value(row: dict, metric: str) -> float | None:
    return row.get(metric) if metric in COSTS else row["metrics"].get(metric)


def clustered_interval(
    deltas: dict[str, list[float]], rng: random.Random
) -> tuple[float, float]:
    repos = sorted(deltas)
    sums = [sum(deltas[repo]) for repo in repos]
    counts = [len(deltas[repo]) for repo in repos]
    draws = []
    for _ in range(DRAWS):
        picked = rng.choices(range(len(repos)), k=len(repos))
        draws.append(sum(sums[i] for i in picked) / sum(counts[i] for i in picked))
    return quantiles(draws)


def stratified_interval(
    deltas: dict[str, list[float]], rng: random.Random
) -> tuple[float, float]:
    total = sum(len(values) for values in deltas.values())
    draws = []
    for _ in range(DRAWS):
        drawn = sum(
            sum(rng.choices(values, k=len(values))) for values in deltas.values()
        )
        draws.append(drawn / total)
    return quantiles(draws)


def quantiles(draws: list[float]) -> tuple[float, float]:
    draws.sort()
    return draws[int(LOWER_QUANTILE * DRAWS)], draws[int(UPPER_QUANTILE * DRAWS) - 1]


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("base", type=Path)
    parser.add_argument("candidate", type=Path)
    parser.add_argument("--split", choices=["dev", "heldout", "all"], default="all")
    args = parser.parse_args()

    base = {row["id"]: row for row in load(args.base)}
    candidate = {row["id"]: row for row in load(args.candidate)}
    paired = [
        (base[id], candidate[id])
        for id in sorted(base.keys() & candidate.keys())
        if not base[id].get("error")
        and not candidate[id].get("error")
        and (args.split == "all" or base[id].get("split") == args.split)
    ]
    unpaired = len(base.keys() ^ candidate.keys())
    errored = sum(
        1
        for id in base.keys() & candidate.keys()
        if base[id].get("error") or candidate[id].get("error")
    )
    repos = {pair[0]["repo"] for pair in paired}
    print(
        f"split={args.split}  paired={len(paired)}  repos={len(repos)}  "
        f"unpaired={unpaired}  errored={errored}  draws={DRAWS} seed={SEED}"
    )
    if not paired:
        return

    rng = random.Random(SEED)
    header = [
        "metric",
        "n",
        "base",
        "cand",
        "delta",
        "repo_low",
        "repo_high",
        "inst_low",
        "inst_high",
        "wins",
        "losses",
    ]
    print("  ".join(f"{name:>11}" for name in header))
    for metric in METRICS + COSTS:
        deltas = defaultdict(list)
        totals = [0.0, 0.0]
        wins = losses = 0
        for before, after in paired:
            old, new = value(before, metric), value(after, metric)
            if old is None or new is None:
                continue
            deltas[before["repo"]].append(new - old)
            totals[0] += old
            totals[1] += new
            wins += new > old
            losses += new < old
        n = sum(len(values) for values in deltas.values())
        if not n:
            continue
        intervals = [
            *clustered_interval(deltas, rng),
            *stratified_interval(deltas, rng),
        ]
        cells = [
            metric,
            n,
            f"{totals[0] / n:.3f}",
            f"{totals[1] / n:.3f}",
            f"{(totals[1] - totals[0]) / n:+.3f}",
            *(f"{bound:+.3f}" for bound in intervals),
            wins,
            losses,
        ]
        print("  ".join(f"{cell:>11}" for cell in cells))
    print(
        "wins/losses count instances where the candidate's value is higher/lower "
        "(for bytes and ms, higher is worse)"
    )


if __name__ == "__main__":
    main()
