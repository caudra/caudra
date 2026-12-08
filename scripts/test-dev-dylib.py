import json
import os
import runpy
import subprocess
import tempfile
import unittest
from pathlib import Path

SCRIPTS = Path(__file__).parent
LINKER = SCRIPTS / "dev-dylib" / "cc"
RUSTC = SCRIPTS / "dev-dylib" / "rustc"
CONFIG = runpy.run_path(str(SCRIPTS / "dev-dylib.py"))
HOST = "x86_64-test-linux-gnu"
FOREIGN_TARGET = "wasm32-unknown-unknown"
RECORDER = f"""#!/usr/bin/env python3
import json, os, sys
if sys.argv[1:] == ["-vV"]:
    print("host: {HOST}")
else:
    print(json.dumps({{"arguments": sys.argv[1:], "environment": dict(os.environ)}}))
"""
EXPORT_ALL = "{ global: *; };\n"
PREFER_DYNAMIC = "-Cprefer-dynamic"
HOST_FLAGS = ["--cfg", "caudra_dev_dylib", f"-Clinker={LINKER.resolve()}"]
HYPHENATED_VARIABLE = "CARGO_BIN_EXE_caudra-terminal-holder-test"


class WrapperTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory(prefix="dev dylib ")
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        bin = self.root / "bin"
        bin.mkdir()
        for name in ("cc", "rustc"):
            program = bin / name
            program.write_text(RECORDER)
            program.chmod(0o755)
        self.environment = {
            **os.environ,
            "PATH": f"{bin}{os.pathsep}{os.environ['PATH']}",
        }

    def record(self, wrapper: Path, *arguments: str, **variables: str) -> dict:
        result = subprocess.run(
            [wrapper, *arguments],
            cwd=self.root,
            env={**self.environment, **variables},
            check=True,
            capture_output=True,
            text=True,
        )
        return json.loads(result.stdout)

    def run_wrapper(self, wrapper: Path, *arguments: str) -> list[str]:
        return self.record(wrapper, *arguments)["arguments"]

    def test_library_link_takes_whole_archives_and_exports_everything(self):
        output = self.root / "deps" / "libdev_dylib.so"
        output.parent.mkdir()
        arguments = self.run_wrapper(
            LINKER,
            "-Wl,--version-script=/tmp/rustc/list",
            "/deps/libsqlite.rlib",
            "/native/libsqlite3.a",
            "-o",
            str(output),
        )
        exports = f"{output}.exports"
        self.assertEqual(
            arguments,
            [
                f"-Wl,--version-script={exports}",
                "-Wl,--whole-archive",
                "/deps/libsqlite.rlib",
                "-Wl,--no-whole-archive",
                "-Wl,--whole-archive",
                "/native/libsqlite3.a",
                "-Wl,--no-whole-archive",
                "-o",
                str(output),
                "-Wl,--allow-multiple-definition",
            ],
        )
        self.assertEqual(Path(exports).read_text(), EXPORT_ALL)

    def test_binary_link_finds_the_libraries_without_the_environment(self):
        arguments = self.run_wrapper(
            LINKER,
            "deps/libdev_dylib.so",
            "/sysroot/lib/libstd-abc.so",
            "/deps/libserde.rlib",
            "-o",
            "deps/spec-123",
        )
        self.assertEqual(
            arguments[-2:],
            [f"-Wl,-rpath,{self.root}/deps", "-Wl,-rpath,/sysroot/lib"],
        )
        self.assertIn("/deps/libserde.rlib", arguments)
        self.assertNotIn("-Wl,--whole-archive", arguments)

    def test_other_links_pass_through_unchanged(self):
        arguments = ("/deps/libserde.rlib", "-o", "/deps/caudra")
        self.assertEqual(self.run_wrapper(LINKER, *arguments), list(arguments))

    def test_rustc_wrapper_links_std_dynamically_only_into_the_library(self):
        library = self.run_wrapper(
            RUSTC, "rustc", "--crate-name", "dev_dylib", "src/lib.rs"
        )
        other = self.run_wrapper(
            RUSTC, "rustc", "--crate-name", "dev_dylib_x", "src/lib.rs"
        )
        self.assertEqual(
            library,
            ["--crate-name", "dev_dylib", "src/lib.rs", *HOST_FLAGS, PREFER_DYNAMIC],
        )
        self.assertNotIn(PREFER_DYNAMIC, other)

    def test_rustc_wrapper_sets_the_cfg_and_linker_for_the_host(self):
        for arguments in (["src/lib.rs"], ["--target", HOST, "src/lib.rs"]):
            with self.subTest(arguments=arguments):
                self.assertEqual(
                    self.run_wrapper(RUSTC, "rustc", *arguments),
                    [*arguments, *HOST_FLAGS],
                )

    def test_rustc_wrapper_leaves_other_targets_alone(self):
        arguments = ["--crate-name", "dev_dylib", "--target", FOREIGN_TARGET]
        self.assertEqual(self.run_wrapper(RUSTC, "rustc", *arguments), arguments)

    def test_rustc_wrapper_keeps_variables_whose_names_are_not_identifiers(self):
        environment = self.record(RUSTC, "rustc", **{HYPHENATED_VARIABLE: "holder"})
        self.assertEqual(environment["environment"][HYPHENATED_VARIABLE], "holder")

    def test_rustc_wrapper_answers_a_probe_as_rustc(self):
        self.assertEqual(
            self.run_wrapper(RUSTC, "--print=cfg"), ["--print=cfg", *HOST_FLAGS]
        )


class ConfigTests(unittest.TestCase):
    def test_switch_off_wants_no_config(self):
        os.environ[CONFIG["SWITCH_VARIABLE"]] = "0"
        self.addCleanup(os.environ.pop, CONFIG["SWITCH_VARIABLE"])
        self.assertIsNone(CONFIG["wanted_config"]())


if __name__ == "__main__":
    unittest.main()
