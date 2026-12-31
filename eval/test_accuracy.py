"""Synthetic checks for offline accuracy diagnostics. No inference or downloads."""
import json
from pathlib import Path
import tempfile
import unittest

import accuracy
import contextdoctor as cd
from test_contextdoctor import digest, encode, manifest


class ScheduleTests(unittest.TestCase):
    def test_balanced_blocks_and_replay(self):
        ids = [f"case-{i}" for i in range(40)]
        rows = accuracy.balanced_schedule(ids, 71, 2)
        self.assertEqual(rows, accuracy.balanced_schedule(ids[::-1], 71, 2))
        self.assertNotEqual(rows, accuracy.balanced_schedule(ids, 72, 2))
        self.assertCountEqual(ids, [row["task_id"] for row in rows])
        for worker in range(2):
            for block in range(2):
                orders = [r["order"] for r in rows if (r["worker"], r["block"]) == (worker, block)]
                self.assertCountEqual(orders, [["baseline", "candidate"], ["candidate", "baseline"]] * 5)

    def test_bad_blocks(self):
        for tasks, workers, size in [(["a", "a"], 1, 2), (["a", "b"], 2, 2),
                                     (["a"], 1, 1), ([], 1, 2), (["a", "b"], 0, 2)]:
            with self.assertRaises(ValueError):
                accuracy.balanced_schedule(tasks, 71, workers, size)


class AccuracyTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.paths = [Path(temp.name) / name for name in ("manifest", "records", "observations")]
        self.m = manifest(101)
        self.m["arms"]["candidate"].update(transformation="tokenfold", config_hash=digest("policy"))
        self.records = []
        self.observations = []
        for i, task in enumerate(self.m["tasks"]):
            task["snapshot_hash"] = digest(str(i))
            self.m["schedule"][i]["trial_id"] = "s7-a1"
            self.observations.append(dict(case=task["id"], baseline=True, candidate=i != 0, changed=i != 100))
            for arm, name in (("raw", "baseline"), ("candidate", "candidate")):
                self.records.append(dict(
                    schema_version="1.0", run_id=self.m["experiment_id"], task_id=task["id"],
                    environment_snapshot=task["snapshot_hash"], arm=arm, model=self.m["pins"]["model"],
                    policy_revision=self.m["arms"][name]["config_hash"], seed=7, attempt=1,
                    outcome="success" if self.observations[-1][name] else "failure", evidence=["fixture"],
                ))

    def evaluate(self):
        self.m["content_hash"] = cd.canonical_digest(self.m)
        self.paths[0].write_bytes(encode(self.m))
        for path, rows in zip(self.paths[1:], (self.records, self.observations)):
            path.write_text("".join(json.dumps(row)+"\n" for row in rows), encoding="utf-8")
        return accuracy.evaluate(*self.paths)

    def test_floor_does_not_discard_no_ops_or_establish_quality(self):
        result = self.evaluate()
        self.assertTrue(result["sample_floor_met"])
        self.assertEqual(result["success_delta"], -1/101)
        self.assertFalse(result["lower_bound_at_least_minus_2pp"])
        self.assertTrue(result["diagnostic_only"])
        self.observations[0]["changed"] = False
        self.assertFalse(self.evaluate()["sample_floor_met"])

    def test_answerability_split_keeps_no_ops_and_exposes_offsetting_losses(self):
        self.records[2]["outcome"] = "failure"
        self.observations[1]["baseline"] = False
        original = self.evaluate()
        self.assertNotIn("by_reported_answerability", original)
        for i, row in enumerate(self.observations):
            row["unanswerable"] = i % 2 == 0
        result = self.evaluate()
        split = result.pop("by_reported_answerability")
        self.assertNotEqual(result.pop("observations_hash"), original.pop("observations_hash"))
        self.assertEqual(result, original)
        self.assertEqual(result["success_delta"], 0)
        self.assertEqual(split["answerable"]["success_delta"], 1/50)
        absent = split["unanswerable"]
        self.assertEqual(absent["tasks"], 51)
        self.assertEqual(absent["losses"], 1)
        self.assertEqual(absent["wilson_difference_ci95"], accuracy.delta_interval(0, 1, 51))

    def test_answerability_requires_complete_boolean_labels(self):
        self.observations[0]["unanswerable"] = True
        with self.assertRaisesRegex(ValueError, "partial answerability"):
            self.evaluate()
        self.observations[0]["unanswerable"] = 1
        with self.assertRaisesRegex(ValueError, "invalid answerability"):
            self.evaluate()

    def test_outcome_mismatch_duplicate_and_missing_case(self):
        self.observations[0]["candidate"] = True
        with self.assertRaises(ValueError):
            self.evaluate()
        self.observations[0] = self.observations[1]
        with self.assertRaises(ValueError):
            self.evaluate()
        self.observations.pop(0)
        with self.assertRaises(ValueError):
            self.evaluate()

    def test_absent_trial_and_reused_snapshot(self):
        self.records = self.records[2:]
        with self.assertRaises(ValueError):
            self.evaluate()
        self.m["tasks"][0]["snapshot_hash"] = self.m["tasks"][1]["snapshot_hash"]
        with self.assertRaisesRegex(ValueError, "distinct snapshot"):
            self.evaluate()

    def test_two_point_margin_with_no_discordant_pairs(self):
        self.assertLess(accuracy.delta_interval(0, 0, 246)[0], -0.02)
        self.assertGreaterEqual(accuracy.delta_interval(0, 0, 247)[0], -0.02)

    def test_sparse_discordance_remains_uncertain(self):
        lower, upper = accuracy.delta_interval(0, 0, 100)
        self.assertLess(lower, -0.02)
        self.assertAlmostEqual(lower, -upper)
        lower, upper = accuracy.delta_interval(18, 11, 256)
        self.assertAlmostEqual(lower, -0.03908049246)
        self.assertAlmostEqual(upper, 0.09271543064)


if __name__ == "__main__":
    unittest.main()
