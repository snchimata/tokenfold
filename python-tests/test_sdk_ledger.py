import json
from dataclasses import asdict, fields
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

import tokenfold as tf


class TestSdkLedger(unittest.TestCase):
    def test_saved_cost_prices_applied_input_savings_only(self):
        source = json.dumps({"items": list(range(100))}, indent=4)
        with TemporaryDirectory() as tmp:
            with tf.Tokenfold(ledger=True, data_dir=tmp) as client:
                observed = client.prepare(source, format="json", model="gpt-4o", mode="observe")
                self.assertGreater(observed.would_save, 0)
                snapshot = client.stats()
                for totals in (snapshot, snapshot.ledger):
                    self.assertIsNone(totals.saved_cost)
                    self.assertIsNone(totals.saved_cost_basis)

                applied = client.prepare(source, format="json", model="gpt-4o")
                self.assertGreater(applied.saved, 0)
                expected = applied.saved * 0.0000025
                snapshot = client.stats(since="24h")
                for totals in (snapshot, snapshot.ledger):
                    self.assertEqual(totals.saved_cost_basis, "estimated")
                    self.assertAlmostEqual(totals.saved_cost, expected, places=12)

            with tf.Tokenfold(ledger=True, data_dir=tmp) as reopened:
                snapshot = reopened.stats()
                self.assertIsNone(snapshot.saved_cost)
                self.assertAlmostEqual(snapshot.ledger.saved_cost, expected, places=12)
                unpriced = reopened.prepare(source, format="json", model="gemini-3.8-flash")
                self.assertGreater(unpriced.saved, 0)
                snapshot = reopened.stats()
                for totals in (snapshot, snapshot.ledger):
                    self.assertIsNone(totals.saved_cost)
                    self.assertIsNone(totals.saved_cost_basis)

    def test_window_is_opt_in_and_independent_of_in_memory_totals(self):
        with TemporaryDirectory() as tmp:
            root = Path(tmp) / "state"
            with tf.Tokenfold(data_dir=str(root)) as disabled, tf.Tokenfold(ledger=True, data_dir=str(root)) as client:
                self.assertIsNone(disabled.stats().ledger)
                self.assertNotIn("ledger", asdict(disabled.stats()))
                self.assertNotIn("ledger", {item.name for item in fields(disabled.stats())})
                with self.assertRaises(tf.UnavailableError) as refused:
                    disabled.stats(since="24h")
                self.assertEqual(refused.exception.code, "needs_ledger")
                self.assertEqual(client.stats().ledger.recorded_calls, 0)
                self.assertFalse(root.exists())

                decision = client.prepare('{ "items" : [ 1, 2, 3 ], "summary" : "private ledger fixture" }',
                                          format="json", mode="observe")
                ledger = client.stats(since="24h").ledger
                self.assertIsInstance(ledger, tf.LedgerStats)
                self.assertEqual((ledger.window, ledger.recorded_calls, ledger.observed_calls), ("24h", 1, 1))
                self.assertEqual((ledger.saved, ledger.would_save), (0, decision.would_save))
                path = root / "ledger.db"
                contents = path.read_text(encoding="utf-8")
                self.assertNotIn("private ledger fixture", contents)
                row = json.loads(contents)
                self.assertEqual(row["surface"], "sdk")
                self.assertEqual(row["status"], "observed")
                with path.open("a", encoding="utf-8") as f:
                    f.write(json.dumps({**row, "request_id": "older", "timestamp": "2001-01-01T00:00:00Z"}) + "\n")
                    f.write(json.dumps({**row, "request_id": "proxy", "surface": "proxy"}) + "\n")
                fresh = client.stats(since="24h")
                self.assertIn("ledger", asdict(fresh))
                self.assertEqual((fresh.calls, fresh.ledger.recorded_calls), (1, 1))
                self.assertEqual(client.stats().ledger.recorded_calls, 2)

            with tf.Tokenfold(ledger=True, data_dir=str(root)) as reopened:
                self.assertEqual(reopened.stats().calls, 0)
                self.assertEqual(reopened.stats().ledger.recorded_calls, 2)
                with self.assertRaises(tf.InputError) as refused:
                    reopened.stats(since="yesterday")
                self.assertEqual(refused.exception.code, "bad_option")
