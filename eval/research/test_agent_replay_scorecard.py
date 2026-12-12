"""Deterministic report-contract tests; no third-party proxy or provider needed."""
import http.client
import json
import os
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import agent_replay_scorecard as replay


class ReplayScorecard(unittest.TestCase):
    def test_same_fixture_bytes_and_prefix_oracle(self):
        cases = replay.load_cases()
        self.assertEqual([case["id"] for case in cases], ["claude", "codex"])
        for case in cases:
            previous = None
            for wire in case["turns"]:
                static, prior, previous = replay.prefix_checks(case["static"], previous, wire)
                self.assertTrue(static)
                self.assertIsNot(prior, False)
            self.assertEqual(replay.prefix_checks(case["static"], previous, b"{}")[:2],
                             (False, False))

    def test_comparison_fails_closed_on_tampered_inputs_and_unsuccessful_replay(self):
        cases = replay.load_cases()
        rows = []
        for case in cases:
            for turn, wire in enumerate(case["turns"], 1):
                rows.append({"case": case["id"], "turn": turn, "route": case["route"],
                             "input_sha256": replay.digest(wire), "input_bytes": len(wire),
                             "forwarded_sha256": replay.digest(wire), "forwarded_bytes": len(wire),
                             "response_ok": True, "static_prefix_equal": True,
                             "prior_prefix_equal": True if turn > 1 else None, "loopback_ms": 1.0})
        left = replay.make_report("tokenfold", "a" * 40, "b" * 64, rows, "managed_tokenfold")
        right = replay.make_report("headroom", "c" * 40, "d" * 64,
                                   [dict(row) for row in rows], "isolated_external")
        compared = replay.compare(left, right, cases)
        self.assertEqual(compared["rows"][0]["forwarded_byte_delta"], 0)
        self.assertIsNone(compared["token_counts"])
        tokenizer = {"backend": "tiktoken", "encoding": "o200k_base", "cli_sha256": "e" * 64}
        left["tokenizer"], right["tokenizer"] = dict(tokenizer), dict(tokenizer)
        for a, b in zip(left["rows"], right["rows"]):
            a.update(input_tokens=10, forwarded_tokens=10)
            b.update(input_tokens=10, forwarded_tokens=10)
        matched = replay.compare(left, right, cases)
        self.assertEqual(matched["token_counts"], tokenizer)
        self.assertEqual(matched["rows"][0]["forwarded_token_delta"], 0)
        right["tokenizer"]["cli_sha256"] = "f" * 64
        unmatched = replay.compare(left, right, cases)
        self.assertIsNone(unmatched["token_counts"])
        self.assertIsNone(unmatched["rows"][0]["forwarded_token_delta"])
        right["tokenizer"] = dict(tokenizer)
        right["rows"][0].update(input_tokens=9, forwarded_tokens=9)
        with self.assertRaisesRegex(ValueError, "inconsistent exact"):
            replay.compare(left, right, cases)
        right["rows"][0].update(input_tokens=10, forwarded_tokens=10)
        right["rows"][1]["prior_prefix_equal"] = False
        failed = replay.compare(left, right, cases)["rows"]
        self.assertTrue(all(row["forwarded_byte_delta"] is None
                            for row in failed if row["case"] == "claude"))
        self.assertTrue(all(row["forwarded_token_delta"] is None
                            for row in failed if row["case"] == "claude"))
        self.assertTrue(all(row["forwarded_byte_delta"] == 0
                            for row in failed if row["case"] == "codex"))
        right["rows"][0]["input_sha256"] = "f" * 64
        with self.assertRaisesRegex(ValueError, "pinned fixture"):
            replay.compare(left, right, cases)

    def test_rejects_estimated_or_non_plain_text_counter_receipt(self):
        receipt = {"kind": "text", "mode": "observe", "exact": True, "tokens_before": 5,
                   "receipt": {"format": "plain_text", "original_tokens": 5,
                               "estimator": {"backend": "tiktoken", "model": "o200k_base",
                                             "is_exact": True}}}
        self.assertEqual(replay.exact_input_tokens(receipt, 15), 5)
        for key, value in (("model", "cl100k_base"), ("backend", "heuristic"), ("is_exact", False)):
            with self.subTest(key=key), patch.dict(receipt["receipt"]["estimator"], {key: value}):
                with self.assertRaisesRegex(ValueError, "exact plain-text"):
                    replay.exact_input_tokens(receipt, 15)
        with patch.dict(receipt["receipt"], {"format": "json"}):
            with self.assertRaisesRegex(ValueError, "exact plain-text"):
                replay.exact_input_tokens(receipt, 15)

    def test_counter_receives_unchanged_utf8_bytes_and_bounds_its_output(self):
        wire = '{"note":  "caf\u00e9"}\r\n'.encode()
        receipt = {"kind": "text", "mode": "observe", "exact": True, "tokens_before": 5,
                   "receipt": {"format": "plain_text", "original_tokens": 5,
                               "estimator": {"backend": "tiktoken", "model": "o200k_base",
                                             "is_exact": True}}}
        command = [str(Path(sys.executable).resolve()), "-c",
                   f"import sys; assert sys.stdin.buffer.read() == {wire!r}; print({json.dumps(receipt)!r})"]
        with tempfile.TemporaryDirectory() as scratch:
            self.assertEqual(replay.count_body(command, scratch, os.environ, wire), 5)
            command[-1] = f"import sys; sys.stdin.buffer.read(); print('x' * {replay.MAX_REPORT})"
            with self.assertRaisesRegex(ValueError, "receipt limit"):
                replay.count_body(command, scratch, os.environ, wire)

    def test_oversize_and_duplicate_evidence_are_refused(self):
        with tempfile.TemporaryDirectory() as scratch:
            p = Path(scratch) / "report.json"
            p.write_bytes(b"z" * (replay.MAX_REPORT + 1))
            with self.assertRaisesRegex(ValueError, "size"):
                replay.read_report(p)
            p.write_text('{"dupe":1,"dupe":2}', encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "duplicate"):
                replay.read_report(p)

    def test_external_mode_requires_loopback_only_linux_namespace(self):
        with patch.object(replay.sys, "platform", "linux"), patch.object(
            replay.socket, "if_nameindex", return_value=[(1, "lo"), (2, "eth0")]
        ):
            with self.assertRaisesRegex(ValueError, "loopback-only"):
                replay.require_loopback_only()
        with patch.object(replay.sys, "platform", "linux"), patch.object(
            replay.socket, "if_nameindex", return_value=[(1, "lo")]
        ):
            replay.require_loopback_only()

    def test_synthetic_upstream_keeps_connections_open_and_captures_wire(self):
        with replay.fake_upstream() as (port, captures):
            def send(conn, request):
                conn.request("POST", "/v1/messages", request)
                response = conn.getresponse()
                self.assertEqual(response.status, 200)
                self.assertEqual(response.getheader("Content-Length"), str(len(replay.REPLY)))
                self.assertEqual(response.read(), replay.REPLY)
                self.assertEqual(captures.get_nowait(), ("/v1/messages", request))

            first = http.client.HTTPConnection("127.0.0.1", port, timeout=2)
            other = http.client.HTTPConnection("127.0.0.1", port, timeout=2)
            try:
                send(first, b'{"tool":"first"}')
                original_socket = first.sock
                self.assertIsNotNone(original_socket)
                send(other, b'{"tool":"other connection while first is idle"}')
                send(first, b'{"tool":"same connection again"}')
                self.assertIs(first.sock, original_socket)
            finally:
                other.close()
                first.close()


if __name__ == "__main__":
    unittest.main()
