import importlib.util
import os
import unittest
from pathlib import Path

SCRIPT = Path(__file__).with_name("runner-check.py")
JOBSERVER_FLAGS_PREFIX = "-j --jobserver-auth=fifo:"
SPEC = importlib.util.spec_from_file_location("runner_check", SCRIPT)
assert SPEC and SPEC.loader
runner_check = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(runner_check)


class RunnerCheckTests(unittest.TestCase):
    def test_reads_the_limits_the_workflow_runs_under(self):
        workflow = runner_check.WORKFLOW.read_text()
        test_job = runner_check.job_block(workflow, "test")
        for key in ("BUILD_JOBS", "NEXTEST_TEST_THREADS", "SHARDS"):
            self.assertTrue(runner_check.workflow_value(test_job, key).isdigit(), key)
        self.assertEqual(
            runner_check.workflow_value(test_job, runner_check.SERIAL_VARIABLE), "1"
        )
        bun = runner_check.workflow_value(
            runner_check.job_block(workflow, "web-e2e"), "BUN_VERSION"
        )
        self.assertRegex(bun, r"^\d+\.\d+\.\d+$")

    def test_names_a_test_unit_apart_from_its_library(self):
        rustc = ["/usr/bin/sccache", "rustc", "--crate-name", "caudra_agent"]
        self.assertEqual(runner_check.unit_label(rustc), "rustc caudra_agent")
        self.assertEqual(
            runner_check.unit_label([*rustc, "--test"]), "rustc caudra_agent --test"
        )

    def test_counts_a_link_toward_the_unit_that_runs_it(self):
        make, sccache, rustc, cc, lld = range(10, 15)
        parent_of = {sccache: make, rustc: sccache, cc: rustc, lld: cc}
        unit = ["--crate-name", "caudra"]
        cmdlines = {
            make: ["make"],
            sccache: ["sccache", "rustc", *unit],
            rustc: ["rustc", *unit],
            cc: ["cc"],
            lld: ["rust-lld"],
        }
        for process in (sccache, rustc, cc, lld):
            self.assertEqual(
                runner_check.unit_of(process, parent_of, cmdlines), sccache
            )
        self.assertEqual(runner_check.unit_of(make, parent_of, cmdlines), make)

    def test_jobserver_holds_the_workflow_build_jobs(self):
        tokens = 2
        with runner_check.jobserver(tokens) as makeflags:
            fifo = makeflags.removeprefix(JOBSERVER_FLAGS_PREFIX)
            descriptor = os.open(fifo, os.O_RDONLY | os.O_NONBLOCK)
            self.addCleanup(os.close, descriptor)
            self.assertEqual(
                os.read(descriptor, tokens + 1), runner_check.JOBSERVER_TOKEN * tokens
            )


if __name__ == "__main__":
    unittest.main()
