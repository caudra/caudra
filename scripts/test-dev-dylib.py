import fcntl
import json
import os
import runpy
import select
import subprocess
import tempfile
import time
import unittest
from pathlib import Path
from typing import IO
from unittest import mock

SCRIPTS = Path(__file__).parent
LINKER = SCRIPTS / "dev-dylib" / "cc"
RUSTC = SCRIPTS / "dev-dylib" / "rustc"
CONFIG = runpy.run_path(str(SCRIPTS / "dev-dylib.py"))
WRAPPER = runpy.run_path(str(RUSTC))
SERIAL_ON = {WRAPPER["SERIAL_VARIABLE"]: "1"}
PROFILE_DIR = Path("/target/debug")
OUT_DIR = PROFILE_DIR / "build/caudra-agent/0123456789abcdef/out"
HEAVY_CRATE = "caudra_agent"
TEST_ONLY_HEAVY_CRATE = "caudra_acp"
LIGHT_CRATE = "caudra_proxy"
STARTED = "started\n"
BLOCKED_TIMEOUT_SECONDS = 10
BLOCKER = """#!/usr/bin/env python3
import os, sys
def log(event):
    with open(os.environ["UNIT_LOG"], "a") as file:
        file.write(f"{event} {os.environ['UNIT']}\\n")
log("start")
print("started", flush=True)
sys.stdin.readline()
log("end")
"""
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


def compile_command(crate: str, *flags: str, out_dir: Path = OUT_DIR) -> list[str]:
    return ["rustc", "--crate-name", crate, *flags, "--out-dir", str(out_dir)]


class SerialLockChoiceTests(unittest.TestCase):
    def serial_lock(self, command: list[str], variables: dict[str, str]):
        with mock.patch.dict(os.environ, variables):
            return WRAPPER["serial_lock"](command)

    def test_heavy_units_lock_the_profile_exclusively(self):
        for command in (
            compile_command(HEAVY_CRATE),
            compile_command(HEAVY_CRATE, "--test"),
            compile_command(TEST_ONLY_HEAVY_CRATE, "--test"),
        ):
            with self.subTest(command=command):
                self.assertEqual(
                    self.serial_lock(command, SERIAL_ON), (PROFILE_DIR, fcntl.LOCK_EX)
                )

    def test_light_units_lock_the_profile_shared(self):
        for command in (
            compile_command(LIGHT_CRATE),
            compile_command(LIGHT_CRATE, "--test"),
            compile_command(TEST_ONLY_HEAVY_CRATE),
        ):
            with self.subTest(command=command):
                self.assertEqual(
                    self.serial_lock(command, SERIAL_ON), (PROFILE_DIR, fcntl.LOCK_SH)
                )

    def test_without_the_variable_no_unit_locks(self):
        for value in ("", "0"):
            with self.subTest(value=value):
                self.assertIsNone(
                    self.serial_lock(
                        compile_command(HEAVY_CRATE),
                        {WRAPPER["SERIAL_VARIABLE"]: value},
                    )
                )

    def test_probes_without_an_output_directory_take_no_lock(self):
        probe = ["rustc", "-", "--crate-name", "___", "--print=file-names"]
        self.assertIsNone(self.serial_lock(probe, SERIAL_ON))


class SerialLockTests(unittest.TestCase):
    """Units run the wrapper for real, with a compiler that blocks until the test lets it exit."""

    def setUp(self):
        temporary = tempfile.TemporaryDirectory(prefix="serial units ")
        self.addCleanup(temporary.cleanup)
        root = Path(temporary.name)
        bin = root / "bin"
        bin.mkdir()
        compiler = bin / "rustc"
        compiler.write_text(BLOCKER)
        compiler.chmod(0o755)
        self.out_dir = root / OUT_DIR.relative_to("/")
        self.out_dir.mkdir(parents=True)
        self.log = root / "units.log"
        self.environment = {
            **os.environ,
            **SERIAL_ON,
            "PATH": f"{bin}{os.pathsep}{os.environ['PATH']}",
            "UNIT_LOG": str(self.log),
        }

    def start(self, unit: str, crate: str) -> subprocess.Popen:
        process = subprocess.Popen(
            [RUSTC, *compile_command(crate, out_dir=self.out_dir)],
            env={**self.environment, "UNIT": unit},
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            text=True,
        )
        self.addCleanup(process.__exit__, None, None, None)
        self.addCleanup(process.kill)
        return process

    def output(self, process: subprocess.Popen) -> IO[str]:
        assert process.stdout is not None
        return process.stdout

    def assert_started(self, process: subprocess.Popen) -> None:
        self.assertEqual(self.output(process).readline(), STARTED)

    def assert_not_started(self, process: subprocess.Popen) -> None:
        self.assertEqual(select.select([self.output(process)], [], [], 0)[0], [])

    def wait_until_blocked(self, process: subprocess.Popen) -> None:
        """Until the kernel lists the wrapper as waiting for a flock (/proc/locks marks it `->`)."""
        deadline = time.monotonic() + BLOCKED_TIMEOUT_SECONDS
        while time.monotonic() < deadline:
            for line in Path("/proc/locks").read_text().splitlines():
                fields = line.split()
                if fields[1] == "->" and fields[5] == str(process.pid):
                    return
        self.fail(f"pid {process.pid} never waited for a lock")

    def finish(self, process: subprocess.Popen) -> None:
        process.communicate("\n")

    def events(self) -> list[str]:
        return self.log.read_text().splitlines()

    def test_heavy_units_never_overlap(self):
        first = self.start("first", HEAVY_CRATE)
        self.assert_started(first)
        second = self.start("second", HEAVY_CRATE)
        self.wait_until_blocked(second)
        self.assert_not_started(second)
        self.finish(first)
        self.assert_started(second)
        self.finish(second)
        self.assertEqual(
            self.events(), ["start first", "end first", "start second", "end second"]
        )

    def test_light_units_wait_behind_a_waiting_heavy_unit(self):
        running = self.start("running", LIGHT_CRATE)
        self.assert_started(running)
        heavy = self.start("heavy", HEAVY_CRATE)
        self.wait_until_blocked(heavy)
        late = self.start("late", LIGHT_CRATE)
        self.wait_until_blocked(late)
        self.finish(running)
        self.assert_started(heavy)
        self.assert_not_started(late)
        self.finish(heavy)
        self.assert_started(late)
        self.finish(late)
        self.assertEqual(
            self.events(),
            [
                "start running",
                "end running",
                "start heavy",
                "end heavy",
                "start late",
                "end late",
            ],
        )

    def test_light_units_run_together(self):
        first = self.start("first", LIGHT_CRATE)
        second = self.start("second", LIGHT_CRATE)
        self.assert_started(first)
        self.assert_started(second)
        self.finish(first)
        self.finish(second)


class ConfigTests(unittest.TestCase):
    def test_switch_off_wants_no_config(self):
        os.environ[CONFIG["SWITCH_VARIABLE"]] = "0"
        self.addCleanup(os.environ.pop, CONFIG["SWITCH_VARIABLE"])
        self.assertIsNone(CONFIG["wanted_config"]())


if __name__ == "__main__":
    unittest.main()
