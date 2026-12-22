import io
import unittest
from collections import Counter
from contextlib import redirect_stdout
from datetime import UTC, datetime
from pathlib import Path

import nextest_trial as trial


def job(start, end):
    return {
        "started_at": datetime.fromtimestamp(start, UTC).isoformat(),
        "completed_at": datetime.fromtimestamp(end, UTC).isoformat(),
        "conclusion": "success",
    }


class NextestTrial(unittest.TestCase):
    def setUp(self):
        self.enterContext(redirect_stdout(io.StringIO()))
        self.jobs = {"Prepare": job(0, 100), "Producer": job(100, 200)}
        self.reports: dict[str, dict] = {
            "Producer": {"build": 20, "archive": 10, "bytes": 100, "environment": "env"}
        }
        for shard in trial.SHARDS:
            for role, start, end in [("Control", 100, 400), ("Candidate", 200, 415)]:
                name = f"{role} {shard}"
                self.jobs[name] = job(start, end)
                self.reports[name] = {
                    "first": start + 10,
                    "inventory": [shard, "ignored"],
                    "results": [shard, "ok"],
                    "environment": "env",
                }

    def test_includes_producer_and_queue_at_both_thresholds(self):
        self.assertEqual(
            trial.metrics(self.jobs, self.reports, "Candidate"), (960, 315, 110)
        )
        self.assertTrue(trial.compare(self.jobs, self.reports))
        self.jobs["Candidate 1"] = job(201, 416)
        self.assertFalse(trial.compare(self.jobs, self.reports))
        self.jobs["Candidate 1"] = job(200, 415)
        self.jobs["Control 1"] = job(100, 399)
        self.assertFalse(trial.compare(self.jobs, self.reports))

    def test_rejects_failed_jobs_and_different_results_even_with_equal_counts(self):
        for key in ("inventory", "results", "environment"):
            with self.subTest(key=key), self.assertRaisesRegex(ValueError, key):
                self.reports["Candidate 2"][key] = [3, "ok"]
                trial.compare(self.jobs, self.reports)
            self.reports["Candidate 2"][key] = self.reports["Control 2"][key]
        self.jobs["Producer"]["conclusion"] = "failure"
        with self.assertRaisesRegex(ValueError, "Producer"):
            trial.compare(self.jobs, self.reports)

    def test_inventory_must_match_test_process_output(self):
        cases = {
            "one": {"filter-match": {"status": "matches"}},
            "two": {"filter-match": {"status": "mismatch", "reason": "partition"}},
        }
        suite = {
            "package-name": "pkg",
            "binary-name": "bin",
            "testcases": cases,
            "status": "listed",
        }
        events = {"ok": Counter(["pkg::bin$one"])}
        inventory = trial.coverage({"id": suite}, events)["inventory"]
        self.assertEqual(inventory["id"], ["listed", cases])
        with self.assertRaisesRegex(ValueError, "Incomplete"):
            trial.coverage({"id": suite}, {"ok": Counter(["pkg::bin$two"])})

    def test_only_manual_read_only_trials_use_archives(self):
        workflows = Path(__file__).resolve().parents[1] / ".github/workflows"
        workflow = (workflows / "ci-trial.yml").read_text()
        self.assertIn("\non: workflow_dispatch\n", workflow)
        self.assertNotIn(": write", workflow)
        self.assertNotIn("secrets.", workflow)
        self.assertIn('save-if: "false"', workflow)
        self.assertIn("SCCACHE_GHA_RW_MODE=READ_ONLY", workflow)
        self.assertIn("CAUDRA_RELAY_SMOKE=1", workflow)
        self.assertIn("sha256sum --check", workflow)
        self.assertIn("target/debug/caudra-docgen --check", workflow)
        self.assertIn("shard: [1, 2, 3, 4]", workflow)
        for name in ("rust", "release"):
            text = (workflows / f"{name}.yml").read_text()
            self.assertNotIn("ci-trial", text)
            self.assertNotIn("nextest_trial", text)


if __name__ == "__main__":
    unittest.main()
