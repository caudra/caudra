import os
import runpy
import subprocess
import tempfile
import unittest
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parent
HOOKS = SCRIPTS / "githooks"
CHECK = SCRIPTS / "check-large-files.py"
SEED = runpy.run_path(str(SCRIPTS / "seed-worktree-target.py"))
LIMITS = runpy.run_path(str(CHECK))
BINARY_LIMIT = LIMITS["BINARY_LIMIT"]
SIZE_LIMIT = LIMITS["SIZE_LIMIT"]
ALLOWLIST = LIMITS["ALLOWLIST"]
NULL_SHA = "0" * 40
REFUSAL = "over the size limits"
BRANCH = "main"
GUEST_BYTES = b"\0asm"
LOCAL_CRATES = {"caudra_agent"}
GIT_ENV = {
    "GIT_CONFIG_GLOBAL": os.devnull,
    "GIT_CONFIG_NOSYSTEM": "1",
    "GIT_AUTHOR_NAME": "Test",
    "GIT_AUTHOR_EMAIL": "test@example.com",
    "GIT_COMMITTER_NAME": "Test",
    "GIT_COMMITTER_EMAIL": "test@example.com",
}


def binary(size: int) -> bytes:
    return b"\0" * size


def text(size: int) -> bytes:
    return b"a" * size


def run(cwd: Path, *command: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        command,
        cwd=cwd,
        env=os.environ | GIT_ENV,
        capture_output=True,
        text=True,
        check=False,
    )


class Repository:
    def __init__(self, root: Path):
        self.root = root

    def git(self, *args: str) -> subprocess.CompletedProcess[str]:
        return run(self.root, "git", *args)

    def ok(self, *args: str) -> str:
        done = self.git(*args)
        if done.returncode:
            raise AssertionError(f"git {' '.join(args)} failed: {done.stderr}")
        return done.stdout.strip()

    def commit(self, files: dict[str, bytes | None]) -> str:
        for name, content in files.items():
            path = self.root / name
            if content is None:
                path.unlink()
                continue
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(content)
        self.ok("add", "--all")
        self.ok("commit", "--quiet", "--message", "change")
        return self.ok("rev-parse", "HEAD")


class GitHookTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory(prefix="githooks ")
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        remote = self.root / "remote.git"
        Repository(self.root).ok("init", "--quiet", "--bare", str(remote))
        self.work = Repository(self.root / "work")
        Repository(self.root).ok(
            "init", "--quiet", f"--initial-branch={BRANCH}", str(self.work.root)
        )
        self.work.ok("config", "core.hooksPath", str(HOOKS))
        self.work.ok("remote", "add", "origin", str(remote))
        self.work.commit({"README": text(1)})

    def push(self, *refs: str) -> subprocess.CompletedProcess[str]:
        return self.work.git("push", "origin", *(refs or (BRANCH,)))

    def assert_refused(self, pushed, path: str):
        self.assertNotEqual(pushed.returncode, 0, pushed.stderr)
        self.assertIn(REFUSAL, pushed.stderr)
        self.assertIn(path, pushed.stderr)

    def test_a_binary_over_the_limit_is_refused(self):
        self.work.commit({"assets/blob.bin": binary(BINARY_LIMIT + 1)})
        self.assert_refused(self.push(), "assets/blob.bin")
        self.assertEqual(self.work.ok("ls-remote", "origin"), "")

    def test_text_over_the_binary_limit_passes(self):
        self.work.commit({"data.json": text(BINARY_LIMIT * 4)})
        self.assertEqual(self.push().returncode, 0)

    def test_text_over_the_size_limit_is_refused(self):
        self.work.commit({"data.json": text(SIZE_LIMIT + 1)})
        self.assert_refused(self.push(), "data.json")

    def test_an_allowlisted_binary_passes(self):
        self.work.commit(
            {
                ALLOWLIST: b"# icons\nassets/*.png\n",
                "assets/logo.png": binary(BINARY_LIMIT + 1),
            }
        )
        self.assertEqual(self.push().returncode, 0)

    def test_a_blob_removed_later_in_the_same_push_is_refused(self):
        self.work.commit({"blob.bin": binary(BINARY_LIMIT + 1)})
        self.work.commit({"blob.bin": None})
        self.assert_refused(self.push(), "blob.bin")

    def test_a_blob_the_remote_already_has_passes_on_a_new_branch(self):
        self.work.commit(
            {ALLOWLIST: b"blob.bin\n", "blob.bin": binary(BINARY_LIMIT + 1)}
        )
        self.assertEqual(self.push().returncode, 0)
        self.work.ok("switch", "--quiet", "--create", "topic")
        self.work.commit({ALLOWLIST: None, "other": text(1)})
        self.assertEqual(self.push("topic").returncode, 0)

    def test_deleting_a_branch_passes(self):
        self.assertEqual(self.push(f"{BRANCH}:gone").returncode, 0)
        self.assertEqual(self.push("--delete", "gone").returncode, 0)

    def test_range_checks_only_what_head_adds(self):
        base = self.work.commit({"old.bin": binary(BINARY_LIMIT + 1)})
        self.work.commit({"new.txt": text(1)})

        def check(base_sha: str) -> subprocess.CompletedProcess[str]:
            return run(self.work.root, "python3", str(CHECK), "range", base_sha, "HEAD")

        self.assertEqual(check(base).returncode, 0)
        self.assertIn("old.bin", check(NULL_SHA).stderr)

    def test_a_new_worktree_gets_both_guests_and_no_code_worker(self):
        target = self.work.root / "target"
        guests = ("js-guest/js-guest.wasm", "syntax-guest/syntax-guest.wasm")
        for guest in guests:
            (target / guest).parent.mkdir(parents=True)
            (target / guest).write_bytes(GUEST_BYTES)
        (target / "code-worker").mkdir()
        linked = Repository(self.root / "linked")
        self.work.ok("worktree", "add", "--quiet", "-b", "linked", str(linked.root))
        for guest in guests:
            self.assertEqual((linked.root / "target" / guest).read_bytes(), GUEST_BYTES)
        self.assertFalse((linked.root / "target" / "code-worker").exists())


class SeedTargetTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory(prefix="seed ")
        self.addCleanup(temporary.cleanup)
        root = Path(temporary.name)
        self.source, self.destination = root / "main/debug", root / "linked/debug"

    def unit(self, package: str, unit: str, files: dict[str, bytes]) -> None:
        for name, content in files.items():
            path = self.source / "build" / package / unit / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(content)

    def seeded(self, package: str, unit: str, name: str) -> Path:
        return self.destination / "build" / package / unit / name

    def test_registry_units_are_linked_and_what_cargo_rewrites_is_copied(self):
        self.unit(
            "regex",
            "a1",
            {
                "fingerprint/lib-regex": b"fingerprint",
                "out/libregex-a1.rlib": b"rlib",
                "out/regex-a1.d": b"dep-info",
            },
        )
        self.unit(
            "ring",
            "b2",
            {
                "fingerprint/run-build-script": b"fingerprint",
                "out/generated.rs": b"generated",
                "run/output": b"cargo:rerun-if-changed=build.rs",
            },
        )
        self.unit("caudra-agent", "c3", {"out/libcaudra_agent-c3.rlib": b"rlib"})
        self.unit("regex-0123456789abcdef", "", {"output": b"old layout"})

        self.assertEqual(
            SEED["seed_profile"](self.source, self.destination, LOCAL_CRATES), 2
        )

        rlib = self.seeded("regex", "a1", "out/libregex-a1.rlib")
        self.assertTrue(
            rlib.samefile(self.source / "build/regex/a1/out/libregex-a1.rlib")
        )
        for package, unit, name in (
            ("regex", "a1", "out/regex-a1.d"),
            ("regex", "a1", "fingerprint/lib-regex"),
            ("ring", "b2", "out/generated.rs"),
            ("ring", "b2", "run/output"),
        ):
            with self.subTest(name=name):
                copied = self.seeded(package, unit, name)
                original = self.source / "build" / package / unit / name
                self.assertEqual(copied.read_bytes(), original.read_bytes())
                self.assertFalse(copied.samefile(original))
        self.assertFalse((self.destination / "build/caudra-agent").exists())
        self.assertFalse((self.destination / "build/regex-0123456789abcdef").exists())


if __name__ == "__main__":
    unittest.main()
