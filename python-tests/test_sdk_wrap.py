import asyncio
import json
import logging
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from tempfile import TemporaryDirectory
from threading import get_ident
from types import SimpleNamespace
import unittest
from unittest.mock import patch

from tokenfold import _native
from tokenfold._provider_wrap import _InlineCap, _Projection, _apply
from tokenfold._sdk import InputError, Tokenfold, UnavailableError


ORIGINAL = '{ "rows" : [ 1, 2, 3, 4, 5 ] }'
PATCHED = '{"rows":[1,2,3,4,5]}'


def chat_args(text=ORIGINAL):
    return {"model": "gpt-4o", "messages": [
        {"role": "user", "content": object(), "cache_control": object()},
        {"role": "assistant", "content": object(), "tool_calls": [{"id": "one", "type": "function",
            "function": {"name": "lookup", "arguments": object()}}]},
        {"role": "tool", "tool_call_id": "one", "content": text},
    ], "extra_headers": object()}


class SyncChat:
    def __init__(self, sent=None):
        self.sent = [] if sent is None else sent
        self.chat = SimpleNamespace(completions=SimpleNamespace(create=self.send))

    def copy(self):
        return type(self)(self.sent)

    def send(self, **kwargs):
        self.sent.append(kwargs)
        return kwargs


class AsyncChat(SyncChat):
    async def send(self, **kwargs):
        return super().send(**kwargs)


class SyncResponses(SyncChat):
    def __init__(self, sent=None):
        super().__init__(sent)
        self.responses = SimpleNamespace(create=self.send)


class TestWrapperShapes(unittest.TestCase):
    def test_unwrapped_helpers_keep_their_log_category_separate_from_sdk_skips(self):
        class ChatWithEmbeddings(SyncChat):
            def __init__(self, sent=None):
                super().__init__(sent)
                self.embeddings = SimpleNamespace(create=self.send)

        with Tokenfold() as tf, patch.dict("os.environ", {"TOKENFOLD_SDK_OFF": "1"}):
            wrapped = tf.wrap(ChatWithEmbeddings())
            with self.assertLogs("tokenfold._sdk", "DEBUG") as helpers:
                for _ in range(2):
                    wrapped.embeddings.create(input="private helper input")
            with self.assertLogs("tokenfold", "DEBUG") as skips:
                wrapped.chat.completions.create(**chat_args())
            self.assertEqual(tf.stats().unwrapped_calls, 2)
        self.assertEqual(helpers.output, ["DEBUG:tokenfold._sdk:Passing through provider helper embeddings.create"])
        self.assertEqual(skips.output, ["DEBUG:tokenfold:SDK preparation skipped: env_off"])

    def test_throwing_diagnostic_handler_does_not_prevent_wrapped_send(self):
        class BrokenHandler(logging.Handler):
            def emit(self, record):
                seen.append(record.getMessage())
                raise RuntimeError("private logger failure")

        logger = logging.getLogger("tokenfold")
        self.addCleanup(logger.setLevel, logger.level)
        logger.setLevel(logging.DEBUG)
        source, seen, receipts = SyncChat(), [], []
        args = chat_args("private tool result")
        with (Tokenfold() as tf, patch.dict("os.environ", {"TOKENFOLD_SDK_OFF": "1"}),
              patch.object(logger, "propagate", False), patch.object(logger, "handlers", [BrokenHandler()])):
            sent = tf.wrap(source, on_receipt=receipts.append).chat.completions.create(**args)
        self.assertIs(sent["messages"], args["messages"])
        self.assertEqual(len(source.sent), 1)
        self.assertEqual(len(receipts), 1)
        self.assertEqual(receipts[0]["bypass"]["reason"], "env_off")
        self.assertEqual(seen, ["SDK preparation skipped: env_off"])

    def test_projection_and_patch_use_exact_types_without_host_comparison(self):
        seen = []

        class SpoofingType(type):
            def __eq__(self, other):
                seen.append("type comparison")
                return True

        class Opaque(metaclass=SpoofingType):
            def __len__(self):
                seen.append("length")
                return 1

            def __iter__(self):
                seen.append("iteration")
                return iter([ORIGINAL])

            def __getitem__(self, index):
                seen.append("indexing")
                return ORIGINAL

        projection = _Projection(1024)
        value = Opaque()
        with self.subTest("scalar"):
            self.assertIsNone(projection.scalar(value))
            self.assertEqual(seen, [])
        with self.subTest("opaque tool text"):
            self.assertIsNone(projection.text_parts(value, "text"))
            self.assertTrue(projection.omitted_non_json)
            self.assertEqual(seen, [])
        seen.clear()
        with self.subTest("sequence"):
            self.assertIsNone(projection.sequence(value, lambda item: item))
            self.assertEqual(seen, [])
        seen.clear()
        with self.subTest("patch container"):
            with self.assertRaisesRegex(ValueError, "invalid wrapper patch path"):
                _apply({"messages": value}, {"messages": [ORIGINAL]},
                       [{"path": "/messages/0", "text": PATCHED}])
            self.assertEqual(seen, [])

    def test_wrapper_rejects_non_string_mapping_keys_without_key_comparison(self):
        seen = []

        class OpaqueKey:
            def __init__(self, slot):
                self.slot = slot

            def __hash__(self):
                return hash(self.slot)

            def __eq__(self, other):
                seen.append("key comparison")
                return True

        part = {"type": "text", OpaqueKey("text"): ORIGINAL}
        request = chat_args([part])
        tool = {"type": "function", "name": "lookup", "parameters": {
            "properties": {OpaqueKey("ref"): {"type": "string"}},
        }}
        seen.clear()
        with self.subTest("nested text projection"):
            with self.assertRaisesRegex(ValueError, "wrapper dictionary keys must be strings"):
                _Projection(4096).request("openai_chat", request)
            self.assertEqual(seen, [])
        seen.clear()
        with self.subTest("schema properties projection"):
            with self.assertRaisesRegex(ValueError, "wrapper dictionary keys must be strings"):
                _Projection(4096).request("openai_responses", {"tools": [tool]})
            self.assertEqual(seen, [])
        seen.clear()
        with self.subTest("patch lookup"):
            with self.assertRaisesRegex(ValueError, "wrapper dictionary keys must be strings"):
                _apply(part, {"text": ORIGINAL}, [{"path": "/text", "text": PATCHED}])
            self.assertEqual(seen, [])

    def test_wrapper_budgets_dictionary_key_checks_before_scanning(self):
        for deleted in (False, True):
            with self.subTest(deleted=deleted):
                wide = {f"vendor_{index}": None for index in range(1024)}
                wide["messages"] = []
                if deleted:
                    for index in range(1024):
                        del wide[f"vendor_{index}"]
                with self.assertRaises(_InlineCap):
                    _Projection(64).request("openai_chat", wide)


class TestResponsesProjection(unittest.TestCase):
    def test_retrieval_schema_projection_is_typed_and_budgeted(self):
        tool = Tokenfold.retrieve_tool("openai_responses")
        schema = tool["parameters"]
        size = len(json.dumps(schema, separators=(",", ":")).encode("utf-8"))
        with self.assertRaises(_InlineCap):
            _Projection(64, (schema, size)).request("openai_responses", {"tools": [tool]})

        malformed = Tokenfold.retrieve_tool("openai_responses")
        malformed["parameters"]["additionalProperties"] = 0
        projection = _Projection(1024, (schema, size)).request("openai_responses", {"tools": [malformed]})
        self.assertEqual(projection["tools"][0]["parameters"],
                         {"type": "object", "properties": {"ref": {"type": "string"}}})

    def test_custom_call_keeps_only_builtin_string_shape_and_output_text(self):
        class StringLike(str):
            pass

        call, result, malformed = _Projection(1024).request("openai_responses", {"input": [
            {"type": "custom_tool_call", "call_id": "one", "input": "private command"},
            {"type": "custom_tool_call_output", "call_id": "one", "output": [
                {"type": "input_text", "text": ORIGINAL},
                {"type": "input_file", "file_data": object()},
            ]},
            {"type": "custom_tool_call", "input": StringLike("not a builtin string")},
        ]})["input"]
        self.assertEqual(call, {"type": "custom_tool_call", "call_id": "one", "input": ""})
        self.assertEqual(result["output"], [
            {"type": "input_text", "text": ORIGINAL}, {"type": "input_file"},
        ])
        self.assertNotIn("input", malformed)


class TestProviderWrappers(unittest.TestCase):
    def test_wrapper_protect_hook_keeps_inline_on_veto_or_hook_error(self):
        with Tokenfold(policy={"deadline_ms": 3000}) as tf:
            source = SyncChat()
            seen = []
            for decision, expected in [(True, ORIGINAL), (False, PATCHED), (None, ORIGINAL)]:
                def protect(unit):
                    seen.append(unit.tool)
                    return decision
                wrapped = tf.wrap(source, protect=protect)
                sent = wrapped.chat.completions.create(**chat_args())
                self.assertEqual(sent["messages"][2]["content"], expected)
            self.assertEqual(seen, ["lookup"] * 3)
            self.assertEqual(len(source.sent), 3)

    @classmethod
    def setUpClass(cls):
        _native.count("encoding", "o200k_base", "text", "rendered_text", '"prewarm"')

    def test_truncated_tool_json_warns_without_blocking_an_independent_group(self):
        private = "private truncated tool content"
        for text, expected in [
            ("[INFO] Ordinary tool status, not a JSON document.", []),
            ('{"private": "' + private + '", "items": [1,2,', [("safety_downgrade", "warn", None)]),
        ]:
            with self.subTest(invalid=bool(expected)):
                args, sibling = chat_args(text), chat_args()
                sibling["messages"][1]["tool_calls"][0]["id"] = "two"
                sibling["messages"][2]["tool_call_id"] = "two"
                args["messages"].extend(sibling["messages"])
                source, receipts = SyncChat(), []
                with Tokenfold(policy={"deadline_ms": 3000}) as tf:
                    sent = tf.wrap(source, on_receipt=receipts.append).chat.completions.create(**args)

                self.assertEqual(len(source.sent), 1)
                self.assertIs(sent["messages"][2], args["messages"][2])
                self.assertEqual(sent["messages"][2]["content"], text)
                self.assertEqual(sent["messages"][5]["content"], PATCHED)
                self.assertEqual(args["messages"][5]["content"], ORIGINAL)
                receipt, = receipts
                self.assertNotIn(private, str(receipt))
                self.assertEqual([(w["code"], w["severity"], w["transform"])
                                  for w in receipt["warnings"] if "invalid_json" in w["message"]], expected)

    def test_reversible_wrapper_counts_an_unchanged_secret_unit_without_logging_it(self):
        canary = "ghp_" + "Ab3" * 12
        args = chat_args(json.dumps({"value": canary}))
        source, receipts = SyncChat(), []
        with TemporaryDirectory() as root, Tokenfold(store=True, data_dir=root) as tf:
            args["tools"] = [tf.retrieve_tool("openai_chat")]
            wrapped = tf.wrap(source, fidelity="reversible", on_receipt=receipts.append)
            reply = wrapped.chat.completions.create(**args)
            self.assertIs(reply["messages"], args["messages"])
            self.assertEqual(len(source.sent), 1)
            self.assertEqual(tf.stats().skips.get("secret_detected"), 1)
            self.assertNotIn(canary, str(receipts) + str(tf.stats()))
            self.assertFalse(list(Path(root).rglob("*.bin")))

    def test_irreversible_wrapper_requires_consent_before_sending_and_edits_only_tool_text(self):
        source = SyncChat()
        rows = [{"id": i, "note": "fixture tool detail, " * 40} for i in range(20)]
        args = chat_args(json.dumps({"rows": rows}))
        seen = []
        with Tokenfold() as tf:
            with self.assertRaises(InputError):
                tf.wrap(source, fidelity="lossy")
            self.assertFalse(source.sent)
            wrapped = tf.wrap(source, fidelity="lossy", allow_unrecoverable=True,
                              policy={"keep_ratio": 0.2, "deadline_ms": 3000},
                              on_receipt=lambda receipt: seen.append((len(source.sent), receipt)))
            sent = wrapped.chat.completions.create(**args)
            self.assertEqual(len(source.sent), 1)
            self.assertEqual(seen[0][0], 0)
            self.assertEqual(seen[0][1]["fidelity"], "lossy")
            self.assertEqual(seen[0][1]["units"][0]["fidelity"], "lossy")
            self.assertIs(sent["messages"][0], args["messages"][0])
            self.assertIs(sent["messages"][1], args["messages"][1])
            self.assertEqual(sent["messages"][2]["tool_call_id"], "one")
            kept = json.loads(sent["messages"][2]["content"])["rows"]
            self.assertTrue(0 < len(kept) < len(rows))
            self.assertTrue(all(row in rows for row in kept))
            self.assertNotIn("tools", sent)

    def test_wrapper_reports_audio_without_serializing_it_and_respects_analysis_intent(self):
        source, receipts = SyncChat(), []
        rows = {"rows": [{"id": i, "text": "ordinary queue detail " * 5} for i in range(12)]}
        args = chat_args(json.dumps(rows, indent=2))
        opaque = object()
        args["messages"][0]["content"] = [
            {"type": "text", "text": "Please analyze the original details."},
            {"type": "input_audio", "input_audio": opaque},
        ]
        with Tokenfold() as tf:
            wrapped = tf.wrap(source, fidelity="lossy", allow_unrecoverable=True,
                              policy={"keep_ratio": 0.2, "deadline_ms": 3000},
                              on_receipt=receipts.append)
            sent = wrapped.chat.completions.create(**args)
            control = chat_args(args["messages"][2]["content"])
            control["messages"][0]["content"] = [
                {"type": "text", "text": "Run the usual queue check."},
                args["messages"][0]["content"][1],
            ]
            reduced = wrapped.chat.completions.create(**control)
        self.assertIs(sent["messages"][0]["content"][1]["input_audio"], opaque)
        self.assertEqual(json.loads(sent["messages"][2]["content"]), rows)
        self.assertLess(len(sent["messages"][2]["content"]), len(args["messages"][2]["content"]))
        self.assertLess(len(json.loads(reduced["messages"][2]["content"])["rows"]), len(rows["rows"]))
        audio, = receipts[0]["passthrough"]
        self.assertEqual(audio, {"kind": "audio", "path": "/messages/0/content/1",
                                 "token_count": {"basis": "unavailable", "tokens": None}})

    def test_sync_wrap_shares_unchanged_objects_and_does_not_patch_source(self):
        source, tf = SyncChat(), Tokenfold(policy={"compress_user_messages": True, "compress_system": True})
        wrapped = tf.wrap(source)
        self.assertIs(type(wrapped), type(source))
        args = chat_args()
        edited = wrapped.copy().chat.completions.create(**args)
        self.assertEqual(edited["messages"][2]["content"], PATCHED)
        self.assertIs(edited["messages"][0], args["messages"][0])
        self.assertIs(edited["messages"][1], args["messages"][1])
        self.assertIs(edited["extra_headers"], args["extra_headers"])
        self.assertEqual(source.chat.completions.create(**args)["messages"][2]["content"], ORIGINAL)
        self.assertEqual(tf.stats().calls, 1)

    def test_chat_tool_text_parts_patch_only_eligible_text(self):
        for container in (list, tuple):
            with self.subTest(container=container):
                source, receipts = SyncChat(), []
                vendor = object()
                changed = {"type": "text", "text": ORIGINAL, "vendor": vendor}
                unchanged = {"type": "text", "text": "Keep this note.", "vendor": object()}
                args = chat_args(container((changed, unchanged)))
                args["tools"] = [{"type": "function", "function": {"name": "lookup"}}]
                with Tokenfold(policy={"deadline_ms": 3000}) as tf:
                    wrapped = tf.wrap(source, on_receipt=receipts.append)
                    sent = wrapped.chat.completions.create(**args)

                parts = sent["messages"][2]["content"]
                self.assertIs(type(parts), container)
                self.assertEqual(parts[0]["text"], PATCHED)
                self.assertIs(parts[0]["vendor"], vendor)
                self.assertIs(parts[1], unchanged)
                self.assertEqual(changed["text"], ORIGINAL)
                self.assertIs(sent["messages"][0], args["messages"][0])
                self.assertIs(sent["messages"][1], args["messages"][1])
                self.assertIs(sent["tools"], args["tools"])
                self.assertEqual(len(source.sent), 1)
                receipt, = receipts
                unit, = receipt["units"]
                self.assertEqual(unit["path"], "/messages/2/content/0/text")

    def test_chat_unsupported_tool_text_parts_keep_the_entire_result_inline(self):
        for part in (
            {"type": "text", "text": "cached", "prompt_cache_breakpoint": object()},
            {"type": "text", "text": "cached", "prompt_cache_breakpoint": None},
            {"type": "input_audio", "text": "not text content", "input_audio": object()},
            {"type": "text", "text": False},
            {"type": "text", "text": None},
        ):
            with self.subTest(part=part):
                source, receipts = SyncChat(), []
                args = chat_args([{"type": "text", "text": ORIGINAL}, part])
                with Tokenfold(policy={"deadline_ms": 3000}) as tf:
                    sent = tf.wrap(source, on_receipt=receipts.append).chat.completions.create(**args)
                    self.assertNotIn("not_json", tf.stats().skips)
                self.assertIs(sent["messages"], args["messages"])
                self.assertEqual(len(source.sent), 1)
                self.assertFalse(any("not_json" in item["message"] for item in receipts[0]["warnings"]))

    def test_non_json_tool_text_keeps_its_group_without_blocking_an_independent_group(self):
        opaque = 16_234_567_890_123_456_789
        raw_bytes = b"private-opaque-wrapper-byte-fixture"
        entry = {"type": "text", "text": opaque}
        args = chat_args([{"type": "text", "text": ORIGINAL}, entry, {"type": "text", "text": raw_bytes}])
        sibling = chat_args()
        sibling["messages"][1]["tool_calls"][0]["id"] = "two"
        sibling["messages"][2]["tool_call_id"] = "two"
        args["messages"].extend(sibling["messages"])
        source, receipts, wires = SyncChat(), [], []
        with Tokenfold(policy={"deadline_ms": 3000}) as tf:
            native = tf._client

            class Spy:
                def __getattr__(self, name):
                    return getattr(native, name)

                def prepare_wrapper_json(self, wire):
                    wires.append(wire)
                    return native.prepare_wrapper_json(wire)

            tf._client = Spy()
            with self.assertLogs("tokenfold", "DEBUG") as logs:
                sent = tf.wrap(source, on_receipt=receipts.append).chat.completions.create(**args)
            stats = tf.stats()

        self.assertEqual(len(source.sent), 1)
        self.assertIs(source.sent[0], sent)
        self.assertIs(sent["messages"][2], args["messages"][2])
        self.assertIs(sent["messages"][2]["content"][1], entry)
        self.assertIs(entry["text"], opaque)
        self.assertIs(sent["messages"][2]["content"][2]["text"], raw_bytes)
        self.assertEqual(sent["messages"][5]["content"], PATCHED)
        self.assertEqual(args["messages"][5]["content"], ORIGINAL)
        wire, = wires
        projection = json.loads(json.loads(wire)["request"])
        self.assertIsNone(projection["messages"][2]["content"][1]["text"])
        self.assertIsNone(projection["messages"][2]["content"][2]["text"])
        receipt, = receipts
        diagnostics = wire + json.dumps(receipt, default=dict)
        self.assertNotIn(str(opaque), diagnostics)
        self.assertNotIn(raw_bytes.decode(), diagnostics)
        self.assertEqual(logs.output, ["DEBUG:tokenfold:SDK preparation skipped: not_json"])
        self.assertEqual(receipt["sdk_accounting"]["counter_id"], "tokenfold:wrapper-skeleton")
        self.assertEqual([unit["path"] for unit in receipt["units"]], ["/messages/5/content"])
        self.assertEqual([item for item in receipt["warnings"] if "not_json" in item["message"]], [{
            "code": "safety_downgrade", "severity": "info", "transform": None,
            "message": "Omitted non-JSON tool text from the wrapper projection (not_json).",
        }])
        self.assertEqual((stats.calls, stats.changed, stats.skips.get("not_json")), (1, 1, 1))

    def test_stats_does_not_attach_a_new_projection_skip_to_an_older_native_snapshot(self):
        source = SyncChat()
        with Tokenfold() as tf:
            native = tf._client
            wrapped = tf.wrap(source)

            class Spy:
                def __getattr__(self, name):
                    return getattr(native, name)

                def stats_json(self):
                    snapshot = native.stats_json()
                    if not source.sent:
                        wrapped.chat.completions.create(**chat_args(2**60))
                    return snapshot

            tf._client = Spy()
            first = tf.stats()
            self.assertEqual(first.calls, 0)
            self.assertNotIn("not_json", first.skips)
            second = tf.stats()
            self.assertEqual((second.calls, second.skips.get("not_json")), (1, 1))

    def test_chat_tool_part_mutation_during_native_preparation_discards_patch(self):
        for change in ({"prompt_cache_breakpoint": object()}, {"type": "input_audio"}):
            with self.subTest(change=change):
                source, patches = SyncChat(), []
                parts = [{"type": "text", "text": ORIGINAL}, {"type": "text", "text": "Inline sibling."}]
                args = chat_args(parts)
                with Tokenfold(policy={"deadline_ms": 3000}) as tf:
                    native = tf._client

                    class Spy:
                        def __getattr__(self, name):
                            return getattr(native, name)

                        def prepare_wrapper_json(self, wire):
                            reply = native.prepare_wrapper_json(wire)
                            patches.extend(json.loads(reply)["patches"])
                            # Change a sibling after the native selector approved the whole result.
                            parts[1].update(change)
                            return reply

                    tf._client = Spy()
                    sent = tf.wrap(source).chat.completions.create(**args)

                self.assertEqual(patches, [{"path": "/messages/2/content/0/text", "text": PATCHED}])
                self.assertIs(sent["messages"], args["messages"])
                self.assertEqual(parts[0]["text"], ORIGINAL)
                self.assertEqual(len(source.sent), 1)

    def test_responses_screenshot_receipt_keeps_image_opaque(self):
        source = SyncResponses()
        receipts = []
        screenshot = {"type": "computer_screenshot", "image_url": object()}
        item = {"type": "computer_call_output", "call_id": "screen", "output": screenshot}
        with Tokenfold() as tf:
            wrapped = tf.wrap(source, protocol="openai_responses", on_receipt=receipts.append)
            sent = wrapped.responses.create(model="gpt-4o", input=[item])
            self.assertIs(sent["input"][0]["output"], screenshot)
            image, = receipts[0]["passthrough"]
            self.assertEqual(image, {
                "kind": "image", "path": "/input/0/output",
                "token_count": {"basis": "unavailable", "tokens": None},
            })

    def test_responses_custom_tool_output_patches_only_text(self):
        source, receipts = SyncResponses(), []
        custom = {"type": "custom_tool_call", "id": "ctc_keep", "call_id": "custom-one",
                  "name": "lookup", "input": "opaque grammar"}
        function = {"type": "function_call", "call_id": "function-two",
                    "name": "lookup", "arguments": "{}"}
        file = {"type": "input_file", "file_data": object()}
        args = {"model": "gpt-4o", "previous_response_id": "resp_keep", "extra_headers": object(),
                "input": [custom, function,
                          {"type": "function_call_output", "call_id": "function-two", "output": ORIGINAL},
                          {"type": "custom_tool_call_output", "id": "ctco_keep", "call_id": "custom-one",
                           "output": [{"type": "input_text", "text": ORIGINAL}, file]}]}
        with Tokenfold() as tf:
            wrapped = tf.wrap(source, protocol="openai_responses", on_receipt=receipts.append)
            sent = wrapped.responses.create(**args)
            self.assertEqual(len(source.sent), 1)
            self.assertIs(source.sent[0], sent)
            self.assertIs(sent["input"][0], custom)
            self.assertIs(sent["input"][1], function)
            self.assertEqual(sent["input"][2]["output"], PATCHED)
            self.assertEqual(sent["input"][3]["output"][0]["text"], PATCHED)
            self.assertIs(sent["input"][3]["output"][1], file)
            document, = receipts[0]["passthrough"]
            self.assertEqual(document, {
                "kind": "document", "path": "/input/3/output/1",
                "token_count": {"basis": "unavailable", "tokens": None},
            })
            self.assertEqual(sent["input"][3]["id"], "ctco_keep")
            self.assertEqual(sent["input"][3]["call_id"], "custom-one")
            self.assertEqual(sent["previous_response_id"], "resp_keep")
            self.assertIs(sent["extra_headers"], args["extra_headers"])
            self.assertEqual(args["input"][2]["output"], ORIGINAL)
            self.assertEqual(args["input"][3]["output"][0]["text"], ORIGINAL)

            malformed = [{**custom, "input": 123}, *args["input"][1:]]
            kept = wrapped.responses.create(**{**args, "input": malformed})
            self.assertIs(kept["input"], malformed)
            self.assertEqual(len(source.sent), 2)

    def test_fifty_parallel_wrapper_calls_prepare_once_without_busy_skips(self):
        source = SyncChat()
        args = [chat_args(f'{{ "row" : [{index}, 2, 3, 4, 5] }}') for index in range(50)]
        with Tokenfold() as tf, ThreadPoolExecutor(max_workers=2) as pool:
            send = tf.wrap(source).chat.completions.create
            replies = list(pool.map(lambda request: send(**request), args))
            for index, (reply, request) in enumerate(zip(replies, args, strict=True)):
                self.assertEqual(reply["messages"][2]["content"], f'{{"row":[{index},2,3,4,5]}}')
                self.assertIs(reply["messages"][0], request["messages"][0])
                self.assertIs(reply["messages"][1], request["messages"][1])
                self.assertIs(reply["extra_headers"], request["extra_headers"])
            self.assertEqual(len(source.sent), 50)
            self.assertEqual(tf.stats().calls, 50)
            self.assertEqual(tf.stats().changed, 50)
            self.assertEqual(tf.stats().skips, {})

    def test_wrapper_named_model_counts_without_rewriting_the_provider_model(self):
        receipts = []
        with Tokenfold() as tf:
            source = SyncChat()
            wrapped = tf.wrap(source, model="claude-sonnet-4-6", on_receipt=receipts.append)
            result = wrapped.chat.completions.create(**chat_args())
            self.assertEqual(result["model"], "gpt-4o")
            self.assertEqual(result["messages"][2]["content"], PATCHED)
            self.assertEqual(len(source.sent), 1)
            self.assertFalse(receipts[0]["estimator"]["is_exact"])
            self.assertEqual(receipts[0]["sdk_accounting"]["output"]["basis"], "estimated")

    def test_wrapper_rejects_retrieval_constraints_but_accepts_the_canonical_tool(self):
        source, receipts = SyncChat(), []
        rows = [{"id": i, "note": "fixture tool detail, " * 35} for i in range(20)]
        text = json.dumps({"rows": rows}, separators=(",", ":"))
        with TemporaryDirectory() as path, Tokenfold(store=True, data_dir=path) as tf:
            wrapped = tf.wrap(source, fidelity="reversible",
                              policy={"keep_ratio": 0.1, "deadline_ms": 3000},
                              on_receipt=receipts.append)
            invalid_tool = tf.retrieve_tool("openai_chat")
            invalid_tool["function"]["parameters"]["properties"]["ref"]["enum"] = ["unrelated-reference"]
            invalid_tools = [invalid_tool]
            sent = wrapped.chat.completions.create(**chat_args(text), tools=invalid_tools)
            self.assertEqual(sent["messages"][2]["content"], text)
            self.assertIs(sent["tools"], invalid_tools)
            self.assertIsNone(receipts[-1].get("retrieval"))
            self.assertFalse(list(Path(path).rglob("*.bin")))

            tools = [tf.retrieve_tool("openai_chat")]
            sent = wrapped.chat.completions.create(**chat_args(text), tools=tools)
            marked = sent["messages"][2]["content"]
            self.assertIn("$tf_ref", marked)
            self.assertEqual(tf.restore(marked), text)
            self.assertIs(sent["tools"], tools)

    def test_wrapper_preserve_patterns_keep_the_original_tool_text_and_reason(self):
        source = SyncChat()
        rows = [{"id": i, "note": "fixture tool detail, " * 55} for i in range(14)]
        rows[9]["note"] += "\ninline-only-tag"
        text = json.dumps({"rows": rows})
        seen = []
        with TemporaryDirectory() as path, Tokenfold(store=True, data_dir=path) as tf:
            args = {**chat_args(text), "tools": [tf.retrieve_tool("openai_chat")]}
            wrapped = tf.wrap(source, fidelity="reversible", preserve_patterns=["(?m)^inline-only-tag$"],
                              policy={"keep_ratio": 0.12, "deadline_ms": 3000},
                              on_receipt=lambda receipt: seen.append((len(source.sent), receipt)))
            sent = wrapped.chat.completions.create(**args)
            self.assertIs(sent["messages"], args["messages"])
            self.assertEqual(len(source.sent), 1)
            self.assertEqual(seen[0][0], 0)
            self.assertTrue(any("protected row" in warning["message"] for warning in seen[0][1]["warnings"]))
            self.assertFalse(list(Path(path).rglob("*.bin")))

    def test_sync_over_cap_passes_original_and_records_skip(self):
        source, tf = SyncChat(), Tokenfold()
        args = chat_args("x" * (33 * 1024))
        result = tf.wrap(source).chat.completions.create(**args)
        self.assertIs(result["messages"], args["messages"])
        self.assertEqual(tf.stats().skips["inline_cap"], 1)
        self.assertEqual(len(source.sent), 1)

    def test_wrapper_off_switch_turns_off_projection_and_native_work_per_call(self):
        for source_type, mode in ((SyncChat, "optimize"), (AsyncChat, "optimize"), (SyncChat, "observe")):
            with self.subTest(source=source_type.__name__, mode=mode), patch.dict("os.environ", {"TOKENFOLD_SDK_OFF": "0"}):
                source = source_type()
                receipts, native_calls = [], []
                with Tokenfold(policy={"deadline_ms": 3000}) as tf:
                    native = tf._client

                    class Spy:
                        def __getattr__(self, name):
                            return getattr(native, name)

                        def prepare_wrapper_json(self, wire):
                            native_calls.append(wire)
                            return native.prepare_wrapper_json(wire)

                    tf._client = Spy()
                    wrapped = tf.wrap(source, mode=mode, on_receipt=lambda report: receipts.append((len(source.sent), report)))

                    def send(args):
                        result = wrapped.chat.completions.create(**args)
                        return asyncio.run(result) if source_type is AsyncChat else result

                    with (
                        patch.object(_Projection, "request", autospec=True, side_effect=_Projection.request) as project,
                        patch("tokenfold._provider_wrap.to_thread", wraps=asyncio.to_thread) as offload,
                    ):
                        large = chat_args("x" * (33 * 1024))
                        with patch.dict("os.environ", {"TOKENFOLD_SDK_OFF": "1"}):
                            kept = send(large)
                            self.assertIs(kept["messages"], large["messages"])
                            self.assertIs(kept["extra_headers"], large["extra_headers"])
                            self.assertEqual(len(source.sent), 1)
                            before_send, report = receipts[0]
                            self.assertEqual(before_send, 0)
                            self.assertEqual(
                                (report["bypass"]["reason"], report["mode"], project.call_count,
                                 offload.call_count, len(native_calls)),
                                ("env_off", "passthrough", 0, 0, 0),
                            )
                            self.assertEqual(report["sdk_accounting"]["original"],
                                             {"tokens": None, "basis": "unavailable"})
                            self.assertEqual(report["sdk_accounting"]["output"],
                                             {"tokens": None, "basis": "unavailable"})
                            self.assertIsNone(report.get("would_save"))
                            self.assertIsNone(report["sdk_accounting"].get("would_save"))
                            stats = tf.stats()
                            self.assertEqual((stats.calls, stats.changed, stats.skips),
                                             (1, 0, {"env_off": 1}))

                        small = chat_args()
                        resumed = send(small)
                        self.assertEqual((len(source.sent), len(receipts), len(native_calls)), (2, 2, 1))
                        self.assertGreater(project.call_count, 0)
                        resumed_report = receipts[1][1]
                        self.assertEqual(resumed_report["mode"], mode)
                        if mode == "observe":
                            self.assertIs(resumed["messages"], small["messages"])
                            self.assertGreater(resumed_report["would_save"], 0)
                        else:
                            self.assertEqual(resumed["messages"][2]["content"], PATCHED)

    def test_rewrap_uses_the_new_client_once_and_local_fault_passes_through(self):
        first, second, source = Tokenfold(), Tokenfold(), SyncChat()
        args = chat_args()
        wrapped = second.wrap(first.wrap(source))
        self.assertEqual(wrapped.chat.completions.create(**args)["messages"][2]["content"], PATCHED)
        self.assertEqual((first.stats().calls, second.stats().calls), (0, 1))
        second.close()
        kept = wrapped.chat.completions.create(**args)
        self.assertIs(kept["messages"], args["messages"])
        self.assertEqual(len(source.sent), 2)

    def test_wrapper_receipt_runs_before_each_send_including_passthrough(self):
        tf, source = Tokenfold(), SyncChat()
        seen = []

        def hook(receipt):
            seen.append((len(source.sent), receipt))
            receipt["estimator"]["is_exact"] = False

        wrapped = tf.wrap(source, on_receipt=hook)
        edited = wrapped.chat.completions.create(**chat_args())
        self.assertEqual(edited["messages"][2]["content"], PATCHED)
        big = chat_args("x" * (33 * 1024))
        self.assertIs(wrapped.chat.completions.create(**big)["messages"], big["messages"])
        self.assertEqual([sends for sends, _ in seen], [0, 1])
        self.assertNotEqual(seen[0][1]["request_id"], seen[1][1]["request_id"])
        self.assertEqual(seen[1][1]["bypass"]["reason"], "inline_cap")
        self.assertEqual(seen[1][1]["schema_version"], seen[0][1]["schema_version"])
        self.assertEqual(seen[1][1]["feature_digest"], seen[0][1]["feature_digest"])
        self.assertEqual(seen[1][1]["sdk_accounting"]["counter_id"], "tokenfold:wrapper-skeleton")
        self.assertEqual(seen[1][1]["sdk_accounting"]["original"]["basis"], "unavailable")
        self.assertIsNone(seen[1][1]["sdk_accounting"]["original"]["tokens"])
        self.assertEqual((tf.stats().calls, tf.stats().hook_errors), (2, 2))
        tf.close()
        wrapped.chat.completions.create(**chat_args())
        self.assertEqual([sends for sends, _ in seen], [0, 1, 2])
        self.assertEqual(seen[2][1]["bypass"]["reason"], "preparation_failed")

    def test_rejects_bad_options_and_unsafe_copies_before_send(self):
        tf, source = Tokenfold(), SyncChat()
        with self.assertRaises(InputError) as exc:
            tf.wrap(source, target_tokens=1)
        self.assertEqual(exc.exception.code, "bad_option")
        with self.assertRaises(InputError) as exc:
            tf.wrap(source, policy={"compress_user_messages": False})
        self.assertEqual(exc.exception.code, "bad_option")
        with self.assertRaises(InputError) as exc:
            tf.wrap(source, policy={"reserve_output_tokens": 0})
        self.assertEqual(exc.exception.code, "bad_option")
        with self.assertRaises(UnavailableError):
            tf.wrap(source, fidelity="reversible")
        with self.assertRaises(InputError) as exc:
            tf.wrap(object())
        self.assertEqual(exc.exception.code, "unknown_client")
        for path in ("chat.completions.create", "responses.create", "messages.create", "prepare_request"):
            self.assertIn(path, str(exc.exception))

        shared = SyncChat()
        shallow = SyncChat()
        shallow.chat = shared.chat
        shared.copy = lambda: shallow
        with self.assertRaises(InputError):
            tf.wrap(shared)
        self.assertFalse(source.sent)

    def test_missing_optional_helper_does_not_prevent_wrapping_or_read_credentials(self):
        class GuardedChat(SyncChat):
            @property
            def api_key(self):
                raise AssertionError("wrapper must not read credentials")

            @property
            def embeddings(self):
                raise RuntimeError("optional resource could not be initialized")

            @property
            def responses(self):
                return None

        source = GuardedChat()
        with Tokenfold() as tf:
            wrapped = tf.wrap(source)
            self.assertEqual(wrapped.chat.completions.create(**chat_args())["messages"][2]["content"], PATCHED)
            self.assertEqual(tf.stats().unwrapped_calls, 0)

    def test_async_over_cap_runs_preparation_off_the_calling_thread(self):
        tf, source = Tokenfold(), AsyncChat()
        native = tf._client
        threads = []

        class Spy:
            def __getattr__(self, name):
                return getattr(native, name)

            def prepare_wrapper_json(self, wire):
                threads.append(get_ident())
                return native.prepare_wrapper_json(wire)

        tf._client = Spy()
        callbacks = []
        wrapped = tf.wrap(source, protocol="openai_chat", on_receipt=lambda _: callbacks.append(get_ident()))
        args = chat_args("x" * (33 * 1024))

        async def run():
            loop_thread = get_ident()
            pending = asyncio.create_task(wrapped.chat.completions.create(**args))
            pending.cancel()
            with self.assertRaises(asyncio.CancelledError):
                await pending
            self.assertEqual((threads, source.sent), ([], []))
            self.assertEqual(callbacks, [])
            result = await wrapped.chat.completions.create(**args)
            self.assertIs(result["messages"], args["messages"])
            self.assertEqual(len(threads), 1)
            self.assertNotEqual(threads[0], loop_thread)
            self.assertEqual(callbacks, [loop_thread])

        asyncio.run(run())
