import runpy
import shutil
import tempfile
import unittest
from pathlib import Path

PARITY = runpy.run_path(str(Path(__file__).with_name("feature-parity.py")))
BUILDS_TWICE = "build twice"
DEFAULTS = "default features"
DECLARES = "declares the `test-support` feature"
WORKSPACE = """[workspace]
members = ["hooks", "user"]
resolver = "2"
"""
HOOKS = """[package]
name = "hooks"
version = "0.1.0"
edition = "2021"

[features]
{features}
"""
USER = """[package]
name = "user"
version = "0.1.0"
edition = "2021"

[dependencies]
{normal}

[dev-dependencies]
{dev}

[target.'cfg(unix)'.dev-dependencies]
{unix_dev}
"""


@unittest.skipUnless(shutil.which("cargo"), "cargo required")
class FeatureParityTests(unittest.TestCase):
    def problems(self, features="", normal="", dev="", unix_dev=""):
        with tempfile.TemporaryDirectory(prefix="feature parity ") as temporary:
            root = Path(temporary).resolve()
            (root / "Cargo.toml").write_text(WORKSPACE)
            for name, manifest in (
                ("hooks", HOOKS.format(features=features)),
                ("user", USER.format(normal=normal, dev=dev, unix_dev=unix_dev)),
            ):
                (root / name / "src").mkdir(parents=True)
                (root / name / "src/lib.rs").touch()
                (root / name / "Cargo.toml").write_text(manifest)
            return PARITY["problems"](PARITY["metadata"](root)["packages"], root)

    def test_plain_dev_dependency_passes(self):
        self.assertEqual(self.problems(dev='hooks = { path = "../hooks" }'), [])

    def test_dev_dependency_features_are_refused_with_the_manifest(self):
        for dev, unix_dev in (
            ('hooks = { path = "../hooks", features = ["probe"] }', ""),
            ("", 'hooks = { path = "../hooks", features = ["probe"] }'),
        ):
            with self.subTest(dev=dev, unix_dev=unix_dev):
                [problem] = self.problems(
                    features="probe = []", dev=dev, unix_dev=unix_dev
                )
                self.assertIn("user/Cargo.toml", problem)
                self.assertIn("hooks", problem)
                self.assertIn(BUILDS_TWICE, problem)

    def test_dev_dependency_defaults_beyond_the_normal_dependency_are_refused(self):
        [problem] = self.problems(
            features='default = ["probe"]\nprobe = []',
            normal='hooks = { path = "../hooks", default-features = false }',
            dev='hooks = { path = "../hooks" }',
        )
        self.assertIn(DEFAULTS, problem)

    def test_matching_defaults_pass(self):
        self.assertEqual(
            self.problems(
                features='default = ["probe"]\nprobe = []',
                normal='hooks = { path = "../hooks" }',
                dev='hooks = { path = "../hooks" }',
            ),
            [],
        )

    def test_test_support_feature_is_refused(self):
        [problem] = self.problems(features="test-support = []")
        self.assertIn("hooks/Cargo.toml", problem)
        self.assertIn(DECLARES, problem)


if __name__ == "__main__":
    unittest.main()
