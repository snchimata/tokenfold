"""Deterministic report-contract tests; no third-party proxy or provider needed."""
import http.client
import json
import os
import sys
import tempfile
import unittest
from contextlib import contextmanager
from types import SimpleNamespace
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

    def test_holdout_is_fixed_and_does_not_change_original_wire_pins(self):
        recorded = replay.load_cases()
        self.assertEqual([[replay.digest(wire)[:16] for wire in case["turns"]] for case in recorded], [
            ["7b9cff4d17ed77c6", "7e0b14c7aad680ed", "c8a1576fe1fe1897"],
            ["b0dfb71621dd70a8", "a563d4bf50d58ff9", "8e864e30e31a888d", "6bdae01411bb84b7"],
        ])
        holdout = replay.load_cases("holdout")
        self.assertEqual([c["id"] for c in holdout],
                         ["claude-structured", "claude-logs", "codex-structured", "codex-search"])
        self.assertEqual([c["route"] for c in holdout], ["/v1/messages"] * 2 + ["/v1/responses"] * 2)
        pins = {replay.digest(w) for c in recorded for w in c["turns"]}
        for case in holdout:
            self.assertEqual(len(case["turns"]), 3)
            previous = None
            for wire in case["turns"]:
                self.assertNotIn(replay.digest(wire), pins)
                pins.add(replay.digest(wire))
                static, prior, previous = replay.prefix_checks(case["static"], previous, wire)
                self.assertTrue(static)
                self.assertIsNot(prior, False)

    def test_managed_replay_checks_every_forwarded_byte_not_just_prefixes(self):
        for case in replay.load_cases("holdout") + replay.load_cases():
            body = case["turns"][-1]
            variants = list(replay.managed_outputs(case["id"], body))
            self.assertEqual(len(set(variants)), 1 if case["id"] in ("claude-logs", "codex-search") else 4)
            row = {"case": case["id"], "route": case["route"], "turn": 1,
                   "input_sha256": replay.digest(body), "input_bytes": len(body),
                   "response_ok": True, "static_prefix_equal": True,
                   "prior_prefix_equal": None, "loopback_ms": 1.0}
            report = replay.make_report("tokenfold", "a" * 40, "b" * 64, [row], "managed_tokenfold")
            cases = [dict(case, turns=[body])]
            for wire in variants:
                row.update(forwarded_sha256=replay.digest(wire), forwarded_bytes=len(wire))
                replay.validate_report(report, cases)
            # A same-size mutation in the latest output is invisible to both prefix guards.
            marker = {"claude": b"bravo", "codex": b"bravo",
                      "claude-structured": b"needs-review", "codex-structured": b"retry",
                      "claude-logs": b"linker", "codex-search": b"lookup_fixture_boundary"}[case["id"]]
            pos = wire.rindex(marker)
            changed = wire[:pos] + b"X" + wire[pos + 1:]
            row["forwarded_sha256"] = replay.digest(changed)
            with self.assertRaisesRegex(ValueError, "managed (holdout|recorded)"):
                replay.validate_report(report, cases)
            report["setup"] = "isolated_external"
            report["implementation"] = "headroom"
            replay.validate_report(report, cases)

    def test_managed_prefix_claims_must_match_the_selected_wire_across_turns(self):
        for case in replay.load_cases() + replay.load_cases("holdout"):
            if case["id"] in ("claude-logs", "codex-search"):
                continue
            rows = []
            previous = None
            for turn, body in enumerate(case["turns"], 1):
                variants = list(replay.managed_outputs(case["id"], body))
                # Both wires are allowed individually, but undoing the prior fold breaks the prefix.
                actual = body if turn == len(case["turns"]) else variants[-1]
                static, prior, previous = replay.prefix_checks(case["static"], previous, actual)
                rows.append({"case": case["id"], "route": case["route"], "turn": turn,
                             "input_sha256": replay.digest(body), "input_bytes": len(body),
                             "forwarded_sha256": replay.digest(actual), "forwarded_bytes": len(actual),
                             "response_ok": True, "static_prefix_equal": static,
                             "prior_prefix_equal": prior, "loopback_ms": 1.0})
            self.assertIs(rows[-1]["prior_prefix_equal"], False)
            report = replay.make_report("tokenfold", "a" * 40, "b" * 64, rows, "managed_tokenfold")
            compared = replay.compare(report, report, [case])
            self.assertTrue(all(not pair["comparable"] for pair in compared["rows"]))
            rows[-1]["prior_prefix_equal"] = True
            with self.assertRaisesRegex(ValueError, "prefix"):
                replay.validate_report(report, [case])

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
        with self.assertRaisesRegex(ValueError, "pinned fixture"):
            replay.compare(left, right, replay.load_cases("holdout"))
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
        self.assertIsNone(replay.wire_by_agent(unmatched)["claude"]["tokens"])
        self.assertIsNone(replay.wire_by_agent(unmatched)["claude"]["token_target"])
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
        changed = right["rows"][0]
        changed.update(static_prefix_equal=False, forwarded_sha256="e" * 64,
                       forwarded_tokens=14, forwarded_bytes=changed["input_bytes"] + 20)
        summary = replay.wire_by_agent(replay.compare(left, right, cases))
        self.assertFalse(summary["claude"]["prefix_comparable"])
        self.assertIsNone(summary["claude"]["token_target"])
        self.assertEqual(summary["claude"]["tokens"]["delta"], -4)
        self.assertEqual(summary["claude"]["bytes"]["delta"], -20)
        self.assertTrue(summary["codex"]["prefix_comparable"])
        self.assertEqual(summary["codex"]["tokens"]["delta"], 0)
        changed["response_ok"] = False
        incomplete = replay.wire_by_agent(replay.compare(left, right, cases))
        self.assertIsNone(incomplete["claude"]["tokens"])
        self.assertIsNone(incomplete["claude"]["bytes"])
        self.assertEqual(incomplete["codex"], summary["codex"])
        right["rows"][0]["input_sha256"] = "f" * 64
        with self.assertRaisesRegex(ValueError, "pinned fixture"):
            replay.compare(left, right, cases)

    def test_wire_target_needs_a_majority_and_lower_total_and_final_turn_tokens(self):
        def score(deltas):
            rows = []
            for case, turns in enumerate(deltas):
                for turn, delta in enumerate(turns, 1):
                    left = {"route": replay.CASES["codex"], "response_ok": True,
                            "forwarded_bytes": 100, "input_bytes": 100,
                            "forwarded_tokens": 50 + delta, "input_tokens": 50}
                    rows.append({"case": str(case), "turn": turn, "comparable": True,
                                 "left": left, "right": dict(left, forwarded_tokens=50),
                                 "forwarded_token_delta": delta})
            summary = replay.wire_by_agent({"rows": rows, "token_counts": replay.ESTIMATOR})
            self.assertIsNone(summary["claude"]["token_target"])
            return summary["codex"]["token_target"]

        self.assertFalse(score([(0, -30), (0, 0)])["left_wins"])
        self.assertFalse(score([(-5, 1), (-5, 1)])["left_wins"])
        self.assertFalse(score([(0, -1), (0, -1), (10, -1)])["left_wins"])
        result = score([(0, -5), (0, -5), (0, 2)])
        self.assertEqual((result["wins"], result["final_delta"]), (2, -8))
        self.assertTrue(result["left_wins"])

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

    def test_external_capture_waits_for_readyz_after_upstream_bind(self):
        events = []
        args = SimpleNamespace(implementation="headroom", revision="a" * 40,
                               sha256="b" * 64, artifact=Path("local"),
                               tokenizer_cli=None, tokenizer_sha256=None,
                               proxy_port=8876, upstream_port=8877, wait_readyz=True)

        @contextmanager
        def upstream(port):
            events.append(("bind", port))
            yield port, None
            events.append(("close", port))

        def ready(port):
            events.append(("readyz", port))

        def run(port, *_):
            events.append(("replay", port))
            return []

        with patch.multiple(replay, fake_upstream=upstream, wait_readyz=ready, replay=run,
                            pinned_artifact=lambda *a: Path("local"),
                            require_loopback_only=lambda: None, validate_report=lambda *a: None):
            replay.capture(args, [])
        self.assertEqual(events, [("bind", 8877), ("readyz", 8876), ("replay", 8876), ("close", 8877)])

    def test_readyz_only_accepts_200_within_bound(self):
        with patch.object(replay.http.client, "HTTPConnection") as connection, patch.object(
            replay, "perf_counter", side_effect=(0, 0, 1, 2)
        ), patch.object(replay, "sleep") as sleep:
            call = connection.return_value
            call.getresponse.side_effect = [SimpleNamespace(status=503), SimpleNamespace(status=200)]
            replay.wait_readyz(8876)
            call.request.assert_called_with("GET", "/readyz")
            self.assertEqual(call.close.call_count, 2)
            sleep.assert_called_once()
        with patch.object(replay, "perf_counter", side_effect=(0, 31)):
            with self.assertRaisesRegex(ValueError, "did not become ready"):
                replay.wait_readyz(8876)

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
