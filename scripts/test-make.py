import json
import os
import shlex
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

ROOT = Path(__file__).resolve().parent.parent
MAKE = shutil.which("make")
COMPILING_TARGETS = (
    "build",
    "check",
    "run",
    "test-all",
    "lint",
    "lint-all",
    "lint-fix",
    "install",
    "install-fast",
    "gen-docs",
    "gen-docs-check",
    "workcell-doc-test",
    "workcell-check-native",
)
LINT_TARGETS = ("lint", "lint-all")
CHANGED_SCRIPT_TARGETS = ("lint",)
CLIPPY_TAIL = ["--", "-D", "warnings"]
CACHE_VARIABLES = (
    "RUSTC_WRAPPER",
    "SCCACHE_CACHE_SIZE",
    "SCCACHE_CLIENT_SIDE",
    "SCCACHE_DIRECT",
    "CARGO_TARGET_DIR",
)
WRAPPER_VARIABLES = (
    "RUSTC_WRAPPER",
    "RUSTC_WORKSPACE_WRAPPER",
    "CARGO_BUILD_RUSTC_WRAPPER",
    "CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER",
)
SCCACHE_DEFAULTS = {
    "RUSTC_WRAPPER": "sccache",
    "SCCACHE_CACHE_SIZE": "40G",
    "SCCACHE_CLIENT_SIDE": "1",
    "SCCACHE_DIRECT": "false",
}
UNCACHED = dict.fromkeys(SCCACHE_DEFAULTS)
SCCACHE_RAN = "sccache-ran"
MISSING_SCCACHE = "sccache not found"
SWEEP = "sweep"
DEV_DYLIB = "dev-dylib"
MSB_AGENTD = "msb-agentd"
SETUP_KINDS = (SWEEP, DEV_DYLIB, MSB_AGENTD)
WEB_UI = ["--features", "caudra-serve/web-ui"]
NEXTEST_RUN = ["nextest", "run", "--workspace"]
FULL_SUITE = "running the full suite"
JOBSERVER = "jobserver"
JOBSERVER_FLAGS = "-j --jobserver-auth=fifo:/fixture/jobserver.fifo"
SYNTAX_GUEST = "syntax-guest"
SYNTAX_GUEST_LINT = "syntax-guest-lint"
SYNTAX_PARITY_MANIFEST = "workcell/crates/syntax-parity/Cargo.toml"
PROBE = f"""import json, os, subprocess, sys, tempfile
from pathlib import Path
kind, *args = sys.argv[1:]
guest = os.environ.get('WORKCELL_JS_GUEST_WASM')
syntax_guest = os.environ.get('WORKCELL_SYNTAX_GUEST_WASM')
is_guest = kind == 'python' and args == ['scripts/build-js-guest.py']
is_guest_lint = kind == 'python' and args == ['scripts/build-js-guest.py', '--lint']
is_syntax_guest = kind == 'python' and args == ['scripts/build-syntax-guest.py']
is_syntax_guest_lint = kind == 'python' and args == ['scripts/build-syntax-guest.py', '--lint']
is_sweep = kind == 'python' and args == ['scripts/sweep-target.py']
is_dev_dylib = kind == 'python' and args == ['scripts/dev-dylib.py']
is_msb_agentd = kind == 'python' and args[:1] == ['scripts/fetch-msb-agentd.py']
is_jobserver = kind == 'python' and args == ['scripts/host-jobserver.py', 'ensure']
with tempfile.NamedTemporaryFile(mode='w', encoding='utf-8',
        dir=os.environ['TEST_RECORDS'], suffix='.json', delete=False) as record:
    json.dump({{'kind': 'guest' if is_guest
        else 'guest-lint' if is_guest_lint
        else {SYNTAX_GUEST!r} if is_syntax_guest
        else {SYNTAX_GUEST_LINT!r} if is_syntax_guest_lint else {SWEEP!r} if is_sweep
        else {DEV_DYLIB!r} if is_dev_dylib else {MSB_AGENTD!r} if is_msb_agentd
        else {JOBSERVER!r} if is_jobserver else kind,
        'args': args, 'guest': guest, 'syntax_guest': syntax_guest,
        'jobserver': os.environ.get('CARGO_MAKEFLAGS'),
        'env': {{name: os.environ.get(name) for name in {CACHE_VARIABLES!r}}}}}, record)
if is_jobserver:
    print({JOBSERVER_FLAGS!r})
elif is_guest or is_syntax_guest:
    if os.environ.get('TEST_FAIL_GUEST'):
        sys.exit(7)
    artifact = Path(guest if is_guest else syntax_guest)
    artifact.parent.mkdir(parents=True, exist_ok=True)
    artifact.write_text('fixture guest')
elif kind == 'python' and args[:1] in (['scripts/changed-tests.py'], ['scripts/changed-lint.py']):
    sys.exit(subprocess.run([sys.executable, *args]).returncode)
elif kind == 'cargo' and args[0] == 'metadata':
    sys.stdout.write(Path(os.environ['TEST_METADATA']).read_text())
elif kind == 'cargo' and args[0] not in ('machete', 'fmt'):
    if guest and not Path(guest).is_file():
        sys.exit('Cargo ran before the JS guest was ready')
    if syntax_guest and not Path(syntax_guest).is_file():
        sys.exit('Cargo ran before the syntax guest was ready')
"""


@unittest.skipUnless(MAKE and shutil.which("bash"), "GNU Make and Bash required")
class MakeTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix="make test ")
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name).resolve()
        shutil.copyfile(ROOT / "Makefile", self.root / "Makefile")
        (self.root / "scripts").mkdir()
        for script in ("cargo-cache.mk", "changed-tests.py", "changed-lint.py"):
            shutil.copyfile(ROOT / "scripts" / script, self.root / "scripts" / script)
        self.probe = self.root / "probe.py"
        self.probe.write_text(PROBE)
        self.env: dict[str, str] = dict(os.environ)
        self.env |= {
            "GIT_CEILING_DIRECTORIES": str(self.root.parent),
            "GIT_CONFIG_GLOBAL": os.devnull,
            "GIT_CONFIG_NOSYSTEM": "1",
            "JOBSERVER": "",
        }
        for key in (
            "MAKEFLAGS",
            "MFLAGS",
            "MAKELEVEL",
            "MAKEOVERRIDES",
            "ARGS",
            "SCCACHE",
            "TEST_BASE",
            "CARGO_MAKEFLAGS",
            *CACHE_VARIABLES,
            *WRAPPER_VARIABLES,
        ):
            self.env.pop(key, None)
        (self.root / "workcell").mkdir()
        (self.root / "workcell/Makefile").write_text(
            "SHELL := bash\n.PHONY: check-native\n"
            "check-native:\n\t$(CARGO) native-feature-probe\n"
        )
        fake_tools = self.root / "fake tools"
        fake_tools.mkdir()
        fake_sccache = fake_tools / "sccache"
        fake_sccache.write_text(
            f'#!/bin/sh\ntouch "$TEST_RECORDS/{SCCACHE_RAN}"\nexit 1\n'
        )
        fake_sccache.chmod(0o755)
        self.path_with_sccache = os.pathsep.join(
            (str(fake_tools), self.env.get("PATH", ""))
        )

    def run_make(self, *arguments: str):
        self.record_dir = Path(tempfile.mkdtemp(prefix="records ", dir=self.root))
        python = shlex.quote(Path(sys.executable).as_posix())
        probe = shlex.quote(self.probe.as_posix())
        return subprocess.run(
            [
                str(MAKE),
                "--no-print-directory",
                f"CARGO={python} {probe} cargo",
                f"PYTHON={python} {probe} python",
                "SIGN_MACOS=",
                *arguments,
            ],
            cwd=self.root,
            env={**self.env, "TEST_RECORDS": str(self.record_dir)},
            check=False,
            capture_output=True,
            text=True,
            timeout=30,
        )

    def all_records(self):
        return [
            json.loads(path.read_text(encoding="utf-8"))
            for path in self.record_dir.iterdir()
        ]

    def records(self):
        return [
            record for record in self.all_records() if record["kind"] not in SETUP_KINDS
        ]

    def test_default_help_does_not_build(self):
        result = self.run_make()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("make build", result.stdout)
        self.assertEqual(self.records(), [])

    def test_ambient_args_are_isolated_but_explicit_args_are_forwarded(self):
        with patch.dict(os.environ, {"ARGS": "--locked --test-threads 8"}):
            harness = MakeTests()
            self.addCleanup(harness.doCleanups)
            harness.setUp()
            for arguments, expected in (
                ((), ["build", *WEB_UI]),
                (("ARGS=--release",), ["build", *WEB_UI, "--release"]),
                (("WEB_UI=0",), ["build"]),
            ):
                with self.subTest(arguments=arguments):
                    result = harness.run_make("build", *arguments)
                    self.assertEqual(result.returncode, 0, result.stderr)
                    [cargo] = [r for r in harness.records() if r["kind"] == "cargo"]
                    self.assertEqual(cargo["args"], expected)

    def test_all_compiling_targets_prepare_guest_even_with_named_files(self):
        for target in COMPILING_TARGETS:
            with self.subTest(target=target):
                if (self.root / "target").exists():
                    shutil.rmtree(self.root / "target")
                (self.root / target).touch()
                result = self.run_make(target)
                self.assertEqual(result.returncode, 0, result.stderr)
                records = self.records()
                lint = (
                    ["guest-lint", SYNTAX_GUEST_LINT] if target in LINT_TARGETS else []
                )
                script = ["python"] if target in CHANGED_SCRIPT_TARGETS else []
                self.assertCountEqual(
                    [r["kind"] for r in records],
                    ["guest", SYNTAX_GUEST, "cargo", *lint, *script],
                )
                for record in records:
                    self.assertEqual(
                        Path(record["guest"]),
                        self.root / "target/js-guest/js-guest.wasm",
                    )
                    self.assertEqual(
                        Path(record["syntax_guest"]),
                        self.root / "target/syntax-guest/syntax-guest.wasm",
                    )

    def test_compiling_targets_run_each_setup_once(self):
        result = self.run_make("-j4", "build", "check", "test-all", "workcell-doc-test")
        self.assertEqual(result.returncode, 0, result.stderr)
        kinds = [r["kind"] for r in self.all_records()]
        for kind in SETUP_KINDS:
            self.assertEqual(kinds.count(kind), 1, kind)
        result = self.run_make("machete")
        self.assertEqual(result.returncode, 0, result.stderr)
        kinds = [r["kind"] for r in self.all_records()]
        for kind in SETUP_KINDS:
            self.assertNotIn(kind, kinds)

    def test_parallel_targets_share_one_completed_guest_preparation(self):
        result = self.run_make("-j4", "build", "check", "test-all", "workcell-doc-test")
        self.assertEqual(result.returncode, 0, result.stderr)
        records = self.records()
        self.assertCountEqual(
            [r["kind"] for r in records],
            ["guest", SYNTAX_GUEST, "cargo", "cargo", "cargo", "cargo"],
        )
        self.assertCountEqual(
            [r["args"] for r in records if r["kind"] == "cargo"],
            [
                ["build", *WEB_UI],
                ["check", "--workspace", "--tests", *WEB_UI],
                ["nextest", "run", "--workspace", *WEB_UI],
                ["test", "--locked", "--doc", "--package", "workcell*"],
            ],
        )

    def cargo_args(self):
        return [r["args"] for r in self.records() if r["kind"] == "cargo"]

    def test_test_without_git_builds_every_test_then_runs_the_full_suite(self):
        result = self.run_make("test", "ARGS=--no-fail-fast")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(FULL_SUITE, result.stderr)
        self.assertCountEqual(
            self.cargo_args(),
            [
                [*NEXTEST_RUN, "--no-run", *WEB_UI, "--no-fail-fast"],
                [*NEXTEST_RUN, *WEB_UI, "--no-fail-fast"],
            ],
        )

    def changed_leaf(self):
        metadata = self.root / "metadata.json"
        metadata.write_text(
            json.dumps(
                {
                    "packages": [
                        {
                            "name": "caudra",
                            "manifest_path": str(self.root / "Cargo.toml"),
                            "dependencies": [{"name": "leaf"}],
                        },
                        {
                            "name": "leaf",
                            "manifest_path": str(self.root / "leaf/Cargo.toml"),
                            "dependencies": [],
                        },
                    ]
                }
            )
        )
        (self.root / ".gitignore").write_text("records */\ntarget/\n")
        for args in (["init", "--quiet"], ["add", "--all"], ["commit", "-qm", "base"]):
            subprocess.run(
                ["git", "-c", "user.name=t", "-c", "user.email=t@t", *args],
                cwd=self.root,
                env=self.env,
                check=True,
                capture_output=True,
            )
        (self.root / "leaf/src").mkdir(parents=True)
        (self.root / "leaf/src/lib.rs").touch()
        self.env |= {"TEST_BASE": "HEAD", "TEST_METADATA": str(metadata)}

    @unittest.skipUnless(shutil.which("git"), "git required")
    def test_test_runs_the_changed_crate_and_its_reverse_dependencies(self):
        self.changed_leaf()
        result = self.run_make("test")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNotIn(FULL_SUITE, result.stderr)
        self.assertCountEqual(
            self.cargo_args(),
            [
                [*NEXTEST_RUN, "--no-run", *WEB_UI],
                ["metadata", "--no-deps", "--format-version", "1"],
                [*NEXTEST_RUN, "-E", "rdeps(leaf)", *WEB_UI],
            ],
        )

    @unittest.skipUnless(shutil.which("git"), "git required")
    def test_lint_checks_only_the_changed_crate_and_lint_all_the_workspace(self):
        self.changed_leaf()
        result = self.run_make("lint")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(
            ["clippy", "--tests", "-p", "leaf", *CLIPPY_TAIL], self.cargo_args()
        )
        result = self.run_make("lint-all")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(
            self.cargo_args(), [["clippy", "--all", "--tests", *WEB_UI, *CLIPPY_TAIL]]
        )

    def test_lint_without_git_checks_the_whole_workspace(self):
        result = self.run_make("lint")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(
            self.cargo_args(),
            [["clippy", "--tests", "--workspace", *WEB_UI, *CLIPPY_TAIL]],
        )

    def test_parallel_probe_records_preserve_unique_payloads_across_invocations(self):
        targets = [f"probe-{index}" for index in range(16)]
        (self.root / "probes.mk").write_text(
            f".PHONY: {' '.join(targets)}\n"
            + "".join(
                f"{target}: js-guest syntax-guest\n\t$(CARGO) {target} '$(ARGS)'\n"
                for target in targets
            )
        )
        for invocation in range(2):
            with self.subTest(invocation=invocation):
                payload = f"invocation {invocation}: " + "x" * 4096
                result = self.run_make(
                    "-j8",
                    "-f",
                    "Makefile",
                    "-f",
                    "probes.mk",
                    f"ARGS={payload}",
                    *targets,
                )
                self.assertEqual(result.returncode, 0, result.stderr)
                records = self.records()
                self.assertCountEqual(
                    [r["kind"] for r in records],
                    ["guest", SYNTAX_GUEST] + ["cargo"] * len(targets),
                )
                self.assertCountEqual(
                    [r["args"] for r in records if r["kind"] == "cargo"],
                    [[target, payload] for target in targets],
                )

    def test_records_reject_empty_malformed_or_combined_documents(self):
        result = self.run_make()
        self.assertEqual(result.returncode, 0, result.stderr)
        for content in ("", "{", "{}\n{}\n"):
            with self.subTest(content=content):
                (self.record_dir / "invalid.json").write_text(content, encoding="utf-8")
                with self.assertRaises(json.JSONDecodeError):
                    self.records()

    def test_guest_failure_stops_cargo(self):
        self.env["TEST_FAIL_GUEST"] = "1"
        result = self.run_make("-j4", "build", "check", "test")
        self.assertNotEqual(result.returncode, 0)
        self.assertNotIn("cargo", [r["kind"] for r in self.records()])

    def test_mcp_server_tests_require_the_guest_and_forward_arguments(self):
        result = self.run_make("test-mcp-servers", "ARGS=-E 'test(everything)'")
        self.assertEqual(result.returncode, 0, result.stderr)
        records = self.records()
        self.assertCountEqual(
            [r["kind"] for r in records], ["guest", SYNTAX_GUEST, "python"]
        )
        [script] = [r for r in records if r["kind"] == "python"]
        self.assertEqual(
            script["args"],
            ["scripts/mcp-servers.py", "test", "-E", "test(everything)"],
        )

    def test_macos_signs_the_build_and_both_install_profiles(self):
        root = str(self.root / "custom install")
        self.env["CARGO_INSTALL_ROOT"] = root
        for target in ("build", "install", "install-fast"):
            with self.subTest(target=target):
                result = self.run_make(
                    target, "SIGN_MACOS=$(PYTHON) scripts/sign-macos.py"
                )
                self.assertEqual(result.returncode, 0, result.stderr)
                [sign] = [r["args"] for r in self.records() if r["kind"] == "python"]
                [cargo] = self.cargo_args()
                if target == "build":
                    self.assertIn("--message-format=json-render-diagnostics", cargo)
                    self.assertEqual(sign, ["scripts/sign-macos.py", "--cargo"])
                else:
                    self.assertEqual(cargo[-2:], ["--root", root])
                    self.assertEqual("release-fast" in cargo, target == "install-fast")
                    self.assertEqual(
                        sign, ["scripts/sign-macos.py", f"{root}/bin/caudra"]
                    )

    def test_run_preserves_cargo_separator_and_quoted_arguments(self):
        result = self.run_make("run", "ARGS=-- auth login --label 'two words'")
        self.assertEqual(result.returncode, 0, result.stderr)
        [cargo] = [r for r in self.records() if r["kind"] == "cargo"]
        self.assertEqual(
            cargo["args"],
            [
                "run",
                "--package",
                "caudra",
                *WEB_UI,
                "--",
                "auth",
                "login",
                "--label",
                "two words",
            ],
        )

    def test_ci_build_targets_share_locked_arguments(self):
        result = self.run_make("check", "build", "ARGS=--locked")
        self.assertEqual(result.returncode, 0, result.stderr)
        records = self.records()
        self.assertCountEqual(
            [record["kind"] for record in records],
            ["guest", SYNTAX_GUEST, "cargo", "cargo"],
        )
        for record in records:
            if record["kind"] == "cargo":
                self.assertEqual(record["args"].count("--locked"), 1)

    def test_dependency_audit_does_not_build_guest(self):
        result = self.run_make("machete")
        self.assertEqual(result.returncode, 0, result.stderr)
        [cargo] = self.records()
        self.assertEqual(cargo["kind"], "cargo")
        self.assertEqual(cargo["args"], ["machete"])

    def test_features_lint_runs_the_parity_and_lock_checks_without_the_guest(self):
        result = self.run_make("features-lint")
        self.assertEqual(result.returncode, 0, result.stderr)
        records = self.records()
        self.assertEqual({record["kind"] for record in records}, {"python"})
        self.assertCountEqual(
            [record["args"] for record in records],
            [["scripts/feature-parity.py"], ["scripts/check-syntax-locks.py"]],
        )

    def test_syntax_parity_builds_only_the_syntax_guest_outside_the_workspace(self):
        result = self.run_make("syntax-parity", "ARGS=-E 'test(rust)'")
        self.assertEqual(result.returncode, 0, result.stderr)
        records = self.records()
        self.assertCountEqual(
            [record["kind"] for record in records], [SYNTAX_GUEST, "cargo", "cargo"]
        )
        isolated = [
            "--locked",
            "--manifest-path",
            SYNTAX_PARITY_MANIFEST,
            "--target-dir",
            (self.root / "target/syntax-parity").resolve(),
        ]
        self.assertCountEqual(
            [
                [
                    Path(arg).resolve() if previous == "--target-dir" else arg
                    for previous, arg in zip(["", *record["args"]], record["args"])
                ]
                for record in records
                if record["kind"] == "cargo"
            ],
            [
                ["clippy", *isolated, "--tests", "--examples", *CLIPPY_TAIL],
                ["nextest", "run", *isolated, "-E", "test(rust)"],
            ],
        )

    def jobserver_runs(self, caller_flags: str | None = None):
        if caller_flags is not None:
            self.env["CARGO_MAKEFLAGS"] = caller_flags
        result = self.run_make("build", "check")
        self.env.pop("CARGO_MAKEFLAGS", None)
        self.assertEqual(result.returncode, 0, result.stderr)
        records = self.all_records()
        return (
            sum(record["kind"] == JOBSERVER for record in records),
            {record["jobserver"] for record in records if record["kind"] == "cargo"},
        )

    def test_cargo_targets_share_one_host_jobserver_unless_opted_out(self):
        self.assertEqual(self.jobserver_runs(), (0, {None}))
        del self.env["JOBSERVER"]
        shared = (0, {None}) if os.name == "nt" else (1, {JOBSERVER_FLAGS})
        self.assertEqual(self.jobserver_runs(), shared)
        self.assertEqual(self.jobserver_runs("-j8"), (0, {"-j8"}))

    def test_help_starts_no_jobserver(self):
        del self.env["JOBSERVER"]
        self.assertEqual(self.run_make().returncode, 0)
        self.assertEqual(self.all_records(), [])

    def cache_environments(self, *arguments: str):
        result = self.run_make(*arguments)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertFalse((self.record_dir / SCCACHE_RAN).exists())
        return [
            {name: record["env"][name] for name in SCCACHE_DEFAULTS}
            for record in self.records()
        ]

    def test_installed_sccache_wraps_guest_and_cargo_without_running_it(self):
        self.env["PATH"] = self.path_with_sccache
        self.assertEqual(self.cache_environments(), [])
        self.assertEqual(self.cache_environments("build"), [SCCACHE_DEFAULTS] * 3)

    def test_missing_sccache_leaves_cargo_unwrapped(self):
        names = ("sccache", "sccache.exe")
        self.env["PATH"] = os.pathsep.join(
            directory
            for directory in self.env.get("PATH", "").split(os.pathsep)
            if not any((Path(directory) / name).is_file() for name in names)
        )
        if not shutil.which("bash", path=self.env["PATH"]):
            self.skipTest("sccache shares a directory with bash")
        self.assertEqual(self.cache_environments("build"), [UNCACHED] * 3)
        self.assertEqual(self.run_make("build").stderr.count(MISSING_SCCACHE), 1)
        self.assertNotIn(MISSING_SCCACHE, self.run_make("build", "SCCACHE=").stderr)

    def test_sccache_selection_and_settings_can_be_overridden(self):
        self.env["PATH"] = self.path_with_sccache
        custom = "cache tools/sccache"
        for arguments, environment, expected in (
            (["SCCACHE="], {}, UNCACHED),
            ([], {"SCCACHE": ""}, UNCACHED),
            ([f"SCCACHE={custom}"], {}, SCCACHE_DEFAULTS | {"RUSTC_WRAPPER": custom}),
            (
                ["SCCACHE_CACHE_SIZE=20G"],
                {"SCCACHE_DIRECT": "true"},
                SCCACHE_DEFAULTS
                | {"SCCACHE_CACHE_SIZE": "20G", "SCCACHE_DIRECT": "true"},
            ),
        ):
            with self.subTest(arguments=arguments, environment=environment):
                self.env.update(environment)
                self.assertEqual(
                    self.cache_environments("build", *arguments), [expected] * 3
                )
                for name in environment:
                    del self.env[name]

    def test_explicit_cargo_wrappers_win_over_detection(self):
        self.env["PATH"] = self.path_with_sccache
        for variable in WRAPPER_VARIABLES:
            for value in ("", "custom-wrapper"):
                with self.subTest(variable=variable, value=value):
                    self.env[variable] = value
                    wrapper = value if variable == "RUSTC_WRAPPER" else None
                    self.assertEqual(
                        self.cache_environments("build"),
                        [UNCACHED | {"RUSTC_WRAPPER": wrapper}] * 3,
                    )
                    del self.env[variable]

    def test_recursive_make_inherits_cache_settings(self):
        self.env["PATH"] = self.path_with_sccache
        self.assertEqual(
            self.cache_environments("workcell-check-native"), [SCCACHE_DEFAULTS] * 3
        )

    def test_workcell_leaves_target_to_cargo_unless_overridden(self):
        shutil.copyfile(ROOT / "workcell/Makefile", self.root / "workcell/Makefile")
        guest = self.root / "guest.wasm"
        guest.touch()
        self.env |= {
            "PATH": self.path_with_sccache,
            "WORKCELL_JS_GUEST_WASM": str(guest),
            "WORKCELL_SYNTAX_GUEST_WASM": str(guest),
        }
        for arguments, target in (
            ([], None),
            (["CARGO_TARGET_DIR=custom target"], "custom target"),
        ):
            with self.subTest(target=target):
                result = self.run_make("-C", "workcell", "test", *arguments)
                self.assertEqual(result.returncode, 0, result.stderr)
                [cargo] = [r for r in self.records() if r["kind"] == "cargo"]
                self.assertEqual(cargo["args"][0], "test")
                self.assertEqual(
                    cargo["env"], SCCACHE_DEFAULTS | {"CARGO_TARGET_DIR": target}
                )


if __name__ == "__main__":
    unittest.main()
