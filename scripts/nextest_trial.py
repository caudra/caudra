import json
import os
import subprocess
import sys
import time
from collections import Counter
from datetime import datetime
from pathlib import Path

from release import require

ARCHIVE = Path("tests.tar.zst")
EVIDENCE = Path("evidence")
WORKSPACE = ["--workspace", "--locked", "--features", "caudra-serve/web-ui"]
SHARDS = range(1, 5)


def output(*args: str) -> str:
    return subprocess.check_output(args, text=True).strip()


def produce() -> dict:
    start = time.monotonic()
    subprocess.run(["make", "test-all", "ARGS=--locked --no-run"], check=True)
    subprocess.run(["cargo", "build", "--locked", "-p", "caudra-docgen"], check=True)
    build = time.monotonic() - start
    target = Path("target")
    extras = list((target / "debug").rglob("libdev_dylib.so"))
    require(bool(extras), "Missing shared test library")
    extras.append(target / "debug/caudra-docgen")
    config = target / "trial.toml"
    config.write_text(
        Path(".config/nextest.toml").read_text()
        + "".join(
            f'\n[[profile.default.archive.include]]\npath = "{path.relative_to(target)}"\n'
            'relative-to = "target"\non-missing = "error"\n'
            for path in extras
        )
    )
    subprocess.run(
        [
            "cargo",
            "nextest",
            "archive",
            *WORKSPACE,
            "--config-file",
            config,
            "--archive-file",
            ARCHIVE,
            "--zstd-level",
            "1",
        ],
        check=True,
    )
    return {
        "build": build,
        "archive": time.monotonic() - start - build,
        "bytes": ARCHIVE.stat().st_size,
    }


def coverage(suites: dict, events: dict[str, Counter[str]]) -> dict:
    selected = Counter()
    inventory = {}
    for binary, suite in suites.items():
        cases = suite["testcases"]
        inventory[binary] = [suite["status"], cases]
        for name, case in cases.items():
            if case["filter-match"]["status"] == "matches":
                selected[f"{suite['package-name']}::{suite['binary-name']}${name}"] += 1
    require(bool(selected) and selected == events["ok"], "Incomplete test results")
    return {"inventory": inventory, "results": events}


def run(role: str, shard: str) -> dict:
    partition = ["--partition", f"count:{shard}/{len(SHARDS)}"]
    flags = ["--no-fail-fast", *partition, "--message-format", "libtest-json-plus"]
    if role == "control":
        command = ["make", "-s", "test-all", "ARGS=--locked " + " ".join(flags)]
        listing = WORKSPACE
    else:
        command = [
            "cargo",
            "nextest",
            "run",
            "--archive-file",
            str(ARCHIVE),
            "--extract-to",
            ".",
            *flags,
        ]
        listing = [
            "--cargo-metadata",
            "target/nextest/cargo-metadata.json",
            "--binaries-metadata",
            "target/nextest/binaries-metadata.json",
            "--target-dir-remap",
            "target",
        ]
    events: dict[str, Counter[str]] = {"ok": Counter(), "ignored": Counter()}
    first = None
    with subprocess.Popen(command, stdout=subprocess.PIPE, text=True) as process:
        if process.stdout is None:
            raise RuntimeError("Missing nextest output")
        for line in process.stdout:
            if not line.startswith("{"):
                print(line, end="")
                continue
            event = json.loads(line)
            if event["type"] != "test" or event["event"] == "started":
                continue
            if event["event"] == "failed":
                print(line, file=sys.stderr)
                continue
            if first is None and event["event"] == "ok":
                first = time.time()
            events[event["event"]][event["name"]] += 1
        require(process.wait() == 0, f"{role} shard {shard} failed")
    tests = output(
        "cargo", "nextest", "list", *listing, *partition, "--message-format", "json"
    )
    return {"first": first, **coverage(json.loads(tests)["rust-suites"], events)}


def metrics(jobs: dict, reports: dict, role: str) -> tuple[float, float, float]:
    def timestamp(name, field):
        job = jobs[name]
        require(job["conclusion"] == "success", f"{name} did not succeed")
        return datetime.fromisoformat(job[field]).timestamp()

    ready = timestamp("Prepare", "completed_at")
    names = [f"{role} {i}" for i in SHARDS]
    first = min(reports[name]["first"] for name in names)
    if role == "Candidate":
        names.append("Producer")
    ends = [timestamp(name, "completed_at") for name in names]
    seconds = sum(
        end - timestamp(name, "started_at")
        for name, end in zip(names, ends, strict=True)
    )
    return seconds, max(ends) - ready, first - ready


def compare(jobs: dict, reports: dict) -> bool:
    producer = reports["Producer"]
    for i in SHARDS:
        control, candidate = reports[f"Control {i}"], reports[f"Candidate {i}"]
        for key in ("inventory", "results", "environment"):
            require(control[key] == candidate[key], f"Shard {i}: different {key}")
        require(
            control["environment"] == producer["environment"],
            "Different build environments",
        )
    print(
        f"Archive: {producer['bytes']:,} bytes. Build: {producer['build']:.1f}s. Packaging: {producer['archive']:.1f}s.\n"
    )
    print("| Method | Runner minutes | Elapsed minutes | First result (minutes) |")
    print("|---|---:|---:|---:|")
    control_time, candidate_time = [
        metrics(jobs, reports, role) for role in ("Control", "Candidate")
    ]
    for name, row in (("Control", control_time), ("Candidate", candidate_time)):
        print(f"| {name} | " + " | ".join(f"{v / 60:.2f}" for v in row) + " |")
    cost = candidate_time[0] / control_time[0]
    elapsed = candidate_time[1] / control_time[1]
    print(
        f"\nIdentical coverage and results. Runner time: {cost - 1:+.2%}. Elapsed time: {elapsed - 1:+.2%}."
    )
    return cost <= 0.8 and elapsed <= 1.05


def main(role: str) -> None:
    if role == "compare":
        jobs = {
            job["name"]: job
            for job in json.loads(Path("jobs.json").read_text())["jobs"]
        }
        reports = {p.stem: json.loads(p.read_text()) for p in EVIDENCE.glob("*.json")}
        if compare(jobs, reports):
            print(
                "\nBoth thresholds met. Check runner capacity and repeat before switching."
            )
        else:
            print("\nKeep the current shards. The trial missed at least one threshold.")
        return
    require(role in ("control", "candidate", "producer"), "Unknown trial role")
    shard = os.environ.get("SHARD", "")
    name = f"{role.title()} {shard}".strip()
    environment = [
        output("git", "rev-parse", "HEAD"),
        str(Path.cwd()),
        os.environ["CAUDRA_WEB_UI_DIST"],
        output("rustc", "--print", "sysroot"),
        output("rustc", "-vV"),
        output("cargo", "nextest", "--version"),
    ]
    report = produce() if role == "producer" else run(role, shard)
    EVIDENCE.mkdir(exist_ok=True)
    (EVIDENCE / f"{name}.json").write_text(
        json.dumps({"environment": environment, **report})
    )


if __name__ == "__main__":
    main(sys.argv[1])
