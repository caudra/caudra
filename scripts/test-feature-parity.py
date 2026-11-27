import runpy
import shutil
import tempfile
import unittest
from pathlib import Path

PARITY = runpy.run_path(str(Path(__file__).with_name("feature-parity.py")))
BUILDS_TWICE = "build twice"
DEFAULTS = "default features"
DECLARES = "declares the `test-support` feature"
DIFFERENT = "gets different features from its dependents"
WORKSPACE = """[workspace]
members = ["hooks", "user", "peer"]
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
PEER = """[package]
name = "peer"
version = "0.1.0"
edition = "2021"

[features]
{peer_features}

[dependencies]
{peer}
"""
PROBE = "default = []\nprobe = []"
HOOKS_DEPENDENCY = 'hooks = { path = "../hooks" }'


@unittest.skipUnless(shutil.which("cargo"), "cargo required")
class FeatureParityTests(unittest.TestCase):
    def problems(
        self, features="", normal="", dev="", unix_dev="", peer="", peer_features=""
    ):
        with tempfile.TemporaryDirectory(prefix="feature parity ") as temporary:
            root = Path(temporary).resolve()
            (root / "Cargo.toml").write_text(WORKSPACE)
            for name, manifest in (
                ("hooks", HOOKS.format(features=features)),
                ("user", USER.format(normal=normal, dev=dev, unix_dev=unix_dev)),
                ("peer", PEER.format(peer=peer, peer_features=peer_features)),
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

    def test_members_asking_for_the_same_features_pass(self):
        self.assertEqual(
            self.problems(
                features=PROBE, normal=HOOKS_DEPENDENCY, peer=HOOKS_DEPENDENCY
            ),
            [],
        )

    def test_members_asking_for_different_features_are_refused(self):
        [problem] = self.problems(
            features=PROBE,
            normal=HOOKS_DEPENDENCY,
            peer='hooks = { path = "../hooks", features = ["probe"] }',
        )
        self.assertIn(DIFFERENT, problem)
        self.assertIn("user/Cargo.toml: default;", problem)
        self.assertIn("peer/Cargo.toml: default, probe", problem)

    def test_defaults_that_turn_on_the_same_features_pass(self):
        self.assertEqual(
            self.problems(
                features='default = ["probe"]\nprobe = []',
                normal=HOOKS_DEPENDENCY,
                peer='hooks = { path = "../hooks", features = ["probe"] }',
            ),
            [],
        )

    def test_a_feature_another_member_always_turns_on_is_refused(self):
        [problem] = self.problems(
            features=PROBE,
            normal=f'{HOOKS_DEPENDENCY}\npeer = {{ path = "../peer", features = ["extra"] }}',
            peer=HOOKS_DEPENDENCY,
            peer_features='extra = ["hooks/probe"]',
        )
        self.assertIn(DIFFERENT, problem)
        self.assertIn("peer/Cargo.toml: default, probe", problem)

    def test_an_opt_in_feature_no_member_asks_for_passes(self):
        self.assertEqual(
            self.problems(
                features=PROBE,
                normal=HOOKS_DEPENDENCY,
                peer=HOOKS_DEPENDENCY,
                peer_features='extra = ["hooks/probe"]',
            ),
            [],
        )

    def test_test_support_feature_is_refused(self):
        [problem] = self.problems(features="test-support = []")
        self.assertIn("hooks/Cargo.toml", problem)
        self.assertIn(DECLARES, problem)


if __name__ == "__main__":
    unittest.main()
