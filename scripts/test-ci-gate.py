import importlib.util
import json
import os
import re
import subprocess
import sys
import unittest
from pathlib import Path

GATE = Path(__file__).with_name("ci-gate.py")
SPEC = importlib.util.spec_from_file_location("ci_gate", GATE)
if SPEC is None or SPEC.loader is None:
    raise ImportError("Cannot load ci-gate.py")
CI_GATE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(CI_GATE)

WORKFLOWS = Path(__file__).resolve().parent.parent / ".github/workflows"
QUANTIFIER = (
    "          predicate-quantifier: some-with-excludes\n          filters: |\n"
)
GLOB_TOKENS = {"**/": "(?:.*/)?", "/**": "/.*", "**": ".*", "*": "[^/]*"}
GROUPS = {"android": ["mobile"], "desktop": ["fmt", "lint", "test"]}
RESULT = {"true": "success", "false": "skipped"}
ALL_SELECTED = {"android": "true", "desktop": "true"}
ANDROID_SELECTED = {"android": "true", "desktop": "false"}
ANDROID_ONLY = (
    "caudra-android/app/src/main/java/ai/caudra/android/MainActivity.kt",
    "caudra-android/terminal-core/src/lib.rs",
    "caudra-android/terminal-core/Cargo.toml",
    "caudra-android/terminal-core/Cargo.lock",
    "caudra-android/gradle/libs.versions.toml",
    "caudra-android/scripts/check-android-page-size.py",
)
DESKTOP_ONLY = (
    "caudra-agent/src/lib.rs",
    "caudra-serve/web/src/main.tsx",
    "caudra-future/src/lib.rs",
    "src/main.rs",
    "workcell/crates/files/src/lib.rs",
    "docs/content/serve.md",
    "release-notes/0.3.0.md",
    "Cargo.lock",
    "scripts/test-release.py",
)
SHARED = (
    "Makefile",
    "scripts/cargo-cache.mk",
    "rust-toolchain.toml",
    ".cargo/config.toml",
    ".gitattributes",
    "THIRD_PARTY_LICENSES/JNA.txt",
    "THIRD_PARTY_LICENSES/dependencies/provenance.json",
    "caudra-serve/web/package.json",
    "caudra-serve/web/bun.lock",
    "caudra-serve/web/bunfig.toml",
    "caudra-serve/web/patches/@legendapp%2Flist@3.7.1.patch",
    "caudra-serve/web/client/src/chat/todos/focus-vectors.json",
    "caudra-ui/testdata/review.json",
    ".github/scripts/retry.sh",
    ".github/workflows/rust.yml",
)
UNRELATED = ("README.md", "computer-images/base/Dockerfile", "AGENTS.md")


def glob(pattern):
    parts = re.split(r"(\*\*/|/\*\*$|\*\*|\*)", pattern)
    return re.compile("".join(GLOB_TOKENS.get(part, re.escape(part)) for part in parts))


def filters(workflow):
    text = (WORKFLOWS / f"{workflow}.yml").read_text()
    block = text.split(QUANTIFIER, 1)[1]
    parsed = {}
    for line in block.splitlines():
        if name := re.fullmatch(r" {12}([a-z]+):", line):
            patterns = parsed[name[1]] = []
        elif pattern := re.fullmatch(r' {14}- "([^"]+)"', line):
            patterns.append(pattern[1])
        else:
            return parsed
    return parsed


def matches(patterns, path):
    excludes = [glob(p[1:]) for p in patterns if p.startswith("!")]
    includes = [glob(p) for p in patterns if not p.startswith("!")]
    return not any(e.fullmatch(path) for e in excludes) and any(
        i.fullmatch(path) for i in includes
    )


def route(workflow, paths):
    return {
        name
        for name, patterns in filters(workflow).items()
        if any(matches(patterns, path) for path in paths)
    }


def needs(selection, results):
    return {
        "changes": {"result": "success", "outputs": selection},
        **{job: {"result": result, "outputs": {}} for job, result in results.items()},
    }


def outcomes(android, desktop):
    return {"mobile": android, **dict.fromkeys(GROUPS["desktop"], desktop)}


def run_gate(arguments, environment):
    env = {
        key: value
        for key, value in os.environ.items()
        if key not in ("NEEDS", "FORCED")
    }
    return subprocess.run(
        [sys.executable, str(GATE), *arguments],
        env={**env, **environment},
        capture_output=True,
        text=True,
        check=False,
    )


class RoutingTests(unittest.TestCase):
    def test_filters_use_per_file_exclusions(self):
        for workflow in ("rust", "nix"):
            with self.subTest(workflow=workflow):
                text = (WORKFLOWS / f"{workflow}.yml").read_text()
                self.assertEqual(text.count("predicate-quantifier:"), 1)
                self.assertEqual(text.count(QUANTIFIER), 1)

    def test_rust_routes_each_change_to_the_checks_it_affects(self):
        for paths, expected in (
            *(((path,), {"android"}) for path in ANDROID_ONLY),
            (ANDROID_ONLY, {"android"}),
            *(((path,), {"desktop"}) for path in DESKTOP_ONLY),
            *(((path,), {"android", "desktop"}) for path in SHARED),
            ((ANDROID_ONLY[0], DESKTOP_ONLY[0]), {"android", "desktop"}),
            ((ANDROID_ONLY[1], "caudra-agent/src/moved.rs"), {"android", "desktop"}),
            ((ANDROID_ONLY[0], UNRELATED[0]), {"android"}),
            ((DESKTOP_ONLY[5], UNRELATED[0]), {"desktop"}),
            *(((path,), set()) for path in UNRELATED),
            ((), set()),
        ):
            with self.subTest(paths=paths):
                self.assertEqual(route("rust", paths), expected)

    def test_nix_ignores_android_rust_and_toml_only(self):
        for paths, expected in (
            (ANDROID_ONLY, set()),
            ((ANDROID_ONLY[1], "caudra-agent/src/lib.rs"), {"code"}),
            ((ANDROID_ONLY[2], "caudra-agent/Cargo.toml"), {"code"}),
            (("flake.nix",), {"code"}),
            (("Cargo.lock",), {"code"}),
            (("caudra-serve/web/src/main.tsx",), {"code"}),
            (UNRELATED, set()),
        ):
            with self.subTest(paths=paths):
                self.assertEqual(route("nix", paths), expected)


class GateTests(unittest.TestCase):
    def test_selected_jobs_succeed_and_unselected_jobs_skip(self):
        for android, desktop in (
            ("true", "true"),
            ("true", "false"),
            ("false", "false"),
        ):
            with self.subTest(android=android, desktop=desktop):
                selection = {"android": android, "desktop": desktop}
                results = outcomes(RESULT[android], RESULT[desktop])
                self.assertEqual(
                    CI_GATE.problems(needs(selection, results), GROUPS, False), []
                )

    def test_unexpected_results_fail(self):
        selection = {"android": "false", "desktop": "true"}
        for job, result in (
            ("lint", "skipped"),
            ("lint", "failure"),
            ("test", "cancelled"),
            ("mobile", "success"),
            ("mobile", "failure"),
        ):
            with self.subTest(job=job, result=result):
                results = {**outcomes("skipped", "success"), job: result}
                problems = CI_GATE.problems(needs(selection, results), GROUPS, False)
                self.assertEqual(len(problems), 1)
                self.assertIn(job, problems[0])

    def test_detection_failures_and_missing_selections_fail(self):
        results = outcomes("skipped", "skipped")
        for result in ("failure", "cancelled", "skipped"):
            with self.subTest(result=result):
                detection = needs({}, results)
                detection["changes"]["result"] = result
                self.assertTrue(CI_GATE.problems(detection, GROUPS, False))
        for selection in ({}, {"android": "false"}, {"android": "", "desktop": "no"}):
            with self.subTest(selection=selection):
                detection = needs(selection, results)
                self.assertTrue(CI_GATE.problems(detection, GROUPS, False))

    def test_release_calls_require_every_group(self):
        partial = needs(ANDROID_SELECTED, outcomes("success", "skipped"))
        self.assertTrue(CI_GATE.problems(partial, GROUPS, True))
        everything = needs(ALL_SELECTED, outcomes("success", "success"))
        self.assertEqual(CI_GATE.problems(everything, GROUPS, True), [])

    def test_groups_must_cover_each_job_once(self):
        everything = needs(ALL_SELECTED, outcomes("success", "success"))
        for groups in (
            {"android": ["mobile"], "desktop": ["fmt", "lint"]},
            {"android": ["mobile", "fmt"], "desktop": ["fmt", "lint", "test"]},
            {**GROUPS, "desktop": [*GROUPS["desktop"], "extra"]},
        ):
            with self.subTest(groups=groups):
                self.assertTrue(CI_GATE.problems(everything, groups, True))

    def test_command_line_rejects_invalid_input_and_reports_problems(self):
        valid = ["android=mobile", "desktop=fmt,lint,test"]
        passing = json.dumps(needs(ANDROID_SELECTED, outcomes("success", "skipped")))
        unforced = {"NEEDS": passing, "FORCED": "false"}
        self.assertEqual(run_gate(valid, unforced).returncode, 0)
        for arguments, environment in (
            (valid, {"NEEDS": passing, "FORCED": "true"}),
            (valid, {"NEEDS": passing, "FORCED": ""}),
            (valid, {"NEEDS": "", "FORCED": "false"}),
            (valid, {"FORCED": "false"}),
            (["android=mobile", "desktop="], unforced),
            (["android=mobile", "desktop=fmt,,lint,test"], unforced),
            (["android=mobile", "android=fmt,lint,test"], unforced),
            ([], unforced),
        ):
            with self.subTest(arguments=arguments, environment=environment):
                result = run_gate(arguments, environment)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("::error::", result.stdout + result.stderr)


if __name__ == "__main__":
    unittest.main()
