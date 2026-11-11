"""Share one build budget between every checkout's Make targets on this machine.

`ensure` starts a keeper once per user: it creates a named pipe, keeps it open, and fills it with
`BUILD_JOBS` tokens (default: the CPU count), then prints the `CARGO_MAKEFLAGS` value that points
Cargo at it. Every Cargo started through Make then takes a token from the same pipe for each rustc,
build script or codegen thread beyond its first, so parallel worktrees share the CPUs instead of
each starting one job per CPU. A build stopped with Ctrl-C or killed never returns the tokens it
held. On Linux the next `ensure` puts them back once no other process has the pipe open; `status`
shows the shortfall, and `reset` replaces the keeper and its pipe at once. Builds still holding the
old pipe return their tokens to it, which no one reads again. The keeper exits when its pipe is
removed or replaced. Only Unix has named-pipe jobservers; elsewhere `ensure` prints nothing and
Cargo runs unlimited.
"""

import argparse
import contextlib
import fcntl
import json
import os
import signal
import stat
import subprocess
import sys
import termios
import time
from pathlib import Path

JOBS_VARIABLE = "BUILD_JOBS"
DIRECTORY_VARIABLE = "CAUDRA_JOBSERVER_DIR"
RUNTIME_VARIABLE = "XDG_RUNTIME_DIR"
DIRECTORY_NAME = "caudra-build"
FIFO_NAME = "jobserver.fifo"
KEEPER_NAME = "keeper.json"
KEEPER_LOCK_NAME = "keeper.lock"
LOCK_NAME = "lock"
PROC_FDS = Path("/proc/self/fd")
WATCH_SECONDS = 1
TOKEN = b"+"
PRIVATE_MODE = 0o700
FIFO_MODE = 0o600
READY_TIMEOUT_SECONDS = 5
READY_POLL_SECONDS = 0.02
STOP_TIMEOUT_SECONDS = 5
PREFIX = "host-jobserver:"


class Refused(Exception):
    """Why the jobserver directory cannot be trusted."""


def directory() -> Path:
    if explicit := os.environ.get(DIRECTORY_VARIABLE):
        return Path(explicit)
    if runtime := os.environ.get(RUNTIME_VARIABLE):
        return Path(runtime) / DIRECTORY_NAME
    return Path("/tmp") / f"{DIRECTORY_NAME}-{os.getuid()}"


def private_directory(path: Path) -> Path:
    """`path`, created owner-only if missing; refused unless it is a real directory only we can use."""
    try:
        path.mkdir(mode=PRIVATE_MODE)
    except FileExistsError:
        pass
    found = path.lstat()
    if not stat.S_ISDIR(found.st_mode):
        raise Refused(f"{path} is not a directory")
    if found.st_uid != os.getuid():
        raise Refused(f"{path} belongs to another user")
    if found.st_mode & (0o077 | stat.S_ISGID):
        raise Refused(f"{path} must be owner-only (chmod 0700) without setgid")
    return path


def jobs() -> int:
    configured = os.environ.get(JOBS_VARIABLE)
    if configured:
        count = int(configured)
        if count < 1:
            raise ValueError(f"{JOBS_VARIABLE} must be at least 1")
        return count
    return (
        len(os.sched_getaffinity(0))
        if hasattr(os, "sched_getaffinity")
        else os.cpu_count() or 1
    )


def keeper_alive(home: Path) -> bool:
    """Whether a keeper holds the keeper lock, which a reused pid cannot fake."""
    try:
        descriptor = os.open(home / KEEPER_LOCK_NAME, os.O_RDONLY)
    except FileNotFoundError:
        return False
    try:
        fcntl.flock(descriptor, fcntl.LOCK_SH | fcntl.LOCK_NB)
    except BlockingIOError:
        return True
    finally:
        os.close(descriptor)
    return False


def keeper_record(home: Path) -> dict | None:
    """The live keeper's record, or None when it is gone or its pipe was replaced."""
    if not keeper_alive(home):
        return None
    try:
        record = json.loads((home / KEEPER_NAME).read_text(encoding="utf-8"))
        if (home / FIFO_NAME).lstat().st_ino != record["fifo"]:
            return None
    except (OSError, ValueError, KeyError):
        return None
    return record


def keep(home: Path, count: int) -> None:
    """The keeper: hold the pipe open with `count` tokens until told to stop or the pipe is replaced."""
    lock = os.open(home / KEEPER_LOCK_NAME, os.O_RDWR | os.O_CREAT, FIFO_MODE)
    fcntl.flock(lock, fcntl.LOCK_EX)
    fifo = home / FIFO_NAME
    descriptor = os.open(fifo, os.O_RDWR)
    os.write(descriptor, TOKEN * count)
    inode = os.fstat(descriptor).st_ino
    record = {"pid": os.getpid(), "jobs": count, "fifo": inode}
    staged = home / f"{KEEPER_NAME}.{os.getpid()}"
    staged.write_text(json.dumps(record), encoding="utf-8")
    staged.replace(home / KEEPER_NAME)
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(0))
    while True:
        time.sleep(WATCH_SECONDS)
        try:
            if fifo.lstat().st_ino != inode:
                return
        except FileNotFoundError:
            return


def start_keeper(home: Path) -> dict:
    """Start a keeper and wait for its own record.

    A new pipe can get the inode of the one it replaces, so until the new keeper records itself,
    the previous keeper's record can still look current.
    """
    fifo = home / FIFO_NAME
    fifo.unlink(missing_ok=True)
    os.mkfifo(fifo, FIFO_MODE)
    keeper = subprocess.Popen(
        [sys.executable, __file__, "keep", str(home), str(jobs())],
        stdin=subprocess.DEVNULL,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        start_new_session=True,
        close_fds=True,
    )
    deadline = time.monotonic() + READY_TIMEOUT_SECONDS
    while time.monotonic() < deadline:
        if (record := keeper_record(home)) and record["pid"] == keeper.pid:
            return record
        time.sleep(READY_POLL_SECONDS)
    raise Refused("the keeper did not start")


def stop_keeper(home: Path) -> None:
    record = keeper_record(home)
    (home / FIFO_NAME).unlink(missing_ok=True)
    if record is not None:
        os.kill(record["pid"], signal.SIGTERM)
    deadline = time.monotonic() + STOP_TIMEOUT_SECONDS
    while keeper_alive(home) and time.monotonic() < deadline:
        time.sleep(READY_POLL_SECONDS)


def locked(home: Path):
    descriptor = os.open(home / LOCK_NAME, os.O_RDWR | os.O_CREAT, FIFO_MODE)
    fcntl.flock(descriptor, fcntl.LOCK_EX)
    return os.fdopen(descriptor)


def free_tokens(home: Path) -> int:
    descriptor = os.open(home / FIFO_NAME, os.O_RDONLY | os.O_NONBLOCK)
    try:
        return int.from_bytes(
            fcntl.ioctl(descriptor, termios.FIONREAD, b"\0\0\0\0"), sys.byteorder
        )
    finally:
        os.close(descriptor)


def opened_elsewhere(fifo: os.stat_result, keeper_pid: int) -> bool | None:
    """Whether any of our processes but this one and the keeper has the pipe open; None without /proc."""
    if not PROC_FDS.is_dir():
        return None
    pipe = (fifo.st_dev, fifo.st_ino)
    skipped = {str(os.getpid()), str(keeper_pid)}
    for process in os.scandir("/proc"):
        if not process.name.isdigit() or process.name in skipped:
            continue
        try:
            if process.stat().st_uid != os.getuid():
                continue
            for descriptor in os.scandir(f"/proc/{process.name}/fd"):
                with contextlib.suppress(OSError):
                    found = os.stat(descriptor.path)
                    if (found.st_dev, found.st_ino) == pipe:
                        return True
        except OSError:
            continue
    return False


def refill(home: Path, record: dict) -> None:
    """Put back tokens that interrupted builds took with them, once no build has the pipe open.

    The free count must hold steady across the scan: a build that opened or closed the pipe
    meanwhile could otherwise be counted wrong, and the next `ensure` tries again.
    """
    fifo = home / FIFO_NAME
    before = free_tokens(home)
    if (
        before >= record["jobs"]
        or opened_elsewhere(fifo.stat(), record["pid"]) is not False
    ):
        return
    if free_tokens(home) != before:
        return
    descriptor = os.open(fifo, os.O_WRONLY | os.O_NONBLOCK)
    try:
        os.write(descriptor, TOKEN * (record["jobs"] - before))
    finally:
        os.close(descriptor)


def auth(home: Path) -> str:
    return f"-j --jobserver-auth=fifo:{home / FIFO_NAME}"


def ensure(home: Path) -> str:
    with locked(home):
        if (record := keeper_record(home)) is None:
            start_keeper(home)
        else:
            with contextlib.suppress(OSError):
                refill(home, record)
    return auth(home)


def reset(home: Path) -> str:
    with locked(home):
        stop_keeper(home)
        start_keeper(home)
    return auth(home)


def status(home: Path) -> str:
    record = keeper_record(home)
    if record is None:
        return "no keeper is running"
    return (
        f"{free_tokens(home)} of {record['jobs']} tokens free, keeper pid {record['pid']}, "
        f"{auth(home)}"
    )


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    commands = parser.add_subparsers(dest="command", required=True)
    for name in ("ensure", "status", "reset"):
        commands.add_parser(name)
    keeper = commands.add_parser("keep")
    keeper.add_argument("home", type=Path)
    keeper.add_argument("jobs", type=int)
    arguments = parser.parse_args()
    if arguments.command == "keep":
        keep(arguments.home, arguments.jobs)
        return 0
    if os.name != "posix":
        return 0
    try:
        home = private_directory(directory())
        action = {"ensure": ensure, "status": status, "reset": reset}[arguments.command]
        print(action(home))
    except (Refused, OSError, ValueError) as error:
        print(f"{PREFIX} {error}; builds run without the shared limit", file=sys.stderr)
        return 0 if arguments.command == "ensure" else 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
