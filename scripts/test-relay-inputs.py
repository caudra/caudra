import os
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import relay_inputs as relay

BUILDER = "rust:1.100.1-trixie@sha256:" + "a" * 64
GIT = "https://github.com/oxc-project/oxc#"
CHECKSUM = "b" * 64
RECIPE = """ARG BUILDER=rust:1.100.1-trixie
FROM ${BUILDER} AS builder
RUN cargo build --locked --release --package caudra-relay
FROM scratch AS binary
FROM debian AS runtime
"""


def fixture(root: Path, version: str) -> str:
    inputs = {
        "Cargo.toml": f"""[workspace]
resolver = "3"
[workspace.package]
version = "{version}"
edition = "2024"
[workspace.dependencies]
alias = {{ package = "derive", version = "1" }}
other = "2"
[profile.release]
lto = "thin"
""",
        "Cargo.lock": f"""[[package]]
name = "caudra-relay"
version = "{version}"
[[package]]
name = "workspace-hack"
version = "0.1.0"
[[package]]
name = "patch"
version = "1.0.0"
[[package]]
name = "derive"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "{CHECKSUM}"
[[package]]
name = "git-crate"
version = "0.1.0"
source = "git+{GIT}{"c" * 40}"
[[package]]
name = "other"
version = "2.0.0"
""",
        "rust-toolchain.toml": '[toolchain]\nchannel = "1.100.1"',
        ".cargo/config.toml": '[env]\nFLAGS = "1"',
        ".dockerignore": ".git\n",
        "caudra-relay/Cargo.toml": "[package]\nversion.workspace = true",
        "caudra-relay/Dockerfile": RECIPE,
        "caudra-relay/src/main.rs": "fn main() {}",
        "workspace-hack/Cargo.toml": '[package]\nversion = "0.1.0"',
        "workspace-hack/build.rs": "fn main() {}",
        "vendor/patch/Cargo.toml": '[package]\nversion = "1.0.0"',
        "vendor/patch/src/lib.rs": "pub fn f() {}",
    }
    for path, text in inputs.items():
        (root / path).parent.mkdir(parents=True, exist_ok=True)
        (root / path).write_text(text)
    subprocess.run(["git", "init", "-q"], cwd=root, check=True)
    subprocess.run(["git", "add", "--force", "."], cwd=root, check=True)
    return f"""0\tcaudra-relay v{version} ({root}/caudra-relay)\t
1\tworkspace-hack v0.1.0 ({root}/workspace-hack)\t
2\tpatch v1.0.0 ({root}/vendor/patch)\t
3\tderive v1.0.0 (proc-macro)\tdefault,macros
2\tgit-crate v0.1.0 ({GIT}cccccccc)\t
"""


class RelayInputs(unittest.TestCase):
    def setUp(self):
        self.enterContext(patch.dict(os.environ))
        for key in list(os.environ):
            if key.startswith("GIT_"):
                del os.environ[key]
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.tree = fixture(self.root, "1.0.0")
        self.enterContext(patch.object(relay, "ROOT", self.root))
        self.base = self.stamp()

    def stamp(self, tree=None, builder=BUILDER):
        with patch.object(relay, "cargo_tree", return_value=tree or self.tree):
            return relay.fingerprint(builder)

    def test_workspace_release_and_checkout_path_are_not_inputs(self):
        self.assertRegex(self.base, r"^[a-f0-9]{64}$")
        other = self.root / "another checkout"
        with patch.object(relay, "ROOT", other):
            self.assertEqual(self.base, self.stamp(fixture(other, "1.1.0")))

    def test_unrelated_changes_and_later_stages_are_not_inputs(self):
        (self.root / "README.md").write_text("docs")
        (self.root / ".cargo/dev-dylib.toml").write_text("[build]")
        for path, old, new in [
            ("Cargo.toml", 'other = "2"', 'other = "3"'),
            ("Cargo.lock", "2.0.0", "3.0.0"),
            (relay.DOCKERFILE, "scratch", "another-image"),
            (relay.DOCKERFILE, "debian", "debian:13"),
        ]:
            file = self.root / path
            file.write_text(file.read_text().replace(old, new))
        self.assertEqual(self.stamp(), self.base)

    def test_binary_inputs_change_the_stamp(self):
        self.assertNotEqual(self.base, self.stamp(builder=BUILDER[:-1] + "f"))
        for path, old, new in [
            ("Cargo.lock", CHECKSUM, "d" * 64),
            ("Cargo.lock", "c" * 40, "c" * 39 + "d"),
            ("Cargo.toml", "thin", "fat"),
            ("Cargo.toml", 'version = "1"', 'version = "1.0"'),
            ("rust-toolchain.toml", "1.100.1", "1.100.2"),
            (".cargo/config.toml", "FLAGS", "FLAGS2"),
            (".dockerignore", ".git", "target"),
            (relay.DOCKERFILE, "cargo build", "cargo build --features new"),
            ("vendor/patch/src/lib.rs", "fn f", "fn g"),
            ("workspace-hack/build.rs", "{}", "{ run(); }"),
            ("caudra-relay/src/main.rs", "{}", "{ run(); }"),
            ("caudra-relay/Cargo.toml", "[package]", '[package]\nedition = "2024"'),
        ]:
            file = self.root / path
            text = file.read_text()
            with self.subTest(path=path, old=old):
                file.write_text(text.replace(old, new))
                self.assertNotEqual(self.stamp(), self.base)
            file.write_text(text)

    def test_edges_features_and_proc_macros_change_the_stamp(self):
        for old, new in [
            ("3\tderive", "2\tderive"),
            (",macros", ""),
            (" (proc-macro)", ""),
        ]:
            with self.subTest(old=old):
                self.assertNotEqual(self.stamp(self.tree.replace(old, new)), self.base)

    def test_registry_version_matching_workspace_version_is_not_normalized(self):
        lock = self.root / "Cargo.lock"
        lock.write_text(
            lock.read_text().replace(
                '"derive"\nversion = "1.0.0"', '"derive"\nversion = "1.0.1"'
            )
        )
        self.assertNotEqual(
            self.stamp(self.tree.replace("derive v1.0.0", "derive v1.0.1")), self.base
        )

    def test_rejects_unpinned_builder_or_ambiguous_source(self):
        with self.assertRaises(ValueError):
            self.stamp(builder="rust:latest")
        lock = self.root / "Cargo.lock"
        lock.write_text(
            lock.read_text() + '[[package]]\nname = "derive"\nversion = "1.0.0"\n'
        )
        with self.assertRaisesRegex(ValueError, "derive"):
            self.stamp()


if __name__ == "__main__":
    unittest.main()
