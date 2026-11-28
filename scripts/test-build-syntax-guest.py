#!/usr/bin/env python3

import importlib.util
import json
import tempfile
import unittest
from dataclasses import replace
from pathlib import Path
from unittest.mock import patch

SPEC = importlib.util.spec_from_file_location(
    "build_syntax_guest", Path(__file__).with_name("build-syntax-guest.py")
)
if SPEC is None or SPEC.loader is None:
    raise ImportError("Cannot load build-syntax-guest.py")
GUEST = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(GUEST)
SHARED = GUEST.wasm_guest_build

HEADER = SHARED.WASM_MAGIC + GUEST.WASM_VERSION
TYPE_SECTION = bytes([1, 4, 1, 0x60, 0, 0])
FUNCTION_IMPORT = bytes([2, 13, 1, 3]) + b"env" + bytes([5]) + b"abort" + bytes([0, 0])
MEMORY_IMPORT = (
    bytes([2, 13, 1, 3]) + b"env" + bytes([3]) + b"mem" + bytes([2, 1, 1, 2])
)
EMPTY_IMPORTS = bytes([2, 1, 0])
TOOLCHAIN = "rustc 1.100.0\nhost: x86_64-unknown-linux-gnu\n"
CLANG = "/llvm/bin/clang"
ARCHIVER = "/llvm/bin/llvm-ar"
REGISTRY = "/cargo/registry/src/index/tree-sitter-language-0.1.9"


def metadata(*names: str) -> str:
    return json.dumps(
        {
            "packages": [
                {"name": name, "manifest_path": f"{REGISTRY}/Cargo.toml"}
                for name in names
            ]
        }
    )


class ImportCheckTests(unittest.TestCase):
    def test_a_module_without_imports_passes(self):
        self.assertEqual(GUEST.imports(HEADER + TYPE_SECTION), [])
        self.assertEqual(GUEST.imports(HEADER + TYPE_SECTION + EMPTY_IMPORTS), [])

    def test_imports_are_named(self):
        self.assertEqual(
            GUEST.imports(HEADER + TYPE_SECTION + FUNCTION_IMPORT), ["env.abort"]
        )
        self.assertEqual(GUEST.imports(HEADER + MEMORY_IMPORT), ["env.mem"])

    def test_a_truncated_module_is_refused(self):
        module = HEADER + TYPE_SECTION + FUNCTION_IMPORT
        for end in (len(HEADER) - 1, len(module) - 1):
            with self.subTest(end=end), self.assertRaises(RuntimeError):
                GUEST.imports(module[:end])

    def test_require_no_imports_names_the_symbol(self):
        with tempfile.TemporaryDirectory(prefix="test-syntax-guest-") as directory:
            artifact = Path(directory) / GUEST.ARTIFACT
            artifact.write_bytes(HEADER + FUNCTION_IMPORT)
            with self.assertRaisesRegex(RuntimeError, "env.abort"):
                GUEST.require_no_imports(artifact)
            artifact.write_bytes(HEADER + TYPE_SECTION)
            GUEST.require_no_imports(artifact)


class SyntaxGuestBuildTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory(prefix="test-syntax-guest-")
        self.addCleanup(temporary.cleanup)
        base = Path(temporary.name)
        self.crate = base / "guest"
        (self.crate / "src").mkdir(parents=True)
        (self.crate / "Cargo.toml").write_text('[package]\nname = "guest"\n')
        (self.crate / "src/lib.rs").write_text("pub fn guest() {}\n")
        self.abi = base / "abi.rs"
        self.abi.write_text("pub const VERSION: u32 = 1;\n")
        self.root = base / "out"
        self.target_dir = base / "target"
        self.artifact = self.target_dir / SHARED.TARGET / "release" / GUEST.ARTIFACT

    def spec(self, *names: str):
        with patch.object(
            GUEST.subprocess, "check_output", return_value=metadata(*names)
        ):
            spec = GUEST.guest(self.crate)
        return replace(spec, extra_sources=(self.abi,))

    def test_build_overrides_tree_sitter_language_and_forces_the_compat_header(self):
        spec = self.spec("tree-sitter", GUEST.LANGUAGE_PACKAGE)
        headers = str(Path(REGISTRY) / GUEST.LANGUAGE_HEADERS)
        self.assertIn(
            f"{GUEST.LINKS_OVERRIDE}.wasm-headers={json.dumps(headers)}",
            spec.cargo_config,
        )
        command = SHARED.cargo("build", spec, self.target_dir)
        self.assertIn(f"{GUEST.LINKS_OVERRIDE}.wasm-src", " ".join(command))
        cflags = SHARED.build_environment(CLANG, ARCHIVER, spec, self.target_dir)[
            SHARED.CFLAGS_VARIABLE
        ]
        self.assertIn(f"-isystem {headers}", cflags)
        self.assertIn(f"-include {self.crate / GUEST.COMPAT_HEADER}", cflags)

    def test_a_guest_without_tree_sitter_language_is_refused(self):
        with self.assertRaisesRegex(RuntimeError, GUEST.LANGUAGE_PACKAGE):
            self.spec("tree-sitter")

    def test_fingerprint_follows_the_shared_abi(self):
        spec = self.spec(GUEST.LANGUAGE_PACKAGE)
        original = SHARED.fingerprint(spec, TOOLCHAIN, CLANG)
        self.abi.write_text("pub const VERSION: u32 = 2;\n")
        self.assertNotEqual(SHARED.fingerprint(spec, TOOLCHAIN, CLANG), original)

    def test_a_module_with_imports_is_never_published(self):
        spec = self.spec(GUEST.LANGUAGE_PACKAGE)

        def cargo(*_args, **_kwargs):
            self.artifact.parent.mkdir(parents=True, exist_ok=True)
            self.artifact.write_bytes(HEADER + FUNCTION_IMPORT)

        with (
            patch.object(SHARED, "compiler", return_value=(CLANG, ARCHIVER)),
            patch.object(SHARED.subprocess, "check_output", return_value=TOOLCHAIN),
            patch.object(SHARED.subprocess, "run", side_effect=cargo),
            self.assertRaisesRegex(RuntimeError, "env.abort"),
        ):
            SHARED.build(spec, self.root, self.target_dir, False)
        self.assertFalse((self.root / SHARED.STAMP).exists())
        self.assertFalse((self.root / GUEST.OUTPUT).exists())


if __name__ == "__main__":
    unittest.main()
