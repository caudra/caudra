import fcntl
import importlib.util
import json
import os
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest import mock

SCRIPT = Path(__file__).with_name("host-jobserver.py")
JOBS = 3
EXIT_TIMEOUT_SECONDS = 10
POLL_SECONDS = 0.05
UNRECORDED_TIMEOUT_SECONDS = 0.2
PID_ABOVE_ANY_PID_MAX = 2**22 + 1
NO_KEEPER = "no keeper is running"
OWNER_ONLY = "must be owner-only"
SPEC = importlib.util.spec_from_file_location("host_jobserver", SCRIPT)
if SPEC is None or SPEC.loader is None:
    raise ImportError("Cannot load host-jobserver.py")
JOBSERVER = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(JOBSERVER)


@unittest.skipUnless(os.name == "posix", "named-pipe jobservers need Unix")
class HostJobserverTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory(prefix="jobserver ")
        self.addCleanup(temporary.cleanup)
        self.parent = Path(temporary.name)
        self.parent.chmod(0o700)
        self.home = self.parent / "jobs"
        self.env = os.environ | {
            "CAUDRA_JOBSERVER_DIR": str(self.home),
            "BUILD_JOBS": str(JOBS),
        }
        self.addCleanup(self.stop)

    def run_script(self, command: str):
        return subprocess.run(
            [sys.executable, str(SCRIPT), command],
            env=self.env,
            capture_output=True,
            text=True,
            check=False,
            timeout=30,
        )

    def stop(self):
        if self.home.is_dir() and "keeper pid" in self.run_script("status").stdout:
            try:
                os.kill(self.keeper_pid(), 15)
            except ProcessLookupError:
                pass

    def keeper_pid(self) -> int:
        status = self.run_script("status").stdout
        return int(status.split("keeper pid ")[1].split(",")[0])

    def fifo(self) -> Path:
        return self.home / "jobserver.fifo"

    def take(self, count: int) -> int:
        descriptor = os.open(self.fifo(), os.O_RDONLY | os.O_NONBLOCK)
        try:
            return len(os.read(descriptor, count))
        except BlockingIOError:
            return 0
        finally:
            os.close(descriptor)

    def test_ensure_hands_out_exactly_the_configured_tokens(self):
        result = self.run_script("ensure")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(
            result.stdout.strip(), f"-j --jobserver-auth=fifo:{self.fifo()}"
        )
        self.assertEqual(self.home.stat().st_mode & 0o777, 0o700)
        self.assertIn(f"{JOBS} of {JOBS} tokens free", self.run_script("status").stdout)
        self.assertEqual(self.take(JOBS + 1), JOBS)

    def test_second_ensure_reuses_the_keeper(self):
        self.run_script("ensure")
        first = self.keeper_pid()
        self.assertEqual(self.run_script("ensure").returncode, 0)
        self.assertEqual(self.keeper_pid(), first)

    def test_reset_replaces_lost_tokens(self):
        self.run_script("ensure")
        first = self.keeper_pid()
        self.assertEqual(self.take(2), 2)
        self.assertIn(
            f"{JOBS - 2} of {JOBS} tokens free", self.run_script("status").stdout
        )
        result = self.run_script("reset")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNotEqual(self.keeper_pid(), first)
        self.assertIn(f"{JOBS} of {JOBS} tokens free", self.run_script("status").stdout)

    def test_start_ignores_the_previous_keepers_record_on_a_reused_inode(self):
        self.home.mkdir(mode=0o700)
        lock = os.open(self.home / "keeper.lock", os.O_RDWR | os.O_CREAT, 0o600)
        self.addCleanup(os.close, lock)

        def locked_but_not_yet_recorded(*_args, **_kwargs):
            fcntl.flock(lock, fcntl.LOCK_EX)
            record = {
                "pid": PID_ABOVE_ANY_PID_MAX,
                "jobs": JOBS,
                "fifo": self.fifo().stat().st_ino,
            }
            (self.home / "keeper.json").write_text(json.dumps(record))
            return SimpleNamespace(pid=os.getpid())

        with (
            mock.patch.object(
                JOBSERVER.subprocess, "Popen", locked_but_not_yet_recorded
            ),
            mock.patch.object(
                JOBSERVER, "READY_TIMEOUT_SECONDS", UNRECORDED_TIMEOUT_SECONDS
            ),
            self.assertRaises(JOBSERVER.Refused),
        ):
            JOBSERVER.start_keeper(self.home)

    @unittest.skipUnless(Path("/proc/self/fd").is_dir(), "refill reads /proc")
    def test_ensure_puts_back_tokens_once_no_build_has_the_pipe_open(self):
        self.run_script("ensure")
        build = os.open(self.fifo(), os.O_RDONLY | os.O_NONBLOCK)
        self.assertEqual(len(os.read(build, 2)), 2)
        self.run_script("ensure")
        self.assertIn(f"{JOBS - 2} of {JOBS}", self.run_script("status").stdout)
        os.close(build)
        self.run_script("ensure")
        self.assertIn(f"{JOBS} of {JOBS}", self.run_script("status").stdout)

    def test_a_live_process_reusing_the_keeper_pid_is_no_keeper(self):
        self.run_script("ensure")
        keeper = self.keeper_pid()
        os.kill(keeper, 15)
        self.wait_until_gone(keeper)
        self.fifo().unlink(missing_ok=True)
        os.mkfifo(self.fifo(), 0o600)
        record = {"pid": os.getpid(), "jobs": JOBS, "fifo": self.fifo().stat().st_ino}
        (self.home / "keeper.json").write_text(json.dumps(record))
        self.assertIn(NO_KEEPER, self.run_script("status").stdout)

    def test_keeper_exits_when_its_pipe_is_removed(self):
        self.run_script("ensure")
        keeper = self.keeper_pid()
        self.fifo().unlink()
        self.wait_until_gone(keeper)

    def wait_until_gone(self, pid: int):
        deadline = time.monotonic() + EXIT_TIMEOUT_SECONDS
        while time.monotonic() < deadline:
            try:
                os.kill(pid, 0)
            except ProcessLookupError:
                return
            time.sleep(POLL_SECONDS)
        self.fail(f"process {pid} is still running")

    def test_status_without_keeper_says_so(self):
        self.assertIn(NO_KEEPER, self.run_script("status").stdout)

    def test_shared_or_setgid_directory_is_refused(self):
        for mode in (0o775, 0o2700):
            with self.subTest(mode=oct(mode)):
                self.home.mkdir(exist_ok=True)
                self.home.chmod(mode)
                result = self.run_script("ensure")
                self.assertEqual(result.returncode, 0)
                self.assertEqual(result.stdout, "")
                self.assertIn(OWNER_ONLY, result.stderr)
                self.assertFalse(self.fifo().exists())


if __name__ == "__main__":
    unittest.main()
