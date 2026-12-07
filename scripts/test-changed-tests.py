import os
import runpy
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

SCRIPT = Path(__file__).with_name("changed-tests.py")
CHANGED = runpy.run_path(str(SCRIPT))
FullRun = CHANGED["FullRun"]
NO_CHANGES = "no changes since the merge base"
UNOWNED = "belongs to no workspace package"
EVERY_PACKAGE = "can affect every package"
UNUSED_CARGO = ["cargo-must-not-run"]
ROOT = Path("/workspace")
PACKAGES = {
    "caudra": ROOT,
    "caudra-ui": ROOT / "caudra-ui",
    "caudra-agent": ROOT / "caudra-agent",
    "workcell-environment": ROOT / "workcell/crates/environment",
    "workcell-js-runtime": ROOT / "workcell/crates/js-runtime",
}
FULL_RUN_PATHS = (
    "Cargo.lock",
    "Cargo.toml",
    "caudra-ui/Cargo.toml",
    "caudra-serve/build.rs",
    ".config/nextest.toml",
    "scripts/release.py",
    "workcell/crates/js-guest/src/abi.rs",
)


class RuleTests(unittest.TestCase):
    def test_each_full_run_rule_names_the_path(self):
        for path in FULL_RUN_PATHS:
            with self.subTest(path=path):
                with self.assertRaisesRegex(FullRun, EVERY_PACKAGE) as raised:
                    CHANGED["check_partial_run"](["caudra-ui/src/lib.rs", path])
                self.assertIn(path, str(raised.exception))

    def test_empty_diff_runs_the_full_suite(self):
        with self.assertRaisesRegex(FullRun, NO_CHANGES):
            CHANGED["check_partial_run"]([])

    def test_lookalike_paths_stay_partial(self):
        CHANGED["check_partial_run"](
            ["caudra-ui/src/build.rs.snap", "docs/scripts.md", "caudra-ui/config/x.rs"]
        )

    def test_filter_joins_each_owning_package_once_in_name_order(self):
        paths = ["caudra-ui/src/a.rs", "caudra-agent/src/b.rs", "caudra-ui/tests/c.rs"]
        self.assertEqual(
            CHANGED["nextest_filter"](ROOT, paths, PACKAGES),
            "rdeps(caudra-agent) | rdeps(caudra-ui)",
        )

    def test_deepest_manifest_directory_owns_the_path(self):
        for path, package in (
            ("workcell/crates/js-runtime/src/lib.rs", "workcell-js-runtime"),
            ("workcell/crates/environment/src/lib.rs", "workcell-environment"),
            ("workcell/README.md", "caudra"),
            ("caudra-ui-extra/src/lib.rs", "caudra"),
            ("docs/content/tools.md", "caudra"),
        ):
            with self.subTest(path=path):
                self.assertEqual(
                    CHANGED["nextest_filter"](ROOT, [path], PACKAGES),
                    f"rdeps({package})",
                )

    def test_a_project_hook_runs_the_tests_that_read_it(self):
        self.assertEqual(
            CHANGED["nextest_filter"](ROOT, [".caudra/hooks/sync-main.ts"], PACKAGES),
            "rdeps(caudra-agent)",
        )

    def test_path_outside_every_package_runs_the_full_suite(self):
        packages = {name: path for name, path in PACKAGES.items() if path != ROOT}
        with self.assertRaisesRegex(FullRun, UNOWNED):
            CHANGED["nextest_filter"](ROOT, ["README.md"], packages)


@unittest.skipUnless(shutil.which("git"), "git required")
class GitTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory(prefix="changed tests ")
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        environment = patch.dict(
            os.environ,
            {
                "GIT_CEILING_DIRECTORIES": str(self.root.parent),
                "GIT_CONFIG_GLOBAL": os.devnull,
                "GIT_CONFIG_NOSYSTEM": "1",
            },
        )
        environment.start()
        self.addCleanup(environment.stop)

    def git(self, *args: str):
        subprocess.run(
            ["git", "-c", "user.name=t", "-c", "user.email=t@t", *args],
            cwd=self.root,
            check=True,
            capture_output=True,
        )

    def write(self, *paths: str):
        for path in paths:
            (self.root / path).parent.mkdir(parents=True, exist_ok=True)
            (self.root / path).write_text(path, encoding="utf-8")

    def commit(self, message: str):
        self.git("add", "--all")
        self.git("commit", "--quiet", "-m", message)

    def repository(self):
        self.git("init", "--quiet", "--initial-branch", "main")
        self.write("a/edited.rs", "b/old.rs", "c/deleted.rs", "d/kept.rs")
        (self.root / ".gitignore").write_text("ignored/\n", encoding="utf-8")
        self.commit("base")
        self.git("switch", "--quiet", "--create", "feature")

    def test_lists_committed_staged_renamed_deleted_and_untracked_files(self):
        self.repository()
        self.write("e/committed.rs")
        self.commit("feature")
        self.git("switch", "--quiet", "main")
        self.write("g/on-main.rs")
        self.commit("main moves on")
        self.git("switch", "--quiet", "feature")
        self.git("mv", "b/old.rs", "b/new.rs")
        self.git("rm", "--quiet", "c/deleted.rs")
        (self.root / "a/edited.rs").write_text("edited", encoding="utf-8")
        self.write("f/untracked.rs", "ignored/build.rs")
        top, paths = CHANGED["changed_files"](self.root, "main")
        self.assertEqual(top, self.root)
        self.assertEqual(
            paths,
            [
                "a/edited.rs",
                "b/new.rs",
                "b/old.rs",
                "c/deleted.rs",
                "e/committed.rs",
                "f/untracked.rs",
            ],
        )

    def test_base_defaults_to_the_upstream_then_main(self):
        self.repository()
        self.assertEqual(CHANGED["default_base"](self.root), "main")
        self.git("branch", "--quiet", "integration", "main")
        self.git("branch", "--quiet", "--set-upstream-to", "integration")
        self.assertEqual(CHANGED["default_base"](self.root), "integration")

    def test_git_failures_select_the_full_suite(self):
        self.assertEqual(CHANGED["selection"](UNUSED_CARGO, self.root, None), [])
        self.repository()
        self.write("a/new.rs")
        self.assertEqual(CHANGED["selection"](UNUSED_CARGO, self.root, "missing"), [])

    def test_clean_branch_selects_the_full_suite(self):
        self.repository()
        self.assertEqual(CHANGED["selection"](UNUSED_CARGO, self.root, "main"), [])


if __name__ == "__main__":
    unittest.main()
