import json
import os
import runpy
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

LINT = runpy.run_path(str(Path(__file__).with_name("changed-lint.py")))
WEB_UI = ["--features", "caudra-serve/web-ui"]
WHOLE = ["--workspace"]
UNUSED_CARGO = ["cargo-must-not-run"]
DEPENDENCIES = {
    "caudra": {"caudra-serve", "caudra-ui"},
    "caudra-serve": {"caudra-agent"},
    "caudra-ui": {"caudra-agent"},
    "caudra-agent": set(),
}
ENABLED = {"caudra-agent": ["hooks", "git"]}
AGENT_FEATURES = ["--features", "caudra-agent/git,caudra-agent/hooks"]


class FeatureTests(unittest.TestCase):
    def test_features_of_unselected_packages_are_dropped(self):
        for selected, expected in (
            ({"caudra-agent"}, []),
            ({"caudra-ui"}, []),
            ({"caudra-serve"}, WEB_UI),
            ({"caudra"}, WEB_UI),
            ({"caudra-agent", "caudra"}, WEB_UI),
        ):
            with self.subTest(selected=selected):
                self.assertEqual(
                    LINT["reachable_features"](WEB_UI, selected, DEPENDENCIES),
                    expected,
                )

    def test_other_arguments_and_plain_features_stay(self):
        self.assertEqual(
            LINT["reachable_features"](
                ["--locked", "--features", "caudra-serve/web-ui,fast"],
                {"caudra-agent"},
                DEPENDENCIES,
            ),
            ["--locked", "--features", "fast"],
        )


@unittest.skipUnless(shutil.which("git"), "git required")
class SelectionTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory(prefix="changed lint ")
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
        packages = [
            {
                "name": name,
                "manifest_path": str(
                    self.root / ("" if name == "caudra" else name) / "Cargo.toml"
                ),
                "dependencies": [
                    {"name": dependency, "features": ENABLED.get(dependency, [])}
                    for dependency in dependencies
                ],
            }
            for name, dependencies in DEPENDENCIES.items()
        ]
        metadata = self.root / "metadata.json"
        metadata.write_text(json.dumps({"packages": packages}))
        fake = self.root / "cargo.py"
        fake.write_text(f"print(open({str(metadata)!r}).read())\n")
        self.cargo = [sys.executable, str(fake)]
        (self.root / ".gitignore").write_text("metadata.json\ncargo.py\n")
        self.write("caudra-agent/src/lib.rs", "src/main.rs")
        for args in (
            ["init", "--quiet", "--initial-branch", "main"],
            ["add", "--all"],
            ["commit", "--quiet", "-m", "base"],
        ):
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

    def test_changed_package_keeps_the_features_its_dependents_enable(self):
        self.write("caudra-agent/src/new.rs")
        self.assertEqual(
            LINT["selection"](self.cargo, self.root, "main", WEB_UI),
            ["-p", "caudra-agent", *AGENT_FEATURES],
        )

    def test_root_package_keeps_the_web_ui_feature(self):
        self.write("src/new.rs")
        self.assertEqual(
            LINT["selection"](self.cargo, self.root, "main", WEB_UI),
            ["-p", "caudra", *WEB_UI],
        )

    def test_full_run_triggers_lint_the_whole_workspace(self):
        self.assertEqual(
            LINT["selection"](UNUSED_CARGO, self.root, "main", WEB_UI),
            [*WHOLE, *WEB_UI],
        )
        for trigger in (
            "caudra-agent/Cargo.toml",
            "clippy.toml",
            "caudra-agent/clippy.toml",
            "rust-toolchain.toml",
            ".cargo/config.toml",
        ):
            with self.subTest(trigger=trigger):
                self.write(trigger)
                self.assertEqual(
                    LINT["selection"](UNUSED_CARGO, self.root, "main", WEB_UI),
                    [*WHOLE, *WEB_UI],
                )
                (self.root / trigger).unlink()


if __name__ == "__main__":
    unittest.main()
