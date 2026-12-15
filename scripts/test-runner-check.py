import importlib.util
import unittest
from pathlib import Path

SCRIPT = Path(__file__).with_name("runner-check.py")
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


if __name__ == "__main__":
    unittest.main()
