import json
import os
from datetime import datetime
from decimal import Decimal
from pathlib import Path
import subprocess
import sys
from concurrent.futures import ThreadPoolExecutor
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

import tokenfold
from tokenfold import _sdk
from tokenfold._sdk import BudgetError, InputError, Tokenfold, UnavailableError, prepare
from tokenfold.lowlevel import detect


class TestSdkFacade(unittest.TestCase):
    def test_protect_hooks_are_additive_read_only_and_keep_parallel_groups_inline(self):
        text = '{ "items" : [ 1, 2, 3, 4, 5 ] }'
        calls = [{"type": "function", "id": name, "function": {"name": name, "arguments": "{}"}}
                 for name in ("queue", "search")]
        body = {"model": "gpt-4o", "messages": [
            {"role": "user", "content": "offline fixture"},
            {"role": "assistant", "tool_calls": calls},
            *({"role": "tool", "tool_call_id": call["id"], "content": text} for call in calls),
        ]}
        seen = []

        def protect(unit):
            seen.append(unit)
            return unit.tool == "queue"

        receipts = []
        with Tokenfold(protect=protect, policy={"deadline_ms": 3000}) as tf:
            result = tf.prepare_request(body, protocol="openai_chat", protect=lambda _: False,
                                        on_receipt=receipts.append)
            self.assertIs(result.output, body)
            self.assertEqual((tf.stats().calls, len(receipts)), (1, 1))
            self.assertIs(tf.prepare_request(body, protocol="openai_chat", protect=None).output, body)
        self.assertEqual(seen, [tokenfold.ProtectUnit("tool", name, "json_text", len(text.encode()))
                                for name in ("queue", "search")] * 2)
        self.assertFalse(hasattr(seen[0], "path") or hasattr(seen[0], "content"))
        with self.assertRaises(AttributeError):
            seen[0].tool = "mutated"
        self.assertTrue(tokenfold.prepare_request(body, protocol="openai_chat", protect=lambda _: False).changed)

    def test_protect_errors_are_private_and_never_commit_or_count(self):
        body = {"model": "gpt-4o", "messages": [
            {"role": "assistant", "tool_calls": [{"id": "a", "type": "function",
                "function": {"name": "lookup", "arguments": "{}"}}]},
            {"role": "tool", "tool_call_id": "a", "content": '{ "rows" : [ 1, 2, 3, 4, 5 ] }'},
        ]}

        def bad(_):
            raise RuntimeError("private hook payload")

        async def async_hook(_):
            return False

        counted = []
        with Tokenfold(policy={"deadline_ms": 3000}) as tf:
            for hook in [bad, async_hook, lambda unit: async_hook(unit), lambda _: 0, "private hook payload"]:
                with self.assertRaises(InputError) as raised:
                    tf.prepare_request(body, protocol="openai_chat", protect=hook, counter=counted.append)
                self.assertEqual(raised.exception.code, "bad_option")
                self.assertNotIn("private", str(raised.exception))
            self.assertEqual((tf.stats().calls, counted), (0, []))

            def mutate(_):
                body["messages"] = []
                return True

            kept = tf.prepare_request(body, protocol="openai_chat", protect=mutate)
            self.assertFalse(kept.changed)
            self.assertEqual(kept.output["messages"][1]["tool_call_id"], "a")

    def test_doctor_reports_private_local_checks_and_the_live_off_switch(self):
        with TemporaryDirectory() as root:
            data = Path(root) / "private-data-root-is-a-file"
            data.write_bytes(b"unchanged")
            with patch.dict(os.environ, {"TOKENFOLD_DATA_DIR": str(data), "TOKENFOLD_SDK_OFF": "1"}):
                report = tokenfold.doctor()
                self.assertEqual(report["checks"]["data_dir"], {"status": "failed", "reason": "not_directory"})
                self.assertTrue(report["sdk_off"])
                self.assertEqual(report["runtime"]["name"], "python")
                self.assertTrue(report["runtime"]["version"])
                self.assertTrue(report["native_version"])
                for key in ("proxy", "tls", "agent"):
                    self.assertEqual(report["checks"][key], {"status": "not_run", "reason": "cli_only"})
                self.assertNotIn(data.name, json.dumps(report))
                with patch.dict(os.environ, {"TOKENFOLD_SDK_OFF": "0"}):
                    self.assertFalse(tokenfold.doctor()["sdk_off"])
                    with Tokenfold(store=True, data_dir=root) as tf:
                        local = tf.doctor()
                        self.assertFalse(local["sdk_off"])
                        self.assertEqual(local["checks"]["data_dir"], {"status": "ok"})
                        self.assertEqual(local["checks"]["store"], {"status": "not_run", "reason": "not_created"})
            self.assertEqual(list(Path(root).iterdir()), [data])
            self.assertEqual(data.read_bytes(), b"unchanged")

    def test_explicit_provider_restore_expands_line_blocks_without_retrieval(self):
        repeated = "".join(f"Dispatch {i} reconciled the latest inventory manifest.\r\n" for i in range(24))
        protocol = "openai_chat"
        body = {"model": "gpt-4o", "messages": []}
        for key in ("first", "later"):
            body["messages"].extend([
                {"role": "assistant", "tool_calls": [{"id": key, "type": "function",
                    "function": {"name": "inventory", "arguments": "{}"}}]},
                {"role": "tool", "tool_call_id": key, "content": f"{key}\n{repeated}end {key}"},
            ])
        with Tokenfold(query="never matches an ordinary restore") as tf:
            result = tf.prepare_request(body, protocol=protocol, compressors=["cross_turn_dedup"])
            framed = json.dumps(result.output, separators=(",", ":"), ensure_ascii=False)
            self.assertIn("[tf-dedup:v=2:ref=", framed)
            self.assertEqual(tf.restore(framed, protocol=protocol), json.dumps(body, separators=(",", ":")))
            self.assertEqual(tokenfold.restore(framed), framed)
            with self.assertRaises(InputError) as incompatible:
                tf.restore(framed, protocol=protocol, query="inventory")
            self.assertEqual(incompatible.exception.code, "bad_option")

    def test_protected_unit_skip_is_counted_once_per_request_in_optimize_and_observe(self):
        canary = "ghp_" + "Ab3" * 12
        private = json.dumps({"value": canary})
        safe = '{ "items" : [ 1, 2, 3, 4, 5 ] }'
        with TemporaryDirectory() as root, tokenfold.Tokenfold(store=True, data_dir=root) as tf:
            body = {"model": "gpt-4o", "tools": [tf.retrieve_tool("openai_chat")],
                    "messages": [{"role": "user", "content": "offline fixture"}]}
            for i, content in enumerate((private, private, safe)):
                key = str(i)
                body["messages"].extend([
                    {"role": "assistant", "tool_calls": [{"type": "function", "id": key,
                       "function": {"name": "read", "arguments": "{}"}}]},
                    {"role": "tool", "tool_call_id": key, "content": content},
                ])
            with self.assertLogs("tokenfold", "DEBUG") as diagnostics:
                result = tf.prepare_request(body, protocol="openai_chat", fidelity="reversible")
            self.assertEqual(diagnostics.output, ["DEBUG:tokenfold:SDK preparation skipped: secret_detected"])
            self.assertTrue(result.changed)
            self.assertEqual(result.output["messages"][2]["content"], private)
            self.assertEqual(result.output["messages"][4]["content"], private)
            self.assertNotEqual(result.output["messages"][6]["content"], safe)
            self.assertEqual(sum(u.get("skip_reason") == "secret_detected" for u in result.receipt["units"]), 2)
            stats = tf.stats()
            self.assertEqual((stats.calls, stats.changed, stats.skips.get("secret_detected")), (1, 1, 1))
            with self.assertNoLogs("tokenfold", "DEBUG"):
                observed = tf.prepare_request(body, protocol="openai_chat", fidelity="reversible", mode="observe")
            self.assertIs(observed.output, body)
            self.assertFalse(observed.receipt.get("units"))
            self.assertEqual(tf.stats().skips.get("secret_detected"), 2)
            self.assertNotIn(canary, str(result.receipt) + str(observed.receipt) + str(tf.stats()))
            self.assertFalse(list(Path(root).rglob("*.bin")))

    def test_standalone_skip_logs_only_the_visible_code_once(self):
        with Tokenfold() as tf, patch.dict(os.environ, {"TOKENFOLD_SDK_OFF": "1"}):
            source = "must not enter the SDK diagnostic"
            with self.assertLogs("tokenfold", "DEBUG") as diagnostics:
                result = tf.prepare(source)
            self.assertEqual((result.output, result.reason), (source, "env_off"))
            self.assertEqual(diagnostics.output, ["DEBUG:tokenfold:SDK preparation skipped: env_off"])

    def test_non_json_chat_tool_text_is_kept_without_counting_or_writes(self):
        opaque = float("nan")
        body = {"model": "gpt-4o", "messages": [
            {"role": "assistant", "tool_calls": [{"id": "one", "type": "function",
                "function": {"name": "lookup", "arguments": "{}"}}]},
            {"role": "tool", "tool_call_id": "one", "content": [
                {"type": "text", "text": '{ "rows": [ 1, 2, 3 ] }'},
                {"type": "text", "text": opaque},
            ]},
        ]}
        receipts, counted = [], []

        def counter(action):
            counted.append(action)
            raise AssertionError("no complete JSON request to count")

        with TemporaryDirectory() as root, Tokenfold(store=True, data_dir=root) as tf:
            before = set(Path(root).rglob("*"))
            result = tf.prepare_request(body, protocol="openai_chat", counter=counter, on_receipt=receipts.append)
            self.assertIs(result.output, body)
            self.assertFalse(result.changed)
            self.assertFalse(result.exact)
            self.assertEqual(result.reason, "not_json")
            self.assertEqual((result.tokens_before, result.tokens_after, result.saved, result.would_save),
                             (None, None, None, None))
            self.assertEqual(result.receipt["bypass"]["reason"], "not_json")
            self.assertEqual(result.receipt["sdk_accounting"]["output"], {"tokens": None, "basis": "unavailable"})
            self.assertEqual(len(receipts), 1)
            self.assertEqual(receipts[0]["request_id"], result.receipt["request_id"])
            self.assertEqual(tf.stats().calls, 1)
            self.assertEqual(tf.stats().skips.get("not_json"), 1)

            with self.assertRaises(BudgetError) as required:
                tf.prepare_request(body, protocol="openai_chat", counter=counter,
                                   target_tokens=100, require_target=True)
            self.assertEqual(required.exception.code, "unknown")
            self.assertEqual(required.exception.receipt["sdk_accounting"]["output"]["basis"], "unavailable")
            self.assertFalse(counted)
            self.assertEqual(set(Path(root).rglob("*")), before)

            with self.assertRaises(InputError) as standalone:
                tf.prepare(opaque)
            self.assertEqual(standalone.exception.code, "not_json")
            with self.assertRaises(InputError) as envelope:
                tf.prepare_request({"model": opaque, "messages": []}, protocol="openai_chat")
            self.assertEqual(envelope.exception.code, "not_json")
            orphan = {**body, "messages": [{**body["messages"][1], "tool_call_id": "unmatched"}]}
            with self.assertRaises(InputError) as unit:
                tf.prepare_request(orphan, protocol="openai_chat")
            self.assertEqual(unit.exception.code, "not_json")

    def test_non_json_anthropic_tool_text_requires_a_link_and_keeps_the_request(self):
        opaque = float("nan")
        call = {"type": "tool_use", "id": "one", "name": "lookup", "input": {}}
        result = {"type": "tool_result", "tool_use_id": "one", "content": [
            {"type": "text", "text": '{ "rows": [ 1, 2, 3 ] }'},
            {"type": "text", "text": opaque},
        ]}
        note = {"type": "text", "text": "Keep this user note"}

        def request(calls, results):
            return {"model": "claude-sonnet-4-6", "max_tokens": 256, "messages": [
                {"role": "assistant", "content": calls},
                {"role": "user", "content": results},
            ]}

        body = request([call], [result, note])
        counted, receipts = [], []

        def counter(action):
            counted.append(action)
            raise AssertionError("opaque request must not be counted")

        with TemporaryDirectory() as root, Tokenfold(store=True, data_dir=root) as tf:
            before = set(Path(root).rglob("*"))
            decision = tf.prepare_request(body, protocol="anthropic_messages", counter=counter,
                                          on_receipt=receipts.append)
            self.assertIs(decision.output, body)
            self.assertFalse(decision.changed)
            self.assertFalse(decision.exact)
            self.assertEqual(decision.reason, "not_json")
            self.assertEqual((decision.tokens_before, decision.tokens_after), (None, None))
            self.assertEqual(decision.receipt["sdk_accounting"]["output"], {"tokens": None, "basis": "unavailable"})
            self.assertEqual(len(receipts), 1)
            self.assertEqual(tf.stats().skips.get("not_json"), 1)

            with self.assertRaises(BudgetError) as required:
                tf.prepare_request(body, protocol="anthropic_messages", counter=counter,
                                   target_tokens=100, require_target=True)
            self.assertEqual(required.exception.code, "unknown")
            for label, invalid in [
                ("wrong tool id", request([call], [{**result, "tool_use_id": "missing"}, note])),
                ("incomplete parallel group", request([call, {**call, "id": "two"}], [result, note])),
                ("interrupted group", request([call], [note, result])),
                ("user prose", request([call], [{**note, "text": opaque}])),
            ]:
                with self.subTest(label=label), self.assertRaises(InputError) as error:
                    tf.prepare_request(invalid, protocol="anthropic_messages", counter=counter)
                self.assertEqual(error.exception.code, "not_json")
            self.assertFalse(counted)
            self.assertEqual(set(Path(root).rglob("*")), before)

    def test_non_json_responses_tool_text_requires_a_complete_local_mixed_batch(self):
        calls = [
            {"type": "function_call", "call_id": "func", "name": "lookup", "arguments": "{}"},
            {"type": "custom_tool_call", "call_id": "custom", "name": "query", "input": "ordinary grammar"},
        ]
        note = {"type": "message", "role": "user", "content": [
            {"type": "input_text", "text": "Keep the unrelated message"},
        ]}
        opaque = float("nan")
        counted, receipts = [], []

        def request(items):
            return {"model": "gpt-4o", "previous_response_id": "resp_history", "input": items}

        def counter(action):
            counted.append(action)
            raise AssertionError("opaque request must not be counted")

        with TemporaryDirectory() as root, Tokenfold(store=True, data_dir=root) as tf:
            before = set(Path(root).rglob("*"))
            for target in range(len(calls)):
                outputs = [
                    {"type": call["type"] + "_output", "call_id": call["call_id"], "status": "completed",
                     "output": [{"type": "input_text", "text": '{ "rows": [ 1, 2, 3 ] }'},
                                {"type": "input_text", "text": opaque if index == target else "Other text"}]}
                    for index, call in enumerate(calls)
                ]
                body = request([*calls, *outputs, note])
                with self.subTest(kind=outputs[target]["type"]):
                    skips = tf.stats().skips.get("not_json", 0)
                    decision = tf.prepare_request(body, protocol="openai_responses", counter=counter,
                                                  on_receipt=receipts.append)
                    self.assertIs(decision.output, body)
                    self.assertFalse(decision.changed)
                    self.assertFalse(decision.exact)
                    self.assertEqual(decision.reason, "not_json")
                    self.assertEqual((decision.tokens_before, decision.tokens_after), (None, None))
                    self.assertEqual(decision.receipt["sdk_accounting"]["output"],
                                     {"tokens": None, "basis": "unavailable"})
                    self.assertEqual(receipts[-1]["request_id"], decision.receipt["request_id"])
                    self.assertEqual(tf.stats().skips.get("not_json"), skips + 1)
                    with self.assertRaises(BudgetError) as required:
                        tf.prepare_request(body, protocol="openai_responses", counter=counter,
                                           target_tokens=100, require_target=True)
                    self.assertEqual(required.exception.code, "unknown")
                    mismatched = outputs.copy()
                    mismatched[target] = {**outputs[target], "type": outputs[1 - target]["type"]}
                    for invalid in [
                        request([*calls, *mismatched]),
                        request([*calls, outputs[target]]),
                        request([*calls, outputs[0], note, outputs[1]]),
                        request([outputs[target]]),  # Continuation alone cannot prove local linkage.
                    ]:
                        with self.assertRaises(InputError) as error:
                            tf.prepare_request(invalid, protocol="openai_responses", counter=counter)
                        self.assertEqual(error.exception.code, "not_json")
            self.assertEqual(len(receipts), 2)
            self.assertFalse(counted)
            self.assertEqual(set(Path(root).rglob("*")), before)

    def test_typed_opaque_tool_text_is_private_and_requires_exact_provider_slot(self):
        seen, wires, counted = [], [], []

        class PoisonMeta(type):
            def __eq__(self, other):
                seen.append("type comparison")
                raise AssertionError("opaque type must not be compared")

        class Poison(metaclass=PoisonMeta):
            def __getattribute__(self, name):
                seen.append("attribute")
                raise AssertionError("opaque object must not be inspected")

            def __repr__(self):
                seen.append("render")
                raise AssertionError("opaque object must not be rendered")

            __str__ = __repr__

            def __iter__(self):
                seen.append("iteration")
                raise AssertionError("opaque object must not be traversed")

        def body(protocol, value):
            kind = "input_text" if protocol == "openai_responses" else "text"
            parts = [{"type": kind, "text": '{"kept":true}'}, {"type": kind, "text": value}]
            if protocol == "openai_responses":
                return {"model": "gpt-4o", "input": [
                    {"type": "function_call", "call_id": "one", "name": "lookup", "arguments": "{}"},
                    {"type": "function_call_output", "call_id": "one", "output": parts},
                ]}
            if protocol == "anthropic_messages":
                return {"model": "claude-sonnet-4-6", "max_tokens": 256, "messages": [
                    {"role": "assistant", "content": [
                        {"type": "tool_use", "id": "one", "name": "lookup", "input": {}},
                    ]},
                    {"role": "user", "content": [
                        {"type": "tool_result", "tool_use_id": "one", "content": parts},
                    ]},
                ]}
            return {"model": "gpt-4o", "messages": [
                {"role": "assistant", "tool_calls": [{"id": "one", "type": "function",
                    "function": {"name": "lookup", "arguments": "{}"}}]},
                {"role": "tool", "tool_call_id": "one", "content": parts},
            ]}

        prepare_wire = Tokenfold._prepare

        def record_wire(client, wire, request, counter):
            wires.append((wire, request, counter is None))
            return prepare_wire(client, wire, request, counter)

        def counter(action):
            counted.append(action)
            raise AssertionError("opaque request must not be counted")

        values = [
            ("datetime", datetime(2042, 3, 19, 4, 5, 6), "2042-03-19"),
            ("Decimal", Decimal("119927.713458"), "119927.713458"),
            ("bytes", b"payload-fixture-never-rendered", "payload-fixture-never-rendered"),
            ("typed object", Poison(), None),
        ]
        routes = [
            ("openai_chat", "opaque_chat_part", [1, 1]),
            ("anthropic_messages", "opaque_anthropic_part", [1, 0, 1]),
            ("openai_responses", "opaque_responses_part", [1, 1]),
        ]
        with TemporaryDirectory() as root, Tokenfold(store=True, data_dir=root) as tf:
            before = set(Path(root).rglob("*"))
            with patch.object(Tokenfold, "_prepare", record_wire):
                for protocol, field, slot in routes:
                    for label, value, canary in values:
                        with self.subTest(protocol=protocol, value=label):
                            request = body(protocol, value)
                            decision = tf.prepare_request(request, protocol=protocol, counter=counter)
                            self.assertIs(decision.output, request)
                            self.assertFalse(decision.changed)
                            self.assertEqual(decision.reason, "not_json")
                            self.assertEqual(decision.receipt["sdk_accounting"]["output"],
                                             {"tokens": None, "basis": "unavailable"})
                            wire, is_request, counter_disabled = wires[-1]
                            self.assertTrue(is_request and counter_disabled)
                            projected = json.loads(wire)
                            self.assertEqual(projected[field], slot)
                            self.assertEqual(json.loads(projected["request"]), body(protocol, None))
                            if canary is not None:
                                self.assertNotIn(canary, wire)
                                self.assertNotIn(canary, str(decision.receipt))

                    with self.assertRaises(BudgetError) as required:
                        tf.prepare_request(body(protocol, Poison()), protocol=protocol, counter=counter,
                                           target_tokens=100, require_target=True)
                    self.assertEqual(required.exception.code, "unknown")
                    for invalid in [
                        body(protocol, {"nested": Poison()}),
                        {**body(protocol, None), "metadata": Poison()},
                        {**body(protocol, b"opaque"), "metadata": Poison()},
                    ]:
                        wire_count = len(wires)
                        with self.assertRaises(InputError) as refused:
                            tf.prepare_request(invalid, protocol=protocol, counter=counter)
                        self.assertEqual(refused.exception.code, "not_json")
                        self.assertEqual(len(wires), wire_count)
                for _, value, _ in values:
                    with self.assertRaises(InputError) as standalone:
                        tf.prepare(value)
                    self.assertEqual(standalone.exception.code, "not_json")
            self.assertEqual(seen, [])
            self.assertEqual(counted, [])
            self.assertEqual(set(Path(root).rglob("*")), before)

    def test_multiple_opaque_slots_are_bounded_to_one_tool_result(self):
        def body(protocol, values):
            kind = "input_text" if protocol == "openai_responses" else "text"
            parts = [{"type": kind, "text": value} for value in ('{"kept":true}', None, *values)]
            if protocol == "openai_responses":
                return {"model": "gpt-4o", "input": [
                    {"type": "function_call", "call_id": "one", "name": "lookup", "arguments": "{}"},
                    {"type": "custom_tool_call", "call_id": "two", "name": "lookup", "input": "grammar"},
                    {"type": "function_call_output", "call_id": "one", "output": "ordinary"},
                    {"type": "custom_tool_call_output", "call_id": "two", "output": parts},
                ]}
            if protocol == "anthropic_messages":
                return {"model": "claude-sonnet-4-6", "max_tokens": 256, "messages": [
                    {"role": "assistant", "content": [
                        {"type": "tool_use", "id": "one", "name": "lookup", "input": {}},
                    ]},
                    {"role": "user", "content": [
                        {"type": "tool_result", "tool_use_id": "one", "content": parts},
                    ]},
                ]}
            return {"model": "gpt-4o", "messages": [
                {"role": "assistant", "tool_calls": [{"id": "one", "type": "function",
                    "function": {"name": "lookup", "arguments": "{}"}}]},
                {"role": "tool", "tool_call_id": "one", "content": parts},
            ]}

        prepare_wire = Tokenfold._prepare
        wires, counted, receipts = [], [], []
        values = [float("nan"), b"private-opaque-fixture"] * 8

        def record_wire(client, wire, request, counter):
            wires.append((json.loads(wire), request, counter is None))
            return prepare_wire(client, wire, request, counter)

        def counter(action):
            counted.append(action)
            raise AssertionError("opaque request must not be counted")

        with TemporaryDirectory() as root, Tokenfold(store=True, data_dir=root) as tf:
            before = set(Path(root).rglob("*"))
            with patch.object(Tokenfold, "_prepare", record_wire):
                for protocol, prefix in [("openai_chat", [1]), ("anthropic_messages", [1, 0]),
                                         ("openai_responses", [3])]:
                    with self.subTest(protocol=protocol):
                        request = body(protocol, values)
                        decision = tf.prepare_request(request, protocol=protocol, counter=counter,
                                                      on_receipt=receipts.append)
                        self.assertIs(decision.output, request)
                        self.assertFalse(decision.changed)
                        self.assertEqual(decision.reason, "not_json")
                        self.assertEqual(decision.receipt["sdk_accounting"]["output"],
                                         {"tokens": None, "basis": "unavailable"})
                        wire, provider, counter_disabled = wires[-1]
                        self.assertTrue(provider and counter_disabled)
                        self.assertEqual(wire["opaque_tool_slots"],
                                         [[*prefix, part] for part in range(2, 18)])
                        self.assertEqual(json.loads(wire["request"]), body(protocol, [None] * 16))
                        with self.assertRaises(BudgetError) as required:
                            tf.prepare_request(request, protocol=protocol, counter=counter,
                                               target_tokens=100, require_target=True)
                        self.assertEqual(required.exception.code, "unknown")
                        wire_count = len(wires)
                        for invalid in [
                            body(protocol, [*values, float("nan")]),
                            {**request, "metadata": b"unrelated opaque value"},
                        ]:
                            with self.assertRaises(InputError) as refused:
                                tf.prepare_request(invalid, protocol=protocol, counter=counter)
                            self.assertEqual(refused.exception.code, "not_json")
                            self.assertEqual(len(wires), wire_count)

                two_results = body("openai_chat", [float("nan")])
                call = two_results["messages"][0]["tool_calls"][0]
                two_results["messages"][0]["tool_calls"].append({**call, "id": "two"})
                two_results["messages"].append({"role": "tool", "tool_call_id": "unlinked",
                                                "content": [{"type": "text", "text": b"other result"}]})
                with self.assertRaises(InputError) as refused:
                    tf.prepare_request(two_results, protocol="openai_chat", counter=counter)
                self.assertEqual(refused.exception.code, "not_json")
            self.assertEqual(len(receipts), 3)
            self.assertFalse(counted)
            self.assertEqual(set(Path(root).rglob("*")), before)

    def test_opaque_slots_span_linked_results_under_one_request_cap(self):
        def body(protocol, scalar, second, third, final_id="three"):
            def parts(kind, values):
                return [{"type": kind, "text": value} for value in (None, *values)]

            if protocol == "openai_responses":
                return {"model": "gpt-4o", "input": [
                    {"type": "function_call", "call_id": "one", "name": "lookup", "arguments": "{}"},
                    {"type": "custom_tool_call", "call_id": "two", "name": "lookup", "input": "grammar"},
                    {"type": "function_call_output", "call_id": "one", "output": scalar},
                    {"type": "custom_tool_call_output", "call_id": "two", "output": parts("input_text", second)},
                    {"type": "function_call", "call_id": "three", "name": "lookup", "arguments": "{}"},
                    {"type": "function_call_output", "call_id": final_id, "output": parts("input_text", third)},
                ]}
            if protocol == "anthropic_messages":
                def assistant(*ids):
                    return {"role": "assistant", "content": [
                        {"type": "tool_use", "id": call_id, "name": "lookup", "input": {}} for call_id in ids
                    ]}

                def result(call_id, content):
                    return {"type": "tool_result", "tool_use_id": call_id, "content": content}

                return {"model": "claude-sonnet-4-6", "max_tokens": 256, "messages": [
                    assistant("one", "two"),
                    {"role": "user", "content": [result("one", scalar), result("two", parts("text", second))]},
                    assistant("three"),
                    {"role": "user", "content": [result(final_id, parts("text", third))]},
                ]}

            def assistant(*ids):
                return {"role": "assistant", "tool_calls": [
                    {"id": call_id, "type": "function", "function": {"name": "lookup", "arguments": "{}"}}
                    for call_id in ids
                ]}

            return {"model": "gpt-4o", "messages": [
                assistant("one", "two"),
                {"role": "tool", "tool_call_id": "one", "content": scalar},
                {"role": "tool", "tool_call_id": "two", "content": parts("text", second)},
                assistant("three"),
                {"role": "tool", "tool_call_id": final_id, "content": parts("text", third)},
            ]}

        prepare_wire = Tokenfold._prepare
        wires, counted = [], []

        def record_wire(client, wire, request, counter):
            wires.append(json.loads(wire))
            return prepare_wire(client, wire, request, counter)

        def counter(action):
            counted.append(action)
            raise AssertionError("opaque request must not be counted")

        with TemporaryDirectory() as root, Tokenfold(store=True, data_dir=root) as tf:
            before = set(Path(root).rglob("*"))
            with patch.object(Tokenfold, "_prepare", record_wire):
                for protocol, first, second, third in [
                    ("openai_chat", [1], [2], [4]),
                    ("anthropic_messages", [1, 0], [1, 1], [3, 0]),
                    ("openai_responses", [2], [3], [5]),
                ]:
                    with self.subTest(protocol=protocol):
                        scalar, a, b = Decimal("19.43"), [b"opaque"] * 7, [float("nan")] * 8
                        request = body(protocol, scalar, a, b)
                        decision = tf.prepare_request(request, protocol=protocol, counter=counter)
                        self.assertIs(decision.output, request)
                        self.assertFalse(decision.changed)
                        self.assertEqual(decision.reason, "not_json")
                        self.assertEqual(decision.receipt["sdk_accounting"]["output"],
                                         {"tokens": None, "basis": "unavailable"})
                        slots = [
                            [*first, None],
                            *[[*second, part] for part in range(1, 8)],
                            *[[*third, part] for part in range(1, 9)],
                        ]
                        self.assertEqual(wires[-1]["opaque_tool_slots"], slots)
                        for slot, value in zip(slots, [scalar, *a, *b]):
                            if protocol == "openai_responses":
                                content = request["input"][slot[0]]["output"]
                            elif protocol == "anthropic_messages":
                                content = request["messages"][slot[0]]["content"][slot[1]]["content"]
                            else:
                                content = request["messages"][slot[0]]["content"]
                            self.assertIs(content if slot[-1] is None else content[slot[-1]]["text"], value)
                        self.assertEqual(json.loads(wires[-1]["request"]), body(protocol, None, [None] * 7, [None] * 8))
                        with self.assertRaises(BudgetError) as hard:
                            tf.prepare_request(request, protocol=protocol, counter=counter,
                                               target_tokens=100, require_target=True)
                        self.assertEqual(hard.exception.code, "unknown")

                        wire_count = len(wires)
                        with self.assertRaises(InputError) as cap:
                            tf.prepare_request(body(protocol, b"opaque", [b"opaque"] * 8, [b"opaque"] * 8),
                                               protocol=protocol, counter=counter)
                        self.assertEqual(cap.exception.code, "not_json")
                        self.assertEqual(len(wires), wire_count)
                        with self.assertRaises(InputError) as broken:
                            tf.prepare_request(body(protocol, b"opaque", [b"opaque"], [b"opaque"], "unlinked"),
                                               protocol=protocol, counter=counter)
                        self.assertEqual(broken.exception.code, "not_json")
            self.assertFalse(counted)
            self.assertEqual(set(Path(root).rglob("*")), before)

    def test_opaque_scalar_tool_text_keeps_the_request_without_count_or_storage(self):
        def chat(text, call_id="one"):
            return {"model": "gpt-4o", "messages": [
                {"role": "assistant", "tool_calls": [{"id": "one", "type": "function",
                    "function": {"name": "lookup", "arguments": "{}"}}]},
                {"role": "tool", "tool_call_id": call_id, "content": text},
            ]}

        def messages(text, call_id="one"):
            return {"model": "claude-sonnet-4-6", "max_tokens": 256, "messages": [
                {"role": "assistant", "content": [{"type": "tool_use", "id": "one", "name": "lookup", "input": {}}]},
                {"role": "user", "content": [{"type": "tool_result", "tool_use_id": call_id, "content": text}]},
            ]}

        def responses(text, call_id=None, *, target=0):
            return {"model": "gpt-4o", "previous_response_id": "history", "input": [
                {"type": "function_call", "call_id": "one", "name": "lookup", "arguments": "{}"},
                {"type": "custom_tool_call", "call_id": "two", "name": "lookup", "input": "grammar"},
                {"type": "function_call_output", "call_id": (call_id or "one") if target == 0 else "one",
                 "output": text if target == 0 else "ordinary"},
                {"type": "custom_tool_call_output", "call_id": (call_id or "two") if target == 1 else "two",
                 "output": text if target == 1 else "ordinary"},
            ]}

        wires, counted = [], []
        prepare_wire = Tokenfold._prepare

        def record_wire(client, wire, request, counter):
            wires.append(json.loads(wire))
            return prepare_wire(client, wire, request, counter)

        def counter(action):
            counted.append(action)
            raise AssertionError("opaque scalar must not be counted")

        cases = [
            ("openai_chat", "opaque_chat_part", [1, None], chat, b"private-scalar"),
            ("anthropic_messages", "opaque_anthropic_part", [1, 0, None], messages, Decimal("14.7029")),
            ("openai_responses", "opaque_responses_part", [2, None], responses, datetime(2042, 3, 19)),
            ("openai_responses", "opaque_responses_part", [3, None],
             lambda value, call_id=None: responses(value, call_id, target=1), b"private-custom-scalar"),
        ]
        with TemporaryDirectory() as root, Tokenfold(store=True, data_dir=root) as tf:
            before = set(Path(root).rglob("*"))
            with patch.object(Tokenfold, "_prepare", record_wire):
                for protocol, marker, slot, body, opaque in cases:
                    with self.subTest(protocol=protocol, slot=slot):
                        request = body(opaque)
                        decision = tf.prepare_request(request, protocol=protocol, counter=counter)
                        self.assertIs(decision.output, request)
                        self.assertFalse(decision.changed)
                        self.assertEqual(decision.reason, "not_json")
                        self.assertEqual(decision.receipt["sdk_accounting"]["output"],
                                         {"tokens": None, "basis": "unavailable"})
                        self.assertEqual(wires[-1][marker], slot)
                        self.assertEqual(json.loads(wires[-1]["request"]), body(None))
                        with self.assertRaises(BudgetError) as required:
                            tf.prepare_request(request, protocol=protocol, counter=counter,
                                               target_tokens=100, require_target=True)
                        self.assertEqual(required.exception.code, "unknown")
                        for invalid in [body(opaque, "missing"), body({"nested": opaque}),
                                        {**request, "metadata": opaque}]:
                            with self.assertRaises(InputError) as refused:
                                tf.prepare_request(invalid, protocol=protocol, counter=counter)
                            self.assertEqual(refused.exception.code, "not_json")
                        ordinary = body(None)
                        kept = tf.prepare_request(ordinary, protocol=protocol, policy={"deadline_ms": 0})
                        self.assertIs(kept.output, ordinary)
                        self.assertNotIn(marker, wires[-1])
            self.assertEqual(counted, [])
            self.assertEqual(set(Path(root).rglob("*")), before)

    def test_format_hints_do_not_treat_business_objects_as_provider_requests(self):
        body = {"messages": [{"role": "tool", "content": '{ "result": [ 1, 2 ] }'}], "id": 1}
        source = json.dumps(body, indent=2)
        self.assertEqual(detect(source), "json_messages")
        with tokenfold.Tokenfold() as tf:
            result = tf.prepare(source, format="json_messages")
            self.assertEqual(result.kind, "json_messages")
            self.assertEqual(json.loads(result.output), body)
            self.assertEqual(tf.prepare(body, format="json_messages").output, result.output)
            self.assertEqual(tf.prepare(source, format="text").output, source)
            with self.assertRaises(InputError) as malformed:
                tf.prepare("{ invalid", format="json_messages")
            self.assertEqual(malformed.exception.code, "not_json")
            with self.assertRaises(InputError):
                tf.prepare(body, format="build_log")
            with self.assertRaises(InputError):
                tf.prepare(source, format="code:private-fixture-name")

    def test_config_maps_the_cli_aliases_to_sdk_format_hints(self):
        with TemporaryDirectory() as root:
            path = Path(root, "tokenfold.toml")
            path.write_text('[compression]\nformat = "command_output"\n', encoding="utf-8")
            with tokenfold.Tokenfold.from_config(path) as tf:
                result = tf.prepare("fixture output")
                self.assertEqual(result.kind, "build_log")
                self.assertEqual(result.receipt["format"], "command_output")
            path.write_text('[compression]\nformat = "git_diff"\n', encoding="utf-8")
            with tokenfold.Tokenfold.from_config(path) as tf:
                diff = tf.prepare("--- before\n+++ after\n@@ -1 +1 @@\n-old\n+new\n")
                self.assertEqual(diff.kind, "diff")
                self.assertEqual(diff.receipt["format"], "git_diff")

    def test_provider_reserve_clamps_native_and_host_budgets(self):
        body = {"model": "gpt-4o", "messages": [{"role": "user", "content": "keep the complete request"}]}
        reserve = {"reserve_output_tokens": 127_999}
        with tokenfold.Tokenfold(policy=reserve) as tf:
            self.assertEqual(tf.prepare("plain text").output, "plain text")
            with self.assertRaises(InputError):
                tf.prepare("plain text", policy={"reserve_output_tokens": 0})
            soft = tf.prepare_request(body, protocol="openai_chat")
            self.assertEqual(soft.budget_status, "unmet")
            self.assertEqual(soft.receipt["budget"]["target_tokens"], 1)
            self.assertIs(soft.output, body)
            with self.assertRaises(BudgetError) as native:
                tf.prepare_request(body, protocol="openai_chat", target_tokens=200, require_target=True)
            self.assertEqual(native.exception.code, "unmet")
            self.assertEqual(native.exception.receipt["budget"]["target_tokens"], 1)

            def count_whole_request(value):
                self.assertEqual(value.scope, "provider_request")
                self.assertEqual(json.loads(value.payload)["messages"], body["messages"])
                return 80, "exact"

            with self.assertRaises(BudgetError) as counted:
                tf.prepare_request(body, protocol="openai_chat", target_tokens=200,
                                   require_target=True, counter=count_whole_request)
            self.assertEqual(counted.exception.code, "unmet")
            self.assertEqual(counted.exception.receipt["sdk_accounting"]["target_tokens"], 1)

            unknown = {**body, "model": "not-in-local-registry"}
            with self.assertRaises(BudgetError) as unverified:
                tf.prepare_request(unknown, protocol="openai_chat", target_tokens=200, require_target=True,
                                   model="gpt-4o", counter=count_whole_request)
            self.assertEqual(unverified.exception.code, "unknown")
            self.assertIsNone(unverified.exception.receipt["sdk_accounting"]["target_tokens"])
            self.assertEqual(unverified.exception.receipt["sdk_accounting"]["output"]["basis"], "exact")

    def test_trusted_reserve_config_can_fit_a_complete_request_without_publishing_on_a_miss(self):
        rows = [{"id": i, "fixture": f"fixture {i} " * 28} for i in range(12)]
        source = json.dumps({"rows": rows}, indent=2)
        body = {"model": "gpt-4o", "messages": [
            {"role": "user", "content": "run fixture"},
            {"role": "assistant", "tool_calls": [{"id": "read", "type": "function",
                                                 "function": {"name": "lookup", "arguments": "{}"}}]},
            {"role": "tool", "tool_call_id": "read", "content": source},
        ]}
        with tokenfold.Tokenfold() as baseline:
            compressed = baseline.prepare_request(body, protocol="openai_chat")
            self.assertTrue(compressed.changed)
            self.assertLess(compressed.tokens_after, compressed.tokens_before)
        with TemporaryDirectory() as root:
            config = Path(root, "tokenfold.toml")
            config.write_text(f"[policy]\nreserve_output_tokens = {128_000 - compressed.tokens_after}\n",
                              encoding="utf-8")
            with tokenfold.Tokenfold.from_config(config, store=True, data_dir=root) as tf:
                fit = tf.prepare_request(body, protocol="openai_chat",
                                         target_tokens=compressed.tokens_before, require_target=True)
                self.assertEqual((fit.output, fit.budget_status), (compressed.output, "met"))
                self.assertEqual(fit.receipt["budget"]["target_tokens"], compressed.tokens_after)
                reversible = {**body, "tools": [tf.retrieve_tool("openai_chat")]}
                tight = {"reserve_output_tokens": 127_999}
                with self.assertRaises(BudgetError) as failed:
                    tf.prepare_request(reversible, protocol="openai_chat", fidelity="reversible",
                                       target_tokens=10_000, require_target=True,
                                       policy=tight)
                self.assertEqual(failed.exception.code, "unmet")
                self.assertEqual(failed.exception.receipt["budget"]["target_tokens"], 1)
                self.assertFalse(list(Path(root).rglob("*.bin")))
                soft = tf.prepare_request(reversible, protocol="openai_chat",
                                          fidelity="reversible", policy=tight)
                self.assertEqual(soft.budget_status, "unmet")
                self.assertIn("$tf_ref", soft.output["messages"][-1]["content"])
                self.assertTrue(list(Path(root).rglob("*.bin")))

    def test_role_policy_only_changes_opted_in_request_parts(self):
        source = json.dumps({"items": [{"id": i, "status": "ready"} for i in range(12)]}, indent=2)
        roles = ["system", "user", "assistant", "user"]
        body = {"model": "gpt-4o", "messages": [{"role": role, "content": source} for role in roles]}
        with tokenfold.Tokenfold(policy={"compress_system": True, "compress_user_messages": True}) as tf:
            self.assertEqual(tf.prepare(source).kind, "json")
            with self.assertRaises(InputError) as bad:
                tf.prepare(source, policy={"compress_system": False})
            self.assertEqual(bad.exception.code, "bad_option")
            result = tf.prepare_request(body, protocol="openai_chat",
                                        policy={"frozen_prefix_messages": 1})
            self.assertTrue(result.changed, result.reason)
            messages = result.output["messages"]
            self.assertEqual([m["role"] for m in messages], roles)
            self.assertEqual([m["content"] != source for m in messages], [False, True, False, False])
            self.assertEqual(json.loads(messages[1]["content"]), json.loads(source))
            self.assertEqual(body["messages"][1]["content"], source)
            guarded = tf.prepare_request(body, protocol="openai_chat",
                                         policy={"min_unit_tokens": 100_000})
            self.assertIs(guarded.output, body)

    def test_config_reads_size_thresholds_and_trusted_role_defaults(self):
        source = '{ "items" : [ 1, 2, 3, 4, 5 ] }'
        with TemporaryDirectory() as root:
            config = Path(root, "tokenfold.toml")
            config.write_text("[policy]\nmin_unit_tokens = 100000\ncompress_system = true\n",
                              encoding="utf-8")
            with tokenfold.Tokenfold.from_config(config) as tf:
                self.assertEqual(tf.prepare(source, format="json").output, source)
                body = {"model": "gpt-4o", "messages": [
                    {"role": "system", "content": source},
                    {"role": "user", "content": source},
                ]}
                outcome = tf.prepare_request(body, protocol="openai_chat",
                                             policy={"min_unit_tokens": 0})
                messages = outcome.output["messages"]
                self.assertNotEqual(messages[0]["content"], source)
                self.assertEqual(json.loads(messages[0]["content"]), json.loads(source))
                self.assertEqual(messages[1]["content"], source)

    def test_size_thresholds_block_pruning_without_disabling_lossless_minification(self):
        rows = [{"id": i, "detail": f"fixture row {i} " * 36} for i in range(20)]
        source = json.dumps({"rows": rows}, indent=2)
        with tokenfold.Tokenfold(fidelity="lossy", allow_unrecoverable=True,
                                policy={"keep_ratio": 0.2}) as tf:
            pruned = tf.prepare(source)
            self.assertLess(len(json.loads(pruned.output)["rows"]), len(rows))
            for gate in ({"min_lossy_tokens": 100_000}, {"min_items": len(rows) + 1}):
                with self.subTest(gate=gate):
                    kept = tf.prepare(source, policy=gate)
                    self.assertTrue(kept.changed)
                    self.assertEqual(json.loads(kept.output)["rows"], rows)

    def test_from_config_is_opt_in_and_keeps_compressor_restrictions(self):
        source = '{ "items" : [ 1, 2, 3, 4, 5 ] }'
        with TemporaryDirectory() as root:
            config = Path(root, "tokenfold.toml")
            config.write_text('[compression]\ntarget_tokens = 1\nformat = "text"\n'
                              'compressors = []\n[retrieval]\nstore_originals = true\n',
                              encoding="utf-8")
            broken = Path(root, "private-fixture-name.toml")
            broken.write_text("private-example-value = [", encoding="utf-8")
            env = {key: value for key, value in os.environ.items() if not key.startswith("TOKENFOLD_")}
            env["TOKENFOLD_CONFIG"] = str(broken)
            with patch.dict(os.environ, env, clear=True):
                with tokenfold.Tokenfold() as default:
                    self.assertTrue(default.prepare(source, format="json").changed)
                with self.assertRaises(InputError) as bad:
                    tokenfold.Tokenfold.from_config()
                self.assertEqual(bad.exception.code, "bad_option")
                self.assertNotIn("private-", str(bad.exception))
                with tokenfold.Tokenfold.from_config(config) as tf:
                    self.assertEqual(tf.prepare(source).kind, "text")
                    with self.assertRaises(BudgetError):
                        tf.prepare(source, require_target=True, model="gpt-4o")
                    d = tf.prepare(source, format="json", disable=[], compressors=["json_minify"],
                                   target_tokens=100, require_target=True, model="gpt-4o")
                    self.assertEqual(d.output, source)
                with self.assertRaises(UnavailableError):
                    tokenfold.Tokenfold.from_config(config, fidelity="reversible")

    def test_three_turn_cache_replay_across_clients_workers_and_restart(self):
        def append(body, label, turn, targeted):
            key = f"{label}-{turn}"
            data = {"rows": [{"id": i, "detail": f"{key} fixture detail " * 32}
                             for i in range(18)]} if targeted else {"rows": [key, 2, 3, 4, 5]}
            return {**body, "messages": [*body["messages"],
                {"role": "assistant", "tool_calls": [{"id": key, "type": "function",
                    "function": {"name": "lookup", "arguments": "{}"}}]},
                {"role": "tool", "tool_call_id": key, "content": json.dumps(data)}]}

        def conversation(label, targeted, clients):
            history = {"model": "gpt-4o", "messages": [{"role": "user", "content": label}]}
            if targeted:
                history["tools"] = [clients[0].retrieve_tool("openai_chat")]
            originals = history
            for turn in range(3):
                client = clients[turn % 2]
                request = append(history, label, turn, targeted)
                if not targeted:
                    originals = append(originals, label, turn, targeted)
                result = client.prepare_request(request, protocol="openai_chat")
                self.assertTrue(result.changed, result.reason)
                self.assertEqual(json.dumps(result.output["messages"][:-2]), json.dumps(history["messages"]))
                self.assertNotEqual(result.output["messages"][-1]["content"], request["messages"][-1]["content"])
                if targeted:
                    self.assertIn("$tf_ref", result.output["messages"][-1]["content"])
                fixed = client.prepare_request(result.output, protocol="openai_chat")
                self.assertFalse(fixed.changed)
                self.assertIs(fixed.output, result.output)
                history = result.output
            return [request, history] if targeted else [originals, history]

        code = """
import json, sys
from tokenfold._sdk import Tokenfold
for config, cases in json.load(sys.stdin):
    with Tokenfold(**config) as client:
        for request, expected in cases:
            d = client.prepare_request(request, protocol="openai_chat")
            assert d.changed
            assert json.dumps(d.output) == json.dumps(expected)
            fixed = client.prepare_request(d.output, protocol="openai_chat")
            assert not fixed.changed and fixed.output is d.output
"""
        with TemporaryDirectory() as directory:
            checks = []
            for targeted in (False, True):
                config = {"store": True, "data_dir": directory, "fidelity": "reversible",
                          "target_tokens": 1} if targeted else {}
                with Tokenfold(**config) as left, Tokenfold(**config) as right, ThreadPoolExecutor(2) as pool:
                    first = pool.submit(conversation, "left", targeted, (left, right))
                    second = pool.submit(conversation, "right", targeted, (right, left))
                    checks.append([config, [first.result(), second.result()]])
            subprocess.run([sys.executable, "-B", "-c", code], input=json.dumps(checks), text=True,
                           env={**os.environ, "TOKENFOLD_SDK_OFF": "0"}, check=True)

    def test_staged_root_has_one_stateless_default_in_a_fresh_process(self):
        code = """
from concurrent.futures import ThreadPoolExecutor
from tokenfold._sdk import prepare, restore, stats
with ThreadPoolExecutor(max_workers=2) as pool:
    assert [d.output for d in pool.map(prepare, ["first", "second"])] == ["first", "second"]
assert restore("ordinary text") == "ordinary text"
assert stats().calls == 2
assert stats().retrieval == {"hit": 0, "miss": 0, "expired": 0}
"""
        with TemporaryDirectory() as directory:
            base = Path(directory)
            env = {**os.environ, "TOKENFOLD_DATA_DIR": str(base / "data"),
                   "TOKENFOLD_CONFIG_DIR": str(base / "config"), "TOKENFOLD_SDK_OFF": "0"}
            subprocess.run([sys.executable, "-B", "-c", code], cwd=base, env=env, check=True)
            self.assertEqual(list(base.iterdir()), [])

    def test_irreversible_pruning_requires_consent_and_does_not_write_originals(self):
        rows = [{"id": i, "note": "fixture detail, " * 45} for i in range(20)]
        data = {"rows": rows}
        args = {"fidelity": "lossy", "policy": {"keep_ratio": 0.2}}
        with self.assertRaisesRegex(InputError, "invalid"):
            prepare(data, **args)
        with self.assertRaises(InputError):
            Tokenfold(allow_unrecoverable=True)
        args["allow_unrecoverable"] = True
        stateless = prepare(data, **args)
        kept = json.loads(stateless.output)["rows"]
        self.assertTrue(0 < len(kept) < len(rows))
        self.assertTrue(all(row in rows for row in kept))
        self.assertNotIn("$tf_ref", stateless.output)
        self.assertEqual(stateless.receipt["fidelity"], "lossy")
        self.assertFalse(stateless.receipt["quality"]["gate_passed"])
        with TemporaryDirectory() as path, Tokenfold(store=True, data_dir=path, **args) as tf:
            self.assertEqual(tf.prepare(data).output, stateless.output)
            with self.assertRaises(InputError):
                tf.prepare(data, allow_unrecoverable=False)
            observed = tf.prepare(data, mode="observe")
            self.assertEqual(json.loads(observed.output), data)
            self.assertGreater(observed.would_save, 0)
            with self.assertRaises(BudgetError):
                tf.prepare(data, target_tokens=1, require_target=True)
            self.assertFalse(list(Path(path).rglob("*.bin")))

    def test_named_estimator_does_not_certify_a_different_provider_model(self):
        text = "中文测试こんにちは👋🏽"
        with Tokenfold(model="claude-sonnet-4-6") as tf:
            estimated = tf.prepare(text)
            self.assertFalse(estimated.exact)
            self.assertEqual(estimated.tokens_after, 7)
            with self.assertRaises(BudgetError) as unknown:
                tf.prepare(text, target_tokens=9, require_target=True)
            self.assertEqual(unknown.exception.code, "unknown")
            self.assertFalse(unknown.exception.receipt["estimator"]["is_exact"])
            exact = tf.prepare(text, model="gpt-4o", target_tokens=9, require_target=True)
            self.assertEqual((exact.exact, exact.tokens_after, exact.budget_status), (True, 7, "met"))
            self.assertNotEqual(exact.receipt["feature_digest"], estimated.receipt["feature_digest"])
            body = {"model": "gpt-4o", "messages": []}
            mismatch = tf.prepare_request(body, protocol="openai_chat")
            self.assertIs(mismatch.output, body)
            self.assertFalse(mismatch.exact)
            self.assertTrue(tf.prepare_request(body, protocol="openai_chat", model=None).exact)
            with self.assertRaises(InputError) as invalid:
                tf.prepare(text, model="unregistered-local-model")
            self.assertEqual(invalid.exception.code, "bad_option")
            self.assertNotIn("unregistered-local-model", str(invalid.exception))

    def test_named_alternate_encoder_uses_trusted_registry_in_fresh_process(self):
        config = Path(__file__).resolve().parents[1] / "tests/fixtures/sdk-prepare/named-models"
        code = r'''
from tokenfold._sdk import BudgetError, Tokenfold
from tokenfold.lowlevel import count
text = "\u4e2d\u6587\u6d4b\u8bd5\u3053\u3093\u306b\u3061\u306f\U0001f44b\U0001f3fd"
with Tokenfold(model="test-local-cl100k") as tf:
    assert count(text, encoding="o200k_base").tokens == 7
    cold = tf.prepare(text, format="text", policy={"deadline_ms": 1})
    assert (cold.output, cold.reason, cold.tokens_after, cold.exact) == (text, "deadline", None, False)
    assert count(text, encoding="cl100k_base").tokens == 10
    warm = tf.prepare(text, format="text", policy={"deadline_ms": 2000})
    assert (warm.tokens_after, warm.receipt["estimator"]["model"], warm.exact) == (10, "cl100k_base", True)
    try:
        tf.prepare(text, format="text", target_tokens=8, require_target=True)
    except BudgetError as error:
        assert error.code == "unmet" and error.receipt["estimator"]["model"] == "cl100k_base"
    else:
        raise AssertionError("wrong encoder admitted the hard target")
    default = tf.prepare(text, format="text", model=None, target_tokens=8, require_target=True)
    assert (default.tokens_after, default.budget_status) == (7, "met")
    body = {"model": "gpt-4o", "messages": [{"role": "user", "content": text}]}
    estimated = tf.prepare_request(body, protocol="openai_chat", mode="passthrough")
    assert estimated.output is body and not estimated.exact
    assert estimated.receipt["estimator"]["model"] == "cl100k_base"
    aligned = tf.prepare_request({**body, "model": "test-local-cl100k"}, protocol="openai_chat")
    assert aligned.exact and aligned.receipt["estimator"]["model"] == "cl100k_base"
'''
        completed = subprocess.run([sys.executable, "-c", code], capture_output=True, timeout=20,
            env={**os.environ, "TOKENFOLD_CONFIG_DIR": str(config), "TOKENFOLD_SDK_OFF": "0"})
        self.assertEqual(completed.returncode, 0, completed.stderr.decode(errors="replace"))

    def test_html_extraction_restores_omitted_markup_and_line_endings(self):
        links = "".join(f"navigation link {i:03}\r\n" for i in range(180))
        page = f"<!doctype html><html><body><nav>{links}</nav><main><p>Visible text</p></main></body></html>"
        options = {"compressors": ["html_extract"], "fidelity": "reversible", "policy": {"keep_ratio": 0.3}}
        with TemporaryDirectory() as path, Tokenfold(store=True, data_dir=path) as tf:
            self.assertEqual(tf.prepare(page, preserve_patterns=["037"], **options).output, page)
            result = tf.prepare(page, **options)
            self.assertTrue(result.changed)
            self.assertIn("Visible text", result.output)
            self.assertNotIn("navigation link", result.output)
            self.assertEqual(tf.restore(result.output), page)

    def test_preserve_patterns_protect_the_entire_array_before_store_publication(self):
        rows = [{"id": i, "note": "fixture detail, " * 55} for i in range(14)]
        rows[9]["note"] += "\ninline-only-tag"
        other = [{"id": i, "note": "independent detail, " * 55} for i in range(14)]
        data = {"guarded": rows, "other": other}
        options = {"fidelity": "reversible", "policy": {"keep_ratio": 0.12}}
        pattern = "(?m)^inline-only-tag$"
        with TemporaryDirectory() as path, Tokenfold(store=True, data_dir=path) as tf:
            options["preserve_patterns"] = [pattern]
            no_pruning = tf.prepare(data, fidelity="reversible", preserve_patterns=[pattern])
            self.assertEqual(json.loads(no_pruning.output), data)
            self.assertFalse(list(Path(path).rglob("*.bin")))
            kept = tf.prepare(data, **options)
            rendered = json.loads(kept.output)
            self.assertEqual(rendered["guarded"], rows)
            self.assertTrue(any("$tf_ref" in row for row in rendered["other"]))
            self.assertEqual(json.loads(tf.restore(kept.output)), data)
            self.assertTrue(any(w["code"] == "safety_downgrade" and "protected row" in w["message"]
                                for w in kept.receipt["warnings"]))
            self.assertNotIn(pattern, json.dumps(kept.receipt))
            files = [json.loads(p.read_bytes()) for p in Path(path).rglob("*.bin")]
            self.assertTrue(files and all(row in other for row in files))

            blocked = tf.prepare({"guarded": rows}, representation="folded", **options)
            self.assertEqual(json.loads(blocked.output), {"guarded": rows})
            self.assertTrue(blocked.receipt["warnings"])
            control = tf.prepare(data, **{**options, "preserve_patterns": []})
            self.assertIn("$tf_ref", json.loads(control.output)["guarded"][9])

        with self.assertRaises(InputError) as invalid:
            prepare("text", preserve_patterns=["[fixture-private"])
        self.assertEqual(invalid.exception.code, "bad_option")
        self.assertNotIn("fixture-private", str(invalid.exception))

    def test_prepare_query_prioritizes_relevant_rows_without_losing_originals(self):
        rows = [{"id": i, "note": "ordinary fixture content, " * 32} for i in range(24)]
        rows[8]["note"] += "\nORCHARD"
        rows[15]["note"] += "\nHARBOR"
        with TemporaryDirectory() as path, Tokenfold(store=True, data_dir=path, query="orchard, nonce341") as tf:
            outputs, digests = [], []
            for options, index in (({}, 8), ({"query": "harbor"}, 15)):
                decision = tf.prepare(rows, fidelity="reversible", policy={"keep_ratio": 0.22}, **options)
                self.assertTrue(decision.changed)
                self.assertEqual(json.loads(decision.output)[index], rows[index])
                self.assertEqual(json.loads(tf.restore(decision.output, query=None)), rows)
                self.assertNotIn("nonce341", json.dumps(decision.receipt))
                outputs.append(decision.output)
                digests.append(decision.receipt["feature_digest"])
            self.assertNotEqual(*outputs)
            self.assertEqual(*digests)

    def test_query_default_applies_to_data_and_restore_but_not_provider_preparation(self):
        with Tokenfold(query="orchard") as tf:
            self.assertEqual(tf.prepare("plain text").output, "plain text")
            self.assertEqual(tf.restore("The ORCHARD is here"), "The ORCHARD is here")
            with self.assertRaises(_sdk.MissingError):
                tf.restore("Dock only")
            self.assertEqual(tf.restore("Dock only", query="dock"), "Dock only")
            self.assertEqual(tf.restore("Dock only", query=None), "Dock only")
            body = {"model": "gpt-4o", "messages": []}
            self.assertIs(tf.prepare_request(body, protocol="openai_chat").output, body)
            with self.assertRaises(InputError) as denied:
                tf.prepare_request(body, protocol="openai_chat", query="not applicable")
            self.assertEqual(denied.exception.code, "bad_option")
            with self.assertRaises(InputError) as wrapped:
                tf.wrap(object(), query="not applicable")
            self.assertEqual(wrapped.exception.code, "bad_option")
        with self.assertRaises(InputError):
            prepare("text", query="?!")

    def test_custom_counter_drives_standalone_and_full_request_decisions(self):
        seen = []

        def count(action):
            seen.append((action.scope, action.purpose, action.payload))
            return (12 if action.purpose == "original" else 4, "exact")

        count.id = "fixture-counter"
        text = '{ "items" : [ 1, 2, 3 ] }'
        body = {"model": "gpt-4o", "messages": [
            {"role": "assistant", "tool_calls": [{"id": "call-1", "type": "function",
                                                   "function": {"name": "lookup", "arguments": "{}"}}]},
            {"role": "tool", "tool_call_id": "call-1", "content": text},
        ]}
        with Tokenfold(counter=count, target_tokens=5, require_target=True) as tf:
            a = tf.prepare(text)
            b = tf.prepare_request(body, protocol="openai_chat")
            self.assertEqual(a.output, '{"items":[1,2,3]}')
            self.assertEqual(b.output["messages"][1]["content"], a.output)
            self.assertIs(b.output["messages"][0], body["messages"][0])
            self.assertEqual([(scope, purpose) for scope, purpose, _ in seen], [
                ("rendered_text", "original"), ("rendered_text", "candidate"),
                ("provider_request", "original"), ("provider_request", "candidate"),
            ])
            self.assertEqual(json.loads(seen[2][2]), body)
            self.assertEqual(json.loads(seen[3][2]), b.output)
            for result in (a, b):
                self.assertEqual((result.tokens_before, result.tokens_after, result.saved, result.budget_status),
                                 (12, 4, 8, "met"))
                self.assertEqual(result.receipt["sdk_accounting"]["counter_id"], "fixture-counter")
            tf.prepare("ignored", counter=None, target_tokens=100)
            self.assertEqual(len(seen), 4)

    def test_custom_counter_failure_and_estimates_never_satisfy_a_hard_target(self):
        def fails(_):
            raise ValueError("private hook exception")

        with Tokenfold() as tf:
            for counter in (fails, lambda _: (1, "estimated"), lambda _: (True, "exact")):
                with self.subTest(counter=counter):
                    with self.assertRaises(BudgetError) as failure:
                        tf.prepare("plain text", target_tokens=1, require_target=True, counter=counter)
                    self.assertEqual(failure.exception.code, "unknown")
                    self.assertNotIn("private hook exception", str(failure.exception))
                    self.assertIsNotNone(failure.exception.receipt)
            self.assertEqual(tf.stats().hook_errors, 2)
            with self.assertRaises(InputError):
                tf.wrap(object(), counter=fails)

    def test_distinguishes_text_data_and_explicit_requests(self):
        self.assertIs(tokenfold.prepare, prepare)
        source = '{ "rows" : [ 1, 2 ] }'
        self.assertEqual(prepare(source, mode="passthrough").output, source)
        data = {"messages": [{"role": "tool", "content": source}], "model": "business"}
        self.assertEqual(json.loads(prepare(data).output), data)

        metadata = {"kept": [True]}
        user = {"role": "user", "content": "keep  me"}
        assistant = {"role": "assistant", "content": None, "tool_calls": [
            {"id": "call-1", "type": "function", "function": {"name": "lookup", "arguments": "{}"}}]}
        tool = {"role": "tool", "tool_call_id": "call-1", "content": source}
        request = {"messages": [user, assistant, tool], "model": "gpt-4o", "metadata": metadata}
        with Tokenfold(mode="observe", format="text") as tf:
            observed = tf.prepare_request(request, protocol="openai_chat")
            self.assertIs(observed.output, request)
            application = tf.prepare_request(request, protocol="openai_chat", mode="optimize")
            self.assertTrue(application.changed)
            self.assertEqual(application.output["messages"][2]["content"], '{"rows":[1,2]}')
            self.assertIs(application.output["messages"][0], user)
            self.assertIs(application.output["messages"][1], assistant)
            self.assertIs(application.output["metadata"], metadata)
            self.assertEqual(tool["content"], source)
            self.assertEqual(application.receipt["schema_version"], "2.2")
            self.assertEqual(tf.stats().calls, 2)
        with self.assertRaises(UnavailableError) as refused:
            tf.prepare("closed")
        self.assertEqual(refused.exception.code, "closed")

    def test_refuses_non_json_and_preserves_native_error_codes(self):
        for invalid in [float("nan"), float("inf"), 2**53, set(), "\ud800"]:
            with self.subTest(type=type(invalid)), self.assertRaises(InputError) as refused:
                prepare({"invalid": invalid})
            self.assertEqual(refused.exception.code, "not_json")
            self.assertFalse(refused.exception.retryable)
        with self.assertRaises(InputError) as refused:
            prepare("x", require_target=True)
        self.assertEqual(refused.exception.code, "bad_option")
        with self.assertRaises(UnavailableError) as refused:
            Tokenfold(fidelity="reversible")
        self.assertEqual(refused.exception.code, "needs_store")

    def test_typed_json_uses_the_shared_number_baseline_and_restores_text_digits(self):
        path = Path(__file__).resolve().parents[1] / "tests/fixtures/sdk-fit/numbers.json"
        fixture = json.loads(path.read_bytes())
        expected = fixture["canonical_json"]
        expected_tokens = _sdk.prepare(expected, mode="passthrough").tokens_before
        self.assertIsNotNone(expected_tokens)
        for value in fixture["equivalent_inputs"]:
            for mode in ("optimize", "observe", "passthrough"):
                with self.subTest(value=value, mode=mode):
                    decision = prepare(value, mode=mode)
                    self.assertEqual((decision.output, decision.tokens_before), (expected, expected_tokens))
                    self.assertEqual(json.loads(_sdk.restore(decision.output)), value)
        digits = ["100000000000000001", "100000000000000002", "18446744073709551615", "-9223372036854775808"]
        source = "[" + ",".join(
            f'{{"long_record_identifier":{n},"long_record_current_state":"ready"}}' for n in digits
        ) + "]"
        self.assertEqual(_sdk.restore(prepare(source, representation="json").output), source)
        folded = prepare(source, representation="folded")
        self.assertTrue(folded.changed)
        self.assertEqual(_sdk.restore(folded.output), source)

    def test_strict_json_admission_does_not_call_host_type_hooks(self):
        seen = []

        class ClassProperty:
            @property
            def __class__(self):
                seen.append("instance class")
                return int

        class EqualityMeta(type):
            def __eq__(self, other):
                seen.append("class comparison")
                return NotImplemented

        class TypedValue(metaclass=EqualityMeta):
            pass

        with Tokenfold() as tf:
            for name, value in [("descriptor", ClassProperty()), ("metaclass", TypedValue())]:
                with self.subTest(name=name):
                    seen.clear()
                    with self.assertRaises(InputError) as standalone:
                        tf.prepare({"private field": value})
                    self.assertEqual(standalone.exception.code, "not_json")
                    self.assertIn("$[member 0]", str(standalone.exception))
                    self.assertNotIn("private field", str(standalone.exception))
                    self.assertEqual(seen, [])
                    with self.assertRaises(InputError) as request:
                        tf.prepare_request({"model": value, "messages": []}, protocol="openai_chat")
                    self.assertEqual(request.exception.code, "not_json")
                    self.assertEqual(seen, [])

    def test_typed_json_error_reports_a_position_without_user_keys_or_values(self):
        for bad, label in [(float("nan"), "non-finite number"), (float("inf"), "non-finite number"),
                           (2**53, "unsafe integer"), (10**500, "unsafe integer"),
                           ("\ud800", "invalid Unicode string"), (b"private value", "unsupported object")]:
            with self.subTest(label=label), self.assertRaises(InputError) as refused:
                prepare({"good": 0, "private key": [False, bad]})
            self.assertEqual(refused.exception.code, "not_json")
            message = str(refused.exception)
            self.assertIn(label, message)
            self.assertIn("$[member 1][1]", message)
            self.assertNotIn("private", message)

    def test_raw_out_of_range_integers_keep_the_original_representation(self):
        for number in ["18446744073709551616", "-9223372036854775809", "9" * 400]:
            source = f'{{ "value" : {number}, "valid" : [ 1, 2 ] }}'
            for representation in ("json", "folded"):
                d = prepare(source, representation=representation)
                self.assertEqual((d.output, d.changed, d.reason), (source, False, "unsafe_number"))
                self.assertEqual(d.receipt["bypass"]["reason"], "unsafe_number")

    def test_receipt_hook_observes_success_and_refusal_without_mutating_them(self):
        seen = []

        def hook(receipt):
            seen.append(receipt)
            receipt["estimator"]["backend"] = "should not write"

        with Tokenfold(on_receipt=hook) as tf:
            d = tf.prepare("hello", mode="passthrough")
            self.assertEqual(d.output, "hello")
            self.assertEqual(d.receipt["request_id"], seen[0]["request_id"])
            self.assertTrue(d.receipt["request_id"])
            self.assertNotEqual(d.receipt["estimator"]["backend"], "should not write")
            with self.assertRaises(BudgetError) as refused:
                tf.prepare("keep lots of tokens " * 20, target_tokens=1, require_target=True)
            self.assertEqual(refused.exception.receipt["request_id"], seen[1]["request_id"])
            self.assertNotEqual(seen[0]["request_id"], seen[1]["request_id"])
            tf.prepare("suppressed", on_receipt=None)
            self.assertEqual(len(seen), 2)
            self.assertEqual(tf.stats().hook_errors, 2)
        with self.assertRaises(InputError) as invalid:
            prepare("x", on_receipt=42)
        self.assertEqual(invalid.exception.code, "bad_option")

    def test_request_receipt_hook_can_override_the_client_default(self):
        original = {"model": "gpt-4o", "messages": []}
        defaults, calls = [], []
        with Tokenfold(on_receipt=defaults.append) as tf:
            d = tf.prepare_request(original, protocol="openai_chat", on_receipt=calls.append)
            self.assertIs(d.output, original)
            self.assertEqual(defaults, [])
            self.assertEqual([item["request_id"] for item in calls], [d.receipt["request_id"]])
            self.assertTrue(d.receipt["request_id"])

    def test_read_switch_on_every_call(self):
        with Tokenfold() as tf, patch.dict("os.environ", {"TOKENFOLD_SDK_OFF": "1"}):
            source = '{ "rows" : [ 1, 2 ] }'
            decision = tf.prepare(source)
            self.assertEqual((decision.output, decision.reason), (source, "env_off"))

    def test_decision_display_and_required_budget_do_not_publish_content(self):
        source = "private fixture words " * 30
        with Tokenfold() as tf:
            d = tf.prepare(source, mode="passthrough")
            self.assertIn("local tokens", str(d))
            self.assertIn("passthrough", str(d))
            self.assertNotIn("private fixture", str(d))
            self.assertNotIn("private fixture", repr(d))
            with self.assertRaises(BudgetError) as refused:
                tf.prepare(source, target_tokens=1, require_target=True)
            self.assertEqual(refused.exception.code, "unmet")
            self.assertIsNotNone(refused.exception.receipt)
            self.assertFalse(hasattr(refused.exception, "output"))

    def test_retrieval_is_opt_in_and_counts_parallel_lookup_outcomes(self):
        self.assertEqual(_sdk.restore("plain text"), "plain text")
        rows = [{"id": str(2**64 - 1 - i), "detail": "original record " * 42} for i in range(20)]
        source = json.dumps({"rows": rows}, separators=(",", ":"))
        with TemporaryDirectory() as directory, Tokenfold(
            store=True, namespace="facade", data_dir=directory, fidelity="reversible",
            policy={"keep_ratio": 0.4},
        ) as tf:
            tool = tf.retrieve_tool("openai_chat")
            self.assertEqual(tool["function"]["name"], _sdk.RETRIEVE_TOOL_NAME)
            assistant = {"role": "assistant", "tool_calls": [
                {"id": "call-1", "type": "function", "function": {"name": "lookup", "arguments": "{}"}}]}
            request = {"model": "gpt-4o", "messages": [
                assistant, {"role": "tool", "tool_call_id": "call-1", "content": source},
            ], "tools": [tool]}
            result = tf.prepare_request(request, protocol="openai_chat")
            self.assertIs(result.output["tools"], request["tools"])
            marked = json.loads(result.output["messages"][1]["content"])["rows"]
            index, row = next((i, row) for i, row in enumerate(marked) if "$tf_ref" in row)
            reference = json.dumps(row["$tf_ref"])
            self.assertEqual(json.loads(tf.restore(reference, query="record")), rows[index])
            with self.assertRaises(_sdk.MissingError) as refused:
                tf.restore(reference, query="nonmatching")
            self.assertEqual(refused.exception.code, "not_found")
            self.assertEqual(tf.stats().retrieval, {"hit": 1, "miss": 1, "expired": 0})

            expired = next(item["$tf_ref"] for item in marked[index + 1:] if "$tf_ref" in item)
            # Age one real SDK entry in this disposable store; no clock sleeps or production hooks.
            metadata = Path(directory, "retrieve", "facade", f'{expired["hash"]}.meta.json')
            entry = json.loads(metadata.read_text(encoding="utf-8"))
            self.assertGreater(entry["ttl_seconds"], 0)
            entry["stored_at_unix"] = 1
            metadata.write_text(json.dumps(entry), encoding="utf-8")
            expired_ref = json.dumps(expired)
            absent_ref = json.dumps({**expired, "hash": "0" * 64})

            def lookup(text):
                try:
                    return json.loads(tf.restore(text, query="record"))
                except _sdk.MissingError as error:
                    return error.code

            with ThreadPoolExecutor(max_workers=2) as pool:
                outcomes = list(pool.map(lookup, [reference, absent_ref, expired_ref] * 4))
            self.assertEqual(outcomes, [rows[index], "not_found", "expired"] * 4)
            self.assertEqual(tf.stats().retrieval, {"hit": 5, "miss": 5, "expired": 4})
            self.assertEqual(tf.stats().calls, 1)

            with Tokenfold(store=True, namespace="other", data_dir=directory) as other:
                for text in (reference, absent_ref, expired_ref):
                    with self.assertRaises(_sdk.RefusedError) as denied:
                        other.restore(text)
                    self.assertEqual(denied.exception.code, "namespace_denied")
                self.assertEqual(other.stats().retrieval, {"hit": 0, "miss": 0, "expired": 0})
            tf.close()
            with self.assertRaises(UnavailableError) as closed:
                tf.restore(reference)
            self.assertEqual(closed.exception.code, "closed")
            self.assertEqual(tf.stats().retrieval, {"hit": 5, "miss": 5, "expired": 4})
        with self.assertRaises(InputError) as refused:
            _sdk.retrieve_tool("unrecognized")
        self.assertEqual(refused.exception.code, "bad_option")
