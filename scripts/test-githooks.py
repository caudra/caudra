import os
import runpy
import subprocess
import tempfile
import unittest
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parent
HOOKS = SCRIPTS / "githooks"
CHECK = SCRIPTS / "check-large-files.py"
LIMITS = runpy.run_path(str(CHECK))
BINARY_LIMIT = LIMITS["BINARY_LIMIT"]
SIZE_LIMIT = LIMITS["SIZE_LIMIT"]
ALLOWLIST = LIMITS["ALLOWLIST"]
NULL_SHA = "0" * 40
REFUSAL = "over the size limits"
BRANCH = "main"
GUEST_BYTES = b"\0asm"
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

    def test_a_new_worktree_gets_the_js_guest_and_no_code_worker(self):
        target = self.work.root / "target"
        guest = target / "js-guest" / "js-guest.wasm"
        guest.parent.mkdir(parents=True)
        guest.write_bytes(GUEST_BYTES)
        (target / "code-worker").mkdir()
        linked = Repository(self.root / "linked")
        self.work.ok("worktree", "add", "--quiet", "-b", "linked", str(linked.root))
        self.assertEqual(
            (linked.root / "target" / "js-guest" / "js-guest.wasm").read_bytes(),
            GUEST_BYTES,
        )
        self.assertFalse((linked.root / "target" / "code-worker").exists())


if __name__ == "__main__":
    unittest.main()
