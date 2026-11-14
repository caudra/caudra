#!/usr/bin/env python3

import gzip
import hashlib
import importlib.util
import io
import json
import os
import tarfile
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

SPEC = importlib.util.spec_from_file_location(
    "build_js_guest", Path(__file__).with_name("build-js-guest.py")
)
if SPEC is None or SPEC.loader is None:
    raise ImportError("Cannot load build-js-guest.py")
GUEST = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(GUEST)

TOOLCHAIN = "rustc 1.100.0\nhost: x86_64-unknown-linux-gnu\n"
CLANG_VERSION = "clang version 18.1.3\n"
WASM = GUEST.WASM_MAGIC + b"guest body"
CLANG = "/llvm/bin/clang"
ARCHIVER = "/llvm/bin/llvm-ar"
TYPESCRIPT = b"var ts = {};\n"


def tarball(member: str, content: bytes) -> bytes:
    buffer = io.BytesIO()
    with tarfile.open(fileobj=buffer, mode="w:gz") as archive:
        info = tarfile.TarInfo(member)
        info.size = len(content)
        archive.addfile(info, io.BytesIO(content))
    return buffer.getvalue()


class BuildJsGuestTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory(prefix="test-js-guest-")
        self.addCleanup(temporary.cleanup)
        base = Path(temporary.name)
        self.guest = base / "guest"
        (self.guest / "src").mkdir(parents=True)
        (self.guest / "Cargo.toml").write_text('[package]\nname = "guest"\n')
        (self.guest / "Cargo.lock").write_text("version = 4\n")
        (self.guest / "src/lib.rs").write_text("pub fn guest() {}\n")
        self.root = base / "out"
        self.target_dir = base / "target"
        self.artifact = self.target_dir / GUEST.TARGET / "release" / GUEST.ARTIFACT

    def fingerprint(self):
        return GUEST.fingerprint(self.guest, TOOLCHAIN, CLANG_VERSION)

    def test_fingerprint_follows_sources_but_not_build_output(self):
        original = self.fingerprint()
        (self.guest / "target").mkdir()
        (self.guest / "target/output").write_text("build output")
        self.assertEqual(self.fingerprint(), original)
        (self.guest / "src/lib.rs").write_text("pub fn changed() {}\n")
        self.assertNotEqual(self.fingerprint(), original)

    def test_fingerprint_follows_toolchain_and_compiler(self):
        original = self.fingerprint()
        self.assertNotEqual(
            GUEST.fingerprint(self.guest, TOOLCHAIN + "x", CLANG_VERSION), original
        )
        self.assertNotEqual(
            GUEST.fingerprint(self.guest, TOOLCHAIN, CLANG_VERSION + "x"), original
        )

    def test_cache_requires_matching_fingerprint_and_bytes(self):
        self.root.mkdir()
        wasm = self.root / GUEST.OUTPUT
        stamp = self.root / GUEST.STAMP
        wasm.write_bytes(WASM)
        stamp.write_text(
            json.dumps({"fingerprint": "expected", "sha256": GUEST.sha256(wasm)})
        )
        self.assertTrue(GUEST.cached(wasm, stamp, "expected"))
        self.assertFalse(GUEST.cached(wasm, stamp, "other"))
        wasm.write_bytes(WASM + b"tampered")
        self.assertFalse(GUEST.cached(wasm, stamp, "expected"))
        wasm.unlink()
        self.assertFalse(GUEST.cached(wasm, stamp, "expected"))

    def run_build(self, force=False):
        def cargo(*_args, **_kwargs):
            self.artifact.parent.mkdir(parents=True, exist_ok=True)
            self.artifact.write_bytes(WASM)

        outputs = {"rustc": TOOLCHAIN, CLANG: CLANG_VERSION}
        with (
            patch.object(GUEST, "compiler", return_value=(CLANG, ARCHIVER)),
            patch.object(
                GUEST.subprocess,
                "check_output",
                side_effect=lambda command, **_: outputs[command[0]],
            ),
            patch.object(GUEST.subprocess, "run", side_effect=cargo) as run,
        ):
            wasm, digest = GUEST.build(self.guest, self.root, self.target_dir, force)
        return wasm, digest, run.call_count

    def test_second_build_is_a_cache_hit(self):
        wasm, digest, builds = self.run_build()
        self.assertEqual((wasm.read_bytes(), builds), (WASM, 1))
        self.assertEqual(self.run_build(), (wasm, digest, 0))
        self.assertEqual(self.run_build(force=True)[2], 1)

    def test_a_non_wasm_artifact_is_refused(self):
        with (
            patch.object(GUEST, "compiler", return_value=(CLANG, ARCHIVER)),
            patch.object(GUEST.subprocess, "check_output", return_value=TOOLCHAIN),
            patch.object(
                GUEST.subprocess,
                "run",
                side_effect=lambda *_a, **_k: (
                    self.artifact.parent.mkdir(parents=True, exist_ok=True),
                    self.artifact.write_bytes(b"not wasm"),
                ),
            ),
            self.assertRaisesRegex(RuntimeError, "not a WebAssembly module"),
        ):
            GUEST.build(self.guest, self.root, self.target_dir, False)
        self.assertFalse((self.root / GUEST.STAMP).exists())

    def test_build_environment_drops_ambient_flags_and_remaps_paths(self):
        ambient = {
            "RUSTFLAGS": "-C target-cpu=native",
            "CARGO_PROFILE_RELEASE_LTO": "off",
            "CARGO_BUILD_TARGET": "x86_64-unknown-linux-gnu",
            "CARGO_HOME": str(self.root / "cargo home"),
        }
        with patch.dict(os.environ, ambient):
            environment = GUEST.build_environment(
                CLANG, ARCHIVER, self.guest, self.target_dir
            )
        self.assertNotIn("RUSTFLAGS", environment)
        self.assertNotIn("CARGO_PROFILE_RELEASE_LTO", environment)
        self.assertNotIn("CARGO_BUILD_TARGET", environment)
        self.assertEqual(environment[GUEST.CC_VARIABLE], CLANG)
        self.assertEqual(environment[GUEST.AR_VARIABLE], ARCHIVER)
        rustflags = environment["CARGO_ENCODED_RUSTFLAGS"].split(
            GUEST.RUSTFLAGS_SEPARATOR
        )
        self.assertIn(f"--remap-path-prefix={self.guest}=/guest", rustflags)
        self.assertIn(
            f"-ffile-prefix-map={self.target_dir}=/target",
            environment[GUEST.CFLAGS_VARIABLE],
        )

    def test_configured_compiler_wins(self):
        configured = {GUEST.CC_VARIABLE: CLANG, GUEST.AR_VARIABLE: ARCHIVER}
        with patch.dict(os.environ, configured):
            self.assertEqual(GUEST.compiler(), (CLANG, ARCHIVER))

    def test_missing_wasm_compiler_names_the_fix(self):
        with (
            patch.dict(os.environ, {GUEST.CC_VARIABLE: "", GUEST.AR_VARIABLE: ""}),
            patch.object(GUEST.shutil, "which", return_value=None),
            self.assertRaisesRegex(RuntimeError, GUEST.CC_VARIABLE),
        ):
            GUEST.compiler()


class PrepareTypescriptTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory(prefix="test-typescript-")
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.tarball = tarball(GUEST.TYPESCRIPT_MEMBER, TYPESCRIPT)
        self.digest = hashlib.sha256(self.tarball).hexdigest()

    def prepare(self, served: bytes):
        with (
            patch.object(GUEST, "TYPESCRIPT_SHA256", self.digest),
            patch.object(
                GUEST.urllib.request,
                "urlopen",
                side_effect=lambda *_a, **_k: io.BytesIO(served),
            ) as urlopen,
        ):
            output, digest = GUEST.prepare_typescript(self.root, False)
        return output, digest, urlopen.call_count

    def test_typescript_is_fetched_once_and_gzipped(self):
        output, digest, fetches = self.prepare(self.tarball)
        self.assertEqual(
            (gzip.decompress(output.read_bytes()), fetches), (TYPESCRIPT, 1)
        )
        self.assertEqual(self.prepare(self.tarball), (output, digest, 0))

    def test_a_kept_tarball_is_reused_offline(self):
        output, digest, _ = self.prepare(self.tarball)
        output.unlink()
        self.assertEqual(self.prepare(self.tarball), (output, digest, 0))

    def test_a_tarball_with_another_hash_is_refused(self):
        with self.assertRaisesRegex(RuntimeError, "expected"):
            self.prepare(self.tarball + b"tampered")
        self.assertEqual(list(self.root.iterdir()), [])


if __name__ == "__main__":
    unittest.main()
