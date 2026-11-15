import json
import os
import shutil
import signal
import subprocess
import sys
import tempfile
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CONFIG = ROOT / ".config/nextest.toml"
EXIT_CODE = 23
STDOUT = "test stdout"
STDERR = "test stderr"
GIT_REDIRECTIONS = (
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_IMPLICIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_CONFIG",
    "GIT_CONFIG_GLOBAL",
    "GIT_CONFIG_SYSTEM",
    "GIT_CONFIG_NOSYSTEM",
    "GIT_CONFIG_COUNT",
    "GIT_CONFIG_PARAMETERS",
    "GIT_NAMESPACE",
    "GIT_PREFIX",
    "GIT_CEILING_DIRECTORIES",
    "GIT_DISCOVERY_ACROSS_FILESYSTEM",
    "GIT_EXEC_PATH",
    "GIT_TEMPLATE_DIR",
    "GIT_REFLOG_ACTION",
    "GIT_EDITOR",
    "GIT_SEQUENCE_EDITOR",
    "GIT_INTERNAL_SUPER_PREFIX",
    "GIT_QUARANTINE_PATH",
    "GIT_SHALLOW_FILE",
    "GIT_REPLACE_REF_BASE",
    "GIT_NO_REPLACE_OBJECTS",
    "GIT_GRAFT_FILE",
    "GIT_REF_STORAGE_FORMAT",
    "GIT_REFERENCE_BACKEND",
    "GIT_OBJECT_STORAGE_FORMAT",
    "GIT_DEFAULT_REF_STORAGE_FORMAT",
    "GIT_DEFAULT_REF_FORMAT",
    "GIT_DEFAULT_OBJECT_STORAGE_FORMAT",
)
PROBE = """import json, os, sys
print(json.dumps({"args": sys.argv[1:], "cwd": os.getcwd(), "env": dict(os.environ)}))
"""
GIT_TEST = """#[cfg(test)]
mod tests {
    use std::env;
    use std::process::Command;

    #[test]
    fn writes_only_its_own_repository() {
        let root = env::var("TEST_REPOSITORY").unwrap();
        let commands: &[&[&str]] = &[
            &["init", "-q", "-b", "fixture"],
            &["config", "guard.written", "fixture"],
            &["commit", "-q", "--allow-empty", "-m", "fixture"],
        ];
        for args in commands {
            let output = Command::new("git")
                .args(["-c", "user.email=test@example.invalid",
                       "-c", "commit.gpgsign=false", "-c", "init.templateDir=",
                       "-c", "core.hooksPath="])
                .args(*args)
                .current_dir(&root)
                .env("GIT_CONFIG_COUNT", "1")
                .env("GIT_CONFIG_KEY_0", "user.name")
                .env("GIT_CONFIG_VALUE_0", "Child override")
                .output()
                .unwrap();
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        }
    }
}
"""


def wrapper() -> list[str]:
    return tomllib.loads(CONFIG.read_text())["scripts"]["wrapper"]["git-environment"][
        "command"
    ]


@unittest.skipUnless(os.name == "posix", "Unix nextest wrapper")
class WrapperTests(unittest.TestCase):
    def test_removes_inherited_git_variables_but_keeps_other_environment_and_arguments(
        self,
    ):
        with tempfile.TemporaryDirectory(prefix="nextest wrapper ") as temporary:
            env = (
                dict(os.environ)
                | dict.fromkeys(GIT_REDIRECTIONS, temporary)
                | {
                    "GIT_CONFIG_COUNT": "1",
                    "GIT_CONFIG_KEY_0": "user.name",
                    "GIT_CONFIG_VALUE_0": "Inherited",
                    "TEST_PRESERVED": "kept",
                }
            )
            arguments = ["argument with spaces", "", "--exact", "quote'\""]
            result = subprocess.run(
                [*wrapper(), sys.executable, "-c", PROBE, *arguments],
                cwd=temporary,
                env=env,
                capture_output=True,
                text=True,
                check=True,
            )
            observed = json.loads(result.stdout)
            self.assertEqual(observed["args"], arguments)
            self.assertEqual(Path(observed["cwd"]), Path(temporary).resolve())
            self.assertEqual(observed["env"]["TEST_PRESERVED"], env["TEST_PRESERVED"])
            self.assertTrue(set(GIT_REDIRECTIONS).isdisjoint(observed["env"]))
            for key in ("GIT_CONFIG_KEY_0", "GIT_CONFIG_VALUE_0"):
                self.assertEqual(observed["env"][key], env[key])

    def test_preserves_failure_status_and_output(self):
        result = subprocess.run(
            [
                *wrapper(),
                sys.executable,
                "-c",
                (
                    f"import sys; print({STDOUT!r}); print({STDERR!r}, file=sys.stderr); "
                    f"sys.exit({EXIT_CODE})"
                ),
            ],
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(result.returncode, EXIT_CODE)
        self.assertEqual(result.stdout, STDOUT + "\n")
        self.assertEqual(result.stderr, STDERR + "\n")

    def test_preserves_signal_termination(self):
        result = subprocess.run(
            [
                *wrapper(),
                sys.executable,
                "-c",
                "import os, signal; os.kill(os.getpid(), signal.SIGTERM)",
            ],
            check=False,
        )
        self.assertEqual(result.returncode, -signal.SIGTERM)


@unittest.skipUnless(
    os.name == "posix" and shutil.which("cargo-nextest") and shutil.which("git"),
    "Unix, nextest and git required",
)
class NextestTests(unittest.TestCase):
    def test_inherited_git_environment_cannot_write_into_the_sentinel(self):
        with tempfile.TemporaryDirectory(prefix="nextest sentinel ") as temporary:
            root = Path(temporary).resolve()
            sentinel = root / "sentinel"
            fixture = root / "fixture"
            repository = root / "repository"
            for directory in (sentinel, fixture, repository):
                directory.mkdir()
            clean = {
                key: value
                for key, value in os.environ.items()
                if not key.startswith("GIT_")
            }
            subprocess.run(
                [
                    "git",
                    "-c",
                    "init.templateDir=",
                    "init",
                    "-q",
                    "-b",
                    "sentinel",
                    str(sentinel),
                ],
                env=clean,
                check=True,
            )
            subprocess.run(
                [
                    "git",
                    "-C",
                    str(sentinel),
                    "-c",
                    "user.name=Sentinel",
                    "-c",
                    "user.email=test@example.invalid",
                    "-c",
                    "commit.gpgsign=false",
                    "-c",
                    "core.hooksPath=",
                    "commit",
                    "-q",
                    "--allow-empty",
                    "-m",
                    "sentinel",
                ],
                env=clean,
                check=True,
            )
            (sentinel / "global-config").write_text("[guard]\n\tvalue = sentinel\n")
            metadata = sentinel / ".git"
            inherited = clean | {
                "GIT_DIR": str(metadata),
                "GIT_WORK_TREE": str(sentinel),
                "GIT_COMMON_DIR": str(metadata),
                "GIT_INDEX_FILE": str(metadata / "index"),
                "GIT_OBJECT_DIRECTORY": str(metadata / "objects"),
                "GIT_ALTERNATE_OBJECT_DIRECTORIES": str(metadata / "objects"),
                "GIT_CONFIG": str(metadata / "config"),
                "GIT_CONFIG_GLOBAL": str(sentinel / "global-config"),
                "GIT_CONFIG_SYSTEM": str(sentinel / "global-config"),
                "GIT_CONFIG_NOSYSTEM": "1",
                "GIT_CONFIG_PARAMETERS": "'guard.inherited=sentinel'",
                "GIT_CONFIG_COUNT": "1",
                "GIT_CONFIG_KEY_0": "user.name",
                "GIT_CONFIG_VALUE_0": "Inherited",
                "GIT_NAMESPACE": "sentinel",
                "GIT_CEILING_DIRECTORIES": str(root),
                "GIT_IMPLICIT_WORK_TREE": "0",
                "GIT_GRAFT_FILE": str(metadata / "info/grafts"),
                "GIT_SHALLOW_FILE": str(metadata / "shallow"),
                "GIT_REPLACE_REF_BASE": "refs/sentinel/",
                "GIT_NO_REPLACE_OBJECTS": "1",
                "GIT_PREFIX": "",
                "TMPDIR": str(root),
                "TEST_REPOSITORY": str(repository),
            }
            (fixture / "Cargo.toml").write_text(
                '[package]\nname = "git-environment-pin"\nversion = "0.0.0"\n'
                'edition = "2024"\n[lib]\nname = "mcp_servers"\n[workspace]\n'
            )
            (fixture / "src").mkdir()
            (fixture / "src/lib.rs").write_text(GIT_TEST)
            (fixture / ".config").mkdir()
            shutil.copyfile(CONFIG, fixture / ".config/nextest.toml")
            (fixture / "scripts").mkdir()
            shutil.copyfile(
                ROOT / "scripts/nextest-cache-dir.py",
                fixture / "scripts/nextest-cache-dir.py",
            )
            before = snapshot(sentinel)
            result = subprocess.run(
                ["cargo", "nextest", "run", "-j", "1", "--failure-output", "final"],
                cwd=fixture,
                env=inherited,
                capture_output=True,
                text=True,
                check=False,
            )
            after = snapshot(sentinel)
            changed = sorted(
                path
                for path in before.keys() | after.keys()
                if before.get(path) != after.get(path)
            )
            self.assertEqual(before, after, f"Sentinel files changed: {changed}")
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertEqual(
                (repository / ".git/HEAD").read_text(), "ref: refs/heads/fixture\n"
            )
            self.assertIn("written = fixture", (repository / ".git/config").read_text())
            self.assertTrue((repository / ".git/refs/heads/fixture").is_file())


def snapshot(root: Path) -> dict[str, bytes]:
    return {
        path.relative_to(root).as_posix(): path.read_bytes()
        for path in root.rglob("*")
        if path.is_file()
    }


if __name__ == "__main__":
    unittest.main()
