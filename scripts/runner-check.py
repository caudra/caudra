"""Run the test build or browser specs under the limits of a GitHub-hosted runner.

The hosted runner has 4 slow vCPUs and 16 GB of memory; a 32-CPU workstation hides both the
out-of-memory builds and the timing races that show up there. Without a cgroup to cap memory,
`build` pins the build to 4 CPUs and samples the resident memory of the whole process tree,
failing when its peak leaves the runner no headroom. `e2e` runs browser specs pinned to 4 CPUs
beside busy loops, with the workflow's bun and the fonts Playwright installs on the runner.

    python3 scripts/runner-check.py build
    python3 scripts/runner-check.py build --shard 2
    python3 scripts/runner-check.py e2e e2e/browser.pw.ts --repeat 5
"""

import argparse
import contextlib
import os
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import urllib.request
import zipfile
from collections.abc import Generator
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
WORKFLOW = ROOT / ".github/workflows/rust.yml"
WEB_DIR = ROOT / "caudra-serve/web"
RUNNER_CPUS = "0-3"
BUDGET_GIB = 14.0
SAMPLE_SECONDS = 0.2
PAGE_BYTES = os.sysconf("SC_PAGE_SIZE")
GIB = 1024**3
TOP_UNITS = 16
CRATE_NAME_FLAG = "--crate-name"
SERIAL_VARIABLE = "CAUDRA_SERIAL_HEAVY_UNITS"
JOBSERVER_TOKEN = b"+"
FIFO_MODE = 0o600
DEFAULT_LOAD = 2
CACHE = (
    Path(os.environ.get("XDG_CACHE_HOME") or Path.home() / ".cache")
    / "caudra-runner-check"
)
BUN_URL = (
    "https://github.com/oven-sh/bun/releases/download/bun-v{version}/bun-linux-x64.zip"
)
BUN_MEMBER = "bun-linux-x64/bun"
# The fonts `playwright install --with-deps chromium` adds on ubuntu-24.04, beside the image's DejaVu.
FONT_PACKAGES = (
    "fonts-freefont-ttf",
    "fonts-ipafont-gothic",
    "fonts-liberation",
    "fonts-noto-color-emoji",
    "fonts-tlwg-loma-otf",
    "fonts-unifont",
    "fonts-wqy-zenhei",
    "xfonts-cyrillic",
    "xfonts-scalable",
)
IMAGE_FONT_DIRS = ("/usr/share/fonts/truetype/dejavu",)
FONTS_CONF = """<?xml version="1.0"?>
<!DOCTYPE fontconfig SYSTEM "fonts.dtd">
<fontconfig>
{dirs}
  <include ignore_missing="yes">/etc/fonts/conf.d</include>
  <cachedir>{cache}</cachedir>
</fontconfig>
"""
BUSY_LOOP = "while True: pass"


def job_block(workflow: str, job: str) -> str:
    match = re.search(
        rf"^  {re.escape(job)}:\n(.*?)(?=^  [a-z0-9_-]+:\n|\Z)",
        workflow,
        re.MULTILINE | re.DOTALL,
    )
    if not match:
        sys.exit(f"{WORKFLOW.relative_to(ROOT)} has no `{job}` job")
    return match.group(1)


def workflow_value(block: str, key: str) -> str:
    match = re.search(rf"^\s+{key}: \"?([^\"\n]+)\"?$", block, re.MULTILINE)
    if not match:
        sys.exit(
            f"{WORKFLOW.relative_to(ROOT)} sets no {key} where runner-check expects it"
        )
    return match.group(1)


def unit_label(cmdline: list[str]) -> str:
    name = os.path.basename(cmdline[0]) if cmdline else "?"
    if CRATE_NAME_FLAG in cmdline:
        crate = cmdline[cmdline.index(CRATE_NAME_FLAG) + 1]
        return f"rustc {crate}{' --test' if '--test' in cmdline else ''}"
    return name


def parents() -> dict[int, int]:
    found = {}
    for entry in os.scandir("/proc"):
        if not entry.name.isdigit():
            continue
        try:
            stat = Path(entry.path, "stat").read_bytes()
        except OSError:
            continue
        found[int(entry.name)] = int(stat[stat.rindex(b")") + 2 :].split()[1])
    return found


def unit_of(pid: int, parent_of: dict[int, int], cmdlines: dict[int, list[str]]) -> int:
    """The outermost compiler process above `pid`, so a linker counts toward the unit it links."""
    unit = current = pid
    while current in cmdlines:
        if CRATE_NAME_FLAG in cmdlines[current]:
            unit = current
        current = parent_of.get(current, 0)
    return unit


def descendants(root: int, parent_of: dict[int, int]) -> list[int]:
    children: dict[int, list[int]] = {}
    for pid, parent in parent_of.items():
        children.setdefault(parent, []).append(pid)
    tree, pending = [], [root]
    while pending:
        pid = pending.pop()
        tree.append(pid)
        pending.extend(children.get(pid, ()))
    return tree


def command_line(pid: int) -> list[str]:
    try:
        return (
            Path(f"/proc/{pid}/cmdline")
            .read_bytes()
            .decode(errors="replace")
            .split("\0")
        )
    except OSError:
        return []


def resident(pid: int) -> int | None:
    try:
        pages = int(Path(f"/proc/{pid}/statm").read_text().split()[1])
    except (OSError, IndexError, ValueError):
        return None
    return pages * PAGE_BYTES


def compilers_for(target_dir: str) -> set[int]:
    return {
        int(entry.name)
        for entry in os.scandir("/proc")
        if entry.name.isdigit()
        and any(target_dir in argument for argument in command_line(int(entry.name)))
    }


class Sampler(threading.Thread):
    """Samples the build's process tree plus the compilers sccache's server runs on its behalf."""

    def __init__(self, root: int, target_dir: str):
        super().__init__(daemon=True)
        self.root = root
        self.target_dir = target_dir
        self.stopped = threading.Event()
        self.peak = 0
        self.peak_units: list[tuple[int, str]] = []
        self.unit_peaks: dict[str, int] = {}

    def run(self) -> None:
        while not self.stopped.wait(SAMPLE_SECONDS):
            parent_of = parents()
            pids = set(descendants(self.root, parent_of)) | compilers_for(
                self.target_dir
            )
            cmdlines = {pid: command_line(pid) for pid in pids}
            unit_rss: dict[int, int] = {}
            for pid in pids:
                if rss := resident(pid):
                    unit = unit_of(pid, parent_of, cmdlines)
                    unit_rss[unit] = unit_rss.get(unit, 0) + rss
            units = [(rss, unit_label(cmdlines[pid])) for pid, rss in unit_rss.items()]
            total = sum(rss for rss, _ in units)
            for rss, label in units:
                self.unit_peaks[label] = max(rss, self.unit_peaks.get(label, 0))
            if total > self.peak:
                self.peak = total
                self.peak_units = sorted(units, reverse=True)[:TOP_UNITS]


@contextlib.contextmanager
def jobserver(tokens: int) -> Generator[str]:
    """A jobserver of `tokens`, as the runner's fresh one has, instead of the one this host shares."""
    with tempfile.TemporaryDirectory(prefix="runner-check-jobserver-") as directory:
        fifo = Path(directory, "fifo")
        os.mkfifo(fifo, FIFO_MODE)
        descriptor = os.open(fifo, os.O_RDWR)
        try:
            os.write(descriptor, JOBSERVER_TOKEN * tokens)
            yield f"-j --jobserver-auth=fifo:{fifo}"
        finally:
            os.close(descriptor)


def gib(size: int) -> str:
    return f"{size / GIB:.1f} GiB"


def build(args: argparse.Namespace) -> int:
    test_job = job_block(WORKFLOW.read_text(), "test")
    make_args = "--locked " + (
        f"--no-fail-fast --partition count:{args.shard}/{workflow_value(test_job, 'SHARDS')}"
        if args.shard
        else "--no-run"
    )
    env = {
        **os.environ,
        "BUILD_JOBS": workflow_value(test_job, "BUILD_JOBS"),
        "NEXTEST_TEST_THREADS": workflow_value(test_job, "NEXTEST_TEST_THREADS"),
        SERIAL_VARIABLE: workflow_value(test_job, SERIAL_VARIABLE),
        "CARGO_INCREMENTAL": "0",
        "CARGO_TARGET_DIR": str(args.target_dir),
    }
    # The runner restores dependencies from its cache but compiles every workspace crate, the heaviest units.
    subprocess.run(["cargo", "clean", "--workspace"], cwd=ROOT, env=env, check=True)
    command = [
        "taskset",
        "-c",
        args.cpus,
        "make",
        "-C",
        str(ROOT),
        "test-all",
        f"ARGS={make_args}",
    ]
    print(
        f"runner-check: {' '.join(command)} (BUILD_JOBS={env['BUILD_JOBS']}, "
        f"{SERIAL_VARIABLE}={env[SERIAL_VARIABLE]}, target {args.target_dir})"
    )
    started = time.monotonic()
    with jobserver(int(env["BUILD_JOBS"])) as makeflags:
        process = subprocess.Popen(command, env={**env, "CARGO_MAKEFLAGS": makeflags})
        sampler = Sampler(process.pid, str(args.target_dir))
        sampler.start()
        status = process.wait()
    sampler.stopped.set()
    sampler.join()
    print(
        f"\nrunner-check: {time.monotonic() - started:.0f} s, exit {status}, peak tree RSS {gib(sampler.peak)}"
    )
    print("at the peak:")
    for rss, label in sampler.peak_units:
        print(f"  {gib(rss):>9}  {label}")
    print("largest units:")
    for label, rss in sorted(sampler.unit_peaks.items(), key=lambda item: -item[1])[
        :TOP_UNITS
    ]:
        print(f"  {gib(rss):>9}  {label}")
    if sampler.peak > args.budget * GIB:
        print(
            f"runner-check: peak {gib(sampler.peak)} exceeds the {args.budget} GiB budget of a 16 GB runner"
        )
        return 1
    return status


def pinned_bun(version: str) -> Path:
    binary = CACHE / f"bun-{version}" / "bun"
    if binary.exists():
        return binary
    binary.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryFile() as archive:
        with urllib.request.urlopen(BUN_URL.format(version=version)) as response:
            shutil.copyfileobj(response, archive)
        with zipfile.ZipFile(archive) as bundle:
            binary.write_bytes(bundle.read(BUN_MEMBER))
    binary.chmod(0o755)
    return binary


def runner_fonts() -> Path:
    fonts = CACHE / "fonts"
    config = fonts / "fonts.conf"
    if config.exists():
        return config
    trees = fonts / "packages"
    trees.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory() as downloads:
        subprocess.run(
            ["apt-get", "download", *FONT_PACKAGES], cwd=downloads, check=True
        )
        for package in Path(downloads).glob("*.deb"):
            tree = trees / package.name.partition("_")[0]
            subprocess.run(["dpkg-deb", "-x", str(package), str(tree)], check=True)
    dirs = [
        *IMAGE_FONT_DIRS,
        *(str(tree / "usr/share/fonts") for tree in sorted(trees.iterdir())),
    ]
    config.write_text(
        FONTS_CONF.format(
            dirs="\n".join(f"  <dir>{path}</dir>" for path in dirs),
            cache=fonts / "cache",
        )
    )
    return config


def e2e(args: argparse.Namespace) -> int:
    bun = pinned_bun(
        workflow_value(job_block(WORKFLOW.read_text(), "web-e2e"), "BUN_VERSION")
    )
    binary = Path(os.environ.get("CAUDRA_BIN") or ROOT / "target/debug/caudra")
    if not binary.exists():
        sys.exit(f"{binary} is missing: run `make build` or set CAUDRA_BIN")
    head = int(
        subprocess.run(
            ["git", "log", "-1", "--format=%ct"],
            cwd=ROOT,
            capture_output=True,
            text=True,
            check=True,
        ).stdout
    )
    if binary.stat().st_mtime < head:
        print(
            f"runner-check: warning: {binary} is older than HEAD; `make build` embeds the current web UI"
        )
    scratch = Path(tempfile.mkdtemp(prefix="runner-check-e2e-"))
    env = {
        **os.environ,
        "PATH": f"{bun.parent}{os.pathsep}{os.environ['PATH']}",
        "CAUDRA_BIN": str(binary),
        "FONTCONFIG_FILE": str(runner_fonts()),
        "TMPDIR": str(scratch),
    }
    subprocess.run(
        [str(bun), "install", "--frozen-lockfile"], cwd=WEB_DIR, env=env, check=True
    )
    load = [
        subprocess.Popen(["taskset", "-c", args.cpus, sys.executable, "-c", BUSY_LOOP])
        for _ in range(args.load)
    ]
    failures: dict[str, int] = {}
    try:
        for spec in args.specs:
            for attempt in range(1, args.repeat + 1):
                print(f"runner-check: {spec} run {attempt}/{args.repeat}", flush=True)
                run = subprocess.run(
                    ["taskset", "-c", args.cpus, str(bun), "e2e/run.ts", spec],
                    cwd=WEB_DIR,
                    env=env,
                    check=False,
                )
                if run.returncode:
                    failures[spec] = failures.get(spec, 0) + 1
    finally:
        for process in load:
            process.kill()
    for spec in args.specs:
        print(
            f"runner-check: {spec}: {args.repeat - failures.get(spec, 0)}/{args.repeat} passed"
        )
    if not failures:
        shutil.rmtree(scratch)
        return 0
    print(f"runner-check: artifacts in {scratch}")
    return 1


def main() -> int:
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    commands = parser.add_subparsers(dest="command", required=True)
    build_parser = commands.add_parser(
        "build", help="build the tests (or run one shard) on 4 CPUs, measuring memory"
    )
    build_parser.add_argument(
        "--shard", type=int, help="run this Test shard after building, as CI does"
    )
    build_parser.add_argument(
        "--budget", type=float, default=BUDGET_GIB, help="peak RSS budget in GiB"
    )
    build_parser.add_argument(
        "--target-dir",
        type=Path,
        default=ROOT / "target/runner-check",
        help="cargo target dir, kept apart from the everyday one",
    )
    e2e_parser = commands.add_parser(
        "e2e", help="run browser specs on 4 loaded CPUs with the runner's bun and fonts"
    )
    e2e_parser.add_argument(
        "specs",
        nargs="+",
        help="spec paths relative to caudra-serve/web, e.g. e2e/chat.pw.ts",
    )
    e2e_parser.add_argument("--repeat", type=int, default=1, help="runs per spec")
    e2e_parser.add_argument(
        "--load", type=int, default=DEFAULT_LOAD, help="busy loops sharing the 4 CPUs"
    )
    for command in (build_parser, e2e_parser):
        command.add_argument(
            "--cpus",
            default=RUNNER_CPUS,
            help="the 4 CPUs to pin to, as taskset reads them",
        )
    args = parser.parse_args()
    return build(args) if args.command == "build" else e2e(args)


if __name__ == "__main__":
    sys.exit(main())
