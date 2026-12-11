import asyncio
import json
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from tempfile import TemporaryDirectory
from threading import get_ident
from types import SimpleNamespace
import unittest

from tokenfold import _native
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


class TestProviderWrappers(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        _native.count("encoding", "o200k_base", "text", "rendered_text", '"prewarm"')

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
