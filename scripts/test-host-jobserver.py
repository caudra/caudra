import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).with_name("host-jobserver.py")
JOBS = 3
NO_KEEPER = "no keeper is running"
OWNER_ONLY = "must be owner-only"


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
        if self.home.is_dir() and (self.home / "keeper.json").exists():
            pid = self.keeper_pid()
            try:
                os.kill(pid, 15)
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
