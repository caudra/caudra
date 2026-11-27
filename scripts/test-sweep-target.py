import json
import os
import runpy
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path

SCRIPT = Path(__file__).with_name("sweep-target.py")
SWEEP = runpy.run_path(str(SCRIPT))
HOUR = 60 * 60
DAY = 24 * HOUR
KIB = 1 << 10
SKIPPED = "a running Cargo build holds its lock"


class SweepTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory(prefix="sweep ")
        self.addCleanup(temporary.cleanup)
        self.target = Path(temporary.name)
        self.now = time.time()

    def profile(self, relative: str) -> Path:
        profile = self.target / relative
        profile.mkdir(parents=True, exist_ok=True)
        (profile / ".cargo-lock").touch()
        return profile

    def age(self, path: Path, accessed: float, modified: float | None = None):
        modified = accessed if modified is None else modified
        os.utime(path, (self.now - accessed, self.now - modified))

    def cache(self, relative: str, age: float, size: int = KIB) -> Path:
        path = self.target / relative
        self.profile(str(Path(relative).parent.parent))
        session = path / "s-session"
        session.mkdir(parents=True)
        (session / "query-cache.bin").write_bytes(bytes(size))
        self.age(path, age)
        return path

    def unit(
        self,
        package: str,
        unit_hash: str,
        used: float,
        built: float | None = None,
        profile_hash: int = 1,
        size: int = KIB,
    ) -> Path:
        built = used if built is None else built
        unit = self.profile("debug") / "build" / package / unit_hash
        fingerprint = unit / "fingerprint"
        fingerprint.mkdir(parents=True)
        (unit / "out").mkdir()
        (unit / "out" / f"lib{package}.rlib").write_bytes(bytes(size))
        record = fingerprint / f"lib-{package}.json"
        record.write_text(
            json.dumps({"profile": profile_hash, "features": "[]", "target": 7})
        )
        self.age(record, built)
        stamp = fingerprint / f"lib-{package}"
        stamp.write_text(unit_hash)
        self.age(stamp, used, built)
        self.age(unit, built)
        return unit

    def sweep(self, limit: str) -> subprocess.CompletedProcess:
        return subprocess.run(
            [
                sys.executable,
                str(SCRIPT),
                "--target-dir",
                str(self.target),
                "--limit",
                limit,
            ],
            check=True,
            capture_output=True,
            text=True,
        )

    def test_idle_caches_go_even_under_the_limit(self):
        idle = self.cache("debug/incremental/caudra_agent-old", 3 * DAY)
        recent = self.cache("debug/incremental/caudra_agent-new", 2 * HOUR)
        self.sweep("1G")
        self.assertFalse(idle.exists())
        self.assertTrue(recent.exists())

    def test_least_recently_compiled_go_until_the_total_fits(self):
        oldest = self.cache("debug/incremental/a-1", 5 * HOUR, 4 * KIB)
        middle = self.cache(
            "x86_64-unknown-linux-musl/debug/incremental/b-2", 4 * HOUR, 4 * KIB
        )
        newest = self.cache("release-fast/incremental/c-3", 3 * HOUR, 4 * KIB)
        self.sweep("5K")
        self.assertFalse(oldest.exists())
        self.assertFalse(middle.exists())
        self.assertTrue(newest.exists())

    def test_caches_compiled_within_the_active_window_survive_any_limit(self):
        active = self.cache("debug/incremental/caudra_ui-live", 10 * 60, 8 * KIB)
        unit = self.unit("dunce", "1", 10 * 60)
        result = self.sweep("1")
        self.assertTrue(active.exists())
        self.assertTrue(unit.exists())
        self.assertEqual(result.stdout, "")

    def test_idle_units_go_even_under_the_limit(self):
        idle = self.unit("dunce", "1", 3 * DAY)
        recent = self.unit("heck", "2", 2 * HOUR)
        self.sweep("1G")
        self.assertFalse(idle.exists())
        self.assertTrue(recent.exists())

    def test_reading_a_fingerprint_counts_as_use(self):
        read = self.unit("dunce", "1", 2 * HOUR, built=5 * DAY)
        self.sweep("1G")
        self.assertTrue(read.exists())

    def test_superseded_units_go_before_older_live_ones(self):
        live_elsewhere = self.unit("heck", "1", 6 * HOUR)
        superseded = self.unit("dunce", "2", 3 * HOUR, built=5 * HOUR)
        newest = self.unit("dunce", "3", 2 * HOUR)
        other_profile = self.unit("dunce", "4", 4 * HOUR, profile_hash=2)
        self.sweep("4K")
        self.assertFalse(superseded.exists())
        self.assertTrue(live_elsewhere.exists())
        self.assertTrue(newest.exists())
        self.assertTrue(other_profile.exists())

    @unittest.skipIf(os.name == "nt", "Cargo's build lock is a flock on Unix")
    def test_a_profile_a_running_build_locks_is_left_alone(self):
        import fcntl

        idle = self.unit("dunce", "1", 3 * DAY)
        with open(self.target / "debug/.cargo-build-lock", "a") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            result = self.sweep("1")
        self.assertTrue(idle.exists())
        self.assertIn(SKIPPED, result.stderr)

    def test_missing_target_directory_is_not_an_error(self):
        self.target = self.target / "absent"
        self.sweep("1G")

    def test_sizes_accept_byte_counts_and_suffixes(self):
        parse = SWEEP["parse_size"]
        for text, expected in (("512", 512), ("2k", 2 * KIB), ("1.5G", 3 << 29)):
            with self.subTest(text=text):
                self.assertEqual(parse(text), expected)


if __name__ == "__main__":
    unittest.main()
